//! Database snapshots and upserts used by configuration backup export and import.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::DbError;

/// Redacted counts of exportable configuration items in the current instance.
#[derive(Debug, Clone, Default, Serialize)]
pub struct BackupCounts {
    pub system_settings: i64,
    pub storage_accounts: i64,
    pub libraries: i64,
    pub presets: i64,
    pub recognition_rules: i64,
    pub plugin_repositories: i64,
    pub plugin_instances: i64,
    pub workflows: i64,
    pub subscriptions: i64,
    pub secrets: i64,
}

/// One row from `system_settings`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct BackupSettingRow {
    pub key: String,
    pub value: Value,
}

/// One row from `storage_accounts` (without ciphertext; secrets are handled separately).
#[derive(Debug, Clone, FromRow)]
pub struct BackupStorageAccountRow {
    pub id: Uuid,
    pub driver_type: String,
    pub display_name: String,
    pub account_role: String,
    pub p115_uid: Option<String>,
    pub p115_ssoent: Option<String>,
    pub secret_id: Option<Uuid>,
    pub max_concurrency: i32,
    pub enabled: bool,
    pub daily_traffic_limit_bytes: Option<i64>,
    pub drive_instance_id: Option<Uuid>,
    pub drive_workspace: Option<Value>,
}

/// One row from `libraries` with optional owning account reference.
#[derive(Debug, Clone, FromRow)]
pub struct BackupLibraryRow {
    pub id: Uuid,
    pub name: String,
    pub media_kind: String,
    pub root_path: String,
    pub delivery_mode: String,
    pub cloud_action: String,
    pub local_artifacts: Value,
    pub pending_cid: Option<String>,
    pub target_root_cid: Option<String>,
    pub unrecognized_cid: Option<String>,
    pub storage_account_id: Option<Uuid>,
}

/// One row from `custom_recognition_rules`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct BackupRecognitionRuleRow {
    pub name: String,
    pub rule_stage: String,
    pub pattern: String,
    pub replacement: Option<String>,
    pub episode_offset: Option<i32>,
    pub season_scope: Option<i32>,
    pub uses_lookaround: bool,
    pub priority: i32,
    pub enabled: bool,
}

/// One row from `plugin_repositories`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct BackupPluginRepoRow {
    pub name: String,
    pub index_url: String,
    pub is_official: bool,
    pub enabled: bool,
}

/// One row from `plugin_kv_store`.
#[derive(Debug, Clone, FromRow)]
pub struct BackupPluginKvRow {
    pub instance_id: Uuid,
    pub kv_key: String,
    pub kv_value: Vec<u8>,
}

/// One row from `subscriptions` (portable fields only).
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct BackupSubscriptionRow {
    pub media_source: String,
    pub media_external_id: String,
    pub media_kind: String,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub poster_path: Option<String>,
    pub overview: Option<String>,
    pub state: String,
    pub washing_preset_ref: Option<String>,
    pub target_season: Option<i32>,
    pub missing_episodes: Vec<i32>,
}

/// One row from `workflows` suitable for export and re-import.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct BackupWorkflowRow {
    pub slug: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub enabled: bool,
    pub is_system_template: bool,
    pub template_version: Option<String>,
    pub trigger_spec: Value,
    pub graph_json: Value,
}

/// Repository for configuration backup read/write operations.
pub struct ConfigBackupRepo;

impl ConfigBackupRepo {
    /// Returns live counts for every backup category.
    pub async fn counts(pool: &PgPool) -> Result<BackupCounts, DbError> {
        let system_settings =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::bigint FROM system_settings")
                .fetch_one(pool)
                .await?;
        let storage_accounts =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::bigint FROM storage_accounts")
                .fetch_one(pool)
                .await?;
        let libraries = sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::bigint FROM libraries")
            .fetch_one(pool)
            .await?;
        let presets = sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::bigint FROM preset_bindings")
            .fetch_one(pool)
            .await?;
        let recognition_rules =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::bigint FROM custom_recognition_rules")
                .fetch_one(pool)
                .await?;
        let plugin_repositories =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::bigint FROM plugin_repositories")
                .fetch_one(pool)
                .await?;
        let plugin_instances =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::bigint FROM plugin_instances")
                .fetch_one(pool)
                .await?;
        let workflows = sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::bigint FROM workflows")
            .fetch_one(pool)
            .await?;
        let subscriptions =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::bigint FROM subscriptions")
                .fetch_one(pool)
                .await?;
        let secrets = sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::bigint FROM secret_vault")
            .fetch_one(pool)
            .await?;
        Ok(BackupCounts {
            system_settings,
            storage_accounts,
            libraries,
            presets,
            recognition_rules,
            plugin_repositories,
            plugin_instances,
            workflows,
            subscriptions,
            secrets,
        })
    }

    pub async fn list_settings(pool: &PgPool) -> Result<Vec<BackupSettingRow>, DbError> {
        Ok(
            sqlx::query_as("SELECT key, value FROM system_settings ORDER BY key ASC")
                .fetch_all(pool)
                .await?,
        )
    }

    pub async fn list_storage_accounts(
        pool: &PgPool,
    ) -> Result<Vec<BackupStorageAccountRow>, DbError> {
        Ok(sqlx::query_as(
            r"
            SELECT sa.id, sa.driver_type, sa.display_name, sa.account_role,
                   sa.p115_uid, sa.p115_ssoent, sa.secret_id, sa.max_concurrency,
                   sa.enabled, sa.daily_traffic_limit_bytes,
                   cd.instance_id AS drive_instance_id,
                   cd.workspace AS drive_workspace
            FROM storage_accounts sa
            LEFT JOIN cloud_drives cd ON cd.account_id = sa.id
            ORDER BY sa.created_at ASC, sa.display_name ASC
            ",
        )
        .fetch_all(pool)
        .await?)
    }

    pub async fn list_libraries(pool: &PgPool) -> Result<Vec<BackupLibraryRow>, DbError> {
        Ok(sqlx::query_as(
            r"
            SELECT id, name, media_kind, root_path, delivery_mode, cloud_action,
                   local_artifacts, pending_cid, target_root_cid, unrecognized_cid,
                   storage_account_id
            FROM libraries
            ORDER BY created_at ASC, name ASC
            ",
        )
        .fetch_all(pool)
        .await?)
    }

    pub async fn list_recognition_rules(
        pool: &PgPool,
    ) -> Result<Vec<BackupRecognitionRuleRow>, DbError> {
        Ok(sqlx::query_as(
            r"
            SELECT name, rule_stage, pattern, replacement, episode_offset,
                   season_scope, uses_lookaround, priority, enabled
            FROM custom_recognition_rules
            ORDER BY priority ASC, created_at ASC
            ",
        )
        .fetch_all(pool)
        .await?)
    }

    pub async fn list_plugin_repositories(
        pool: &PgPool,
    ) -> Result<Vec<BackupPluginRepoRow>, DbError> {
        Ok(sqlx::query_as(
            r"
            SELECT name, index_url, is_official, enabled
            FROM plugin_repositories
            ORDER BY is_official DESC, created_at ASC
            ",
        )
        .fetch_all(pool)
        .await?)
    }

    pub async fn list_plugin_kv(pool: &PgPool) -> Result<Vec<BackupPluginKvRow>, DbError> {
        Ok(sqlx::query_as(
            "SELECT instance_id, kv_key, kv_value FROM plugin_kv_store ORDER BY kv_key ASC",
        )
        .fetch_all(pool)
        .await?)
    }

    pub async fn list_workflows(pool: &PgPool) -> Result<Vec<BackupWorkflowRow>, DbError> {
        Ok(sqlx::query_as(
            r"
            SELECT slug, name, description, enabled, is_system_template,
                   template_version, trigger_spec, graph_json
            FROM workflows
            ORDER BY is_system_template DESC, created_at ASC, name ASC
            ",
        )
        .fetch_all(pool)
        .await?)
    }

    pub async fn list_subscriptions(pool: &PgPool) -> Result<Vec<BackupSubscriptionRow>, DbError> {
        Ok(sqlx::query_as(
            r"
            SELECT media_source, media_external_id, media_kind, title, original_title,
                   release_year, poster_path, overview, state, washing_preset_ref,
                   target_season, missing_episodes
            FROM subscriptions
            ORDER BY created_at ASC
            ",
        )
        .fetch_all(pool)
        .await?)
    }

    /// Inserts or updates a non-official plugin repository by `index_url`.
    /// Returns `true` if inserted, `false` if updated or skipped.
    pub async fn upsert_plugin_repository(
        pool: &PgPool,
        repo: &BackupPluginRepoRow,
        overwrite: bool,
    ) -> Result<Option<bool>, DbError> {
        let existing: Option<(Uuid, bool)> =
            sqlx::query_as("SELECT id, is_official FROM plugin_repositories WHERE index_url = $1")
                .bind(&repo.index_url)
                .fetch_optional(pool)
                .await?;
        if let Some((id, is_official)) = existing {
            if !overwrite || is_official {
                return Ok(None);
            }
            sqlx::query("UPDATE plugin_repositories SET name = $2, enabled = $3 WHERE id = $1")
                .bind(id)
                .bind(&repo.name)
                .bind(repo.enabled)
                .execute(pool)
                .await?;
            return Ok(Some(false));
        }
        sqlx::query(
            "INSERT INTO plugin_repositories (id, name, index_url, is_official, enabled) \
             VALUES ($1, $2, $3, FALSE, $4) ON CONFLICT (index_url) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(&repo.name)
        .bind(&repo.index_url)
        .bind(repo.enabled)
        .execute(pool)
        .await?;
        Ok(Some(true))
    }

    /// Inserts a storage account row with an optional pre-encrypted `secret_id`.
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_storage_account(
        pool: &PgPool,
        driver_type: &str,
        display_name: &str,
        account_role: &str,
        p115_uid: Option<&str>,
        p115_ssoent: Option<&str>,
        secret_id: Option<Uuid>,
        max_concurrency: i32,
        enabled: bool,
        daily_traffic_limit_bytes: Option<i64>,
    ) -> Result<Uuid, DbError> {
        let id = Uuid::now_v7();
        sqlx::query(
            r"
            INSERT INTO storage_accounts (
                id, driver_type, display_name, account_role, p115_uid, p115_ssoent,
                secret_id, max_concurrency, enabled, daily_traffic_limit_bytes
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            ",
        )
        .bind(id)
        .bind(driver_type)
        .bind(display_name)
        .bind(account_role)
        .bind(p115_uid)
        .bind(p115_ssoent)
        .bind(secret_id)
        .bind(max_concurrency.max(1))
        .bind(enabled)
        .bind(daily_traffic_limit_bytes.filter(|&v| v > 0))
        .execute(pool)
        .await?;
        Ok(id)
    }

    /// Updates an existing storage account row during overwrite import.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_storage_account(
        pool: &PgPool,
        id: Uuid,
        display_name: &str,
        account_role: &str,
        p115_uid: Option<&str>,
        p115_ssoent: Option<&str>,
        secret_id: Option<Uuid>,
        max_concurrency: i32,
        enabled: bool,
        daily_traffic_limit_bytes: Option<i64>,
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            UPDATE storage_accounts
            SET display_name = $2,
                account_role = $3,
                p115_uid = COALESCE($4, p115_uid),
                p115_ssoent = COALESCE($5, p115_ssoent),
                secret_id = COALESCE($6, secret_id),
                max_concurrency = $7,
                enabled = $8,
                daily_traffic_limit_bytes = $9,
                updated_at = now()
            WHERE id = $1
            ",
        )
        .bind(id)
        .bind(display_name)
        .bind(account_role)
        .bind(p115_uid)
        .bind(p115_ssoent)
        .bind(secret_id)
        .bind(max_concurrency.max(1))
        .bind(enabled)
        .bind(daily_traffic_limit_bytes.filter(|&v| v > 0))
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Attaches a freshly encrypted secret to `storage_accounts.secret_id` only if currently NULL.
    pub async fn set_storage_account_secret_if_missing(
        pool: &PgPool,
        account_id: Uuid,
        secret_id: Uuid,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE storage_accounts SET secret_id = $2, updated_at = now() \
             WHERE id = $1 AND secret_id IS NULL",
        )
        .bind(account_id)
        .bind(secret_id)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Updates `cloud_drives.workspace` for a plugin drive account.
    pub async fn set_cloud_drive_workspace(
        pool: &PgPool,
        account_id: Uuid,
        workspace: &Value,
        overwrite: bool,
    ) -> Result<(), DbError> {
        if overwrite {
            sqlx::query("UPDATE cloud_drives SET workspace = $2 WHERE account_id = $1")
                .bind(account_id)
                .bind(workspace)
                .execute(pool)
                .await?;
        } else {
            sqlx::query(
                "UPDATE cloud_drives SET workspace = $2 \
                 WHERE account_id = $1 AND workspace IS NULL",
            )
            .bind(account_id)
            .bind(workspace)
            .execute(pool)
            .await?;
        }
        Ok(())
    }

    /// Inserts or updates a library matched by `(name, media_kind)`. Never deletes existing rows.
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_library(
        pool: &PgPool,
        name: &str,
        media_kind: &str,
        root_path: &str,
        delivery_mode: &str,
        cloud_action: &str,
        local_artifacts: &Value,
        pending_cid: Option<&str>,
        target_root_cid: Option<&str>,
        unrecognized_cid: Option<&str>,
        storage_account_id: Option<Uuid>,
        overwrite: bool,
    ) -> Result<Option<bool>, DbError> {
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM libraries WHERE name = $1 AND media_kind = $2 LIMIT 1",
        )
        .bind(name)
        .bind(media_kind)
        .fetch_optional(pool)
        .await?;
        if let Some(id) = existing {
            if !overwrite {
                return Ok(None);
            }
            sqlx::query(
                r"
                UPDATE libraries
                SET root_path = $2,
                    delivery_mode = $3,
                    cloud_action = $4,
                    local_artifacts = $5,
                    pending_cid = $6,
                    target_root_cid = $7,
                    unrecognized_cid = $8,
                    storage_account_id = COALESCE($9, storage_account_id),
                    updated_at = now()
                WHERE id = $1
                ",
            )
            .bind(id)
            .bind(root_path)
            .bind(delivery_mode)
            .bind(cloud_action)
            .bind(local_artifacts)
            .bind(pending_cid)
            .bind(target_root_cid)
            .bind(unrecognized_cid)
            .bind(storage_account_id)
            .execute(pool)
            .await?;
            return Ok(Some(false));
        }
        sqlx::query(
            r"
            INSERT INTO libraries (
                id, name, media_kind, root_path, delivery_mode, cloud_action,
                local_artifacts, pending_cid, target_root_cid, unrecognized_cid,
                storage_account_id
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
            ",
        )
        .bind(Uuid::now_v7())
        .bind(name)
        .bind(media_kind)
        .bind(root_path)
        .bind(delivery_mode)
        .bind(cloud_action)
        .bind(local_artifacts)
        .bind(pending_cid)
        .bind(target_root_cid)
        .bind(unrecognized_cid)
        .bind(storage_account_id)
        .execute(pool)
        .await?;
        Ok(Some(true))
    }

    /// Replaces all custom recognition rules (overwrite mode) inside a transaction.
    pub async fn replace_recognition_rules(
        pool: &PgPool,
        rules: &[BackupRecognitionRuleRow],
    ) -> Result<usize, DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM custom_recognition_rules")
            .execute(&mut *tx)
            .await?;
        for r in rules {
            sqlx::query(
                r"
                INSERT INTO custom_recognition_rules (
                    id, name, rule_stage, pattern, replacement, episode_offset,
                    season_scope, uses_lookaround, priority, enabled
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                ",
            )
            .bind(Uuid::now_v7())
            .bind(&r.name)
            .bind(&r.rule_stage)
            .bind(&r.pattern)
            .bind(r.replacement.as_deref())
            .bind(r.episode_offset)
            .bind(r.season_scope)
            .bind(r.uses_lookaround)
            .bind(r.priority)
            .bind(r.enabled)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(rules.len())
    }

    /// Inserts recognition rules whose `(name, rule_stage, pattern)` are not yet present.
    pub async fn merge_recognition_rules(
        pool: &PgPool,
        rules: &[BackupRecognitionRuleRow],
    ) -> Result<(usize, usize), DbError> {
        let mut inserted = 0_usize;
        let mut skipped = 0_usize;
        for r in rules {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM custom_recognition_rules \
                 WHERE name = $1 AND rule_stage = $2 AND pattern = $3)",
            )
            .bind(&r.name)
            .bind(&r.rule_stage)
            .bind(&r.pattern)
            .fetch_one(pool)
            .await?;
            if exists {
                skipped += 1;
                continue;
            }
            sqlx::query(
                r"
                INSERT INTO custom_recognition_rules (
                    id, name, rule_stage, pattern, replacement, episode_offset,
                    season_scope, uses_lookaround, priority, enabled
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                ",
            )
            .bind(Uuid::now_v7())
            .bind(&r.name)
            .bind(&r.rule_stage)
            .bind(&r.pattern)
            .bind(r.replacement.as_deref())
            .bind(r.episode_offset)
            .bind(r.season_scope)
            .bind(r.uses_lookaround)
            .bind(r.priority)
            .bind(r.enabled)
            .execute(pool)
            .await?;
            inserted += 1;
        }
        Ok((inserted, skipped))
    }

    /// Upserts a workflow by `slug` (for system/named workflows) or `name` (custom without slug).
    pub async fn upsert_workflow(
        pool: &PgPool,
        wf: &BackupWorkflowRow,
        overwrite: bool,
    ) -> Result<Option<bool>, DbError> {
        let existing: Option<Uuid> = if let Some(slug) = wf.slug.as_deref() {
            sqlx::query_scalar("SELECT id FROM workflows WHERE slug = $1 LIMIT 1")
                .bind(slug)
                .fetch_optional(pool)
                .await?
        } else {
            sqlx::query_scalar("SELECT id FROM workflows WHERE slug IS NULL AND name = $1 LIMIT 1")
                .bind(&wf.name)
                .fetch_optional(pool)
                .await?
        };
        if let Some(id) = existing {
            if !overwrite {
                return Ok(None);
            }
            sqlx::query(
                r"
                UPDATE workflows
                SET name = $2,
                    description = $3,
                    enabled = $4,
                    trigger_spec = $5,
                    graph_json = $6,
                    template_version = COALESCE($7, template_version),
                    current_revision = current_revision + 1,
                    updated_at = now()
                WHERE id = $1
                ",
            )
            .bind(id)
            .bind(&wf.name)
            .bind(wf.description.as_deref())
            .bind(wf.enabled)
            .bind(&wf.trigger_spec)
            .bind(&wf.graph_json)
            .bind(wf.template_version.as_deref())
            .execute(pool)
            .await?;
            return Ok(Some(false));
        }
        sqlx::query(
            r"
            INSERT INTO workflows (
                id, slug, name, description, enabled, is_system_template,
                template_version, trigger_spec, graph_json, current_revision
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 1)
            ",
        )
        .bind(Uuid::now_v7())
        .bind(wf.slug.as_deref())
        .bind(&wf.name)
        .bind(wf.description.as_deref())
        .bind(wf.enabled)
        .bind(wf.is_system_template)
        .bind(wf.template_version.as_deref())
        .bind(&wf.trigger_spec)
        .bind(&wf.graph_json)
        .execute(pool)
        .await?;
        Ok(Some(true))
    }

    /// Upserts a subscription matched by `(media_source, media_external_id, media_kind, target_season)`.
    pub async fn upsert_subscription(
        pool: &PgPool,
        owner_user_id: Uuid,
        sub: &BackupSubscriptionRow,
        overwrite: bool,
    ) -> Result<Option<bool>, DbError> {
        let existing: Option<Uuid> = sqlx::query_scalar(
            r"
            SELECT id FROM subscriptions
            WHERE media_source = $1 AND media_external_id = $2
              AND media_kind = $3 AND target_season IS NOT DISTINCT FROM $4
            LIMIT 1
            ",
        )
        .bind(&sub.media_source)
        .bind(&sub.media_external_id)
        .bind(&sub.media_kind)
        .bind(sub.target_season)
        .fetch_optional(pool)
        .await?;
        if let Some(id) = existing {
            if !overwrite {
                return Ok(None);
            }
            sqlx::query(
                r"
                UPDATE subscriptions
                SET title = $2,
                    original_title = $3,
                    release_year = $4,
                    poster_path = $5,
                    overview = $6,
                    state = $7,
                    washing_preset_ref = $8,
                    missing_episodes = $9,
                    updated_at = now()
                WHERE id = $1
                ",
            )
            .bind(id)
            .bind(&sub.title)
            .bind(sub.original_title.as_deref())
            .bind(sub.release_year)
            .bind(sub.poster_path.as_deref())
            .bind(sub.overview.as_deref())
            .bind(&sub.state)
            .bind(sub.washing_preset_ref.as_deref())
            .bind(&sub.missing_episodes)
            .execute(pool)
            .await?;
            return Ok(Some(false));
        }
        sqlx::query(
            r"
            INSERT INTO subscriptions (
                id, user_id, media_source, media_external_id, media_kind, title,
                original_title, release_year, poster_path, overview, state,
                washing_preset_ref, target_season, missing_episodes
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
            ",
        )
        .bind(Uuid::now_v7())
        .bind(owner_user_id)
        .bind(&sub.media_source)
        .bind(&sub.media_external_id)
        .bind(&sub.media_kind)
        .bind(&sub.title)
        .bind(sub.original_title.as_deref())
        .bind(sub.release_year)
        .bind(sub.poster_path.as_deref())
        .bind(sub.overview.as_deref())
        .bind(&sub.state)
        .bind(sub.washing_preset_ref.as_deref())
        .bind(sub.target_season)
        .bind(&sub.missing_episodes)
        .execute(pool)
        .await?;
        Ok(Some(true))
    }

    /// Updates an existing plugin instance's configuration fields.
    pub async fn update_plugin_instance_fields(
        pool: &PgPool,
        instance_id: Uuid,
        display_name: &str,
        priority: i32,
        config_json: &Value,
        enabled: bool,
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            UPDATE plugin_instances
            SET display_name = $2,
                priority = $3,
                config_json = $4,
                enabled = $5,
                updated_at = now()
            WHERE id = $1
            ",
        )
        .bind(instance_id)
        .bind(display_name)
        .bind(priority)
        .bind(config_json)
        .bind(enabled)
        .execute(pool)
        .await?;
        Ok(())
    }
}
