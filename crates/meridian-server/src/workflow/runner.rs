//! Executes one workflow run inside the server process: nodes in topological order, edges
//! decide which ones fire, every node's result and log line is stored for the run history.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use meridian_db::{NodeExecutionParams, WorkflowRecord, WorkflowRepo, WorkflowRunRecord};
use meridian_workflow::{
    EdgeCondition, GraphDefinition, GraphNode, LogLevel, NodeCategory, NodeDescriptor,
    NodeExecutionContext, NodeExecutor, NodeInput, NodeOutcome, NodeProgress, OnErrorMode,
};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::sync::{Mutex, Semaphore};
use uuid::Uuid;

use super::nodes::build_registry;
use crate::state::AppState;

/// At most this many runs execute at once; others wait their turn as `pending`.
static RUN_SLOTS: Semaphore = Semaphore::const_new(2);
const MAX_BACKOFF_SECS: u64 = 300;
const CANCEL_POLL: Duration = Duration::from_secs(2);
const MAX_SUMMARY_CHARS: usize = 500;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(500);

/// Creates a run for `workflow` and starts it in the background.
pub async fn start_run(
    state: &AppState,
    workflow: &WorkflowRecord,
    trigger_kind: &str,
) -> Result<WorkflowRunRecord, meridian_db::DbError> {
    let run = WorkflowRepo::create_run(
        state.db.pool(),
        workflow.id,
        trigger_kind,
        &workflow.graph_json,
    )
    .await?;
    publish(state, &run.id, workflow.id, "pending");
    let state = state.clone();
    let (run_id, workflow_id) = (run.id, workflow.id);
    tokio::spawn(async move { execute_run(state, run_id, workflow_id).await });
    Ok(run)
}

fn publish(state: &AppState, run_id: &Uuid, workflow_id: Uuid, status: &str) {
    state.event_bus.publish_admin(
        "workflow.run.updated",
        json!({ "run_id": run_id, "workflow_id": workflow_id, "status": status }),
    );
}

async fn execute_run(state: AppState, run_id: Uuid, workflow_id: Uuid) {
    let Ok(_permit) = RUN_SLOTS.acquire().await else {
        return;
    };
    let pool = state.db.pool();
    let (status, summary) = if WorkflowRepo::cancel_requested(pool, run_id)
        .await
        .unwrap_or(false)
    {
        ("cancelled", "开始前已取消".to_owned())
    } else {
        match run_graph(&state, run_id, workflow_id).await {
            Ok(done) => done,
            Err(message) => ("failed", message),
        }
    };
    if let Err(err) = WorkflowRepo::finish_run(pool, run_id, status, &truncate(&summary)).await {
        tracing::error!(%run_id, error = %err, "failed to finish workflow run");
    }
    publish(&state, &run_id, workflow_id, status);
}

fn truncate(s: &str) -> String {
    crate::notifications::truncate_ellipsis(s, MAX_SUMMARY_CHARS)
}

enum Outcome {
    Succeeded { out: Value, branch: Option<String> },
    Failed { message: String },
    Skipped,
}

struct RunningStep {
    index: usize,
    total: usize,
    id: String,
    label: String,
    node_type: String,
}

#[derive(Default)]
struct ProgressState {
    last_emit: Option<Instant>,
    pending: Option<NodeProgress>,
}

struct RunCtx {
    state: AppState,
    run_id: Uuid,
    item_id: Uuid,
    workflow_id: Uuid,
    step: Option<RunningStep>,
    progress: Mutex<ProgressState>,
    cancelled: Arc<AtomicBool>,
}

impl RunCtx {
    async fn persist_progress(&self, step: &RunningStep, p: NodeProgress) {
        let value = json!({
            "step_index": step.index, "step_total": step.total,
            "node_id": step.id, "node_label": step.label, "node_type": step.node_type,
            "done": p.done, "total": p.total, "current": p.current,
            "succeeded": p.succeeded, "failed": p.failed,
        });
        match WorkflowRepo::set_progress(
            self.state.db.pool(),
            self.run_id,
            self.item_id,
            &step.id,
            &value,
        )
        .await
        {
            Ok(()) => self.state.event_bus.publish_admin(
                "workflow.run.progress",
                json!({"run_id": self.run_id, "workflow_id": self.workflow_id, "progress": value}),
            ),
            Err(err) => {
                tracing::warn!(run_id = %self.run_id, error = %err, "failed to save workflow progress");
            }
        }
    }

    async fn flush_progress(&self) {
        if let Some(step) = &self.step
            && let Some(pending) = self.progress.lock().await.pending.take()
        {
            self.persist_progress(step, pending).await;
        }
    }
}

#[async_trait]
impl NodeExecutionContext for RunCtx {
    fn run_id(&self) -> Uuid {
        self.run_id
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    async fn log(&mut self, level: LogLevel, message: &str, context: Value) {
        let level = match level {
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        };
        if let Err(err) =
            WorkflowRepo::log(self.state.db.pool(), self.run_id, level, message, &context).await
        {
            tracing::warn!(run_id = %self.run_id, error = %err, "failed to write workflow log");
        }
    }

    async fn report_progress(&self, mut progress: NodeProgress) {
        let Some(step) = &self.step else { return };
        progress.current = progress.current.map(|text| truncate(&text));
        let mut state = self.progress.lock().await;
        if state
            .last_emit
            .is_some_and(|t| t.elapsed() < PROGRESS_INTERVAL)
            && progress.done != 0
            && !(progress.total > 0 && progress.done == progress.total)
        {
            state.pending = Some(progress);
            return;
        }
        state.pending = None;
        state.last_emit = Some(Instant::now());
        self.persist_progress(step, progress).await;
    }
}

/// Polls the run's cancel flag until it is set.
fn spawn_cancel_watcher(
    state: &AppState,
    run_id: Uuid,
    flag: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    let state = state.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(CANCEL_POLL).await;
            if WorkflowRepo::cancel_requested(state.db.pool(), run_id)
                .await
                .unwrap_or(false)
            {
                flag.store(true, Ordering::Relaxed);
                break;
            }
        }
    })
}

/// Runs the graph snapshot; returns the final status and a one-line summary.
#[allow(clippy::too_many_lines)]
async fn run_graph(
    state: &AppState,
    run_id: Uuid,
    workflow_id: Uuid,
) -> Result<(&'static str, String), String> {
    let pool = state.db.pool();
    let raw = WorkflowRepo::run_graph(pool, run_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("运行记录不存在")?;
    let graph: GraphDefinition =
        serde_json::from_value(raw).map_err(|_| "工作流格式无效".to_owned())?;
    let registry = build_registry(state);
    let order = meridian_workflow::validate_graph(&graph, &registry)
        .map_err(|_| "工作流校验未通过，请打开编辑器修正后再运行".to_owned())?;
    let item_id = WorkflowRepo::begin_run(pool, run_id)
        .await
        .map_err(|e| e.to_string())?;

    publish(state, &run_id, workflow_id, "running");
    let cancelled = Arc::new(AtomicBool::new(false));
    let watcher = spawn_cancel_watcher(state, run_id, Arc::clone(&cancelled));
    let mut ctx = RunCtx {
        state: state.clone(),
        run_id,
        item_id,
        workflow_id,
        step: None,
        progress: Mutex::default(),
        cancelled: Arc::clone(&cancelled),
    };

    let nodes: HashMap<&str, _> = graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut results: HashMap<String, Outcome> = HashMap::new();
    let mut summaries = Vec::new();
    let mut failure: Option<String> = None;

    for (index, node_id) in order.iter().enumerate() {
        if ctx.is_cancelled() {
            break;
        }
        let Some(node) = nodes.get(node_id.as_str()) else {
            continue;
        };
        let Some(executor) = registry.get(&node.node_type) else {
            continue;
        };
        let desc = executor.descriptor();
        let ports = incoming_ports(&graph, node_id, &results);
        let inputs_json = json!(ports);
        let activated = desc.category == NodeCategory::Trigger || !ports.is_empty();
        if !activated || !node.enabled {
            record(
                &ctx,
                node,
                &desc,
                "skipped",
                &inputs_json,
                NodeRecord::default(),
            )
            .await;
            results.insert(node_id.clone(), Outcome::Skipped);
            continue;
        }

        let started = OffsetDateTime::now_utc();
        let clock = Instant::now();
        ctx.step = Some(RunningStep {
            index: index + 1,
            total: order.len(),
            id: node.id.clone(),
            label: node.label.clone(),
            node_type: node.node_type.clone(),
        });
        *ctx.progress.get_mut() = ProgressState::default();
        record(
            &ctx,
            node,
            &desc,
            "running",
            &inputs_json,
            NodeRecord {
                attempts: 1,
                started_at: Some(started),
                ..NodeRecord::default()
            },
        )
        .await;
        ctx.report_progress(NodeProgress {
            current: Some(format!("正在执行：{}", node.label)),
            ..NodeProgress::default()
        })
        .await;
        let (result, attempts) = execute_with_retry(&mut ctx, executor.as_ref(), node, ports).await;
        ctx.flush_progress().await;
        let base = NodeRecord {
            attempts,
            started_at: Some(started),
            duration_ms: Some(i32::try_from(clock.elapsed().as_millis()).unwrap_or(i32::MAX)),
            ..NodeRecord::default()
        };
        let result = match result {
            _ if ctx.is_cancelled() => {
                let rec = NodeRecord {
                    error: Some("已取消"),
                    ..base
                };
                record(&ctx, node, &desc, "cancelled", &inputs_json, rec).await;
                break;
            }
            Outcome::Succeeded { out, branch } => {
                let rec = NodeRecord {
                    outputs: Some(&out),
                    branch: branch.as_deref(),
                    ..base
                };
                record(&ctx, node, &desc, "succeeded", &inputs_json, rec).await;
                // Pass-through steps (branch, delay) repeat their input; only report real work.
                let passthrough = inputs_json.get("in") == Some(&out);
                if let Some(s) = out
                    .get("summary")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && !passthrough)
                {
                    summaries.push(format!("{}：{s}", node.label));
                }
                Outcome::Succeeded { out, branch }
            }
            Outcome::Failed { message } => {
                let rec = NodeRecord {
                    error: Some(&message),
                    ..base
                };
                record(&ctx, node, &desc, "failed_fatal", &inputs_json, rec).await;
                let line = format!("{} 失败：{message}", node.label);
                ctx.log(LogLevel::Error, &line, json!({ "node_id": node_id }))
                    .await;
                match node.on_error_mode {
                    OnErrorMode::Continue => Outcome::Succeeded {
                        out: json!({ "summary": message, "changed": 0, "issues": 1 }),
                        branch: None,
                    },
                    OnErrorMode::RouteErrorEdge => Outcome::Failed { message },
                    OnErrorMode::FailItem => {
                        failure.get_or_insert(line);
                        Outcome::Failed { message }
                    }
                }
            }
            Outcome::Skipped => Outcome::Skipped,
        };
        results.insert(node_id.clone(), result);
    }
    watcher.abort();

    if ctx.is_cancelled() {
        return Ok(("cancelled", "已取消".to_owned()));
    }
    if let Some(message) = failure {
        return Ok(("failed", message));
    }
    let summary = if summaries.is_empty() {
        "没有需要执行的步骤".to_owned()
    } else {
        summaries.join("；")
    };
    Ok(("succeeded", summary))
}

/// Which incoming edges of `node_id` fire, and the value each carries into its input port.
fn incoming_ports(
    graph: &GraphDefinition,
    node_id: &str,
    results: &HashMap<String, Outcome>,
) -> HashMap<String, Value> {
    let mut ports = HashMap::new();
    for edge in graph.edges.iter().filter(|e| e.target == node_id) {
        let carried = match (results.get(&edge.source), &edge.condition) {
            (Some(Outcome::Succeeded { out, .. }), EdgeCondition::Always) => Some(out.clone()),
            (Some(Outcome::Succeeded { out, branch }), EdgeCondition::Branch(b)) => {
                (branch.as_deref() == Some(b.as_str())).then(|| out.clone())
            }
            (Some(Outcome::Failed { message }), EdgeCondition::OnError) => {
                Some(json!({ "summary": message, "changed": 0, "issues": 1 }))
            }
            _ => None,
        };
        if let Some(value) = carried {
            ports.insert(edge.target_port.clone(), value);
        }
    }
    ports
}

/// Runs a node, retrying retryable errors per its policy; returns the outcome and attempts.
async fn execute_with_retry(
    ctx: &mut RunCtx,
    executor: &dyn NodeExecutor,
    node: &GraphNode,
    ports: HashMap<String, Value>,
) -> (Outcome, u16) {
    let max_attempts = node.retry_policy.max_attempts.max(1);
    let mut attempt: u16 = 0;
    loop {
        if ctx.is_cancelled() {
            return (
                Outcome::Failed {
                    message: "已取消".to_owned(),
                },
                attempt,
            );
        }
        attempt += 1;
        let input = NodeInput {
            node_id: node.id.clone(),
            config: node.config.clone(),
            ports: ports.clone(),
            is_dry_run: false,
        };
        let outcome = match executor.execute(ctx, input).await {
            NodeOutcome::Succeeded {
                mut outputs,
                active_branch,
                ..
            } => Outcome::Succeeded {
                out: outputs.remove("out").unwrap_or(Value::Null),
                branch: active_branch,
            },
            NodeOutcome::RetryableError {
                message,
                retry_after_secs,
                ..
            } if attempt < max_attempts && !ctx.is_cancelled() => {
                let wait = retry_after_secs
                    .unwrap_or_else(|| {
                        let base = node.retry_policy.backoff_base_sec;
                        base.saturating_mul(1 << (attempt - 1).min(10))
                    })
                    .min(MAX_BACKOFF_SECS);
                let line = format!(
                    "{} 失败：{message}，{wait} 秒后第 {} 次重试",
                    node.label,
                    attempt + 1
                );
                ctx.log(LogLevel::Warn, &line, json!({ "node_id": node.id }))
                    .await;
                ctx.report_progress(NodeProgress {
                    current: Some(line),
                    ..NodeProgress::default()
                })
                .await;
                for _ in 0..wait {
                    if ctx.is_cancelled() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                continue;
            }
            NodeOutcome::RetryableError { message, .. }
            | NodeOutcome::FatalError { message, .. } => Outcome::Failed { message },
        };
        return (outcome, attempt);
    }
}

/// What gets stored for one node execution besides its identity and inputs.
#[derive(Default)]
struct NodeRecord<'a> {
    attempts: u16,
    outputs: Option<&'a Value>,
    branch: Option<&'a str>,
    error: Option<&'a str>,
    started_at: Option<OffsetDateTime>,
    duration_ms: Option<i32>,
}

async fn record(
    ctx: &RunCtx,
    node: &GraphNode,
    desc: &NodeDescriptor,
    status: &str,
    inputs_json: &Value,
    rec: NodeRecord<'_>,
) {
    let empty = json!({});
    let params = NodeExecutionParams {
        run_id: ctx.run_id,
        item_id: ctx.item_id,
        node_id: &node.id,
        node_type: &node.node_type,
        resource_class: desc.resource_class.as_db_str(),
        status,
        attempts: i16::try_from(rec.attempts).unwrap_or(i16::MAX),
        inputs_json,
        outputs_json: rec.outputs.unwrap_or(&empty),
        active_branch: rec.branch,
        error_message: rec.error,
        duration_ms: rec.duration_ms,
        started_at: rec.started_at,
    };
    if let Err(err) = WorkflowRepo::record_node(ctx.state.db.pool(), &params).await {
        tracing::warn!(run_id = %ctx.run_id, error = %err, "failed to record workflow node");
    } else {
        publish(&ctx.state, &ctx.run_id, ctx.workflow_id, "running");
    }
}
