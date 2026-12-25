//! Validity patrol and cleanup for 0-byte share nodes (`FR-02`).
//!
//! Each ingested share is checked with one read-only `share/snap` call. Only a structured 115
//! business error marks a share expired; network or risk-control failures leave flags untouched.
//! Both the patrol and the cleanup run as Outbox jobs, so every run shows in the task records.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use meridian_db::{
    DbError, EnqueueOutboxParams, MediaDeleteScope, MediaRepo, OutboxJobRecord, PluginRepo,
    ShareCheckResult, ShareKey, ShareRepo,
};
use meridian_media::TaskProgress;
use meridian_plugin_host::{SHARE_DIRECT_DEFAULT_PATROL_HOURS, SHARE_DIRECT_PLUGIN_ID};
use meridian_storage::{ShareExpiry, ShareStatus, StorageError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::sync::watch;
use uuid::Uuid;

use crate::outbox_worker::{TOPIC_SHARE_CONVERT, TOPIC_SHARE_PATROL, TOPIC_SHARE_PURGE, enqueue};
use crate::state::AppState;

const FIRST_PATROL_DELAY: Duration = Duration::from_mins(5);
const PAUSE_BETWEEN_SHARES: Duration = Duration::from_secs(1);
/// An automatic cleanup waits for this many failing checks in a row…
pub const AUTO_PURGE_MIN_CHECKS: i32 = 2;
/// …spanning at least this many hours, so a share under review or a brief 115 hiccup survives.
pub const AUTO_PURGE_GRACE_HOURS: i32 = 24;

/// Switch and settings of the built-in "分享直连" plugin.
#[derive(Debug, Clone, Copy)]
pub struct ShareDirectSettings {
    pub enabled: bool,
    pub patrol_hours: u64,
    pub auto_purge: bool,
    /// Shares with an end date are saved into the drive instead of played directly.
    pub save_expiring: bool,
}

/// Reads the built-in plugin's switch; a missing record (bootstrap not run) counts as enabled.
pub async fn share_direct_settings(state: &AppState) -> Result<ShareDirectSettings, DbError> {
    let instance = PluginRepo::list_instances(state.db.pool())
        .await?
        .into_iter()
        .find(|i| i.plugin_id == SHARE_DIRECT_PLUGIN_ID);
    Ok(instance.map_or(
        ShareDirectSettings {
            enabled: true,
            patrol_hours: SHARE_DIRECT_DEFAULT_PATROL_HOURS,
            auto_purge: false,
            save_expiring: false,
        },
        |i| ShareDirectSettings {
            enabled: i.enabled,
            patrol_hours: i
                .config_json
                .get("patrol_hours")
                .and_then(Value::as_u64)
                .unwrap_or(SHARE_DIRECT_DEFAULT_PATROL_HOURS)
                .clamp(1, 168),
            auto_purge: i
                .config_json
                .get("auto_purge")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            save_expiring: i
                .config_json
                .get("save_expiring")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        },
    ))
}

/// What a cleanup removed.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SharePurgeReport {
    pub purged_shares: usize,
    /// `片名 (年份)` of each title that lost files.
    pub purged_works: Vec<String>,
    pub purged_files: usize,
    pub local_files: usize,
    pub image_files: usize,
    pub organize_logs: u64,
    /// One line per share or file that could not be removed.
    pub failed: Vec<String>,
}

/// Outcome of one patrol run.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SharePatrolReport {
    pub checked: usize,
    pub valid: usize,
    pub expired: usize,
    /// Shares whose check failed for transient reasons and were left unchanged.
    pub skipped: usize,
    pub changed_nodes: u64,
    /// Expiring shares queued to be saved into the drive.
    pub queued_converts: usize,
    /// `标题（分享码）：115 的原话` for each expired share.
    pub expired_shares: Vec<String>,
    #[serde(flatten)]
    pub purge: SharePurgeReport,
}

/// Payload of [`TOPIC_SHARE_PURGE`] and [`TOPIC_SHARE_CONVERT`]: the shares to handle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareJobPayload {
    pub label: String,
    pub shares: Vec<ShareKey>,
}

/// Checks one share and stores the result. `Ok(None)` means the check could not be made.
pub async fn check_share(
    state: &AppState,
    account_id: Uuid,
    share_code: &str,
    receive_code: Option<&str>,
) -> Result<Option<(ShareCheckResult, u64)>, DbError> {
    let result = match state
        .storage_pool
        .share_check(account_id, share_code, receive_code)
        .await
    {
        Ok(ShareStatus::Alive { title, expiry }) => alive_result(title, expiry),
        Ok(ShareStatus::Dead { code, message }) => ShareCheckResult::Dead {
            error: dead_error(code, &message),
        },
        Err(err) => {
            log_skipped(share_code, &err);
            return Ok(None);
        }
    };
    let changed = ShareRepo::record_check(state.db.pool(), account_id, share_code, &result).await?;
    Ok(Some((result, changed)))
}

/// What an open share looks like on its record.
pub(crate) fn alive_result(title: Option<String>, expiry: ShareExpiry) -> ShareCheckResult {
    ShareCheckResult::Alive {
        title,
        long_term: expiry == ShareExpiry::Never,
        expires_at: match expiry {
            ShareExpiry::At(secs) => OffsetDateTime::from_unix_timestamp(secs).ok(),
            ShareExpiry::Never | ShareExpiry::Unknown => None,
        },
    }
}

fn dead_error(code: i64, message: &str) -> String {
    let message = message.trim();
    if message.is_empty() {
        format!("115 错误 {code}")
    } else {
        format!("{message}（{code}）")
    }
}

fn log_skipped(share_code: &str, err: &StorageError) {
    tracing::warn!(%share_code, error = %err, "share patrol: check skipped");
}

/// Checks every ingested share once, then, when the plugin allows it, removes the shares
/// that stayed expired past the grace period.
pub async fn patrol_shares(
    state: &AppState,
    progress: Option<&watch::Sender<TaskProgress>>,
    cancel: Option<&AtomicBool>,
) -> Result<SharePatrolReport, String> {
    let stopped = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let shares = ShareRepo::list(state.db.pool())
        .await
        .map_err(|e| e.to_string())?;
    let mut report = SharePatrolReport::default();
    for (idx, share) in shares.iter().enumerate() {
        if stopped() {
            return Ok(report);
        }
        if idx > 0 {
            tokio::time::sleep(PAUSE_BETWEEN_SHARES).await;
        }
        let label = share.title.as_deref().unwrap_or(&share.share_code);
        if let Some(p) = progress {
            p.send_replace(TaskProgress {
                done: idx,
                total: shares.len(),
                current: Some(label.to_owned()),
            });
        }
        report.checked += 1;
        match check_share(
            state,
            share.account_id,
            &share.share_code,
            share.receive_code.as_deref(),
        )
        .await
        .map_err(|e| e.to_string())?
        {
            Some((ShareCheckResult::Alive { .. }, changed)) => {
                report.valid += 1;
                report.changed_nodes += changed;
            }
            Some((ShareCheckResult::Dead { error }, changed)) => {
                report.expired += 1;
                report.changed_nodes += changed;
                report
                    .expired_shares
                    .push(format!("{label}（{}）：{error}", share.share_code));
            }
            None => report.skipped += 1,
        }
    }
    let settings = share_direct_settings(state)
        .await
        .map_err(|e| e.to_string())?;
    if settings.auto_purge && !stopped() {
        let due = ShareRepo::list_due_for_cleanup(
            state.db.pool(),
            AUTO_PURGE_MIN_CHECKS,
            AUTO_PURGE_GRACE_HOURS,
        )
        .await
        .map_err(|e| e.to_string())?;
        if !due.is_empty() {
            report.purge = purge_shares(state, &due, progress, cancel).await;
        }
    }
    if settings.save_expiring && !stopped() {
        let expiring = ShareRepo::list_expiring(state.db.pool())
            .await
            .map_err(|e| e.to_string())?;
        if !expiring.is_empty() {
            report.queued_converts = expiring.len();
            enqueue_convert(state, expiring, Some("expiring"))
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(report)
}

/// Removes everything the given expired shares put into the library: STRM and NFO files,
/// subtitles, artwork nobody else uses, organize logs and the share's records. Shares that
/// opened again are left alone. Nothing in any 115 drive is touched.
pub async fn purge_shares(
    state: &AppState,
    shares: &[ShareKey],
    progress: Option<&watch::Sender<TaskProgress>>,
    cancel: Option<&AtomicBool>,
) -> SharePurgeReport {
    let mut report = SharePurgeReport::default();
    let expired: BTreeSet<ShareKey> = match ShareRepo::list_expired(state.db.pool()).await {
        Ok(rows) => rows.into_iter().collect(),
        Err(err) => {
            report.failed.push(format!("读取失效分享失败：{err}"));
            return report;
        }
    };
    let mut works = BTreeSet::new();
    for (idx, share) in shares.iter().enumerate() {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            break;
        }
        if !expired.contains(share) {
            report
                .failed
                .push(format!("{}：分享仍然有效，已跳过", share.share_code));
            continue;
        }
        if let Some(p) = progress {
            p.send_replace(TaskProgress {
                done: idx,
                total: shares.len(),
                current: Some(share.share_code.clone()),
            });
        }
        match purge_one(state, share, &mut report, &mut works).await {
            Ok(()) => report.purged_shares += 1,
            Err(err) => report.failed.push(format!("{}：{err}", share.share_code)),
        }
    }
    report.purged_works = works.into_iter().collect();
    report
}

async fn purge_one(
    state: &AppState,
    share: &ShareKey,
    report: &mut SharePurgeReport,
    works: &mut BTreeSet<String>,
) -> Result<(), String> {
    let pool = state.db.pool();
    let files = ShareRepo::media_files(pool, share.account_id, &share.share_code)
        .await
        .map_err(|e| e.to_string())?;
    for file in files {
        // An earlier file's delete may already have taken this one along with its title.
        if MediaRepo::get_media_file(pool, file.media_file_id)
            .await
            .map_err(|e| e.to_string())?
            .is_none()
        {
            continue;
        }
        let scope = MediaDeleteScope::File {
            media_item_id: file.media_item_id,
            file_id: file.media_file_id,
            library_id: file.library_id,
        };
        match state.media_pipeline.delete_media_scope(&scope).await {
            Ok(r) => {
                report.purged_files += 1;
                report.local_files += r.local_files;
                report.image_files += r.image_files;
                report.organize_logs += r.organize_logs;
                works.insert(file.work);
            }
            Err(err) => report.failed.push(format!("{}：{err}", file.work)),
        }
    }
    let left = ShareRepo::delete_share_leftovers(pool, share.account_id, &share.share_code)
        .await
        .map_err(|e| e.to_string())?;
    report.organize_logs += left.organize_logs;
    Ok(())
}

/// Queues a patrol; a patrol already waiting or running is returned instead.
pub async fn enqueue_patrol(state: &AppState) -> Result<OutboxJobRecord, DbError> {
    enqueue(
        state,
        EnqueueOutboxParams {
            topic: TOPIC_SHARE_PATROL,
            dedupe_key: Some("all"),
            payload: &json!({ "label": "分享失效巡检" }),
            max_attempts: 1,
            delay_secs: 0,
        },
    )
    .await
}

/// Queues the removal of `shares`.
pub async fn enqueue_purge(
    state: &AppState,
    shares: Vec<ShareKey>,
) -> Result<OutboxJobRecord, DbError> {
    let label = if shares.len() == 1 {
        format!("清理失效分享 {}", shares[0].share_code)
    } else {
        format!("清理 {} 个失效分享", shares.len())
    };
    enqueue_share_job(state, TOPIC_SHARE_PURGE, label, shares, None).await
}

/// Queues saving `shares` into the drive.
pub async fn enqueue_convert(
    state: &AppState,
    shares: Vec<ShareKey>,
    dedupe_key: Option<&str>,
) -> Result<OutboxJobRecord, DbError> {
    let label = if shares.len() == 1 {
        format!("转存分享 {}", shares[0].share_code)
    } else {
        format!("转存 {} 个分享", shares.len())
    };
    enqueue_share_job(state, TOPIC_SHARE_CONVERT, label, shares, dedupe_key).await
}

async fn enqueue_share_job(
    state: &AppState,
    topic: &str,
    label: String,
    shares: Vec<ShareKey>,
    dedupe_key: Option<&str>,
) -> Result<OutboxJobRecord, DbError> {
    let payload = serde_json::to_value(ShareJobPayload { label, shares }).unwrap_or_default();
    enqueue(
        state,
        EnqueueOutboxParams {
            topic,
            dedupe_key,
            payload: &payload,
            max_attempts: 1,
            delay_secs: 0,
        },
    )
    .await
}

/// Spawns the loop that queues a patrol every few hours until `shutdown_rx` signals `true`.
pub fn spawn_share_patrol(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        let mut wait = FIRST_PATROL_DELAY;
        loop {
            tokio::select! {
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
                () = tokio::time::sleep(wait) => {}
            }
            let settings = match share_direct_settings(&state).await {
                Ok(s) => s,
                Err(err) => {
                    tracing::warn!(error = %err, "share patrol: cannot read plugin settings");
                    wait = Duration::from_hours(SHARE_DIRECT_DEFAULT_PATROL_HOURS);
                    continue;
                }
            };
            wait = Duration::from_hours(settings.patrol_hours);
            if !settings.enabled {
                continue;
            }
            match ShareRepo::counts(state.db.pool()).await {
                Ok((0, _)) => continue,
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "share patrol: cannot list shares");
                    continue;
                }
            }
            if let Err(err) = enqueue_patrol(&state).await {
                tracing::warn!(error = %err, "share patrol: cannot queue the patrol");
            }
        }
    });
}
