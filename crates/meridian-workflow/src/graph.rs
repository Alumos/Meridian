//! `graph_json` v1.0 schema models for visual DAG workflows.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::types::{OnErrorMode, RetryPolicy};

/// Supported `graph_json` schema version.
pub const GRAPH_SCHEMA_VERSION_V1: &str = "1.0";

/// Top-level visual workflow graph persisted in `workflows.graph_json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphDefinition {
    pub schema_version: String,
    #[serde(default)]
    pub viewport: Viewport,
    #[serde(default)]
    pub variables: Value,
    #[serde(default)]
    pub nodes: Vec<GraphNode>,
    #[serde(default)]
    pub edges: Vec<GraphEdge>,
}

/// Canvas viewport state saved for seamless reopening in `@xyflow/react`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Viewport {
    pub x: f64,
    pub y: f64,
    pub zoom: f64,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            zoom: 1.0,
        }
    }
}

/// 2D node coordinates in the visual canvas.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub x: f64,
    pub y: f64,
}

/// Single node instance placed in a workflow graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    pub label: String,
    #[serde(default)]
    pub position: Position,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub config: Value,
    #[serde(default)]
    pub retry_policy: RetryPolicy,
    #[serde(default)]
    pub on_error_mode: OnErrorMode,
}

const fn default_true() -> bool {
    true
}

/// Directed edge connecting an output port to a compatible input port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub id: String,
    pub source: String,
    pub source_port: String,
    pub target: String,
    pub target_port: String,
    #[serde(default)]
    pub condition: EdgeCondition,
    #[serde(default)]
    pub mapping: BTreeMap<String, String>,
}

/// Condition controlling whether a downstream edge fires after its source node completes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum EdgeCondition {
    #[default]
    Always,
    Branch(String),
    OnError,
}

impl EdgeCondition {
    #[must_use]
    pub(crate) fn as_wire_str(&self) -> String {
        match self {
            Self::Always => "always".to_owned(),
            Self::Branch(name) => format!("branch:{name}"),
            Self::OnError => "on_error".to_owned(),
        }
    }

    pub(crate) fn parse_wire_str(raw: &str) -> Result<Self, String> {
        if raw == "always" {
            Ok(Self::Always)
        } else if raw == "on_error" {
            Ok(Self::OnError)
        } else if let Some(branch) = raw.strip_prefix("branch:") {
            let trimmed = branch.trim();
            if trimmed.is_empty() {
                Err("branch condition name cannot be empty".to_owned())
            } else {
                Ok(Self::Branch(trimmed.to_owned()))
            }
        } else {
            Err(format!("unsupported edge condition `{raw}`"))
        }
    }
}

impl Serialize for EdgeCondition {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_wire_str())
    }
}

impl<'de> Deserialize<'de> for EdgeCondition {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse_wire_str(&raw).map_err(serde::de::Error::custom)
    }
}
