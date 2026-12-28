//! Typed `PostgreSQL` repository for `api_tokens` (session & client tokens).

use meridian_core::{TokenKind, UserRole};
use sqlx::{Executor, FromRow, PgPool, Postgres};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// Active authenticated session context resolved from `api_tokens` joined with `users`.
#[derive(Debug, Clone, FromRow)]
pub struct ActiveSessionRecord {
    pub token_id: Uuid,
    pub user_id: Uuid,
    pub username: String,
    pub role: String,
    pub allowed_library_ids: Vec<Uuid>,
    pub max_content_rating: Option<String>,
    pub max_concurrent_streams: i32,
    pub personal_p115_acct_id: Option<Uuid>,
    pub playback_account_policy: String,
    pub can_request: bool,
    pub expires_at: Option<OffsetDateTime>,
}

impl ActiveSessionRecord {
    /// Parses `role` into [`UserRole`].
    pub fn parsed_role(&self) -> Result<UserRole, DbError> {
        self.role
            .parse::<UserRole>()
            .map_err(|err| DbError::Core(err.to_string()))
    }
}

/// `PostgreSQL` API token repository.
pub struct TokenRepo;

impl TokenRepo {
    /// Persists a hashed token using any `SQLx` executor (`&PgPool` or `&mut *tx`).
    pub async fn create<'e, E>(
        executor: E,
        user_id: Uuid,
        kind: TokenKind,
        token_hash: &[u8; 32],
        scopes: &[String],
        device_name: Option<&str>,
        expires_at: Option<OffsetDateTime>,
    ) -> Result<Uuid, DbError>
    where
        E: Executor<'e, Database = Postgres>,
    {
        let token_id = Uuid::now_v7();
        sqlx::query(
            r"
            INSERT INTO api_tokens (id, user_id, token_kind, token_hash, scopes, device_name, expires_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ",
        )
        .bind(token_id)
        .bind(user_id)
        .bind(kind.as_str())
        .bind(token_hash.as_slice())
        .bind(scopes)
        .bind(device_name)
        .bind(expires_at)
        .execute(executor)
        .await?;
        Ok(token_id)
    }

    /// Resolves an unexpired token hash belonging to a non-disabled user.
    pub async fn find_active_by_hash(
        pool: &PgPool,
        token_hash: &[u8; 32],
    ) -> Result<Option<ActiveSessionRecord>, DbError> {
        let row = sqlx::query_as::<_, ActiveSessionRecord>(
            r"
            SELECT t.id AS token_id,
                   u.id AS user_id,
                   u.username,
                   u.role,
                   u.allowed_library_ids,
                   u.max_content_rating,
                   u.max_concurrent_streams,
                   u.personal_p115_acct_id,
                   u.playback_account_policy,
                   u.can_request,
                   t.expires_at
            FROM api_tokens t
            INNER JOIN users u ON u.id = t.user_id
            WHERE t.token_hash = $1
              AND u.disabled = FALSE
              AND (t.expires_at IS NULL OR t.expires_at > now())
            ",
        )
        .bind(token_hash.as_slice())
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Updates `last_used_at` timestamp (throttled / best-effort by caller).
    pub async fn touch_last_used(pool: &PgPool, token_id: Uuid) -> Result<(), DbError> {
        sqlx::query("UPDATE api_tokens SET last_used_at = now() WHERE id = $1")
            .bind(token_id)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Revokes a single token by its SHA-256 hash.
    pub async fn revoke_by_hash(pool: &PgPool, token_hash: &[u8; 32]) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM api_tokens WHERE token_hash = $1")
            .bind(token_hash.as_slice())
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Revokes all active tokens belonging to `user_id`.
    pub async fn revoke_all_for_user(pool: &PgPool, user_id: Uuid) -> Result<u64, DbError> {
        let res = sqlx::query("DELETE FROM api_tokens WHERE user_id = $1")
            .bind(user_id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected())
    }
}
