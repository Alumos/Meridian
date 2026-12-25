//! Core node descriptors, port contracts, resource classes, and execution traits
//! aligned with `DOC-07`.

use std::collections::HashMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// Functional category determining palette grouping and theme accents in the visual editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeCategory {
    Trigger,
    Control,
    Storage,
    Media,
    Delivery,
    Notify,
    Plugin,
}

/// Strongly-typed port contract used for save-time validation and live canvas wiring checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortType {
    /// Batch of candidate files or change records (feeds `ctrl.fan_out`).
    MediaBatch,
    /// Storage node reference (`account_id`, `remote_id`, `pickcode`, `path`, `size`, `sha1`).
    StorageRef,
    /// Lexical and rule-parsed media identity with confidence score.
    ParsedMedia,
    /// Scraped canonical metadata snapshot (`media_source`, `external_id`, aliases).
    ScrapedMedia,
    /// Normalized container/stream summary produced by `ffprobe`.
    ProbeSummary,
    /// Classification and washing evaluation result.
    WashingDecision,
    /// Rendered target naming and move/rename execution plan.
    OrganizePlan,
    /// Boolean control signal.
    Boolean,
    /// General sanitized `JSON` accepted by branching, notifications, or generic plugins.
    JsonAny,
}

impl PortType {
    /// Returns `true` when an output port of `self` can legally wire into `target`.
    #[must_use]
    pub const fn is_compatible_with(self, target: Self) -> bool {
        (self as u8) == (target as u8) || matches!(target, Self::JsonAny)
    }
}

/// Six concurrency resource classes preventing upstream 115 throttling or `CPU`/DB saturation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceClass {
    /// Per-account strict serialization (`1`): cloud move/rename, directory rebuilds, STRM/washing commit.
    CloudWrite,
    /// Global heavy media inspection/processing (`2`): `ffprobe`, thumbnails, hardware transcoding.
    MediaProbe,
    /// Per-account bounded reads (`4`): directory listing, share tree walk, life events.
    CloudRead,
    /// Global external metadata and image `I/O` (`8`): `TMDb`, Bangumi, Douban, image warmups.
    MetadataIo,
    /// `CPU` parsing and `DB` batch work (`max(2, num_cpus / 2)`).
    CpuCompute,
    /// Isolated `Wasmtime` / `Sidecar` plugin sandbox pool (`4`).
    PluginSandbox,
}

impl ResourceClass {
    /// Stable lowercase database identifier matching `workflow_node_executions.resource_class`.
    #[must_use]
    pub const fn as_db_str(self) -> &'static str {
        match self {
            Self::CloudWrite => "cloud_write",
            Self::MediaProbe => "media_probe",
            Self::CloudRead => "cloud_read",
            Self::MetadataIo => "metadata_io",
            Self::CpuCompute => "cpu_compute",
            Self::PluginSandbox => "plugin_sandbox",
        }
    }
}

/// Port declaration exposed on a node descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortSpec {
    pub name: String,
    pub label: String,
    pub port_type: PortType,
    pub required: bool,
}

/// Named conditional branch emitted by routing nodes such as `ctrl.branch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchSpec {
    pub id: String,
    pub label: String,
}

/// Self-describing metadata for a workflow node, driving UI palette, `SDUI` forms, and validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeDescriptor {
    pub node_type: String,
    pub display_name: String,
    pub description: String,
    pub category: NodeCategory,
    pub resource_class: ResourceClass,
    pub inputs: Vec<PortSpec>,
    pub outputs: Vec<PortSpec>,
    pub branches: Vec<BranchSpec>,
    pub config_sdui_schema: Value,
    pub is_idempotent: bool,
    pub is_destructive: bool,
}

/// Per-node retry configuration stored in `graph_json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryPolicy {
    pub max_attempts: u16,
    pub backoff_base_sec: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            backoff_base_sec: 10,
        }
    }
}

/// Error-handling behavior when a node exhausts retries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnErrorMode {
    #[default]
    FailItem,
    Continue,
    RouteErrorEdge,
}

/// Runtime payload passed into [`NodeExecutor::execute`].
#[derive(Debug, Clone)]
pub struct NodeInput {
    pub node_id: String,
    pub config: Value,
    pub ports: HashMap<String, Value>,
    pub is_dry_run: bool,
}

/// Execution outcome emitted by [`NodeExecutor::execute`].
#[derive(Debug, Clone)]
pub enum NodeOutcome {
    Succeeded {
        outputs: HashMap<String, Value>,
        active_branch: Option<String>,
        metrics: Value,
    },
    RetryableError {
        code: String,
        message: String,
        retry_after_secs: Option<u64>,
    },
    FatalError {
        code: String,
        message: String,
    },
}

/// Sanitized log severity recorded per workflow node execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

/// Item counts for one node; a zero total means the work is not countable yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeProgress {
    pub done: usize,
    pub total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub succeeded: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
}

/// Execution context injected by the workflow runtime into each [`NodeExecutor`].
#[async_trait]
pub trait NodeExecutionContext: Send + Sync {
    fn run_id(&self) -> Uuid;
    fn is_cancelled(&self) -> bool;
    async fn log(&mut self, level: LogLevel, message: &str, context: Value);
    async fn report_progress(&self, _progress: NodeProgress) {}
}

/// Trait implemented by every built-in and plugin-bridged DAG node.
#[async_trait]
pub trait NodeExecutor: Send + Sync {
    fn descriptor(&self) -> NodeDescriptor;

    /// Validates node-specific configuration before a workflow is saved or activated.
    fn validate_config(&self, config: &Value) -> Result<(), String>;

    /// Executes one node step for a single workflow item (or root pre-fanout item).
    async fn execute(&self, ctx: &mut dyn NodeExecutionContext, input: NodeInput) -> NodeOutcome;
}
