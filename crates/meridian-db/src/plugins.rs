//! Typed `PostgreSQL` repository for `plugin_packages`, `plugin_instances`, and `plugin_kv_store`.

use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// Installed plugin package row in `plugin_packages`.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PluginPackageRecord {
    pub id: Uuid,
    pub plugin_id: String,
    pub version: String,
    pub api_version: String,
    pub runtime: String,
    pub capabilities: Vec<String>,
    pub manifest: Value,
    pub sha256_hex: String,
    pub ed25519_sig_status: String,
    pub approved_domains: Vec<String>,
    pub artifact_path: String,
    #[serde(with = "time::serde::rfc3339")]
    pub installed_at: OffsetDateTime,
}

/// Parameters for idempotently registering or updating a plugin package.
#[derive(Debug, Clone)]
pub struct UpsertPluginPackageParams<'a> {
    pub plugin_id: &'a str,
    pub version: &'a str,
    pub api_version: &'a str,
    pub runtime: &'a str,
    pub capabilities: &'a [String],
    pub manifest: &'a Value,
    pub sha256_hex: &'a str,
    pub ed25519_sig_status: &'a str,
    pub approved_domains: &'a [String],
    pub artifact_path: &'a str,
}

/// Activated plugin instance (supporting virtual clones) enriched with parent package metadata.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PluginInstanceRecord {
    pub id: Uuid,
    pub package_id: Uuid,
    pub instance_slug: String,
    pub display_name: String,
    pub priority: i32,
    pub config_json: Value,
    pub enabled: bool,
    pub plugin_id: String,
    pub package_version: String,
    pub runtime: String,
    pub capabilities: Vec<String>,
    pub approved_domains: Vec<String>,
    pub ed25519_sig_status: String,
    pub artifact_path: String,
    pub sha256_hex: String,
    pub manifest: Value,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_ok_at: Option<OffsetDateTime>,
    pub last_error: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_error_at: Option<OffsetDateTime>,
}

/// Instance query joined with its package; `$tail` adds the WHERE / ORDER BY clause.
macro_rules! instance_select {
    ($tail:literal) => {
        concat!(
            "SELECT pi.id, pi.package_id, pi.instance_slug, pi.display_name, pi.priority, \
                    pi.config_json, pi.enabled, pp.plugin_id, pp.version AS package_version, \
                    pp.runtime, pp.capabilities, pp.approved_domains, pp.ed25519_sig_status, \
                    pp.artifact_path, btrim(pp.sha256_hex) AS sha256_hex, pp.manifest, pi.created_at, pi.updated_at, \
                    pi.last_ok_at, pi.last_error, pi.last_error_at \
             FROM plugin_instances pi \
             INNER JOIN plugin_packages pp ON pp.id = pi.package_id ",
            $tail
        )
    };
}

/// Parameters for creating a plugin instance / virtual clone.
#[derive(Debug, Clone)]
pub struct NewPluginInstanceParams<'a> {
    pub package_id: Uuid,
    pub instance_slug: &'a str,
    pub display_name: &'a str,
    pub priority: i32,
    pub config_json: &'a Value,
    pub enabled: bool,
}

/// Repository managing installed plugin packages, virtual clones, and per-instance KV storage.
pub struct PluginRepo;

impl PluginRepo {
    /// Lists all installed plugin packages.
    pub async fn list_packages(pool: &PgPool) -> Result<Vec<PluginPackageRecord>, DbError> {
        let rows = sqlx::query_as::<_, PluginPackageRecord>(
            r"
            SELECT id, plugin_id, version, api_version, runtime, capabilities,
                   manifest, btrim(sha256_hex) AS sha256_hex, ed25519_sig_status,
                   approved_domains, artifact_path, installed_at
            FROM plugin_packages
            ORDER BY installed_at DESC, plugin_id ASC
            ",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Fetches a plugin package by primary key `id`.
    pub async fn get_package(
        pool: &PgPool,
        id: Uuid,
    ) -> Result<Option<PluginPackageRecord>, DbError> {
        let row = sqlx::query_as::<_, PluginPackageRecord>(
            r"
            SELECT id, plugin_id, version, api_version, runtime, capabilities,
                   manifest, btrim(sha256_hex) AS sha256_hex, ed25519_sig_status,
                   approved_domains, artifact_path, installed_at
            FROM plugin_packages
            WHERE id = $1
            ",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Upserts a plugin package keyed by `(plugin_id, version)`.
    pub async fn upsert_package(
        pool: &PgPool,
        params: UpsertPluginPackageParams<'_>,
    ) -> Result<PluginPackageRecord, DbError> {
        let id = Uuid::now_v7();
        let row = sqlx::query_as::<_, PluginPackageRecord>(
            r"
            INSERT INTO plugin_packages (
                id, plugin_id, version, api_version, runtime, capabilities,
                manifest, sha256_hex, ed25519_sig_status, approved_domains, artifact_path
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
            ON CONFLICT (plugin_id, version) DO UPDATE
            SET api_version = EXCLUDED.api_version,
                runtime = EXCLUDED.runtime,
                capabilities = EXCLUDED.capabilities,
                manifest = EXCLUDED.manifest,
                sha256_hex = EXCLUDED.sha256_hex,
                ed25519_sig_status = EXCLUDED.ed25519_sig_status,
                approved_domains = EXCLUDED.approved_domains,
                artifact_path = EXCLUDED.artifact_path
            RETURNING id, plugin_id, version, api_version, runtime, capabilities,
                      manifest, btrim(sha256_hex) AS sha256_hex, ed25519_sig_status,
                      approved_domains, artifact_path, installed_at
            ",
        )
        .bind(id)
        .bind(params.plugin_id)
        .bind(params.version)
        .bind(params.api_version)
        .bind(params.runtime)
        .bind(params.capabilities)
        .bind(params.manifest)
        .bind(params.sha256_hex)
        .bind(params.ed25519_sig_status)
        .bind(params.approved_domains)
        .bind(params.artifact_path)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    /// Lists all active/disabled plugin instances joined with package metadata.
    pub async fn list_instances(pool: &PgPool) -> Result<Vec<PluginInstanceRecord>, DbError> {
        let rows = sqlx::query_as::<_, PluginInstanceRecord>(instance_select!(
            "ORDER BY pi.priority ASC, pi.created_at ASC"
        ))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Fetches a single plugin instance joined with package metadata.
    pub async fn get_instance(
        pool: &PgPool,
        id: Uuid,
    ) -> Result<Option<PluginInstanceRecord>, DbError> {
        let row = sqlx::query_as::<_, PluginInstanceRecord>(instance_select!("WHERE pi.id = $1"))
            .bind(id)
            .fetch_optional(pool)
            .await?;
        Ok(row)
    }

    /// Fetches a plugin instance by its unique `instance_slug`.
    pub async fn get_instance_by_slug(
        pool: &PgPool,
        slug: &str,
    ) -> Result<Option<PluginInstanceRecord>, DbError> {
        let row = sqlx::query_as::<_, PluginInstanceRecord>(instance_select!(
            "WHERE pi.instance_slug = $1"
        ))
        .bind(slug)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Creates a new plugin instance or virtual clone.
    pub async fn create_instance(
        pool: &PgPool,
        params: NewPluginInstanceParams<'_>,
    ) -> Result<PluginInstanceRecord, DbError> {
        let id = Uuid::now_v7();
        sqlx::query(
            r"
            INSERT INTO plugin_instances (
                id, package_id, instance_slug, display_name, priority, config_json, enabled
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ",
        )
        .bind(id)
        .bind(params.package_id)
        .bind(params.instance_slug)
        .bind(params.display_name)
        .bind(params.priority)
        .bind(params.config_json)
        .bind(params.enabled)
        .execute(pool)
        .await
        .map_err(|err| {
            if let sqlx::Error::Database(ref db_err) = err
                && db_err.is_unique_violation()
            {
                return DbError::Conflict(format!(
                    "插件分身标识 `{}` 已存在",
                    params.instance_slug
                ));
            }
            DbError::Sqlx(err)
        })?;

        Self::get_instance(pool, id)
            .await?
            .ok_or_else(|| DbError::NotFound("刚创建的插件实例未能读取".to_owned()))
    }

    /// Updates mutable configuration, display name, or enabled flag on a plugin instance.
    pub async fn update_instance(
        pool: &PgPool,
        id: Uuid,
        display_name: Option<&str>,
        enabled: Option<bool>,
        config_json: Option<&Value>,
    ) -> Result<Option<PluginInstanceRecord>, DbError> {
        let Some(existing) = Self::get_instance(pool, id).await? else {
            return Ok(None);
        };
        let next_name = display_name.unwrap_or(&existing.display_name);
        let next_enabled = enabled.unwrap_or(existing.enabled);
        let next_cfg = config_json.unwrap_or(&existing.config_json);

        sqlx::query(
            r"
            UPDATE plugin_instances
            SET display_name = $2,
                enabled = $3,
                config_json = $4,
                updated_at = now()
            WHERE id = $1
            ",
        )
        .bind(id)
        .bind(next_name)
        .bind(next_enabled)
        .bind(next_cfg)
        .execute(pool)
        .await?;

        Self::get_instance(pool, id).await
    }

    /// Deletes a plugin instance (cascading its isolated `plugin_kv_store`).
    pub async fn delete_instance(pool: &PgPool, id: Uuid) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM plugin_instances WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Reads a binary value from an instance's isolated `plugin_kv_store` namespace.
    pub async fn kv_get(
        pool: &PgPool,
        instance_id: Uuid,
        key: &str,
    ) -> Result<Option<Vec<u8>>, DbError> {
        let val = sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT kv_value FROM plugin_kv_store WHERE instance_id = $1 AND kv_key = $2",
        )
        .bind(instance_id)
        .bind(key)
        .fetch_optional(pool)
        .await?;
        Ok(val)
    }

    /// Writes or updates a key in `plugin_kv_store` for `instance_id`.
    pub async fn kv_set(
        pool: &PgPool,
        instance_id: Uuid,
        key: &str,
        val: &[u8],
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            INSERT INTO plugin_kv_store (instance_id, kv_key, kv_value)
            VALUES ($1, $2, $3)
            ON CONFLICT (instance_id, kv_key) DO UPDATE
            SET kv_value = EXCLUDED.kv_value,
                updated_at = now()
            ",
        )
        .bind(instance_id)
        .bind(key)
        .bind(val)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Deletes a key from `plugin_kv_store` for `instance_id`.
    pub async fn kv_delete(pool: &PgPool, instance_id: Uuid, key: &str) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM plugin_kv_store WHERE instance_id = $1 AND kv_key = $2")
            .bind(instance_id)
            .bind(key)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Records the outcome of an invocation for the plugin center and the doctor.
    /// When each instance's scheduled task last started (instances that never ran are absent).
    pub async fn last_scheduled_runs(
        pool: &PgPool,
    ) -> Result<std::collections::HashMap<Uuid, OffsetDateTime>, DbError> {
        let rows: Vec<(Uuid, OffsetDateTime)> = sqlx::query_as(
            "SELECT id, last_scheduled_at FROM plugin_instances WHERE last_scheduled_at IS NOT NULL",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Records that the instance's scheduled task starts now.
    pub async fn mark_scheduled_run(pool: &PgPool, id: Uuid) -> Result<(), DbError> {
        sqlx::query("UPDATE plugin_instances SET last_scheduled_at = now() WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn record_health(
        pool: &PgPool,
        id: Uuid,
        error: Option<&str>,
    ) -> Result<(), DbError> {
        if let Some(message) = error {
            sqlx::query(
                "UPDATE plugin_instances SET last_error = $2, last_error_at = now() WHERE id = $1",
            )
            .bind(id)
            .bind(message)
            .execute(pool)
            .await?;
        } else {
            sqlx::query("UPDATE plugin_instances SET last_ok_at = now() WHERE id = $1")
                .bind(id)
                .execute(pool)
                .await?;
        }
        Ok(())
    }

    /// Appends a sandbox permission violation to `plugin_audit_events`.
    pub async fn record_audit(
        pool: &PgPool,
        instance_id: Uuid,
        plugin_id: &str,
        kind: &str,
        detail: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO plugin_audit_events (instance_id, plugin_id, kind, detail) VALUES ($1, $2, $3, $4)",
        )
        .bind(instance_id)
        .bind(plugin_id)
        .bind(kind)
        .bind(detail)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Counts audit events newer than `hours` hours.
    pub async fn count_recent_audits(pool: &PgPool, hours: i32) -> Result<i64, DbError> {
        let n = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM plugin_audit_events WHERE created_at > now() - make_interval(hours => $1)",
        )
        .bind(hours)
        .fetch_one(pool)
        .await?;
        Ok(n)
    }
}
