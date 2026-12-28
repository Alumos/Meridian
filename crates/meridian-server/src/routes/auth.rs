//! Argon2id login, logout, and current-session introspection endpoints.

use axum::Json;
use axum::extract::State;
use axum::http::header::{self, HeaderMap};
use axum::response::{IntoResponse, Response};
use meridian_core::{
    TokenKind, UserRole, generate_session_token, verify_dummy_password, verify_password,
};
use meridian_db::{TokenRepo, UserRepo};
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::auth_middleware::{AuthUser, build_clear_cookie_header, build_session_cookie_header};
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;

const SHORT_SESSION_DAYS: i64 = 1;
const REMEMBER_SESSION_DAYS: i64 = 30;

/// Request body for `POST /api/v1/auth/login`.
#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    #[serde(default = "default_remember_me")]
    pub remember_me: bool,
    pub device_name: Option<String>,
}

const fn default_remember_me() -> bool {
    true
}

/// Authenticated user info returned by `/auth/login` and `/auth/me`.
#[derive(Debug, Serialize)]
pub struct SessionUserInfo {
    pub id: Uuid,
    pub username: String,
    pub role: UserRole,
    pub role_label: &'static str,
    pub allowed_library_ids: Vec<Uuid>,
    pub max_content_rating: Option<String>,
    pub max_concurrent_streams: i32,
    pub personal_p115_acct_id: Option<Uuid>,
    pub playback_account_policy: String,
    pub can_request: bool,
}

/// Response payload for `POST /api/v1/auth/login`.
#[derive(Debug, Serialize)]
pub struct LoginResponse {
    pub user: SessionUserInfo,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

/// Response payload for `POST /api/v1/auth/logout`.
#[derive(Debug, Serialize)]
pub struct LogoutResponse {
    pub logged_out: bool,
}

/// `POST /api/v1/auth/login` authenticates credentials via Argon2id and sets an `HttpOnly` cookie.
pub async fn login(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    headers: HeaderMap,
    Json(payload): Json<LoginRequest>,
) -> Result<Response, ApiError> {
    let username = payload.username.trim();
    if username.is_empty() || payload.password.is_empty() {
        return Err(ApiError::bad_request(
            "MISSING_CREDENTIALS",
            "请输入用户名和密码",
            request_id,
        ));
    }

    let user = verify_user_credentials(
        &state,
        username,
        payload.password,
        "该账号已被管理员停用，请联系管理员处理",
        &request_id,
    )
    .await?;

    let (raw_token, token_hash) =
        generate_session_token().map_err(|err| ApiError::from_auth(&err, &request_id))?;
    let ttl_days = if payload.remember_me {
        REMEMBER_SESSION_DAYS
    } else {
        SHORT_SESSION_DAYS
    };
    let expires_at = OffsetDateTime::now_utc() + Duration::days(ttl_days);
    let device_name = payload.device_name.or_else(|| {
        headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(|ua| ua.chars().take(120).collect())
    });

    let scopes = vec!["*".to_owned()];
    TokenRepo::create(
        state.db.pool(),
        user.id,
        TokenKind::WebSession,
        &token_hash,
        &scopes,
        device_name.as_deref(),
        Some(expires_at),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let role = user
        .parsed_role()
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let mut response = ApiSuccess::ok(
        LoginResponse {
            user: SessionUserInfo {
                id: user.id,
                username: user.username,
                role,
                role_label: role.display_label(),
                allowed_library_ids: user.allowed_library_ids,
                max_content_rating: user.max_content_rating,
                max_concurrent_streams: user.max_concurrent_streams,
                personal_p115_acct_id: user.personal_p115_acct_id,
                playback_account_policy: user.playback_account_policy,
                can_request: user.can_request,
            },
            expires_at,
        },
        request_id,
    )
    .into_response();

    if let Some(cookie_hdr) =
        build_session_cookie_header(&raw_token, ttl_days * 86_400, state.config.cookie_secure)
    {
        response
            .headers_mut()
            .insert(header::SET_COOKIE, cookie_hdr);
    }

    Ok(response)
}

/// `POST /api/v1/auth/logout` revokes the current token from both `PostgreSQL` and L1 `Moka`.
pub async fn logout(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
) -> Result<Response, ApiError> {
    state.invalidate_session(&auth.token_hash).await;
    TokenRepo::revoke_by_hash(state.db.pool(), &auth.token_hash)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let mut response =
        ApiSuccess::ok(LogoutResponse { logged_out: true }, request_id).into_response();
    if let Some(clear_hdr) = build_clear_cookie_header(state.config.cookie_secure) {
        response.headers_mut().insert(header::SET_COOKIE, clear_hdr);
    }
    Ok(response)
}

/// `GET /api/v1/auth/me` returns the authenticated caller's profile.
pub async fn me(RequestId(request_id): RequestId, auth: AuthUser) -> ApiSuccess<SessionUserInfo> {
    ApiSuccess::ok(
        SessionUserInfo {
            id: auth.user_id,
            username: auth.username,
            role: auth.role,
            role_label: auth.role.display_label(),
            allowed_library_ids: auth.allowed_library_ids,
            max_content_rating: auth.max_content_rating,
            max_concurrent_streams: auth.max_concurrent_streams,
            personal_p115_acct_id: auth.personal_p115_acct_id,
            playback_account_policy: auth.playback_account_policy,
            can_request: auth.can_request,
        },
        request_id,
    )
}

pub(crate) async fn verify_user_credentials(
    state: &AppState,
    username: &str,
    password: String,
    disabled_message: &str,
    request_id: &str,
) -> Result<meridian_db::UserRecord, ApiError> {
    let user = UserRepo::find_by_username(state.db.pool(), username)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;

    let Some(user) = user else {
        tokio::task::spawn_blocking(move || verify_dummy_password(&password))
            .await
            .map_err(|_| ApiError::internal(request_id))?;
        return Err(ApiError::unauthorized("用户名或密码错误", request_id));
    };

    if user.disabled {
        return Err(ApiError::forbidden(disabled_message, request_id));
    }

    let stored_hash = user.password_hash.clone();
    let valid = tokio::task::spawn_blocking(move || verify_password(&password, &stored_hash))
        .await
        .map_err(|_| ApiError::internal(request_id))?
        .map_err(|err| ApiError::from_auth(&err, request_id))?;

    if !valid {
        return Err(ApiError::unauthorized("用户名或密码错误", request_id));
    }
    Ok(user)
}

pub(crate) async fn hash_password_blocking(
    raw_password: String,
    request_id: &str,
) -> Result<String, ApiError> {
    tokio::task::spawn_blocking(move || meridian_core::hash_password(&raw_password))
        .await
        .map_err(|_| ApiError::internal(request_id))?
        .map_err(|err| ApiError::from_auth(&err, request_id))
}
