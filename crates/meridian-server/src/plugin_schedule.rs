//! Runs plugin tasks on the schedule their own settings carry.
//!
//! A task plugin may put one SDUI field of type `schedule` in its settings form; its value
//! is a workflow [`Schedule`] (`{"mode":"daily","at":"04:00"}` …), anything else such as
//! `{"mode":"off"}` switches it off. Saving the settings restarts the countdown, the same
//! way editing a timed workflow does.

use std::time::Duration;

use meridian_db::{EnqueueOutboxParams, PluginInstanceRecord, PluginRepo};
use meridian_workflow::Schedule;
use serde_json::Value;
use time::OffsetDateTime;
use tokio::sync::watch;

use crate::outbox_worker::{PluginTaskJobPayload, TOPIC_PLUGIN_TASK, enqueue};
use crate::state::AppState;

const TICK: Duration = Duration::from_secs(30);

/// Checks every 30 s which plugin instances are due and runs their task.
pub fn spawn_plugin_scheduler(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        loop {
            tick(&state).await;
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                () = tokio::time::sleep(TICK) => {}
            }
        }
    });
}

/// The schedule the instance's settings ask for: the first `schedule` field of its form,
/// falling back to the field's default when the setting was never saved.
#[must_use]
pub fn instance_schedule(inst: &PluginInstanceRecord) -> Option<Schedule> {
    let field = inst
        .manifest
        .get("sdui")?
        .get("sections")?
        .as_array()?
        .iter()
        .filter_map(|s| s.get("fields").and_then(Value::as_array))
        .flatten()
        .find(|f| f.get("type").and_then(Value::as_str) == Some("schedule"))?;
    let key = field.get("key")?.as_str()?;
    let value = inst.config_json.get(key).or_else(|| field.get("default"))?;
    let schedule: Schedule = serde_json::from_value(value.clone()).ok()?;
    schedule.validate().ok()?;
    Some(schedule)
}

/// First run strictly after `anchor`, wall-clock times in the server's time zone.
#[must_use]
pub fn next_run(schedule: &Schedule, anchor: OffsetDateTime) -> Option<OffsetDateTime> {
    schedule.next_run_after(anchor)
}

async fn tick(state: &AppState) {
    let pool = state.db.pool();
    let instances = match PluginRepo::list_instances(pool).await {
        Ok(list) => list,
        Err(err) => {
            tracing::warn!(error = %err, "plugin scheduler failed to list instances");
            return;
        }
    };
    let last = PluginRepo::last_scheduled_runs(pool)
        .await
        .unwrap_or_default();
    let now = OffsetDateTime::now_utc();
    for inst in instances {
        if !inst.enabled || !inst.capabilities.iter().any(|c| c == "task") {
            continue;
        }
        let Some(schedule) = instance_schedule(&inst) else {
            continue;
        };
        let anchor = last
            .get(&inst.id)
            .map_or(inst.updated_at, |t| (*t).max(inst.updated_at));
        if next_run(&schedule, anchor).is_none_or(|next| next > now) {
            continue;
        }
        // Marked before running, so a failing plugin waits for its next turn.
        if let Err(err) = PluginRepo::mark_scheduled_run(pool, inst.id).await {
            tracing::warn!(plugin = %inst.display_name, error = %err, "failed to record plugin schedule");
            continue;
        }
        let payload = serde_json::to_value(PluginTaskJobPayload {
            label: inst.display_name.clone(),
            instance_id: inst.id,
            trigger_kind: "schedule".to_owned(),
        })
        .unwrap_or_default();
        if let Err(err) = enqueue(
            state,
            EnqueueOutboxParams {
                topic: TOPIC_PLUGIN_TASK,
                dedupe_key: Some(&inst.id.to_string()),
                payload: &payload,
                max_attempts: 1,
                delay_secs: 0,
            },
        )
        .await
        {
            tracing::warn!(plugin = %inst.display_name, error = %err, "failed to enqueue plugin task");
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use time::macros::datetime;
    use uuid::Uuid;

    use super::*;

    fn instance(config: Value) -> PluginInstanceRecord {
        PluginInstanceRecord {
            id: Uuid::nil(),
            package_id: Uuid::nil(),
            instance_slug: "cover".to_owned(),
            display_name: "动态封面".to_owned(),
            priority: 100,
            config_json: config,
            enabled: true,
            plugin_id: "org.meridian.media-cover".to_owned(),
            package_version: "0.1.1".to_owned(),
            runtime: "wasm".to_owned(),
            capabilities: vec!["task".to_owned()],
            approved_domains: Vec::new(),
            ed25519_sig_status: "unsigned_dev".to_owned(),
            artifact_path: "package://org.meridian.media-cover/0.1.1".to_owned(),
            sha256_hex: String::new(),
            manifest: json!({ "sdui": { "sections": [{ "title": "封面", "fields": [
                { "type": "select", "key": "style", "label": "风格" },
                { "type": "schedule", "key": "schedule", "label": "自动更新",
                  "default": { "mode": "daily", "at": "04:00" } }
            ] }] } }),
            created_at: datetime!(2026-12-05 00:00 UTC),
            updated_at: datetime!(2026-12-05 00:00 UTC),
            last_ok_at: None,
            last_error: None,
            last_error_at: None,
        }
    }

    #[test]
    fn reads_the_schedule_field() {
        let daily = Schedule::Daily {
            at: "04:00".to_owned(),
        };
        assert_eq!(instance_schedule(&instance(json!({}))), Some(daily));
        let hourly = json!({ "schedule": { "mode": "interval", "minutes": 360 } });
        assert_eq!(
            instance_schedule(&instance(hourly)),
            Some(Schedule::Interval { minutes: 360 })
        );
        let off = json!({ "schedule": { "mode": "off" } });
        assert_eq!(instance_schedule(&instance(off)), None);
        let too_often = json!({ "schedule": { "mode": "interval", "minutes": 1 } });
        assert_eq!(instance_schedule(&instance(too_often)), None);
    }

    #[test]
    fn interval_counts_from_the_anchor() {
        let next = next_run(
            &Schedule::Interval { minutes: 360 },
            datetime!(2026-12-05 01:00 UTC),
        );
        assert_eq!(next, Some(datetime!(2026-12-05 07:00 UTC)));
    }
}
