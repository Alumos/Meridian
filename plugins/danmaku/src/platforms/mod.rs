//! Built-in comment platforms.
//!
//! Adding a platform: write a module with a `PLATFORM` describing it (the 360
//! catalogue site keys that link to it, the host of its play pages, and how to
//! read its comments), then list it in [`PLATFORMS`] and give it a toggle in the
//! plugin's settings form (`crates/meridian-plugin-host/src/official.rs`).

use serde::{Deserialize, Serialize};

use crate::meridian::plugin::types::{DanmakuItem, PluginError};

pub mod bilibili;
pub mod iqiyi;
pub mod mgtv;
pub mod tencent;
pub mod youku;

/// A play page found for what the viewer watches.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Feed {
    /// Play page URL.
    pub url: String,
    /// The platform's video id, when the catalogue gives one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub video: String,
}

/// Reads the comments of `feed` with `start_ms <= time < end_ms`
/// (whole-track platforms ignore the window).
pub type FetchFn =
    fn(feed: &Feed, start_ms: u64, end_ms: u64) -> Result<Vec<DanmakuItem>, PluginError>;

pub struct Platform {
    /// Source label and settings toggle key.
    pub id: &'static str,
    pub label: &'static str,
    /// 360 catalogue site keys linking to this platform, preferred first.
    pub sites: &'static [&'static str],
    /// Host of the play pages; feeds elsewhere are ignored.
    pub host: &'static str,
    /// The feed is the whole track in one go.
    pub whole_track: bool,
    pub fetch: FetchFn,
}

/// Every built-in platform, in matching order.
pub static PLATFORMS: &[Platform] = &[
    bilibili::PLATFORM,
    tencent::PLATFORM,
    iqiyi::PLATFORM,
    youku::PLATFORM,
    mgtv::PLATFORM,
];

pub fn by_id(id: &str) -> Option<&'static Platform> {
    PLATFORMS.iter().find(|p| p.id == id)
}

/// Whether `url` is an http(s) page on `host` or one of its subdomains.
pub fn on_host(url: &str, host: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return false;
    }
    let name = authority
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    name == host || name.ends_with(&format!(".{host}"))
}

/// Start positions (ms) of the `step`-long segments covering `[start, end)`, at most `cap`.
pub fn steps(start: u64, end: u64, step: u64, cap: usize) -> Vec<u64> {
    let mut out = Vec::new();
    let mut at = start / step * step;
    while at < end && out.len() < cap {
        out.push(at);
        at += step;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_hosts() {
        assert!(on_host("https://v.qq.com/x/cover/a/b.html", "v.qq.com"));
        assert!(on_host(
            "http://www.bilibili.com/bangumi/play/ep1",
            "bilibili.com"
        ));
        assert!(!on_host("https://evil.com/?bilibili.com", "bilibili.com"));
        assert!(!on_host("https://bilibili.com@evil.com/", "bilibili.com"));
        assert!(!on_host("https://notbilibili.com/", "bilibili.com"));
    }

    #[test]
    fn steps_cover_windows() {
        assert_eq!(steps(120_000, 240_000, 60_000, 8), vec![120_000, 180_000]);
        assert_eq!(
            steps(130_000, 240_000, 30_000, 8),
            vec![120_000, 150_000, 180_000, 210_000]
        );
        assert_eq!(steps(0, u64::MAX, 60_000, 3).len(), 3);
    }
}
