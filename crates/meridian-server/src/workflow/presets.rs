//! Built-in workflows that keep the system healthy, seeded once by slug. Users may edit,
//! switch off or rerun them. A later template version only replaces a workflow whose
//! nodes and edges still equal the previous template, i.e. one the user never touched.

use meridian_db::{SaveWorkflowParams, SystemWorkflowParams, WorkflowRepo};
use meridian_workflow::{GRAPH_SCHEMA_VERSION_V1, GraphDefinition};
use serde_json::{Value, json};

use crate::state::AppState;

/// Built-in workflow slug for backfilling missing `ClearLogo` artwork.
pub const SLUG_LOGO_BACKFILL: &str = "system.logo-backfill";
/// Built-in workflow slug for backfilling missing per-season posters.
pub const SLUG_SEASON_POSTER_BACKFILL: &str = "system.season-poster-backfill";

/// Version 2 (FR-07): the daily doctor sends a notification when it finds problems.
/// Version 3 (FR-07): subscription refresh goes on to search and download what is missing.
/// Version 4: aligns all daily and weekly maintenance presets to `04:00` so NAS disks wake once.
const TEMPLATE_VERSION: &str = "4";

struct Preset {
    slug: &'static str,
    name: &'static str,
    description: &'static str,
    enabled: bool,
    graph: Value,
    /// Graphs of earlier template versions that count as untouched on upgrade.
    previous: Vec<Value>,
}

fn node(id: &str, node_type: &str, label: &str, x: f64, config: &Value) -> Value {
    json!({
        "id": id, "type": node_type, "label": label,
        "position": { "x": x, "y": 80.0 },
        "config": config,
        "retry_policy": { "max_attempts": 2, "backoff_base_sec": 30 },
    })
}

fn edge(source: &str, target: &str, condition: &str) -> Value {
    json!({
        "id": format!("{source}-{target}"),
        "source": source, "source_port": "out",
        "target": target, "target_port": "in",
        "condition": condition,
    })
}

fn graph(nodes: &[Value], edges: &[Value]) -> Value {
    json!({
        "schema_version": GRAPH_SCHEMA_VERSION_V1,
        "viewport": { "x": 40.0, "y": 80.0, "zoom": 1.0 },
        "variables": {},
        "nodes": nodes,
        "edges": edges,
    })
}

fn daily(at: &str) -> Value {
    json!({ "mode": "daily", "at": at })
}

/// Trigger, then a straight chain of steps.
fn chain(trigger: &Value, steps: &[(&str, &str, Value)]) -> Value {
    let mut nodes = vec![node("trigger", "trigger.schedule", "定时", 0.0, trigger)];
    let mut edges = Vec::new();
    let mut prev = "trigger".to_owned();
    for (idx, (node_type, label, config)) in steps.iter().enumerate() {
        let id = format!("step{}", idx + 1);
        #[allow(clippy::cast_precision_loss)]
        let x = 220.0 * (idx + 1) as f64;
        nodes.push(node(&id, node_type, label, x, config));
        edges.push(edge(&prev, &id, "always"));
        prev = id;
    }
    graph(&nodes, &edges)
}

#[allow(clippy::too_many_lines)]
fn presets() -> Vec<Preset> {
    vec![
        Preset {
            slug: "system.daily-doctor",
            name: "每日体检",
            description: "每天凌晨检查数据库、115 账号、TMDb、目录权限和积压任务。",
            enabled: true,
            graph: chain(
                &daily("04:00"),
                &[
                    ("system.doctor", "系统体检", json!({})),
                    (
                        "notify.send",
                        "发送通知",
                        json!({ "when": "issues", "instance": "all" }),
                    ),
                ],
            ),
            previous: vec![chain(
                &daily("04:00"),
                &[("system.doctor", "系统体检", json!({}))],
            )],
        },
        Preset {
            slug: "system.subscription-refresh",
            name: "订阅追更",
            description: "每两小时对照媒体库更新订阅缺集，再自动查找并获取缺的内容；电影入库、剧集完结集齐后移出订阅。",
            enabled: true,
            graph: chain(
                &json!({ "mode": "interval", "minutes": 120 }),
                &[
                    ("discover.refresh_subscriptions", "刷新订阅", json!({})),
                    (
                        "discover.acquire",
                        "自动下载",
                        json!({ "max_per_run": crate::acquisition::DEFAULT_MAX_PER_RUN }),
                    ),
                ],
            ),
            previous: vec![chain(
                &json!({ "mode": "interval", "minutes": 120 }),
                &[("discover.refresh_subscriptions", "刷新订阅", json!({}))],
            )],
        },
        Preset {
            slug: "system.strm-sync",
            name: "STRM 补写",
            description: "每天为缺少 STRM / NFO 的影片补写文件；没有开启 STRM 导出时自动跳过。",
            enabled: true,
            graph: chain(
                &daily("04:00"),
                &[("media.sync_strm", "补写 STRM", json!({}))],
            ),
            previous: vec![chain(
                &daily("05:00"),
                &[("media.sync_strm", "补写 STRM", json!({}))],
            )],
        },
        Preset {
            slug: "system.record-cleanup",
            name: "记录清理",
            description: "每周清理 30 天前已经结束的任务、整理和运行记录，不会删除文件。",
            enabled: true,
            graph: chain(
                &json!({ "mode": "weekly", "weekday": 7, "at": "04:00" }),
                &[(
                    "system.cleanup_records",
                    "清理旧记录",
                    json!({ "older_than_days": 30 }),
                )],
            ),
            previous: vec![chain(
                &json!({ "mode": "weekly", "weekday": 7, "at": "04:30" }),
                &[(
                    "system.cleanup_records",
                    "清理旧记录",
                    json!({ "older_than_days": 30 }),
                )],
            )],
        },
        Preset {
            slug: "system.auto-organize",
            name: "自动整理",
            description: "每 30 分钟把 115 待整理目录里的新文件识别入库；有新入库时顺便刷新订阅。",
            enabled: false,
            graph: graph(
                &[
                    node(
                        "trigger",
                        "trigger.schedule",
                        "定时",
                        0.0,
                        &json!({ "mode": "interval", "minutes": 30 }),
                    ),
                    node(
                        "scan",
                        "media.scan_life_events",
                        "同步 115 动态",
                        220.0,
                        &json!({}),
                    ),
                    node(
                        "check",
                        "ctrl.branch",
                        "有新入库",
                        440.0,
                        &json!({ "when": "changed" }),
                    ),
                    node(
                        "subs",
                        "discover.refresh_subscriptions",
                        "刷新订阅",
                        660.0,
                        &json!({}),
                    ),
                ],
                &[
                    edge("trigger", "scan", "always"),
                    edge("scan", "check", "always"),
                    edge("check", "subs", "branch:yes"),
                ],
            ),
            previous: vec![],
        },
        Preset {
            slug: "system.media-info",
            name: "补全媒体信息",
            description: "每天为还没探测过的电影和剧集读取编码、分辨率、音轨和字幕信息，也包含有效的分享入库文件。115 CDN 断开连接时会等几分钟再试；遇到限流或风控立即停止，剩下的下次继续。",
            enabled: false,
            graph: chain(
                &daily("04:00"),
                &[(
                    "media.probe_backfill",
                    "补全媒体信息",
                    json!({ "max_files": 100, "interval_secs": 5 }),
                )],
            ),
            previous: ["03:00", "04:00"]
                .map(|at| {
                    chain(
                        &daily(at),
                        &[(
                            "media.probe_backfill",
                            "补全媒体信息",
                            json!({ "max_files": 100, "workers": 1, "interval_secs": 1 }),
                        )],
                    )
                })
                .into(),
        },
        Preset {
            slug: SLUG_LOGO_BACKFILL,
            name: "补全艺术字",
            description: "每天为已入库但还没有透明艺术字标题的 TMDb 影片补全并缓存艺术字，按最近更新顺序优先处理焦点推荐。",
            enabled: true,
            graph: chain(
                &daily("04:00"),
                &[("media.logo_backfill", "补全艺术字", json!({}))],
            ),
            previous: vec![chain(
                &daily("03:30"),
                &[("media.logo_backfill", "补全艺术字", json!({}))],
            )],
        },
        Preset {
            slug: SLUG_SEASON_POSTER_BACKFILL,
            name: "补全季封面",
            description: "每天为已入库但缺少独立季封面的 TMDb 剧集拉取并缓存每季海报，让 Emby 客户端正确区分各季封面。",
            enabled: true,
            graph: chain(
                &daily("04:00"),
                &[("media.season_poster_backfill", "补全季封面", json!({}))],
            ),
            previous: vec![chain(
                &daily("03:45"),
                &[("media.season_poster_backfill", "补全季封面", json!({}))],
            )],
        },
        // Off by default: MDBList asks for lookups on demand, so filling in ahead of time is
        // the admin's choice.
        Preset {
            slug: "system.rating-backfill",
            name: "补全评分",
            description: "每天更新 IMDb 评分，并为还没有烂番茄评分的作品补上，每次最多 1000 部，剩下的下次继续。烂番茄需要先填写 MDBList 密钥。",
            enabled: false,
            graph: chain(
                &daily("04:00"),
                &[("media.rating_backfill", "补全评分", json!({}))],
            ),
            previous: vec![],
        },
        // Off by default: it replaces files and may spend points.
        Preset {
            slug: "system.library-upgrade",
            name: "自动洗版",
            description: "每天为还没达到目标画质的影片和剧集查找更好的版本，找到后替换原来的。每次检查 20 部，花费受各渠道的消费上限约束。",
            enabled: false,
            graph: chain(&daily("04:00"), &[("media.upgrade", "自动洗版", json!({}))]),
            previous: vec![],
        },
        Preset {
            slug: "system.pool-speedtest",
            name: "播放池测速",
            description: "每天给每个 115 账号测一次速，让播放池优先使用最快的账号。会消耗少量流量。",
            enabled: false,
            graph: chain(
                &daily("04:00"),
                &[("pool.speedtest", "播放池测速", json!({}))],
            ),
            previous: vec![chain(
                &daily("06:00"),
                &[("pool.speedtest", "播放池测速", json!({}))],
            )],
        },
    ]
}

/// Inserts any built-in workflow that does not exist yet.
pub async fn seed(state: &AppState) {
    for preset in presets() {
        let Ok(parsed) = serde_json::from_value::<GraphDefinition>(preset.graph.clone()) else {
            tracing::error!(slug = preset.slug, "built-in workflow graph does not parse");
            continue;
        };
        let trigger_spec = super::trigger_spec_of(&parsed);
        let params = SystemWorkflowParams {
            slug: preset.slug,
            template_version: TEMPLATE_VERSION,
            enabled: preset.enabled,
            workflow: SaveWorkflowParams {
                name: preset.name,
                description: Some(preset.description),
                trigger_spec: &trigger_spec,
                graph_json: &preset.graph,
            },
        };
        match WorkflowRepo::ensure_system(state.db.pool(), &params).await {
            Ok(true) => tracing::info!(slug = preset.slug, "seeded built-in workflow"),
            Ok(false) => upgrade(state, &preset, &params.workflow).await,
            Err(err) => tracing::warn!(slug = preset.slug, error = %err, "failed to seed workflow"),
        }
    }
}

/// Same nodes and edges, ignoring where the nodes sit on the canvas.
fn same_steps(a: &Value, b: &Value) -> bool {
    let nodes = |g: &Value| -> Vec<Value> {
        g.get("nodes")
            .and_then(Value::as_array)
            .map(|ns| {
                ns.iter()
                    .map(|n| {
                        let mut n = n.clone();
                        if let Some(obj) = n.as_object_mut() {
                            obj.remove("position");
                        }
                        n
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    nodes(a) == nodes(b) && a.get("edges") == b.get("edges")
}

/// Brings an existing built-in workflow up to [`TEMPLATE_VERSION`] if the user never edited it.
async fn upgrade(state: &AppState, preset: &Preset, workflow: &SaveWorkflowParams<'_>) {
    let pool = state.db.pool();
    let Ok(Some(existing)) = WorkflowRepo::get_by_slug(pool, preset.slug).await else {
        return;
    };
    if existing.template_version.as_deref() == Some(TEMPLATE_VERSION) {
        return;
    }
    let untouched = preset
        .previous
        .iter()
        .any(|prev| same_steps(prev, &existing.graph_json));
    if untouched {
        match WorkflowRepo::update(pool, existing.id, workflow, None).await {
            Ok(_) => tracing::info!(slug = preset.slug, "upgraded built-in workflow"),
            Err(err) => {
                tracing::warn!(slug = preset.slug, error = %err, "failed to upgrade workflow");
                return;
            }
        }
    }
    let _ = WorkflowRepo::set_template_version(pool, existing.id, TEMPLATE_VERSION).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moved_nodes_still_count_as_untouched() {
        let prev = chain(&daily("04:00"), &[("system.doctor", "系统体检", json!({}))]);
        let mut moved = prev.clone();
        moved["nodes"][1]["position"]["x"] = json!(260.0);
        assert!(same_steps(&prev, &moved));
        moved["nodes"][1]["label"] = json!("体检");
        assert!(!same_steps(&prev, &moved));
    }

    #[test]
    fn every_preset_parses_and_has_a_schedule() {
        for preset in presets() {
            let graph: GraphDefinition = serde_json::from_value(preset.graph).expect(preset.slug);
            let spec = crate::workflow::trigger_spec_of(&graph);
            assert_eq!(spec["kind"], "schedule", "{}", preset.slug);
            assert!(
                crate::workflow::schedule_of(&spec).is_some(),
                "{}",
                preset.slug
            );
        }
    }

    #[test]
    fn daily_and_weekly_presets_share_the_0400_window_and_previous_graphs_differ() {
        for preset in presets() {
            let graph: GraphDefinition =
                serde_json::from_value(preset.graph.clone()).expect(preset.slug);
            let spec = crate::workflow::trigger_spec_of(&graph);
            match spec["mode"].as_str() {
                Some("daily" | "weekly") => {
                    assert_eq!(spec["at"], "04:00", "{}", preset.slug);
                }
                Some("interval") => {}
                other => panic!("unexpected schedule mode {other:?} for {}", preset.slug),
            }
            for prev in &preset.previous {
                let _: GraphDefinition = serde_json::from_value(prev.clone()).expect(preset.slug);
                assert!(
                    !same_steps(prev, &preset.graph),
                    "previous graph matches current for {}",
                    preset.slug
                );
            }
        }
    }
}
