//! Playback pool admin endpoints (`FR-02`).

use axum::Json;
use axum::extract::{Path, State};
use meridian_db::SystemSettingsRepo;
use uuid::Uuid;

use crate::auth_middleware::AdminUser;
use crate::error::ApiError;
use crate::playback_pool::{
    POOL_SETTINGS_KEY, PoolOverview, PoolSettings, SpeedtestResult, pool_overview, run_speedtest,
};
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;

/// `GET /api/v1/playback-pool` returns pool settings and live per-account status.
pub async fn get_pool(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<PoolOverview>, ApiError> {
    let overview = pool_overview(&state)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(overview, request_id))
}

/// `PUT /api/v1/playback-pool/settings` saves pool-wide switches.
pub async fn update_pool_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    Json(settings): Json<PoolSettings>,
) -> Result<ApiSuccess<PoolSettings>, ApiError> {
    let value = serde_json::to_value(settings).map_err(|_| ApiError::internal(&request_id))?;
    let _update = state.pool_settings_fill.lock().await;
    SystemSettingsRepo::upsert_json(
        state.db.pool(),
        POOL_SETTINGS_KEY,
        &value,
        Some(admin.0.user_id),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    state
        .pool_settings
        .store(Some(std::sync::Arc::new(settings)));
    Ok(ApiSuccess::ok(settings, request_id))
}

/// `POST /api/v1/accounts/{id}/speedtest` measures CDN throughput for one 115 account.
pub async fn speedtest_account(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
) -> Result<ApiSuccess<SpeedtestResult>, ApiError> {
    let result = run_speedtest(&state, id, &request_id).await?;
    Ok(ApiSuccess::ok(result, request_id))
}
