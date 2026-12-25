//! Domain-agnostic visual DAG workflow engine, node registry, and static graph
//! validator for Meridian (`DOC-07`).

pub mod error;
pub mod graph;
pub mod registry;
pub mod schedule;
pub mod types;
pub mod validator;

pub use error::{ValidationIssue, WorkflowError};
pub use graph::{
    EdgeCondition, GRAPH_SCHEMA_VERSION_V1, GraphDefinition, GraphEdge, GraphNode, Position,
    Viewport,
};
pub use registry::NodeRegistry;
pub use schedule::{MIN_INTERVAL_MINUTES, Schedule};
pub use types::{
    BranchSpec, LogLevel, NodeCategory, NodeDescriptor, NodeExecutionContext, NodeExecutor,
    NodeInput, NodeOutcome, NodeProgress, OnErrorMode, PortSpec, PortType, ResourceClass,
    RetryPolicy,
};
pub use validator::validate_graph;

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Arc;

    use async_trait::async_trait;
    use serde_json::{Value, json};

    use super::*;

    struct StubNode {
        desc: NodeDescriptor,
        reject_empty_cfg: bool,
    }

    #[async_trait]
    impl NodeExecutor for StubNode {
        fn descriptor(&self) -> NodeDescriptor {
            self.desc.clone()
        }

        fn validate_config(&self, config: &Value) -> Result<(), String> {
            if self.reject_empty_cfg && config.as_object().is_none_or(serde_json::Map::is_empty) {
                return Err("configuration object must not be empty".to_owned());
            }
            Ok(())
        }

        async fn execute(
            &self,
            _ctx: &mut dyn NodeExecutionContext,
            _input: NodeInput,
        ) -> NodeOutcome {
            NodeOutcome::Succeeded {
                outputs: HashMap::new(),
                active_branch: None,
                metrics: json!({}),
            }
        }
    }

    fn port(name: &str, port_type: PortType, required: bool) -> PortSpec {
        PortSpec {
            name: name.to_owned(),
            label: name.to_owned(),
            port_type,
            required,
        }
    }

    fn make_node(
        node_type: &str,
        category: NodeCategory,
        inputs: Vec<PortSpec>,
        outputs: Vec<PortSpec>,
        is_destructive: bool,
    ) -> Arc<dyn NodeExecutor> {
        Arc::new(StubNode {
            desc: NodeDescriptor {
                node_type: node_type.to_owned(),
                display_name: node_type.to_owned(),
                description: String::new(),
                category,
                resource_class: ResourceClass::CpuCompute,
                inputs,
                outputs,
                branches: Vec::new(),
                config_sdui_schema: json!({}),
                is_idempotent: !is_destructive,
                is_destructive,
            },
            reject_empty_cfg: false,
        })
    }

    fn build_standard_registry() -> NodeRegistry {
        let mut reg = NodeRegistry::new();
        reg.register(make_node(
            "trigger.p115_life",
            NodeCategory::Trigger,
            vec![],
            vec![port("batch", PortType::MediaBatch, false)],
            false,
        ))
        .expect("reg");
        reg.register(make_node(
            "ctrl.fan_out",
            NodeCategory::Control,
            vec![port("batch", PortType::MediaBatch, true)],
            vec![port("item", PortType::StorageRef, false)],
            false,
        ))
        .expect("reg");
        reg.register(make_node(
            "media.recognize",
            NodeCategory::Media,
            vec![port("source_ref", PortType::StorageRef, true)],
            vec![port("parsed", PortType::ParsedMedia, false)],
            false,
        ))
        .expect("reg");
        reg.register(make_node(
            "media.scrape",
            NodeCategory::Media,
            vec![port("parsed", PortType::ParsedMedia, true)],
            vec![port("scraped", PortType::ScrapedMedia, false)],
            false,
        ))
        .expect("reg");
        reg.register(make_node(
            "media.washing_decide",
            NodeCategory::Media,
            vec![port("scraped", PortType::ScrapedMedia, true)],
            vec![port("decision", PortType::WashingDecision, false)],
            false,
        ))
        .expect("reg");
        reg.register(make_node(
            "ctrl.branch_bool",
            NodeCategory::Control,
            vec![port("data", PortType::JsonAny, true)],
            vec![port("flag", PortType::Boolean, false)],
            false,
        ))
        .expect("reg");
        reg.register(make_node(
            "ctrl.manual_approval",
            NodeCategory::Control,
            vec![port("plan", PortType::JsonAny, true)],
            vec![port("approved", PortType::JsonAny, false)],
            false,
        ))
        .expect("reg");
        reg.register(make_node(
            "storage.recycle_old",
            NodeCategory::Storage,
            vec![port("plan", PortType::JsonAny, true)],
            vec![port("done", PortType::JsonAny, false)],
            true,
        ))
        .expect("reg");
        reg.register(make_node(
            "plugin.notifier",
            NodeCategory::Plugin,
            vec![port("input", PortType::JsonAny, true)],
            vec![port("output", PortType::JsonAny, false)],
            false,
        ))
        .expect("reg");
        reg
    }

    fn gnode(id: &str, node_type: &str) -> GraphNode {
        GraphNode {
            id: id.to_owned(),
            node_type: node_type.to_owned(),
            label: id.to_owned(),
            position: Position::default(),
            enabled: true,
            config: json!({}),
            retry_policy: RetryPolicy::default(),
            on_error_mode: OnErrorMode::FailItem,
        }
    }

    fn gedge(id: &str, s: &str, sp: &str, t: &str, tp: &str) -> GraphEdge {
        GraphEdge {
            id: id.to_owned(),
            source: s.to_owned(),
            source_port: sp.to_owned(),
            target: t.to_owned(),
            target_port: tp.to_owned(),
            condition: EdgeCondition::Always,
            mapping: BTreeMap::new(),
        }
    }

    fn base_graph(nodes: Vec<GraphNode>, edges: Vec<GraphEdge>) -> GraphDefinition {
        GraphDefinition {
            schema_version: GRAPH_SCHEMA_VERSION_V1.to_owned(),
            viewport: Viewport::default(),
            variables: json!({}),
            nodes,
            edges,
        }
    }

    #[test]
    fn valid_multi_branch_dag_returns_topological_order() {
        let reg = build_standard_registry();
        let graph = base_graph(
            vec![
                gnode("t", "trigger.p115_life"),
                gnode("fan", "ctrl.fan_out"),
                gnode("rec", "media.recognize"),
                gnode("scr", "media.scrape"),
                gnode("wsh", "media.washing_decide"),
                gnode("ntf", "plugin.notifier"),
            ],
            vec![
                gedge("e1", "t", "batch", "fan", "batch"),
                gedge("e2", "fan", "item", "rec", "source_ref"),
                gedge("e3", "rec", "parsed", "scr", "parsed"),
                gedge("e4", "scr", "scraped", "wsh", "scraped"),
                // ScrapedMedia -> JsonAny must be allowed by PortType compatibility
                gedge("e5", "scr", "scraped", "ntf", "input"),
            ],
        );

        let order = validate_graph(&graph, &reg).expect("valid graph");
        assert_eq!(order.len(), 6);
        let pos = |id: &str| order.iter().position(|n| n == id).expect("present");
        assert!(pos("t") < pos("fan"));
        assert!(pos("fan") < pos("rec"));
        assert!(pos("rec") < pos("scr"));
        assert!(pos("scr") < pos("wsh"));
        assert!(pos("scr") < pos("ntf"));
    }

    #[test]
    fn rejects_cycle_with_cycle_detected_issues() {
        let reg = build_standard_registry();
        let graph = base_graph(
            vec![
                gnode("t", "trigger.p115_life"),
                gnode("fan", "ctrl.fan_out"),
                gnode("a", "plugin.notifier"),
                gnode("b", "plugin.notifier"),
            ],
            vec![
                gedge("e1", "t", "batch", "fan", "batch"),
                gedge("e2", "fan", "item", "a", "input"),
                gedge("e3", "a", "output", "b", "input"),
                gedge("e4", "b", "output", "a", "input"),
            ],
        );

        let Err(WorkflowError::Validation(issues)) = validate_graph(&graph, &reg) else {
            panic!("expected validation error");
        };
        assert!(issues.iter().any(|i| i.code == "CYCLE_DETECTED"));
    }

    #[test]
    fn rejects_incompatible_port_types_and_allows_json_any_sink() {
        let reg = build_standard_registry();
        let graph = base_graph(
            vec![
                gnode("t", "trigger.p115_life"),
                gnode("b", "ctrl.branch_bool"),
                gnode("rec", "media.recognize"),
            ],
            vec![
                gedge("e1", "t", "batch", "b", "data"),
                // Boolean -> StorageRef is incompatible
                gedge("e2", "b", "flag", "rec", "source_ref"),
            ],
        );

        let Err(WorkflowError::Validation(issues)) = validate_graph(&graph, &reg) else {
            panic!("expected port mismatch");
        };
        assert!(issues.iter().any(|i| i.code == "PORT_TYPE_MISMATCH"));
    }

    #[test]
    fn rejects_unknown_node_type_and_invalid_config() {
        let mut reg = build_standard_registry();
        reg.register(Arc::new(StubNode {
            desc: NodeDescriptor {
                node_type: "media.strict_cfg".to_owned(),
                display_name: "Strict".to_owned(),
                description: String::new(),
                category: NodeCategory::Media,
                resource_class: ResourceClass::CpuCompute,
                inputs: vec![port("in", PortType::JsonAny, true)],
                outputs: vec![],
                branches: vec![],
                config_sdui_schema: json!({}),
                is_idempotent: true,
                is_destructive: false,
            },
            reject_empty_cfg: true,
        }))
        .expect("reg");

        let graph = base_graph(
            vec![
                gnode("t", "trigger.p115_life"),
                gnode("s", "media.strict_cfg"),
                gnode("u", "does.not.exist"),
            ],
            vec![gedge("e1", "t", "batch", "s", "in")],
        );

        let Err(WorkflowError::Validation(issues)) = validate_graph(&graph, &reg) else {
            panic!("expected validation errors");
        };
        assert!(issues.iter().any(|i| i.code == "INVALID_NODE_CONFIG"));
        assert!(issues.iter().any(|i| i.code == "UNKNOWN_NODE_TYPE"));
    }

    #[test]
    fn rejects_missing_and_multiple_triggers() {
        let reg = build_standard_registry();

        let no_trigger = base_graph(vec![gnode("n", "plugin.notifier")], vec![]);
        let Err(WorkflowError::Validation(issues_none)) = validate_graph(&no_trigger, &reg) else {
            panic!("expected missing trigger");
        };
        assert!(issues_none.iter().any(|i| i.code == "MISSING_TRIGGER"));

        let two_triggers = base_graph(
            vec![
                gnode("t1", "trigger.p115_life"),
                gnode("t2", "trigger.p115_life"),
            ],
            vec![],
        );
        let Err(WorkflowError::Validation(issues_many)) = validate_graph(&two_triggers, &reg)
        else {
            panic!("expected multiple triggers");
        };
        assert!(issues_many.iter().any(|i| i.code == "MULTIPLE_TRIGGERS"));
    }

    #[test]
    fn rejects_missing_required_input_port() {
        let reg = build_standard_registry();
        let graph = base_graph(
            vec![
                gnode("t", "trigger.p115_life"),
                gnode("fan", "ctrl.fan_out"),
            ],
            vec![],
        );

        let Err(WorkflowError::Validation(issues)) = validate_graph(&graph, &reg) else {
            panic!("expected missing required input");
        };
        assert!(issues.iter().any(|i| i.code == "MISSING_REQUIRED_INPUT"));
    }

    #[test]
    fn blocks_unguarded_destructive_path_even_if_another_path_is_guarded() {
        let reg = build_standard_registry();

        // 1. Direct unguarded path: trigger -> recycle_old
        let direct = base_graph(
            vec![
                gnode("t", "trigger.p115_life"),
                gnode("del", "storage.recycle_old"),
            ],
            vec![gedge("e1", "t", "batch", "del", "plan")],
        );
        let Err(WorkflowError::Validation(issues_direct)) = validate_graph(&direct, &reg) else {
            panic!("expected unsafe destructive path");
        };
        assert!(
            issues_direct
                .iter()
                .any(|i| i.code == "UNSAFE_DESTRUCTIVE_PATH")
        );

        // 2. Mixed paths: one guarded via approval, plus one bypass straight from trigger
        let bypass = base_graph(
            vec![
                gnode("t", "trigger.p115_life"),
                gnode("app", "ctrl.manual_approval"),
                gnode("del", "storage.recycle_old"),
            ],
            vec![
                gedge("e1", "t", "batch", "app", "plan"),
                gedge("e2", "app", "approved", "del", "plan"),
                gedge("e3", "t", "batch", "del", "plan"),
            ],
        );
        let Err(WorkflowError::Validation(issues_bypass)) = validate_graph(&bypass, &reg) else {
            panic!("expected bypass detection");
        };
        assert!(
            issues_bypass
                .iter()
                .any(|i| i.code == "UNSAFE_DESTRUCTIVE_PATH")
        );
    }

    #[test]
    fn allows_destructive_node_when_every_path_passes_guard() {
        let reg = build_standard_registry();
        let guarded = base_graph(
            vec![
                gnode("t", "trigger.p115_life"),
                gnode("app", "ctrl.manual_approval"),
                gnode("del", "storage.recycle_old"),
            ],
            vec![
                gedge("e1", "t", "batch", "app", "plan"),
                gedge("e2", "app", "approved", "del", "plan"),
            ],
        );

        let order = validate_graph(&guarded, &reg).expect("guarded destructive graph valid");
        assert_eq!(order, vec!["t", "app", "del"]);

        // Also test EdgeCondition wire round-trip
        let wire = EdgeCondition::Branch("high_confidence".to_owned()).as_wire_str();
        assert_eq!(wire, "branch:high_confidence");
        assert_eq!(
            EdgeCondition::parse_wire_str(&wire).expect("parse"),
            EdgeCondition::Branch("high_confidence".to_owned())
        );
    }
}
