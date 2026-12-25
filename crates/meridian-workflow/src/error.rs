//! Error and static validation issue types for `meridian-workflow`.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Structured diagnostic returned when static DAG validation detects a graph error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub code: String,
    pub node_id: Option<String>,
    pub edge_id: Option<String>,
    pub message: String,
}

impl ValidationIssue {
    /// Creates a node-scoped validation issue.
    #[must_use]
    pub fn node(
        code: impl Into<String>,
        node_id: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            node_id: Some(node_id.into()),
            edge_id: None,
            message: message.into(),
        }
    }

    /// Creates an edge-scoped validation issue.
    #[must_use]
    pub fn edge(
        code: impl Into<String>,
        edge_id: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            node_id: None,
            edge_id: Some(edge_id.into()),
            message: message.into(),
        }
    }

    /// Creates a graph-wide validation issue.
    #[must_use]
    pub fn graph(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            node_id: None,
            edge_id: None,
            message: message.into(),
        }
    }
}

/// Top-level error type returned by `meridian-workflow` operations.
#[derive(Debug, Error)]
pub enum WorkflowError {
    /// Graph failed one or more static validation checks.
    #[error("workflow graph validation failed with {0:?}")]
    Validation(Vec<ValidationIssue>),

    /// Attempted to register a duplicate `node_type` in [`crate::NodeRegistry`].
    #[error("node type `{0}` is already registered")]
    NodeAlreadyRegistered(String),
}
