//! Meridian configuration backup export, preview, and import (with optional passphrase encryption).

use std::collections::{HashMap, HashSet};
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use meridian_core::{
    InheritanceMode, PassphraseCiphertext, PresetDomain, SecretScope, decrypt_with_passphrase,
    encrypt_with_passphrase,
};
use meridian_db::{
    BackupCounts, BackupPluginRepoRow, BackupRecognitionRuleRow, BackupSettingRow,
    BackupSubscriptionRow, BackupWorkflowRow, ConfigBackupRepo, NewPluginInstanceParams,
    PluginMarketRepo, PluginRepo, PresetRepo, SavePresetBindingParams, SecretRepo,
    SystemSettingsRepo,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::cloud_drive;
use crate::plugin_market;
use crate::state::AppState;

pub const BACKUP_FORMAT: &str = "meridian-config-backup";
pub const BACKUP_SCHEMA_VERSION: u32 = 1;
const BACKUP_AAD: &[u8] = b"meridian-config-backup:v1";
const MIN_PASSPHRASE_CHARS: usize = 6;

/// Selectable backup categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupCategory {
    SystemSettings,
    StorageAccounts,
    Libraries,
    PresetsAndRules,
    Plugins,
    Workflows,
    Subscriptions,
}

impl BackupCategory {
    pub const ALL: [Self; 7] = [
        Self::SystemSettings,
        Self::StorageAccounts,
        Self::Libraries,
        Self::PresetsAndRules,
        Self::Plugins,
        Self::Workflows,
        Self::Subscriptions,
    ];
}

/// How an import reconciles items already present on the target instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportMode {
    /// Only add missing entries and keep existing ones intact.
    Merge,
    /// Update matching entries from the backup within selected categories (never deletes media).
    Overwrite,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ExportedSecret {
    pub purpose: String,
    pub value_b64: String,
}

impl fmt::Debug for ExportedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportedSecret")
            .field("purpose", &self.purpose)
            .field("value_b64", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupAccountRef {
    pub export_key: String,
    pub driver_type: String,
    pub p115_uid: Option<String>,
    pub display_name: String,
    #[serde(default)]
    pub plugin_instance_slug: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupStorageAccountEntry {
    pub export_key: String,
    pub driver_type: String,
    pub display_name: String,
    pub account_role: String,
    pub p115_uid: Option<String>,
    pub p115_ssoent: Option<String>,
    pub max_concurrency: i32,
    pub enabled: bool,
    pub daily_traffic_limit_bytes: Option<i64>,
    #[serde(default)]
    pub plugin_instance_slug: Option<String>,
    #[serde(default)]
    pub drive_workspace: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<ExportedSecret>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupLibraryEntry {
    pub name: String,
    pub media_kind: String,
    pub root_path: String,
    pub delivery_mode: String,
    pub cloud_action: String,
    pub local_artifacts: Value,
    pub pending_cid: Option<String>,
    pub target_root_cid: Option<String>,
    pub unrecognized_cid: Option<String>,
    #[serde(default)]
    pub storage_account_ref: Option<BackupAccountRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupPresetEntry {
    pub domain: String,
    pub preset_id: String,
    pub preset_version: String,
    pub inheritance_mode: String,
    pub override_patch: Value,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BackupPluginKvEntry {
    pub key: String,
    pub value_b64: String,
}

impl fmt::Debug for BackupPluginKvEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackupPluginKvEntry")
            .field("key", &self.key)
            .field("value_b64", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BackupPluginSecretEntry {
    pub name: String,
    pub value_b64: String,
}

impl fmt::Debug for BackupPluginSecretEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackupPluginSecretEntry")
            .field("name", &self.name)
            .field("value_b64", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupPluginInstanceEntry {
    pub plugin_id: String,
    pub instance_slug: String,
    pub display_name: String,
    pub priority: i32,
    pub config_json: Value,
    pub enabled: bool,
    #[serde(default)]
    pub kv_entries: Vec<BackupPluginKvEntry>,
    #[serde(default)]
    pub secrets: Vec<BackupPluginSecretEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BackupPayload {
    #[serde(default)]
    pub system_settings: Vec<BackupSettingRow>,
    #[serde(default)]
    pub system_secrets: Vec<ExportedSecret>,
    #[serde(default)]
    pub storage_accounts: Vec<BackupStorageAccountEntry>,
    #[serde(default)]
    pub libraries: Vec<BackupLibraryEntry>,
    #[serde(default)]
    pub presets: Vec<BackupPresetEntry>,
    #[serde(default)]
    pub recognition_rules: Vec<BackupRecognitionRuleRow>,
    #[serde(default)]
    pub plugin_repositories: Vec<BackupPluginRepoRow>,
    #[serde(default)]
    pub plugin_instances: Vec<BackupPluginInstanceEntry>,
    #[serde(default)]
    pub workflows: Vec<BackupWorkflowRow>,
    #[serde(default)]
    pub subscriptions: Vec<BackupSubscriptionRow>,
}

impl BackupPayload {
    fn secret_count(&self) -> usize {
        self.system_secrets.len()
            + self
                .storage_accounts
                .iter()
                .filter(|a| a.secret.is_some())
                .count()
            + self
                .plugin_instances
                .iter()
                .map(|p| p.secrets.len())
                .sum::<usize>()
    }

    fn present_categories(&self) -> Vec<BackupCategory> {
        let mut out = Vec::new();
        if !self.system_settings.is_empty() || !self.system_secrets.is_empty() {
            out.push(BackupCategory::SystemSettings);
        }
        if !self.storage_accounts.is_empty() {
            out.push(BackupCategory::StorageAccounts);
        }
        if !self.libraries.is_empty() {
            out.push(BackupCategory::Libraries);
        }
        if !self.presets.is_empty() || !self.recognition_rules.is_empty() {
            out.push(BackupCategory::PresetsAndRules);
        }
        if !self.plugin_repositories.is_empty() || !self.plugin_instances.is_empty() {
            out.push(BackupCategory::Plugins);
        }
        if !self.workflows.is_empty() {
            out.push(BackupCategory::Workflows);
        }
        if !self.subscriptions.is_empty() {
            out.push(BackupCategory::Subscriptions);
        }
        out
    }
}

/// Top-level JSON file format written by export and accepted by preview/import.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupEnvelope {
    pub format: String,
    pub schema_version: u32,
    pub meridian_version: String,
    pub exported_at: String,
    pub categories: Vec<BackupCategory>,
    pub includes_secrets: bool,
    pub encrypted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cipher: Option<PassphraseCiphertext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<BackupPayload>,
}

/// Request body for `POST /api/v1/system/config-backup/export`.
#[derive(Deserialize)]
pub struct ExportRequest {
    pub categories: Vec<BackupCategory>,
    #[serde(default)]
    pub include_secrets: bool,
    #[serde(default)]
    pub passphrase: Option<String>,
}

impl fmt::Debug for ExportRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportRequest")
            .field("categories", &self.categories)
            .field("include_secrets", &self.include_secrets)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Request body for `POST /api/v1/system/config-backup/preview`.
#[derive(Deserialize)]
pub struct PreviewRequest {
    pub backup: Value,
    #[serde(default)]
    pub passphrase: Option<String>,
}

/// Category-level backup vs local comparison returned by preview.
#[derive(Debug, Clone, Serialize)]
pub struct CategoryPreviewItem {
    pub category: BackupCategory,
    pub backup_count: usize,
    pub existing_count: usize,
    pub conflict_count: usize,
    pub secret_count: usize,
}

/// Plugin required by the backup but not currently installed locally.
#[derive(Debug, Clone, Serialize)]
pub struct MissingPluginInfo {
    pub plugin_id: String,
    pub display_name: String,
}

/// Response payload for `POST /api/v1/system/config-backup/preview`.
#[derive(Debug, Clone, Serialize)]
pub struct PreviewResponse {
    pub locked: bool,
    pub encrypted: bool,
    pub meridian_version: String,
    pub exported_at: String,
    pub includes_secrets: bool,
    pub secret_count: usize,
    pub categories: Vec<CategoryPreviewItem>,
    pub missing_plugins: Vec<MissingPluginInfo>,
}

/// Request body for `POST /api/v1/system/config-backup/import`.
#[derive(Deserialize)]
pub struct ImportRequest {
    pub backup: Value,
    #[serde(default)]
    pub passphrase: Option<String>,
    pub mode: ImportMode,
    pub categories: Vec<BackupCategory>,
    #[serde(default = "default_true")]
    pub include_secrets: bool,
    #[serde(default)]
    pub install_missing_plugins: bool,
}

fn default_true() -> bool {
    true
}

/// Counters returned after executing an import.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportReport {
    pub inserted: usize,
    pub updated: usize,
    pub skipped: usize,
    pub secrets_restored: usize,
    pub plugins_installed: Vec<String>,
    pub warnings: Vec<String>,
}

/// Current instance summary counts for the export dialog.
pub async fn summary(state: &AppState) -> Result<BackupCounts, String> {
    ConfigBackupRepo::counts(state.db.pool())
        .await
        .map_err(|e| e.to_string())
}

fn parse_and_validate_envelope(raw: &Value) -> Result<BackupEnvelope, String> {
    let env: BackupEnvelope =
        serde_json::from_value(raw.clone()).map_err(|e| format!("备份文件格式无效：{e}"))?;
    if env.format != BACKUP_FORMAT {
        return Err("这不是有效的 Meridian 配置备份文件".to_owned());
    }
    if env.schema_version != BACKUP_SCHEMA_VERSION {
        return Err(format!("不支持的备份格式版本：{}", env.schema_version));
    }
    Ok(env)
}

fn unlock_payload(env: &BackupEnvelope, passphrase: Option<&str>) -> Result<BackupPayload, String> {
    if !env.encrypted {
        return env
            .payload
            .clone()
            .ok_or_else(|| "备份文件缺少配置内容".to_owned());
    }
    let cipher = env
        .cipher
        .as_ref()
        .ok_or_else(|| "加密备份文件缺少密文数据".to_owned())?;
    let pass = passphrase
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "此备份已加密，请输入备份密码".to_owned())?;
    let plain = decrypt_with_passphrase(pass, BACKUP_AAD, cipher)
        .map_err(|_| "备份密码不正确或文件已损坏".to_owned())?;
    serde_json::from_slice(plain.as_bytes()).map_err(|e| format!("解密后的备份内容损坏：{e}"))
}

fn validate_passphrase(passphrase: Option<&str>) -> Result<Option<String>, String> {
    let trimmed = passphrase.map(str::trim).filter(|s| !s.is_empty());
    if let Some(p) = trimmed
        && p.chars().count() < MIN_PASSPHRASE_CHARS
    {
        return Err(format!("备份密码至少需要 {MIN_PASSPHRASE_CHARS} 个字符"));
    }
    Ok(trimmed.map(str::to_owned))
}

#[allow(clippy::too_many_arguments)]
fn account_natural_match(
    existing_driver: &str,
    existing_uid: Option<&str>,
    existing_name: &str,
    existing_drive_slug: Option<&str>,
    driver_type: &str,
    p115_uid: Option<&str>,
    display_name: &str,
    plugin_instance_slug: Option<&str>,
) -> bool {
    if let Some(slug) = plugin_instance_slug {
        return existing_drive_slug == Some(slug);
    }
    if existing_driver != driver_type {
        return false;
    }
    if let (Some(u1), Some(u2)) = (existing_uid, p115_uid)
        && !u1.is_empty()
        && !u2.is_empty()
    {
        return u1 == u2;
    }
    existing_name == display_name
}

/// Builds an exportable backup envelope (plain or Argon2id + AES-256-GCM encrypted).
#[allow(clippy::too_many_lines)]
pub async fn export_backup(
    state: &AppState,
    req: &ExportRequest,
) -> Result<BackupEnvelope, String> {
    let selected: HashSet<BackupCategory> = req.categories.iter().copied().collect();
    if selected.is_empty() {
        return Err("请至少勾选一个要导出的配置分类".to_owned());
    }
    let passphrase = validate_passphrase(req.passphrase.as_deref())?;
    let pool = state.db.pool();

    let mut payload = BackupPayload::default();

    let all_instances = PluginRepo::list_instances(pool)
        .await
        .map_err(|e| e.to_string())?;
    let slug_by_instance_id: HashMap<Uuid, String> = all_instances
        .iter()
        .map(|i| (i.id, i.instance_slug.clone()))
        .collect();

    let all_secrets = if req.include_secrets {
        SecretRepo::list_metadata(pool)
            .await
            .map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };

    if selected.contains(&BackupCategory::SystemSettings) {
        payload.system_settings = ConfigBackupRepo::list_settings(pool)
            .await
            .map_err(|e| e.to_string())?;
        if req.include_secrets {
            for meta in all_secrets
                .iter()
                .filter(|m| m.owner_scope == SecretScope::System.as_str())
            {
                if let Ok((purpose, plain)) =
                    SecretRepo::get_decrypted_with_purpose(pool, &state.vault, meta.id).await
                {
                    payload.system_secrets.push(ExportedSecret {
                        purpose,
                        value_b64: BASE64.encode(plain.as_bytes()),
                    });
                }
            }
        }
    }

    let raw_accounts = if selected.contains(&BackupCategory::StorageAccounts)
        || selected.contains(&BackupCategory::Libraries)
    {
        ConfigBackupRepo::list_storage_accounts(pool)
            .await
            .map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };

    if selected.contains(&BackupCategory::StorageAccounts) {
        for acct in &raw_accounts {
            let secret = if req.include_secrets
                && let Some(sid) = acct.secret_id
            {
                match SecretRepo::get_decrypted_with_purpose(pool, &state.vault, sid).await {
                    Ok((purpose, plain)) => Some(ExportedSecret {
                        purpose,
                        value_b64: BASE64.encode(plain.as_bytes()),
                    }),
                    Err(_) => None,
                }
            } else {
                None
            };
            payload.storage_accounts.push(BackupStorageAccountEntry {
                export_key: acct.id.to_string(),
                driver_type: acct.driver_type.clone(),
                display_name: acct.display_name.clone(),
                account_role: acct.account_role.clone(),
                p115_uid: acct.p115_uid.clone(),
                p115_ssoent: acct.p115_ssoent.clone(),
                max_concurrency: acct.max_concurrency,
                enabled: acct.enabled,
                daily_traffic_limit_bytes: acct.daily_traffic_limit_bytes,
                plugin_instance_slug: acct
                    .drive_instance_id
                    .and_then(|id| slug_by_instance_id.get(&id).cloned()),
                drive_workspace: acct.drive_workspace.clone(),
                secret,
            });
        }
    }

    if selected.contains(&BackupCategory::Libraries) {
        let libs = ConfigBackupRepo::list_libraries(pool)
            .await
            .map_err(|e| e.to_string())?;
        for lib in libs {
            let storage_account_ref = lib.storage_account_id.and_then(|aid| {
                raw_accounts
                    .iter()
                    .find(|a| a.id == aid)
                    .map(|a| BackupAccountRef {
                        export_key: a.id.to_string(),
                        driver_type: a.driver_type.clone(),
                        p115_uid: a.p115_uid.clone(),
                        display_name: a.display_name.clone(),
                        plugin_instance_slug: a
                            .drive_instance_id
                            .and_then(|id| slug_by_instance_id.get(&id).cloned()),
                    })
            });
            payload.libraries.push(BackupLibraryEntry {
                name: lib.name,
                media_kind: lib.media_kind,
                root_path: lib.root_path,
                delivery_mode: lib.delivery_mode,
                cloud_action: lib.cloud_action,
                local_artifacts: lib.local_artifacts,
                pending_cid: lib.pending_cid,
                target_root_cid: lib.target_root_cid,
                unrecognized_cid: lib.unrecognized_cid,
                storage_account_ref,
            });
        }
    }

    if selected.contains(&BackupCategory::PresetsAndRules) {
        let bindings = PresetRepo::list_bindings(pool)
            .await
            .map_err(|e| e.to_string())?;
        payload.presets = bindings
            .into_iter()
            .map(|b| BackupPresetEntry {
                domain: b.domain,
                preset_id: b.preset_id,
                preset_version: b.preset_version,
                inheritance_mode: b.inheritance_mode,
                override_patch: b.override_patch,
            })
            .collect();
        payload.recognition_rules = ConfigBackupRepo::list_recognition_rules(pool)
            .await
            .map_err(|e| e.to_string())?;
    }

    if selected.contains(&BackupCategory::Plugins) {
        payload.plugin_repositories = ConfigBackupRepo::list_plugin_repositories(pool)
            .await
            .map_err(|e| e.to_string())?;
        let all_kv = ConfigBackupRepo::list_plugin_kv(pool)
            .await
            .map_err(|e| e.to_string())?;
        for inst in &all_instances {
            let kv_entries = all_kv
                .iter()
                .filter(|k| k.instance_id == inst.id)
                .map(|k| BackupPluginKvEntry {
                    key: k.kv_key.clone(),
                    value_b64: BASE64.encode(&k.kv_value),
                })
                .collect();
            let mut secrets = Vec::new();
            if req.include_secrets {
                let prefix = format!("plugin:{}:", inst.id);
                for meta in all_secrets
                    .iter()
                    .filter(|m| m.owner_scope == SecretScope::PluginInstance.as_str())
                {
                    if let Some(name) = meta.purpose.strip_prefix(&prefix)
                        && let Ok((_, plain)) =
                            SecretRepo::get_decrypted_with_purpose(pool, &state.vault, meta.id)
                                .await
                    {
                        secrets.push(BackupPluginSecretEntry {
                            name: name.to_owned(),
                            value_b64: BASE64.encode(plain.as_bytes()),
                        });
                    }
                }
            }
            payload.plugin_instances.push(BackupPluginInstanceEntry {
                plugin_id: inst.plugin_id.clone(),
                instance_slug: inst.instance_slug.clone(),
                display_name: inst.display_name.clone(),
                priority: inst.priority,
                config_json: inst.config_json.clone(),
                enabled: inst.enabled,
                kv_entries,
                secrets,
            });
        }
    }

    if selected.contains(&BackupCategory::Workflows) {
        payload.workflows = ConfigBackupRepo::list_workflows(pool)
            .await
            .map_err(|e| e.to_string())?;
    }

    if selected.contains(&BackupCategory::Subscriptions) {
        payload.subscriptions = ConfigBackupRepo::list_subscriptions(pool)
            .await
            .map_err(|e| e.to_string())?;
    }

    let exported_at = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_default();
    let includes_secrets = req.include_secrets && payload.secret_count() > 0;
    let categories: Vec<BackupCategory> = BackupCategory::ALL
        .into_iter()
        .filter(|c| selected.contains(c))
        .collect();

    if let Some(pass) = passphrase {
        let plain_bytes =
            serde_json::to_vec(&payload).map_err(|e| format!("序列化备份内容失败：{e}"))?;
        let cipher =
            encrypt_with_passphrase(&pass, BACKUP_AAD, &plain_bytes).map_err(|e| e.to_string())?;
        Ok(BackupEnvelope {
            format: BACKUP_FORMAT.to_owned(),
            schema_version: BACKUP_SCHEMA_VERSION,
            meridian_version: crate::update::current_version().to_owned(),
            exported_at,
            categories,
            includes_secrets,
            encrypted: true,
            cipher: Some(cipher),
            payload: None,
        })
    } else {
        Ok(BackupEnvelope {
            format: BACKUP_FORMAT.to_owned(),
            schema_version: BACKUP_SCHEMA_VERSION,
            meridian_version: crate::update::current_version().to_owned(),
            exported_at,
            categories,
            includes_secrets,
            encrypted: false,
            cipher: None,
            payload: Some(payload),
        })
    }
}

/// Inspects a backup file and reports conflicts and missing plugins before applying.
#[allow(clippy::too_many_lines)]
pub async fn preview_backup(
    state: &AppState,
    req: &PreviewRequest,
) -> Result<PreviewResponse, String> {
    let env = parse_and_validate_envelope(&req.backup)?;
    if env.encrypted
        && req
            .passphrase
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
    {
        return Ok(PreviewResponse {
            locked: true,
            encrypted: true,
            meridian_version: env.meridian_version,
            exported_at: env.exported_at,
            includes_secrets: env.includes_secrets,
            secret_count: 0,
            categories: Vec::new(),
            missing_plugins: Vec::new(),
        });
    }

    let payload = unlock_payload(&env, req.passphrase.as_deref())?;
    let pool = state.db.pool();

    let cur_settings = ConfigBackupRepo::list_settings(pool)
        .await
        .map_err(|e| e.to_string())?;
    let cur_setting_keys: HashSet<&str> = cur_settings.iter().map(|s| s.key.as_str()).collect();

    let cur_instances = PluginRepo::list_instances(pool)
        .await
        .map_err(|e| e.to_string())?;
    let cur_slug_by_id: HashMap<Uuid, &str> = cur_instances
        .iter()
        .map(|i| (i.id, i.instance_slug.as_str()))
        .collect();
    let cur_inst_slugs: HashSet<&str> = cur_instances
        .iter()
        .map(|i| i.instance_slug.as_str())
        .collect();

    let cur_packages = PluginRepo::list_packages(pool)
        .await
        .map_err(|e| e.to_string())?;
    let installed_plugin_ids: HashSet<&str> =
        cur_packages.iter().map(|p| p.plugin_id.as_str()).collect();

    let cur_accounts = ConfigBackupRepo::list_storage_accounts(pool)
        .await
        .map_err(|e| e.to_string())?;
    let cur_libs = ConfigBackupRepo::list_libraries(pool)
        .await
        .map_err(|e| e.to_string())?;
    let cur_presets = PresetRepo::list_bindings(pool)
        .await
        .map_err(|e| e.to_string())?;
    let cur_rules = ConfigBackupRepo::list_recognition_rules(pool)
        .await
        .map_err(|e| e.to_string())?;
    let cur_repos = ConfigBackupRepo::list_plugin_repositories(pool)
        .await
        .map_err(|e| e.to_string())?;
    let cur_workflows = ConfigBackupRepo::list_workflows(pool)
        .await
        .map_err(|e| e.to_string())?;
    let cur_subs = ConfigBackupRepo::list_subscriptions(pool)
        .await
        .map_err(|e| e.to_string())?;

    let present: HashSet<BackupCategory> = payload.present_categories().into_iter().collect();
    let mut categories = Vec::new();
    for cat in BackupCategory::ALL {
        if !env.categories.contains(&cat) && !present.contains(&cat) {
            continue;
        }
        let item = match cat {
            BackupCategory::SystemSettings => CategoryPreviewItem {
                category: cat,
                backup_count: payload.system_settings.len(),
                existing_count: cur_settings.len(),
                conflict_count: payload
                    .system_settings
                    .iter()
                    .filter(|s| cur_setting_keys.contains(s.key.as_str()))
                    .count(),
                secret_count: payload.system_secrets.len(),
            },
            BackupCategory::StorageAccounts => CategoryPreviewItem {
                category: cat,
                backup_count: payload.storage_accounts.len(),
                existing_count: cur_accounts.len(),
                conflict_count: payload
                    .storage_accounts
                    .iter()
                    .filter(|a| {
                        cur_accounts.iter().any(|c| {
                            account_natural_match(
                                &c.driver_type,
                                c.p115_uid.as_deref(),
                                &c.display_name,
                                c.drive_instance_id
                                    .and_then(|id| cur_slug_by_id.get(&id).copied()),
                                &a.driver_type,
                                a.p115_uid.as_deref(),
                                &a.display_name,
                                a.plugin_instance_slug.as_deref(),
                            )
                        })
                    })
                    .count(),
                secret_count: payload
                    .storage_accounts
                    .iter()
                    .filter(|a| a.secret.is_some())
                    .count(),
            },
            BackupCategory::Libraries => CategoryPreviewItem {
                category: cat,
                backup_count: payload.libraries.len(),
                existing_count: cur_libs.len(),
                conflict_count: payload
                    .libraries
                    .iter()
                    .filter(|l| {
                        cur_libs
                            .iter()
                            .any(|c| c.name == l.name && c.media_kind == l.media_kind)
                    })
                    .count(),
                secret_count: 0,
            },
            BackupCategory::PresetsAndRules => {
                let preset_conflicts = payload
                    .presets
                    .iter()
                    .filter(|p| cur_presets.iter().any(|c| c.domain == p.domain))
                    .count();
                let rule_conflicts = payload
                    .recognition_rules
                    .iter()
                    .filter(|r| {
                        cur_rules.iter().any(|c| {
                            c.name == r.name
                                && c.rule_stage == r.rule_stage
                                && c.pattern == r.pattern
                        })
                    })
                    .count();
                CategoryPreviewItem {
                    category: cat,
                    backup_count: payload.presets.len() + payload.recognition_rules.len(),
                    existing_count: cur_presets.len() + cur_rules.len(),
                    conflict_count: preset_conflicts + rule_conflicts,
                    secret_count: 0,
                }
            }
            BackupCategory::Plugins => {
                let repo_conflicts = payload
                    .plugin_repositories
                    .iter()
                    .filter(|r| cur_repos.iter().any(|c| c.index_url == r.index_url))
                    .count();
                let inst_conflicts = payload
                    .plugin_instances
                    .iter()
                    .filter(|i| cur_inst_slugs.contains(i.instance_slug.as_str()))
                    .count();
                CategoryPreviewItem {
                    category: cat,
                    backup_count: payload.plugin_repositories.len()
                        + payload.plugin_instances.len(),
                    existing_count: cur_repos.len() + cur_instances.len(),
                    conflict_count: repo_conflicts + inst_conflicts,
                    secret_count: payload
                        .plugin_instances
                        .iter()
                        .map(|p| p.secrets.len())
                        .sum(),
                }
            }
            BackupCategory::Workflows => CategoryPreviewItem {
                category: cat,
                backup_count: payload.workflows.len(),
                existing_count: cur_workflows.len(),
                conflict_count: payload
                    .workflows
                    .iter()
                    .filter(|w| {
                        cur_workflows.iter().any(|c| match (&w.slug, &c.slug) {
                            (Some(a), Some(b)) => a == b,
                            (None, None) => w.name == c.name,
                            _ => false,
                        })
                    })
                    .count(),
                secret_count: 0,
            },
            BackupCategory::Subscriptions => CategoryPreviewItem {
                category: cat,
                backup_count: payload.subscriptions.len(),
                existing_count: cur_subs.len(),
                conflict_count: payload
                    .subscriptions
                    .iter()
                    .filter(|s| {
                        cur_subs.iter().any(|c| {
                            c.media_source == s.media_source
                                && c.media_external_id == s.media_external_id
                                && c.media_kind == s.media_kind
                                && c.target_season == s.target_season
                        })
                    })
                    .count(),
                secret_count: 0,
            },
        };
        categories.push(item);
    }

    let mut seen_missing = HashSet::new();
    let missing_plugins = payload
        .plugin_instances
        .iter()
        .filter(|p| {
            !installed_plugin_ids.contains(p.plugin_id.as_str())
                && seen_missing.insert(p.plugin_id.as_str())
        })
        .map(|p| MissingPluginInfo {
            plugin_id: p.plugin_id.clone(),
            display_name: p.display_name.clone(),
        })
        .collect();

    Ok(PreviewResponse {
        locked: false,
        encrypted: env.encrypted,
        meridian_version: env.meridian_version,
        exported_at: env.exported_at,
        includes_secrets: env.includes_secrets,
        secret_count: payload.secret_count(),
        categories,
        missing_plugins,
    })
}

/// Applies selected categories of a backup in dependency order.
#[allow(clippy::too_many_lines)]
pub async fn import_backup(
    state: &AppState,
    actor_user_id: Uuid,
    req: &ImportRequest,
) -> Result<ImportReport, String> {
    let env = parse_and_validate_envelope(&req.backup)?;
    let payload = unlock_payload(&env, req.passphrase.as_deref())?;
    let selected: HashSet<BackupCategory> = req.categories.iter().copied().collect();
    if selected.is_empty() {
        return Err("请至少勾选一个要导入的配置分类".to_owned());
    }
    let overwrite = req.mode == ImportMode::Overwrite;
    let pool = state.db.pool();
    let mut report = ImportReport::default();
    let mut slug_to_new_inst_id: HashMap<String, Uuid> = HashMap::new();

    // 1. System settings + system secrets
    let mut touched_proxy = false;
    if selected.contains(&BackupCategory::SystemSettings) {
        let existing_keys: HashSet<String> = ConfigBackupRepo::list_settings(pool)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|s| s.key)
            .collect();
        for s in &payload.system_settings {
            let exists = existing_keys.contains(&s.key);
            if exists && !overwrite {
                report.skipped += 1;
                continue;
            }
            SystemSettingsRepo::upsert_json(pool, &s.key, &s.value, Some(actor_user_id))
                .await
                .map_err(|e| e.to_string())?;
            if s.key == "network_proxy" {
                touched_proxy = true;
            }
            if exists {
                report.updated += 1;
            } else {
                report.inserted += 1;
            }
        }
        if req.include_secrets {
            for sec in &payload.system_secrets {
                let exists = SecretRepo::has_scoped_secret(pool, SecretScope::System, &sec.purpose)
                    .await
                    .map_err(|e| e.to_string())?;
                if exists && !overwrite {
                    continue;
                }
                let Ok(bytes) = BASE64.decode(sec.value_b64.trim()) else {
                    report
                        .warnings
                        .push(format!("系统凭据 {} 解码失败，已跳过", sec.purpose));
                    continue;
                };
                SecretRepo::upsert_scoped_secret(
                    pool,
                    &state.vault,
                    SecretScope::System,
                    &sec.purpose,
                    &bytes,
                )
                .await
                .map_err(|e| e.to_string())?;
                if sec.purpose == "network_proxy_password" {
                    touched_proxy = true;
                }
                report.secrets_restored += 1;
            }
        }
    }

    if touched_proxy && let Err(err) = crate::routes::network::apply_stored_proxy(state).await {
        report
            .warnings
            .push(format!("出网代理设置已写入，但应用失败：{err}"));
    }

    // 2. Plugin repositories, optional auto-install, plugin instances, KV, and secrets
    if selected.contains(&BackupCategory::Plugins) {
        let mut added_repo = false;
        for repo in &payload.plugin_repositories {
            match ConfigBackupRepo::upsert_plugin_repository(pool, repo, overwrite)
                .await
                .map_err(|e| e.to_string())?
            {
                Some(true) => {
                    report.inserted += 1;
                    added_repo = true;
                }
                Some(false) => report.updated += 1,
                None => report.skipped += 1,
            }
        }

        if req.install_missing_plugins {
            let repos = PluginMarketRepo::list_repositories(pool)
                .await
                .map_err(|e| e.to_string())?;
            if added_repo || repos.iter().any(|r| r.enabled && r.index_json.is_none()) {
                for repo in repos.iter().filter(|r| r.enabled) {
                    if let Err(err) = plugin_market::sync_repository(pool, repo).await {
                        report
                            .warnings
                            .push(format!("同步插件仓库「{}」失败：{err}", repo.name));
                    }
                }
            }
            let packages = PluginRepo::list_packages(pool)
                .await
                .map_err(|e| e.to_string())?;
            let mut installed_ids: HashSet<String> =
                packages.into_iter().map(|p| p.plugin_id).collect();
            let market_items = plugin_market::list_market(pool).await.unwrap_or_default();

            let mut wanted: Vec<String> = Vec::new();
            for inst in &payload.plugin_instances {
                if !installed_ids.contains(&inst.plugin_id) && !wanted.contains(&inst.plugin_id) {
                    wanted.push(inst.plugin_id.clone());
                }
            }
            for plugin_id in wanted {
                let Some(item) = market_items
                    .iter()
                    .find(|m| m.entry.id == plugin_id && m.incompatible.is_none())
                else {
                    continue;
                };
                match plugin_market::install(&state.plugin_runtime, item.repository_id, &plugin_id)
                    .await
                {
                    Ok(_) => {
                        installed_ids.insert(plugin_id.clone());
                        report.plugins_installed.push(plugin_id);
                    }
                    Err(err) => {
                        report
                            .warnings
                            .push(format!("自动安装插件 {plugin_id} 失败：{err}"));
                    }
                }
            }
        }

        let packages = PluginRepo::list_packages(pool)
            .await
            .map_err(|e| e.to_string())?;
        let mut current_instances = PluginRepo::list_instances(pool)
            .await
            .map_err(|e| e.to_string())?;
        let mut claimed_inst_ids: HashSet<Uuid> = HashSet::new();
        for entry in &payload.plugin_instances {
            let Some(pkg) = packages.iter().find(|p| p.plugin_id == entry.plugin_id) else {
                report.warnings.push(format!(
                    "插件 {}（{}）尚未安装，已跳过其配置",
                    entry.display_name, entry.plugin_id
                ));
                report.skipped += 1;
                continue;
            };
            let single_only = pkg.runtime == "builtin"
                || pkg
                    .manifest
                    .pointer("/plugin/allow_clone")
                    .and_then(Value::as_bool)
                    == Some(false);
            let just_installed = report.plugins_installed.contains(&entry.plugin_id);

            let matched_inst = current_instances
                .iter()
                .find(|i| i.instance_slug == entry.instance_slug)
                .map(|i| (i.id, i.enabled, true))
                .or_else(|| {
                    (single_only || just_installed)
                        .then(|| {
                            current_instances
                                .iter()
                                .find(|i| {
                                    i.plugin_id == entry.plugin_id
                                        && !claimed_inst_ids.contains(&i.id)
                                })
                                .map(|i| (i.id, i.enabled, false))
                        })
                        .flatten()
                });

            let (target_inst_id, allow_child_write) =
                if let Some((existing_id, existing_enabled, exact_slug)) = matched_inst {
                    let should_update =
                        overwrite || (!exact_slug && (just_installed || !existing_enabled));
                    if should_update {
                        ConfigBackupRepo::update_plugin_instance_fields(
                            pool,
                            existing_id,
                            &entry.display_name,
                            entry.priority,
                            &entry.config_json,
                            entry.enabled,
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                        report.updated += 1;
                    } else {
                        report.skipped += 1;
                    }
                    (existing_id, overwrite || (!exact_slug && just_installed))
                } else {
                    let created = PluginRepo::create_instance(
                        pool,
                        NewPluginInstanceParams {
                            package_id: pkg.id,
                            instance_slug: &entry.instance_slug,
                            display_name: &entry.display_name,
                            priority: entry.priority,
                            config_json: &entry.config_json,
                            enabled: entry.enabled,
                        },
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                    let id = created.id;
                    current_instances.push(created);
                    report.inserted += 1;
                    (id, true)
                };

            claimed_inst_ids.insert(target_inst_id);
            slug_to_new_inst_id.insert(entry.instance_slug.clone(), target_inst_id);

            for kv in &entry.kv_entries {
                if let Ok(bytes) = BASE64.decode(kv.value_b64.trim()) {
                    let exists = PluginRepo::kv_get(pool, target_inst_id, &kv.key)
                        .await
                        .ok()
                        .flatten()
                        .is_some();
                    if !exists || allow_child_write {
                        let _ = PluginRepo::kv_set(pool, target_inst_id, &kv.key, &bytes).await;
                    }
                }
            }
            if req.include_secrets {
                for sec in &entry.secrets {
                    let purpose = format!("plugin:{target_inst_id}:{}", sec.name);
                    let exists =
                        SecretRepo::has_scoped_secret(pool, SecretScope::PluginInstance, &purpose)
                            .await
                            .unwrap_or(false);
                    if exists && !allow_child_write {
                        continue;
                    }
                    let Ok(bytes) = BASE64.decode(sec.value_b64.trim()) else {
                        continue;
                    };
                    SecretRepo::upsert_scoped_secret(
                        pool,
                        &state.vault,
                        SecretScope::PluginInstance,
                        &purpose,
                        &bytes,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                    report.secrets_restored += 1;
                }
            }
        }
        state.plugin_runtime.invalidate_instances_cache();
        cloud_drive::sync_drives_logged(state).await;
        state.invalidate_active_theme();
    }

    // 3. Storage accounts & cloud drive workspaces (track old export_key -> new account UUID)
    let mut account_id_map: HashMap<String, Uuid> = HashMap::new();
    let cur_instances = PluginRepo::list_instances(pool)
        .await
        .map_err(|e| e.to_string())?;
    let slug_by_inst: HashMap<Uuid, String> = cur_instances
        .iter()
        .map(|i| (i.id, i.instance_slug.clone()))
        .collect();
    let cur_accounts = ConfigBackupRepo::list_storage_accounts(pool)
        .await
        .map_err(|e| e.to_string())?;

    if selected.contains(&BackupCategory::StorageAccounts) {
        for acct in &payload.storage_accounts {
            let mapped_drive_inst = acct
                .plugin_instance_slug
                .as_deref()
                .and_then(|slug| slug_to_new_inst_id.get(slug).copied());
            let matched = cur_accounts.iter().find(|c| {
                if let Some(inst_id) = mapped_drive_inst {
                    return c.drive_instance_id == Some(inst_id);
                }
                account_natural_match(
                    &c.driver_type,
                    c.p115_uid.as_deref(),
                    &c.display_name,
                    c.drive_instance_id
                        .and_then(|id| slug_by_inst.get(&id).map(String::as_str)),
                    &acct.driver_type,
                    acct.p115_uid.as_deref(),
                    &acct.display_name,
                    acct.plugin_instance_slug.as_deref(),
                )
            });

            let new_secret_id = if req.include_secrets
                && let Some(sec) = &acct.secret
            {
                let should_write = match matched {
                    Some(existing) => overwrite || existing.secret_id.is_none(),
                    None => true,
                };
                if should_write {
                    if let Ok(bytes) = BASE64.decode(sec.value_b64.trim()) {
                        let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
                        let meta = SecretRepo::store_tx(
                            &mut tx,
                            &state.vault,
                            SecretScope::StorageAccount,
                            &sec.purpose,
                            &bytes,
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                        tx.commit().await.map_err(|e| e.to_string())?;
                        report.secrets_restored += 1;
                        Some(meta.id)
                    } else {
                        report.warnings.push(format!(
                            "账号「{}」的凭据解码失败，已跳过",
                            acct.display_name
                        ));
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

            let target_id = if let Some(existing) = matched {
                if overwrite {
                    ConfigBackupRepo::update_storage_account(
                        pool,
                        existing.id,
                        &acct.display_name,
                        &acct.account_role,
                        acct.p115_uid.as_deref(),
                        acct.p115_ssoent.as_deref(),
                        new_secret_id,
                        acct.max_concurrency,
                        acct.enabled,
                        acct.daily_traffic_limit_bytes,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                    report.updated += 1;
                } else {
                    if let Some(sid) = new_secret_id {
                        ConfigBackupRepo::set_storage_account_secret_if_missing(
                            pool,
                            existing.id,
                            sid,
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    }
                    report.skipped += 1;
                }
                existing.id
            } else if acct.plugin_instance_slug.is_some() {
                report.warnings.push(format!(
                    "插件网盘账号「{}」对应的插件实例尚未启用，请先安装并启用插件",
                    acct.display_name
                ));
                report.skipped += 1;
                continue;
            } else {
                let id = ConfigBackupRepo::insert_storage_account(
                    pool,
                    &acct.driver_type,
                    &acct.display_name,
                    &acct.account_role,
                    acct.p115_uid.as_deref(),
                    acct.p115_ssoent.as_deref(),
                    new_secret_id,
                    acct.max_concurrency,
                    acct.enabled,
                    acct.daily_traffic_limit_bytes,
                )
                .await
                .map_err(|e| e.to_string())?;
                report.inserted += 1;
                id
            };

            if let Some(ws) = &acct.drive_workspace
                && acct.plugin_instance_slug.is_some()
            {
                let _ = ConfigBackupRepo::set_cloud_drive_workspace(pool, target_id, ws, overwrite)
                    .await;
            }
            account_id_map.insert(acct.export_key.clone(), target_id);
        }
    }

    // 4. Libraries (never delete existing rows; remap storage_account_id when possible)
    if selected.contains(&BackupCategory::Libraries) {
        let refreshed_accounts = ConfigBackupRepo::list_storage_accounts(pool)
            .await
            .map_err(|e| e.to_string())?;
        for lib in &payload.libraries {
            let mapped_acct = lib.storage_account_ref.as_ref().and_then(|r| {
                account_id_map.get(&r.export_key).copied().or_else(|| {
                    let mapped_drive_inst = r
                        .plugin_instance_slug
                        .as_deref()
                        .and_then(|slug| slug_to_new_inst_id.get(slug).copied());
                    refreshed_accounts
                        .iter()
                        .find(|c| {
                            if let Some(inst_id) = mapped_drive_inst {
                                return c.drive_instance_id == Some(inst_id);
                            }
                            account_natural_match(
                                &c.driver_type,
                                c.p115_uid.as_deref(),
                                &c.display_name,
                                c.drive_instance_id
                                    .and_then(|id| slug_by_inst.get(&id).map(String::as_str)),
                                &r.driver_type,
                                r.p115_uid.as_deref(),
                                &r.display_name,
                                r.plugin_instance_slug.as_deref(),
                            )
                        })
                        .map(|c| c.id)
                })
            });
            match ConfigBackupRepo::upsert_library(
                pool,
                &lib.name,
                &lib.media_kind,
                &lib.root_path,
                &lib.delivery_mode,
                &lib.cloud_action,
                &lib.local_artifacts,
                lib.pending_cid.as_deref(),
                lib.target_root_cid.as_deref(),
                lib.unrecognized_cid.as_deref(),
                mapped_acct,
                overwrite,
            )
            .await
            .map_err(|e| e.to_string())?
            {
                Some(true) => report.inserted += 1,
                Some(false) => report.updated += 1,
                None => report.skipped += 1,
            }
        }
    }

    // 5. Presets and custom recognition rules
    if selected.contains(&BackupCategory::PresetsAndRules) {
        let existing_domains: HashSet<String> = PresetRepo::list_bindings(pool)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|b| b.domain)
            .collect();
        for p in &payload.presets {
            let exists = existing_domains.contains(&p.domain);
            if exists && !overwrite {
                report.skipped += 1;
                continue;
            }
            let (Ok(domain), Ok(mode)) = (
                p.domain.parse::<PresetDomain>(),
                p.inheritance_mode.parse::<InheritanceMode>(),
            ) else {
                report
                    .warnings
                    .push(format!("预设域 {} 无法识别，已跳过", p.domain));
                continue;
            };
            let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
            PresetRepo::upsert_binding_tx(
                &mut tx,
                SavePresetBindingParams {
                    domain,
                    preset_id: p.preset_id.clone(),
                    preset_version: p.preset_version.clone(),
                    inheritance_mode: mode,
                    override_patch: p.override_patch.clone(),
                    change_summary: Some("从配置备份导入".to_owned()),
                    actor_user_id: Some(actor_user_id),
                },
            )
            .await
            .map_err(|e| e.to_string())?;
            tx.commit().await.map_err(|e| e.to_string())?;
            if exists {
                report.updated += 1;
            } else {
                report.inserted += 1;
            }
        }

        if overwrite && !payload.recognition_rules.is_empty() {
            let count =
                ConfigBackupRepo::replace_recognition_rules(pool, &payload.recognition_rules)
                    .await
                    .map_err(|e| e.to_string())?;
            report.updated += count;
        } else {
            let (ins, skip) =
                ConfigBackupRepo::merge_recognition_rules(pool, &payload.recognition_rules)
                    .await
                    .map_err(|e| e.to_string())?;
            report.inserted += ins;
            report.skipped += skip;
        }
    }

    // 6. Workflows
    if selected.contains(&BackupCategory::Workflows) {
        for wf in &payload.workflows {
            match ConfigBackupRepo::upsert_workflow(pool, wf, overwrite)
                .await
                .map_err(|e| e.to_string())?
            {
                Some(true) => report.inserted += 1,
                Some(false) => report.updated += 1,
                None => report.skipped += 1,
            }
        }
    }

    // 7. Subscriptions
    if selected.contains(&BackupCategory::Subscriptions) {
        for sub in &payload.subscriptions {
            match ConfigBackupRepo::upsert_subscription(pool, actor_user_id, sub, overwrite)
                .await
                .map_err(|e| e.to_string())?
            {
                Some(true) => report.inserted += 1,
                Some(false) => report.updated += 1,
                None => report.skipped += 1,
            }
        }
    }

    state.event_bus.publish_admin(
        "plugin.status.changed",
        json!({ "action": "config_imported" }),
    );
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_encrypted_roundtrip_and_redacted_debug() {
        let payload = BackupPayload {
            system_settings: vec![BackupSettingRow {
                key: "branding".to_owned(),
                value: json!({ "cinema_name": "测试影院" }),
            }],
            system_secrets: vec![ExportedSecret {
                purpose: "tmdb_api_key".to_owned(),
                value_b64: BASE64.encode(b"demo-key-value"),
            }],
            ..Default::default()
        };
        let raw_bytes = serde_json::to_vec(&payload).unwrap();
        let cipher = encrypt_with_passphrase("backup-secret-pw", BACKUP_AAD, &raw_bytes).unwrap();
        let env = BackupEnvelope {
            format: BACKUP_FORMAT.to_owned(),
            schema_version: BACKUP_SCHEMA_VERSION,
            meridian_version: "0.7.11".to_owned(),
            exported_at: "2026-12-22T12:00:00Z".to_owned(),
            categories: vec![BackupCategory::SystemSettings],
            includes_secrets: true,
            encrypted: true,
            cipher: Some(cipher),
            payload: None,
        };
        let env_json = serde_json::to_value(&env).unwrap();
        let parsed = parse_and_validate_envelope(&env_json).unwrap();
        assert!(parsed.encrypted);
        assert!(unlock_payload(&parsed, None).is_err());
        assert!(unlock_payload(&parsed, Some("wrong-pw")).is_err());

        let unlocked = unlock_payload(&parsed, Some("backup-secret-pw")).unwrap();
        assert_eq!(unlocked.system_settings.len(), 1);
        assert_eq!(unlocked.system_secrets.len(), 1);
        let debug_text = format!("{:?}", unlocked.system_secrets[0]);
        assert!(!debug_text.contains(&unlocked.system_secrets[0].value_b64));
        assert!(debug_text.contains("[REDACTED]"));
    }

    #[test]
    fn rejects_invalid_format_and_short_passphrase() {
        assert!(parse_and_validate_envelope(&json!({ "format": "other" })).is_err());
        assert!(
            parse_and_validate_envelope(&json!({
                "format": BACKUP_FORMAT,
                "schema_version": 99,
                "meridian_version": "1.0.0",
                "exported_at": "2026-12-22T00:00:00Z",
                "categories": [],
                "includes_secrets": false,
                "encrypted": false,
            }))
            .is_err()
        );
        assert!(validate_passphrase(Some("12345")).is_err());
        assert_eq!(validate_passphrase(Some("   ")).unwrap(), None);
        assert_eq!(
            validate_passphrase(Some("abcdef")).unwrap().as_deref(),
            Some("abcdef")
        );
    }

    #[test]
    fn natural_match_prefers_plugin_slug_then_uid_then_name() {
        assert!(account_natural_match(
            "plugin:old-id",
            None,
            "旧名字",
            Some("quark-1"),
            "plugin:new-id",
            None,
            "新名字",
            Some("quark-1"),
        ));
        assert!(account_natural_match(
            "p115",
            Some("12345"),
            "主号",
            None,
            "p115",
            Some("12345"),
            "主号改名",
            None,
        ));
        assert!(!account_natural_match(
            "p115",
            Some("12345"),
            "主号",
            None,
            "p115",
            Some("67890"),
            "主号",
            None,
        ));
    }
}
