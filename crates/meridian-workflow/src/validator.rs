//! Save-time static validation for DAG workflow graphs (`DOC-07` §3.3).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use crate::error::{ValidationIssue, WorkflowError};
use crate::graph::{GRAPH_SCHEMA_VERSION_V1, GraphDefinition, GraphEdge, GraphNode};
use crate::registry::NodeRegistry;
use crate::types::{NodeCategory, NodeDescriptor};

/// Node types allowed to gate downstream destructive actions (e.g., recycling files).
const SAFE_DESTRUCTIVE_GUARDS: &[&str] = &[
    "ctrl.manual_approval",
    "media.washing_decide",
    "media.dedup_scan",
];

/// Runs all 5 static DAG checks and returns enabled node IDs in deterministic `Kahn`
/// topological order when valid.
pub fn validate_graph(
    graph: &GraphDefinition,
    registry: &NodeRegistry,
) -> Result<Vec<String>, WorkflowError> {
    let mut issues = Vec::new();

    if graph.schema_version != GRAPH_SCHEMA_VERSION_V1 {
        issues.push(ValidationIssue::graph(
            "INVALID_SCHEMA_VERSION",
            format!(
                "unsupported graph schema_version `{}`; expected `{GRAPH_SCHEMA_VERSION_V1}`",
                graph.schema_version
            ),
        ));
    }

    let (nodes_by_id, descriptors_by_id) = collect_and_validate_nodes(graph, registry, &mut issues);
    let active_edges =
        validate_edges_and_ports(graph, &nodes_by_id, &descriptors_by_id, &mut issues);

    let trigger_id = validate_triggers_and_required_inputs(
        graph,
        &descriptors_by_id,
        &active_edges,
        &mut issues,
    );

    let topo_order = check_acyclic_kahn(graph, &nodes_by_id, &active_edges, &mut issues);

    if topo_order.is_some()
        && let Some(entry_id) = trigger_id
    {
        validate_destructive_guards(
            graph,
            &entry_id,
            &nodes_by_id,
            &descriptors_by_id,
            &active_edges,
            &mut issues,
        );
    }

    if issues.is_empty() {
        Ok(topo_order.unwrap_or_default())
    } else {
        Err(WorkflowError::Validation(issues))
    }
}

fn collect_and_validate_nodes<'a>(
    graph: &'a GraphDefinition,
    registry: &NodeRegistry,
    issues: &mut Vec<ValidationIssue>,
) -> (
    HashMap<&'a str, &'a GraphNode>,
    HashMap<&'a str, NodeDescriptor>,
) {
    let mut nodes_by_id = HashMap::with_capacity(graph.nodes.len());
    let mut descriptors_by_id = HashMap::with_capacity(graph.nodes.len());

    for node in &graph.nodes {
        let trimmed_id = node.id.trim();
        if trimmed_id.is_empty() {
            issues.push(ValidationIssue::graph(
                "EMPTY_NODE_ID",
                "workflow node id cannot be empty",
            ));
            continue;
        }
        if nodes_by_id.insert(trimmed_id, node).is_some() {
            issues.push(ValidationIssue::node(
                "DUPLICATE_NODE_ID",
                trimmed_id,
                format!("duplicate node id `{trimmed_id}`"),
            ));
            continue;
        }

        match registry.get(&node.node_type) {
            Some(executor) => {
                if let Err(err) = executor.validate_config(&node.config) {
                    issues.push(ValidationIssue::node(
                        "INVALID_NODE_CONFIG",
                        trimmed_id,
                        format!("invalid configuration for `{}`: {err}", node.node_type),
                    ));
                }
                descriptors_by_id.insert(trimmed_id, executor.descriptor());
            }
            None => {
                issues.push(ValidationIssue::node(
                    "UNKNOWN_NODE_TYPE",
                    trimmed_id,
                    format!("node type `{}` is not registered", node.node_type),
                ));
            }
        }
    }

    (nodes_by_id, descriptors_by_id)
}

fn validate_edges_and_ports<'a>(
    graph: &'a GraphDefinition,
    nodes_by_id: &HashMap<&'a str, &'a GraphNode>,
    descriptors_by_id: &HashMap<&'a str, NodeDescriptor>,
    issues: &mut Vec<ValidationIssue>,
) -> Vec<&'a GraphEdge> {
    let mut seen_edge_ids = HashSet::with_capacity(graph.edges.len());
    let mut active_edges = Vec::new();

    for edge in &graph.edges {
        let edge_id = edge.id.trim();
        if edge_id.is_empty() {
            issues.push(ValidationIssue::graph(
                "EMPTY_EDGE_ID",
                "workflow edge id cannot be empty",
            ));
            continue;
        }
        if !seen_edge_ids.insert(edge_id) {
            issues.push(ValidationIssue::edge(
                "DUPLICATE_EDGE_ID",
                edge_id,
                format!("duplicate edge id `{edge_id}`"),
            ));
            continue;
        }

        let Some(src_node) = nodes_by_id.get(edge.source.as_str()) else {
            issues.push(ValidationIssue::edge(
                "MISSING_EDGE_ENDPOINT",
                edge_id,
                format!("edge source node `{}` does not exist", edge.source),
            ));
            continue;
        };
        let Some(dst_node) = nodes_by_id.get(edge.target.as_str()) else {
            issues.push(ValidationIssue::edge(
                "MISSING_EDGE_ENDPOINT",
                edge_id,
                format!("edge target node `{}` does not exist", edge.target),
            ));
            continue;
        };

        if edge.source == edge.target {
            issues.push(ValidationIssue::edge(
                "SELF_LOOP_EDGE",
                edge_id,
                format!("node `{}` cannot connect directly to itself", edge.source),
            ));
        }

        if !src_node.enabled || !dst_node.enabled {
            continue;
        }

        let Some(src_desc) = descriptors_by_id.get(edge.source.as_str()) else {
            continue;
        };
        let Some(dst_desc) = descriptors_by_id.get(edge.target.as_str()) else {
            continue;
        };

        let src_port = src_desc.outputs.iter().find(|p| p.name == edge.source_port);
        let dst_port = dst_desc.inputs.iter().find(|p| p.name == edge.target_port);

        match (src_port, dst_port) {
            (None, _) => {
                issues.push(ValidationIssue::edge(
                    "UNKNOWN_SOURCE_PORT",
                    edge_id,
                    format!(
                        "node `{}` (`{}`) has no output port `{}`",
                        edge.source, src_desc.node_type, edge.source_port
                    ),
                ));
            }
            (_, None) => {
                issues.push(ValidationIssue::edge(
                    "UNKNOWN_TARGET_PORT",
                    edge_id,
                    format!(
                        "node `{}` (`{}`) has no input port `{}`",
                        edge.target, dst_desc.node_type, edge.target_port
                    ),
                ));
            }
            (Some(out_p), Some(in_p)) => {
                if !out_p.port_type.is_compatible_with(in_p.port_type) {
                    issues.push(ValidationIssue::edge(
                        "PORT_TYPE_MISMATCH",
                        edge_id,
                        format!(
                            "incompatible port types: `{}.{}` ({:?}) cannot feed `{}.{}` ({:?})",
                            edge.source,
                            edge.source_port,
                            out_p.port_type,
                            edge.target,
                            edge.target_port,
                            in_p.port_type
                        ),
                    ));
                }
            }
        }

        active_edges.push(edge);
    }

    active_edges
}

fn validate_triggers_and_required_inputs<'a>(
    graph: &'a GraphDefinition,
    descriptors_by_id: &HashMap<&'a str, NodeDescriptor>,
    active_edges: &[&'a GraphEdge],
    issues: &mut Vec<ValidationIssue>,
) -> Option<String> {
    let mut triggers = Vec::new();
    let mut wired_inputs: HashMap<&str, HashSet<&str>> = HashMap::new();

    for edge in active_edges {
        wired_inputs
            .entry(edge.target.as_str())
            .or_default()
            .insert(edge.target_port.as_str());
    }

    for node in graph.nodes.iter().filter(|n| n.enabled) {
        let Some(desc) = descriptors_by_id.get(node.id.as_str()) else {
            continue;
        };
        if desc.category == NodeCategory::Trigger {
            triggers.push(node.id.clone());
            continue;
        }

        let connected = wired_inputs.get(node.id.as_str());
        for port in &desc.inputs {
            if port.required && !connected.is_some_and(|set| set.contains(port.name.as_str())) {
                issues.push(ValidationIssue::node(
                    "MISSING_REQUIRED_INPUT",
                    &node.id,
                    format!(
                        "required input port `{}` on node `{}` (`{}`) is not connected",
                        port.name, node.id, desc.node_type
                    ),
                ));
            }
        }
    }

    match triggers.len() {
        0 => {
            issues.push(ValidationIssue::graph(
                "MISSING_TRIGGER",
                "workflow must contain exactly one enabled trigger node",
            ));
            None
        }
        1 => triggers.into_iter().next(),
        _ => {
            for extra in triggers.iter().skip(1) {
                issues.push(ValidationIssue::node(
                    "MULTIPLE_TRIGGERS",
                    extra,
                    "workflow can only have one enabled entry trigger node",
                ));
            }
            triggers.into_iter().next()
        }
    }
}

fn check_acyclic_kahn<'a>(
    graph: &'a GraphDefinition,
    nodes_by_id: &HashMap<&'a str, &'a GraphNode>,
    active_edges: &[&'a GraphEdge],
    issues: &mut Vec<ValidationIssue>,
) -> Option<Vec<String>> {
    let enabled_ids: BTreeSet<&str> = graph
        .nodes
        .iter()
        .filter(|n| n.enabled && nodes_by_id.contains_key(n.id.as_str()))
        .map(|n| n.id.as_str())
        .collect();

    let mut in_degree: BTreeMap<&str, usize> =
        enabled_ids.iter().map(|&id| (id, 0_usize)).collect();
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();

    for edge in active_edges {
        if enabled_ids.contains(edge.source.as_str())
            && enabled_ids.contains(edge.target.as_str())
            && edge.source != edge.target
        {
            *in_degree.entry(edge.target.as_str()).or_insert(0) += 1;
            adj.entry(edge.source.as_str())
                .or_default()
                .push(edge.target.as_str());
        }
    }

    let mut ready: BTreeSet<&str> = in_degree
        .iter()
        .filter_map(|(&id, &deg)| (deg == 0).then_some(id))
        .collect();
    let mut order = Vec::with_capacity(enabled_ids.len());

    while let Some(curr) = ready.pop_first() {
        order.push(curr.to_owned());
        if let Some(neighbors) = adj.get(curr) {
            for &next in neighbors {
                if let Some(deg) = in_degree.get_mut(next) {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.insert(next);
                    }
                }
            }
        }
    }

    if order.len() < enabled_ids.len() {
        for (node_id, deg) in in_degree {
            if deg > 0 {
                issues.push(ValidationIssue::node(
                    "CYCLE_DETECTED",
                    node_id,
                    format!("node `{node_id}` participates in or depends on a cycle"),
                ));
            }
        }
        None
    } else {
        Some(order)
    }
}

fn validate_destructive_guards<'a>(
    graph: &'a GraphDefinition,
    trigger_id: &str,
    nodes_by_id: &HashMap<&'a str, &'a GraphNode>,
    descriptors_by_id: &HashMap<&'a str, NodeDescriptor>,
    active_edges: &[&'a GraphEdge],
    issues: &mut Vec<ValidationIssue>,
) {
    let destructive_nodes: Vec<&GraphNode> = graph
        .nodes
        .iter()
        .filter(|n| {
            n.enabled
                && descriptors_by_id
                    .get(n.id.as_str())
                    .is_some_and(|d| d.is_destructive)
        })
        .collect();

    if destructive_nodes.is_empty() {
        return;
    }

    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in active_edges {
        adj.entry(edge.source.as_str())
            .or_default()
            .push(edge.target.as_str());
    }

    // Traverse from the entry trigger while stopping at any safety guard node.
    // If a destructive node is still reachable without passing through a guard,
    // an unguarded path exists.
    let unguarded_reachable = reachable_from(trigger_id, &adj, |curr| {
        nodes_by_id
            .get(curr)
            .is_some_and(|n| SAFE_DESTRUCTIVE_GUARDS.contains(&n.node_type.as_str()))
    });
    // Also compute full reachability from trigger so isolated destructive nodes are rejected.
    let all_reachable = reachable_from(trigger_id, &adj, |_| false);

    for node in destructive_nodes {
        let id = node.id.as_str();
        if unguarded_reachable.contains(id) || !all_reachable.contains(id) {
            issues.push(ValidationIssue::node(
                "UNSAFE_DESTRUCTIVE_PATH",
                id,
                format!(
                    "destructive node `{id}` (`{}`) must be gated by one of {SAFE_DESTRUCTIVE_GUARDS:?} on every execution path",
                    node.node_type
                ),
            ));
        }
    }
}

fn reachable_from<'a>(
    start: &'a str,
    adj: &HashMap<&'a str, Vec<&'a str>>,
    stop_at: impl Fn(&str) -> bool,
) -> HashSet<&'a str> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(start);
    queue.push_back(start);
    while let Some(curr) = queue.pop_front() {
        if stop_at(curr) {
            continue;
        }
        if let Some(neighbors) = adj.get(curr) {
            for &next in neighbors {
                if visited.insert(next) {
                    queue.push_back(next);
                }
            }
        }
    }
    visited
}
