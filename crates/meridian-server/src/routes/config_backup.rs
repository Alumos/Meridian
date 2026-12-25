//! Admin endpoints for Meridian configuration backup export, preview, and import.

use axum::Json;
use axum::extract::State;
use meridian_db::BackupCounts;

use crate::auth_middleware::AdminUser;
use crate::config_backup::{
    BackupEnvelope, ExportRequest, ImportReport, ImportRequest, PreviewRequest, PreviewResponse,
    export_backup, import_backup, preview_backup, summary,
};
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;

/// `GET /api/v1/system/config-backup/summary` returns current exportable counts.
pub async fn backup_summary(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<BackupCounts>, ApiError> {
    let counts = summary(&state)
        .await
        .map_err(|msg| ApiError::bad_request("BACKUP_SUMMARY_FAILED", msg, &request_id))?;
    Ok(ApiSuccess::ok(counts, request_id))
}

/// `POST /api/v1/system/config-backup/export` builds a portable backup JSON envelope.
pub async fn export_config(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<ExportRequest>,
) -> Result<ApiSuccess<BackupEnvelope>, ApiError> {
    let envelope = export_backup(&state, &req)
        .await
        .map_err(|msg| ApiError::bad_request("BACKUP_EXPORT_FAILED", msg, &request_id))?;
    Ok(ApiSuccess::ok(envelope, request_id))
}

/// `POST /api/v1/system/config-backup/preview` inspects a backup without modifying state.
pub async fn preview_config(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<PreviewRequest>,
) -> Result<ApiSuccess<PreviewResponse>, ApiError> {
    let result = preview_backup(&state, &req)
        .await
        .map_err(|msg| ApiError::bad_request("BACKUP_PREVIEW_FAILED", msg, &request_id))?;
    Ok(ApiSuccess::ok(result, request_id))
}

/// `POST /api/v1/system/config-backup/import` restores selected categories in merge or overwrite mode.
pub async fn import_config(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    Json(req): Json<ImportRequest>,
) -> Result<ApiSuccess<ImportReport>, ApiError> {
    let report = import_backup(&state, admin.0.user_id, &req)
        .await
        .map_err(|msg| ApiError::bad_request("BACKUP_IMPORT_FAILED", msg, &request_id))?;
    Ok(ApiSuccess::ok(report, request_id))
}
