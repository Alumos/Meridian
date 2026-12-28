//! Unified multi-user RBAC, per-library visibility, and 115 playback account management endpoints.

use std::collections::{HashMap, HashSet};

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use meridian_core::UserRole;
use meridian_db::{
    NewUserParams, StorageAndLibraryRepo, TokenRepo, UpdateUserParams, UserPublic, UserRecord,
    UserRepo,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::auth_middleware::AdminUser;
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;

/// Admin-facing user record enriched with resolved 115 account display name.
#[derive(Debug, Serialize)]
pub struct UserManagementItem {
    #[serde(flatten)]
    pub user: UserPublic,
    pub personal_p115_account_name: Option<String>,
}

/// Request body for `POST /api/v1/users`.
#[derive(Debug, Deserialize)]
pub struct CreateUserRequest {
    pub username: String,
    pub password: String,
    pub role: UserRole,
    #[serde(default)]
    pub allowed_library_ids: Vec<Uuid>,
    pub max_content_rating: Option<String>,
    #[serde(default = "default_streams")]
    pub max_concurrent_streams: i32,
    pub personal_p115_acct_id: Option<Uuid>,
    #[serde(default = "default_playback_policy")]
    pub playback_account_policy: String,
    #[serde(default)]
    pub can_request: bool,
}

const fn default_streams() -> i32 {
    3
}

fn default_playback_policy() -> String {
    "prefer".to_owned()
}

/// Request body for `PATCH /api/v1/users/{id}`.
#[derive(Debug, Deserialize)]
#[allow(clippy::option_option)]
pub struct UpdateUserRequest {
    pub role: Option<UserRole>,
    pub allowed_library_ids: Option<Vec<Uuid>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub max_content_rating: Option<Option<String>>,
    pub max_concurrent_streams: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub personal_p115_acct_id: Option<Option<Uuid>>,
    pub playback_account_policy: Option<String>,
    pub can_request: Option<bool>,
    pub disabled: Option<bool>,
    pub new_password: Option<String>,
}

#[allow(clippy::option_option)]
pub(crate) fn deserialize_double_option<'de, T, D>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

/// Response payload for `DELETE /api/v1/users/{id}`.
#[derive(Debug, Serialize)]
pub struct DeleteUserResponse {
    pub deleted: bool,
}

/// `GET /api/v1/users` lists all Meridian & Emby-compatible user accounts.
pub async fn list_users(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<Vec<UserManagementItem>>, ApiError> {
    let users = UserRepo::list_public(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let acct_names = load_account_name_map(&state, &request_id).await?;
    let items = users
        .into_iter()
        .map(|user| enrich_public_user(user, &acct_names))
        .collect();
    Ok(ApiSuccess::ok(items, request_id))
}

/// `POST /api/v1/users` creates a family/friend or secondary admin account.
pub async fn create_user(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<CreateUserRequest>,
) -> Result<(StatusCode, ApiSuccess<UserManagementItem>), ApiError> {
    let username = validate_username(&payload.username, &request_id)?;
    validate_password(&payload.password, &request_id)?;
    let policy = validate_playback_policy(&payload.playback_account_policy, &request_id)?;
    let max_streams = validate_concurrent_streams(payload.max_concurrent_streams, &request_id)?;
    let max_rating = clean_optional_rating(payload.max_content_rating);
    let lib_ids = dedupe_uuids(payload.allowed_library_ids);

    let acct_names = load_account_name_map(&state, &request_id).await?;
    validate_assigned_account(payload.personal_p115_acct_id, &acct_names, &request_id)?;

    let password_hash =
        crate::routes::auth::hash_password_blocking(payload.password, &request_id).await?;

    let created = UserRepo::create(
        state.db.pool(),
        NewUserParams {
            username: &username,
            password_hash: &password_hash,
            role: payload.role,
            allowed_library_ids: &lib_ids,
            max_content_rating: max_rating.as_deref(),
            max_concurrent_streams: max_streams,
            personal_p115_acct_id: payload.personal_p115_acct_id,
            playback_account_policy: policy,
            can_request: payload.can_request,
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let item = enrich_user_item(&created, &acct_names);
    state.event_bus.publish_admin(
        "user.updated",
        json!({ "action": "created", "user_id": item.user.id }),
    );

    Ok((StatusCode::CREATED, ApiSuccess::ok(item, request_id)))
}

/// `PATCH /api/v1/users/{id}` updates library access, 115 playback assignment, role, status, or password.
pub async fn update_user(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(user_id): AxumPath<Uuid>,
    Json(payload): Json<UpdateUserRequest>,
) -> Result<ApiSuccess<UserManagementItem>, ApiError> {
    let existing = UserRepo::find_by_id(state.db.pool(), user_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到指定的用户账号", &request_id))?;

    let demoting = payload.role.is_some_and(|r| r != UserRole::SuperAdmin);
    let disabling = payload.disabled == Some(true);
    guard_last_super_admin(
        &state,
        &existing,
        demoting || disabling,
        "至少需要保留一名启用中的超级管理员，无法停用或降级",
        &request_id,
    )
    .await?;

    let acct_names = load_account_name_map(&state, &request_id).await?;
    if let Some(acct_opt) = payload.personal_p115_acct_id {
        validate_assigned_account(acct_opt, &acct_names, &request_id)?;
    }

    let params = build_update_params(payload, &request_id).await?;
    let revoke_tokens = params.disabled == Some(true) || params.password_hash.is_some();

    let updated = UserRepo::update(state.db.pool(), user_id, params)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到指定的用户账号", &request_id))?;

    if revoke_tokens {
        TokenRepo::revoke_all_for_user(state.db.pool(), user_id)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?;
    }
    state.invalidate_all_sessions().await;

    let item = enrich_user_item(&updated, &acct_names);
    state.event_bus.publish_admin(
        "user.updated",
        json!({ "action": "updated", "user_id": item.user.id }),
    );

    Ok(ApiSuccess::ok(item, request_id))
}

/// `DELETE /api/v1/users/{id}` removes a user account (excluding self and the last active super admin).
pub async fn delete_user(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    AxumPath(user_id): AxumPath<Uuid>,
) -> Result<ApiSuccess<DeleteUserResponse>, ApiError> {
    if user_id == admin.0.user_id {
        return Err(ApiError::conflict(
            "SELF_DELETE_FORBIDDEN",
            "不能删除当前正在登录的管理员账号",
            &request_id,
        ));
    }

    let existing = UserRepo::find_by_id(state.db.pool(), user_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到指定的用户账号", &request_id))?;

    guard_last_super_admin(
        &state,
        &existing,
        true,
        "至少需要保留一名启用中的超级管理员",
        &request_id,
    )
    .await?;

    TokenRepo::revoke_all_for_user(state.db.pool(), user_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let deleted = UserRepo::delete(state.db.pool(), user_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    state.invalidate_all_sessions().await;

    state.event_bus.publish_admin(
        "user.updated",
        json!({ "action": "deleted", "user_id": user_id }),
    );

    Ok(ApiSuccess::ok(DeleteUserResponse { deleted }, request_id))
}

async fn guard_last_super_admin(
    state: &AppState,
    existing: &UserRecord,
    removing_admin: bool,
    message: &str,
    request_id: &str,
) -> Result<(), ApiError> {
    if existing.role == "super_admin" && !existing.disabled && removing_admin {
        let active_admins = UserRepo::count_active_super_admins(state.db.pool())
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))?;
        if active_admins <= 1 {
            return Err(ApiError::conflict(
                "LAST_SUPER_ADMIN_PROTECTED",
                message,
                request_id,
            ));
        }
    }
    Ok(())
}

async fn build_update_params(
    payload: UpdateUserRequest,
    request_id: &str,
) -> Result<UpdateUserParams, ApiError> {
    let policy = match payload.playback_account_policy {
        Some(ref raw) => Some(validate_playback_policy(raw, request_id)?.to_owned()),
        None => None,
    };
    let max_streams = match payload.max_concurrent_streams {
        Some(n) => Some(validate_concurrent_streams(n, request_id)?),
        None => None,
    };
    let password_hash = match payload.new_password {
        Some(raw) if !raw.trim().is_empty() => {
            validate_password(&raw, request_id)?;
            Some(crate::routes::auth::hash_password_blocking(raw, request_id).await?)
        }
        _ => None,
    };

    Ok(UpdateUserParams {
        role: payload.role,
        allowed_library_ids: payload.allowed_library_ids.map(dedupe_uuids),
        max_content_rating: payload.max_content_rating.map(clean_optional_rating),
        max_concurrent_streams: max_streams,
        personal_p115_acct_id: payload.personal_p115_acct_id,
        playback_account_policy: policy,
        can_request: payload.can_request,
        disabled: payload.disabled,
        password_hash,
    })
}

async fn load_account_name_map(
    state: &AppState,
    request_id: &str,
) -> Result<HashMap<Uuid, String>, ApiError> {
    let accounts = StorageAndLibraryRepo::list_storage_accounts(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    Ok(accounts
        .into_iter()
        .map(|acct| (acct.id, acct.display_name))
        .collect())
}

fn enrich_public_user(user: UserPublic, acct_names: &HashMap<Uuid, String>) -> UserManagementItem {
    let personal_p115_account_name = user
        .personal_p115_acct_id
        .and_then(|id| acct_names.get(&id).cloned());
    UserManagementItem {
        user,
        personal_p115_account_name,
    }
}

fn enrich_user_item(record: &UserRecord, acct_names: &HashMap<Uuid, String>) -> UserManagementItem {
    enrich_public_user(record.to_public(), acct_names)
}

fn validate_username(raw: &str, request_id: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    let char_count = trimmed.chars().count();
    if !(2..=32).contains(&char_count) || trimmed.chars().any(char::is_whitespace) {
        return Err(ApiError::bad_request(
            "INVALID_USERNAME",
            "用户名需为 2 至 32 个非空白字符",
            request_id,
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_password(raw: &str, request_id: &str) -> Result<(), ApiError> {
    if raw.chars().count() < 6 {
        return Err(ApiError::bad_request(
            "WEAK_PASSWORD",
            "密码长度至少需要 6 位字符",
            request_id,
        ));
    }
    Ok(())
}

fn validate_playback_policy<'a>(raw: &'a str, request_id: &str) -> Result<&'a str, ApiError> {
    match raw.trim() {
        "prefer" => Ok("prefer"),
        "strict" => Ok("strict"),
        _ => Err(ApiError::bad_request(
            "INVALID_PLAYBACK_POLICY",
            "115 播放策略仅支持 prefer 或 strict",
            request_id,
        )),
    }
}

fn validate_concurrent_streams(val: i32, request_id: &str) -> Result<i32, ApiError> {
    if !(1..=20).contains(&val) {
        return Err(ApiError::bad_request(
            "INVALID_CONCURRENT_STREAMS",
            "并发播放限制需在 1 至 20 路之间",
            request_id,
        ));
    }
    Ok(val)
}

fn clean_optional_rating(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn validate_assigned_account(
    acct_id: Option<Uuid>,
    acct_names: &HashMap<Uuid, String>,
    request_id: &str,
) -> Result<(), ApiError> {
    if let Some(id) = acct_id
        && !acct_names.contains_key(&id)
    {
        return Err(ApiError::bad_request(
            "STORAGE_ACCOUNT_NOT_FOUND",
            "指定的 115 播放账号不存在，请先在「网盘号池管理」中确认",
            request_id,
        ));
    }
    Ok(())
}

fn dedupe_uuids(ids: Vec<Uuid>) -> Vec<Uuid> {
    let mut seen = HashSet::new();
    ids.into_iter().filter(|id| seen.insert(*id)).collect()
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::UpdateUserRequest;

    #[test]
    fn update_user_request_distinguishes_absent_from_explicit_null() {
        let omitted: UpdateUserRequest = serde_json::from_str(r"{}").expect("valid empty");
        assert_eq!(omitted.personal_p115_acct_id, None);
        assert_eq!(omitted.max_content_rating, None);

        let cleared: UpdateUserRequest =
            serde_json::from_str(r#"{"personal_p115_acct_id":null,"max_content_rating":null}"#)
                .expect("valid null");
        assert_eq!(cleared.personal_p115_acct_id, Some(None));
        assert_eq!(cleared.max_content_rating, Some(None));

        let acct = Uuid::now_v7();
        let assigned: UpdateUserRequest = serde_json::from_str(&format!(
            r#"{{"personal_p115_acct_id":"{acct}","max_content_rating":"PG-13"}}"#
        ))
        .expect("valid assigned");
        assert_eq!(assigned.personal_p115_acct_id, Some(Some(acct)));
        assert_eq!(assigned.max_content_rating, Some(Some("PG-13".to_owned())));
    }
}
