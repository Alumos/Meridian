//! L0-L5 high-precision media filename recognition, custom rule evaluation, candidate
//! disambiguation scoring, and cross-season episode alignment (`DOC-08` §1).

pub mod ai_fallback;
pub mod l0_filter;
pub mod l2_rules;
pub mod l3_lexer;
pub mod l4_score;
pub mod l5_season_align;
pub mod types;

pub use ai_fallback::{
    AiDecision, AiModelsResponse, AiRecognitionConfig, AiRecognitionContext, AiTestResult,
    OpenAiClient, VALID_REASONING_EFFORTS, extract_upstream_error, normalize_openai_base_url,
    strip_think_blocks,
};

pub use l0_filter::{
    extract_external_anchors, inspect_media_input, is_companion_subtitle_name,
    is_supported_video_name, is_text_subtitle_extension, parse_work_reference,
};
pub use l2_rules::{RecognitionRuleEngine, RuleApplicationResult, validate_rule_pattern};
pub use l3_lexer::{loose_title, parse_media_filename};
pub use l4_score::{MatchBreakdown, evaluate_candidates, score_candidate};
pub use l5_season_align::{SeasonEpisodeSlot, SeasonLayoutEntry, align_season_layout_with_context};
pub use types::{
    CandidateMatch, CompanionSubtitle, ExternalAnchor, L0FilterOutcome, MediaCandidateInput,
    MediaKindHint, MediaSpecTags, ParsedMedia, RecognitionDecision,
};
