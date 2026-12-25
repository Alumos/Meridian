//! Applies only declarative appearance values. Wallpaper is served as a bounded
//! same-origin raster; no plugin HTML, stylesheets or browser-side network access.

use std::collections::BTreeMap;
use std::future::Future;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use meridian_core::{hash_token, outbound};
use meridian_plugin_host::{instance_permissions, sha256_hex, url_host, validate_outbound_url};
use meridian_plugin_sdk::PluginCapability;
use moka::future::Cache;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::response::{ApiSuccess, RequestId};
use crate::routes::frontend::matches_if_none_match;
use crate::state::AppState;

const MAX_WALLPAPER: usize = 12 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_ATTEMPTS: usize = 4;

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ButtonStyle {
    #[default]
    Default,
    Anime,
    Cyber,
    Minimal,
}

#[derive(Clone, Deserialize, Serialize)]
struct Wallpaper {
    url: String,
    opacity: f64,
    blur_px: f64,
    overlay_light: Option<String>,
    overlay_dark: Option<String>,
    position: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct Glass {
    blur_px: f64,
    saturate_pct: f64,
    surface_blur_px: f64,
}

type Tokens = BTreeMap<String, String>;

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct ThemeSpec {
    button_style: ButtonStyle,
    tokens: Tokens,
    light_tokens: Tokens,
    dark_tokens: Tokens,
    wallpaper: Option<Wallpaper>,
    glass: Option<Glass>,
}

#[derive(Clone)]
struct ActiveTheme {
    generation: u64,
    instance_id: Uuid,
    spec: ThemeSpec,
    revision: String,
    allowed_domains: Vec<String>,
}

#[derive(Clone, PartialEq, Eq)]
struct WallpaperScope {
    instance_id: Uuid,
    source: String,
}

impl ActiveTheme {
    fn wallpaper_scope(&self) -> Option<WallpaperScope> {
        self.spec
            .wallpaper
            .as_ref()
            .map(|wallpaper| WallpaperScope {
                instance_id: self.instance_id,
                source: wallpaper_source_key(&wallpaper.url),
            })
    }
}

fn wallpaper_source_key(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw) else {
        return raw.to_owned();
    };
    url.set_query(None);
    url.set_fragment(None);
    url.into()
}

#[derive(Serialize)]
pub struct ThemeResponse {
    active: bool,
    theme: Option<ThemeSpec>,
}

pub(crate) type Raster = (Bytes, &'static str);

#[derive(Clone)]
pub(crate) struct StoredRaster {
    pub(crate) path: PathBuf,
    pub(crate) mime: &'static str,
    pub(crate) etag: String,
    pub(crate) len: u64,
}

#[derive(Clone)]
pub struct PluginThemeService {
    generation: Arc<AtomicU64>,
    themes: Cache<u64, Option<ActiveTheme>>,
    wallpapers: Cache<String, StoredRaster>,
    last_good: Arc<RwLock<Option<(WallpaperScope, StoredRaster)>>>,
    cache_dir: PathBuf,
    disk_write: Arc<Mutex<()>>,
}

impl Default for PluginThemeService {
    fn default() -> Self {
        Self::new(std::env::temp_dir().join(format!("meridian-theme-{}", Uuid::now_v7())))
    }
}

impl PluginThemeService {
    #[must_use]
    pub fn new(cache_dir: PathBuf) -> Self {
        Self {
            generation: Arc::new(AtomicU64::new(0)),
            themes: Cache::builder()
                .max_capacity(4)
                .time_to_live(Duration::from_mins(5))
                .build(),
            wallpapers: Cache::builder()
                .max_capacity(4)
                .time_to_live(Duration::from_mins(10))
                .build(),
            last_good: Arc::default(),
            cache_dir,
            disk_write: Arc::default(),
        }
    }

    async fn store(
        &self,
        generation: u64,
        (bytes, mime): Raster,
    ) -> Result<StoredRaster, &'static str> {
        let extension = match mime {
            "image/jpeg" => "jpg",
            "image/png" => "png",
            "image/gif" => "gif",
            "image/webp" => "webp",
            _ => return Err("wallpaper is not a raster image"),
        };
        let len = bytes.len() as u64;
        let cache_dir = self.cache_dir.clone();
        let retained = self
            .last_good
            .read()
            .await
            .as_ref()
            .map(|(_, entry)| entry.path.clone());
        let _lock = self.disk_write.lock().await;
        if generation != self.generation.load(Ordering::Acquire) {
            return Err("wallpaper superseded");
        }
        tokio::task::spawn_blocking(move || {
            let digest = sha256_hex(&bytes);
            let path = cache_dir.join(format!("{digest}.{extension}"));
            write_wallpaper(&cache_dir, &path, retained.as_deref(), &bytes)
                .map_err(|_| "wallpaper cache write failed")?;
            Ok(StoredRaster {
                path,
                mime,
                etag: format!("\"{digest}\""),
                len,
            })
        })
        .await
        .map_err(|_| "wallpaper cache task failed")?
    }

    pub fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.themes.invalidate_all();
        self.wallpapers.invalidate_all();
    }

    async fn active(&self, state: &AppState) -> Option<ActiveTheme> {
        for _ in 0..2 {
            let generation = self.generation.load(Ordering::Acquire);
            let theme = self
                .themes
                .get_with(generation, load_theme(state, generation))
                .await;
            let mut last_good = self.last_good.write().await;
            if generation != self.generation.load(Ordering::Acquire) {
                continue;
            }
            let owner = theme.as_ref().and_then(ActiveTheme::wallpaper_scope);
            clear_other_wallpaper(&mut last_good, owner.as_ref());
            return theme;
        }
        None
    }
}

async fn load_theme(state: &AppState, generation: u64) -> Option<ActiveTheme> {
    let inst = state
        .plugin_runtime
        .enabled_with(PluginCapability::Theme)
        .await
        .ok()?
        .into_iter()
        .find(|inst| inst.runtime == "wasm")?;
    let Ok(raw) = state.plugin_runtime.resolve_theme(&inst, "auto").await else {
        tracing::warn!(plugin = %inst.plugin_id, "theme plugin could not resolve appearance");
        return None;
    };
    let domains = approved_domains_for(&inst);
    let spec = sanitize(&raw, &domains).ok()?;
    let digest = hash_token(&format!("{generation}:{}:{raw}", inst.id));
    let revision = hex_revision(&digest);
    Some(ActiveTheme {
        generation,
        instance_id: inst.id,
        spec,
        revision,
        allowed_domains: domains,
    })
}

pub(crate) fn approved_domains_for(inst: &meridian_db::PluginInstanceRecord) -> Vec<String> {
    let mut domains = inst.approved_domains.clone();
    domains.extend(
        instance_permissions(inst)
            .config_domains
            .iter()
            .filter_map(|key| inst.config_json.get(key)?.as_str().and_then(url_host)),
    );
    domains
}

pub(crate) fn hex_revision(digest: &[u8; 32]) -> String {
    hex::encode(&digest[..16])
}

pub async fn active_theme(State(state): State<AppState>, RequestId(id): RequestId) -> Response {
    let theme = state.plugin_theme.active(&state).await.map(|active| {
        let mut spec = active.spec;
        if let Some(wallpaper) = &mut spec.wallpaper {
            wallpaper.url = format!("/api/v1/theme/wallpaper?v={}", active.revision);
        }
        spec
    });
    (
        [(header::CACHE_CONTROL, "no-store")],
        ApiSuccess::ok(
            ThemeResponse {
                active: theme.is_some(),
                theme,
            },
            id,
        ),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct WallpaperQuery {
    v: Option<String>,
}

pub async fn wallpaper(
    State(state): State<AppState>,
    Query(query): Query<WallpaperQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(active) = state.plugin_theme.active(&state).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(scope) = active.wallpaper_scope() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(wallpaper) = active.spec.wallpaper else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let matching_revision = query.v.as_deref() == Some(&active.revision);
    let stored = state
        .plugin_theme
        .wallpapers
        .try_get_with(active.revision, async {
            let raster = tokio::time::timeout(
                FETCH_TIMEOUT,
                fetch_raster(&wallpaper.url, &active.allowed_domains),
            )
            .await
            .unwrap_or(Err("timed out"))?;
            state.plugin_theme.store(active.generation, raster).await
        })
        .await;
    let mut last_good = state.plugin_theme.last_good.write().await;
    if active.generation != state.plugin_theme.generation.load(Ordering::Acquire) {
        return (
            [(header::CACHE_CONTROL, "no-store")],
            StatusCode::SERVICE_UNAVAILABLE,
        )
            .into_response();
    }
    let (candidate, cache_control) = match stored {
        Ok(entry) => {
            let cache_control = if matching_revision {
                "private, max-age=300"
            } else {
                "no-store"
            };
            (Some(entry), cache_control)
        }
        Err(reason) => {
            tracing::warn!(%reason, "theme wallpaper unavailable");
            clear_other_wallpaper(&mut last_good, Some(&scope));
            (
                last_good.as_ref().map(|(_, entry)| entry.clone()),
                "no-store",
            )
        }
    };
    if let Some(entry) = candidate {
        if let Some(response) = raster_response(&entry, cache_control, &headers).await {
            if active.generation == state.plugin_theme.generation.load(Ordering::Acquire) {
                *last_good = Some((scope, entry));
                return response;
            }
            return (
                [(header::CACHE_CONTROL, "no-store")],
                StatusCode::SERVICE_UNAVAILABLE,
            )
                .into_response();
        }
        *last_good = None;
        state.plugin_theme.wallpapers.invalidate_all();
    }
    ([(header::CACHE_CONTROL, "no-store")], StatusCode::NOT_FOUND).into_response()
}

fn clear_other_wallpaper<T>(
    last_good: &mut Option<(WallpaperScope, T)>,
    owner: Option<&WallpaperScope>,
) {
    if last_good
        .as_ref()
        .is_some_and(|(scope, _)| Some(scope) != owner)
    {
        *last_good = None;
    }
}

fn write_wallpaper(
    dir: &Path,
    path: &Path,
    retained: Option<&Path>,
    bytes: &[u8],
) -> std::io::Result<()> {
    write_atomic_raster(dir, path, retained, bytes, 3)
}

pub(crate) fn write_atomic_raster(
    dir: &Path,
    path: &Path,
    retained: Option<&Path>,
    bytes: &[u8],
    keep_other: usize,
) -> std::io::Result<()> {
    use std::fs;
    fs::create_dir_all(dir)?;
    let staging = dir.join(format!(".{}.part", Uuid::now_v7()));
    if let Err(err) = fs::write(&staging, bytes).and_then(|()| fs::rename(&staging, path)) {
        let _ = fs::remove_file(&staging);
        return Err(err);
    }
    let mut other = Vec::new();
    for entry in fs::read_dir(dir)?.flatten() {
        let candidate = entry.path();
        if candidate == path || retained == Some(&candidate) {
            continue;
        }
        let Some(name) = candidate.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let ext = candidate.extension().and_then(|ext| ext.to_str());
        if meridian_media::scrape::imagestore::is_valid_sha256_hex(name)
            && matches!(ext, Some("jpg" | "png" | "gif" | "webp"))
            && let Ok(metadata) = entry.metadata()
            && metadata.is_file()
        {
            other.push((metadata.modified().ok(), candidate));
        }
    }
    if other.len() > keep_other {
        other.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.0));
        for (_, old) in other.into_iter().skip(keep_other) {
            let _ = fs::remove_file(old);
        }
    }
    Ok(())
}

pub(crate) async fn raster_response(
    entry: &StoredRaster,
    cache_control: &'static str,
    headers: &HeaderMap,
) -> Option<Response> {
    let file = tokio::fs::File::open(&entry.path).await.ok()?;
    let metadata = file.metadata().await.ok()?;
    if !metadata.is_file() || metadata.len() != entry.len {
        return None;
    }
    let builder = Response::builder()
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, cache_control)
        .header(header::ETAG, &entry.etag);
    if matches_if_none_match(headers, &entry.etag) {
        builder
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .ok()
    } else {
        builder
            .header(header::CONTENT_TYPE, entry.mime)
            .header(header::CONTENT_LENGTH, entry.len)
            .body(Body::from_stream(ReaderStream::with_capacity(
                file,
                64 * 1024,
            )))
            .ok()
    }
}

pub(crate) fn approved_https_url(url: &Url, domains: &[String]) -> bool {
    approved(url, domains)
}

fn approved(url: &Url, domains: &[String]) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && !outbound::is_direct(url)
        && url
            .host_str()
            .is_some_and(|name| name.parse::<IpAddr>().is_err())
        && validate_outbound_url(url.as_str(), domains).is_ok()
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || matches!(a, 0 | 224..=255)
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && matches!(b, 18 | 19)))
        }
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return public_ip(IpAddr::V4(mapped));
            }
            let [a, b, ..] = ip.segments();
            a & 0xe000 == 0x2000
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
                && a != 0x2002
                && a != 0x3fff
        }
    }
}

fn redirect_target(url: &Url, location: &str, domains: &[String]) -> Option<Url> {
    url.join(location)
        .ok()
        .filter(|next| approved(next, domains))
}

pub(crate) fn raster_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

struct FetchError {
    reason: &'static str,
    retryable: bool,
}

impl FetchError {
    const fn retry(reason: &'static str) -> Self {
        Self {
            reason,
            retryable: true,
        }
    }

    const fn fatal(reason: &'static str) -> Self {
        Self {
            reason,
            retryable: false,
        }
    }
}

pub(crate) async fn fetch_approved_raster(
    raw: &str,
    domains: &[String],
    max_bytes: usize,
) -> Result<Raster, &'static str> {
    let initial = Url::parse(raw).map_err(|_| "invalid URL")?;
    if !approved(&initial, domains) {
        return Err("image host denied");
    }
    let initial_ref = &initial;
    retry_raster(|| async move {
        tokio::time::timeout(
            ATTEMPT_TIMEOUT,
            fetch_raster_once_bounded(initial_ref, domains, max_bytes),
        )
        .await
        .unwrap_or(Err(FetchError::retry("image attempt timed out")))
    })
    .await
}

async fn fetch_raster(raw: &str, domains: &[String]) -> Result<Raster, &'static str> {
    fetch_approved_raster(raw, domains, MAX_WALLPAPER).await
}

async fn retry_raster<F, Fut>(mut attempt: F) -> Result<Raster, &'static str>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Raster, FetchError>> + Send,
{
    let mut reason = "wallpaper unavailable";
    for _ in 0..MAX_ATTEMPTS {
        match attempt().await {
            Ok(raster) => return Ok(raster),
            Err(error) if !error.retryable => return Err(error.reason),
            Err(error) => reason = error.reason,
        }
    }
    Err(reason)
}

async fn fetch_raster_once_bounded(
    initial: &Url,
    domains: &[String],
    max_bytes: usize,
) -> Result<Raster, FetchError> {
    let mut url = initial.clone();
    for _ in 0..=3 {
        if !approved(&url, domains) {
            return Err(FetchError::fatal("image host denied"));
        }
        let host = url.host_str().ok_or(FetchError::fatal("missing host"))?;
        let mut builder = outbound::client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(ATTEMPT_TIMEOUT);
        if !outbound::proxy_active() {
            let addresses: Vec<_> = tokio::net::lookup_host((host, 443))
                .await
                .map_err(|_| FetchError::retry("DNS lookup failed"))?
                .collect();
            if addresses.is_empty() || !addresses.iter().all(|addr| public_ip(addr.ip())) {
                return Err(FetchError::fatal("image address denied"));
            }
            builder = builder.resolve_to_addrs(host, &addresses);
        }
        let mut response = builder
            .build()
            .map_err(|_| FetchError::fatal("HTTP client unavailable"))?
            .get(url.clone())
            .header(
                header::USER_AGENT,
                concat!("Meridian/", env!("CARGO_PKG_VERSION")),
            )
            .header(
                header::ACCEPT,
                "image/webp,image/png,image/jpeg,image/gif,*/*",
            )
            .send()
            .await
            .map_err(|_| FetchError::retry("image request failed"))?;
        if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or(FetchError::retry("missing redirect location"))?;
            let Some(next) = redirect_target(&url, location, domains) else {
                let blocked_host = url.join(location).ok();
                let blocked_host = blocked_host
                    .as_ref()
                    .and_then(Url::host_str)
                    .unwrap_or("invalid");
                tracing::warn!(host = %blocked_host, "plugin raster redirect target is not allowed");
                return Err(FetchError::fatal("image redirect denied"));
            };
            url = next;
            continue;
        }
        if !response.status().is_success() {
            return Err(FetchError::retry("image HTTP error"));
        }
        if response
            .content_length()
            .is_some_and(|n| n > max_bytes as u64)
        {
            return Err(FetchError::fatal("image too large"));
        }
        let mut data = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| FetchError::retry("image body failed"))?
        {
            if data.len() + chunk.len() > max_bytes {
                return Err(FetchError::fatal("image too large"));
            }
            data.extend_from_slice(&chunk);
        }
        let mime = raster_mime(&data).ok_or(FetchError::retry("image is not a raster image"))?;
        return Ok((Bytes::from(data), mime));
    }
    Err(FetchError::fatal("image redirect limit reached"))
}

fn sanitize(raw: &str, domains: &[String]) -> Result<ThemeSpec, &'static str> {
    if raw.len() > 16 * 1024 {
        return Err("theme too large");
    }
    let mut spec: ThemeSpec = serde_json::from_str(raw).map_err(|_| "invalid theme")?;
    for tokens in [
        &mut spec.tokens,
        &mut spec.light_tokens,
        &mut spec.dark_tokens,
    ] {
        tokens.retain(|key, value| token_allowed(key, value));
    }
    if let Some(wall) = &mut spec.wallpaper {
        if wall.url.len() > 2048 || !Url::parse(&wall.url).is_ok_and(|url| approved(&url, domains))
        {
            spec.wallpaper = None;
        } else {
            wall.opacity = wall.opacity.clamp(0.05, 1.0);
            wall.blur_px = wall.blur_px.clamp(0.0, 24.0);
            wall.overlay_light = wall.overlay_light.take().filter(|s| color(s));
            wall.overlay_dark = wall.overlay_dark.take().filter(|s| color(s));
            if !matches!(
                wall.position.as_str(),
                "center" | "top" | "bottom" | "left" | "right" | "center top" | "center bottom"
            ) {
                "center".clone_into(&mut wall.position);
            }
        }
    }
    if let Some(glass) = &mut spec.glass {
        glass.blur_px = glass.blur_px.clamp(0.0, 48.0);
        glass.surface_blur_px = glass.surface_blur_px.clamp(0.0, 36.0);
        glass.saturate_pct = glass.saturate_pct.clamp(100.0, 260.0);
    }
    Ok(spec)
}

fn token_allowed(key: &str, raw: &str) -> bool {
    let value = raw.trim();
    if raw.len() > 180 || !raw.bytes().all(|b| (32..=126).contains(&b)) {
        return false;
    }
    match key {
        "--mrd-bg-canvas"
        | "--mrd-bg-elevated"
        | "--mrd-bg-popover"
        | "--mrd-bg-surface"
        | "--mrd-bg-glass"
        | "--mrd-bg-subtle"
        | "--mrd-border-subtle"
        | "--mrd-border-strong"
        | "--mrd-border-glass-highlight"
        | "--mrd-text-primary"
        | "--mrd-text-secondary"
        | "--mrd-text-tertiary"
        | "--mrd-accent"
        | "--mrd-accent-hover"
        | "--mrd-accent-soft"
        | "--mrd-success"
        | "--mrd-success-soft"
        | "--mrd-warning"
        | "--mrd-warning-soft"
        | "--mrd-danger"
        | "--mrd-danger-soft"
        | "--mrd-glow-1"
        | "--mrd-glow-2"
        | "--mrd-btn-border" => color(value),
        "--mrd-radius-card" | "--mrd-radius-panel" | "--mrd-btn-radius" => length(value, false),
        "--mrd-shadow-card" | "--mrd-shadow-popover" | "--mrd-btn-shadow" => shadows(value),
        "--mrd-btn-gradient" => gradient(value),
        _ => false,
    }
}

fn number(s: &str, min: f64, max: f64) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+'))
        && s.parse::<f64>().is_ok_and(|n| (min..=max).contains(&n))
}

fn length(s: &str, signed: bool) -> bool {
    if s == "0" {
        return true;
    }
    let min = if signed { -999.0 } else { 0.0 };
    s.strip_suffix("px").is_some_and(|n| number(n, min, 999.0))
        || (!signed && s.strip_suffix("rem").is_some_and(|n| number(n, 0.0, 64.0)))
}

pub(crate) fn is_valid_color(s: &str) -> bool {
    color(s)
}

fn color(s: &str) -> bool {
    if s == "transparent" {
        return true;
    }
    if let Some(hex) = s.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    let Some((name, args)) = s.split_once('(') else {
        return false;
    };
    let Some(args) = args.strip_suffix(')') else {
        return false;
    };
    if !matches!(name, "rgb" | "rgba" | "hsl" | "hsla")
        || !args.bytes().all(|b| {
            b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+' | b'%' | b',' | b'/' | b' ')
        })
    {
        return false;
    }
    let parts: Vec<_> = args
        .split([',', '/', ' '])
        .filter(|s| !s.is_empty())
        .collect();
    matches!(parts.len(), 3 | 4)
        && parts
            .iter()
            .all(|part| number(part.strip_suffix('%').unwrap_or(part), -360.0, 360.0))
}

fn split_top(s: &str, sep: u8) -> Option<Vec<&str>> {
    let (mut depth, mut start) = (0_u8, 0);
    let mut parts = Vec::new();
    for (i, b) in s.bytes().enumerate() {
        if b == b'(' {
            depth = depth.checked_add(1)?;
        } else if b == b')' {
            depth = depth.checked_sub(1)?;
        } else if b == sep && depth == 0 {
            parts.push(s[start..i].trim());
            start = i + 1;
        }
    }
    parts.push(s[start..].trim());
    (depth == 0).then_some(parts)
}

fn shadows(value: &str) -> bool {
    split_top(value, b',').is_some_and(|items| {
        (1..=4).contains(&items.len())
            && items.iter().all(|item| {
                let Some(parts) = split_top(item, b' ') else {
                    return false;
                };
                let parts: Vec<_> = parts.into_iter().filter(|p| !p.is_empty()).collect();
                let mut words = parts.as_slice();
                if let Some(rest) = words.strip_prefix(&["inset"]) {
                    words = rest;
                }
                let Some((tint, lengths)) = words.split_last() else {
                    return false;
                };
                color(tint)
                    && (2..=4).contains(&lengths.len())
                    && lengths.iter().all(|n| length(n, true))
            })
    })
}

fn gradient(value: &str) -> bool {
    let Some(args) = value
        .strip_prefix("linear-gradient(")
        .and_then(|s| s.strip_suffix(')'))
    else {
        return false;
    };
    let Some(parts) = split_top(args, b',') else {
        return false;
    };
    let Some((angle, stops)) = parts.split_first() else {
        return false;
    };
    angle
        .strip_suffix("deg")
        .is_some_and(|n| number(n, -360.0, 360.0))
        && (2..=5).contains(&stops.len())
        && stops.iter().all(|stop| {
            split_top(stop, b' ').is_some_and(|parts| {
                let parts: Vec<_> = parts.into_iter().filter(|p| !p.is_empty()).collect();
                match parts.as_slice() {
                    [tint] => color(tint),
                    [tint, pct] => {
                        color(tint) && pct.strip_suffix('%').is_some_and(|n| number(n, 0.0, 100.0))
                    }
                    _ => false,
                }
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_only_returns_typed_css_tokens() {
        let spec = sanitize(r##"{"button_style":"anime","tokens":{"--mrd-accent":"#ec5b98","--mrd-bg-glass":"rgba(255, 248, 252, 0.72)","--mrd-radius-card":"1.5rem","--mrd-btn-shadow":"0 1px 0 rgba(255, 255, 255, 0.5), inset 0 1px 0 #fff","--mrd-btn-gradient":"linear-gradient(135deg, #ff7eb3 0%, #7ec8ff 100%)","--mrd-unknown":"#fff"}}"##, &[]).unwrap();
        assert_eq!(spec.tokens.len(), 5);
        for value in [
            "#fff/* hi */",
            "var(--a)",
            "url(https://x)",
            "expression(x)",
            "#fff; color:red",
            "<script>",
        ] {
            assert!(!token_allowed("--mrd-accent", value));
        }
        assert!(!token_allowed(
            "--mrd-btn-gradient",
            "linear-gradient(90deg, #fff, url(x))"
        ));
        assert!(!token_allowed("--mrd-radius-card", "9999px"));
    }

    #[test]
    fn every_redirect_needs_an_approved_https_host() {
        let domains = vec![
            "www.loliapi.com".to_owned(),
            "eo-img.loliapi.com".to_owned(),
        ];
        let source = Url::parse("https://www.loliapi.com/acg/").unwrap();
        assert!(approved(&source, &domains));
        assert!(
            redirect_target(&source, "https://eo-img.loliapi.com/img.webp", &domains).is_some()
        );
        for denied in [
            "https://loliapi.com.evil.org/x",
            "https://127.0.0.1/x",
            "http://eo-img.loliapi.com/x",
            "https://x@www.loliapi.com/x",
        ] {
            assert!(redirect_target(&source, denied, &domains).is_none());
        }
        for ip in [
            "127.0.0.1",
            "10.0.0.5",
            "169.254.169.254",
            "100.64.0.1",
            "224.0.0.1",
            "::ffff:192.168.1.1",
            "fd00::1",
        ] {
            assert!(!public_ip(ip.parse().unwrap()));
        }
        assert!(public_ip("1.1.1.1".parse().unwrap()));
    }

    #[test]
    fn redirect_to_external_cdn_requires_explicit_approval() {
        let source = Url::parse("https://api.paugram.com/wallpaper/").unwrap();
        let cdn = "https://i.loli.net/img.jpg";
        let mut domains = vec!["api.paugram.com".to_owned()];
        assert!(redirect_target(&source, cdn, &domains).is_none());
        domains.push("i.loli.net".to_owned());
        assert!(redirect_target(&source, cdn, &domains).is_some());
    }

    #[tokio::test]
    async fn retries_an_empty_wallpaper_response() {
        let mut attempts = 0;
        let raster = retry_raster(|| {
            attempts += 1;
            let n = attempts;
            async move {
                let body = Bytes::from_static(if n == 1 { b"" } else { b"RIFF....WEBP" });
                let mime = raster_mime(&body)
                    .ok_or(FetchError::retry("wallpaper is not a raster image"))?;
                Ok((body, mime))
            }
        })
        .await
        .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(raster.1, "image/webp");
    }

    #[tokio::test]
    async fn does_not_retry_denied_wallpaper_errors() {
        let mut attempts = 0;
        let result = retry_raster(|| {
            attempts += 1;
            async { Err(FetchError::fatal("image redirect denied")) }
        })
        .await;
        assert_eq!(result.unwrap_err(), "image redirect denied");
        assert_eq!(attempts, 1);
    }

    #[test]
    fn keeps_fallback_only_for_the_same_owner_and_source() {
        let id = Uuid::now_v7();
        let scope = |instance_id, url| WallpaperScope {
            instance_id,
            source: wallpaper_source_key(url),
        };
        let original = scope(id, "https://www.loliapi.com/acg/?t=1");
        let good = || {
            Some((
                original.clone(),
                (Bytes::from_static(b"RIFF....WEBP"), "image/webp"),
            ))
        };
        let mut last_good = good();
        let refreshed = scope(id, "https://www.loliapi.com/acg/?t=2");
        clear_other_wallpaper(&mut last_good, Some(&refreshed));
        assert!(last_good.is_some());

        let changed = scope(id, "https://api.paugram.com/wallpaper/");
        clear_other_wallpaper(&mut last_good, Some(&changed));
        assert!(last_good.is_none());

        let mut last_good = good();
        let other_owner = scope(Uuid::now_v7(), "https://www.loliapi.com/acg/?t=2");
        clear_other_wallpaper(&mut last_good, Some(&other_owner));
        assert!(last_good.is_none());

        let mut last_good = good();
        clear_other_wallpaper(&mut last_good, None);
        assert!(last_good.is_none());
    }

    #[test]
    fn serves_only_raster_signatures() {
        assert_eq!(raster_mime(b"RIFF....WEBP"), Some("image/webp"));
        assert_eq!(raster_mime(b"GIF89a"), Some("image/gif"));
        assert!(raster_mime(b"<svg></svg>").is_none());
        assert!(raster_mime(b"<html>error</html>").is_none());
    }
}
