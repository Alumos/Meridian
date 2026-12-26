//! Subscription downloads: list and clean up acquisition records, search-and-download
//! one subscription on demand, and search one title by hand (`FR-07`).

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use meridian_db::{AcquisitionRecord, AcquisitionRepo};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::acquisition::{AcquireReport, DEFAULT_MAX_PER_RUN, acquire_missing};
use crate::auth_middleware::AdminUser;
use crate::error::ApiError;
use crate::resource_search::{
    MediaQuery, RapidPreviewResponse, SourceResults, TakeOutcome, TakeRequest, preview_rapid_plan,
    search_media, take_release,
};
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;
use crate::unlock::{ChannelConfig, Channels, save_channels};

const MAX_DELETE_IDS: usize = 500;
const MAX_CHANNELS: usize = 100;

/// Query of `GET /api/v1/acquisitions`.
#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub subscription_id: Option<Uuid>,
    pub limit: Option<i64>,
}

/// Body of `POST /api/v1/acquisitions/delete`.
#[derive(Debug, Deserialize)]
pub struct DeleteRequest {
    pub ids: Vec<Uuid>,
}

/// Response of `POST /api/v1/acquisitions/delete`.
#[derive(Debug, Serialize)]
pub struct DeleteResponse {
    pub deleted: u64,
}

/// `GET /api/v1/acquisitions` lists downloads, newest first.
pub async fn list_acquisitions(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Query(q): Query<ListQuery>,
) -> Result<ApiSuccess<Vec<AcquisitionRecord>>, ApiError> {
    let rows = AcquisitionRepo::list(state.db.pool(), q.subscription_id, q.limit.unwrap_or(100))
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(rows, request_id))
}

/// `POST /api/v1/acquisitions/delete` removes finished download records (never running ones).
pub async fn delete_acquisitions(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<DeleteRequest>,
) -> Result<ApiSuccess<DeleteResponse>, ApiError> {
    if req.ids.is_empty() || req.ids.len() > MAX_DELETE_IDS {
        return Err(ApiError::bad_request(
            "INVALID_IDS",
            format!("一次可删除 1–{MAX_DELETE_IDS} 条记录"),
            &request_id,
        ));
    }
    let deleted = AcquisitionRepo::delete_finished(state.db.pool(), &req.ids)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(DeleteResponse { deleted }, request_id))
}

/// One resource channel: a search plugin and how automatic downloads use it.
#[derive(Debug, Serialize)]
pub struct ChannelView {
    pub instance_id: Uuid,
    pub name: String,
    #[serde(flatten)]
    pub config: ChannelConfig,
    /// Points spent within the last 24 hours.
    pub spent: i64,
}

/// Body of `PUT /api/v1/acquisitions/channels`, in order of preference.
#[derive(Debug, Deserialize)]
pub struct ChannelsRequest {
    pub channels: Vec<ChannelConfig>,
}

/// `GET /api/v1/acquisitions/channels` lists the resource channels, preferred ones first.
pub async fn list_channels(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<Vec<ChannelView>>, ApiError> {
    channel_views(&state, request_id).await
}

/// `PUT /api/v1/acquisitions/channels` changes their order, switches and limits.
pub async fn update_channels(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    Json(req): Json<ChannelsRequest>,
) -> Result<ApiSuccess<Vec<ChannelView>>, ApiError> {
    let mut seen = std::collections::HashSet::new();
    let valid = req.channels.len() <= MAX_CHANNELS
        && req
            .channels
            .iter()
            .all(|c| !c.slug.trim().is_empty() && seen.insert(c.slug.as_str()));
    if !valid {
        return Err(ApiError::bad_request(
            "INVALID_CHANNELS",
            "渠道列表无效",
            &request_id,
        ));
    }
    save_channels(&state, req.channels, admin.0.user_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    channel_views(&state, request_id).await
}

async fn channel_views(
    state: &AppState,
    request_id: String,
) -> Result<ApiSuccess<Vec<ChannelView>>, ApiError> {
    let channels = Channels::load(state).await.map_err(|err| {
        tracing::warn!(error = %err, "resource channels not readable");
        ApiError::internal(&request_id)
    })?;
    let mut spent = AcquisitionRepo::points_spent_today(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let views = channels
        .list
        .into_iter()
        .map(|c| ChannelView {
            instance_id: c.inst.id,
            name: c.inst.display_name,
            spent: spent.remove(&Some(c.config.slug.clone())).unwrap_or(0),
            config: c.config,
        })
        .collect();
    Ok(ApiSuccess::ok(views, request_id))
}

/// `POST /api/v1/subscriptions/{id}/acquire` searches and downloads what one subscription misses.
pub async fn acquire_subscription(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<AcquireReport>, ApiError> {
    let report = acquire_missing(&state, Some(id), DEFAULT_MAX_PER_RUN)
        .await
        .map_err(|msg| ApiError::bad_request("ACQUIRE_FAILED", msg, &request_id))?;
    Ok(ApiSuccess::ok(report, request_id))
}

/// Body of `POST /api/v1/discover/resources/search`.
#[derive(Debug, Deserialize)]
pub struct SearchRequest {
    #[serde(flatten)]
    pub media: MediaQuery,
    /// Only this channel; all of them without it.
    pub instance_id: Option<Uuid>,
}

/// `POST /api/v1/discover/resources/search` asks the search plugins about one title.
pub async fn search_resources(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<SearchRequest>,
) -> Result<ApiSuccess<Vec<SourceResults>>, ApiError> {
    let results = search_media(&state, &req.media, req.instance_id)
        .await
        .map_err(|msg| ApiError::bad_request("SEARCH_FAILED", msg, &request_id))?;
    Ok(ApiSuccess::ok(results, request_id))
}

/// `POST /api/v1/discover/resources/rapid-preview` resolves a multi-file release for episode selection.
pub async fn preview_rapid_resource(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<TakeRequest>,
) -> Result<ApiSuccess<RapidPreviewResponse>, ApiError> {
    let preview = preview_rapid_plan(&state, &req)
        .await
        .map_err(|msg| ApiError::bad_request("PREVIEW_FAILED", msg, &request_id))?;
    Ok(ApiSuccess::ok(preview, request_id))
}

/// `POST /api/v1/discover/resources/take` downloads a magnet or returns a 115 share.
pub async fn take_resource(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<TakeRequest>,
) -> Result<ApiSuccess<TakeOutcome>, ApiError> {
    let outcome = take_release(&state, &req)
        .await
        .map_err(|msg| ApiError::bad_request("TAKE_FAILED", msg, &request_id))?;
    Ok(ApiSuccess::ok(outcome, request_id))
}
