//! Declarative media-badge packs (`media-badges` capability).
//!
//! Badge pack images are fetched and validated on the server through a bounded
//! same-origin disk/memory cache; no third-party URLs, raw CSS, HTML, SVG scripts,
//! or plugin-supplied regular expressions ever reach the browser.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use meridian_core::hash_token;
use meridian_plugin_host::{package_dir, sha256_hex};
use meridian_plugin_sdk::PluginCapability;
use moka::future::Cache;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::plugin_theme::{
    Raster, StoredRaster, approved_https_url, fetch_approved_raster, hex_revision, is_valid_color,
    raster_mime, raster_response,
};
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;

const MAX_BADGES_JSON: usize = 128 * 1024;
const MAX_BADGE_IMAGE: usize = 2 * 1024 * 1024;
const MAX_BADGE_ENTRIES: usize = 64;
const MAX_CACHED_FILES: usize = 192;
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

const CANONICAL_KEYS: [&str; 53] = [
    // Resolution
    "8k",
    "4k",
    "1440p",
    "1080p",
    "720p",
    "576p",
    "480p",
    // Dynamic range
    "dv_hdr10plus",
    "dv_hdr10",
    "dv",
    "hdr10plus",
    "hdr10",
    "hdr",
    "hlg",
    "sdr",
    // Audio+Visual combo
    "dv_atmos",
    "dv_truehd",
    "dv_dd",
    // Audio codec
    "atmos",
    "truehd",
    "dtsx",
    "dtshdma",
    "dtshd",
    "dts",
    "ddp",
    "dd",
    "flac",
    "aac",
    "opus",
    "pcm",
    // Audio channels
    "ch_7_1",
    "ch_6_1",
    "ch_5_1",
    "ch_2_1",
    "ch_2_0",
    "ch_1_0",
    // Video codec
    "av1",
    "hevc",
    "h264",
    "vp9",
    "vc1",
    // Bit depth
    "bit12",
    "bit10",
    // Source & release edition
    "remux",
    "uhd_bluray",
    "bluray",
    "webdl",
    "webrip",
    "hdtv",
    "dvd",
    "imax_enhanced",
    "imax",
    // Subtitle
    "sub_zh",
];

const ALLOWED_GROUPS: [&str; 10] = [
    "resolution",
    "hdr",
    "audio",
    "combo",
    "channels",
    "codec",
    "source",
    "edition",
    "bit_depth",
    "subtitle",
];

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BadgeSize {
    Compact,
    #[default]
    Medium,
    Large,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct BadgeEntry {
    pub label: String,
    pub group: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_color: Option<String>,
}

const fn default_true() -> bool {
    true
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)]
pub struct MediaBadgesSpec {
    pub pack_name: String,
    pub size: BadgeSize,
    #[serde(default = "default_true")]
    pub probed_only: bool,
    #[serde(default = "default_true")]
    pub show_on_cards: bool,
    #[serde(default = "default_true")]
    pub show_on_hero: bool,
    #[serde(default = "default_true")]
    pub show_on_episodes: bool,
    #[serde(default = "default_true")]
    pub show_on_player: bool,
    pub badges: BTreeMap<String, BadgeEntry>,
}

impl Default for MediaBadgesSpec {
    fn default() -> Self {
        Self {
            pack_name: String::new(),
            size: BadgeSize::Medium,
            probed_only: true,
            show_on_cards: true,
            show_on_hero: true,
            show_on_episodes: true,
            show_on_player: true,
            badges: BTreeMap::new(),
        }
    }
}

#[derive(Clone)]
struct ActiveBadges {
    generation: u64,
    revision: String,
    spec: MediaBadgesSpec,
    source_urls: HashMap<String, String>,
    allowed_domains: Vec<String>,
    package_dir: Option<PathBuf>,
}

#[derive(Serialize)]
pub struct ActiveBadgesResponse {
    pub active: bool,
    pub badges: Option<MediaBadgesSpec>,
}

/// Manages active media-badge plugin evaluation and same-origin image proxy caching.
#[derive(Clone)]
pub struct PluginBadgesService {
    generation: Arc<AtomicU64>,
    specs: Cache<u64, Option<ActiveBadges>>,
    images: Cache<String, StoredRaster>,
    cache_dir: PathBuf,
    disk_write: Arc<Mutex<()>>,
}

impl Default for PluginBadgesService {
    fn default() -> Self {
        Self::new(std::env::temp_dir().join(format!("meridian-badges-{}", Uuid::now_v7())))
    }
}

impl PluginBadgesService {
    #[must_use]
    pub fn new(cache_dir: PathBuf) -> Self {
        Self {
            generation: Arc::new(AtomicU64::new(0)),
            specs: Cache::builder()
                .max_capacity(4)
                .time_to_live(Duration::from_mins(10))
                .build(),
            images: Cache::builder()
                .max_capacity(256)
                .time_to_live(Duration::from_mins(30))
                .build(),
            cache_dir,
            disk_write: Arc::default(),
        }
    }

    pub fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.specs.invalidate_all();
        self.images.invalidate_all();
    }

    async fn active(&self, state: &AppState) -> Option<ActiveBadges> {
        for _ in 0..2 {
            let generation = self.generation.load(Ordering::Acquire);
            let badges = self
                .specs
                .get_with(generation, load_badges(state, generation))
                .await;
            if generation != self.generation.load(Ordering::Acquire) {
                continue;
            }
            return badges;
        }
        None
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
            _ => return Err("badge is not a raster image"),
        };
        let len = bytes.len() as u64;
        let cache_dir = self.cache_dir.clone();
        let _lock = self.disk_write.lock().await;
        if generation != self.generation.load(Ordering::Acquire) {
            return Err("badge cache superseded");
        }
        tokio::task::spawn_blocking(move || {
            let digest = sha256_hex(&bytes);
            let path = cache_dir.join(format!("{digest}.{extension}"));
            crate::plugin_theme::write_atomic_raster(
                &cache_dir,
                &path,
                None,
                &bytes,
                MAX_CACHED_FILES,
            )
            .map_err(|_| "badge cache write failed")?;
            Ok(StoredRaster {
                path,
                mime,
                etag: format!("\"{digest}\""),
                len,
            })
        })
        .await
        .map_err(|_| "badge cache task failed")?
    }
}

async fn load_badges(state: &AppState, generation: u64) -> Option<ActiveBadges> {
    let inst = state
        .plugin_runtime
        .enabled_with(PluginCapability::MediaBadges)
        .await
        .ok()?
        .into_iter()
        .find(|inst| inst.runtime == "wasm")?;
    let raw = match state.plugin_runtime.resolve_media_badges(&inst).await {
        Ok(raw) => raw,
        Err(err) => {
            tracing::warn!(plugin = %inst.plugin_id, error = %err, "media-badges plugin failed to resolve");
            return None;
        }
    };
    let domains = crate::plugin_theme::approved_domains_for(&inst);
    let mut spec = match sanitize(&raw, &domains) {
        Ok(spec) => spec,
        Err(reason) => {
            tracing::warn!(plugin = %inst.plugin_id, reason, "media-badges spec rejected");
            return None;
        }
    };
    let pkg_dir = state
        .plugin_runtime
        .packages_dir()
        .and_then(|dir| package_dir(dir, &inst.artifact_path));

    let digest = hash_token(&format!("{generation}:{}:{raw}", inst.id));
    let revision = hex_revision(&digest);
    let mut source_urls = HashMap::with_capacity(spec.badges.len());
    for (key, entry) in &mut spec.badges {
        if let Some(src) = entry.image_url.take() {
            source_urls.insert(key.clone(), src);
            entry.image_url = Some(format!("/api/v1/badges/image/{key}?v={revision}"));
        }
    }

    Some(ActiveBadges {
        generation,
        revision,
        spec,
        source_urls,
        allowed_domains: domains,
        package_dir: pkg_dir,
    })
}

/// `GET /api/v1/badges/active` returns the sanitized badge pack config with same-origin image URLs.
pub async fn active_badges(State(state): State<AppState>, RequestId(id): RequestId) -> Response {
    let badges = state
        .plugin_badges
        .active(&state)
        .await
        .map(|active| active.spec);
    (
        [(header::CACHE_CONTROL, "no-store")],
        ApiSuccess::ok(
            ActiveBadgesResponse {
                active: badges.is_some(),
                badges,
            },
            id,
        ),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct BadgeImageQuery {
    v: Option<String>,
}

/// `GET /api/v1/badges/image/{key}` proxies and caches one approved badge raster image.
pub async fn badge_image(
    State(state): State<AppState>,
    AxumPath(key): AxumPath<String>,
    Query(query): Query<BadgeImageQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(active) = state.plugin_badges.active(&state).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(source) = active.source_urls.get(&key).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let matching_revision = query.v.as_deref() == Some(&active.revision);
    let cache_key = format!("{}:{key}", active.revision);

    let stored = state
        .plugin_badges
        .images
        .try_get_with(cache_key, async {
            let raster = if let Some(rel) = source.strip_prefix("asset://") {
                read_package_asset_raster(active.package_dir.as_deref(), rel).await?
            } else {
                tokio::time::timeout(
                    FETCH_TIMEOUT,
                    fetch_approved_raster(&source, &active.allowed_domains, MAX_BADGE_IMAGE),
                )
                .await
                .unwrap_or(Err("badge image timed out"))?
            };
            state.plugin_badges.store(active.generation, raster).await
        })
        .await;

    if active.generation != state.plugin_badges.generation.load(Ordering::Acquire) {
        return (
            [(header::CACHE_CONTROL, "no-store")],
            StatusCode::SERVICE_UNAVAILABLE,
        )
            .into_response();
    }

    if let Ok(entry) = stored {
        let cache_control = if matching_revision {
            "public, max-age=604800, immutable"
        } else {
            "no-store"
        };
        if let Some(response) = raster_response(&entry, cache_control, &headers).await {
            return response;
        }
        state.plugin_badges.images.invalidate_all();
    }

    ([(header::CACHE_CONTROL, "no-store")], StatusCode::NOT_FOUND).into_response()
}

async fn read_package_asset_raster(
    pkg_dir: Option<&Path>,
    rel: &str,
) -> Result<Raster, &'static str> {
    let root = pkg_dir
        .ok_or("package directory unavailable")?
        .join("assets");
    let full = meridian_plugin_host::safe_join_relative(&root, rel).ok_or("invalid asset path")?;
    let bytes = tokio::fs::read(&full)
        .await
        .map_err(|_| "badge asset not found")?;
    if bytes.len() > MAX_BADGE_IMAGE {
        return Err("badge asset too large");
    }
    let mime = raster_mime(&bytes).ok_or("badge asset is not a raster image")?;
    Ok((Bytes::from(bytes), mime))
}

fn sanitize(raw: &str, domains: &[String]) -> Result<MediaBadgesSpec, &'static str> {
    if raw.len() > MAX_BADGES_JSON {
        return Err("badges spec too large");
    }
    let mut spec: MediaBadgesSpec = serde_json::from_str(raw).map_err(|_| "invalid badges spec")?;
    spec.pack_name = clean_text(&spec.pack_name, 64);

    let mut clean = BTreeMap::new();
    for (key, mut entry) in spec.badges {
        if clean.len() >= MAX_BADGE_ENTRIES {
            break;
        }
        if !CANONICAL_KEYS.contains(&key.as_str()) {
            continue;
        }
        entry.label = clean_text(&entry.label, 32);
        if entry.label.is_empty() {
            continue;
        }
        if !ALLOWED_GROUPS.contains(&entry.group.as_str()) {
            continue;
        }
        entry.image_url = entry
            .image_url
            .take()
            .and_then(|src| sanitize_image_ref(&src, domains));
        entry.bg_color = entry.bg_color.take().filter(|c| is_valid_color(c));
        entry.text_color = entry.text_color.take().filter(|c| is_valid_color(c));
        entry.border_color = entry.border_color.take().filter(|c| is_valid_color(c));
        clean.insert(key, entry);
    }
    spec.badges = clean;
    Ok(spec)
}

fn clean_text(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}

fn sanitize_image_ref(raw: &str, domains: &[String]) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return None;
    }
    if let Some(rel) = trimmed.strip_prefix("asset://") {
        let p = Path::new(rel);
        if !p.as_os_str().is_empty()
            && p.components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return Some(trimmed.to_owned());
        }
        return None;
    }
    let url = Url::parse(trimmed).ok()?;
    if approved_https_url(&url, domains) {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_keeps_canonical_entries_and_strips_disallowed_hosts_or_keys() {
        let domains = vec!["cdn.xperience-app.com".to_owned()];
        let raw = r##"{
            "pack_name": "Xperience Prism",
            "size": "medium",
            "probed_only": true,
            "badges": {
                "4k": {
                    "label": "4K",
                    "group": "resolution",
                    "image_url": "https://cdn.xperience-app.com/badges/xp_prism/r-4k.webp?v=13"
                },
                "dv": {
                    "label": "Dolby Vision",
                    "group": "hdr",
                    "image_url": "https://evil.example.com/evil.png",
                    "bg_color": "#112233",
                    "text_color": "javascript:alert(1)"
                },
                "unknown_key": {
                    "label": "Unknown",
                    "group": "resolution",
                    "image_url": "https://cdn.xperience-app.com/badges/xp_prism/x.png"
                },
                "atmos": {
                    "label": "Atmos",
                    "group": "invalid_group",
                    "image_url": "https://cdn.xperience-app.com/badges/xp_prism/a-atmos.webp"
                },
                "hevc": {
                    "label": "x265",
                    "group": "codec",
                    "image_url": "asset://icons/hevc.png"
                },
                "h264": {
                    "label": "x264",
                    "group": "codec",
                    "image_url": "asset://../secret"
                }
            }
        }"##;
        let spec = sanitize(raw, &domains).expect("valid spec");
        assert_eq!(spec.pack_name, "Xperience Prism");
        assert!(spec.probed_only);
        assert_eq!(spec.badges.len(), 4);
        assert_eq!(
            spec.badges["4k"].image_url.as_deref(),
            Some("https://cdn.xperience-app.com/badges/xp_prism/r-4k.webp?v=13")
        );
        // Unapproved host strips image_url but keeps safe label + fallback color
        assert_eq!(spec.badges["dv"].image_url, None);
        assert_eq!(spec.badges["dv"].bg_color.as_deref(), Some("#112233"));
        assert_eq!(spec.badges["dv"].text_color, None);
        assert!(!spec.badges.contains_key("unknown_key"));
        assert!(!spec.badges.contains_key("atmos"));
        assert_eq!(
            spec.badges["hevc"].image_url.as_deref(),
            Some("asset://icons/hevc.png")
        );
        assert_eq!(spec.badges["h264"].image_url, None);
    }
}
