//! Durable `PostgreSQL` Outbox worker loop executing queued background jobs with
//! `FOR UPDATE SKIP LOCKED`, exponential backoff retries, startup recovery, and `SSE` updates.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use meridian_db::{
    DbError, EnqueueOutboxParams, MediaDeleteScope, OutboxJobRecord, OutboxRepo,
    compute_backoff_secs,
};
use meridian_media::{
    ExternalAnchor, MediaError, OrganizeActionMode, OrganizeScanRequest, ScanSourceMode,
    ShareScanCursor, TaskProgress,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use uuid::Uuid;

use meridian_storage::{StorageError, UploadStage};

use crate::playback_pool::is_upstream_denial;
use crate::share_convert;
use crate::state::AppState;

/// Saves a share-ingested title's files into the 115 drive.
pub const TOPIC_CONVERT: &str = "library.convert";
/// Deletes one or more titles and their owned cloud/local/cache/database resources.
pub const TOPIC_LIBRARY_DELETE: &str = "library.delete";
/// Fetches a title's metadata and images again.
pub const TOPIC_REFRESH_METADATA: &str = "media.refresh_metadata";
/// Re-identifies a selection of organize logs.
pub const TOPIC_REIDENTIFY_LOGS: &str = "organize.reidentify";
/// Rolls back a selection of organize logs.
pub const TOPIC_ROLLBACK_LOGS: &str = "organize.rollback";
/// A plugin run by its own schedule.
pub const TOPIC_PLUGIN_TASK: &str = "plugin.task";
/// Uploads local mounted files into an explicit 115 directory via `OpenAPI`.
pub const TOPIC_P115_UPLOAD: &str = "p115.upload";
/// Probes the pending files of a finished ingest batch (scan / life events / share), or every
/// pending file when an administrator asks for all of them.
pub const TOPIC_PROBE_BATCH: &str = "media.probe_batch";
/// Fills a title's missing Simplified Chinese subtitles through a translation plugin.
pub const TOPIC_SUBTITLE_FILL: &str = "media.subtitle_fill";
/// Makes every subtitle of the library a local file; only ever queued by an administrator.
pub const TOPIC_SUBTITLE_DOWNLOAD: &str = "media.subtitle_download";
/// Clears duplicate and leftover rows; only ever queued by an administrator.
pub const TOPIC_DATABASE_CLEANUP: &str = "system.database_cleanup";
/// Checks every share-ingested link, then cleans up the ones expired long enough.
pub const TOPIC_SHARE_PATROL: &str = "share.patrol";
/// Removes what selected expired shares put into the library.
pub const TOPIC_SHARE_PURGE: &str = "share.purge";

/// Saves everything the library plays from selected shares into the 115 drive.
pub const TOPIC_SHARE_CONVERT: &str = "share.convert";

/// Instant-uploads plugin-provided files into 115 with remote range signing.
pub const TOPIC_P115_RAPID: &str = "p115.rapid";

/// Finds the files of a removed 115 account again.
pub const TOPIC_ACCOUNT_RELINK: &str = "account.relink";

/// Topics that can run for many minutes; they get a lane of their own so scans and
/// organizing never wait behind them.
const SLOW_TOPICS: &[&str] = &[
    TOPIC_SUBTITLE_FILL,
    TOPIC_SHARE_PATROL,
    TOPIC_SHARE_CONVERT,
    TOPIC_P115_RAPID,
    TOPIC_ACCOUNT_RELINK,
];

/// Downloads that go on for hours at a gentle pace, in a lane where nothing waits for them.
const TRICKLE_TOPICS: &[&str] = &[TOPIC_SUBTITLE_DOWNLOAD];

/// Probing pauses for minutes while the 115 CDN drops connections, so it waits on its own.
const PROBE_TOPICS: &[&str] = &[TOPIC_PROBE_BATCH];

/// [`SLOW_TOPICS`], [`TRICKLE_TOPICS`] and [`PROBE_TOPICS`].
const SIDE_TOPICS: &[&str] = &[
    TOPIC_SUBTITLE_FILL,
    TOPIC_SHARE_PATROL,
    TOPIC_SHARE_CONVERT,
    TOPIC_P115_RAPID,
    TOPIC_ACCOUNT_RELINK,
    TOPIC_SUBTITLE_DOWNLOAD,
    TOPIC_PROBE_BATCH,
];

/// Which jobs one worker loop claims.
#[derive(Clone, Copy)]
struct Lane {
    worker_id: &'static str,
    topics: &'static [&'static str],
    /// `true` claims only `topics`, `false` everything else.
    inside: bool,
}

const MAIN_LANE: Lane = Lane {
    worker_id: WORKER_ID,
    topics: SIDE_TOPICS,
    inside: false,
};
const SLOW_LANE: Lane = Lane {
    worker_id: "meridian-server-outbox-slow-1",
    topics: SLOW_TOPICS,
    inside: true,
};
const TRICKLE_LANE: Lane = Lane {
    worker_id: "meridian-server-outbox-trickle-1",
    topics: TRICKLE_TOPICS,
    inside: true,
};
const PROBE_LANE: Lane = Lane {
    worker_id: "meridian-server-outbox-probe-1",
    topics: PROBE_TOPICS,
    inside: true,
};

const fn default_true() -> bool {
    true
}

/// Payload schema stored inside `outbox_jobs.payload` for [`TOPIC_PROBE_BATCH`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaProbeBatchJobPayload {
    pub label: String,
    #[serde(default)]
    pub file_ids: Vec<Uuid>,
    /// Every file still pending when the job starts, instead of `file_ids`.
    #[serde(default)]
    pub all: bool,
    #[serde(default = "default_true")]
    pub include_shares: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct P115UploadJobPayload {
    pub label: String,
    pub account_id: Uuid,
    pub local_paths: Vec<String>,
    pub target_cid: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_dir_label: Option<String>,
    /// Results of the files already uploaded, so that an interrupted job continues after them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finished: Vec<Value>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PluginTaskJobPayload {
    pub label: String,
    pub instance_id: Uuid,
    pub trigger_kind: String,
}

const WORKER_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// A running job's progress is stored and broadcast at most this often.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(500);
const STALE_RUNNING_RECOVERY_SECS: i64 = 15;
/// How quickly an upload in progress notices that it should stop.
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(500);
const WORKER_ID: &str = "meridian-server-outbox-1";

/// Payload schema stored inside `outbox_jobs.payload` for `"media.scan"`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaScanJobPayload {
    pub label: String,
    pub request: OrganizeScanRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_cursor: Option<ShareScanCursor>,
    /// File IDs accumulated across multi-batch share scans so post-ingest probing runs once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accumulated_probe_file_ids: Vec<Uuid>,
    /// Optional per-scan override captured when the root job was enqueued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_override: Option<bool>,
}

struct NextShareBatch {
    dedupe_key: String,
    payload: Value,
}

type JobOutcome = (Value, Option<NextShareBatch>);

/// Payload of the jobs about one title ([`TOPIC_CONVERT`], [`TOPIC_REFRESH_METADATA`],
/// [`TOPIC_SUBTITLE_FILL`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemJobPayload {
    pub label: String,
    pub media_item_id: Uuid,
}

/// One title targeted by a [`TOPIC_LIBRARY_DELETE`] job.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryDeleteTarget {
    pub media_item_id: Uuid,
    pub library_id: Uuid,
    pub title: String,
    /// Only this episode instead of the whole title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_id: Option<Uuid>,
}

/// Payload of [`TOPIC_LIBRARY_DELETE`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryDeleteJobPayload {
    pub label: String,
    #[serde(default)]
    pub user: String,
    pub items: Vec<LibraryDeleteTarget>,
}

/// Summary produced by [`TOPIC_LIBRARY_DELETE`].
#[derive(Debug, Default, Serialize)]
pub struct LibraryDeleteReport {
    pub total: usize,
    pub deleted_items: usize,
    /// `deleted_items` counts single episodes, not titles.
    pub episodes: bool,
    pub cloud_files: usize,
    pub cloud_directories: usize,
    pub local_files: usize,
    pub image_files: usize,
    pub organize_logs: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<String>,
}

/// Payload of [`TOPIC_REIDENTIFY_LOGS`] and [`TOPIC_ROLLBACK_LOGS`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogBatchJobPayload {
    pub label: String,
    pub ids: Vec<Uuid>,
    /// The work and media kind every log is bound to; `None` recognizes them again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<(ExternalAnchor, String)>,
    #[serde(default)]
    pub use_ai: bool,
    #[serde(default)]
    pub pending_only: bool,
}

/// Queues a job, broadcasts it and wakes the worker. A job sharing an active job's
/// `(topic, dedupe_key)` returns that job instead.
pub async fn enqueue(
    state: &AppState,
    params: EnqueueOutboxParams<'_>,
) -> Result<OutboxJobRecord, DbError> {
    let job = OutboxRepo::enqueue(state.db.pool(), params).await?;
    publish_job_event(state, &job);
    publish_queue_stats(state).await;
    state.event_bus.notify_outbox();
    Ok(job)
}

/// Queues a one-shot `topic` job for the title `item_id`, at most one active per title.
pub async fn enqueue_item_job(
    state: &AppState,
    topic: &str,
    item_id: Uuid,
    title: &str,
) -> Result<OutboxJobRecord, DbError> {
    let payload = serde_json::to_value(ItemJobPayload {
        label: format!("《{title}》"),
        media_item_id: item_id,
    })
    .unwrap_or_default();
    enqueue(
        state,
        EnqueueOutboxParams {
            topic,
            dedupe_key: Some(&item_id.to_string()),
            payload: &payload,
            max_attempts: 1,
            delay_secs: 0,
        },
    )
    .await
}

/// Titles with an active `topic` job.
pub async fn active_items(state: &AppState, topic: &str) -> Result<Vec<Uuid>, DbError> {
    let keys = OutboxRepo::active_keys(state.db.pool(), topic).await?;
    Ok(keys.iter().filter_map(|k| k.parse().ok()).collect())
}

/// Queues deleting library titles, or one episode, on the main lane so scans and deletes serialize.
pub async fn enqueue_library_delete(
    state: &AppState,
    user: &str,
    items: Vec<LibraryDeleteTarget>,
) -> Result<OutboxJobRecord, DbError> {
    let (label, dedupe_key) = if items.len() == 1 {
        let id = items[0].episode_id.unwrap_or(items[0].media_item_id);
        (format!("删除《{}》", items[0].title), Some(id.to_string()))
    } else {
        (
            format!("批量删除《{}》等 {} 部作品", items[0].title, items.len()),
            None,
        )
    };
    let payload = serde_json::to_value(LibraryDeleteJobPayload {
        label,
        user: user.to_owned(),
        items,
    })
    .unwrap_or_default();
    enqueue(
        state,
        EnqueueOutboxParams {
            topic: TOPIC_LIBRARY_DELETE,
            dedupe_key: dedupe_key.as_deref(),
            payload: &payload,
            max_attempts: 1,
            delay_secs: 0,
        },
    )
    .await
}

/// Titles and single episodes included in any queued, running, or retrying
/// [`TOPIC_LIBRARY_DELETE`] job.
pub async fn active_library_deletes(state: &AppState) -> Result<Vec<Uuid>, DbError> {
    let payloads = OutboxRepo::active_payloads(state.db.pool(), TOPIC_LIBRARY_DELETE).await?;
    let mut ids = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for payload in payloads {
        if let Ok(parsed) = serde_json::from_value::<LibraryDeleteJobPayload>(payload) {
            for target in parsed.items {
                let id = target.episode_id.unwrap_or(target.media_item_id);
                if seen.insert(id) {
                    ids.push(id);
                }
            }
        }
    }
    Ok(ids)
}

/// Spawns the resilient background Outbox worker task until `shutdown_rx` signals `true`.
pub fn spawn_outbox_worker(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        match OutboxRepo::recover_stale_running(state.db.pool(), STALE_RUNNING_RECOVERY_SECS).await
        {
            Ok(recovered) if recovered > 0 => {
                tracing::warn!(recovered, "recovered stale running outbox jobs on startup");
                publish_queue_stats(&state).await;
            }
            Ok(_) => {}
            Err(err) => {
                tracing::error!(error = %err, "failed to recover stale outbox jobs on startup");
            }
        }

        // The side lanes are not woken by enqueue signals; they poll, which is quick enough
        // for jobs that run for minutes.
        for lane in [SLOW_LANE, TRICKLE_LANE, PROBE_LANE] {
            let state = state.clone();
            let mut shutdown = shutdown_rx.clone();
            tokio::spawn(async move {
                loop {
                    if *shutdown.borrow() {
                        break;
                    }
                    if drain_due_jobs(&state, &shutdown, lane).await {
                        continue;
                    }
                    tokio::select! {
                        _ = shutdown.changed() => {}
                        () = tokio::time::sleep(WORKER_POLL_INTERVAL) => {}
                    }
                }
            });
        }

        let notifier = state.event_bus.outbox_notifier();
        loop {
            if *shutdown_rx.borrow() {
                tracing::info!("outbox worker stopping cleanly on shutdown");
                break;
            }

            if drain_due_jobs(&state, &shutdown_rx, MAIN_LANE).await {
                continue;
            }

            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        tracing::info!("outbox worker received shutdown signal");
                        break;
                    }
                }
                () = notifier.notified() => {}
                () = tokio::time::sleep(WORKER_POLL_INTERVAL) => {}
            }
        }
    });
}

async fn drain_due_jobs(state: &AppState, shutdown_rx: &watch::Receiver<bool>, lane: Lane) -> bool {
    if *shutdown_rx.borrow() {
        return false;
    }

    let claimed = match OutboxRepo::claim_due_jobs_in_lane(
        state.db.pool(),
        lane.worker_id,
        1,
        lane.topics,
        lane.inside,
    )
    .await
    {
        Ok(jobs) => jobs,
        Err(err) => {
            tracing::warn!(error = %err, "outbox worker failed to claim due jobs");
            return false;
        }
    };

    if claimed.is_empty() {
        return false;
    }

    let count = claimed.len();
    for job in claimed {
        if *shutdown_rx.borrow() {
            break;
        }
        process_single_job(state, job).await;
    }
    count > 0
}

async fn process_single_job(state: &AppState, job: OutboxJobRecord) {
    publish_job_event(state, &job);
    publish_queue_stats(state).await;

    let cancel = state
        .event_bus
        .register_outbox_cancel(job.id, job.cancel_requested);
    // A stop can arrive after the row is claimed but before the signal is registered.
    if OutboxRepo::is_cancel_requested(state.db.pool(), job.id)
        .await
        .unwrap_or(false)
    {
        cancel.store(true, Ordering::Relaxed);
    }
    let (progress_tx, progress_rx) = watch::channel(TaskProgress::default());
    let reporter = tokio::spawn(report_progress(state.clone(), job.id, progress_rx));
    let outcome = if cancel.load(Ordering::Relaxed) {
        Ok((Value::Null, None))
    } else {
        execute_topic(state, &job, &progress_tx, &cancel).await
    };
    drop(progress_tx);
    let _ = reporter.await;

    // Stopped because the server is going down, not by a user: `shutdown::park_jobs` puts the
    // job back in the queue.
    if state.shutdown.is_stopping() && cancel.load(Ordering::Relaxed) {
        state.event_bus.clear_outbox_cancel(job.id);
        return;
    }

    let result = if cancel.load(Ordering::Relaxed)
        || OutboxRepo::is_cancel_requested(state.db.pool(), job.id)
            .await
            .unwrap_or(false)
    {
        let summary = outcome
            .ok()
            .map(|(summary, _)| summary)
            .filter(|summary| !summary.is_null());
        match OutboxRepo::mark_cancelled(state.db.pool(), job.id, summary.as_ref(), "已手动停止")
            .await
        {
            Ok(Some(updated)) => {
                publish_terminal_job(state, &updated, summary.unwrap_or(Value::Null));
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(err) => Err(err.to_string()),
        }
    } else {
        match outcome {
            Ok((summary, next)) => publish_completed_job(state, &job, summary, next).await,
            Err(err) => Err(err),
        }
    };
    state.event_bus.clear_outbox_cancel(job.id);
    if let Err(err_msg) = result {
        let backoff = compute_backoff_secs(job.attempts);
        tracing::warn!(
            job_id = %job.id,
            topic = %job.topic,
            attempts = job.attempts,
            backoff_secs = backoff,
            error = %err_msg,
            "outbox job execution failed"
        );
        if let Ok(Some(updated)) =
            OutboxRepo::mark_failed(state.db.pool(), job.id, &err_msg, backoff).await
        {
            publish_job_event(state, &updated);
        }
    }

    publish_queue_stats(state).await;
}

async fn publish_completed_job(
    state: &AppState,
    job: &OutboxJobRecord,
    summary: Value,
    next: Option<NextShareBatch>,
) -> Result<(), String> {
    let pool = state.db.pool();
    let updated = if let Some(next) = next {
        let (completed, queued) = OutboxRepo::complete_and_enqueue_next(
            pool,
            job.id,
            &summary,
            EnqueueOutboxParams {
                topic: "media.scan",
                dedupe_key: Some(&next.dedupe_key),
                payload: &next.payload,
                max_attempts: 5,
                delay_secs: 2,
            },
        )
        .await
        .map_err(|err| err.to_string())?;
        if let Some(queued) = queued {
            publish_job_event(state, &queued);
            state.event_bus.notify_outbox();
        }
        Some(completed)
    } else {
        OutboxRepo::mark_succeeded(pool, job.id, &summary)
            .await
            .map_err(|err| err.to_string())?
    };
    if let Some(updated) = updated {
        publish_terminal_job(state, &updated, summary);
    }
    Ok(())
}

fn publish_terminal_job(state: &AppState, job: &OutboxJobRecord, summary: Value) {
    publish_job_event(state, job);
    if job.topic == "media.scan"
        && let Some(indexed) = summary
            .get("indexed")
            .and_then(Value::as_u64)
            .filter(|&count| count > 0)
    {
        state.event_bus.publish_admin(
            "media.indexed",
            json!({"job_id": job.id, "indexed": indexed}),
        );
    }
    if job.topic == "media.scan" || job.topic == "media.sync_strm" {
        state.event_bus.publish_admin(
            "organize.item.updated",
            json!({"job_id": job.id, "topic": job.topic, "summary": strip_bulk_summary(summary)}),
        );
    }
}

/// Stores and broadcasts the progress a running job reports, at most once per
/// [`PROGRESS_INTERVAL`]; the last value is written before the job is marked finished.
async fn report_progress(state: AppState, job_id: Uuid, mut rx: watch::Receiver<TaskProgress>) {
    while rx.changed().await.is_ok() {
        let Ok(progress) = serde_json::to_value(&*rx.borrow_and_update()) else {
            continue;
        };
        if OutboxRepo::set_progress(state.db.pool(), job_id, &progress)
            .await
            .is_ok()
        {
            state.event_bus.publish_admin(
                "outbox.job.progress",
                json!({ "id": job_id, "progress": progress }),
            );
        }
        tokio::time::sleep(PROGRESS_INTERVAL).await;
    }
}

/// Queues a one-shot batch over organize logs (`topic` is [`TOPIC_REIDENTIFY_LOGS`] or
/// [`TOPIC_ROLLBACK_LOGS`]).
pub async fn enqueue_log_batch(
    state: &AppState,
    topic: &str,
    payload: &LogBatchJobPayload,
) -> Result<OutboxJobRecord, DbError> {
    let payload = serde_json::to_value(payload).unwrap_or_default();
    enqueue(
        state,
        EnqueueOutboxParams {
            topic,
            dedupe_key: None,
            payload: &payload,
            max_attempts: 1,
            delay_secs: 0,
        },
    )
    .await
}

fn job_payload<T: serde::de::DeserializeOwned>(job: &OutboxJobRecord) -> Result<T, String> {
    serde_json::from_value(job.payload.clone()).map_err(|err| format!("任务参数无效：{err}"))
}

#[allow(clippy::too_many_lines)]
async fn execute_topic(
    state: &AppState,
    job: &OutboxJobRecord,
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> Result<JobOutcome, String> {
    let summary = match job.topic.as_str() {
        "media.scan" => return run_scan_job(state, job, progress, cancel).await,
        "media.sync_strm" => {
            let report = state
                .media_pipeline
                .sync_existing_strm_exports_with_cancel(Some(progress), Some(cancel))
                .await
                .map_err(|err| err.to_string())?;
            serde_json::to_value(report)
        }
        TOPIC_CONVERT => {
            let item: ItemJobPayload = job_payload(job)?;
            let report =
                share_convert::convert(state, item.media_item_id, progress, cancel).await?;
            serde_json::to_value(report)
        }
        TOPIC_LIBRARY_DELETE => {
            return run_library_delete_job(state, job, progress, cancel)
                .await
                .map(|summary| (summary, None));
        }
        TOPIC_REFRESH_METADATA => {
            let item: ItemJobPayload = job_payload(job)?;
            let report = state
                .media_pipeline
                .refresh_metadata(item.media_item_id)
                .await
                .map_err(|err| err.to_string())?;
            serde_json::to_value(report)
        }
        TOPIC_SUBTITLE_FILL => {
            let item: ItemJobPayload = job_payload(job)?;
            let report =
                crate::subtitle_fill::run(state, item.media_item_id, progress, cancel).await?;
            serde_json::to_value(report)
        }
        TOPIC_SUBTITLE_DOWNLOAD => run_subtitle_download(state, progress, cancel).await?,
        TOPIC_DATABASE_CLEANUP => {
            let request: crate::database_cleanup::CleanupRequest = job_payload(job)?;
            serde_json::to_value(
                crate::database_cleanup::run(state, &request.kinds, progress, cancel).await,
            )
        }
        TOPIC_ACCOUNT_RELINK => {
            serde_json::to_value(crate::account_relink::run(state, progress, cancel).await?)
        }
        TOPIC_REIDENTIFY_LOGS => {
            return run_reidentify_job(state, job, progress, cancel)
                .await
                .map(|summary| (summary, None));
        }
        TOPIC_ROLLBACK_LOGS => {
            let batch: LogBatchJobPayload = job_payload(job)?;
            serde_json::to_value(
                state
                    .media_pipeline
                    .rollback_logs(&batch.ids, progress, Some(cancel))
                    .await,
            )
        }
        TOPIC_PLUGIN_TASK => {
            return run_plugin_task_job(state, job, progress)
                .await
                .map(|summary| (summary, None));
        }
        TOPIC_SHARE_PATROL => serde_json::to_value(
            crate::share_patrol::patrol_shares(state, Some(progress), Some(cancel)).await?,
        ),
        TOPIC_SHARE_PURGE => {
            let payload: crate::share_patrol::ShareJobPayload = job_payload(job)?;
            serde_json::to_value(
                crate::share_patrol::purge_shares(
                    state,
                    &payload.shares,
                    Some(progress),
                    Some(cancel),
                )
                .await,
            )
        }
        TOPIC_SHARE_CONVERT => {
            let payload: crate::share_patrol::ShareJobPayload = job_payload(job)?;
            serde_json::to_value(
                share_convert::convert_shares(state, &payload.shares, progress, cancel).await?,
            )
        }
        TOPIC_P115_UPLOAD => {
            return run_p115_upload_job(state, job, progress, cancel)
                .await
                .map(|summary| (summary, None));
        }
        TOPIC_P115_RAPID => {
            return crate::rapid_ingest::run_p115_rapid_job(state, job, progress, cancel)
                .await
                .map(|summary| (summary, None));
        }
        TOPIC_PROBE_BATCH => {
            return run_probe_batch_job(state, job, progress, cancel)
                .await
                .map(|summary| (summary, None));
        }
        other => return Err(format!("暂不支持的任务主题：{other}")),
    };
    summary
        .map(|summary| (summary, None))
        .map_err(|err| format!("任务结果序列化失败：{err}"))
}

async fn run_subtitle_download(
    state: &AppState,
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> Result<serde_json::Result<Value>, String> {
    let report = state
        .media_pipeline
        .store_subtitles_locally(true, progress, Some(cancel))
        .await
        .map_err(|err| err.to_string())?;
    Ok(serde_json::to_value(report))
}

async fn run_library_delete_job(
    state: &AppState,
    job: &OutboxJobRecord,
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    let payload: LibraryDeleteJobPayload = job_payload(job)?;
    let total = payload.items.len();
    let episodes = payload.items.iter().any(|t| t.episode_id.is_some());
    let unit = if episodes { "集" } else { "部作品" };
    let mut report = LibraryDeleteReport {
        total,
        episodes,
        ..LibraryDeleteReport::default()
    };
    let mut stopped_early = false;
    for (idx, target) in payload.items.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            stopped_early = true;
            break;
        }
        let _ = progress.send(TaskProgress {
            done: idx,
            total,
            current: Some(format!("正在删除《{}》", target.title)),
        });
        let (media_item_id, library_id) = (target.media_item_id, target.library_id);
        let scope = match target.episode_id {
            Some(episode_id) => MediaDeleteScope::Episode {
                media_item_id,
                episode_id,
                library_id,
            },
            None => MediaDeleteScope::Item {
                media_item_id,
                library_id,
            },
        };
        match state.media_pipeline.delete_for_user(&scope).await {
            Ok(r) => {
                report.deleted_items += 1;
                report.cloud_files += r.cloud_files;
                report.cloud_directories += r.cloud_directories;
                report.local_files += r.local_files;
                report.image_files += r.image_files;
                report.organize_logs += r.organize_logs;
            }
            Err(MediaError::Db(DbError::NotFound(_))) => {}
            Err(err) => {
                let stop = matches!(
                    &err,
                    MediaError::Storage(StorageError::P115(p115))
                        if p115.is_risk_signal()
                            || matches!(p115, p115_core::P115Error::SessionExpired { .. })
                );
                report.failed.push(format!("《{}》：{err}", target.title));
                if stop {
                    let remaining = total.saturating_sub(idx + 1);
                    if remaining > 0 {
                        report.failed.push(format!(
                            "触发 115 风控或登录失效，其余 {remaining} {unit}已停止删除"
                        ));
                    }
                    stopped_early = true;
                    break;
                }
            }
        }
    }
    let _ = progress.send(TaskProgress {
        done: report.deleted_items,
        total,
        current: Some(format!("已删除 {}/{total} {unit}", report.deleted_items)),
    });
    if !stopped_early && report.deleted_items == 0 && !report.failed.is_empty() {
        return Err(report.failed.join("；"));
    }
    serde_json::to_value(report).map_err(|err| format!("任务结果序列化失败：{err}"))
}

async fn run_scan_job(
    state: &AppState,
    job: &OutboxJobRecord,
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> Result<JobOutcome, String> {
    let mut next = None;
    let parsed: MediaScanJobPayload = job_payload(job)?;
    let probe_override = parsed.probe_override.or(parsed.request.run_probe);
    let mut scan_req = parsed.request.clone();
    // Always defer probing until the whole ingest batch (including all share continuations) completes.
    scan_req.run_probe = Some(false);

    let mut report = Box::pin(
        state
            .media_pipeline
            .run_scan_and_organize_with_cursor_and_cancel(
                scan_req,
                parsed.share_cursor.as_ref(),
                Some(progress),
                Some(cancel),
            ),
    )
    .await
    .map_err(|err| err.to_string())?;

    let replaced = std::mem::take(&mut report.replaced_file_ids);
    if let Some(note) = Box::pin(crate::upgrade::remove_replaced(state, &replaced)).await {
        report.notices.push(note);
    }

    let mut accumulated = merge_probe_ids(
        &parsed.accumulated_probe_file_ids,
        &report.pending_probe_file_ids,
    );

    if let Some(cursor) = report.share_continuation.take()
        && parsed.request.action_mode == OrganizeActionMode::Organize
        && matches!(parsed.request.source_mode, ScanSourceMode::P115Share)
    {
        report.notices.push(format!(
            "分享仍有待扫描内容（下一批：第 {} 批）",
            cursor.batch_index
        ));
        let dedupe_key = parsed
            .request
            .account_id
            .zip(parsed.request.share.as_ref())
            .map_or_else(
                || format!("share-cont:{}:{}", job.id, cursor.batch_index),
                |(account, share)| crate::routes::media::share_scan_dedupe_key(account, share),
            );
        let label = crate::routes::media::describe_scan_task(&parsed.request, Some(&cursor));
        let payload = serde_json::to_value(MediaScanJobPayload {
            label,
            request: parsed.request,
            share_cursor: Some(cursor),
            accumulated_probe_file_ids: std::mem::take(&mut accumulated),
            probe_override,
        })
        .map_err(|err| format!("续扫任务参数序列化失败：{err}"))?;
        next = Some(NextShareBatch {
            dedupe_key,
            payload,
        });
    } else if !cancel.load(Ordering::Relaxed) && !accumulated.is_empty() {
        let count = accumulated.len();
        match crate::probe_service::enqueue_post_ingest_probe_if_enabled(
            state,
            accumulated,
            probe_override,
            &parsed.label,
        )
        .await
        {
            Ok(Some(_)) => {
                report.notices.push(format!(
                    "已将本批新入库的 {count} 个文件加入后台媒体探测队列"
                ));
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(job_id = %job.id, error = %err, "failed to enqueue post-ingest probe");
            }
        }
    }
    let summary =
        serde_json::to_value(report).map_err(|err| format!("任务结果序列化失败：{err}"))?;
    Ok((summary, next))
}

fn merge_probe_ids(existing: &[Uuid], incoming: &[Uuid]) -> Vec<Uuid> {
    let mut seen = std::collections::HashSet::with_capacity(existing.len() + incoming.len());
    existing
        .iter()
        .chain(incoming.iter())
        .copied()
        .filter(|id| seen.insert(*id))
        .collect()
}

async fn run_probe_batch_job(
    state: &AppState,
    job: &OutboxJobRecord,
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    let payload: MediaProbeBatchJobPayload = job_payload(job)?;
    let pool = state.db.pool();
    let settings = crate::probe_service::load_settings(pool)
        .await
        .map_err(|err| err.to_string())?;
    let pending = if payload.all {
        meridian_db::MediaRepo::list_pending_probe_files(pool).await
    } else {
        meridian_db::MediaRepo::list_pending_probe_files_by_ids(pool, &payload.file_ids).await
    }
    .map_err(|err| err.to_string())?;

    let summary = crate::probe_service::run_probe_batch(
        state,
        pending,
        crate::probe_service::ProbeRunOptions {
            max_files: None,
            interval_secs: settings.interval_secs,
            include_shares: payload.include_shares,
        },
        &|| cancel.load(Ordering::Relaxed),
        &|p| {
            let progress = progress.clone();
            async move {
                progress.send_replace(TaskProgress {
                    done: p.done,
                    total: p.total,
                    current: Some(p.current),
                });
            }
        },
    )
    .await;

    for entry in &summary.logs {
        match entry.kind {
            crate::probe_service::ProbeLogKind::Warn => {
                tracing::warn!(msg = %entry.message, "media probe");
            }
            crate::probe_service::ProbeLogKind::Info => {
                tracing::info!(msg = %entry.message, "media probe");
            }
        }
    }

    progress.send_replace(TaskProgress {
        done: summary.targeted,
        total: summary.targeted,
        current: None,
    });
    serde_json::to_value(summary).map_err(|err| format!("探测任务结果序列化失败：{err}"))
}

async fn run_reidentify_job(
    state: &AppState,
    job: &OutboxJobRecord,
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    let batch: LogBatchJobPayload = job_payload(job)?;
    let target = batch
        .target
        .as_ref()
        .map(|(work, kind)| (work.clone(), kind.as_str()));
    let report = Box::pin(state.media_pipeline.reidentify_logs(
        &batch.ids,
        target,
        batch.use_ai,
        batch.pending_only,
        progress,
        Some(cancel),
    ))
    .await
    .map_err(|err| err.to_string())?;
    serde_json::to_value(report).map_err(|err| format!("任务结果序列化失败：{err}"))
}

async fn run_plugin_task_job(
    state: &AppState,
    job: &OutboxJobRecord,
    progress: &watch::Sender<TaskProgress>,
) -> Result<Value, String> {
    let payload: PluginTaskJobPayload = job_payload(job)?;
    let runtime = &state.plugin_runtime;
    let instance = runtime
        .load_enabled(
            payload.instance_id,
            Some(meridian_plugin_sdk::PluginCapability::Task),
        )
        .await
        .map_err(|err| err.to_string())?;
    progress.send_replace(TaskProgress {
        done: 0,
        total: 0,
        current: Some(format!("正在运行插件：{}", instance.display_name)),
    });
    let (output, _) = runtime
        .run_task(&instance, &payload.trigger_kind)
        .await
        .map_err(|err| err.to_string())?;
    let (summary, changed, issues) = crate::workflow::nodes::parse_plugin_task_output(&output, 500);
    progress.send_replace(TaskProgress {
        done: 1,
        total: 1,
        current: None,
    });
    Ok(json!({
        "summary": summary,
        "changed": changed,
        "issues": issues,
    }))
}

async fn run_p115_upload_job(
    state: &AppState,
    job: &OutboxJobRecord,
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    let mut payload: P115UploadJobPayload = job_payload(job)?;
    let checkpoints = state.config.data_dir.join("upload-checkpoints");
    let total = payload.local_paths.len();
    let fs = state.p115_fs();
    let mut failed = Vec::new();

    let mut processed = 0;
    for (done, raw) in payload.local_paths.clone().iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if payload.finished.iter().any(|item| item["path"] == **raw) {
            processed += 1;
            continue;
        }
        let path = match state.local_fs.ensure_file_in_sandbox(raw) {
            Ok(path) => path,
            Err(err) => {
                processed += 1;
                failed.push(format!("{raw}：{err}"));
                continue;
            }
        };
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("文件")
            .to_owned();
        let upload = fs.upload_local_file(
            payload.account_id,
            &path,
            payload.target_cid,
            &checkpoints,
            |update| {
                let status = match update.stage {
                    UploadStage::Hashing => format!("{name} · 计算哈希"),
                    UploadStage::Initializing => format!("{name} · 秒传校验"),
                    UploadStage::Uploading => {
                        let pct = (u128::from(update.bytes_sent) * 100)
                            / u128::from(update.total_bytes.max(1));
                        format!("{name} · OSS 上传 {pct}%")
                    }
                    UploadStage::Completing => format!("{name} · 完成合并"),
                    UploadStage::InstantDone => format!("{name} · 秒传完成"),
                    UploadStage::Done => format!("{name} · 上传完成"),
                };
                progress.send_replace(TaskProgress {
                    done,
                    total,
                    current: Some(status),
                });
            },
        );
        // A large file takes hours, so it can be stopped midway; the next run continues it.
        let outcome = tokio::select! {
            outcome = upload => outcome,
            () = cancelled(cancel) => break,
        };
        processed += 1;

        match outcome {
            Ok(result) => {
                payload.finished.push(json!({
                    "path": raw, "file_name": result.file_name, "size_bytes": result.size_bytes, "sha1": result.sha1,
                    "pickcode": result.pickcode, "file_id": result.file_id, "instant_uploaded": result.instant_uploaded,
                }));
                if let Ok(saved) = serde_json::to_value(&payload)
                    && let Err(err) = OutboxRepo::set_payload(state.db.pool(), job.id, &saved).await
                {
                    tracing::warn!(error = %err, "could not record a finished upload");
                }
            }
            Err(err) => {
                failed.push(format!("{name}：{err}"));
                if is_upstream_denial(&err) {
                    failed.push("上游触发风控或鉴权拒绝，已停止剩余文件上传".to_owned());
                    break;
                }
            }
        }
    }

    progress.send_replace(TaskProgress {
        done: processed,
        total,
        current: None,
    });
    let items = payload.finished;
    let uploaded = items.len();
    let instant_uploaded = items
        .iter()
        .filter(|item| item["instant_uploaded"] == true)
        .count();
    if uploaded == 0 && !failed.is_empty() && !cancel.load(Ordering::Relaxed) {
        return Err(failed.join("；"));
    }
    Ok(
        json!({ "uploaded": uploaded, "instant_uploaded": instant_uploaded, "failed": failed, "items": items }),
    )
}

/// Resolves once `cancel` is set.
async fn cancelled(cancel: &AtomicBool) {
    while !cancel.load(Ordering::Relaxed) {
        tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
    }
}

fn strip_bulk_summary(mut summary: Value) -> Value {
    if let Some(fields) = summary.as_object_mut() {
        fields.remove("items");
    }
    summary
}

pub(crate) fn publish_job_event(state: &AppState, job: &OutboxJobRecord) {
    if let Ok(mut val) = serde_json::to_value(job) {
        if let Some(payload) = val.get_mut("payload").and_then(Value::as_object_mut) {
            payload.remove("ids");
            payload.remove("file_ids");
            payload.remove("items");
            payload.remove("finished");
            payload.remove("accumulated_probe_file_ids");
            payload.remove("share_cursor");
            payload.remove("plan");
        }
        if let Some(summary) = val.get_mut("result_summary") {
            *summary = strip_bulk_summary(std::mem::take(summary));
        }
        state.event_bus.publish_admin("outbox.job.updated", val);
    }
}

/// Broadcasts updated Outbox queue counters over `/api/v1/events`.
pub async fn publish_queue_stats(state: &AppState) {
    if let Ok(stats) = OutboxRepo::stats(state.db.pool()).await
        && let Ok(val) = serde_json::to_value(stats)
    {
        state.event_bus.publish_admin("outbox.queue.stats", val);
    }
}
