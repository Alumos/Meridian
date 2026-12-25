//! Official plugins shipped inside the server binary.
//!
//! WASM components are built from `plugins/` with `mise run plugins`; the
//! resulting `.wasm` files under `official/` are embedded here.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// An official plugin: manifest, settings form, artifact and default instance.
pub struct OfficialPlugin {
    pub plugin_toml: &'static str,
    pub sdui_schema: Value,
    /// Component bytes; empty for `builtin` plugins implemented by the server itself.
    pub wasm: &'static [u8],
    pub default_slug: &'static str,
    pub default_display_name: &'static str,
    pub default_config: Value,
    /// Plugins that need the admin's credentials start switched off.
    pub default_enabled: bool,
}

/// Plugin id of the official notifier.
pub const NOTIFY_PLUGIN_ID: &str = "org.meridian.notify";
/// Plugin id of the built-in "分享直连" feature (0-byte share ingestion, `FR-02`).
pub const SHARE_DIRECT_PLUGIN_ID: &str = "org.meridian.share-direct";
/// Default validity patrol interval for share direct ingestion.
pub const SHARE_DIRECT_DEFAULT_PATROL_HOURS: u64 = 6;

/// Plugin id of the official Torznab search plugin.
pub const TORZNAB_PLUGIN_ID: &str = "org.meridian.torznab";
/// Plugin id of the official RE0 resource search plugin.
pub const RE0_PLUGIN_ID: &str = "org.meridian.re0";
/// Plugin id of the official qBittorrent downloader.
pub const QBITTORRENT_PLUGIN_ID: &str = "org.meridian.qbittorrent";
/// Plugin id of the official media-server refresh task.
pub const MEDIA_REFRESH_PLUGIN_ID: &str = "org.meridian.media-refresh";
/// Plugin id of the official danmaku plugin.
pub const DANMAKU_PLUGIN_ID: &str = "org.meridian.danmaku";
/// Plugin id of the built-in 115 cloud download (离线下载) downloader.
pub const OFFLINE115_PLUGIN_ID: &str = "org.meridian.offline115";
/// Plugin id of the built-in Telegram bot (rich notifications, search, link intake).
pub const TELEGRAM_PLUGIN_ID: &str = "org.meridian.telegram";

/// Config toggles a notifier instance uses to opt into each kind of notification.
pub const NOTIFY_TOPIC_KEYS: &[(&str, &str)] = &[
    ("media.indexed", "notify_indexed"),
    ("request.created", "notify_request"),
    ("workflow.failed", "notify_workflow_failed"),
    ("subscription.updated", "notify_subscription"),
];

const NOTIFY_WASM: &[u8] = include_bytes!("../official/notify.wasm");
const TORZNAB_WASM: &[u8] = include_bytes!("../official/torznab.wasm");
const QBITTORRENT_WASM: &[u8] = include_bytes!("../official/qbittorrent.wasm");
const MEDIA_REFRESH_WASM: &[u8] = include_bytes!("../official/media-refresh.wasm");
const DANMAKU_WASM: &[u8] = include_bytes!("../official/danmaku.wasm");
const RE0_WASM: &[u8] = include_bytes!("../official/re0.wasm");

/// Test fixture: requests the URL it is given and tries to read a host file.
#[cfg(test)]
pub const SANDBOX_PROBE_WASM: &[u8] = include_bytes!("../official/fixtures/sandbox-probe.wasm");

const NOTIFY_PLUGIN_TOML: &str = r#"
[plugin]
id = "org.meridian.notify"
name = "消息通知"
version = "1.0.0"
api_version = "1.0"
runtime = "wasm"
entry = "notify.wasm"
capabilities = ["notifier"]
allow_clone = true
min_meridian_version = "1.0.0"
description = "影片入库、家人求片或工作流出错时，推送到 Bark、企业微信、Server 酱或自定义 Webhook"

[permissions]
http_domains = ["api.day.app", "qyapi.weixin.qq.com", "sctapi.ftqq.com", "push.ft07.com"]
config_domains = ["bark_server", "webhook_url"]
events = []
secrets = ["bark_key", "wecom_key", "serverchan_key"]
"#;

const TORZNAB_PLUGIN_TOML: &str = r#"
[plugin]
id = "org.meridian.torznab"
name = "Torznab 搜索"
version = "1.0.0"
api_version = "1.0"
runtime = "wasm"
entry = "torznab.wasm"
capabilities = ["search"]
allow_clone = true
min_meridian_version = "1.0.0"
description = "通过 Prowlarr 或 Jackett 为订阅搜索缺失的影片和剧集"

[permissions]
http_domains = []
config_domains = ["base_url"]
events = []
secrets = ["api_key"]
"#;

const RE0_PLUGIN_TOML: &str = r#"
[plugin]
id = "org.meridian.re0"
name = "RE0"
version = "1.0.0"
api_version = "1.0"
runtime = "wasm"
entry = "re0.wasm"
capabilities = ["search", "task"]
allow_clone = false
min_meridian_version = "1.0.0"
description = "按 TMDb 在 RE0 资源站查找 115 分享和磁力，用你的 RE0 账号积分解锁后入库，并可每天自动签到"

[permissions]
http_domains = ["re0.me"]
config_domains = ["api_base"]
events = []
secrets = ["app_secret", "callback_url", "oauth_state", "access_token", "refresh_token"]
"#;

const QBITTORRENT_PLUGIN_TOML: &str = r#"
[plugin]
id = "org.meridian.qbittorrent"
name = "qBittorrent"
version = "1.0.0"
api_version = "1.0"
runtime = "wasm"
entry = "qbittorrent.wasm"
capabilities = ["downloader"]
allow_clone = true
min_meridian_version = "1.0.0"
description = "把订阅找到的资源交给 qBittorrent 下载，下载完成后自动整理入库"

[permissions]
http_domains = []
config_domains = ["base_url"]
events = []
secrets = ["password"]
"#;

const MEDIA_REFRESH_PLUGIN_TOML: &str = r#"
[plugin]
id = "org.meridian.media-refresh"
name = "媒体服务器刷新"
version = "1.0.0"
api_version = "1.0"
runtime = "wasm"
entry = "media-refresh.wasm"
capabilities = ["task"]
allow_clone = true
min_meridian_version = "1.0.0"
description = "整理入库后通知 Emby、Jellyfin 或 Plex 重新扫描媒体库，新片无需等待服务器自己的定时扫描"

[permissions]
http_domains = []
config_domains = ["base_url"]
events = []
secrets = ["api_key"]
"#;

const DANMAKU_PLUGIN_TOML: &str = r#"
[plugin]
id = "org.meridian.danmaku"
name = "弹幕"
version = "1.0.0"
api_version = "1.0"
runtime = "wasm"
entry = "danmaku.wasm"
capabilities = ["subtitle-danmaku"]
allow_clone = true
min_meridian_version = "1.0.0"
description = "影院播放时显示 B 站、腾讯视频、爱奇艺、优酷、芒果 TV 的弹幕，也可以接入 dandanplay 兼容的弹幕 API"

[permissions]
http_domains = ["360kan.com", "bilibili.com", "video.qq.com", "iqiyi.com", "youku.com", "mgtv.com"]
config_domains = ["api_url"]
events = []
secrets = ["api_url"]
"#;

/// Built-in danmaku platforms: settings key and label, in the plugin's matching order.
const DANMAKU_PLATFORMS: &[(&str, &str)] = &[
    ("bilibili", "B 站"),
    ("tencent", "腾讯视频"),
    ("iqiyi", "爱奇艺"),
    ("youku", "优酷"),
    ("mgtv", "芒果 TV"),
];

fn danmaku_schema() -> Value {
    let builtin = json!({ "key": "source", "in": ["builtin"] });
    let mut fields = vec![json!({
        "type": "select", "key": "source", "label": "来源", "default": "builtin",
        "options": [
            { "value": "builtin", "label": "内置平台" },
            { "value": "custom", "label": "自定义弹幕 API" }
        ]
    })];
    for (key, label) in DANMAKU_PLATFORMS {
        fields.push(json!({
            "type": "toggle", "key": key, "label": label, "default": true, "visible_when": builtin
        }));
    }
    fields.push(json!({
        "type": "secret_input", "key": "api_url", "label": "API 地址", "vault_secret": "api_url",
        "visible_when": { "key": "source", "in": ["custom"] }
    }));
    json!({
        "schema_version": "1.0",
        "sections": [{
            "title": "弹幕来源",
            "fields": fields,
            "actions": [{ "id": "test", "label": "检查来源", "style": "primary" }]
        }]
    })
}

fn danmaku_default_config() -> Value {
    let mut cfg = serde_json::Map::new();
    cfg.insert("source".to_owned(), json!("builtin"));
    for (key, _) in DANMAKU_PLATFORMS {
        cfg.insert((*key).to_owned(), json!(true));
    }
    Value::Object(cfg)
}

const OFFLINE115_PLUGIN_TOML: &str = r#"
[plugin]
id = "org.meridian.offline115"
name = "115 离线下载"
version = "1.0.0"
api_version = "1.0"
runtime = "builtin"
entry = "builtin"
capabilities = ["downloader"]
allow_clone = false
min_meridian_version = "1.0.0"
description = "把订阅找到的资源交给 115 云下载，存进待整理目录，下载完成后自动整理入库"

[permissions]
http_domains = []
events = []
secrets = []
"#;

const TELEGRAM_PLUGIN_TOML: &str = r#"
[plugin]
id = "org.meridian.telegram"
name = "Telegram 机器人"
version = "1.0.0"
api_version = "1.0"
runtime = "builtin"
entry = "builtin"
capabilities = ["notifier"]
allow_clone = false
min_meridian_version = "1.0.0"
description = "入库海报卡片推送；在机器人里搜片、搜资源，发送 115 分享链接或磁力链即可转存、分享入库或离线下载"

[permissions]
http_domains = ["api.telegram.org"]
events = []
secrets = ["bot_token"]
"#;

fn telegram_schema() -> Value {
    json!({
        "schema_version": "1.0",
        "sections": [
            {
                "title": "机器人",
                "fields": [
                    { "type": "secret_input", "key": "bot_token", "label": "机器人令牌", "vault_secret": "bot_token" },
                    { "type": "text_input", "key": "chat_ids", "label": "会话 ID", "placeholder": "多个用逗号分隔" }
                ],
                "actions": [{ "id": "send_test", "label": "发送测试消息", "style": "primary" }]
            },
            {
                "title": "推送内容",
                "fields": [
                    { "type": "toggle", "key": "notify_indexed", "label": "影片入库", "default": true },
                    { "type": "toggle", "key": "notify_request", "label": "家人求片", "default": true },
                    { "type": "toggle", "key": "notify_workflow_failed", "label": "工作流出错", "default": true },
                    { "type": "toggle", "key": "notify_subscription", "label": "订阅下载与完成", "default": true }
                ]
            }
        ]
    })
}

const SHARE_DIRECT_PLUGIN_TOML: &str = r#"
[plugin]
id = "org.meridian.share-direct"
name = "分享直连"
version = "1.0.0"
api_version = "1.0"
runtime = "builtin"
entry = "builtin"
capabilities = ["storage-driver"]
allow_clone = false
min_meridian_version = "1.0.0"
description = "115 分享链接无需转存即可入库，播放时按需走分享直链，不占网盘空间"

[permissions]
http_domains = []
events = []
secrets = []
"#;

fn visible(channel: &str) -> Value {
    json!({ "key": "channel", "in": [channel] })
}

fn notify_schema() -> Value {
    json!({
        "schema_version": "1.0",
        "sections": [
            {
                "title": "推送渠道",
                "fields": [
                    {
                        "type": "select", "key": "channel", "label": "渠道", "default": "bark",
                        "options": [
                            { "value": "bark", "label": "Bark" },
                            { "value": "wecom", "label": "企业微信群机器人" },
                            { "value": "serverchan", "label": "Server 酱" },
                            { "value": "webhook", "label": "自定义 Webhook" }
                        ]
                    },
                    { "type": "text_input", "key": "bark_server", "label": "服务器", "placeholder": "https://api.day.app", "visible_when": visible("bark") },
                    { "type": "secret_input", "key": "bark_key", "label": "设备密钥", "vault_secret": "bark_key", "visible_when": visible("bark") },
                    { "type": "secret_input", "key": "wecom_key", "label": "机器人 key", "vault_secret": "wecom_key", "visible_when": visible("wecom") },
                    { "type": "secret_input", "key": "serverchan_key", "label": "SendKey", "vault_secret": "serverchan_key", "visible_when": visible("serverchan") },
                    { "type": "text_input", "key": "webhook_url", "label": "推送地址", "placeholder": "https://", "visible_when": visible("webhook") }
                ],
                "actions": [{ "id": "send_test", "label": "发送测试通知", "style": "primary" }]
            },
            {
                "title": "推送内容",
                "fields": [
                    { "type": "toggle", "key": "notify_indexed", "label": "影片入库", "default": true },
                    { "type": "toggle", "key": "notify_request", "label": "家人求片", "default": true },
                    { "type": "toggle", "key": "notify_workflow_failed", "label": "工作流出错", "default": true },
                    { "type": "toggle", "key": "notify_subscription", "label": "订阅下载与完成", "default": true }
                ]
            }
        ]
    })
}

fn torznab_schema() -> Value {
    json!({
        "schema_version": "1.0",
        "sections": [{
            "title": "Torznab",
            "fields": [
                { "type": "text_input", "key": "base_url", "label": "地址", "placeholder": "http://prowlarr:9696/1/api" },
                { "type": "secret_input", "key": "api_key", "label": "API Key", "vault_secret": "api_key" },
                { "type": "text_input", "key": "categories", "label": "分类", "placeholder": "2000,5000" }
            ],
            "actions": [{ "id": "test", "label": "测试连接", "style": "primary" }]
        }]
    })
}

fn re0_schema() -> Value {
    json!({
        "schema_version": "1.0",
        "sections": [
            {
                "title": "RE0 应用",
                "fields": [
                    { "type": "text_input", "key": "client_id", "label": "Client ID", "placeholder": "app_xxx" },
                    { "type": "secret_input", "key": "app_secret", "label": "应用 Secret", "vault_secret": "app_secret" },
                    { "type": "text_input", "key": "redirect_uri", "label": "回调地址", "placeholder": "https://meridian.example.org/re0/callback" }
                ],
                "actions": [{ "id": "authorize", "label": "打开授权页", "style": "primary" }]
            },
            {
                "title": "完成授权",
                "fields": [
                    { "type": "secret_input", "key": "callback_url", "label": "授权后的地址", "vault_secret": "callback_url", "placeholder": "授权后浏览器地址栏里的完整地址" }
                ],
                "actions": [
                    { "id": "connect", "label": "完成连接", "style": "primary" },
                    { "id": "test", "label": "测试连接" },
                    { "id": "disconnect", "label": "断开" }
                ]
            },
            {
                "title": "签到",
                "points_action": "points",
                "fields": [
                    { "type": "schedule", "key": "checkin_schedule", "label": "定时签到", "default": { "mode": "off" } },
                    {
                        "type": "select", "key": "checkin_mode", "label": "签到方式", "default": "normal",
                        "options": [
                            { "value": "normal", "label": "普通签到（4–10 积分）" },
                            { "value": "lucky", "label": "运气签到（波动大，可能扣分）" }
                        ]
                    }
                ],
                "actions": [{ "id": "checkin", "label": "立即签到", "style": "primary" }]
            }
        ]
    })
}

fn qbittorrent_schema() -> Value {
    json!({
        "schema_version": "1.0",
        "sections": [
            {
                "title": "WebUI",
                "fields": [
                    { "type": "text_input", "key": "base_url", "label": "地址", "placeholder": "http://192.168.1.10:8080" },
                    { "type": "text_input", "key": "username", "label": "用户名" },
                    { "type": "secret_input", "key": "password", "label": "密码", "vault_secret": "password" }
                ],
                "actions": [{ "id": "test", "label": "测试连接", "style": "primary" }]
            },
            {
                "title": "保存与整理",
                "fields": [
                    { "type": "text_input", "key": "save_path", "label": "保存位置", "placeholder": "/downloads" },
                    { "type": "text_input", "key": "category", "label": "分类", "default": "meridian" },
                    { "type": "text_input", "key": "local_dir", "label": "完成后整理的目录", "placeholder": "/media/downloads" }
                ]
            }
        ]
    })
}

fn media_refresh_schema() -> Value {
    json!({
        "schema_version": "1.0",
        "sections": [{
            "title": "媒体服务器",
            "fields": [
                {
                    "type": "select", "key": "server", "label": "类型", "default": "emby",
                    "options": [
                        { "value": "emby", "label": "Emby" },
                        { "value": "jellyfin", "label": "Jellyfin" },
                        { "value": "plex", "label": "Plex" }
                    ]
                },
                { "type": "text_input", "key": "base_url", "label": "地址", "placeholder": "http://192.168.1.10:8096" },
                { "type": "secret_input", "key": "api_key", "label": "API 密钥", "vault_secret": "api_key" }
            ],
            "actions": [
                { "id": "test", "label": "测试连接", "style": "primary" },
                { "id": "refresh", "label": "立即刷新" }
            ]
        }]
    })
}

/// All official plugins, in display order.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn official_plugins() -> Vec<OfficialPlugin> {
    vec![
        OfficialPlugin {
            plugin_toml: NOTIFY_PLUGIN_TOML,
            sdui_schema: notify_schema(),
            wasm: NOTIFY_WASM,
            default_slug: "notify",
            default_display_name: "消息通知",
            default_config: json!({
                "channel": "bark",
                "notify_indexed": true,
                "notify_request": true,
                "notify_workflow_failed": true
            }),
            default_enabled: false,
        },
        OfficialPlugin {
            plugin_toml: TELEGRAM_PLUGIN_TOML,
            sdui_schema: telegram_schema(),
            wasm: b"",
            default_slug: "telegram",
            default_display_name: "Telegram 机器人",
            default_config: json!({
                "notify_indexed": true,
                "notify_request": true,
                "notify_workflow_failed": true,
                "notify_subscription": true
            }),
            default_enabled: false,
        },
        OfficialPlugin {
            plugin_toml: RE0_PLUGIN_TOML,
            sdui_schema: re0_schema(),
            wasm: RE0_WASM,
            default_slug: "re0",
            default_display_name: "RE0",
            default_config: json!({}),
            default_enabled: false,
        },
        OfficialPlugin {
            plugin_toml: TORZNAB_PLUGIN_TOML,
            sdui_schema: torznab_schema(),
            wasm: TORZNAB_WASM,
            default_slug: "torznab",
            default_display_name: "Torznab 搜索",
            default_config: json!({}),
            default_enabled: false,
        },
        OfficialPlugin {
            plugin_toml: OFFLINE115_PLUGIN_TOML,
            sdui_schema: json!({
                "schema_version": "1.0",
                "sections": [{
                    "title": "115 云下载",
                    "fields": [],
                    "actions": [{ "id": "check", "label": "检查连接", "style": "primary" }]
                }]
            }),
            wasm: b"",
            default_slug: "offline115",
            default_display_name: "115 离线下载",
            default_config: json!({}),
            default_enabled: false,
        },
        OfficialPlugin {
            plugin_toml: QBITTORRENT_PLUGIN_TOML,
            sdui_schema: qbittorrent_schema(),
            wasm: QBITTORRENT_WASM,
            default_slug: "qbittorrent",
            default_display_name: "qBittorrent",
            default_config: json!({ "category": "meridian" }),
            default_enabled: false,
        },
        OfficialPlugin {
            plugin_toml: MEDIA_REFRESH_PLUGIN_TOML,
            sdui_schema: media_refresh_schema(),
            wasm: MEDIA_REFRESH_WASM,
            default_slug: "media-refresh",
            default_display_name: "媒体服务器刷新",
            default_config: json!({ "server": "emby" }),
            default_enabled: false,
        },
        OfficialPlugin {
            plugin_toml: DANMAKU_PLUGIN_TOML,
            sdui_schema: danmaku_schema(),
            wasm: DANMAKU_WASM,
            default_slug: "danmaku",
            default_display_name: "弹幕",
            default_config: danmaku_default_config(),
            default_enabled: true,
        },
        OfficialPlugin {
            plugin_toml: SHARE_DIRECT_PLUGIN_TOML,
            sdui_schema: json!({
                "schema_version": "1.0",
                "sections": [{
                    "title": "入库",
                    "fields": [
                        { "type": "toggle", "key": "save_expiring", "label": "非长期分享自动转存入库", "default": false }
                    ]
                }, {
                    "title": "失效巡检",
                    "fields": [
                        { "type": "number_input", "key": "patrol_hours", "label": "巡检间隔（小时）", "default": SHARE_DIRECT_DEFAULT_PATROL_HOURS },
                        { "type": "toggle", "key": "auto_purge", "label": "自动清理失效超过一天的分享", "default": false }
                    ],
                    "actions": [{ "id": "share_patrol", "label": "立即巡检", "style": "primary" }]
                }]
            }),
            wasm: b"",
            default_slug: "share-direct",
            default_display_name: "分享直连",
            default_config: json!({ "patrol_hours": SHARE_DIRECT_DEFAULT_PATROL_HOURS, "auto_purge": false, "save_expiring": false }),
            default_enabled: true,
        },
    ]
}

/// `builtin://<name>/<version>` artifact path of an official plugin.
#[must_use]
pub fn artifact_path(plugin_id: &str, version: &str) -> String {
    format!(
        "builtin://{}/{version}",
        plugin_id.strip_prefix("org.meridian.").unwrap_or(plugin_id)
    )
}

/// Resolves the embedded component bytes for a stored `plugin_packages.artifact_path`.
#[must_use]
pub fn resolve_builtin_artifact(path: &str) -> Option<&'static [u8]> {
    let name = path.trim().strip_prefix("builtin://")?.split('/').next()?;
    match name {
        "notify" => Some(NOTIFY_WASM),
        "torznab" => Some(TORZNAB_WASM),
        "qbittorrent" => Some(QBITTORRENT_WASM),
        "media-refresh" => Some(MEDIA_REFRESH_WASM),
        "danmaku" => Some(DANMAKU_WASM),
        "re0" => Some(RE0_WASM),
        _ => None,
    }
}

/// Canonical SHA-256 hex digest of a plugin artifact.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
