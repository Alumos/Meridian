//! Plugin manifest (`plugin.toml`) and official capability models.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::SdkError;

/// Official v1.0 Meridian plugin capability interfaces (`ADR-005` & `DOC-05`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginCapability {
    Search,
    Browse,
    StorageDriver,
    CloudDrive,
    Metadata,
    Naming,
    SubtitleDanmaku,
    SubtitleTranslate,
    Downloader,
    Notifier,
    Task,
    EventHook,
    Theme,
    MediaBadges,
}

impl PluginCapability {
    /// Canonical lowercase identifier used in `plugin.toml`, `WIT`, and `PostgreSQL` `capabilities`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Browse => "browse",
            Self::StorageDriver => "storage-driver",
            Self::CloudDrive => "cloud-drive",
            Self::Metadata => "metadata",
            Self::Naming => "naming",
            Self::SubtitleDanmaku => "subtitle-danmaku",
            Self::SubtitleTranslate => "subtitle-translate",
            Self::Downloader => "downloader",
            Self::Notifier => "notifier",
            Self::Task => "task",
            Self::EventHook => "event-hook",
            Self::Theme => "theme",
            Self::MediaBadges => "media-badges",
        }
    }

    /// Human-readable Chinese label shown in the Plugin Center UI.
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Search => "资源搜片",
            Self::Browse => "榜单与片单浏览",
            Self::StorageDriver => "网盘存储驱动",
            Self::CloudDrive => "网盘",
            Self::Metadata => "影视刮削源",
            Self::Naming => "命名路径建议",
            Self::SubtitleDanmaku => "字幕与弹幕",
            Self::SubtitleTranslate => "字幕翻译",
            Self::Downloader => "下载器对接",
            Self::Notifier => "消息通知",
            Self::Task => "独立定时任务",
            Self::EventHook => "脱敏事件订阅",
            Self::Theme => "全局外观主题",
            Self::MediaBadges => "媒体规格徽章",
        }
    }
}

impl fmt::Display for PluginCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PluginCapability {
    type Err = SdkError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "search" => Ok(Self::Search),
            "browse" => Ok(Self::Browse),
            "storage-driver" => Ok(Self::StorageDriver),
            "cloud-drive" => Ok(Self::CloudDrive),
            "metadata" => Ok(Self::Metadata),
            "naming" => Ok(Self::Naming),
            "subtitle-danmaku" => Ok(Self::SubtitleDanmaku),
            "subtitle-translate" => Ok(Self::SubtitleTranslate),
            "downloader" => Ok(Self::Downloader),
            "notifier" => Ok(Self::Notifier),
            "task" => Ok(Self::Task),
            "event-hook" => Ok(Self::EventHook),
            "theme" => Ok(Self::Theme),
            "media-badges" => Ok(Self::MediaBadges),
            other => Err(SdkError::InvalidManifest(format!(
                "不支持的插件能力声明：{other}"
            ))),
        }
    }
}

/// Plugin package runtime backend (`wasm` Component Model, out-of-process `sidecar`, or `builtin`).
///
/// `builtin` packages are official features implemented inside Meridian itself; the plugin
/// record only carries their on/off switch and settings, and they never load a WASM artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginRuntime {
    Wasm,
    Sidecar,
    Builtin,
}

impl PluginRuntime {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wasm => "wasm",
            Self::Sidecar => "sidecar",
            Self::Builtin => "builtin",
        }
    }
}

impl FromStr for PluginRuntime {
    type Err = SdkError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "wasm" => Ok(Self::Wasm),
            "sidecar" => Ok(Self::Sidecar),
            "builtin" => Ok(Self::Builtin),
            other => Err(SdkError::InvalidManifest(format!(
                "不支持的插件运行时：{other}"
            ))),
        }
    }
}

/// Core `[plugin]` section in `plugin.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginMeta {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_version: String,
    pub runtime: PluginRuntime,
    pub entry: String,
    pub capabilities: Vec<PluginCapability>,
    pub allow_clone: bool,
    pub min_meridian_version: String,
    pub description: Option<String>,
    /// Image in the package (svg, png or webp) shown for the plugin and its cloud drive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

/// `[permissions]` section in `plugin.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPermissions {
    pub http_domains: Vec<String>,
    /// Config keys holding a URL the admin enters (e.g. a self-hosted server);
    /// the host of each configured value is approved at call time.
    #[serde(default)]
    pub config_domains: Vec<String>,
    pub events: Vec<String>,
    pub secrets: Vec<String>,
    /// Access to Meridian's media libraries: `read` (list titles, read artwork)
    /// and `cover` (replace a library's cover image).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub library: Vec<String>,
}

impl PluginPermissions {
    /// Library access levels a manifest may request.
    pub const LIBRARY_ACCESS: [&'static str; 2] = ["read", "cover"];

    #[must_use]
    pub fn library_allows(&self, access: &str) -> bool {
        self.library.iter().any(|a| a == access)
    }
}

/// `[ui]` section in `plugin.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginUiRef {
    pub schema: Option<String>,
}

/// `[drive]` section in `plugin.toml` of a `cloud-drive` plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDriveRef {
    /// Hosts of the drive's share links, so a pasted link finds its drive.
    #[serde(default)]
    pub share_hosts: Vec<String>,
}

/// Complete parsed `plugin.toml` manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub plugin: PluginMeta,
    pub permissions: PluginPermissions,
    pub ui: PluginUiRef,
    #[serde(default)]
    pub drive: PluginDriveRef,
    /// Readable names of secrets the plugin stores by itself (`[secret_labels]`).
    #[serde(default)]
    pub secret_labels: BTreeMap<String, String>,
}

/// Parses an official `plugin.toml` manifest with strict validation and zero extra TOML crate dependency.
pub fn parse_plugin_toml(raw: &str) -> Result<PluginManifest, SdkError> {
    let mut section = String::new();
    let mut meta_map = std::collections::HashMap::<String, TomlVal>::new();
    let mut perm_map = std::collections::HashMap::<String, TomlVal>::new();
    let mut ui_map = std::collections::HashMap::<String, TomlVal>::new();
    let mut drive_map = std::collections::HashMap::<String, TomlVal>::new();
    let mut secret_labels = BTreeMap::new();

    let mut lines = raw.lines();
    while let Some(line) = lines.next() {
        let stripped = strip_toml_comment(line).trim();
        if stripped.is_empty() {
            continue;
        }
        if stripped.starts_with('[') && stripped.ends_with(']') {
            stripped[1..stripped.len() - 1]
                .trim()
                .clone_into(&mut section);
            continue;
        }
        let Some((k, v)) = stripped.split_once('=') else {
            return Err(SdkError::InvalidManifest(format!(
                "无法解析 plugin.toml 配置行：{stripped}"
            )));
        };
        let key = k.trim().to_owned();
        let value = v.trim();
        let val = if value.starts_with('[') && !value.ends_with(']') {
            let mut array = value.to_owned();
            loop {
                let line = lines.next().ok_or_else(|| {
                    SdkError::InvalidManifest(format!("plugin.toml 数组字段 {key} 缺少结束符 ]"))
                })?;
                let line = strip_toml_comment(line).trim();
                if line.starts_with('[')
                    || line.split_once('=').is_some_and(|(k, _)| {
                        !k.is_empty()
                            && k.trim()
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    })
                {
                    return Err(SdkError::InvalidManifest(format!(
                        "plugin.toml 数组字段 {key} 缺少结束符 ]"
                    )));
                }
                array.push(' ');
                array.push_str(line);
                if line.ends_with(']') {
                    break;
                }
            }
            parse_toml_val(&array)?
        } else {
            parse_toml_val(value)?
        };
        match section.as_str() {
            "plugin" => {
                meta_map.insert(key, val);
            }
            "permissions" => {
                perm_map.insert(key, val);
            }
            "ui" => {
                ui_map.insert(key, val);
            }
            "drive" => {
                drive_map.insert(key, val);
            }
            "secret_labels" => {
                if let TomlVal::Str(label) = val {
                    secret_labels.insert(key, label);
                }
            }
            _ => {}
        }
    }

    let mut manifest = build_manifest(&meta_map, &perm_map, &ui_map)?;
    manifest.drive.share_hosts = opt_str_list(&drive_map, "share_hosts");
    manifest.secret_labels = secret_labels;
    Ok(manifest)
}

#[derive(Debug, Clone)]
enum TomlVal {
    Str(String),
    Bool(bool),
    StrList(Vec<String>),
}

fn build_manifest(
    meta: &std::collections::HashMap<String, TomlVal>,
    perm: &std::collections::HashMap<String, TomlVal>,
    ui: &std::collections::HashMap<String, TomlVal>,
) -> Result<PluginManifest, SdkError> {
    let id = req_str(meta, "id")?;
    let name = req_str(meta, "name")?;
    let version = req_str(meta, "version")?;
    let api_version = opt_str(meta, "api_version").unwrap_or_else(|| "1.0".to_owned());
    let runtime = req_str(meta, "runtime")?.parse::<PluginRuntime>()?;
    let entry = req_str(meta, "entry")?;
    let raw_caps = req_str_list(meta, "capabilities")?;
    if raw_caps.is_empty() {
        return Err(SdkError::InvalidManifest(
            "插件 manifest 至少需声明一项 capability".to_owned(),
        ));
    }
    let mut capabilities = Vec::with_capacity(raw_caps.len());
    for cap in raw_caps {
        capabilities.push(cap.parse::<PluginCapability>()?);
    }

    let allow_clone = opt_bool(meta, "allow_clone").unwrap_or(true);
    let min_meridian_version =
        opt_str(meta, "min_meridian_version").unwrap_or_else(|| "1.0.0".to_owned());
    let description = opt_str(meta, "description");

    let permissions = PluginPermissions {
        http_domains: opt_str_list(perm, "http_domains"),
        config_domains: opt_str_list(perm, "config_domains"),
        events: opt_str_list(perm, "events"),
        secrets: opt_str_list(perm, "secrets"),
        library: opt_str_list(perm, "library"),
    };
    if let Some(bad) = permissions
        .library
        .iter()
        .find(|a| !PluginPermissions::LIBRARY_ACCESS.contains(&a.as_str()))
    {
        return Err(SdkError::InvalidManifest(format!(
            "未知的媒体库权限：{bad}（可选 read、cover）"
        )));
    }
    if permissions.library_allows("cover") && !permissions.library_allows("read") {
        return Err(SdkError::InvalidManifest(
            "媒体库权限 cover 需要同时声明 read".to_owned(),
        ));
    }
    let ui_ref = PluginUiRef {
        schema: opt_str(ui, "schema"),
    };

    Ok(PluginManifest {
        plugin: PluginMeta {
            id,
            name,
            version,
            api_version,
            runtime,
            entry,
            capabilities,
            allow_clone,
            min_meridian_version,
            description,
            icon: opt_str(meta, "icon"),
        },
        permissions,
        ui: ui_ref,
        drive: PluginDriveRef::default(),
        secret_labels: BTreeMap::new(),
    })
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_toml_val(raw: &str) -> Result<TomlVal, SdkError> {
    if raw == "true" {
        return Ok(TomlVal::Bool(true));
    }
    if raw == "false" {
        return Ok(TomlVal::Bool(false));
    }
    if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
        return Ok(TomlVal::Str(raw[1..raw.len() - 1].to_owned()));
    }
    if raw.starts_with('[') && raw.ends_with(']') {
        let inner = raw[1..raw.len() - 1].trim();
        if inner.is_empty() {
            return Ok(TomlVal::StrList(Vec::new()));
        }
        let mut items = Vec::new();
        for part in inner.split(',') {
            let p = part.trim();
            if p.starts_with('"') && p.ends_with('"') && p.len() >= 2 {
                items.push(p[1..p.len() - 1].to_owned());
            } else if !p.is_empty() {
                return Err(SdkError::InvalidManifest(format!(
                    "plugin.toml 数组元素格式错误：{p}"
                )));
            }
        }
        return Ok(TomlVal::StrList(items));
    }
    Err(SdkError::InvalidManifest(format!(
        "不支持的 plugin.toml 字段值：{raw}"
    )))
}

fn req_str(
    map: &std::collections::HashMap<String, TomlVal>,
    key: &str,
) -> Result<String, SdkError> {
    opt_str(map, key).ok_or_else(|| SdkError::InvalidManifest(format!("缺少必填字段：{key}")))
}

fn opt_str(map: &std::collections::HashMap<String, TomlVal>, key: &str) -> Option<String> {
    match map.get(key) {
        Some(TomlVal::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

fn opt_bool(map: &std::collections::HashMap<String, TomlVal>, key: &str) -> Option<bool> {
    match map.get(key) {
        Some(TomlVal::Bool(b)) => Some(*b),
        _ => None,
    }
}

fn req_str_list(
    map: &std::collections::HashMap<String, TomlVal>,
    key: &str,
) -> Result<Vec<String>, SdkError> {
    match map.get(key) {
        Some(TomlVal::StrList(list)) => Ok(list.clone()),
        _ => Err(SdkError::InvalidManifest(format!("缺少数组字段：{key}"))),
    }
}

fn opt_str_list(map: &std::collections::HashMap<String, TomlVal>, key: &str) -> Vec<String> {
    match map.get(key) {
        Some(TomlVal::StrList(list)) => list.clone(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"
[plugin]
id = "org.meridian.example"
name = "Example"
version = "0.1.1"
runtime = "wasm"
entry = "plugin.wasm"
capabilities = ["theme"]
[permissions]
"#;

    #[test]
    fn reads_single_and_multiline_manifest_arrays() {
        let single = format!(r#"{BASE}http_domains = ["example.org", "cdn.example.org"]"#);
        let multi = format!(
            r#"{BASE}http_domains = [ # approved sources
    "example.org",
    # CDN serves the actual image
    "cdn.example.org", # trailing comma
] # end
[ui]
schema = "ui/schema.json"
"#
        );
        let single = parse_plugin_toml(&single).unwrap();
        let multi = parse_plugin_toml(&multi).unwrap();
        assert_eq!(multi.permissions, single.permissions);
        assert_eq!(
            multi.permissions.http_domains,
            ["example.org", "cdn.example.org"]
        );
        assert_eq!(multi.ui.schema.as_deref(), Some("ui/schema.json"));
    }

    #[test]
    fn reads_drive_details() {
        let raw = format!(
            "{BASE}secrets = [\"tv\"]\n[drive]\nshare_hosts = [\"pan.example.org\"]\n\
             [secret_labels]\ntv = \"电视端登录\"\n"
        )
        .replace(
            "runtime = \"wasm\"",
            "runtime = \"wasm\"\nicon = \"assets/icon.svg\"",
        );
        let manifest = parse_plugin_toml(&raw).unwrap();
        assert_eq!(manifest.plugin.icon.as_deref(), Some("assets/icon.svg"));
        assert_eq!(manifest.drive.share_hosts, ["pan.example.org"]);
        assert_eq!(manifest.secret_labels["tv"], "电视端登录");
        let plain = parse_plugin_toml(BASE).unwrap();
        assert!(plain.plugin.icon.is_none() && plain.drive.share_hosts.is_empty());
    }

    #[test]
    fn reports_unclosed_manifest_arrays() {
        for tail in ["", "\n[ui]", "\nsecrets = []"] {
            let raw = format!("{BASE}http_domains = [\n    \"example.org\"{tail}");
            assert!(
                parse_plugin_toml(&raw)
                    .unwrap_err()
                    .to_string()
                    .contains("http_domains 缺少结束符 ]")
            );
        }
    }
}
