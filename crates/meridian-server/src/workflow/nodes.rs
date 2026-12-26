//! Built-in workflow nodes (`FR-06`): short Chinese names for the canvas, a one-line hover
//! explanation, a small `SDUI` config form, and an executor that calls the existing services.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use meridian_db::{
    MediaRepo, OUTBOX_DELETABLE_STATUSES, OrganizeRepo, OutboxRepo, StorageAndLibraryRepo,
    WorkflowRepo,
};
use meridian_media::{OrganizeActionMode, OrganizeScanRequest, ScanSourceMode, TaskProgress};
use meridian_workflow::{
    BranchSpec, LogLevel, NodeCategory, NodeDescriptor, NodeExecutionContext, NodeExecutor,
    NodeInput, NodeOutcome, NodeProgress, NodeRegistry, PortSpec, PortType, ResourceClass,
    Schedule,
};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::sync::watch;
use uuid::Uuid;

use crate::probe_service::{
    PROBE_MAX_FILES, PROBE_MAX_INTERVAL_SECS, PROBE_MAX_WORKERS, PROBE_MIN_INTERVAL_SECS,
    ProbeLogKind, ProbeRunOptions, enqueue_post_ingest_probe_if_enabled, load_settings,
    run_probe_batch,
};
use crate::state::AppState;

/// Organize-log statuses a cleanup node may delete: finished, nothing left to act on.
const ORGANIZE_CLEANUP_STATUSES: [&str; 4] = [
    "reverted",
    "deduplicated",
    "skipped_inferior",
    "skipped_unsupported",
];
const MAX_DELAY_SECS: u64 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    ScheduleTrigger,
    ManualTrigger,
    ScanLifeEvents,
    ScanLibrary,
    SyncStrm,
    RefreshSubscriptions,
    Acquire,
    UpgradeLibrary,
    RecomputeWashing,
    ProbeBackfill,
    LogoBackfill,
    SeasonPosterBackfill,
    RatingBackfill,
    SharePatrol,
    Speedtest,
    CleanupRecords,
    Doctor,
    Notify,
    PluginTask,
    Branch,
    Delay,
}

const ALL_KINDS: [Kind; 21] = [
    Kind::ScheduleTrigger,
    Kind::ManualTrigger,
    Kind::ScanLifeEvents,
    Kind::ScanLibrary,
    Kind::SyncStrm,
    Kind::RefreshSubscriptions,
    Kind::Acquire,
    Kind::UpgradeLibrary,
    Kind::RecomputeWashing,
    Kind::ProbeBackfill,
    Kind::LogoBackfill,
    Kind::SeasonPosterBackfill,
    Kind::RatingBackfill,
    Kind::SharePatrol,
    Kind::Speedtest,
    Kind::CleanupRecords,
    Kind::Doctor,
    Kind::Notify,
    Kind::PluginTask,
    Kind::Branch,
    Kind::Delay,
];

/// What an action node reports downstream on its `out` port.
struct ActionReport {
    summary: String,
    /// Things it changed (files indexed, rows deleted, subscriptions updated …).
    changed: u64,
    /// Things that need a human (manual matches, failed checks …).
    issues: u64,
}

impl ActionReport {
    fn new(summary: impl Into<String>, changed: u64, issues: u64) -> Self {
        Self {
            summary: summary.into(),
            changed,
            issues,
        }
    }

    fn to_value(&self) -> Value {
        json!({ "summary": self.summary, "changed": self.changed, "issues": self.issues })
    }
}

struct BuiltinNode {
    kind: Kind,
    state: AppState,
}

/// Registry of every built-in node, bound to `state` for execution.
#[must_use]
pub fn build_registry(state: &AppState) -> NodeRegistry {
    let mut registry = NodeRegistry::new();
    for kind in ALL_KINDS {
        let node = BuiltinNode {
            kind,
            state: state.clone(),
        };
        // Node types are unique by construction.
        let _ = registry.register(Arc::new(node));
    }
    registry
}

fn port(name: &str, label: &str, required: bool) -> PortSpec {
    PortSpec {
        name: name.to_owned(),
        label: label.to_owned(),
        port_type: PortType::JsonAny,
        required,
    }
}

fn schedule_fields() -> Value {
    json!([
        { "key": "mode", "label": "频率", "kind": "select", "default": "daily",
          "options": [
              { "value": "interval", "label": "每隔一段时间" },
              { "value": "daily", "label": "每天" },
              { "value": "weekly", "label": "每周" }
          ] },
        { "key": "minutes", "label": "间隔", "kind": "number", "default": 60,
          "min": meridian_workflow::MIN_INTERVAL_MINUTES, "max": 10080, "unit": "分钟",
          "visible_when": { "key": "mode", "in": ["interval"] } },
        { "key": "weekday", "label": "星期", "kind": "weekday", "default": 1,
          "visible_when": { "key": "mode", "in": ["weekly"] } },
        { "key": "at", "label": "时间", "kind": "time", "default": "04:00",
          "visible_when": { "key": "mode", "in": ["daily", "weekly"] } }
    ])
}

impl BuiltinNode {
    #[allow(clippy::too_many_lines)]
    fn spec(
        &self,
    ) -> (
        &'static str,
        &'static str,
        &'static str,
        NodeCategory,
        ResourceClass,
    ) {
        use NodeCategory as C;
        use ResourceClass as R;
        match self.kind {
            Kind::ScheduleTrigger => (
                "trigger.schedule",
                "定时",
                "按设定的时间自动运行：每隔一段时间、每天固定时间或每周固定一天。时间按服务器时区（TZ）计算。",
                C::Trigger,
                R::CpuCompute,
            ),
            Kind::ManualTrigger => (
                "trigger.manual",
                "手动",
                "不自动运行，只在点击「立即运行」时执行。",
                C::Trigger,
                R::CpuCompute,
            ),
            Kind::ScanLifeEvents => (
                "media.scan_life_events",
                "同步 115 动态",
                "读取 115 最近的文件动态，把新放进待整理目录的视频识别、刮削并整理入库。只处理新增的文件，比全量扫描快很多。",
                C::Storage,
                R::CloudRead,
            ),
            Kind::ScanLibrary => (
                "media.scan_library",
                "扫描媒体库",
                "完整扫描媒体库的待整理目录（本地库扫描库目录），识别并整理所有还没入库的视频。",
                C::Storage,
                R::CloudRead,
            ),
            Kind::SyncStrm => (
                "media.sync_strm",
                "补写 STRM",
                "为已入库但还没有 STRM / NFO 的影片补写文件，并更新指向变化的 STRM。没有开启 STRM 导出时直接跳过。",
                C::Delivery,
                R::CpuCompute,
            ),
            Kind::RefreshSubscriptions => (
                "discover.refresh_subscriptions",
                "刷新订阅",
                "对照媒体库重新计算每个订阅缺哪些集；电影入库后移出订阅，剧集集齐且不会再更新时才移出。",
                C::Media,
                R::MetadataIo,
            ),
            Kind::Acquire => (
                "discover.acquire",
                "自动下载",
                "用搜索插件为订阅找缺的集或影片，通过洗版规则挑出最合适的版本：磁力交给下载插件，115 分享转存到待整理目录，随后自动整理入库。需要积分的资源受各渠道的消费上限约束。",
                C::Media,
                R::CloudWrite,
            ),
            Kind::UpgradeLibrary => (
                "media.upgrade",
                "自动洗版",
                "为库里还没达到目标画质的影片和剧集查找更好的版本，从最久没查过的开始，同一部 7 天内不重复查。找到后获取并整理，替换原来的版本。需要积分的资源受各渠道的消费上限约束。",
                C::Media,
                R::CloudWrite,
            ),
            Kind::RecomputeWashing => (
                "media.recompute_washing",
                "重算洗版",
                "按当前的洗版规则重新给所有文件打分，找出值得换更好版本的影片。改过洗版规则后运行一次即可。",
                C::Media,
                R::CpuCompute,
            ),
            Kind::ProbeBackfill => (
                "media.probe_backfill",
                "补全媒体信息",
                "为还没探测过的电影和剧集读取编码、分辨率、音轨、字幕等信息，包括分享入库的文件。向 115 申请直链时统一限速；遇到限流或风控立即停止，剩下的下次继续。",
                C::Media,
                R::MediaProbe,
            ),
            Kind::LogoBackfill => (
                "media.logo_backfill",
                "补全艺术字",
                "为已入库但还没有透明艺术字标题的 TMDb 影片拉取并缓存艺术字，按最近更新顺序优先处理；确认无图的作品不再重复请求。",
                C::Media,
                R::MetadataIo,
            ),
            Kind::SeasonPosterBackfill => (
                "media.season_poster_backfill",
                "补全季封面",
                "为已入库但缺少独立季封面的 TMDb 剧集拉取并缓存各季海报；确认无图的季不再重复请求。",
                C::Media,
                R::MetadataIo,
            ),
            Kind::RatingBackfill => (
                "media.rating_backfill",
                "补全评分",
                "更新 IMDb 评分，并为还没有烂番茄评分的作品查询一次，新入库的优先，每次最多 1000 部，剩下的下次继续。烂番茄需要先在系统设置里填写 MDBList 密钥，评分保留 7 天。",
                C::Media,
                R::MetadataIo,
            ),
            Kind::SharePatrol => (
                "storage.share_patrol",
                "检查分享",
                "逐个检查通过分享直连入库的 115 分享是否还有效，失效的会被标记出来。",
                C::Storage,
                R::CloudRead,
            ),
            Kind::Speedtest => (
                "pool.speedtest",
                "播放池测速",
                "对每个启用的 115 账号下载一小段视频测速，结果用于播放池挑选最快的账号。会消耗少量流量。",
                C::Delivery,
                R::CloudRead,
            ),
            Kind::CleanupRecords => (
                "system.cleanup_records",
                "清理旧记录",
                "删除超过指定天数、已经结束的任务记录、整理记录（已撤销、已去重、被跳过）和工作流运行记录，以及已移出媒体库的影片留下的字幕缓存。不会删除影片文件。",
                C::Control,
                R::CpuCompute,
            ),
            Kind::Doctor => (
                "system.doctor",
                "系统体检",
                "检查数据库、缓存、115 账号、TMDb、ffprobe、目录权限和积压任务，有问题会在结果里列出。",
                C::Notify,
                R::MetadataIo,
            ),
            Kind::Notify => (
                "notify.send",
                "发送通知",
                "把上一步的结果推送到「消息通知」插件配置的渠道，可以只在上一步发现问题或有变化时才发。",
                C::Notify,
                R::MetadataIo,
            ),
            Kind::PluginTask => (
                "plugin.task",
                "运行插件任务",
                "运行一个插件提供的任务，例如通知 Emby / Jellyfin / Plex 刷新媒体库。插件需要在插件中心开启并配置好。",
                C::Plugin,
                R::MetadataIo,
            ),
            Kind::Branch => (
                "ctrl.branch",
                "条件判断",
                "根据上一步的结果走不同的分支：例如「有新入库」才继续刷新订阅，「发现问题」才发送通知。",
                C::Control,
                R::CpuCompute,
            ),
            Kind::Delay => (
                "ctrl.delay",
                "等待",
                "等待一段时间再继续下一步，例如整理完稍等片刻再让媒体服务器扫描。",
                C::Control,
                R::CpuCompute,
            ),
        }
    }

    fn fields(&self) -> Value {
        node_fields(self.kind)
    }

    fn is_trigger(&self) -> bool {
        matches!(self.kind, Kind::ScheduleTrigger | Kind::ManualTrigger)
    }
}

fn node_fields(kind: Kind) -> Value {
    match kind {
        Kind::ScheduleTrigger => schedule_fields(),
        Kind::ScanLibrary => json!([
            { "key": "library_id", "label": "媒体库", "kind": "library", "default": "all" }
        ]),
        Kind::Acquire => json!([
            { "key": "max_per_run", "label": "每次最多下载", "kind": "number",
              "default": crate::acquisition::DEFAULT_MAX_PER_RUN, "min": 1, "max": 50, "unit": "个" }
        ]),
        Kind::UpgradeLibrary => json!([
            { "key": "max_checks", "label": "每次最多检查", "kind": "number",
              "default": crate::upgrade::DEFAULT_MAX_CHECKS, "min": 1, "max": 200, "unit": "部" },
            { "key": "max_per_run", "label": "每次最多下载", "kind": "number",
              "default": crate::upgrade::DEFAULT_MAX_FETCHES, "min": 1, "max": 50, "unit": "个" }
        ]),
        Kind::CleanupRecords => json!([
            { "key": "older_than_days", "label": "保留天数", "kind": "number",
              "default": 30, "min": 1, "max": 3650, "unit": "天" }
        ]),
        Kind::Branch => json!([
            { "key": "when", "label": "条件", "kind": "select", "default": "changed",
              "options": [
                  { "value": "changed", "label": "上一步有变化" },
                  { "value": "issues", "label": "上一步发现问题" }
              ] }
        ]),
        Kind::Notify => json!([
            { "key": "when", "label": "发送时机", "kind": "select", "default": "always",
              "options": [
                  { "value": "always", "label": "每次都发" },
                  { "value": "issues", "label": "上一步发现问题时" },
                  { "value": "changed", "label": "上一步有变化时" }
              ] },
            { "key": "instance", "label": "发到", "kind": "notifier", "default": "all" }
        ]),
        Kind::PluginTask => json!([
            { "key": "instance", "label": "插件", "kind": "task_plugin", "default": "" }
        ]),
        Kind::Delay => json!([
            { "key": "seconds", "label": "等待", "kind": "number", "default": 60,
              "min": 1, "max": MAX_DELAY_SECS, "unit": "秒" }
        ]),
        Kind::ProbeBackfill => json!([
            { "key": "include_shares", "label": "包含分享入库影片", "kind": "toggle", "default": true },
            { "key": "max_files", "label": "每次最多探测", "kind": "number", "default": 100,
              "min": 1, "max": PROBE_MAX_FILES, "unit": "个" },
            { "key": "workers", "label": "并发", "kind": "number", "default": 1,
              "min": 1, "max": PROBE_MAX_WORKERS, "unit": "个" },
            { "key": "interval_secs", "label": "直链间隔", "kind": "number", "default": 1,
              "min": PROBE_MIN_INTERVAL_SECS, "max": PROBE_MAX_INTERVAL_SECS, "step": 0.5,
              "unit": "秒" }
        ]),
        _ => json!([]),
    }
}

fn str_field<'a>(config: &'a Value, key: &str, default: &'a str) -> &'a str {
    config.get(key).and_then(Value::as_str).unwrap_or(default)
}

fn u64_field(config: &Value, key: &str, default: u64) -> u64 {
    config.get(key).and_then(Value::as_u64).unwrap_or(default)
}

fn f64_field(config: &Value, key: &str, default: f64) -> f64 {
    config.get(key).and_then(Value::as_f64).unwrap_or(default)
}

#[async_trait]
impl NodeExecutor for BuiltinNode {
    fn descriptor(&self) -> NodeDescriptor {
        let (node_type, name, description, category, resource_class) = self.spec();
        let inputs = if self.is_trigger() {
            Vec::new()
        } else {
            vec![port("in", "输入", true)]
        };
        let branches = if self.kind == Kind::Branch {
            vec![
                BranchSpec {
                    id: "yes".to_owned(),
                    label: "是".to_owned(),
                },
                BranchSpec {
                    id: "no".to_owned(),
                    label: "否".to_owned(),
                },
            ]
        } else {
            Vec::new()
        };
        NodeDescriptor {
            node_type: node_type.to_owned(),
            display_name: name.to_owned(),
            description: description.to_owned(),
            category,
            resource_class,
            inputs,
            outputs: vec![port("out", "输出", false)],
            branches,
            config_sdui_schema: json!({ "fields": self.fields() }),
            is_idempotent: !matches!(self.kind, Kind::ScanLifeEvents | Kind::ScanLibrary),
            is_destructive: false,
        }
    }

    fn validate_config(&self, config: &Value) -> Result<(), String> {
        match self.kind {
            Kind::ScheduleTrigger => serde_json::from_value::<Schedule>(config.clone())
                .map_err(|_| "定时设置不完整".to_owned())?
                .validate(),
            Kind::ScanLibrary => {
                let lib = str_field(config, "library_id", "all");
                if lib != "all" && Uuid::parse_str(lib).is_err() {
                    return Err("请选择媒体库".to_owned());
                }
                Ok(())
            }
            Kind::Acquire => match u64_field(config, "max_per_run", 10) {
                1..=50 => Ok(()),
                _ => Err("每次最多下载的数量需在 1–50 之间".to_owned()),
            },
            Kind::UpgradeLibrary => match (
                u64_field(config, "max_checks", 20),
                u64_field(config, "max_per_run", 5),
            ) {
                (1..=200, 1..=50) => Ok(()),
                (1..=200, _) => Err("每次最多下载的数量需在 1–50 之间".to_owned()),
                _ => Err("每次最多检查的数量需在 1–200 之间".to_owned()),
            },
            Kind::CleanupRecords => match u64_field(config, "older_than_days", 30) {
                1..=3650 => Ok(()),
                _ => Err("保留天数需在 1–3650 之间".to_owned()),
            },
            Kind::Branch => match str_field(config, "when", "changed") {
                "changed" | "issues" => Ok(()),
                _ => Err("不支持的判断条件".to_owned()),
            },
            Kind::Notify => {
                if !matches!(
                    str_field(config, "when", "always"),
                    "always" | "issues" | "changed"
                ) {
                    return Err("不支持的发送时机".to_owned());
                }
                let target = str_field(config, "instance", "all");
                if target != "all" && Uuid::parse_str(target).is_err() {
                    return Err("请选择通知渠道".to_owned());
                }
                Ok(())
            }
            Kind::PluginTask => Uuid::parse_str(str_field(config, "instance", ""))
                .map(|_| ())
                .map_err(|_| "请选择要运行的插件".to_owned()),
            Kind::Delay => match u64_field(config, "seconds", 60) {
                1..=MAX_DELAY_SECS => Ok(()),
                _ => Err(format!("等待时间需在 1–{MAX_DELAY_SECS} 秒之间")),
            },
            Kind::ProbeBackfill => {
                if !(1..=PROBE_MAX_FILES).contains(&u64_field(config, "max_files", 100)) {
                    return Err(format!("每次最多探测的数量需在 1–{PROBE_MAX_FILES} 之间"));
                }
                if !(1..=PROBE_MAX_WORKERS).contains(&u64_field(config, "workers", 1)) {
                    return Err(format!("并发需在 1–{PROBE_MAX_WORKERS} 之间"));
                }
                if !(PROBE_MIN_INTERVAL_SECS..=PROBE_MAX_INTERVAL_SECS).contains(&f64_field(
                    config,
                    "interval_secs",
                    1.0,
                )) {
                    return Err(format!(
                        "直链间隔需在 {PROBE_MIN_INTERVAL_SECS}–{PROBE_MAX_INTERVAL_SECS} 秒之间"
                    ));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn execute(&self, ctx: &mut dyn NodeExecutionContext, input: NodeInput) -> NodeOutcome {
        let upstream = input.ports.get("in").cloned().unwrap_or(Value::Null);
        match self.kind {
            Kind::ScheduleTrigger | Kind::ManualTrigger => succeeded(json!({}), None),
            Kind::Branch => {
                let key = str_field(&input.config, "when", "changed");
                let hit = upstream.get(key).and_then(Value::as_u64).unwrap_or(0) > 0;
                let branch = if hit { "yes" } else { "no" };
                ctx.log(
                    LogLevel::Info,
                    if hit {
                        "条件成立，走「是」分支"
                    } else {
                        "条件不成立，走「否」分支"
                    },
                    json!({}),
                )
                .await;
                succeeded(upstream, Some(branch))
            }
            Kind::Notify => self.send_notification(ctx, &input.config, &upstream).await,
            Kind::ProbeBackfill => self.probe_backfill(ctx, &input.config).await,
            Kind::LogoBackfill => self.logo_backfill(ctx).await,
            Kind::SeasonPosterBackfill => self.season_poster_backfill(ctx).await,
            Kind::RatingBackfill => self.rating_backfill(ctx).await,
            Kind::Delay => {
                let secs = u64_field(&input.config, "seconds", 60).min(MAX_DELAY_SECS);
                let total_secs = usize::try_from(secs).unwrap_or(usize::MAX);
                for elapsed in 0..total_secs {
                    if ctx.is_cancelled() {
                        return cancelled();
                    }
                    ctx.report_progress(counting_progress(
                        elapsed,
                        total_secs,
                        format!("等待中，剩余 {} 秒", total_secs - elapsed),
                    ))
                    .await;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                ctx.report_progress(counting_progress(total_secs, total_secs, "等待结束"))
                    .await;
                succeeded(upstream, None)
            }
            _ => match Box::pin(self.run_action(ctx, &input.config)).await {
                Ok(report) => {
                    ctx.log(LogLevel::Info, &report.summary, json!({})).await;
                    succeeded(report.to_value(), None)
                }
                Err(message) => NodeOutcome::RetryableError {
                    code: "ACTION_FAILED".to_owned(),
                    message,
                    retry_after_secs: None,
                },
            },
        }
    }
}

pub(crate) fn parse_plugin_task_output(out: &str, max_summary_chars: usize) -> (String, u64, u64) {
    match serde_json::from_str::<Value>(out) {
        Ok(v) if v.is_object() => (
            v.get("summary")
                .and_then(Value::as_str)
                .unwrap_or("插件任务已完成")
                .chars()
                .take(max_summary_chars)
                .collect(),
            u64_field(&v, "changed", 0),
            u64_field(&v, "issues", 0),
        ),
        _ if out.trim().is_empty() => ("插件任务已完成".to_owned(), 0, 0),
        _ => (out.chars().take(max_summary_chars).collect(), 0, 0),
    }
}

fn cancelled() -> NodeOutcome {
    NodeOutcome::FatalError {
        code: "CANCELLED".to_owned(),
        message: "已取消".to_owned(),
    }
}

impl BuiltinNode {
    /// Probes pending files via the shared anti-risk batch engine, bounded by `max_files`.
    async fn probe_backfill(
        &self,
        ctx: &mut dyn NodeExecutionContext,
        config: &Value,
    ) -> NodeOutcome {
        let state = &self.state;
        let pool = state.db.pool();
        let defaults = load_settings(pool).await.unwrap_or_default();
        let max_files =
            u64_field(config, "max_files", defaults.backfill_max_files).clamp(1, PROBE_MAX_FILES);
        let workers = u64_field(config, "workers", defaults.workers).clamp(1, PROBE_MAX_WORKERS);
        let interval = f64_field(config, "interval_secs", defaults.interval_secs)
            .clamp(PROBE_MIN_INTERVAL_SECS, PROBE_MAX_INTERVAL_SECS);
        let include_shares = config
            .get("include_shares")
            .and_then(Value::as_bool)
            .unwrap_or(defaults.include_shares);

        let pending = match MediaRepo::list_pending_probe_files(pool).await {
            Ok(rows) => rows,
            Err(err) => {
                return NodeOutcome::RetryableError {
                    code: "ACTION_FAILED".to_owned(),
                    message: err.to_string(),
                    retry_after_secs: None,
                };
            }
        };

        let result = run_probe_batch(
            state,
            pending,
            ProbeRunOptions {
                max_files: Some(usize::try_from(max_files).unwrap_or(usize::MAX)),
                workers,
                interval_secs: interval,
                include_shares,
            },
            &|| ctx.is_cancelled(),
            &|p| {
                let ctx_ref = &*ctx;
                async move {
                    ctx_ref
                        .report_progress(NodeProgress {
                            done: p.done,
                            total: p.total,
                            succeeded: Some(p.probed),
                            failed: Some(p.failed),
                            current: Some(p.current),
                        })
                        .await;
                }
            },
        )
        .await;

        if ctx.is_cancelled() {
            return cancelled();
        }
        for entry in result.logs {
            let level = match entry.kind {
                ProbeLogKind::Info => LogLevel::Info,
                ProbeLogKind::Warn => LogLevel::Warn,
            };
            ctx.log(level, &entry.message, entry.meta).await;
        }
        if result.ffprobe_missing {
            return succeeded(ActionReport::new(result.summary, 0, 1).to_value(), None);
        }

        let issues = result.failed + u64::from(result.stopped_reason.is_some());
        let report = ActionReport::new(result.summary, result.probed, issues);
        succeeded(report.to_value(), None)
    }

    /// Backfills missing `ClearLogo` artwork with live progress and cancellation support.
    async fn logo_backfill(&self, ctx: &mut dyn NodeExecutionContext) -> NodeOutcome {
        ctx.report_progress(counting_progress(0, 0, "正在统计待补全影片"))
            .await;
        let result = crate::logo_sync::run_backfill(&self.state, &|| ctx.is_cancelled(), &|p| {
            let ctx_ref = &*ctx;
            async move {
                ctx_ref
                    .report_progress(NodeProgress {
                        done: p.done,
                        total: p.total,
                        succeeded: Some(p.cached),
                        failed: Some(p.failed),
                        current: p.current,
                    })
                    .await;
            }
        })
        .await;

        if ctx.is_cancelled() {
            return cancelled();
        }
        let report = match result {
            Ok(report) => report,
            Err(message) => {
                return NodeOutcome::RetryableError {
                    code: "ACTION_FAILED".to_owned(),
                    message,
                    retry_after_secs: None,
                };
            }
        };
        let summary = crate::logo_sync::format_backfill_summary(&report);
        if report.tmdb_unconfigured {
            ctx.log(LogLevel::Warn, &summary, json!({})).await;
            return succeeded(ActionReport::new(summary, 0, 1).to_value(), None);
        }
        for line in &report.failed {
            ctx.log(LogLevel::Warn, line, json!({})).await;
        }
        ctx.log(LogLevel::Info, &summary, json!({})).await;
        let changed = u64::try_from(report.cached).unwrap_or(u64::MAX);
        let issues = u64::try_from(report.failed.len()).unwrap_or(u64::MAX);
        succeeded(ActionReport::new(summary, changed, issues).to_value(), None)
    }

    /// Backfills missing per-season posters with live progress and cancellation support.
    async fn season_poster_backfill(&self, ctx: &mut dyn NodeExecutionContext) -> NodeOutcome {
        ctx.report_progress(counting_progress(0, 0, "正在统计待补全剧集"))
            .await;
        let result =
            crate::season_poster_sync::run_backfill(&self.state, &|| ctx.is_cancelled(), &|p| {
                let ctx_ref = &*ctx;
                async move {
                    ctx_ref
                        .report_progress(NodeProgress {
                            done: p.done,
                            total: p.total,
                            succeeded: Some(p.cached),
                            failed: Some(p.failed),
                            current: p.current,
                        })
                        .await;
                }
            })
            .await;

        if ctx.is_cancelled() {
            return cancelled();
        }
        let report = match result {
            Ok(report) => report,
            Err(message) => {
                return NodeOutcome::RetryableError {
                    code: "ACTION_FAILED".to_owned(),
                    message,
                    retry_after_secs: None,
                };
            }
        };
        let summary = crate::season_poster_sync::format_backfill_summary(&report);
        if report.tmdb_unconfigured {
            ctx.log(LogLevel::Warn, &summary, json!({})).await;
            return succeeded(ActionReport::new(summary, 0, 1).to_value(), None);
        }
        for line in &report.failed {
            ctx.log(LogLevel::Warn, line, json!({})).await;
        }
        ctx.log(LogLevel::Info, &summary, json!({})).await;
        let changed = u64::try_from(report.cached).unwrap_or(u64::MAX);
        let issues = u64::try_from(report.failed.len()).unwrap_or(u64::MAX);
        succeeded(ActionReport::new(summary, changed, issues).to_value(), None)
    }

    /// Updates `IMDb` scores and fills in missing Rotten Tomatoes ones.
    async fn rating_backfill(&self, ctx: &mut dyn NodeExecutionContext) -> NodeOutcome {
        ctx.report_progress(counting_progress(0, 0, "正在更新 IMDb 评分"))
            .await;
        let result = crate::ratings::run_backfill(
            &self.state,
            &|| ctx.is_cancelled(),
            &|done, total, scored| {
                let ctx_ref = &*ctx;
                async move {
                    ctx_ref
                        .report_progress(NodeProgress {
                            succeeded: Some(scored),
                            ..counting_progress(done, total, "正在补全烂番茄评分")
                        })
                        .await;
                }
            },
        )
        .await;

        if ctx.is_cancelled() {
            return cancelled();
        }
        let report = match result {
            Ok(report) => report,
            Err(err) => {
                return NodeOutcome::RetryableError {
                    code: "ACTION_FAILED".to_owned(),
                    message: err.to_string(),
                    retry_after_secs: None,
                };
            }
        };
        for line in &report.problems {
            ctx.log(LogLevel::Warn, line, json!({})).await;
        }
        let summary = report.summary();
        ctx.log(LogLevel::Info, &summary, json!({})).await;
        let changed = report
            .imdb
            .saturating_add(u64::try_from(report.scored).unwrap_or(u64::MAX));
        let issues = u64::try_from(report.problems.len()).unwrap_or(u64::MAX);
        succeeded(ActionReport::new(summary, changed, issues).to_value(), None)
    }
}

fn counting_progress(done: usize, total: usize, label: impl Into<String>) -> NodeProgress {
    NodeProgress {
        done,
        total,
        current: Some(label.into()),
        ..NodeProgress::default()
    }
}

async fn with_media_progress<T>(
    ctx: &dyn NodeExecutionContext,
    tx: watch::Sender<TaskProgress>,
    mut rx: watch::Receiver<TaskProgress>,
    execute: impl std::future::Future<Output = T>,
    prefix: &str,
) -> T {
    let forward = async {
        while rx.changed().await.is_ok() {
            let p = rx.borrow_and_update().clone();
            let current = p
                .current
                .map_or_else(|| prefix.to_owned(), |item| format!("{prefix}：{item}"));
            ctx.report_progress(counting_progress(p.done, p.total, current))
                .await;
        }
    };
    let (result, ()) = tokio::join!(
        async {
            let result = Box::pin(execute).await;
            drop(tx);
            result
        },
        forward
    );
    result
}

fn succeeded(out: Value, branch: Option<&str>) -> NodeOutcome {
    NodeOutcome::Succeeded {
        outputs: HashMap::from([("out".to_owned(), out)]),
        active_branch: branch.map(str::to_owned),
        metrics: json!({}),
    }
}

impl BuiltinNode {
    #[allow(clippy::too_many_lines)]
    async fn run_action(
        &self,
        ctx: &dyn NodeExecutionContext,
        config: &Value,
    ) -> Result<ActionReport, String> {
        let state = &self.state;
        let initial_message = match self.kind {
            Kind::ScanLifeEvents => "正在读取 115 文件动态",
            Kind::ScanLibrary => "正在读取媒体库目录",
            Kind::SyncStrm => "正在准备 STRM 补写",
            Kind::RefreshSubscriptions => "正在检查订阅缺集",
            Kind::Acquire => "正在搜索可下载资源",
            Kind::UpgradeLibrary => "正在查找更好的版本",
            Kind::RecomputeWashing => "正在重算文件画质分数",
            Kind::SharePatrol => "正在检查分享有效性",
            Kind::Speedtest => "正在读取待测速账号",
            Kind::PluginTask => "正在准备插件任务",
            Kind::CleanupRecords => "正在清理已结束的旧记录",
            Kind::Doctor => "正在检查系统健康项",
            _ => "正在执行",
        };
        ctx.report_progress(counting_progress(0, 0, initial_message))
            .await;
        match self.kind {
            Kind::ScanLifeEvents => Box::pin(self.scan_new_files(ctx)).await,
            Kind::ScanLibrary => Box::pin(self.scan_libraries(ctx, config)).await,
            Kind::SyncStrm => {
                let paths = state
                    .media_pipeline
                    .load_storage_paths()
                    .await
                    .map_err(|e| e.to_string())?;
                if !paths.export_strm || paths.strm_root_dir.trim().is_empty() {
                    return Ok(ActionReport::new("未开启 STRM 导出，已跳过", 0, 0));
                }
                let (tx, rx) = watch::channel(TaskProgress::default());
                let worker = tx.clone();
                let r = with_media_progress(
                    ctx,
                    tx,
                    rx,
                    async move {
                        state
                            .media_pipeline
                            .sync_existing_strm_exports(Some(&worker))
                            .await
                    },
                    "补写 STRM",
                )
                .await
                .map_err(|e| e.to_string())?;
                let written = (r.written_strm + r.written_nfo) as u64;
                Ok(ActionReport::new(
                    format!(
                        "检查 {} 个文件，写入 STRM {}、NFO {}",
                        r.scanned_files, r.written_strm, r.written_nfo
                    ),
                    written,
                    0,
                ))
            }
            Kind::RefreshSubscriptions => {
                let r = crate::routes::discover::refresh_all_subscriptions(state)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(ActionReport::new(
                    format!(
                        "检查 {} 个订阅，{} 个有变化，{} 个已完成",
                        r.checked, r.changed, r.fulfilled
                    ),
                    r.changed as u64,
                    0,
                ))
            }
            Kind::Acquire => {
                let max = usize::try_from(u64_field(config, "max_per_run", 10)).unwrap_or(10);
                let r = crate::acquisition::acquire_missing(state, None, max).await?;
                if let Some(reason) = r.skipped {
                    return Ok(ActionReport::new(format!("{reason}，已跳过"), 0, 0));
                }
                Ok(ActionReport::new(
                    format!(
                        "检查 {} 个订阅，搜索 {} 个，获取 {} 个资源，失败 {} 个",
                        r.checked, r.searched, r.submitted, r.failed
                    ),
                    r.submitted as u64,
                    r.failed as u64,
                ))
            }
            Kind::UpgradeLibrary => {
                let count = |key, default: usize| {
                    usize::try_from(u64_field(config, key, default as u64)).unwrap_or(default)
                };
                let r = crate::upgrade::upgrade_library(
                    state,
                    count("max_checks", crate::upgrade::DEFAULT_MAX_CHECKS),
                    count("max_per_run", crate::upgrade::DEFAULT_MAX_FETCHES),
                )
                .await?;
                if let Some(reason) = r.skipped {
                    return Ok(ActionReport::new(format!("{reason}，已跳过"), 0, 0));
                }
                Ok(ActionReport::new(
                    format!(
                        "检查 {} 部，获取 {} 个更好的版本，失败 {} 个",
                        r.checked, r.submitted, r.failed
                    ),
                    r.submitted as u64,
                    r.failed as u64,
                ))
            }
            Kind::RecomputeWashing => {
                let r = state
                    .media_pipeline
                    .recompute_washing()
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(ActionReport::new(
                    format!("重算 {} 个文件，{} 个分数有变化", r.scanned, r.changed),
                    r.changed,
                    0,
                ))
            }
            Kind::SharePatrol => {
                let r = crate::share_patrol::patrol_shares(state, None, None).await?;
                let purged = if r.purge.purged_shares > 0 {
                    format!(
                        "，清理 {} 个分享（{} 个文件）",
                        r.purge.purged_shares, r.purge.purged_files
                    )
                } else {
                    String::new()
                };
                let summary = format!(
                    "检查 {} 个分享，有效 {}，失效 {}{purged}",
                    r.checked, r.valid, r.expired
                );
                Ok(ActionReport::new(
                    summary,
                    r.changed_nodes,
                    r.expired as u64,
                ))
            }
            Kind::Speedtest => self.speedtest(ctx).await,
            Kind::PluginTask => self.run_plugin_task(ctx, config).await,
            Kind::CleanupRecords => {
                cleanup_records(state, u64_field(config, "older_than_days", 30)).await
            }
            Kind::Doctor => {
                let r = crate::doctor::run_doctor(state).await;
                let mut summary = format!("正常 {}，警告 {}，错误 {}", r.ok, r.warn, r.error);
                let problems: Vec<_> = r
                    .checks
                    .iter()
                    .filter(|c| c.status != crate::doctor::CheckStatus::Ok)
                    .map(|c| format!("{}：{}", c.title, c.detail))
                    .collect();
                if !problems.is_empty() {
                    summary = format!("{summary}。{}", problems.join("；"));
                }
                Ok(ActionReport::new(summary, 0, (r.warn + r.error) as u64))
            }
            Kind::ScheduleTrigger
            | Kind::ManualTrigger
            | Kind::Branch
            | Kind::Delay
            | Kind::ProbeBackfill
            | Kind::LogoBackfill
            | Kind::SeasonPosterBackfill
            | Kind::RatingBackfill
            | Kind::Notify => Ok(ActionReport::new("", 0, 0)),
        }
    }

    async fn send_notification(
        &self,
        ctx: &mut dyn NodeExecutionContext,
        config: &Value,
        upstream: &Value,
    ) -> NodeOutcome {
        let count = |key: &str| upstream.get(key).and_then(Value::as_u64).unwrap_or(0);
        let issues = count("issues");
        let send = match str_field(config, "when", "always") {
            "issues" => issues > 0,
            "changed" => count("changed") > 0,
            _ => true,
        };
        if !send {
            return succeeded(
                ActionReport::new("条件未满足，未发送通知", 0, 0).to_value(),
                None,
            );
        }
        let pool = self.state.db.pool();
        let name = match WorkflowRepo::get_run(pool, ctx.run_id()).await {
            Ok(Some(run)) => WorkflowRepo::get(pool, run.workflow_id)
                .await
                .ok()
                .flatten()
                .map(|w| w.name),
            _ => None,
        }
        .unwrap_or_else(|| "工作流".to_owned());
        let body = upstream
            .get("summary")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("运行完成")
            .to_owned();
        let msg = meridian_plugin_host::Notification {
            topic: "workflow.notify".to_owned(),
            title: name,
            body,
            poster_url: None,
            level: if issues > 0 { "warning" } else { "info" }.to_owned(),
            card: None,
            digest: Vec::new(),
        };
        let only = Uuid::parse_str(str_field(config, "instance", "all")).ok();
        ctx.report_progress(counting_progress(0, 0, "正在发送通知"))
            .await;
        let results = crate::notifications::deliver_all(&self.state, &msg, only).await;
        if results.is_empty() {
            return succeeded(
                ActionReport::new("没有开启的通知渠道，未发送", 0, 1).to_value(),
                None,
            );
        }
        let failed: Vec<String> = results
            .iter()
            .filter_map(|d| {
                d.result
                    .as_ref()
                    .err()
                    .map(|e| format!("{}：{e}", d.plugin))
            })
            .collect();
        if failed.is_empty() {
            let summary = format!("已推送到 {} 个渠道", results.len());
            ctx.log(LogLevel::Info, &summary, json!({})).await;
            succeeded(ActionReport::new(summary, 0, 0).to_value(), None)
        } else {
            NodeOutcome::RetryableError {
                code: "NOTIFY_FAILED".to_owned(),
                message: format!("推送失败：{}", failed.join("；")),
                retry_after_secs: None,
            }
        }
    }

    /// Runs a `task` plugin; its JSON output may carry `summary` / `changed` / `issues`.
    async fn run_plugin_task(
        &self,
        ctx: &dyn NodeExecutionContext,
        config: &Value,
    ) -> Result<ActionReport, String> {
        let id = Uuid::parse_str(str_field(config, "instance", ""))
            .map_err(|_| "没有选择插件".to_owned())?;
        let runtime = &self.state.plugin_runtime;
        let inst = runtime
            .load_enabled(id, Some(meridian_plugin_sdk::PluginCapability::Task))
            .await
            .map_err(|e| e.to_string())?;
        ctx.report_progress(counting_progress(
            0,
            0,
            format!("正在运行插件：{}", inst.display_name),
        ))
        .await;
        let (out, _) = runtime
            .run_task(&inst, "workflow")
            .await
            .map_err(|e| format!("{}：{e}", inst.display_name))?;
        let (summary, changed, issues) = parse_plugin_task_output(&out, 200);
        Ok(ActionReport::new(summary, changed, issues))
    }

    /// What is new in 115, then in the pending folders of plugin drives. A drive that fails is
    /// only noted: it never takes the 115 result with it.
    async fn scan_new_files(&self, ctx: &dyn NodeExecutionContext) -> Result<ActionReport, String> {
        let state = &self.state;
        let drives = crate::cloud_drive::watched(state).await.unwrap_or_default();
        if drives.is_empty() {
            return self.scan_events(ctx, None, "同步 115 动态").await;
        }
        let has_115 = StorageAndLibraryRepo::list_storage_accounts(state.db.pool())
            .await
            .map_err(|e| e.to_string())?
            .iter()
            .any(|a| a.enabled && a.driver_type == "p115");
        let main = if has_115 {
            self.scan_events(ctx, None, "同步 115 动态").await
        } else {
            Ok(ActionReport::new("", 0, 0))
        };
        let mut notes = Vec::new();
        let (mut changed, mut issues) = (0, 0);
        for (account, name) in drives {
            if ctx.is_cancelled() {
                break;
            }
            match self
                .scan_events(ctx, Some(account), &format!("扫描{name}"))
                .await
            {
                Ok(r) => {
                    changed += r.changed;
                    issues += r.issues;
                    notes.push(format!("{name}：{}", r.summary));
                }
                Err(e) => {
                    issues += 1;
                    notes.push(format!("{name}失败：{e}"));
                }
            }
        }
        let mut action = main?;
        if !action.summary.is_empty() {
            notes.insert(0, std::mem::take(&mut action.summary));
        }
        action.summary = notes.join("；");
        action.changed += changed;
        action.issues += issues;
        Ok(action)
    }

    async fn scan_events(
        &self,
        ctx: &dyn NodeExecutionContext,
        account_id: Option<Uuid>,
        label: &str,
    ) -> Result<ActionReport, String> {
        let state = &self.state;
        let request = OrganizeScanRequest {
            account_id,
            ..scan_request(ScanSourceMode::P115LifeEvents, None)
        };
        let (tx, rx) = watch::channel(TaskProgress::default());
        let worker = tx.clone();
        let report = Box::pin(with_media_progress(
            ctx,
            tx,
            rx,
            async move {
                state
                    .media_pipeline
                    .run_scan_and_organize(request, Some(&worker))
                    .await
            },
            label,
        ))
        .await
        .map_err(|e| e.to_string())?;
        let mut action = organize_report(&report);
        if !ctx.is_cancelled() && !report.pending_probe_file_ids.is_empty() {
            let count = report.pending_probe_file_ids.len();
            if let Ok(Some(_)) = enqueue_post_ingest_probe_if_enabled(
                state,
                report.pending_probe_file_ids,
                None,
                label,
            )
            .await
            {
                let _ = write!(action.summary, "；已将 {count} 个新文件加入媒体探测");
            }
        }
        Ok(action)
    }

    async fn scan_libraries(
        &self,
        ctx: &dyn NodeExecutionContext,
        config: &Value,
    ) -> Result<ActionReport, String> {
        let state = &self.state;
        let selected = str_field(config, "library_id", "all");
        let libraries = StorageAndLibraryRepo::list_libraries(state.db.pool())
            .await
            .map_err(|e| e.to_string())?;
        let selected_libraries: Vec<_> = libraries
            .iter()
            .filter(|l| selected == "all" || l.id.to_string() == selected)
            .collect();
        if selected_libraries.is_empty() {
            return Err(if selected == "all" {
                "还没有媒体库".to_owned()
            } else {
                "所选媒体库已不存在".to_owned()
            });
        }
        let mut total = ActionReport::new("", 0, 0);
        let mut indexed = 0usize;
        let mut discovered = 0usize;
        let mut errors = Vec::new();
        let mut probe_file_ids = Vec::new();
        let count = selected_libraries.len();
        for (i, library) in selected_libraries.into_iter().enumerate() {
            if ctx.is_cancelled() {
                return Err("已取消".to_owned());
            }
            let label = format!("媒体库 {}/{}：{}", i + 1, count, library.name);
            let (tx, rx) = watch::channel(TaskProgress::default());
            let worker = tx.clone();
            match Box::pin(with_media_progress(
                ctx,
                tx,
                rx,
                async move {
                    state
                        .media_pipeline
                        .run_scan_and_organize(
                            scan_request(ScanSourceMode::Library, Some(library.id)),
                            Some(&worker),
                        )
                        .await
                },
                &label,
            ))
            .await
            {
                Ok(r) => {
                    discovered += r.discovered;
                    indexed += r.indexed;
                    total.issues += (r.needs_manual_fix + r.failed) as u64;
                    probe_file_ids.extend(r.pending_probe_file_ids);
                }
                Err(e) => errors.push(e.to_string()),
            }
        }
        if indexed == 0 && discovered == 0 && !errors.is_empty() {
            return Err(errors.join("；"));
        }
        total.changed = indexed as u64;
        total.issues += errors.len() as u64;
        total.summary = format!("发现 {discovered} 个文件，入库 {indexed} 个");
        if !ctx.is_cancelled() && !probe_file_ids.is_empty() {
            let count = probe_file_ids.len();
            if let Ok(Some(_)) =
                enqueue_post_ingest_probe_if_enabled(state, probe_file_ids, None, "扫描媒体库")
                    .await
            {
                let _ = write!(total.summary, "；已将 {count} 个新文件加入媒体探测");
            }
        }
        if total.issues > 0 {
            let _ = write!(total.summary, "，{} 个需要处理", total.issues);
        }
        Ok(total)
    }

    async fn speedtest(&self, ctx: &dyn NodeExecutionContext) -> Result<ActionReport, String> {
        let state = &self.state;
        let accounts = StorageAndLibraryRepo::list_storage_accounts(state.db.pool())
            .await
            .map_err(|e| e.to_string())?;
        let mut parts = Vec::new();
        let mut failed = 0u64;
        let enabled: Vec<_> = accounts
            .iter()
            .filter(|a| a.driver_type == "p115" && a.enabled)
            .collect();
        for (i, acct) in enabled.iter().enumerate() {
            if ctx.is_cancelled() {
                return Err("已取消".to_owned());
            }
            ctx.report_progress(counting_progress(
                i,
                enabled.len(),
                format!("正在测速：{}", acct.display_name),
            ))
            .await;
            match crate::playback_pool::run_speedtest(state, acct.id, "workflow").await {
                Ok(r) => parts.push(format!("{} {:.1} Mbps", acct.display_name, r.mbps)),
                Err(e) => {
                    failed += 1;
                    parts.push(format!("{} 失败（{}）", acct.display_name, e.detail));
                }
            }
        }
        ctx.report_progress(counting_progress(parts.len(), enabled.len(), "测速结束"))
            .await;
        if parts.is_empty() {
            return Err("没有启用的 115 账号".to_owned());
        }
        Ok(ActionReport::new(
            parts.join("，"),
            (parts.len() as u64) - failed,
            failed,
        ))
    }
}

fn scan_request(mode: ScanSourceMode, library_id: Option<Uuid>) -> OrganizeScanRequest {
    OrganizeScanRequest {
        source_mode: mode,
        action_mode: OrganizeActionMode::Organize,
        library_id,
        account_id: None,
        remote_cid: None,
        local_dir: None,
        max_items: meridian_media::DEFAULT_SCAN_MAX_ITEMS,
        run_probe: None,
        share: None,
    }
}

fn organize_report(r: &meridian_media::OrganizeBatchReport) -> ActionReport {
    let issues = (r.needs_manual_fix + r.failed) as u64;
    let mut summary = format!("发现 {} 个新文件，入库 {} 个", r.discovered, r.indexed);
    if r.duplicates > 0 {
        let _ = write!(summary, "，重复 {} 个", r.duplicates);
    }
    if issues > 0 {
        let _ = write!(summary, "，{issues} 个需要处理");
    }
    ActionReport::new(summary, r.indexed as u64, issues)
}

async fn cleanup_records(state: &AppState, days: u64) -> Result<ActionReport, String> {
    let pool = state.db.pool();
    let days = i64::try_from(days.clamp(1, 3650)).unwrap_or(30);
    let before = OffsetDateTime::now_utc() - time::Duration::days(days);
    let owned = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let jobs = OutboxRepo::cleanup(
        pool,
        &owned(&OUTBOX_DELETABLE_STATUSES),
        Some(before),
        false,
    )
    .await
    .map_err(|e| e.to_string())?;
    let logs = OrganizeRepo::cleanup(
        pool,
        &owned(&ORGANIZE_CLEANUP_STATUSES),
        Some(before),
        false,
    )
    .await
    .map_err(|e| e.to_string())?;
    let runs = WorkflowRepo::cleanup_runs(pool, before)
        .await
        .map_err(|e| e.to_string())?;
    if let Err(err) = state.media_pipeline.sweep_subtitle_files().await {
        tracing::warn!(%err, "sweeping leftover subtitle files failed");
    }
    Ok(ActionReport::new(
        format!("清理 {days} 天前的任务记录 {jobs} 条、整理记录 {logs} 条、运行记录 {runs} 条"),
        jobs + logs + runs,
        0,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_node_fields_include_raised_max_files() {
        let fields = node_fields(Kind::ProbeBackfill);
        assert_eq!(fields[1]["max"], PROBE_MAX_FILES);
    }
}
