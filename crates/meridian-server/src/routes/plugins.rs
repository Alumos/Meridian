//! Plugin center: installed plugins, clones, settings and secrets, SDUI actions (`FR-07`).

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use meridian_db::{
    DriveFootprint, PluginInstanceRecord, PluginPackageRecord, PluginRepo, SystemSettingsRepo,
};
use std::collections::{HashMap, HashSet};

use meridian_plugin_host::{DEFAULT_WASM_FUEL_LIMIT, DEFAULT_WASM_MEMORY_LIMIT_BYTES};
use meridian_plugin_sdk::PluginCapability;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth_middleware::AdminUser;
use crate::cloud_drive;
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;

const PLUGIN_LAYOUT_SETTINGS_KEY: &str = "plugin_page_layout";
const MAX_GROUPS: usize = 32;
const MAX_GROUP_NAME_CHARS: usize = 32;
const MAX_ORDER_IDS: usize = 512;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PluginGroupMode {
    #[default]
    Status,
    Capability,
    Custom,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginLayoutGroup {
    pub name: String,
    #[serde(default)]
    pub instance_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginPageLayout {
    #[serde(default)]
    pub group_mode: PluginGroupMode,
    #[serde(default)]
    pub order: Vec<Uuid>,
    #[serde(default)]
    pub groups: Vec<PluginLayoutGroup>,
}

fn normalize_layout(mut layout: PluginPageLayout) -> Result<PluginPageLayout, &'static str> {
    if layout.groups.len() > MAX_GROUPS {
        return Err("分组数量最多 32 个");
    }
    if layout.order.len() > MAX_ORDER_IDS {
        return Err("排序条目过多");
    }
    let mut ordered = HashSet::new();
    layout.order.retain(|id| ordered.insert(*id));
    let mut names = HashSet::new();
    let mut assigned = HashSet::new();
    for group in &mut layout.groups {
        group.name = group.name.trim().to_owned();
        if group.name.is_empty() {
            return Err("分组名称不能为空");
        }
        if group.name.chars().count() > MAX_GROUP_NAME_CHARS {
            return Err("分组名称最多 32 个字符");
        }
        if !names.insert(&group.name) {
            return Err("分组名称不能重复");
        }
        group.instance_ids.retain(|id| assigned.insert(*id));
        if assigned.len() > MAX_ORDER_IDS {
            return Err("分组条目过多");
        }
    }
    Ok(layout)
}

async fn load_layout(pool: &meridian_db::PgPool) -> Result<PluginPageLayout, meridian_db::DbError> {
    SystemSettingsRepo::get_typed_or_default(pool, PLUGIN_LAYOUT_SETTINGS_KEY).await
}

/// Static summary of supported `Wasmtime` sandbox constraints and official capabilities.
#[derive(Debug, Serialize)]
pub struct PluginRuntimeSummary {
    pub engine: &'static str,
    pub memory_limit_mib: usize,
    pub fuel_limit: u64,
    pub capabilities_catalog: Vec<CapabilityCatalogItem>,
}

/// Capability descriptor item returned in `GET /api/v1/plugins`.
#[derive(Debug, Serialize)]
pub struct CapabilityCatalogItem {
    pub id: &'static str,
    pub label: &'static str,
}

/// Response payload for `GET /api/v1/plugins` and `POST /api/v1/plugins/bootstrap-samples`.
#[derive(Debug, Serialize)]
pub struct PluginsOverviewResponse {
    pub packages: Vec<PluginPackageRecord>,
    pub instances: Vec<PluginInstanceRecord>,
    /// Instance id → names of its secrets that have a value.
    pub secrets_set: HashMap<Uuid, Vec<String>>,
    pub runtime_info: PluginRuntimeSummary,
    pub layout: PluginPageLayout,
}

/// Request body for `POST /api/v1/plugins/{package_id}/clones`.
#[derive(Debug, Deserialize)]
pub struct CreatePluginCloneRequest {
    pub display_name: String,
    pub instance_slug: Option<String>,
    #[serde(default)]
    pub config_json: Option<Value>,
}

/// Request body for `PATCH /api/v1/plugins/instances/{id}`.
#[derive(Debug, Deserialize)]
pub struct UpdatePluginInstanceRequest {
    pub display_name: Option<String>,
    pub enabled: Option<bool>,
    pub config_json: Option<Value>,
    /// Declared secrets to set (non-empty string) or clear (`null` / empty); absent keys are kept.
    #[serde(default)]
    pub secrets: HashMap<String, Option<String>>,
}

/// `GET /api/v1/plugins` lists installed packages, active virtual clones, and sandbox limits.
pub async fn list_plugins(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<PluginsOverviewResponse>, ApiError> {
    let overview = build_plugins_overview(&state, &request_id).await?;
    Ok(ApiSuccess::ok(overview, request_id))
}

/// `PUT /api/v1/plugins/layout` saves plugin page grouping and manual display order.
pub async fn update_plugin_layout(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    Json(payload): Json<PluginPageLayout>,
) -> Result<ApiSuccess<PluginPageLayout>, ApiError> {
    let layout = normalize_layout(payload)
        .map_err(|message| ApiError::bad_request("INVALID_LAYOUT", message, &request_id))?;
    let value = serde_json::to_value(&layout).map_err(|_| ApiError::internal(&request_id))?;
    SystemSettingsRepo::upsert_json(
        state.db.pool(),
        PLUGIN_LAYOUT_SETTINGS_KEY,
        &value,
        Some(admin.0.user_id),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(layout, request_id))
}

/// `POST /api/v1/plugins/bootstrap-samples` installs/reconciles official M1 `search` and `notifier` WASM plugins.
pub async fn bootstrap_sample_plugins(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<PluginsOverviewResponse>, ApiError> {
    state
        .plugin_runtime
        .bootstrap_official()
        .await
        .map_err(|err| ApiError::from_plugin_host(&err, &request_id))?;
    let overview = build_plugins_overview(&state, &request_id).await?;
    state.event_bus.publish_admin(
        "plugin.status.changed",
        json!({ "action": "bootstrapped", "instances": overview.instances.len() }),
    );
    Ok(ApiSuccess::ok(overview, request_id))
}

/// `POST /api/v1/plugins/{package_id}/clones` creates an isolated virtual plugin clone.
pub async fn create_plugin_clone(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(package_id): AxumPath<Uuid>,
    Json(payload): Json<CreatePluginCloneRequest>,
) -> Result<(StatusCode, ApiSuccess<PluginInstanceRecord>), ApiError> {
    let display_name = payload.display_name.trim();
    if display_name.is_empty() {
        return Err(ApiError::bad_request(
            "EMPTY_CLONE_NAME",
            "请填写虚拟分身显示名称",
            &request_id,
        ));
    }

    let slug = payload
        .instance_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                let short_id = &Uuid::now_v7().simple().to_string()[..8];
                format!("clone-{short_id}")
            },
            str::to_owned,
        );

    let created = state
        .plugin_runtime
        .create_clone(
            package_id,
            display_name,
            &slug,
            payload.config_json.unwrap_or_else(|| json!({})),
        )
        .await
        .map_err(|err| ApiError::from_plugin_host(&err, &request_id))?;

    cloud_drive::sync_drives_logged(&state).await;
    state.event_bus.publish_admin(
        "plugin.status.changed",
        json!({ "action": "clone_created", "instance_id": created.id }),
    );
    state.invalidate_active_theme();
    Ok((StatusCode::CREATED, ApiSuccess::ok(created, request_id)))
}

/// `PATCH /api/v1/plugins/instances/{id}` toggles enablement or updates instance settings.
pub async fn update_plugin_instance(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(payload): Json<UpdatePluginInstanceRequest>,
) -> Result<ApiSuccess<PluginInstanceRecord>, ApiError> {
    let clean_name = payload
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if !payload.secrets.is_empty() {
        let inst = PluginRepo::get_instance(state.db.pool(), id)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?
            .ok_or_else(|| ApiError::not_found("未找到指定的插件实例", &request_id))?;
        state
            .plugin_runtime
            .update_secrets(&inst, &payload.secrets)
            .await
            .map_err(|err| ApiError::from_plugin_host(&err, &request_id))?;
    }

    let updated = PluginRepo::update_instance(
        state.db.pool(),
        id,
        clean_name,
        payload.enabled,
        payload.config_json.as_ref(),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?
    .ok_or_else(|| ApiError::not_found("未找到指定的插件实例", &request_id))?;

    state.plugin_runtime.invalidate_instances_cache();
    cloud_drive::sync_drives_logged(&state).await;
    state.event_bus.publish_admin(
        "plugin.status.changed",
        json!({ "instance_id": updated.id, "enabled": updated.enabled }),
    );
    state.invalidate_active_theme();
    Ok(ApiSuccess::ok(updated, request_id))
}

/// `GET /api/v1/plugins/instances/{id}/drive`: how much of the library comes from the cloud
/// drive of an instance, shown before removing it. `null` for plugins without a drive.
pub async fn get_drive_footprint(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<Option<DriveFootprint>>, ApiError> {
    let found = cloud_drive::footprint(&state, id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(found, request_id))
}

/// `DELETE /api/v1/plugins/instances/{id}` removes a plugin instance and its isolated KV data.
pub async fn delete_plugin_instance(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<Value>, ApiError> {
    cloud_drive::forget_drive(&state, id)
        .await
        .map_err(|msg| ApiError::conflict("UNINSTALL_FAILED", msg, &request_id))?;
    let deleted = state
        .plugin_runtime
        .delete_instance(id)
        .await
        .map_err(|err| ApiError::from_plugin_host(&err, &request_id))?;
    if !deleted {
        return Err(ApiError::not_found("未找到指定的插件实例", &request_id));
    }
    state.event_bus.publish_admin(
        "plugin.status.changed",
        json!({ "action": "deleted", "instance_id": id }),
    );
    state.invalidate_active_theme();
    Ok(ApiSuccess::ok(json!({ "deleted": true }), request_id))
}

/// Request body for `POST /api/v1/plugins/instances/{id}/actions/{action_id}`.
#[derive(Debug, Deserialize, Default)]
pub struct PluginActionRequest {
    #[serde(default)]
    pub payload: Value,
}

/// Result of a plugin SDUI action.
#[derive(Debug, Serialize)]
pub struct PluginActionResponse {
    pub message: String,
}

/// `POST /api/v1/plugins/instances/{id}/actions/{action_id}` runs an SDUI action in the plugin.
pub async fn run_plugin_action(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath((id, action_id)): AxumPath<(Uuid, String)>,
    body: Option<Json<PluginActionRequest>>,
) -> Result<ApiSuccess<PluginActionResponse>, ApiError> {
    let payload = body.map_or(Value::Null, |Json(b)| b.payload);
    let inst = state
        .plugin_runtime
        .load_enabled(id, None)
        .await
        .map_err(|err| ApiError::from_plugin_host(&err, &request_id))?;
    if inst.plugin_id == meridian_plugin_host::OFFLINE115_PLUGIN_ID && action_id == "check" {
        let message = crate::acquisition::check_offline115(&state)
            .await
            .map_err(|msg| ApiError::bad_request("OFFLINE_CHECK_FAILED", msg, &request_id))?;
        return Ok(ApiSuccess::ok(PluginActionResponse { message }, request_id));
    }
    if inst.plugin_id == meridian_plugin_host::TELEGRAM_PLUGIN_ID && action_id == "send_test" {
        let message = crate::telegram::send_test(&state, &inst)
            .await
            .map_err(|msg| ApiError::bad_request("TELEGRAM_TEST_FAILED", msg, &request_id))?;
        return Ok(ApiSuccess::ok(PluginActionResponse { message }, request_id));
    }
    if inst.runtime != "wasm" {
        return Err(ApiError::bad_request(
            "UNSUPPORTED_ACTION",
            "这个插件没有该操作",
            &request_id,
        ));
    }
    let (message, _) = state
        .plugin_runtime
        .handle_action(&inst, &action_id, &payload)
        .await
        .map_err(|err| ApiError::from_plugin_host(&err, &request_id))?;
    state.invalidate_active_theme();
    crate::cloud_drive::refresh_links(&state, id).await;
    Ok(ApiSuccess::ok(PluginActionResponse { message }, request_id))
}

#[derive(Debug, Deserialize)]
pub struct PluginStorageListQuery {
    remote_id: Option<String>,
    cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PluginStorageDirectUrlRequest {
    remote_id: String,
    user_agent: Option<String>,
}

async fn load_wasm_storage_plugin(
    state: &AppState,
    id: Uuid,
    request_id: &str,
) -> Result<PluginInstanceRecord, ApiError> {
    let instance = state
        .plugin_runtime
        .load_enabled(id, Some(PluginCapability::StorageDriver))
        .await
        .map_err(|err| ApiError::from_plugin_host(&err, request_id))?;
    if instance.runtime != "wasm" {
        return Err(ApiError::bad_request(
            "UNSUPPORTED_STORAGE_DRIVER",
            "该插件不是 WASM 存储驱动",
            request_id,
        ));
    }
    Ok(instance)
}

/// Lists storage plugin entries for administrators.
pub async fn list_plugin_storage(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Query(query): Query<PluginStorageListQuery>,
) -> Result<ApiSuccess<Value>, ApiError> {
    let inst = load_wasm_storage_plugin(&state, id, &request_id).await?;
    let (entries, next_cursor) = state
        .plugin_runtime
        .storage_list_dir(
            &inst,
            query.remote_id.as_deref().unwrap_or_default(),
            query.cursor.as_deref(),
        )
        .await
        .map_err(|err| ApiError::from_plugin_host(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        json!({"entries": entries, "next_cursor": next_cursor}),
        request_id,
    ))
}

/// Returns a plugin's direct URL to an administrator without fetching it server-side.
pub async fn resolve_plugin_storage_url(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(req): Json<PluginStorageDirectUrlRequest>,
) -> Result<ApiSuccess<Value>, ApiError> {
    let inst = load_wasm_storage_plugin(&state, id, &request_id).await?;
    let url = state
        .plugin_runtime
        .storage_resolve_direct_url(
            &inst,
            &req.remote_id,
            req.user_agent.as_deref().unwrap_or("Meridian/1.0"),
        )
        .await
        .map_err(|err| ApiError::from_plugin_host(&err, &request_id))?;
    Ok(ApiSuccess::ok(json!({"url": url}), request_id))
}

async fn build_plugins_overview(
    state: &AppState,
    request_id: &str,
) -> Result<PluginsOverviewResponse, ApiError> {
    let packages = PluginRepo::list_packages(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    let instances = PluginRepo::list_instances(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    let mut secrets_set = HashMap::new();
    for inst in &instances {
        let names = state
            .plugin_runtime
            .secrets_set(inst.id)
            .await
            .map_err(|err| ApiError::from_plugin_host(&err, request_id))?;
        secrets_set.insert(inst.id, names);
    }
    Ok(PluginsOverviewResponse {
        packages,
        instances,
        secrets_set,
        runtime_info: build_runtime_summary(),
        layout: load_layout(state.db.pool())
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))?,
    })
}

fn build_runtime_summary() -> PluginRuntimeSummary {
    let all_caps = [
        PluginCapability::Search,
        PluginCapability::Browse,
        PluginCapability::StorageDriver,
        PluginCapability::CloudDrive,
        PluginCapability::Metadata,
        PluginCapability::Naming,
        PluginCapability::SubtitleDanmaku,
        PluginCapability::SubtitleTranslate,
        PluginCapability::Downloader,
        PluginCapability::Notifier,
        PluginCapability::Task,
        PluginCapability::EventHook,
        PluginCapability::Theme,
        PluginCapability::MediaBadges,
    ];
    PluginRuntimeSummary {
        engine: "Wasmtime 51",
        memory_limit_mib: DEFAULT_WASM_MEMORY_LIMIT_BYTES / (1024 * 1024),
        fuel_limit: DEFAULT_WASM_FUEL_LIMIT,
        capabilities_catalog: all_caps
            .into_iter()
            .map(|c| CapabilityCatalogItem {
                id: c.as_str(),
                label: c.display_label(),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_defaults_and_normalizes_membership() {
        let first = Uuid::now_v7();
        let second = Uuid::now_v7();
        let layout = serde_json::from_value(json!({
            "order": [second, first, second],
            "groups": [
                { "name": " 追番 ", "instance_ids": [first, first] },
                { "name": "下载", "instance_ids": [first, second] },
                { "name": "空组" }
            ]
        }))
        .unwrap();
        let saved = normalize_layout(layout).unwrap();
        assert_eq!(saved.group_mode, PluginGroupMode::Status);
        assert_eq!(saved.order, [second, first]);
        assert_eq!(saved.groups[0].name, "追番");
        assert_eq!(saved.groups[0].instance_ids, [first]);
        assert_eq!(saved.groups[1].instance_ids, [second]);
        assert!(saved.groups[2].instance_ids.is_empty());
    }

    #[test]
    fn layout_rejects_invalid_groups_and_oversized_lists() {
        let with_groups = |names: Vec<String>| PluginPageLayout {
            groups: names
                .into_iter()
                .map(|name| PluginLayoutGroup {
                    name,
                    instance_ids: Vec::new(),
                })
                .collect(),
            ..PluginPageLayout::default()
        };
        assert!(normalize_layout(with_groups(vec![" ".into()])).is_err());
        assert!(normalize_layout(with_groups(vec!["组".repeat(MAX_GROUP_NAME_CHARS)])).is_ok());
        assert!(
            normalize_layout(with_groups(vec!["组".repeat(MAX_GROUP_NAME_CHARS + 1)])).is_err()
        );
        assert!(normalize_layout(with_groups(vec!["追番".into(), " 追番 ".into()])).is_err());
        assert!(
            normalize_layout(with_groups(
                (0..=MAX_GROUPS).map(|i| i.to_string()).collect()
            ))
            .is_err()
        );
        let ids: Vec<_> = (0..=MAX_ORDER_IDS).map(|_| Uuid::now_v7()).collect();
        assert!(
            normalize_layout(PluginPageLayout {
                order: ids.clone(),
                ..PluginPageLayout::default()
            })
            .is_err()
        );
        assert!(
            normalize_layout(PluginPageLayout {
                groups: vec![PluginLayoutGroup {
                    name: "追番".into(),
                    instance_ids: ids
                }],
                ..PluginPageLayout::default()
            })
            .is_err()
        );
    }
}
