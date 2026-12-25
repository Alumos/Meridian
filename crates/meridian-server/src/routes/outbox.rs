//! Durable `PostgreSQL` Outbox inspection/retry endpoints and live `SSE` event stream.

use std::convert::Infallible;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::stream::{self, Stream};
use meridian_core::{CacheMode, UserRole};
use meridian_db::{
    OUTBOX_DELETABLE_STATUSES, OutboxJobRecord, OutboxQueueStats, OutboxRepo, RestartHold,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use crate::auth_middleware::{AdminUser, AuthUser};
use crate::error::ApiError;
use crate::outbox_worker::{publish_job_event, publish_queue_stats};
use crate::response::{ApiSuccess, RequestId};
use crate::routes::records::{
    CleanupRecordsRequest, CleanupRecordsResponse, DeleteRecordsRequest, DeleteRecordsResponse,
    PageQuery, default_page, default_page_size, delete_ids,
};
use crate::state::AppState;

/// Query parameters for `GET /api/v1/outbox/jobs`.
#[derive(Debug, Deserialize)]
pub struct OutboxListQuery {
    pub topic: Option<String>,
    /// One status or several, comma-separated.
    pub status: Option<String>,
    #[serde(default = "default_page")]
    pub page: i64,
    #[serde(default = "default_page_size")]
    pub page_size: i64,
}

/// Response payload for `GET /api/v1/outbox/jobs`.
#[derive(Debug, Serialize)]
pub struct OutboxListResponse {
    pub jobs: Vec<OutboxJobRecord>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
    pub stats: OutboxQueueStats,
    pub restart_hold: RestartHoldSummary,
    pub cache_mode: CacheMode,
    pub valkey_connected: bool,
}

/// Jobs a restart parked until an admin decides about them.
#[derive(Debug, Serialize)]
pub struct RestartHoldSummary {
    /// Were running when the server stopped.
    pub current: Vec<OutboxJobRecord>,
    pub queued: i64,
}

/// `GET /api/v1/outbox/jobs` returns recent durable jobs, queue stats, and cache status.
pub async fn list_outbox_jobs(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Query(query): Query<OutboxListQuery>,
) -> Result<ApiSuccess<OutboxListResponse>, ApiError> {
    let (page, page_size, offset) = PageQuery {
        page: query.page,
        page_size: query.page_size,
    }
    .resolve();
    let statuses = crate::routes::records::parse_status_filter(query.status.as_deref());
    let (jobs, total) = OutboxRepo::list_page(
        state.db.pool(),
        query.topic.as_deref(),
        &statuses,
        offset,
        page_size,
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let queue_stats = OutboxRepo::stats(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let (current, queued) = OutboxRepo::restart_holds(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let cache_mode = state.cache.effective_mode().await;
    let valkey_connected = state.cache.is_connected().await;

    Ok(ApiSuccess::ok(
        OutboxListResponse {
            jobs,
            total,
            page,
            page_size,
            stats: queue_stats,
            restart_hold: RestartHoldSummary { current, queued },
            cache_mode,
            valkey_connected,
        },
        request_id,
    ))
}

/// `GET /api/v1/outbox/jobs/{id}` returns one full job, including its audit details.
pub async fn get_outbox_job(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    let job = OutboxRepo::get(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到指定的后台任务", &request_id))?;
    Ok(ApiSuccess::ok(job, request_id))
}

/// `POST /api/v1/outbox/jobs/batch/delete` deletes finished jobs; queued, running and
/// retrying ones are skipped.
pub async fn delete_outbox_jobs(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<DeleteRecordsRequest>,
) -> Result<ApiSuccess<DeleteRecordsResponse>, ApiError> {
    let ids = delete_ids(payload.ids, &request_id)?;
    let deleted = OutboxRepo::delete_finished(state.db.pool(), &ids)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    publish_queue_stats(&state).await;
    Ok(ApiSuccess::ok(
        DeleteRecordsResponse::from_counts(ids.len(), deleted),
        request_id,
    ))
}

/// `POST /api/v1/outbox/jobs/cleanup` counts (`dry_run`) or deletes finished jobs by status
/// and age.
pub async fn cleanup_outbox_jobs(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<CleanupRecordsRequest>,
) -> Result<ApiSuccess<CleanupRecordsResponse>, ApiError> {
    let (statuses, before) = payload.resolve(&OUTBOX_DELETABLE_STATUSES, &request_id)?;
    let count = OutboxRepo::cleanup(state.db.pool(), &statuses, before, payload.dry_run)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    if !payload.dry_run {
        publish_queue_stats(&state).await;
    }
    Ok(ApiSuccess::ok(
        CleanupRecordsResponse {
            count,
            dry_run: payload.dry_run,
        },
        request_id,
    ))
}

/// `POST /api/v1/outbox/jobs/{id}/retry` re-queues a failed or dead-letter job immediately.
pub async fn retry_outbox_job(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    let Some(existing) = OutboxRepo::get(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
    else {
        return Err(ApiError::not_found("未找到指定的后台任务", &request_id));
    };

    let Some(updated) = OutboxRepo::retry_now(state.db.pool(), existing.id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
    else {
        return Err(ApiError::conflict(
            "JOB_NOT_RETRYABLE",
            "仅支持重试已停止、待处理或失败的后台任务",
            &request_id,
        ));
    };

    publish_job_event(&state, &updated);
    publish_queue_stats(&state).await;
    state.event_bus.notify_outbox();

    Ok(ApiSuccess::ok(updated, request_id))
}

/// Request body of `POST /api/v1/outbox/restart-hold`.
#[derive(Debug, Deserialize)]
pub struct ResolveRestartHoldRequest {
    pub jobs: RestartHold,
    /// `true` continues the jobs, `false` cancels them.
    pub resume: bool,
}

/// `POST /api/v1/outbox/restart-hold` continues or cancels the jobs a restart parked.
pub async fn resolve_restart_hold(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<ResolveRestartHoldRequest>,
) -> Result<ApiSuccess<serde_json::Value>, ApiError> {
    let jobs = OutboxRepo::resolve_restart_hold(state.db.pool(), payload.jobs, payload.resume)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    for job in &jobs {
        publish_job_event(&state, job);
    }
    publish_queue_stats(&state).await;
    state.event_bus.notify_outbox();
    Ok(ApiSuccess::ok(
        json!({ "affected": jobs.len() }),
        request_id,
    ))
}

/// Cancels a queued job or asks a running job to stop at its next safe boundary.
pub async fn cancel_outbox_job(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    let pool = state.db.pool();
    let Some(updated) = OutboxRepo::request_cancel(pool, id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
    else {
        if OutboxRepo::get(pool, id)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?
            .is_none()
        {
            return Err(ApiError::not_found("未找到指定的后台任务", &request_id));
        }
        return Err(ApiError::conflict(
            "JOB_NOT_CANCELLABLE",
            "任务已结束，无法停止",
            &request_id,
        ));
    };
    if updated.status == "running" {
        state.event_bus.signal_outbox_cancel(id);
    }
    publish_job_event(&state, &updated);
    publish_queue_stats(&state).await;
    Ok(ApiSuccess::ok(updated, request_id))
}

/// `GET /api/v1/events` streams real-time `SSE` updates scoped by caller permissions.
pub async fn sse_events(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.event_bus.subscribe();
    let valkey_connected = state.cache.is_connected().await;
    let initial_payload = json!({
        "user_id": auth.user_id,
        "role": auth.role,
        "valkey_connected": valkey_connected,
    });

    let stream = stream::unfold(
        (Some(initial_payload), rx, auth.user_id, auth.role),
        |(mut init_opt, mut receiver, uid, role)| async move {
            if let Some(init) = init_opt.take() {
                let evt = Event::default().event("connected").data(init.to_string());
                return Some((Ok(evt), (None, receiver, uid, role)));
            }

            loop {
                match receiver.recv().await {
                    Ok(msg) => {
                        if msg.admin_only && role != UserRole::SuperAdmin {
                            continue;
                        }
                        if msg.private && msg.target_user_id != Some(uid) {
                            continue;
                        }
                        if msg
                            .target_user_id
                            .is_some_and(|target| target != uid && role != UserRole::SuperAdmin)
                        {
                            continue;
                        }
                        let sse_evt = Event::default()
                            .id(msg.id)
                            .event(msg.event)
                            .data(msg.data.to_string());
                        return Some((Ok(sse_evt), (None, receiver, uid, role)));
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        let resync = Event::default()
                            .event("resync")
                            .data(json!({ "skipped": skipped }).to_string());
                        return Some((Ok(resync), (None, receiver, uid, role)));
                    }
                    Err(RecvError::Closed) => return None,
                }
            }
        },
    );

    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    )
}
