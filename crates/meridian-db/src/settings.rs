//! Typed `PostgreSQL` repository for `system_settings` JSON configuration entries.

use serde::de::DeserializeOwned;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::DbError;

/// `PostgreSQL` key-value JSON settings repository.
pub struct SystemSettingsRepo;

impl SystemSettingsRepo {
    /// Fetches a persisted JSON setting by `key`.
    pub async fn get_json(pool: &PgPool, key: &str) -> Result<Option<Value>, DbError> {
        let value =
            sqlx::query_scalar::<_, Value>("SELECT value FROM system_settings WHERE key = $1")
                .bind(key)
                .fetch_optional(pool)
                .await?;
        Ok(value)
    }

    /// Fetches a typed JSON setting by `key`, falling back to `T::default()` when absent or malformed.
    pub async fn get_typed_or_default<T: DeserializeOwned + Default>(
        pool: &PgPool,
        key: &str,
    ) -> Result<T, DbError> {
        let Some(value) = Self::get_json(pool, key).await? else {
            return Ok(T::default());
        };
        Ok(serde_json::from_value(value).unwrap_or_default())
    }

    /// Inserts or updates a JSON setting by `key`.
    pub async fn upsert_json(
        pool: &PgPool,
        key: &str,
        value: &Value,
        updated_by: Option<Uuid>,
    ) -> Result<Value, DbError> {
        let saved = sqlx::query_scalar::<_, Value>(
            r"
            INSERT INTO system_settings (key, value, updated_by, updated_at)
            VALUES ($1, $2, $3, now())
            ON CONFLICT (key) DO UPDATE
            SET value = EXCLUDED.value,
                updated_by = EXCLUDED.updated_by,
                updated_at = now()
            RETURNING value
            ",
        )
        .bind(key)
        .bind(value)
        .bind(updated_by)
        .fetch_one(pool)
        .await?;
        Ok(saved)
    }
}
