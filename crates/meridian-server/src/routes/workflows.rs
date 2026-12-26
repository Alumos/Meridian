//! `/api/v1/workflows/*` and `/api/v1/doctor` (`FR-06`).

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use meridian_db::{
    CleanupCount, EnqueueOutboxParams, NodeExecutionRecord, OutboxJobRecord, RunLogRecord,
    SaveWorkflowParams, WORKFLOW_RUN_DELETABLE_STATUSES, WorkflowRecord, WorkflowRepo,
    WorkflowRunRecord, WorkflowRunStats, WorkflowRunWithWorkflowRecord,
};
use meridian_workflow::{GraphDefinition, NodeDescriptor};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth_middleware::AdminUser;
use crate::database_cleanup::{self, CleanupRequest};
use crate::doctor::{DoctorReport, run_doctor};
use crate::error::ApiError;
use crate::outbox_worker;
use crate::response::{ApiSuccess, RequestId};
use crate::routes::records::{
    CleanupRecordsRequest, CleanupRecordsResponse, DeleteRecordsRequest, DeleteRecordsResponse,
    PageQuery, default_page, default_page_size, delete_ids,
};
use crate::state::AppState;
use crate::workflow::{self, GraphIssue};

const MAX_NAME_CHARS: usize = 40;
const MAX_DESCRIPTION_CHARS: usize = 200;

/// A workflow as shown in the list and editor.
#[derive(Debug, Serialize)]
pub struct WorkflowView {
    #[serde(flatten)]
    pub workflow: WorkflowRecord,
    pub trigger_summary: String,
    #[serde(with = "time::serde::rfc3339::option")]
    pub next_run_at: Option<OffsetDateTime>,
    pub last_run: Option<WorkflowRunRecord>,
}

async fn view(
    state: &AppState,
    workflow: WorkflowRecord,
    last_run: Option<WorkflowRunRecord>,
) -> WorkflowView {
    let last_scheduled = WorkflowRepo::last_scheduled_start(state.db.pool(), workflow.id)
        .await
        .ok()
        .flatten();
    WorkflowView {
        trigger_summary: workflow::trigger_summary(&workflow.trigger_spec),
        next_run_at: workflow::next_run_at(
            &workflow.trigger_spec,
            workflow.enabled,
            workflow.updated_at,
            last_scheduled,
        ),
        workflow,
        last_run,
    }
}

async fn load(state: &AppState, id: Uuid, rid: &str) -> Result<WorkflowRecord, ApiError> {
    WorkflowRepo::get(state.db.pool(), id)
        .await
        .map_err(|e| ApiError::from_db(&e, rid))?
        .ok_or_else(|| ApiError::not_found("工作流不存在", rid))
}

async fn last_run_of(state: &AppState, id: Uuid) -> Option<WorkflowRunRecord> {
    WorkflowRepo::list_runs(state.db.pool(), id, 0, 1)
        .await
        .ok()
        .and_then(|(rows, _)| rows.into_iter().next())
}

/// `GET /api/v1/workflows/nodes`: every node the canvas palette can place.
pub async fn node_catalog(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> ApiSuccess<Vec<NodeDescriptor>> {
    ApiSuccess::ok(workflow::build_registry(&state).catalog(), request_id)
}

/// `GET /api/v1/workflows`
pub async fn list_workflows(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<Vec<WorkflowView>>, ApiError> {
    let pool = state.db.pool();
    let workflows = WorkflowRepo::list(pool)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?;
    let mut latest = WorkflowRepo::latest_runs(pool)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?;
    let mut out = Vec::with_capacity(workflows.len());
    for wf in workflows {
        let last = latest
            .iter()
            .position(|r| r.workflow_id == wf.id)
            .map(|i| latest.swap_remove(i));
        out.push(view(&state, wf, last).await);
    }
    Ok(ApiSuccess::ok(out, request_id))
}

/// `GET /api/v1/workflows/{id}`
pub async fn get_workflow(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<WorkflowView>, ApiError> {
    let wf = load(&state, id, &request_id).await?;
    let last = last_run_of(&state, id).await;
    Ok(ApiSuccess::ok(view(&state, wf, last).await, request_id))
}

#[derive(Debug, Deserialize)]
pub struct CreateWorkflowRequest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

fn clean_text(
    name: &str,
    description: Option<&str>,
    rid: &str,
) -> Result<(String, Option<String>), ApiError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(ApiError::bad_request(
            "INVALID_WORKFLOW_NAME",
            format!("名称需为 1–{MAX_NAME_CHARS} 个字"),
            rid,
        ));
    }
    let description = description.map(str::trim).filter(|d| !d.is_empty());
    if description.is_some_and(|d| d.chars().count() > MAX_DESCRIPTION_CHARS) {
        return Err(ApiError::bad_request(
            "INVALID_WORKFLOW_DESCRIPTION",
            format!("说明最多 {MAX_DESCRIPTION_CHARS} 个字"),
            rid,
        ));
    }
    Ok((name.to_owned(), description.map(str::to_owned)))
}

/// `POST /api/v1/workflows`: a new workflow holding only a manual trigger, switched off.
pub async fn create_workflow(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    Json(payload): Json<CreateWorkflowRequest>,
) -> Result<ApiSuccess<WorkflowView>, ApiError> {
    let (name, description) =
        clean_text(&payload.name, payload.description.as_deref(), &request_id)?;
    let graph = json!({
        "schema_version": meridian_workflow::GRAPH_SCHEMA_VERSION_V1,
        "viewport": { "x": 80.0, "y": 120.0, "zoom": 1.0 },
        "variables": {},
        "nodes": [{
            "id": "trigger", "type": "trigger.schedule", "label": "定时",
            "position": { "x": 0.0, "y": 80.0 },
            "config": { "mode": "daily", "at": "04:00" },
        }],
        "edges": [],
    });
    let trigger_spec = json!({ "kind": "schedule", "mode": "daily", "at": "04:00" });
    let rec = WorkflowRepo::create(
        state.db.pool(),
        &SaveWorkflowParams {
            name: &name,
            description: description.as_deref(),
            trigger_spec: &trigger_spec,
            graph_json: &graph,
        },
        Some(admin.0.user_id),
    )
    .await
    .map_err(|e| ApiError::from_db(&e, &request_id))?;
    Ok(ApiSuccess::created(
        view(&state, rec, None).await,
        request_id,
    ))
}

#[derive(Debug, Deserialize)]
pub struct SaveWorkflowRequest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub graph: Value,
}

/// Saved workflow, or the problems that kept it from being saved.
#[derive(Debug, Serialize)]
pub struct SaveWorkflowResponse {
    pub workflow: Option<WorkflowView>,
    pub issues: Vec<GraphIssue>,
}

/// `PUT /api/v1/workflows/{id}`: validates the graph and saves a new revision.
pub async fn save_workflow(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(payload): Json<SaveWorkflowRequest>,
) -> Result<ApiSuccess<SaveWorkflowResponse>, ApiError> {
    load(&state, id, &request_id).await?;
    let (name, description) =
        clean_text(&payload.name, payload.description.as_deref(), &request_id)?;
    let Ok(graph) = serde_json::from_value::<GraphDefinition>(payload.graph.clone()) else {
        return Ok(ApiSuccess::ok(
            SaveWorkflowResponse {
                workflow: None,
                issues: vec![GraphIssue {
                    node_id: None,
                    edge_id: None,
                    message: "工作流格式无效".to_owned(),
                }],
            },
            request_id,
        ));
    };
    let issues = workflow::check_graph(&graph, &workflow::build_registry(&state));
    if !issues.is_empty() {
        return Ok(ApiSuccess::ok(
            SaveWorkflowResponse {
                workflow: None,
                issues,
            },
            request_id,
        ));
    }
    let graph_json = serde_json::to_value(&graph).map_err(|_| ApiError::internal(&request_id))?;
    let trigger_spec = workflow::trigger_spec_of(&graph);
    let rec = WorkflowRepo::update(
        state.db.pool(),
        id,
        &SaveWorkflowParams {
            name: &name,
            description: description.as_deref(),
            trigger_spec: &trigger_spec,
            graph_json: &graph_json,
        },
        Some(admin.0.user_id),
    )
    .await
    .map_err(|e| ApiError::from_db(&e, &request_id))?
    .ok_or_else(|| ApiError::not_found("工作流不存在", &request_id))?;
    crate::probe_service::sync_from_workflow_graph(
        state.db.pool(),
        rec.slug.as_deref(),
        &rec.graph_json,
    )
    .await;
    let last = last_run_of(&state, id).await;
    Ok(ApiSuccess::ok(
        SaveWorkflowResponse {
            workflow: Some(view(&state, rec, last).await),
            issues: Vec::new(),
        },
        request_id,
    ))
}

#[derive(Debug, Deserialize)]
pub struct SetEnabledRequest {
    pub enabled: bool,
}

/// `PATCH /api/v1/workflows/{id}/enabled`
pub async fn set_workflow_enabled(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(payload): Json<SetEnabledRequest>,
) -> Result<ApiSuccess<WorkflowView>, ApiError> {
    let rec = WorkflowRepo::set_enabled(state.db.pool(), id, payload.enabled)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?
        .ok_or_else(|| ApiError::not_found("工作流不存在", &request_id))?;
    let last = last_run_of(&state, id).await;
    Ok(ApiSuccess::ok(view(&state, rec, last).await, request_id))
}

/// `DELETE /api/v1/workflows/{id}`: user workflows only; built-in ones can be switched off.
pub async fn delete_workflow(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<Value>, ApiError> {
    let wf = load(&state, id, &request_id).await?;
    if wf.is_system_template {
        return Err(ApiError::bad_request(
            "SYSTEM_WORKFLOW",
            "内置工作流不能删除，不需要时关闭即可",
            &request_id,
        ));
    }
    WorkflowRepo::delete_user(state.db.pool(), id)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?;
    Ok(ApiSuccess::ok(json!({ "deleted": true }), request_id))
}

/// `POST /api/v1/workflows/{id}/run`: runs the saved graph now.
pub async fn run_workflow(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<WorkflowRunRecord>, ApiError> {
    let wf = load(&state, id, &request_id).await?;
    let busy = WorkflowRepo::has_active_run(state.db.pool(), id)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?;
    if busy {
        return Err(ApiError::conflict(
            "WORKFLOW_RUNNING",
            "这个工作流正在运行",
            &request_id,
        ));
    }
    let run = workflow::start_run(&state, &wf, "manual")
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?;
    Ok(ApiSuccess::ok(run, request_id))
}

#[derive(Debug, Serialize)]
pub struct RunsPage {
    pub items: Vec<WorkflowRunRecord>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
}

/// `GET /api/v1/workflows/{id}/runs`
pub async fn list_workflow_runs(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Query(q): Query<PageQuery>,
) -> Result<ApiSuccess<RunsPage>, ApiError> {
    let (page, page_size, offset) = q.resolve();
    let (items, total) = WorkflowRepo::list_runs(state.db.pool(), id, offset, page_size)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?;
    Ok(ApiSuccess::ok(
        RunsPage {
            items,
            total,
            page,
            page_size,
        },
        request_id,
    ))
}

#[derive(Debug, Deserialize)]
pub struct AllRunsQuery {
    pub workflow_id: Option<Uuid>,
    pub status: Option<String>,
    #[serde(default = "default_page")]
    pub page: i64,
    #[serde(default = "default_page_size")]
    pub page_size: i64,
}

#[derive(Debug, Serialize)]
pub struct AllRunsPage {
    pub items: Vec<WorkflowRunWithWorkflowRecord>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
    pub stats: WorkflowRunStats,
}

/// `GET /api/v1/workflows/runs`: active and historical runs across all workflows.
pub async fn list_all_workflow_runs(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Query(q): Query<AllRunsQuery>,
) -> Result<ApiSuccess<AllRunsPage>, ApiError> {
    let pool = state.db.pool();
    let (page, page_size, offset) = PageQuery {
        page: q.page,
        page_size: q.page_size,
    }
    .resolve();
    let statuses = crate::routes::records::parse_status_filter(q.status.as_deref());
    let (items, total) =
        WorkflowRepo::list_all_runs(pool, q.workflow_id, &statuses, offset, page_size)
            .await
            .map_err(|e| ApiError::from_db(&e, &request_id))?;
    let run_stats = WorkflowRepo::run_stats(pool)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?;
    Ok(ApiSuccess::ok(
        AllRunsPage {
            items,
            total,
            page,
            page_size,
            stats: run_stats,
        },
        request_id,
    ))
}

pub async fn delete_workflow_runs(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<DeleteRecordsRequest>,
) -> Result<ApiSuccess<DeleteRecordsResponse>, ApiError> {
    let ids = delete_ids(payload.ids, &request_id)?;
    let deleted = WorkflowRepo::delete_finished_runs(state.db.pool(), &ids)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?;
    Ok(ApiSuccess::ok(
        DeleteRecordsResponse::from_counts(ids.len(), deleted),
        request_id,
    ))
}

pub async fn cleanup_workflow_runs(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<CleanupRecordsRequest>,
) -> Result<ApiSuccess<CleanupRecordsResponse>, ApiError> {
    let (statuses, before) = payload.resolve(&WORKFLOW_RUN_DELETABLE_STATUSES, &request_id)?;
    let count =
        WorkflowRepo::cleanup_runs_filtered(state.db.pool(), &statuses, before, payload.dry_run)
            .await
            .map_err(|e| ApiError::from_db(&e, &request_id))?;
    Ok(ApiSuccess::ok(
        CleanupRecordsResponse {
            count,
            dry_run: payload.dry_run,
        },
        request_id,
    ))
}

#[derive(Debug, Serialize)]
pub struct RunDetail {
    pub run: WorkflowRunRecord,
    pub graph: Value,
    pub nodes: Vec<NodeExecutionRecord>,
    pub logs: Vec<RunLogRecord>,
}

/// `GET /api/v1/workflows/runs/{run_id}`: node results and log of one run.
pub async fn get_workflow_run(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(run_id): AxumPath<Uuid>,
) -> Result<ApiSuccess<RunDetail>, ApiError> {
    let pool = state.db.pool();
    let run = WorkflowRepo::get_run(pool, run_id)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?
        .ok_or_else(|| ApiError::not_found("运行记录不存在", &request_id))?;
    let graph = WorkflowRepo::run_graph(pool, run_id)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?
        .unwrap_or(Value::Null);
    let (nodes, logs) = WorkflowRepo::run_detail(pool, run_id)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?;
    Ok(ApiSuccess::ok(
        RunDetail {
            run,
            graph,
            nodes,
            logs,
        },
        request_id,
    ))
}

/// `POST /api/v1/workflows/runs/{run_id}/cancel`
pub async fn cancel_workflow_run(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(run_id): AxumPath<Uuid>,
) -> Result<ApiSuccess<Value>, ApiError> {
    let ok = WorkflowRepo::request_cancel(state.db.pool(), run_id)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?;
    if !ok {
        return Err(ApiError::conflict(
            "RUN_FINISHED",
            "这次运行已经结束",
            &request_id,
        ));
    }
    Ok(ApiSuccess::ok(
        json!({ "cancel_requested": true }),
        request_id,
    ))
}

/// `GET /api/v1/doctor`: runs every health check now.
pub async fn doctor(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> ApiSuccess<DoctorReport> {
    ApiSuccess::ok(run_doctor(&state).await, request_id)
}

/// `GET /api/v1/doctor/cleanup`: how many duplicate and leftover rows the database holds.
pub async fn scan_database(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<Vec<CleanupCount>>, ApiError> {
    let found = database_cleanup::scan(&state)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?;
    Ok(ApiSuccess::ok(found, request_id))
}

/// `POST /api/v1/doctor/cleanup`: queues removing the chosen kinds.
pub async fn clean_database(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(request): Json<CleanupRequest>,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    if request.kinds.is_empty() {
        return Err(ApiError::bad_request(
            "NOTHING_SELECTED",
            "请先选择要清理的内容",
            &request_id,
        ));
    }
    let job = outbox_worker::enqueue(
        &state,
        EnqueueOutboxParams {
            topic: outbox_worker::TOPIC_DATABASE_CLEANUP,
            dedupe_key: Some("all"),
            payload: &json!(request),
            max_attempts: 1,
            delay_secs: 0,
        },
    )
    .await
    .map_err(|e| ApiError::from_db(&e, &request_id))?;
    Ok(ApiSuccess::ok(job, request_id))
}
