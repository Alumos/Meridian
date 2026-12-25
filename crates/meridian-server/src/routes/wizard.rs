//! First-run 3-minute setup wizard endpoints (`DOC-01` §4.3 & `DOC-04`).

use axum::Json;
use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use meridian_core::{
    DeliveryMode, DerivedLibrarySpec, InheritanceMode, LibraryDeliveryMode, MediaSource,
    OfficialPreset, PresetBindingSpec, PresetDomain, RecommendedScenarioBundle,
    derive_libraries_from_classify_config, evaluate_effective_config, find_official_preset,
    generate_session_token, official_preset_catalog, scenario_matrix, validate_username,
};
use meridian_db::{BootstrapParams, UserPublic, UserRepo, bootstrap_instance};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};

use crate::auth_middleware::build_session_cookie_header;
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::routes::p115_auth_shared::{
    OpenApiQrStartRequest, P115AccountInput, P115ClientOption, QrPollRequest, QrPollResponse,
    QrStartRequest, QrStartResponse, all_p115_client_options, poll_cookie_qr_session,
    poll_openapi_qr_session, resolve_p115_account_input, start_cookie_qr_session,
    start_openapi_qr_session,
};
use crate::state::AppState;

/// Public response for `GET /api/v1/wizard/status`.
#[derive(Debug, Serialize)]
pub struct WizardStatusData {
    pub initialized: bool,
    pub scenario_matrix: Vec<RecommendedScenarioBundle>,
    pub preset_catalog: Vec<OfficialPreset>,
    pub p115_client_options: Vec<P115ClientOption>,
}

/// Selected preset override submitted inside wizard bootstrap.
#[derive(Debug, Deserialize)]
pub struct WizardPresetSelection {
    pub domain: PresetDomain,
    pub preset_id: String,
    #[serde(default = "empty_json_object")]
    pub override_patch: Value,
}

fn empty_json_object() -> Value {
    json!({})
}

/// Request body for `POST /api/v1/wizard/bootstrap`.
#[derive(Debug, Deserialize)]
pub struct WizardBootstrapRequest {
    pub admin_username: String,
    pub admin_password: String,
    pub delivery_mode: DeliveryMode,
    pub media_source: MediaSource,
    pub presets: Vec<WizardPresetSelection>,
    pub p115: P115AccountInput,
    pub tmdb_api_key: Option<String>,
    #[serde(default = "default_library_delivery")]
    pub library_delivery_mode: LibraryDeliveryMode,
    #[serde(default = "default_media_root")]
    pub media_root_path: String,
    pub pending_cid: Option<String>,
    pub target_root_cid: Option<String>,
}

const fn default_library_delivery() -> LibraryDeliveryMode {
    LibraryDeliveryMode::Strm
}

fn default_media_root() -> String {
    "/media".to_owned()
}

/// Response payload for `POST /api/v1/wizard/bootstrap`.
#[derive(Debug, Serialize)]
pub struct WizardBootstrapResponse {
    pub initialized: bool,
    pub admin_user: UserPublic,
    pub configured_presets: usize,
    pub encrypted_secrets_count: usize,
    pub storage_account_name: Option<String>,
    pub libraries_count: usize,
}

/// `GET /api/v1/wizard/status` returns setup status, scenario bundles, and preset catalog.
pub async fn status(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
) -> Result<ApiSuccess<WizardStatusData>, ApiError> {
    let user_count = UserRepo::count(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    Ok(ApiSuccess::ok(
        WizardStatusData {
            initialized: user_count > 0,
            scenario_matrix: scenario_matrix(),
            preset_catalog: official_preset_catalog(),
            p115_client_options: all_p115_client_options(),
        },
        request_id,
    ))
}

/// `POST /api/v1/wizard/115/qr/start` initiates a 115 Cookie QR session for any of 18 apps.
pub async fn start_115_qr(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    Json(payload): Json<QrStartRequest>,
) -> Result<ApiSuccess<QrStartResponse>, ApiError> {
    ensure_not_initialized(&state, &request_id).await?;
    let resp = start_cookie_qr_session(&state, &payload.client_app, &request_id).await?;
    Ok(ApiSuccess::ok(resp, request_id))
}

/// `POST /api/v1/wizard/115/qr/poll` polls a Cookie QR login session.
pub async fn poll_115_qr(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    Json(payload): Json<QrPollRequest>,
) -> Result<ApiSuccess<QrPollResponse>, ApiError> {
    ensure_not_initialized(&state, &request_id).await?;
    let resp = poll_cookie_qr_session(&state, payload.session_id, &request_id).await?;
    Ok(ApiSuccess::ok(resp, request_id))
}

/// `POST /api/v1/wizard/115/openapi/qr/start` initiates a 115 `OpenAPI` PKCE QR session.
pub async fn start_115_openapi_qr(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    Json(payload): Json<OpenApiQrStartRequest>,
) -> Result<ApiSuccess<QrStartResponse>, ApiError> {
    ensure_not_initialized(&state, &request_id).await?;
    let resp = start_openapi_qr_session(&state, &payload.client_id, &request_id).await?;
    Ok(ApiSuccess::ok(resp, request_id))
}

/// `POST /api/v1/wizard/115/openapi/qr/poll` polls a 115 `OpenAPI` PKCE QR session.
pub async fn poll_115_openapi_qr(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    Json(payload): Json<QrPollRequest>,
) -> Result<ApiSuccess<QrPollResponse>, ApiError> {
    ensure_not_initialized(&state, &request_id).await?;
    let resp = poll_openapi_qr_session(&state, payload.session_id, &request_id).await?;
    Ok(ApiSuccess::ok(resp, request_id))
}

/// `POST /api/v1/wizard/bootstrap` atomically initializes admin, encrypted vault credentials,
/// preset bindings, and split media libraries derived from the chosen classify preset.
pub async fn bootstrap(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    Json(payload): Json<WizardBootstrapRequest>,
) -> Result<Response, ApiError> {
    ensure_not_initialized(&state, &request_id).await?;

    let admin_username = validate_username(&payload.admin_username)
        .map_err(|err| ApiError::from_auth(&err, &request_id))?
        .to_owned();

    let password_hash =
        crate::routes::auth::hash_password_blocking(payload.admin_password, &request_id).await?;

    let preset_selections = normalize_wizard_presets(
        payload.delivery_mode,
        payload.media_source,
        payload.presets,
        &request_id,
    )?;

    let effective_classify = evaluate_classify_for_bootstrap(&preset_selections, &request_id)?;
    let p115_account = resolve_p115_account_input(&state, payload.p115, &request_id)?;
    let pending_cid = clean_opt_string(payload.pending_cid);
    let target_root_cid = clean_opt_string(payload.target_root_cid);
    let libraries: Vec<DerivedLibrarySpec> = derive_libraries_from_classify_config(
        &effective_classify,
        &payload.media_root_path,
        payload.library_delivery_mode,
        pending_cid.as_deref(),
        target_root_cid.as_deref(),
    );

    let (raw_token, token_hash) =
        generate_session_token().map_err(|err| ApiError::from_auth(&err, &request_id))?;
    let session_ttl_days = 30_i64;
    let expires_at = OffsetDateTime::now_utc() + Duration::days(session_ttl_days);

    let outcome = bootstrap_instance(
        state.db.pool(),
        &state.vault,
        BootstrapParams {
            admin_username,
            admin_password_hash: password_hash,
            preset_selections,
            p115_account,
            tmdb_api_key: payload.tmdb_api_key,
            libraries,
            session_token_hash: token_hash,
            session_device_name: Some("Meridian Setup Wizard".to_owned()),
            session_expires_at: Some(expires_at),
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let body = WizardBootstrapResponse {
        initialized: true,
        admin_user: outcome.admin_user,
        configured_presets: outcome.preset_bindings.len(),
        encrypted_secrets_count: outcome.secret_records.len(),
        storage_account_name: outcome.storage_account.map(|a| a.display_name),
        libraries_count: outcome.libraries.len(),
    };

    let mut response = ApiSuccess::created(body, request_id).into_response();
    if let Some(cookie_hdr) = build_session_cookie_header(
        &raw_token,
        session_ttl_days * 86_400,
        state.config.cookie_secure,
    ) {
        response
            .headers_mut()
            .insert(header::SET_COOKIE, cookie_hdr);
    }
    Ok(response)
}

async fn ensure_not_initialized(state: &AppState, request_id: &str) -> Result<(), ApiError> {
    let count = UserRepo::count(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    if count > 0 {
        return Err(ApiError::conflict(
            "WIZARD_ALREADY_INITIALIZED",
            "系统已完成初次初始化，不能重复运行引导向导",
            request_id,
        ));
    }
    Ok(())
}

fn normalize_wizard_presets(
    delivery: DeliveryMode,
    source: MediaSource,
    provided: Vec<WizardPresetSelection>,
    request_id: &str,
) -> Result<Vec<(PresetDomain, String, Value)>, ApiError> {
    let recommended = meridian_core::recommend_presets_for_scenario(delivery, source);
    let mut map = std::collections::HashMap::new();
    for item in provided {
        if find_official_preset(&item.preset_id).is_none() {
            return Err(ApiError::bad_request(
                "UNKNOWN_PRESET_ID",
                format!("指定的预设不存在: {}", item.preset_id),
                request_id,
            ));
        }
        map.insert(item.domain, (item.preset_id, item.override_patch));
    }

    let defaults = [
        (PresetDomain::Naming, recommended.naming_preset_id),
        (PresetDomain::Classify, recommended.classify_preset_id),
        (PresetDomain::Washing, recommended.washing_preset_id),
        (PresetDomain::P115Guard, recommended.p115_guard_preset_id),
    ];

    Ok(defaults
        .into_iter()
        .map(|(domain, fallback_id)| {
            if let Some((preset_id, patch)) = map.remove(&domain) {
                (domain, preset_id, patch)
            } else {
                (domain, fallback_id.to_owned(), json!({}))
            }
        })
        .collect())
}

fn evaluate_classify_for_bootstrap(
    selections: &[(PresetDomain, String, Value)],
    request_id: &str,
) -> Result<Value, ApiError> {
    let (_, preset_id, override_patch) = selections
        .iter()
        .find(|(domain, _, _)| *domain == PresetDomain::Classify)
        .ok_or_else(|| ApiError::internal(request_id))?;

    let official = find_official_preset(preset_id).ok_or_else(|| {
        ApiError::bad_request(
            "UNKNOWN_PRESET_ID",
            format!("指定的分类预设不存在: {preset_id}"),
            request_id,
        )
    })?;

    evaluate_effective_config(&PresetBindingSpec {
        domain: PresetDomain::Classify,
        preset_id: official.id.to_owned(),
        preset_version: official.version.to_owned(),
        inheritance_mode: InheritanceMode::Linked,
        override_patch: override_patch.clone(),
    })
    .map_err(|err| ApiError::from_preset(&err, request_id))
}

fn clean_opt_string(opt: Option<String>) -> Option<String> {
    opt.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}
