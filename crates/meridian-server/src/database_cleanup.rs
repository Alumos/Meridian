//! Clears duplicate and leftover rows out of the database, only ever on an administrator's
//! request. It runs in the queue scans and organizing use, so none of them is under way
//! meanwhile. Nothing in a drive is touched.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use meridian_db::{CleanupCount, CleanupKind, CleanupRepo, DbError};
use meridian_media::{MediaError, TaskProgress};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::state::AppState;

/// Failure messages kept in a report.
const MAX_LISTED_FAILURES: usize = 20;

/// Body of `POST /api/v1/doctor/cleanup`, and the job's payload.
#[derive(Debug, Serialize, Deserialize)]
pub struct CleanupRequest {
    pub kinds: Vec<CleanupKind>,
}

/// What a finished cleanup removed.
#[derive(Debug, Default, Serialize)]
pub struct CleanupReport {
    pub removed: u64,
    pub by_kind: BTreeMap<String, u64>,
    pub failed_count: usize,
    pub failed: Vec<String>,
}

impl CleanupReport {
    fn fail(&mut self, message: String) {
        self.failed_count += 1;
        if self.failed.len() < MAX_LISTED_FAILURES {
            self.failed.push(message);
        }
    }
}

/// Counts every kind of leftover.
pub async fn scan(state: &AppState) -> Result<Vec<CleanupCount>, DbError> {
    let mut found = Vec::with_capacity(CleanupKind::ALL.len());
    for kind in CleanupKind::ALL {
        found.push(CleanupRepo::count(state.db.pool(), kind).await?);
    }
    Ok(found)
}

/// Removes the requested kinds. One that fails does not keep the others from being removed.
pub async fn run(
    state: &AppState,
    kinds: &[CleanupKind],
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> CleanupReport {
    let mut report = CleanupReport::default();
    for kind in CleanupKind::ALL.into_iter().filter(|k| kinds.contains(k)) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        match remove(state, kind, progress, cancel, &mut report).await {
            Ok(count) => {
                report.removed += count;
                report.by_kind.insert(name(kind), count);
            }
            Err(err) => {
                tracing::warn!(?kind, error = %err, "database cleanup step failed");
                report.fail(err.to_string());
            }
        }
    }
    report
}

fn name(kind: CleanupKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

async fn remove(
    state: &AppState,
    kind: CleanupKind,
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
    report: &mut CleanupReport,
) -> Result<u64, MediaError> {
    let pool = state.db.pool();
    let step = |done: usize, total: usize| {
        progress.send_replace(TaskProgress {
            done,
            total,
            current: None,
        });
    };
    let mut removed = 0;
    match kind {
        CleanupKind::DuplicateFiles => {
            let files = CleanupRepo::duplicate_files(pool).await?;
            for (done, file) in files.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                step(done, files.len());
                // Its player goes on reporting to this row; the next cleanup finds it again.
                if !crate::now_playing::is_playing(file.id)
                    && CleanupRepo::merge_duplicate_file(pool, *file).await?
                {
                    removed += 1;
                }
            }
        }
        CleanupKind::UnplayableFiles => {
            let files = CleanupRepo::unplayable_files(pool).await?;
            for (done, scope) in files.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                step(done, files.len());
                match state.media_pipeline.delete_media_scope(scope).await {
                    Ok(_) => removed += 1,
                    Err(err) => report.fail(err.to_string()),
                }
            }
        }
        CleanupKind::SubtitleTexts => {
            let moved = state
                .media_pipeline
                .store_subtitles_locally(false, progress, Some(cancel))
                .await?;
            removed = u64::try_from(moved.moved).unwrap_or(u64::MAX);
            report.failed_count += moved.failed_count;
            report.failed.extend(moved.failed);
        }
        CleanupKind::UnusedImages => {
            let root = state.media_pipeline.load_storage_paths().await?;
            let root = Path::new(&root.cache_images_dir);
            let (count, digests) = CleanupRepo::delete_unused_images(pool).await?;
            removed = count;
            for (done, sha) in digests.iter().enumerate() {
                step(done, digests.len());
                if CleanupRepo::image_in_use(pool, sha).await? {
                    continue;
                }
                if let Err(err) = state
                    .media_pipeline
                    .image_store
                    .remove_cached_asset(root, sha)
                {
                    report.fail(err.to_string());
                }
            }
        }
        _ => removed = CleanupRepo::delete(pool, kind).await?,
    }
    Ok(removed)
}
