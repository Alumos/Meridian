//! Removes per-item folders left behind in 115 "pending" directories after a fully successful organize run.
//!
//! Safety rules:
//! - only first-level sub-folders strictly below a configured pending root are considered;
//! - every media file this run found inside the folder must have been organized (`indexed`);
//! - a fresh recursive listing must show no remaining video or subtitle file (`I-05`);
//! - protected directories are never touched, and deletion goes to the 115 recycle bin.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::BuildHasher;

use meridian_storage::{CloudClient, ProtectedCidSet, StoragePool};
use p115_client::FsBreadcrumb;
use uuid::Uuid;

use crate::recognize::l0_filter::{is_companion_subtitle_name, is_supported_video_name};

/// Upper bound on entries inspected per folder before giving up and keeping it.
const MAX_ENTRIES_INSPECTED: usize = 3000;

/// Result of one organized media file, keyed by the 115 directory it was found in.
#[derive(Debug, Clone, Copy)]
pub struct PendingItemResult {
    pub account_id: Uuid,
    pub parent_cid: u64,
    pub organized: bool,
}

/// Returns the first-level folder below a pending root on `path` (which ends at the directory itself).
pub(crate) fn top_level_under_root<'a, S: BuildHasher>(
    path: &'a [FsBreadcrumb],
    roots: &HashSet<u64, S>,
) -> Option<&'a FsBreadcrumb> {
    let root_idx = path.iter().position(|b| roots.contains(&b.cid))?;
    path.get(root_idx + 1)
}

/// Returns the first leftover file name that must keep the folder (video, disc image or subtitle).
pub(crate) fn blocking_leftover<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    names
        .into_iter()
        .find(|name| is_supported_video_name(name) || is_companion_subtitle_name(name))
}

/// Cleans eligible pending folders and returns human-readable notices for the batch report.
pub async fn cleanup_pending_folders<S: BuildHasher + Sync>(
    storage_pool: &StoragePool,
    protected: Option<&ProtectedCidSet>,
    pending_roots: &HashSet<u64, S>,
    results: &[PendingItemResult],
) -> Vec<String> {
    let mut notices = Vec::new();
    if pending_roots.is_empty() || results.is_empty() {
        return notices;
    }

    // account -> parent dir -> all items organized?
    let mut by_account: HashMap<Uuid, BTreeMap<u64, bool>> = HashMap::new();
    for r in results {
        let entry = by_account
            .entry(r.account_id)
            .or_default()
            .entry(r.parent_cid)
            .or_insert(true);
        *entry &= r.organized;
    }

    for (account_id, parents) in by_account {
        let client = match storage_pool.cloud_client_for(account_id).await {
            Ok(c) => c,
            Err(err) => {
                notices.push(format!("待整理目录清理已跳过：无法连接 115 账号（{err}）"));
                continue;
            }
        };

        // top folder cid -> (name, all organized?)
        let mut tops: BTreeMap<u64, (String, bool)> = BTreeMap::new();
        for (parent_cid, organized) in parents {
            if pending_roots.contains(&parent_cid) {
                continue;
            }
            let page = match client.fs_files(parent_cid, 0, 1).await {
                Ok(p) => p,
                Err(err) => {
                    tracing::warn!(parent_cid, error = %err, "pending cleanup: cannot resolve folder path");
                    continue;
                }
            };
            if let Some(top) = top_level_under_root(&page.path, pending_roots) {
                let slot = tops.entry(top.cid).or_insert((top.name.clone(), true));
                slot.1 &= organized;
            }
        }

        for (top_cid, (name, organized)) in tops {
            if !organized {
                notices.push(format!(
                    "「{name}」中仍有未成功整理的文件，已保留在待整理目录"
                ));
                continue;
            }
            if protected.is_some_and(|p| p.is_protected(top_cid)) || top_cid == 0 {
                continue;
            }
            match inspect_leftovers(&client, top_cid).await {
                Ok(None) => match client.fs_delete(&[top_cid]).await {
                    Ok(()) => {
                        notices.push(format!(
                            "已清理待整理目录中的「{name}」（移入{}回收站）",
                            match client {
                                CloudClient::P115(_) => " 115 ",
                                CloudClient::Drive(_) => "网盘",
                            }
                        ));
                    }
                    Err(err) => notices.push(format!("清理「{name}」失败：{err}")),
                },
                Ok(Some(reason)) => {
                    notices.push(format!("「{name}」中还有 {reason}，已保留在待整理目录"));
                }
                Err(err) => notices.push(format!("检查「{name}」时出错，已保留：{err}")),
            }
        }
    }
    notices
}

/// Lists `cid` recursively; returns `Some(reason)` when the folder must be kept.
async fn inspect_leftovers(
    client: &CloudClient,
    cid: u64,
) -> Result<Option<String>, p115_core::P115Error> {
    let mut queue = VecDeque::from([cid]);
    let mut seen = 0_usize;
    while let Some(dir) = queue.pop_front() {
        let mut stream = client.iter_dir(dir, 200);
        while let Some(entry) = stream.next_item().await {
            let entry = entry?;
            seen += 1;
            if seen > MAX_ENTRIES_INSPECTED {
                return Ok(Some("大量文件".to_owned()));
            }
            if entry.is_dir {
                queue.push_back(entry.id);
            } else if let Some(name) = blocking_leftover([entry.name.as_str()]) {
                return Ok(Some(format!("文件「{name}」")));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crumb(cid: u64, name: &str) -> FsBreadcrumb {
        FsBreadcrumb {
            cid,
            name: name.to_owned(),
        }
    }

    #[test]
    fn finds_first_level_folder_below_pending_root() {
        let roots = HashSet::from([100]);
        let path = vec![
            crumb(0, "根目录"),
            crumb(100, "待整理"),
            crumb(200, "挽救计划 (2026)"),
            crumb(300, "Subs"),
        ];
        assert_eq!(
            top_level_under_root(&path, &roots).map(|b| b.cid),
            Some(200)
        );
        assert_eq!(top_level_under_root(&path[..2], &roots), None);
        assert_eq!(top_level_under_root(&path, &HashSet::from([999])), None);
    }

    #[test]
    fn leftovers_block_only_media_and_subtitles() {
        assert_eq!(
            blocking_leftover(["readme.txt", "poster.jpg", "x.nfo"]),
            None
        );
        assert_eq!(blocking_leftover(["a.txt", "Movie.mkv"]), Some("Movie.mkv"));
        assert_eq!(blocking_leftover(["Movie.chs.srt"]), Some("Movie.chs.srt"));
        assert_eq!(blocking_leftover(["DISC.ISO"]), Some("DISC.ISO"));
    }
}
