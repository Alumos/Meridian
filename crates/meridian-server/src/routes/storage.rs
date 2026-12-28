//! Authenticated console endpoints for 115 storage accounts and library synchronization.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use meridian_core::{
    LibraryDeliveryMode, PresetDomain, evaluate_effective_config, find_official_preset,
};
use meridian_db::{
    AccountRemovalImpact, CloudDriveRepo, LibraryRecord, MediaRepo, NewStorageAccountParams,
    PresetRepo, StorageAccountSummary, StorageAndLibraryRepo, UpdateLibraryParams,
};
use meridian_storage::AccountProbeReport;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::auth_middleware::{AdminUser, AuthUser};
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::routes::p115_auth_shared::{
    OpenApiQrStartRequest, P115AccountInput, P115ClientOption, QrPollRequest, QrPollResponse,
    QrStartRequest, QrStartResponse, all_p115_client_options, poll_cookie_qr_session,
    poll_openapi_qr_session, resolve_p115_account_input, start_cookie_qr_session,
    start_openapi_qr_session,
};
use crate::state::AppState;

/// Request body for `POST /api/v1/accounts/115`.
#[derive(Debug, Deserialize)]
pub struct CreateP115AccountRequest {
    #[serde(default = "default_role")]
    pub account_role: String,
    pub p115: P115AccountInput,
}

fn default_role() -> String {
    "primary".to_owned()
}

/// Response body for `DELETE /api/v1/accounts/{id}`.
#[derive(Debug, Serialize)]
pub struct DeleteAccountResponse {
    pub deleted: bool,
}

const MAX_ACCOUNT_NAME_CHARS: usize = 40;

/// Request body for `PATCH /api/v1/accounts/{id}`.
#[derive(Debug, Deserialize)]
pub struct UpdateAccountRequest {
    pub display_name: Option<String>,
    pub account_role: Option<String>,
    pub enabled: Option<bool>,
    pub max_concurrency: Option<i32>,
    /// Daily playback traffic cap in bytes; `0` clears the cap.
    pub daily_traffic_limit_bytes: Option<i64>,
}

/// Request body for `POST /api/v1/libraries/sync-from-preset`.
#[derive(Debug, Deserialize)]
pub struct SyncLibrariesRequest {
    #[serde(default = "default_root_path")]
    pub root_path: String,
    #[serde(default = "default_delivery")]
    pub delivery_mode: LibraryDeliveryMode,
    pub pending_cid: Option<String>,
    pub target_root_cid: Option<String>,
}

/// Extended library payload including indexed item count (`GET /api/v1/libraries`).
#[derive(Debug, Serialize)]
pub struct LibraryWithStats {
    #[serde(flatten)]
    pub library: LibraryRecord,
    pub item_count: i64,
}

/// Request body for `PATCH /api/v1/libraries/{id}`.
#[derive(Debug, Deserialize)]
#[allow(clippy::option_option)]
pub struct UpdateLibraryRequest {
    pub root_path: Option<String>,
    pub delivery_mode: Option<LibraryDeliveryMode>,
    pub cloud_action: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::routes::users::deserialize_double_option"
    )]
    pub pending_cid: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "crate::routes::users::deserialize_double_option"
    )]
    pub target_root_cid: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "crate::routes::users::deserialize_double_option"
    )]
    pub storage_account_id: Option<Option<Uuid>>,
    pub local_artifacts: Option<Value>,
}

fn default_root_path() -> String {
    "/media".to_owned()
}

const fn default_delivery() -> LibraryDeliveryMode {
    LibraryDeliveryMode::Strm
}

/// `GET /api/v1/accounts/115/client-apps` lists all 18 non-evicting 115 client endpoints.
pub async fn list_client_apps(
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> ApiSuccess<Vec<P115ClientOption>> {
    ApiSuccess::ok(all_p115_client_options(), request_id)
}

/// `GET /api/v1/accounts` lists configured storage accounts (redacted).
pub async fn list_accounts(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<Vec<StorageAccountSummary>>, ApiError> {
    let accounts = StorageAndLibraryRepo::list_storage_accounts(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(accounts, request_id))
}

/// `POST /api/v1/accounts/115/qr/start` initiates a 115 Cookie QR session from the console.
pub async fn start_qr(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<QrStartRequest>,
) -> Result<ApiSuccess<QrStartResponse>, ApiError> {
    let resp = start_cookie_qr_session(&state, &payload.client_app, &request_id).await?;
    Ok(ApiSuccess::ok(resp, request_id))
}

/// `POST /api/v1/accounts/115/qr/poll` polls a 115 Cookie QR session from the console.
pub async fn poll_qr(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<QrPollRequest>,
) -> Result<ApiSuccess<QrPollResponse>, ApiError> {
    let resp = poll_cookie_qr_session(&state, payload.session_id, &request_id).await?;
    Ok(ApiSuccess::ok(resp, request_id))
}

/// `POST /api/v1/accounts/115/openapi/qr/start` initiates an `OpenAPI` PKCE QR session.
pub async fn start_openapi_qr(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<OpenApiQrStartRequest>,
) -> Result<ApiSuccess<QrStartResponse>, ApiError> {
    let resp = start_openapi_qr_session(&state, &payload.client_id, &request_id).await?;
    Ok(ApiSuccess::ok(resp, request_id))
}

/// `POST /api/v1/accounts/115/openapi/qr/poll` polls an `OpenAPI` PKCE QR session.
pub async fn poll_openapi_qr(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<QrPollRequest>,
) -> Result<ApiSuccess<QrPollResponse>, ApiError> {
    let resp = poll_openapi_qr_session(&state, payload.session_id, &request_id).await?;
    Ok(ApiSuccess::ok(resp, request_id))
}

/// `POST /api/v1/accounts/115` persists a newly bound 115 Cookie or `OpenAPI` account into the vault.
pub async fn create_p115_account(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<CreateP115AccountRequest>,
) -> Result<(StatusCode, ApiSuccess<StorageAccountSummary>), ApiError> {
    let role = match payload.account_role.as_str() {
        "primary" | "playback_pool" | "user_alt" => payload.account_role.as_str(),
        _ => {
            return Err(ApiError::bad_request(
                "INVALID_ACCOUNT_ROLE",
                "账号角色必须是 primary、playback_pool 或 user_alt",
                &request_id,
            ));
        }
    };

    let Some(resolved) = resolve_p115_account_input(&state, payload.p115, &request_id)? else {
        return Err(ApiError::bad_request(
            "MISSING_115_CREDENTIAL",
            "请选择一种有效的 115 登录方式后再保存",
            &request_id,
        ));
    };

    // Scanning in again with the same client logs the old session out on 115's side, so the
    // existing account gets the new credentials and keeps its id, libraries and settings.
    if let (Some(uid), Some(ssoent)) = (
        resolved.p115_uid.as_deref(),
        resolved.p115_ssoent.as_deref(),
    ) && let Some(existing) =
        StorageAndLibraryRepo::find_p115_account(state.db.pool(), uid, ssoent)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?
    {
        let updated = StorageAndLibraryRepo::replace_storage_account_secret(
            state.db.pool(),
            &state.vault,
            existing.id,
            &resolved.secret_purpose,
            &resolved.secret_plaintext,
        )
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
        state.storage_pool.invalidate(existing.id).await;
        crate::account_relink::queue_if_lost(&state).await;
        return Ok((StatusCode::OK, ApiSuccess::ok(updated, request_id)));
    }

    let created = StorageAndLibraryRepo::create_storage_account_with_secret(
        state.db.pool(),
        &state.vault,
        &resolved.secret_purpose,
        &resolved.secret_plaintext,
        NewStorageAccountParams {
            id: None,
            driver_type: "p115",
            display_name: &resolved.display_name,
            account_role: role,
            p115_uid: resolved.p115_uid.as_deref(),
            p115_ssoent: resolved.p115_ssoent.as_deref(),
            secret_id: None,
            max_concurrency: 4,
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    crate::account_relink::queue_if_lost(&state).await;

    Ok((
        StatusCode::CREATED,
        ApiSuccess::created(created, request_id),
    ))
}

/// A drive provided by a plugin follows its plugin: name and switch are set there, and
/// uninstalling is what clears its library entries too.
async fn refuse_plugin_drive(state: &AppState, id: Uuid, request_id: &str) -> Result<(), ApiError> {
    let drive = CloudDriveRepo::workspace(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    if drive.is_some() {
        return Err(ApiError::conflict(
            "PLUGIN_DRIVE",
            "这个网盘由插件提供，请在「插件中心」里设置、停用或卸载",
            request_id,
        ));
    }
    Ok(())
}

/// `GET /api/v1/accounts/{id}/removal-impact` tells what deleting the account would take along.
pub async fn account_removal_impact(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
) -> Result<ApiSuccess<AccountRemovalImpact>, ApiError> {
    let impact = StorageAndLibraryRepo::removal_impact(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(impact, request_id))
}

/// `DELETE /api/v1/accounts/{id}` removes a bound storage account and its vault secret.
pub async fn delete_account(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
) -> Result<ApiSuccess<DeleteAccountResponse>, ApiError> {
    refuse_plugin_drive(&state, id, &request_id).await?;
    let deleted = StorageAndLibraryRepo::delete_storage_account(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    if !deleted {
        return Err(ApiError::not_found("未找到指定的存储账号", &request_id));
    }
    state.storage_pool.invalidate(id).await;
    Ok(ApiSuccess::ok(
        DeleteAccountResponse { deleted: true },
        request_id,
    ))
}

/// `PATCH /api/v1/accounts/{id}` updates mutable configuration on a bound storage account.
pub async fn update_account(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
    Json(payload): Json<UpdateAccountRequest>,
) -> Result<ApiSuccess<StorageAccountSummary>, ApiError> {
    if let Some(ref role) = payload.account_role
        && !matches!(role.as_str(), "primary" | "playback_pool" | "user_alt")
    {
        return Err(ApiError::bad_request(
            "INVALID_ACCOUNT_ROLE",
            "账号角色必须是 primary、playback_pool 或 user_alt",
            &request_id,
        ));
    }
    if let Some(conc) = payload.max_concurrency
        && !(1..=16).contains(&conc)
    {
        return Err(ApiError::bad_request(
            "INVALID_CONCURRENCY",
            "单账号并发上限必须在 1 到 16 之间",
            &request_id,
        ));
    }

    let display_name = match payload.display_name.as_deref().map(str::trim) {
        Some(name) if name.is_empty() || name.chars().count() > MAX_ACCOUNT_NAME_CHARS => {
            return Err(ApiError::bad_request(
                "INVALID_ACCOUNT_NAME",
                format!("账号名称需要 1 到 {MAX_ACCOUNT_NAME_CHARS} 个字"),
                &request_id,
            ));
        }
        name => name,
    };
    let only_renames = payload.account_role.is_none()
        && payload.enabled.is_none()
        && payload.max_concurrency.is_none()
        && payload.daily_traffic_limit_bytes.is_none();
    if let Some(name) = display_name.filter(|_| only_renames)
        && let Some(renamed) = crate::cloud_drive::rename(&state, id, name)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?
    {
        return Ok(ApiSuccess::ok(renamed, request_id));
    }

    refuse_plugin_drive(&state, id, &request_id).await?;
    let updated = StorageAndLibraryRepo::update_storage_account(
        state.db.pool(),
        id,
        display_name,
        payload.account_role.as_deref(),
        payload.enabled,
        payload.max_concurrency,
        payload.daily_traffic_limit_bytes,
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?
    .ok_or_else(|| ApiError::not_found("未找到指定的存储账号", &request_id))?;

    state.storage_pool.invalidate(id).await;
    Ok(ApiSuccess::ok(updated, request_id))
}

/// `POST /api/v1/accounts/{id}/probe` runs a live read-only 115 connectivity and quota probe.
pub async fn probe_account(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
) -> Result<ApiSuccess<AccountProbeReport>, ApiError> {
    let report = state
        .storage_pool
        .probe_account(id)
        .await
        .map_err(|err| ApiError::from_storage(&err, &request_id))?;
    Ok(ApiSuccess::ok(report, request_id))
}

/// `POST /api/v1/accounts/{id}/guard/reset` resets an open risk-control breaker to `half_open`.
pub async fn reset_account_guard(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
) -> Result<ApiSuccess<StorageAccountSummary>, ApiError> {
    let updated = state
        .storage_pool
        .reset_guard(id)
        .await
        .map_err(|err| ApiError::from_storage(&err, &request_id))?;
    Ok(ApiSuccess::ok(updated, request_id))
}

/// `GET /api/v1/libraries` returns configured media libraries along with indexed work counts.
pub async fn list_libraries(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
) -> Result<ApiSuccess<Vec<LibraryWithStats>>, ApiError> {
    let libraries = StorageAndLibraryRepo::list_libraries(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let lib_counts = MediaRepo::count_stats_by_library(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let counts: std::collections::HashMap<Uuid, i64> = lib_counts
        .into_iter()
        .map(|s| (s.library_id, s.item_count))
        .collect();
    let enriched = libraries
        .into_iter()
        .map(|library| {
            let item_count = counts.get(&library.id).copied().unwrap_or(0);
            LibraryWithStats {
                library,
                item_count,
            }
        })
        .collect();
    Ok(ApiSuccess::ok(enriched, request_id))
}

/// Serves the generated cover without resizing or flattening animated images.
pub async fn serve_library_cover(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    crate::routes::playback::verify_library_access(&auth.allowed_library_ids, id, &request_id)?;
    let (sha256, mime) = meridian_db::PluginMarketRepo::library_cover(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("该媒体库尚未设置封面", &request_id))?;
    crate::routes::media::serve_resolved_image(
        &state,
        &sha256,
        &mime,
        None,
        &headers,
        "private, max-age=300",
        Some("媒体库封面文件不存在"),
        &request_id,
    )
    .await
}

/// `PATCH /api/v1/libraries/{id}` updates directory bindings and delivery behavior of a library.
pub async fn update_library(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
    Json(payload): Json<UpdateLibraryRequest>,
) -> Result<ApiSuccess<LibraryRecord>, ApiError> {
    if let Some(ref root_path) = payload.root_path {
        let trimmed = root_path.trim();
        if trimmed.is_empty()
            || std::path::Path::new(trimmed)
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(ApiError::bad_request(
                "INVALID_LIBRARY_PATH",
                "媒体库本地路径不能为空且不能包含 .. 上级跳转",
                &request_id,
            ));
        }
    }
    if let Some(ref action) = payload.cloud_action
        && !matches!(
            action.as_str(),
            "move_and_rename" | "in_place_keep" | "hardlink" | "copy" | "zero_byte_share_virtual"
        )
    {
        return Err(ApiError::bad_request(
            "INVALID_CLOUD_ACTION",
            "整理动作不受支持",
            &request_id,
        ));
    }

    let pending_cid = resolve_cid_patch(payload.pending_cid, &request_id)?;
    let target_root_cid = resolve_cid_patch(payload.target_root_cid, &request_id)?;

    let updated = StorageAndLibraryRepo::update_library(
        state.db.pool(),
        id,
        UpdateLibraryParams {
            root_path: payload.root_path,
            delivery_mode: payload.delivery_mode,
            cloud_action: payload.cloud_action,
            pending_cid,
            target_root_cid,
            storage_account_id: payload.storage_account_id,
            local_artifacts: payload.local_artifacts,
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?
    .ok_or_else(|| ApiError::not_found("未找到指定的媒体库", &request_id))?;

    Ok(ApiSuccess::ok(updated, request_id))
}

#[allow(clippy::option_option)]
fn resolve_cid_patch(
    patch: Option<Option<String>>,
    request_id: &str,
) -> Result<Option<Option<String>>, ApiError> {
    let Some(inner) = patch else {
        return Ok(None);
    };
    let Some(raw) = inner else {
        return Ok(Some(None));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Some(None));
    }
    if trimmed == "0" {
        return Err(ApiError::conflict(
            "ROOT_ZERO_FORBIDDEN",
            "安全护栏：媒体库的待整理目录或整理目标目录禁止设为 115 根目录（cid=0），请选择具体子文件夹",
            request_id,
        ));
    }
    if trimmed.parse::<u64>().is_err() {
        return Err(ApiError::bad_request(
            "INVALID_115_CID",
            format!("115 目录 ID 必须为数字：{trimmed}"),
            request_id,
        ));
    }
    Ok(Some(Some(trimmed.to_owned())))
}

/// `POST /api/v1/libraries/sync-from-preset` synchronizes libraries against the active `classify`
/// preset rules (removing empty legacy defaults and creating missing fine-grained split libraries).
pub async fn sync_libraries_from_preset(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<SyncLibrariesRequest>,
) -> Result<ApiSuccess<Vec<LibraryRecord>>, ApiError> {
    let binding = PresetRepo::get_binding(state.db.pool(), PresetDomain::Classify)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let effective_classify = if let Some(row) = binding {
        let spec = row
            .to_spec()
            .map_err(|err| ApiError::from_db(&err, &request_id))?;
        evaluate_effective_config(&spec).map_err(|err| ApiError::from_preset(&err, &request_id))?
    } else {
        find_official_preset("classify.simple_two_way")
            .ok_or_else(|| ApiError::internal(&request_id))?
            .config
    };

    let clean_pending = payload
        .pending_cid
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let clean_target = payload
        .target_root_cid
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let synced = StorageAndLibraryRepo::sync_libraries_from_classify_config(
        state.db.pool(),
        &effective_classify,
        &payload.root_path,
        payload.delivery_mode,
        clean_pending.as_deref(),
        clean_target.as_deref(),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    Ok(ApiSuccess::ok(synced, request_id))
}
