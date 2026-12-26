//! Turns the 0-byte share files of a title or of whole shares into files saved in the 115 drive (分享入库 → 转存入库).
//!
//! Each share file is saved into the folder the organizer would have moved it to (library
//! root → classification folders → title folder, read off its `.strm` path) and renamed to the
//! organized name. Its share node is then replaced by the saved file in one transaction, so the
//! media file, its `.strm` and watch history stay as they are; playback switches from share
//! links to the drive file.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use meridian_db::{
    LibraryPreviewRepo, OutboxRepo, PlaybackRepo, SavedCloudFile, ShareBackedFile, ShareKey,
    ShareRepo, SubtitleRepo, parse_share_node_file_id,
};
use meridian_media::TaskProgress;
use meridian_storage::{FsEntry, P115FsService};
use serde::Serialize;
use tokio::sync::watch;
use uuid::Uuid;

use crate::acquisition::workspace_config;
use crate::state::AppState;

/// A saved share shows up in the target folder after a short delay.
const FIND_ATTEMPTS: u32 = 12;
const FIND_INTERVAL: Duration = Duration::from_secs(5);
const LIST_PAGE_SIZE: u32 = 200;
const LIST_MAX_PAGES: u64 = 10;

/// Outcome of converting one title or a selection of shares.
#[derive(Debug, Default, Serialize)]
pub struct ConvertReport {
    pub converted: usize,
    /// Files that could not be converted, with the reason.
    pub failed: Vec<String>,
}

/// `电影/外语电影` from a library root such as `/media/电影/外语电影` (same rule as the organizer).
fn library_subpath(root_path: &str, name: &str) -> Vec<String> {
    let trimmed = root_path.trim().trim_start_matches('/');
    let stripped = trimmed.strip_prefix("media/").unwrap_or(trimmed);
    let segs: Vec<String> = stripped
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .map(str::to_owned)
        .collect();
    if segs.is_empty() {
        let fallback = name.trim().replace(['/', '\\'], "_");
        return vec![if fallback.is_empty() {
            "library".to_owned()
        } else {
            fallback
        }];
    }
    segs
}

fn extension(name: &str) -> &str {
    name.rsplit_once('.').map_or("mkv", |(_, e)| e)
}

/// Where the saved file goes: folders under the target root and the file name.
fn destination(file: &ShareBackedFile, with_library_folders: bool) -> (Vec<String>, String) {
    let lib = library_subpath(&file.library_root_path, &file.library_name);
    let path = file.local_or_strm_path.replace('\\', "/");
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    // The title folders follow the library folders in the `.strm` path.
    let after_lib = parts
        .windows(lib.len())
        .position(|w| w.iter().zip(&lib).all(|(a, b)| a == b))
        .map(|i| &parts[i + lib.len()..])
        .filter(|rest| rest.len() >= 2);
    let (folders, name) = if let Some(rest) = after_lib {
        let (file_name, dirs) = rest.split_last().unwrap_or((&"", &[]));
        let stem = file_name
            .strip_suffix(".strm")
            .map_or_else(
                || file_name.rsplit_once('.').map_or(*file_name, |(s, _)| s),
                |s| s,
            )
            .to_owned();
        (
            dirs.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
            format!("{stem}.{}", extension(&file.node_name)),
        )
    } else {
        let folder = match file.item_year {
            Some(y) => format!("{} ({y})", file.item_title),
            None => file.item_title.clone(),
        };
        (
            vec![folder.replace(['/', '\\'], "_")],
            file.node_name.clone(),
        )
    };
    let mut segments = if with_library_folders {
        lib
    } else {
        Vec::new()
    };
    segments.extend(folders);
    (segments, name)
}

fn same_file(entry: &FsEntry, file: &ShareBackedFile) -> bool {
    if entry.is_dir {
        return false;
    }
    match (entry.sha1.as_deref(), file.sha1.as_deref()) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => {
            entry.name == file.node_name
                && i64::try_from(entry.size_bytes).ok() == Some(file.size_bytes)
        }
    }
}

async fn list_all(fs: &P115FsService, account: Uuid, cid: &str) -> Result<Vec<FsEntry>, String> {
    let mut out = Vec::new();
    for page in 1..=LIST_MAX_PAGES {
        let listed = fs
            .list_dir(account, Some(cid), page, LIST_PAGE_SIZE, false, None)
            .await
            .map_err(|e| e.to_string())?;
        let n = listed.items.len();
        out.extend(listed.items);
        if n < LIST_PAGE_SIZE as usize || out.len() as u64 >= listed.total {
            break;
        }
    }
    Ok(out)
}

/// One target folder: files from the same share that go into the same folder.
struct Batch {
    base_cid: u64,
    account: Uuid,
    share_code: String,
    receive_code: Option<String>,
    segments: Vec<String>,
    files: Vec<(ShareBackedFile, String)>,
}

async fn run_batch(
    state: &AppState,
    fs: &P115FsService,
    batch: Batch,
    dir_cache: &tokio::sync::Mutex<HashMap<(u64, String), u64>>,
    report: &mut ConvertReport,
    cancel: &AtomicBool,
) {
    let fail_all = |report: &mut ConvertReport, files: &[(ShareBackedFile, String)], why: &str| {
        for (f, _) in files {
            report.failed.push(format!("{}：{why}", f.node_name));
        }
    };
    let dest = match fs
        .ensure_dir_path(batch.account, batch.base_cid, &batch.segments, dir_cache)
        .await
    {
        Ok(cid) => cid.to_string(),
        Err(err) => return fail_all(report, &batch.files, &err.to_string()),
    };

    // A previous attempt may already have saved some of the files.
    let existing = list_all(fs, batch.account, &dest).await.unwrap_or_default();
    let to_receive: Vec<String> = batch
        .files
        .iter()
        .filter(|(f, _)| !existing.iter().any(|e| same_file(e, f)))
        .filter_map(|(f, _)| parse_share_node_file_id(&f.remote_id).map(|id| id.to_string()))
        .collect();
    if !to_receive.is_empty() {
        let link = format!("https://115cdn.com/s/{}", batch.share_code);
        if let Err(err) = fs
            .share_receive(
                batch.account,
                &link,
                batch.receive_code.as_deref(),
                &to_receive,
                &dest,
            )
            .await
        {
            return fail_all(report, &batch.files, &err.to_string());
        }
    }

    let mut pending = batch.files;
    for attempt in 0..FIND_ATTEMPTS {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if attempt > 0 {
            tokio::time::sleep(FIND_INTERVAL).await;
        }
        let Ok(entries) = list_all(fs, batch.account, &dest).await else {
            continue;
        };
        let mut still = Vec::new();
        for (file, target_name) in pending {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let Some(entry) = entries.iter().find(|e| same_file(e, &file)) else {
                still.push((file, target_name));
                continue;
            };
            let mut name = entry.name.clone();
            if name != target_name {
                match fs.rename(batch.account, &entry.id, &target_name).await {
                    Ok(()) => name.clone_from(&target_name),
                    Err(err) => {
                        tracing::warn!(error = %err, "share convert: rename failed, keeping the shared name");
                    }
                }
            }
            cache_subtitles(state, file.media_file_id).await;
            let saved = SavedCloudFile {
                remote_id: &entry.id,
                parent_cid: &dest,
                pickcode: entry.pickcode.as_deref(),
                sha1: entry.sha1.as_deref().or(file.sha1.as_deref()),
                name: &name,
                size_bytes: i64::try_from(entry.size_bytes).unwrap_or(file.size_bytes),
            };
            match LibraryPreviewRepo::relink_to_saved_file(
                state.db.pool(),
                file.node_id,
                batch.account,
                &saved,
            )
            .await
            {
                Ok(()) => {
                    report.converted += 1;
                    let path = file.local_or_strm_path.into();
                    (state.media_pipeline).queue_subtitles(file.media_file_id, path, false);
                }
                Err(err) => report.failed.push(format!("{}：{err}", file.node_name)),
            }
        }
        pending = still;
        if pending.is_empty() {
            return;
        }
    }
    fail_all(
        report,
        &pending,
        "转存后在目标目录里没有找到文件，请稍后重试",
    );
}

/// Converts every share file of the title `item_id`, one destination folder at a time.
pub(crate) async fn convert(
    state: &AppState,
    item_id: Uuid,
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> Result<ConvertReport, String> {
    let files = LibraryPreviewRepo::share_backed_files(state.db.pool(), Some(item_id), None)
        .await
        .map_err(|e| e.to_string())?;
    if files.is_empty() {
        return Err("这部作品没有分享入库的文件".to_owned());
    }
    convert_files(state, files, progress, cancel).await
}

/// Converts every library file served from `shares`. A share nothing uses any more afterwards
/// leaves the share records.
pub(crate) async fn convert_shares(
    state: &AppState,
    shares: &[ShareKey],
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> Result<ConvertReport, String> {
    let pool = state.db.pool();
    let mut files = Vec::new();
    for share in shares {
        files.extend(
            LibraryPreviewRepo::share_backed_files(pool, None, Some(share))
                .await
                .map_err(|e| e.to_string())?,
        );
    }
    let report = convert_files(state, files, progress, cancel).await?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(report);
    }
    let scanning = OutboxRepo::active_keys(pool, "media.scan")
        .await
        .map_err(|e| e.to_string())?;
    for share in shares {
        // A running scan of the share may be about to use nodes that look unused now.
        let prefix = format!("share-scan:{}:{}:", share.account_id, share.share_code);
        if scanning.iter().any(|key| key.starts_with(&prefix)) {
            continue;
        }
        ShareRepo::delete_unused_nodes(pool, share.account_id, &share.share_code)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(report)
}

async fn convert_files(
    state: &AppState,
    files: Vec<ShareBackedFile>,
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> Result<ConvertReport, String> {
    let workspace = workspace_config(state).await?;
    let mut report = ConvertReport::default();
    let mut batches: BTreeMap<(u64, Uuid, String, Vec<String>), Batch> = BTreeMap::new();
    for file in files {
        if !file.share_valid {
            report
                .failed
                .push(format!("{}：分享已失效，无法转存", file.node_name));
            continue;
        }
        let lib_override = file
            .library_target_root_cid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let root = lib_override
            .or(workspace.library_root_cid.as_deref().map(str::trim))
            .filter(|s| !s.is_empty() && *s != "0")
            .ok_or_else(|| {
                format!(
                    "媒体库「{}」和「115 默认工作目录 → 整理后媒体库根目录」都没有设置，无法转存",
                    file.library_name
                )
            })?;
        let base_cid: u64 = root
            .parse()
            .map_err(|_| format!("无效的目标根目录 CID：{root}"))?;
        let (segments, name) = destination(&file, lib_override.is_none());
        let key = (
            base_cid,
            file.account_id,
            file.share_code.clone(),
            segments.clone(),
        );
        batches
            .entry(key)
            .or_insert_with(|| Batch {
                base_cid,
                account: file.account_id,
                share_code: file.share_code.clone(),
                receive_code: file.share_receive_code.clone(),
                segments,
                files: Vec::new(),
            })
            .files
            .push((file, name));
    }
    let fs = state.p115_fs();
    let cache = tokio::sync::Mutex::new(HashMap::new());
    let total = report.failed.len() + batches.values().map(|b| b.files.len()).sum::<usize>();
    for batch in batches.into_values() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        progress.send_replace(TaskProgress {
            done: report.converted + report.failed.len(),
            total,
            current: batch.segments.last().cloned(),
        });
        run_batch(state, &fs, batch, &cache, &mut report, cancel).await;
    }
    Ok(report)
}

/// Stores the sidecar subtitles of a share file locally while the share still
/// reaches them: only the video is saved into the drive, so afterwards they could not be
/// read any more.
async fn cache_subtitles(state: &AppState, media_file_id: Uuid) {
    let pool = state.db.pool();
    let (Ok(Some(file)), Ok(subs)) = (
        PlaybackRepo::get_playable_file(pool, media_file_id).await,
        SubtitleRepo::list_for_file(pool, media_file_id).await,
    ) else {
        return;
    };
    for sub in subs.iter().filter(|s| s.fetched_at.is_none()) {
        if let Err(err) = state.media_pipeline.subtitle_text(&file, sub).await {
            tracing::warn!(subtitle_id = %sub.id, %err, "share convert: caching subtitle failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> ShareBackedFile {
        ShareBackedFile {
            media_file_id: Uuid::nil(),
            local_or_strm_path: path.to_owned(),
            node_id: Uuid::nil(),
            account_id: Uuid::nil(),
            remote_id: "share:abc:1".to_owned(),
            share_code: "abc".to_owned(),
            share_receive_code: None,
            share_valid: true,
            node_name: "Project.Hail.Mary.2026.2160p.Remux-XH.mkv".to_owned(),
            sha1: None,
            size_bytes: 1,
            library_name: "外语电影".to_owned(),
            library_root_path: "/media/电影/外语电影".to_owned(),
            library_target_root_cid: None,
            item_title: "挽救计划".to_owned(),
            item_year: Some(2026),
        }
    }

    #[test]
    fn destination_follows_the_strm_layout() {
        let f = file(
            "/data/mounts/strm/电影/外语电影/挽救计划 (2026) [tmdbid=687163]/挽救计划 (2026) - 2160p.DV HDR10.HEVC.strm",
        );
        let (segs, name) = destination(&f, true);
        assert_eq!(
            segs,
            ["电影", "外语电影", "挽救计划 (2026) [tmdbid=687163]"]
        );
        assert_eq!(name, "挽救计划 (2026) - 2160p.DV HDR10.HEVC.mkv");
        let (segs, _) = destination(&f, false);
        assert_eq!(segs, ["挽救计划 (2026) [tmdbid=687163]"]);
    }

    #[test]
    fn series_keep_their_season_folder() {
        let mut f = file("/strm/剧集/国产剧/三体 (2023)/Season 01/三体 - S01E01.strm");
        f.library_root_path = "/media/剧集/国产剧".to_owned();
        let (segs, name) = destination(&f, true);
        assert_eq!(segs, ["剧集", "国产剧", "三体 (2023)", "Season 01"]);
        assert_eq!(name, "三体 - S01E01.mkv");
    }

    #[test]
    fn unknown_layout_falls_back_to_a_title_folder() {
        let f = file("/elsewhere/x.strm");
        let (segs, name) = destination(&f, true);
        assert_eq!(segs, ["电影", "外语电影", "挽救计划 (2026)"]);
        assert_eq!(name, f.node_name);
    }
}
