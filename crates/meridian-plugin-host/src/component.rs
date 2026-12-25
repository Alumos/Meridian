//! `Wasmtime 51` Component Model sandbox (`wasm32-wasip2`, `DOC-05` §1.1).
//!
//! Every invocation gets a fresh store with a fuel budget, a 64 MiB memory cap and a
//! 30 s wall-clock deadline. WASI is linked with nothing granted (no preopened dirs,
//! env, args or sockets), so the only way out is the `meridian:plugin` host imports:
//! HTTP to approved domains, a per-instance KV namespace, declared secrets and config.

use std::collections::HashMap;
use std::path::{Component as PathComponent, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use meridian_core::{SecretScope, SecretVault};
use meridian_db::{PgPool, PluginRepo, SecretRepo};
use moka::sync::Cache;
use reqwest::Url;
use serde::Serialize;
use tokio::runtime::Handle;
use uuid::Uuid;
use wasmtime::component::{Component, HasSelf, Instance, InstancePre, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, Trap};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

use crate::error::PluginHostError;
use crate::library::LibraryBridge;

/// Generated bindings for `meridian:plugin@1.0.0`.
pub mod bindings {
    wasmtime::component::bindgen!({
        world: "meridian-plugin",
        path: "../meridian-plugin-sdk/wit",
    });
}

use bindings::meridian::plugin::host_library::{LibraryArtwork, LibraryInfo};
use bindings::meridian::plugin::types::{HttpRequest, HttpResponse, PluginError};
use bindings::meridian::plugin::{
    host_assets, host_config, host_http, host_kv, host_library, host_log, host_secrets, types,
};

/// Default fuel per invocation (`DOC-05`: 50M).
pub const DEFAULT_WASM_FUEL_LIMIT: u64 = 50_000_000;
/// Linear memory cap per instance (`64 MiB`).
pub const DEFAULT_WASM_MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
/// Default wall-clock budget for one invocation, HTTP waits included.
pub const INVOCATION_DEADLINE: Duration = Duration::from_secs(30);
const MAX_ASSET_BYTES: usize = 32 * 1024 * 1024;
const MAX_ASSET_TOTAL: usize = 128 * 1024 * 1024;
const MAX_IMAGE_READS: u32 = 240;
const MAX_IMAGE_WIDTH: u32 = 1920;
const MAX_COVER_BYTES: usize = 24 * 1024 * 1024;
const MAX_ARTWORK_LIMIT: u32 = 100;
const COVER_MIMES: [&str; 4] = ["image/jpeg", "image/png", "image/gif", "image/webp"];
const EPOCH_TICK: Duration = Duration::from_millis(100);
const MAX_HTTP_TIMEOUT_MS: u32 = 15_000;
const MAX_KV_KEY: usize = 256;
const MAX_KV_VALUE: usize = 64 * 1024;
const MAX_LOGS: usize = 64;
const MAX_LOG_CHARS: usize = 1024;

/// Resource limits of one invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvocationBudget {
    pub fuel: u64,
    pub memory_bytes: usize,
    pub http_requests: u32,
    pub response_bytes: usize,
    pub deadline: Duration,
    /// Longest wait for one HTTP response.
    pub http_timeout_ms: u32,
}

impl InvocationBudget {
    /// `DOC-05` defaults.
    pub const DEFAULT: Self = Self {
        fuel: DEFAULT_WASM_FUEL_LIMIT,
        memory_bytes: DEFAULT_WASM_MEMORY_LIMIT_BYTES,
        http_requests: 16,
        response_bytes: 4 * 1024 * 1024,
        deadline: INVOCATION_DEADLINE,
        http_timeout_ms: MAX_HTTP_TIMEOUT_MS,
    };

    /// Cloud drive calls: listings carry large JSON, and moving or saving files waits for the
    /// drive to finish.
    pub const DRIVE: Self = Self {
        fuel: 2_000_000_000,
        memory_bytes: 128 * 1024 * 1024,
        http_requests: 48,
        response_bytes: 8 * 1024 * 1024,
        deadline: Duration::from_mins(1),
        http_timeout_ms: MAX_HTTP_TIMEOUT_MS,
    };

    /// Comment feeds: a whole track can be tens of thousands of comments, and a
    /// time window reads several segments plus a signing or index request.
    pub const DANMAKU: Self = Self {
        fuel: 4_000_000_000,
        memory_bytes: 256 * 1024 * 1024,
        http_requests: 32,
        response_bytes: 16 * 1024 * 1024,
        deadline: INVOCATION_DEADLINE,
        http_timeout_ms: MAX_HTTP_TIMEOUT_MS,
    };

    /// Declarative media-badge packs fetch and parse remote JSON manifests once per refresh.
    pub const BADGES: Self = Self {
        fuel: 250_000_000,
        memory_bytes: 64 * 1024 * 1024,
        http_requests: 8,
        response_bytes: 4 * 1024 * 1024,
        deadline: INVOCATION_DEADLINE,
        http_timeout_ms: MAX_HTTP_TIMEOUT_MS,
    };

    /// Plugins with library access render images (e.g. animated covers for every
    /// library in one run), which takes far more compute and time than an API call.
    pub const LIBRARY: Self = Self {
        fuel: 600_000_000_000,
        memory_bytes: 512 * 1024 * 1024,
        http_requests: 64,
        response_bytes: 16 * 1024 * 1024,
        deadline: Duration::from_mins(10),
        http_timeout_ms: MAX_HTTP_TIMEOUT_MS,
    };

    /// One subtitle batch is one language-model completion, which can take a minute
    /// on slower models; the host runs the batches of a file one call each.
    pub const SUBTITLE: Self = Self {
        fuel: 2_000_000_000,
        memory_bytes: 128 * 1024 * 1024,
        http_requests: 4,
        response_bytes: 4 * 1024 * 1024,
        deadline: Duration::from_mins(2),
        http_timeout_ms: 90_000,
    };

    /// Release searches and file lists: one long season can be megabytes of JSON.
    pub const RESOURCE: Self = Self {
        fuel: 250_000_000,
        memory_bytes: 64 * 1024 * 1024,
        http_requests: 16,
        response_bytes: 4 * 1024 * 1024,
        deadline: INVOCATION_DEADLINE,
        http_timeout_ms: MAX_HTTP_TIMEOUT_MS,
    };

    /// One remote range-signing callback (e.g. center-relayed 115 secondary verification).
    pub const REMOTE_SIGN: Self = Self {
        fuel: 250_000_000,
        memory_bytes: 64 * 1024 * 1024,
        http_requests: 16,
        response_bytes: 4 * 1024 * 1024,
        deadline: Duration::from_secs(90),
        http_timeout_ms: 80_000,
    };
}

/// One log line written by the plugin or by the host on its behalf.
#[derive(Debug, Clone, Serialize)]
pub struct SandboxLogEntry {
    pub level: String,
    pub message: String,
}

/// Everything a single invocation may touch, resolved by the caller beforehand.
#[derive(Clone)]
pub struct InvocationContext {
    pub instance_id: Uuid,
    pub approved_domains: Vec<String>,
    pub config_json: String,
    /// Declared secret names; a name outside this list is refused, set or not.
    pub declared_secrets: Vec<String>,
    /// Values of declared secrets the admin has filled in.
    pub secrets: HashMap<String, String>,
    pub db_pool: PgPool,
    /// Where `set-secret` persists; without it values only live for this call (tests).
    pub vault: Option<Arc<SecretVault>>,
    /// Declared `[permissions] library` access (`read`, `cover`).
    pub library_access: Vec<String>,
    pub library: Option<Arc<dyn LibraryBridge>>,
    /// The package's `assets/` directory, for packages installed from a repository.
    pub assets_dir: Option<PathBuf>,
}

/// Telemetry of one invocation.
#[derive(Debug, Clone, Default, Serialize)]
pub struct InvocationReport {
    pub fuel_consumed: u64,
    pub duration_ms: u64,
    pub http_requests: u32,
    pub logs: Vec<SandboxLogEntry>,
    pub blocked_domains: Vec<String>,
    pub denied_secrets: Vec<String>,
}

/// Store data for one invocation.
pub struct HostState {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    ctx: InvocationContext,
    rt: Handle,
    started: Instant,
    budget: InvocationBudget,
    report: InvocationReport,
    asset_bytes: usize,
    image_reads: u32,
}

impl WasiView for HostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

fn plugin_error(code: &str, message: impl Into<String>, retryable: bool) -> PluginError {
    PluginError {
        code: code.to_owned(),
        message: message.into(),
        retryable,
    }
}

impl HostState {
    fn push_log(&mut self, level: &str, message: impl Into<String>) {
        if self.report.logs.len() < MAX_LOGS {
            let message: String = message.into().chars().take(MAX_LOG_CHARS).collect();
            self.report.logs.push(SandboxLogEntry {
                level: level.to_owned(),
                message,
            });
        }
    }

    fn deadline_left(&self) -> Option<Duration> {
        self.budget.deadline.checked_sub(self.started.elapsed())
    }

    fn library(&mut self, access: &str) -> Result<Arc<dyn LibraryBridge>, PluginError> {
        if !self.ctx.library_access.iter().any(|a| a == access) {
            self.push_log("warn", format!("插件没有声明媒体库权限 {access}"));
            return Err(plugin_error(
                "LIBRARY_DENIED",
                format!("插件清单没有声明媒体库权限 {access}"),
                false,
            ));
        }
        self.ctx
            .library
            .clone()
            .ok_or_else(|| plugin_error("LIBRARY_UNAVAILABLE", "媒体库服务不可用", true))
    }
}

fn parse_uuid(raw: &str, what: &str) -> Result<Uuid, PluginError> {
    Uuid::parse_str(raw).map_err(|_| plugin_error("BAD_ID", format!("无效的{what}：{raw}"), false))
}

fn bridge_error(code: &str) -> impl Fn(String) -> PluginError + '_ {
    move |message| plugin_error(code, message, true)
}

impl host_library::Host for HostState {
    fn list_libraries(&mut self) -> Result<Vec<LibraryInfo>, PluginError> {
        let bridge = self.library("read")?;
        let libs = self
            .rt
            .block_on(bridge.list_libraries())
            .map_err(bridge_error("LIBRARY_FAILED"))?;
        Ok(libs
            .into_iter()
            .map(|l| LibraryInfo {
                id: l.id.to_string(),
                name: l.name,
                kind: l.kind,
                item_count: l.item_count,
                has_cover: l.has_cover,
            })
            .collect())
    }

    fn list_artwork(
        &mut self,
        library_id: String,
        limit: u32,
    ) -> Result<Vec<LibraryArtwork>, PluginError> {
        let bridge = self.library("read")?;
        let id = parse_uuid(&library_id, "媒体库 ID")?;
        let items = self
            .rt
            .block_on(bridge.list_artwork(id, limit.clamp(1, MAX_ARTWORK_LIMIT)))
            .map_err(bridge_error("LIBRARY_FAILED"))?;
        Ok(items
            .into_iter()
            .map(|a| LibraryArtwork {
                item_id: a.item_id.to_string(),
                title: a.title,
                year: a.year,
                poster: a.poster,
                backdrop: a.backdrop,
            })
            .collect())
    }

    fn read_image(&mut self, image_id: String, max_width: u32) -> Result<Vec<u8>, PluginError> {
        let bridge = self.library("read")?;
        if self.image_reads >= MAX_IMAGE_READS {
            return Err(plugin_error(
                "IMAGE_QUOTA",
                format!("单次调用最多读取 {MAX_IMAGE_READS} 张图片"),
                false,
            ));
        }
        self.image_reads += 1;
        self.rt
            .block_on(bridge.read_image(&image_id, max_width.clamp(16, MAX_IMAGE_WIDTH)))
            .map_err(bridge_error("IMAGE_FAILED"))
    }

    fn set_library_cover(
        &mut self,
        library_id: String,
        mime: String,
        data: Vec<u8>,
    ) -> Result<(), PluginError> {
        let bridge = self.library("cover")?;
        let id = parse_uuid(&library_id, "媒体库 ID")?;
        if !COVER_MIMES.contains(&mime.as_str()) {
            return Err(plugin_error(
                "BAD_MIME",
                format!("不支持的封面格式：{mime}"),
                false,
            ));
        }
        if data.is_empty() || data.len() > MAX_COVER_BYTES {
            return Err(plugin_error(
                "COVER_TOO_LARGE",
                "封面需在 24 MiB 以内",
                false,
            ));
        }
        self.rt
            .block_on(bridge.set_cover(id, &mime, data))
            .map_err(bridge_error("COVER_FAILED"))
    }
}

/// Resolves non-empty relative `rel` inside `root`, refusing absolute paths and `..`.
#[must_use]
pub fn safe_join_relative(root: &Path, rel: &str) -> Option<PathBuf> {
    let rel_path = Path::new(rel);
    if rel_path.as_os_str().is_empty() {
        return None;
    }
    let mut out = root.to_path_buf();
    let mut has_normal = false;
    for part in rel_path.components() {
        match part {
            PathComponent::Normal(p) => {
                out.push(p);
                has_normal = true;
            }
            PathComponent::CurDir => {}
            _ => return None,
        }
    }
    has_normal.then_some(out)
}

impl host_assets::Host for HostState {
    fn read_asset(&mut self, path: String) -> Result<Vec<u8>, PluginError> {
        let not_found = || plugin_error("ASSET_NOT_FOUND", format!("插件包里没有 {path}"), false);
        let root = self.ctx.assets_dir.clone().ok_or_else(not_found)?;
        let file = safe_join_relative(&root, &path).ok_or_else(not_found)?;
        let len = std::fs::metadata(&file).map_err(|_| not_found())?.len();
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        if len > MAX_ASSET_BYTES || self.asset_bytes.saturating_add(len) > MAX_ASSET_TOTAL {
            return Err(plugin_error(
                "ASSET_TOO_LARGE",
                "资源文件超出单次调用的读取上限",
                false,
            ));
        }
        let bytes = std::fs::read(&file).map_err(|_| not_found())?;
        self.asset_bytes += bytes.len();
        Ok(bytes)
    }
}

impl types::Host for HostState {}

impl host_log::Host for HostState {
    fn log(&mut self, level: String, message: String) {
        let level = match level.as_str() {
            "error" | "warn" | "info" | "debug" => level,
            _ => "info".to_owned(),
        };
        self.push_log(&level, message);
    }
}

impl host_config::Host for HostState {
    fn get_config(&mut self) -> String {
        self.ctx.config_json.clone()
    }
}

impl host_secrets::Host for HostState {
    fn get_secret(&mut self, name: String) -> Result<Option<String>, PluginError> {
        if !self.ctx.declared_secrets.contains(&name) {
            if !self.report.denied_secrets.contains(&name) {
                self.report.denied_secrets.push(name.clone());
            }
            self.push_log("warn", format!("已拒绝读取未声明的密钥：{name}"));
            return Err(plugin_error(
                "SECRET_DENIED",
                format!("插件未声明密钥 {name}"),
                false,
            ));
        }
        Ok(self.ctx.secrets.get(&name).cloned())
    }

    fn set_secret(&mut self, name: String, value: Option<String>) -> Result<(), PluginError> {
        if !self.ctx.declared_secrets.contains(&name) {
            if !self.report.denied_secrets.contains(&name) {
                self.report.denied_secrets.push(name.clone());
            }
            self.push_log("warn", format!("已拒绝写入未声明的密钥：{name}"));
            return Err(plugin_error(
                "SECRET_DENIED",
                format!("插件未声明密钥 {name}"),
                false,
            ));
        }
        let value = value.filter(|v| !v.is_empty());
        if let Some(vault) = self.ctx.vault.clone() {
            let purpose = secret_purpose(self.ctx.instance_id, &name);
            let pool = self.ctx.db_pool.clone();
            let saved = match &value {
                Some(v) => self
                    .rt
                    .block_on(SecretRepo::upsert_scoped_secret(
                        &pool,
                        &vault,
                        SecretScope::PluginInstance,
                        &purpose,
                        v.as_bytes(),
                    ))
                    .map(|_| ()),
                None => self
                    .rt
                    .block_on(SecretRepo::delete_scoped_secret(
                        &pool,
                        SecretScope::PluginInstance,
                        &purpose,
                    ))
                    .map(|_| ()),
            };
            saved.map_err(|e| plugin_error("SECRET_FAILED", e.to_string(), true))?;
        }
        match value {
            Some(v) => {
                self.ctx.secrets.insert(name, v);
            }
            None => {
                self.ctx.secrets.remove(&name);
            }
        }
        Ok(())
    }
}

/// Vault purpose of a plugin instance's secret.
pub(crate) fn secret_purpose(instance_id: Uuid, name: &str) -> String {
    format!("plugin:{instance_id}:{name}")
}

impl host_kv::Host for HostState {
    fn get(&mut self, key: String) -> Result<Option<Vec<u8>>, PluginError> {
        check_kv_key(&key)?;
        self.rt
            .block_on(PluginRepo::kv_get(
                &self.ctx.db_pool,
                self.ctx.instance_id,
                &key,
            ))
            .map_err(|e| plugin_error("KV_FAILED", e.to_string(), true))
    }

    fn set(&mut self, key: String, val: Vec<u8>) -> Result<(), PluginError> {
        check_kv_key(&key)?;
        if val.len() > MAX_KV_VALUE {
            return Err(plugin_error("KV_TOO_LARGE", "单个值不能超过 64 KiB", false));
        }
        self.rt
            .block_on(PluginRepo::kv_set(
                &self.ctx.db_pool,
                self.ctx.instance_id,
                &key,
                &val,
            ))
            .map_err(|e| plugin_error("KV_FAILED", e.to_string(), true))
    }

    fn delete(&mut self, key: String) -> Result<(), PluginError> {
        check_kv_key(&key)?;
        self.rt
            .block_on(PluginRepo::kv_delete(
                &self.ctx.db_pool,
                self.ctx.instance_id,
                &key,
            ))
            .map(|_| ())
            .map_err(|e| plugin_error("KV_FAILED", e.to_string(), true))
    }
}

fn check_kv_key(key: &str) -> Result<(), PluginError> {
    if key.is_empty() || key.len() > MAX_KV_KEY {
        return Err(plugin_error("KV_BAD_KEY", "键名长度需在 1–256 之间", false));
    }
    Ok(())
}

impl host_http::Host for HostState {
    fn send(&mut self, req: HttpRequest) -> Result<HttpResponse, PluginError> {
        let host = match validate_outbound_url(&req.url, &self.ctx.approved_domains) {
            Ok(host) => host,
            Err(PluginHostError::DomainDenied { host }) => {
                if !self.report.blocked_domains.contains(&host) {
                    self.report.blocked_domains.push(host.clone());
                }
                self.push_log("warn", format!("已拦截未授权的出站请求：{host}"));
                return Err(plugin_error(
                    "DOMAIN_DENIED",
                    format!("未授权访问 {host}"),
                    false,
                ));
            }
            Err(other) => return Err(plugin_error("BAD_URL", other.to_string(), false)),
        };
        if self.report.http_requests >= self.budget.http_requests {
            return Err(plugin_error(
                "HTTP_LIMIT",
                "单次调用的网络请求数已达上限",
                false,
            ));
        }
        let Some(left) = self.deadline_left() else {
            return Err(plugin_error("TIMEOUT", "插件运行超时", true));
        };
        self.report.http_requests += 1;

        let method = reqwest::Method::from_bytes(req.method.trim().to_ascii_uppercase().as_bytes())
            .map_err(|_| plugin_error("BAD_METHOD", "不支持的请求方法", false))?;
        let timeout = Duration::from_millis(u64::from(
            req.timeout_ms
                .unwrap_or(self.budget.http_timeout_ms)
                .clamp(100, self.budget.http_timeout_ms),
        ))
        .min(left);
        let mut builder = meridian_core::outbound::shared_no_redirect_client()
            .map_err(|err| plugin_error("HTTP_FAILED", error_chain(&err), false))?
            .request(method, req.url.trim())
            .timeout(timeout);
        for (name, value) in &req.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        if !req
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
        {
            builder = builder.header(
                reqwest::header::USER_AGENT,
                concat!("meridian-plugin-host/", env!("CARGO_PKG_VERSION")),
            );
        }
        if let Some(body) = req.body {
            builder = builder.body(body);
        }

        let max_bytes = self.budget.response_bytes;
        let result = self.rt.block_on(async move {
            let mut resp = builder.send().await?;
            let status = resp.status().as_u16();
            let headers = resp
                .headers()
                .iter()
                .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
                .collect::<Vec<_>>();
            let mut body = Vec::new();
            while let Some(chunk) = resp.chunk().await? {
                if body.len() + chunk.len() > max_bytes {
                    return Ok(Err(()));
                }
                body.extend_from_slice(&chunk);
            }
            Ok::<_, reqwest::Error>(Ok(HttpResponse {
                status,
                headers,
                body,
            }))
        });
        match result {
            Ok(Ok(resp)) => {
                self.push_log("debug", format!("{host} → {}", resp.status));
                Ok(resp)
            }
            Ok(Err(())) => Err(plugin_error(
                "HTTP_TOO_LARGE",
                format!("响应超过 {} MiB", max_bytes / (1024 * 1024)),
                false,
            )),
            Err(err) => {
                let retryable = err.is_timeout() || err.is_connect();
                self.push_log("warn", format!("{host} 请求失败：{}", error_chain(&err)));
                Err(plugin_error(
                    if err.is_timeout() {
                        "TIMEOUT"
                    } else {
                        "HTTP_FAILED"
                    },
                    format!("访问 {host} 失败"),
                    retryable,
                ))
            }
        }
    }
}

/// An error with its causes, without the URL (paths and queries may hold tokens).
fn error_chain(err: &reqwest::Error) -> String {
    let mut text = String::new();
    let mut source: Option<&dyn std::error::Error> = std::error::Error::source(err);
    while let Some(cause) = source {
        if !text.is_empty() {
            text.push_str(": ");
        }
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    if text.is_empty() {
        text.push_str(if err.is_timeout() {
            "超时"
        } else {
            "连接失败"
        });
    }
    text
}

/// Validates whether an outbound URL is permitted under `approved_domains`
/// (exact host or a subdomain of an approved entry; http/https only).
pub fn validate_outbound_url(
    raw_url: &str,
    approved_domains: &[String],
) -> Result<String, PluginHostError> {
    let denied = || PluginHostError::DomainDenied {
        host: host_label(raw_url),
    };
    let parsed = Url::parse(raw_url.trim()).map_err(|_| denied())?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(denied());
    }
    let host = parsed
        .host_str()
        .map(str::to_ascii_lowercase)
        .filter(|h| !h.is_empty())
        .ok_or_else(denied)?;
    let allowed = approved_domains.iter().any(|entry| {
        let domain = entry.trim().trim_start_matches("*.").to_ascii_lowercase();
        !domain.is_empty() && (host == domain || host.ends_with(&format!(".{domain}")))
    });
    if allowed {
        Ok(host)
    } else {
        Err(PluginHostError::DomainDenied { host })
    }
}

/// Host part of a URL for logs; never echoes paths or queries (they may hold tokens).
fn host_label(raw_url: &str) -> String {
    Url::parse(raw_url.trim())
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "无效地址".to_owned())
}

/// Extracts the host of a user-configured URL, for `config_domains` permissions.
#[must_use]
pub fn url_host(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url.trim()).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    parsed.host_str().map(str::to_ascii_lowercase)
}

/// Shared engine, linker and compiled-component cache.
#[derive(Clone)]
pub struct ComponentHost {
    engine: Engine,
    linker: Arc<Linker<HostState>>,
    cache: Arc<Cache<String, InstancePre<HostState>>>,
}

impl ComponentHost {
    /// Builds the engine (fuel + epoch interruption) and starts the epoch ticker thread.
    pub fn new() -> Result<Self, PluginHostError> {
        let mut config = Config::new();
        config.debug_info(false);
        config.memory_reservation(64 * 1024 * 1024);
        config.memory_reservation_for_growth(16 * 1024 * 1024);
        config.consume_fuel(true);
        config.epoch_interruption(true);
        config.wasm_component_model(true);
        let engine = Engine::new(&config)
            .map_err(|err| PluginHostError::Runtime(format!("初始化 Wasmtime 引擎失败: {err}")))?;

        let mut linker: Linker<HostState> = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker)
            .map_err(|err| PluginHostError::Runtime(format!("注册 WASI 失败: {err}")))?;
        bindings::MeridianPlugin::add_to_linker::<HostState, HasSelf<HostState>>(
            &mut linker,
            |s| s,
        )
        .map_err(|err| PluginHostError::Runtime(format!("注册宿主接口失败: {err}")))?;

        let cache: Arc<Cache<String, InstancePre<HostState>>> = Arc::new(
            Cache::builder()
                .max_capacity(8)
                .time_to_idle(Duration::from_mins(10))
                .build(),
        );
        let weak_cache = Arc::downgrade(&cache);
        let weak = engine.weak();
        std::thread::Builder::new()
            .name("plugin-epoch".to_owned())
            .spawn(move || {
                let mut ticks = 0;
                while let Some(engine) = weak.upgrade() {
                    engine.increment_epoch();
                    drop(engine);
                    ticks += 1;
                    if ticks == 600 {
                        ticks = 0;
                        if let Some(cache) = weak_cache.upgrade() {
                            cache.run_pending_tasks();
                        }
                    }
                    std::thread::sleep(EPOCH_TICK);
                }
            })
            .map_err(|err| PluginHostError::Runtime(format!("启动计时线程失败: {err}")))?;

        Ok(Self {
            engine,
            linker: Arc::new(linker),
            cache,
        })
    }

    fn instance_pre(
        &self,
        digest: &str,
        wasm: &[u8],
    ) -> Result<InstancePre<HostState>, PluginHostError> {
        self.cache
            .try_get_with(digest.to_owned(), || {
                let component = Component::new(&self.engine, wasm)
                    .map_err(|err| format!("加载插件组件失败: {err}"))?;
                self.linker
                    .instantiate_pre(&component)
                    .map_err(|err| format!("插件导入接口不兼容: {err}"))
            })
            .map_err(|err| PluginHostError::Runtime(err.as_ref().clone()))
    }

    /// Instantiates `wasm` and runs `call` against it with the default budget.
    /// Blocking: run it on a blocking thread.
    ///
    /// `call` returns the export's own `Result`; an `Err` becomes [`PluginHostError::Plugin`].
    pub fn invoke<R>(
        &self,
        digest: &str,
        wasm: &[u8],
        ctx: InvocationContext,
        rt: Handle,
        call: impl FnOnce(&mut Store<HostState>, &Instance) -> wasmtime::Result<Result<R, PluginError>>,
    ) -> (Result<R, PluginHostError>, InvocationReport) {
        self.invoke_with_budget(digest, wasm, ctx, rt, InvocationBudget::DEFAULT, call)
    }

    /// [`Self::invoke`] with explicit resource limits.
    pub fn invoke_with_budget<R>(
        &self,
        digest: &str,
        wasm: &[u8],
        ctx: InvocationContext,
        rt: Handle,
        budget: InvocationBudget,
        call: impl FnOnce(&mut Store<HostState>, &Instance) -> wasmtime::Result<Result<R, PluginError>>,
    ) -> (Result<R, PluginHostError>, InvocationReport) {
        let pre = match self.instance_pre(digest, wasm) {
            Ok(pre) => pre,
            Err(err) => return (Err(err), InvocationReport::default()),
        };
        // Start the wall-clock execution budget after JIT compilation so cold compiles
        // align with `store.set_epoch_deadline` and do not exhaust the guest HTTP deadline.
        let started = Instant::now();

        let mut wasi_builder = WasiCtx::builder();
        wasi_builder
            .allow_tcp(false)
            .allow_udp(false)
            .allow_ip_name_lookup(false);
        let state = HostState {
            wasi: wasi_builder.build(),
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new()
                .memory_size(budget.memory_bytes)
                .build(),
            ctx,
            rt,
            started,
            budget,
            report: InvocationReport::default(),
            asset_bytes: 0,
            image_reads: 0,
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        if let Err(err) = store.set_fuel(budget.fuel) {
            return (
                Err(PluginHostError::Runtime(format!("设置燃料失败: {err}"))),
                InvocationReport::default(),
            );
        }
        let ticks = budget.deadline.as_millis() / EPOCH_TICK.as_millis();
        store.set_epoch_deadline(u64::try_from(ticks).unwrap_or(300));

        let result = pre
            .instantiate(&mut store)
            .map_err(|err| map_wasmtime_err("实例化插件失败", &err))
            .and_then(|instance| {
                call(&mut store, &instance).map_err(|err| map_wasmtime_err("插件执行失败", &err))
            })
            .and_then(|inner| {
                inner.map_err(|e| PluginHostError::Plugin {
                    code: e.code,
                    message: e.message,
                    retryable: e.retryable,
                })
            });

        let remaining = store.get_fuel().unwrap_or(0);
        let mut report = std::mem::take(&mut store.data_mut().report);
        report.fuel_consumed = budget.fuel.saturating_sub(remaining);
        report.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        (result, report)
    }
}

fn map_wasmtime_err(prefix: &str, err: &wasmtime::Error) -> PluginHostError {
    match err.downcast_ref::<Trap>() {
        Some(Trap::OutOfFuel) => return PluginHostError::FuelExhausted,
        Some(Trap::Interrupt) => return PluginHostError::Timeout,
        _ => {}
    }
    let text = err.to_string();
    if text.starts_with("no exported instance named") {
        return PluginHostError::Conflict("插件没有实现这项能力".to_owned());
    }
    let first_line = text.lines().next().unwrap_or_default();
    PluginHostError::Runtime(format!("{prefix}: {first_line}"))
}

#[cfg(test)]
mod tests {
    use super::safe_join_relative;
    use std::path::Path;

    #[test]
    fn safe_join_relative_blocks_traversal_and_absolute_paths() {
        let root = Path::new("/tmp/plugin");
        assert_eq!(
            safe_join_relative(root, "assets/icon.png").as_deref(),
            Some(Path::new("/tmp/plugin/assets/icon.png"))
        );
        assert_eq!(
            safe_join_relative(root, "./a/b.png").as_deref(),
            Some(Path::new("/tmp/plugin/a/b.png"))
        );
        for bad in ["", ".", "../secret", "a/../../secret", "/etc/passwd"] {
            assert_eq!(safe_join_relative(root, bad), None, "{bad}");
        }
    }
}
