//! Removes catalog entries and their owned resources; virtual share files are never cloud targets.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use meridian_db::{
    CloudDriveRepo, DRIVE_DRIVER_PREFIX, DRIVE_HANDLE_START, MediaDeleteFileRow, MediaDeleteScope,
    MediaRepo, MediaSubtitleRecord, OrganizeLogRecord, OrganizeRepo, StorageAndLibraryRepo,
    SubtitleRepo,
};
use meridian_storage::{CloudClient, LocalFsService, ProtectedCidSet, StorageError};
use p115_client::FsFilePage;
use p115_core::P115Error;
use serde_json::Value;
use uuid::Uuid;

use crate::error::MediaError;
use crate::organizer::{
    MediaPipelineService, extract_generated_local_paths, is_season_dir_name,
    library_relative_subpath, prune_empty_media_dirs_with,
};
use crate::pending_cleanup::blocking_leftover;
use crate::recognize::l0_filter::{is_companion_subtitle_name, is_supported_video_name};

/// Counts the resources removed by an Emby delete request.
#[derive(Debug, Default)]
pub struct MediaDeleteReport {
    pub cloud_files: usize,
    pub cloud_directories: usize,
    pub local_files: usize,
    pub organize_logs: u64,
    pub image_files: usize,
}

#[derive(Default)]
struct CloudTargets {
    files: BTreeMap<u64, Option<Uuid>>,
    sidecars: BTreeMap<u64, BTreeSet<u64>>,
}

impl MediaPipelineService {
    /// Deletes resources linked to one authorized catalog scope and removes its database records.
    /// For upkeep such as expired shares; what the user deletes goes through
    /// [`Self::delete_for_user`].
    pub async fn delete_media_scope(
        &self,
        scope: &MediaDeleteScope,
    ) -> Result<MediaDeleteReport, MediaError> {
        self.delete_scope(scope, true, false).await
    }

    /// Like [`Self::delete_media_scope`], and remembers the share files in it, so that ingesting
    /// their share again does not bring them back.
    pub async fn delete_for_user(
        &self,
        scope: &MediaDeleteScope,
    ) -> Result<MediaDeleteReport, MediaError> {
        self.delete_scope(scope, true, true).await
    }

    /// Removes every catalog entry of a plugin drive with the local files made for it, such as
    /// `.strm`, artwork and subtitles. Files in the drive itself are never touched.
    pub async fn forget_drive_media(&self, account_id: Uuid) -> Result<usize, MediaError> {
        let mut removed = 0;
        // Again until nothing is left: an ingest that was finishing may have added files.
        for _ in 0..5 {
            let scopes = CloudDriveRepo::media_files(&self.db_pool, account_id).await?;
            if scopes.is_empty() {
                return Ok(removed);
            }
            for scope in scopes {
                self.delete_scope(&scope, false, false).await?;
                removed += 1;
            }
        }
        Err(MediaError::SafetyBlocked(
            "还有新的文件在入库，请稍后再试".to_owned(),
        ))
    }

    #[allow(clippy::too_many_lines)]
    async fn delete_scope(
        &self,
        scope: &MediaDeleteScope,
        from_cloud: bool,
        remember: bool,
    ) -> Result<MediaDeleteReport, MediaError> {
        let files = MediaRepo::list_delete_target_files(&self.db_pool, scope).await?;
        let file_ids: Vec<_> = files.iter().map(|f| f.media_file_id).collect();
        let whole = MediaRepo::count_remaining_files_for_item(
            &self.db_pool,
            scope.media_item_id(),
            &file_ids,
        )
        .await?
            == 0;
        let logs = OrganizeRepo::list_logs_for_delete(
            &self.db_pool,
            scope.media_item_id(),
            whole,
            &file_ids,
        )
        .await?;
        let log_ids: Vec<_> = logs.iter().map(|log| log.id).collect();
        let subtitles = SubtitleRepo::list_for_files(&self.db_pool, &file_ids).await?;
        let images = MediaRepo::collect_candidate_image_shas(&self.db_pool, scope, whole).await?;
        let paths = self.load_storage_paths().await?;
        let libraries = StorageAndLibraryRepo::list_libraries(&self.db_pool).await?;
        let strm_root = Path::new(&paths.strm_root_dir);
        let mut local_work_roots = vec![PathBuf::from(&paths.local_media_dir)];
        let mut roots = self.config.local_roots.clone();
        roots.extend([
            strm_root.to_path_buf(),
            PathBuf::from(&paths.local_media_dir),
            PathBuf::from(&paths.cache_images_dir),
        ]);
        for lib in libraries {
            let lib_root = PathBuf::from(&lib.root_path);
            local_work_roots.push(lib_root.clone());
            roots.push(lib_root);
            roots.push(strm_root.join(library_relative_subpath(&lib.root_path, &lib.name)));
        }
        let local = self
            .local_delete_targets(
                &files,
                &logs,
                &subtitles,
                strm_root,
                &local_work_roots,
                whole,
                &roots,
            )
            .await?;
        let mut report = MediaDeleteReport::default();
        let mut removed_dirs = Vec::new();
        let mut node_ids: Vec<_> = files
            .iter()
            .filter(|f| !from_cloud || is_share_backed(f) || is_plugin_drive(f))
            .filter_map(|f| f.storage_node_id)
            .collect();
        let classify: HashSet<_> = logs
            .iter()
            .filter_map(|l| {
                l.parse_snapshot
                    .get("classify_subdir")?
                    .as_str()?
                    .rsplit('/')
                    .next()
            })
            .collect();
        let targets = if from_cloud {
            cloud_targets(&files, &subtitles)?
        } else {
            BTreeMap::new()
        };
        for (account, targets) in targets {
            let (removed, dirs, nodes) = self
                .delete_cloud_targets(
                    account, targets, &file_ids, &logs, &log_ids, &classify, whole,
                )
                .await?;
            report.cloud_files += removed;
            report.cloud_directories += dirs.len();
            removed_dirs.push((account, dirs));
            node_ids.extend(nodes);
        }
        let mut deleted_local = Vec::new();
        for path in local {
            match self.local_fs.delete_regular_file(&path) {
                Ok(true) => deleted_local.push(path),
                Ok(false) => {}
                Err(err) if report.cloud_files > 0 => {
                    tracing::warn!(%err, %path, "cloud files removed, but local media cleanup failed");
                }
                Err(err) => return Err(err.into()),
            }
        }
        let mut prune_candidates = deleted_local.clone();
        for f in &files {
            let raw = f.local_or_strm_path.as_str();
            if !raw.trim().is_empty()
                && !raw.contains("://")
                && Path::new(raw).parent().is_some_and(|p| {
                    p.is_dir()
                        && self
                            .local_fs
                            .ensure_dir_in_sandbox(&p.to_string_lossy())
                            .is_ok()
                })
            {
                prune_candidates.push(raw.to_owned());
            }
        }
        prune_empty_media_dirs_bounded(&prune_candidates, &self.local_fs, &roots);
        report.local_files = deleted_local.len();
        let (count, purged) = MediaRepo::commit_media_delete(
            &self.db_pool,
            scope,
            &file_ids,
            &log_ids,
            &node_ids,
            &removed_dirs,
            &images,
            remember,
        )
        .await?;
        report.organize_logs = count;
        remove_embedded_subtitle_cache(Path::new(&paths.cache_images_dir), &file_ids);
        for sha in purged {
            match self
                .image_store
                .remove_cached_asset(Path::new(&paths.cache_images_dir), &sha)
            {
                Ok(n) => report.image_files += n,
                Err(err) => {
                    tracing::warn!(%err, %sha, "failed to remove unreferenced media image files");
                }
            }
        }
        Ok(report)
    }

    #[allow(clippy::too_many_arguments)]
    async fn local_delete_targets(
        &self,
        files: &[MediaDeleteFileRow],
        logs: &[OrganizeLogRecord],
        subtitles: &[MediaSubtitleRecord],
        strm_root: &Path,
        local_work_roots: &[PathBuf],
        whole: bool,
        roots: &[PathBuf],
    ) -> Result<Vec<String>, MediaError> {
        let mut paths: BTreeSet<String> = logs
            .iter()
            .filter(|l| l.status == "indexed")
            .flat_map(|l| extract_generated_local_paths(&l.rollback_payload))
            .collect();
        paths.extend(subtitles.iter().filter_map(|s| s.local_path.clone()));
        let media_paths: Vec<_> = files
            .iter()
            .map(|f| f.local_or_strm_path.as_str())
            .filter(|p| !p.trim().is_empty() && !p.contains("://"))
            .collect();
        let canon_strm_root = strm_root.canonicalize().ok();
        let canon_local_roots: Vec<PathBuf> = local_work_roots
            .iter()
            .filter_map(|r| r.canonicalize().ok())
            .collect();
        for raw in &media_paths {
            paths.insert((*raw).to_owned());
            let _ = self.local_fs.check_regular_file_deletable(raw)?;
            let source = Path::new(raw);
            let Some(parent) = source.parent().filter(|p| !p.as_os_str().is_empty()) else {
                continue;
            };
            if !parent.is_dir() {
                continue;
            }
            self.local_fs
                .ensure_dir_in_sandbox(&parent.to_string_lossy())?;
            paths.extend(discover_sidecars(source)?);
            if whole {
                let is_strm = source
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("strm"));
                let work = if parent
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(is_season_dir_name)
                {
                    parent.parent().unwrap_or(parent)
                } else {
                    parent
                };
                if let Ok(canonical) = work.canonicalize()
                    && self
                        .local_fs
                        .ensure_dir_in_sandbox(&work.to_string_lossy())
                        .is_ok()
                    && work_inside_allowed_root(
                        &canonical,
                        is_strm,
                        canon_strm_root.as_deref(),
                        &canon_local_roots,
                    )
                    && !is_protected_dir(work, &canonical, roots)
                {
                    paths.extend(discover_work_sidecars(work, &media_paths)?);
                }
            }
        }
        let paths: Vec<_> = paths
            .into_iter()
            .filter(|p| !p.trim().is_empty() && !p.contains("://"))
            .collect();
        let log_ids: Vec<_> = logs.iter().map(|l| l.id).collect();
        let file_ids: Vec<_> = files.iter().map(|f| f.media_file_id).collect();
        let log_shared =
            OrganizeRepo::paths_used_by_other_logs_excluding(&self.db_pool, &log_ids, &paths)
                .await?;
        let file_shared =
            MediaRepo::local_paths_used_by_other_files(&self.db_pool, &file_ids, &paths).await?;
        let mut targets = Vec::new();
        for path in paths {
            if !log_shared.contains(&path)
                && !file_shared.contains(&path)
                && self.local_fs.check_regular_file_deletable(&path)?
            {
                targets.push(path);
            }
        }
        Ok(targets)
    }

    #[allow(clippy::too_many_arguments)]
    async fn delete_cloud_targets(
        &self,
        account: Uuid,
        targets: CloudTargets,
        exclude_files: &[Uuid],
        logs: &[OrganizeLogRecord],
        exclude_logs: &[Uuid],
        classify: &HashSet<&str>,
        whole: bool,
    ) -> Result<(usize, Vec<String>, Vec<Uuid>), MediaError> {
        let all_ids: Vec<_> = targets
            .files
            .keys()
            .chain(targets.sidecars.keys())
            .map(u64::to_string)
            .collect();
        let shared = MediaRepo::remote_ids_used_by_other_files(
            &self.db_pool,
            exclude_files,
            account,
            &all_ids,
        )
        .await?;
        let protected = ProtectedCidSet::build(&self.db_pool, &self.storage_pool, account).await?;
        let client = self.storage_pool.cloud_client_for(account).await?;
        let mut ids = BTreeSet::new();
        let mut nodes = Vec::new();
        let mut parents = BTreeSet::new();
        let mut video_parents = BTreeMap::new();
        for (id, storage_node) in targets.files {
            let raw = id.to_string();
            if shared.contains(&raw) {
                continue;
            }
            protected.assert_deletable(id)?;
            match client.fs_file(id).await {
                Ok(node) if node.id == id && !node.is_dir => {
                    if node.parent_id != 0 {
                        parents.insert(node.parent_id);
                        video_parents.insert(id, node.parent_id);
                    }
                }
                Ok(_) => {
                    return Err(MediaError::SafetyBlocked(
                        "115 目标不是预期的媒体文件".to_owned(),
                    ));
                }
                Err(err) if stop_cloud(&err) => return Err(err.into()),
                Err(_) => {
                    for log in logs.iter().filter(|l| {
                        l.status == "indexed"
                            && l.action_taken.as_deref() == Some("move_and_rename")
                            && l.target_remote_id.as_deref() == Some(&raw)
                            && l.rollback_payload
                                .get("account_id")
                                .and_then(Value::as_str)
                                .and_then(|a| Uuid::parse_str(a).ok())
                                == Some(account)
                    }) {
                        if let Some(cid) = log.target_parent_cid.as_deref().and_then(remote_id) {
                            parents.insert(cid);
                        }
                    }
                }
            }
            ids.insert(raw);
            nodes.extend(storage_node);
        }
        for (id, videos) in targets.sidecars {
            let raw = id.to_string();
            if shared.contains(&raw) || protected.is_protected(id) || ids.contains(&raw) {
                continue;
            }
            match client.fs_file(id).await {
                Ok(node)
                    if node.id == id
                        && !node.is_dir
                        && videos
                            .iter()
                            .any(|v| video_parents.get(v) == Some(&node.parent_id)) =>
                {
                    ids.insert(raw);
                }
                Err(err) if stop_cloud(&err) => return Err(err.into()),
                _ => {}
            }
        }
        let ids: Vec<_> = ids.into_iter().collect();
        let count = self.recycle_cloud_files(account, &ids, &protected).await?;
        let dirs = self
            .prune_cloud_dirs(
                account,
                &client,
                &protected,
                parents,
                exclude_logs,
                classify,
                whole,
            )
            .await;
        Ok((count, dirs, nodes))
    }

    async fn recycle_cloud_files(
        &self,
        account: Uuid,
        ids: &[String],
        protected: &ProtectedCidSet,
    ) -> Result<usize, MediaError> {
        match self
            .p115_fs
            .delete_items_checked(account, ids, protected)
            .await
        {
            Ok(count) => Ok(count),
            Err(StorageError::P115(
                err @ (P115Error::ApiError { .. } | P115Error::DirectoryNotFound { .. }),
            )) if ids.len() > 1 && !stop_cloud(&err) => {
                let mut count = 0;
                for id in ids {
                    match self
                        .p115_fs
                        .delete_items_checked(account, std::slice::from_ref(id), protected)
                        .await
                    {
                        Ok(n) => count += n,
                        Err(StorageError::P115(P115Error::DirectoryNotFound { cid }))
                            if id.parse::<u64>() == Ok(cid) => {}
                        Err(err) => return Err(err.into()),
                    }
                }
                Ok(count)
            }
            Err(StorageError::P115(P115Error::DirectoryNotFound { cid }))
                if ids.first().and_then(|id| remote_id(id)) == Some(cid) =>
            {
                Ok(0)
            }
            Err(err) => Err(err.into()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn prune_cloud_dirs(
        &self,
        account: Uuid,
        client: &CloudClient,
        protected: &ProtectedCidSet,
        parents: BTreeSet<u64>,
        exclude_logs: &[Uuid],
        classify: &HashSet<&str>,
        whole: bool,
    ) -> Vec<String> {
        let mut deleted = Vec::new();
        let mut shows = BTreeSet::new();
        for (candidates, is_leaf) in [(parents, true), (BTreeSet::new(), false)] {
            let candidates = if is_leaf {
                candidates
            } else {
                std::mem::take(&mut shows)
            };
            let raw: Vec<_> = candidates.iter().map(u64::to_string).collect();
            let shared = match OrganizeRepo::parent_cids_used_by_other_logs(
                &self.db_pool,
                exclude_logs,
                &raw,
            )
            .await
            {
                Ok(shared) => shared,
                Err(err) => {
                    tracing::warn!(%err, "could not check 115 directory references");
                    return deleted;
                }
            };
            for cid in candidates {
                let raw = cid.to_string();
                if protected.is_protected(cid) || shared.contains(&raw) || deleted.contains(&raw) {
                    continue;
                }
                let page = match client.fs_files(cid, 0, 50).await {
                    Ok(page) => page,
                    Err(err) => {
                        tracing::warn!(%err, cid, "could not inspect 115 directory for cleanup");
                        if stop_cloud(&err) {
                            return deleted;
                        }
                        continue;
                    }
                };
                if !can_prune_cloud_dir(protected, cid, &page, classify, whole) {
                    continue;
                }
                match self
                    .p115_fs
                    .delete_items_checked(account, std::slice::from_ref(&raw), protected)
                    .await
                {
                    Ok(_) => {
                        deleted.push(raw);
                        if is_leaf
                            && page
                                .path
                                .last()
                                .is_some_and(|crumb| is_season_dir_name(&crumb.name))
                        {
                            shows.insert(page.path[page.path.len() - 2].cid);
                        }
                    }
                    Err(err) => {
                        tracing::warn!(%err, cid, "could not recycle 115 directory");
                        if matches!(&err, StorageError::P115(e) if stop_cloud(e)) {
                            return deleted;
                        }
                    }
                }
            }
        }
        deleted
    }
}

fn remote_id(raw: &str) -> Option<u64> {
    raw.trim().parse().ok().filter(|&id| id != 0)
}

fn is_share_backed(file: &MediaDeleteFileRow) -> bool {
    file.is_zero_byte_share
        || file.share_code.is_some()
        || file
            .remote_id
            .as_deref()
            .is_some_and(|id| id.starts_with("share:") || id.trim().parse::<u64>().is_err())
}

fn is_plugin_drive(file: &MediaDeleteFileRow) -> bool {
    file.account_driver_type
        .as_deref()
        .is_some_and(|driver| driver.starts_with(DRIVE_DRIVER_PREFIX))
        || file
            .remote_id
            .as_deref()
            .and_then(remote_id)
            .is_some_and(|id| id >= DRIVE_HANDLE_START)
}

fn work_inside_allowed_root(
    canonical: &Path,
    is_strm: bool,
    strm_root: Option<&Path>,
    local_roots: &[PathBuf],
) -> bool {
    if is_strm {
        strm_root.is_some_and(|r| canonical != r && canonical.starts_with(r))
    } else {
        local_roots
            .iter()
            .any(|r| canonical != r.as_path() && canonical.starts_with(r))
    }
}

fn remove_embedded_subtitle_cache(cache_images_dir: &Path, file_ids: &[Uuid]) {
    if file_ids.is_empty() {
        return;
    }
    let dir = cache_images_dir.join("subtitles");
    if !dir.is_dir() {
        return;
    }
    let prefixes: Vec<String> = file_ids
        .iter()
        .map(|id| format!("{}-", id.simple()))
        .collect();
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if prefixes.iter().any(|p| name.starts_with(p))
            && entry.file_type().is_ok_and(|t| t.is_file())
            && let Err(err) = fs::remove_file(entry.path())
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%err, path = %entry.path().display(), "failed to remove embedded subtitle cache");
        }
    }
}

fn cloud_targets(
    files: &[MediaDeleteFileRow],
    subtitles: &[MediaSubtitleRecord],
) -> Result<BTreeMap<Uuid, CloudTargets>, MediaError> {
    let mut accounts = BTreeMap::<_, CloudTargets>::new();
    for f in files {
        if is_share_backed(f) || is_plugin_drive(f) || f.storage_node_id.is_none() {
            continue;
        }
        let (Some(account), Some(id)) = (f.account_id, f.remote_id.as_deref().and_then(remote_id))
        else {
            return Err(MediaError::SafetyBlocked(
                "无法确认媒体文件所属的 115 账号或文件 ID".to_owned(),
            ));
        };
        let targets = accounts.entry(account).or_default();
        targets.files.insert(id, f.storage_node_id);
        for sub in subtitles
            .iter()
            .filter(|s| s.media_file_id == f.media_file_id)
        {
            if let Some(sub_id) = sub.remote_id.as_deref().and_then(remote_id) {
                targets.sidecars.entry(sub_id).or_default().insert(id);
            }
        }
    }
    Ok(accounts)
}

pub(crate) fn stop_cloud(err: &P115Error) -> bool {
    err.is_risk_signal() || matches!(err, P115Error::SessionExpired { .. })
}

fn can_prune_cloud_dir(
    protected: &ProtectedCidSet,
    cid: u64,
    page: &FsFilePage,
    classify: &HashSet<&str>,
    whole: bool,
) -> bool {
    let no_blocker = if whole {
        blocking_leftover(
            page.items
                .iter()
                .map(|item| item.name.as_str())
                .filter(|name| !is_companion_subtitle_name(name)),
        )
        .is_none()
    } else {
        blocking_leftover(page.items.iter().map(|item| item.name.as_str())).is_none()
    };
    !protected.is_protected(cid)
        && page.cid == cid
        && page.path.len() >= 3
        && page.count <= 50
        && usize::try_from(page.count) == Ok(page.items.len())
        && page
            .path
            .last()
            .is_some_and(|crumb| crumb.cid == cid && !classify.contains(crumb.name.as_str()))
        && page.items.iter().all(|item| !item.is_dir)
        && no_blocker
}

fn is_image_ext(ext: &str) -> bool {
    matches!(ext, "jpg" | "jpeg" | "png" | "webp" | "gif")
}

fn discover_sidecars(source: &Path) -> Result<Vec<String>, MediaError> {
    let Some(stem) = source.file_stem().and_then(|s| s.to_str()) else {
        return Ok(Vec::new());
    };
    let Some(parent) = source.parent() else {
        return Ok(Vec::new());
    };
    let prefix = format!("{stem}.").to_lowercase();
    let art_prefix = format!("{stem}-").to_lowercase();
    let mut out = Vec::new();
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy().to_lowercase();
        let dot_match = name
            .strip_prefix(&prefix)
            .is_some_and(|suffix| suffix == "nfo" || is_companion_subtitle_name(&name));
        let art_match = name.strip_prefix(&art_prefix).is_some_and(|suffix| {
            suffix.rsplit_once('.').is_some_and(|(kind, ext)| {
                is_image_ext(ext) && matches!(kind, "thumb" | "fanart" | "poster")
            })
        });
        if (dot_match || art_match) && entry.file_type()?.is_file() {
            out.push(entry.path().to_string_lossy().into_owned());
        }
    }
    Ok(out)
}

fn discover_work_sidecars(work: &Path, deleting: &[&str]) -> Result<Vec<String>, MediaError> {
    let mut sidecars = Vec::new();
    let deleting: HashSet<_> = deleting
        .iter()
        .filter_map(|p| Path::new(p).canonicalize().ok())
        .collect();
    let mut dirs = vec![work.to_path_buf()];
    while let Some(path) = dirs.pop() {
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_lowercase();
            let kind = entry.file_type()?;
            if kind.is_dir() && path == work && is_season_dir_name(&name) {
                dirs.push(entry.path());
            } else if kind.is_dir() || kind.is_symlink() {
                return Ok(Vec::new());
            } else if kind.is_file() {
                if Path::new(&name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e == "strm")
                    || is_supported_video_name(&name)
                {
                    if !deleting.contains(&entry.path().canonicalize()?) {
                        return Ok(Vec::new());
                    }
                } else if is_work_sidecar(&name) {
                    sidecars.push(entry.path().to_string_lossy().into_owned());
                }
            }
        }
    }
    Ok(sidecars)
}

fn is_work_sidecar(name: &str) -> bool {
    matches!(name, "movie.nfo" | "tvshow.nfo" | "season.nfo")
        || name.rsplit_once('.').is_some_and(|(stem, ext)| {
            is_image_ext(ext)
                && (matches!(
                    stem,
                    "poster"
                        | "fanart"
                        | "backdrop"
                        | "thumb"
                        | "clearlogo"
                        | "logo"
                        | "banner"
                        | "landscape"
                        | "folder"
                        | "disc"
                        | "discart"
                        | "clearart"
                        | "keyart"
                ) || stem.starts_with("season")
                    || stem.ends_with("-thumb")
                    || stem.ends_with("-poster")
                    || stem.ends_with("-fanart"))
        })
}

fn is_protected_dir(raw: &Path, canonical: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| {
        raw == root
            || root
                .canonicalize()
                .is_ok_and(|r| canonical == r || r.starts_with(canonical))
    })
}

fn prune_empty_media_dirs_bounded(paths: &[String], local: &LocalFsService, roots: &[PathBuf]) {
    let try_prune = |dir: &Path| {
        fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_dir())
            && local
                .ensure_dir_in_sandbox(&dir.to_string_lossy())
                .is_ok_and(|canonical| {
                    !is_protected_dir(dir, &canonical, roots) && fs::remove_dir(canonical).is_ok()
                })
    };
    prune_empty_media_dirs_with(paths, try_prune);
}

#[cfg(test)]
mod tests {
    use super::*;
    use p115_client::{FsBreadcrumb, FsNode};

    fn sample_file_row() -> MediaDeleteFileRow {
        MediaDeleteFileRow {
            media_file_id: Uuid::now_v7(),
            media_item_id: Uuid::now_v7(),
            episode_id: None,
            library_id: Uuid::now_v7(),
            library_root_path: String::new(),
            library_name: String::new(),
            media_kind: "movie".into(),
            local_or_strm_path: "movie.strm".into(),
            storage_node_id: Some(Uuid::now_v7()),
            account_id: Some(Uuid::now_v7()),
            account_driver_type: None,
            remote_id: Some("800".into()),
            is_zero_byte_share: false,
            share_code: None,
        }
    }

    #[test]
    fn shares_never_create_a_cloud_delete_target() {
        let mut file = sample_file_row();
        file.is_zero_byte_share = true;
        assert!(
            cloud_targets(std::slice::from_ref(&file), &[])
                .unwrap()
                .is_empty()
        );
        file.is_zero_byte_share = false;
        file.share_code = Some("example".into());
        assert!(
            cloud_targets(std::slice::from_ref(&file), &[])
                .unwrap()
                .is_empty()
        );
        file.share_code = None;
        file.remote_id = Some("share:example:800".into());
        assert!(
            cloud_targets(std::slice::from_ref(&file), &[])
                .unwrap()
                .is_empty()
        );
        file.remote_id = Some("800".into());
        assert_eq!(cloud_targets(&[file], &[]).unwrap().len(), 1);
    }

    #[test]
    fn plugin_drives_never_create_a_cloud_delete_target() {
        let mut file = sample_file_row();
        file.account_driver_type = Some(format!("{DRIVE_DRIVER_PREFIX}{}", Uuid::now_v7()));
        assert!(
            cloud_targets(std::slice::from_ref(&file), &[])
                .unwrap()
                .is_empty()
        );
        file.account_driver_type = Some("p115".into());
        file.remote_id = Some(DRIVE_HANDLE_START.to_string());
        assert!(
            cloud_targets(std::slice::from_ref(&file), &[])
                .unwrap()
                .is_empty()
        );
        file.remote_id = Some((DRIVE_HANDLE_START + 42).to_string());
        assert!(
            cloud_targets(std::slice::from_ref(&file), &[])
                .unwrap()
                .is_empty()
        );
        file.remote_id = Some("800".into());
        assert_eq!(cloud_targets(&[file], &[]).unwrap().len(), 1);
    }

    #[test]
    fn cloud_pruning_requires_a_complete_safe_leaf_listing() {
        let mut protected = ProtectedCidSet::from_libraries(&[]);
        let mut page = FsFilePage {
            cid: 3,
            offset: 0,
            limit: 50,
            count: 1,
            path: [(0, "root"), (2, "media"), (3, "movie")]
                .into_iter()
                .map(|(cid, name)| FsBreadcrumb {
                    cid,
                    name: name.into(),
                })
                .collect(),
            items: vec![FsNode {
                id: 7,
                parent_id: 3,
                name: "poster.jpg".into(),
                is_dir: false,
                size_bytes: 42,
                pickcode: None,
                sha1: None,
                mtime: None,
            }],
        };
        let classify = HashSet::new();
        assert!(can_prune_cloud_dir(&protected, 3, &page, &classify, false));
        assert!(!can_prune_cloud_dir(
            &protected,
            3,
            &page,
            &HashSet::from(["movie"]),
            false,
        ));
        for name in ["other.mkv", "other.vtt", "other.iso"] {
            page.items[0].name = name.into();
            assert!(!can_prune_cloud_dir(&protected, 3, &page, &classify, false));
        }
        // Whole-work deletes may recycle folders holding only leftover subtitles, never video/ISO.
        page.items[0].name = "leftover.srt".into();
        assert!(can_prune_cloud_dir(&protected, 3, &page, &classify, true));
        page.items[0].name = "leftover.vtt".into();
        assert!(can_prune_cloud_dir(&protected, 3, &page, &classify, true));
        for name in ["other.mkv", "other.iso"] {
            page.items[0].name = name.into();
            assert!(!can_prune_cloud_dir(&protected, 3, &page, &classify, true));
        }
        page.items[0].name = "poster.jpg".into();
        page.items[0].is_dir = true;
        assert!(!can_prune_cloud_dir(&protected, 3, &page, &classify, false));
        page.items[0].is_dir = false;
        page.count = 2;
        assert!(!can_prune_cloud_dir(&protected, 3, &page, &classify, false));
        page.count = 1;
        protected.insert(3);
        assert!(!can_prune_cloud_dir(&protected, 3, &page, &classify, false));
    }

    #[test]
    fn local_work_sidecars_clean_season_metadata_and_artwork() {
        let root = std::env::temp_dir().join(format!("meridian-delete-local-{}", Uuid::now_v7()));
        let show = root.join("MyShow");
        let season = show.join("Season 01");
        fs::create_dir_all(&season).unwrap();
        let ep = season.join("MyShow.S01E01.mkv");
        let ep_thumb = season.join("MyShow.S01E01-thumb.jpg");
        let ep_sub = season.join("MyShow.S01E01.zh-CN.sup");
        let season_nfo = season.join("season.nfo");
        let season_poster = season.join("poster.jpg");
        let show_nfo = show.join("tvshow.nfo");
        let show_logo = show.join("clearlogo.png");
        for path in [
            &ep,
            &ep_thumb,
            &ep_sub,
            &season_nfo,
            &season_poster,
            &show_nfo,
            &show_logo,
        ] {
            fs::write(path, b"fixture").unwrap();
        }
        let ep_sidecars: BTreeSet<_> = discover_sidecars(&ep).unwrap().into_iter().collect();
        assert_eq!(
            ep_sidecars,
            BTreeSet::from([
                ep_thumb.to_string_lossy().into_owned(),
                ep_sub.to_string_lossy().into_owned(),
            ])
        );
        let work_sidecars: BTreeSet<_> = discover_work_sidecars(&show, &[ep.to_str().unwrap()])
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(
            work_sidecars,
            BTreeSet::from([
                ep_thumb.to_string_lossy().into_owned(),
                season_nfo.to_string_lossy().into_owned(),
                season_poster.to_string_lossy().into_owned(),
                show_nfo.to_string_lossy().into_owned(),
                show_logo.to_string_lossy().into_owned(),
            ])
        );
        let canon_root = root.canonicalize().unwrap();
        let canon_show = show.canonicalize().unwrap();
        assert!(work_inside_allowed_root(
            &canon_show,
            false,
            None,
            std::slice::from_ref(&canon_root),
        ));
        assert!(!work_inside_allowed_root(
            &canon_root,
            false,
            None,
            std::slice::from_ref(&canon_root),
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn work_sidecars_are_retained_for_another_video_and_roots_are_retained() {
        let root = std::env::temp_dir().join(format!("meridian-delete-{}", Uuid::now_v7()));
        let show = root.join("show");
        let season = show.join("Season 01");
        fs::create_dir_all(&season).unwrap();
        let primary = season.join("a.strm");
        let other = season.join("b.strm");
        let srt = season.join("a.zh.srt");
        let unrelated = season.join("b.srt");
        let poster = show.join("poster.jpg");
        for path in [&primary, &other, &srt, &unrelated, &poster] {
            fs::write(path, b"fixture").unwrap();
        }
        assert_eq!(
            discover_sidecars(&primary).unwrap(),
            [srt.to_string_lossy()]
        );
        assert!(
            discover_work_sidecars(&show, &[primary.to_str().unwrap()])
                .unwrap()
                .is_empty()
        );
        fs::remove_file(&other).unwrap();
        assert_eq!(
            discover_work_sidecars(&show, &[primary.to_str().unwrap()]).unwrap(),
            [poster.to_string_lossy()]
        );
        for path in [&primary, &srt, &unrelated, &poster] {
            fs::remove_file(path).unwrap();
        }
        let local = LocalFsService::new(vec![root.clone()]);
        #[cfg(unix)]
        {
            let alias = root.join("alias");
            std::os::unix::fs::symlink(&season, &alias).unwrap();
            prune_empty_media_dirs_bounded(
                &[alias.join("file").to_string_lossy().into_owned()],
                &local,
                std::slice::from_ref(&root),
            );
            assert!(season.is_dir());
        }
        prune_empty_media_dirs_bounded(
            &[primary.to_string_lossy().into_owned()],
            &local,
            &[root.clone(), show.clone()],
        );
        assert!(!season.exists() && show.is_dir() && root.is_dir());
        fs::remove_dir_all(root).unwrap();
    }
}
