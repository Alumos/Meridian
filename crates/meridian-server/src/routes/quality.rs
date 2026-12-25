//! Version quality routes: washing precheck / recompute and version lock
//! (`FR-04`), and the confirm-before-delete duplicate cleanup plan (`FR-03`).

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use meridian_db::QualityRepo;
use meridian_media::{
    DedupExecItem, DedupPlan, MAX_PRECHECK_ITEMS, PrecheckCandidate, PrecheckResult,
    WashingRecomputeReport,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth_middleware::AdminUser;
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;
use crate::upgrade::ReplaceSettings;

/// Most entries one dedup execution accepts.
const MAX_DEDUP_KEYS: usize = 500;

/// Request body for `POST /api/v1/washing/precheck`.
#[derive(Debug, Deserialize)]
pub struct PrecheckRequest {
    pub items: Vec<PrecheckCandidate>,
}

/// Request body for `PUT /api/v1/media/files/{id}/lock`.
#[derive(Debug, Deserialize)]
pub struct LockRequest {
    pub locked: bool,
}

/// Response of `PUT /api/v1/media/files/{id}/lock`.
#[derive(Debug, Serialize)]
pub struct LockResponse {
    pub id: Uuid,
    pub locked: bool,
}

/// Request body for `POST /api/v1/dedup/plans/execute`.
#[derive(Debug, Deserialize)]
pub struct DedupExecuteRequest {
    pub keys: Vec<String>,
    #[serde(default)]
    pub confirm: bool,
}

/// `POST /api/v1/washing/precheck` judges release names against the library before acquiring.
pub async fn precheck(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<PrecheckRequest>,
) -> Result<ApiSuccess<Vec<PrecheckResult>>, ApiError> {
    if req.items.is_empty() || req.items.len() > MAX_PRECHECK_ITEMS {
        return Err(ApiError::bad_request(
            "INVALID_PRECHECK",
            format!("一次需提交 1–{MAX_PRECHECK_ITEMS} 个资源名"),
            &request_id,
        ));
    }
    let results = state
        .media_pipeline
        .precheck_releases(&req.items)
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(results, request_id))
}

/// `POST /api/v1/washing/recompute` re-scores stock files under the active washing preset.
pub async fn recompute(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<WashingRecomputeReport>, ApiError> {
    let report = state
        .media_pipeline
        .recompute_washing()
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(report, request_id))
}

/// `GET /api/v1/washing/replace` returns what happens to replaced versions.
pub async fn get_replace_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<ReplaceSettings>, ApiError> {
    let settings = crate::upgrade::load_settings(&state)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(settings, request_id))
}

/// `PUT /api/v1/washing/replace` changes it.
pub async fn update_replace_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    Json(settings): Json<ReplaceSettings>,
) -> Result<ApiSuccess<ReplaceSettings>, ApiError> {
    crate::upgrade::save_settings(&state, settings, admin.0.user_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(settings, request_id))
}

/// `PUT /api/v1/media/files/{id}/lock` locks or unlocks a version against washing replacement.
pub async fn set_file_lock(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(req): Json<LockRequest>,
) -> Result<ApiSuccess<LockResponse>, ApiError> {
    let found = QualityRepo::set_file_locked(state.db.pool(), id, req.locked)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    if !found {
        return Err(ApiError::not_found("媒体文件不存在", request_id));
    }
    Ok(ApiSuccess::ok(
        LockResponse {
            id,
            locked: req.locked,
        },
        request_id,
    ))
}

/// `GET /api/v1/dedup/plans` computes the duplicate cleanup plan (read-only).
pub async fn dedup_plan(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<DedupPlan>, ApiError> {
    let plan = state
        .media_pipeline
        .dedup_plan()
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(plan, request_id))
}

/// `POST /api/v1/dedup/plans/execute` removes confirmed plan entries (115 recycle bin / local recycle
/// folder); each key reports its own outcome.
pub async fn dedup_execute(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<DedupExecuteRequest>,
) -> Result<ApiSuccess<Vec<DedupExecItem>>, ApiError> {
    if !req.confirm {
        return Err(ApiError::bad_request(
            "DEDUP_CONFIRM_REQUIRED",
            "执行清理前需要二次确认",
            &request_id,
        ));
    }
    let mut seen = std::collections::HashSet::new();
    let keys: Vec<String> = req
        .keys
        .into_iter()
        .filter(|k| seen.insert(k.clone()))
        .collect();
    if keys.is_empty() || keys.len() > MAX_DEDUP_KEYS {
        return Err(ApiError::bad_request(
            "INVALID_BATCH",
            format!("一次需选择 1–{MAX_DEDUP_KEYS} 个待清理副本"),
            &request_id,
        ));
    }
    let items = state
        .media_pipeline
        .execute_dedup(&keys)
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;
    Ok(ApiSuccess::ok(items, request_id))
}
