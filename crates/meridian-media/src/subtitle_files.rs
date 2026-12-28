//! Subtitle text (`FR-05`), kept once: as a UTF-8 file beside the video's `.strm`, where media
//! servers that scan that folder find it too. Subtitle files of the user's own are read where
//! they lie.
//!
//! With the subtitle export on, text is fetched when a video is organized, or on first use for
//! one only in a share; with it off, nothing fetched is kept. Text that has no other source is
//! kept either way. The database never receives text: `media_subtitles.content` only holds what
//! older versions put there, and where it is set it wins until it is moved into a file.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use meridian_core::outbound::{error_chain, shared_default_client};
use meridian_db::{
    DbError, GeneratedSubtitle, MediaRepo, MediaSubtitleRecord, OrganizeRepo, PlayableFileInfo,
    PlaybackRepo, SubtitleRepo, parse_share_node_file_id,
};
use serde::Serialize;
use tokio::sync::watch;
use uuid::Uuid;

use crate::error::MediaError;
use crate::organizer::{MediaPipelineService, TaskProgress, resolve_backfill_target};
use crate::probe::{RECONNECT_DELAYS, log_lost_connection};
use crate::scanner::stop_requested;
use crate::subtitle::{MAX_SUBTITLE_FETCH_BYTES, decode_subtitle_bytes, export_file_name};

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

/// Whether a sidecar's text can be read at all: already here, or with the 115 id its video
/// is reached by. Sidecars of a share saved into the drive keep the share id and lose the
/// share with it; such rows are left out of subtitle lists.
#[must_use]
pub fn readable(file: &PlayableFileInfo, sub: &MediaSubtitleRecord) -> bool {
    sub.fetched_at.is_some() || is_original(sub) || fetchable(file, sub)
}

/// Whether the text can be fetched from where the video is stored.
fn fetchable(file: &PlayableFileInfo, sub: &MediaSubtitleRecord) -> bool {
    !sub.generated
        && if file.is_zero_byte_share {
            sub.remote_id.as_deref().and_then(share_file_id).is_some()
        } else {
            sub.pickcode.is_some()
        }
}

/// A subtitle file found beside a local video: read where it lies, never written or moved.
fn is_original(sub: &MediaSubtitleRecord) -> bool {
    !sub.generated && sub.remote_id.is_none() && sub.pickcode.is_none() && sub.local_path.is_some()
}

/// A share file id, bare or as a share node id (`share:{code}:{id}`).
fn share_file_id(raw: &str) -> Option<u64> {
    raw.parse().ok().or_else(|| parse_share_node_file_id(raw))
}

impl MediaPipelineService {
    /// Decoded text of the file of `sub`, which the user may have edited since.
    async fn file_text(&self, sub: &MediaSubtitleRecord) -> Result<String, String> {
        let local = sub.local_path.as_deref().ok_or("字幕没有本地文件")?;
        let path = self
            .local_fs
            .ensure_file_in_sandbox(local)
            .map_err(|err| err.to_string())?;
        let failed = |err| format!("读取本地字幕失败：{err}");
        let meta = tokio::fs::metadata(&path).await.map_err(failed)?;
        if meta.len() > MAX_SUBTITLE_FETCH_BYTES as u64 {
            return Err("字幕文件超过 10 MiB 上限".to_owned());
        }
        let bytes = tokio::fs::read(&path).await.map_err(failed)?;
        Ok(decode_subtitle_bytes(&bytes))
    }

    /// The text kept for `sub`, if there is any.
    async fn stored_text(&self, sub: &MediaSubtitleRecord) -> Result<Option<String>, DbError> {
        if is_original(sub)
            && let Ok(text) = self.file_text(sub).await
        {
            return Ok(Some(text));
        }
        if let Some(text) = SubtitleRepo::get_content(&self.db_pool, sub.id).await? {
            return Ok(Some(text));
        }
        // Without a fetch on record the file is that of a subtitle replaced since.
        if sub.fetched_at.is_none() {
            return Ok(None);
        }
        Ok(self.file_text(sub).await.ok())
    }

    /// Whether subtitles are exported beside `.strm` files.
    async fn exports_subtitles(&self) -> Result<bool, MediaError> {
        let paths = self.load_storage_paths().await?;
        Ok(paths.external_export_enabled && paths.export_subtitles)
    }

    /// Where the `.strm` of a video is, or would be. A local video itself takes its place.
    async fn strm_path(&self, media_file_id: Uuid, path: &str) -> Result<PathBuf, MediaError> {
        let is_strm = Path::new(path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("strm"));
        if !is_strm
            && let Some(row) =
                MediaRepo::list_cloud_media_files_for_strm(&self.db_pool, Some(media_file_id))
                    .await?
                    .first()
        {
            let paths = self.load_storage_paths().await?;
            let root = Path::new(paths.strm_root_dir.trim());
            if let Some((dir, stem, _)) = resolve_backfill_target(row, root) {
                return Ok(root.join(dir).join(format!("{stem}.strm")));
            }
        }
        Ok(PathBuf::from(path))
    }

    /// Writes `text` as the file of `sub` beside `strm_path` and reads it back. Returns what to
    /// record as its `local_path`. The name is never one another file has.
    async fn write_beside(
        &self,
        strm_path: &Path,
        sub: &MediaSubtitleRecord,
        text: &str,
    ) -> Result<String, MediaError> {
        let stem = strm_path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let is_strm = strm_path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("strm"));
        for nth in 1.. {
            // Beside a local video scans come across it, and know it by the name it is listed as.
            let name = if nth == 1 && !is_strm {
                sub.file_name.clone()
            } else {
                export_file_name(stem, sub.language.as_deref(), &sub.format, nth)
            };
            let target = strm_path.with_file_name(name);
            let path = target.to_string_lossy();
            if SubtitleRepo::path_taken(&self.db_pool, &path, sub.id).await?
                || tokio::fs::read(&target)
                    .await
                    .is_ok_and(|there| there != text.as_bytes())
            {
                continue;
            }
            self.write_subtitle(sub.media_file_id, &target, text)
                .await?;
            return Ok(path.into_owned());
        }
        unreachable!("some number is free")
    }

    async fn write_subtitle(
        &self,
        media_file_id: Uuid,
        target: &Path,
        text: &str,
    ) -> Result<(), MediaError> {
        // Listed first, so that no cleanup in between takes the file for a leftover.
        OrganizeRepo::add_generated_path(&self.db_pool, media_file_id, &target.to_string_lossy())
            .await?;
        self.local_fs
            .atomic_write_if_changed(target, text.as_bytes())?;
        tokio::fs::File::open(target).await?.sync_all().await?;
        if tokio::fs::read(target).await? != text.as_bytes() {
            return Err(std::io::Error::other("写入的内容与原文不一致").into());
        }
        Ok(())
    }

    /// Writes `text` where the file of `sub` is already, or else beside the `.strm` of its
    /// video at `video_path`. To be called with `subtitle_files` held and `sub` read since.
    async fn write_kept(
        &self,
        video_path: &str,
        sub: &MediaSubtitleRecord,
        text: &str,
    ) -> Result<String, MediaError> {
        if let Some(current) = sub.local_path.as_deref().filter(|p| {
            let path = Path::new(p);
            !is_original(sub)
                && path.extension().and_then(|e| e.to_str()) == Some(&*sub.format)
                && path.parent().is_some_and(Path::is_dir)
        }) {
            self.write_subtitle(sub.media_file_id, Path::new(current), text)
                .await?;
            return Ok(current.to_owned());
        }
        let strm_path = self.strm_path(sub.media_file_id, video_path).await?;
        self.write_beside(&strm_path, sub, text).await
    }

    /// Records that the text of `sub` is at `path` now, and deletes the file left behind.
    async fn record_file(&self, sub: &MediaSubtitleRecord, path: &str) -> Result<(), MediaError> {
        let recorded = SubtitleRepo::mark_fetched(&self.db_pool, sub, path).await?;
        let old = sub.local_path.as_deref();
        if old != Some(path) {
            // Replaced in the meantime: what was just written is of no use.
            if let Some(leftover) = if recorded { old } else { Some(path) } {
                self.remove_subtitle_file(leftover).await;
            }
        }
        Ok(())
    }

    async fn remove_subtitle_file(&self, path: &str) {
        if let Err(err) = tokio::fs::remove_file(path).await
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%err, path, "failed to remove subtitle file");
        }
    }

    /// Moves the text the database holds for `sub` into its file. The database lets go of it
    /// only once the file is written and reads back the same. `false` when it held none.
    async fn move_subtitle_to_file(
        &self,
        video_path: &str,
        sub: &MediaSubtitleRecord,
    ) -> Result<bool, MediaError> {
        let _turn = self.subtitle_files.lock().await;
        let pool = &self.db_pool;
        let Some(text) = SubtitleRepo::get_content(pool, sub.id).await? else {
            return Ok(false);
        };
        // The user's own file is still there: it needs no copy.
        if is_original(sub) && self.file_text(sub).await.is_ok() {
            return Ok(SubtitleRepo::clear_content(pool, sub.id, &text).await?);
        }
        // Next to text in the database, `local_path` never is a file written here.
        let own = MediaSubtitleRecord {
            local_path: None,
            ..sub.clone()
        };
        let path = self.write_kept(video_path, &own, &text).await?;
        self.record_file(&own, &path).await?;
        Ok(true)
    }

    /// Stores a subtitle Meridian generated. It is listed only once its file is written.
    pub async fn store_generated_subtitle(
        &self,
        file: &PlayableFileInfo,
        sub: &GeneratedSubtitle<'_>,
    ) -> Result<(), MediaError> {
        let _turn = self.subtitle_files.lock().await;
        let mut tx = self.db_pool.begin().await.map_err(DbError::from)?;
        let row = SubtitleRepo::insert_generated_tx(&mut tx, file.media_file_id, sub).await?;
        let path = self
            .write_kept(&file.local_or_strm_path, &row, sub.content)
            .await?;
        SubtitleRepo::set_local_path_tx(&mut tx, row.id, &path).await?;
        tx.commit().await.map_err(DbError::from)?;
        if let Some(old) = row.local_path.filter(|old| *old != path) {
            self.remove_subtitle_file(&old).await;
        }
        Ok(())
    }

    /// The subtitle's decoded text: kept from before, or a read-only fetch, kept for the next
    /// caller when subtitles are exported.
    pub async fn subtitle_text(
        &self,
        file: &PlayableFileInfo,
        sub: &MediaSubtitleRecord,
    ) -> Result<String, SubtitleTextError> {
        let (text, kept) = self.load_text(file, sub, false).await?;
        // The caller still gets it; the next one fetches it again.
        if let Err(err) = kept {
            tracing::warn!(subtitle_id = %sub.id, %err, "writing subtitle file failed");
        }
        Ok(text)
    }

    /// Makes sure the text of `sub` is a local file, whether subtitles are exported or not.
    pub async fn save_subtitle(
        &self,
        file: &PlayableFileInfo,
        sub: &MediaSubtitleRecord,
    ) -> Result<(), String> {
        let (_, kept) = self
            .load_text(file, sub, true)
            .await
            .map_err(|err| err.to_string())?;
        kept.map_err(|err| err.to_string())
    }

    /// The text of `sub`, and whether it could be kept.
    async fn load_text(
        &self,
        file: &PlayableFileInfo,
        sub: &MediaSubtitleRecord,
        save: bool,
    ) -> Result<(String, Result<(), MediaError>), SubtitleTextError> {
        let pool = &self.db_pool;
        if let Some(kept) = self.stored_text(sub).await.map_err(SubtitleTextError::Db)? {
            return Ok((kept, Ok(())));
        }
        // Its file may have been moved since `sub` was read.
        let turn = self.subtitle_files.lock().await;
        let sub = &SubtitleRepo::get(pool, sub.id)
            .await
            .map_err(SubtitleTextError::Db)?
            .ok_or_else(|| SubtitleTextError::Fetch("字幕已不存在".to_owned()))?;
        if let Some(kept) = self.stored_text(sub).await.map_err(SubtitleTextError::Db)? {
            return Ok((kept, Ok(())));
        }
        if !is_original(sub) && !fetchable(file, sub) {
            // Deleted by hand, unless the whole folder is away, as with a drive not mounted.
            let folder = sub
                .local_path
                .as_deref()
                .and_then(|p| Path::new(p).parent());
            if folder.is_none_or(Path::is_dir) {
                SubtitleRepo::forget_file(pool, sub.id)
                    .await
                    .map_err(SubtitleTextError::Db)?;
            }
            return Err(SubtitleTextError::Fetch("字幕文件已不在本地".to_owned()));
        }
        drop(turn);
        match self.fetch_subtitle_bytes(file, sub).await {
            Ok(bytes) => {
                let text = decode_subtitle_bytes(&bytes);
                let kept = self.keep_fetched(file, sub, &text, save).await;
                Ok((text, kept))
            }
            Err(reason) => {
                tracing::warn!(subtitle_id = %sub.id, %reason, "sidecar subtitle fetch failed");
                let _ = SubtitleRepo::record_fetch_error(pool, sub.id, &reason).await;
                Err(SubtitleTextError::Fetch(reason))
            }
        }
    }

    async fn keep_fetched(
        &self,
        file: &PlayableFileInfo,
        fetched: &MediaSubtitleRecord,
        text: &str,
        save: bool,
    ) -> Result<(), MediaError> {
        let _turn = self.subtitle_files.lock().await;
        let Some(sub) = SubtitleRepo::get(&self.db_pool, fetched.id).await? else {
            return Ok(());
        };
        // Replaced while its text was on the way.
        let outdated = (sub.size_bytes, &sub.remote_id) != (fetched.size_bytes, &fetched.remote_id);
        if outdated
            || is_original(&sub)
            || !(save || sub.local_path.is_some() || self.exports_subtitles().await?)
        {
            return Ok(());
        }
        let path = self
            .write_kept(&file.local_or_strm_path, &sub, text)
            .await?;
        self.record_file(&sub, &path).await
    }

    async fn fetch_subtitle_bytes(
        &self,
        file: &PlayableFileInfo,
        sub: &MediaSubtitleRecord,
    ) -> Result<Vec<u8>, String> {
        if is_original(sub) {
            return self.file_text(sub).await.map(String::into_bytes);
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

    /// Fetches the subtitles of a video just organized or scanned again, in the background, when
    /// they are exported or `download` says so.
    pub fn queue_subtitles(&self, media_file_id: Uuid, download: bool) {
        let service = self.clone();
        tokio::spawn(async move {
            let result = async {
                if download || service.exports_subtitles().await? {
                    service.download_subtitles(media_file_id).await?;
                }
                Ok::<_, MediaError>(())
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
            if sub.fetched_at.is_some() || !fetchable(&file, &sub) {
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
    /// it can be stopped and run again at any time. Without `download` only the texts are moved.
    pub async fn store_subtitles_locally(
        &self,
        download: bool,
        progress: &watch::Sender<TaskProgress>,
        cancel: Option<&AtomicBool>,
    ) -> Result<SubtitleDownloadReport, MediaError> {
        let mut rows = SubtitleRepo::list_storable(&self.db_pool).await?;
        rows.retain(|row| download || row.in_database);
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
                    match self
                        .move_subtitle_to_file(&row.local_or_strm_path, sub)
                        .await
                    {
                        Ok(moved) => report.moved += usize::from(moved),
                        Err(err) => report.fail(format!("{}：{err}", sub.file_name)),
                    }
                    continue;
                }
                if sub.fetched_at.is_some() && self.file_text(sub).await.is_ok() {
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
                match self.save_subtitle(file, sub).await {
                    Ok(()) => {
                        report.downloaded += 1;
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

    /// Moves the subtitle files of a video along when its `.strm` is written to another folder.
    /// Fetches none, and leaves texts in the database to the subtitle download.
    pub(crate) async fn place_subtitles(
        &self,
        media_file_id: Uuid,
        strm_path: &Path,
    ) -> Result<(), MediaError> {
        let elsewhere = |sub: &MediaSubtitleRecord| {
            sub.fetched_at.is_some()
                && !is_original(sub)
                && sub
                    .local_path
                    .as_deref()
                    .is_some_and(|p| Path::new(p).parent() != strm_path.parent())
        };
        for sub in SubtitleRepo::list_for_file(&self.db_pool, media_file_id).await? {
            if !elsewhere(&sub) {
                continue;
            }
            let _turn = self.subtitle_files.lock().await;
            let Some(sub) = SubtitleRepo::get(&self.db_pool, sub.id)
                .await?
                .filter(&elsewhere)
            else {
                continue;
            };
            if let Ok(text) = self.file_text(&sub).await {
                let path = self.write_beside(strm_path, &sub, &text).await?;
                self.record_file(&sub, &path).await?;
            }
        }
        Ok(())
    }
}

/// Downloads a subtitle, connecting again when the drive drops the connection. An answer such as
/// 403 is final, and so is a timeout: a player may be waiting.
async fn download_capped(url: &str) -> Result<Vec<u8>, String> {
    let mut delays = (1..).zip(RECONNECT_DELAYS);
    loop {
        let err = match download_once(url).await {
            Ok(done) => return done,
            Err(err) => err.without_url(),
        };
        if err.is_timeout() {
            return Err("下载字幕失败：网盘响应超时".to_owned());
        }
        if let Some(status) = err.status() {
            return Err(format!("下载字幕失败：网盘返回 {}", status.as_u16()));
        }
        let reason = error_chain(&err);
        let Some((reconnect, delay)) = delays.next() else {
            tracing::warn!(%reason, "subtitle connection lost, giving up");
            return Err("下载字幕失败：网盘多次断开连接，请稍后再试".to_owned());
        };
        log_lost_connection(url, &reason, reconnect);
        tokio::time::sleep(delay).await;
    }
}

async fn download_once(url: &str) -> reqwest::Result<Result<Vec<u8>, String>> {
    let client = shared_default_client()?;
    let mut response = client
        .get(url)
        .timeout(Duration::from_secs(30))
        .header(reqwest::header::USER_AGENT, SUBTITLE_FETCH_UA)
        .send()
        .await?
        .error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_SUBTITLE_FETCH_BYTES {
            return Ok(Err("字幕文件超过 10 MiB 上限".to_owned()));
        }
    }
    Ok(Ok(body))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use meridian_core::{AppConfig, SecretVault, StoragePathsConfig};
    use meridian_db::{MediaFileRecord, MediaRepo, PgPool, SystemSettingsRepo};
    use meridian_storage::{
        DriveAccount, DriveEntry, DriveError, DriveHost, DriveLink, DrivePage, DriveSharePage,
        LocalFsService, StoragePool,
    };
    use serde_json::json;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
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

    /// Drops its first `drops` connections, then answers each with `answer`; counts them all.
    async fn flaky(drops: usize, answer: &'static str) -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/s?sig=secret", listener.local_addr().unwrap());
        let connections = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&connections);
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                if count.fetch_add(1, Ordering::SeqCst) < drops {
                    continue;
                }
                let _ = socket.read(&mut [0; 1024]).await;
                let _ = socket.write_all(answer.as_bytes()).await;
            }
        });
        (url, connections)
    }

    #[tokio::test]
    async fn a_dropped_download_is_repeated_and_a_refused_one_is_not() {
        let limit = RECONNECT_DELAYS.len();
        let fine = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntext";
        let denied = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let ((flaky_url, _), (denied_url, asked), (dead_url, tried)) =
            tokio::join!(flaky(limit, fine), flaky(0, denied), flaky(99, fine));
        let (late, refused, dead) = tokio::join!(
            download_capped(&flaky_url),
            download_capped(&denied_url),
            download_capped(&dead_url),
        );
        assert_eq!(late.unwrap(), b"text");
        assert_eq!(refused.unwrap_err(), "下载字幕失败：网盘返回 403");
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(
            dead.unwrap_err(),
            "下载字幕失败：网盘多次断开连接，请稍后再试"
        );
        assert_eq!(tried.load(Ordering::SeqCst), limit + 1);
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
        let service_paths = StoragePathsConfig {
            strm_root_dir: root.display().to_string(),
            ..StoragePathsConfig::default_for_roots(&[])
        };
        let configure = async |paths: &StoragePathsConfig| {
            SystemSettingsRepo::upsert_json(
                &pool,
                crate::organizer::STORAGE_PATHS_KEY,
                &json!(paths),
                None,
            )
            .await
            .unwrap();
        };
        configure(&service_paths).await;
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
        let store = async || service.download_subtitles(file_id).await.unwrap();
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

        // What an older version left in the database is read from there until it is moved. The
        // name it goes to is not one of another file.
        let beside = |name: &str| root.join(format!("Movie (2026).{name}"));
        std::fs::remove_file(beside("zh-CN.srt")).unwrap();
        std::fs::write(beside("zh-TW.srt"), "the user's own").unwrap();
        sqlx::query(
            "UPDATE media_subtitles SET content = 'legacy ' || file_name, local_path = NULL",
        )
        .execute(&pool)
        .await
        .unwrap();
        let legacy = ["legacy Movie.chs.srt", "legacy Movie.cht.srt"];
        assert_eq!(texts().await, legacy);
        // With no place to write to, the database keeps them and playback goes on.
        let progress = watch::Sender::new(TaskProgress::default());
        let away = root.with_extension("away");
        std::fs::rename(&root, &away).unwrap();
        std::fs::write(&root, "in the way").unwrap();
        let report = service
            .store_subtitles_locally(true, &progress, None)
            .await
            .unwrap();
        assert_eq!((report.moved, report.failed_count), (0, 2));
        assert_eq!(in_database().await, 2);
        assert_eq!(texts().await, legacy);
        std::fs::remove_file(&root).unwrap();
        std::fs::rename(&away, &root).unwrap();
        let report = service
            .store_subtitles_locally(true, &progress, None)
            .await
            .unwrap();
        assert_eq!((report.moved, report.downloaded), (2, 0));
        assert_eq!(in_database().await, 0);
        assert_eq!(texts().await, legacy);
        let read = |path: &Path| std::fs::read_to_string(path).unwrap();
        assert_eq!(read(&beside("zh-CN.srt")), legacy[0]);
        assert_eq!(read(&beside("zh-TW.srt")), "the user's own");
        assert_eq!(read(&beside("2.zh-TW.srt")), legacy[1]);
        let again = service
            .store_subtitles_locally(true, &progress, None)
            .await
            .unwrap();
        assert_eq!(
            (again.moved, again.downloaded, again.failed_count),
            (0, 0, 0)
        );

        // The files go along to another STRM folder, and are the only copy.
        let moved = root.join("moved").join("Movie (2026).strm");
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        service.place_subtitles(file_id, &moved).await.unwrap();
        assert_eq!(texts().await, legacy);
        assert!(!beside("zh-CN.srt").exists() && !beside("2.zh-TW.srt").exists());
        assert_eq!(
            read(&moved.with_file_name("Movie (2026).zh-CN.srt")),
            legacy[0]
        );
        service.place_subtitles(file_id, &strm).await.unwrap();
        assert_eq!(texts().await, legacy);
        assert_eq!(
            std::fs::read_dir(moved.parent().unwrap()).unwrap().count(),
            0
        );

        // An edit made by hand shows.
        std::fs::write(beside("zh-CN.srt"), "edited").unwrap();
        assert_eq!(texts().await, ["edited", legacy[1]]);

        // A generated subtitle goes straight into a file and leads the list.
        let generated = |content| GeneratedSubtitle {
            file_name: "Movie.zh-CN.srt",
            format: "srt",
            language: "zh-Hans",
            label: "AI",
            content,
        };
        let playable = async || {
            PlaybackRepo::get_playable_file(&pool, file_id)
                .await
                .unwrap()
                .unwrap()
        };
        let file = playable().await;
        for content in ["first", "second"] {
            service
                .store_generated_subtitle(&file, &generated(content))
                .await
                .unwrap();
        }
        assert_eq!(texts().await, ["second", "edited", legacy[1]]);
        assert_eq!(read(&beside("2.zh-CN.srt")), "second");
        // Its folder away, it stays listed; its file deleted by hand, it does not.
        let ai = SubtitleRepo::list_for_file(&pool, file_id)
            .await
            .unwrap()
            .remove(0);
        std::fs::rename(&root, &away).unwrap();
        assert!(service.subtitle_text(&file, &ai).await.is_err());
        std::fs::rename(&away, &root).unwrap();
        assert_eq!(service.subtitle_text(&file, &ai).await.unwrap(), "second");
        std::fs::remove_file(beside("2.zh-CN.srt")).unwrap();
        assert!(service.subtitle_text(&file, &ai).await.is_err());
        let ai = SubtitleRepo::get(&pool, ai.id).await.unwrap().unwrap();
        assert!(!readable(&file, &ai));

        // A subtitle of the user's own is neither copied nor touched, also when a text in the
        // database is dropped for it.
        sqlx::query("DELETE FROM media_subtitles")
            .execute(&pool)
            .await
            .unwrap();
        let own = root.join("own.srt");
        std::fs::write(&own, "mine").unwrap();
        sqlx::query("INSERT INTO media_subtitles (media_file_id, file_name, format, label, local_path, content, fetched_at) VALUES ($1, 'own.srt', 'srt', 'x', $2, 'cached', now())")
            .bind(file_id)
            .bind(own.display().to_string())
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(texts().await, ["mine"]);
        service
            .store_subtitles_locally(true, &progress, None)
            .await
            .unwrap();
        service.place_subtitles(file_id, &moved).await.unwrap();
        assert_eq!((in_database().await, read(&own)), (0, "mine".to_owned()));
        assert_eq!(texts().await, ["mine"]);

        // With the export off, what is fetched is served and not kept; a generated subtitle
        // has no other source and is. A video without a `.strm` has a place for it all the same.
        configure(&StoragePathsConfig {
            export_subtitles: false,
            ..service_paths.clone()
        })
        .await;
        service.invalidate_storage_paths_cache().await;
        sqlx::query("DELETE FROM media_subtitles")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE media_files SET local_or_strm_path = '115://a/m/Movie (2026)/Movie (2026).mkv'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut only = input.clone();
        only.companion_subtitles = vec![sidecar("Movie.srt", "s4", 4)];
        service.refresh_sidecars(&existing, &only).await.unwrap();
        assert_eq!(texts().await, ["four"]);
        assert_eq!(texts().await, ["four"]);
        let sub = SubtitleRepo::list_for_file(&pool, file_id)
            .await
            .unwrap()
            .remove(0);
        assert_eq!((sub.local_path, sub.fetched_at), (None, None));
        assert_eq!(in_database().await, 0);
        service
            .store_generated_subtitle(&playable().await, &generated("ai"))
            .await
            .unwrap();
        assert_eq!(texts().await, ["ai", "four"]);
        assert_eq!(
            read(&root.join("m/Movie (2026)/Movie (2026).zh-CN.srt")),
            "ai"
        );
        // Asked for, the fetched one is kept too.
        let report = service
            .store_subtitles_locally(true, &progress, None)
            .await
            .unwrap();
        assert_eq!((report.downloaded, report.failed_count), (1, 0));
        assert_eq!(read(&root.join("m/Movie (2026)/Movie (2026).srt")), "four");

        // Undo and deletion know the written files, each listed once.
        let mut listed: Vec<String> = sqlx::query_scalar(
            "SELECT jsonb_array_elements_text(rollback_payload -> 'generated_local_paths') FROM organize_logs",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let count = listed.len();
        listed.sort();
        listed.dedup();
        assert_eq!(listed.len(), count);
        for kept in SubtitleRepo::list_for_file(&pool, file_id).await.unwrap() {
            assert!(listed.contains(&kept.local_path.unwrap()));
        }

        // A generated subtitle keeps its text whatever the drive holds under its name.
        input.companion_subtitles[0] = sidecar("Movie.zh-CN.srt", "s6", 9);
        input.companion_subtitles.truncate(1);
        service.refresh_sidecars(&existing, &input).await.unwrap();
        assert!(known().await["Movie.zh-CN.srt"].generated);
        assert_eq!(texts().await, ["ai", "four"]);

        // Beside a local video it goes by the name it is listed as.
        sqlx::query("DELETE FROM media_subtitles")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE media_files SET storage_node_id = NULL, local_or_strm_path = $1")
            .bind(root.join("local/Film.mkv").display().to_string())
            .execute(&pool)
            .await
            .unwrap();
        service
            .store_generated_subtitle(&playable().await, &generated("local"))
            .await
            .unwrap();
        assert_eq!(read(&root.join("local/Movie.zh-CN.srt")), "local");
        assert_eq!(texts().await, ["local"]);

        std::fs::remove_dir_all(&root).unwrap();
    }
}
