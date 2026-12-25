//! Console-managed outbound HTTP proxy (`/api/v1/settings/network-proxy`).

use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use meridian_core::SecretScope;
use meridian_core::outbound;
use meridian_db::{DbError, PgPool, SecretRepo, SystemSettingsRepo};
use serde::{Deserialize, Serialize};

use crate::auth_middleware::AdminUser;
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;

const SETTINGS_KEY: &str = "network_proxy";
const PASSWORD_PURPOSE: &str = "network_proxy_password";
const TEST_URL: &str = "https://api.themoviedb.org/3/configuration";

/// Persisted proxy settings; the password lives in the Secret Vault.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProxySettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub username: String,
}

/// Response of `GET/PUT /api/v1/settings/network-proxy`.
#[derive(Debug, Serialize)]
pub struct ProxySettingsResponse {
    #[serde(flatten)]
    pub settings: ProxySettings,
    pub password_configured: bool,
}

/// Body of `PUT /api/v1/settings/network-proxy`.
#[derive(Debug, Deserialize)]
pub struct UpdateProxyRequest {
    pub enabled: bool,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub username: String,
    /// New password; omitted or empty keeps the stored one.
    pub password: Option<String>,
    #[serde(default)]
    pub clear_password: bool,
}

/// Result of `POST /api/v1/settings/network-proxy/test`.
#[derive(Debug, Serialize)]
pub struct ProxyTestResponse {
    pub via_proxy: bool,
    pub status: u16,
    pub elapsed_ms: u64,
}

async fn load(pool: &PgPool) -> Result<(ProxySettings, bool), DbError> {
    let settings: ProxySettings =
        SystemSettingsRepo::get_typed_or_default(pool, SETTINGS_KEY).await?;
    let has_password =
        SecretRepo::has_scoped_secret(pool, SecretScope::System, PASSWORD_PURPOSE).await?;
    Ok((settings, has_password))
}

/// Loads the stored proxy and installs it for every outbound client.
pub async fn apply_stored_proxy(state: &AppState) -> Result<bool, String> {
    let pool = state.db.pool();
    let (settings, _) = load(pool).await.map_err(|err| err.to_string())?;
    if !settings.enabled || settings.url.trim().is_empty() {
        outbound::set_proxy(None);
        return Ok(false);
    }
    let url = outbound::parse_proxy_url(&settings.url)?;
    let password = SecretRepo::get_latest_by_scope_and_purpose(
        pool,
        &state.vault,
        SecretScope::System,
        PASSWORD_PURPOSE,
    )
    .await
    .map_err(|err| err.to_string())?
    .and_then(|(_, plain)| plain.into_utf8_string().ok());
    outbound::set_proxy(Some(outbound::with_credentials(
        url,
        &settings.username,
        password.as_deref(),
    )));
    Ok(true)
}

/// `GET /api/v1/settings/network-proxy`
pub async fn get_proxy_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<ProxySettingsResponse>, ApiError> {
    let (settings, password_configured) = load(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        ProxySettingsResponse {
            settings,
            password_configured,
        },
        request_id,
    ))
}

/// `PUT /api/v1/settings/network-proxy` saves and applies the proxy immediately.
pub async fn update_proxy_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    Json(payload): Json<UpdateProxyRequest>,
) -> Result<ApiSuccess<ProxySettingsResponse>, ApiError> {
    let raw = payload.url.trim();
    let mut username = payload.username.trim().to_owned();
    let mut password = payload.password.filter(|p| !p.is_empty());
    let url = if raw.is_empty() {
        if payload.enabled {
            return Err(ApiError::bad_request(
                "PROXY_INVALID",
                "请填写代理地址",
                request_id,
            ));
        }
        String::new()
    } else {
        // Credentials pasted into the address move to their own fields.
        if let Ok(pasted) = reqwest::Url::parse(raw)
            && !pasted.username().is_empty()
        {
            username = percent_decode(pasted.username());
            if let Some(p) = pasted.password() {
                password = Some(percent_decode(p));
            }
        }
        outbound::parse_proxy_url(raw)
            .map_err(|msg| ApiError::bad_request("PROXY_INVALID", msg, &request_id))?
            .as_str()
            .trim_end_matches('/')
            .to_owned()
    };

    let pool = state.db.pool();
    if payload.clear_password || username.is_empty() {
        SecretRepo::delete_scoped_secret(pool, SecretScope::System, PASSWORD_PURPOSE)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?;
    } else if let Some(password) = password {
        SecretRepo::upsert_scoped_secret(
            pool,
            &state.vault,
            SecretScope::System,
            PASSWORD_PURPOSE,
            password.as_bytes(),
        )
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    }

    let settings = ProxySettings {
        enabled: payload.enabled,
        url,
        username,
    };
    let value = serde_json::to_value(&settings).map_err(|_| ApiError::internal(&request_id))?;
    SystemSettingsRepo::upsert_json(pool, SETTINGS_KEY, &value, Some(admin.0.user_id))
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    apply_stored_proxy(&state)
        .await
        .map_err(|msg| ApiError::bad_request("PROXY_INVALID", msg, &request_id))?;

    let (settings, password_configured) = load(pool)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        ProxySettingsResponse {
            settings,
            password_configured,
        },
        request_id,
    ))
}

/// `POST /api/v1/settings/network-proxy/test` reaches `TMDb` with the saved settings.
pub async fn test_proxy(
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<ProxyTestResponse>, ApiError> {
    let via_proxy = outbound::proxy_active();
    let client = outbound::client_builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| ApiError::internal(&request_id))?;
    let started = Instant::now();
    let response = client.get(TEST_URL).send().await.map_err(|err| {
        let hint = if via_proxy {
            "经代理访问 TMDb 失败"
        } else {
            "直连 TMDb 失败"
        };
        ApiError::conflict(
            "PROXY_TEST_FAILED",
            format!("{hint}：{}", error_chain(&err.without_url())),
            &request_id,
        )
    })?;
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    // Any HTTP answer (401 without a key included) proves the route works.
    Ok(ApiSuccess::ok(
        ProxyTestResponse {
            via_proxy,
            status: response.status().as_u16(),
            elapsed_ms,
        },
        request_id,
    ))
}

fn percent_decode(raw: &str) -> String {
    percent_encoding::percent_decode_str(raw)
        .decode_utf8_lossy()
        .into_owned()
}

/// Joins an error with its sources so the console shows the actual cause (refused, 407…).
pub(crate) fn error_chain(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        let part = cause.to_string();
        if !text.contains(&part) {
            text.push('：');
            text.push_str(&part);
        }
        source = cause.source();
    }
    text
}
