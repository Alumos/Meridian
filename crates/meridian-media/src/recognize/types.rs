//! Shared recognition DTOs across L0-L5 stages.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Explicit external identity anchor found in path, filename, NFO, or transfer context (`L1`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "source", content = "id", rename_all = "snake_case")]
pub enum ExternalAnchor {
    Tmdb(u64),
    Imdb(String),
    Douban(String),
    Bangumi(u64),
}

/// Companion subtitle file discovered alongside a primary video file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanionSubtitle {
    pub file_name: String,
    pub extension: String,
    pub size_bytes: u64,
    pub remote_id: Option<String>,
    /// 115 pickcode for owned files; share companions carry the share file id in `remote_id` instead.
    #[serde(default)]
    pub pickcode: Option<String>,
    pub local_path: Option<String>,
    pub is_text_subtitle: bool,
    pub within_size_limit: bool,
}

/// Hint for whether a filename structurally looks like a movie, episodic TV/anime, or unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKindHint {
    Movie,
    Series,
    Unknown,
}

/// Raw scanner item handed into L0-L5 recognition and downstream organize stages.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaCandidateInput {
    pub file_name: String,
    pub full_path: String,
    pub parent_dir: Option<String>,
    pub grandparent_dir: Option<String>,
    pub size_bytes: u64,
    pub sha1: Option<String>,
    pub pickcode: Option<String>,
    pub remote_id: Option<String>,
    pub parent_cid: Option<String>,
    pub storage_account_id: Option<Uuid>,
    pub storage_node_id: Option<Uuid>,
    pub sibling_names: Vec<String>,
    pub companion_subtitles: Vec<CompanionSubtitle>,
    pub nfo_content: Option<Vec<u8>>,
    pub transfer_anchor: Option<ExternalAnchor>,
    /// Name the file has in the cloud right now, when an earlier organize renamed it.
    /// `file_name` keeps the original name for parsing; moves and renames start from this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_name: Option<String>,
}

impl MediaCandidateInput {
    /// A file read through a 115 share link: nothing of it is in the drive to move or rename.
    #[must_use]
    pub const fn is_share_link(&self) -> bool {
        self.storage_account_id.is_some() && self.remote_id.is_none()
    }
}

/// Outcome of L0 pre-filtering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum L0FilterOutcome {
    Accept { anchors: Vec<ExternalAnchor> },
    SkippedUnsupported { reason: String },
    Filtered { reason: String },
}

/// Technical release specification tags extracted deterministically in L3 and enriched by ffprobe.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaSpecTags {
    pub resolution: Option<String>,
    pub source: Option<String>,
    pub dynamic_range: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub subtitle_tag: Option<String>,
    pub edition: Option<String>,
    pub release_group: Option<String>,
}

/// Deterministic L3 lexical parsing result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedMedia {
    pub original_name: String,
    pub cleaned_name: String,
    pub title: String,
    pub alternate_title: Option<String>,
    #[serde(default)]
    pub title_aliases: Vec<String>,
    pub year: Option<u16>,
    pub year_is_title_part: bool,
    pub season: Option<i32>,
    pub episodes: Vec<i32>,
    pub is_special: bool,
    pub date_episode: Option<String>,
    pub kind_hint: MediaKindHint,
    pub spec_tags: MediaSpecTags,
    pub anchors: Vec<ExternalAnchor>,
    pub applied_rules: Vec<String>,
}

/// Metadata search candidate evaluated by L4 disambiguation scoring.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CandidateMatch {
    pub media_source: String,
    pub media_external_id: String,
    pub media_kind: String,
    pub title: String,
    pub original_title: Option<String>,
    pub alternate_titles: Vec<String>,
    pub release_year: Option<u16>,
    pub popularity: f32,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub vote_average: Option<f32>,
    pub genre_ids: Vec<i32>,
    pub origin_countries: Vec<String>,
}

/// Final L4 decision determining whether scraping proceeds automatically or requires manual review.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RecognitionDecision {
    Matched {
        candidate: Box<CandidateMatch>,
        score: f32,
        reason: String,
    },
    NeedsManualFix {
        reason: String,
        top_candidates: Vec<(CandidateMatch, f32)>,
    },
}
