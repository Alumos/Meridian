//! Typed `PostgreSQL` repository for `users`.

use meridian_core::UserRole;
use serde::Serialize;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

macro_rules! user_cols {
    () => {
        "id, username, password_hash, role, allowed_library_ids, \
         max_content_rating, max_concurrent_streams, personal_p115_acct_id, \
         playback_account_policy, can_request, disabled, created_at, updated_at"
    };
}

/// Full database projection of a `users` row (never serialize `password_hash` to clients).
#[derive(Debug, Clone, FromRow)]
pub struct UserRecord {
    pub id: Uuid,
    pub username: String,
    pub password_hash: String,
    pub role: String,
    pub allowed_library_ids: Vec<Uuid>,
    pub max_content_rating: Option<String>,
    pub max_concurrent_streams: i32,
    pub personal_p115_acct_id: Option<Uuid>,
    pub playback_account_policy: String,
    /// May browse the discovery page and request titles; administrators always may.
    pub can_request: bool,
    pub disabled: bool,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

impl UserRecord {
    /// Parses `role` into a strongly typed [`UserRole`].
    pub fn parsed_role(&self) -> Result<UserRole, DbError> {
        self.role
            .parse::<UserRole>()
            .map_err(|err| DbError::Core(err.to_string()))
    }

    /// Converts the internal DB record into a safe API-facing summary without `password_hash`.
    #[must_use]
    pub fn to_public(&self) -> UserPublic {
        let role_enum = self.role.parse::<UserRole>().unwrap_or(UserRole::Member);
        UserPublic {
            id: self.id,
            username: self.username.clone(),
            role: role_enum,
            role_label: role_enum.display_label(),
            allowed_library_ids: self.allowed_library_ids.clone(),
            max_content_rating: self.max_content_rating.clone(),
            max_concurrent_streams: self.max_concurrent_streams,
            personal_p115_acct_id: self.personal_p115_acct_id,
            playback_account_policy: self.playback_account_policy.clone(),
            can_request: self.can_request,
            disabled: self.disabled,
            created_at: self.created_at,
        }
    }
}

/// Safe user projection returned over HTTP APIs.
#[derive(Debug, Clone, Serialize)]
pub struct UserPublic {
    pub id: Uuid,
    pub username: String,
    pub role: UserRole,
    pub role_label: &'static str,
    pub allowed_library_ids: Vec<Uuid>,
    pub max_content_rating: Option<String>,
    pub max_concurrent_streams: i32,
    pub personal_p115_acct_id: Option<Uuid>,
    pub playback_account_policy: String,
    /// May browse the discovery page and request titles; administrators always may.
    pub can_request: bool,
    pub disabled: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Parameters for creating a user.
#[derive(Debug, Clone)]
pub struct NewUserParams<'a> {
    pub username: &'a str,
    pub password_hash: &'a str,
    pub role: UserRole,
    pub allowed_library_ids: &'a [Uuid],
    pub max_content_rating: Option<&'a str>,
    pub max_concurrent_streams: i32,
    pub personal_p115_acct_id: Option<Uuid>,
    pub playback_account_policy: &'a str,
    pub can_request: bool,
}

/// Partial update parameters for editing a user's permissions, quota, or password.
#[derive(Debug, Clone, Default)]
pub struct UpdateUserParams {
    pub role: Option<UserRole>,
    pub allowed_library_ids: Option<Vec<Uuid>>,
    pub max_content_rating: Option<Option<String>>,
    pub max_concurrent_streams: Option<i32>,
    pub personal_p115_acct_id: Option<Option<Uuid>>,
    pub playback_account_policy: Option<String>,
    pub can_request: Option<bool>,
    pub disabled: Option<bool>,
    pub password_hash: Option<String>,
}

/// `PostgreSQL` user repository.
pub struct UserRepo;

impl UserRepo {
    /// Returns total count of users (0 indicates an uninitialized instance).
    pub async fn count(pool: &PgPool) -> Result<i64, DbError> {
        let count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users")
            .fetch_one(pool)
            .await?;
        Ok(count)
    }

    /// Counts enabled `super_admin` users so the last active admin cannot be removed or disabled.
    pub async fn count_active_super_admins(pool: &PgPool) -> Result<i64, DbError> {
        let count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*)::bigint FROM users WHERE role = 'super_admin' AND disabled = FALSE",
        )
        .fetch_one(pool)
        .await?;
        Ok(count)
    }

    /// Looks up a user by exact username.
    pub async fn find_by_username(
        pool: &PgPool,
        username: &str,
    ) -> Result<Option<UserRecord>, DbError> {
        let row = sqlx::query_as::<_, UserRecord>(concat!(
            "SELECT ",
            user_cols!(),
            " FROM users WHERE username = $1"
        ))
        .bind(username)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Looks up a user by primary key `id`.
    pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<UserRecord>, DbError> {
        let row = sqlx::query_as::<_, UserRecord>(concat!(
            "SELECT ",
            user_cols!(),
            " FROM users WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Lists all users ordered by creation time.
    pub async fn list_public(pool: &PgPool) -> Result<Vec<UserPublic>, DbError> {
        let rows = sqlx::query_as::<_, UserRecord>(concat!(
            "SELECT ",
            user_cols!(),
            " FROM users ORDER BY created_at ASC"
        ))
        .fetch_all(pool)
        .await?;
        Ok(rows.iter().map(UserRecord::to_public).collect())
    }

    /// Inserts a new user directly against `pool`.
    pub async fn create(pool: &PgPool, params: NewUserParams<'_>) -> Result<UserRecord, DbError> {
        let mut tx = pool.begin().await?;
        let created = Self::create_tx(&mut tx, params).await?;
        tx.commit().await?;
        Ok(created)
    }

    /// Inserts a new user within an active transaction.
    pub async fn create_tx(
        tx: &mut Transaction<'_, Postgres>,
        params: NewUserParams<'_>,
    ) -> Result<UserRecord, DbError> {
        let user_id = Uuid::now_v7();
        let row = sqlx::query_as::<_, UserRecord>(concat!(
            "INSERT INTO users ( \
                 id, username, password_hash, role, allowed_library_ids, \
                 max_content_rating, max_concurrent_streams, \
                 personal_p115_acct_id, playback_account_policy, can_request \
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING ",
            user_cols!()
        ))
        .bind(user_id)
        .bind(params.username)
        .bind(params.password_hash)
        .bind(params.role.as_str())
        .bind(params.allowed_library_ids)
        .bind(params.max_content_rating)
        .bind(params.max_concurrent_streams)
        .bind(params.personal_p115_acct_id)
        .bind(params.playback_account_policy)
        .bind(params.can_request)
        .fetch_one(&mut **tx)
        .await
        .map_err(|err| map_user_write_error(err, params.username))?;
        Ok(row)
    }

    /// Updates mutable permission, 115 account assignment, quota, status, or password fields.
    pub async fn update(
        pool: &PgPool,
        id: Uuid,
        params: UpdateUserParams,
    ) -> Result<Option<UserRecord>, DbError> {
        let Some(existing) = Self::find_by_id(pool, id).await? else {
            return Ok(None);
        };

        let next_role = params.role.map_or(existing.role, |r| r.as_str().to_owned());
        let next_libs = params
            .allowed_library_ids
            .unwrap_or(existing.allowed_library_ids);
        let next_rating = params
            .max_content_rating
            .unwrap_or(existing.max_content_rating);
        let next_streams = params
            .max_concurrent_streams
            .unwrap_or(existing.max_concurrent_streams);
        let next_acct = params
            .personal_p115_acct_id
            .unwrap_or(existing.personal_p115_acct_id);
        let next_policy = params
            .playback_account_policy
            .unwrap_or(existing.playback_account_policy);
        let next_can_request = params.can_request.unwrap_or(existing.can_request);
        let next_disabled = params.disabled.unwrap_or(existing.disabled);
        let next_hash = params.password_hash.unwrap_or(existing.password_hash);

        let updated = sqlx::query_as::<_, UserRecord>(concat!(
            "UPDATE users SET \
                 role = $2, \
                 allowed_library_ids = $3, \
                 max_content_rating = $4, \
                 max_concurrent_streams = $5, \
                 personal_p115_acct_id = $6, \
                 playback_account_policy = $7, \
                 disabled = $8, \
                 password_hash = $9, \
                 can_request = $10, \
                 updated_at = now() \
             WHERE id = $1 RETURNING ",
            user_cols!()
        ))
        .bind(id)
        .bind(&next_role)
        .bind(&next_libs)
        .bind(&next_rating)
        .bind(next_streams)
        .bind(next_acct)
        .bind(&next_policy)
        .bind(next_disabled)
        .bind(&next_hash)
        .bind(next_can_request)
        .fetch_optional(pool)
        .await
        .map_err(|err| map_user_write_error(err, &existing.username))?;

        Ok(updated)
    }

    /// Deletes a user row by `id`, cascading sessions and playback progress.
    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }
}

fn map_user_write_error(err: sqlx::Error, username: &str) -> DbError {
    if let sqlx::Error::Database(ref db_err) = err {
        if db_err.is_unique_violation() {
            return DbError::Conflict(format!("用户名 `{username}` 已存在"));
        }
        if db_err.is_foreign_key_violation() {
            return DbError::Conflict("指定的 115 播放账号不存在或已移除".to_owned());
        }
    }
    DbError::Sqlx(err)
}
