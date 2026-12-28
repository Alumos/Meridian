//! Session authentication middleware (`HttpOnly` Cookie + Bearer Token) with L1 `Moka` + L2 `Valkey` cache.

use axum::extract::FromRequestParts;
use axum::http::header;
use axum::http::request::Parts;
use cookie::Cookie;
use meridian_core::{UserRole, hash_token};
use meridian_db::TokenRepo;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::error::ApiError;
use crate::response::RequestId;
use crate::state::{AppState, CachedSessionUser};

/// Cookie name holding the opaque session token.
pub const SESSION_COOKIE_NAME: &str = "meridian_session";
const L2_SESSION_TTL_SECS: u64 = 60;

/// Authenticated caller extracted from `HttpOnly` cookie or `Authorization: Bearer` header.
#[derive(Debug, Clone)]
pub struct AuthUser {
    pub token_id: Uuid,
    pub token_hash: [u8; 32],
    pub user_id: Uuid,
    pub username: String,
    pub role: UserRole,
    pub allowed_library_ids: Vec<Uuid>,
    pub max_content_rating: Option<String>,
    pub max_concurrent_streams: i32,
    pub personal_p115_acct_id: Option<Uuid>,
    pub playback_account_policy: String,
    pub can_request: bool,
}

impl AuthUser {
    #[must_use]
    pub fn is_admin(&self) -> bool {
        self.role == UserRole::SuperAdmin
    }

    /// Whether their account may see `library`; an empty list allows all of them.
    #[must_use]
    pub fn sees_library(&self, library: Uuid) -> bool {
        self.allowed_library_ids.is_empty() || self.allowed_library_ids.contains(&library)
    }
}

/// Authenticated caller verified to hold [`UserRole::SuperAdmin`].
#[derive(Debug, Clone)]
pub struct AdminUser(pub AuthUser);

/// Authenticated caller who may browse the discovery page and request titles: an administrator,
/// or someone an administrator allowed to.
#[derive(Debug, Clone)]
pub struct RequestUser(pub AuthUser);

/// Resolves an active session through L1 `Moka` -> L2 `Valkey` -> `PostgreSQL`.
pub(crate) async fn resolve_active_session(
    state: &AppState,
    token_hash: [u8; 32],
    unauthorized_msg: &str,
    request_id: &str,
) -> Result<CachedSessionUser, ApiError> {
    if let Some(cached) = state.session_cache.get(&token_hash).await {
        let not_expired = cached
            .expires_at
            .is_none_or(|exp| exp > OffsetDateTime::now_utc());
        if not_expired {
            return Ok(cached);
        }
        state.invalidate_session(&token_hash).await;
    }

    let l2_key = state.cache.session_key(&token_hash);
    if let Some(cached) = state.cache.get_json::<CachedSessionUser>(&l2_key).await {
        let not_expired = cached
            .expires_at
            .is_none_or(|exp| exp > OffsetDateTime::now_utc());
        if not_expired {
            state.session_cache.insert(token_hash, cached.clone()).await;
            return Ok(cached);
        }
        state.cache.delete_key(&l2_key).await;
    }

    let record = TokenRepo::find_active_by_hash(state.db.pool(), &token_hash)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
        .ok_or_else(|| ApiError::unauthorized(unauthorized_msg, request_id))?;

    let role = record
        .parsed_role()
        .map_err(|err| ApiError::from_db(&err, request_id))?;

    let cached = CachedSessionUser {
        token_id: record.token_id,
        user_id: record.user_id,
        username: record.username,
        role,
        allowed_library_ids: record.allowed_library_ids,
        max_content_rating: record.max_content_rating,
        max_concurrent_streams: record.max_concurrent_streams,
        personal_p115_acct_id: record.personal_p115_acct_id,
        playback_account_policy: record.playback_account_policy,
        can_request: record.can_request,
        expires_at: record.expires_at,
    };
    state.session_cache.insert(token_hash, cached.clone()).await;
    state
        .cache
        .set_json(&l2_key, &cached, L2_SESSION_TTL_SECS)
        .await;

    let db_pool = state.db.pool().clone();
    let tid = record.token_id;
    tokio::spawn(async move {
        let _ = TokenRepo::touch_last_used(&db_pool, tid).await;
    });

    Ok(cached)
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let RequestId(request_id) = RequestId::from_request_parts(parts, state)
            .await
            .unwrap_or_else(|_| RequestId(format!("req_{}", Uuid::now_v7())));

        let raw_token = extract_token_from_headers(&parts.headers)
            .ok_or_else(|| ApiError::unauthorized("请先登录 Meridian 后再继续操作", &request_id))?;
        let token_hash = hash_token(&raw_token);

        let session = resolve_active_session(
            state,
            token_hash,
            "登录会话已失效或已过期，请重新登录",
            &request_id,
        )
        .await?;

        Ok(Self {
            token_id: session.token_id,
            token_hash,
            user_id: session.user_id,
            username: session.username,
            role: session.role,
            allowed_library_ids: session.allowed_library_ids,
            max_content_rating: session.max_content_rating,
            max_concurrent_streams: session.max_concurrent_streams,
            personal_p115_acct_id: session.personal_p115_acct_id,
            playback_account_policy: session.playback_account_policy,
            can_request: session.can_request,
        })
    }
}

impl FromRequestParts<AppState> for AdminUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let user = AuthUser::from_request_parts(parts, state).await?;
        if user.role != UserRole::SuperAdmin {
            let RequestId(request_id) = RequestId::from_request_parts(parts, state)
                .await
                .unwrap_or_else(|_| RequestId(format!("req_{}", Uuid::now_v7())));
            return Err(ApiError::forbidden(
                "仅超级管理员可执行此系统配置操作",
                &request_id,
            ));
        }
        Ok(Self(user))
    }
}

impl FromRequestParts<AppState> for RequestUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let user = AuthUser::from_request_parts(parts, state).await?;
        if !user.is_admin() && !user.can_request {
            let RequestId(request_id) = RequestId::from_request_parts(parts, state)
                .await
                .unwrap_or_else(|_| RequestId(format!("req_{}", Uuid::now_v7())));
            return Err(ApiError::forbidden(
                "管理员还没有为你开启求片权限",
                &request_id,
            ));
        }
        Ok(Self(user))
    }
}

/// Extracts session token either from `Authorization: Bearer <token>` or `meridian_session` cookie.
#[must_use]
pub fn extract_token_from_headers(headers: &header::HeaderMap) -> Option<String> {
    if let Some(auth_val) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = auth_val.trim();
        if let Some(token) = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            return Some(token.to_owned());
        }
    }

    for cookie_hdr in headers.get_all(header::COOKIE) {
        if let Ok(raw) = cookie_hdr.to_str() {
            for part in Cookie::split_parse(raw) {
                if let Ok(c) = part
                    && c.name() == SESSION_COOKIE_NAME
                    && !c.value().trim().is_empty()
                {
                    return Some(c.value().trim().to_owned());
                }
            }
        }
    }

    None
}

/// Builds a `Set-Cookie` header value storing the session token in an `HttpOnly` cookie.
#[must_use]
pub fn build_session_cookie_header(
    token: &str,
    max_age_secs: i64,
    secure: bool,
) -> Option<header::HeaderValue> {
    let mut cookie = Cookie::build((SESSION_COOKIE_NAME, token.to_owned()))
        .path("/")
        .http_only(true)
        .same_site(cookie::SameSite::Lax)
        .max_age(Duration::seconds(max_age_secs));
    if secure {
        cookie = cookie.secure(true);
    }
    header::HeaderValue::from_str(&cookie.to_string()).ok()
}

/// Builds a `Set-Cookie` header value clearing the `meridian_session` cookie.
#[must_use]
pub fn build_clear_cookie_header(secure: bool) -> Option<header::HeaderValue> {
    build_session_cookie_header("", 0, secure)
}
