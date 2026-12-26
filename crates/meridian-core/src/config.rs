//! Runtime configuration and cache operational mode definitions for Meridian.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

const TEMPLATE_MASTER_KEY_PLACEHOLDER: &str = "replace-with-64-hex-chars-or-32-bytes-key";

/// Key under `system_settings` holding global 115 cloud workspace folders (`pending`, `library`, `unrecognized`).
pub const CLOUD_WORKSPACE_SETTINGS_KEY: &str = "cloud_workspace";

/// Cache backend operational mode aligned with `ADR-001` and `DOC-02`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheMode {
    /// `VALKEY_URL` is set: in-process `Moka` in front of a shared `Valkey`.
    #[default]
    Tiered,
    /// The default deployment: everything cached in process memory.
    Lite,
}

/// Runtime bootstrap settings loaded from environment variables.
///
/// Sensitive values (`database_url`, `valkey_url`, `master_key_env`) are redacted in `Debug`.
#[derive(Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub port: u16,
    pub cache_mode: CacheMode,
    pub database_url: Option<String>,
    pub valkey_url: Option<String>,
    pub data_dir: PathBuf,
    pub local_roots: Vec<PathBuf>,
    #[serde(skip_serializing)]
    pub master_key_env: Option<String>,
    pub cookie_secure: bool,
}

const fn default_true() -> bool {
    true
}

/// Persisted storage root paths and optional external player projection flags (`DOC-06` & `DOC-08`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct StoragePathsConfig {
    pub cache_images_dir: String,
    pub local_media_dir: String,
    pub external_export_enabled: bool,
    pub strm_root_dir: String,
    pub export_strm: bool,
    pub export_nfo: bool,
    pub export_subtitles: bool,
    pub export_artwork: bool,
    /// Fetch the subtitles of newly organized drive videos right away instead of on first use.
    #[serde(default = "default_true")]
    pub download_subtitles: bool,
    /// Address that `.strm` play URLs point at, as seen by the media server or player reading them
    /// (e.g. `http://192.168.1.10:8080`). Empty keeps the loopback default.
    #[serde(default)]
    pub strm_base_url: String,
}

impl StoragePathsConfig {
    /// Derives sensible defaults from configured local mount roots.
    #[must_use]
    pub fn default_for_roots(roots: &[PathBuf]) -> Self {
        let find_matching = |suffix: &str, fallback: &str| -> String {
            roots
                .iter()
                .find(|p| p.file_name().and_then(|n| n.to_str()) == Some(suffix))
                .or_else(|| roots.first())
                .map_or_else(|| fallback.to_owned(), |p| p.display().to_string())
        };

        Self {
            cache_images_dir: find_matching("cache", "./data/mounts/cache"),
            local_media_dir: find_matching("media", "./data/mounts/media"),
            external_export_enabled: true,
            strm_root_dir: find_matching("strm", "./data/mounts/strm"),
            export_strm: true,
            export_nfo: true,
            export_subtitles: true,
            export_artwork: false,
            download_subtitles: true,
            strm_base_url: String::new(),
        }
    }

    /// Origin written into `.strm` files: the configured address, or loopback on `port`.
    #[must_use]
    pub fn strm_origin(&self, port: u16) -> String {
        let base = self.strm_base_url.trim().trim_end_matches('/');
        if base.is_empty() {
            format!("http://127.0.0.1:{port}")
        } else {
            base.to_owned()
        }
    }
}

/// Normalizes a user-supplied `.strm` base URL: trims, drops trailing `/`, and requires
/// `http(s)://host[:port][/path]` without query or fragment. Empty input stays empty.
///
/// # Errors
/// Returns a user-facing message when the address is not a plain http(s) URL.
pub fn normalize_strm_base_url(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let lower = trimmed.to_ascii_lowercase();
    let (scheme, rest) = if lower.starts_with("http://") {
        ("http://", &trimmed[7..])
    } else if lower.starts_with("https://") {
        ("https://", &trimmed[8..])
    } else {
        return Err("STRM 访问地址必须以 http:// 或 https:// 开头");
    };
    if rest.is_empty() || rest.starts_with('/') {
        return Err("STRM 访问地址缺少主机名");
    }
    if rest
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '?' | '#'))
    {
        return Err("STRM 访问地址不能包含空格、? 或 #");
    }
    Ok(format!("{scheme}{rest}"))
}

/// Global default `115` cloud working directories shared across libraries unless overridden per library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudWorkspaceConfig {
    pub account_id: Option<Uuid>,
    pub pending_cid: Option<String>,
    pub pending_path: Option<String>,
    pub library_root_cid: Option<String>,
    pub library_root_path: Option<String>,
    pub unrecognized_cid: Option<String>,
    pub unrecognized_path: Option<String>,
    #[serde(default = "default_move_unrecognized")]
    pub move_unrecognized_on_organize: bool,
}

const fn default_move_unrecognized() -> bool {
    true
}

impl Default for CloudWorkspaceConfig {
    fn default() -> Self {
        Self {
            account_id: None,
            pending_cid: None,
            pending_path: None,
            library_root_cid: None,
            library_root_path: None,
            unrecognized_cid: None,
            unrecognized_path: None,
            move_unrecognized_on_organize: true,
        }
    }
}

impl CloudWorkspaceConfig {
    /// Trims string fields and turns blank strings into `None`.
    pub fn normalize(&mut self) {
        normalize_opt(&mut self.pending_cid);
        normalize_opt(&mut self.pending_path);
        normalize_opt(&mut self.library_root_cid);
        normalize_opt(&mut self.library_root_path);
        normalize_opt(&mut self.unrecognized_cid);
        normalize_opt(&mut self.unrecognized_path);
    }
}

fn normalize_opt(target: &mut Option<String>) {
    *target = target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppConfig")
            .field("port", &self.port)
            .field("cache_mode", &self.cache_mode)
            .field(
                "database_url",
                &self.database_url.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "valkey_url",
                &self.valkey_url.as_ref().map(|_| "[REDACTED]"),
            )
            .field("data_dir", &self.data_dir)
            .field("local_roots", &self.local_roots)
            .field(
                "master_key_env",
                &self.master_key_env.as_ref().map(|_| "[REDACTED]"),
            )
            .field("cookie_secure", &self.cookie_secure)
            .finish()
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        let data_dir = PathBuf::from("./data");
        let local_roots = default_local_roots(&data_dir);
        Self {
            port: 8080,
            cache_mode: CacheMode::Tiered,
            database_url: None,
            valkey_url: None,
            data_dir,
            local_roots,
            master_key_env: None,
            cookie_secure: false,
        }
    }
}

impl AppConfig {
    /// Loads bootstrap settings from environment variables, defaulting to `:8080`.
    ///
    /// Without `VALKEY_URL` the cache is always `lite`.
    #[must_use]
    pub fn from_env() -> Self {
        let port = std::env::var("MERIDIAN_PORT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(8080);

        let valkey_url = non_empty_env("VALKEY_URL");
        let cache_mode = match std::env::var("MERIDIAN_CACHE_MODE")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "lite" => CacheMode::Lite,
            _ if valkey_url.is_none() => CacheMode::Lite,
            _ => CacheMode::Tiered,
        };

        let database_url = non_empty_env("DATABASE_URL");
        let data_dir = non_empty_env("MERIDIAN_DATA_DIR")
            .map_or_else(|| PathBuf::from("./data"), PathBuf::from);
        let local_roots = non_empty_env("MERIDIAN_LOCAL_ROOTS").map_or_else(
            || default_local_roots(&data_dir),
            |raw| {
                let parsed: Vec<PathBuf> = raw
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect();
                if parsed.is_empty() {
                    default_local_roots(&data_dir)
                } else {
                    parsed
                }
            },
        );
        let master_key_env =
            non_empty_env("MERIDIAN_MASTER_KEY").filter(|v| v != TEMPLATE_MASTER_KEY_PLACEHOLDER);

        let cookie_secure = matches!(
            std::env::var("MERIDIAN_COOKIE_SECURE")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "1" | "true" | "yes" | "on"
        );

        Self {
            port,
            cache_mode,
            database_url,
            valkey_url,
            data_dir,
            local_roots,
            master_key_env,
            cookie_secure,
        }
    }
}

fn default_local_roots(data_dir: &Path) -> Vec<PathBuf> {
    let container_candidates = [
        PathBuf::from("/app/cache"),
        PathBuf::from("/strm"),
        PathBuf::from("/media"),
    ];
    let existing: Vec<PathBuf> = container_candidates
        .into_iter()
        .filter(|p| p.is_dir())
        .collect();
    if !existing.is_empty() {
        return existing;
    }
    vec![
        data_dir.join("mounts/cache"),
        data_dir.join("mounts/strm"),
        data_dir.join("mounts/media"),
    ]
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_config_defaults_and_redacted_debug_match_spec() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.port, 8080);
        assert_eq!(cfg.cache_mode, CacheMode::Tiered);
        assert!(!cfg.cookie_secure);

        cfg.database_url = Some("postgres://meridian:supersecret@127.0.0.1/meridian".to_owned());
        cfg.master_key_env = Some("0123456789abcdef0123456789abcdef".to_owned());
        let debug = format!("{cfg:?}");
        assert!(!debug.contains("supersecret"));
        assert!(!debug.contains("0123456789abcdef"));
        assert!(debug.contains("[REDACTED]"));
    }

    #[test]
    fn cloud_workspace_defaults_and_roundtrip_work() {
        let mut cfg = CloudWorkspaceConfig {
            pending_cid: Some("  12345  ".to_owned()),
            pending_path: Some("   ".to_owned()),
            ..Default::default()
        };
        assert!(cfg.move_unrecognized_on_organize);
        cfg.normalize();
        assert_eq!(cfg.pending_cid.as_deref(), Some("12345"));
        assert_eq!(cfg.pending_path, None);

        let raw = serde_json::json!({
            "pending_cid": "123",
            "library_root_cid": "456",
            "unrecognized_cid": "789"
        });
        let decoded: CloudWorkspaceConfig = serde_json::from_value(raw).expect("valid json");
        assert!(decoded.move_unrecognized_on_organize);
        assert_eq!(decoded.library_root_cid.as_deref(), Some("456"));
    }

    #[test]
    fn storage_paths_without_strm_base_url_still_parse() {
        let raw = serde_json::json!({
            "cache_images_dir": "/app/cache",
            "local_media_dir": "/media",
            "external_export_enabled": true,
            "strm_root_dir": "/strm",
            "export_strm": true,
            "export_nfo": true,
            "export_subtitles": true,
            "export_artwork": false
        });
        let cfg: StoragePathsConfig = serde_json::from_value(raw).expect("legacy config parses");
        assert_eq!(cfg.strm_root_dir, "/strm");
        assert!(cfg.download_subtitles);
        assert_eq!(cfg.strm_origin(8080), "http://127.0.0.1:8080");
    }

    #[test]
    fn strm_origin_prefers_configured_address() {
        let mut cfg = StoragePathsConfig::default_for_roots(&[]);
        cfg.strm_base_url = " http://192.168.1.10:18080/ ".to_owned();
        assert_eq!(cfg.strm_origin(8080), "http://192.168.1.10:18080");
    }

    #[test]
    fn normalize_strm_base_url_accepts_and_rejects() {
        assert_eq!(normalize_strm_base_url("  ").as_deref(), Ok(""));
        assert_eq!(
            normalize_strm_base_url("HTTP://nas.local:8080//").as_deref(),
            Ok("http://nas.local:8080")
        );
        assert_eq!(
            normalize_strm_base_url("https://media.example.com/meridian/").as_deref(),
            Ok("https://media.example.com/meridian")
        );
        assert!(normalize_strm_base_url("nas.local:8080").is_err());
        assert!(normalize_strm_base_url("http:///play").is_err());
        assert!(normalize_strm_base_url("http://nas.local/?a=1").is_err());
        assert!(normalize_strm_base_url("http://nas local").is_err());
    }
}
