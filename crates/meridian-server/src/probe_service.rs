//! Shared media probe settings, workflow bidirectional sync, and anti-risk batch probe engine.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::future::Future;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::StreamExt as _;
use meridian_db::{
    DbError, EnqueueOutboxParams, MediaRepo, OutboxJobRecord, PendingProbeFile, PgPool,
    SaveWorkflowParams, SystemSettingsRepo, WorkflowRepo,
};
use meridian_media::MediaError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::outbox_worker::{self, MediaProbeBatchJobPayload};
use crate::state::AppState;

/// `system_settings` key for global media probe settings.
pub const MEDIA_PROBE_SETTINGS_KEY: &str = "media_probe";
/// Built-in scheduled backfill workflow slug kept in sync with probe settings.
pub const SYSTEM_MEDIA_INFO_SLUG: &str = "system.media-info";
/// Default maximum files processed per scheduled backfill run.
pub const PROBE_DEFAULT_MAX_FILES: u64 = 100;
/// Maximum configurable files per scheduled backfill run.
pub const PROBE_MAX_FILES: u64 = 5000;
/// Maximum concurrent probe workers (115 is sensitive to parallel link requests).
pub const PROBE_MAX_WORKERS: u64 = 3;
/// Minimum interval (seconds) between two 115 direct-link requests across workers.
pub const PROBE_MIN_INTERVAL_SECS: f64 = 0.5;
/// Maximum interval (seconds) between two 115 direct-link requests across workers.
pub const PROBE_MAX_INTERVAL_SECS: f64 = 600.0;
/// Consecutive non-risk errors after which a batch stops for this run.
pub const PROBE_MAX_CONSECUTIVE_ERRORS: u32 = 5;

const fn default_max_files() -> u64 {
    PROBE_DEFAULT_MAX_FILES
}

const fn default_workers() -> u64 {
    1
}

const fn default_interval_secs() -> f64 {
    1.0
}

const fn default_true() -> bool {
    true
}

/// Global media probing settings shared across post-ingest tasks and scheduled backfill.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaProbeSettings {
    /// Maximum files processed in each `system.media-info` backfill run (`1..=5000`).
    #[serde(default = "default_max_files")]
    pub backfill_max_files: u64,
    /// Concurrent probe workers (`1..=3`).
    #[serde(default = "default_workers")]
    pub workers: u64,
    /// Minimum interval in seconds between 115 direct-link requests (`0.5..=600.0`).
    #[serde(default = "default_interval_secs")]
    pub interval_secs: f64,
    /// Whether scheduled backfill includes 0-byte share files.
    #[serde(default = "default_true")]
    pub include_shares: bool,
    /// Whether newly ingested batches automatically enqueue a unified post-ingest probe job.
    #[serde(default)]
    pub auto_probe_on_ingest: bool,
    /// Whether post-ingest automatic probing also probes 0-byte share files.
    #[serde(default = "default_true")]
    pub auto_probe_include_shares: bool,
}

impl Default for MediaProbeSettings {
    fn default() -> Self {
        Self {
            backfill_max_files: PROBE_DEFAULT_MAX_FILES,
            workers: 1,
            interval_secs: 1.0,
            include_shares: true,
            auto_probe_on_ingest: false,
            auto_probe_include_shares: true,
        }
    }
}

impl MediaProbeSettings {
    /// Validates numeric bounds before persisting user input.
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=PROBE_MAX_FILES).contains(&self.backfill_max_files) {
            return Err(format!("每次最多探测数量需在 1–{PROBE_MAX_FILES} 之间"));
        }
        if !(1..=PROBE_MAX_WORKERS).contains(&self.workers) {
            return Err(format!("探测并发数需在 1–{PROBE_MAX_WORKERS} 之间"));
        }
        if !self.interval_secs.is_finite()
            || !(PROBE_MIN_INTERVAL_SECS..=PROBE_MAX_INTERVAL_SECS).contains(&self.interval_secs)
        {
            return Err(format!(
                "115 直链请求间隔需在 {PROBE_MIN_INTERVAL_SECS}–{PROBE_MAX_INTERVAL_SECS} 秒之间"
            ));
        }
        Ok(())
    }

    /// Returns a clamped copy safe for runtime execution.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let interval = if self.interval_secs.is_finite() {
            self.interval_secs
                .clamp(PROBE_MIN_INTERVAL_SECS, PROBE_MAX_INTERVAL_SECS)
        } else {
            1.0
        };
        Self {
            backfill_max_files: self.backfill_max_files.clamp(1, PROBE_MAX_FILES),
            workers: self.workers.clamp(1, PROBE_MAX_WORKERS),
            interval_secs: interval,
            include_shares: self.include_shares,
            auto_probe_on_ingest: self.auto_probe_on_ingest,
            auto_probe_include_shares: self.auto_probe_include_shares,
        }
    }
}

/// Loads [`MediaProbeSettings`], seeding backfill fields from the `system.media-info` workflow
/// when `system_settings['media_probe']` has not yet been written.
pub async fn load_settings(pool: &PgPool) -> Result<MediaProbeSettings, DbError> {
    let stored = SystemSettingsRepo::get_json(pool, MEDIA_PROBE_SETTINGS_KEY).await?;
    let has_stored = stored.is_some();
    let mut settings = stored
        .and_then(|v| serde_json::from_value::<MediaProbeSettings>(v).ok())
        .unwrap_or_default()
        .sanitized();

    if !has_stored
        && let Some(wf) = WorkflowRepo::get_by_slug(pool, SYSTEM_MEDIA_INFO_SLUG).await?
        && let Some(cfg) = find_probe_node_config(&wf.graph_json)
    {
        apply_node_config(&mut settings, cfg);
    }

    Ok(settings.sanitized())
}

/// Persists [`MediaProbeSettings`] and mirrors its backfill settings into `system.media-info`.
pub async fn save_settings(
    pool: &PgPool,
    settings: &MediaProbeSettings,
) -> Result<MediaProbeSettings, DbError> {
    let clean = settings.sanitized();
    let value = serde_json::to_value(&clean).unwrap_or_else(|_| json!({}));
    SystemSettingsRepo::upsert_json(pool, MEDIA_PROBE_SETTINGS_KEY, &value, None).await?;

    if let Some(wf) = WorkflowRepo::get_by_slug(pool, SYSTEM_MEDIA_INFO_SLUG).await? {
        let mut graph = wf.graph_json.clone();
        if update_probe_node_config(&mut graph, &clean) {
            let _ = WorkflowRepo::update(
                pool,
                wf.id,
                &SaveWorkflowParams {
                    name: &wf.name,
                    description: wf.description.as_deref(),
                    trigger_spec: &wf.trigger_spec,
                    graph_json: &graph,
                },
                None,
            )
            .await?;
        }
    }

    Ok(clean)
}

/// Syncs backfill parameters back to `system_settings['media_probe']` when the admin edits the
/// built-in `system.media-info` workflow directly in the visual workflow editor.
pub async fn sync_from_workflow_graph(pool: &PgPool, slug: Option<&str>, graph: &Value) {
    if slug != Some(SYSTEM_MEDIA_INFO_SLUG) {
        return;
    }
    let Some(cfg) = find_probe_node_config(graph) else {
        return;
    };
    let Ok(mut current) = load_settings(pool).await else {
        return;
    };
    apply_node_config(&mut current, cfg);
    let clean = current.sanitized();
    if let Ok(value) = serde_json::to_value(&clean) {
        let _ = SystemSettingsRepo::upsert_json(pool, MEDIA_PROBE_SETTINGS_KEY, &value, None).await;
    }
}

fn find_probe_node_config(graph: &Value) -> Option<&Value> {
    graph
        .get("nodes")?
        .as_array()?
        .iter()
        .find(|n| n.get("node_type").and_then(Value::as_str) == Some("media.probe_backfill"))
        .and_then(|n| n.get("config"))
}

fn apply_node_config(settings: &mut MediaProbeSettings, cfg: &Value) {
    if let Some(v) = cfg.get("max_files").and_then(Value::as_u64) {
        settings.backfill_max_files = v;
    }
    if let Some(v) = cfg.get("workers").and_then(Value::as_u64) {
        settings.workers = v;
    }
    if let Some(v) = cfg.get("interval_secs").and_then(Value::as_f64) {
        settings.interval_secs = v;
    }
    if let Some(v) = cfg.get("include_shares").and_then(Value::as_bool) {
        settings.include_shares = v;
    }
}

fn update_probe_node_config(graph: &mut Value, settings: &MediaProbeSettings) -> bool {
    let Some(nodes) = graph.get_mut("nodes").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    for node in nodes {
        if node.get("node_type").and_then(Value::as_str) != Some("media.probe_backfill") {
            continue;
        }
        let Some(obj) = node.as_object_mut() else {
            continue;
        };
        let cfg = obj.entry("config").or_insert_with(|| json!({}));
        let Some(cfg_obj) = cfg.as_object_mut() else {
            continue;
        };
        let next_max = json!(settings.backfill_max_files);
        let next_workers = json!(settings.workers);
        let next_interval = json!(settings.interval_secs);
        let next_shares = json!(settings.include_shares);
        if cfg_obj.get("max_files") != Some(&next_max)
            || cfg_obj.get("workers") != Some(&next_workers)
            || cfg_obj.get("interval_secs") != Some(&next_interval)
            || cfg_obj.get("include_shares") != Some(&next_shares)
        {
            cfg_obj.insert("max_files".to_owned(), next_max);
            cfg_obj.insert("workers".to_owned(), next_workers);
            cfg_obj.insert("interval_secs".to_owned(), next_interval);
            cfg_obj.insert("include_shares".to_owned(), next_shares);
            changed = true;
        }
    }
    changed
}

/// Execution options for [`run_probe_batch`].
#[derive(Debug, Clone, Copy)]
pub struct ProbeRunOptions {
    /// Maximum files to attempt in this run (`None` processes all non-skipped candidates).
    pub max_files: Option<usize>,
    pub workers: u64,
    pub interval_secs: f64,
    pub include_shares: bool,
}

/// Progress snapshot emitted during [`run_probe_batch`].
#[derive(Debug, Clone)]
pub struct ProbeBatchProgress {
    pub done: usize,
    pub total: usize,
    pub probed: usize,
    pub failed: usize,
    pub current: String,
}

/// Severity of per-file or run-level messages emitted by [`run_probe_batch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeLogKind {
    Info,
    Warn,
}

/// One structured log line emitted by [`run_probe_batch`].
#[derive(Debug, Clone)]
pub struct ProbeLogEntry {
    pub kind: ProbeLogKind,
    pub message: String,
    pub meta: Value,
}

/// Final outcome returned by [`run_probe_batch`].
#[derive(Debug, Clone, Serialize)]
pub struct ProbeBatchSummary {
    pub total_candidates: usize,
    pub targeted: usize,
    pub probed: u64,
    pub failed: u64,
    pub remaining: usize,
    pub skipped_shares: usize,
    pub stopped_reason: Option<String>,
    pub ffprobe_missing: bool,
    pub failures: Vec<String>,
    pub summary: String,
    #[serde(skip)]
    pub logs: Vec<ProbeLogEntry>,
}

/// Enqueues a unified post-ingest probe Outbox job when enabled by `probe_override` or global settings.
pub async fn enqueue_post_ingest_probe_if_enabled(
    state: &AppState,
    file_ids: Vec<Uuid>,
    probe_override: Option<bool>,
    label_hint: &str,
) -> Result<Option<OutboxJobRecord>, String> {
    let mut seen = HashSet::new();
    let deduped: Vec<Uuid> = file_ids.into_iter().filter(|id| seen.insert(*id)).collect();
    if deduped.is_empty() {
        return Ok(None);
    }

    let settings = load_settings(state.db.pool())
        .await
        .map_err(|err| err.to_string())?;
    let enabled = probe_override.unwrap_or(settings.auto_probe_on_ingest);
    if !enabled {
        return Ok(None);
    }

    let clean_hint = label_hint
        .trim()
        .strip_suffix(" · 模拟预览")
        .unwrap_or(label_hint.trim());
    let label = if clean_hint.is_empty() {
        format!("新入库媒体探测（{} 个文件）", deduped.len())
    } else {
        format!("新入库媒体探测 · {clean_hint}（{} 个）", deduped.len())
    };
    let payload = serde_json::to_value(MediaProbeBatchJobPayload {
        label,
        file_ids: deduped,
        include_shares: settings.auto_probe_include_shares,
    })
    .map_err(|err| format!("媒体探测任务参数序列化失败：{err}"))?;

    let job = outbox_worker::enqueue(
        state,
        EnqueueOutboxParams {
            topic: outbox_worker::TOPIC_PROBE_BATCH,
            dedupe_key: None,
            payload: &payload,
            max_attempts: 1,
            delay_secs: 0,
        },
    )
    .await
    .map_err(|err| err.to_string())?;
    Ok(Some(job))
}

/// Filters `pending` by share policy and returns `(kept, skipped_share_count)`.
#[must_use]
pub fn filter_probe_queue(
    mut pending: Vec<PendingProbeFile>,
    include_shares: bool,
) -> (Vec<PendingProbeFile>, usize) {
    let before = pending.len();
    if !include_shares {
        pending.retain(|file| !file.is_share);
    }
    let skipped = before - pending.len();
    (pending, skipped)
}

/// Builds a concise Chinese summary line for backfill & post-ingest probe jobs.
#[must_use]
pub fn format_probe_summary(
    probed: u64,
    failed: u64,
    remaining: usize,
    skipped_shares: usize,
    stopped: Option<&str>,
) -> String {
    let mut out = format!("探测 {probed} 个，失败 {failed} 个，还剩 {remaining} 个");
    if skipped_shares > 0 {
        let _ = write!(out, "；{skipped_shares} 个分享入库文件按设置跳过");
    }
    if let Some(reason) = stopped {
        let _ = write!(out, "；{reason}");
    }
    out
}

/// A readable reason for a failed `ffprobe` run. Its stderr quotes the signed 115 direct link,
/// so URLs are dropped and common causes get a plain sentence.
#[must_use]
pub fn ffprobe_failure_reason(detail: &str) -> String {
    let lower = detail.to_ascii_lowercase();
    let known = [
        ("403 forbidden", "115 直链拒绝访问（403）"),
        ("404 not found", "115 直链已失效（404）"),
        (
            "moov atom not found",
            "MP4 缺少索引（moov），文件可能不完整",
        ),
        ("connection reset", "115 CDN 断开了连接"),
        ("硬超时", "探测超时"),
        ("timed out", "探测超时"),
        ("connection refused", "连接被拒绝"),
        ("invalid data found", "无法识别的媒体格式"),
        ("end of file", "文件不完整或读取中断"),
        ("原盘读取中断", "ISO 原盘读取中断"),
    ];
    if let Some((_, reason)) = known.iter().find(|(needle, _)| lower.contains(needle)) {
        return (*reason).to_owned();
    }
    let cleaned: Vec<&str> = detail
        .split_whitespace()
        .filter(|word| !word.contains("://"))
        .collect();
    let text = cleaned.join(" ");
    let text = text.trim_matches(|c: char| c == ':' || c == '|' || c.is_whitespace());
    if text.is_empty() {
        return "无法读取媒体流".to_owned();
    }
    let short: String = text.chars().take(120).collect();
    format!("无法读取媒体流：{short}")
}

/// What probing one pending file came to.
enum ProbeOutcome {
    Probed,
    /// The file itself cannot be probed; marked `failed` so later runs skip it.
    Failed(String, String),
    /// Not tried or a transient error: stays pending for the next run.
    Deferred(Option<(String, String)>),
}

struct BatchRun<'a, FCancel, FProg, FFut>
where
    FCancel: Fn() -> bool + Send + Sync,
    FProg: Fn(ProbeBatchProgress) -> FFut + Send + Sync,
    FFut: Future<Output = ()> + Send,
{
    is_cancelled: &'a FCancel,
    on_progress: &'a FProg,
    /// Earliest moment the next 115 direct link may be requested, across all workers.
    link_gate: tokio::sync::Mutex<Option<tokio::time::Instant>>,
    interval: Duration,
    stop: std::sync::Mutex<Option<String>>,
    consecutive_errors: AtomicU32,
    completed: AtomicUsize,
    probed: AtomicUsize,
    failed: AtomicUsize,
    total: usize,
}

impl<FCancel, FProg, FFut> BatchRun<'_, FCancel, FProg, FFut>
where
    FCancel: Fn() -> bool + Send + Sync,
    FProg: Fn(ProbeBatchProgress) -> FFut + Send + Sync,
    FFut: Future<Output = ()> + Send,
{
    async fn progress(&self, label: String) {
        (self.on_progress)(ProbeBatchProgress {
            done: self.completed.load(Ordering::Relaxed),
            total: self.total,
            probed: self.probed.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            current: label,
        })
        .await;
    }

    fn should_stop(&self) -> bool {
        (self.is_cancelled)()
            || self
                .stop
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some()
    }

    fn stop_with(&self, reason: String) {
        self.stop
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_or_insert(reason);
    }

    /// Waits for this worker's turn to request a 115 direct link; `false` when the run stops
    /// meanwhile. The lock is held while waiting so requests stay `interval` apart.
    async fn wait_for_link_slot(&self) -> bool {
        let mut next = self.link_gate.lock().await;
        if let Some(at) = *next {
            while tokio::time::Instant::now() < at {
                if self.should_stop() {
                    return false;
                }
                let left = at.saturating_duration_since(tokio::time::Instant::now());
                tokio::time::sleep(left.min(Duration::from_millis(250))).await;
            }
        }
        if self.should_stop() {
            return false;
        }
        *next = Some(tokio::time::Instant::now() + self.interval);
        true
    }
}

/// Probes `pending` with bounded concurrency, unified 115 link pacing, and immediate risk-circuit stop.
#[allow(clippy::too_many_lines)]
pub async fn run_probe_batch<FCancel, FProg, FFut>(
    state: &AppState,
    pending: Vec<PendingProbeFile>,
    options: ProbeRunOptions,
    is_cancelled: &FCancel,
    on_progress: &FProg,
) -> ProbeBatchSummary
where
    FCancel: Fn() -> bool + Send + Sync,
    FProg: Fn(ProbeBatchProgress) -> FFut + Send + Sync,
    FFut: Future<Output = ()> + Send,
{
    let total_candidates = pending.len();
    let (queue, skipped_shares) = filter_probe_queue(pending, options.include_shares);
    if queue.is_empty() {
        let summary = format_probe_summary(0, 0, 0, skipped_shares, None);
        return ProbeBatchSummary {
            total_candidates,
            targeted: 0,
            probed: 0,
            failed: 0,
            remaining: 0,
            skipped_shares,
            stopped_reason: None,
            ffprobe_missing: false,
            failures: Vec::new(),
            logs: vec![ProbeLogEntry {
                kind: ProbeLogKind::Info,
                message: summary.clone(),
                meta: json!({}),
            }],
            summary,
        };
    }

    if !state.media_pipeline.probe_runner.is_available().await {
        let summary = "未找到 ffprobe，已跳过".to_owned();
        return ProbeBatchSummary {
            total_candidates,
            targeted: queue.len(),
            probed: 0,
            failed: 0,
            remaining: queue.len(),
            skipped_shares,
            stopped_reason: Some(summary.clone()),
            ffprobe_missing: true,
            failures: Vec::new(),
            logs: vec![ProbeLogEntry {
                kind: ProbeLogKind::Warn,
                message: summary.clone(),
                meta: json!({}),
            }],
            summary,
        };
    }

    let take = options
        .max_files
        .map_or(queue.len(), |limit| queue.len().min(limit.max(1)));
    let workers = options.workers.clamp(1, PROBE_MAX_WORKERS);
    let interval = if options.interval_secs.is_finite() {
        options
            .interval_secs
            .clamp(PROBE_MIN_INTERVAL_SECS, PROBE_MAX_INTERVAL_SECS)
    } else {
        1.0
    };

    let (outcomes, stopped) = {
        let run = BatchRun {
            is_cancelled,
            on_progress,
            link_gate: tokio::sync::Mutex::new(None),
            interval: Duration::from_secs_f64(interval),
            stop: std::sync::Mutex::new(None),
            consecutive_errors: AtomicU32::new(0),
            completed: AtomicUsize::new(0),
            probed: AtomicUsize::new(0),
            failed: AtomicUsize::new(0),
            total: take,
        };
        run.progress("已选定本轮待探测文件".to_owned()).await;
        let run_ref = &run;
        let outcomes: Vec<ProbeOutcome> =
            futures_util::stream::iter(queue.iter().take(take).cloned())
                .map(|file| probe_one(state, run_ref, file))
                .buffer_unordered(usize::try_from(workers).unwrap_or(1))
                .collect()
                .await;
        let stopped = run
            .stop
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (outcomes, stopped)
    };

    let (mut probed, mut failed) = (0_u64, 0_u64);
    let mut failures = Vec::new();
    let mut logs = Vec::new();
    for outcome in &outcomes {
        match outcome {
            ProbeOutcome::Probed => probed += 1,
            ProbeOutcome::Failed(path, error) => {
                failed += 1;
                failures.push(format!("{path}：{error}"));
                logs.push(ProbeLogEntry {
                    kind: ProbeLogKind::Warn,
                    message: format!("探测失败：{path}"),
                    meta: json!({ "error": error }),
                });
            }
            ProbeOutcome::Deferred(Some((path, error))) => {
                failures.push(format!("{path}：{error}"));
                logs.push(ProbeLogEntry {
                    kind: ProbeLogKind::Warn,
                    message: format!("暂时无法探测：{path}"),
                    meta: json!({ "error": error }),
                });
            }
            ProbeOutcome::Deferred(None) => {}
        }
    }

    let done = usize::try_from(probed + failed).unwrap_or(usize::MAX);
    let remaining = queue.len().saturating_sub(done);
    let summary = format_probe_summary(
        probed,
        failed,
        remaining,
        skipped_shares,
        stopped.as_deref(),
    );
    let kind = if stopped.is_some() {
        ProbeLogKind::Warn
    } else {
        ProbeLogKind::Info
    };
    logs.push(ProbeLogEntry {
        kind,
        message: summary.clone(),
        meta: json!({}),
    });

    ProbeBatchSummary {
        total_candidates,
        targeted: take,
        probed,
        failed,
        remaining,
        skipped_shares,
        stopped_reason: stopped,
        ffprobe_missing: false,
        failures,
        summary,
        logs,
    }
}

async fn probe_one<FCancel, FProg, FFut>(
    state: &AppState,
    run: &BatchRun<'_, FCancel, FProg, FFut>,
    pending: PendingProbeFile,
) -> ProbeOutcome
where
    FCancel: Fn() -> bool + Send + Sync,
    FProg: Fn(ProbeBatchProgress) -> FFut + Send + Sync,
    FFut: Future<Output = ()> + Send,
{
    let pool = state.db.pool();
    if run.should_stop() {
        return ProbeOutcome::Deferred(None);
    }
    let file = match MediaRepo::get_media_file(pool, pending.id).await {
        Ok(Some(file)) => file,
        Ok(None) => return ProbeOutcome::Deferred(None),
        Err(err) => {
            run.stop_with(format!("读取文件记录失败：{err}"));
            return ProbeOutcome::Deferred(None);
        }
    };
    if pending.needs_direct_link && !run.wait_for_link_slot().await {
        return ProbeOutcome::Deferred(None);
    }
    let label = pending.display_label;
    let source = if pending.is_share {
        "分享"
    } else if file.storage_node_id.is_some() {
        "网盘"
    } else {
        "本地"
    };
    run.progress(format!("正在探测（{source}）：{label}")).await;
    let outcome = match state
        .media_pipeline
        .probe_runner
        .probe_media_file(pool, &state.storage_pool, &state.local_fs, &file)
        .await
    {
        Ok(_) => {
            run.consecutive_errors.store(0, Ordering::Relaxed);
            ProbeOutcome::Probed
        }
        Err(err) if err.is_risk_signal() => {
            run.stop_with(format!("115 限流或风控，已停止：{err}"));
            ProbeOutcome::Deferred(None)
        }
        Err(MediaError::FfprobeNotFound) => {
            run.stop_with("未找到 ffprobe，已停止".to_owned());
            ProbeOutcome::Deferred(None)
        }
        Err(err) if pending.needs_share_link && err.is_share_unavailable() => {
            let _ = MediaRepo::mark_probe_failed(pool, file.id).await;
            ProbeOutcome::Failed(label.clone(), "分享链接或访问码不可用".to_owned())
        }
        Err(
            err @ (MediaError::FfprobeFailed(_)
            | MediaError::SafetyBlocked(_)
            | MediaError::ProbeUnsupported(_)),
        ) if !err.is_transient_link_error() => {
            run.consecutive_errors.store(0, Ordering::Relaxed);
            let _ = MediaRepo::mark_probe_failed(pool, file.id).await;
            let reason = match &err {
                MediaError::FfprobeFailed(detail) => ffprobe_failure_reason(detail),
                other => other.to_string(),
            };
            ProbeOutcome::Failed(label.clone(), reason)
        }
        Err(err) => {
            let n = run.consecutive_errors.fetch_add(1, Ordering::Relaxed) + 1;
            if n >= PROBE_MAX_CONSECUTIVE_ERRORS {
                run.stop_with(format!(
                    "连续 {PROBE_MAX_CONSECUTIVE_ERRORS} 个文件出错，已停止"
                ));
            }
            let reason = match &err {
                MediaError::FfprobeFailed(detail) => ffprobe_failure_reason(detail),
                other => other.to_string(),
            };
            ProbeOutcome::Deferred(Some((label.clone(), reason)))
        }
    };
    match &outcome {
        ProbeOutcome::Probed => {
            run.probed.fetch_add(1, Ordering::Relaxed);
        }
        ProbeOutcome::Failed(..) | ProbeOutcome::Deferred(Some(_)) => {
            run.failed.fetch_add(1, Ordering::Relaxed);
        }
        ProbeOutcome::Deferred(None) => return outcome,
    }
    run.completed.fetch_add(1, Ordering::Relaxed);
    run.progress(format!("已处理（{source}）：{label}")).await;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffprobe_failures_read_plainly_without_urls() {
        assert_eq!(
            ffprobe_failure_reason(
                "ffprobe 退出码 Some(1): [https @ 0x1] HTTP error 403 Forbidden | https://cdnfhnfile.115cdn.net/x?t=1&s=2: Server returned 403 Forbidden"
            ),
            "115 直链拒绝访问（403）"
        );
        assert_eq!(
            ffprobe_failure_reason("ffprobe 探测超过 25 秒硬超时，已强制终止子进程"),
            "探测超时"
        );
        let other = ffprobe_failure_reason(
            "ffprobe 退出码 Some(1): [https @ 0x55d8a0404c0] https://a.115cdn.net/f?sig=secret: Something odd",
        );
        assert!(!other.contains("115cdn"), "{other}");
        assert!(other.contains("Something odd"), "{other}");
    }

    #[test]
    fn settings_validation_accepts_bounds_and_rejects_outliers() {
        let mut s = MediaProbeSettings {
            backfill_max_files: 5000,
            workers: 3,
            interval_secs: 2.5,
            include_shares: true,
            auto_probe_on_ingest: true,
            auto_probe_include_shares: false,
        };
        assert!(s.validate().is_ok());

        s.backfill_max_files = 5001;
        assert!(s.validate().is_err());
        s.backfill_max_files = 0;
        assert!(s.validate().is_err());

        s.backfill_max_files = 200;
        s.workers = 4;
        assert!(s.validate().is_err());
        s.workers = 2;
        s.interval_secs = 0.1;
        assert!(s.validate().is_err());
    }

    #[test]
    fn update_probe_node_config_updates_only_probe_backfill_node() {
        let mut graph = json!({
            "nodes": [
                { "id": "t", "node_type": "trigger.schedule", "config": { "mode": "daily", "at": "03:00" } },
                { "id": "p", "node_type": "media.probe_backfill", "config": { "max_files": 100, "workers": 1, "interval_secs": 1 } }
            ],
            "edges": []
        });
        let settings = MediaProbeSettings {
            backfill_max_files: 350,
            workers: 2,
            interval_secs: 3.0,
            include_shares: false,
            auto_probe_on_ingest: true,
            auto_probe_include_shares: true,
        };
        assert!(update_probe_node_config(&mut graph, &settings));
        assert_eq!(graph["nodes"][1]["config"]["max_files"], 350);
        assert_eq!(graph["nodes"][1]["config"]["workers"], 2);
        assert_eq!(graph["nodes"][1]["config"]["interval_secs"], 3.0);
        assert_eq!(graph["nodes"][1]["config"]["include_shares"], false);
        assert!(!update_probe_node_config(&mut graph, &settings));
    }

    #[test]
    fn probe_queue_and_summary_handle_shares() {
        let shared = PendingProbeFile {
            id: Uuid::nil(),
            display_label: "测试剧集 S01E02".to_owned(),
            is_share: true,
            needs_share_link: true,
            needs_direct_link: true,
        };
        let (files, skipped) = filter_probe_queue(vec![shared.clone()], true);
        assert!(files[0].needs_direct_link);
        assert_eq!(skipped, 0);
        let (files, skipped) = filter_probe_queue(vec![shared], false);
        assert!(files.is_empty());
        assert_eq!(skipped, 1);
        assert_eq!(
            format_probe_summary(2, 1, 4, 3, Some("115 限流")),
            "探测 2 个，失败 1 个，还剩 4 个；3 个分享入库文件按设置跳过；115 限流"
        );
    }
}
