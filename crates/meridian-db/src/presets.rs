//! Typed `PostgreSQL` repository for `preset_bindings` and `preset_revisions`.

use meridian_core::{InheritanceMode, PresetBindingSpec, PresetDomain, evaluate_effective_config};
use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// Current active binding for one of the four preset domains.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PresetBindingRow {
    pub domain: String,
    pub preset_id: String,
    pub preset_version: String,
    pub inheritance_mode: String,
    pub override_patch: Value,
    pub current_revision: i32,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl PresetBindingRow {
    /// Converts the database row into a [`PresetBindingSpec`] ready for evaluation.
    pub fn to_spec(&self) -> Result<PresetBindingSpec, DbError> {
        Ok(PresetBindingSpec {
            domain: self.domain.parse::<PresetDomain>()?,
            preset_id: self.preset_id.clone(),
            preset_version: self.preset_version.clone(),
            inheritance_mode: self.inheritance_mode.parse::<InheritanceMode>()?,
            override_patch: self.override_patch.clone(),
        })
    }
}

/// Versioned snapshot stored in `preset_revisions`.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PresetRevisionRow {
    pub domain: String,
    pub revision_no: i32,
    pub preset_id: String,
    pub preset_version: String,
    pub inheritance_mode: String,
    pub override_patch: Value,
    pub effective_snapshot: Value,
    pub change_summary: Option<String>,
    pub actor_user_id: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Parameters to upsert a preset binding and append a new immutable revision row.
#[derive(Debug, Clone)]
pub struct SavePresetBindingParams {
    pub domain: PresetDomain,
    pub preset_id: String,
    pub preset_version: String,
    pub inheritance_mode: InheritanceMode,
    pub override_patch: Value,
    pub change_summary: Option<String>,
    pub actor_user_id: Option<Uuid>,
}

/// `PostgreSQL` preset repository.
pub struct PresetRepo;

impl PresetRepo {
    /// Returns all active domain bindings ordered alphabetically.
    pub async fn list_bindings(pool: &PgPool) -> Result<Vec<PresetBindingRow>, DbError> {
        let rows = sqlx::query_as::<_, PresetBindingRow>(
            r"
            SELECT domain, preset_id, preset_version, inheritance_mode,
                   override_patch, current_revision, updated_at
            FROM preset_bindings
            ORDER BY domain ASC
            ",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Fetches the active binding for `domain`.
    pub async fn get_binding(
        pool: &PgPool,
        domain: PresetDomain,
    ) -> Result<Option<PresetBindingRow>, DbError> {
        let row = sqlx::query_as::<_, PresetBindingRow>(
            r"
            SELECT domain, preset_id, preset_version, inheritance_mode,
                   override_patch, current_revision, updated_at
            FROM preset_bindings
            WHERE domain = $1
            ",
        )
        .bind(domain.as_str())
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Validates, evaluates, updates `preset_bindings`, and appends a new `preset_revisions` row
    /// inside an open transaction.
    pub async fn upsert_binding_tx(
        tx: &mut Transaction<'_, Postgres>,
        params: SavePresetBindingParams,
    ) -> Result<(PresetBindingRow, Value), DbError> {
        let spec = PresetBindingSpec {
            domain: params.domain,
            preset_id: params.preset_id.clone(),
            preset_version: params.preset_version.clone(),
            inheritance_mode: params.inheritance_mode,
            override_patch: params.override_patch.clone(),
        };
        let effective = evaluate_effective_config(&spec)?;

        let binding = sqlx::query_as::<_, PresetBindingRow>(
            r"
            INSERT INTO preset_bindings (
                domain, preset_id, preset_version, inheritance_mode,
                override_patch, current_revision, updated_at
            )
            VALUES ($1, $2, $3, $4, $5, 1, now())
            ON CONFLICT (domain) DO UPDATE SET
                preset_id = EXCLUDED.preset_id,
                preset_version = EXCLUDED.preset_version,
                inheritance_mode = EXCLUDED.inheritance_mode,
                override_patch = EXCLUDED.override_patch,
                current_revision = preset_bindings.current_revision + 1,
                updated_at = now()
            RETURNING domain, preset_id, preset_version, inheritance_mode,
                      override_patch, current_revision, updated_at
            ",
        )
        .bind(params.domain.as_str())
        .bind(&params.preset_id)
        .bind(&params.preset_version)
        .bind(params.inheritance_mode.as_str())
        .bind(&params.override_patch)
        .fetch_one(&mut **tx)
        .await?;

        sqlx::query(
            r"
            INSERT INTO preset_revisions (
                domain, revision_no, preset_id, preset_version, inheritance_mode,
                override_patch, effective_snapshot, change_summary, actor_user_id
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ",
        )
        .bind(params.domain.as_str())
        .bind(binding.current_revision)
        .bind(&binding.preset_id)
        .bind(&binding.preset_version)
        .bind(&binding.inheritance_mode)
        .bind(&binding.override_patch)
        .bind(&effective)
        .bind(params.change_summary.as_deref())
        .bind(params.actor_user_id)
        .execute(&mut **tx)
        .await?;

        Ok((binding, effective))
    }

    /// Saves a binding update inside a dedicated transaction.
    pub async fn save_binding(
        pool: &PgPool,
        params: SavePresetBindingParams,
    ) -> Result<(PresetBindingRow, Value), DbError> {
        let mut tx = pool.begin().await?;
        let out = Self::upsert_binding_tx(&mut tx, params).await?;
        tx.commit().await?;
        Ok(out)
    }

    /// Lists revision history for `domain`, newest revision first.
    pub async fn list_revisions(
        pool: &PgPool,
        domain: PresetDomain,
    ) -> Result<Vec<PresetRevisionRow>, DbError> {
        let rows = sqlx::query_as::<_, PresetRevisionRow>(
            r"
            SELECT domain, revision_no, preset_id, preset_version, inheritance_mode,
                   override_patch, effective_snapshot, change_summary, actor_user_id, created_at
            FROM preset_revisions
            WHERE domain = $1
            ORDER BY revision_no DESC
            ",
        )
        .bind(domain.as_str())
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Rolls back `domain` to `target_revision_no` by appending a new revision with that state.
    pub async fn rollback_to_revision(
        pool: &PgPool,
        domain: PresetDomain,
        target_revision_no: i32,
        actor_user_id: Option<Uuid>,
    ) -> Result<(PresetBindingRow, Value), DbError> {
        let mut tx = pool.begin().await?;

        let target = sqlx::query_as::<_, PresetRevisionRow>(
            r"
            SELECT domain, revision_no, preset_id, preset_version, inheritance_mode,
                   override_patch, effective_snapshot, change_summary, actor_user_id, created_at
            FROM preset_revisions
            WHERE domain = $1 AND revision_no = $2
            ",
        )
        .bind(domain.as_str())
        .bind(target_revision_no)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| {
            DbError::NotFound(format!(
                "未找到 {} 域的历史版本 v{target_revision_no}",
                domain.display_name()
            ))
        })?;

        let inheritance_mode = target.inheritance_mode.parse::<InheritanceMode>()?;
        let out = Self::upsert_binding_tx(
            &mut tx,
            SavePresetBindingParams {
                domain,
                preset_id: target.preset_id,
                preset_version: target.preset_version,
                inheritance_mode,
                override_patch: target.override_patch,
                change_summary: Some(format!("回滚至历史版本 v{target_revision_no}")),
                actor_user_id,
            },
        )
        .await?;

        tx.commit().await?;
        Ok(out)
    }
}
