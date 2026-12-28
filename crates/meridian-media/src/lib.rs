//! Media identification (`L0-L5`), `MiniJinja` naming & classify presets, `TMDb` metadata
//! scraping, SHA-256 deduplicated image caching, Range `ffprobe` inspection, and safe
//! dual-track cloud/local organization (`DOC-08`).

pub mod delete;
pub mod error;
pub mod mkv_text;
pub mod naming;
pub mod organizer;
pub mod pending_cleanup;
pub mod pinyin_util;
pub mod plugin_hooks;
pub mod probe;
pub mod quality;
pub mod recognize;
pub mod scanner;
pub mod scrape;
pub mod skip;
mod stored;
pub mod subtitle;
pub mod subtitle_files;
pub mod subtitle_fill;

pub use delete::MediaDeleteReport;
pub use error::MediaError;
pub use naming::{
    NamingContext, RenderedNaming, UpgradeVerdict, WashingEvaluation, compute_washing_score,
    decide_upgrade, evaluate_classify_subdir, select_target_library,
};
pub use organizer::{
    AiLogSuggestion, ChosenWork, LogBatchFailure, LogBatchReport, MediaPipelineService,
    MetadataRefreshReport, OrganizeActionMode, OrganizeAuditSummary, OrganizeBatchReport,
    OrganizeItemOutcome, OrganizeScanRequest, ParsePreviewResult, ScanSourceMode, StrmSyncReport,
    TaskProgress,
};
pub use pinyin_util::to_search_pinyin;
pub use probe::{MediaProbeResult, MediaProbeRunner, ProbeLink, parse_ffprobe_json};
pub use quality::{
    DedupEntry, DedupExecItem, DedupGroup, DedupKeep, DedupOrigin, DedupPlan, MAX_PRECHECK_ITEMS,
    PrecheckCandidate, PrecheckMatch, PrecheckResult, WashingRecomputeReport, release_names_title,
};
pub use recognize::{
    AiDecision, AiModelsResponse, AiRecognitionConfig, AiRecognitionContext, AiTestResult,
    CandidateMatch, CompanionSubtitle, ExternalAnchor, L0FilterOutcome, MediaCandidateInput,
    MediaKindHint, MediaSpecTags, OpenAiClient, ParsedMedia, RecognitionDecision,
    RecognitionRuleEngine, RuleApplicationResult, VALID_REASONING_EFFORTS, extract_upstream_error,
    normalize_openai_base_url, parse_media_filename, parse_work_reference, strip_think_blocks,
    validate_rule_pattern,
};
pub use scanner::{
    DEFAULT_SCAN_MAX_ITEMS, ScanBatchResult, ShareScanCursor, ShareScanSource,
    scan_p115_life_events,
};
pub use scrape::{
    AiTranslateMediaReport, BangumiRankedSubject, DiscoverChartItem, DiscoverFilter, ImageStore,
    ImageVariant, PrewarmReport, ScrapedCastMember, ScrapedEpisode, ScrapedMediaDetails,
    ScrapedSeason, ScraperConfig, TmdbClient, TmdbProbeResult, parse_nfo_ids, render_episode_nfo,
    render_movie_nfo, render_tvshow_nfo,
};
