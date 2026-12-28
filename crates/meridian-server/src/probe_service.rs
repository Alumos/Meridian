//! Shared media probe settings, workflow bidirectional sync, and anti-risk batch probe engine.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::future::Future;
use std::time::Duration;

use meridian_db::{
    DbError, EnqueueOutboxParams, MediaRepo, OutboxJobRecord, PendingProbeFile, PgPool,
    SaveWorkflowParams, SystemSettingsRepo, WorkflowRepo,
};
use meridian_media::{MediaError, ProbeLink};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::outbox_worker::{self, MediaProbeBatchJobPayload};
use crate::probe_queue::{Attempt, LinkGate, ProbeQueue};
use crate::state::AppState;

pub use crate::probe_queue::ProbeBatchProgress;

/// `system_settings` key for global media probe settings.
pub const MEDIA_PROBE_SETTINGS_KEY: &str = "media_probe";
/// Built-in scheduled backfill workflow slug kept in sync with probe settings.
pub const SYSTEM_MEDIA_INFO_SLUG: &str = "system.media-info";
/// Default maximum files processed per scheduled backfill run.
pub const PROBE_DEFAULT_MAX_FILES: u64 = 100;
/// Maximum configurable files per scheduled backfill run.
pub const PROBE_MAX_FILES: u64 = 5000;
/// Default rest (seconds) between two files that read from 115.
pub const PROBE_DEFAULT_INTERVAL_SECS: f64 = 5.0;
/// Shortest rest between two files that read from 115; lower stored values are raised to it.
pub const PROBE_MIN_INTERVAL_SECS: f64 = 3.0;
/// Longest rest between two files that read from 115.
pub const PROBE_MAX_INTERVAL_SECS: f64 = 600.0;

/// Makes every probe run in the process take turns.
static LINK_GATE: LinkGate = LinkGate::new();

const fn default_max_files() -> u64 {
    PROBE_DEFAULT_MAX_FILES
}

const fn default_interval_secs() -> f64 {
    PROBE_DEFAULT_INTERVAL_SECS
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
    /// Rest in seconds between two files that read from 115 (`3.0..=600.0`).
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
            interval_secs: PROBE_DEFAULT_INTERVAL_SECS,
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
        if !self.interval_secs.is_finite()
            || !(PROBE_MIN_INTERVAL_SECS..=PROBE_MAX_INTERVAL_SECS).contains(&self.interval_secs)
        {
            return Err(format!(
                "两次探测的间隔需在 {PROBE_MIN_INTERVAL_SECS}–{PROBE_MAX_INTERVAL_SECS} 秒之间"
            ));
        }
        Ok(())
    }

    /// Returns a clamped copy safe for runtime execution.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        Self {
            backfill_max_files: self.backfill_max_files.clamp(1, PROBE_MAX_FILES),
            interval_secs: clamp_interval(self.interval_secs),
            include_shares: self.include_shares,
            auto_probe_on_ingest: self.auto_probe_on_ingest,
            auto_probe_include_shares: self.auto_probe_include_shares,
        }
    }
}

/// `secs` within the allowed bounds; older versions stored shorter ones.
#[must_use]
pub fn clamp_interval(secs: f64) -> f64 {
    if secs.is_finite() {
        secs.clamp(PROBE_MIN_INTERVAL_SECS, PROBE_MAX_INTERVAL_SECS)
    } else {
        PROBE_DEFAULT_INTERVAL_SECS
    }
}

/// Loads [`MediaProbeSettings`]; the backfill fields come from the `system.media-info` workflow,
/// which is what a scheduled run goes by.
pub async fn load_settings(pool: &PgPool) -> Result<MediaProbeSettings, DbError> {
    let mut settings = SystemSettingsRepo::get_json(pool, MEDIA_PROBE_SETTINGS_KEY)
        .await?
        .and_then(|v| serde_json::from_value::<MediaProbeSettings>(v).ok())
        .unwrap_or_default()
        .sanitized();

    if let Some(wf) = WorkflowRepo::get_by_slug(pool, SYSTEM_MEDIA_INFO_SLUG).await?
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

fn is_probe_node(node: &Value) -> bool {
    node.get("type").and_then(Value::as_str) == Some("media.probe_backfill")
}

fn find_probe_node_config(graph: &Value) -> Option<&Value> {
    graph
        .get("nodes")?
        .as_array()?
        .iter()
        .find(|n| is_probe_node(n))
        .and_then(|n| n.get("config"))
}

fn apply_node_config(settings: &mut MediaProbeSettings, cfg: &Value) {
    if let Some(v) = cfg.get("max_files").and_then(Value::as_u64) {
        settings.backfill_max_files = v;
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
        if !is_probe_node(node) {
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
        let next_interval = json!(settings.interval_secs);
        let next_shares = json!(settings.include_shares);
        if cfg_obj.get("max_files") != Some(&next_max)
            || cfg_obj.get("interval_secs") != Some(&next_interval)
            || cfg_obj.get("include_shares") != Some(&next_shares)
        {
            cfg_obj.insert("max_files".to_owned(), next_max);
            cfg_obj.remove("workers");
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
    pub interval_secs: f64,
    pub include_shares: bool,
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
        all: false,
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

/// Queues probing every file that still lacks media information, including the ones that failed
/// before; a job already waiting or running is returned instead of a second one.
pub async fn enqueue_probe_all(state: &AppState) -> Result<OutboxJobRecord, DbError> {
    let pool = state.db.pool();
    let settings = load_settings(pool).await?;
    MediaRepo::requeue_failed_probes(pool).await?;
    let payload = json!({
        "label": "补齐全部媒体信息",
        "all": true,
        "include_shares": settings.include_shares,
    });
    outbox_worker::enqueue(
        state,
        EnqueueOutboxParams {
            topic: outbox_worker::TOPIC_PROBE_BATCH,
            dedupe_key: Some("all"),
            payload: &payload,
            max_attempts: 1,
            delay_secs: 0,
        },
    )
    .await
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
            "MP4 缺少索引，文件可能不完整，建议更换来源",
        ),
        ("connection reset", "115 CDN 断开了连接"),
        ("硬超时", "探测超时"),
        ("timed out", "探测超时"),
        ("connection refused", "连接被拒绝"),
        (
            "invalid data found",
            "内容不是能识别的视频，文件可能已损坏，建议更换来源",
        ),
        ("end of file", "文件不完整或读取中断"),
        ("i/o error", "115 CDN 断开了连接"),
        ("上游拒绝", "115 CDN 拒绝读取"),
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

/// Probes `pending` one at a time; [`ProbeQueue`] paces, pauses and repeats.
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
    let queued = queue.len();
    let report = ProbeQueue {
        gate: &LINK_GATE,
        interval: Duration::from_secs_f64(clamp_interval(options.interval_secs)),
        is_cancelled,
        on_progress,
        attempt: &|file, fresh| probe_one(state, file, fresh),
    }
    .run(queue.into_iter().take(take).collect())
    .await;

    let mut failures = Vec::new();
    let mut logs = Vec::new();
    for (verdict, files) in [
        ("探测失败", &report.failed),
        ("暂时无法探测", &report.deferred),
    ] {
        for (label, error) in files {
            failures.push(format!("{label}：{error}"));
            logs.push(ProbeLogEntry {
                kind: ProbeLogKind::Warn,
                message: format!("{verdict}：{label}（{error}）"),
                meta: json!({ "error": error }),
            });
        }
    }

    let probed = u64::try_from(report.probed).unwrap_or(u64::MAX);
    let failed = u64::try_from(report.failed.len()).unwrap_or(u64::MAX);
    let stopped = report.stopped;
    let remaining = queued.saturating_sub(report.probed + report.failed.len());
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

async fn probe_one(state: &AppState, pending: PendingProbeFile, fresh: bool) -> Attempt {
    let pool = state.db.pool();
    let file = match MediaRepo::get_media_file(pool, pending.id).await {
        Ok(Some(file)) => file,
        Ok(None) => return Attempt::Skipped,
        Err(err) => return Attempt::Stop(format!("读取文件记录失败：{err}")),
    };
    // Another run or a playback got to it while it waited here.
    if file.probe_status == "probed" {
        return Attempt::Probed;
    }
    let result = state
        .media_pipeline
        .probe_runner
        .probe_media_file_with_link(
            pool,
            &state.storage_pool,
            &state.local_fs,
            &file,
            ProbeLink::Once { fresh },
        )
        .await;
    let attempt = match result {
        Ok(_) => Attempt::Probed,
        Err(err) => failed_attempt(&err, &pending),
    };
    if matches!(attempt, Attempt::Failed(_)) {
        let _ = MediaRepo::mark_probe_failed(pool, file.id).await;
    }
    attempt
}

/// Tells a file that cannot be probed from trouble on 115's side.
fn failed_attempt(err: &MediaError, pending: &PendingProbeFile) -> Attempt {
    let reason = match err {
        MediaError::FfprobeFailed(detail) => ffprobe_failure_reason(detail),
        other => other.to_string(),
    };
    match err {
        _ if err.is_risk_signal() => Attempt::Stop(format!("115 限流或风控，已停止：{err}")),
        MediaError::FfprobeNotFound => Attempt::Stop("未找到 ffprobe，已停止".to_owned()),
        _ if pending.needs_share_link && err.is_share_unavailable() => {
            Attempt::Failed("分享链接或访问码不可用".to_owned())
        }
        _ if err.is_transient_link_error() => {
            if pending.needs_direct_link {
                Attempt::LinkFailed(reason)
            } else {
                Attempt::Deferred(reason)
            }
        }
        MediaError::FfprobeFailed(_)
        | MediaError::SafetyBlocked(_)
        | MediaError::ProbeUnsupported(_) => Attempt::Failed(reason),
        _ => Attempt::Deferred(reason),
    }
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
        let damaged = ffprobe_failure_reason(
            "ffprobe 退出码 Some(1): http://127.0.0.1:4000/media: Invalid data found when processing input",
        );
        assert!(damaged.contains("可能已损坏"), "{damaged}");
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
    fn cdn_resets_are_retried_but_risk_signals_stop() {
        let pending = PendingProbeFile {
            id: Uuid::nil(),
            display_label: "测试剧集 S01E01".to_owned(),
            is_share: false,
            needs_share_link: false,
            needs_direct_link: true,
        };
        let reset = MediaError::FfprobeFailed("IO error: Connection reset by peer".to_owned());
        assert!(matches!(
            failed_attempt(&reset, &pending),
            Attempt::LinkFailed(reason) if reason == "115 CDN 断开了连接"
        ));
        let bad = MediaError::FfprobeFailed("moov atom not found".to_owned());
        assert!(matches!(failed_attempt(&bad, &pending), Attempt::Failed(_)));
        let limited = MediaError::P115(p115_core::P115Error::CaptchaRequired);
        assert!(matches!(
            failed_attempt(&limited, &pending),
            Attempt::Stop(_)
        ));
    }

    #[test]
    fn settings_validation_accepts_bounds_and_rejects_outliers() {
        let mut s = MediaProbeSettings {
            backfill_max_files: 5000,
            interval_secs: 3.0,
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
        s.interval_secs = 0.5;
        assert!(s.validate().is_err());
        assert!((s.sanitized().interval_secs - PROBE_MIN_INTERVAL_SECS).abs() < f64::EPSILON);
    }

    #[test]
    fn update_probe_node_config_updates_only_probe_backfill_node() {
        let mut graph = json!({
            "nodes": [
                { "id": "t", "type": "trigger.schedule", "config": { "mode": "daily", "at": "03:00" } },
                { "id": "p", "type": "media.probe_backfill", "config": { "max_files": 100, "workers": 1, "interval_secs": 1 } }
            ],
            "edges": []
        });
        let settings = MediaProbeSettings {
            backfill_max_files: 350,
            interval_secs: 3.0,
            include_shares: false,
            auto_probe_on_ingest: true,
            auto_probe_include_shares: true,
        };
        assert!(update_probe_node_config(&mut graph, &settings));
        assert_eq!(graph["nodes"][1]["config"]["max_files"], 350);
        assert!(graph["nodes"][1]["config"].get("workers").is_none());
        assert_eq!(graph["nodes"][1]["config"]["interval_secs"], 3.0);
        assert_eq!(graph["nodes"][1]["config"]["include_shares"], false);
        assert!(!update_probe_node_config(&mut graph, &settings));

        let mut loaded = MediaProbeSettings::default();
        apply_node_config(&mut loaded, find_probe_node_config(&graph).unwrap());
        assert_eq!(loaded.backfill_max_files, 350);
        assert!(!loaded.include_shares);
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
