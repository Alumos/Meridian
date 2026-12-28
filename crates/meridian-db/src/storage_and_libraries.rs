//! Typed `PostgreSQL` repositories for `storage_accounts` and `libraries`.

use meridian_core::{
    CLOUD_WORKSPACE_SETTINGS_KEY, CloudWorkspaceConfig, DerivedLibrarySpec, LibraryDeliveryMode,
    SecretScope, SecretVault, derive_libraries_from_classify_config,
};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::secrets::SecretRepo;
use crate::{DbError, RelinkRepo};

/// Redacted projection of `storage_accounts` safe to expose in dashboard APIs.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct StorageAccountSummary {
    pub id: Uuid,
    pub driver_type: String,
    pub display_name: String,
    pub account_role: String,
    pub p115_uid: Option<String>,
    pub p115_ssoent: Option<String>,
    pub secret_id: Option<Uuid>,
    pub guard_state: String,
    pub guard_reason: Option<String>,
    pub health_score: f32,
    pub max_concurrency: i32,
    pub enabled: bool,
    /// Optional daily playback traffic cap for the playback pool hard gate.
    pub daily_traffic_limit_bytes: Option<i64>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// The default folders belong to a 115 account that was removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("默认目录的工作账号已被删除，请在「媒体库目录 → 默认目录」里重新选择工作账号")]
pub struct WorkspaceAccountRemoved;

/// The account the default folders belong to; `None` when no 115 account was chosen, or none
/// is left to choose.
pub fn workspace_account(
    workspace: &CloudWorkspaceConfig,
    accounts: &[StorageAccountSummary],
) -> Result<Option<Uuid>, WorkspaceAccountRemoved> {
    match workspace.account_id {
        Some(id) if accounts.iter().any(|a| a.id == id) => Ok(Some(id)),
        Some(_) if accounts.iter().any(|a| a.driver_type == "p115") => Err(WorkspaceAccountRemoved),
        _ => Ok(None),
    }
}

/// What removing a storage account takes along.
#[derive(Debug, Clone, Copy, PartialEq, Eq, FromRow, Serialize)]
pub struct AccountRemovalImpact {
    /// Another login of the same 115 user takes everything over: nothing is lost.
    pub handed_over: bool,
    /// Films and series with files on this account.
    pub titles: i64,
    /// The default folders are this account's.
    pub holds_workspace: bool,
}

/// Parameters for creating a storage account inside a transaction.
#[derive(Debug, Clone)]
pub struct NewStorageAccountParams<'a> {
    pub id: Option<Uuid>,
    pub driver_type: &'a str,
    pub display_name: &'a str,
    pub account_role: &'a str,
    pub p115_uid: Option<&'a str>,
    pub p115_ssoent: Option<&'a str>,
    pub secret_id: Option<Uuid>,
    pub max_concurrency: i32,
}

/// Library record aligned with `0001` through `0004` migrations.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct LibraryRecord {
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
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Parameters for creating a library inside a transaction.
#[derive(Debug, Clone)]
pub struct NewLibraryParams<'a> {
    pub name: &'a str,
    pub media_kind: &'a str,
    pub root_path: &'a str,
    pub delivery_mode: LibraryDeliveryMode,
    pub cloud_action: &'a str,
    pub local_artifacts: &'a Value,
    pub pending_cid: Option<&'a str>,
    pub target_root_cid: Option<&'a str>,
}

/// Optional fields accepted when updating a media library binding.
#[derive(Debug, Clone, Default)]
pub struct UpdateLibraryParams {
    pub root_path: Option<String>,
    pub delivery_mode: Option<LibraryDeliveryMode>,
    pub cloud_action: Option<String>,
    pub pending_cid: Option<Option<String>>,
    pub target_root_cid: Option<Option<String>>,
    pub storage_account_id: Option<Option<Uuid>>,
    pub local_artifacts: Option<Value>,
}

/// `PostgreSQL` storage account and library repository.
pub struct StorageAndLibraryRepo;

/// Another login of the 115 user behind account `$1`: a scanned one before `OpenAPI`, which can
/// do less, then the oldest.
macro_rules! same_user_login {
    () => {
        "SELECT o.id FROM storage_accounts a \
         JOIN storage_accounts o ON o.driver_type = 'p115' AND o.p115_uid = a.p115_uid \
         WHERE a.id = $1 AND a.driver_type = 'p115' AND o.id <> a.id AND o.enabled \
           AND btrim(a.p115_uid) <> '' \
         ORDER BY o.p115_ssoent IS NOT DISTINCT FROM 'OPENAPI', o.created_at LIMIT 1"
    };
}

macro_rules! storage_account_cols {
    () => {
        "id, driver_type, display_name, account_role, p115_uid, p115_ssoent, \
         secret_id, guard_state, guard_reason, health_score, max_concurrency, \
         enabled, daily_traffic_limit_bytes, created_at"
    };
}

macro_rules! library_cols {
    () => {
        "id, name, media_kind, root_path, delivery_mode, cloud_action, \
         local_artifacts, pending_cid, target_root_cid, unrecognized_cid, \
         storage_account_id, created_at"
    };
}

const fn default_cloud_action(mode: LibraryDeliveryMode) -> &'static str {
    match mode {
        LibraryDeliveryMode::Hardlink => "hardlink",
        LibraryDeliveryMode::Strm | LibraryDeliveryMode::CloudDirect => "move_and_rename",
    }
}

pub(crate) async fn create_library_from_spec_tx(
    tx: &mut Transaction<'_, Postgres>,
    spec: &DerivedLibrarySpec,
) -> Result<LibraryRecord, DbError> {
    let local_artifacts = json!({
        "generate_strm": spec.delivery_mode == LibraryDeliveryMode::Strm,
        "write_nfo": false,
        "sync_companion_subtitles": true,
        "prewarm_images": true
    });
    StorageAndLibraryRepo::create_library_tx(
        tx,
        NewLibraryParams {
            name: &spec.name,
            media_kind: &spec.media_kind,
            root_path: &spec.root_path,
            delivery_mode: spec.delivery_mode,
            cloud_action: default_cloud_action(spec.delivery_mode),
            local_artifacts: &local_artifacts,
            pending_cid: spec.pending_cid.as_deref(),
            target_root_cid: spec.target_root_cid.as_deref(),
        },
    )
    .await
}

impl StorageAndLibraryRepo {
    /// Size of all current media files.
    pub async fn media_bytes(pool: &PgPool) -> Result<i64, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT COALESCE(SUM(size_bytes), 0)::bigint FROM media_files WHERE is_current",
        )
        .fetch_one(pool)
        .await?)
    }

    /// Lists configured storage accounts ordered by creation time.
    pub async fn list_storage_accounts(
        pool: &PgPool,
    ) -> Result<Vec<StorageAccountSummary>, DbError> {
        let rows = sqlx::query_as::<_, StorageAccountSummary>(concat!(
            "SELECT ",
            storage_account_cols!(),
            " FROM storage_accounts ORDER BY created_at ASC"
        ))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Creates a storage account row inside an open transaction.
    pub async fn create_storage_account_tx(
        tx: &mut Transaction<'_, Postgres>,
        params: NewStorageAccountParams<'_>,
    ) -> Result<StorageAccountSummary, DbError> {
        let id = params.id.unwrap_or_else(Uuid::now_v7);
        let row = sqlx::query_as::<_, StorageAccountSummary>(concat!(
            "INSERT INTO storage_accounts ( \
                 id, driver_type, display_name, account_role, p115_uid, p115_ssoent, \
                 secret_id, max_concurrency \
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING ",
            storage_account_cols!()
        ))
        .bind(id)
        .bind(params.driver_type)
        .bind(params.display_name)
        .bind(params.account_role)
        .bind(params.p115_uid)
        .bind(params.p115_ssoent)
        .bind(params.secret_id)
        .bind(params.max_concurrency)
        .fetch_one(&mut **tx)
        .await?;
        if let Some(uid) = params.p115_uid {
            // The default folders of a removed account go to the same 115 user added again.
            sqlx::query(
                "UPDATE system_settings \
                 SET value = (value - 'account_uid') || jsonb_build_object('account_id', $2::text), \
                     updated_at = now() \
                 WHERE key = $1 AND value->>'account_uid' = $3 \
                   AND NOT EXISTS (SELECT 1 FROM storage_accounts a \
                                   WHERE a.id::text = value->>'account_id')",
            )
            .bind(CLOUD_WORKSPACE_SETTINGS_KEY)
            .bind(id)
            .bind(uid)
            .execute(&mut **tx)
            .await?;
            RelinkRepo::return_files_tx(tx, id, uid.trim()).await?;
        }
        Ok(row)
    }

    /// Lists configured media libraries ordered by creation time.
    pub async fn list_libraries(pool: &PgPool) -> Result<Vec<LibraryRecord>, DbError> {
        let rows = sqlx::query_as::<_, LibraryRecord>(concat!(
            "SELECT ",
            library_cols!(),
            " FROM libraries ORDER BY created_at ASC"
        ))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Fetches a single configured media library by `library_id`.
    pub async fn get_library(
        pool: &PgPool,
        library_id: Uuid,
    ) -> Result<Option<LibraryRecord>, DbError> {
        let row = sqlx::query_as::<_, LibraryRecord>(concat!(
            "SELECT ",
            library_cols!(),
            " FROM libraries WHERE id = $1"
        ))
        .bind(library_id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Creates a media library row inside an open transaction.
    pub async fn create_library_tx(
        tx: &mut Transaction<'_, Postgres>,
        params: NewLibraryParams<'_>,
    ) -> Result<LibraryRecord, DbError> {
        let id = Uuid::now_v7();
        let row = sqlx::query_as::<_, LibraryRecord>(concat!(
            "INSERT INTO libraries ( \
                 id, name, media_kind, root_path, delivery_mode, cloud_action, \
                 local_artifacts, pending_cid, target_root_cid \
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING ",
            library_cols!()
        ))
        .bind(id)
        .bind(params.name)
        .bind(params.media_kind)
        .bind(params.root_path)
        .bind(params.delivery_mode.as_str())
        .bind(params.cloud_action)
        .bind(params.local_artifacts)
        .bind(params.pending_cid)
        .bind(params.target_root_cid)
        .fetch_one(&mut **tx)
        .await?;
        Ok(row)
    }

    /// Atomically encrypts `secret_plaintext` into `secret_vault` and creates a `storage_accounts` row.
    pub async fn create_storage_account_with_secret(
        pool: &PgPool,
        vault: &SecretVault,
        secret_purpose: &str,
        secret_plaintext: &str,
        params: NewStorageAccountParams<'_>,
    ) -> Result<StorageAccountSummary, DbError> {
        let mut tx = pool.begin().await?;
        let secret_meta = SecretRepo::store_tx(
            &mut tx,
            vault,
            SecretScope::StorageAccount,
            secret_purpose,
            secret_plaintext.as_bytes(),
        )
        .await?;

        let mut account_params = params;
        account_params.secret_id = Some(secret_meta.id);
        let account = Self::create_storage_account_tx(&mut tx, account_params).await?;
        tx.commit().await?;
        Ok(account)
    }

    /// Finds the oldest 115 account bound to the same user through the same login client.
    pub async fn find_p115_account(
        pool: &PgPool,
        p115_uid: &str,
        p115_ssoent: &str,
    ) -> Result<Option<StorageAccountSummary>, DbError> {
        let row = sqlx::query_as::<_, StorageAccountSummary>(concat!(
            "SELECT ",
            storage_account_cols!(),
            " FROM storage_accounts \
             WHERE driver_type = 'p115' AND p115_uid = $1 AND p115_ssoent = $2 \
             ORDER BY created_at ASC LIMIT 1"
        ))
        .bind(p115_uid)
        .bind(p115_ssoent)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Replaces an account's credentials in place: stores a new secret, drops the old one and
    /// clears the circuit breaker. The account id, and everything linked to it, is kept.
    /// The old secret is never decrypted, so this also recovers from a lost master key.
    pub async fn replace_storage_account_secret(
        pool: &PgPool,
        vault: &SecretVault,
        account_id: Uuid,
        secret_purpose: &str,
        secret_plaintext: &str,
    ) -> Result<StorageAccountSummary, DbError> {
        let mut tx = pool.begin().await?;
        let secret_meta = SecretRepo::store_tx(
            &mut tx,
            vault,
            SecretScope::StorageAccount,
            secret_purpose,
            secret_plaintext.as_bytes(),
        )
        .await?;
        let old_secret_id = sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT secret_id FROM storage_accounts WHERE id = $1 FOR UPDATE",
        )
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("未找到存储账号 {account_id}")))?;
        let account = sqlx::query_as::<_, StorageAccountSummary>(concat!(
            "UPDATE storage_accounts \
             SET secret_id = $2, guard_state = 'closed', guard_opened_at = NULL, guard_reason = NULL, \
                 health_score = 100.0, updated_at = now() \
             WHERE id = $1 RETURNING ",
            storage_account_cols!()
        ))
        .bind(account_id)
        .bind(secret_meta.id)
        .fetch_one(&mut *tx)
        .await?;
        if let Some(old) = old_secret_id {
            sqlx::query("DELETE FROM secret_vault WHERE id = $1")
                .bind(old)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(account)
    }

    /// What [`Self::delete_storage_account`] would take along.
    pub async fn removal_impact(
        pool: &PgPool,
        account_id: Uuid,
    ) -> Result<AccountRemovalImpact, DbError> {
        Ok(sqlx::query_as(concat!(
            "SELECT EXISTS (",
            same_user_login!(),
            ") AS handed_over, \
             (SELECT count(DISTINCT f.media_item_id) FROM media_files f \
              JOIN storage_nodes n ON n.id = f.storage_node_id \
              WHERE n.account_id = $1 AND f.is_current) AS titles, \
             EXISTS (SELECT 1 FROM system_settings \
                     WHERE key = $2 AND value->>'account_id' = $1::text) AS holds_workspace"
        ))
        .bind(account_id)
        .bind(CLOUD_WORKSPACE_SETTINGS_KEY)
        .fetch_one(pool)
        .await?)
    }

    /// Deletes a storage account and cleans up its bound secret row inside a transaction.
    ///
    /// Another login of the same 115 user sees the same files, so it takes over the files,
    /// libraries and default folders. Without one, both wait for the user to be added again.
    pub async fn delete_storage_account(pool: &PgPool, account_id: Uuid) -> Result<bool, DbError> {
        let mut tx = pool.begin().await?;
        let heir = sqlx::query_scalar::<_, Uuid>(same_user_login!())
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?;
        if let Some(heir) = heir {
            Self::hand_over_tx(&mut tx, account_id, heir).await?;
        } else {
            RelinkRepo::keep_files_tx(&mut tx, account_id).await?;
        }
        sqlx::query(
            "UPDATE system_settings s \
             SET value = CASE WHEN $3::uuid IS NULL \
                     THEN s.value || jsonb_build_object('account_uid', a.p115_uid) \
                     ELSE s.value || jsonb_build_object('account_id', $3::text) END, \
                 updated_at = now() \
             FROM storage_accounts a \
             WHERE s.key = $1 AND a.id = $2 AND s.value->>'account_id' = $2::text",
        )
        .bind(CLOUD_WORKSPACE_SETTINGS_KEY)
        .bind(account_id)
        .bind(heir)
        .execute(&mut *tx)
        .await?;
        let secret_id = sqlx::query_scalar::<_, Option<Uuid>>(
            "DELETE FROM storage_accounts WHERE id = $1 RETURNING secret_id",
        )
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(maybe_secret_id) = secret_id else {
            return Ok(false);
        };
        if let Some(sid) = maybe_secret_id {
            sqlx::query("DELETE FROM secret_vault WHERE id = $1")
                .bind(sid)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Moves the files, shares and libraries of `from` to `to`, another login of the same user.
    async fn hand_over_tx(
        tx: &mut Transaction<'_, Postgres>,
        from: Uuid,
        to: Uuid,
    ) -> Result<(), DbError> {
        for sql in [
            // Files both know: whatever refers to the one going away refers to the one staying.
            "UPDATE media_files f SET storage_node_id = k.id FROM storage_nodes n \
             JOIN storage_nodes k ON k.account_id = $2 AND k.remote_id = n.remote_id \
             WHERE n.account_id = $1 AND f.storage_node_id = n.id",
            "UPDATE storage_nodes c SET parent_node_id = k.id FROM storage_nodes n \
             JOIN storage_nodes k ON k.account_id = $2 AND k.remote_id = n.remote_id \
             WHERE n.account_id = $1 AND c.parent_node_id = n.id",
            "UPDATE storage_nodes n SET account_id = $2 WHERE n.account_id = $1 \
             AND NOT EXISTS (SELECT 1 FROM storage_nodes k \
                             WHERE k.account_id = $2 AND k.remote_id = n.remote_id)",
            "UPDATE share_links s SET account_id = $2 WHERE s.account_id = $1 \
             AND NOT EXISTS (SELECT 1 FROM share_links k \
                             WHERE k.account_id = $2 AND k.share_code = s.share_code)",
            "UPDATE libraries SET storage_account_id = $2 WHERE storage_account_id = $1",
        ] {
            sqlx::query(sql)
                .bind(from)
                .bind(to)
                .execute(&mut **tx)
                .await?;
        }
        Ok(())
    }

    /// Synchronizes media libraries against an evaluated `classify.*` preset without touching
    /// libraries that already contain indexed media items.
    pub async fn sync_libraries_from_classify_config(
        pool: &PgPool,
        effective_classify: &Value,
        root_path: &str,
        delivery_mode: LibraryDeliveryMode,
        pending_cid: Option<&str>,
        target_root_cid: Option<&str>,
    ) -> Result<Vec<LibraryRecord>, DbError> {
        let derived: Vec<DerivedLibrarySpec> = derive_libraries_from_classify_config(
            effective_classify,
            root_path,
            delivery_mode,
            pending_cid,
            target_root_cid,
        );

        let target_paths: std::collections::HashSet<&str> =
            derived.iter().map(|d| d.root_path.as_str()).collect();

        let mut tx = pool.begin().await?;
        let existing = sqlx::query_as::<_, LibraryRecord>(concat!(
            "SELECT ",
            library_cols!(),
            " FROM libraries ORDER BY created_at ASC"
        ))
        .fetch_all(&mut *tx)
        .await?;

        // Remove empty legacy generic libraries (e.g. `/media/电影`) when upgrading to split presets.
        for old in &existing {
            if !target_paths.contains(old.root_path.as_str()) {
                let item_count = sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM media_items WHERE library_id = $1",
                )
                .bind(old.id)
                .fetch_one(&mut *tx)
                .await?;
                if item_count == 0 {
                    sqlx::query("DELETE FROM libraries WHERE id = $1")
                        .bind(old.id)
                        .execute(&mut *tx)
                        .await?;
                }
            }
        }

        let remaining_paths: std::collections::HashSet<String> =
            sqlx::query_scalar::<_, String>("SELECT root_path FROM libraries")
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .collect();

        for spec in &derived {
            if remaining_paths.contains(&spec.root_path) {
                continue;
            }
            create_library_from_spec_tx(&mut tx, spec).await?;
        }

        tx.commit().await?;
        Self::list_libraries(pool).await
    }

    /// Fetches a single storage account summary by `account_id`.
    pub async fn get_storage_account(
        pool: &PgPool,
        account_id: Uuid,
    ) -> Result<Option<StorageAccountSummary>, DbError> {
        let row = sqlx::query_as::<_, StorageAccountSummary>(concat!(
            "SELECT ",
            storage_account_cols!(),
            " FROM storage_accounts WHERE id = $1"
        ))
        .bind(account_id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Updates mutable configuration fields of a `storage_accounts` row.
    pub async fn update_storage_account(
        pool: &PgPool,
        account_id: Uuid,
        display_name: Option<&str>,
        account_role: Option<&str>,
        enabled: Option<bool>,
        max_concurrency: Option<i32>,
        daily_traffic_limit_bytes: Option<i64>,
    ) -> Result<Option<StorageAccountSummary>, DbError> {
        let trimmed_name = display_name.map(str::trim).filter(|s| !s.is_empty());
        let row = sqlx::query_as::<_, StorageAccountSummary>(concat!(
            "UPDATE storage_accounts \
             SET display_name = COALESCE($2, display_name), \
                 account_role = COALESCE($3, account_role), \
                 enabled = COALESCE($4, enabled), \
                 max_concurrency = COALESCE($5, max_concurrency), \
                 daily_traffic_limit_bytes = CASE \
                     WHEN $6::BIGINT IS NULL THEN daily_traffic_limit_bytes \
                     WHEN $6::BIGINT <= 0 THEN NULL \
                     ELSE $6::BIGINT \
                 END, \
                 updated_at = now() \
             WHERE id = $1 RETURNING ",
            storage_account_cols!()
        ))
        .bind(account_id)
        .bind(trimmed_name)
        .bind(account_role)
        .bind(enabled)
        .bind(max_concurrency)
        .bind(daily_traffic_limit_bytes)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Persists latest risk-control guard state and health score for a storage account.
    pub async fn update_storage_account_health(
        pool: &PgPool,
        account_id: Uuid,
        guard_state: &str,
        guard_reason: Option<&str>,
        health_score: f32,
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            UPDATE storage_accounts
            SET guard_state = $2,
                guard_opened_at = CASE
                    WHEN $2 = 'open' THEN COALESCE(guard_opened_at, now())
                    ELSE NULL
                END,
                guard_reason = $3,
                health_score = $4,
                updated_at = now()
            WHERE id = $1
            ",
        )
        .bind(account_id)
        .bind(guard_state)
        .bind(guard_reason)
        .bind(health_score)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Updates directory/delivery bindings of an existing media library row.
    pub async fn update_library(
        pool: &PgPool,
        library_id: Uuid,
        params: UpdateLibraryParams,
    ) -> Result<Option<LibraryRecord>, DbError> {
        let Some(current) = Self::get_library(pool, library_id).await? else {
            return Ok(None);
        };

        let next_root_path = params
            .root_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&current.root_path)
            .to_owned();
        let next_delivery = params
            .delivery_mode
            .map_or_else(|| current.delivery_mode.clone(), |m| m.as_str().to_owned());
        let next_cloud_action = if let Some(explicit) = params.cloud_action {
            explicit
        } else {
            params.delivery_mode.map_or_else(
                || current.cloud_action.clone(),
                |m| default_cloud_action(m).to_owned(),
            )
        };
        let next_pending_cid = match params.pending_cid {
            Some(v) => v,
            None => current.pending_cid.clone(),
        };
        let next_target_root_cid = match params.target_root_cid {
            Some(v) => v,
            None => current.target_root_cid.clone(),
        };
        let next_storage_account_id = match params.storage_account_id {
            Some(v) => v,
            None => current.storage_account_id,
        };
        let next_local_artifacts = params.local_artifacts.unwrap_or(current.local_artifacts);

        let updated = sqlx::query_as::<_, LibraryRecord>(concat!(
            "UPDATE libraries \
             SET root_path = $2, \
                 delivery_mode = $3, \
                 cloud_action = $4, \
                 pending_cid = $5, \
                 target_root_cid = $6, \
                 storage_account_id = $7, \
                 local_artifacts = $8, \
                 updated_at = now() \
             WHERE id = $1 RETURNING ",
            library_cols!()
        ))
        .bind(library_id)
        .bind(next_root_path)
        .bind(next_delivery)
        .bind(next_cloud_action)
        .bind(next_pending_cid)
        .bind(next_target_root_cid)
        .bind(next_storage_account_id)
        .bind(next_local_artifacts)
        .fetch_one(pool)
        .await?;

        Ok(Some(updated))
    }
}

#[cfg(test)]
mod tests {
    use meridian_core::MasterKey;

    use super::*;

    /// Writes and then removes one test account: `DATABASE_URL=… cargo test -- --ignored`.
    #[tokio::test]
    #[ignore = "needs DATABASE_URL"]
    async fn scanning_in_again_replaces_credentials_sealed_with_a_lost_key() {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        let pool = PgPool::connect(&url).await.expect("connect");
        let lost = SecretVault::new(MasterKey::generate().expect("key"));
        let current = SecretVault::new(MasterKey::generate().expect("key"));
        let uid = format!("test-{}", Uuid::now_v7());

        let old = StorageAndLibraryRepo::create_storage_account_with_secret(
            &pool,
            &lost,
            "p115_cookie",
            "UID=old",
            NewStorageAccountParams {
                id: None,
                driver_type: "p115",
                display_name: "rebind test",
                account_role: "playback_pool",
                p115_uid: Some(&uid),
                p115_ssoent: Some("H3"),
                secret_id: None,
                max_concurrency: 4,
            },
        )
        .await
        .expect("create");
        sqlx::query("UPDATE storage_accounts SET guard_state = 'open', guard_reason = 'expired' WHERE id = $1")
            .bind(old.id)
            .execute(&pool)
            .await
            .expect("trip guard");
        let before = SecretRepo::count_undecryptable(&pool, &current)
            .await
            .expect("count");

        let found = StorageAndLibraryRepo::find_p115_account(&pool, &uid, "H3")
            .await
            .expect("find")
            .expect("account");
        assert_eq!(found.id, old.id);
        assert!(
            StorageAndLibraryRepo::find_p115_account(&pool, &uid, "OPENAPI")
                .await
                .expect("find")
                .is_none()
        );

        let updated = StorageAndLibraryRepo::replace_storage_account_secret(
            &pool,
            &current,
            old.id,
            "p115_cookie",
            "UID=new",
        )
        .await
        .expect("replace");
        assert_eq!(updated.id, old.id);
        assert_eq!(updated.guard_state, "closed");
        assert_ne!(updated.secret_id, old.secret_id);

        let new_secret = updated.secret_id.expect("secret");
        let (_, plain) = SecretRepo::get_decrypted_with_purpose(&pool, &current, new_secret)
            .await
            .expect("decrypt");
        assert_eq!(plain.into_utf8_string().expect("utf8"), "UID=new");
        let old_kept: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM secret_vault WHERE id = $1)")
                .bind(old.secret_id)
                .fetch_one(&pool)
                .await
                .expect("exists");
        assert!(!old_kept);
        let after = SecretRepo::count_undecryptable(&pool, &current)
            .await
            .expect("count");
        assert_eq!(after, (before.0, before.1 - 1));

        assert!(
            StorageAndLibraryRepo::delete_storage_account(&pool, old.id)
                .await
                .expect("cleanup")
        );
    }

    fn login<'a>(uid: &'a str, ssoent: &'a str) -> NewStorageAccountParams<'a> {
        NewStorageAccountParams {
            id: None,
            driver_type: "p115",
            display_name: "fixture",
            account_role: "primary",
            p115_uid: Some(uid),
            p115_ssoent: Some(ssoent),
            secret_id: None,
            max_concurrency: 4,
        }
    }

    async fn add(pool: &PgPool, params: NewStorageAccountParams<'_>) -> Uuid {
        let mut tx = pool.begin().await.unwrap();
        let account = StorageAndLibraryRepo::create_storage_account_tx(&mut tx, params)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        account.id
    }

    async fn chosen(pool: &PgPool) -> Result<Option<Uuid>, WorkspaceAccountRemoved> {
        let workspace: CloudWorkspaceConfig =
            crate::SystemSettingsRepo::get_typed_or_default(pool, CLOUD_WORKSPACE_SETTINGS_KEY)
                .await
                .unwrap();
        assert_eq!(workspace.pending_cid.as_deref(), Some("42"));
        let accounts = StorageAndLibraryRepo::list_storage_accounts(pool)
            .await
            .unwrap();
        workspace_account(&workspace, &accounts)
    }

    /// `MERIDIAN_ACCOUNT_TEST_DATABASE_URL=… cargo test -p meridian-db -- --ignored removed_115`.
    #[tokio::test]
    #[ignore = "needs an empty database in MERIDIAN_ACCOUNT_TEST_DATABASE_URL"]
    #[allow(clippy::too_many_lines)]
    async fn a_removed_115_account_leaves_its_folders_to_the_same_user() {
        let url = std::env::var("MERIDIAN_ACCOUNT_TEST_DATABASE_URL").unwrap();
        let pool = PgPool::connect(&url).await.unwrap();
        crate::MIGRATOR.run(&pool).await.unwrap();

        let first = add(&pool, login("100", "A1")).await;
        let workspace = CloudWorkspaceConfig {
            account_id: Some(first),
            pending_cid: Some("42".to_owned()),
            ..CloudWorkspaceConfig::default()
        };
        crate::SystemSettingsRepo::upsert_json(
            &pool,
            CLOUD_WORKSPACE_SETTINGS_KEY,
            &json!(workspace),
            None,
        )
        .await
        .unwrap();
        sqlx::raw_sql(
            "INSERT INTO libraries (name, media_kind, root_path, storage_account_id)
                 SELECT 'm', 'movie', '/m', id FROM storage_accounts;
             INSERT INTO media_items (library_id, media_kind, title, media_source, media_external_id)
                 SELECT id, 'movie', t, 'tmdb', t FROM libraries, unnest(ARRAY['1', '2']) t;
             INSERT INTO storage_nodes (account_id, remote_id, name, is_dir)
                 SELECT id, t, t, FALSE FROM storage_accounts, unnest(ARRAY['1', '2']) t;
             INSERT INTO media_files (media_item_id, storage_node_id, local_or_strm_path)
                 SELECT i.id, n.id, '/m/' || i.title || '.strm'
                 FROM media_items i JOIN storage_nodes n ON n.remote_id = i.title;",
        )
        .execute(&pool)
        .await
        .unwrap();

        // Another login of the same user, which already knows one of the files, takes over.
        let second = add(&pool, login("100", "H3")).await;
        sqlx::query("INSERT INTO storage_nodes (account_id, remote_id, name, is_dir) VALUES ($1, '1', '1', FALSE)")
            .bind(second)
            .execute(&pool)
            .await
            .unwrap();
        let impact = |id| StorageAndLibraryRepo::removal_impact(&pool, id);
        assert_eq!(
            impact(first).await.unwrap(),
            AccountRemovalImpact {
                handed_over: true,
                titles: 2,
                holds_workspace: true
            }
        );
        assert!(
            StorageAndLibraryRepo::delete_storage_account(&pool, first)
                .await
                .unwrap()
        );
        assert_eq!(chosen(&pool).await, Ok(Some(second)));
        let kept: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM media_files f JOIN storage_nodes n
                         ON n.id = f.storage_node_id WHERE n.account_id = $1),
                    (SELECT count(*) FROM storage_nodes),
                    (SELECT count(*) FROM libraries WHERE storage_account_id = $1)",
        )
        .bind(second)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(kept, (2, 2, 1));

        // Without one, nobody else gets the folders …
        assert!(!impact(second).await.unwrap().handed_over);
        StorageAndLibraryRepo::delete_storage_account(&pool, second)
            .await
            .unwrap();
        assert_eq!(chosen(&pool).await, Ok(None), "no 115 account is left");
        add(&pool, login("200", "A1")).await;
        assert_eq!(chosen(&pool).await, Err(WorkspaceAccountRemoved));
        // … until the user is back, who also finds the files where they were.
        let linked = async |account: Uuid| -> Vec<(String, Option<String>, String)> {
            sqlx::query_as(
                "SELECT n.remote_id, n.pickcode, f.local_or_strm_path
                 FROM media_files f JOIN storage_nodes n ON n.id = f.storage_node_id
                 WHERE n.account_id = $1 ORDER BY n.remote_id",
            )
            .bind(account)
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        let back = add(&pool, login("100", "A1")).await;
        assert_eq!(chosen(&pool).await, Ok(Some(back)));
        let rows = linked(back).await;
        let expected = |id: &str| (id.to_owned(), None, format!("/m/{id}.strm"));
        assert_eq!(rows, [expected("1"), expected("2")]);

        // The same for a file read through a share, and one with a drive path and pickcode.
        sqlx::query(
            "UPDATE storage_nodes SET is_zero_byte_share = TRUE, share_code = 'swabc', share_receive_code = '1234' WHERE remote_id = '1'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE storage_nodes SET pickcode = 'pc2' WHERE remote_id = '2'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE media_files SET local_or_strm_path = '115://' || $1::text || '/剧集/e.mkv' WHERE local_or_strm_path = '/m/2.strm'")
            .bind(back)
            .execute(&pool)
            .await
            .unwrap();
        StorageAndLibraryRepo::delete_storage_account(&pool, back)
            .await
            .unwrap();
        assert!(RelinkRepo::any_lost(&pool).await.unwrap());
        let again = add(&pool, login("100", "H3")).await;
        assert_eq!(
            linked(again).await,
            [
                expected("1"),
                (
                    "2".to_owned(),
                    Some("pc2".to_owned()),
                    format!("115://{again}/剧集/e.mkv")
                )
            ]
        );
        let share: (Option<String>, i64) = sqlx::query_as(
            "SELECT (SELECT share_receive_code FROM storage_nodes WHERE is_zero_byte_share),
                    (SELECT count(*) FROM share_links WHERE share_code = 'swabc' AND invalid_since IS NULL)",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(share, (Some("1234".to_owned()), 1));
        assert!(!RelinkRepo::any_lost(&pool).await.unwrap());
        let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM removed_account_files")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(kept, 0);
    }
}
