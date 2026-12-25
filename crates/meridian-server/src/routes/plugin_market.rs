//! Plugin market: repositories, browsing and installing their plugins.

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use meridian_db::{PluginMarketRepo, PluginRepositoryRecord};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth_middleware::AdminUser;
use crate::cloud_drive;
use crate::error::ApiError;
use crate::plugin_market::{self, MarketItem};
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;

/// A repository without its cached index.
#[derive(Debug, Serialize)]
pub struct RepositoryView {
    pub id: Uuid,
    pub name: String,
    pub index_url: String,
    pub is_official: bool,
    pub plugin_count: usize,
    pub last_synced_at: Option<String>,
    pub last_error: Option<String>,
}

impl From<PluginRepositoryRecord> for RepositoryView {
    fn from(r: PluginRepositoryRecord) -> Self {
        let plugin_count = r
            .index_json
            .as_ref()
            .and_then(|v| v.get("plugins"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        Self {
            id: r.id,
            name: r.name,
            index_url: r.index_url,
            is_official: r.is_official,
            plugin_count,
            last_synced_at: r.last_synced_at.and_then(|t| {
                t.format(&time::format_description::well_known::Rfc3339)
                    .ok()
            }),
            last_error: r.last_error,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct MarketResponse {
    pub repositories: Vec<RepositoryView>,
    pub plugins: Vec<MarketItem>,
}

async fn market(state: &AppState, request_id: &str) -> Result<MarketResponse, ApiError> {
    let pool = state.db.pool();
    let repositories = PluginMarketRepo::list_repositories(pool)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    let plugins = plugin_market::list_market(pool).await.map_err(|msg| {
        tracing::warn!(error = %msg, "plugin market listing failed");
        ApiError::internal(request_id)
    })?;
    Ok(MarketResponse {
        repositories: repositories.into_iter().map(Into::into).collect(),
        plugins,
    })
}

async fn sync_and_list_market(
    state: &AppState,
    force: bool,
    request_id: &str,
) -> Result<ApiSuccess<MarketResponse>, ApiError> {
    let pool = state.db.pool();
    let repos = PluginMarketRepo::list_repositories(pool)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    let cutoff = time::OffsetDateTime::now_utc() - time::Duration::minutes(30);
    for repo in repos
        .iter()
        .filter(|r| r.enabled && (force || r.last_synced_at.is_none_or(|t| t < cutoff)))
    {
        let _ = plugin_market::sync_repository(pool, repo).await;
    }
    Ok(ApiSuccess::ok(
        market(state, request_id).await?,
        request_id.to_owned(),
    ))
}

/// `GET /api/v1/plugins/market`: repositories and the plugins they offer.
/// New repositories and indexes older than 30 minutes are refreshed first.
pub async fn get_market(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<MarketResponse>, ApiError> {
    sync_and_list_market(&state, false, &request_id).await
}

/// `POST /api/v1/plugins/repositories/sync`: refetches every repository's index.
pub async fn sync_repositories(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<MarketResponse>, ApiError> {
    sync_and_list_market(&state, true, &request_id).await
}

#[derive(Debug, Deserialize)]
pub struct AddRepositoryRequest {
    pub url: String,
}

/// `POST /api/v1/plugins/repositories`: adds a repository and fetches its index.
pub async fn add_repository(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(body): Json<AddRepositoryRequest>,
) -> Result<ApiSuccess<MarketResponse>, ApiError> {
    let pool = state.db.pool();
    let index_url = plugin_market::index_url_from_input(&body.url)
        .map_err(|msg| ApiError::bad_request("BAD_REPOSITORY", msg, &request_id))?;
    let repo = PluginMarketRepo::add_repository(pool, "插件仓库", &index_url)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::bad_request("DUPLICATE", "这个仓库已经添加过了", &request_id))?;
    if let Err(msg) = plugin_market::sync_repository(pool, &repo).await {
        let _ = PluginMarketRepo::delete_repository(pool, repo.id).await;
        return Err(ApiError::bad_request(
            "REPOSITORY_UNREACHABLE",
            format!("读取仓库失败：{msg}"),
            &request_id,
        ));
    }
    Ok(ApiSuccess::ok(
        market(&state, &request_id).await?,
        request_id,
    ))
}

/// `DELETE /api/v1/plugins/repositories/{id}`: removes a repository (installed plugins stay).
pub async fn delete_repository(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<MarketResponse>, ApiError> {
    let removed = PluginMarketRepo::delete_repository(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    if !removed {
        return Err(ApiError::bad_request(
            "NOT_REMOVABLE",
            "官方仓库不能移除",
            &request_id,
        ));
    }
    Ok(ApiSuccess::ok(
        market(&state, &request_id).await?,
        request_id,
    ))
}

#[derive(Debug, Deserialize)]
pub struct InstallRequest {
    pub repository_id: Uuid,
    pub plugin_id: String,
}

/// `POST /api/v1/plugins/market/install`: installs or upgrades a plugin.
pub async fn install_plugin(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(body): Json<InstallRequest>,
) -> Result<ApiSuccess<Value>, ApiError> {
    let message =
        plugin_market::install(&state.plugin_runtime, body.repository_id, &body.plugin_id)
            .await
            .map_err(|msg| ApiError::bad_request("INSTALL_FAILED", msg, &request_id))?;
    cloud_drive::sync_drives_logged(&state).await;
    state.event_bus.publish_admin(
        "plugin.status.changed",
        json!({ "action": "installed", "plugin_id": body.plugin_id }),
    );
    state.invalidate_active_theme();
    Ok(ApiSuccess::ok(json!({ "message": message }), request_id))
}

/// `DELETE /api/v1/plugins/packages/{id}`: uninstalls a plugin installed from a repository.
pub async fn uninstall_package(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<Value>, ApiError> {
    let instances = PluginMarketRepo::package_instance_ids(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    for instance in instances {
        cloud_drive::forget_drive(&state, instance)
            .await
            .map_err(|msg| ApiError::conflict("UNINSTALL_FAILED", msg, &request_id))?;
    }
    plugin_market::uninstall(&state.plugin_runtime, id)
        .await
        .map_err(|msg| ApiError::bad_request("UNINSTALL_FAILED", msg, &request_id))?;
    state.event_bus.publish_admin(
        "plugin.status.changed",
        json!({ "action": "uninstalled", "package_id": id }),
    );
    state.invalidate_active_theme();
    Ok(ApiSuccess::ok(json!({ "uninstalled": true }), request_id))
}
