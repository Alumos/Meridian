//! Optional hooks supplied by the existing Rust/WASM plugin host.

use async_trait::async_trait;
use serde_json::Value;

use crate::naming::{RenderedNaming, sanitize_file_stem, sanitize_path_segment};

#[async_trait]
pub trait MediaPluginHooks: Send + Sync {
    async fn suggest_relative_path(&self, media_context: &Value) -> Option<String>;
    async fn enrich_metadata(
        &self,
        kind: &str,
        title: &str,
        year: Option<u16>,
        tmdb_id: u64,
    ) -> Option<Value>;
}

/// Treat plugin suggestions as untrusted paths; the library root and extension are host-owned.
#[must_use]
pub fn parse_suggested_relative_path(raw: &str, video_ext: &str) -> Option<RenderedNaming> {
    if raw.contains('\\') || raw.chars().any(char::is_control) {
        return None;
    }
    let mut segments: Vec<_> = raw.trim().splitn(7, '/').map(str::trim).collect();
    if segments.len() > 6
        || segments
            .iter()
            .any(|s| matches!(*s, "" | "." | "..") || s.contains(':'))
    {
        return None;
    }
    let name = segments.pop()?;
    let stem = name
        .rsplit_once('.')
        .filter(|(_, ext)| ext.eq_ignore_ascii_case(video_ext))
        .map_or(name, |(stem, _)| stem);
    let file_stem = sanitize_file_stem(stem);
    let folder_segments: Vec<_> = segments.into_iter().map(sanitize_path_segment).collect();
    if file_stem.is_empty() || folder_segments.iter().any(String::is_empty) {
        return None;
    }
    let relative_path = folder_segments
        .iter()
        .chain(std::iter::once(&file_stem))
        .cloned()
        .collect::<Vec<_>>()
        .join("/");
    Some(RenderedNaming {
        folder_segments,
        file_stem,
        relative_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_sanitized_relative_paths_and_leaves_the_extension_to_the_host() {
        for input in ["系列/Season 1/第一集.MKV", "系列/Season 1/第一集"] {
            let path = parse_suggested_relative_path(input, "mkv").unwrap();
            assert_eq!(path.folder_segments, ["系列", "Season 1"]);
            assert_eq!(path.file_stem, "第一集");
            assert_eq!(path.relative_path, "系列/Season 1/第一集");
        }
    }

    #[test]
    fn rejects_unsafe_or_empty_paths() {
        for input in [
            "../evil",
            "/etc/passwd",
            "C:/file",
            "a\\b",
            "",
            "a/",
            "a//b",
            "a/./b",
            "a/b/c/d/e/f/g",
            "a/\0b",
            "a/.mkv",
            "a/???",
        ] {
            assert!(
                parse_suggested_relative_path(input, "mkv").is_none(),
                "{input:?}"
            );
        }
    }
}
