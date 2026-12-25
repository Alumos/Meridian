//! Sandboxed local filesystem browser and CRUD service for Docker/NAS mounted volumes.

use std::cmp::Ordering;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::error::StorageError;
use crate::types::{
    FsBreadcrumb, FsEntry, FsListPage, FsSourceType, LocalRootInfo, extension_for_name,
    validate_entry_name,
};

#[derive(Debug, Clone)]
struct RootSpec {
    id: String,
    label: String,
    description: String,
    configured_path: PathBuf,
}

#[derive(Debug, Clone)]
struct CanonicalRoot {
    spec: RootSpec,
    canonical: PathBuf,
}

/// Manages local mounted host/container volumes strictly within configured sandbox roots.
#[derive(Debug, Clone)]
pub struct LocalFsService {
    roots: Vec<RootSpec>,
}

impl LocalFsService {
    /// Initializes the local FS service from configured mount directories (`MERIDIAN_LOCAL_ROOTS`).
    ///
    /// Relative development mount directories (`./data/mounts/*`) are created automatically if absent.
    #[must_use]
    pub fn new(configured_roots: Vec<PathBuf>) -> Self {
        let mut seen = Vec::with_capacity(configured_roots.len());
        for path in configured_roots {
            if path.is_relative() {
                let _ = fs::create_dir_all(&path);
            }
            if !seen.iter().any(|existing: &PathBuf| existing == &path) {
                seen.push(path);
            }
        }

        let roots = seen
            .into_iter()
            .enumerate()
            .map(|(idx, configured_path)| describe_root(idx, configured_path))
            .collect();

        Self { roots }
    }

    /// Returns availability and writability status for all configured local mount roots.
    #[must_use]
    pub fn list_roots(&self) -> Vec<LocalRootInfo> {
        self.roots
            .iter()
            .map(|root| {
                let canonical = fs::canonicalize(&root.configured_path).ok();
                let exists = canonical.as_ref().is_some_and(|p| p.is_dir());
                let writable = canonical.as_ref().is_some_and(|p| is_dir_writable(p));
                let display_path = canonical.as_ref().map_or_else(
                    || root.configured_path.display().to_string(),
                    |p| p.display().to_string(),
                );
                LocalRootInfo {
                    id: root.id.clone(),
                    label: root.label.clone(),
                    path: display_path,
                    description: root.description.clone(),
                    exists,
                    writable,
                }
            })
            .collect()
    }

    /// Validates that a user-configured directory path remains inside a configured sandbox root.
    pub fn ensure_dir_in_sandbox(&self, raw: &str) -> Result<PathBuf, StorageError> {
        let (trimmed, candidate, canon_roots) =
            self.validate_sandbox_input(raw, "目录路径不能为空")?;

        if candidate.exists() {
            let canonical = fs::canonicalize(&candidate)?;
            if !canonical.is_dir() {
                return Err(StorageError::InvalidPath(format!("{trimmed} 不是一个目录")));
            }
            find_containing_root(&canonical, &canon_roots)?;
            return Ok(canonical);
        }

        let abs_candidate = if candidate.is_absolute() {
            candidate
        } else {
            std::env::current_dir()?.join(candidate)
        };

        let mut remaining_tail: Vec<std::ffi::OsString> = Vec::new();
        let mut cursor = abs_candidate.as_path();
        while !cursor.exists() {
            let name = cursor
                .file_name()
                .ok_or(StorageError::PathOutsideSandbox)?
                .to_owned();
            remaining_tail.push(name);
            cursor = cursor.parent().ok_or(StorageError::PathOutsideSandbox)?;
        }

        let canon_ancestor = fs::canonicalize(cursor)?;
        if !canon_ancestor.is_dir() {
            return Err(StorageError::InvalidPath(format!(
                "{trimmed} 的上级路径不是目录"
            )));
        }
        find_containing_root(&canon_ancestor, &canon_roots)?;

        let mut resolved = canon_ancestor;
        for part in remaining_tail.into_iter().rev() {
            resolved.push(part);
        }
        Ok(resolved)
    }

    /// Validates that `raw` resolves to an existing regular file strictly inside a configured root.
    pub fn ensure_file_in_sandbox(&self, raw: &str) -> Result<PathBuf, StorageError> {
        let (trimmed, candidate, canon_roots) =
            self.validate_sandbox_input(raw, "文件路径不能为空")?;

        let canonical = fs::canonicalize(&candidate).map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                StorageError::NotFound(format!("本地媒体文件不存在：{trimmed}"))
            } else {
                StorageError::Io(err)
            }
        })?;
        if !canonical.is_file() {
            return Err(StorageError::InvalidPath(format!("{trimmed} 不是普通文件")));
        }
        find_containing_root(&canonical, &canon_roots)?;
        Ok(canonical)
    }

    /// Lists entries inside a sandboxed directory with pagination, optional folder-only filter,
    /// and case-insensitive substring filter.
    pub fn list_dir(
        &self,
        raw_path: Option<&str>,
        page: u64,
        page_size: u32,
        dirs_only: bool,
        query: Option<&str>,
    ) -> Result<FsListPage, StorageError> {
        let canon_roots = self.canonical_roots();
        if canon_roots.is_empty() {
            return Err(StorageError::NotFound(
                "未检测到可用本地挂载目录，请检查 Docker 挂载或 MERIDIAN_LOCAL_ROOTS".to_owned(),
            ));
        }

        let requested = raw_path.map(str::trim).filter(|s| !s.is_empty());
        let (target_dir, root_idx) = if let Some(path) = requested {
            let (canon, idx) = resolve_existing_in_roots(path, &canon_roots)?;
            if !canon.is_dir() {
                return Err(StorageError::InvalidPath(format!("{path} 不是目录")));
            }
            (canon, idx)
        } else {
            (canon_roots[0].canonical.clone(), 0)
        };

        let root = &canon_roots[root_idx];
        let query_lower = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let parent_str = target_dir.to_string_lossy().into_owned();
        let mut collected = collect_directory_entries(
            &target_dir,
            &parent_str,
            &canon_roots,
            dirs_only,
            query_lower.as_deref(),
        )?;

        collected.sort_by(compare_entries);

        let safe_page = page.max(1);
        let safe_size = page_size.clamp(1, 200);
        let total = u64::try_from(collected.len()).unwrap_or(u64::MAX);
        let offset = usize::try_from(
            safe_page
                .saturating_sub(1)
                .saturating_mul(u64::from(safe_size)),
        )
        .unwrap_or(usize::MAX);
        let items = if offset >= collected.len() {
            Vec::new()
        } else {
            collected
                .into_iter()
                .skip(offset)
                .take(safe_size as usize)
                .collect()
        };

        let breadcrumbs = build_breadcrumbs(root, &target_dir);
        let parent_path = if target_dir == root.canonical {
            None
        } else {
            target_dir
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
        };

        Ok(FsListPage {
            source_type: FsSourceType::Local,
            account_id: None,
            current_path: parent_str,
            parent_path,
            breadcrumbs,
            page: safe_page,
            page_size: safe_size,
            total,
            items,
        })
    }

    /// Creates a new subdirectory inside `parent_path`.
    pub fn mkdir(&self, parent_path: &str, name: &str) -> Result<FsEntry, StorageError> {
        let clean_name = validate_entry_name(name)?;
        let canon_roots = self.canonical_roots();
        let (parent, _) = resolve_existing_in_roots(parent_path, &canon_roots)?;
        if !parent.is_dir() {
            return Err(StorageError::InvalidPath(format!("{parent_path} 不是目录")));
        }

        let target = parent.join(clean_name);
        if target.exists() {
            return Err(StorageError::AlreadyExists(target.display().to_string()));
        }

        fs::create_dir(&target)?;
        let canonical_target = fs::canonicalize(&target)?;
        let meta = fs::metadata(&canonical_target)?;
        let mtime_epoch = mtime_epoch(&meta);
        let path_str = canonical_target.to_string_lossy().into_owned();

        Ok(FsEntry {
            id: path_str.clone(),
            parent_id: parent.to_string_lossy().into_owned(),
            name: clean_name.to_owned(),
            path: path_str,
            is_dir: true,
            size_bytes: 0,
            mtime_epoch,
            extension: None,
            pickcode: None,
            sha1: None,
        })
    }

    /// Renames a file or directory within its current parent directory.
    pub fn rename(&self, target_path: &str, new_name: &str) -> Result<(), StorageError> {
        let clean_name = validate_entry_name(new_name)?;
        let canon_roots = self.canonical_roots();
        let (source, _) = resolve_existing_in_roots(target_path, &canon_roots)?;
        ensure_not_root(&source, &canon_roots)?;

        let parent = source
            .parent()
            .ok_or_else(|| StorageError::InvalidPath("无法解析父目录".to_owned()))?;
        let destination = parent.join(clean_name);
        if destination == source {
            return Ok(());
        }
        if destination.exists() {
            return Err(StorageError::AlreadyExists(
                destination.display().to_string(),
            ));
        }

        fs::rename(&source, &destination)?;
        Ok(())
    }

    /// Moves files/directories into `target_dir` inside configured sandbox roots, automatically
    /// falling back to copy-then-delete when crossing mount points (`EXDEV`).
    pub fn move_items(&self, paths: &[String], target_dir: &str) -> Result<usize, StorageError> {
        if paths.is_empty() {
            return Ok(0);
        }
        let canon_roots = self.canonical_roots();
        let resolved_sources = resolve_transfer_pairs(paths, target_dir, &canon_roots, "移动")?;

        let mut moved = 0_usize;
        for (source, dest) in resolved_sources {
            match fs::rename(&source, &dest) {
                Ok(()) => moved += 1,
                Err(err) if is_cross_device_error(&err) => {
                    copy_recursively(&source, &dest, &canon_roots)?;
                    remove_path(&source)?;
                    moved += 1;
                }
                Err(err) => return Err(StorageError::Io(err)),
            }
        }
        Ok(moved)
    }

    /// Copies files/directories into `target_dir` inside configured sandbox roots.
    pub fn copy_items(&self, paths: &[String], target_dir: &str) -> Result<usize, StorageError> {
        if paths.is_empty() {
            return Ok(0);
        }
        let canon_roots = self.canonical_roots();
        let resolved_sources = resolve_transfer_pairs(paths, target_dir, &canon_roots, "复制")?;

        let mut copied = 0_usize;
        for (source, dest) in resolved_sources {
            copy_recursively(&source, &dest, &canon_roots)?;
            copied += 1;
        }
        Ok(copied)
    }

    /// Permanently deletes sandboxed files or directories (never configured roots).
    pub fn delete_items(&self, paths: &[String]) -> Result<usize, StorageError> {
        if paths.is_empty() {
            return Ok(0);
        }
        let canon_roots = self.canonical_roots();
        let mut targets = Vec::with_capacity(paths.len());
        for raw in paths {
            let (source, _) = resolve_existing_in_roots(raw, &canon_roots)?;
            ensure_not_root(&source, &canon_roots)?;
            targets.push(source);
        }

        let mut deleted = 0_usize;
        for target in targets {
            remove_path(&target)?;
            deleted += 1;
        }
        Ok(deleted)
    }

    /// Checks a delete target without following a final symlink or accepting a directory.
    pub fn check_regular_file_deletable(&self, raw: &str) -> Result<bool, StorageError> {
        Ok(self.resolve_regular_file(raw)?.is_some())
    }

    /// Removes only a regular file inside the sandbox. An already absent file is a no-op.
    pub fn delete_regular_file(&self, raw: &str) -> Result<bool, StorageError> {
        let Some(path) = self.resolve_regular_file(raw)? else {
            return Ok(false);
        };
        match fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    fn resolve_regular_file(&self, raw: &str) -> Result<Option<PathBuf>, StorageError> {
        let path = Path::new(raw.trim());
        if path.components().any(|part| part == Component::ParentDir) {
            return Err(StorageError::PathOutsideSandbox);
        }
        let name = path
            .file_name()
            .and_then(|part| part.to_str())
            .ok_or_else(|| StorageError::InvalidPath("路径缺少文件名".to_owned()))?;
        validate_entry_name(name)?;
        let parent = path
            .parent()
            .filter(|part| !part.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let parent = self.ensure_dir_in_sandbox(&parent.to_string_lossy())?;
        let target = parent.join(name);
        ensure_not_root(&target, &self.canonical_roots())?;
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_file() => Ok(Some(target)),
            Ok(_) => Err(StorageError::InvalidPath(
                "目标不是普通文件，拒绝删除目录或符号链接".to_owned(),
            )),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Writes `content` to `target_file` inside configured sandbox roots atomically via a temporary
    /// file, skipping disk writes altogether when existing bytes already match (preserving `mtime`).
    pub fn atomic_write_if_changed(
        &self,
        target_file: &Path,
        content: &[u8],
    ) -> Result<bool, StorageError> {
        let (resolved_parent, final_path) = self.prepare_target_file(target_file)?;
        if final_path.exists()
            && let Ok(existing) = fs::read(&final_path)
            && existing == content
        {
            return Ok(false);
        }

        let tmp_path = resolved_parent.join(format!(".meridian-{}.tmp", uuid::Uuid::now_v7()));
        fs::write(&tmp_path, content)?;
        if let Err(err) = fs::rename(&tmp_path, &final_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(StorageError::Io(err));
        }
        Ok(true)
    }

    /// Hardlinks `source_file` into `target_file` within authorized sandbox roots, optionally
    /// falling back to copy when crossing mount devices (`EXDEV`).
    pub fn hardlink_or_copy_file(
        &self,
        source_file: &Path,
        target_file: &Path,
        allow_copy_fallback: bool,
    ) -> Result<&'static str, StorageError> {
        let canon_roots = self.canonical_roots();
        let source_str = source_file.to_string_lossy();
        let (canon_src, _) = resolve_existing_in_roots(&source_str, &canon_roots)?;
        if canon_src.is_dir() {
            return Err(StorageError::InvalidPath("不能对目录创建硬链接".to_owned()));
        }

        let (resolved_parent, final_path) = self.prepare_target_file(target_file)?;
        if final_path.exists() {
            return Err(StorageError::AlreadyExists(
                final_path.display().to_string(),
            ));
        }

        match fs::hard_link(&canon_src, &final_path) {
            Ok(()) => Ok("hardlink"),
            Err(err) if allow_copy_fallback && is_cross_device_error(&err) => {
                let tmp_path =
                    resolved_parent.join(format!(".meridian-{}.tmp", uuid::Uuid::now_v7()));
                if let Err(copy_err) = fs::copy(&canon_src, &tmp_path) {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(StorageError::Io(copy_err));
                }
                if let Err(ren_err) = fs::rename(&tmp_path, &final_path) {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(StorageError::Io(ren_err));
                }
                Ok("copy")
            }
            Err(err) => Err(StorageError::Io(err)),
        }
    }

    fn validate_sandbox_input<'a>(
        &self,
        raw: &'a str,
        empty_msg: &str,
    ) -> Result<(&'a str, PathBuf, Vec<CanonicalRoot>), StorageError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(StorageError::InvalidPath(empty_msg.to_owned()));
        }
        let candidate = PathBuf::from(trimmed);
        if candidate
            .components()
            .any(|comp| matches!(comp, Component::ParentDir))
        {
            return Err(StorageError::PathOutsideSandbox);
        }
        let canon_roots = self.canonical_roots();
        if canon_roots.is_empty() {
            return Err(StorageError::NotFound(
                "当前没有任何已就绪的本地挂载根目录".to_owned(),
            ));
        }
        Ok((trimmed, candidate, canon_roots))
    }

    fn prepare_target_file(&self, target_file: &Path) -> Result<(PathBuf, PathBuf), StorageError> {
        let file_name = target_file
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| StorageError::InvalidPath("目标文件路径缺少文件名".to_owned()))?;
        validate_entry_name(file_name)?;
        let parent = target_file
            .parent()
            .ok_or_else(|| StorageError::InvalidPath("目标文件路径缺少父目录".to_owned()))?;
        let resolved_parent = self.ensure_dir_in_sandbox(&parent.to_string_lossy())?;
        fs::create_dir_all(&resolved_parent)?;
        let final_path = resolved_parent.join(file_name);
        Ok((resolved_parent, final_path))
    }

    fn canonical_roots(&self) -> Vec<CanonicalRoot> {
        self.roots
            .iter()
            .filter_map(|spec| {
                fs::canonicalize(&spec.configured_path)
                    .ok()
                    .filter(|p| p.is_dir())
                    .map(|canonical| CanonicalRoot {
                        spec: spec.clone(),
                        canonical,
                    })
            })
            .collect()
    }
}

fn resolve_transfer_pairs(
    paths: &[String],
    target_dir: &str,
    canon_roots: &[CanonicalRoot],
    verb: &str,
) -> Result<Vec<(PathBuf, PathBuf)>, StorageError> {
    let (dest_dir, _) = resolve_existing_in_roots(target_dir, canon_roots)?;
    if !dest_dir.is_dir() {
        return Err(StorageError::InvalidPath(format!(
            "{target_dir} 不是有效目标目录"
        )));
    }
    let mut resolved = Vec::with_capacity(paths.len());
    for raw in paths {
        let (source, _) = resolve_existing_in_roots(raw, canon_roots)?;
        ensure_not_root(&source, canon_roots)?;
        let name = source
            .file_name()
            .ok_or_else(|| StorageError::InvalidPath(raw.clone()))?;
        if source.is_dir() && dest_dir.starts_with(&source) {
            return Err(StorageError::InvalidPath(format!(
                "不能将目录 {} {verb}到其自身或子目录中",
                source.display()
            )));
        }
        let dest = dest_dir.join(name);
        if dest.exists() {
            return Err(StorageError::AlreadyExists(dest.display().to_string()));
        }
        resolved.push((source, dest));
    }
    Ok(resolved)
}

fn mtime_epoch(meta: &fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .and_then(|dur| i64::try_from(dur.as_secs()).ok())
}

fn describe_root(idx: usize, configured_path: PathBuf) -> RootSpec {
    let tail = configured_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    match tail.as_str() {
        "cache" => RootSpec {
            id: "cache".to_owned(),
            label: "图片与元数据缓存盘".to_owned(),
            description: "用于存放去重海报墙图片与元数据缓存".to_owned(),
            configured_path,
        },
        "strm" => RootSpec {
            id: "strm".to_owned(),
            label: "STRM 存放目录".to_owned(),
            description: "存放整理生成的 .strm 播放文件与元数据".to_owned(),
            configured_path,
        },
        "media" => RootSpec {
            id: "media".to_owned(),
            label: "本地直存媒体盘".to_owned(),
            description: "用于硬链接整理或本地直存媒体文件".to_owned(),
            configured_path,
        },
        _ => {
            let fallback_label = configured_path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .map_or_else(|| format!("挂载目录 {}", idx + 1), str::to_owned);
            RootSpec {
                id: format!("root-{}", idx + 1),
                label: fallback_label,
                description: "已授权本地挂载目录".to_owned(),
                configured_path,
            }
        }
    }
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".mrd_write_probe_{}", uuid::Uuid::now_v7()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(probe);
            true
        }
        Err(_) => false,
    }
}

fn resolve_existing_in_roots(
    raw: &str,
    roots: &[CanonicalRoot],
) -> Result<(PathBuf, usize), StorageError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StorageError::InvalidPath("路径不能为空".to_owned()));
    }
    let candidate = Path::new(trimmed);
    let canonical = match fs::canonicalize(candidate) {
        Ok(p) => p,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(StorageError::NotFound(trimmed.to_owned()));
        }
        Err(err) => return Err(StorageError::Io(err)),
    };

    let root_idx = find_containing_root(&canonical, roots)?;
    Ok((canonical, root_idx))
}

fn find_containing_root(path: &Path, roots: &[CanonicalRoot]) -> Result<usize, StorageError> {
    roots
        .iter()
        .position(|root| path.starts_with(&root.canonical))
        .ok_or(StorageError::PathOutsideSandbox)
}

fn is_inside_roots(path: &Path, roots: &[CanonicalRoot]) -> bool {
    roots.iter().any(|root| path.starts_with(&root.canonical))
}

fn ensure_not_root(canonical: &Path, roots: &[CanonicalRoot]) -> Result<(), StorageError> {
    if roots.iter().any(|root| root.canonical == canonical) {
        return Err(StorageError::ProtectedRoot);
    }
    Ok(())
}

fn collect_directory_entries(
    target_dir: &Path,
    parent_str: &str,
    canon_roots: &[CanonicalRoot],
    dirs_only: bool,
    query_lower: Option<&str>,
) -> Result<Vec<FsEntry>, StorageError> {
    let mut collected = Vec::new();
    for dir_entry in fs::read_dir(target_dir)? {
        let entry = dir_entry?;
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let entry_path = entry.path();
        let symlink_meta = fs::symlink_metadata(&entry_path)?;
        if symlink_meta.file_type().is_symlink()
            && fs::canonicalize(&entry_path).map_or(true, |p| !is_inside_roots(&p, canon_roots))
        {
            // Hide symlinks pointing outside the authorized sandbox.
            continue;
        }

        let meta = fs::metadata(&entry_path).unwrap_or(symlink_meta);
        let is_dir = meta.is_dir();
        if dirs_only && !is_dir {
            continue;
        }
        if let Some(q) = query_lower
            && !file_name.to_lowercase().contains(q)
        {
            continue;
        }

        let mtime_epoch = mtime_epoch(&meta);
        let size_bytes = if is_dir { 0 } else { meta.len() };
        let entry_path_str = entry_path.to_string_lossy().into_owned();

        collected.push(FsEntry {
            id: entry_path_str.clone(),
            parent_id: parent_str.to_owned(),
            extension: extension_for_name(&file_name, is_dir),
            name: file_name,
            path: entry_path_str,
            is_dir,
            size_bytes,
            mtime_epoch,
            pickcode: None,
            sha1: None,
        });
    }
    Ok(collected)
}

fn compare_entries(a: &FsEntry, b: &FsEntry) -> Ordering {
    b.is_dir
        .cmp(&a.is_dir)
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.name.cmp(&b.name))
}

fn build_breadcrumbs(root: &CanonicalRoot, target_dir: &Path) -> Vec<FsBreadcrumb> {
    let root_path_str = root.canonical.to_string_lossy().into_owned();
    let mut crumbs = vec![FsBreadcrumb {
        id: root_path_str.clone(),
        name: root.spec.label.clone(),
        path: root_path_str,
    }];

    if let Ok(rel) = target_dir.strip_prefix(&root.canonical) {
        let mut accum = root.canonical.clone();
        for comp in rel.components() {
            if let Component::Normal(seg) = comp {
                accum.push(seg);
                let seg_str = accum.to_string_lossy().into_owned();
                crumbs.push(FsBreadcrumb {
                    id: seg_str.clone(),
                    name: seg.to_string_lossy().into_owned(),
                    path: seg_str,
                });
            }
        }
    }
    crumbs
}

fn is_cross_device_error(err: &std::io::Error) -> bool {
    err.kind() == ErrorKind::CrossesDevices || err.raw_os_error() == Some(18)
}

fn copy_recursively(
    source: &Path,
    dest: &Path,
    roots: &[CanonicalRoot],
) -> Result<(), StorageError> {
    let symlink_meta = fs::symlink_metadata(source)?;
    if symlink_meta.file_type().is_symlink() {
        let target = fs::canonicalize(source)?;
        if !is_inside_roots(&target, roots) {
            return Err(StorageError::PathOutsideSandbox);
        }
    }

    if source.is_dir() {
        fs::create_dir(dest)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            let child_src = entry.path();
            let child_dest = dest.join(entry.file_name());
            copy_recursively(&child_src, &child_dest, roots)?;
        }
    } else {
        fs::copy(source, dest)?;
    }
    Ok(())
}

fn remove_path(target: &Path) -> Result<(), StorageError> {
    let meta = fs::symlink_metadata(target)?;
    if meta.is_dir() {
        fs::remove_dir_all(target)?;
    } else {
        fs::remove_file(target)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempTestDir {
        path: PathBuf,
    }

    impl TempTestDir {
        fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::now_v7()));
            fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn file_only_delete_never_removes_a_directory_or_follows_a_symlink() {
        let base = TempTestDir::new("meridian-file-only-delete");
        let root = base.path.join("media");
        let folder = root.join("film");
        fs::create_dir_all(&folder).unwrap();
        let body = folder.join("movie.mkv");
        let outside = base.path.join("outside.mkv");
        fs::write(&body, b"body").unwrap();
        fs::write(&outside, b"outside").unwrap();
        let fs = LocalFsService::new(vec![root.clone()]);
        assert!(fs.delete_regular_file(folder.to_str().unwrap()).is_err());
        assert!(fs.delete_regular_file(outside.to_str().unwrap()).is_err());
        assert!(
            fs.delete_regular_file(root.join("film/../film/movie.mkv").to_str().unwrap())
                .is_err()
        );
        #[cfg(unix)]
        {
            let link = folder.join("linked.mkv");
            std::os::unix::fs::symlink(&body, &link).unwrap();
            assert!(fs.delete_regular_file(link.to_str().unwrap()).is_err());
        }
        assert!(
            fs.check_regular_file_deletable(body.to_str().unwrap())
                .unwrap()
        );
        assert!(fs.delete_regular_file(body.to_str().unwrap()).unwrap());
        assert!(!fs.delete_regular_file(body.to_str().unwrap()).unwrap());
        assert!(outside.exists() && folder.is_dir());
    }

    #[test]
    fn local_fs_crud_pagination_and_sandbox_guards_work() {
        let base = TempTestDir::new("meridian-localfs");
        let root_media = base.path.join("media");
        let root_strm = base.path.join("strm");
        let outside = base.path.join("outside_secret");
        fs::create_dir_all(&root_media).expect("root media");
        fs::create_dir_all(&root_strm).expect("root strm");
        fs::create_dir_all(&outside).expect("outside dir");
        fs::write(outside.join("secret.txt"), b"top-secret").expect("secret file");

        let svc = LocalFsService::new(vec![root_media.clone(), root_strm.clone()]);
        let roots = svc.list_roots();
        assert_eq!(roots.len(), 2);
        assert!(roots[0].exists && roots[0].writable);

        let root_str = roots[0].path.clone();
        let created = svc.mkdir(&root_str, "Movies").expect("mkdir Movies");
        svc.mkdir(&root_str, "Series").expect("mkdir Series");
        svc.mkdir(&root_str, "Anime").expect("mkdir Anime");
        fs::write(Path::new(&created.path).join("Inception.mkv"), b"12345").expect("write movie");

        // Pagination & dirs_only & query
        let page1 = svc
            .list_dir(Some(&root_str), 1, 2, false, None)
            .expect("list page 1");
        assert_eq!(page1.total, 3);
        assert_eq!(page1.items.len(), 2);
        assert!(page1.items.iter().all(|item| item.is_dir));

        let movie_dir_page = svc
            .list_dir(Some(&created.path), 1, 10, false, None)
            .expect("list Movies");
        assert_eq!(movie_dir_page.breadcrumbs.len(), 2);
        assert_eq!(movie_dir_page.items.len(), 1);
        assert_eq!(movie_dir_page.items[0].extension.as_deref(), Some("mkv"));

        let dirs_only_page = svc
            .list_dir(Some(&created.path), 1, 10, true, None)
            .expect("dirs_only");
        assert_eq!(dirs_only_page.total, 0);

        let filtered = svc
            .list_dir(Some(&root_str), 1, 10, false, Some("ser"))
            .expect("query filter");
        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.items[0].name, "Series");

        // Copy & Move & Rename across sandboxed paths
        let strm_str = roots[1].path.clone();
        let copied = svc
            .copy_items(std::slice::from_ref(&created.path), &strm_str)
            .expect("copy Movies into strm");
        assert_eq!(copied, 1);
        let copied_dir = Path::new(&strm_str).join("Movies");
        assert!(copied_dir.join("Inception.mkv").exists());

        svc.rename(&copied_dir.display().to_string(), "Movies_Backup")
            .expect("rename Movies_Backup");
        let renamed_dir = Path::new(&strm_str).join("Movies_Backup");
        assert!(renamed_dir.exists());

        // Cycle protection: cannot copy/move dir into itself or child
        assert!(matches!(
            svc.copy_items(std::slice::from_ref(&created.path), &created.path),
            Err(StorageError::InvalidPath(_))
        ));

        let moved = svc
            .move_items(&[renamed_dir.display().to_string()], &created.path)
            .expect("move into Movies");
        assert_eq!(moved, 1);
        assert!(Path::new(&created.path).join("Movies_Backup").exists());

        // Traversal / sandbox / root protection checks
        let escape_attempt = format!("{}/../outside_secret", root_media.display());
        assert!(matches!(
            svc.list_dir(Some(&escape_attempt), 1, 10, false, None),
            Err(StorageError::PathOutsideSandbox)
        ));
        assert!(matches!(
            svc.ensure_dir_in_sandbox(&escape_attempt),
            Err(StorageError::PathOutsideSandbox)
        ));
        assert!(matches!(
            svc.delete_items(std::slice::from_ref(&root_str)),
            Err(StorageError::ProtectedRoot)
        ));
        assert!(matches!(
            svc.rename(&root_str, "hacked"),
            Err(StorageError::ProtectedRoot)
        ));

        // Delete item cleanly
        let del = svc
            .delete_items(&[created.path])
            .expect("delete Movies tree");
        assert_eq!(del, 1);
    }

    #[test]
    fn atomic_write_if_changed_preserves_mtime_when_bytes_match() {
        let base = TempTestDir::new("meridian-atomic-strm");
        let strm_root = base.path.join("strm");
        let media_root = base.path.join("media");
        fs::create_dir_all(&strm_root).expect("strm root");
        fs::create_dir_all(&media_root).expect("media root");

        let svc = LocalFsService::new(vec![strm_root.clone(), media_root.clone()]);
        let strm_file = strm_root.join("Movies").join("Demo (2024).strm");

        let wrote_first = svc
            .atomic_write_if_changed(&strm_file, b"http://127.0.0.1:8080/play/abc")
            .expect("initial write");
        assert!(wrote_first);
        let first_mtime = fs::metadata(&strm_file)
            .expect("meta1")
            .modified()
            .expect("mtime1");

        std::thread::sleep(std::time::Duration::from_millis(20));
        let wrote_same = svc
            .atomic_write_if_changed(&strm_file, b"http://127.0.0.1:8080/play/abc")
            .expect("unchanged write");
        assert!(!wrote_same);
        let second_mtime = fs::metadata(&strm_file)
            .expect("meta2")
            .modified()
            .expect("mtime2");
        assert_eq!(first_mtime, second_mtime);

        let wrote_changed = svc
            .atomic_write_if_changed(&strm_file, b"http://127.0.0.1:8080/play/xyz")
            .expect("changed write");
        assert!(wrote_changed);
        assert_eq!(
            fs::read(&strm_file).expect("read back"),
            b"http://127.0.0.1:8080/play/xyz"
        );

        let outside = base.path.join("outside.strm");
        assert!(matches!(
            svc.atomic_write_if_changed(&outside, b"nope"),
            Err(StorageError::PathOutsideSandbox)
        ));

        let src_video = media_root.join("Inception.mkv");
        fs::write(&src_video, b"video-bytes").expect("write source");
        assert!(
            svc.ensure_file_in_sandbox(&src_video.display().to_string())
                .is_ok()
        );
        let outside_video = base.path.join("secret.mkv");
        fs::write(&outside_video, b"nope").expect("write outside");
        assert!(matches!(
            svc.ensure_file_in_sandbox(&outside_video.display().to_string()),
            Err(StorageError::PathOutsideSandbox)
        ));
        let traversal_video = format!("{}/../secret.mkv", media_root.display());
        assert!(matches!(
            svc.ensure_file_in_sandbox(&traversal_video),
            Err(StorageError::PathOutsideSandbox)
        ));

        let link_dest = media_root.join("Organized").join("Inception.mkv");
        let mode = svc
            .hardlink_or_copy_file(&src_video, &link_dest, true)
            .expect("hardlink");
        assert_eq!(mode, "hardlink");
        assert_eq!(fs::read(&link_dest).expect("read link"), b"video-bytes");
    }
}
