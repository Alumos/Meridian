//! HTTP endpoints for media scanning/organizing, recognition rules, `TMDb` scraper settings,
//! deduplicated image serving, built-in library search/detail, and on-demand `ffprobe`.

use std::path::Path;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use meridian_db::{
    EnqueueOutboxParams, MediaItemDetail, MediaRepo, MediaSearchSummary, NewRecognitionRuleParams,
    OrganizeLogGroup, OrganizeLogRecord, OrganizeRepo, OutboxJobRecord, RecognitionRuleRecord,
    RecognitionRuleRepo, UpdateRecognitionRuleParams,
};
use meridian_media::{
    AiLogSuggestion, AiModelsResponse, AiRecognitionConfig, AiTestResult, AiTranslateMediaReport,
    ExternalAnchor, MediaProbeResult, OrganizeActionMode, OrganizeBatchReport, OrganizeItemOutcome,
    OrganizeScanRequest, ParsePreviewResult, ScanSourceMode, ScraperConfig, ShareScanCursor,
    ShareScanSource, StrmSyncReport, TmdbProbeResult, VALID_REASONING_EFFORTS,
    parse_work_reference, validate_rule_pattern,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth_middleware::{AdminUser, AuthUser};
use crate::error::ApiError;
use crate::outbox_worker::{self, LogBatchJobPayload, MediaScanJobPayload};
use crate::response::{ApiSuccess, RequestId};
use crate::routes::records::{
    CleanupRecordsRequest, CleanupRecordsResponse, DeleteRecordsRequest, DeleteRecordsResponse,
    PageQuery, default_page, default_page_size, delete_ids,
};
use crate::state::{AppState, MediaScanTaskStatus};

/// Public scraper settings view returned by `GET /api/v1/settings/scraper` (never reveals raw key).
#[derive(Debug, Serialize)]
pub struct ScraperSettingsResponse {
    pub config: ScraperConfig,
    pub tmdb_configured: bool,
    pub ffprobe_available: bool,
}

/// Request body for `PUT /api/v1/settings/scraper`.
#[derive(Debug, Deserialize)]
pub struct UpdateScraperSettingsRequest {
    pub language: String,
    pub base_url: Option<String>,
    pub image_base_url: Option<String>,
    pub tmdb_api_key: Option<String>,
}

/// Public `OpenAI`-compatible AI recognition settings view returned by `GET /api/v1/settings/ai-recognition`.
#[derive(Debug, Serialize)]
pub struct AiSettingsResponse {
    pub config: AiRecognitionConfig,
    pub api_key_configured: bool,
    pub reasoning_effort_options: Vec<&'static str>,
}

/// Request body for `PUT /api/v1/settings/ai-recognition`.
#[derive(Debug, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct UpdateAiSettingsRequest {
    pub enabled: bool,
    pub base_url: String,
    pub model: String,
    pub reasoning_effort: String,
    pub min_confidence: f32,
    pub timeout_secs: u64,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
    #[serde(default)]
    pub auto_translate_metadata: bool,
    #[serde(default = "default_true")]
    pub translate_cast_names: bool,
}

/// Request body for `POST /api/v1/media/{id}/ai-translate`.
#[derive(Debug, Default, Deserialize)]
pub struct TranslateMediaRequest {
    #[serde(default)]
    pub force: bool,
}

/// Request body for `POST /api/v1/settings/ai-recognition/models`.
#[derive(Debug, Deserialize)]
pub struct FetchAiModelsRequest {
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
}

/// Request body for `POST /api/v1/settings/ai-recognition/test`.
#[derive(Debug, Deserialize)]
pub struct TestAiRequest {
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
}

/// Response returned by `POST /api/v1/media/scan` (either synchronous Dry-Run report or async task).
#[derive(Debug, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ScanTriggerResponse {
    DryRun { report: OrganizeBatchReport },
    AsyncTask { task: MediaScanTaskStatus },
}

/// Request body for `POST /api/v1/media/parse-preview`.
#[derive(Debug, Deserialize)]
pub struct ParsePreviewRequest {
    pub file_name: String,
    pub parent_dir: Option<String>,
    pub grandparent_dir: Option<String>,
}

/// Query parameters for `GET /api/v1/media/search`.
#[derive(Debug, Deserialize)]
pub struct MediaSearchQuery {
    pub q: Option<String>,
    pub library_id: Option<Uuid>,
    pub media_kind: Option<String>,
    #[serde(default = "default_list_limit")]
    pub limit: i64,
}

/// Query parameters for `GET /api/v1/images/{sha256}`.
#[derive(Debug, Deserialize)]
pub struct ImageServeQuery {
    pub w: Option<u32>,
}

/// Query parameters for `GET /api/v1/organize/logs`.
#[derive(Debug, Deserialize)]
pub struct OrganizeLogQuery {
    pub status: Option<String>,
    /// Keyword over source/target paths and the parse snapshot (title, `TMDb` id, …).
    pub q: Option<String>,
    #[serde(default = "default_page")]
    pub page: i64,
    #[serde(default = "default_page_size")]
    pub page_size: i64,
}

/// Every organize log status; none is in flight, so all may be cleared.
const ORGANIZE_LOG_STATUSES: [&str; 8] = [
    "indexed",
    "needs_manual_fix",
    "failed_retry",
    "reverted",
    "duplicate",
    "skipped_inferior",
    "skipped_unsupported",
    "deduplicated",
];

/// Response of `GET /api/v1/organize/logs`.
#[derive(Debug, Serialize)]
pub struct OrganizeLogPage {
    pub items: Vec<OrganizeLogRecord>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
    /// Count per status over all logs, ignoring the filters.
    pub status_counts: std::collections::HashMap<String, i64>,
}

/// Response of `GET /api/v1/organize/log-groups`.
#[derive(Debug, Serialize)]
pub struct OrganizeLogGroupPage {
    pub groups: Vec<OrganizeLogGroup>,
    pub total: i64,
    pub total_logs: i64,
    pub page: i64,
    pub page_size: i64,
    /// Count per status over all logs, ignoring the filters.
    pub status_counts: std::collections::HashMap<String, i64>,
}

const fn default_list_limit() -> i64 {
    60
}

/// Request body for `POST /api/v1/organize/logs/{id}/reidentify`: the work is `tmdb_id`, or
/// `reference` (`693134`, `tt0133093`, `bgm-253`, `douban-1291546`).
#[derive(Debug, Deserialize)]
pub struct ReidentifyLogRequest {
    pub tmdb_id: Option<u64>,
    pub reference: Option<String>,
    #[serde(default = "default_movie_kind")]
    pub media_kind: String,
}

fn default_movie_kind() -> String {
    "movie".to_owned()
}

/// Most logs one batch request may touch.
const MAX_BATCH_LOGS: usize = 5_000;

/// Request body for `POST /api/v1/organize/logs/batch/reidentify`.
///
/// With `tmdb_id` every log is bound to that work; without it recognition runs again as usual.
#[derive(Debug, Deserialize)]
pub struct BatchReidentifyRequest {
    #[serde(default)]
    pub ids: Vec<Uuid>,
    #[serde(default)]
    pub select_all: bool,
    pub status: Option<String>,
    pub q: Option<String>,
    #[serde(default)]
    pub use_ai: bool,
    pub tmdb_id: Option<u64>,
    pub reference: Option<String>,
    #[serde(default = "default_movie_kind")]
    pub media_kind: String,
}

/// Request body for `POST /api/v1/organize/logs/batch/rollback`.
#[derive(Debug, Deserialize)]
pub struct BatchLogIdsRequest {
    pub ids: Vec<Uuid>,
}

/// The work a re-identify request names, if any; a given but unreadable reference is an error.
fn requested_work(
    tmdb_id: Option<u64>,
    reference: Option<&str>,
    request_id: &str,
) -> Result<Option<ExternalAnchor>, ApiError> {
    let invalid = || {
        ApiError::bad_request(
            "INVALID_WORK_REFERENCE",
            "请填写 TMDb ID，或 tt…、bgm-…、douban-… 形式的编号",
            request_id,
        )
    };
    match (tmdb_id, reference.map(str::trim).filter(|r| !r.is_empty())) {
        (Some(0), _) => Err(invalid()),
        (Some(id), _) => Ok(Some(ExternalAnchor::Tmdb(id))),
        (None, Some(r)) => parse_work_reference(r).map(Some).ok_or_else(invalid),
        (None, None) => Ok(None),
    }
}

/// Rejects empty or oversized batches and drops repeated ids, keeping their order.
fn batch_log_ids(ids: Vec<Uuid>, request_id: &str) -> Result<Vec<Uuid>, ApiError> {
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<Uuid> = ids.into_iter().filter(|id| seen.insert(*id)).collect();
    if ids.is_empty() || ids.len() > MAX_BATCH_LOGS {
        return Err(ApiError::bad_request(
            "INVALID_BATCH",
            format!("一次需选择 1–{MAX_BATCH_LOGS} 条整理记录"),
            request_id,
        ));
    }
    Ok(ids)
}

/// Request body for `POST /api/v1/rules/recognition`.
#[derive(Debug, Deserialize)]
pub struct CreateRecognitionRuleRequest {
    pub name: String,
    pub rule_stage: String,
    pub pattern: String,
    pub replacement: Option<String>,
    pub episode_offset: Option<i32>,
    pub season_scope: Option<i32>,
    #[serde(default)]
    pub uses_lookaround: bool,
    #[serde(default = "default_rule_priority")]
    pub priority: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

const fn default_rule_priority() -> i32 {
    100
}

const fn default_true() -> bool {
    true
}

/// Request body for `PUT /api/v1/rules/recognition/{id}`.
#[derive(Debug, Deserialize)]
pub struct UpdateRecognitionRuleRequest {
    pub name: Option<String>,
    pub rule_stage: Option<String>,
    pub pattern: Option<String>,
    pub replacement: Option<String>,
    pub episode_offset: Option<i32>,
    pub season_scope: Option<i32>,
    pub uses_lookaround: Option<bool>,
    pub priority: Option<i32>,
    pub enabled: Option<bool>,
}

/// Response payload for `DELETE /api/v1/rules/recognition/{id}`.
#[derive(Debug, Serialize)]
pub struct DeleteRuleResponse {
    pub deleted: bool,
}

/// `GET /api/v1/settings/scraper` returns redacted scraper config and probe readiness.
pub async fn get_scraper_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
) -> Result<ApiSuccess<ScraperSettingsResponse>, ApiError> {
    let (config, tmdb_configured) = state
        .media_pipeline
        .load_scraper_status()
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    let ffprobe_available = state.media_pipeline.probe_runner.is_available().await;
    Ok(ApiSuccess::ok(
        ScraperSettingsResponse {
            config,
            tmdb_configured,
            ffprobe_available,
        },
        request_id,
    ))
}

/// `PUT /api/v1/settings/scraper` persists scraper settings and encrypts optional `TMDb` key.
pub async fn update_scraper_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    Json(payload): Json<UpdateScraperSettingsRequest>,
) -> Result<ApiSuccess<ScraperSettingsResponse>, ApiError> {
    let cfg = ScraperConfig {
        language: payload.language,
        base_url: payload.base_url,
        image_base_url: payload.image_base_url,
    };
    let (config, tmdb_configured) = state
        .media_pipeline
        .save_scraper_settings(admin.0.user_id, cfg, payload.tmdb_api_key.as_deref())
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    let ffprobe_available = state.media_pipeline.probe_runner.is_available().await;

    Ok(ApiSuccess::ok(
        ScraperSettingsResponse {
            config,
            tmdb_configured,
            ffprobe_available,
        },
        request_id,
    ))
}

/// `POST /api/v1/settings/scraper/test` tests live `TMDb` API connectivity.
pub async fn test_scraper_connection(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<TmdbProbeResult>, ApiError> {
    let client = state
        .media_pipeline
        .build_tmdb_client()
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    let report = client
        .test_connection()
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(report, request_id))
}

/// Public media probe settings and current queue counters (`GET /api/v1/settings/media-probe`).
#[derive(Debug, Serialize)]
pub struct MediaProbeSettingsResponse {
    pub settings: crate::probe_service::MediaProbeSettings,
    pub ffprobe_available: bool,
    pub stats: meridian_db::ProbeQueueStats,
}

/// `GET /api/v1/settings/media-probe` returns probe settings, ffprobe status, and queue counters.
pub async fn get_media_probe_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<MediaProbeSettingsResponse>, ApiError> {
    let settings = crate::probe_service::load_settings(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let queue_stats = MediaRepo::probe_queue_stats(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let ffprobe_available = state.media_pipeline.probe_runner.is_available().await;
    Ok(ApiSuccess::ok(
        MediaProbeSettingsResponse {
            settings,
            ffprobe_available,
            stats: queue_stats,
        },
        request_id,
    ))
}

/// Response of `POST /api/v1/settings/media-probe/retry-failed`.
#[derive(Debug, Serialize)]
pub struct RequeueFailedProbesResponse {
    pub requeued: u64,
}

/// `POST /api/v1/settings/media-probe/retry-failed` puts files whose probe failed back in the
/// queue, so the next 「补全媒体信息」 run probes them again.
pub async fn retry_failed_probes(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<RequeueFailedProbesResponse>, ApiError> {
    let requeued = MediaRepo::requeue_failed_probes(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        RequeueFailedProbesResponse { requeued },
        request_id,
    ))
}

/// `PUT /api/v1/settings/media-probe` validates, saves probe settings, and syncs `system.media-info`.
pub async fn update_media_probe_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<crate::probe_service::MediaProbeSettings>,
) -> Result<ApiSuccess<MediaProbeSettingsResponse>, ApiError> {
    if let Err(msg) = payload.validate() {
        return Err(ApiError::bad_request(
            "INVALID_MEDIA_PROBE_SETTINGS",
            msg,
            &request_id,
        ));
    }
    let settings = crate::probe_service::save_settings(state.db.pool(), &payload)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let queue_stats = MediaRepo::probe_queue_stats(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let ffprobe_available = state.media_pipeline.probe_runner.is_available().await;
    Ok(ApiSuccess::ok(
        MediaProbeSettingsResponse {
            settings,
            ffprobe_available,
            stats: queue_stats,
        },
        request_id,
    ))
}

/// `GET /api/v1/settings/ai-recognition` returns stored `OpenAI` protocol recognition settings without exposing the key.
pub async fn get_ai_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
) -> Result<ApiSuccess<AiSettingsResponse>, ApiError> {
    let (config, api_key_configured) = state
        .media_pipeline
        .load_ai_status()
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        AiSettingsResponse {
            config,
            api_key_configured,
            reasoning_effort_options: VALID_REASONING_EFFORTS.to_vec(),
        },
        request_id,
    ))
}

/// `PUT /api/v1/settings/ai-recognition` persists AI fallback settings and optionally stores or clears its Vault API key.
pub async fn update_ai_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    Json(payload): Json<UpdateAiSettingsRequest>,
) -> Result<ApiSuccess<AiSettingsResponse>, ApiError> {
    let cfg = AiRecognitionConfig {
        enabled: payload.enabled,
        base_url: payload.base_url,
        model: payload.model,
        reasoning_effort: payload.reasoning_effort,
        min_confidence: payload.min_confidence,
        timeout_secs: payload.timeout_secs,
        auto_translate_metadata: payload.auto_translate_metadata,
        translate_cast_names: payload.translate_cast_names,
    };
    let (config, api_key_configured) = state
        .media_pipeline
        .save_ai_settings(
            admin.0.user_id,
            cfg,
            payload.api_key.as_deref(),
            payload.clear_api_key,
        )
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        AiSettingsResponse {
            config,
            api_key_configured,
            reasoning_effort_options: VALID_REASONING_EFFORTS.to_vec(),
        },
        request_id,
    ))
}

/// `POST /api/v1/settings/ai-recognition/models` fetches live `/models` from the configured or overridden `OpenAI` endpoint.
pub async fn fetch_ai_models(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<FetchAiModelsRequest>,
) -> Result<ApiSuccess<AiModelsResponse>, ApiError> {
    let report = state
        .media_pipeline
        .fetch_ai_models(payload.base_url.as_deref(), payload.api_key.as_deref())
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(report, request_id))
}

/// `POST /api/v1/settings/ai-recognition/test` verifies live chat completions and `reasoning_effort` compatibility.
pub async fn test_ai_connection(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<TestAiRequest>,
) -> Result<ApiSuccess<AiTestResult>, ApiError> {
    let report = state
        .media_pipeline
        .test_ai_connection(
            payload.base_url.as_deref(),
            payload.api_key.as_deref(),
            payload.model.as_deref(),
            payload.reasoning_effort.as_deref(),
        )
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(report, request_id))
}

/// `POST /api/v1/media/scan` runs synchronous Dry-Run preview or enqueues a durable Outbox task.
pub async fn trigger_media_scan(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<OrganizeScanRequest>,
) -> Result<(StatusCode, ApiSuccess<ScanTriggerResponse>), ApiError> {
    if req.action_mode == OrganizeActionMode::DryRun {
        let report = state
            .media_pipeline
            .run_scan_and_organize(req, None)
            .await
            .map_err(|err| ApiError::from_media(&err, &request_id))?;
        return Ok((
            StatusCode::OK,
            ApiSuccess::ok(ScanTriggerResponse::DryRun { report }, request_id),
        ));
    }

    let job = enqueue_scan_job(&state, req, 0, &request_id).await?;
    let task = outbox_job_to_media_task(&job);
    Ok((
        StatusCode::ACCEPTED,
        ApiSuccess::ok(ScanTriggerResponse::AsyncTask { task }, request_id),
    ))
}

/// Stable identity across all batches of exactly the same share selection.
pub(crate) fn share_scan_dedupe_key(account_id: Uuid, share: &ShareScanSource) -> String {
    fn normalize(id: &str) -> String {
        let id = id.trim();
        id.parse::<u64>()
            .map_or_else(|_| id.to_owned(), |id| id.to_string())
    }
    let cid = if share.cid.trim().is_empty() {
        "0".to_owned()
    } else {
        normalize(&share.cid)
    };
    let selection = if share.file_ids.is_empty() {
        "all".to_owned()
    } else {
        let mut ids: Vec<_> = share.file_ids.iter().map(|id| normalize(id)).collect();
        ids.sort_unstable();
        ids.dedup();
        let canonical = serde_json::to_vec(&ids).expect("string arrays serialize");
        meridian_plugin_host::sha256_hex(&canonical)[..16].to_owned()
    };
    format!(
        "share-scan:{account_id}:{}:{cid}:{selection}",
        share.share_code.trim()
    )
}

/// Validates scraper config and enqueues a durable `media.scan` Outbox job, optionally delayed.
pub(crate) async fn enqueue_scan_job(
    state: &AppState,
    req: OrganizeScanRequest,
    delay_secs: i32,
    request_id: &str,
) -> Result<OutboxJobRecord, ApiError> {
    // Verify scraper configuration eagerly before enqueueing a durable Outbox job.
    let _ = state
        .media_pipeline
        .build_tmdb_client()
        .await
        .map_err(|err| ApiError::from_media(&err, request_id))?;

    let label = describe_scan_task(&req, None);
    let max_attempts = if matches!(req.source_mode, ScanSourceMode::P115Share) {
        5
    } else {
        3
    };
    let dedupe_key = if matches!(req.source_mode, ScanSourceMode::P115Share)
        && req.action_mode == OrganizeActionMode::Organize
    {
        req.account_id
            .zip(req.share.as_ref())
            .map(|(account, share)| share_scan_dedupe_key(account, share))
    } else {
        None
    };
    let probe_override = req.run_probe;
    let payload_struct = MediaScanJobPayload {
        label,
        request: req,
        share_cursor: None,
        accumulated_probe_file_ids: Vec::new(),
        probe_override,
    };
    let payload_json = serde_json::to_value(&payload_struct).map_err(|err| {
        tracing::error!(request_id, error = %err, "failed to serialize outbox scan payload");
        ApiError::internal(request_id)
    })?;

    outbox_worker::enqueue(
        state,
        EnqueueOutboxParams {
            topic: "media.scan",
            dedupe_key: dedupe_key.as_deref(),
            payload: &payload_json,
            max_attempts,
            delay_secs,
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, request_id))
}

pub(crate) fn outbox_job_to_media_task(job: &OutboxJobRecord) -> MediaScanTaskStatus {
    let parsed_payload = serde_json::from_value::<MediaScanJobPayload>(job.payload.clone()).ok();
    let (source_mode, action_mode, label) = parsed_payload.map_or_else(
        || {
            (
                ScanSourceMode::Library,
                OrganizeActionMode::Organize,
                "媒体库扫描任务".to_owned(),
            )
        },
        |p| (p.request.source_mode, p.request.action_mode, p.label),
    );

    let (status, finished_at) = match job.status.as_str() {
        "succeeded" => ("completed".to_owned(), Some(job.updated_at)),
        "dead_letter" | "needs_manual_fix" => ("failed".to_owned(), Some(job.updated_at)),
        _ => ("running".to_owned(), None),
    };

    let report = job
        .result_summary
        .as_ref()
        .and_then(|v| serde_json::from_value::<OrganizeBatchReport>(v.clone()).ok());

    MediaScanTaskStatus {
        task_id: job.id,
        status,
        source_mode,
        action_mode,
        label,
        started_at: job.created_at,
        finished_at,
        report,
        error: job.last_error.clone(),
    }
}

/// `POST /api/v1/media/parse-preview` tests L0-L3 lexical parsing + active rules without cloud/DB writes.
pub async fn parse_preview(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<ParsePreviewRequest>,
) -> Result<ApiSuccess<ParsePreviewResult>, ApiError> {
    if payload.file_name.trim().is_empty() {
        return Err(ApiError::bad_request(
            "EMPTY_FILE_NAME",
            "请输入需要测试的文件名",
            &request_id,
        ));
    }
    let result = state
        .media_pipeline
        .preview_parse(
            payload.file_name.trim(),
            payload
                .parent_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            payload
                .grandparent_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        )
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(result, request_id))
}

/// `GET /api/v1/media/search` searches indexed media items via PG `pg_trgm` + pinyin column.
pub async fn search_media(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
    Query(query): Query<MediaSearchQuery>,
) -> Result<ApiSuccess<Vec<MediaSearchSummary>>, ApiError> {
    let items = MediaRepo::search_media_items(
        state.db.pool(),
        query.q.as_deref(),
        query.library_id,
        query.media_kind.as_deref().filter(|s| !s.trim().is_empty()),
        query.limit,
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(items, request_id))
}

/// `GET /api/v1/media/{id}` returns full work detail (seasons, episodes, files, and streams).
pub async fn get_media_detail(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<MediaItemDetail>, ApiError> {
    let detail = MediaRepo::get_media_item_detail(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到指定的影视条目", &request_id))?;
    Ok(ApiSuccess::ok(detail, request_id))
}

/// `POST /api/v1/media/{file_id}/probe` runs three-tier anti-risk Range `ffprobe` for a file.
pub async fn probe_media_file(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(file_id): AxumPath<Uuid>,
) -> Result<ApiSuccess<MediaProbeResult>, ApiError> {
    let file = MediaRepo::get_media_file(state.db.pool(), file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到指定的媒体文件记录", &request_id))?;
    let result = state
        .media_pipeline
        .probe_runner
        .probe_media_file(state.db.pool(), &state.storage_pool, &state.local_fs, &file)
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(result, request_id))
}

/// `GET /api/v1/images/{sha256}` serves content-addressed HDD cached artwork or prewarmed thumbnails.
pub async fn serve_cached_image(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
    AxumPath(sha256): AxumPath<String>,
    Query(query): Query<ImageServeQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let asset = MediaRepo::get_image_asset_by_sha256(state.db.pool(), &sha256)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到缓存图片", &request_id))?;
    serve_resolved_image(
        &state,
        &sha256,
        &asset.mime_type,
        query.w,
        &headers,
        "public, max-age=31536000, immutable",
        None,
        &request_id,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn serve_resolved_image(
    state: &AppState,
    sha256_hex: &str,
    mime_type: &str,
    requested_width: Option<u32>,
    headers: &HeaderMap,
    cache_control: &'static str,
    missing_message: Option<&str>,
    request_id: &str,
) -> Result<Response, ApiError> {
    let storage_paths = state
        .media_pipeline
        .load_storage_paths()
        .await
        .map_err(|err| ApiError::from_media(&err, request_id))?;
    let (file_path, mime) = state
        .media_pipeline
        .image_store
        .resolve_cached_file_async(
            Path::new(&storage_paths.cache_images_dir),
            sha256_hex,
            mime_type,
            requested_width,
        )
        .await
        .map_err(|err| match missing_message {
            Some(msg) => ApiError::not_found(msg, request_id),
            None => ApiError::from_media(&err, request_id),
        })?;
    stream_cached_image(&file_path, &mime, headers, cache_control, request_id).await
}

pub(crate) async fn stream_cached_image(
    path: &std::path::Path,
    mime: &str,
    headers: &HeaderMap,
    cache_control: &'static str,
    request_id: &str,
) -> Result<Response, ApiError> {
    let unreadable = || ApiError::not_found("缓存图片文件不可读", request_id);
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| unreadable())?;
    let metadata = file.metadata().await.map_err(|_| unreadable())?;
    if !metadata.is_file() {
        return Err(unreadable());
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(unreadable)?;
    let etag = format!("\"{name}\"");
    let builder = Response::builder()
        .header(header::ETAG, &etag)
        .header(header::CACHE_CONTROL, cache_control);
    let response = if crate::routes::frontend::matches_if_none_match(headers, &etag) {
        builder.status(StatusCode::NOT_MODIFIED).body(Body::empty())
    } else {
        builder
            .header(header::CONTENT_TYPE, mime)
            .header(header::CONTENT_LENGTH, metadata.len())
            .body(Body::from_stream(
                tokio_util::io::ReaderStream::with_capacity(file, 64 * 1024),
            ))
    };
    response.map_err(|_| ApiError::internal(request_id))
}

/// `GET /api/v1/rules/recognition` lists custom recognition rules.
pub async fn list_recognition_rules(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
) -> Result<ApiSuccess<Vec<RecognitionRuleRecord>>, ApiError> {
    let rules = RecognitionRuleRepo::list_all(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(rules, request_id))
}

/// `POST /api/v1/rules/recognition` validates regex safety and creates a custom recognition rule.
pub async fn create_recognition_rule(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<CreateRecognitionRuleRequest>,
) -> Result<(StatusCode, ApiSuccess<RecognitionRuleRecord>), ApiError> {
    if payload.name.trim().is_empty() {
        return Err(ApiError::bad_request(
            "INVALID_RULE_NAME",
            "规则名称不能为空",
            &request_id,
        ));
    }
    if !matches!(
        payload.rule_stage.as_str(),
        "exclude" | "shield" | "replace" | "episode_offset"
    ) {
        return Err(ApiError::bad_request(
            "INVALID_RULE_STAGE",
            "规则阶段必须是 exclude、shield、replace 或 episode_offset",
            &request_id,
        ));
    }
    validate_rule_pattern(&payload.pattern, payload.uses_lookaround)
        .map_err(|err| ApiError::from_media(&err, &request_id))?;

    let created = RecognitionRuleRepo::create(
        state.db.pool(),
        NewRecognitionRuleParams {
            name: payload.name.trim(),
            rule_stage: &payload.rule_stage,
            pattern: payload.pattern.trim(),
            replacement: payload.replacement.as_deref(),
            episode_offset: payload.episode_offset,
            season_scope: payload.season_scope,
            uses_lookaround: payload.uses_lookaround,
            priority: payload.priority,
            enabled: payload.enabled,
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    Ok((
        StatusCode::CREATED,
        ApiSuccess::created(created, request_id),
    ))
}

/// `PUT /api/v1/rules/recognition/{id}` updates an existing custom recognition rule.
pub async fn update_recognition_rule(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(payload): Json<UpdateRecognitionRuleRequest>,
) -> Result<ApiSuccess<RecognitionRuleRecord>, ApiError> {
    if let Some(ref stage) = payload.rule_stage
        && !matches!(
            stage.as_str(),
            "exclude" | "shield" | "replace" | "episode_offset"
        )
    {
        return Err(ApiError::bad_request(
            "INVALID_RULE_STAGE",
            "规则阶段必须是 exclude、shield、replace 或 episode_offset",
            &request_id,
        ));
    }
    if let Some(ref pat) = payload.pattern {
        validate_rule_pattern(pat, payload.uses_lookaround.unwrap_or(false))
            .map_err(|err| ApiError::from_media(&err, &request_id))?;
    }

    let updated = RecognitionRuleRepo::update(
        state.db.pool(),
        id,
        UpdateRecognitionRuleParams {
            name: payload.name.as_deref().map(str::trim),
            rule_stage: payload.rule_stage.as_deref(),
            pattern: payload.pattern.as_deref().map(str::trim),
            replacement: payload.replacement.as_deref().map(Some),
            episode_offset: payload.episode_offset.map(Some),
            season_scope: payload.season_scope.map(Some),
            uses_lookaround: payload.uses_lookaround,
            priority: payload.priority,
            enabled: payload.enabled,
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?
    .ok_or_else(|| ApiError::not_found("未找到指定的自定义识别规则", &request_id))?;

    Ok(ApiSuccess::ok(updated, request_id))
}

/// `DELETE /api/v1/rules/recognition/{id}` deletes a custom recognition rule.
pub async fn delete_recognition_rule(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<DeleteRuleResponse>, ApiError> {
    let deleted = RecognitionRuleRepo::delete(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    if !deleted {
        return Err(ApiError::not_found(
            "未找到指定的自定义识别规则",
            &request_id,
        ));
    }
    Ok(ApiSuccess::ok(
        DeleteRuleResponse { deleted: true },
        request_id,
    ))
}

/// `GET /api/v1/organize/logs` lists organize logs a page at a time, newest first.
pub async fn list_organize_logs(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
    Query(query): Query<OrganizeLogQuery>,
) -> Result<ApiSuccess<OrganizeLogPage>, ApiError> {
    let (page, page_size, offset) = PageQuery {
        page: query.page,
        page_size: query.page_size,
    }
    .resolve();
    let pool = state.db.pool();
    let (items, total) = OrganizeRepo::list_page(
        pool,
        query.status.as_deref(),
        query.q.as_deref(),
        offset,
        page_size,
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let status_counts = OrganizeRepo::status_counts(pool)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .into_iter()
        .collect();
    Ok(ApiSuccess::ok(
        OrganizeLogPage {
            items,
            total,
            page,
            page_size,
            status_counts,
        },
        request_id,
    ))
}

/// `GET /api/v1/organize/log-groups` lists organize logs a page of works at a time: a series
/// is one group however many episodes it has.
pub async fn list_organize_log_groups(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
    Query(query): Query<OrganizeLogQuery>,
) -> Result<ApiSuccess<OrganizeLogGroupPage>, ApiError> {
    let (page, page_size, offset) = PageQuery {
        page: query.page,
        page_size: query.page_size,
    }
    .resolve();
    let pool = state.db.pool();
    let (groups, total, total_logs) = OrganizeRepo::list_groups(
        pool,
        query.status.as_deref(),
        query.q.as_deref(),
        offset,
        page_size,
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let status_counts = OrganizeRepo::status_counts(pool)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .into_iter()
        .collect();
    Ok(ApiSuccess::ok(
        OrganizeLogGroupPage {
            groups,
            total,
            total_logs,
            page,
            page_size,
            status_counts,
        },
        request_id,
    ))
}

/// `GET /api/v1/organize/log-groups/{key}/logs` lists every log of one group in viewing order.
pub async fn list_organize_group_logs(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
    AxumPath(key): AxumPath<Uuid>,
    Query(query): Query<OrganizeLogQuery>,
) -> Result<ApiSuccess<Vec<OrganizeLogRecord>>, ApiError> {
    let logs = OrganizeRepo::list_for_group(
        state.db.pool(),
        key,
        query.status.as_deref(),
        query.q.as_deref(),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(logs, request_id))
}

/// `POST /api/v1/organize/logs/batch/delete` deletes log records only; files stay as they are.
pub async fn delete_organize_logs(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<DeleteRecordsRequest>,
) -> Result<ApiSuccess<DeleteRecordsResponse>, ApiError> {
    let ids = delete_ids(payload.ids, &request_id)?;
    let deleted = OrganizeRepo::delete_many(state.db.pool(), &ids)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        DeleteRecordsResponse::from_counts(ids.len(), deleted),
        request_id,
    ))
}

/// `POST /api/v1/organize/logs/cleanup` counts (`dry_run`) or deletes log records by status
/// and age; files stay as they are.
pub async fn cleanup_organize_logs(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<CleanupRecordsRequest>,
) -> Result<ApiSuccess<CleanupRecordsResponse>, ApiError> {
    let (statuses, before) = payload.resolve(&ORGANIZE_LOG_STATUSES, &request_id)?;
    let count = OrganizeRepo::cleanup(state.db.pool(), &statuses, before, payload.dry_run)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        CleanupRecordsResponse {
            count,
            dry_run: payload.dry_run,
        },
        request_id,
    ))
}

/// `POST /api/v1/organize/logs/{id}/reidentify` manually specifies a `TMDb` ID and re-runs ingest.
pub async fn reidentify_organize_log(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(payload): Json<ReidentifyLogRequest>,
) -> Result<ApiSuccess<OrganizeItemOutcome>, ApiError> {
    let reference = requested_work(payload.tmdb_id, payload.reference.as_deref(), &request_id)?
        .ok_or_else(|| {
            ApiError::bad_request(
                "INVALID_WORK_REFERENCE",
                "请填写 TMDb ID，或 tt…、bgm-…、douban-… 形式的编号",
                &request_id,
            )
        })?;
    let outcome = Box::pin(
        state
            .media_pipeline
            .reidentify_log(id, reference, &payload.media_kind),
    )
    .await
    .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(outcome, request_id))
}

/// `POST /api/v1/organize/logs/batch/reidentify` queues the re-identification of many logs as
/// one background job.
pub async fn batch_reidentify_organize_logs(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<BatchReidentifyRequest>,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    let target = requested_work(payload.tmdb_id, payload.reference.as_deref(), &request_id)?
        .map(|work| (work, payload.media_kind));
    let use_ai = payload.use_ai && target.is_none();
    let pending_only =
        payload.select_all && payload.status.as_deref().map(str::trim) == Some("needs_manual_fix");
    let ids = if payload.select_all {
        let ids = OrganizeRepo::list_reidentifiable_ids(
            state.db.pool(),
            payload.status.as_deref(),
            payload.q.as_deref(),
        )
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
        if ids.is_empty() {
            return Err(ApiError::bad_request(
                "INVALID_BATCH",
                "当前筛选条件下没有可重新识别的记录",
                &request_id,
            ));
        }
        ids
    } else {
        batch_log_ids(payload.ids, &request_id)?
    };
    if use_ai {
        state
            .media_pipeline
            .ensure_ai_ready()
            .await
            .map_err(|err| ApiError::from_media(&err, &request_id))?;
    }
    let action = if use_ai {
        "AI 批量纠偏"
    } else {
        "重新识别"
    };
    let batch = LogBatchJobPayload {
        label: format!("{action} {} 条记录", ids.len()),
        ids,
        target,
        use_ai,
        pending_only,
    };
    let job =
        outbox_worker::enqueue_log_batch(&state, outbox_worker::TOPIC_REIDENTIFY_LOGS, &batch)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(job, request_id))
}

/// `POST /api/v1/organize/logs/batch/rollback` queues the rollback of many logs as one
/// background job.
pub async fn batch_rollback_organize_logs(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<BatchLogIdsRequest>,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    let ids = batch_log_ids(payload.ids, &request_id)?;
    let batch = LogBatchJobPayload {
        label: format!("撤回 {} 条记录", ids.len()),
        ids,
        target: None,
        use_ai: false,
        pending_only: false,
    };
    let job = outbox_worker::enqueue_log_batch(&state, outbox_worker::TOPIC_ROLLBACK_LOGS, &batch)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(job, request_id))
}

/// `POST /api/v1/organize/logs/{id}/rollback` reverses an organize log entry cleanly.
pub async fn rollback_organize_log(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<OrganizeLogRecord>, ApiError> {
    let updated = state
        .media_pipeline
        .rollback_log(id)
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(updated, request_id))
}

/// `POST /api/v1/organize/logs/{id}/ai-identify` runs on-demand `OpenAI`-assisted identification plus real `TMDb` verification.
pub async fn ai_identify_organize_log(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<AiLogSuggestion>, ApiError> {
    let suggestion = state
        .media_pipeline
        .analyze_log_with_ai(id)
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(suggestion, request_id))
}

/// `POST /api/v1/media/{id}/ai-translate` translates missing Simplified Chinese metadata using `OpenAI`.
pub async fn ai_translate_media_item(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    payload: Option<Json<TranslateMediaRequest>>,
) -> Result<ApiSuccess<AiTranslateMediaReport>, ApiError> {
    let force = payload.is_some_and(|Json(p)| p.force);
    let report = state
        .media_pipeline
        .translate_media_item_with_ai(id, force)
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(report, request_id))
}

/// `POST /api/v1/media/sync-strm` backfills local `.strm` and `.nfo` files for all indexed cloud media.
pub async fn sync_strm_exports(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<StrmSyncReport>, ApiError> {
    let report = state
        .media_pipeline
        .sync_existing_strm_exports(None)
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    if let Ok(summary) = serde_json::to_value(&report) {
        state
            .event_bus
            .publish_admin("organize.item.updated", summary);
    }
    Ok(ApiSuccess::ok(report, request_id))
}

/// `POST /api/v1/media/download-subtitles` queues making every subtitle of the library a local
/// file, clearing the texts older versions kept in the database.
pub async fn download_subtitles(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    let job = outbox_worker::enqueue(
        &state,
        EnqueueOutboxParams {
            topic: outbox_worker::TOPIC_SUBTITLE_DOWNLOAD,
            dedupe_key: Some("all"),
            payload: &serde_json::json!({ "label": "已入库影片的字幕" }),
            max_attempts: 1,
            delay_secs: 0,
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(job, request_id))
}

pub(crate) fn describe_scan_task(
    req: &OrganizeScanRequest,
    cursor: Option<&ShareScanCursor>,
) -> String {
    let source = match req.source_mode {
        ScanSourceMode::Library => "媒体库目录扫描",
        ScanSourceMode::P115Dir => "115 指定目录扫描",
        ScanSourceMode::P115LifeEvents => "115 生活事件增量捕获",
        ScanSourceMode::LocalDir => "本地挂载目录扫描",
        ScanSourceMode::P115Share => "115 分享直连入库",
    };
    let mut label = source.to_owned();
    if matches!(req.source_mode, ScanSourceMode::P115Share)
        && let Some(share) = &req.share
    {
        let name = cursor
            .and_then(|c| c.share_title.as_deref())
            .or(share.dir_name.as_deref())
            .unwrap_or(&share.share_code);
        label.push_str(" · ");
        label.extend(name.chars().take(100));
        if let Some(cursor) = cursor {
            use std::fmt::Write as _;
            let _ = write!(label, " · 第 {} 批", cursor.batch_index);
        }
    }
    if req.action_mode == OrganizeActionMode::DryRun {
        label.push_str(" · 模拟预览");
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_scan_key_is_stable_for_the_same_selection() {
        let mut share = ShareScanSource {
            share_code: "test".into(),
            receive_code: None,
            cid: "02".into(),
            dir_name: None,
            file_ids: vec!["7".into(), " 03 ".into(), "7".into()],
        };
        let account = Uuid::nil();
        let key = share_scan_dedupe_key(account, &share);
        share.file_ids = vec!["3".into(), "7".into()];
        share.cid = "2".into();
        assert_eq!(share_scan_dedupe_key(account, &share), key);
        share.cid = "3".into();
        assert_ne!(share_scan_dedupe_key(account, &share), key);
    }

    #[test]
    fn share_scan_task_label_identifies_continuation() {
        let request = serde_json::from_value(serde_json::json!({
            "source_mode": "p115_share", "action_mode": "organize",
            "share": { "share_code": "code", "dir_name": "合集" },
        }))
        .unwrap();
        assert_eq!(
            describe_scan_task(&request, None),
            "115 分享直连入库 · 合集"
        );
        let cursor = serde_json::from_value(
            serde_json::json!({ "batch_index": 2, "pending_dirs": [], "share_title": "电影合集" }),
        )
        .unwrap();
        assert_eq!(
            describe_scan_task(&request, Some(&cursor)),
            "115 分享直连入库 · 电影合集 · 第 2 批"
        );
    }
}
