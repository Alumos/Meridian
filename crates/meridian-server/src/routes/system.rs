//! System health check and authenticated workspace overview endpoints.

use axum::Json;
use axum::extract::{Query, State};
use meridian_core::{
    CLOUD_WORKSPACE_SETTINGS_KEY, CacheMode, CloudWorkspaceConfig, PresetDomain,
    StoragePathsConfig, UserRole, evaluate_effective_config, find_official_preset,
    normalize_strm_base_url,
};
use meridian_db::{
    CloudDriveRepo, DRIVE_HANDLE_START, LibraryRecord, PgPool, PluginInstanceRecord, PluginRepo,
    PresetRepo, SecretMetadata, SecretRepo, StorageAccountSummary, StorageAndLibraryRepo,
    SystemSettingsRepo, UserRepo,
};
use meridian_plugin_sdk::PluginCapability;
use meridian_storage::{FsEntry, LocalRootInfo, P115FsService};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth_middleware::{AdminUser, AuthUser};
use crate::diag_logs::{
    AppLogEntry, DiagLogFilter, EmbyTraceEntry, clear_all, query_app_logs, query_emby_traces,
};
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;

const STORAGE_PATHS_KEY: &str = "storage_paths";
pub const BRANDING_SETTINGS_KEY: &str = "branding";
pub const DEFAULT_CINEMA_NAME: &str = "Meridian 影院";
pub const DEFAULT_EMBY_SERVER_NAME: &str = "Meridian";
const MAX_BRANDING_NAME_CHARS: usize = 64;

fn default_cinema_name() -> String {
    DEFAULT_CINEMA_NAME.to_owned()
}

fn default_emby_server_name() -> String {
    DEFAULT_EMBY_SERVER_NAME.to_owned()
}

/// Customizable display names for the Web Cinema header and Emby protocol responses.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrandingSettings {
    #[serde(default = "default_cinema_name")]
    pub cinema_name: String,
    #[serde(default = "default_emby_server_name")]
    pub emby_server_name: String,
}

impl Default for BrandingSettings {
    fn default() -> Self {
        Self {
            cinema_name: default_cinema_name(),
            emby_server_name: default_emby_server_name(),
        }
    }
}

impl BrandingSettings {
    /// Trims surrounding whitespace and falls back to defaults for blank values.
    #[must_use]
    pub fn normalize(self) -> Self {
        let pick = |raw: String, fallback: &str| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                fallback.to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        Self {
            cinema_name: pick(self.cinema_name, DEFAULT_CINEMA_NAME),
            emby_server_name: pick(self.emby_server_name, DEFAULT_EMBY_SERVER_NAME),
        }
    }

    /// Rejects control characters and overly long names before persisting.
    pub fn validate(&self) -> Result<(), &'static str> {
        for (value, label) in [
            (self.cinema_name.trim(), "Web 影院名称"),
            (self.emby_server_name.trim(), "Emby 服务器名称"),
        ] {
            if value.chars().count() > MAX_BRANDING_NAME_CHARS {
                return Err(match label {
                    "Web 影院名称" => "Web 影院名称不能超过 64 个字符",
                    _ => "Emby 服务器名称不能超过 64 个字符",
                });
            }
            if value.chars().any(char::is_control) {
                return Err("名称不能包含控制字符");
            }
        }
        Ok(())
    }
}

pub(crate) async fn load_branding(pool: &PgPool) -> BrandingSettings {
    SystemSettingsRepo::get_typed_or_default::<BrandingSettings>(pool, BRANDING_SETTINGS_KEY)
        .await
        .unwrap_or_default()
        .normalize()
}

/// `GET /api/v1/settings/branding` returns display names for Web Cinema and Emby.
pub async fn get_branding_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
) -> ApiSuccess<BrandingSettings> {
    ApiSuccess::ok(load_branding(state.db.pool()).await, request_id)
}

/// `PUT /api/v1/settings/branding` validates and saves Web Cinema and Emby display names.
pub async fn update_branding_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    Json(payload): Json<BrandingSettings>,
) -> Result<ApiSuccess<BrandingSettings>, ApiError> {
    payload
        .validate()
        .map_err(|msg| ApiError::bad_request("INVALID_BRANDING_SETTINGS", msg, &request_id))?;
    let saved = payload.normalize();
    let value = serde_json::to_value(&saved).map_err(|err| {
        tracing::error!(request_id, error = %err, "failed to serialize branding settings");
        ApiError::internal(&request_id)
    })?;
    SystemSettingsRepo::upsert_json(
        state.db.pool(),
        BRANDING_SETTINGS_KEY,
        &value,
        Some(admin.0.user_id),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(saved, request_id))
}

/// Response payload returned by `GET/PUT /api/v1/settings/storage-paths`.
#[derive(Serialize)]
pub struct StoragePathsResponse {
    pub config: StoragePathsConfig,
    pub local_roots: Vec<LocalRootInfo>,
}

/// Lightweight health payload returned by `/healthz`.
#[derive(Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub service: &'static str,
}

/// Public system diagnostics & initialization state returned by `GET /api/v1/system/health`.
#[derive(Serialize)]
pub struct SystemHealthData {
    pub status: &'static str,
    pub service: &'static str,
    pub version: &'static str,
    /// Different after every start, so that a page can tell when a restart is done.
    pub boot_id: Uuid,
    pub database_ok: bool,
    pub cache_mode: CacheMode,
    pub valkey_connected: bool,
    pub initialized: bool,
}

/// Redacted preset binding summary shown in the dashboard overview.
#[derive(Serialize)]
pub struct OverviewPresetItem {
    pub domain: PresetDomain,
    pub domain_label: &'static str,
    pub preset_id: String,
    pub preset_title: String,
    pub preset_version: String,
    pub inheritance_mode: String,
    pub current_revision: i32,
    pub effective_config: serde_json::Value,
    pub override_patch: serde_json::Value,
}

/// Authenticated system overview returned by `GET /api/v1/system/overview`.
#[derive(Serialize)]
pub struct SystemOverviewData {
    pub service: &'static str,
    pub version: &'static str,
    pub cache_mode: CacheMode,
    pub valkey_connected: bool,
    pub database_ok: bool,
    pub vault_active: bool,
    pub vault_key_version: i16,
    pub user: OverviewUserInfo,
    pub secrets: Vec<OverviewSecret>,
    pub storage_accounts: Vec<StorageAccountSummary>,
    pub libraries: Vec<LibraryRecord>,
    /// Size of all media files in the libraries.
    pub media_bytes: i64,
    pub presets: Vec<OverviewPresetItem>,
}

/// Minimal user info included in overview responses.
#[derive(Serialize)]
pub struct OverviewUserInfo {
    pub id: uuid::Uuid,
    pub username: String,
    pub role: UserRole,
    pub role_label: &'static str,
}

/// `GET /healthz` probe for container orchestrators.
pub async fn healthz() -> axum::Json<HealthResponse> {
    axum::Json(HealthResponse {
        status: "ok",
        service: "meridian",
    })
}

/// `GET /api/v1/system/health` public system & initialization check.
pub async fn system_health(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
) -> Result<ApiSuccess<SystemHealthData>, ApiError> {
    let db_ok = state.db.ping().await.is_ok();
    let initialized = if db_ok {
        UserRepo::count(state.db.pool()).await.unwrap_or(0) > 0
    } else {
        false
    };

    let cache_mode = state.cache.effective_mode().await;
    let valkey_connected = state.cache.is_connected().await;

    Ok(ApiSuccess::ok(
        SystemHealthData {
            status: if db_ok { "ok" } else { "degraded" },
            service: "meridian",
            version: crate::update::current_version(),
            boot_id: crate::shutdown::boot_id(),
            database_ok: db_ok,
            cache_mode,
            valkey_connected,
            initialized,
        },
        request_id,
    ))
}

/// Query of `GET /api/v1/system/update`.
#[derive(Deserialize)]
pub struct UpdateCheckQuery {
    #[serde(default)]
    pub force: bool,
}

/// `GET /api/v1/system/update` compares this build with the newest published image.
pub async fn check_update(
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    axum::extract::Query(q): axum::extract::Query<UpdateCheckQuery>,
) -> Result<ApiSuccess<crate::update::UpdateStatus>, ApiError> {
    Ok(ApiSuccess::ok(
        crate::update::check(q.force).await,
        request_id,
    ))
}

/// `GET /api/v1/system/update/notes`: what the available update, or the running version, changes.
pub async fn update_notes(
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> ApiSuccess<Vec<crate::update::ReleaseNotes>> {
    ApiSuccess::ok(crate::update::notes().await, request_id)
}

/// `POST /api/v1/system/update` asks the `updater` service to pull and recreate this container.
pub async fn apply_update(
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<serde_json::Value>, ApiError> {
    crate::update::apply()
        .await
        .map_err(|msg| ApiError::conflict("UPDATE_UNAVAILABLE", msg, &request_id))?;
    Ok(ApiSuccess::ok(
        serde_json::json!({ "started": true, "from": crate::update::current_version() }),
        request_id,
    ))
}

/// `POST /api/v1/system/restart` ends the process so that its container starts again. Unfinished
/// jobs wait in the task center for a decision.
pub async fn restart(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<serde_json::Value>, ApiError> {
    if !crate::shutdown::can_restart() {
        return Err(ApiError::conflict(
            "RESTART_UNAVAILABLE",
            "当前不是在容器中运行，请手动重启服务",
            &request_id,
        ));
    }
    tracing::info!("restart requested from the web console");
    state.shutdown.restart();
    Ok(ApiSuccess::ok(
        serde_json::json!({ "started": true }),
        request_id,
    ))
}

/// One vault entry, named after what it belongs to.
#[derive(Debug, Serialize)]
pub struct OverviewSecret {
    pub id: Uuid,
    pub group: SecretGroup,
    /// The plugin, 115 account or feature using it.
    pub owner: String,
    /// The setting it was filled into.
    pub item: String,
}

/// What a credential is for, in the order the groups are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretGroup {
    Drive,
    Search,
    Media,
    Notify,
    Other,
}

impl SecretGroup {
    /// By the first capability that says what the plugin is for.
    fn of_plugin(inst: &PluginInstanceRecord) -> Self {
        inst.capabilities
            .iter()
            .find_map(|c| match c.parse().ok()? {
                PluginCapability::CloudDrive | PluginCapability::StorageDriver => Some(Self::Drive),
                PluginCapability::Search
                | PluginCapability::Downloader
                | PluginCapability::Browse => Some(Self::Search),
                PluginCapability::Metadata
                | PluginCapability::Naming
                | PluginCapability::SubtitleDanmaku
                | PluginCapability::SubtitleTranslate
                | PluginCapability::MediaBadges => Some(Self::Media),
                PluginCapability::Notifier => Some(Self::Notify),
                PluginCapability::Task | PluginCapability::EventHook | PluginCapability::Theme => {
                    None
                }
            })
            .unwrap_or(Self::Other)
    }
}

/// Label of the plugin setting that fills the secret `name`, or of a value the plugin obtained
/// by itself.
fn plugin_secret_label(inst: &PluginInstanceRecord, name: &str) -> String {
    let field = inst.manifest["sdui"]["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|section| section["fields"].as_array())
        .flatten()
        .find(|f| f["vault_secret"].as_str().or_else(|| f["key"].as_str()) == Some(name))
        .and_then(|f| f["label"].as_str())
        .or_else(|| inst.manifest["secret_labels"][name].as_str());
    match (field, name) {
        (Some(label), _) => label,
        (None, "access_token") => "访问令牌（自动获取）",
        (None, "refresh_token") => "刷新令牌（自动获取）",
        (None, "oauth_state") => "授权校验码（自动生成）",
        (None, "telegram_token") => "Telegram 令牌（已移交机器人）",
        (None, other) => other,
    }
    .to_owned()
}

fn describe_secret(
    secret: &SecretMetadata,
    accounts: &[StorageAccountSummary],
    plugins: &[PluginInstanceRecord],
) -> OverviewSecret {
    let plugin = secret
        .purpose
        .strip_prefix("plugin:")
        .and_then(|rest| rest.split_once(':'));
    let (group, owner, item) = if let Some((instance, name)) = plugin {
        plugins
            .iter()
            .find(|i| instance.parse() == Ok(i.id))
            .map_or_else(
                || {
                    (
                        SecretGroup::Other,
                        "已移除的插件".to_owned(),
                        name.to_owned(),
                    )
                },
                |i| {
                    (
                        SecretGroup::of_plugin(i),
                        i.display_name.clone(),
                        plugin_secret_label(i, name),
                    )
                },
            )
    } else {
        let account = || {
            accounts
                .iter()
                .find(|a| a.secret_id == Some(secret.id))
                .map_or_else(|| "115 账号".to_owned(), |a| a.display_name.clone())
        };
        let (group, owner, item) = match secret.purpose.as_str() {
            "p115_cookie" => (SecretGroup::Drive, account(), "115 Cookie"),
            "p115_openapi_token" => (SecretGroup::Drive, account(), "115 OpenAPI 令牌"),
            "tmdb_api_key" => (SecretGroup::Media, "TMDb".to_owned(), "API Key"),
            "mdblist_api_key" => (SecretGroup::Media, "MDBList".to_owned(), "API Key"),
            "ai_recognition_api_key" => (SecretGroup::Media, "AI 大模型".to_owned(), "API Key"),
            "network_proxy_password" => (SecretGroup::Other, "出网代理".to_owned(), "密码"),
            other => (SecretGroup::Other, "系统".to_owned(), other),
        };
        (group, owner, item.to_owned())
    };
    OverviewSecret {
        id: secret.id,
        group,
        owner,
        item,
    }
}

/// `GET /api/v1/system/usage` live CPU, memory and disk usage.
pub async fn system_usage(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> ApiSuccess<crate::usage::SystemUsage> {
    ApiSuccess::ok(state.usage.read(&state).await, request_id)
}

/// `GET /api/v1/system/now-playing` who plays what right now.
pub async fn now_playing(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<Vec<crate::now_playing::NowPlayingRow>>, ApiError> {
    let rows = crate::now_playing::snapshot(&state)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(rows, request_id))
}

/// `GET /api/v1/system/overview` redacted Bento dashboard state.
pub async fn system_overview(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
) -> Result<ApiSuccess<SystemOverviewData>, ApiError> {
    let pool = state.db.pool();
    let secrets = SecretRepo::list_metadata(pool)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let storage_accounts = StorageAndLibraryRepo::list_storage_accounts(pool)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let plugins = PluginRepo::list_instances(pool)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let mut secrets: Vec<OverviewSecret> = secrets
        .iter()
        .map(|s| describe_secret(s, &storage_accounts, &plugins))
        .collect();
    secrets.sort_by(|a, b| (a.group, &a.owner, &a.item).cmp(&(b.group, &b.owner, &b.item)));
    let libraries = StorageAndLibraryRepo::list_libraries(pool)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let media_bytes = StorageAndLibraryRepo::media_bytes(pool)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let bindings = PresetRepo::list_bindings(pool)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let mut presets = Vec::with_capacity(bindings.len());
    for row in bindings {
        let spec = row
            .to_spec()
            .map_err(|err| ApiError::from_db(&err, &request_id))?;
        let effective = evaluate_effective_config(&spec)
            .map_err(|err| ApiError::from_preset(&err, &request_id))?;
        let title = find_official_preset(&row.preset_id)
            .map_or_else(|| row.preset_id.clone(), |p| p.title.to_owned());
        presets.push(OverviewPresetItem {
            domain: spec.domain,
            domain_label: spec.domain.display_name(),
            preset_id: row.preset_id,
            preset_title: title,
            preset_version: row.preset_version,
            inheritance_mode: row.inheritance_mode,
            current_revision: row.current_revision,
            effective_config: effective,
            override_patch: row.override_patch,
        });
    }

    let cache_mode = state.cache.effective_mode().await;
    let valkey_connected = state.cache.is_connected().await;

    Ok(ApiSuccess::ok(
        SystemOverviewData {
            service: "meridian",
            version: crate::update::current_version(),
            cache_mode,
            valkey_connected,
            database_ok: true,
            vault_active: true,
            vault_key_version: state.vault.key_version(),
            user: OverviewUserInfo {
                id: auth.user_id,
                username: auth.username,
                role: auth.role,
                role_label: auth.role.display_label(),
            },
            secrets,
            storage_accounts,
            libraries,
            media_bytes,
            presets,
        },
        request_id,
    ))
}

/// `GET /api/v1/settings/storage-paths` returns SSD/HDD storage path settings and mounted roots.
pub async fn get_storage_paths(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
) -> Result<ApiSuccess<StoragePathsResponse>, ApiError> {
    let config = state
        .media_pipeline
        .load_storage_paths()
        .await
        .map_err(|err| ApiError::from_media(&err, &request_id))?;

    Ok(ApiSuccess::ok(
        StoragePathsResponse {
            config,
            local_roots: state.local_fs.list_roots(),
        },
        request_id,
    ))
}

/// `PUT /api/v1/settings/storage-paths` validates sandbox containment and persists SSD/HDD paths.
pub async fn update_storage_paths(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    Json(mut payload): Json<StoragePathsConfig>,
) -> Result<ApiSuccess<StoragePathsResponse>, ApiError> {
    let cache_dir = state
        .local_fs
        .ensure_dir_in_sandbox(&payload.cache_images_dir)
        .map_err(|err| ApiError::from_storage(&err, &request_id))?;
    let media_dir = state
        .local_fs
        .ensure_dir_in_sandbox(&payload.local_media_dir)
        .map_err(|err| ApiError::from_storage(&err, &request_id))?;

    let strm_trimmed = payload.strm_root_dir.trim().to_owned();
    let strm_dir = if payload.external_export_enabled || !strm_trimmed.is_empty() {
        state
            .local_fs
            .ensure_dir_in_sandbox(&strm_trimmed)
            .map_err(|err| ApiError::from_storage(&err, &request_id))?
            .display()
            .to_string()
    } else {
        StoragePathsConfig::default_for_roots(&state.config.local_roots).strm_root_dir
    };

    payload.cache_images_dir = cache_dir.display().to_string();
    payload.local_media_dir = media_dir.display().to_string();
    payload.strm_root_dir = strm_dir;
    payload.strm_base_url = normalize_strm_base_url(&payload.strm_base_url)
        .map_err(|msg| ApiError::bad_request("INVALID_STRM_BASE_URL", msg, &request_id))?;

    let value = serde_json::to_value(&payload).map_err(|err| {
        tracing::error!(request_id, error = %err, "failed to serialize storage paths config");
        ApiError::internal(&request_id)
    })?;
    SystemSettingsRepo::upsert_json(
        state.db.pool(),
        STORAGE_PATHS_KEY,
        &value,
        Some(admin.0.user_id),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    state.media_pipeline.invalidate_storage_paths_cache().await;

    Ok(ApiSuccess::ok(
        StoragePathsResponse {
            config: payload,
            local_roots: state.local_fs.list_roots(),
        },
        request_id,
    ))
}

/// Optional request body for `POST /api/v1/settings/cloud-workspace/bootstrap`.
#[derive(Debug, Default, Deserialize)]
pub struct BootstrapCloudWorkspaceRequest {
    pub account_id: Option<Uuid>,
    pub pending_name: Option<String>,
    pub library_root_name: Option<String>,
    pub unrecognized_name: Option<String>,
    #[serde(default = "default_move_unrecognized")]
    pub move_unrecognized_on_organize: bool,
}

const fn default_move_unrecognized() -> bool {
    true
}

#[derive(Debug, Default, Deserialize)]
pub struct CloudWorkspaceQuery {
    /// A plugin drive has folders of its own; without it, or for a 115 account, the global ones.
    pub account_id: Option<Uuid>,
}

/// `GET /api/v1/settings/cloud-workspace` returns global `115` default workspace folders, or
/// those of the plugin drive `account_id`.
pub async fn get_cloud_workspace(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    Query(query): Query<CloudWorkspaceQuery>,
) -> Result<ApiSuccess<CloudWorkspaceConfig>, ApiError> {
    let drive = drive_workspace(&state, query.account_id, &request_id).await?;
    let is_drive = drive.is_some();
    let stored = match drive {
        Some(own) => own,
        None => SystemSettingsRepo::get_json(state.db.pool(), CLOUD_WORKSPACE_SETTINGS_KEY)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?,
    };

    let mut cfg = stored
        .and_then(|val| serde_json::from_value::<CloudWorkspaceConfig>(val).ok())
        .unwrap_or_default();
    cfg.normalize();
    cfg.account_uid = cfg
        .account_uid
        .filter(|_| auth.role == UserRole::SuperAdmin);
    if is_drive {
        cfg.account_id = query.account_id;
    }

    Ok(ApiSuccess::ok(cfg, request_id))
}

/// `PUT /api/v1/settings/cloud-workspace` validates non-root CIDs and saves global `115` defaults.
pub async fn update_cloud_workspace(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    Json(mut payload): Json<CloudWorkspaceConfig>,
) -> Result<ApiSuccess<CloudWorkspaceConfig>, ApiError> {
    payload.normalize();
    payload.account_uid = None;
    let accounts = StorageAndLibraryRepo::list_storage_accounts(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    if payload
        .account_id
        .is_some_and(|id| !accounts.iter().any(|a| a.id == id))
    {
        return Err(ApiError::bad_request(
            "WORKSPACE_ACCOUNT_REMOVED",
            "这个工作账号已被删除，请重新选择工作账号",
            &request_id,
        ));
    }
    validate_cloud_workspace_cid(
        payload.pending_cid.as_deref(),
        "默认待整理目录",
        &request_id,
    )?;
    validate_cloud_workspace_cid(
        payload.library_root_cid.as_deref(),
        "整理后媒体库根目录",
        &request_id,
    )?;
    validate_cloud_workspace_cid(
        payload.unrecognized_cid.as_deref(),
        "未识别目录",
        &request_id,
    )?;

    persist_cloud_workspace(&state, admin.0.user_id, &payload, &request_id).await?;
    Ok(ApiSuccess::ok(payload, request_id))
}

/// `POST /api/v1/settings/cloud-workspace/bootstrap` creates/reuses recommended three folders under `115` root.
pub async fn bootstrap_cloud_workspace(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    body: Option<Json<BootstrapCloudWorkspaceRequest>>,
) -> Result<ApiSuccess<CloudWorkspaceConfig>, ApiError> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let accounts = StorageAndLibraryRepo::list_storage_accounts(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let account = req
        .account_id
        .and_then(|id| accounts.iter().find(|a| a.id == id && a.enabled))
        .or_else(|| {
            accounts
                .iter()
                .find(|a| a.enabled && a.driver_type == "p115" && a.account_role == "primary")
        })
        .or_else(|| {
            accounts
                .iter()
                .find(|a| a.enabled && a.driver_type == "p115")
        })
        .ok_or_else(|| {
            ApiError::bad_request(
                "NO_115_ACCOUNT",
                "尚未连接可用的 115 存储账号，请先在「网盘号池管理」扫码绑定",
                &request_id,
            )
        })?;

    let p115_fs = state.p115_fs();
    let pending_name = req
        .pending_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Meridian待整理");
    let library_name = req
        .library_root_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Meridian媒体库");
    let unrecognized_name = req
        .unrecognized_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Meridian未识别");

    let root_listing = p115_fs
        .list_dir(account.id, Some("0"), 1, 200, true, None)
        .await
        .map_err(|err| ApiError::from_storage(&err, &request_id))?;

    let (pending_cid, pending_path) = ensure_root_folder(
        &p115_fs,
        account.id,
        &root_listing.items,
        pending_name,
        &request_id,
    )
    .await?;
    let (library_cid, library_path) = ensure_root_folder(
        &p115_fs,
        account.id,
        &root_listing.items,
        library_name,
        &request_id,
    )
    .await?;
    let (unrec_cid, unrec_path) = ensure_root_folder(
        &p115_fs,
        account.id,
        &root_listing.items,
        unrecognized_name,
        &request_id,
    )
    .await?;

    let cfg = CloudWorkspaceConfig {
        account_id: Some(account.id),
        account_uid: None,
        pending_cid: Some(pending_cid),
        pending_path: Some(pending_path),
        library_root_cid: Some(library_cid),
        library_root_path: Some(library_path),
        unrecognized_cid: Some(unrec_cid),
        unrecognized_path: Some(unrec_path),
        move_unrecognized_on_organize: req.move_unrecognized_on_organize,
    };

    persist_cloud_workspace(&state, admin.0.user_id, &cfg, &request_id).await?;
    Ok(ApiSuccess::ok(cfg, request_id))
}

fn validate_cloud_workspace_cid(
    raw: Option<&str>,
    label: &str,
    request_id: &str,
) -> Result<(), ApiError> {
    if let Some(value) = raw {
        let trimmed = value.trim();
        let parsed = trimmed.parse::<u64>().unwrap_or(0);
        if parsed == 0 {
            return Err(ApiError::bad_request(
                "INVALID_CLOUD_CID",
                format!("安全护栏：{label} 禁止设为网盘根目录（cid=0）或无效目录 ID"),
                request_id,
            ));
        }
    }
    Ok(())
}

async fn ensure_root_folder(
    p115_fs: &P115FsService,
    account_id: Uuid,
    existing: &[FsEntry],
    folder_name: &str,
    request_id: &str,
) -> Result<(String, String), ApiError> {
    let label = |entry: &FsEntry| {
        let in_drive = entry
            .id
            .parse::<u64>()
            .is_ok_and(|id| id >= DRIVE_HANDLE_START);
        let root = if in_drive {
            "网盘根目录"
        } else {
            "115 网盘根目录"
        };
        format!("{root} / {}", entry.name)
    };
    if let Some(found) = existing
        .iter()
        .find(|entry| entry.is_dir && entry.name.trim() == folder_name)
    {
        return Ok((found.id.clone(), label(found)));
    }

    let created = p115_fs
        .mkdir(account_id, "0", folder_name)
        .await
        .map_err(|err| ApiError::from_storage(&err, request_id))?;
    let path = label(&created);
    Ok((created.id, path))
}

/// The stored folders of the plugin drive `account_id`; `None` when it is not a plugin drive.
async fn drive_workspace(
    state: &AppState,
    account_id: Option<Uuid>,
    request_id: &str,
) -> Result<Option<Option<serde_json::Value>>, ApiError> {
    let Some(account_id) = account_id else {
        return Ok(None);
    };
    CloudDriveRepo::workspace(state.db.pool(), account_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))
}

async fn persist_cloud_workspace(
    state: &AppState,
    user_id: Uuid,
    cfg: &CloudWorkspaceConfig,
    request_id: &str,
) -> Result<(), ApiError> {
    let value = serde_json::to_value(cfg).map_err(|err| {
        tracing::error!(request_id, error = %err, "failed to serialize cloud workspace config");
        ApiError::internal(request_id)
    })?;
    if let Some(account_id) = cfg.account_id
        && drive_workspace(state, Some(account_id), request_id)
            .await?
            .is_some()
    {
        return CloudDriveRepo::set_workspace(state.db.pool(), account_id, &value)
            .await
            .map_err(|err| ApiError::from_db(&err, request_id));
    }
    let before = SystemSettingsRepo::get_typed_or_default::<CloudWorkspaceConfig>(
        state.db.pool(),
        CLOUD_WORKSPACE_SETTINGS_KEY,
    )
    .await
    .map_err(|err| ApiError::from_db(&err, request_id))?;
    SystemSettingsRepo::upsert_json(
        state.db.pool(),
        CLOUD_WORKSPACE_SETTINGS_KEY,
        &value,
        Some(user_id),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, request_id))?;
    // Files of a removed account are looked for in the default folders.
    if (&before.account_id, &before.library_root_cid) != (&cfg.account_id, &cfg.library_root_cid) {
        crate::account_relink::queue_if_lost(state).await;
    }
    Ok(())
}

/// Query parameters for `GET /api/v1/system/logs`.
#[derive(Debug, Deserialize)]
pub struct SystemLogsQuery {
    /// `"all"` (default), `"emby"`, or `"app"`.
    pub channel: Option<String>,
    /// Maximum records per channel (`1..=500`, default `100`).
    pub limit: Option<usize>,
    /// Return only entries with `seq > since_seq`.
    pub since_seq: Option<u64>,
    /// Emby HTTP status filter: `"error"`, `"4xx"`, `"5xx"`, `"2xx"`, or exact code (e.g. `"404"`).
    pub status: Option<String>,
    /// Case-insensitive substring filter on path / message.
    pub path: Option<String>,
    /// Case-insensitive substring filter on Emby `client` or `user_agent`.
    pub client: Option<String>,
    /// Minimum application log level (`"debug"`, `"info"`, `"warn"`, `"error"`).
    pub level: Option<String>,
}

/// Response payload returned by `GET /api/v1/system/logs`.
#[derive(Debug, Serialize)]
pub struct SystemLogsData {
    pub version: &'static str,
    pub emby_total_buffered: usize,
    pub app_total_buffered: usize,
    pub emby_traces: Vec<EmbyTraceEntry>,
    pub app_logs: Vec<AppLogEntry>,
}

/// `GET /api/v1/system/logs` — `SuperAdmin`-only diagnostic ring buffer reader for Emby HTTP
/// request traces and Meridian application logs (all tokens/passwords are redacted).
pub async fn get_system_logs(
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Query(query): Query<SystemLogsQuery>,
) -> ApiSuccess<SystemLogsData> {
    let channel = query
        .channel
        .as_deref()
        .map_or("all", str::trim)
        .to_ascii_lowercase();
    let filter = DiagLogFilter {
        limit: query.limit.unwrap_or(100),
        since_seq: query.since_seq,
        status: query.status,
        path: query.path,
        client: query.client,
        level: query.level,
    };

    let (emby_traces, emby_total_buffered) = if channel == "app" {
        (
            Vec::new(),
            query_emby_traces(&DiagLogFilter {
                limit: 1,
                ..Default::default()
            })
            .1,
        )
    } else {
        query_emby_traces(&filter)
    };
    let (app_logs, app_total_buffered) = if channel == "emby" {
        (
            Vec::new(),
            query_app_logs(&DiagLogFilter {
                limit: 1,
                ..Default::default()
            })
            .1,
        )
    } else {
        query_app_logs(&filter)
    };

    ApiSuccess::ok(
        SystemLogsData {
            version: crate::update::current_version(),
            emby_total_buffered,
            app_total_buffered,
            emby_traces,
            app_logs,
        },
        request_id,
    )
}

/// `DELETE /api/v1/system/logs` — clears both in-memory diagnostic ring buffers (`SuperAdmin` only).
pub async fn clear_system_logs(
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> ApiSuccess<serde_json::Value> {
    clear_all();
    ApiSuccess::ok(serde_json::json!({ "cleared": true }), request_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branding_settings_normalize_and_validate() {
        let blank = BrandingSettings {
            cinema_name: "   ".to_owned(),
            emby_server_name: "\t".to_owned(),
        };
        assert!(blank.validate().is_ok());
        assert_eq!(blank.normalize(), BrandingSettings::default());

        let trimmed = BrandingSettings {
            cinema_name: "  猫猫影院  ".to_owned(),
            emby_server_name: "  猫猫 Emby  ".to_owned(),
        };
        assert!(trimmed.validate().is_ok());
        assert_eq!(
            trimmed.normalize(),
            BrandingSettings {
                cinema_name: "猫猫影院".to_owned(),
                emby_server_name: "猫猫 Emby".to_owned(),
            }
        );

        let too_long = BrandingSettings {
            cinema_name: "影".repeat(MAX_BRANDING_NAME_CHARS + 1),
            emby_server_name: "ok".to_owned(),
        };
        assert!(too_long.validate().is_err());

        let with_ctrl = BrandingSettings {
            cinema_name: "ok".to_owned(),
            emby_server_name: "bad\nname".to_owned(),
        };
        assert!(with_ctrl.validate().is_err());
    }
}
