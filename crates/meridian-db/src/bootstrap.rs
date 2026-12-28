//! Atomic first-run setup wizard bootstrap transaction (`DOC-01` §4.3 & `DOC-04`).

use meridian_core::{
    DerivedLibrarySpec, InheritanceMode, PresetDomain, SecretScope, SecretVault, TokenKind,
    UserRole, find_official_preset,
};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};
use time::OffsetDateTime;

use crate::error::DbError;
use crate::presets::{PresetBindingRow, PresetRepo, SavePresetBindingParams};
use crate::secrets::{SecretMetadata, SecretRepo};
use crate::storage_and_libraries::{
    LibraryRecord, NewStorageAccountParams, StorageAccountSummary, StorageAndLibraryRepo,
    create_library_from_spec_tx,
};
use crate::tokens::TokenRepo;
use crate::users::{NewUserParams, UserPublic, UserRepo};

const BOOTSTRAP_ADVISORY_LOCK_KEY: i64 = 7_765_827_368_736_578;

/// Optional 115 primary account credential payload submitted during bootstrap.
#[derive(Debug, Clone)]
pub struct BootstrapP115Input {
    pub display_name: String,
    pub p115_uid: Option<String>,
    pub p115_ssoent: Option<String>,
    pub secret_purpose: String,
    pub secret_plaintext: String,
}

/// Complete validated bootstrap payload accepted by [`bootstrap_instance`].
#[derive(Debug, Clone)]
pub struct BootstrapParams {
    pub admin_username: String,
    pub admin_password_hash: String,
    pub preset_selections: Vec<(PresetDomain, String, Value)>,
    pub p115_account: Option<BootstrapP115Input>,
    pub tmdb_api_key: Option<String>,
    pub libraries: Vec<DerivedLibrarySpec>,
    pub session_token_hash: [u8; 32],
    pub session_device_name: Option<String>,
    pub session_expires_at: Option<OffsetDateTime>,
}

/// Result returned after the atomic bootstrap transaction commits.
#[derive(Debug, Clone)]
pub struct BootstrapOutcome {
    pub admin_user: UserPublic,
    pub preset_bindings: Vec<PresetBindingRow>,
    pub storage_account: Option<StorageAccountSummary>,
    pub secret_records: Vec<SecretMetadata>,
    pub libraries: Vec<LibraryRecord>,
}

/// Atomically initializes Meridian on first launch:
/// 1. Acquires a transaction-scoped advisory lock and rejects already-initialized instances (`409`);
/// 2. Creates the `super_admin` user;
/// 3. Persists all 4 preset domains with initial `v1` revisions;
/// 4. Encrypts optional 115 credentials and `TMDb` API key into `secret_vault` via AES-256-GCM;
/// 5. Creates initial media libraries;
/// 6. Issues the initial `web_session` token so the admin enters the workspace immediately.
pub async fn bootstrap_instance(
    pool: &PgPool,
    vault: &SecretVault,
    params: BootstrapParams,
) -> Result<BootstrapOutcome, DbError> {
    let mut tx = pool.begin().await?;

    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(BOOTSTRAP_ADVISORY_LOCK_KEY)
        .execute(&mut *tx)
        .await?;

    let existing_users = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users")
        .fetch_one(&mut *tx)
        .await?;
    if existing_users > 0 {
        return Err(DbError::Conflict(
            "系统已完成初始化，请直接前往登录页".to_owned(),
        ));
    }

    let admin_record = UserRepo::create_tx(
        &mut tx,
        NewUserParams {
            username: &params.admin_username,
            password_hash: &params.admin_password_hash,
            role: UserRole::SuperAdmin,
            allowed_library_ids: &[],
            max_content_rating: None,
            max_concurrent_streams: 8,
            personal_p115_acct_id: None,
            playback_account_policy: "prefer",
            can_request: false,
        },
    )
    .await?;

    let preset_bindings =
        apply_initial_presets_tx(&mut tx, params.preset_selections, admin_record.id).await?;
    let (storage_account, secret_records) = store_initial_secrets_tx(
        &mut tx,
        vault,
        params.p115_account,
        params.tmdb_api_key.as_deref(),
    )
    .await?;
    let libraries = create_initial_libraries_tx(&mut tx, params.libraries).await?;

    let scopes = vec!["*".to_owned()];
    TokenRepo::create(
        &mut *tx,
        admin_record.id,
        TokenKind::WebSession,
        &params.session_token_hash,
        &scopes,
        params.session_device_name.as_deref(),
        params.session_expires_at,
    )
    .await?;

    tx.commit().await?;

    Ok(BootstrapOutcome {
        admin_user: admin_record.to_public(),
        preset_bindings,
        storage_account,
        secret_records,
        libraries,
    })
}

async fn apply_initial_presets_tx(
    tx: &mut Transaction<'_, Postgres>,
    selections: Vec<(PresetDomain, String, Value)>,
    actor_user_id: uuid::Uuid,
) -> Result<Vec<PresetBindingRow>, DbError> {
    let mut preset_bindings = Vec::with_capacity(selections.len());
    for (domain, preset_id, override_patch) in selections {
        let official = find_official_preset(&preset_id).ok_or_else(|| {
            DbError::Preset(meridian_core::PresetError::UnknownPresetId(
                preset_id.clone(),
            ))
        })?;
        let (binding, _) = PresetRepo::upsert_binding_tx(
            tx,
            SavePresetBindingParams {
                domain,
                preset_id: official.id.to_owned(),
                preset_version: official.version.to_owned(),
                inheritance_mode: InheritanceMode::Linked,
                override_patch,
                change_summary: Some("首次部署向导初始化应用预设".to_owned()),
                actor_user_id: Some(actor_user_id),
            },
        )
        .await?;
        preset_bindings.push(binding);
    }
    Ok(preset_bindings)
}

async fn store_initial_secrets_tx(
    tx: &mut Transaction<'_, Postgres>,
    vault: &SecretVault,
    p115_account: Option<BootstrapP115Input>,
    tmdb_api_key: Option<&str>,
) -> Result<(Option<StorageAccountSummary>, Vec<SecretMetadata>), DbError> {
    let mut secret_records = Vec::new();
    let storage_account = if let Some(p115) = p115_account {
        let secret_meta = SecretRepo::store_tx(
            tx,
            vault,
            SecretScope::StorageAccount,
            &p115.secret_purpose,
            p115.secret_plaintext.as_bytes(),
        )
        .await?;
        let secret_id = secret_meta.id;
        secret_records.push(secret_meta);

        let acct = StorageAndLibraryRepo::create_storage_account_tx(
            tx,
            NewStorageAccountParams {
                id: None,
                driver_type: "p115",
                display_name: &p115.display_name,
                account_role: "primary",
                p115_uid: p115.p115_uid.as_deref(),
                p115_ssoent: p115.p115_ssoent.as_deref(),
                secret_id: Some(secret_id),
                max_concurrency: 4,
            },
        )
        .await?;
        Some(acct)
    } else {
        None
    };

    if let Some(tmdb_key) = tmdb_api_key.map(str::trim).filter(|s| !s.is_empty()) {
        let secret_meta = SecretRepo::store_tx(
            tx,
            vault,
            SecretScope::System,
            "tmdb_api_key",
            tmdb_key.as_bytes(),
        )
        .await?;
        secret_records.push(secret_meta);
    }

    Ok((storage_account, secret_records))
}

async fn create_initial_libraries_tx(
    tx: &mut Transaction<'_, Postgres>,
    specs: Vec<DerivedLibrarySpec>,
) -> Result<Vec<LibraryRecord>, DbError> {
    let mut libraries = Vec::with_capacity(specs.len());
    for lib in specs {
        libraries.push(create_library_from_spec_tx(tx, &lib).await?);
    }
    Ok(libraries)
}
