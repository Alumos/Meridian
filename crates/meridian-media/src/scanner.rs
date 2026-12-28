//! Incremental 115 life-event cursor synchronization, controlled 115 directory BFS scanning,
//! and sandboxed local directory traversal (`DOC-08` §5).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use meridian_db::{
    BatchShareNodeItem, DRIVE_HANDLE_START, HandledShareFingerprint, IndexedFileFingerprint,
    MediaRepo, PgPool, UpsertStorageNodeParams, share_node_remote_id,
};
use meridian_storage::{LocalFsService, ProtectedCidSet, StorageError, StoragePool};
use p115_client::{FsNode, P115Client, ShareNode};
use p115_fs::iter_life_events;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::error::MediaError;
use crate::recognize::l0_filter::{
    MAX_TEXT_SUBTITLE_BYTES, is_companion_subtitle_name, is_supported_video_name,
    is_text_subtitle_extension,
};
use crate::recognize::types::{CompanionSubtitle, MediaCandidateInput};

pub(crate) fn stop_requested(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

type LifeEventDirectory = (Vec<FsNode>, Option<String>, Option<String>, bool);
const DIRECTORY_BATCH: usize = 200;

/// Default per-batch file discovery limit to prevent accidental whole-drive blasts.
pub const DEFAULT_SCAN_MAX_ITEMS: usize = 500;

/// Collected media files and cursor metadata produced by a scan run.
#[derive(Debug, Clone, Default)]
pub struct ScanBatchResult {
    pub items: Vec<MediaCandidateInput>,
    pub skipped_dirs: usize,
    pub fallback_to_dir_scan: bool,
    pub notices: Vec<String>,
    pub share_continuation: Option<ShareScanCursor>,
}

/// Incrementally consumes 115 `life_list` activity events from persisted `storage_sync_cursors`.
///
/// `OpenAPI` credentials lack the `life_list` endpoint or expired cursors automatically signal
/// `fallback_to_dir_scan = true` so callers drop smoothly to controlled directory reconciliation.
#[allow(clippy::too_many_lines)]
pub async fn scan_p115_life_events(
    pool: &PgPool,
    storage_pool: &StoragePool,
    account_id: Uuid,
    watched_cids: &[u64],
    max_items: usize,
) -> Result<ScanBatchResult, MediaError> {
    let auth_mode = storage_pool.client_auth_mode(account_id).await?;
    if auth_mode == "plugin" {
        return Ok(ScanBatchResult {
            fallback_to_dir_scan: true,
            ..ScanBatchResult::default()
        });
    }
    if auth_mode != "cookie" {
        return Ok(ScanBatchResult {
            fallback_to_dir_scan: true,
            notices: vec![
                "当前 115 账号采用 OpenAPI 授权（不支持生活事件游标），已自动切换为受控目录增量扫描"
                    .to_owned(),
            ],
            ..ScanBatchResult::default()
        });
    }

    let existing_cursor = MediaRepo::get_sync_cursor(pool, account_id, "life_events").await?;
    let start_cursor = existing_cursor
        .as_ref()
        .and_then(|c| c.last_event_cursor.parse::<i64>().ok())
        .unwrap_or(0);

    let client = storage_pool.client_for(account_id).await?;
    let mut stream = iter_life_events(client.clone(), start_cursor);
    let watched_set: HashSet<u64> = watched_cids.iter().copied().filter(|&c| c != 0).collect();

    let mut raw_events = Vec::new();
    while let Some(next_res) = stream.next_item().await {
        match next_res {
            Ok(evt) => {
                raw_events.push(evt);
                if raw_events.len() >= max_items.saturating_mul(4) {
                    break;
                }
            }
            Err(err) => {
                let _ = MediaRepo::upsert_sync_cursor(
                    pool,
                    account_id,
                    "life_events",
                    &start_cursor.to_string(),
                    None,
                    true,
                )
                .await;
                return Ok(ScanBatchResult {
                    fallback_to_dir_scan: true,
                    notices: vec![format!(
                        "115 生活事件游标拉取受限或过期（{err}），已自动降级为目录对账扫描"
                    )],
                    ..ScanBatchResult::default()
                });
            }
        }
    }

    let new_cursor = stream.cursor();
    let now_utc = OffsetDateTime::now_utc();
    MediaRepo::upsert_sync_cursor(
        pool,
        account_id,
        "life_events",
        &new_cursor.to_string(),
        Some(now_utc),
        false,
    )
    .await?;

    let mut items = Vec::new();
    let mut dir_cache: HashMap<u64, LifeEventDirectory> = HashMap::new();
    let mut seen_file_ids = HashSet::new();

    for evt in raw_events {
        let Some(fid) = evt.file_id else {
            continue;
        };
        let Some(ref fname) = evt.file_name else {
            continue;
        };
        if !is_supported_video_name(fname) || !seen_file_ids.insert(fid) {
            continue;
        }
        let parent_cid = evt.parent_id.unwrap_or(0);
        if parent_cid == 0 {
            continue;
        }
        if let std::collections::hash_map::Entry::Vacant(entry) = dir_cache.entry(parent_cid) {
            match client.fs_files(parent_cid, 0, 200).await {
                Ok(page) => {
                    let inside = page
                        .path
                        .iter()
                        .any(|crumb| watched_set.contains(&crumb.cid));
                    let mut path = page.path.into_iter().rev();
                    let parent = path.next().map(|crumb| crumb.name);
                    let grandparent = path.next().map(|crumb| crumb.name);
                    entry.insert((page.items, parent, grandparent, inside));
                }
                Err(_) if !watched_set.is_empty() && !watched_set.contains(&parent_cid) => continue,
                Err(_) => {}
            }
        }
        let cached = dir_cache.get(&parent_cid);
        if !watched_set.is_empty()
            && !watched_set.contains(&parent_cid)
            && !cached.is_some_and(|entry| entry.3)
        {
            continue;
        }
        let siblings = cached.map_or(&[][..], |entry| entry.0.as_slice());
        let parent_dir_name = cached.and_then(|entry| entry.1.clone());
        let grandparent_dir_name = cached.and_then(|entry| entry.2.clone());
        let matched_node = siblings.iter().find(|n| n.id == fid);
        let size_bytes = matched_node.map_or(evt.size_bytes, |n| n.size_bytes);
        let pickcode = matched_node
            .and_then(|n| n.pickcode.clone())
            .or(evt.pickcode);
        let sha1 = matched_node.and_then(|n| n.sha1.clone()).or(evt.sha1);

        let node_rec = MediaRepo::upsert_storage_node(
            pool,
            UpsertStorageNodeParams {
                account_id,
                parent_node_id: None,
                remote_id: &fid.to_string(),
                pickcode: pickcode.as_deref(),
                sha1: sha1.as_deref(),
                name: fname,
                is_dir: false,
                size_bytes: i64::try_from(size_bytes).unwrap_or(i64::MAX),
                remote_mtime: OffsetDateTime::from_unix_timestamp(evt.created_at).ok(),
            },
        )
        .await?;

        let companions = extract_115_companions(fname, siblings);
        let sibling_names: Vec<String> = siblings
            .iter()
            .filter(|n| !n.is_dir)
            .take(5)
            .map(|n| n.name.clone())
            .collect();

        items.push(MediaCandidateInput {
            file_name: fname.clone(),
            full_path: format!(
                "115://{account_id}/{}/{fname}",
                parent_dir_name
                    .as_deref()
                    .unwrap_or(&parent_cid.to_string())
            ),
            parent_dir: parent_dir_name,
            grandparent_dir: grandparent_dir_name,
            size_bytes,
            sha1,
            pickcode,
            remote_id: Some(fid.to_string()),
            parent_cid: Some(parent_cid.to_string()),
            storage_account_id: Some(account_id),
            storage_node_id: Some(node_rec.id),
            sibling_names,
            companion_subtitles: companions,
            nfo_content: None,
            transfer_anchor: None,
            current_name: None,
        });
        if items.len() >= max_items {
            break;
        }
    }

    Ok(ScanBatchResult {
        items,
        ..ScanBatchResult::default()
    })
}

/// Scans a non-root 115 directory tree via bounded BFS (`root_cid == 0` is blocked).
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub(crate) async fn scan_p115_directory_with_cancel(
    pool: &PgPool,
    storage_pool: &StoragePool,
    account_id: Uuid,
    root_cid: u64,
    max_items: usize,
    cancel: Option<&AtomicBool>,
) -> Result<ScanBatchResult, MediaError> {
    ProtectedCidSet::assert_writable_target(root_cid)?;
    let client = storage_pool.cloud_client_for(account_id).await?;
    let limit = max_items.clamp(1, 2000);

    let mut skipped_indexed = 0;
    let root_page = client.fs_files(root_cid, 0, 1).await?;
    let root_name = root_page
        .path
        .last()
        .map_or_else(|| root_cid.to_string(), |b| b.name.clone());
    let root_parent_name = root_page
        .path
        .len()
        .checked_sub(2)
        .and_then(|idx| root_page.path.get(idx))
        .map(|b| b.name.clone());

    let mut queue: VecDeque<(u64, String, Option<String>)> = VecDeque::new();
    queue.push_back((root_cid, root_name, root_parent_name));

    let mut items = Vec::new();
    let mut visited = HashSet::new();
    let mut skipped_dirs = 0_usize;

    while let Some((dir_cid, dir_name, parent_dir_name)) = queue.pop_front() {
        if stop_requested(cancel) {
            break;
        }
        if !visited.insert(dir_cid) {
            continue;
        }
        if is_disc_dir_name(&dir_name) {
            skipped_dirs += 1;
            continue;
        }

        let mut dir_entries = Vec::new();
        let mut stream = client.iter_dir(dir_cid, 200);
        while !stop_requested(cancel)
            && let Some(entry_res) = stream.next_item().await
        {
            let entry = entry_res.map_err(StorageError::from)?;
            if entry.is_dir {
                queue.push_back((entry.id, entry.name.clone(), Some(dir_name.clone())));
            } else {
                dir_entries.push(entry);
            }
        }

        let sibling_names: Vec<String> = dir_entries
            .iter()
            .filter(|e| is_supported_video_name(&e.name))
            .take(5)
            .map(|e| e.name.clone())
            .collect();

        for entries in dir_entries.chunks(DIRECTORY_BATCH) {
            if stop_requested(cancel) {
                break;
            }
            let batch = entries
                .iter()
                .filter(|node| is_supported_video_name(&node.name))
                .map(|node| (node.id.to_string(), node))
                .collect::<Vec<_>>();
            let ids = batch.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
            let indexed =
                MediaRepo::list_indexed_p115_fingerprints_for_ids(pool, account_id, &ids).await?;
            let mut changed = Vec::new();
            for (remote_id, node) in batch {
                if stop_requested(cancel) {
                    break;
                }
                let companions = extract_115_companions(&node.name, &dir_entries);
                // Plugin drives have no content hash; a replaced file gets a new id there.
                let unchanged = if node.id >= DRIVE_HANDLE_START {
                    is_unchanged_share
                } else {
                    is_unchanged_p115
                };
                if indexed.get(&remote_id).is_some_and(|fp| {
                    unchanged(fp, node.size_bytes, node.sha1.as_deref(), &companions)
                }) {
                    skipped_indexed += 1;
                    continue;
                }
                changed.push((remote_id, node, companions));
                if items.len() + changed.len() >= limit {
                    break;
                }
            }
            let params = changed
                .iter()
                .map(|(remote_id, node, _)| UpsertStorageNodeParams {
                    account_id,
                    parent_node_id: None,
                    remote_id,
                    pickcode: node.pickcode.as_deref(),
                    sha1: node.sha1.as_deref(),
                    name: &node.name,
                    is_dir: false,
                    size_bytes: i64::try_from(node.size_bytes).unwrap_or(i64::MAX),
                    remote_mtime: node
                        .mtime
                        .and_then(|ts| OffsetDateTime::from_unix_timestamp(ts).ok()),
                })
                .collect::<Vec<_>>();
            let node_ids = MediaRepo::upsert_p115_nodes_batch(pool, account_id, &params).await?;
            for (remote_id, node, companions) in changed {
                let id = node_ids.get(&remote_id).copied().ok_or_else(|| {
                    meridian_db::DbError::Core("115 节点批量写入未返回 ID".to_owned())
                })?;
                items.push(MediaCandidateInput {
                    file_name: node.name.clone(),
                    full_path: format!("115://{account_id}/{dir_name}/{}", node.name),
                    parent_dir: Some(dir_name.clone()),
                    grandparent_dir: parent_dir_name.clone(),
                    size_bytes: node.size_bytes,
                    sha1: node.sha1.clone(),
                    pickcode: node.pickcode.clone(),
                    remote_id: Some(remote_id),
                    parent_cid: Some(dir_cid.to_string()),
                    storage_account_id: Some(account_id),
                    storage_node_id: Some(id),
                    sibling_names: sibling_names.clone(),
                    companion_subtitles: companions,
                    nfo_content: None,
                    transfer_anchor: None,
                    current_name: None,
                });
            }
            if items.len() >= limit {
                return Ok(ScanBatchResult {
                    items,
                    skipped_dirs,
                    notices: directory_notices(skipped_indexed, Some(limit)),
                    ..ScanBatchResult::default()
                });
            }
        }
    }

    Ok(ScanBatchResult {
        items,
        skipped_dirs,
        notices: directory_notices(skipped_indexed, None),
        ..ScanBatchResult::default()
    })
}

const SHARE_SNAP_PAGE_SIZE: u32 = 1000;
const SHARE_DIR_MAX_PAGES: usize = 200;
const SHARE_BATCH_MAX_SNAP_PAGES: usize = 200;
const MAX_SHARE_DEPTH: u16 = 32;

/// A selection inside a 115 share to ingest as 0-byte playable nodes (`FR-02`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareScanSource {
    pub share_code: String,
    pub receive_code: Option<String>,
    /// Share directory the selection was made in (`"0"` = share root).
    #[serde(default)]
    pub cid: String,
    /// Display name of `cid` (breadcrumb label); the share title is used at the root.
    #[serde(default)]
    pub dir_name: Option<String>,
    /// Selected entry ids inside `cid`; empty means everything in `cid`.
    #[serde(default)]
    pub file_ids: Vec<String>,
}

/// One internal traversal checkpoint. Directory listings themselves are not persisted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareDirCursor {
    cid: u64,
    dir_name: String,
    parent_dir_name: Option<String>,
    depth: u16,
    next_entry_index: usize,
    exhausted: bool,
    selected_ids: Vec<u64>,
}

/// Internal cursor passed between jobs for the same share selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareScanCursor {
    pub batch_index: u32,
    #[serde(default)]
    pub sorted: bool,
    pending_dirs: Vec<ShareDirCursor>,
    pub share_title: Option<String>,
}

struct ShareDirListing {
    entries: Vec<ShareNode>,
    title: Option<String>,
    pages: usize,
    incomplete: Option<(u64, u64)>,
}

struct ActiveShareDir {
    cursor: ShareDirCursor,
    listing: Option<Vec<ShareNode>>,
    sibling_names: Vec<String>,
}

impl From<ShareDirCursor> for ActiveShareDir {
    fn from(cursor: ShareDirCursor) -> Self {
        Self {
            cursor,
            listing: None,
            sibling_names: Vec::new(),
        }
    }
}

/// Walks a batch inside a 115 share and records virtual nodes, without moving or saving any file.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub(crate) async fn scan_p115_share_with_cancel(
    pool: &PgPool,
    storage_pool: &StoragePool,
    account_id: Uuid,
    source: &ShareScanSource,
    max_items: usize,
    cursor: Option<&ShareScanCursor>,
    mut on_progress: impl FnMut(String),
    cancel: Option<&AtomicBool>,
) -> Result<ScanBatchResult, MediaError> {
    let client = storage_pool.client_for(account_id).await?;
    let code = source.share_code.as_str();
    let receive = source.receive_code.as_deref();
    let (indexed, handled, deleted) = tokio::try_join!(
        MediaRepo::list_indexed_share_fingerprints(pool, account_id, code),
        MediaRepo::list_handled_share_fingerprints(pool, account_id, code),
        MediaRepo::list_deleted_share_fingerprints(pool, code),
    )?;
    on_progress("正在扫描分享目录…".to_owned());
    let (mut report, ids) = walk_share_batch(
        account_id, source, cursor, max_items.clamp(1, 2000), SHARE_BATCH_MAX_SNAP_PAGES,
        &indexed, &handled, &deleted, cancel, |cid| list_share_dir_all(&client, code, receive, cid, cancel),
        |dirs, found, indexed, handled| on_progress(format!("正在扫描分享（已扫 {dirs} 个目录 · 发现 {found} 个候选 · 跳过 {indexed} 个已入库、{handled} 个已有整理记录）")),
    ).await?;
    if stop_requested(cancel) {
        report.share_continuation = None;
    } else if !report.items.is_empty() {
        let nodes: Vec<_> = report
            .items
            .iter()
            .zip(&ids)
            .map(|(input, &file_id)| BatchShareNodeItem {
                file_id,
                sha1: input.sha1.as_deref(),
                name: &input.file_name,
                size_bytes: i64::try_from(input.size_bytes).unwrap_or(i64::MAX),
            })
            .collect();
        let stored =
            MediaRepo::upsert_share_nodes_batch(pool, account_id, code, receive, &nodes).await?;
        for (input, file_id) in report.items.iter_mut().zip(ids) {
            input.storage_node_id = Some(stored[&share_node_remote_id(code, file_id)]);
        }
    }
    Ok(report)
}

fn share_root(source: &ShareScanSource) -> Result<ShareDirCursor, MediaError> {
    let parse = |raw: &str| {
        raw.trim()
            .parse::<u64>()
            .map_err(|_| MediaError::SafetyBlocked(format!("分享条目 ID 格式无效：{raw}")))
    };
    Ok(ShareDirCursor {
        cid: if source.cid.trim().is_empty() {
            0
        } else {
            parse(&source.cid)?
        },
        dir_name: source
            .dir_name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&source.share_code)
            .to_owned(),
        parent_dir_name: None,
        depth: 0,
        next_entry_index: 0,
        exhausted: false,
        selected_ids: source
            .file_ids
            .iter()
            .map(|id| parse(id))
            .collect::<Result<_, _>>()?,
    })
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn walk_share_batch<F, Fut>(
    account_id: Uuid,
    source: &ShareScanSource,
    resume: Option<&ShareScanCursor>,
    limit: usize,
    max_pages: usize,
    indexed: &HashMap<String, IndexedFileFingerprint>,
    handled: &HashMap<String, HandledShareFingerprint>,
    deleted: &HashMap<String, HandledShareFingerprint>,
    cancel: Option<&AtomicBool>,
    mut list_dir: F,
    mut on_progress: impl FnMut(usize, usize, usize, usize),
) -> Result<(ScanBatchResult, Vec<u64>), MediaError>
where
    F: FnMut(u64) -> Fut,
    Fut: Future<Output = Result<ShareDirListing, MediaError>> + Send,
{
    let sorted = resume.is_none_or(|cursor| cursor.sorted);
    let (mut stack, mut share_title, batch_index) = if let Some(resume) = resume {
        (
            resume
                .pending_dirs
                .iter()
                .cloned()
                .map(ActiveShareDir::from)
                .collect(),
            resume.share_title.clone(),
            resume.batch_index,
        )
    } else {
        (vec![share_root(source)?.into()], None, 1)
    };
    let mut report = ScanBatchResult::default();
    let mut ids = Vec::new();
    let (mut pages_fetched, mut dirs, mut skipped_indexed, mut skipped_handled) = (0, 0, 0, 0);
    let mut skipped_deleted = 0;
    let mut made_progress = false;
    while let Some(frame) = stack.last_mut() {
        if stop_requested(cancel) || report.items.len() >= limit {
            break;
        }
        let cursor = &mut frame.cursor;
        if cursor.exhausted {
            stack.pop();
            continue;
        }
        if frame.listing.is_none() {
            if made_progress && pages_fetched >= max_pages {
                break;
            }
            let mut listing = list_dir(cursor.cid).await?;
            if sorted {
                listing.entries.sort_by_cached_key(|entry| {
                    (entry.is_dir, entry.name.to_lowercase(), entry.id)
                });
            }
            pages_fetched += listing.pages;
            dirs += 1;
            on_progress(dirs, report.items.len(), skipped_indexed, skipped_handled);
            if cursor.depth == 0 {
                share_title = listing.title.or(share_title);
                if cursor.cid == 0 {
                    if let Some(title) = &share_title {
                        cursor.dir_name.clone_from(title);
                    }
                } else if cursor.parent_dir_name.is_none() {
                    cursor.parent_dir_name.clone_from(&share_title);
                }
            }
            if let Some((got, total)) = listing.incomplete {
                report.notices.push(format!(
                    "分享目录「{}」仅返回 {got}/{total} 项，可能仍有缺失",
                    cursor.dir_name
                ));
            }
            frame.sibling_names = listing
                .entries
                .iter()
                .filter(|n| !n.is_dir && is_supported_video_name(&n.name))
                .take(5)
                .map(|n| n.name.clone())
                .collect();
            frame.listing = Some(listing.entries);
        }
        let listing = frame.listing.as_deref().unwrap_or_default();
        let Some(entry) = listing.get(cursor.next_entry_index) else {
            stack.pop();
            made_progress = true;
            continue;
        };
        cursor.next_entry_index += 1;
        cursor.exhausted = cursor.next_entry_index == listing.len();
        made_progress = true;
        if !cursor.selected_ids.is_empty() && !cursor.selected_ids.contains(&entry.id) {
            continue;
        }
        if entry.is_dir {
            if is_disc_dir_name(&entry.name) {
                report.skipped_dirs += 1;
                continue;
            }
            let child = ShareDirCursor {
                cid: entry.id,
                dir_name: entry.name.clone(),
                parent_dir_name: Some(cursor.dir_name.clone()),
                depth: cursor.depth + 1,
                next_entry_index: 0,
                exhausted: false,
                selected_ids: Vec::new(),
            };
            if child.depth > MAX_SHARE_DEPTH || stack.iter().any(|f| f.cursor.cid == child.cid) {
                report.skipped_dirs += 1;
                report.notices.push(format!(
                    "已跳过循环或超出深度限制的分享目录：{}",
                    child.dir_name
                ));
            } else {
                stack.push(child.into());
            }
            continue;
        }
        if !is_supported_video_name(&entry.name) {
            continue;
        }
        let remote_id = share_node_remote_id(&source.share_code, entry.id);
        // Picking the file itself brings it back; one that is in the library again stays there.
        if !cursor.selected_ids.contains(&entry.id)
            && !indexed.contains_key(&remote_id)
            && deleted.get(&remote_id).is_some_and(|fp| {
                i64::try_from(entry.size_bytes).ok() == Some(fp.size_bytes)
                    && entry
                        .sha1
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .zip(fp.sha1.as_deref())
                        .is_none_or(|(a, b)| a.eq_ignore_ascii_case(b))
            })
        {
            skipped_deleted += 1;
            continue;
        }
        if handled.get(&remote_id).is_some_and(|fp| {
            i64::try_from(entry.size_bytes).ok() == Some(fp.size_bytes)
                && match (
                    entry.sha1.as_deref().filter(|s| !s.is_empty()),
                    fp.sha1.as_deref(),
                ) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    (None, None) => true,
                    _ => false,
                }
        }) {
            skipped_handled += 1;
            continue;
        }
        let companions = extract_share_companions(&entry.name, listing);
        if indexed.get(&remote_id).is_some_and(|fp| {
            is_unchanged_share(fp, entry.size_bytes, entry.sha1.as_deref(), &companions)
        }) {
            skipped_indexed += 1;
            continue;
        }
        ids.push(entry.id);
        report.items.push(MediaCandidateInput {
            file_name: entry.name.clone(),
            full_path: format!("115://{account_id}/{}/{}", cursor.dir_name, entry.name),
            parent_dir: Some(cursor.dir_name.clone()),
            grandparent_dir: cursor.parent_dir_name.clone(),
            size_bytes: entry.size_bytes,
            sha1: entry.sha1.clone(),
            pickcode: None,
            remote_id: None,
            parent_cid: None,
            storage_account_id: Some(account_id),
            storage_node_id: None,
            sibling_names: frame.sibling_names.clone(),
            companion_subtitles: companions,
            nfo_content: None,
            transfer_anchor: None,
            current_name: None,
        });
    }
    while stack.last().is_some_and(|f| f.cursor.exhausted) {
        stack.pop();
    }
    report
        .notices
        .extend(directory_notices(skipped_indexed, None));
    if skipped_handled > 0 {
        report.notices.push(format!(
            "已跳过 {skipped_handled} 个已有待人工匹配或不支持记录、且未变化的分享文件"
        ));
    }
    if skipped_deleted > 0 {
        report.notices.push(format!(
            "已跳过 {skipped_deleted} 个删除过的分享文件；要重新入库，请在分享里直接勾选它们"
        ));
    }
    report.share_continuation =
        (!stop_requested(cancel) && !stack.is_empty()).then(|| ShareScanCursor {
            batch_index: batch_index.saturating_add(1),
            sorted,
            pending_dirs: stack.into_iter().map(|f| f.cursor).collect(),
            share_title,
        });
    Ok((report, ids))
}

async fn list_share_dir_all(
    client: &P115Client,
    share_code: &str,
    receive_code: Option<&str>,
    cid: u64,
    cancel: Option<&AtomicBool>,
) -> Result<ShareDirListing, MediaError> {
    let mut listing = ShareDirListing {
        entries: Vec::new(),
        title: None,
        pages: 0,
        incomplete: None,
    };
    let mut offset = 0_u64;
    while !stop_requested(cancel) {
        let page = client
            .share_snap(share_code, receive_code, cid, offset, SHARE_SNAP_PAGE_SIZE)
            .await
            .map_err(StorageError::from)?;
        listing.pages += 1;
        listing.title = listing.title.or(page.title);
        if page.items.is_empty() {
            if offset < page.count {
                tracing::warn!(
                    cid,
                    offset,
                    advertised = page.count,
                    "incomplete 115 share listing"
                );
                listing.incomplete = Some((offset, page.count));
            }
            break;
        }
        offset += page.items.len() as u64;
        listing.entries.extend(page.items);
        if offset >= page.count {
            break;
        }
        if listing.pages >= SHARE_DIR_MAX_PAGES {
            return Err(MediaError::SafetyBlocked(format!(
                "分享目录 {cid} 条目超过单目录安全上限（已读取 {offset}/{}），请进入子目录分批入库",
                page.count
            )));
        }
    }
    Ok(listing)
}

fn is_unchanged_share(
    fp: &IndexedFileFingerprint,
    size_bytes: u64,
    sha1: Option<&str>,
    companions: &[CompanionSubtitle],
) -> bool {
    is_unchanged_base(fp, size_bytes, companions)
        && sha1.filter(|s| !s.is_empty()).is_none_or(|sha| {
            fp.sha1
                .as_deref()
                .is_some_and(|held| sha.eq_ignore_ascii_case(held))
        })
}

/// Scans a sandboxed local directory tree safely, collecting video files, companions, and `.nfo` hints.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub(crate) fn scan_local_directory_with_cancel<S: std::hash::BuildHasher>(
    local_fs: &LocalFsService,
    raw_dir: &str,
    max_items: usize,
    indexed: Option<&HashMap<String, IndexedFileFingerprint, S>>,
    cancel: Option<&AtomicBool>,
) -> Result<ScanBatchResult, MediaError> {
    let root = local_fs.ensure_dir_in_sandbox(raw_dir)?;
    if !root.exists() {
        return Ok(ScanBatchResult {
            notices: vec![format!("本地目录尚未建立：{}", root.display())],
            ..ScanBatchResult::default()
        });
    }

    let limit = max_items.clamp(1, 2000);
    let mut queue = VecDeque::new();
    queue.push_back(root);

    let mut items = Vec::new();
    let mut skipped_dirs = 0_usize;
    let mut skipped_indexed = 0;

    while let Some(dir) = queue.pop_front() {
        if stop_requested(cancel) {
            break;
        }
        let dir_name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_owned();
        if is_disc_dir_name(&dir_name) {
            skipped_dirs += 1;
            continue;
        }

        let mut child_files: Vec<LocalEntry> = Vec::new();
        for entry_res in fs::read_dir(&dir)? {
            if stop_requested(cancel) {
                break;
            }
            let entry = entry_res?;
            let path = entry.path();
            let sym_meta = fs::symlink_metadata(&path)?;
            if sym_meta.file_type().is_symlink() {
                let Ok(canon) = fs::canonicalize(&path) else {
                    continue;
                };
                if local_fs
                    .ensure_dir_in_sandbox(&canon.to_string_lossy())
                    .is_err()
                {
                    continue;
                }
            }
            let meta = fs::metadata(&path).unwrap_or(sym_meta);
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            if meta.is_dir() {
                if local_fs
                    .ensure_dir_in_sandbox(&path.to_string_lossy())
                    .is_ok()
                {
                    queue.push_back(path);
                }
            } else {
                child_files.push((
                    name,
                    path,
                    meta.len(),
                    meta.modified().ok().map(OffsetDateTime::from),
                ));
            }
        }

        let nfo_bytes = find_local_nfo(&child_files);
        let sibling_names: Vec<String> = child_files
            .iter()
            .filter(|(n, ..)| is_supported_video_name(n))
            .take(5)
            .map(|(n, ..)| n.clone())
            .collect();
        let parent_dir = (!dir_name.is_empty()).then_some(dir_name);
        let grandparent_dir = dir
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(str::to_owned);

        for (name, path, size_bytes, mtime) in &child_files {
            if stop_requested(cancel) {
                break;
            }
            if !is_supported_video_name(name) {
                continue;
            }
            let path_text = path.to_string_lossy();
            let companions = extract_local_companions(name, &child_files);
            let fingerprint = indexed.and_then(|files| {
                files.get(path_text.as_ref()).or_else(|| {
                    fs::canonicalize(path)
                        .ok()
                        .and_then(|p| files.get(p.to_string_lossy().as_ref()))
                })
            });
            // shortcut: local modification times do not detect replacements that preserve old timestamps;
            // persist a content fingerprint if such replacements become common.
            if fingerprint
                .is_some_and(|fp| is_unchanged_local(fp, *size_bytes, *mtime, &companions))
            {
                skipped_indexed += 1;
                continue;
            }
            let specific_nfo =
                find_matching_file_nfo(name, &child_files).or_else(|| nfo_bytes.clone());
            items.push(MediaCandidateInput {
                file_name: name.clone(),
                full_path: path_text.into_owned(),
                parent_dir: parent_dir.clone(),
                grandparent_dir: grandparent_dir.clone(),
                size_bytes: *size_bytes,
                sha1: None,
                pickcode: None,
                remote_id: None,
                parent_cid: None,
                storage_account_id: None,
                storage_node_id: None,
                sibling_names: sibling_names.clone(),
                companion_subtitles: companions,
                nfo_content: specific_nfo,
                transfer_anchor: None,
                current_name: None,
            });
            if items.len() >= limit {
                return Ok(ScanBatchResult {
                    items,
                    skipped_dirs,
                    notices: directory_notices(skipped_indexed, Some(limit)),
                    ..ScanBatchResult::default()
                });
            }
        }
    }

    Ok(ScanBatchResult {
        items,
        skipped_dirs,
        notices: directory_notices(skipped_indexed, None),
        ..ScanBatchResult::default()
    })
}

type LocalEntry = (String, PathBuf, u64, Option<OffsetDateTime>);

fn is_disc_dir_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("bdmv") || name.eq_ignore_ascii_case("video_ts")
}

fn is_unchanged_base(
    fp: &IndexedFileFingerprint,
    size_bytes: u64,
    companions: &[CompanionSubtitle],
) -> bool {
    i64::try_from(size_bytes).ok() == Some(fp.size_bytes)
        && companions
            .iter()
            .filter(|sub| sub.within_size_limit)
            .all(|sub| {
                fp.subtitles.get(&sub.file_name).is_some_and(|known| {
                    known.generated
                        || (i64::try_from(sub.size_bytes).ok() == Some(known.size_bytes)
                            && sub.remote_id == known.remote_id)
                })
            })
}

fn is_unchanged_p115(
    fp: &IndexedFileFingerprint,
    size_bytes: u64,
    sha1: Option<&str>,
    companions: &[CompanionSubtitle],
) -> bool {
    is_unchanged_base(fp, size_bytes, companions)
        && matches!((sha1, fp.sha1.as_deref()), (Some(a), Some(b)) if !a.is_empty() && a.eq_ignore_ascii_case(b))
}

fn is_unchanged_local(
    fp: &IndexedFileFingerprint,
    size_bytes: u64,
    mtime: Option<OffsetDateTime>,
    companions: &[CompanionSubtitle],
) -> bool {
    is_unchanged_base(fp, size_bytes, companions) && mtime.is_some_and(|t| t <= fp.updated_at)
}

fn directory_notices(skipped_indexed: usize, limit: Option<usize>) -> Vec<String> {
    let mut notices = Vec::new();
    if skipped_indexed > 0 {
        notices.push(format!("已自动跳过 {skipped_indexed} 个无变化的已入库文件"));
    }
    if let Some(limit) = limit {
        notices.push(format!("已达到单批扫描上限（{limit} 个文件），请分批继续"));
    }
    notices
}

fn stem_prefix(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// A sidecar belongs to a video when its name starts with the video stem, or when the video is the
/// only one in its directory (release groups often ship subtitles named after another encode).
fn companion_matches(video_name: &str, sub_name: &str, single_video_dir: bool) -> bool {
    single_video_dir
        || sub_name
            .to_ascii_lowercase()
            .starts_with(&stem_prefix(video_name).to_ascii_lowercase())
}

fn build_companion(
    name: &str,
    size_bytes: u64,
    remote_id: Option<String>,
    pickcode: Option<String>,
    local_path: Option<String>,
) -> CompanionSubtitle {
    let ext = name
        .rsplit_once('.')
        .map_or("", |(_, e)| e)
        .to_ascii_lowercase();
    let is_text = is_text_subtitle_extension(&ext);
    CompanionSubtitle {
        file_name: name.to_owned(),
        within_size_limit: is_text && size_bytes <= MAX_TEXT_SUBTITLE_BYTES,
        extension: ext,
        size_bytes,
        remote_id,
        pickcode,
        local_path,
        is_text_subtitle: is_text,
    }
}

fn extract_companions<'a, T>(
    video_name: &str,
    siblings: &'a [T],
    name_of: impl Fn(&'a T) -> Option<&'a str>,
    build: impl Fn(&'a T, &'a str) -> CompanionSubtitle,
) -> Vec<CompanionSubtitle> {
    let single = siblings
        .iter()
        .filter_map(&name_of)
        .filter(|n| is_supported_video_name(n))
        .count()
        <= 1;
    siblings
        .iter()
        .filter_map(|item| {
            let name = name_of(item)?;
            (is_companion_subtitle_name(name) && companion_matches(video_name, name, single))
                .then(|| build(item, name))
        })
        .collect()
}

fn extract_115_companions(video_name: &str, siblings: &[FsNode]) -> Vec<CompanionSubtitle> {
    extract_companions(
        video_name,
        siblings,
        |n| (!n.is_dir).then_some(n.name.as_str()),
        |n, name| {
            build_companion(
                name,
                n.size_bytes,
                Some(n.id.to_string()),
                n.pickcode.clone(),
                None,
            )
        },
    )
}

fn extract_share_companions(video_name: &str, siblings: &[ShareNode]) -> Vec<CompanionSubtitle> {
    extract_companions(
        video_name,
        siblings,
        |n| (!n.is_dir).then_some(n.name.as_str()),
        |n, name| build_companion(name, n.size_bytes, Some(n.id.to_string()), None, None),
    )
}

fn extract_local_companions(video_name: &str, siblings: &[LocalEntry]) -> Vec<CompanionSubtitle> {
    extract_companions(
        video_name,
        siblings,
        |(n, ..)| Some(n.as_str()),
        |(_, path, size, _), name| {
            build_companion(name, *size, None, None, Some(path.display().to_string()))
        },
    )
}

fn read_nfo_named(files: &[LocalEntry], target: &str) -> Option<Vec<u8>> {
    files
        .iter()
        .find(|(n, ..)| n.eq_ignore_ascii_case(target))
        .filter(|(_, _, size, _)| *size <= 2 * 1024 * 1024)
        .and_then(|(_, path, _, _)| fs::read(path).ok())
}

fn find_local_nfo(files: &[LocalEntry]) -> Option<Vec<u8>> {
    ["movie.nfo", "tvshow.nfo"]
        .into_iter()
        .find_map(|target| read_nfo_named(files, target))
}

fn find_matching_file_nfo(video_name: &str, files: &[LocalEntry]) -> Option<Vec<u8>> {
    read_nfo_named(files, &format!("{}.nfo", stem_prefix(video_name)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use meridian_db::IndexedSubtitle;

    fn share_source(ids: Vec<String>) -> ShareScanSource {
        ShareScanSource {
            share_code: "test".into(),
            receive_code: None,
            cid: "0".into(),
            dir_name: None,
            file_ids: ids,
        }
    }

    fn share_node(id: u64, name: &str, is_dir: bool) -> ShareNode {
        ShareNode {
            id,
            parent_id: 0,
            name: name.into(),
            is_dir,
            size_bytes: 42,
            sha1: None,
        }
    }

    async fn collect_share(
        source: &ShareScanSource,
        dirs: &HashMap<u64, Vec<ShareNode>>,
        indexed: &HashMap<String, IndexedFileFingerprint>,
        limit: usize,
        pages: usize,
    ) -> Vec<ScanBatchResult> {
        let mut results = Vec::<ScanBatchResult>::new();
        loop {
            let cursor = results.last().and_then(|r| r.share_continuation.as_ref());
            let (report, ids) = walk_share_batch(
                Uuid::nil(),
                source,
                cursor,
                limit,
                pages,
                indexed,
                &HashMap::new(),
                &HashMap::new(),
                None,
                |cid| {
                    let listing = ShareDirListing {
                        entries: dirs[&cid].clone(),
                        title: Some("Example".into()),
                        pages: 1,
                        incomplete: (cid == 9).then_some((1, 2)),
                    };
                    std::future::ready(Ok(listing))
                },
                |_, _, _, _| {},
            )
            .await
            .unwrap();
            assert_eq!(ids.len(), report.items.len());
            let finished = report.share_continuation.is_none();
            if let Some(cursor) = &report.share_continuation {
                assert!(cursor.pending_dirs.len() <= usize::from(MAX_SHARE_DEPTH) + 1);
                assert_eq!(
                    *cursor,
                    serde_json::from_value(serde_json::to_value(cursor).unwrap()).unwrap()
                );
            }
            results.push(report);
            if finished {
                return results;
            }
            assert!(results.len() < 40, "share scan must always make progress");
        }
    }

    #[tokio::test]
    async fn cancelled_share_walk_never_emits_a_continuation() {
        let flag = AtomicBool::new(false);
        let result = walk_share_batch(
            Uuid::nil(),
            &share_source(vec![]),
            None,
            5,
            10,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            Some(&flag),
            |_| {
                flag.store(true, Ordering::Relaxed);
                std::future::ready(Ok(ShareDirListing {
                    entries: vec![],
                    title: None,
                    pages: 1,
                    incomplete: None,
                }))
            },
            |_, _, _, _| {},
        )
        .await
        .unwrap();
        assert!(result.0.share_continuation.is_none());
        assert!(result.1.is_empty());
    }

    #[tokio::test]
    async fn share_scan_continues_across_directories_and_mid_directory() {
        let dirs = HashMap::from([
            (
                0,
                vec![share_node(1, "series", true), share_node(2, "movies", true)],
            ),
            (
                1,
                vec![
                    share_node(3, "E01.mkv", false),
                    share_node(4, "E02.mkv", false),
                    share_node(5, "E02.srt", false),
                    share_node(6, "Season 2", true),
                ],
            ),
            (6, vec![share_node(7, "S02E01.mkv", false)]),
            (2, vec![share_node(8, "Movie.mkv", false)]),
        ]);
        let batches = collect_share(&share_source(vec![]), &dirs, &HashMap::new(), 1, 1).await;
        let items: Vec<_> = batches.iter().flat_map(|r| &r.items).collect();
        assert_eq!(
            items
                .iter()
                .map(|i| i.file_name.as_str())
                .collect::<Vec<_>>(),
            ["Movie.mkv", "E01.mkv", "E02.mkv", "S02E01.mkv"]
        );
        assert_eq!(items[2].companion_subtitles[0].file_name, "E02.srt");
        assert_eq!(items[3].grandparent_dir.as_deref(), Some("series"));
        assert_eq!(batches.last().unwrap().items.len(), 1);
    }

    #[tokio::test]
    async fn share_backfill_skips_indexed_files_without_widening_selection() {
        let dirs = HashMap::from([
            (
                0,
                vec![
                    share_node(1, "seen", true),
                    share_node(2, "unselected", true),
                    share_node(3, "partial", true),
                ],
            ),
            (1, vec![share_node(4, "Seen.mkv", false)]),
            (
                3,
                vec![
                    share_node(5, "Changed.mkv", false),
                    share_node(6, "Changed.srt", false),
                    share_node(7, "New.mkv", false),
                ],
            ),
        ]);
        let fp = IndexedFileFingerprint {
            size_bytes: 42,
            sha1: None,
            updated_at: OffsetDateTime::UNIX_EPOCH,
            subtitles: HashMap::new(),
        };
        let indexed = HashMap::from([
            ("share:test:4".into(), fp.clone()),
            ("share:test:5".into(), fp),
        ]);
        let batches = collect_share(
            &share_source(vec!["1".into(), "3".into()]),
            &dirs,
            &indexed,
            1,
            1,
        )
        .await;
        assert!(
            batches
                .iter()
                .any(|r| r.notices.iter().any(|n| n.contains("跳过 1 个")))
        );
        assert_eq!(
            batches
                .iter()
                .flat_map(|r| &r.items)
                .map(|i| i.file_name.as_str())
                .collect::<Vec<_>>(),
            ["Changed.mkv", "New.mkv"]
        );
        assert!(batches.last().unwrap().share_continuation.is_none());
    }

    #[tokio::test]
    async fn share_backfill_skips_only_unchanged_deferred_entries() {
        let listings = || {
            std::future::ready(Ok(ShareDirListing {
                entries: vec![
                    ShareNode {
                        sha1: Some("BB".into()),
                        ..share_node(4, "D.mkv", false)
                    },
                    share_node(3, "C.mkv", false),
                    share_node(1, "A.mkv", false),
                    share_node(2, "B.mkv", false),
                ],
                title: None,
                pages: 1,
                incomplete: None,
            }))
        };
        let handled = HashMap::from([
            (
                "share:test:1".into(),
                HandledShareFingerprint {
                    size_bytes: 42,
                    sha1: None,
                },
            ),
            (
                "share:test:2".into(),
                HandledShareFingerprint {
                    size_bytes: 40,
                    sha1: None,
                },
            ),
            (
                "share:test:4".into(),
                HandledShareFingerprint {
                    size_bytes: 42,
                    sha1: Some("aa".into()),
                },
            ),
        ]);
        let source = share_source(vec![]);
        let (first, ids) = walk_share_batch(
            Uuid::nil(),
            &source,
            None,
            1,
            10,
            &HashMap::new(),
            &handled,
            &HashMap::new(),
            None,
            |_| listings(),
            |_, _, _, _| {},
        )
        .await
        .unwrap();
        assert_eq!(ids, [2]);
        assert!(first.notices.iter().any(|note| note.contains("跳过 1 个")));
        assert!(first.share_continuation.as_ref().unwrap().sorted);
        let (_, ids) = walk_share_batch(
            Uuid::nil(),
            &source,
            first.share_continuation.as_ref(),
            5,
            10,
            &HashMap::new(),
            &handled,
            &HashMap::new(),
            None,
            |_| listings(),
            |_, _, _, _| {},
        )
        .await
        .unwrap();
        assert_eq!(ids, [3, 4]);
        let legacy: ShareScanCursor = serde_json::from_value(serde_json::json!({
            "batch_index": 2, "pending_dirs": [share_root(&source).unwrap()], "share_title": null,
        }))
        .unwrap();
        assert!(!legacy.sorted);
        let (_, ids) = walk_share_batch(
            Uuid::nil(),
            &source,
            Some(&legacy),
            5,
            10,
            &HashMap::new(),
            &handled,
            &HashMap::new(),
            None,
            |_| listings(),
            |_, _, _, _| {},
        )
        .await
        .unwrap();
        assert_eq!(ids, [4, 3, 2]);
    }

    #[tokio::test]
    async fn deleted_share_files_return_only_when_picked() {
        let dirs = HashMap::from([
            (
                0,
                vec![
                    share_node(1, "Deleted.mkv", false),
                    share_node(2, "Show", true),
                    share_node(5, "Restored.mkv", false),
                    share_node(6, "Replaced.mkv", false),
                ],
            ),
            (
                2,
                vec![
                    share_node(3, "E01.mkv", false),
                    share_node(4, "E02.mkv", false),
                ],
            ),
        ]);
        let gone = |size_bytes| HandledShareFingerprint {
            size_bytes,
            sha1: Some("AA".into()),
        };
        let deleted = HashMap::from([
            ("share:test:1".to_owned(), gone(42)),
            ("share:test:4".to_owned(), gone(42)),
            ("share:test:5".to_owned(), gone(42)),
            ("share:test:6".to_owned(), gone(40)),
        ]);
        let indexed = HashMap::from([(
            "share:test:5".to_owned(),
            IndexedFileFingerprint {
                size_bytes: 40,
                sha1: None,
                updated_at: OffsetDateTime::UNIX_EPOCH,
                subtitles: HashMap::new(),
            },
        )]);
        for (picked, expected, note) in [
            (vec![], vec![6, 5, 3], "跳过 2 个删除过"),
            // A folder is not the file itself.
            (vec!["1", "2"], vec![1, 3], "跳过 1 个删除过"),
        ] {
            let source = share_source(picked.into_iter().map(str::to_owned).collect());
            let (report, ids) = walk_share_batch(
                Uuid::nil(),
                &source,
                None,
                10,
                10,
                &indexed,
                &HashMap::new(),
                &deleted,
                None,
                |cid| {
                    std::future::ready(Ok(ShareDirListing {
                        entries: dirs[&cid].clone(),
                        title: None,
                        pages: 1,
                        incomplete: None,
                    }))
                },
                |_, _, _, _| {},
            )
            .await
            .unwrap();
            assert_eq!(ids, expected);
            assert!(report.notices.iter().any(|n| n.contains(note)));
        }
    }

    #[tokio::test]
    async fn share_scan_reports_incomplete_and_unsafe_directories() {
        let dirs = HashMap::from([
            (
                0,
                vec![
                    share_node(0, "cycle", true),
                    share_node(1, "BDMV", true),
                    share_node(2, "VIDEO_TS", true),
                    share_node(9, "partial", true),
                ],
            ),
            (9, vec![share_node(10, "Movie.mkv", false)]),
        ]);
        let batches = collect_share(&share_source(vec![]), &dirs, &HashMap::new(), 2, 2).await;
        assert_eq!(batches[0].skipped_dirs, 3);
        assert!(
            batches[0]
                .notices
                .iter()
                .any(|note| note.contains("仅返回 1/2 项"))
        );
        let mut deep = HashMap::new();
        for cid in 0..=u64::from(MAX_SHARE_DEPTH) {
            deep.insert(cid, vec![share_node(cid + 1, "deep", true)]);
        }
        let batches = collect_share(&share_source(vec![]), &deep, &HashMap::new(), 2, 200).await;
        assert_eq!(batches[0].skipped_dirs, 1);
        assert!(
            batches[0]
                .notices
                .iter()
                .any(|note| note.contains("深度限制"))
        );
    }

    #[test]
    fn local_scan_skips_only_unchanged_files_and_keeps_new_subtitles() {
        let root = std::env::temp_dir().join(format!("meridian-scan-{}", Uuid::now_v7()));
        let child = root.join("more");
        fs::create_dir_all(&child).unwrap();
        let existing = root.join("indexed.mkv");
        fs::write(&existing, []).unwrap();
        fs::write(child.join("new.mkv"), []).unwrap();
        let path = fs::canonicalize(&existing)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let mtime = OffsetDateTime::from(fs::metadata(&existing).unwrap().modified().unwrap());
        let fp = IndexedFileFingerprint {
            size_bytes: 0,
            sha1: None,
            updated_at: mtime,
            subtitles: HashMap::new(),
        };
        let mut indexed = HashMap::from([(path.clone(), fp)]);
        let local_fs = LocalFsService::new(vec![root.clone()]);
        let scan = |index: &HashMap<String, IndexedFileFingerprint>| {
            scan_local_directory_with_cancel(
                &local_fs,
                root.to_str().unwrap(),
                1,
                Some(index),
                None,
            )
            .unwrap()
        };
        let unchanged = scan(&indexed);
        assert_eq!(unchanged.items[0].file_name, "new.mkv");
        assert!(
            unchanged
                .notices
                .iter()
                .any(|notice| notice.contains("已自动跳过 1 个"))
        );
        indexed.get_mut(&path).unwrap().updated_at -= time::Duration::seconds(1);
        assert_eq!(scan(&indexed).items[0].file_name, "indexed.mkv");
        indexed.get_mut(&path).unwrap().updated_at = mtime;
        fs::write(root.join("indexed.srt"), b"subtitle").unwrap();
        assert_eq!(scan(&indexed).items[0].companion_subtitles.len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn p115_skip_requires_a_matching_hash_and_known_subtitles() {
        let fp = IndexedFileFingerprint {
            size_bytes: 1,
            sha1: Some("AA".into()),
            updated_at: OffsetDateTime::UNIX_EPOCH,
            subtitles: HashMap::new(),
        };
        assert!(is_unchanged_p115(&fp, 1, Some("aa"), &[]));
        assert!(!is_unchanged_p115(&fp, 2, Some("aa"), &[]));
        assert!(!is_unchanged_p115(&fp, 1, Some("bb"), &[]));
        assert!(!is_unchanged_p115(&fp, 1, None, &[]));
        let graphic = build_companion("new.sup", 1, None, None, None);
        assert!(is_unchanged_p115(&fp, 1, Some("aa"), &[graphic]));
        let sub = build_companion("new.srt", 1, Some("7".into()), None, None);
        assert!(!is_unchanged_p115(
            &fp,
            1,
            Some("aa"),
            std::slice::from_ref(&sub)
        ));

        // Known by name only counts while it is still the same file.
        let known = |size_bytes, remote_id: Option<&str>, generated| {
            let mut fp = fp.clone();
            fp.subtitles.insert(
                "new.srt".into(),
                IndexedSubtitle {
                    size_bytes,
                    remote_id: remote_id.map(str::to_owned),
                    generated,
                },
            );
            is_unchanged_p115(&fp, 1, Some("aa"), std::slice::from_ref(&sub))
        };
        assert!(known(1, Some("7"), false));
        assert!(!known(2, Some("7"), false));
        assert!(!known(1, Some("8"), false));
        assert!(known(99, None, true));
    }
}
