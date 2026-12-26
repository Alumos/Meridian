//! Subtitle text (`FR-05`), kept as UTF-8 files `<data_dir>/subtitles/<media file>/<subtitle>.<format>`
//! and copied beside `.strm` files for media servers that scan that folder themselves.
//!
//! Text is fetched on first use, unless downloading is turned on or the subtitle download is
//! run. The database never receives text: `media_subtitles.content` only holds what older
//! versions put there, and where it is set it wins over the file until it is moved.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use meridian_db::{
    DbError, GeneratedSubtitle, MediaSubtitleRecord, OrganizeRepo, PlayableFileInfo, PlaybackRepo,
    SubtitleRepo, parse_share_node_file_id,
};
use serde::Serialize;
use time::OffsetDateTime;
use tokio::sync::watch;
use uuid::Uuid;

use crate::error::MediaError;
use crate::organizer::{MediaPipelineService, TaskProgress};
use crate::scanner::stop_requested;
use crate::subtitle::{MAX_SUBTITLE_FETCH_BYTES, decode_subtitle_bytes, export_file_names};

const SUBTITLE_FETCH_UA: &str = "Meridian-Subtitle/1.0";

/// Pause after each subtitle fetched ahead of use, leaving the account's request budget to
/// organizing and playback.
const DOWNLOAD_PAUSE: Duration = Duration::from_secs(2);
/// Failures in a row after which the download gives up: the drive is unreachable or refusing.
const MAX_FAILURES_IN_A_ROW: usize = 5;
/// Failures listed in the report.
const MAX_LISTED_FAILURES: usize = 50;

/// What [`MediaPipelineService::store_subtitles_locally`] did.
#[derive(Debug, Default, Serialize)]
pub struct SubtitleDownloadReport {
    /// Texts moved from the database into files.
    pub moved: usize,
    pub downloaded: usize,
    /// Subtitles still only in a share: they are fetched when used.
    pub shares_skipped: usize,
    pub failed_count: usize,
    pub failed: Vec<String>,
    /// Gave up early; running it again goes on where it stopped.
    pub gave_up: bool,
}

impl SubtitleDownloadReport {
    fn fail(&mut self, message: String) {
        self.failed_count += 1;
        if self.failed.len() < MAX_LISTED_FAILURES {
            self.failed.push(message);
        }
    }
}

/// Why a subtitle's text could not be read.
#[derive(Debug)]
pub enum SubtitleTextError {
    Db(DbError),
    /// The storage fetch failed; user-facing text.
    Fetch(String),
}

impl std::fmt::Display for SubtitleTextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(err) => write!(f, "{err}"),
            Self::Fetch(reason) => f.write_str(reason),
        }
    }
}

/// Whether a sidecar's text can be read at all: cached, local, or with the 115 id its video
/// is reached by. Sidecars of a share saved into the drive keep the share id and lose the
/// share with it; such rows are left out of subtitle lists.
#[must_use]
pub fn readable(file: &PlayableFileInfo, sub: &MediaSubtitleRecord) -> bool {
    sub.fetched_at.is_some()
        || sub.local_path.is_some()
        || if file.is_zero_byte_share {
            sub.remote_id.as_deref().and_then(share_file_id).is_some()
        } else {
            sub.pickcode.is_some()
        }
}

/// A share file id, bare or as a share node id (`share:{code}:{id}`).
fn share_file_id(raw: &str) -> Option<u64> {
    raw.parse().ok().or_else(|| parse_share_node_file_id(raw))
}

/// Whether a local sidecar was edited after its text was cached.
async fn edited_since_cached(sub: &MediaSubtitleRecord) -> bool {
    let (Some(path), Some(fetched_at)) = (sub.local_path.as_deref(), sub.fetched_at) else {
        return false;
    };
    tokio::fs::metadata(path)
        .await
        .and_then(|meta| meta.modified())
        .is_ok_and(|modified| OffsetDateTime::from(modified) > fetched_at)
}

/// Writes `text` so that readers see the old file or the whole new one, and reads it back.
async fn write_text(path: &Path, text: &str) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt as _;

    let dir = path.parent().unwrap_or(Path::new("."));
    tokio::fs::create_dir_all(dir).await?;
    let tmp = dir.join(format!(".{}.tmp", Uuid::now_v7()));
    let written = async {
        let mut file = tokio::fs::File::create(&tmp).await?;
        file.write_all(text.as_bytes()).await?;
        file.sync_all().await?;
        drop(file);
        if tokio::fs::read(&tmp).await? != text.as_bytes() {
            return Err(std::io::Error::other("写入的内容与原文不一致"));
        }
        tokio::fs::rename(&tmp, path).await
    }
    .await;
    if written.is_err() {
        let _ = tokio::fs::remove_file(&tmp).await;
    }
    written
}

impl MediaPipelineService {
    fn subtitle_dir(&self) -> PathBuf {
        self.config.data_dir.join("subtitles")
    }

    fn subtitle_file(&self, sub: &MediaSubtitleRecord) -> PathBuf {
        self.subtitle_dir()
            .join(sub.media_file_id.simple().to_string())
            .join(format!("{}.{}", sub.id.simple(), sub.format))
    }

    /// The text kept for `sub`: what the database holds, or else its file.
    async fn stored_text(&self, sub: &MediaSubtitleRecord) -> Result<Option<String>, DbError> {
        if let Some(text) = SubtitleRepo::get_content(&self.db_pool, sub.id).await? {
            return Ok(Some(text));
        }
        // Without a fetch on record the file is that of a subtitle replaced since.
        if sub.fetched_at.is_none() {
            return Ok(None);
        }
        Ok(tokio::fs::read_to_string(self.subtitle_file(sub))
            .await
            .ok())
    }

    /// Moves the text the database holds for `sub` into its file. The database lets go of it
    /// only once the file is written and reads back the same. `false` when it held none.
    pub async fn move_subtitle_to_file(
        &self,
        sub: &MediaSubtitleRecord,
    ) -> Result<bool, MediaError> {
        let Some(text) = SubtitleRepo::get_content(&self.db_pool, sub.id).await? else {
            return Ok(false);
        };
        write_text(&self.subtitle_file(sub), &text).await?;
        Ok(SubtitleRepo::clear_content(&self.db_pool, sub.id, &text).await?)
    }

    /// Stores a subtitle Meridian generated. It is listed only once its file is written.
    pub async fn store_generated_subtitle(
        &self,
        media_file_id: Uuid,
        sub: &GeneratedSubtitle<'_>,
    ) -> Result<(), MediaError> {
        let mut tx = self.db_pool.begin().await.map_err(DbError::from)?;
        let row = SubtitleRepo::insert_generated_tx(&mut tx, media_file_id, sub).await?;
        write_text(&self.subtitle_file(&row), sub.content).await?;
        tx.commit().await.map_err(DbError::from)?;
        Ok(())
    }

    /// Deletes the subtitle files of media files that are gone from the library.
    pub(crate) async fn remove_subtitle_files(&self, media_file_ids: &[Uuid]) {
        for id in media_file_ids {
            let dir = self.subtitle_dir().join(id.simple().to_string());
            if let Err(err) = tokio::fs::remove_dir_all(&dir).await
                && err.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(%err, path = %dir.display(), "failed to remove subtitle files");
            }
        }
    }

    /// Deletes subtitle files whose media file went another way than [`Self::remove_subtitle_files`]
    /// (a removed drive, a purged share).
    pub async fn sweep_subtitle_files(&self) -> Result<usize, MediaError> {
        let Ok(mut entries) = tokio::fs::read_dir(self.subtitle_dir()).await else {
            return Ok(0);
        };
        let mut ids = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            if let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|n| Uuid::try_parse(n).ok())
            {
                ids.push(id);
            }
        }
        // An empty library more likely means a new or unrestored database than leftovers.
        let Some(known) = SubtitleRepo::known_files(&self.db_pool, &ids).await? else {
            return Ok(0);
        };
        ids.retain(|id| !known.contains(id));
        self.remove_subtitle_files(&ids).await;
        Ok(ids.len())
    }

    /// The subtitle's decoded text: kept from before, or a read-only fetch that is kept for
    /// the next caller.
    pub async fn subtitle_text(
        &self,
        file: &PlayableFileInfo,
        sub: &MediaSubtitleRecord,
    ) -> Result<String, SubtitleTextError> {
        let pool = &self.db_pool;
        if !edited_since_cached(sub).await
            && let Some(kept) = self.stored_text(sub).await.map_err(SubtitleTextError::Db)?
        {
            return Ok(kept);
        }
        match self.fetch_subtitle_bytes(file, sub).await {
            Ok(bytes) => {
                let text = decode_subtitle_bytes(&bytes);
                match write_text(&self.subtitle_file(sub), &text).await {
                    Ok(()) => SubtitleRepo::mark_fetched(pool, sub)
                        .await
                        .map_err(SubtitleTextError::Db)?,
                    // The caller still gets it; the next one fetches it again.
                    Err(err) => {
                        tracing::warn!(subtitle_id = %sub.id, %err, "writing subtitle file failed");
                    }
                }
                Ok(text)
            }
            Err(reason) => {
                tracing::warn!(subtitle_id = %sub.id, %reason, "sidecar subtitle fetch failed");
                let _ = SubtitleRepo::record_fetch_error(pool, sub.id, &reason).await;
                Err(SubtitleTextError::Fetch(reason))
            }
        }
    }

    async fn fetch_subtitle_bytes(
        &self,
        file: &PlayableFileInfo,
        sub: &MediaSubtitleRecord,
    ) -> Result<Vec<u8>, String> {
        if let Some(local) = sub.local_path.as_deref() {
            let safe = self
                .local_fs
                .ensure_file_in_sandbox(local)
                .map_err(|err| err.to_string())?;
            let meta = tokio::fs::metadata(&safe)
                .await
                .map_err(|err| format!("读取本地字幕失败：{err}"))?;
            if meta.len() > MAX_SUBTITLE_FETCH_BYTES as u64 {
                return Err("字幕文件超过 10 MiB 上限".to_owned());
            }
            return tokio::fs::read(&safe)
                .await
                .map_err(|err| format!("读取本地字幕失败：{err}"));
        }

        let account_id = file
            .storage_account_id
            .ok_or_else(|| "字幕所属文件缺少 115 账号".to_owned())?;
        let direct = if file.is_zero_byte_share {
            let share_code = file
                .share_code
                .as_deref()
                .ok_or_else(|| "分享节点缺少分享码".to_owned())?;
            let file_id = sub
                .remote_id
                .as_deref()
                .and_then(share_file_id)
                .ok_or_else(|| "字幕缺少分享文件 ID".to_owned())?;
            self.storage_pool
                .resolve_share_direct_url(
                    account_id,
                    share_code,
                    file.share_receive_code.as_deref(),
                    file_id,
                    SUBTITLE_FETCH_UA,
                )
                .await
        } else {
            let pickcode = sub
                .pickcode
                .as_deref()
                .ok_or_else(|| "字幕缺少 pickcode，请重新整理该影片".to_owned())?;
            self.storage_pool
                .resolve_direct_url(account_id, pickcode, SUBTITLE_FETCH_UA)
                .await
        }
        .map_err(|err| err.to_string())?;

        download_capped(&direct.url).await
    }

    /// Looks after the subtitles of a video just organized or scanned again, in the background:
    /// fetches them when `download` or the setting says so, then exports what is there.
    pub fn queue_subtitles(&self, media_file_id: Uuid, strm_path: PathBuf, download: bool) {
        let service = self.clone();
        tokio::spawn(async move {
            let result = async {
                if download || service.load_storage_paths().await?.download_subtitles {
                    service.download_subtitles(media_file_id).await?;
                }
                service.export_subtitles(media_file_id, &strm_path).await
            }
            .await;
            if let Err(err) = result {
                tracing::warn!(file_id = %media_file_id, %err, "storing subtitles failed");
            }
        });
    }

    /// Fetches the subtitles of one video that are not local yet, except those only in a
    /// share: each would cost a share download link.
    async fn download_subtitles(&self, media_file_id: Uuid) -> Result<(), MediaError> {
        let Some(file) = PlaybackRepo::get_playable_file(&self.db_pool, media_file_id).await?
        else {
            return Ok(());
        };
        if file.is_zero_byte_share {
            return Ok(());
        }
        for sub in SubtitleRepo::list_for_file(&self.db_pool, media_file_id).await? {
            if sub.fetched_at.is_some() || sub.local_path.is_some() || !readable(&file, &sub) {
                continue;
            }
            let _turn = self.subtitle_download.lock().await;
            // Another download may have got to it while this one waited.
            let Some(sub) = SubtitleRepo::get(&self.db_pool, sub.id)
                .await?
                .filter(|s| s.fetched_at.is_none())
            else {
                continue;
            };
            // A failed fetch is logged and kept on the row; the text is fetched on use then.
            let _ = self.subtitle_text(&file, &sub).await;
            tokio::time::sleep(DOWNLOAD_PAUSE).await;
        }
        Ok(())
    }

    /// Makes every subtitle of the library a local file: moves the texts the database holds,
    /// then downloads those still only in the drive. What is local already is left alone, so
    /// it can be stopped and run again at any time.
    pub async fn store_subtitles_locally(
        &self,
        progress: &watch::Sender<TaskProgress>,
        cancel: Option<&AtomicBool>,
    ) -> Result<SubtitleDownloadReport, MediaError> {
        let rows = SubtitleRepo::list_storable(&self.db_pool).await?;
        let mut report = SubtitleDownloadReport::default();
        let mut failures_in_a_row = 0;
        let mut done = 0;
        'videos: for video in rows.chunk_by(|a, b| a.media_file_id == b.media_file_id) {
            let Some(first) = video.first() else {
                continue;
            };
            let id = first.media_file_id;
            let subs = SubtitleRepo::list_for_file(&self.db_pool, id).await?;
            let mut file = None;
            let mut changed = false;
            for row in video {
                if stop_requested(cancel) || report.gave_up {
                    break 'videos;
                }
                done += 1;
                let Some(sub) = subs.iter().find(|s| s.id == row.id) else {
                    continue;
                };
                progress.send_replace(TaskProgress {
                    done,
                    total: rows.len(),
                    current: Some(sub.file_name.clone()),
                });
                if row.in_database {
                    match self.move_subtitle_to_file(sub).await {
                        Ok(moved) => {
                            report.moved += usize::from(moved);
                            changed |= moved;
                        }
                        Err(err) => report.fail(format!("{}：{err}", sub.file_name)),
                    }
                    continue;
                }
                if sub.fetched_at.is_some()
                    && tokio::fs::try_exists(self.subtitle_file(sub))
                        .await
                        .unwrap_or(false)
                {
                    continue;
                }
                if row.on_share {
                    report.shares_skipped += 1;
                    continue;
                }
                if file.is_none() {
                    file = PlaybackRepo::get_playable_file(&self.db_pool, id).await?;
                }
                let Some(file) = &file else {
                    continue;
                };
                let _turn = self.subtitle_download.lock().await;
                let Some(sub) = &SubtitleRepo::get(&self.db_pool, row.id).await? else {
                    continue;
                };
                match self.subtitle_text(file, sub).await {
                    Ok(_) => {
                        report.downloaded += 1;
                        changed = true;
                        failures_in_a_row = 0;
                    }
                    Err(err) => {
                        report.fail(format!("{}：{err}", sub.file_name));
                        failures_in_a_row += 1;
                        report.gave_up = failures_in_a_row >= MAX_FAILURES_IN_A_ROW;
                    }
                }
                tokio::time::sleep(DOWNLOAD_PAUSE).await;
            }
            if changed
                && let Err(err) = self
                    .export_subtitles(id, Path::new(&first.local_or_strm_path))
                    .await
            {
                tracing::warn!(file_id = %id, %err, "exporting subtitles failed");
            }
        }
        if report.moved > 0
            && let Err(err) = SubtitleRepo::vacuum(&self.db_pool).await
        {
            tracing::warn!(%err, "vacuum after moving subtitle texts failed");
        }
        progress.send_replace(TaskProgress {
            done,
            total: rows.len(),
            current: None,
        });
        Ok(report)
    }

    /// With the subtitle export on, writes the subtitles of a video that are local already
    /// beside its `.strm`. Fetches none: that is up to use and to the download.
    pub async fn export_subtitles(
        &self,
        media_file_id: Uuid,
        strm_path: &Path,
    ) -> Result<(), MediaError> {
        let paths = self.load_storage_paths().await?;
        let root = paths.strm_root_dir.trim();
        let is_strm = strm_path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("strm"));
        if !paths.external_export_enabled
            || !paths.export_subtitles
            || !is_strm
            || root.is_empty()
            || !strm_path.starts_with(root)
        {
            return Ok(());
        }
        let Some(stem) = strm_path.file_stem().and_then(|s| s.to_str()) else {
            return Ok(());
        };
        let subs = SubtitleRepo::list_for_file(&self.db_pool, media_file_id).await?;
        let names = export_file_names(
            stem,
            subs.iter()
                .map(|s| (s.language.as_deref(), s.format.as_str())),
        );
        for (sub, name) in subs.iter().zip(names) {
            let Some(text) = self.stored_text(sub).await? else {
                continue;
            };
            let target = strm_path.with_file_name(name);
            // Listed first, so that no cleanup in between takes the file for a leftover.
            OrganizeRepo::add_generated_path(
                &self.db_pool,
                media_file_id,
                &target.display().to_string(),
            )
            .await?;
            self.local_fs
                .atomic_write_if_changed(&target, text.as_bytes())?;
        }
        Ok(())
    }
}

async fn download_capped(url: &str) -> Result<Vec<u8>, String> {
    let client = meridian_core::outbound::shared_default_client()
        .map_err(|_| "无法创建下载客户端".to_owned())?;
    let mut response = client
        .get(url)
        .timeout(Duration::from_secs(30))
        .header(reqwest::header::USER_AGENT, SUBTITLE_FETCH_UA)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|err| format!("下载字幕失败：{}", err.without_url()))?;
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| format!("下载字幕失败：{}", err.without_url()))?
    {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_SUBTITLE_FETCH_BYTES {
            return Err("字幕文件超过 10 MiB 上限".to_owned());
        }
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use meridian_core::{AppConfig, SecretVault, StoragePathsConfig};
    use meridian_db::{MediaFileRecord, MediaRepo, PgPool, SystemSettingsRepo};
    use meridian_storage::{
        DriveAccount, DriveEntry, DriveError, DriveHost, DriveLink, DrivePage, DriveSharePage,
        LocalFsService, StoragePool,
    };
    use serde_json::json;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::recognize::{CompanionSubtitle, MediaCandidateInput};

    /// A drive that only hands out links: `{base}/{id}`.
    struct LinkOnlyDrive(String);

    #[async_trait::async_trait]
    impl DriveHost for LinkOnlyDrive {
        async fn link(&self, _: Uuid, id: &str, _: &str) -> Result<DriveLink, DriveError> {
            Ok(DriveLink {
                url: format!("{}/{id}", self.0),
                headers: Vec::new(),
                expires_in_secs: 600,
            })
        }
        async fn account(&self, _: Uuid) -> Result<DriveAccount, DriveError> {
            unreachable!()
        }
        async fn list(&self, _: Uuid, _: &str, _: u64, _: u32) -> Result<DrivePage, DriveError> {
            unreachable!()
        }
        async fn stat(&self, _: Uuid, _: &str) -> Result<DriveEntry, DriveError> {
            unreachable!()
        }
        async fn create_folder(&self, _: Uuid, _: &str, _: &str) -> Result<String, DriveError> {
            unreachable!()
        }
        async fn move_entries(&self, _: Uuid, _: &[String], _: &str) -> Result<(), DriveError> {
            unreachable!()
        }
        async fn rename(&self, _: Uuid, _: &str, _: &str) -> Result<(), DriveError> {
            unreachable!()
        }
        async fn delete(&self, _: Uuid, _: &[String]) -> Result<(), DriveError> {
            unreachable!()
        }
        async fn playback_link(
            &self,
            _: Uuid,
            _: &str,
            _: &str,
        ) -> Result<Option<DriveLink>, DriveError> {
            unreachable!()
        }
        async fn list_share(
            &self,
            _: Uuid,
            _: &str,
            _: Option<&str>,
            _: &str,
            _: u64,
            _: u32,
        ) -> Result<DriveSharePage, DriveError> {
            unreachable!()
        }
        async fn save_share(
            &self,
            _: Uuid,
            _: &str,
            _: Option<&str>,
            _: &[String],
            _: &str,
        ) -> Result<(), DriveError> {
            unreachable!()
        }
    }

    fn sidecar(name: &str, id: &str, size_bytes: u64) -> CompanionSubtitle {
        CompanionSubtitle {
            file_name: name.to_owned(),
            extension: "srt".to_owned(),
            size_bytes,
            remote_id: Some(id.to_owned()),
            pickcode: Some(id.to_owned()),
            local_path: None,
            is_text_subtitle: true,
            within_size_limit: true,
        }
    }

    /// `MERIDIAN_SUBTITLE_TEST_DATABASE_URL=… cargo test -p meridian-media -- --ignored beside_the_strm`.
    #[tokio::test]
    #[ignore = "needs an empty database in MERIDIAN_SUBTITLE_TEST_DATABASE_URL"]
    #[allow(clippy::too_many_lines)]
    async fn drive_subtitles_land_beside_the_strm_and_follow_replaced_files() {
        let url = std::env::var("MERIDIAN_SUBTITLE_TEST_DATABASE_URL").unwrap();
        let pool = PgPool::connect(&url).await.unwrap();
        meridian_db::MIGRATOR.run(&pool).await.unwrap();
        let server = MockServer::start().await;
        Mock::given(path("/s4"))
            .respond_with(ResponseTemplate::new(200).set_body_string("four"))
            .mount(&server)
            .await;
        for (id, body) in [("s1", "old"), ("s2", "cht"), ("s3", "new")] {
            Mock::given(path(format!("/{id}")))
                .respond_with(ResponseTemplate::new(200).set_body_string(body))
                .expect(1)
                .mount(&server)
                .await;
        }

        let root = std::env::temp_dir().join(format!("meridian-subs-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let strm = root.join("Movie (2026).strm");
        let paths = StoragePathsConfig {
            strm_root_dir: root.display().to_string(),
            ..StoragePathsConfig::default_for_roots(&[])
        };
        SystemSettingsRepo::upsert_json(
            &pool,
            crate::organizer::STORAGE_PATHS_KEY,
            &json!(paths),
            None,
        )
        .await
        .unwrap();
        let vault = Arc::new(SecretVault::new(
            meridian_core::vault::MasterKey::from_bytes([0; 32]),
        ));
        let storage = StoragePool::new(pool.clone(), Arc::clone(&vault));
        storage.set_drive_host(Arc::new(LinkOnlyDrive(server.uri())), String::new());
        let service = MediaPipelineService::new(
            Arc::new(AppConfig {
                data_dir: root.join("data"),
                ..AppConfig::default()
            }),
            pool.clone(),
            vault,
            storage,
            LocalFsService::new(vec![root.clone()]),
        );

        let account: Uuid = sqlx::query_scalar("INSERT INTO storage_accounts (driver_type, display_name, account_role) VALUES ($1, 'fixtures', 'primary') RETURNING id")
            .bind(format!("plugin:{}", Uuid::now_v7()))
            .fetch_one(&pool).await.unwrap();
        let (file_id, item_id): (Uuid, Uuid) = sqlx::query_as(
            r"WITH lib AS (
                INSERT INTO libraries (name, media_kind, root_path) VALUES ('m', 'movie', '/m') RETURNING id
            ), work AS (
                INSERT INTO media_items (library_id, media_kind, media_source, media_external_id, title)
                SELECT id, 'movie', 'tmdb', '1', 'Movie' FROM lib RETURNING id
            ), node AS (
                INSERT INTO storage_nodes (account_id, remote_id, pickcode, name, is_dir)
                VALUES ($1, '9', 'v', 'Movie (2026).mkv', FALSE) RETURNING id
            )
            INSERT INTO media_files (media_item_id, storage_node_id, local_or_strm_path, size_bytes, is_current)
            SELECT work.id, node.id, $2, 42, TRUE FROM work, node RETURNING id, media_item_id",
        )
        .bind(account)
        .bind(strm.display().to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO organize_logs (source_path, media_file_id, status, rollback_payload) VALUES ('s', $1, 'indexed', '{}')")
            .bind(file_id)
            .execute(&pool)
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        let existing: MediaFileRecord =
            MediaRepo::find_current_files_for_slot_tx(&mut tx, item_id, None, "default")
                .await
                .unwrap()
                .remove(0);
        tx.commit().await.unwrap();
        let mut input = MediaCandidateInput {
            file_name: "Movie.mkv".to_owned(),
            full_path: "115://a/Movie.mkv".to_owned(),
            parent_dir: None,
            grandparent_dir: None,
            size_bytes: 42,
            sha1: None,
            pickcode: None,
            remote_id: Some("9".to_owned()),
            parent_cid: None,
            storage_account_id: Some(account),
            storage_node_id: existing.storage_node_id,
            sibling_names: Vec::new(),
            companion_subtitles: vec![
                sidecar("Movie.chs.srt", "s1", 3),
                sidecar("Movie.cht.srt", "s2", 3),
            ],
            nfo_content: None,
            transfer_anchor: None,
            current_name: None,
        };
        let known = || async {
            let mut index =
                MediaRepo::list_indexed_p115_fingerprints_for_ids(&pool, account, &["9".into()])
                    .await
                    .unwrap();
            index.remove("9").unwrap().subtitles
        };
        let exported = |lang: &str| {
            std::fs::read_to_string(root.join(format!("Movie (2026).{lang}.srt"))).ok()
        };
        // Runs beside what the refresh queued: one of the two fetches, the other finds it done.
        let store = || async {
            service.download_subtitles(file_id).await.unwrap();
            service.export_subtitles(file_id, &strm).await.unwrap();
        };
        let in_database = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(content) FROM media_subtitles")
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let texts = || async {
            let file = PlaybackRepo::get_playable_file(&pool, file_id)
                .await
                .unwrap()
                .unwrap();
            let mut texts = Vec::new();
            for sub in SubtitleRepo::list_for_file(&pool, file_id).await.unwrap() {
                texts.push(service.subtitle_text(&file, &sub).await.unwrap());
            }
            texts
        };

        service.refresh_sidecars(&existing, &input).await.unwrap();
        store().await;
        assert_eq!(exported("zh-CN").as_deref(), Some("old"));
        assert_eq!(exported("zh-TW").as_deref(), Some("cht"));
        assert_eq!(texts().await, ["old", "cht"]);
        assert_eq!(in_database().await, 0);

        // The same name over another file: fetched again, the other one is left alone.
        input.companion_subtitles[0] = sidecar("Movie.chs.srt", "s3", 3);
        assert_eq!(
            known().await["Movie.chs.srt"].remote_id.as_deref(),
            Some("s1")
        );
        service.refresh_sidecars(&existing, &input).await.unwrap();
        assert_eq!(
            known().await["Movie.chs.srt"].remote_id.as_deref(),
            Some("s3")
        );
        store().await;
        assert_eq!(exported("zh-CN").as_deref(), Some("new"));
        assert_eq!(texts().await, ["new", "cht"]);

        // Nothing changed: nothing is fetched, as the mocks allow one request each.
        service.refresh_sidecars(&existing, &input).await.unwrap();
        store().await;

        // What an older version left in the database is read from there until it is moved.
        std::fs::remove_dir_all(service.subtitle_dir()).unwrap();
        sqlx::query("UPDATE media_subtitles SET content = 'legacy ' || file_name")
            .execute(&pool)
            .await
            .unwrap();
        let legacy = ["legacy Movie.chs.srt", "legacy Movie.cht.srt"];
        assert_eq!(texts().await, legacy);
        // With no place to write to, the database keeps them and playback goes on.
        std::fs::write(service.subtitle_dir(), "in the way").unwrap();
        let progress = watch::Sender::new(TaskProgress::default());
        let report = service
            .store_subtitles_locally(&progress, None)
            .await
            .unwrap();
        assert_eq!((report.moved, report.failed_count), (0, 2));
        assert_eq!(in_database().await, 2);
        assert_eq!(texts().await, legacy);
        std::fs::remove_file(service.subtitle_dir()).unwrap();
        let report = service
            .store_subtitles_locally(&progress, None)
            .await
            .unwrap();
        assert_eq!((report.moved, report.downloaded), (2, 0));
        assert_eq!(in_database().await, 0);
        assert_eq!(texts().await, legacy);
        assert_eq!(exported("zh-CN").as_deref(), Some(legacy[0]));
        let again = service
            .store_subtitles_locally(&progress, None)
            .await
            .unwrap();
        assert_eq!(
            (again.moved, again.downloaded, again.failed_count),
            (0, 0, 0)
        );

        // Only files of videos that are gone are swept.
        let gone = service
            .subtitle_dir()
            .join(Uuid::now_v7().simple().to_string());
        std::fs::create_dir_all(&gone).unwrap();
        assert_eq!(service.sweep_subtitle_files().await.unwrap(), 1);
        assert!(!gone.exists());
        assert_eq!(texts().await, legacy);

        // A generated subtitle goes straight into a file and leads the list.
        let generated = |content| GeneratedSubtitle {
            file_name: "Movie.zh-CN.srt",
            format: "srt",
            language: "zh-Hans",
            label: "AI",
            content,
        };
        for content in ["first", "second"] {
            service
                .store_generated_subtitle(file_id, &generated(content))
                .await
                .unwrap();
        }
        assert_eq!(texts().await, ["second", legacy[0], legacy[1]]);

        // Nowhere to write: what is fetched is served all the same, and never stored in the
        // database; a generated one is not listed without its text.
        sqlx::query("DELETE FROM media_subtitles")
            .execute(&pool)
            .await
            .unwrap();
        std::fs::remove_dir_all(service.subtitle_dir()).unwrap();
        std::fs::write(service.subtitle_dir(), "in the way").unwrap();
        let mut only = input.clone();
        only.companion_subtitles = vec![sidecar("Movie.srt", "s4", 4)];
        service.refresh_sidecars(&existing, &only).await.unwrap();
        assert_eq!(texts().await, ["four"]);
        assert_eq!(texts().await, ["four"]);
        assert!(
            service
                .store_generated_subtitle(file_id, &generated("x"))
                .await
                .is_err()
        );
        assert_eq!(texts().await, ["four"]);
        assert_eq!(in_database().await, 0);
        std::fs::remove_file(service.subtitle_dir()).unwrap();
        input.companion_subtitles[0] = sidecar("Movie.chs.srt", "s4", 3);
        input.companion_subtitles[1] = sidecar("Movie.cht.srt", "s4", 3);
        service.refresh_sidecars(&existing, &input).await.unwrap();

        // Undo and deletion know the exported files, each listed once.
        let listed: Vec<String> = sqlx::query_scalar(
            "SELECT jsonb_array_elements_text(rollback_payload -> 'generated_local_paths') FROM organize_logs ORDER BY 1",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            listed,
            ["zh-CN", "zh-TW"].map(|lang| root
                .join(format!("Movie (2026).{lang}.srt"))
                .display()
                .to_string())
        );

        // A generated subtitle keeps its text whatever the drive holds under its name.
        sqlx::query(
            "UPDATE media_subtitles SET origin = 'generated' WHERE file_name = 'Movie.chs.srt'",
        )
        .execute(&pool)
        .await
        .unwrap();
        input.companion_subtitles[0] = sidecar("Movie.chs.srt", "s5", 9);
        service.refresh_sidecars(&existing, &input).await.unwrap();
        assert!(known().await["Movie.chs.srt"].generated);
        assert_eq!(
            known().await["Movie.chs.srt"].remote_id.as_deref(),
            Some("s4")
        );

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn a_failed_write_leaves_the_old_text() {
        let dir = std::env::temp_dir().join(format!("meridian-sub-{}", Uuid::now_v7()));
        let file = dir.join("video").join("sub.srt");
        write_text(&file, "第一版").await.unwrap();
        write_text(&file, "第二版").await.unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "第二版");
        assert_eq!(std::fs::read_dir(dir.join("video")).unwrap().count(), 1);
        // A directory in the place of the target: nothing is left behind.
        let taken = dir.join("video").join("taken.srt");
        std::fs::create_dir_all(taken.join("x")).unwrap();
        assert!(write_text(&taken, "x").await.is_err());
        assert_eq!(std::fs::read_dir(dir.join("video")).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn an_edited_local_subtitle_is_read_again() {
        let file = std::env::temp_dir().join(format!("meridian-sub-{}.srt", Uuid::now_v7()));
        std::fs::write(&file, "text").unwrap();
        let written = OffsetDateTime::from(std::fs::metadata(&file).unwrap().modified().unwrap());
        let mut sub = MediaSubtitleRecord {
            id: Uuid::nil(),
            media_file_id: Uuid::nil(),
            file_name: "a.srt".to_owned(),
            format: "srt".to_owned(),
            language: None,
            label: String::new(),
            is_default: false,
            sort_order: 0,
            size_bytes: 4,
            remote_id: None,
            pickcode: None,
            local_path: Some(file.display().to_string()),
            fetched_at: Some(written + time::Duration::seconds(1)),
            fetch_error: None,
        };
        assert!(!edited_since_cached(&sub).await);
        sub.fetched_at = Some(written - time::Duration::seconds(1));
        assert!(edited_since_cached(&sub).await);
        // Gone from the disk: the cached text is all there is.
        std::fs::remove_file(&file).unwrap();
        assert!(!edited_since_cached(&sub).await);
    }
}
