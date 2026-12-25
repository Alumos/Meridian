//! Dynamic workflow node registry powering `/api/v1/workflows/nodes/catalog`
//! and runtime execution dispatch.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::error::WorkflowError;
use crate::types::{NodeDescriptor, NodeExecutor};

/// Thread-safe registry of built-in and plugin-backed workflow [`NodeExecutor`] instances.
#[derive(Default)]
pub struct NodeRegistry {
    executors: BTreeMap<String, Arc<dyn NodeExecutor>>,
}

impl NodeRegistry {
    /// Creates an empty node registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a node executor under its `descriptor().node_type`.
    pub fn register(&mut self, executor: Arc<dyn NodeExecutor>) -> Result<(), WorkflowError> {
        let node_type = executor.descriptor().node_type;
        if self.executors.contains_key(&node_type) {
            return Err(WorkflowError::NodeAlreadyRegistered(node_type));
        }
        self.executors.insert(node_type, executor);
        Ok(())
    }

    /// Looks up a registered executor by `node_type`.
    #[must_use]
    pub fn get(&self, node_type: &str) -> Option<&Arc<dyn NodeExecutor>> {
        self.executors.get(node_type)
    }

    /// Returns deterministic descriptors sorted by `node_type` for frontend palette rendering.
    #[must_use]
    pub fn catalog(&self) -> Vec<NodeDescriptor> {
        self.executors.values().map(|e| e.descriptor()).collect()
    }
}
