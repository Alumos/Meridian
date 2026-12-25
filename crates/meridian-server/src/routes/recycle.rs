//! The 115 recycle bin: list, restore and permanently delete.

use axum::Json;
use axum::extract::{Query, State};
use meridian_storage::{RecycleListPage, RecycleRestoreReport};
use serde::Deserialize;
use uuid::Uuid;

use crate::auth_middleware::AdminUser;
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::routes::files::FsMutationResponse;
use crate::state::AppState;

/// Most entries one restore or delete call may carry.
const MAX_ENTRIES: usize = 500;

#[derive(Debug, Deserialize)]
pub struct RecycleListQuery {
    pub account_id: Uuid,
    #[serde(default)]
    pub page: u64,
}

#[derive(Debug, Deserialize)]
pub struct RecycleEntriesRequest {
    pub account_id: Uuid,
    pub ids: Vec<String>,
    /// The account's 115 security key, when it has one.
    pub password: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RecycleClearRequest {
    pub account_id: Uuid,
    pub password: Option<String>,
}

fn check_count(ids: &[String], request_id: &str) -> Result<(), ApiError> {
    if ids.is_empty() || ids.len() > MAX_ENTRIES {
        return Err(ApiError::bad_request(
            "INVALID_RECYCLE_SELECTION",
            format!("请选择 1 到 {MAX_ENTRIES} 项"),
            request_id,
        ));
    }
    Ok(())
}

/// `GET /api/v1/fs/recycle` lists one page of an account's recycle bin.
pub async fn list(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Query(query): Query<RecycleListQuery>,
) -> Result<ApiSuccess<RecycleListPage>, ApiError> {
    let page = state
        .p115_fs()
        .recycle_list(query.account_id, query.page)
        .await
        .map_err(|err| ApiError::from_storage(&err, &request_id))?;
    Ok(ApiSuccess::ok(page, request_id))
}

/// `POST /api/v1/fs/recycle/restore` puts entries back where they were deleted from.
pub async fn restore(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<RecycleEntriesRequest>,
) -> Result<ApiSuccess<RecycleRestoreReport>, ApiError> {
    check_count(&payload.ids, &request_id)?;
    let report = state
        .p115_fs()
        .recycle_restore(payload.account_id, &payload.ids)
        .await
        .map_err(|err| ApiError::from_storage(&err, &request_id))?;
    Ok(ApiSuccess::ok(report, request_id))
}

/// `POST /api/v1/fs/recycle/delete` deletes entries for good.
pub async fn delete(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<RecycleEntriesRequest>,
) -> Result<ApiSuccess<FsMutationResponse>, ApiError> {
    check_count(&payload.ids, &request_id)?;
    let affected = state
        .p115_fs()
        .recycle_delete(
            payload.account_id,
            &payload.ids,
            payload.password.as_deref(),
        )
        .await
        .map_err(|err| ApiError::from_storage(&err, &request_id))?;
    Ok(ApiSuccess::ok(FsMutationResponse { affected }, request_id))
}

/// `POST /api/v1/fs/recycle/clear` empties the recycle bin for good.
pub async fn clear(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<RecycleClearRequest>,
) -> Result<ApiSuccess<serde_json::Value>, ApiError> {
    state
        .p115_fs()
        .recycle_clear(payload.account_id, payload.password.as_deref())
        .await
        .map_err(|err| ApiError::from_storage(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        serde_json::json!({ "cleared": true }),
        request_id,
    ))
}
