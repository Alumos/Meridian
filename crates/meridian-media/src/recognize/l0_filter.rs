//! L0 pre-filtering, extension classification, sample filtering, and L1 explicit anchor extraction.

use std::sync::LazyLock;

use regex::Regex;

use crate::recognize::types::{ExternalAnchor, L0FilterOutcome, MediaCandidateInput};

/// Default minimum media size in bytes (5 MiB) to skip tiny sample clips or empty placeholders.
pub const DEFAULT_MIN_MEDIA_BYTES: u64 = 5 * 1024 * 1024;
/// Maximum text subtitle size archived alongside media (`DOC-08` §1.2).
pub const MAX_TEXT_SUBTITLE_BYTES: u64 = 10 * 1024 * 1024;

const VIDEO_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "ts", "m2ts", "mov", "avi", "flv", "wmv", "webm", "rmvb", "iso",
];
const TEXT_SUB_EXTENSIONS: &[&str] = &["ass", "ssa", "srt", "vtt"];
const GRAPHIC_SUB_EXTENSIONS: &[&str] = &["sup", "sub", "idx"];

static JUNK_WORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s._\-\[\]()【】])(sample|trailer|teaser|preview|ncop|nced|creditless)(?:$|[\s._\-\[\]()【】\d])")
        .expect("valid junk regex")
});
static JUNK_ZH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:预告片|宣传片|广告片|博彩广告)").expect("valid zh junk regex")
});
static TMDB_ANCHOR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\[|\{)?tmdb(?:id)?[=:-](\d+)(?:\]|\})?").expect("valid tmdb anchor regex")
});
static IMDB_ANCHOR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\[|\{)?imdb[=:-](tt\d{5,10})(?:\]|\})?").expect("valid imdb anchor regex")
});
static DOUBAN_ANCHOR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\[|\{)?douban[=:-](\d{5,12})(?:\]|\})?").expect("valid douban anchor regex")
});
static BGM_ANCHOR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\[|\{)?(?:bgm|bangumi)[=:-](\d+)(?:\]|\})?")
        .expect("valid bgm anchor regex")
});

/// Returns `true` when `file_name` ends with a supported video container extension.
#[must_use]
pub fn is_supported_video_name(file_name: &str) -> bool {
    extension_lower(file_name).is_some_and(|ext| VIDEO_EXTENSIONS.contains(&ext.as_str()))
}

/// Strips a supported video container extension from `file_name`, returning the stem.
#[must_use]
pub(crate) fn strip_video_extension(file_name: &str) -> &str {
    if let Some((stem, ext)) = file_name.rsplit_once('.')
        && VIDEO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
    {
        return stem;
    }
    file_name
}

/// Returns `true` when `file_name` is a known companion subtitle file (text or graphic).
#[must_use]
pub fn is_companion_subtitle_name(file_name: &str) -> bool {
    extension_lower(file_name).is_some_and(|ext| {
        TEXT_SUB_EXTENSIONS.contains(&ext.as_str())
            || GRAPHIC_SUB_EXTENSIONS.contains(&ext.as_str())
    })
}

/// Returns `true` when a subtitle extension represents plain-text subtitles safe to mirror (`<= 10 MiB`).
#[must_use]
pub fn is_text_subtitle_extension(ext: &str) -> bool {
    TEXT_SUB_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

/// Executes L0 pre-filtering and L1 anchor extraction from path, filename, NFO, and transfer metadata.
#[must_use]
pub fn inspect_media_input(
    input: &MediaCandidateInput,
    min_size_bytes: u64,
    nfo_anchor: Option<ExternalAnchor>,
) -> L0FilterOutcome {
    let lower_path = input.full_path.to_ascii_lowercase();

    if lower_path.contains("/bdmv/") || lower_path.contains("/video_ts/") {
        return L0FilterOutcome::SkippedUnsupported {
            reason: "BDMV/VIDEO_TS 原盘目录（暂不索引，安全跳过）".to_owned(),
        };
    }

    if !is_supported_video_name(&input.file_name) {
        return L0FilterOutcome::Filtered {
            reason: format!("非受支持的视频扩展名：{}", input.file_name),
        };
    }

    if input.size_bytes > 0 && input.size_bytes < min_size_bytes {
        return L0FilterOutcome::Filtered {
            reason: format!(
                "文件体积 {} 字节低于最小阈值 {min_size_bytes}",
                input.size_bytes
            ),
        };
    }

    if JUNK_WORD_RE.is_match(&input.file_name) || JUNK_ZH_RE.is_match(&input.file_name) {
        return L0FilterOutcome::Filtered {
            reason: format!("命中预告/片头片尾/样片过滤词：{}", input.file_name),
        };
    }

    let mut anchors = Vec::new();
    if let Some(anchor) = input.transfer_anchor.clone() {
        push_unique_anchor(&mut anchors, anchor);
    }
    if let Some(anchor) = nfo_anchor {
        push_unique_anchor(&mut anchors, anchor);
    }
    for source in [
        Some(input.file_name.as_str()),
        input.parent_dir.as_deref(),
        input.grandparent_dir.as_deref(),
        Some(input.full_path.as_str()),
    ]
    .into_iter()
    .flatten()
    {
        for anchor in extract_external_anchors(source) {
            push_unique_anchor(&mut anchors, anchor);
        }
    }

    L0FilterOutcome::Accept { anchors }
}

/// Extracts explicit external metadata ID anchors embedded in filenames or folder names.
#[must_use]
pub fn extract_external_anchors(text: &str) -> Vec<ExternalAnchor> {
    let mut anchors = Vec::new();
    for cap in TMDB_ANCHOR_RE.captures_iter(text) {
        if let Some(m) = cap.get(1)
            && let Ok(id) = m.as_str().parse::<u64>()
        {
            push_unique_anchor(&mut anchors, ExternalAnchor::Tmdb(id));
        }
    }
    for cap in IMDB_ANCHOR_RE.captures_iter(text) {
        if let Some(m) = cap.get(1) {
            push_unique_anchor(
                &mut anchors,
                ExternalAnchor::Imdb(m.as_str().to_ascii_lowercase()),
            );
        }
    }
    for cap in DOUBAN_ANCHOR_RE.captures_iter(text) {
        if let Some(m) = cap.get(1) {
            push_unique_anchor(&mut anchors, ExternalAnchor::Douban(m.as_str().to_owned()));
        }
    }
    for cap in BGM_ANCHOR_RE.captures_iter(text) {
        if let Some(m) = cap.get(1)
            && let Ok(id) = m.as_str().parse::<u64>()
        {
            push_unique_anchor(&mut anchors, ExternalAnchor::Bangumi(id));
        }
    }
    anchors
}

/// Reads a work reference typed by a user: a bare number is a `TMDb` id, a bare `tt…` an `IMDb`
/// id, otherwise the anchor forms used in file names (`bgm-253`, `douban:1291546`, `tmdb=603`…).
#[must_use]
pub fn parse_work_reference(text: &str) -> Option<ExternalAnchor> {
    let t = text.trim();
    if let Ok(id) = t.parse::<u64>() {
        return (id > 0).then_some(ExternalAnchor::Tmdb(id));
    }
    let lower = t.to_ascii_lowercase();
    if lower.len() > 2 && lower.starts_with("tt") && lower[2..].bytes().all(|b| b.is_ascii_digit())
    {
        return Some(ExternalAnchor::Imdb(lower));
    }
    extract_external_anchors(t).into_iter().next()
}

fn push_unique_anchor(target: &mut Vec<ExternalAnchor>, anchor: ExternalAnchor) {
    if !target.contains(&anchor) {
        target.push(anchor);
    }
}

fn extension_lower(name: &str) -> Option<String> {
    let (_, ext) = name.rsplit_once('.')?;
    Some(ext.trim().to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_references_accept_ids_and_anchor_forms() {
        assert_eq!(
            parse_work_reference(" 693134 "),
            Some(ExternalAnchor::Tmdb(693_134))
        );
        assert_eq!(parse_work_reference("0"), None);
        assert_eq!(
            parse_work_reference("TT0133093"),
            Some(ExternalAnchor::Imdb("tt0133093".to_owned()))
        );
        assert_eq!(
            parse_work_reference("bgm-253"),
            Some(ExternalAnchor::Bangumi(253))
        );
        assert_eq!(
            parse_work_reference("douban:1291546"),
            Some(ExternalAnchor::Douban("1291546".to_owned()))
        );
        assert_eq!(
            parse_work_reference("tmdb=603"),
            Some(ExternalAnchor::Tmdb(603))
        );
        assert_eq!(parse_work_reference("黑客帝国"), None);
    }

    fn base_input(name: &str, path: &str, size_bytes: u64) -> MediaCandidateInput {
        MediaCandidateInput {
            file_name: name.to_owned(),
            full_path: path.to_owned(),
            parent_dir: Some("Show (2024) [tmdbid=5566]".to_owned()),
            grandparent_dir: None,
            size_bytes,
            sha1: None,
            pickcode: None,
            remote_id: None,
            parent_cid: None,
            storage_account_id: None,
            storage_node_id: None,
            sibling_names: Vec::new(),
            companion_subtitles: Vec::new(),
            nfo_content: None,
            transfer_anchor: None,
            current_name: None,
        }
    }

    #[test]
    fn accepts_iso_skips_bdmv_and_samples_while_extracting_anchors() {
        let iso = inspect_media_input(
            &base_input(
                "Avatar.2009.2160p.UHD.BluRay.iso",
                "/media/Avatar.2009.2160p.UHD.BluRay.iso",
                40_000_000_000,
            ),
            DEFAULT_MIN_MEDIA_BYTES,
            None,
        );
        assert!(matches!(iso, L0FilterOutcome::Accept { .. }));

        let bdmv = inspect_media_input(
            &base_input(
                "00800.m2ts",
                "/media/Avatar/BDMV/STREAM/00800.m2ts",
                40_000_000_000,
            ),
            DEFAULT_MIN_MEDIA_BYTES,
            None,
        );
        assert!(matches!(bdmv, L0FilterOutcome::SkippedUnsupported { .. }));

        let sample = inspect_media_input(
            &base_input(
                "Dune.2024.Trailer.1080p.mkv",
                "/media/Dune.2024.Trailer.1080p.mkv",
                30_000_000,
            ),
            DEFAULT_MIN_MEDIA_BYTES,
            None,
        );
        assert!(matches!(sample, L0FilterOutcome::Filtered { .. }));

        let valid = inspect_media_input(
            &base_input(
                "S01E01 {imdb-tt1234567}.mkv",
                "/media/Show (2024) [tmdbid=5566]/S01E01 {imdb-tt1234567}.mkv",
                500_000_000,
            ),
            DEFAULT_MIN_MEDIA_BYTES,
            None,
        );
        match valid {
            L0FilterOutcome::Accept { anchors } => {
                assert!(anchors.contains(&ExternalAnchor::Tmdb(5566)));
                assert!(anchors.contains(&ExternalAnchor::Imdb("tt1234567".to_owned())));
            }
            other => panic!("unexpected L0 outcome: {other:?}"),
        }
    }
}
