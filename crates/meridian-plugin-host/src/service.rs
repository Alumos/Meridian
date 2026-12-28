//! Plugin lifecycle (install, clones, secrets) and invocation of WASM components.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use meridian_core::{SecretScope, SecretVault};
use meridian_db::{
    NewPluginInstanceParams, PgPool, PluginInstanceRecord, PluginRepo, SecretRepo,
    UpsertPluginPackageParams,
};
use meridian_plugin_sdk::{
    PluginCapability, PluginPermissions, SignatureStatus, parse_plugin_toml,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::format_description::well_known::{Rfc2822, Rfc3339};
use time::{OffsetDateTime, UtcOffset};
use uuid::Uuid;
use wasmtime::Store;
use wasmtime::component::Instance;

pub use crate::component::bindings::exports::meridian::plugin::cloud_drive::{
    DriveAccount, DriveEntry, DriveLink, DrivePage, SharePage,
};
use crate::component::bindings::exports::meridian::plugin::{
    browse, cloud_drive, downloader, event_hook, media_badges, metadata, naming, notifier, search,
    storage_driver, subtitle_danmaku, subtitle_translate, task, theme, ui_actions,
};
use crate::component::bindings::meridian::plugin::types::{
    DanmakuQuery, DanmakuSource, MediaKind, NotificationMessage, PluginError, SanitizedEvent,
    SearchCandidate, SearchQuery, StorageEntry,
};
use crate::component::{
    ComponentHost, HostState, InvocationBudget, InvocationContext, InvocationReport,
    secret_purpose, url_host, validate_outbound_url,
};
use crate::error::PluginHostError;
use crate::library::LibraryBridge;
use crate::official::{artifact_path, official_plugins, resolve_builtin_artifact, sha256_hex};

/// Plain notification passed to notifier plugins.
#[derive(Debug, Clone, Default)]
pub struct Notification {
    pub topic: String,
    pub title: String,
    pub body: String,
    pub poster_url: Option<String>,
    pub level: String,
    /// Structured form of a single-title notification, for channels that lay it out
    /// themselves (the built-in Telegram bot). WASM notifiers only see `title`/`body`.
    pub card: Option<MediaCard>,
    /// The titles of a digest covering many at once, for the same channels.
    pub digest: Vec<MediaCard>,
    /// Media requests it announces and what sets them apart (the season), so a channel with
    /// buttons can offer to decide on them.
    pub requests: Vec<(Uuid, String)>,
}

/// One title of a notification, e.g. a work that was just added to a library.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MediaCard {
    /// `movie`, `tv` or `anime`.
    pub kind: String,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<u16>,
    /// `TMDb` id, when the title is identified by `TMDb`.
    pub tmdb_id: Option<String>,
    pub rating: Option<f32>,
    pub genres: Vec<String>,
    /// Season/episode summary of what was added, e.g. `S01 E01–E08`.
    pub episodes: Option<String>,
    /// Quality facts in display order, e.g. `2160p`, `HEVC`, `HDR10`, `25.3 Mb/s`.
    pub quality: Vec<String>,
    /// The same facts by name, for channels that lay them out as a table.
    pub specs: MediaSpecs,
    /// How the files entered the library: `转存入库`, `分享入库` or `本地入库`.
    pub ingest: Option<String>,
    pub overview: Option<String>,
    /// Wide artwork (backdrop) or else the poster, as a public URL.
    pub image_url: Option<String>,
    /// The same artwork in Meridian's image cache, for channels that upload it.
    pub image_id: Option<String>,
    pub library: Option<String>,
}

/// Technical facts of a title's newest file, each ready to show.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MediaSpecs {
    pub resolution: Option<String>,
    /// Release source, e.g. `Remux` or `WEB-DL`.
    pub source: Option<String>,
    pub video_codec: Option<String>,
    pub dynamic_range: Option<String>,
    /// Default audio track, e.g. `英语 · TrueHD Atmos 7.1`.
    pub audio: Option<String>,
    /// Subtitle languages, Chinese first, e.g. `简中 · 繁中 · 英语`.
    pub subtitles: Option<String>,
    pub bit_rate: Option<String>,
    /// Size of everything that was added.
    pub size: Option<String>,
}

/// One category provided by an enabled discovery plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowseCategory {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Which site the chart is from, when the plugin covers several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// A `TMDb` query a chart plugin has Meridian run, so that it never needs the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TmdbChart {
    /// `movie`, `tv` or `anime`.
    pub kind: String,
    #[serde(default)]
    pub networks: Vec<u32>,
    #[serde(default)]
    pub genre: Option<u32>,
    #[serde(default)]
    pub without_genres: Vec<u32>,
    /// Only series with an episode in the last so many days.
    #[serde(default)]
    pub aired_within_days: Option<u16>,
    #[serde(default)]
    pub page: Option<u32>,
}

/// What a chart consists of: titles, or `{"tmdb": {…}}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BrowseItems {
    Titles(Vec<Value>),
    Tmdb { tmdb: TmdbChart },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowsePageResult {
    pub items: BrowseItems,
    pub next_cursor: Option<String>,
}

/// What a search plugin is asked to find.
#[derive(Debug, Clone, Default)]
pub struct ResourceQuery {
    pub keyword: String,
    /// `movie`, `tv` or `anime`.
    pub kind: Option<String>,
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

/// One release a search plugin found.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceCandidate {
    pub id: String,
    pub title: String,
    pub size_bytes: Option<u64>,
    pub source: Option<String>,
    /// Magnet link, 115 share link, or a link the plugin turns into one (`resolve` action).
    pub link: Option<String>,
    pub seeders: Option<u64>,
    pub info_hash: Option<String>,
    /// 115 share code, when the release is a 115 share.
    #[serde(default)]
    pub share_code: Option<String>,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub subtitle: Option<String>,
    /// When the site published it: RFC 3339 in UTC, so that strings sort by time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    /// Plugin-defined details, e.g. `unlock_points` and `unlocked` for paid shares.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub extra: Value,
}

/// Reads the RFC 2822 date of an RSS feed or an RFC 3339 one.
fn utc_time(raw: &str) -> Option<String> {
    let raw = raw.trim();
    OffsetDateTime::parse(raw, &Rfc3339)
        .or_else(|_| OffsetDateTime::parse(raw, &Rfc2822))
        .ok()?
        .to_offset(UtcOffset::UTC)
        .replace_nanosecond(0)
        .ok()?
        .format(&Rfc3339)
        .ok()
}

impl ResourceCandidate {
    fn from_guest(c: SearchCandidate) -> Self {
        let extra: Value = c
            .extra_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        Self {
            id: c.candidate_id,
            title: c.title,
            size_bytes: c.size_bytes,
            source: c.source_tag,
            link: c.magnet_or_url,
            seeders: extra.get("seeders").and_then(Value::as_u64),
            info_hash: extra
                .get("info_hash")
                .and_then(Value::as_str)
                .map(str::to_ascii_lowercase),
            share_code: c.share_code.filter(|s| !s.trim().is_empty()),
            resolution: c.resolution,
            subtitle: c.subtitle_tag,
            published_at: extra
                .get("published")
                .and_then(Value::as_str)
                .and_then(utc_time),
            extra,
        }
    }
}

/// One batch handed to a `subtitle-translate` plugin.
#[derive(Debug, Clone)]
pub struct SubtitleBatch {
    /// `zh-Hant`, `en`, `ja`, `ko` or `und`.
    pub source_language: String,
    /// `{title, original_title, year, kind, season, episode, episode_title}`.
    pub context: Value,
    pub preceding: Vec<String>,
    pub lines: Vec<String>,
}

/// What a viewer watches, as danmaku plugins are asked about it.
#[derive(Debug, Clone, Default)]
pub struct DanmakuRequest {
    /// `movie`, `tv` or `anime`.
    pub kind: String,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<u16>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

/// A comment feed a danmaku plugin found.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DanmakuFeed {
    pub platform: String,
    pub token: String,
    /// One fetch returns the whole track.
    pub whole_track: bool,
}

/// One bullet comment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DanmakuComment {
    pub time_ms: u64,
    /// 1 scrolling, 4 bottom, 5 top, 6 reverse.
    pub mode: u8,
    /// `0xRRGGBB`.
    pub color: u32,
    pub text: String,
}

fn media_kind(kind: &str) -> Option<MediaKind> {
    match kind {
        "movie" => Some(MediaKind::Movie),
        "tv" => Some(MediaKind::Tv),
        "anime" => Some(MediaKind::Anime),
        _ => None,
    }
}

/// A work as identified by a metadata provider.
#[derive(Debug)]
pub struct PluginMetadataIdentity {
    pub kind: String,
    pub source: String,
    pub external_id: String,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<u16>,
}

/// A file or directory returned by a plugin storage provider.
#[derive(Debug, Serialize)]
pub struct PluginStorageEntry {
    pub remote_id: String,
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub pickcode: Option<String>,
    pub sha1: Option<String>,
}

impl From<StorageEntry> for PluginStorageEntry {
    fn from(entry: StorageEntry) -> Self {
        Self {
            remote_id: entry.remote_id,
            name: entry.name,
            is_dir: entry.is_dir,
            size_bytes: entry.size_bytes,
            pickcode: entry.pickcode,
            sha1: entry.sha1,
        }
    }
}

type EnabledSnapshot = (u64, Instant, Arc<Vec<PluginInstanceRecord>>);

/// Plugin runtime coordinator backed by `PostgreSQL`, the secret vault and `Wasmtime`.
#[derive(Clone)]
pub struct PluginRuntimeService {
    db_pool: PgPool,
    vault: Arc<SecretVault>,
    host: Arc<OnceLock<Option<ComponentHost>>>,
    instances_gen: Arc<AtomicU64>,
    instances_cache: Arc<RwLock<Option<EnabledSnapshot>>>,
    /// Where packages installed from repositories live (`<data_dir>/plugins`).
    packages_dir: Arc<OnceLock<PathBuf>>,
    library: Arc<OnceLock<Arc<dyn LibraryBridge>>>,
}

/// `package://<plugin_id>/<version>` artifact path of a package installed from a repository.
#[must_use]
pub fn package_artifact_path(plugin_id: &str, version: &str) -> String {
    format!("package://{plugin_id}/{version}")
}

/// Directory of an installed package below `packages_dir`, from its artifact path.
#[must_use]
pub fn package_dir(packages_dir: &Path, artifact_path: &str) -> Option<PathBuf> {
    let rest = artifact_path.trim().strip_prefix("package://")?;
    let (id, version) = rest.split_once('/')?;
    let safe = |p: &str| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
            && !p.starts_with('.')
    };
    (safe(id) && safe(version)).then(|| packages_dir.join(id).join(version))
}

/// Puts a failed call in the diagnostic log with what it used; `last_error` only keeps the text of
/// the latest one. Errors a plugin reports itself (no result, not configured) are not warnings.
fn log_failure(
    inst: &PluginInstanceRecord,
    op: &str,
    budget: InvocationBudget,
    report: &InvocationReport,
    err: &PluginHostError,
) {
    macro_rules! log_at {
        ($level:ident) => {
            tracing::$level!(
                plugin = %inst.plugin_id,
                plugin_version = %inst.package_version,
                op,
                fuel = report.fuel_consumed,
                fuel_limit = budget.fuel,
                duration_ms = report.duration_ms,
                http_requests = report.http_requests,
                error = %err,
                "plugin call failed"
            )
        };
    }
    if matches!(err, PluginHostError::Plugin { .. }) {
        log_at!(info);
    } else {
        log_at!(warn);
    }
}

fn secret_prefix(instance_id: Uuid) -> String {
    format!("plugin:{instance_id}:")
}

/// `[permissions]` of an instance's package, as stored in the manifest JSON.
#[must_use]
pub fn instance_permissions(inst: &PluginInstanceRecord) -> PluginPermissions {
    inst.manifest
        .get("permissions")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// A plain HTTP(S) link without credentials in it.
fn checked_direct_url(raw: &str) -> Result<String, PluginHostError> {
    let url = reqwest::Url::parse(raw)
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
        })
        .ok_or_else(|| PluginHostError::Runtime("存储插件返回了无效直链".into()))?;
    Ok(url.into())
}

impl PluginRuntimeService {
    /// Creates the service without starting Wasmtime until the first WASM invocation.
    #[must_use]
    pub fn new(db_pool: PgPool, vault: Arc<SecretVault>) -> Self {
        Self {
            db_pool,
            vault,
            host: Arc::default(),
            instances_gen: Arc::default(),
            instances_cache: Arc::default(),
            packages_dir: Arc::new(OnceLock::new()),
            library: Arc::new(OnceLock::new()),
        }
    }

    /// Sets where repository packages are stored; only the first call takes effect.
    pub fn set_packages_dir(&self, dir: PathBuf) {
        let _ = self.packages_dir.set(dir);
    }

    #[must_use]
    pub fn packages_dir(&self) -> Option<&Path> {
        self.packages_dir.get().map(PathBuf::as_path)
    }

    /// Connects the `host-library` imports to the server; only the first call takes effect.
    pub fn set_library_bridge(&self, bridge: Arc<dyn LibraryBridge>) {
        let _ = self.library.set(bridge);
    }

    #[must_use]
    pub fn db_pool(&self) -> &PgPool {
        &self.db_pool
    }

    /// Component bytes of an instance: embedded for official plugins, on disk otherwise.
    fn artifact(&self, inst: &PluginInstanceRecord) -> Result<Cow<'static, [u8]>, PluginHostError> {
        if let Some(bytes) = resolve_builtin_artifact(&inst.artifact_path) {
            return Ok(Cow::Borrowed(bytes));
        }
        let missing = || PluginHostError::NotFound("找不到插件程序文件".to_owned());
        let dir = self
            .packages_dir()
            .and_then(|root| package_dir(root, &inst.artifact_path))
            .ok_or_else(missing)?;
        let bytes = std::fs::read(dir.join("plugin.wasm")).map_err(|_| missing())?;
        if sha256_hex(&bytes) != inst.sha256_hex.trim() {
            return Err(PluginHostError::Runtime(
                "插件程序文件与安装时的校验值不一致，请重新安装".to_owned(),
            ));
        }
        Ok(Cow::Owned(bytes))
    }

    /// Idempotently registers official plugins and their default instance.
    ///
    /// A default instance is only created when the package has no instance at all,
    /// so a user who removed the default copy but kept another one does not see it reappear.
    pub async fn bootstrap_official(&self) -> Result<Vec<PluginInstanceRecord>, PluginHostError> {
        let existing = PluginRepo::list_instances(&self.db_pool).await?;
        let mut out = Vec::new();
        for plugin in official_plugins() {
            let manifest = parse_plugin_toml(plugin.plugin_toml)?;
            let digest = if plugin.wasm.is_empty() {
                sha256_hex(plugin.plugin_toml.as_bytes())
            } else {
                sha256_hex(plugin.wasm)
            };
            let caps: Vec<String> = manifest
                .plugin
                .capabilities
                .iter()
                .map(|c| c.as_str().to_owned())
                .collect();
            let manifest_json = json!({
                "plugin": manifest.plugin,
                "permissions": manifest.permissions,
                "sdui": plugin.sdui_schema,
            });
            let pkg = PluginRepo::upsert_package(
                &self.db_pool,
                UpsertPluginPackageParams {
                    plugin_id: &manifest.plugin.id,
                    version: &manifest.plugin.version,
                    api_version: &manifest.plugin.api_version,
                    runtime: manifest.plugin.runtime.as_str(),
                    capabilities: &caps,
                    manifest: &manifest_json,
                    sha256_hex: &digest,
                    ed25519_sig_status: SignatureStatus::Official.as_str(),
                    approved_domains: &manifest.permissions.http_domains,
                    artifact_path: &artifact_path(&manifest.plugin.id, &manifest.plugin.version),
                },
            )
            .await?;

            let reusable = match existing.iter().find(|i| i.package_id == pkg.id) {
                Some(found) => Some(found.clone()),
                None => {
                    PluginRepo::get_instance_by_slug(&self.db_pool, plugin.default_slug).await?
                }
            };
            let inst = match reusable {
                Some(found) => found,
                None => {
                    PluginRepo::create_instance(
                        &self.db_pool,
                        NewPluginInstanceParams {
                            package_id: pkg.id,
                            instance_slug: plugin.default_slug,
                            display_name: plugin.default_display_name,
                            priority: 100,
                            config_json: &plugin.default_config,
                            enabled: plugin.default_enabled,
                        },
                    )
                    .await?
                }
            };
            out.push(inst);
        }
        self.invalidate_instances_cache();
        Ok(out)
    }

    /// Creates an isolated clone of an installed package (own config, secrets and KV).
    pub async fn create_clone(
        &self,
        package_id: Uuid,
        display_name: &str,
        instance_slug: &str,
        config_json: Value,
    ) -> Result<PluginInstanceRecord, PluginHostError> {
        let pkg = PluginRepo::get_package(&self.db_pool, package_id)
            .await?
            .ok_or_else(|| PluginHostError::NotFound("未找到目标插件包".to_owned()))?;
        let allow_clone = pkg
            .manifest
            .get("plugin")
            .and_then(|p| p.get("allow_clone"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if !allow_clone {
            return Err(PluginHostError::Conflict("该插件不能再建一份".to_owned()));
        }
        let instance = PluginRepo::create_instance(
            &self.db_pool,
            NewPluginInstanceParams {
                package_id: pkg.id,
                instance_slug: instance_slug.trim(),
                display_name: display_name.trim(),
                priority: 100,
                config_json: &config_json,
                enabled: true,
            },
        )
        .await?;
        self.invalidate_instances_cache();
        Ok(instance)
    }

    /// Deletes an instance together with its secrets (KV cascades in the database).
    pub async fn delete_instance(&self, instance_id: Uuid) -> Result<bool, PluginHostError> {
        SecretRepo::delete_with_prefix(
            &self.db_pool,
            SecretScope::PluginInstance,
            &secret_prefix(instance_id),
        )
        .await?;
        let deleted = PluginRepo::delete_instance(&self.db_pool, instance_id).await?;
        self.invalidate_instances_cache();
        Ok(deleted)
    }

    /// Plain value of a declared secret, for built-in plugins implemented by the server.
    pub async fn instance_secret(
        &self,
        inst: &PluginInstanceRecord,
        name: &str,
    ) -> Result<Option<String>, PluginHostError> {
        let found = SecretRepo::get_latest_by_scope_and_purpose(
            &self.db_pool,
            &self.vault,
            SecretScope::PluginInstance,
            &secret_purpose(inst.id, name),
        )
        .await?;
        Ok(found
            .and_then(|(_, plain)| plain.into_utf8_string().ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()))
    }

    /// Names of declared secrets that have a value (never the values themselves).
    pub async fn secrets_set(&self, instance_id: Uuid) -> Result<Vec<String>, PluginHostError> {
        let prefix = secret_prefix(instance_id);
        let purposes = SecretRepo::list_purposes_with_prefix(
            &self.db_pool,
            SecretScope::PluginInstance,
            &prefix,
        )
        .await?;
        Ok(purposes
            .into_iter()
            .filter_map(|p| p.strip_prefix(&prefix).map(str::to_owned))
            .collect())
    }

    /// Sets (`Some`, non-empty) or clears (`None` / empty) declared secrets of an instance.
    pub async fn update_secrets(
        &self,
        inst: &PluginInstanceRecord,
        updates: &HashMap<String, Option<String>>,
    ) -> Result<(), PluginHostError> {
        let declared = instance_permissions(inst).secrets;
        for (name, value) in updates {
            if !declared.contains(name) {
                return Err(PluginHostError::Conflict(format!(
                    "插件没有声明密钥 {name}"
                )));
            }
            let purpose = secret_purpose(inst.id, name);
            match value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                Some(v) => {
                    SecretRepo::upsert_scoped_secret(
                        &self.db_pool,
                        &self.vault,
                        SecretScope::PluginInstance,
                        &purpose,
                        v.as_bytes(),
                    )
                    .await?;
                }
                None => {
                    SecretRepo::delete_scoped_secret(
                        &self.db_pool,
                        SecretScope::PluginInstance,
                        &purpose,
                    )
                    .await?;
                }
            }
        }
        Ok(())
    }

    /// Drops the enabled-instance snapshot after a committed config or package change.
    pub fn invalidate_instances_cache(&self) {
        let mut cache = self
            .instances_cache
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        self.instances_gen.fetch_add(1, Ordering::Relaxed);
        *cache = None;
    }

    async fn enabled_snapshot(&self) -> Result<Arc<Vec<PluginInstanceRecord>>, PluginHostError> {
        loop {
            let generation = {
                let cache = self
                    .instances_cache
                    .read()
                    .unwrap_or_else(PoisonError::into_inner);
                let generation = self.instances_gen.load(Ordering::Relaxed);
                if let Some((cached_gen, created, instances)) = &*cache
                    && *cached_gen == generation
                    && created.elapsed() < Duration::from_secs(30)
                {
                    return Ok(Arc::clone(instances));
                }
                generation
            };
            let instances = Arc::new(
                PluginRepo::list_instances(&self.db_pool)
                    .await?
                    .into_iter()
                    .filter(|i| i.enabled)
                    .collect(),
            );
            let mut cache = self
                .instances_cache
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if generation == self.instances_gen.load(Ordering::Relaxed) {
                *cache = Some((generation, Instant::now(), Arc::clone(&instances)));
                return Ok(instances);
            }
        }
    }

    /// Enabled instances declaring `cap`, in priority order.
    pub async fn enabled_with(
        &self,
        cap: PluginCapability,
    ) -> Result<Vec<PluginInstanceRecord>, PluginHostError> {
        Ok(self
            .enabled_snapshot()
            .await?
            .iter()
            .filter(|i| i.capabilities.iter().any(|c| c == cap.as_str()))
            .cloned()
            .collect())
    }

    /// Loads an enabled instance and checks it declares `cap`.
    pub async fn load_enabled(
        &self,
        instance_id: Uuid,
        cap: Option<PluginCapability>,
    ) -> Result<PluginInstanceRecord, PluginHostError> {
        let inst = PluginRepo::get_instance(&self.db_pool, instance_id)
            .await?
            .ok_or_else(|| PluginHostError::NotFound("未找到插件".to_owned()))?;
        if !inst.enabled {
            return Err(PluginHostError::Conflict("插件已关闭，请先开启".to_owned()));
        }
        if let Some(cap) = cap
            && !inst.capabilities.iter().any(|c| c == cap.as_str())
        {
            return Err(PluginHostError::Conflict("插件没有实现这项能力".to_owned()));
        }
        Ok(inst)
    }

    async fn invocation_context(
        &self,
        inst: &PluginInstanceRecord,
    ) -> Result<InvocationContext, PluginHostError> {
        let perms = instance_permissions(inst);
        let mut secrets = HashMap::new();
        for name in &perms.secrets {
            if let Some((_, plain)) = SecretRepo::get_latest_by_scope_and_purpose(
                &self.db_pool,
                &self.vault,
                SecretScope::PluginInstance,
                &secret_purpose(inst.id, name),
            )
            .await?
                && let Ok(text) = plain.into_utf8_string()
            {
                secrets.insert(name.clone(), text);
            }
        }
        // A configured address may also be a secret (its path can carry a token).
        let mut domains = inst.approved_domains.clone();
        for key in &perms.config_domains {
            let host = inst
                .config_json
                .get(key)
                .and_then(Value::as_str)
                .or_else(|| secrets.get(key).map(String::as_str))
                .and_then(url_host);
            if let Some(host) = host
                && !domains.contains(&host)
            {
                domains.push(host);
            }
        }
        let assets_dir = self
            .packages_dir()
            .and_then(|root| package_dir(root, &inst.artifact_path))
            .map(|dir| dir.join("assets"));
        Ok(InvocationContext {
            instance_id: inst.id,
            approved_domains: domains,
            config_json: inst.config_json.to_string(),
            declared_secrets: perms.secrets,
            secrets,
            db_pool: self.db_pool.clone(),
            vault: Some(self.vault.clone()),
            library: (!perms.library.is_empty())
                .then(|| self.library.get().cloned())
                .flatten(),
            library_access: perms.library,
            assets_dir,
        })
    }

    /// Runs `call` against the instance's component and records health and audit events.
    async fn invoke<R, F>(
        &self,
        inst: &PluginInstanceRecord,
        op: &str,
        call: F,
    ) -> Result<(R, InvocationReport), PluginHostError>
    where
        R: Send + 'static,
        F: FnOnce(&mut Store<HostState>, &Instance) -> wasmtime::Result<Result<R, PluginError>>
            + Send
            + 'static,
    {
        let budget = if instance_permissions(inst).library.is_empty() {
            InvocationBudget::DEFAULT
        } else {
            InvocationBudget::LIBRARY
        };
        self.invoke_budget(inst, op, budget, call).await
    }

    async fn invoke_budget<R, F>(
        &self,
        inst: &PluginInstanceRecord,
        op: &str,
        budget: InvocationBudget,
        call: F,
    ) -> Result<(R, InvocationReport), PluginHostError>
    where
        R: Send + 'static,
        F: FnOnce(&mut Store<HostState>, &Instance) -> wasmtime::Result<Result<R, PluginError>>
            + Send
            + 'static,
    {
        let host = Arc::clone(&self.host);
        let wasm = self.artifact(inst)?;
        let ctx = self.invocation_context(inst).await?;
        let digest = inst.sha256_hex.clone();
        let rt = tokio::runtime::Handle::current();
        let (result, report) = tokio::task::spawn_blocking(move || {
            let host = host
                .get_or_init(|| match ComponentHost::new() {
                    Ok(host) => Some(host),
                    Err(err) => {
                        tracing::error!(error = %err, "plugin runtime unavailable");
                        None
                    }
                })
                .as_ref()
                .ok_or_else(|| PluginHostError::Runtime("插件运行环境未能启动".to_owned()))?;
            Ok::<_, PluginHostError>(host.invoke_with_budget(&digest, &wasm, ctx, rt, budget, call))
        })
        .await
        .map_err(|err| PluginHostError::Runtime(err.to_string()))??;

        for host_name in &report.blocked_domains {
            let _ = PluginRepo::record_audit(
                &self.db_pool,
                inst.id,
                &inst.plugin_id,
                "domain_denied",
                host_name,
            )
            .await;
        }
        for name in &report.denied_secrets {
            let _ = PluginRepo::record_audit(
                &self.db_pool,
                inst.id,
                &inst.plugin_id,
                "secret_denied",
                name,
            )
            .await;
        }
        if let Err(err) = &result {
            log_failure(inst, op, budget, &report, err);
        }
        let health_error = result.as_ref().err().map(ToString::to_string);
        let _ = PluginRepo::record_health(&self.db_pool, inst.id, health_error.as_deref()).await;
        result.map(|r| (r, report))
    }

    /// Delivers `msg` through one notifier instance.
    pub async fn deliver(
        &self,
        inst: &PluginInstanceRecord,
        msg: &Notification,
    ) -> Result<InvocationReport, PluginHostError> {
        let msg = NotificationMessage {
            topic: msg.topic.clone(),
            title: msg.title.clone(),
            body: msg.body.clone(),
            poster_url: msg.poster_url.clone(),
            level: msg.level.clone(),
        };
        let ((), report) = self
            .invoke(inst, "deliver", move |store, instance| {
                let pre = instance.instance_pre(&*store);
                notifier::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_deliver(&mut *store, &msg)
            })
            .await?;
        Ok(report)
    }

    /// Resolves a declarative theme under the normal sandbox budget.
    pub async fn resolve_theme(
        &self,
        inst: &PluginInstanceRecord,
        mode: &str,
    ) -> Result<String, PluginHostError> {
        let mode = mode.to_owned();
        let (spec, _) = self
            .invoke_budget(
                inst,
                "resolve_theme",
                InvocationBudget::DEFAULT,
                move |store, instance| {
                    let pre = instance.instance_pre(&*store);
                    theme::GuestIndices::new(&pre)?
                        .load(&mut *store, instance)?
                        .call_resolve_theme(&mut *store, &mode)
                },
            )
            .await?;
        Ok(spec)
    }

    /// Resolves a declarative media-badge specification JSON from a `media-badges` plugin.
    pub async fn resolve_media_badges(
        &self,
        inst: &PluginInstanceRecord,
    ) -> Result<String, PluginHostError> {
        let (spec, _) = self
            .invoke_budget(
                inst,
                "resolve_media_badges",
                InvocationBudget::BADGES,
                move |store, instance| {
                    let pre = instance.instance_pre(&*store);
                    media_badges::GuestIndices::new(&pre)?
                        .load(&mut *store, instance)?
                        .call_resolve_badges(&mut *store)
                },
            )
            .await?;
        Ok(spec)
    }

    /// Turns one batch of subtitle cue texts into Simplified Chinese through a
    /// `subtitle-translate` plugin; the result has one text per input line.
    pub async fn translate_subtitle_lines(
        &self,
        inst: &PluginInstanceRecord,
        batch: SubtitleBatch,
    ) -> Result<Vec<String>, PluginHostError> {
        let expected = batch.lines.len();
        let request = subtitle_translate::SubtitleLines {
            source_language: batch.source_language,
            context_json: batch.context.to_string(),
            preceding: batch.preceding,
            lines: batch.lines,
        };
        let (lines, _) = self
            .invoke_budget(
                inst,
                "translate_subtitle_lines",
                InvocationBudget::SUBTITLE,
                move |store, instance| {
                    let pre = instance.instance_pre(&*store);
                    subtitle_translate::GuestIndices::new(&pre)?
                        .load(&mut *store, instance)?
                        .call_translate_lines(&mut *store, &request)
                },
            )
            .await?;
        if lines.len() != expected {
            return Err(PluginHostError::Plugin {
                code: "LINE_COUNT".to_owned(),
                message: format!("插件返回了 {} 行译文，应为 {expected} 行", lines.len()),
                retryable: true,
            });
        }
        Ok(lines)
    }

    /// Runs an SDUI action through the plugin's `ui-actions` export under a custom budget.
    pub async fn handle_action_with_budget(
        &self,
        inst: &PluginInstanceRecord,
        action_id: &str,
        payload: &Value,
        budget: InvocationBudget,
    ) -> Result<(String, InvocationReport), PluginHostError> {
        let op = format!("action:{action_id}");
        let action_id = action_id.to_owned();
        let payload = payload.to_string();
        self.invoke_budget(inst, &op, budget, move |store, instance| {
            let pre = instance.instance_pre(&*store);
            ui_actions::GuestIndices::new(&pre)?
                .load(&mut *store, instance)?
                .call_handle_action(&mut *store, &action_id, &payload)
        })
        .await
    }

    /// Runs an SDUI action through the plugin's `ui-actions` export.
    pub async fn handle_action(
        &self,
        inst: &PluginInstanceRecord,
        action_id: &str,
        payload: &Value,
    ) -> Result<(String, InvocationReport), PluginHostError> {
        self.handle_action_with_budget(inst, action_id, payload, InvocationBudget::DEFAULT)
            .await
    }

    /// Runs the plugin's `task` export.
    pub async fn run_task(
        &self,
        inst: &PluginInstanceRecord,
        trigger_kind: &str,
    ) -> Result<(String, InvocationReport), PluginHostError> {
        let trigger_kind = trigger_kind.to_owned();
        self.invoke(inst, "run_task", move |store, instance| {
            let pre = instance.instance_pre(&*store);
            task::GuestIndices::new(&pre)?
                .load(&mut *store, instance)?
                .call_run_scheduled(&mut *store, &trigger_kind)
        })
        .await
    }

    /// Hands a sanitized event to the plugin's `event-hook` export.
    pub async fn on_event(
        &self,
        inst: &PluginInstanceRecord,
        topic: &str,
        occurred_at_rfc3339: &str,
        payload: &Value,
    ) -> Result<InvocationReport, PluginHostError> {
        let evt = SanitizedEvent {
            topic: topic.to_owned(),
            occurred_at_rfc3339: occurred_at_rfc3339.to_owned(),
            payload_json: payload.to_string(),
        };
        let ((), report) = self
            .invoke(inst, "on_event", move |store, instance| {
                let pre = instance.instance_pre(&*store);
                event_hook::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_on_event(&mut *store, &evt)
            })
            .await?;
        Ok(report)
    }

    /// Searches a plugin's metadata catalog.
    pub async fn search_metadata(
        &self,
        inst: &PluginInstanceRecord,
        keyword: &str,
        kind: Option<&str>,
        year: Option<u16>,
    ) -> Result<Vec<PluginMetadataIdentity>, PluginHostError> {
        let keyword = keyword.to_owned();
        let kind = kind.and_then(media_kind);
        let (items, _) = self
            .invoke(inst, "search_metadata", move |store, instance| {
                let pre = instance.instance_pre(&*store);
                metadata::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_search_media(&mut *store, &keyword, kind, year)
            })
            .await?;
        Ok(items
            .into_iter()
            .map(|item| PluginMetadataIdentity {
                kind: match item.kind {
                    MediaKind::Movie => "movie",
                    MediaKind::Tv => "tv",
                    MediaKind::Anime => "anime",
                }
                .to_owned(),
                source: item.source,
                external_id: item.external_id,
                title: item.title,
                original_title: item.original_title,
                year: item.year,
            })
            .collect())
    }

    /// Fetches JSON metadata for a provider-specific identity.
    pub async fn fetch_metadata_detail(
        &self,
        inst: &PluginInstanceRecord,
        external_id: &str,
        kind: &str,
    ) -> Result<Value, PluginHostError> {
        let external_id = external_id.to_owned();
        let kind =
            media_kind(kind).ok_or_else(|| PluginHostError::Runtime("不支持的媒体类型".into()))?;
        let (raw, _) = self
            .invoke(inst, "fetch_metadata_detail", move |store, instance| {
                let pre = instance.instance_pre(&*store);
                metadata::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_fetch_detail(&mut *store, &external_id, kind)
            })
            .await?;
        serde_json::from_str(&raw)
            .map_err(|_| PluginHostError::Runtime("插件元数据格式无效".into()))
    }

    /// Requests a relative naming suggestion without granting file access.
    pub async fn suggest_relative_path(
        &self,
        inst: &PluginInstanceRecord,
        media_context: &Value,
    ) -> Result<String, PluginHostError> {
        let context = media_context.to_string();
        let (path, _) = self
            .invoke(inst, "suggest_relative_path", move |store, instance| {
                let pre = instance.instance_pre(&*store);
                naming::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_suggest_relative_path(&mut *store, &context)
            })
            .await?;
        Ok(path)
    }

    /// Lists one page of a storage plugin's directory.
    pub async fn storage_list_dir(
        &self,
        inst: &PluginInstanceRecord,
        remote_id: &str,
        cursor: Option<&str>,
    ) -> Result<(Vec<PluginStorageEntry>, Option<String>), PluginHostError> {
        let remote_id = remote_id.to_owned();
        let cursor = cursor.map(str::to_owned);
        let ((entries, next), _) = self
            .invoke(inst, "storage_list_dir", move |store, instance| {
                let pre = instance.instance_pre(&*store);
                storage_driver::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_list_dir(&mut *store, &remote_id, cursor.as_deref())
            })
            .await?;
        Ok((
            entries.into_iter().map(PluginStorageEntry::from).collect(),
            next,
        ))
    }

    /// Resolves an HTTP(S) link for the caller; the host does not fetch it.
    pub async fn storage_resolve_direct_url(
        &self,
        inst: &PluginInstanceRecord,
        remote_id: &str,
        user_agent: &str,
    ) -> Result<String, PluginHostError> {
        let remote_id = remote_id.to_owned();
        let user_agent = user_agent.to_owned();
        let (raw, _) = self
            .invoke(
                inst,
                "storage_resolve_direct_url",
                move |store, instance| {
                    let pre = instance.instance_pre(&*store);
                    storage_driver::GuestIndices::new(&pre)?
                        .load(&mut *store, instance)?
                        .call_resolve_direct_url(&mut *store, &remote_id, &user_agent)
                },
            )
            .await?;
        checked_direct_url(&raw)
    }

    async fn invoke_drive<R, F>(
        &self,
        inst: &PluginInstanceRecord,
        call: F,
    ) -> Result<R, PluginHostError>
    where
        R: Send + 'static,
        F: FnOnce(
                &cloud_drive::Guest,
                &mut Store<HostState>,
            ) -> wasmtime::Result<Result<R, PluginError>>
            + Send
            + 'static,
    {
        let (out, _) = self
            .invoke_budget(
                inst,
                "cloud_drive",
                InvocationBudget::DRIVE,
                move |store, instance| {
                    let pre = instance.instance_pre(&*store);
                    let drive =
                        cloud_drive::GuestIndices::new(&pre)?.load(&mut *store, instance)?;
                    call(&drive, store)
                },
            )
            .await?;
        Ok(out)
    }

    pub async fn drive_account(
        &self,
        inst: &PluginInstanceRecord,
    ) -> Result<DriveAccount, PluginHostError> {
        self.invoke_drive(inst, move |drive, store| drive.call_account(store))
            .await
    }

    pub async fn drive_list(
        &self,
        inst: &PluginInstanceRecord,
        folder: &str,
        offset: u64,
        limit: u32,
    ) -> Result<DrivePage, PluginHostError> {
        let folder = folder.to_owned();
        self.invoke_drive(inst, move |drive, store| {
            drive.call_list_folder(store, &folder, offset, limit)
        })
        .await
    }

    pub async fn drive_stat(
        &self,
        inst: &PluginInstanceRecord,
        id: &str,
    ) -> Result<DriveEntry, PluginHostError> {
        let id = id.to_owned();
        self.invoke_drive(inst, move |drive, store| drive.call_stat_entry(store, &id))
            .await
    }

    pub async fn drive_create_folder(
        &self,
        inst: &PluginInstanceRecord,
        parent: &str,
        name: &str,
    ) -> Result<String, PluginHostError> {
        let parent = parent.to_owned();
        let name = name.to_owned();
        self.invoke_drive(inst, move |drive, store| {
            drive.call_create_folder(store, &parent, &name)
        })
        .await
    }

    pub async fn drive_move(
        &self,
        inst: &PluginInstanceRecord,
        ids: &[String],
        target: &str,
    ) -> Result<(), PluginHostError> {
        let ids = ids.to_vec();
        let target = target.to_owned();
        self.invoke_drive(inst, move |drive, store| {
            drive.call_move_entries(store, &ids, &target)
        })
        .await
    }

    pub async fn drive_rename(
        &self,
        inst: &PluginInstanceRecord,
        id: &str,
        name: &str,
    ) -> Result<(), PluginHostError> {
        let id = id.to_owned();
        let name = name.to_owned();
        self.invoke_drive(inst, move |drive, store| {
            drive.call_rename_entry(store, &id, &name)
        })
        .await
    }

    pub async fn drive_delete(
        &self,
        inst: &PluginInstanceRecord,
        ids: &[String],
    ) -> Result<(), PluginHostError> {
        let ids = ids.to_vec();
        self.invoke_drive(inst, move |drive, store| {
            drive.call_delete_entries(store, &ids)
        })
        .await
    }

    pub async fn drive_list_share(
        &self,
        inst: &PluginInstanceRecord,
        share: &str,
        passcode: Option<&str>,
        folder: &str,
        offset: u64,
        limit: u32,
    ) -> Result<SharePage, PluginHostError> {
        let share = share.to_owned();
        let passcode = passcode.map(str::to_owned);
        let folder = folder.to_owned();
        self.invoke_drive(inst, move |drive, store| {
            drive.call_list_share(store, &share, passcode.as_deref(), &folder, offset, limit)
        })
        .await
    }

    pub async fn drive_save_share(
        &self,
        inst: &PluginInstanceRecord,
        share: &str,
        passcode: Option<&str>,
        ids: &[String],
        target: &str,
    ) -> Result<(), PluginHostError> {
        let share = share.to_owned();
        let passcode = passcode.map(str::to_owned);
        let ids = ids.to_vec();
        let target = target.to_owned();
        self.invoke_drive(inst, move |drive, store| {
            drive.call_save_share(store, &share, passcode.as_deref(), &ids, &target)
        })
        .await
    }

    /// A link to a drive file. One that needs headers (a session cookie, usually) must stay
    /// within the plugin's approved domains, since the server itself will send them there.
    pub async fn drive_link(
        &self,
        inst: &PluginInstanceRecord,
        id: &str,
        user_agent: &str,
    ) -> Result<DriveLink, PluginHostError> {
        let id = id.to_owned();
        let user_agent = user_agent.to_owned();
        let link = self
            .invoke_drive(inst, move |drive, store| {
                drive.call_resolve_link(store, &id, &user_agent)
            })
            .await?;
        if link.headers.is_empty() {
            checked_direct_url(&link.url)?;
        } else {
            validate_outbound_url(&link.url, &inst.approved_domains)?;
        }
        Ok(link)
    }

    /// A link players open on their own; `None` when the plugin has none for this file.
    pub async fn drive_playback_link(
        &self,
        inst: &PluginInstanceRecord,
        id: &str,
        user_agent: &str,
    ) -> Result<Option<DriveLink>, PluginHostError> {
        let id = id.to_owned();
        let user_agent = user_agent.to_owned();
        let link = self
            .invoke_drive(inst, move |drive, store| {
                drive.call_playback_link(store, &id, &user_agent)
            })
            .await?;
        if let Some(link) = &link {
            checked_direct_url(&link.url)?;
            if !link.headers.is_empty() {
                return Err(PluginHostError::Runtime(
                    "播放直链不能附带请求头".to_owned(),
                ));
            }
        }
        Ok(link)
    }

    /// Lists categories without exposing plugin configuration or secrets.
    pub async fn browse_categories(
        &self,
        inst: &PluginInstanceRecord,
    ) -> Result<Vec<BrowseCategory>, PluginHostError> {
        let (raw, _) = self
            .invoke(inst, "browse_categories", |store, instance| {
                let pre = instance.instance_pre(&*store);
                browse::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_list_categories(&mut *store)
            })
            .await?;
        serde_json::from_str(&raw)
            .map_err(|_| PluginHostError::Runtime("插件榜单目录格式无效".to_owned()))
    }

    /// Fetches one page using the plugin's opaque continuation cursor.
    pub async fn browse_fetch_category(
        &self,
        inst: &PluginInstanceRecord,
        category_id: &str,
        cursor: Option<&str>,
    ) -> Result<BrowsePageResult, PluginHostError> {
        let category_id = category_id.to_owned();
        let cursor = cursor.map(str::to_owned);
        let (page, _) = self
            .invoke(inst, "browse_fetch_category", move |store, instance| {
                let pre = instance.instance_pre(&*store);
                browse::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_fetch_category(&mut *store, &category_id, cursor.as_deref())
            })
            .await?;
        let items = serde_json::from_str(&page.items_json)
            .map_err(|_| PluginHostError::Runtime("插件榜单条目格式无效".to_owned()))?;
        Ok(BrowsePageResult {
            items,
            next_cursor: page.next_cursor,
        })
    }

    /// Asks a search plugin for releases matching `q`.
    pub async fn search(
        &self,
        inst: &PluginInstanceRecord,
        q: &ResourceQuery,
    ) -> Result<Vec<ResourceCandidate>, PluginHostError> {
        let query = SearchQuery {
            keyword: q.keyword.clone(),
            kind: q.kind.as_deref().and_then(media_kind),
            imdb_id: q.imdb_id.clone(),
            tmdb_id: q.tmdb_id.clone(),
            season: q.season,
            episode: q.episode,
        };
        let (list, _) = self
            .invoke_budget(
                inst,
                "search",
                InvocationBudget::RESOURCE,
                move |store, instance| {
                    let pre = instance.instance_pre(&*store);
                    search::GuestIndices::new(&pre)?
                        .load(&mut *store, instance)?
                        .call_search_resources(&mut *store, &query)
                },
            )
            .await?;
        Ok(list
            .into_iter()
            .map(ResourceCandidate::from_guest)
            .collect())
    }

    /// Hands a link to a downloader plugin; returns its task id.
    pub async fn submit_download(
        &self,
        inst: &PluginInstanceRecord,
        link: &str,
        save_subpath: &str,
        tag: &str,
    ) -> Result<String, PluginHostError> {
        let (link, sub, tag) = (link.to_owned(), save_subpath.to_owned(), tag.to_owned());
        let (task_id, _) = self
            .invoke(inst, "submit_download", move |store, instance| {
                let pre = instance.instance_pre(&*store);
                downloader::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_submit_task(&mut *store, &link, &sub, &tag)
            })
            .await?;
        Ok(task_id)
    }

    /// Asks a downloader plugin how a task is doing (JSON: `state`, `progress`, …).
    pub async fn download_status(
        &self,
        inst: &PluginInstanceRecord,
        task_id: &str,
    ) -> Result<Value, PluginHostError> {
        let task_id = task_id.to_owned();
        let (raw, _) = self
            .invoke(inst, "download_status", move |store, instance| {
                let pre = instance.instance_pre(&*store);
                downloader::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_query_status(&mut *store, &task_id)
            })
            .await?;
        Ok(serde_json::from_str(&raw).unwrap_or(Value::Null))
    }

    /// Asks a danmaku plugin which comment feeds carry `req`.
    pub async fn match_danmaku(
        &self,
        inst: &PluginInstanceRecord,
        req: &DanmakuRequest,
    ) -> Result<Vec<DanmakuFeed>, PluginHostError> {
        let query = DanmakuQuery {
            kind: media_kind(&req.kind).unwrap_or(MediaKind::Tv),
            title: req.title.clone(),
            original_title: req.original_title.clone(),
            year: req.year,
            season: req.season,
            episode: req.episode,
        };
        let (list, _) = self
            .invoke_budget(
                inst,
                "match_danmaku",
                InvocationBudget::DANMAKU,
                move |store, instance| {
                    let pre = instance.instance_pre(&*store);
                    subtitle_danmaku::GuestIndices::new(&pre)?
                        .load(&mut *store, instance)?
                        .call_match_danmaku(&mut *store, &query)
                },
            )
            .await?;
        Ok(list
            .into_iter()
            .map(|s| DanmakuFeed {
                platform: s.platform,
                token: s.token,
                whole_track: s.whole_track,
            })
            .collect())
    }

    /// Reads the comments of `feed` in `[start_ms, end_ms)` (the whole track for whole-track feeds).
    pub async fn fetch_danmaku(
        &self,
        inst: &PluginInstanceRecord,
        feed: &DanmakuFeed,
        start_ms: u64,
        end_ms: u64,
    ) -> Result<Vec<DanmakuComment>, PluginHostError> {
        let source = DanmakuSource {
            platform: feed.platform.clone(),
            token: feed.token.clone(),
            whole_track: feed.whole_track,
        };
        let (list, _) = self
            .invoke_budget(
                inst,
                "fetch_danmaku",
                InvocationBudget::DANMAKU,
                move |store, instance| {
                    let pre = instance.instance_pre(&*store);
                    subtitle_danmaku::GuestIndices::new(&pre)?
                        .load(&mut *store, instance)?
                        .call_fetch_danmaku(&mut *store, &source, start_ms, end_ms)
                },
            )
            .await?;
        Ok(list
            .into_iter()
            .map(|c| DanmakuComment {
                time_ms: c.time_ms,
                mode: c.mode,
                color: c.color_rgb,
                text: c.text,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::utc_time;

    #[test]
    fn feed_dates_become_utc() {
        for raw in [
            "Sat, 17 Oct 2026 23:42:46 +0800",
            "Sat, 17 Oct 2026 15:42:46 -0000",
            "2026-10-17T23:42:46+08:00",
            "2026-10-17T15:42:46.253Z",
        ] {
            assert_eq!(
                utc_time(raw).as_deref(),
                Some("2026-10-17T15:42:46Z"),
                "{raw}"
            );
        }
        assert_eq!(utc_time("昨天"), None);
    }
}
