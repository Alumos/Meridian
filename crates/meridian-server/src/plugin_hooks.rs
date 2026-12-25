//! Invocation points for optional Rust/WASM media extensions and sanitized events.

use async_trait::async_trait;
use meridian_media::plugin_hooks::MediaPluginHooks;
use meridian_plugin_host::PluginRuntimeService;
use meridian_plugin_sdk::PluginCapability;
use serde_json::{Map, Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::{broadcast::error::RecvError, watch};
use uuid::Uuid;

use crate::events::ServerEvent;
use crate::state::AppState;

pub(crate) struct ServerMediaPluginHooks(pub(crate) PluginRuntimeService);

#[async_trait]
impl MediaPluginHooks for ServerMediaPluginHooks {
    async fn suggest_relative_path(&self, context: &Value) -> Option<String> {
        let instances = self.0.enabled_with(PluginCapability::Naming).await.ok()?;
        let ext = context.get("extension")?.as_str()?;
        for inst in instances.iter().filter(|i| i.runtime == "wasm") {
            match self.0.suggest_relative_path(inst, context).await {
                Ok(path)
                    if meridian_media::plugin_hooks::parse_suggested_relative_path(&path, ext)
                        .is_some() =>
                {
                    return Some(path);
                }
                Ok(_) => {}
                Err(_) => tracing::debug!(instance_id = %inst.id, "plugin naming failed"),
            }
        }
        None
    }

    async fn enrich_metadata(
        &self,
        kind: &str,
        title: &str,
        year: Option<u16>,
        tmdb_id: u64,
    ) -> Option<Value> {
        let instances = self.0.enabled_with(PluginCapability::Metadata).await.ok()?;
        let id = tmdb_id.to_string();
        let mut extra = Map::new();
        for inst in instances.iter().filter(|i| i.runtime == "wasm") {
            if extra.contains_key(&inst.plugin_id) {
                continue;
            }
            let Ok(matches) = self.0.search_metadata(inst, title, Some(kind), year).await else {
                tracing::debug!(instance_id = %inst.id, "plugin metadata search failed");
                continue;
            };
            let matching = matches.iter().find(|item| {
                item.kind == kind
                    && (if item.source.eq_ignore_ascii_case("tmdb") {
                        item.external_id == id
                    } else {
                        year.is_some()
                            && item.year == year
                            && item.title.to_lowercase() == title.to_lowercase()
                    })
            });
            if let Some(item) = matching {
                match self
                    .0
                    .fetch_metadata_detail(inst, &item.external_id, &item.kind)
                    .await
                {
                    Ok(Value::Object(data)) if !data.is_empty() => {
                        extra.insert(inst.plugin_id.clone(), Value::Object(data));
                    }
                    Ok(_) => {}
                    Err(_) => {
                        tracing::debug!(instance_id = %inst.id, "plugin metadata detail failed");
                    }
                }
            }
        }
        (!extra.is_empty()).then_some(Value::Object(extra))
    }
}

fn build_sanitized_plugin_event(evt: &ServerEvent) -> Option<(&'static str, Value)> {
    let data = &evt.data;
    let id = |key: &str| Uuid::parse_str(data.get(key)?.as_str()?).ok();
    match evt.event.as_str() {
        "media.indexed" => Some((
            "media.indexed",
            json!({"job_id": id("job_id")?, "indexed": data.get("indexed")?.as_u64()?}),
        )),
        "library.cover.updated" => Some((
            "library.cover.updated",
            json!({"library_id": id("library_id")?}),
        )),
        "workflow.run.updated" => {
            let status @ ("succeeded" | "failed" | "cancelled") = data.get("status")?.as_str()?
            else {
                return None;
            };
            Some((
                "workflow.run.updated",
                json!({"run_id": id("run_id")?, "workflow_id": id("workflow_id")?, "status": status}),
            ))
        }
        "subscription.updated" => {
            let action = data.get("action")?.as_str()?;
            let payload = match action {
                "created" | "refreshed" | "deleted" => {
                    json!({"action": action, "subscription_id": id("subscription_id")?})
                }
                "refreshed_all" => {
                    json!({"action": action, "changed": data.get("changed")?.as_u64()?})
                }
                _ => return None,
            };
            Some(("subscription.updated", payload))
        }
        _ => None,
    }
}

/// Dispatches a small allowlist of events without passing internal payloads to plugins.
pub fn spawn_plugin_event_dispatcher(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    let mut receiver = state.event_bus.subscribe();
    tokio::spawn(async move {
        loop {
            let event = tokio::select! {
                _ = shutdown_rx.changed() => break,
                event = receiver.recv() => match event {
                    Ok(event) => event,
                    Err(RecvError::Lagged(count)) => {
                        tracing::debug!(count, "plugin event dispatcher skipped older events");
                        continue;
                    }
                    Err(RecvError::Closed) => break,
                },
            };
            let Some((topic, payload)) = build_sanitized_plugin_event(&event) else {
                continue;
            };
            let Ok(at) = OffsetDateTime::now_utc().format(&Rfc3339) else {
                continue;
            };
            let Ok(instances) = state
                .plugin_runtime
                .enabled_with(PluginCapability::EventHook)
                .await
            else {
                continue;
            };
            for inst in instances.iter().filter(|i| i.runtime == "wasm") {
                if *shutdown_rx.borrow() {
                    return;
                }
                if state
                    .plugin_runtime
                    .on_event(inst, topic, &at, &payload)
                    .await
                    .is_err()
                {
                    tracing::warn!(instance_id = %inst.id, topic, "plugin event handler failed");
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn convert(topic: &str, data: Value) -> Option<(&'static str, Value)> {
        build_sanitized_plugin_event(&ServerEvent {
            id: "1".into(),
            event: topic.into(),
            data,
            admin_only: true,
            target_user_id: None,
            private: false,
        })
    }

    #[test]
    fn forwards_only_the_public_fields_for_allowed_topics() {
        let id = Uuid::nil();
        for (topic, payload) in [
            ("media.indexed", json!({"job_id": id, "indexed": 5})),
            ("library.cover.updated", json!({"library_id": id})),
            (
                "workflow.run.updated",
                json!({"run_id": id, "workflow_id": id, "status": "succeeded"}),
            ),
            (
                "subscription.updated",
                json!({"action": "created", "subscription_id": id}),
            ),
            (
                "subscription.updated",
                json!({"action": "refreshed_all", "changed": 3}),
            ),
        ] {
            let mut raw = payload.clone();
            raw["details"] = json!({"credential": "hidden"});
            assert_eq!(convert(topic, raw), Some((topic, payload)));
        }
    }

    #[test]
    fn rejects_unapproved_events_actions_and_values() {
        let id = Uuid::nil();
        assert!(
            convert(
                "workflow.run.updated",
                json!({"run_id": id, "workflow_id": id, "status": "running"})
            )
            .is_none()
        );
        assert!(
            convert(
                "subscription.updated",
                json!({"action": "unexpected", "subscription_id": id})
            )
            .is_none()
        );
        assert!(convert("media.indexed", json!({"job_id": "secret", "indexed": 1})).is_none());
        assert!(convert("plugin.status.changed", json!({})).is_none());
        assert!(convert("unknown", json!({})).is_none());
    }
}
