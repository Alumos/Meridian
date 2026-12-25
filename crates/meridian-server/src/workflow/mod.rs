//! Visual DAG workflows (`FR-06`): built-in nodes, in-process runner, scheduler and the
//! preset workflows that keep the system healthy.

pub mod nodes;
pub mod presets;
pub mod runner;
pub mod scheduler;

use meridian_workflow::{GraphDefinition, NodeRegistry, Schedule, ValidationIssue};
use serde::Serialize;
use serde_json::{Value, json};
use time::OffsetDateTime;

pub use nodes::build_registry;
pub use runner::start_run;
pub use scheduler::spawn_workflow_scheduler;

/// The schedule a workflow's trigger node asks for, if it is a timed one.
#[must_use]
pub fn schedule_of(trigger_spec: &Value) -> Option<Schedule> {
    if trigger_spec.get("kind").and_then(Value::as_str) != Some("schedule") {
        return None;
    }
    serde_json::from_value(trigger_spec.clone()).ok()
}

/// `workflows.trigger_spec` derived from the graph's enabled trigger node.
#[must_use]
pub fn trigger_spec_of(graph: &GraphDefinition) -> Value {
    let trigger = graph
        .nodes
        .iter()
        .find(|n| n.enabled && n.node_type == "trigger.schedule");
    match trigger.and_then(|n| serde_json::from_value::<Schedule>(n.config.clone()).ok()) {
        Some(schedule) => {
            let mut spec = serde_json::to_value(schedule).unwrap_or_else(|_| json!({}));
            spec["kind"] = json!("schedule");
            spec
        }
        None => json!({ "kind": "manual" }),
    }
}

/// When the scheduler will next start this workflow (`None` for manual or disabled ones).
#[must_use]
pub fn next_run_at(
    trigger_spec: &Value,
    enabled: bool,
    updated_at: OffsetDateTime,
    last_scheduled: Option<OffsetDateTime>,
) -> Option<OffsetDateTime> {
    if !enabled {
        return None;
    }
    let schedule = schedule_of(trigger_spec)?;
    let anchor = last_scheduled.map_or(updated_at, |t| t.max(updated_at));
    schedule.next_run_after(anchor)
}

/// Human summary of a trigger for the list ("每天 04:00", "手动").
#[must_use]
pub fn trigger_summary(trigger_spec: &Value) -> String {
    schedule_of(trigger_spec).map_or_else(|| "手动".to_owned(), |s| s.summary())
}

/// A validation problem as shown in the editor.
#[derive(Debug, Clone, Serialize)]
pub struct GraphIssue {
    pub node_id: Option<String>,
    pub edge_id: Option<String>,
    pub message: String,
}

/// Turns validator issues into Chinese messages naming the node by its canvas label.
#[must_use]
pub fn localize_issues(graph: &GraphDefinition, issues: Vec<ValidationIssue>) -> Vec<GraphIssue> {
    let label = |id: &Option<String>| {
        id.as_deref()
            .and_then(|id| graph.nodes.iter().find(|n| n.id == id))
            .map_or_else(|| "某个步骤".to_owned(), |n| format!("「{}」", n.label))
    };
    issues
        .into_iter()
        .map(|issue| {
            let who = label(&issue.node_id);
            let message = match issue.code.as_str() {
                "MISSING_TRIGGER" => "需要一个触发方式（定时或手动）".to_owned(),
                "MULTIPLE_TRIGGERS" => "只能有一个触发方式".to_owned(),
                "MISSING_REQUIRED_INPUT" => format!("{who}没有连上前一步"),
                "CYCLE_DETECTED" => format!("{who}形成了循环，工作流必须单向执行"),
                "SELF_LOOP_EDGE" => "步骤不能连回自己".to_owned(),
                "UNKNOWN_NODE_TYPE" => format!("{who}是不认识的步骤类型"),
                "INVALID_NODE_CONFIG" => {
                    let reason = issue.message.rsplit(": ").next().unwrap_or_default();
                    format!("{who}的设置有误：{reason}")
                }
                "UNSAFE_DESTRUCTIVE_PATH" => format!("{who}会删除或移动文件，必须先经过确认步骤"),
                "DUPLICATE_NODE_ID" | "EMPTY_NODE_ID" | "DUPLICATE_EDGE_ID" | "EMPTY_EDGE_ID" => {
                    "画布数据有重复或缺失的编号，请刷新后重试".to_owned()
                }
                "MISSING_EDGE_ENDPOINT"
                | "UNKNOWN_SOURCE_PORT"
                | "UNKNOWN_TARGET_PORT"
                | "PORT_TYPE_MISMATCH" => "有一条连线没有连到有效的步骤上".to_owned(),
                "INVALID_SCHEMA_VERSION" => "工作流版本不受支持".to_owned(),
                _ => issue.message,
            };
            GraphIssue {
                node_id: issue.node_id,
                edge_id: issue.edge_id,
                message,
            }
        })
        .collect()
}

/// Validates a graph and returns the editor-facing issues (empty when it is valid).
#[must_use]
pub fn check_graph(graph: &GraphDefinition, registry: &NodeRegistry) -> Vec<GraphIssue> {
    match meridian_workflow::validate_graph(graph, registry) {
        Ok(_) => Vec::new(),
        Err(meridian_workflow::WorkflowError::Validation(issues)) => localize_issues(graph, issues),
        Err(other) => vec![GraphIssue {
            node_id: None,
            edge_id: None,
            message: other.to_string(),
        }],
    }
}
