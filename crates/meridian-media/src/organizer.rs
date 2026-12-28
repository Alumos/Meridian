//! End-to-end media organizing orchestrator: L0-L5 recognition, `TMDb` scraping,
//! content-addressed HDD image prewarming, 4-layer 115 Root-Zero protection,
//! PG advisory-lock serialization, optional `.strm`/`.nfo`/subtitle projection,
//! reversible organize logs, and manual re-identification (`DOC-08`).

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

use meridian_core::{
    AppConfig, CLOUD_WORKSPACE_SETTINGS_KEY, CloudWorkspaceConfig, PresetDomain, SecretScope,
    SecretVault, StoragePathsConfig, encode_url_path_segment, evaluate_effective_config,
    find_official_preset, sign_strm_token,
};
use meridian_db::{
    AcquisitionRepo, AiEpisodeTranslationPatch, AiSeasonTranslationPatch,
    AiTranslationUpdateParams, CloudDriveRepo, CloudMediaFileForStrm, DRIVE_HANDLE_START,
    LibraryRecord, MediaEpisodeRecord, MediaFileRecord, MediaItemDetail, MediaRepo,
    NewOrganizeLogParams, NewSubtitleParams, OrganizeLogRecord, OrganizeRepo, PgPool, PresetRepo,
    RecognitionRuleRepo, SecretRepo, StorageAccountSummary, StorageAndLibraryRepo, SubtitleRepo,
    SystemSettingsRepo, UpsertMediaFileParams, UpsertMediaItemParams, UpsertStorageNodeParams,
    workspace_account,
};
use meridian_storage::{LocalFsService, P115FsService, ProtectedCidSet, StoragePool};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use time::Date;
use tokio::sync::{Mutex, RwLock, watch};
use uuid::Uuid;

use crate::error::MediaError;
use crate::naming::{
    CompiledNamingTemplates, NamingContext, WashingEvaluation, compute_washing_score,
    decide_upgrade, evaluate_classify_subdir, select_target_library,
};
use crate::pending_cleanup::{PendingItemResult, cleanup_pending_folders};
use crate::pinyin_util::to_search_pinyin;
use crate::plugin_hooks::{MediaPluginHooks, parse_suggested_relative_path};
use crate::probe::MediaProbeRunner;
use crate::recognize::ai_fallback::{
    AiDecision, AiModelsResponse, AiRecognitionConfig, AiRecognitionContext,
    AiSeasonCandidateGroup, AiSeasonContext, AiSeasonMode, AiTestResult, OpenAiClient,
};
use crate::recognize::l0_filter::{DEFAULT_MIN_MEDIA_BYTES, inspect_media_input};
use crate::recognize::l2_rules::{RecognitionRuleEngine, RuleApplicationResult};
use crate::recognize::l3_lexer::{
    loose_title, parse_media_filename, parse_media_filename_with_siblings,
};
use crate::recognize::l4_score::evaluate_candidates;
use crate::recognize::l5_season_align::{
    SeasonEpisodeSlot, SeasonLayoutEntry, align_season_layout_with_context,
};
use crate::recognize::types::{
    CandidateMatch, CompanionSubtitle, ExternalAnchor, L0FilterOutcome, MediaCandidateInput,
    MediaKindHint, MediaSpecTags, ParsedMedia, RecognitionDecision,
};
use crate::scanner::{
    DEFAULT_SCAN_MAX_ITEMS, ShareScanCursor, ShareScanSource, scan_local_directory_with_cancel,
    scan_p115_directory_with_cancel, scan_p115_life_events, scan_p115_share_with_cancel,
    stop_requested,
};
use crate::scrape::ai_translate::{
    AiTranslateMediaReport, MetadataTranslationOutput, MetadataTranslationRequest,
    TranslationEpisodeInput, TranslationSeasonInput, clean_opt, collect_cast_translation_inputs,
    merge_translated_metadata_json, needs_chinese_translation, translate_work_if_needed,
};
use crate::scrape::bangumi::{
    BangumiClient, find_tmdb_for_bangumi, is_anime_work, pick_bangumi_for_work,
};
use crate::scrape::imagestore::{ImageStore, ImageVariant, PrewarmReport};
use crate::scrape::nfo::{parse_nfo_ids, render_episode_nfo, render_movie_nfo, render_tvshow_nfo};
use crate::scrape::tmdb::{
    ScrapedEpisode, ScrapedMediaDetails, ScraperConfig, TmdbClient, TmdbEpisodeGroupDetail,
};
use crate::stored::StoredSlot;
use crate::subtitle::{PlannedSubtitle, export_file_names, plan_subtitles};

pub(crate) const STORAGE_PATHS_KEY: &str = "storage_paths";
const SCRAPER_SETTINGS_KEY: &str = "scraper_settings";
const TMDB_SECRET_PURPOSE: &str = "tmdb_api_key";
const AI_RECOGNITION_SETTINGS_KEY: &str = "ai_recognition";
const AI_RECOGNITION_SECRET_PURPOSE: &str = "ai_recognition_api_key";

/// Scan source mode for triggering media discovery & organization.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanSourceMode {
    Library,
    P115Dir,
    P115LifeEvents,
    LocalDir,
    /// 0-byte share ingestion (`FR-02`): index a 115 share without saving it into the drive.
    P115Share,
}

/// Whether a run only previews (`dry_run`: no cloud, database or disk writes) or ingests.
///
/// What ingesting does to the source files is the target library's `cloud_action`: moved and
/// renamed, hardlinked or copied, or left where they are. The organized `.strm`/`.nfo` layout is
/// written either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganizeActionMode {
    DryRun,
    /// `index_only` is what saved workflows and queued jobs from before it was merged call it.
    #[serde(alias = "index_only")]
    Organize,
}

/// The film or season the files of a scan are for, chosen by someone beforehand: they are
/// identified as this work whatever they are called.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChosenWork {
    pub tmdb_id: u64,
    pub title: String,
    pub year: Option<i16>,
    pub movie: bool,
    /// Taken for files that name no season.
    pub season: Option<i32>,
}

impl ChosenWork {
    /// A folder name that alone is enough to identify the work, should another scan come first.
    #[must_use]
    pub fn folder_name(&self) -> String {
        const MAX_TITLE_CHARS: usize = 60;
        let title: String = self
            .title
            .chars()
            .map(|c| {
                if c.is_control() || "/\\:*?\"<>|[]{}".contains(c) {
                    ' '
                } else {
                    c
                }
            })
            .take(MAX_TITLE_CHARS)
            .collect();
        let mut name = title.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(year) = self.year {
            let _ = write!(name, " ({year})");
        }
        if let Some(season) = self.season {
            let _ = write!(name, " S{season:02}");
        }
        let _ = write!(name, " [tmdbid={}]", self.tmdb_id);
        name.trim().to_owned()
    }

    const fn kind_hint(&self) -> MediaKindHint {
        if self.movie {
            MediaKindHint::Movie
        } else {
            MediaKindHint::Series
        }
    }
}

/// Request parameters for triggering a scan + organize pipeline run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrganizeScanRequest {
    pub source_mode: ScanSourceMode,
    pub action_mode: OrganizeActionMode,
    pub library_id: Option<Uuid>,
    pub account_id: Option<Uuid>,
    pub remote_cid: Option<String>,
    pub local_dir: Option<String>,
    #[serde(default = "default_max_items")]
    pub max_items: usize,
    #[serde(default)]
    pub run_probe: Option<bool>,
    /// Share selection for [`ScanSourceMode::P115Share`].
    #[serde(default)]
    pub share: Option<ShareScanSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<ChosenWork>,
}

const fn default_max_items() -> usize {
    DEFAULT_SCAN_MAX_ITEMS
}

/// Structured audit metadata stored inside `organize_logs.parse_snapshot.audit` and returned in Dry-Run previews.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OrganizeAuditSummary {
    pub source_file_name: String,
    pub source_dir: String,
    pub target_file_name: Option<String>,
    pub target_dir: Option<String>,
    pub file_size_bytes: u64,
    pub media_source: Option<String>,
    pub tmdb_id: Option<u64>,
    pub imdb_id: Option<String>,
    pub match_route: Option<String>,
    pub title: Option<String>,
    pub original_title: Option<String>,
    pub release_year: Option<u16>,
    pub media_kind: Option<String>,
    pub rating_tmdb: Option<f32>,
    pub library_name: Option<String>,
    pub classify_subdir: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub episode_title: Option<String>,
    pub season_rule: Option<String>,
    pub season_episode_count: Option<i32>,
    pub total_seasons: Option<i32>,
    pub total_episodes: Option<i32>,
    pub series_status: Option<String>,
    pub washing_score: Option<i32>,
    pub spec_tags: Option<MediaSpecTags>,
    pub applied_rules: Vec<String>,
    pub action_taken: Option<String>,
    pub generated_local_paths: Vec<String>,
}

/// Per-item execution summary returned in `OrganizeBatchReport` and Dry-Run previews.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrganizeItemOutcome {
    pub file_name: String,
    pub source_path: String,
    pub status: String,
    pub tmdb_id: Option<u64>,
    pub title: Option<String>,
    pub media_kind: Option<String>,
    pub target_path: Option<String>,
    pub washing_score: Option<i32>,
    pub message: String,
    pub log_id: Option<Uuid>,
    pub media_item_id: Option<Uuid>,
    pub media_file_id: Option<Uuid>,
    pub audit: Option<OrganizeAuditSummary>,
}

impl OrganizeItemOutcome {
    fn new(input: &MediaCandidateInput, status: &str, message: impl Into<String>) -> Self {
        Self {
            file_name: input.file_name.clone(),
            source_path: input.full_path.clone(),
            status: status.to_owned(),
            tmdb_id: None,
            title: None,
            media_kind: None,
            target_path: None,
            washing_score: None,
            message: message.into(),
            log_id: None,
            media_item_id: None,
            media_file_id: None,
            audit: None,
        }
    }

    fn with_work(mut self, details: &ScrapedMediaDetails) -> Self {
        self.tmdb_id = Some(details.tmdb_id);
        self.title = Some(details.title.clone());
        self.media_kind = Some(details.media_kind.clone());
        self
    }

    fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    fn with_target(mut self, target: Option<String>) -> Self {
        self.target_path = target;
        self
    }

    fn with_score(mut self, score: i32) -> Self {
        self.washing_score = Some(score);
        self
    }

    fn with_log(mut self, log_id: Option<Uuid>) -> Self {
        self.log_id = log_id;
        self
    }

    fn with_media_refs(mut self, item_id: Uuid, file_id: Uuid) -> Self {
        self.media_item_id = Some(item_id);
        self.media_file_id = Some(file_id);
        self
    }

    fn with_audit(mut self, audit: Option<OrganizeAuditSummary>) -> Self {
        self.audit = audit;
        self
    }
}

/// What a batch re-identification or rollback did; kept as its task result.
#[derive(Debug, Clone, Default, Serialize)]
pub struct LogBatchReport {
    pub total: usize,
    /// `{ log status afterwards: count }` of the logs that went through.
    pub statuses: BTreeMap<String, usize>,
    pub failures: Vec<LogBatchFailure>,
    #[serde(skip)]
    current: String,
}

/// A log a batch could not process.
#[derive(Debug, Clone, Serialize)]
pub struct LogBatchFailure {
    pub log_id: Uuid,
    pub file_name: String,
    pub error: String,
}

impl LogBatchReport {
    fn new(total: usize) -> Self {
        Self {
            total,
            ..Self::default()
        }
    }

    /// Reports `log` as the one being processed, `done` logs in.
    fn start(
        &mut self,
        progress: &watch::Sender<TaskProgress>,
        done: usize,
        log: &OrganizeLogRecord,
    ) {
        log.source_path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&log.source_path)
            .clone_into(&mut self.current);
        progress.send_replace(TaskProgress {
            done,
            total: self.total,
            current: Some(self.current.clone()),
        });
    }

    fn record(&mut self, log_id: Uuid, result: Result<String, MediaError>) {
        match result {
            Ok(status) => *self.statuses.entry(status).or_default() += 1,
            Err(err) => self.failures.push(LogBatchFailure {
                log_id,
                file_name: std::mem::take(&mut self.current),
                error: err.to_string(),
            }),
        }
    }

    fn finish(&self, progress: &watch::Sender<TaskProgress>) {
        progress.send_replace(TaskProgress {
            done: self.statuses.values().sum::<usize>() + self.failures.len(),
            total: self.total,
            current: None,
        });
    }
}

/// What the files of one run (a scan, or a batch of re-identifications) share as they are
/// processed one after another.
#[derive(Default)]
struct RunState {
    /// 115 folders already resolved, by `(parent cid, name)`.
    dir_cache: Mutex<HashMap<(u64, String), u64>>,
    prewarm: PrewarmReport,
    /// Works whose artwork was already cached, by `(kind, id)`.
    prewarmed_works: HashMap<WorkKey, ArtworkShas>,
    season_poster_shas: HashMap<String, String>,
    still_shas: HashMap<String, String>,
    l4_cache: HashMap<L4Key, ResolvedWork>,
    use_fast_upsert_cache: bool,
    upserted_works: HashMap<(Uuid, String, String), Uuid>,
    upserted_seasons: HashMap<(Uuid, i32), Uuid>,
    /// A work and one season's episodes as translated, by `(kind, tmdb id, season)`: the AI
    /// translates them once per run instead of once per file.
    translated: HashMap<(String, u64, Option<i32>), TranslatedSeason>,
    /// Bangumi link of each work, by `(kind, id)`, misses and failures included: Bangumi is
    /// searched once per run instead of once per file.
    bangumi_links: HashMap<(String, String), Option<u64>>,
    plugin_metadata: HashMap<(String, String), Option<Value>>,
    episode_group_cache: HashMap<(u64, Option<String>), String>,
    ai_series_cache: HashMap<AiSeriesKey, AiSeriesMatch>,
    /// Works upgrades were just fetched for: their new versions need no recognition.
    expected: Vec<MediaItemDetail>,
    /// Works already in the library, by library and external id, as stored when first asked for.
    stored_works: HashMap<(Uuid, String, String), Option<MediaItemDetail>>,
    /// Files a better version replaced.
    replaced: Vec<Uuid>,
    /// Season of [`ChosenWork`].
    chosen_season: Option<i32>,
}

type TmdbCache = Arc<RwLock<Option<([u8; 32], TmdbClient)>>>;
type WorkKey = (String, String);
#[derive(Clone, Default)]
struct WorkImageShas {
    poster: Option<String>,
    backdrop: Option<String>,
    logo: Option<String>,
}

type ArtworkShas = WorkImageShas;
/// A work an upgrade was fetched for this recently is expected among the files organized.
const EXPECTED_WITHIN: time::Duration = time::Duration::hours(6);
const PREFETCH_WINDOW: usize = 64;
const PREFETCH_CONCURRENCY: usize = 8;

#[derive(Clone, PartialEq, Eq, Hash)]
struct L4Key {
    title: String,
    alternate: Option<String>,
    aliases: Vec<String>,
    year: Option<u16>,
    kind: MediaKindHint,
    later_season: bool,
    arc_base: Option<String>,
}

impl From<&ParsedMedia> for L4Key {
    fn from(parsed: &ParsedMedia) -> Self {
        Self {
            title: parsed.title.clone(),
            alternate: parsed.alternate_title.clone(),
            aliases: parsed.title_aliases.clone(),
            year: parsed.year.filter(|_| !parsed.year_is_title_part),
            kind: parsed.kind_hint,
            later_season: parsed.season.is_some_and(|s| s > 1),
            arc_base: series_arc_base(parsed).map(str::to_owned),
        }
    }
}

type PrefetchSlot = (Option<i32>, i32, i32, Option<i32>, bool);
type PrefetchGroup = (ParsedMedia, Vec<PrefetchSlot>);

type PreparedRules = Result<
    (
        RuleApplicationResult,
        Option<(ParsedMedia, WashingEvaluation)>,
    ),
    MediaError,
>;

struct PreparedRecognition {
    l0: L0FilterOutcome,
    rules: Option<PreparedRules>,
}

#[derive(PartialEq, Eq, Hash)]
enum PrefetchKey {
    Tmdb(u64, MediaKindHint),
    Search(L4Key),
}

type AiSeriesKey = (Option<String>, String, Option<u16>);
type AiSeriesMatch = (String, u64, String);

/// A work and the episodes of one of its seasons, as translated.
struct TranslatedSeason {
    work: Box<ScrapedMediaDetails>,
    episodes: Vec<ScrapedEpisode>,
}

/// What re-identifications share: settings, rules, the `TMDb` client with its lookup caches,
/// each account's protected folders and the [`RunState`]. A batch loads it once rather than
/// once per file, as a scan does.
struct ReidentifyContext {
    storage_paths: StoragePathsConfig,
    presets: ActivePresets,
    rules: Vec<meridian_db::RecognitionRuleRecord>,
    libraries: Vec<LibraryRecord>,
    tmdb: TmdbClient,
    active_ai: Option<(AiRecognitionConfig, OpenAiClient)>,
    protected: HashMap<Uuid, ProtectedCidSet>,
    run: RunState,
}

/// Account used when neither the request nor the library names one. Plugin drives only stand
/// in when there is no 115 account at all, so installing one never redirects existing jobs.
fn default_cloud_account(accounts: &[StorageAccountSummary]) -> Option<&StorageAccountSummary> {
    let usable = |is_115: bool| {
        accounts
            .iter()
            .filter(move |a| a.enabled && (a.driver_type == "p115") == is_115)
    };
    usable(true)
        .find(|a| a.account_role == "primary")
        .or_else(|| usable(true).next())
        .or_else(|| usable(false).next())
}

/// Whether `existing` is `input` from before its drive account was removed, which leaves the
/// library entry without a drive file to play.
fn lost_its_drive_file(existing: &MediaFileRecord, input: &MediaCandidateInput) -> bool {
    let path = existing.local_or_strm_path.as_str();
    let in_drive = path.starts_with("115://")
        || Path::new(path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("strm"));
    let same_content = match (existing.sha1.as_deref(), input.sha1.as_deref()) {
        (Some(a), Some(b)) => a.trim().eq_ignore_ascii_case(b.trim()),
        _ => {
            existing.size_bytes > 0
                && u64::try_from(existing.size_bytes).is_ok_and(|size| size == input.size_bytes)
        }
    };
    existing.storage_node_id.is_none() && in_drive && same_content
}

fn library_cids(lib: &LibraryRecord) -> [Option<&String>; 3] {
    [
        lib.pending_cid.as_ref(),
        lib.target_root_cid.as_ref(),
        lib.unrecognized_cid.as_ref(),
    ]
}

/// What [`MediaPipelineService::refresh_metadata`] stored.
#[derive(Debug, Clone, Serialize)]
pub struct MetadataRefreshReport {
    pub title: String,
    pub has_poster: bool,
    pub has_backdrop: bool,
    /// Episodes in the library whose metadata `TMDb` returned.
    pub episodes: usize,
    pub images: PrewarmReport,
}

/// Position of a long-running job, sent while it works: `done` of `total` items, and the
/// item being worked on now. `total` is `0` while the items are still being collected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TaskProgress {
    pub done: usize,
    pub total: usize,
    pub current: Option<String>,
}

/// Batch completion report summarizing counts, prewarmed images, notices, and item outcomes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrganizeBatchReport {
    pub discovered: usize,
    pub indexed: usize,
    pub needs_manual_fix: usize,
    pub duplicates: usize,
    pub skipped: usize,
    pub failed: usize,
    pub prewarm: PrewarmReport,
    pub notices: Vec<String>,
    pub items: Vec<OrganizeItemOutcome>,
    pub pending_probe_file_ids: Vec<Uuid>,
    #[serde(skip)]
    pub share_continuation: Option<ShareScanCursor>,
    /// Files a better version of the drive's or disk's own replaced, still in place.
    #[serde(skip)]
    pub replaced_file_ids: Vec<Uuid>,
}

/// Result returned by instant filename parse preview (`POST /api/v1/media/parse-preview`).
#[derive(Debug, Clone, Serialize)]
pub struct ParsePreviewResult {
    pub l0_outcome: L0FilterOutcome,
    pub parsed: ParsedMedia,
    pub washing_score: i32,
    pub sample_rendered_path: Option<String>,
}

/// Suggestion returned by on-demand AI analysis for an `organize_logs` row.
#[derive(Debug, Clone, Serialize)]
pub struct AiLogSuggestion {
    pub matched: bool,
    pub tmdb_id: Option<u64>,
    pub media_kind: Option<String>,
    pub title: Option<String>,
    pub original_title: Option<String>,
    pub release_year: Option<u16>,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    pub confidence: f32,
    pub reason: String,
    pub model: String,
    pub candidates: Vec<(CandidateMatch, f32)>,
}

/// Summary returned after backfilling `.strm` and `.nfo` files for indexed cloud media (`POST /api/v1/media/sync-strm`).
#[derive(Debug, Clone, Serialize)]
pub struct StrmSyncReport {
    pub strm_root_dir: String,
    pub scanned_files: usize,
    pub written_strm: usize,
    pub written_nfo: usize,
    pub skipped: usize,
    pub sample_paths: Vec<String>,
}

/// Organize-log status for entries whose files were removed by a confirmed dedup plan.
pub(crate) const DEDUPLICATED_STATUS: &str = "deduplicated";

#[derive(Clone)]
pub(crate) struct ActivePresets {
    naming: CompiledNamingTemplates,
    classify: Value,
    pub(crate) washing: Value,
}

/// Unified orchestrator executing L0-L5 recognition, scraping, image caching, and dual-track delivery.
#[derive(Clone)]
pub struct MediaPipelineService {
    pub config: Arc<AppConfig>,
    pub db_pool: PgPool,
    pub vault: Arc<SecretVault>,
    pub storage_pool: StoragePool,
    pub local_fs: LocalFsService,
    pub p115_fs: P115FsService,
    pub image_store: ImageStore,
    pub probe_runner: MediaProbeRunner,
    pub rule_engine: RecognitionRuleEngine,
    pub bangumi: BangumiClient,
    plugin_hooks: Arc<OnceLock<Arc<dyn MediaPluginHooks>>>,
    tmdb_cache: TmdbCache,
    storage_paths_cache: Arc<arc_swap::ArcSwapOption<StoragePathsConfig>>,
    storage_paths_fill: Arc<tokio::sync::Mutex<()>>,
    /// Held while a subtitle is fetched ahead of use, so that only one is at a time.
    pub(crate) subtitle_download: Arc<Mutex<()>>,
    /// Held while a subtitle file is named, written or moved.
    pub(crate) subtitle_files: Arc<Mutex<()>>,
}

impl MediaPipelineService {
    /// Creates a new [`MediaPipelineService`] sharing process pools and engines.
    #[must_use]
    pub fn new(
        config: Arc<AppConfig>,
        db_pool: PgPool,
        vault: Arc<SecretVault>,
        storage_pool: StoragePool,
        local_fs: LocalFsService,
    ) -> Self {
        let p115_fs = P115FsService::new(storage_pool.clone());
        Self {
            config,
            db_pool,
            vault,
            storage_pool,
            local_fs,
            p115_fs,
            image_store: ImageStore::new(),
            probe_runner: MediaProbeRunner::new(),
            rule_engine: RecognitionRuleEngine::new(),
            bangumi: BangumiClient::new(),
            plugin_hooks: Arc::new(OnceLock::new()),
            tmdb_cache: Arc::default(),
            storage_paths_cache: Arc::default(),
            storage_paths_fill: Arc::default(),
            subtitle_download: Arc::default(),
            subtitle_files: Arc::default(),
        }
    }

    /// Registers the optional host bridge shared by all clones of the pipeline.
    pub fn set_plugin_hooks(&self, hooks: Arc<dyn MediaPluginHooks>) {
        let _ = self.plugin_hooks.set(hooks);
    }

    async fn scan_local(
        &self,
        dir: &str,
        max_items: usize,
        cancel: Option<&AtomicBool>,
    ) -> Result<crate::scanner::ScanBatchResult, MediaError> {
        let indexed = MediaRepo::list_indexed_local_fingerprints(&self.db_pool).await?;
        scan_local_directory_with_cancel(&self.local_fs, dir, max_items, Some(&indexed), cancel)
    }

    /// Loads persisted [`ScraperConfig`] plus whether an encrypted `tmdb_api_key` exists in vault.
    pub async fn load_scraper_status(&self) -> Result<(ScraperConfig, bool), MediaError> {
        let cfg = SystemSettingsRepo::get_json(&self.db_pool, SCRAPER_SETTINGS_KEY)
            .await?
            .and_then(|v| serde_json::from_value::<ScraperConfig>(v).ok())
            .unwrap_or_default();
        let has_key =
            SecretRepo::has_scoped_secret(&self.db_pool, SecretScope::System, TMDB_SECRET_PURPOSE)
                .await?;
        Ok((cfg, has_key))
    }

    /// Builds an authenticated [`TmdbClient`] from persisted settings + vault API key.
    pub async fn build_tmdb_client(&self) -> Result<TmdbClient, MediaError> {
        let (cfg, _) = self.load_scraper_status().await?;
        let Some((_, plain)) = SecretRepo::get_latest_by_scope_and_purpose(
            &self.db_pool,
            &self.vault,
            SecretScope::System,
            TMDB_SECRET_PURPOSE,
        )
        .await?
        else {
            return Err(MediaError::ScraperNotConfigured(
                "尚未配置 TMDb API Key，请先在「系统设置 → TMDb 刮削引擎」保存密钥".to_owned(),
            ));
        };
        let key = plain
            .into_utf8_string()
            .map_err(|err| MediaError::ScraperNotConfigured(err.to_string()))?;
        let config = serde_json::to_vec(&cfg)
            .map_err(|err| MediaError::ScraperNotConfigured(err.to_string()))?;
        let mut fingerprint = Sha256::new();
        fingerprint.update((key.len() as u64).to_be_bytes());
        fingerprint.update(key.as_bytes());
        fingerprint.update(config);
        let fingerprint = fingerprint.finalize().into();
        let mut cached = self.tmdb_cache.write().await;
        if let Some((stored, client)) = cached.as_ref()
            && *stored == fingerprint
        {
            return Ok(client.clone());
        }
        let client = TmdbClient::new(key, &cfg)?;
        *cached = Some((fingerprint, client.clone()));
        Ok(client)
    }

    /// Saves scraper settings and optionally rotates the encrypted `TMDb` API key inside `secret_vault`.
    pub async fn save_scraper_settings(
        &self,
        actor_user_id: Uuid,
        config: ScraperConfig,
        new_api_key: Option<&str>,
    ) -> Result<(ScraperConfig, bool), MediaError> {
        if let Some(key) = new_api_key.map(str::trim).filter(|s| !s.is_empty()) {
            SecretRepo::upsert_scoped_secret(
                &self.db_pool,
                &self.vault,
                SecretScope::System,
                TMDB_SECRET_PURPOSE,
                key.as_bytes(),
            )
            .await?;
        }

        let clean_cfg = config.normalize();
        let val = serde_json::to_value(&clean_cfg)
            .map_err(|err| MediaError::ScraperNotConfigured(err.to_string()))?;
        SystemSettingsRepo::upsert_json(
            &self.db_pool,
            SCRAPER_SETTINGS_KEY,
            &val,
            Some(actor_user_id),
        )
        .await?;

        *self.tmdb_cache.write().await = None;
        self.load_scraper_status().await
    }

    /// Loads persisted [`AiRecognitionConfig`] plus whether an OpenAI-compatible API key exists in vault.
    pub async fn load_ai_status(&self) -> Result<(AiRecognitionConfig, bool), MediaError> {
        let cfg = SystemSettingsRepo::get_json(&self.db_pool, AI_RECOGNITION_SETTINGS_KEY)
            .await?
            .and_then(|v| serde_json::from_value::<AiRecognitionConfig>(v).ok())
            .unwrap_or_default();
        let has_key = SecretRepo::has_scoped_secret(
            &self.db_pool,
            SecretScope::System,
            AI_RECOGNITION_SECRET_PURPOSE,
        )
        .await?;
        Ok((cfg, has_key))
    }

    /// Saves AI recognition settings and optionally rotates or clears the encrypted API key.
    pub async fn save_ai_settings(
        &self,
        actor_user_id: Uuid,
        config: AiRecognitionConfig,
        new_api_key: Option<&str>,
        clear_api_key: bool,
    ) -> Result<(AiRecognitionConfig, bool), MediaError> {
        if clear_api_key {
            SecretRepo::delete_scoped_secret(
                &self.db_pool,
                SecretScope::System,
                AI_RECOGNITION_SECRET_PURPOSE,
            )
            .await?;
        } else if let Some(key) = new_api_key.map(str::trim).filter(|s| !s.is_empty()) {
            SecretRepo::upsert_scoped_secret(
                &self.db_pool,
                &self.vault,
                SecretScope::System,
                AI_RECOGNITION_SECRET_PURPOSE,
                key.as_bytes(),
            )
            .await?;
        }

        let clean = config.normalize()?;
        let val = serde_json::to_value(&clean)
            .map_err(|err| MediaError::AiNotConfigured(err.to_string()))?;
        SystemSettingsRepo::upsert_json(
            &self.db_pool,
            AI_RECOGNITION_SETTINGS_KEY,
            &val,
            Some(actor_user_id),
        )
        .await?;

        self.load_ai_status().await
    }

    /// Builds an [`OpenAiClient`] using unsaved overrides (if supplied) or persisted Vault credentials.
    pub async fn build_ai_client(
        &self,
        override_base_url: Option<&str>,
        override_api_key: Option<&str>,
        override_timeout_secs: Option<u64>,
    ) -> Result<(OpenAiClient, AiRecognitionConfig), MediaError> {
        let (mut cfg, _) = self.load_ai_status().await?;
        if let Some(url) = override_base_url.map(str::trim).filter(|s| !s.is_empty()) {
            cfg.base_url = url.to_owned();
        }
        if let Some(secs) = override_timeout_secs {
            cfg.timeout_secs = secs;
        }
        cfg = cfg.normalize()?;

        let api_key = if let Some(raw) = override_api_key.map(str::trim).filter(|s| !s.is_empty()) {
            raw.to_owned()
        } else {
            let Some((_, plain)) = SecretRepo::get_latest_by_scope_and_purpose(
                &self.db_pool,
                &self.vault,
                SecretScope::System,
                AI_RECOGNITION_SECRET_PURPOSE,
            )
            .await?
            else {
                return Err(MediaError::AiNotConfigured(
                    "尚未填写或保存 AI 接口 API Key".to_owned(),
                ));
            };
            plain
                .into_utf8_string()
                .map_err(|err| MediaError::AiNotConfigured(err.to_string()))?
        };

        let client = OpenAiClient::new(&api_key, &cfg.base_url, cfg.timeout_secs)?;
        Ok((client, cfg))
    }

    /// Queries available model IDs from the configured or overridden `OpenAI` endpoint.
    pub async fn fetch_ai_models(
        &self,
        override_base_url: Option<&str>,
        override_api_key: Option<&str>,
    ) -> Result<AiModelsResponse, MediaError> {
        let (client, _) = self
            .build_ai_client(override_base_url, override_api_key, Some(20))
            .await?;
        client.fetch_models().await
    }

    /// Tests live chat completion connectivity and reasoning-effort compatibility.
    pub async fn test_ai_connection(
        &self,
        override_base_url: Option<&str>,
        override_api_key: Option<&str>,
        override_model: Option<&str>,
        override_reasoning_effort: Option<&str>,
    ) -> Result<AiTestResult, MediaError> {
        let (client, cfg) = self
            .build_ai_client(override_base_url, override_api_key, None)
            .await?;
        let model = override_model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&cfg.model);
        let effort = override_reasoning_effort
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&cfg.reasoning_effort);
        client.test_connection(model, effort).await
    }

    async fn load_active_ai_if_configured(&self) -> Option<(AiRecognitionConfig, OpenAiClient)> {
        let (cfg, has_key) = self.load_ai_status().await.ok()?;
        if (!cfg.enabled && !cfg.auto_translate_metadata) || !has_key || cfg.model.trim().is_empty()
        {
            return None;
        }
        let (client, clean_cfg) = self.build_ai_client(None, None, None).await.ok()?;
        Some((clean_cfg, client))
    }

    /// Loads current [`StoragePathsConfig`] (SSD/HDD directories & optional external export switches).
    pub async fn load_storage_paths(&self) -> Result<StoragePathsConfig, MediaError> {
        if let Some(paths) = self.storage_paths_cache.load_full() {
            return Ok((*paths).clone());
        }
        let _fill = self.storage_paths_fill.lock().await;
        if let Some(paths) = self.storage_paths_cache.load_full() {
            return Ok((*paths).clone());
        }
        let stored = SystemSettingsRepo::get_json(&self.db_pool, STORAGE_PATHS_KEY).await?;
        let paths = stored
            .and_then(|val| serde_json::from_value::<StoragePathsConfig>(val).ok())
            .unwrap_or_else(|| StoragePathsConfig::default_for_roots(&self.config.local_roots));
        self.storage_paths_cache
            .store(Some(Arc::new(paths.clone())));
        Ok(paths)
    }

    /// Drops an older path snapshot, including any concurrent refill.
    pub async fn invalidate_storage_paths_cache(&self) {
        let _fill = self.storage_paths_fill.lock().await;
        self.storage_paths_cache.store(None);
    }

    /// Generates missing `.strm` and `.nfo` files into `strm_root_dir` for all active cloud-backed media files.
    pub async fn sync_existing_strm_exports(
        &self,
        progress: Option<&watch::Sender<TaskProgress>>,
    ) -> Result<StrmSyncReport, MediaError> {
        self.sync_existing_strm_exports_with_cancel(progress, None)
            .await
    }

    /// Backfills existing exports, stopping between files on request.
    pub async fn sync_existing_strm_exports_with_cancel(
        &self,
        progress: Option<&watch::Sender<TaskProgress>>,
        cancel: Option<&AtomicBool>,
    ) -> Result<StrmSyncReport, MediaError> {
        let storage_paths = self.load_storage_paths().await?;
        let trimmed_root = storage_paths.strm_root_dir.trim();
        if trimmed_root.is_empty() {
            return Err(MediaError::Storage(
                meridian_storage::StorageError::InvalidPath(
                    "尚未设置本地 STRM 存放目录，请先在系统设置中选定目录".to_owned(),
                ),
            ));
        }
        let proj_root = PathBuf::from(trimmed_root);
        let rows = MediaRepo::list_cloud_media_files_for_strm(&self.db_pool, None).await?;

        let mut report = StrmSyncReport {
            strm_root_dir: trimmed_root.to_owned(),
            scanned_files: rows.len(),
            written_strm: 0,
            written_nfo: 0,
            skipped: 0,
            sample_paths: Vec::new(),
        };

        let mut processed = 0;
        for (done, row) in rows.iter().enumerate() {
            if stop_requested(cancel) {
                break;
            }
            processed += 1;
            if let Some(tx) = progress {
                tx.send_replace(TaskProgress {
                    done,
                    total: rows.len(),
                    current: Some(row.title.clone()),
                });
            }
            tokio::task::yield_now().await;
            let Some((rel_dir, file_stem, url_filename)) = resolve_backfill_target(row, &proj_root)
            else {
                report.skipped += 1;
                continue;
            };

            let work_dir = proj_root.join(&rel_dir);
            let strm_path = work_dir.join(format!("{file_stem}.strm"));
            let strm_token = sign_strm_token(&self.vault, row.media_file_id);
            let encoded_name = encode_url_path_segment(&url_filename);
            let strm_url = format!(
                "{}/play/{}/{}",
                storage_paths.strm_origin(self.config.port),
                strm_token,
                encoded_name
            );

            if self
                .local_fs
                .atomic_write_if_changed(&strm_path, strm_url.as_bytes())?
            {
                report.written_strm += 1;
            }
            if report.sample_paths.len() < 8 {
                report.sample_paths.push(strm_path.display().to_string());
            }

            if storage_paths.export_nfo {
                report.written_nfo +=
                    write_backfill_nfo(&self.local_fs, row, &work_dir, &file_stem)?;
            }
            self.place_subtitles(row.media_file_id, &strm_path).await?;
        }

        if let Some(tx) = progress {
            tx.send_replace(TaskProgress {
                done: processed,
                total: rows.len(),
                current: None,
            });
        }
        Ok(report)
    }

    /// Loads global `115` workspace folder bindings (`pending`, `library_root`, `unrecognized`).
    pub async fn load_cloud_workspace(&self) -> Result<CloudWorkspaceConfig, MediaError> {
        let stored =
            SystemSettingsRepo::get_json(&self.db_pool, CLOUD_WORKSPACE_SETTINGS_KEY).await?;
        let mut cfg = stored
            .and_then(|val| serde_json::from_value::<CloudWorkspaceConfig>(val).ok())
            .unwrap_or_default();
        cfg.normalize();
        Ok(cfg)
    }

    /// Default folders and libraries as `account` sees them.
    ///
    /// Ids of one drive mean nothing on another, so a plugin drive uses its own default folders
    /// and neither kind of drive is sent to a folder a library keeps on the other. Without
    /// plugin drives this is the global workspace and the libraries unchanged.
    pub(crate) async fn scope_to_account(
        &self,
        account: Option<Uuid>,
        libraries: &[LibraryRecord],
        preloaded_workspace: Option<&CloudWorkspaceConfig>,
    ) -> Result<(CloudWorkspaceConfig, Vec<LibraryRecord>), MediaError> {
        let mut own_handles = HashSet::new();
        let drive = match account {
            Some(id) => CloudDriveRepo::workspace(&self.db_pool, id)
                .await?
                .map(|workspace| (id, workspace)),
            None => None,
        };
        let workspace = if let Some((account_id, stored)) = &drive {
            let handles: Vec<u64> = libraries
                .iter()
                .flat_map(library_cids)
                .flatten()
                .filter_map(|cid| cid.trim().parse().ok())
                .collect();
            own_handles = CloudDriveRepo::remote_ids(&self.db_pool, *account_id, &handles)
                .await?
                .into_keys()
                .collect();
            let mut cfg = stored
                .clone()
                .and_then(|val| serde_json::from_value::<CloudWorkspaceConfig>(val).ok())
                .unwrap_or_default();
            cfg.normalize();
            cfg.account_id = Some(*account_id);
            cfg
        } else if let Some(ws) = preloaded_workspace {
            ws.clone()
        } else {
            self.load_cloud_workspace().await?
        };
        let usable = |cid: &String| {
            cid.trim().parse::<u64>().map_or(drive.is_none(), |id| {
                if drive.is_some() {
                    own_handles.contains(&id)
                } else {
                    id < DRIVE_HANDLE_START
                }
            })
        };
        let libraries = libraries
            .iter()
            .cloned()
            .map(|mut lib| {
                lib.pending_cid = lib.pending_cid.filter(usable);
                lib.target_root_cid = lib.target_root_cid.filter(usable);
                lib.unrecognized_cid = lib.unrecognized_cid.filter(usable);
                lib
            })
            .collect();
        Ok((workspace, libraries))
    }

    /// Runs zero-network L0/L2/L3 parsing + active naming/washing preview for the Recognition Lab UI.
    pub async fn preview_parse(
        &self,
        file_name: &str,
        parent_dir: Option<&str>,
        grandparent_dir: Option<&str>,
    ) -> Result<ParsePreviewResult, MediaError> {
        let input = MediaCandidateInput {
            file_name: file_name.to_owned(),
            full_path: match (grandparent_dir, parent_dir) {
                (Some(gp), Some(p)) => format!("/{gp}/{p}/{file_name}"),
                (None, Some(p)) => format!("/{p}/{file_name}"),
                _ => format!("/{file_name}"),
            },
            parent_dir: parent_dir.map(str::to_owned),
            grandparent_dir: grandparent_dir.map(str::to_owned),
            size_bytes: DEFAULT_MIN_MEDIA_BYTES.saturating_add(1),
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
        };

        let l0 = inspect_media_input(&input, DEFAULT_MIN_MEDIA_BYTES, None);
        let rules = RecognitionRuleRepo::list_enabled(&self.db_pool).await?;
        let presets = self.load_active_presets().await?;

        let rule_out = self.rule_engine.apply(file_name, &rules)?;
        let mut parsed =
            parse_media_filename(&rule_out.transformed_name, parent_dir, grandparent_dir);
        parsed.applied_rules = rule_out.applied_rules;
        if let L0FilterOutcome::Accept { ref anchors } = l0 {
            for a in anchors {
                if !parsed.anchors.contains(a) {
                    parsed.anchors.push(a.clone());
                }
            }
        }

        let washing = compute_washing_score(&presets.washing, file_name, &parsed.spec_tags);
        let is_series = matches!(parsed.kind_hint, MediaKindHint::Series);
        let sample_rendered_path = if parsed.title.is_empty() {
            None
        } else {
            let ext = file_name.rsplit_once('.').map_or("mkv", |(_, e)| e);
            presets
                .naming
                .render(
                    is_series,
                    &NamingContext {
                        title: parsed.title.clone(),
                        year: parsed.year,
                        tmdb_id: 999_999,
                        season: parsed.season.or(Some(1)),
                        episode: parsed.episodes.first().copied().or(Some(1)),
                        episode_title: is_series.then(|| "示例分集标题".to_owned()),
                        resolution: parsed.spec_tags.resolution.clone(),
                        source: parsed.spec_tags.source.clone(),
                        dynamic_range: parsed.spec_tags.dynamic_range.clone(),
                        video_codec: parsed.spec_tags.video_codec.clone(),
                        audio_codec: parsed.spec_tags.audio_codec.clone(),
                        subtitle_tag: parsed.spec_tags.subtitle_tag.clone(),
                        edition: parsed.spec_tags.edition.clone(),
                        release_group: parsed.spec_tags.release_group.clone(),
                    },
                )
                .ok()
                .map(|r| format!("{}.{}", r.relative_path, ext))
        };

        Ok(ParsePreviewResult {
            l0_outcome: l0,
            parsed,
            washing_score: washing.score,
            sample_rendered_path,
        })
    }

    /// Executes discovery + recognition + scraping + single-store image caching + dual-track organization.
    pub async fn run_scan_and_organize(
        &self,
        req: OrganizeScanRequest,
        progress: Option<&watch::Sender<TaskProgress>>,
    ) -> Result<OrganizeBatchReport, MediaError> {
        Box::pin(self.run_scan_and_organize_with_cursor_and_cancel(req, None, progress, None)).await
    }

    /// Stops at item boundaries and retains audit results for completed files.
    #[allow(clippy::too_many_lines)]
    pub async fn run_scan_and_organize_with_cursor_and_cancel(
        &self,
        req: OrganizeScanRequest,
        share_cursor: Option<&ShareScanCursor>,
        progress: Option<&watch::Sender<TaskProgress>>,
        cancel: Option<&AtomicBool>,
    ) -> Result<OrganizeBatchReport, MediaError> {
        let report_progress = |p: TaskProgress| {
            if let Some(tx) = progress {
                tx.send_replace(p);
            }
        };
        let storage_paths = self.load_storage_paths().await?;
        let cloud_workspace = self.load_cloud_workspace().await?;
        let presets = self.load_active_presets().await?;
        let rules = RecognitionRuleRepo::list_enabled(&self.db_pool).await?;
        let libraries = StorageAndLibraryRepo::list_libraries(&self.db_pool).await?;
        let accounts = StorageAndLibraryRepo::list_storage_accounts(&self.db_pool).await?;

        let tmdb = self.build_tmdb_client().await?;
        let active_ai = self.load_active_ai_if_configured().await;
        let explicit_lib_account = req
            .library_id
            .and_then(|id| libraries.iter().find(|l| l.id == id))
            .and_then(|l| l.storage_account_id);

        let max_items = req.max_items.clamp(1, 1000);
        let mut discovered_items: Vec<MediaCandidateInput> = Vec::new();
        let mut share_continuation = None;
        let mut notices = Vec::new();
        let mut removed_account = None;
        let mut active_account_id = req.account_id.or(explicit_lib_account);
        if active_account_id.is_none() {
            active_account_id = match workspace_account(&cloud_workspace, &accounts) {
                Ok(chosen) => chosen.or_else(|| default_cloud_account(&accounts).map(|a| a.id)),
                Err(removed) => {
                    removed_account = Some(removed);
                    None
                }
            };
        }
        // What a cloud folder is refused with; local ones need no account.
        let no_account = |otherwise: String| {
            removed_account.map_or_else(
                || MediaError::SafetyBlocked(otherwise),
                MediaError::WorkspaceAccountRemoved,
            )
        };
        let source_account = match req.source_mode {
            ScanSourceMode::Library => explicit_lib_account.or(active_account_id),
            ScanSourceMode::LocalDir => None,
            _ => active_account_id,
        };
        let (cloud_workspace, libraries) = self
            .scope_to_account(source_account, &libraries, Some(&cloud_workspace))
            .await?;
        let explicit_lib = req
            .library_id
            .and_then(|id| libraries.iter().find(|l| l.id == id).cloned());

        match req.source_mode {
            ScanSourceMode::P115LifeEvents => {
                let acct_id = active_account_id
                    .ok_or_else(|| no_account("尚未配置或启用任何 115 存储账号".to_owned()))?;
                let mut watched: Vec<u64> = libraries
                    .iter()
                    .filter_map(|l| l.pending_cid.as_deref())
                    .filter_map(|c| c.trim().parse::<u64>().ok())
                    .filter(|&c| c != 0)
                    .collect();
                if let Some(cid) = cloud_workspace
                    .pending_cid
                    .as_deref()
                    .and_then(|c| c.trim().parse::<u64>().ok())
                    .filter(|&c| c != 0 && !watched.contains(&c))
                {
                    watched.push(cid);
                }

                let life_res = scan_p115_life_events(
                    &self.db_pool,
                    &self.storage_pool,
                    acct_id,
                    &watched,
                    max_items,
                )
                .await?;
                notices.extend(life_res.notices);
                if life_res.fallback_to_dir_scan {
                    let fallback_cid = req
                        .remote_cid
                        .as_deref()
                        .or_else(|| explicit_lib.as_ref().and_then(|l| l.pending_cid.as_deref()))
                        .or(cloud_workspace.pending_cid.as_deref())
                        .and_then(|c| c.trim().parse::<u64>().ok())
                        .filter(|&c| c != 0);
                    if let Some(cid) = fallback_cid {
                        self.append_p115_dir_scan(
                            acct_id,
                            cid,
                            max_items,
                            cancel,
                            &mut notices,
                            &mut discovered_items,
                        )
                        .await?;
                    }
                } else {
                    discovered_items.extend(life_res.items);
                }
            }
            ScanSourceMode::P115Dir => {
                let acct_id = active_account_id
                    .ok_or_else(|| no_account("尚未配置或启用任何 115 存储账号".to_owned()))?;
                let raw_cid = req
                    .remote_cid
                    .as_deref()
                    .or_else(|| explicit_lib.as_ref().and_then(|l| l.pending_cid.as_deref()))
                    .or_else(|| {
                        explicit_lib
                            .as_ref()
                            .and_then(|l| l.target_root_cid.as_deref())
                    })
                    .or(cloud_workspace.pending_cid.as_deref())
                    .ok_or_else(|| {
                        MediaError::SafetyBlocked(
                            "请先指定非根目录的 115 目录 CID，或在「媒体库目录」设置默认 115 待整理目录"
                                .to_owned(),
                        )
                    })?;
                let cid = raw_cid.trim().parse::<u64>().map_err(|_| {
                    MediaError::SafetyBlocked(format!("115 目录 CID 格式无效：{raw_cid}"))
                })?;
                self.append_p115_dir_scan(
                    acct_id,
                    cid,
                    max_items,
                    cancel,
                    &mut notices,
                    &mut discovered_items,
                )
                .await?;
            }
            ScanSourceMode::P115Share => {
                let acct_id = active_account_id
                    .ok_or_else(|| no_account("尚未配置或启用任何 115 存储账号".to_owned()))?;
                let share = req.share.as_ref().ok_or_else(|| {
                    MediaError::SafetyBlocked("分享直连入库缺少分享信息".to_owned())
                })?;
                let share_res = scan_p115_share_with_cancel(
                    &self.db_pool,
                    &self.storage_pool,
                    acct_id,
                    share,
                    max_items,
                    share_cursor,
                    |msg| {
                        report_progress(TaskProgress {
                            done: 0,
                            total: 0,
                            current: Some(msg),
                        });
                    },
                    cancel,
                )
                .await?;
                share_continuation = share_res.share_continuation;
                if req.action_mode == OrganizeActionMode::DryRun && share_continuation.is_some() {
                    notices.push("分享包含更多内容，正式入库时会自动分批续扫".to_owned());
                }
                notices.extend(share_res.notices);
                discovered_items.extend(share_res.items);
            }
            ScanSourceMode::LocalDir => {
                let dir = req
                    .local_dir
                    .as_deref()
                    .or_else(|| explicit_lib.as_ref().map(|l| l.root_path.as_str()))
                    .unwrap_or(&storage_paths.local_media_dir);
                let local_res = self.scan_local(dir, max_items, cancel).await?;
                notices.extend(local_res.notices);
                discovered_items.extend(local_res.items);
            }
            ScanSourceMode::Library => {
                let lib = explicit_lib.as_ref().ok_or_else(|| {
                    MediaError::SafetyBlocked("按媒体库扫描时必须提供 library_id".to_owned())
                })?;
                let lib_acct = lib.storage_account_id.or(active_account_id);
                active_account_id = lib_acct;
                let cloud_cid_opt = lib
                    .pending_cid
                    .as_deref()
                    .or(lib.target_root_cid.as_deref())
                    .or_else(|| {
                        if lib_acct.is_some() && lib.delivery_mode != "hardlink" {
                            cloud_workspace.pending_cid.as_deref()
                        } else {
                            None
                        }
                    })
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                if let Some(cid_str) = cloud_cid_opt {
                    let acct_id = lib_acct.ok_or_else(|| {
                        no_account(format!(
                            "媒体库「{}」绑定了 115 目录但没有可用的 115 存储账号",
                            lib.name
                        ))
                    })?;
                    let cid = cid_str.parse::<u64>().map_err(|_| {
                        MediaError::SafetyBlocked(format!("媒体库 115 CID 无效：{cid_str}"))
                    })?;
                    self.append_p115_dir_scan(
                        acct_id,
                        cid,
                        max_items,
                        cancel,
                        &mut notices,
                        &mut discovered_items,
                    )
                    .await?;
                } else {
                    let local_res = self.scan_local(&lib.root_path, max_items, cancel).await?;
                    notices.extend(local_res.notices);
                    discovered_items.extend(local_res.items);
                }
            }
        }

        if let Some(work) = &req.work {
            for input in &mut discovered_items {
                input.transfer_anchor = Some(ExternalAnchor::Tmdb(work.tmdb_id));
            }
        }

        let protected_cids = if req.action_mode == OrganizeActionMode::Organize
            && let Some(acct_id) = active_account_id
            && discovered_items
                .iter()
                .any(|i| i.storage_account_id == Some(acct_id) && !i.is_share_link())
        {
            Some(ProtectedCidSet::build(&self.db_pool, &self.storage_pool, acct_id).await?)
        } else {
            None
        };

        let mut run = RunState {
            use_fast_upsert_cache: true,
            expected: self.expected_works().await,
            chosen_season: req.work.as_ref().and_then(|w| w.season),
            ..RunState::default()
        };
        let mut report = OrganizeBatchReport {
            discovered: discovered_items.len(),
            indexed: 0,
            needs_manual_fix: 0,
            duplicates: 0,
            skipped: 0,
            failed: 0,
            prewarm: PrewarmReport::default(),
            notices,
            items: Vec::with_capacity(discovered_items.len()),
            pending_probe_file_ids: Vec::new(),
            share_continuation,
            replaced_file_ids: Vec::new(),
        };
        let mut cleanup_results: Vec<PendingItemResult> = Vec::new();

        let total = discovered_items.len();
        'windows: for window in discovered_items.chunks(PREFETCH_WINDOW) {
            if stop_requested(cancel) {
                break;
            }
            let mut prepared = if window.len() >= 2 {
                self.prewarm_scan_window(
                    window,
                    &rules,
                    &presets,
                    &tmdb,
                    &storage_paths,
                    req.action_mode,
                    cancel,
                    &mut run,
                )
                .await
                .into_iter()
            } else {
                Vec::new().into_iter()
            };
            for input in window {
                let done = report.items.len();
                if stop_requested(cancel) {
                    break 'windows;
                }
                report_progress(TaskProgress {
                    done,
                    total,
                    current: Some(input.file_name.clone()),
                });
                let cleanup_key = input.storage_account_id.zip(
                    input
                        .parent_cid
                        .as_deref()
                        .and_then(|c| c.trim().parse::<u64>().ok()),
                );
                let outcome = self
                    .process_single_candidate_with_hint(
                        input,
                        req.action_mode,
                        explicit_lib.as_ref(),
                        &libraries,
                        &presets,
                        &rules,
                        &storage_paths,
                        &cloud_workspace,
                        &tmdb,
                        active_ai.as_ref(),
                        protected_cids.as_ref(),
                        &mut run,
                        req.work.as_ref().map(ChosenWork::kind_hint),
                        None,
                        prepared.next(),
                    )
                    .await;

                if let Some((account_id, parent_cid)) = cleanup_key {
                    cleanup_results.push(PendingItemResult {
                        account_id,
                        parent_cid,
                        organized: matches!(&outcome, Ok((item, _)) if item.status == "indexed"),
                    });
                }

                match outcome {
                    Ok((item_out, probe_id)) => {
                        match item_out.status.as_str() {
                            "indexed" | "dry_run" => report.indexed += 1,
                            "needs_manual_fix" => report.needs_manual_fix += 1,
                            "duplicate" => report.duplicates += 1,
                            "skipped_inferior" | "skipped_unsupported" | "filtered" => {
                                report.skipped += 1;
                            }
                            _ => report.failed += 1,
                        }
                        if let Some(fid) = probe_id {
                            report.pending_probe_file_ids.push(fid);
                        }
                        report.items.push(item_out);
                    }
                    Err(err) => {
                        report.failed += 1;
                        let mut audit = build_base_audit(input);
                        audit.action_taken = Some("failed_retry".to_owned());
                        report.items.push(
                            OrganizeItemOutcome::new(input, "failed_retry", err.to_string())
                                .with_audit(Some(audit)),
                        );
                    }
                }
            }
            run.still_shas.clear();
            run.l4_cache.clear();
        }

        report_progress(TaskProgress {
            done: report.items.len(),
            total,
            current: None,
        });
        report.prewarm = run.prewarm;
        report.replaced_file_ids = run.replaced;

        if req.action_mode == OrganizeActionMode::Organize && !stop_requested(cancel) {
            let pending_roots: HashSet<u64> = cloud_workspace
                .pending_cid
                .iter()
                .chain(libraries.iter().filter_map(|l| l.pending_cid.as_ref()))
                .filter_map(|c| c.trim().parse::<u64>().ok())
                .filter(|&c| c != 0)
                .collect();
            let cleanup_notices = cleanup_pending_folders(
                &self.storage_pool,
                protected_cids.as_ref(),
                &pending_roots,
                &cleanup_results,
            )
            .await;
            report.notices.extend(cleanup_notices);
        }

        if req.run_probe == Some(true) && req.action_mode != OrganizeActionMode::DryRun {
            for fid in &report.pending_probe_file_ids {
                if stop_requested(cancel) {
                    break;
                }
                self.probe_runner
                    .try_probe_and_update_best_effort(
                        &self.db_pool,
                        &self.storage_pool,
                        &self.local_fs,
                        *fid,
                    )
                    .await;
            }
        }

        if stop_requested(cancel) {
            report.share_continuation = None;
            report.notices.push(format!(
                "任务已手动停止（已处理 {}/{total} 项）",
                report.items.len()
            ));
        }
        Ok(report)
    }

    /// Binds a log row to a work given by `reference` (`TMDb`, `IMDb`, Bangumi or Douban id) and
    /// media kind (`movie` or `tv`), then executes ingest/organize.
    pub async fn reidentify_log(
        &self,
        log_id: Uuid,
        reference: ExternalAnchor,
        media_kind: &str,
    ) -> Result<OrganizeItemOutcome, MediaError> {
        let mut ctx = self.reidentify_context(false).await?;
        let log = self.existing_log(log_id).await?;
        Box::pin(self.reidentify_with(&mut ctx, log, Some((reference, media_kind)))).await
    }

    /// Re-runs recognition for many logs one by one (`FR-03` batch fix): with `target` every
    /// file is bound to that `TMDb` work, without it the normal L0-L5 recognition runs again
    /// (e.g. after adding custom recognition rules). A failing item never stops the rest.
    pub async fn reidentify_logs(
        &self,
        log_ids: &[Uuid],
        target: Option<(ExternalAnchor, &str)>,
        force_ai: bool,
        pending_only: bool,
        progress: &watch::Sender<TaskProgress>,
        cancel: Option<&AtomicBool>,
    ) -> Result<LogBatchReport, MediaError> {
        let mut ctx = self.reidentify_context(force_ai).await?;
        let mut report = LogBatchReport::new(log_ids.len());
        for (done, &log_id) in log_ids.iter().enumerate() {
            if stop_requested(cancel) {
                break;
            }
            let result = match self.existing_log(log_id).await {
                Ok(log) => {
                    report.start(progress, done, &log);
                    if pending_only && log.status != "needs_manual_fix" {
                        Ok("skipped_status_changed".to_owned())
                    } else {
                        Box::pin(self.reidentify_with(&mut ctx, log, target.clone()))
                            .await
                            .map(|outcome| outcome.status)
                    }
                }
                Err(err) => Err(err),
            };
            report.record(log_id, result);
        }
        report.finish(progress);
        Ok(report)
    }

    /// Rolls back many logs one by one; a failing item never stops the rest.
    pub async fn rollback_logs(
        &self,
        log_ids: &[Uuid],
        progress: &watch::Sender<TaskProgress>,
        cancel: Option<&AtomicBool>,
    ) -> LogBatchReport {
        let mut report = LogBatchReport::new(log_ids.len());
        for (done, &log_id) in log_ids.iter().enumerate() {
            if stop_requested(cancel) {
                break;
            }
            let result = match self.existing_log(log_id).await {
                Ok(log) => {
                    report.start(progress, done, &log);
                    self.rollback_log(log_id).await.map(|log| log.status)
                }
                Err(err) => Err(err),
            };
            report.record(log_id, result);
        }
        report.finish(progress);
        report
    }

    async fn append_p115_dir_scan(
        &self,
        acct_id: Uuid,
        cid: u64,
        max_items: usize,
        cancel: Option<&AtomicBool>,
        notices: &mut Vec<String>,
        items: &mut Vec<MediaCandidateInput>,
    ) -> Result<(), MediaError> {
        let dir_res = scan_p115_directory_with_cancel(
            &self.db_pool,
            &self.storage_pool,
            acct_id,
            cid,
            max_items,
            cancel,
        )
        .await?;
        notices.extend(dir_res.notices);
        items.extend(dir_res.items);
        Ok(())
    }

    async fn existing_log(&self, log_id: Uuid) -> Result<OrganizeLogRecord, MediaError> {
        OrganizeRepo::get(&self.db_pool, log_id)
            .await?
            .ok_or_else(|| MediaError::MetadataNotFound(format!("未找到整理日志 {log_id}")))
    }

    /// Checks local AI configuration without sending requests to the provider.
    pub async fn ensure_ai_ready(&self) -> Result<(), MediaError> {
        self.explicit_ai("尚未在系统设置中选定 AI 识别模型")
            .await
            .map(|_| ())
    }

    async fn explicit_ai(
        &self,
        missing_model_msg: &str,
    ) -> Result<(AiRecognitionConfig, OpenAiClient), MediaError> {
        let (client, mut cfg) = self.build_ai_client(None, None, None).await?;
        if cfg.model.trim().is_empty() {
            return Err(MediaError::AiNotConfigured(missing_model_msg.to_owned()));
        }
        cfg.enabled = true;
        Ok((cfg, client))
    }

    /// Loads what re-identifications share, once per request or batch.
    async fn reidentify_context(&self, force_ai: bool) -> Result<ReidentifyContext, MediaError> {
        let active_ai = if force_ai {
            Some(self.explicit_ai("尚未在系统设置中选定 AI 识别模型").await?)
        } else {
            self.load_active_ai_if_configured().await
        };
        Ok(ReidentifyContext {
            storage_paths: self.load_storage_paths().await?,
            presets: self.load_active_presets().await?,
            rules: RecognitionRuleRepo::list_enabled(&self.db_pool).await?,
            libraries: StorageAndLibraryRepo::list_libraries(&self.db_pool).await?,
            tmdb: self.build_tmdb_client().await?,
            active_ai,
            protected: HashMap::new(),
            run: RunState::default(),
        })
    }

    /// Re-identifies one log. A previous successful result is removed first (generated
    /// `.strm`/`.nfo`/artwork, the `media_files` row and any work left empty), and a file an
    /// earlier organize already moved is taken from where it is now, so the new result replaces
    /// the wrong one instead of colliding with it (`FR-03` AC).
    async fn reidentify_with(
        &self,
        ctx: &mut ReidentifyContext,
        log: OrganizeLogRecord,
        target: Option<(ExternalAnchor, &str)>,
    ) -> Result<OrganizeItemOutcome, MediaError> {
        let log_id = log.id;
        if log.status == DEDUPLICATED_STATUS {
            return Err(MediaError::SafetyBlocked(
                "该条目的源文件已在重复清理中移除，无法再操作".to_owned(),
            ));
        }

        let mut original_input = log.parse_snapshot.get("input").cloned();
        let mut patched_input: MediaCandidateInput = original_input
            .clone()
            .and_then(|v| serde_json::from_value(v).ok())
            .ok_or_else(|| {
                MediaError::SafetyBlocked(
                    "该整理日志缺少原始输入快照，请从目录重新扫描该文件".to_owned(),
                )
            })?;

        let origin = apply_current_location(&log, &mut patched_input);
        // Before anything is removed: without a node the new result cannot be stored.
        if let Some(stale) = patched_input.storage_node_id {
            let Some(node_id) = self.live_storage_node(&log, &patched_input, stale).await? else {
                let err = MediaError::SafetyBlocked(
                    "找不到该文件在 115 中的记录，请重新扫描它所在的目录，或重新入库对应的分享"
                        .to_owned(),
                );
                if log.status == "failed_retry" {
                    OrganizeRepo::mark_failed(&self.db_pool, log_id, &err.to_string()).await?;
                }
                return Err(err);
            };
            patched_input.storage_node_id = Some(node_id);
            if let Some(input) = original_input.as_mut().and_then(Value::as_object_mut) {
                input.insert("storage_node_id".to_owned(), json!(node_id));
            }
        }
        self.detach_log_result(&log).await?;

        let kind_override = match target {
            Some((reference, media_kind)) => {
                patched_input.transfer_anchor = Some(reference);
                match media_kind {
                    "movie" => Some(MediaKindHint::Movie),
                    "tv" | "anime" => Some(MediaKindHint::Series),
                    _ => None,
                }
            }
            None => None,
        };

        let result = self
            .run_reidentify(ctx, log_id, &patched_input, kind_override)
            .await;
        // The snapshot keeps the scan's own input: the manual anchor applies to this run only,
        // and the file's location is derived from the log each time.
        if let Some(input) = original_input {
            OrganizeRepo::set_snapshot_input(&self.db_pool, log_id, &input).await?;
        }
        match result {
            Ok(outcome) => {
                if let Some((parent, name)) = origin {
                    OrganizeRepo::restore_rollback_origin(&self.db_pool, log_id, &parent, &name)
                        .await?;
                }
                Ok(outcome)
            }
            Err(err) => {
                if let Err(db_err) =
                    OrganizeRepo::mark_failed(&self.db_pool, log_id, &err.to_string()).await
                {
                    tracing::warn!(error = %db_err, "failed to mark reidentify failure");
                }
                Err(err)
            }
        }
    }

    /// The `storage_nodes` row to store a re-identified file under, as the snapshot's `node_id`
    /// may be gone. A drive file gets its row back; a share file is looked up by content.
    async fn live_storage_node(
        &self,
        log: &OrganizeLogRecord,
        input: &MediaCandidateInput,
        node_id: Uuid,
    ) -> Result<Option<Uuid>, MediaError> {
        // Logs in other states point at another log's file.
        let own_file = log.media_file_id.filter(|_| log.status == "indexed");
        if let Some(id) =
            MediaRepo::current_storage_node_id(&self.db_pool, own_file, node_id).await?
        {
            return Ok(Some(id));
        }
        let Some(account_id) = input.storage_account_id else {
            return Ok(None);
        };
        let size_bytes = i64::try_from(input.size_bytes).unwrap_or(i64::MAX);
        if let Some(remote_id) = input.remote_id.as_deref() {
            let accounts = StorageAndLibraryRepo::list_storage_accounts(&self.db_pool).await?;
            if !accounts.iter().any(|a| a.id == account_id) {
                return Ok(None);
            }
            let node = MediaRepo::upsert_storage_node(
                &self.db_pool,
                UpsertStorageNodeParams {
                    account_id,
                    parent_node_id: None,
                    remote_id,
                    pickcode: input.pickcode.as_deref(),
                    sha1: input.sha1.as_deref(),
                    name: input.current_name.as_deref().unwrap_or(&input.file_name),
                    is_dir: false,
                    size_bytes,
                    remote_mtime: None,
                },
            )
            .await?;
            return Ok(Some(node.id));
        }
        let Some(sha1) = input.sha1.as_deref().filter(|s| !s.trim().is_empty()) else {
            return Ok(None);
        };
        Ok(
            MediaRepo::find_storage_node_by_content(&self.db_pool, account_id, sha1, size_bytes)
                .await?,
        )
    }

    /// Removes what an `indexed` log produced: its generated local files (unless another indexed
    /// log still lists them, such as a shared series poster), directories left empty, and its
    /// `media_files` row together with the episode/season/work it leaves empty. Logs in other
    /// states own nothing — a `duplicate` row points at another log's file — so they are skipped.
    pub(crate) async fn detach_log_result(
        &self,
        log: &OrganizeLogRecord,
    ) -> Result<(), MediaError> {
        if log.status != "indexed" {
            return Ok(());
        }
        let paths = extract_generated_local_paths(&log.rollback_payload);
        let shared = OrganizeRepo::paths_used_by_other_logs(&self.db_pool, log.id, &paths).await?;
        let targets: Vec<String> = paths
            .into_iter()
            .filter(|p| !shared.contains(p) && Path::new(p).exists())
            .collect();
        if !targets.is_empty() {
            let _ = self.local_fs.delete_items(&targets);
            prune_empty_media_dirs(&targets);
        }
        if let Some(file_id) = log.media_file_id {
            MediaRepo::delete_media_file_and_orphans(&self.db_pool, file_id).await?;
        }
        Ok(())
    }

    async fn run_reidentify(
        &self,
        ctx: &mut ReidentifyContext,
        log_id: Uuid,
        patched_input: &MediaCandidateInput,
        kind_override: Option<MediaKindHint>,
    ) -> Result<OrganizeItemOutcome, MediaError> {
        // Only a file in the drive can be moved, so only then are the account's protected
        // folders (a few rate-limited 115 reads) needed; they are resolved once per batch.
        let protected = match patched_input.storage_account_id {
            Some(acct_id) if !patched_input.is_share_link() => {
                let set = match ctx.protected.entry(acct_id) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => entry.insert(
                        ProtectedCidSet::build(&self.db_pool, &self.storage_pool, acct_id).await?,
                    ),
                };
                Some(&*set)
            }
            _ => None,
        };
        let (cloud_workspace, libraries) = self
            .scope_to_account(patched_input.storage_account_id, &ctx.libraries, None)
            .await?;

        let (mut outcome, maybe_probe_id) = self
            .process_single_candidate_with_hint(
                patched_input,
                OrganizeActionMode::Organize,
                None,
                &libraries,
                &ctx.presets,
                &ctx.rules,
                &ctx.storage_paths,
                &cloud_workspace,
                &ctx.tmdb,
                ctx.active_ai.as_ref(),
                protected,
                &mut ctx.run,
                kind_override,
                Some(log_id),
                None,
            )
            .await?;
        outcome.log_id = Some(log_id);

        // Share files are not probed, as at ingest: each probe costs a share download link.
        if let Some(fid) = maybe_probe_id
            && !patched_input.is_share_link()
        {
            self.probe_runner
                .try_probe_and_update_best_effort(
                    &self.db_pool,
                    &self.storage_pool,
                    &self.local_fs,
                    fid,
                )
                .await;
        }
        Ok(outcome)
    }

    /// Runs on-demand OpenAI-protocol analysis on an existing `organize_logs` entry without mutating files or DB.
    pub async fn analyze_log_with_ai(&self, log_id: Uuid) -> Result<AiLogSuggestion, MediaError> {
        let log = self.existing_log(log_id).await?;

        let tmdb = self.build_tmdb_client().await?;
        let (ai_cfg, ai_client) = self.explicit_ai("尚未在系统设置中选定 AI 识别模型").await?;

        let input = log
            .parse_snapshot
            .get("input")
            .cloned()
            .and_then(|v| serde_json::from_value::<MediaCandidateInput>(v).ok())
            .unwrap_or_else(|| reconstruct_input_from_source_path(&log.source_path));

        let rules = RecognitionRuleRepo::list_enabled(&self.db_pool).await?;
        let parsed = log
            .parse_snapshot
            .get("parsed")
            .cloned()
            .and_then(|v| serde_json::from_value::<ParsedMedia>(v).ok())
            .unwrap_or_else(|| {
                let rule_out = self
                    .rule_engine
                    .apply(&input.file_name, &rules)
                    .unwrap_or_else(|_| crate::recognize::RuleApplicationResult {
                        transformed_name: input.file_name.clone(),
                        excluded: false,
                        excluded_by: None,
                        episode_offset: 0,
                        offset_season_scope: None,
                        applied_rules: Vec::new(),
                    });
                parse_media_filename(
                    &rule_out.transformed_name,
                    input.parent_dir.as_deref(),
                    input.grandparent_dir.as_deref(),
                )
            });

        let mut initial_candidates: Vec<(CandidateMatch, f32)> = log
            .parse_snapshot
            .get("top_candidates")
            .cloned()
            .and_then(|v| serde_json::from_value::<Vec<(CandidateMatch, f32)>>(v).ok())
            .unwrap_or_default();

        if initial_candidates.is_empty() && !parsed.title.trim().is_empty() {
            let mut raw = Vec::new();
            let search_year = (!parsed.year_is_title_part)
                .then_some(parsed.year)
                .flatten();
            if let Ok(m) = tmdb.search_movie(&parsed.title, search_year).await {
                raw.extend(m);
            }
            if let Ok(t) = tmdb.search_tv(&parsed.title, search_year).await {
                raw.extend(t);
            }
            if !raw.is_empty() {
                match evaluate_candidates(&parsed, &raw) {
                    RecognitionDecision::NeedsManualFix { top_candidates, .. } => {
                        initial_candidates = top_candidates;
                    }
                    RecognitionDecision::Matched {
                        candidate, score, ..
                    } => {
                        initial_candidates.push((*candidate, score));
                    }
                }
            }
        }

        let outcome = self
            .run_ai_assisted_resolution(
                &input,
                &parsed,
                &tmdb,
                &initial_candidates,
                &ai_cfg,
                &ai_client,
            )
            .await;

        Ok(build_ai_log_suggestion(&parsed, ai_cfg.model, outcome))
    }

    /// Translates missing Simplified Chinese metadata (title, overview, tagline, cast, seasons,
    /// and episodes) for an already-indexed `media_items` entry using the configured `OpenAI` model.
    pub async fn translate_media_item_with_ai(
        &self,
        media_item_id: Uuid,
        force: bool,
    ) -> Result<AiTranslateMediaReport, MediaError> {
        let detail = MediaRepo::get_media_item_detail(&self.db_pool, media_item_id)
            .await?
            .ok_or_else(|| {
                MediaError::MetadataNotFound(format!("未找到媒体条目 {media_item_id}"))
            })?;

        let (ai_cfg, ai_client) = self
            .explicit_ai("尚未在系统设置中选定 AI 模型，请先保存设置或获取模型列表")
            .await?;

        let (mut primary_req, extra_episode_chunks) =
            build_existing_item_translation_plan(&detail, &ai_cfg, force);
        if primary_req.is_empty() && extra_episode_chunks.is_empty() {
            return Ok(AiTranslateMediaReport {
                media_item_id,
                model: ai_cfg.model,
                translated_title: false,
                translated_overview: false,
                translated_tagline: false,
                translated_cast_count: 0,
                translated_season_count: 0,
                translated_episode_count: 0,
                message: "当前影视条目已包含完整中文元数据（或对应字段已锁定），无需再次翻译"
                    .to_owned(),
            });
        }

        let primary_out = ai_client
            .translate_metadata_batch(&ai_cfg.model, &ai_cfg.reasoning_effort, &primary_req)
            .await?;

        let mut merged_episodes = primary_out.episodes.clone();
        for ep_chunk in extra_episode_chunks {
            let chunk_req = primary_req.episodes_only(ep_chunk);
            if let Ok(chunk_out) = ai_client
                .translate_metadata_batch(&ai_cfg.model, &ai_cfg.reasoning_effort, &chunk_req)
                .await
            {
                merged_episodes.extend(chunk_out.episodes);
            }
        }
        primary_req.episodes.clear();

        self.persist_translated_media_item(
            &detail,
            &primary_req,
            &primary_out,
            &merged_episodes,
            &ai_cfg.model,
        )
        .await
    }

    /// Fetches a work's `TMDb` metadata again and stores it the way an import does: fields
    /// fill in or update (locked fields and manually chosen images stay), images are
    /// downloaded again, and every episode already in the library gets its title, overview
    /// and still.
    #[allow(clippy::too_many_lines)]
    pub async fn refresh_metadata(
        &self,
        media_item_id: Uuid,
    ) -> Result<MetadataRefreshReport, MediaError> {
        let detail = MediaRepo::get_media_item_detail(&self.db_pool, media_item_id)
            .await?
            .ok_or_else(|| {
                MediaError::MetadataNotFound(format!("未找到媒体条目 {media_item_id}"))
            })?;
        let item = &detail.item;
        let tmdb_id = (item.media_source == "tmdb")
            .then(|| item.media_external_id.parse::<u64>().ok())
            .flatten()
            .ok_or_else(|| {
                MediaError::MetadataNotFound(format!("《{}》没有 TMDb 编号，无法刷新", item.title))
            })?;

        let tmdb = self.build_tmdb_client().await?;
        let mut details = fetch_tmdb_work(&tmdb, &item.media_kind, tmdb_id).await?;
        let cache_root = PathBuf::from(self.load_storage_paths().await?.cache_images_dir);
        let mut images = PrewarmReport::default();
        let shas = self
            .prewarm_work_images(&cache_root, &details, &mut images)
            .await;
        apply_logo_metadata(
            &mut details.metadata_json,
            details.logo_url.as_deref(),
            shas.logo.as_deref(),
        );

        let episodes = self
            .refreshed_episodes(&tmdb, tmdb_id, &detail, &cache_root, &mut images)
            .await?;

        let season_posters = self
            .refreshed_season_posters(&detail, &details, &cache_root, &mut images)
            .await;

        let (pinyin_initials, pinyin_full) = to_search_pinyin(&details.title);
        let mut tx = self
            .db_pool
            .begin()
            .await
            .map_err(meridian_db::DbError::from)?;
        let stored = MediaRepo::upsert_media_item_tx(
            &mut tx,
            UpsertMediaItemParams {
                library_id: item.library_id,
                media_kind: &details.media_kind,
                media_source: &details.media_source,
                media_external_id: &details.media_external_id,
                title: &details.title,
                original_title: details.original_title.as_deref(),
                release_year: details.release_year.and_then(|y| i16::try_from(y).ok()),
                content_rating: details.content_rating.as_deref(),
                overview: details.overview.as_deref(),
                poster_path: shas.poster.as_deref(),
                backdrop_path: shas.backdrop.as_deref(),
                origin_countries: &details.origin_countries,
                genre_ids: &details.genre_ids,
                pinyin_initials: &pinyin_initials,
                pinyin_full: &pinyin_full,
                rating_tmdb: details.rating_tmdb,
                imdb_id: details.imdb_id.as_deref(),
                douban_id: item.douban_id.as_deref(),
                bangumi_id: item.bangumi_id.as_deref(),
                metadata_json: &details.metadata_json,
            },
        )
        .await?;
        for season in &detail.seasons {
            let meta = details
                .seasons
                .iter()
                .find(|s| s.season_number == season.season_number);
            MediaRepo::upsert_season_tx(
                &mut tx,
                stored.id,
                season.season_number,
                meta.and_then(|s| s.name.as_deref()),
                meta.map_or(0, |s| s.episode_count),
                meta.and_then(|s| s.overview.as_deref()),
                season_posters
                    .get(&season.season_number)
                    .map(String::as_str),
            )
            .await?;
        }
        for (ep, meta, still) in &episodes {
            MediaRepo::upsert_episode_tx(
                &mut tx,
                stored.id,
                ep.season_id,
                ep.season_number,
                ep.episode_number,
                meta.name.as_deref(),
                parse_air_date(Some(meta)),
                meta.runtime_sec,
                meta.overview.as_deref(),
                still.as_deref(),
            )
            .await?;
        }
        tx.commit().await.map_err(meridian_db::DbError::from)?;

        Ok(MetadataRefreshReport {
            title: stored.title,
            has_poster: stored.poster_path.is_some(),
            has_backdrop: stored.backdrop_path.is_some(),
            episodes: episodes.len(),
            images,
        })
    }

    async fn refreshed_season_posters(
        &self,
        detail: &MediaItemDetail,
        details: &ScrapedMediaDetails,
        cache_root: &Path,
        images: &mut PrewarmReport,
    ) -> HashMap<i32, String> {
        let mut out = HashMap::new();
        for season in &detail.seasons {
            if let Some(url) = details
                .seasons
                .iter()
                .find(|s| s.season_number == season.season_number)
                .and_then(|s| s.poster_url.as_deref())
                && let Some(sha) = self.prewarm_season_poster(cache_root, url, images).await
            {
                out.insert(season.season_number, sha);
            }
        }
        out
    }

    /// `TMDb` metadata and a freshly downloaded still for every episode of `detail` that
    /// `TMDb` lists.
    async fn refreshed_episodes<'a>(
        &self,
        tmdb: &TmdbClient,
        tmdb_id: u64,
        detail: &'a MediaItemDetail,
        cache_root: &Path,
        images: &mut PrewarmReport,
    ) -> Result<Vec<(&'a MediaEpisodeRecord, ScrapedEpisode, Option<String>)>, MediaError> {
        let mut season_episodes: HashMap<i32, Vec<ScrapedEpisode>> = HashMap::new();
        for season in &detail.seasons {
            let listed = tmdb
                .tv_season_episodes(tmdb_id, season.season_number)
                .await?;
            season_episodes.insert(season.season_number, listed);
        }
        let mut episodes = Vec::new();
        for ep in &detail.episodes {
            let Some(meta) = season_episodes
                .get(&ep.season_number)
                .and_then(|list| list.iter().find(|m| m.episode_number == ep.episode_number))
            else {
                continue;
            };
            let still = match meta.still_url.as_deref() {
                Some(url) => self.prewarm_still(cache_root, url, images).await,
                None => None,
            };
            episodes.push((ep, meta.clone(), still));
        }
        Ok(episodes)
    }

    async fn persist_translated_media_item(
        &self,
        detail: &MediaItemDetail,
        primary_req: &MetadataTranslationRequest,
        primary_out: &MetadataTranslationOutput,
        translated_episodes: &[crate::scrape::ai_translate::TranslatedEpisodeItem],
        model: &str,
    ) -> Result<AiTranslateMediaReport, MediaError> {
        let new_title = primary_req
            .title
            .as_ref()
            .and_then(|_| clean_opt(primary_out.title.as_deref()));
        let new_overview = primary_req
            .overview
            .as_ref()
            .and_then(|_| clean_opt(primary_out.overview.as_deref()));
        let (pinyin_initials, pinyin_full) = new_title
            .as_deref()
            .map(to_search_pinyin)
            .map_or((None, None), |(i, f)| (Some(i), Some(f)));

        let mut next_meta_json = detail.item.metadata_json.clone();
        let (translated_tagline, translated_cast_count) = merge_translated_metadata_json(
            &mut next_meta_json,
            primary_req.tagline.is_some(),
            primary_out,
            &primary_req.cast,
        );

        let season_patches: Vec<AiSeasonTranslationPatch> = primary_out
            .seasons
            .iter()
            .filter_map(|s| {
                let t = clean_opt(s.title.as_deref());
                let o = clean_opt(s.overview.as_deref());
                (t.is_some() || o.is_some()).then_some(AiSeasonTranslationPatch {
                    season_number: s.season_number,
                    title: t,
                    overview: o,
                })
            })
            .collect();

        let episode_patches: Vec<AiEpisodeTranslationPatch> = translated_episodes
            .iter()
            .filter_map(|e| {
                let t = clean_opt(e.title.as_deref());
                let o = clean_opt(e.overview.as_deref());
                (t.is_some() || o.is_some()).then_some(AiEpisodeTranslationPatch {
                    season_number: e.season_number,
                    episode_number: e.episode_number,
                    title: t,
                    overview: o,
                })
            })
            .collect();

        let mut tx = self
            .db_pool
            .begin()
            .await
            .map_err(meridian_db::DbError::from)?;
        MediaRepo::apply_ai_translation_tx(
            &mut tx,
            &AiTranslationUpdateParams {
                media_item_id: detail.item.id,
                title: new_title.as_deref(),
                pinyin_initials: pinyin_initials.as_deref(),
                pinyin_full: pinyin_full.as_deref(),
                overview: new_overview.as_deref(),
                metadata_json: (translated_tagline || translated_cast_count > 0)
                    .then_some(&next_meta_json),
                seasons: &season_patches,
                episodes: &episode_patches,
            },
        )
        .await?;
        tx.commit().await.map_err(meridian_db::DbError::from)?;

        let translated_title = new_title.is_some();
        let translated_overview = new_overview.is_some();
        let translated_season_count = season_patches.len();
        let translated_episode_count = episode_patches.len();
        let msg = format_translation_summary(
            translated_title,
            translated_overview,
            translated_tagline,
            translated_cast_count,
            translated_season_count,
            translated_episode_count,
        );

        Ok(AiTranslateMediaReport {
            media_item_id: detail.item.id,
            model: model.to_owned(),
            translated_title,
            translated_overview,
            translated_tagline,
            translated_cast_count,
            translated_season_count,
            translated_episode_count,
            message: msg,
        })
    }

    /// Reverses a previous `organize_logs` entry: restores moved 115 files back to `source_parent_cid`/`source_name`,
    /// removes what the entry produced (see `detach_log_result`), and marks it `reverted`.
    pub async fn rollback_log(&self, log_id: Uuid) -> Result<OrganizeLogRecord, MediaError> {
        let log = self.existing_log(log_id).await?;
        if log.status == "reverted" {
            return Ok(log);
        }
        if log.status == DEDUPLICATED_STATUS {
            return Err(MediaError::SafetyBlocked(
                "该条目的源文件已在重复清理中移除，无法再操作".to_owned(),
            ));
        }

        let payload = &log.rollback_payload;
        if let Some(acct_str) = payload.get("account_id").and_then(Value::as_str)
            && let Ok(account_id) = Uuid::parse_str(acct_str)
            && let Some(remote_id) = payload
                .get("remote_id")
                .and_then(Value::as_str)
                .or(log.target_remote_id.as_deref())
                .or(log.source_remote_id.as_deref())
            && let Some(source_parent_cid) = payload
                .get("source_parent_cid")
                .and_then(Value::as_str)
                .or(log.source_parent_cid.as_deref())
            && let Some(source_name) = payload.get("source_name").and_then(Value::as_str)
            && matches!(
                log.action_taken.as_deref(),
                Some("move_and_rename" | "moved_to_unrecognized")
            )
        {
            let target_parent = payload
                .get("target_parent_cid")
                .and_then(Value::as_str)
                .or(log.target_parent_cid.as_deref());
            if target_parent != Some(source_parent_cid) {
                self.p115_fs
                    .move_items(account_id, &[remote_id.to_owned()], source_parent_cid)
                    .await?;
            }
            let target_name = payload.get("target_name").and_then(Value::as_str);
            if target_name != Some(source_name) {
                self.p115_fs
                    .rename(account_id, remote_id, source_name)
                    .await?;
            }
        }

        self.detach_log_result(&log).await?;

        let updated = OrganizeRepo::mark_reverted(&self.db_pool, log_id)
            .await?
            .ok_or_else(|| MediaError::MetadataNotFound(format!("未找到整理日志 {log_id}")))?;
        Ok(updated)
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn process_single_candidate_with_hint(
        &self,
        input: &MediaCandidateInput,
        action_mode: OrganizeActionMode,
        explicit_lib: Option<&LibraryRecord>,
        libraries: &[LibraryRecord],
        presets: &ActivePresets,
        rules: &[meridian_db::RecognitionRuleRecord],
        storage_paths: &StoragePathsConfig,
        cloud_workspace: &CloudWorkspaceConfig,
        tmdb: &TmdbClient,
        active_ai: Option<&(AiRecognitionConfig, OpenAiClient)>,
        protected_cids: Option<&ProtectedCidSet>,
        run: &mut RunState,
        kind_override: Option<MediaKindHint>,
        existing_log_id: Option<Uuid>,
        prepared: Option<PreparedRecognition>,
    ) -> Result<(OrganizeItemOutcome, Option<Uuid>), MediaError> {
        let PreparedRecognition {
            l0,
            rules: prepared_rules,
        } = prepared.unwrap_or_else(|| self.prepare_recognition(input, rules, presets));

        let l0_audit = build_base_audit(input);
        let anchors = match l0 {
            L0FilterOutcome::SkippedUnsupported { reason } => {
                let mut audit = l0_audit;
                audit.action_taken = Some("skipped_unsupported".to_owned());
                if action_mode != OrganizeActionMode::DryRun && existing_log_id.is_none() {
                    let snap = json!({ "input": input, "stage": "L0", "audit": audit });
                    let _ = OrganizeRepo::create(
                        &self.db_pool,
                        NewOrganizeLogParams {
                            share_storage_node_id: share_storage_node(input),
                            source_path: &input.full_path,
                            target_path: None,
                            media_item_id: None,
                            media_file_id: None,
                            status: "skipped_unsupported",
                            error_message: Some(&reason),
                            parse_snapshot: &snap,
                            source_parent_cid: input.parent_cid.as_deref(),
                            source_remote_id: input.remote_id.as_deref(),
                            target_parent_cid: None,
                            target_remote_id: None,
                            action_taken: Some("skipped"),
                            rollback_payload: &json!({}),
                        },
                    )
                    .await;
                }
                return Ok((
                    OrganizeItemOutcome::new(input, "skipped_unsupported", reason)
                        .with_log(existing_log_id)
                        .with_audit(Some(audit)),
                    None,
                ));
            }
            L0FilterOutcome::Filtered { reason } => {
                let mut audit = l0_audit;
                audit.action_taken = Some("filtered".to_owned());
                return Ok((
                    OrganizeItemOutcome::new(input, "filtered", reason)
                        .with_log(existing_log_id)
                        .with_audit(Some(audit)),
                    None,
                ));
            }
            L0FilterOutcome::Accept { anchors } => anchors,
        };

        let (rule_out, parsed_washing) = prepared_rules
            .ok_or_else(|| MediaError::SafetyBlocked("缺少规则解析结果".to_owned()))??;
        if rule_out.excluded {
            let mut audit = build_base_audit(input);
            audit.applied_rules = rule_out.applied_rules;
            audit.action_taken = Some("filtered".to_owned());
            return Ok((
                OrganizeItemOutcome::new(
                    input,
                    "filtered",
                    format!(
                        "命中自定义排除规则：{}",
                        rule_out.excluded_by.unwrap_or_default()
                    ),
                )
                .with_log(existing_log_id)
                .with_audit(Some(audit)),
                None,
            ));
        }

        let (mut parsed, washing) = parsed_washing
            .ok_or_else(|| MediaError::SafetyBlocked("缺少媒体解析结果".to_owned()))?;
        parsed.anchors = anchors;
        parsed.applied_rules = rule_out.applied_rules;
        if let Some(over) = kind_override {
            parsed.kind_hint = over;
        }

        if washing.excluded {
            let mut audit = audit_with_parsed(input, &parsed, 0);
            audit.action_taken = Some("skipped_inferior".to_owned());
            return Ok((
                OrganizeItemOutcome::new(
                    input,
                    "skipped_inferior",
                    washing
                        .excluded_reason
                        .unwrap_or_else(|| "命中排除词".to_owned()),
                )
                .with_title(parsed.title)
                .with_score(0)
                .with_log(existing_log_id)
                .with_audit(Some(audit)),
                None,
            ));
        }

        // L1 Shortcut: SHA-1 memory -> explicit TMDb anchor -> IMDb lookup -> L4 search & score (+ AI fallback)
        // A file being identified again gets everything anew.
        let first_time = existing_log_id.is_none();
        let expected = StoredSlot::expected(&parsed, rule_out.episode_offset, &run.expected)
            .filter(|s| first_time && explicit_lib.is_none_or(|l| l.id == s.item.library_id));
        let details = match &expected {
            Some(slot) => Ok(ResolvedWork::matched(slot.details(), "洗版沿用库内作品")),
            None => {
                self.resolve_tmdb_details(input, &parsed, tmdb, active_ai, run)
                    .await
            }
        };
        let (mut details, match_route, ai_season_override, ai_episode_override, ai_reason) =
            match details {
                Ok(ResolvedWork::Matched {
                    details,
                    match_route,
                    season_override,
                    episode_override,
                    ai_reason,
                }) => (
                    details,
                    match_route,
                    season_override,
                    episode_override,
                    ai_reason,
                ),
                Ok(ResolvedWork::NeedsManualFix { reason, candidates }) => {
                    let audit = audit_with_parsed(input, &parsed, washing.score);
                    let mut snap = json!({
                        "input": input,
                        "parsed": parsed,
                        "top_candidates": candidates,
                        "audit": audit,
                    });
                    let (log_id, moved_target, saved_audit) = self
                        .finalize_manual_fix(
                            existing_log_id,
                            action_mode,
                            explicit_lib,
                            cloud_workspace,
                            input,
                            &reason,
                            &mut snap,
                        )
                        .await?;
                    return Ok((
                        OrganizeItemOutcome::new(input, "needs_manual_fix", reason)
                            .with_title(parsed.title)
                            .with_target(moved_target)
                            .with_score(washing.score)
                            .with_log(log_id)
                            .with_audit(saved_audit),
                        None,
                    ));
                }
                Err(err) => return Err(err),
            };

        let is_series = details.media_kind != "movie";
        let raw_ep = parsed
            .episodes
            .first()
            .copied()
            .or(ai_episode_override)
            .unwrap_or(1);
        // Episodes numbered across seasons go beyond the chosen one and are aligned as usual.
        let chosen_season = run.chosen_season.filter(|season| {
            details
                .seasons
                .iter()
                .any(|s| s.season_number == *season && s.episode_count >= raw_ep)
        });
        let effective_parsed_season = parsed.season.or(ai_season_override).or(chosen_season);
        let mut season_rule_override = None;
        let (aligned_season, aligned_episode) = if let Some(slot) = &expected {
            slot.slot()
        } else if is_series {
            let layout = season_layout(&details);
            let folder_restarts_from_one = folder_restarts_from_one(input, effective_parsed_season);
            let mut slot = align_season_layout_with_context(
                effective_parsed_season,
                raw_ep,
                rule_out.episode_offset,
                rule_out.offset_season_scope,
                &layout,
                details.is_returning,
                folder_restarts_from_one,
            );
            if let SeasonEpisodeSlot::BeyondEpisodeCount {
                requested_season,
                requested_episode,
                ..
            } = slot
                && rule_out.episode_offset == 0
                && requested_season > 0
                && requested_episode > 0
                && let Some((canonical, rule)) = resolve_season_fallback(
                    tmdb,
                    &details,
                    input,
                    (requested_season, requested_episode),
                    &layout,
                    active_ai,
                    &mut run.episode_group_cache,
                )
                .await
            {
                slot = SeasonEpisodeSlot::Mapped {
                    season: canonical.0,
                    episode: canonical.1,
                };
                season_rule_override = Some(rule);
            }
            match slot {
                SeasonEpisodeSlot::Mapped { season, episode } => (Some(season), Some(episode)),
                SeasonEpisodeSlot::BeyondEpisodeCount {
                    requested_season,
                    requested_episode,
                    max_episode_count,
                } => {
                    let msg = format!(
                        "L5 季对齐保护：请求 S{requested_season:02}E{requested_episode:02} 超出该季总集数 {max_episode_count}，已转为人工确认"
                    );
                    let (season_ep_count, total_seasons, total_episodes, series_status) =
                        summarize_series_totals(&details, Some(requested_season));
                    let mut audit = audit_with_parsed(input, &parsed, washing.score);
                    audit.media_source = Some(details.media_source.clone());
                    audit.tmdb_id = Some(details.tmdb_id);
                    audit.imdb_id.clone_from(&details.imdb_id);
                    audit.match_route = Some(match_route.clone());
                    audit.title = Some(details.title.clone());
                    audit.original_title.clone_from(&details.original_title);
                    audit.release_year = details.release_year;
                    audit.media_kind = Some(details.media_kind.clone());
                    audit.rating_tmdb = details.rating_tmdb;
                    audit.season_number = Some(requested_season);
                    audit.episode_number = Some(requested_episode);
                    audit.season_rule = Some(format!(
                        "L5 季对齐越界拦截：请求 S{requested_season:02}E{requested_episode:02} 超出该季总集数 {max_episode_count}"
                    ));
                    audit.season_episode_count = season_ep_count.or(Some(max_episode_count));
                    audit.total_seasons = total_seasons;
                    audit.total_episodes = total_episodes;
                    audit.series_status = series_status;

                    let mut snap = json!({
                        "input": input,
                        "parsed": parsed,
                        "matched_tmdb_id": details.tmdb_id,
                        "audit": audit,
                    });
                    let (log_id, moved_target, saved_audit) = self
                        .finalize_manual_fix(
                            existing_log_id,
                            action_mode,
                            explicit_lib,
                            cloud_workspace,
                            input,
                            &msg,
                            &mut snap,
                        )
                        .await?;
                    return Ok((
                        OrganizeItemOutcome::new(input, "needs_manual_fix", msg)
                            .with_work(&details)
                            .with_target(moved_target)
                            .with_score(washing.score)
                            .with_log(log_id)
                            .with_audit(saved_audit),
                        None,
                    ));
                }
            }
        } else {
            (None, None)
        };

        let classify_subdir = evaluate_classify_subdir(
            &presets.classify,
            &details.media_kind,
            &details.genre_ids,
            &details.origin_countries,
        );
        let target_lib = explicit_lib
            .or_else(|| {
                let library_id = expected.as_ref()?.item.library_id;
                libraries.iter().find(|l| l.id == library_id)
            })
            .or_else(|| select_target_library(libraries, &classify_subdir, &details.media_kind))
            .ok_or_else(|| {
                MediaError::SafetyBlocked(
                    "系统中没有任何已配置的媒体库，请先创建或同步媒体库".to_owned(),
                )
            })?;

        // Another version of what is already there keeps the metadata it has.
        let stored = match expected {
            Some(slot) => Some(slot),
            None if first_time => {
                self.stored_slot(
                    target_lib.id,
                    &details,
                    aligned_season.zip(aligned_episode),
                    run,
                )
                .await?
            }
            None => None,
        };
        if let Some(slot) = &stored {
            *details = slot.details();
        }

        let mut season_episodes = if is_series && stored.is_none() {
            if let Some(s_num) = aligned_season {
                tmdb.tv_season_episodes(details.tmdb_id, s_num)
                    .await
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        if let Some((ai_cfg, ai_client)) = active_ai
            && ai_cfg.auto_translate_metadata
            && stored.is_none()
        {
            let key = (details.media_kind.clone(), details.tmdb_id, aligned_season);
            let translated = match run.translated.entry(key) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let mut work = details.clone();
                    let mut episodes = std::mem::take(&mut season_episodes);
                    if let Err(err) =
                        translate_work_if_needed(ai_client, ai_cfg, &mut work, &mut episodes).await
                    {
                        tracing::warn!(tmdb_id = work.tmdb_id, error = %err, "metadata translation failed");
                    }
                    entry.insert(TranslatedSeason { work, episodes })
                }
            };
            details.clone_from(&translated.work);
            season_episodes.clone_from(&translated.episodes);
        }
        let episode_meta = match &stored {
            Some(slot) => slot.episode_meta(),
            None => aligned_episode.and_then(|e_num| {
                season_episodes
                    .iter()
                    .find(|ep| ep.episode_number == e_num)
                    .cloned()
            }),
        };

        let naming_context = NamingContext {
            title: details.title.clone(),
            year: details.release_year,
            tmdb_id: details.tmdb_id,
            season: aligned_season,
            episode: aligned_episode,
            episode_title: episode_meta.as_ref().and_then(|e| e.name.clone()),
            resolution: parsed.spec_tags.resolution.clone(),
            source: parsed.spec_tags.source.clone(),
            dynamic_range: parsed.spec_tags.dynamic_range.clone(),
            video_codec: parsed.spec_tags.video_codec.clone(),
            audio_codec: parsed.spec_tags.audio_codec.clone(),
            subtitle_tag: parsed.spec_tags.subtitle_tag.clone(),
            edition: parsed.spec_tags.edition.clone(),
            release_group: parsed.spec_tags.release_group.clone(),
        };
        let rendered = presets.naming.render(is_series, &naming_context)?;
        let video_ext = input.file_name.rsplit_once('.').map_or("mkv", |(_, e)| e);
        let rendered = if let Some(hooks) = self.plugin_hooks.get() {
            let mut context = json!(naming_context);
            context["kind"] = json!(details.media_kind);
            context["extension"] = json!(video_ext);
            hooks
                .suggest_relative_path(&context)
                .await
                .and_then(|path| parse_suggested_relative_path(&path, video_ext))
                .unwrap_or(rendered)
        } else {
            rendered
        };
        let target_filename = format!("{}.{}", rendered.file_stem, video_ext);
        let classify_segments: Vec<String> = classify_subdir
            .split('/')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();

        let lib_override_cid = target_lib
            .target_root_cid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let global_target_cid = cloud_workspace
            .library_root_cid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let effective_target_cid = lib_override_cid.or(global_target_cid);
        let use_classify_subdir = lib_override_cid.is_none();

        let (season_episode_count, total_seasons, total_episodes, series_status) =
            summarize_series_totals(&details, aligned_season);
        let season_rule = season_rule_override.unwrap_or_else(|| {
            describe_season_rule(
                is_series,
                effective_parsed_season,
                raw_ep,
                aligned_season,
                aligned_episode,
                rule_out.episode_offset,
                rule_out.offset_season_scope,
                details.seasons.iter().any(|s| s.season_number > 0),
            )
        });
        let mut base_audit = build_base_audit(input);
        base_audit.media_source = Some(details.media_source.clone());
        base_audit.tmdb_id = Some(details.tmdb_id);
        base_audit.imdb_id.clone_from(&details.imdb_id);
        base_audit.match_route = Some(match_route.clone());
        base_audit.title = Some(details.title.clone());
        base_audit
            .original_title
            .clone_from(&details.original_title);
        base_audit.release_year = details.release_year;
        base_audit.media_kind = Some(details.media_kind.clone());
        base_audit.rating_tmdb = details.rating_tmdb;
        base_audit.library_name = Some(target_lib.name.clone());
        base_audit.classify_subdir = Some(classify_subdir.clone());
        base_audit.season_number = aligned_season;
        base_audit.episode_number = aligned_episode;
        base_audit.episode_title = episode_meta.as_ref().and_then(|e| e.name.clone());
        base_audit.season_rule = Some(season_rule);
        base_audit.season_episode_count = season_episode_count;
        base_audit.total_seasons = total_seasons;
        base_audit.total_episodes = total_episodes;
        base_audit.series_status = series_status;
        base_audit.washing_score = Some(washing.score);
        base_audit.spec_tags = Some(parsed.spec_tags.clone());
        base_audit.applied_rules = parsed.applied_rules.clone();

        if action_mode == OrganizeActionMode::DryRun {
            let preview_target = if input.storage_account_id.is_some()
                && target_lib.cloud_action == "move_and_rename"
            {
                let cloud_root_label = if let Some(cid_str) = lib_override_cid {
                    format!("云端目录#{cid_str}")
                } else {
                    cloud_workspace
                        .library_root_path
                        .as_deref()
                        .unwrap_or("115 默认媒体库根目录 (未绑定)")
                        .to_owned()
                };
                if use_classify_subdir {
                    format!(
                        "{cloud_root_label}/{classify_subdir}/{}.{video_ext}",
                        rendered.relative_path
                    )
                } else {
                    format!("{cloud_root_label}/{}.{video_ext}", rendered.relative_path)
                }
            } else {
                format!(
                    "{}/{}.{video_ext}",
                    target_lib.root_path.trim_end_matches('/'),
                    rendered.relative_path
                )
            };
            let (target_dir, target_file) = split_dir_and_file(&preview_target);
            let mut audit = base_audit;
            audit.target_dir = Some(target_dir);
            audit.target_file_name = Some(target_file);
            audit.action_taken = Some("dry_run".to_owned());
            return Ok((
                OrganizeItemOutcome::new(
                    input,
                    "dry_run",
                    format!("模拟命中「{classify_subdir}」（未修改网盘或数据库）"),
                )
                .with_work(&details)
                .with_target(Some(preview_target))
                .with_score(washing.score)
                .with_audit(Some(audit)),
                None,
            ));
        }

        // Prewarm deduplicated images into HDD `cache_images_dir`
        let cache_root = Path::new(&storage_paths.cache_images_dir);
        let work_key = (
            details.media_source.clone(),
            details.media_external_id.clone(),
        );
        let (poster_sha, backdrop_sha, season_poster_sha, still_sha) = if let Some(slot) = &stored {
            let item = &slot.item;
            (
                item.poster_path.clone(),
                item.backdrop_path.clone(),
                None,
                None,
            )
        } else {
            let work_shas = if let Some(shas) = run.prewarmed_works.get(&work_key) {
                shas.clone()
            } else {
                let shas = self
                    .prewarm_work_images(cache_root, &details, &mut run.prewarm)
                    .await;
                run.prewarmed_works.insert(work_key.clone(), shas.clone());
                shas
            };
            apply_logo_metadata(
                &mut details.metadata_json,
                details.logo_url.as_deref(),
                work_shas.logo.as_deref(),
            );
            let poster_sha = work_shas.poster;
            let backdrop_sha = work_shas.backdrop;
            let season_poster_sha = if is_series && let Some(s_num) = aligned_season {
                match details
                    .seasons
                    .iter()
                    .find(|s| s.season_number == s_num)
                    .and_then(|s| s.poster_url.as_deref())
                {
                    Some(url) => {
                        if let Some(sha) = run.season_poster_shas.get(url) {
                            Some(sha.clone())
                        } else {
                            let sha = self
                                .prewarm_season_poster(cache_root, url, &mut run.prewarm)
                                .await;
                            if let Some(ref s) = sha {
                                run.season_poster_shas.insert(url.to_owned(), s.clone());
                            }
                            sha
                        }
                    }
                    None => None,
                }
            } else {
                None
            };
            let still_sha = match episode_meta.as_ref().and_then(|ep| ep.still_url.as_deref()) {
                Some(url) => match run.still_shas.get(url) {
                    Some(sha) => Some(sha.clone()),
                    None => self.prewarm_still(cache_root, url, &mut run.prewarm).await,
                },
                None => None,
            };
            (poster_sha, backdrop_sha, season_poster_sha, still_sha)
        };

        // Execute PG advisory-lock serialized DB upsert + washing collision check FIRST
        let lock_key = format!(
            "{}:{}:{}",
            details.media_source,
            details.media_external_id,
            aligned_season.map_or_else(|| "m".to_owned(), |s| s.to_string())
        );
        let (pinyin_initials, pinyin_full) = to_search_pinyin(&details.title);
        let spec_json = serde_json::to_value(&parsed.spec_tags).unwrap_or_else(|_| json!({}));
        let companion_json =
            serde_json::to_value(&input.companion_subtitles).unwrap_or_else(|_| json!([]));

        // Unified identity (`FR-03`): Douban / Bangumi ids from anchors, else a Bangumi link for anime.
        let douban_id = parsed.anchors.iter().find_map(|a| match a {
            ExternalAnchor::Douban(id) => Some(id.clone()),
            _ => None,
        });
        let bangumi_id = match parsed.anchors.iter().find_map(|a| match a {
            ExternalAnchor::Bangumi(id) => Some(*id),
            _ => None,
        }) {
            Some(id) => Some(id),
            None if stored.is_some() => None,
            None => match run.bangumi_links.entry(work_key) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => *entry.insert(self.link_bangumi(&details).await),
            },
        }
        .map(|id| id.to_string());

        if let Some(hooks) = self.plugin_hooks.get()
            && stored.is_none()
        {
            let key = (
                details.media_kind.clone(),
                details.media_external_id.clone(),
            );
            let extra = match run.plugin_metadata.entry(key) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(
                    hooks
                        .enrich_metadata(
                            &details.media_kind,
                            &details.title,
                            details.release_year,
                            details.tmdb_id,
                        )
                        .await,
                ),
            };
            if let Some(Value::Object(extra)) = extra
                && !extra.is_empty()
                && let Some(meta) = details.metadata_json.as_object_mut()
            {
                meta.insert("plugin_metadata".into(), Value::Object(extra.clone()));
            }
        }

        let mut tx = self
            .db_pool
            .begin()
            .await
            .map_err(meridian_db::DbError::from)?;
        MediaRepo::acquire_work_advisory_lock_tx(&mut tx, &lock_key).await?;

        // Explicit anchors and translation can contribute fields unique to this episode.
        let cache_upserts = run.use_fast_upsert_cache
            && parsed.anchors.is_empty()
            && active_ai.is_none_or(|(cfg, _)| !cfg.auto_translate_metadata);
        let item_key = (
            target_lib.id,
            details.media_source.clone(),
            details.media_external_id.clone(),
        );
        let item_id = if let Some(slot) = &stored {
            slot.item.id
        } else if let Some(id) = cache_upserts
            .then(|| run.upserted_works.get(&item_key))
            .flatten()
        {
            *id
        } else {
            MediaRepo::upsert_media_item_tx(
                &mut tx,
                UpsertMediaItemParams {
                    library_id: target_lib.id,
                    media_kind: &details.media_kind,
                    media_source: &details.media_source,
                    media_external_id: &details.media_external_id,
                    title: &details.title,
                    original_title: details.original_title.as_deref(),
                    release_year: details.release_year.and_then(|y| i16::try_from(y).ok()),
                    content_rating: details.content_rating.as_deref(),
                    overview: details.overview.as_deref(),
                    poster_path: poster_sha.as_deref(),
                    backdrop_path: backdrop_sha.as_deref(),
                    origin_countries: &details.origin_countries,
                    genre_ids: &details.genre_ids,
                    pinyin_initials: &pinyin_initials,
                    pinyin_full: &pinyin_full,
                    rating_tmdb: details.rating_tmdb,
                    imdb_id: details.imdb_id.as_deref(),
                    douban_id: douban_id.as_deref(),
                    bangumi_id: bangumi_id.as_deref(),
                    metadata_json: &details.metadata_json,
                },
            )
            .await?
            .id
        };
        let mut episode_id = None;
        let mut committed_season = None;
        if let Some(slot) = &stored {
            episode_id = slot.episode.as_ref().map(|e| e.id);
        } else if is_series && let Some(s_num) = aligned_season {
            let season_key = (item_id, s_num);
            let season_id = if let Some(id) = cache_upserts
                .then(|| run.upserted_seasons.get(&season_key))
                .flatten()
            {
                *id
            } else {
                let s_meta = details.seasons.iter().find(|s| s.season_number == s_num);
                MediaRepo::upsert_season_tx(
                    &mut tx,
                    item_id,
                    s_num,
                    s_meta.and_then(|s| s.name.as_deref()),
                    s_meta.map_or(0, |s| s.episode_count),
                    s_meta.and_then(|s| s.overview.as_deref()),
                    season_poster_sha.as_deref(),
                )
                .await?
                .id
            };
            committed_season = Some((season_key, season_id));
            if let Some(e_num) = aligned_episode {
                let air_date = parse_air_date(episode_meta.as_ref());
                let ep_rec = MediaRepo::upsert_episode_tx(
                    &mut tx,
                    item_id,
                    season_id,
                    s_num,
                    e_num,
                    episode_meta.as_ref().and_then(|e| e.name.as_deref()),
                    air_date,
                    episode_meta.as_ref().and_then(|e| e.runtime_sec),
                    episode_meta.as_ref().and_then(|e| e.overview.as_deref()),
                    still_sha.as_deref(),
                )
                .await?;
                episode_id = Some(ep_rec.id);
            }
        }

        let current_files =
            MediaRepo::find_current_files_for_slot_tx(&mut tx, item_id, episode_id, "default")
                .await?;
        for existing in &current_files {
            if lost_its_drive_file(existing, input)
                && let Some(node_id) = input.storage_node_id
            {
                MediaRepo::relink_media_file_tx(&mut tx, existing.id, node_id, &input.full_path)
                    .await?;
                tx.commit().await.map_err(meridian_db::DbError::from)?;
                let message = "已重新关联网盘里的文件";
                if existing_log_id.is_some() {
                    return self
                        .record_skipped_existing(
                            existing_log_id,
                            input,
                            &parsed,
                            &details,
                            existing.washing_score,
                            base_audit,
                            item_id,
                            existing.id,
                            &existing.local_or_strm_path,
                            "indexed",
                            None,
                            message,
                        )
                        .await;
                }
                // Nothing new came in: a log entry would announce it as an arrival.
                return Ok((
                    OrganizeItemOutcome::new(input, "indexed", message)
                        .with_work(&details)
                        .with_target(Some(existing.local_or_strm_path.clone()))
                        .with_score(existing.washing_score)
                        .with_media_refs(item_id, existing.id)
                        .with_audit(Some(base_audit)),
                    None,
                ));
            }
            if let (Some(cand_sha), Some(ex_sha)) =
                (input.sha1.as_deref(), existing.sha1.as_deref())
                && cand_sha.eq_ignore_ascii_case(ex_sha)
            {
                tx.rollback().await.map_err(meridian_db::DbError::from)?;
                self.refresh_sidecars(existing, input).await?;
                return self
                    .record_skipped_existing(
                        existing_log_id,
                        input,
                        &parsed,
                        &details,
                        washing.score,
                        base_audit,
                        item_id,
                        existing.id,
                        &existing.local_or_strm_path,
                        "duplicate",
                        Some("库内已存在相同 SHA-1 媒体文件"),
                        "命中同 SHA-1 去重，保留已有版本",
                    )
                    .await;
            }
            if !decide_upgrade(
                &washing,
                Some((existing.washing_score, existing.manual_locked)),
            )
            .admits()
            {
                tx.rollback().await.map_err(meridian_db::DbError::from)?;
                self.refresh_sidecars(existing, input).await?;
                let msg = format!(
                    "现有版本评分 {} 占优或已达止洗线（候选得分 {}），跳过替换",
                    existing.washing_score, washing.score
                );
                return self
                    .record_skipped_existing(
                        existing_log_id,
                        input,
                        &parsed,
                        &details,
                        washing.score,
                        base_audit,
                        item_id,
                        existing.id,
                        &existing.local_or_strm_path,
                        "skipped_inferior",
                        Some(&msg),
                        &msg,
                    )
                    .await;
            }
        }

        // Physical cloud/local execution + optional `.strm`/`.nfo`/subtitle projection
        let mut rollback_payload = json!({});
        let mut action_taken = "index_only".to_owned();
        let mut target_parent_cid: Option<String> = None;
        let mut target_remote_id = input.remote_id.clone();
        let mut effective_display_target = input.full_path.clone();

        if action_mode == OrganizeActionMode::Organize {
            if let (Some(acct_id), Some(remote_id), Some(src_parent_cid)) = (
                input.storage_account_id,
                input.remote_id.as_deref(),
                input.parent_cid.as_deref(),
            ) && target_lib.cloud_action == "move_and_rename"
            {
                let Some(base_cid_str) = effective_target_cid else {
                    let account =
                        StorageAndLibraryRepo::get_storage_account(&self.db_pool, acct_id).await?;
                    return Err(MediaError::NoTargetFolder(format!(
                        "「{}」还没有设置默认目录，不知道该把文件整理到哪里。请在「媒体库目录 → 默认目录」里把工作账号切到它，再选择「媒体库」文件夹",
                        account.map_or_else(|| "网盘".to_owned(), |a| a.display_name)
                    )));
                };
                let base_cid = base_cid_str.trim().parse::<u64>().map_err(|_| {
                    MediaError::SafetyBlocked(format!("无效的目标根目录 CID：{base_cid_str}"))
                })?;
                ProtectedCidSet::assert_writable_target(base_cid).map_err(MediaError::Storage)?;
                if let Some(guard_set) = protected_cids
                    && let Ok(rid) = remote_id.trim().parse::<u64>()
                {
                    guard_set
                        .assert_deletable(rid)
                        .map_err(MediaError::Storage)?;
                }

                let mut segments = Vec::new();
                if use_classify_subdir {
                    segments.extend(classify_segments.clone());
                }
                segments.extend(rendered.folder_segments.clone());

                let dest_dir_cid = self
                    .p115_fs
                    .ensure_dir_path(acct_id, base_cid, &segments, &run.dir_cache)
                    .await?;
                let dest_dir_str = dest_dir_cid.to_string();
                let relocate = dest_dir_str != src_parent_cid;

                // Eligible companion text subtitles travel with the video (`I-05`: never
                // delete untransferred subtitles). One move call carries them all, saving a
                // rate-limited write per subtitle; a failed batch falls back to one by one.
                let subs: Vec<(&str, &str)> = input
                    .companion_subtitles
                    .iter()
                    .filter(|s| s.is_text_subtitle && s.within_size_limit)
                    .filter_map(|s| Some((s.remote_id.as_deref()?, s.file_name.as_str())))
                    .collect();
                let mut moved_subtitles = Vec::new();
                let mut moved_ids = vec![remote_id.to_owned()];
                if relocate {
                    let mut batch = moved_ids.clone();
                    batch.extend(subs.iter().map(|(rid, _)| (*rid).to_owned()));
                    if subs.is_empty()
                        || self
                            .p115_fs
                            .move_items(acct_id, &batch, &dest_dir_str)
                            .await
                            .is_err()
                    {
                        self.p115_fs
                            .move_items(acct_id, &moved_ids, &dest_dir_str)
                            .await?;
                        for (rid, name) in &subs {
                            if self
                                .p115_fs
                                .move_items(acct_id, &[(*rid).to_owned()], &dest_dir_str)
                                .await
                                .is_ok()
                            {
                                moved_ids.push((*rid).to_owned());
                                moved_subtitles.push((*name).to_owned());
                            }
                        }
                    } else {
                        moved_ids = batch;
                        moved_subtitles = subs.iter().map(|(_, n)| (*n).to_owned()).collect();
                    }
                }
                let current_name = input.current_name.as_deref().unwrap_or(&input.file_name);
                if target_filename != current_name
                    && let Err(ren_err) = self
                        .p115_fs
                        .rename(acct_id, remote_id, &target_filename)
                        .await
                {
                    // Atomic compensation rollback on rename failure (`DOC-08` §4.3)
                    if relocate {
                        let _ = self
                            .p115_fs
                            .move_items(acct_id, &moved_ids, src_parent_cid)
                            .await;
                    }
                    return Err(MediaError::Storage(ren_err));
                }

                "move_and_rename".clone_into(&mut action_taken);
                target_parent_cid = Some(dest_dir_str.clone());
                target_remote_id = Some(remote_id.to_owned());
                effective_display_target =
                    format!("115://{acct_id}/{}/{}", segments.join("/"), target_filename);
                rollback_payload = json!({
                    "account_id": acct_id,
                    "remote_id": remote_id,
                    "source_parent_cid": src_parent_cid,
                    "source_name": input.file_name,
                    "target_parent_cid": dest_dir_str,
                    "target_name": target_filename,
                    "moved_subtitles": moved_subtitles,
                });
            } else if input.storage_account_id.is_none()
                && (target_lib.cloud_action == "hardlink" || target_lib.cloud_action == "copy")
            {
                let base_dir = PathBuf::from(&target_lib.root_path);
                let work_dir = rendered
                    .folder_segments
                    .iter()
                    .fold(base_dir, |acc, seg| acc.join(seg));
                let dest_file = work_dir.join(&target_filename);
                if Path::new(&input.full_path) != dest_file {
                    let allow_copy = target_lib.cloud_action == "copy";
                    let took = self.local_fs.hardlink_or_copy_file(
                        Path::new(&input.full_path),
                        &dest_file,
                        allow_copy,
                    )?;
                    action_taken = took.to_owned();
                    effective_display_target = dest_file.display().to_string();
                    rollback_payload = json!({
                        "generated_local_paths": [effective_display_target],
                    });
                }
            }
        }

        // Optional external projection layer (`storage_paths.external_export_enabled` + switches)
        let mut generated_local_paths = extract_generated_local_paths(&rollback_payload);

        let planned_media_file_id = Uuid::now_v7();

        if storage_paths.external_export_enabled && action_mode != OrganizeActionMode::DryRun {
            let proj_root = PathBuf::from(&storage_paths.strm_root_dir);
            let lib_sub = library_relative_subpath(&target_lib.root_path, &target_lib.name);
            let mut work_dir = proj_root.join(lib_sub);
            for seg in &rendered.folder_segments {
                work_dir = work_dir.join(seg);
            }

            if storage_paths.export_strm
                && (target_lib.delivery_mode == "strm" || input.storage_account_id.is_some())
            {
                let strm_path = work_dir.join(format!("{}.strm", rendered.file_stem));
                let strm_url = format_strm_url(
                    &self.vault,
                    storage_paths,
                    self.config.port,
                    planned_media_file_id,
                    &target_filename,
                );
                let _ = self
                    .local_fs
                    .atomic_write_if_changed(&strm_path, strm_url.as_bytes())?;
                let strm_str = strm_path.display().to_string();
                effective_display_target.clone_from(&strm_str);
                generated_local_paths.push(strm_str);
            }

            if storage_paths.export_nfo {
                export_nfo_files(
                    &self.local_fs,
                    &work_dir,
                    &rendered.file_stem,
                    is_series,
                    &details,
                    episode_meta.as_ref(),
                    &mut generated_local_paths,
                )?;
            }

            // Subtitles in a drive are looked after once the video is stored (`queue_subtitles`).
            if storage_paths.export_subtitles {
                let local_subs = planned_sidecars(input);
                let names = export_file_names(
                    &rendered.file_stem,
                    local_subs.iter().map(|(p, _)| (p.language, p.format)),
                );
                for ((_, sub), name) in local_subs.iter().zip(names) {
                    if let Some(ref local_sub) = sub.local_path
                        && let Ok(sub_bytes) = std::fs::read(local_sub)
                    {
                        let dest_sub = work_dir.join(name);
                        if self
                            .local_fs
                            .atomic_write_if_changed(&dest_sub, &sub_bytes)
                            .is_ok()
                        {
                            generated_local_paths.push(dest_sub.display().to_string());
                        }
                    }
                }
            }

            if storage_paths.export_artwork {
                let artwork_dir = if is_series {
                    work_dir.parent().unwrap_or(&work_dir)
                } else {
                    &work_dir
                };
                for (maybe_sha, target_name) in [
                    (poster_sha.as_deref(), "poster"),
                    (backdrop_sha.as_deref(), "fanart"),
                ] {
                    if let Some(sha) = maybe_sha
                        && let Ok(Some(asset)) =
                            MediaRepo::get_image_asset_by_sha256(&self.db_pool, sha).await
                        && let Ok((blob_path, mime)) = self.image_store.resolve_cached_file(
                            cache_root,
                            sha,
                            &asset.mime_type,
                            None,
                        )
                        && let Ok(bytes) = std::fs::read(&blob_path)
                    {
                        let ext = crate::scrape::imagestore::ext_for_mime(&mime);
                        let dest_art = artwork_dir.join(format!("{target_name}.{ext}"));
                        if self
                            .local_fs
                            .atomic_write_if_changed(&dest_art, &bytes)
                            .is_ok()
                        {
                            generated_local_paths.push(dest_art.display().to_string());
                        }
                    }
                }
            }
        }

        if let Value::Object(ref mut obj) = rollback_payload {
            obj.insert(
                "generated_local_paths".to_owned(),
                json!(generated_local_paths),
            );
        }

        // Mark superseded versions and insert current media_file
        for old in &current_files {
            MediaRepo::mark_file_superseded_tx(&mut tx, old.id).await?;
        }
        let media_file = MediaRepo::insert_media_file_tx(
            &mut tx,
            UpsertMediaFileParams {
                id: Some(planned_media_file_id),
                media_item_id: item_id,
                episode_id,
                storage_node_id: input.storage_node_id,
                local_or_strm_path: &effective_display_target,
                size_bytes: i64::try_from(input.size_bytes).unwrap_or(i64::MAX),
                washing_score: washing.score,
                is_duplicate_candidate: false,
                spec_tags: &spec_json,
                sha1: input.sha1.as_deref(),
                version_slot: "default",
                companion_files: &companion_json,
            },
        )
        .await?;
        attach_sidecar_subtitles_tx(&mut tx, media_file.id, input).await?;
        for old in &current_files {
            MediaRepo::carry_progress_tx(&mut tx, old.id, media_file.id).await?;
        }
        tx.commit().await.map_err(meridian_db::DbError::from)?;
        // Somebody else's share may vanish: what it replaced in the drive stays recoverable.
        if share_storage_node(input).is_none() {
            run.replaced.extend(current_files.iter().map(|f| f.id));
        }
        if cache_upserts {
            run.upserted_works.insert(item_key, item_id);
            if let Some((key, id)) = committed_season {
                run.upserted_seasons.insert(key, id);
            }
        }

        let (target_dir, target_file) = split_dir_and_file(&effective_display_target);
        let mut final_audit = base_audit;
        final_audit.target_dir = Some(target_dir);
        final_audit.target_file_name = Some(target_file);
        final_audit.action_taken = Some(action_taken.clone());
        final_audit.generated_local_paths = generated_local_paths;

        let snap = json!({
            "input": input,
            "parsed": parsed,
            "matched_tmdb_id": details.tmdb_id,
            "classify_subdir": classify_subdir,
            "ai_reason": ai_reason,
            "audit": final_audit,
        });
        let log_id = self
            .upsert_organize_log(
                existing_log_id,
                input,
                Some(&effective_display_target),
                Some(item_id),
                Some(media_file.id),
                "indexed",
                None,
                &snap,
                target_parent_cid.as_deref(),
                target_remote_id.as_deref(),
                Some(&action_taken),
                &rollback_payload,
            )
            .await?;
        if input.storage_account_id.is_some() && !input.companion_subtitles.is_empty() {
            self.queue_subtitles(media_file.id, false);
        }

        Ok((
            OrganizeItemOutcome::new(
                input,
                "indexed",
                format!("已归入「{}」（动作：{action_taken}）", target_lib.name),
            )
            .with_work(&details)
            .with_target(Some(effective_display_target))
            .with_score(washing.score)
            .with_log(log_id)
            .with_media_refs(item_id, media_file.id)
            .with_audit(Some(final_audit)),
            Some(media_file.id),
        ))
    }

    /// Re-scanning an indexed file picks up sidecar subtitles added or replaced since.
    pub(crate) async fn refresh_sidecars(
        &self,
        existing: &MediaFileRecord,
        input: &MediaCandidateInput,
    ) -> Result<(), MediaError> {
        let in_drive = input.storage_account_id.is_some();
        let same_file = if in_drive {
            input.storage_node_id.is_some() && input.storage_node_id == existing.storage_node_id
        } else {
            input.full_path == existing.local_or_strm_path
        };
        if !same_file || input.companion_subtitles.is_empty() {
            return Ok(());
        }
        let before = SubtitleRepo::list_for_file(&self.db_pool, existing.id).await?;
        let mut tx = self
            .db_pool
            .begin()
            .await
            .map_err(meridian_db::DbError::from)?;
        let changed = attach_sidecar_subtitles_tx(&mut tx, existing.id, input).await?;
        tx.commit().await.map_err(meridian_db::DbError::from)?;
        if changed > 0 && in_drive {
            // One that was local and lost its text to a replaced file is fetched again at once.
            let after = SubtitleRepo::list_for_file(&self.db_pool, existing.id).await?;
            let replaced = after.iter().any(|now| {
                now.fetched_at.is_none()
                    && before
                        .iter()
                        .any(|b| b.id == now.id && b.fetched_at.is_some())
            });
            self.queue_subtitles(existing.id, replaced);
        }
        Ok(())
    }

    /// Works upgrades were fetched for within the time their downloads take to be organized.
    async fn expected_works(&self) -> Vec<MediaItemDetail> {
        let since = time::OffsetDateTime::now_utc() - EXPECTED_WITHIN;
        let ids = match AcquisitionRepo::recent_upgrade_items(&self.db_pool, since).await {
            Ok(ids) => ids,
            Err(err) => {
                tracing::warn!(error = %err, "works being upgraded are not known");
                return Vec::new();
            }
        };
        let mut works = Vec::with_capacity(ids.len());
        for id in ids {
            if let Ok(Some(work)) = MediaRepo::get_media_item_detail(&self.db_pool, id).await {
                works.push(work);
            }
        }
        works
    }

    /// What `library_id` already holds in this slot of the work `details` is about.
    async fn stored_slot(
        &self,
        library_id: Uuid,
        details: &ScrapedMediaDetails,
        slot: Option<(i32, i32)>,
        run: &mut RunState,
    ) -> Result<Option<StoredSlot>, MediaError> {
        let key = (
            library_id,
            details.media_source.clone(),
            details.media_external_id.clone(),
        );
        let work = match run.stored_works.entry(key) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let (_, source, external_id) = entry.key();
                let found =
                    MediaRepo::find_library_item(&self.db_pool, library_id, source, external_id)
                        .await?;
                let work = match found {
                    Some(id) => MediaRepo::get_media_item_detail(&self.db_pool, id).await?,
                    None => None,
                };
                entry.insert(work)
            }
        };
        Ok(work.as_ref().and_then(|w| StoredSlot::of(w, slot)))
    }

    /// Maps a Bangumi subject to its `TMDb` work by searching its names. Bangumi being
    /// unreachable or not knowing the id only means falling back to normal recognition.
    async fn resolve_bangumi_anchor(
        &self,
        bgm_id: u64,
        tmdb: &TmdbClient,
    ) -> Result<Option<ScrapedMediaDetails>, MediaError> {
        let subject = match self.bangumi.subject(bgm_id).await {
            Ok(Some(subject)) => subject,
            Ok(None) => return Ok(None),
            Err(err) => {
                tracing::warn!(error = %err, bgm_id, "Bangumi subject lookup failed");
                return Ok(None);
            }
        };
        let Some(id) = find_tmdb_for_bangumi(tmdb, &subject)
            .await?
            .and_then(|hit| hit.media_external_id.parse::<u64>().ok())
        else {
            return Ok(None);
        };
        let detail = if subject.is_movie() {
            tmdb.movie_details(id).await?
        } else {
            tmdb.tv_details(id).await?
        };
        Ok(Some(detail))
    }

    /// Best-effort Bangumi subject id for an anime work found on `TMDb` (strict name + year
    /// match); any failure just leaves the work unlinked.
    async fn link_bangumi(&self, details: &ScrapedMediaDetails) -> Option<u64> {
        if !is_anime_work(
            &details.media_kind,
            &details.genre_ids,
            &details.origin_countries,
        ) {
            return None;
        }
        let movie = details.media_kind == "movie";
        let keywords = details
            .original_title
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(details.title.as_str()));
        for keyword in keywords {
            match self
                .bangumi
                .search_anime(keyword, details.release_year)
                .await
            {
                Ok(subjects) => {
                    if let Some(hit) = pick_bangumi_for_work(
                        &details.title,
                        details.original_title.as_deref(),
                        details.release_year,
                        movie,
                        &subjects,
                    ) {
                        return Some(hit.id);
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "Bangumi search failed");
                    return None;
                }
            }
        }
        None
    }

    #[allow(clippy::too_many_lines)]
    async fn resolve_tmdb_details(
        &self,
        input: &MediaCandidateInput,
        parsed: &ParsedMedia,
        tmdb: &TmdbClient,
        active_ai: Option<&(AiRecognitionConfig, OpenAiClient)>,
        run: &mut RunState,
    ) -> Result<ResolvedWork, MediaError> {
        if let Some(id) = tmdb_anchor(parsed) {
            let detail = fetch_anchored_tmdb_work(tmdb, id, parsed.kind_hint).await?;
            let route = if input.transfer_anchor == Some(ExternalAnchor::Tmdb(id)) {
                "人工指定 TMDb ID"
            } else {
                "L1 文件名/NFO TMDb 锚点"
            };
            return Ok(ResolvedWork::matched(detail, route));
        }

        // L1 IMDb anchor
        if let Some(ExternalAnchor::Imdb(imdb_id)) = parsed
            .anchors
            .iter()
            .find(|a| matches!(a, ExternalAnchor::Imdb(_)))
        {
            let found = tmdb.find_by_imdb(imdb_id).await?;
            if let Some(first) = found.first() {
                let id = first.media_external_id.parse::<u64>().unwrap_or(0);
                if id > 0 {
                    let d = fetch_tmdb_work(tmdb, &first.media_kind, id).await?;
                    return Ok(ResolvedWork::matched(d, "L1 IMDb 编号反查"));
                }
            }
        }

        // L1 Bangumi anchor: the subject's names and air year, matched on TMDb
        if let Some(bgm_id) = parsed.anchors.iter().find_map(|a| match a {
            ExternalAnchor::Bangumi(id) => Some(*id),
            _ => None,
        }) && let Some(detail) = self.resolve_bangumi_anchor(bgm_id, tmdb).await?
        {
            return Ok(ResolvedWork::matched(
                detail,
                &format!("L1 Bangumi 编号换算（bgm-{bgm_id}）"),
            ));
        }

        // L1 SHA-1 previous-ingest memory
        if let Some(ref sha1) = input.sha1
            && let Some((src, ext_id)) =
                MediaRepo::find_media_item_by_sha1(&self.db_pool, sha1).await?
            && src == "tmdb"
            && let Ok(id) = ext_id.parse::<u64>()
            && let Ok(d) = fetch_tmdb_work(
                tmdb,
                if parsed.kind_hint == MediaKindHint::Series {
                    "tv"
                } else {
                    "movie"
                },
                id,
            )
            .await
        {
            return Ok(ResolvedWork::matched(d, "L1 SHA-1 历史复用"));
        }

        if parsed.title.trim().is_empty() {
            if let Some((ai_cfg, ai_client)) = active_ai.filter(|(cfg, _)| cfg.enabled) {
                let res = self
                    .run_ai_assisted_resolution(input, parsed, tmdb, &[], ai_cfg, ai_client)
                    .await;
                return Ok(res.into_resolved_work("常规规则未提取出片名", &[]));
            }
            return Ok(ResolvedWork::NeedsManualFix {
                reason: "未能从文件名或上级目录提取出有效片名".to_owned(),
                candidates: Vec::new(),
            });
        }

        let key = L4Key::from(parsed);
        let deterministic = if let Some(outcome) = run.l4_cache.get(&key) {
            outcome.clone()
        } else {
            let outcome = self.resolve_deterministic_work(tmdb, parsed).await?;
            run.l4_cache.insert(key, outcome.clone());
            outcome
        };
        let ResolvedWork::NeedsManualFix {
            reason,
            candidates: top_candidates,
        } = deterministic
        else {
            return Ok(deterministic);
        };
        if let Some((ai_cfg, ai_client)) = active_ai.filter(|(cfg, _)| cfg.enabled) {
            let title_key = loose_title(&parsed.title);
            let key =
                (parsed.kind_hint == MediaKindHint::Series && !title_key.is_empty()).then(|| {
                    (
                        input.parent_dir.clone(),
                        title_key,
                        parsed.year.filter(|_| !parsed.year_is_title_part),
                    )
                });
            if let Some((kind, id, why)) = key.as_ref().and_then(|key| run.ai_series_cache.get(key))
                && let Ok(details) = fetch_tmdb_work(tmdb, kind, *id).await
            {
                return Ok(
                    ResolvedWork::matched(details, "L4 AI 同剧复用").with_ai_reason(why.clone())
                );
            }
            let res = self
                .run_ai_assisted_resolution(input, parsed, tmdb, &top_candidates, ai_cfg, ai_client)
                .await;
            if let AiAssistResolution::Matched {
                ref details,
                reason: ref ai_why,
                season_override: None,
                episode_override: None,
                ..
            } = res
                && details.media_kind != "movie"
                && let Some(key) = key
            {
                run.ai_series_cache.insert(
                    key,
                    (details.media_kind.clone(), details.tmdb_id, ai_why.clone()),
                );
            }
            return Ok(res.into_resolved_work(&reason, &top_candidates));
        }
        Ok(ResolvedWork::NeedsManualFix {
            reason,
            candidates: top_candidates,
        })
    }

    async fn resolve_deterministic_work(
        &self,
        tmdb: &TmdbClient,
        parsed: &ParsedMedia,
    ) -> Result<ResolvedWork, MediaError> {
        match resolve_candidates_with_fallbacks(tmdb, parsed).await? {
            RecognitionDecision::Matched { candidate, .. } => {
                let id = candidate.media_external_id.parse::<u64>().unwrap_or(0);
                let detail = fetch_tmdb_work(tmdb, &candidate.media_kind, id).await?;
                Ok(ResolvedWork::matched(detail, "L4 多因子检索打分"))
            }
            RecognitionDecision::NeedsManualFix {
                reason,
                top_candidates,
            } => {
                if let Some(details) = self.bridge_anime_title(tmdb, parsed).await? {
                    return Ok(ResolvedWork::matched(details, "L4 Bangumi 译名桥接"));
                }
                Ok(ResolvedWork::NeedsManualFix {
                    reason,
                    candidates: top_candidates,
                })
            }
        }
    }

    async fn bridge_anime_title(
        &self,
        tmdb: &TmdbClient,
        parsed: &ParsedMedia,
    ) -> Result<Option<ScrapedMediaDetails>, MediaError> {
        if parsed.kind_hint == MediaKindHint::Movie {
            return Ok(None);
        }
        let year = parsed.year.filter(|_| !parsed.year_is_title_part);
        for title in std::iter::once(parsed.title.as_str())
            .chain(parsed.alternate_title.as_deref())
            .filter(|title| {
                title
                    .chars()
                    .any(|ch| matches!(ch, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}'))
            })
        {
            let Ok(subjects) = self.bangumi.search_anime(title, year).await else {
                continue;
            };
            let Some(subject) = exact_anime_subject(&subjects, title, year) else {
                continue;
            };
            if let Ok(Some(hit)) = find_tmdb_for_bangumi(tmdb, subject).await
                && let Ok(id) = hit.media_external_id.parse()
                && let Ok(details) = tmdb.tv_details(id).await
                && is_anime_work(
                    &details.media_kind,
                    &details.genre_ids,
                    &details.origin_countries,
                )
                && std::iter::once(details.title.as_str())
                    .chain(details.original_title.as_deref())
                    .any(|name| {
                        subject
                            .titles()
                            .iter()
                            .any(|source| loose_title(name) == loose_title(source))
                    })
            {
                return Ok(Some(details));
            }
        }
        Ok(None)
    }

    async fn run_ai_assisted_resolution(
        &self,
        input: &MediaCandidateInput,
        parsed: &ParsedMedia,
        tmdb: &TmdbClient,
        initial_candidates: &[(CandidateMatch, f32)],
        ai_cfg: &AiRecognitionConfig,
        ai_client: &OpenAiClient,
    ) -> AiAssistResolution {
        let pass1 = match ai_client
            .assist_recognition(
                &ai_cfg.model,
                &ai_cfg.reasoning_effort,
                &AiRecognitionContext {
                    file_name: &input.file_name,
                    parent_dir: input.parent_dir.as_deref(),
                    grandparent_dir: input.grandparent_dir.as_deref(),
                    sibling_names: &input.sibling_names,
                    parsed,
                    candidates: initial_candidates,
                },
            )
            .await
        {
            Ok(dec) => dec,
            Err(err) => {
                tracing::warn!(file = %input.file_name, error = %err, "AI fallback pass 1 failed");
                return AiAssistResolution::Unresolved {
                    confidence: 0.0,
                    reason: format!("AI 辅助调用异常：{err}"),
                    candidates: initial_candidates.to_vec(),
                    suggested_kind: None,
                    suggested_season: None,
                    suggested_episode: None,
                };
            }
        };

        if let Some(resolved) = try_accept_ai_candidate(
            tmdb,
            &pass1,
            initial_candidates,
            ai_cfg.min_confidence,
            "L4 AI 消歧",
            None,
        )
        .await
        {
            return resolved;
        }

        run_ai_requery_pass(
            input,
            parsed,
            tmdb,
            initial_candidates,
            ai_cfg,
            ai_client,
            &pass1,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_recognition(
        &self,
        input: &MediaCandidateInput,
        rules: &[meridian_db::RecognitionRuleRecord],
        presets: &ActivePresets,
    ) -> PreparedRecognition {
        let nfo = input.nfo_content.as_deref().and_then(parse_nfo_ids);
        let l0 = inspect_media_input(input, DEFAULT_MIN_MEDIA_BYTES, nfo);
        let rules = matches!(l0, L0FilterOutcome::Accept { .. }).then(|| {
            self.rule_engine.apply(&input.file_name, rules).map(|rule| {
                let parsed = (!rule.excluded).then(|| {
                    let parsed = parse_candidate_name(&rule.transformed_name, input);
                    let washing = compute_washing_score(
                        &presets.washing,
                        &input.file_name,
                        &parsed.spec_tags,
                    );
                    (parsed, washing)
                });
                (rule, parsed)
            })
        });
        PreparedRecognition { l0, rules }
    }

    #[allow(clippy::too_many_arguments)]
    async fn prewarm_scan_window(
        &self,
        window: &[MediaCandidateInput],
        rules: &[meridian_db::RecognitionRuleRecord],
        presets: &ActivePresets,
        tmdb: &TmdbClient,
        storage_paths: &StoragePathsConfig,
        mode: OrganizeActionMode,
        cancel: Option<&AtomicBool>,
        run: &mut RunState,
    ) -> Vec<PreparedRecognition> {
        let (groups, prepared) =
            self.prefetch_groups(window, rules, presets, &run.expected, cancel);
        let warm = bounded_prefetch(
            groups.into_iter().collect(),
            PREFETCH_CONCURRENCY,
            cancel,
            |(key, (parsed, slots))| {
                let service = self.clone();
                let tmdb = tmdb.clone();
                async move { service.prefetch_work(&tmdb, key, &parsed, &slots).await }
            },
        )
        .await;
        let mut works = HashMap::new();
        let mut urls = HashSet::new();
        for (key, outcome, stills) in warm.into_iter().flatten() {
            if let ResolvedWork::Matched { details, .. } = &outcome {
                let key = (
                    details.media_source.clone(),
                    details.media_external_id.clone(),
                );
                works.entry(key).or_insert_with(|| details.clone());
            }
            if let PrefetchKey::Search(key) = key {
                run.l4_cache.insert(key, outcome);
            }
            urls.extend(stills);
        }
        if mode == OrganizeActionMode::DryRun || stop_requested(cancel) {
            return prepared;
        }
        let root = Path::new(&storage_paths.cache_images_dir);
        let season_urls: Vec<String> = works
            .values()
            .flat_map(|d| d.seasons.iter().filter_map(|s| s.poster_url.clone()))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        self.prewarm_window_works(works, root, cancel, run).await;
        self.prewarm_window_season_posters(season_urls, root, cancel, run)
            .await;
        self.prewarm_window_stills(urls.into_iter().collect(), root, cancel, run)
            .await;
        prepared
    }

    fn prefetch_groups(
        &self,
        window: &[MediaCandidateInput],
        rules: &[meridian_db::RecognitionRuleRecord],
        presets: &ActivePresets,
        expected: &[MediaItemDetail],
        cancel: Option<&AtomicBool>,
    ) -> (
        HashMap<PrefetchKey, PrefetchGroup>,
        Vec<PreparedRecognition>,
    ) {
        let mut groups = HashMap::new();
        let mut prepared = Vec::with_capacity(window.len());
        for input in window {
            if stop_requested(cancel) {
                break;
            }
            prepared.push(self.prepare_recognition(input, rules, presets));
            let Some(PreparedRecognition {
                l0: L0FilterOutcome::Accept { anchors },
                rules: Some(Ok((rule, Some((parsed, washing))))),
            }) = prepared.last()
            else {
                continue;
            };
            if washing.excluded {
                continue;
            }
            let mut parsed = parsed.clone();
            parsed.anchors.clone_from(anchors);
            if StoredSlot::expected(&parsed, rule.episode_offset, expected).is_some() {
                continue;
            }
            let key = if let Some(id) = tmdb_anchor(&parsed) {
                PrefetchKey::Tmdb(id, parsed.kind_hint)
            } else if parsed.anchors.is_empty() && !parsed.title.trim().is_empty() {
                PrefetchKey::Search(L4Key::from(&parsed))
            } else {
                continue;
            };
            let slot = (
                parsed.season,
                parsed.episodes.first().copied().unwrap_or(1),
                rule.episode_offset,
                rule.offset_season_scope,
                folder_restarts_from_one(input, parsed.season),
            );
            groups
                .entry(key)
                .or_insert_with(|| (parsed, Vec::new()))
                .1
                .push(slot);
        }
        (groups, prepared)
    }

    async fn prefetch_work(
        &self,
        tmdb: &TmdbClient,
        key: PrefetchKey,
        parsed: &ParsedMedia,
        slots: &[PrefetchSlot],
    ) -> Option<(PrefetchKey, ResolvedWork, Vec<String>)> {
        let outcome = match key {
            PrefetchKey::Tmdb(id, kind) => ResolvedWork::matched(
                fetch_anchored_tmdb_work(tmdb, id, kind).await.ok()?,
                "L1 文件名/NFO TMDb 锚点",
            ),
            PrefetchKey::Search(_) => self.resolve_deterministic_work(tmdb, parsed).await.ok()?,
        };
        let urls = if let ResolvedWork::Matched { details, .. } = &outcome
            && details.media_kind != "movie"
        {
            prefetch_episode_stills(tmdb, details, slots).await
        } else {
            Vec::new()
        };
        Some((key, outcome, urls))
    }

    async fn prewarm_window_works(
        &self,
        works: HashMap<WorkKey, Box<ScrapedMediaDetails>>,
        root: &Path,
        cancel: Option<&AtomicBool>,
        run: &mut RunState,
    ) {
        let tasks = works
            .into_iter()
            .filter_map(|(key, details)| {
                let artwork = !run.prewarmed_works.contains_key(&key);
                let bangumi = !run.bangumi_links.contains_key(&key);
                (artwork || bangumi).then_some((key, details, artwork, bangumi))
            })
            .collect();
        let results = bounded_prefetch(tasks, 2, cancel, |(key, details, artwork, bangumi)| {
            let service = self.clone();
            let root = root.to_owned();
            async move {
                let mut prewarm = PrewarmReport::default();
                let images = if artwork {
                    Some(
                        service
                            .prewarm_work_images(&root, &details, &mut prewarm)
                            .await,
                    )
                } else {
                    None
                };
                let link = if bangumi {
                    Some(service.link_bangumi(&details).await)
                } else {
                    None
                };
                (key, images, link, prewarm)
            }
        })
        .await;
        for (key, images, link, prewarm) in results {
            if let Some(shas) = images {
                run.prewarmed_works.insert(key.clone(), shas);
            }
            if let Some(id) = link {
                run.bangumi_links.insert(key, id);
            }
            merge_prewarm_report(&mut run.prewarm, &prewarm);
        }
    }

    async fn prewarm_window_season_posters(
        &self,
        urls: Vec<String>,
        root: &Path,
        cancel: Option<&AtomicBool>,
        run: &mut RunState,
    ) {
        if urls.is_empty() || stop_requested(cancel) {
            return;
        }
        let cached = MediaRepo::list_image_assets_by_sources(&self.db_pool, &urls)
            .await
            .unwrap_or_default();
        let mut missing = Vec::new();
        for url in urls {
            if let Some(asset) = cached.get(&url)
                && ImageStore::has_prewarmed_variant(root, asset, ImageVariant::Poster)
            {
                run.season_poster_shas.insert(url, asset.sha256_hex.clone());
                run.prewarm.deduplicated += 1;
            } else {
                missing.push(url);
            }
        }
        let results = bounded_prefetch(missing, PREFETCH_CONCURRENCY, cancel, |url| {
            let service = self.clone();
            let root = root.to_owned();
            async move {
                let mut prewarm = PrewarmReport::default();
                let sha = service
                    .prewarm_season_poster(&root, &url, &mut prewarm)
                    .await;
                (url, sha, prewarm)
            }
        })
        .await;
        for (url, sha, prewarm) in results {
            if let Some(sha) = sha {
                run.season_poster_shas.insert(url, sha);
            }
            merge_prewarm_report(&mut run.prewarm, &prewarm);
        }
    }

    async fn prewarm_season_poster(
        &self,
        root: &Path,
        url: &str,
        report: &mut PrewarmReport,
    ) -> Option<String> {
        if let Ok(asset) = self
            .image_store
            .ingest_url(&self.db_pool, root, url, ImageVariant::Poster)
            .await
        {
            report.downloaded += 1;
            report.thumbnails_generated += asset.prewarmed_widths.len();
            Some(asset.sha256_hex)
        } else {
            report.failed += 1;
            None
        }
    }

    async fn prewarm_window_stills(
        &self,
        urls: Vec<String>,
        root: &Path,
        cancel: Option<&AtomicBool>,
        run: &mut RunState,
    ) {
        if urls.is_empty() || stop_requested(cancel) {
            return;
        }
        let cached = MediaRepo::list_image_assets_by_sources(&self.db_pool, &urls)
            .await
            .unwrap_or_default();
        let mut missing = Vec::new();
        for url in urls {
            if let Some(asset) = cached.get(&url)
                && ImageStore::has_prewarmed_variant(root, asset, ImageVariant::Still)
            {
                run.still_shas.insert(url, asset.sha256_hex.clone());
                run.prewarm.deduplicated += 1;
            } else {
                missing.push(url);
            }
        }
        let results = bounded_prefetch(missing, PREFETCH_CONCURRENCY, cancel, |url| {
            let service = self.clone();
            let root = root.to_owned();
            async move {
                let mut prewarm = PrewarmReport::default();
                let sha = service.prewarm_still(&root, &url, &mut prewarm).await;
                (url, sha, prewarm)
            }
        })
        .await;
        for (url, sha, prewarm) in results {
            if let Some(sha) = sha {
                run.still_shas.insert(url, sha);
            }
            merge_prewarm_report(&mut run.prewarm, &prewarm);
        }
    }

    async fn prewarm_still(
        &self,
        root: &Path,
        url: &str,
        report: &mut PrewarmReport,
    ) -> Option<String> {
        if let Ok(asset) = self
            .image_store
            .ingest_url(&self.db_pool, root, url, ImageVariant::Still)
            .await
        {
            report.downloaded += 1;
            Some(asset.sha256_hex)
        } else {
            report.failed += 1;
            None
        }
    }

    async fn prewarm_work_images(
        &self,
        cache_root: &Path,
        details: &ScrapedMediaDetails,
        prewarm: &mut PrewarmReport,
    ) -> WorkImageShas {
        const IMAGE_PREWARM_CONCURRENCY: usize = 4;
        let images: Vec<_> = [
            (details.poster_url.as_deref(), ImageVariant::Poster),
            (details.backdrop_url.as_deref(), ImageVariant::Backdrop),
            (details.logo_url.as_deref(), ImageVariant::Logo),
        ]
        .into_iter()
        .chain(
            details
                .cast
                .iter()
                .take(12)
                .map(|actor| (actor.profile_url.as_deref(), ImageVariant::Actor)),
        )
        .filter_map(|(url, variant)| url.map(|u| (u.to_owned(), variant)))
        .collect();
        let outcomes =
            bounded_prefetch(images, IMAGE_PREWARM_CONCURRENCY, None, |(url, variant)| {
                let store = self.image_store.clone();
                let pool = self.db_pool.clone();
                let root = cache_root.to_path_buf();
                async move { (variant, store.ingest_url(&pool, &root, &url, variant).await) }
            })
            .await;
        let mut shas = WorkImageShas::default();
        for (variant, result) in outcomes {
            if let Ok(asset) = result {
                prewarm.downloaded += 1;
                prewarm.thumbnails_generated += asset.prewarmed_widths.len();
                match variant {
                    ImageVariant::Poster => shas.poster = Some(asset.sha256_hex),
                    ImageVariant::Backdrop => shas.backdrop = Some(asset.sha256_hex),
                    ImageVariant::Logo => shas.logo = Some(asset.sha256_hex),
                    _ => {}
                }
            } else {
                prewarm.failed += 1;
            }
        }
        shas
    }

    #[allow(clippy::too_many_arguments)]
    async fn finalize_manual_fix(
        &self,
        existing_log_id: Option<Uuid>,
        action_mode: OrganizeActionMode,
        explicit_lib: Option<&LibraryRecord>,
        cloud_workspace: &CloudWorkspaceConfig,
        input: &MediaCandidateInput,
        reason: &str,
        snap: &mut Value,
    ) -> Result<(Option<Uuid>, Option<String>, Option<OrganizeAuditSummary>), MediaError> {
        let unrec_cid = unrecognized_target(explicit_lib, cloud_workspace);
        let (log_id, moved_target) = self
            .record_manual_fix(
                existing_log_id,
                action_mode,
                reason,
                snap,
                input,
                cloud_workspace,
                unrec_cid,
            )
            .await?;
        let saved_audit = serde_json::from_value::<OrganizeAuditSummary>(
            snap.get("audit").cloned().unwrap_or_default(),
        )
        .ok();
        Ok((log_id, moved_target, saved_audit))
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_skipped_existing(
        &self,
        existing_log_id: Option<Uuid>,
        input: &MediaCandidateInput,
        parsed: &ParsedMedia,
        details: &ScrapedMediaDetails,
        washing_score: i32,
        mut audit: OrganizeAuditSummary,
        item_id: Uuid,
        existing_file_id: Uuid,
        existing_path: &str,
        status: &str,
        error_message: Option<&str>,
        outcome_message: &str,
    ) -> Result<(OrganizeItemOutcome, Option<Uuid>), MediaError> {
        let (existing_dir, existing_file) = split_dir_and_file(existing_path);
        audit.target_dir = Some(existing_dir);
        audit.target_file_name = Some(existing_file);
        audit.action_taken = Some(status.to_owned());
        let snap = json!({
            "input": input,
            "parsed": parsed,
            "matched_tmdb_id": details.tmdb_id,
            "audit": audit,
        });
        let log_id = self
            .upsert_organize_log(
                existing_log_id,
                input,
                Some(existing_path),
                Some(item_id),
                Some(existing_file_id),
                status,
                error_message,
                &snap,
                None,
                input.remote_id.as_deref(),
                Some(status),
                &json!({}),
            )
            .await?;
        Ok((
            OrganizeItemOutcome::new(input, status, outcome_message)
                .with_work(details)
                .with_target(Some(existing_path.to_owned()))
                .with_score(washing_score)
                .with_log(log_id)
                .with_media_refs(item_id, existing_file_id)
                .with_audit(Some(audit)),
            None,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_manual_fix(
        &self,
        existing_log_id: Option<Uuid>,
        action_mode: OrganizeActionMode,
        reason: &str,
        final_snap: &mut Value,
        input: &MediaCandidateInput,
        cloud_workspace: &CloudWorkspaceConfig,
        unrecognized_cid: Option<&str>,
    ) -> Result<(Option<Uuid>, Option<String>), MediaError> {
        if action_mode == OrganizeActionMode::DryRun {
            return Ok((None, None));
        }

        let mut target_path: Option<String> = None;
        let mut target_parent_cid: Option<String> = None;
        let mut action_taken = "needs_manual_fix".to_owned();
        let mut rollback_payload = json!({});

        if action_mode == OrganizeActionMode::Organize
            && cloud_workspace.move_unrecognized_on_organize
            && let (Some(acct_id), Some(remote_id), Some(src_parent_cid), Some(unrec_raw)) = (
                input.storage_account_id,
                input.remote_id.as_deref(),
                input.parent_cid.as_deref(),
                unrecognized_cid.map(str::trim).filter(|s| !s.is_empty()),
            )
            && unrec_raw != src_parent_cid
            && let Ok(unrec_cid_u64) = unrec_raw.parse::<u64>()
        {
            ProtectedCidSet::assert_writable_target(unrec_cid_u64).map_err(MediaError::Storage)?;
            if self
                .p115_fs
                .move_items(acct_id, &[remote_id.to_owned()], unrec_raw)
                .await
                .is_ok()
            {
                let unrec_label = cloud_workspace
                    .unrecognized_path
                    .as_deref()
                    .unwrap_or("Meridian未识别");
                let moved_display = format!("{unrec_label}/{}", input.file_name);
                if let Some(obj) = final_snap.get_mut("input").and_then(Value::as_object_mut) {
                    obj.insert("parent_cid".to_owned(), json!(unrec_raw));
                }
                if let Some(audit_obj) = final_snap.get_mut("audit").and_then(Value::as_object_mut)
                {
                    audit_obj.insert("target_dir".to_owned(), json!(unrec_label));
                    audit_obj.insert("target_file_name".to_owned(), json!(input.file_name));
                    audit_obj.insert("action_taken".to_owned(), json!("moved_to_unrecognized"));
                }
                target_path = Some(moved_display);
                target_parent_cid = Some(unrec_raw.to_owned());
                "moved_to_unrecognized".clone_into(&mut action_taken);
                rollback_payload = json!({
                    "account_id": acct_id,
                    "remote_id": remote_id,
                    "source_parent_cid": src_parent_cid,
                    "source_name": input.file_name,
                    "target_parent_cid": unrec_raw,
                    "target_name": input.file_name,
                });
            }
        }

        if action_taken == "needs_manual_fix"
            && let Some(audit_obj) = final_snap.get_mut("audit").and_then(Value::as_object_mut)
        {
            audit_obj.insert("action_taken".to_owned(), json!("needs_manual_fix"));
        }

        let log_id = self
            .upsert_organize_log(
                existing_log_id,
                input,
                target_path.as_deref(),
                None,
                None,
                "needs_manual_fix",
                Some(reason),
                final_snap,
                target_parent_cid.as_deref(),
                input.remote_id.as_deref(),
                Some(&action_taken),
                &rollback_payload,
            )
            .await?;
        Ok((log_id, target_path))
    }

    #[allow(clippy::too_many_arguments)]
    async fn upsert_organize_log(
        &self,
        existing_log_id: Option<Uuid>,
        input: &MediaCandidateInput,
        target_path: Option<&str>,
        media_item_id: Option<Uuid>,
        media_file_id: Option<Uuid>,
        status: &str,
        error_message: Option<&str>,
        snap: &Value,
        target_parent_cid: Option<&str>,
        target_remote_id: Option<&str>,
        action_taken: Option<&str>,
        rollback_payload: &Value,
    ) -> Result<Option<Uuid>, MediaError> {
        if let Some(lid) = existing_log_id {
            return Ok(OrganizeRepo::update_after_reidentify(
                &self.db_pool,
                lid,
                target_path,
                media_item_id,
                media_file_id,
                status,
                error_message,
                target_parent_cid,
                target_remote_id,
                action_taken,
                rollback_payload,
                Some(snap),
            )
            .await?
            .map(|r| r.id));
        }

        let created = OrganizeRepo::create(
            &self.db_pool,
            NewOrganizeLogParams {
                share_storage_node_id: share_storage_node(input),
                source_path: &input.full_path,
                target_path,
                media_item_id,
                media_file_id,
                status,
                error_message,
                parse_snapshot: snap,
                source_parent_cid: input.parent_cid.as_deref(),
                source_remote_id: input.remote_id.as_deref(),
                target_parent_cid,
                target_remote_id,
                action_taken,
                rollback_payload,
            },
        )
        .await?;
        Ok(Some(created.id))
    }

    pub(crate) async fn load_active_presets(&self) -> Result<ActivePresets, MediaError> {
        let naming = self
            .load_preset_domain(PresetDomain::Naming, "naming.emby_standard")
            .await?;
        let classify = self
            .load_preset_domain(PresetDomain::Classify, "classify.simple_two_way")
            .await?;
        let washing = self
            .load_preset_domain(PresetDomain::Washing, "washing.balanced_1080p_4k")
            .await?;

        Ok(ActivePresets {
            naming: CompiledNamingTemplates::new(&naming),
            classify,
            washing,
        })
    }

    async fn load_preset_domain(
        &self,
        domain: PresetDomain,
        fallback_id: &str,
    ) -> Result<Value, MediaError> {
        if let Some(row) = PresetRepo::get_binding(&self.db_pool, domain).await? {
            let spec = row.to_spec()?;
            Ok(evaluate_effective_config(&spec)?)
        } else {
            Ok(find_official_preset(fallback_id).map_or_else(|| json!({}), |p| p.config))
        }
    }
}

#[derive(Clone)]
enum ResolvedWork {
    Matched {
        details: Box<ScrapedMediaDetails>,
        match_route: String,
        season_override: Option<i32>,
        episode_override: Option<i32>,
        ai_reason: Option<String>,
    },
    NeedsManualFix {
        reason: String,
        candidates: Vec<(CandidateMatch, f32)>,
    },
}

impl ResolvedWork {
    fn matched(details: ScrapedMediaDetails, route: &str) -> Self {
        Self::Matched {
            details: Box::new(details),
            match_route: route.to_owned(),
            season_override: None,
            episode_override: None,
            ai_reason: None,
        }
    }

    fn with_ai_reason(mut self, reason: String) -> Self {
        if let Self::Matched { ai_reason, .. } = &mut self {
            *ai_reason = Some(reason);
        }
        self
    }
}

impl AiAssistResolution {
    fn into_resolved_work(
        self,
        reason_prefix: &str,
        fallback_candidates: &[(CandidateMatch, f32)],
    ) -> ResolvedWork {
        match self {
            Self::Matched {
                details,
                match_route,
                reason,
                season_override,
                episode_override,
                ..
            } => ResolvedWork::Matched {
                details,
                match_route,
                season_override,
                episode_override,
                ai_reason: Some(reason),
            },
            Self::Unresolved {
                reason, candidates, ..
            } => ResolvedWork::NeedsManualFix {
                reason: format!("{reason_prefix}；{reason}"),
                candidates: if candidates.is_empty() {
                    fallback_candidates.to_vec()
                } else {
                    candidates
                },
            },
        }
    }
}

fn season_layout(details: &ScrapedMediaDetails) -> Vec<SeasonLayoutEntry> {
    details
        .seasons
        .iter()
        .map(|s| SeasonLayoutEntry {
            season_number: s.season_number,
            episode_count: s.episode_count,
        })
        .collect()
}

pub(crate) fn extract_generated_local_paths(rollback_payload: &Value) -> Vec<String> {
    rollback_payload
        .get("generated_local_paths")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn format_strm_url(
    vault: &SecretVault,
    storage_paths: &StoragePathsConfig,
    port: u16,
    media_file_id: Uuid,
    target_filename: &str,
) -> String {
    let strm_token = sign_strm_token(vault, media_file_id);
    let encoded_name = encode_url_path_segment(target_filename);
    format!(
        "{}/play/{}/{}",
        storage_paths.strm_origin(port),
        strm_token,
        encoded_name
    )
}

fn export_nfo_files(
    local_fs: &LocalFsService,
    work_dir: &Path,
    file_stem: &str,
    is_series: bool,
    details: &ScrapedMediaDetails,
    episode_meta: Option<&ScrapedEpisode>,
    generated_local_paths: &mut Vec<String>,
) -> Result<(), MediaError> {
    if is_series {
        let show_dir = work_dir.parent().unwrap_or(work_dir);
        let show_nfo = show_dir.join("tvshow.nfo");
        let _ = local_fs.atomic_write_if_changed(&show_nfo, &render_tvshow_nfo(details))?;
        // Tracked so undo / re-identify can remove it once no other episode uses it.
        generated_local_paths.push(show_nfo.display().to_string());
        if let Some(ep) = episode_meta {
            let ep_nfo = work_dir.join(format!("{file_stem}.nfo"));
            let _ = local_fs
                .atomic_write_if_changed(&ep_nfo, &render_episode_nfo(ep, details.tmdb_id))?;
            generated_local_paths.push(ep_nfo.display().to_string());
        }
    } else {
        let movie_nfo = work_dir.join("movie.nfo");
        let _ = local_fs.atomic_write_if_changed(&movie_nfo, &render_movie_nfo(details))?;
        generated_local_paths.push(movie_nfo.display().to_string());
    }
    Ok(())
}

enum AiAssistResolution {
    Matched {
        details: Box<ScrapedMediaDetails>,
        match_route: String,
        confidence: f32,
        reason: String,
        season_override: Option<i32>,
        episode_override: Option<i32>,
        candidates: Vec<(CandidateMatch, f32)>,
    },
    Unresolved {
        confidence: f32,
        reason: String,
        candidates: Vec<(CandidateMatch, f32)>,
        suggested_kind: Option<String>,
        suggested_season: Option<i32>,
        suggested_episode: Option<i32>,
    },
}

fn is_valid_canonical_slot(
    (season, episode): (i32, i32),
    layout: &[SeasonLayoutEntry],
    is_returning: bool,
) -> bool {
    episode > 0
        && (season == 0
            || layout.iter().any(|s| {
                let extra = if is_returning
                    && s.season_number > 0
                    && s.episode_count > 0
                    && !layout.iter().any(|later| {
                        later.season_number > s.season_number && later.episode_count > 0
                    }) {
                    4
                } else {
                    0
                };
                season > 0
                    && s.season_number == season
                    && episode <= s.episode_count.saturating_add(extra)
            }))
}

struct EpisodeGroupHit {
    group_id: String,
    group_name: String,
    group_type: u8,
    part_name: String,
    part_size: usize,
    canonical: (i32, i32),
    episode_name: String,
}

fn lookup_in_episode_group(
    data: TmdbEpisodeGroupDetail,
    (season, episode): (i32, i32),
    layout: &[SeasonLayoutEntry],
    is_returning: bool,
) -> Option<EpisodeGroupHit> {
    let part = data.groups.into_iter().find(|p| p.order == season)?;
    let idx = episode.checked_sub(1)?;
    let ep = part
        .episodes
        .iter()
        .find(|ep| ep.order == idx)
        .or_else(|| part.episodes.get(usize::try_from(idx).ok()?))?;
    let canonical = (ep.season_number, ep.episode_number);
    is_valid_canonical_slot(canonical, layout, is_returning).then(|| EpisodeGroupHit {
        group_id: data.id,
        group_name: data.name,
        group_type: data.group_type,
        part_name: part.name,
        part_size: part.episodes.len(),
        canonical,
        episode_name: ep.name.clone(),
    })
}

fn episode_group_priority(kind: u8) -> usize {
    [7, 4, 5, 3, 6, 1, 2]
        .iter()
        .position(|&k| k == kind)
        .unwrap_or(7)
}

async fn query_episode_group_hits(
    tmdb: &TmdbClient,
    tmdb_id: u64,
    season: i32,
    lookup: impl Fn(TmdbEpisodeGroupDetail) -> Option<EpisodeGroupHit>,
) -> Vec<EpisodeGroupHit> {
    let mut groups = tmdb.tv_episode_groups(tmdb_id).await.unwrap_or_default();
    let Ok(minimum_parts) = usize::try_from(season) else {
        return Vec::new();
    };
    groups.retain(|g| g.group_count >= minimum_parts);
    groups.sort_by_key(|g| episode_group_priority(g.group_type));
    let tasks = groups.into_iter().take(5).enumerate().collect();
    let mut rows = bounded_prefetch(tasks, 5, None, |(idx, group)| {
        let tmdb = tmdb.clone();
        async move { (idx, tmdb.tv_episode_group_detail(&group.id).await) }
    })
    .await;
    rows.sort_by_key(|(idx, _)| *idx);
    rows.into_iter()
        .filter_map(|(_, detail)| detail.ok().and_then(&lookup))
        .collect()
}

async fn resolve_season_fallback(
    tmdb: &TmdbClient,
    details: &ScrapedMediaDetails,
    input: &MediaCandidateInput,
    requested @ (rs, re): (i32, i32),
    layout: &[SeasonLayoutEntry],
    active_ai: Option<&(AiRecognitionConfig, OpenAiClient)>,
    group_cache: &mut HashMap<(u64, Option<String>), String>,
) -> Option<((i32, i32), String)> {
    let key = (details.tmdb_id, input.parent_dir.clone());
    let lookup = |group| lookup_in_episode_group(group, requested, layout, details.is_returning);
    let mapped = |hit: &EpisodeGroupHit, ai_reason: Option<&str>| {
        let (s, e) = hit.canonical;
        let rule = match ai_reason {
            Some(reason) => format!(
                "AI 选定 TMDb 剧集分组「{}」（原始 S{rs:02}E{re:02} → S{s:02}E{e:02}，{reason}）",
                hit.group_name
            ),
            None => format!(
                "TMDb 剧集分组「{}」映射（原始 S{rs:02}E{re:02} → 默认分季 S{s:02}E{e:02}）",
                hit.group_name
            ),
        };
        (hit.canonical, rule)
    };
    if let Some(id) = group_cache.get(&key)
        && let Some(hit) = tmdb.tv_episode_group_detail(id).await.ok().and_then(lookup)
    {
        return Some(mapped(&hit, None));
    }

    let hits = query_episode_group_hits(tmdb, details.tmdb_id, rs, lookup).await;
    if let Some(hit) = hits.first()
        && hits.iter().all(|other| other.canonical == hit.canonical)
    {
        if hits.len() == 1 {
            group_cache.insert(key, hit.group_id.clone());
        }
        return Some(mapped(hit, None));
    }

    if let Some(hit) = input
        .parent_dir
        .as_deref()
        .and_then(|dir| named_episode_group(&hits, dir))
    {
        group_cache.insert(key, hit.group_id.clone());
        return Some(mapped(hit, None));
    }

    let (cfg, ai) = active_ai.filter(|(cfg, _)| cfg.enabled)?;
    let candidates: Vec<_> = hits
        .iter()
        .map(|hit| AiSeasonCandidateGroup {
            id: &hit.group_id,
            name: &hit.group_name,
            group_type: hit.group_type,
            part_name: &hit.part_name,
            part_size: hit.part_size,
            canonical_season: hit.canonical.0,
            canonical_episode: hit.canonical.1,
            episode_name: &hit.episode_name,
        })
        .collect();
    let decision = ai
        .assist_season_alignment(
            &cfg.model,
            &cfg.reasoning_effort,
            &AiSeasonContext {
                tmdb_id: details.tmdb_id,
                title: &details.title,
                file_name: &input.file_name,
                parent_dir: input.parent_dir.as_deref(),
                sibling_names: &input.sibling_names[..input.sibling_names.len().min(5)],
                requested_season: rs,
                requested_episode: re,
                default_seasons: layout,
                candidate_groups: &candidates,
            },
        )
        .await
        .ok()?;
    if decision.confidence < cfg.min_confidence {
        return None;
    }
    match decision.mode {
        AiSeasonMode::SelectGroup => {
            let id = decision.selected_group_id?;
            let hit = hits.iter().find(|hit| hit.group_id == id)?;
            group_cache.insert(key, id);
            Some(mapped(hit, Some(&decision.reason)))
        }
        AiSeasonMode::MapSlot => {
            let (s, e) = (decision.season?, decision.episode?);
            is_valid_canonical_slot((s, e), layout, details.is_returning).then(|| {
                (
                    (s, e),
                    format!(
                        "AI 分季映射（原始 S{rs:02}E{re:02} → TMDb 默认分季 S{s:02}E{e:02}，{}）",
                        decision.reason
                    ),
                )
            })
        }
        AiSeasonMode::Uncertain => None,
    }
}

fn exact_anime_subject<'a>(
    subjects: &'a [crate::scrape::bangumi::BangumiSubject],
    title: &str,
    year: Option<u16>,
) -> Option<&'a crate::scrape::bangumi::BangumiSubject> {
    let title = loose_title(title);
    let mut matches = subjects.iter().filter(|subject| {
        !subject.is_movie()
            && year.is_none_or(|year| {
                subject
                    .year()
                    .is_some_and(|other| year.abs_diff(other) <= 1)
            })
            && subject
                .titles()
                .iter()
                .any(|name| loose_title(name) == title)
    });
    let hit = matches.next()?;
    matches.next().is_none().then_some(hit)
}

fn named_episode_group<'a>(
    hits: &'a [EpisodeGroupHit],
    folder: &str,
) -> Option<&'a EpisodeGroupHit> {
    let normalized = loose_title(folder);
    let mut matches = hits.iter().filter(|hit| {
        [&hit.part_name, &hit.group_name].into_iter().any(|name| {
            let name = loose_title(name);
            name.chars().count() >= 3
                && normalized.contains(&name)
                && !name.starts_with("season")
                && !name.starts_with("第")
        })
    });
    let hit = matches.next()?;
    matches.next().is_none().then_some(hit)
}

fn series_arc_base(parsed: &ParsedMedia) -> Option<&str> {
    if parsed.kind_hint != MediaKindHint::Series {
        return None;
    }
    let title = parsed.title.trim();
    let (base, arc) = title
        .split_once([':', '：'])
        .or_else(|| title.split_once(" - "))
        .or_else(|| title.rsplit_once(' '))?;
    let arc = arc.trim().to_ascii_lowercase();
    let recognizable = arc.ends_with('篇')
        || arc == "最终季"
        || arc == "完结篇"
        || ["part ", "cour "].iter().any(|prefix| {
            arc.strip_prefix(prefix)
                .is_some_and(|s| s.parse::<u16>().is_ok())
        });
    (recognizable && base.trim().chars().count() >= 2).then_some(base.trim())
}

fn share_storage_node(input: &MediaCandidateInput) -> Option<Uuid> {
    input
        .is_share_link()
        .then_some(input.storage_node_id)
        .flatten()
}

fn parse_candidate_name(name: &str, input: &MediaCandidateInput) -> ParsedMedia {
    parse_media_filename_with_siblings(
        name,
        input.parent_dir.as_deref(),
        input.grandparent_dir.as_deref(),
        &input.sibling_names,
    )
}

fn folder_restarts_from_one(input: &MediaCandidateInput, season: Option<i32>) -> bool {
    season.is_some_and(|s| {
        s > 1
            && input.sibling_names.iter().any(|name| {
                let peer = parse_media_filename(
                    name,
                    input.parent_dir.as_deref(),
                    input.grandparent_dir.as_deref(),
                );
                peer.season == season && peer.episodes.iter().any(|ep| (1..=12).contains(ep))
            })
    })
}

fn tmdb_anchor(parsed: &ParsedMedia) -> Option<u64> {
    parsed.anchors.iter().find_map(|anchor| match anchor {
        ExternalAnchor::Tmdb(id) => Some(*id),
        _ => None,
    })
}

async fn fetch_anchored_tmdb_work(
    tmdb: &TmdbClient,
    id: u64,
    kind: MediaKindHint,
) -> Result<ScrapedMediaDetails, MediaError> {
    let (primary, alternate) = if kind == MediaKindHint::Series {
        ("tv", "movie")
    } else {
        ("movie", "tv")
    };
    match fetch_tmdb_work(tmdb, primary, id).await {
        Err(MediaError::MetadataNotFound(_)) => fetch_tmdb_work(tmdb, alternate, id).await,
        result => result,
    }
}

async fn prefetch_episode_stills(
    tmdb: &TmdbClient,
    details: &ScrapedMediaDetails,
    slots: &[PrefetchSlot],
) -> Vec<String> {
    let layout = season_layout(details);
    let mut seasons = BTreeMap::<_, HashSet<_>>::new();
    for &(season, ep, offset, scope, restarts) in slots {
        if let SeasonEpisodeSlot::Mapped { season, episode } = align_season_layout_with_context(
            season,
            ep,
            offset,
            scope,
            &layout,
            details.is_returning,
            restarts,
        ) {
            seasons.entry(season).or_default().insert(episode);
        }
    }
    let mut urls = Vec::new();
    for (season, episodes) in seasons {
        if let Ok(rows) = tmdb.tv_season_episodes(details.tmdb_id, season).await {
            urls.extend(
                rows.into_iter()
                    .filter(|ep| episodes.contains(&ep.episode_number))
                    .filter_map(|ep| ep.still_url),
            );
        }
    }
    urls
}

async fn bounded_prefetch<T, R, F>(
    items: Vec<T>,
    width: usize,
    cancel: Option<&AtomicBool>,
    mut work: impl FnMut(T) -> F,
) -> Vec<R>
where
    R: Send + 'static,
    F: std::future::Future<Output = R> + Send + 'static,
{
    let mut tasks = tokio::task::JoinSet::new();
    let mut results = Vec::new();
    for item in items {
        if tasks.len() >= width
            && let Some(Ok(result)) = tasks.join_next().await
        {
            results.push(result);
        }
        if stop_requested(cancel) {
            break;
        }
        tasks.spawn(work(item));
    }
    while let Some(result) = tasks.join_next().await {
        if let Ok(result) = result {
            results.push(result);
        }
    }
    results
}

fn merge_prewarm_report(total: &mut PrewarmReport, report: &PrewarmReport) {
    total.downloaded += report.downloaded;
    total.deduplicated += report.deduplicated;
    total.thumbnails_generated += report.thumbnails_generated;
    total.failed += report.failed;
}

async fn search_tmdb_by_hint(
    tmdb: &TmdbClient,
    title: &str,
    year: Option<u16>,
    hint: MediaKindHint,
) -> Result<Vec<CandidateMatch>, MediaError> {
    let candidates = search_tmdb_once(tmdb, title, year, hint).await?;
    if candidates.is_empty() && year.is_some() {
        return search_tmdb_once(tmdb, title, None, hint).await;
    }
    Ok(candidates)
}

async fn search_tmdb_once(
    tmdb: &TmdbClient,
    title: &str,
    year: Option<u16>,
    hint: MediaKindHint,
) -> Result<Vec<CandidateMatch>, MediaError> {
    match hint {
        MediaKindHint::Series => tmdb.search_tv(title, year).await,
        MediaKindHint::Movie => tmdb.search_movie(title, year).await,
        MediaKindHint::Unknown => {
            let (mut candidates, tv) =
                tokio::try_join!(tmdb.search_movie(title, year), tmdb.search_tv(title, year))?;
            candidates.extend(tv);
            Ok(candidates)
        }
    }
}

/// Keeps all distinct competitors when a weak search needs a better query.
async fn resolve_candidates_with_fallbacks(
    tmdb: &TmdbClient,
    parsed: &ParsedMedia,
) -> Result<RecognitionDecision, MediaError> {
    let year = parsed.year.filter(|_| !parsed.year_is_title_part);
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    // The primary query's yearless retry is explicit here (including nonempty weak hits).
    let initial = search_tmdb_once(tmdb, &parsed.title, year, parsed.kind_hint).await?;
    merge_candidates(&mut candidates, &mut seen, initial);
    let first = evaluate_candidates(parsed, &candidates);
    if matches!(first, RecognitionDecision::Matched { .. }) {
        return Ok(first);
    }
    if year.is_some() {
        let more = search_tmdb_once(tmdb, &parsed.title, None, parsed.kind_hint).await?;
        merge_candidates(&mut candidates, &mut seen, more);
        let decision = evaluate_candidates(parsed, &candidates);
        if matches!(decision, RecognitionDecision::Matched { .. }) {
            return Ok(decision);
        }
    }
    let mut queries = HashSet::from([loose_title(&parsed.title), String::new()]);
    for title in parsed
        .alternate_title
        .iter()
        .chain(&parsed.title_aliases)
        .filter(|title| queries.insert(loose_title(title)))
        .take(3)
    {
        let Ok(more) = search_tmdb_by_hint(tmdb, title, year, parsed.kind_hint).await else {
            continue;
        };
        merge_candidates(&mut candidates, &mut seen, more);
        let decision = evaluate_candidates(parsed, &candidates);
        if matches!(decision, RecognitionDecision::Matched { .. }) {
            return Ok(decision);
        }
    }
    let decision = decide_with_title_variants(tmdb, parsed, candidates).await;
    if matches!(decision, RecognitionDecision::NeedsManualFix { .. })
        && parsed.season.is_some_and(|season| season > 1)
        && let Some(base) = series_arc_base(parsed)
        && let Ok(found) = tmdb.search_tv(base, None).await
    {
        let mut base_parsed = parsed.clone();
        base.clone_into(&mut base_parsed.title);
        base_parsed.alternate_title = None;
        base_parsed.title_aliases.clear();
        base_parsed.year = None;
        let candidate = evaluate_candidates(&base_parsed, &found);
        if matches!(&candidate, RecognitionDecision::Matched { candidate, .. }
            if [Some(candidate.title.as_str()), candidate.original_title.as_deref()].into_iter().flatten().any(|title| loose_title(title) == loose_title(base)))
        {
            return Ok(candidate);
        }
    }
    Ok(decision)
}

fn merge_candidates(
    candidates: &mut Vec<CandidateMatch>,
    seen: &mut HashSet<(String, String)>,
    more: Vec<CandidateMatch>,
) {
    candidates.extend(
        more.into_iter()
            .filter(|c| seen.insert((c.media_kind.clone(), c.media_external_id.clone()))),
    );
}

/// How many leading candidates are looked up again by their other titles.
const TITLE_VARIANT_LOOKUPS: usize = 3;

/// Scores `candidates`; when none wins outright, the leading few are scored again together with
/// their translated and alternative titles, so an English or romaji filename still matches a
/// work that `TMDb` returned only under its Chinese or Japanese name.
async fn decide_with_title_variants(
    tmdb: &TmdbClient,
    parsed: &ParsedMedia,
    mut candidates: Vec<CandidateMatch>,
) -> RecognitionDecision {
    let first = evaluate_candidates(parsed, &candidates);
    let RecognitionDecision::NeedsManualFix { top_candidates, .. } = &first else {
        return first;
    };
    let leading: Vec<(String, String)> = top_candidates
        .iter()
        .take(TITLE_VARIANT_LOOKUPS)
        .map(|(c, _)| (c.media_kind.clone(), c.media_external_id.clone()))
        .collect();
    let variants: HashMap<_, _> =
        bounded_prefetch(leading, TITLE_VARIANT_LOOKUPS, None, |(kind, id)| {
            let tmdb = tmdb.clone();
            async move {
                let variants = tmdb.title_variants(&kind, &id).await.unwrap_or_default();
                ((kind, id), variants)
            }
        })
        .await
        .into_iter()
        .collect();
    let mut enriched = false;
    for cand in &mut candidates {
        if let Some(names) =
            variants.get(&(cand.media_kind.clone(), cand.media_external_id.clone()))
            && !names.is_empty()
        {
            cand.alternate_titles.extend(names.iter().cloned());
            enriched = true;
        }
    }
    if enriched {
        evaluate_candidates(parsed, &candidates)
    } else {
        first
    }
}

fn parse_air_date(episode: Option<&ScrapedEpisode>) -> Option<Date> {
    let raw = episode?.air_date.as_deref()?;
    Date::parse(raw, &time::format_description::well_known::Iso8601::DEFAULT).ok()
}

async fn fetch_tmdb_work(
    tmdb: &TmdbClient,
    kind: &str,
    id: u64,
) -> Result<ScrapedMediaDetails, MediaError> {
    if kind == "movie" {
        tmdb.movie_details(id).await
    } else {
        tmdb.tv_details(id).await
    }
}

fn build_existing_item_translation_plan(
    detail: &MediaItemDetail,
    ai_cfg: &AiRecognitionConfig,
    force: bool,
) -> (
    MetadataTranslationRequest,
    Vec<Vec<TranslationEpisodeInput>>,
) {
    const MAX_EP_BATCH: usize = 40;
    let item = &detail.item;
    let title_locked = item.locked_fields.iter().any(|f| f == "title");
    let overview_locked = item.locked_fields.iter().any(|f| f == "overview");

    let title = (!title_locked && (force || needs_chinese_translation(&item.title)))
        .then(|| item.title.clone());
    let overview = item
        .overview
        .as_deref()
        .filter(|s| !overview_locked && (force || needs_chinese_translation(s)))
        .map(str::to_owned);
    let tagline = item
        .metadata_json
        .get("tagline")
        .and_then(Value::as_str)
        .filter(|s| force || needs_chinese_translation(s))
        .map(str::to_owned);
    let cast = if ai_cfg.translate_cast_names {
        collect_cast_translation_inputs(item.metadata_json.get("cast"), force)
    } else {
        Vec::new()
    };
    let seasons: Vec<TranslationSeasonInput> = detail
        .seasons
        .iter()
        .filter_map(|s| {
            let t = s
                .title
                .as_deref()
                .filter(|v| force || needs_chinese_translation(v))
                .map(str::to_owned);
            let o = s
                .overview
                .as_deref()
                .filter(|v| force || needs_chinese_translation(v))
                .map(str::to_owned);
            (t.is_some() || o.is_some()).then_some(TranslationSeasonInput {
                season_number: s.season_number,
                title: t,
                overview: o,
            })
        })
        .collect();
    let episodes: Vec<TranslationEpisodeInput> = detail
        .episodes
        .iter()
        .filter_map(|e| {
            let t = e
                .title
                .as_deref()
                .filter(|v| force || needs_chinese_translation(v))
                .map(str::to_owned);
            let o = e
                .overview
                .as_deref()
                .filter(|v| force || needs_chinese_translation(v))
                .map(str::to_owned);
            (t.is_some() || o.is_some()).then_some(TranslationEpisodeInput {
                season_number: e.season_number,
                episode_number: e.episode_number,
                title: t,
                overview: o,
            })
        })
        .collect();

    let mut chunks = episodes
        .chunks(MAX_EP_BATCH)
        .map(<[TranslationEpisodeInput]>::to_vec);
    let first_eps = chunks.next().unwrap_or_default();
    let extra_chunks: Vec<Vec<TranslationEpisodeInput>> = chunks.collect();

    let primary_req = MetadataTranslationRequest {
        media_kind: item.media_kind.clone(),
        context_title: item.title.clone(),
        original_title: item.original_title.clone(),
        release_year: item.release_year,
        title,
        tagline,
        overview,
        cast,
        seasons,
        episodes: first_eps,
    };
    (primary_req, extra_chunks)
}

fn format_translation_summary(
    translated_title: bool,
    translated_overview: bool,
    translated_tagline: bool,
    cast_count: usize,
    season_count: usize,
    episode_count: usize,
) -> String {
    let mut parts = Vec::new();
    if translated_title {
        parts.push("片名".to_owned());
    }
    if translated_tagline {
        parts.push("宣传语".to_owned());
    }
    if translated_overview {
        parts.push("剧情简介".to_owned());
    }
    if cast_count > 0 {
        parts.push(format!("{cast_count} 位演职员"));
    }
    if season_count > 0 {
        parts.push(format!("{season_count} 个分季"));
    }
    if episode_count > 0 {
        parts.push(format!("{episode_count} 集介绍"));
    }
    if parts.is_empty() {
        "AI 未改动任何现有中文字段".to_owned()
    } else {
        format!("已完成中文本地化：{}", parts.join("、"))
    }
}

fn build_ai_log_suggestion(
    parsed: &ParsedMedia,
    model: String,
    outcome: AiAssistResolution,
) -> AiLogSuggestion {
    match outcome {
        AiAssistResolution::Matched {
            details,
            confidence,
            reason,
            season_override,
            episode_override,
            candidates,
            ..
        } => AiLogSuggestion {
            matched: true,
            tmdb_id: Some(details.tmdb_id),
            media_kind: Some(if details.media_kind == "movie" {
                "movie".to_owned()
            } else {
                "tv".to_owned()
            }),
            title: Some(details.title),
            original_title: details.original_title,
            release_year: details.release_year,
            season: season_override.or(parsed.season),
            episode: episode_override.or_else(|| parsed.episodes.first().copied()),
            confidence,
            reason,
            model,
            candidates,
        },
        AiAssistResolution::Unresolved {
            confidence,
            reason,
            candidates,
            suggested_kind,
            suggested_season,
            suggested_episode,
        } => AiLogSuggestion {
            matched: false,
            tmdb_id: candidates
                .first()
                .and_then(|(c, _)| c.media_external_id.parse::<u64>().ok()),
            media_kind: suggested_kind.or_else(|| {
                candidates.first().map(|(c, _)| {
                    if c.media_kind == "movie" {
                        "movie".to_owned()
                    } else {
                        "tv".to_owned()
                    }
                })
            }),
            title: candidates.first().map(|(c, _)| c.title.clone()),
            original_title: candidates
                .first()
                .and_then(|(c, _)| c.original_title.clone()),
            release_year: candidates.first().and_then(|(c, _)| c.release_year),
            season: suggested_season.or(parsed.season),
            episode: suggested_episode.or_else(|| parsed.episodes.first().copied()),
            confidence,
            reason,
            model,
            candidates,
        },
    }
}

async fn try_accept_ai_candidate(
    tmdb: &TmdbClient,
    decision: &AiDecision,
    candidates: &[(CandidateMatch, f32)],
    min_confidence: f32,
    route_label: &str,
    pass1_fallback: Option<&AiDecision>,
) -> Option<AiAssistResolution> {
    if decision.mode != "select_candidate" {
        return None;
    }
    let selected_id = decision.selected_tmdb_id?;
    let (matched_cand, _) = candidates
        .iter()
        .find(|(c, _)| c.media_external_id.parse::<u64>().ok() == Some(selected_id))?;

    if decision.confidence < min_confidence {
        return Some(unresolved_from_decision(
            decision,
            format!(
                "AI 倾向 TMDb {selected_id}，但置信度 {:.0}% 低于设定阈值 {:.0}%（{}）",
                decision.confidence * 100.0,
                min_confidence * 100.0,
                decision.reason
            ),
            candidates.to_vec(),
        ));
    }

    let kind = decision
        .media_kind
        .as_deref()
        .unwrap_or(&matched_cand.media_kind);
    match fetch_tmdb_work(tmdb, kind, selected_id).await {
        Ok(details) => Some(AiAssistResolution::Matched {
            details: Box::new(details),
            match_route: format!("{route_label} ({:.0}%)", decision.confidence * 100.0),
            confidence: decision.confidence,
            reason: decision.reason.clone(),
            season_override: decision
                .season
                .or_else(|| pass1_fallback.and_then(|p| p.season)),
            episode_override: decision
                .episode
                .or_else(|| pass1_fallback.and_then(|p| p.episode)),
            candidates: candidates.to_vec(),
        }),
        Err(err) => Some(unresolved_from_decision(
            decision,
            format!("AI 选中 TMDb {selected_id} 但拉取详情失败：{err}"),
            candidates.to_vec(),
        )),
    }
}

fn unresolved_from_decision(
    decision: &AiDecision,
    reason: String,
    candidates: Vec<(CandidateMatch, f32)>,
) -> AiAssistResolution {
    AiAssistResolution::Unresolved {
        confidence: decision.confidence,
        reason,
        candidates,
        suggested_kind: decision.media_kind.clone(),
        suggested_season: decision.season,
        suggested_episode: decision.episode,
    }
}

fn build_refined_parsed(
    parsed: &ParsedMedia,
    pass1: &AiDecision,
    query_title: &str,
    hint: MediaKindHint,
) -> ParsedMedia {
    let mut refined = parsed.clone();
    query_title.clone_into(&mut refined.title);
    refined.title_aliases.clear();
    if pass1.alternate_title.is_some() {
        refined.alternate_title.clone_from(&pass1.alternate_title);
    }
    if let Some(y) = pass1.release_year {
        refined.year = Some(y);
        refined.year_is_title_part = false;
    }
    refined.kind_hint = hint;
    refined
}

async fn run_ai_requery_pass(
    input: &MediaCandidateInput,
    parsed: &ParsedMedia,
    tmdb: &TmdbClient,
    initial_candidates: &[(CandidateMatch, f32)],
    ai_cfg: &AiRecognitionConfig,
    ai_client: &OpenAiClient,
    pass1: &AiDecision,
) -> AiAssistResolution {
    let Some(ref query_title) = pass1.normalized_title else {
        return unresolved_from_decision(
            pass1,
            format!("AI 未能确认唯一作品：{}", pass1.reason),
            initial_candidates.to_vec(),
        );
    };

    let hint = match pass1.media_kind.as_deref() {
        Some("movie") => MediaKindHint::Movie,
        Some("tv") => MediaKindHint::Series,
        _ => parsed.kind_hint,
    };
    let raw_cands = match search_tmdb_with_ai_suggestion(
        tmdb,
        query_title,
        pass1.alternate_title.as_deref(),
        pass1.release_year,
        hint,
    )
    .await
    {
        Ok(c) => c,
        Err(err) => {
            return unresolved_from_decision(
                pass1,
                format!("AI 建议片名「{query_title}」检索 TMDb 失败：{err}"),
                initial_candidates.to_vec(),
            );
        }
    };

    if raw_cands.is_empty() {
        return unresolved_from_decision(
            pass1,
            format!(
                "AI 提炼片名「{query_title}」，但 TMDb 未搜到候选结果（{}）",
                pass1.reason
            ),
            initial_candidates.to_vec(),
        );
    }

    let refined_parsed = build_refined_parsed(parsed, pass1, query_title, hint);
    let refreshed_top5 = match evaluate_candidates(&refined_parsed, &raw_cands) {
        RecognitionDecision::Matched {
            candidate, score, ..
        } => {
            let id = candidate.media_external_id.parse::<u64>().unwrap_or(0);
            if let Ok(details) = fetch_tmdb_work(tmdb, &candidate.media_kind, id).await {
                return AiAssistResolution::Matched {
                    details: Box::new(details),
                    match_route: format!(
                        "L4 AI 纠偏重检 ({:.0}%)",
                        pass1.confidence.max(score) * 100.0
                    ),
                    confidence: pass1.confidence.max(score),
                    reason: format!("{}（AI 纠偏为「{}」）", pass1.reason, query_title),
                    season_override: pass1.season,
                    episode_override: pass1.episode,
                    candidates: vec![(*candidate, score)],
                };
            }
            vec![(*candidate, score)]
        }
        RecognitionDecision::NeedsManualFix { top_candidates, .. } => top_candidates,
    };

    if let Some(matched) = run_ai_pass2_disambiguate(
        input,
        &refined_parsed,
        tmdb,
        &refreshed_top5,
        ai_cfg,
        ai_client,
        pass1,
    )
    .await
    {
        return matched;
    }

    unresolved_from_decision(
        pass1,
        format!(
            "AI 提炼片名「{query_title}」后仍有多个相似候选待人工确认（{}）",
            pass1.reason
        ),
        if refreshed_top5.is_empty() {
            initial_candidates.to_vec()
        } else {
            refreshed_top5
        },
    )
}

async fn search_tmdb_with_ai_suggestion(
    tmdb: &TmdbClient,
    query_title: &str,
    alternate_title: Option<&str>,
    release_year: Option<u16>,
    hint: MediaKindHint,
) -> Result<Vec<CandidateMatch>, MediaError> {
    let mut raw = search_tmdb_by_hint(tmdb, query_title, release_year, hint).await?;
    if raw.is_empty()
        && let Some(alt) = alternate_title
        && let Ok(alt_cands) = search_tmdb_by_hint(tmdb, alt, release_year, hint).await
    {
        raw.extend(alt_cands);
    }
    Ok(raw)
}

async fn run_ai_pass2_disambiguate(
    input: &MediaCandidateInput,
    refined_parsed: &ParsedMedia,
    tmdb: &TmdbClient,
    refreshed_top5: &[(CandidateMatch, f32)],
    ai_cfg: &AiRecognitionConfig,
    ai_client: &OpenAiClient,
    pass1: &AiDecision,
) -> Option<AiAssistResolution> {
    if refreshed_top5.is_empty() {
        return None;
    }
    let pass2 = ai_client
        .assist_recognition(
            &ai_cfg.model,
            &ai_cfg.reasoning_effort,
            &AiRecognitionContext {
                file_name: &input.file_name,
                parent_dir: input.parent_dir.as_deref(),
                grandparent_dir: input.grandparent_dir.as_deref(),
                sibling_names: &input.sibling_names,
                parsed: refined_parsed,
                candidates: refreshed_top5,
            },
        )
        .await
        .ok()?;
    let resolved = try_accept_ai_candidate(
        tmdb,
        &pass2,
        refreshed_top5,
        ai_cfg.min_confidence,
        "L4 AI 复核命中",
        Some(pass1),
    )
    .await?;
    matches!(resolved, AiAssistResolution::Matched { .. }).then_some(resolved)
}

pub(crate) fn library_relative_subpath(root_path: &str, fallback_name: &str) -> PathBuf {
    let trimmed = root_path.trim().trim_start_matches('/');
    let stripped = trimmed.strip_prefix("media/").unwrap_or(trimmed);
    let mut out = PathBuf::new();
    for seg in stripped.split('/') {
        let s = seg.trim();
        if !s.is_empty() && s != "." && s != ".." {
            out.push(s);
        }
    }
    if out.as_os_str().is_empty() {
        let fallback = fallback_name.trim().replace(['/', '\\'], "_");
        out.push(if fallback.is_empty() {
            "library"
        } else {
            &fallback
        });
    }
    out
}

fn strip_video_extension(name: &str) -> &str {
    let stripped = crate::recognize::l0_filter::strip_video_extension(name);
    if stripped.len() != name.len() {
        return stripped;
    }
    if let Some((stem, ext)) = name.rsplit_once('.')
        && !stem.is_empty()
        && matches!(ext.to_ascii_lowercase().as_str(), "m4v" | "strm")
    {
        return stem;
    }
    name
}

fn push_safe_rel_segments(raw_segments: &[&str]) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for seg in raw_segments {
        let s = seg.trim();
        if s.is_empty() || s == "." {
            continue;
        }
        if s == ".." {
            return None;
        }
        out.push(s);
    }
    Some(out)
}

pub(crate) fn resolve_backfill_target(
    row: &CloudMediaFileForStrm,
    proj_root: &Path,
) -> Option<(PathBuf, String, String)> {
    if let Some(after_scheme) = row.local_or_strm_path.strip_prefix("115://") {
        let after_acct = after_scheme
            .split_once('/')
            .map_or(after_scheme, |(_, rest)| rest);
        let parts: Vec<&str> = after_acct.split('/').filter(|s| !s.is_empty()).collect();
        if let Some((last, parent_parts)) = parts.split_last() {
            let rel_dir = push_safe_rel_segments(parent_parts)?;
            let url_filename = row
                .remote_file_name
                .as_deref()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or(last)
                .to_owned();
            let stem = strip_video_extension(&url_filename).to_owned();
            if !stem.is_empty() {
                return Some((rel_dir, stem, url_filename));
            }
        }
    }

    let local_p = Path::new(&row.local_or_strm_path);
    if let Ok(rel_from_proj) = local_p.strip_prefix(proj_root)
        && let Some(raw_name) = rel_from_proj.file_name().and_then(|n| n.to_str())
    {
        let rel_dir = rel_from_proj
            .parent()
            .map_or_else(PathBuf::new, Path::to_path_buf);
        let stem = strip_video_extension(raw_name).to_owned();
        let url_filename = row
            .remote_file_name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(raw_name)
            .to_owned();
        if !stem.is_empty() {
            return Some((rel_dir, stem, url_filename));
        }
    }

    let fallback_dir = library_relative_subpath(
        row.library_root_path.as_deref().unwrap_or(""),
        row.library_name.as_deref().unwrap_or("媒体库"),
    );
    let safe_title = row.title.trim().replace(['/', '\\'], "_");
    let work_folder = match row.release_year {
        Some(y) => format!("{safe_title} ({y}) [tmdbid={}]", row.media_external_id),
        None => format!("{safe_title} [tmdbid={}]", row.media_external_id),
    };
    let rel_dir = fallback_dir.join(work_folder);
    let url_filename = row
        .remote_file_name
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .or_else(|| {
            Path::new(&row.local_or_strm_path)
                .file_name()
                .and_then(|n| n.to_str())
        })?
        .to_owned();
    let stem = strip_video_extension(&url_filename).to_owned();
    (!stem.is_empty()).then_some((rel_dir, stem, url_filename))
}

fn apply_logo_metadata(metadata_json: &mut Value, logo_url: Option<&str>, logo_sha: Option<&str>) {
    let Some(meta) = metadata_json.as_object_mut() else {
        return;
    };
    if let Some(sha) = logo_sha {
        meta.insert("logo_sha".into(), Value::String(sha.to_owned()));
    } else if logo_url.is_none() {
        // Explicit null marks the work checked so background backfill skips TMDb entries without logos.
        meta.insert("logo_sha".into(), Value::Null);
    }
}

fn build_backfill_details(row: &CloudMediaFileForStrm) -> ScrapedMediaDetails {
    ScrapedMediaDetails {
        media_source: row.media_source.clone(),
        media_external_id: row.media_external_id.clone(),
        tmdb_id: row.media_external_id.parse::<u64>().unwrap_or(0),
        media_kind: row.media_kind.clone(),
        title: row.title.clone(),
        original_title: row.original_title.clone(),
        release_year: row.release_year.and_then(|y| u16::try_from(y).ok()),
        content_rating: row.content_rating.clone(),
        overview: row.overview.clone(),
        poster_path: None,
        poster_url: None,
        backdrop_path: None,
        backdrop_url: None,
        logo_path: None,
        logo_url: None,
        origin_countries: row.origin_countries.clone(),
        genre_ids: row.genre_ids.clone(),
        rating_tmdb: row.rating_tmdb,
        imdb_id: row.imdb_id.clone(),
        status: None,
        is_returning: false,
        seasons: Vec::new(),
        cast: Vec::new(),
        metadata_json: row.metadata_json.clone(),
    }
}

fn write_backfill_nfo(
    local_fs: &LocalFsService,
    row: &CloudMediaFileForStrm,
    work_dir: &Path,
    file_stem: &str,
) -> Result<usize, MediaError> {
    let details = build_backfill_details(row);
    let mut count = 0;
    if row.media_kind == "movie" {
        let movie_nfo = work_dir.join("movie.nfo");
        if local_fs.atomic_write_if_changed(&movie_nfo, &render_movie_nfo(&details))? {
            count += 1;
        }
        return Ok(count);
    }

    let show_dir = if work_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_season_dir_name)
    {
        work_dir.parent().unwrap_or(work_dir)
    } else {
        work_dir
    };
    let show_nfo = show_dir.join("tvshow.nfo");
    if local_fs.atomic_write_if_changed(&show_nfo, &render_tvshow_nfo(&details))? {
        count += 1;
    }

    if let (Some(season_number), Some(episode_number)) = (row.ep_season, row.ep_episode) {
        let ep = ScrapedEpisode {
            season_number,
            episode_number,
            name: row.ep_title.clone(),
            overview: row.ep_overview.clone(),
            air_date: row.ep_air_date.map(|d| d.to_string()),
            runtime_sec: row.ep_runtime_sec,
            still_path: None,
            still_url: None,
        };
        let ep_nfo = work_dir.join(format!("{file_stem}.nfo"));
        if local_fs.atomic_write_if_changed(&ep_nfo, &render_episode_nfo(&ep, details.tmdb_id))? {
            count += 1;
        }
    }
    Ok(count)
}

/// Points `input` at where an earlier organize left the cloud file (`move_and_rename` or
/// `moved_to_unrecognized`) and returns its original `(parent_cid, name)` so the new rollback
/// payload can still lead back there. Reverted logs are already back at the original location.
fn apply_current_location(
    log: &OrganizeLogRecord,
    input: &mut MediaCandidateInput,
) -> Option<(String, String)> {
    if log.status == "reverted"
        || !matches!(
            log.action_taken.as_deref(),
            Some("move_and_rename" | "moved_to_unrecognized")
        )
    {
        return None;
    }
    let payload = &log.rollback_payload;
    let field = |key: &str| payload.get(key).and_then(Value::as_str).map(str::to_owned);
    if let Some(parent) = field("target_parent_cid").or_else(|| log.target_parent_cid.clone()) {
        input.parent_cid = Some(parent);
    }
    if let Some(name) = field("target_name").filter(|n| *n != input.file_name) {
        input.current_name = Some(name);
    }
    Some((
        field("source_parent_cid").or_else(|| log.source_parent_cid.clone())?,
        field("source_name").unwrap_or_else(|| input.file_name.clone()),
    ))
}

/// Where an unrecognized cloud file goes: the library's own unrecognized folder, else the
/// workspace one. `None` keeps it in place, which is always the case for a library that leaves
/// its files where they are.
fn unrecognized_target<'a>(
    library: Option<&'a LibraryRecord>,
    workspace: &'a CloudWorkspaceConfig,
) -> Option<&'a str> {
    if library.is_some_and(|l| l.cloud_action == "in_place_keep") {
        return None;
    }
    library
        .and_then(|l| l.unrecognized_cid.as_deref())
        .or(workspace.unrecognized_cid.as_deref())
}

pub(crate) fn prune_empty_media_dirs_with(
    paths: &[String],
    mut try_remove: impl FnMut(&Path) -> bool,
) {
    let mut dirs: Vec<&Path> = paths.iter().filter_map(|p| Path::new(p).parent()).collect();
    dirs.sort_unstable();
    dirs.dedup();
    for dir in dirs {
        if !try_remove(dir) {
            continue;
        }
        let is_season = dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_season_dir_name);
        if is_season && let Some(show) = dir.parent() {
            let _ = try_remove(show);
        }
    }
}

/// Removes the folders that deleting `paths` left empty: the file's own folder, and above it the
/// show folder when that one was a season folder. `remove_dir` refuses non-empty folders, and
/// library roots are never reached.
fn prune_empty_media_dirs(paths: &[String]) {
    prune_empty_media_dirs_with(paths, |dir| std::fs::remove_dir(dir).is_ok());
}

pub(crate) fn is_season_dir_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    let digits = lower
        .strip_prefix("season")
        .or_else(|| lower.strip_prefix('s'))
        .map(str::trim);
    digits.is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
        || lower == "specials"
        || name.starts_with('第') && name.ends_with('季')
}

fn reconstruct_input_from_source_path(source_path: &str) -> MediaCandidateInput {
    let (dir, file_name) = split_dir_and_file(source_path);
    let parts: Vec<&str> = dir
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.ends_with(':'))
        .collect();
    let parent_dir = parts.last().map(|s| (*s).to_owned());
    let grandparent_dir = (parts.len() >= 2).then(|| parts[parts.len() - 2].to_owned());
    MediaCandidateInput {
        file_name,
        full_path: source_path.to_owned(),
        parent_dir,
        grandparent_dir,
        size_bytes: DEFAULT_MIN_MEDIA_BYTES,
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

fn split_dir_and_file(path: &str) -> (String, String) {
    let trimmed = path.trim();
    if let Some((prefix, rest)) = trimmed.split_once("://") {
        let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() <= 1 {
            return (format!("{prefix}://{rest}"), rest.to_owned());
        }
        let file = parts[parts.len() - 1].to_owned();
        let dir = format!("{prefix}://{}", parts[..parts.len() - 1].join("/"));
        return (dir, file);
    }
    match trimmed.rsplit_once('/') {
        Some(("", file)) => ("/".to_owned(), file.to_owned()),
        Some((dir, file)) => (
            dir.trim_end().trim_end_matches('/').trim_end().to_owned(),
            file.to_owned(),
        ),
        None => (String::new(), trimmed.to_owned()),
    }
}

fn audit_with_parsed(
    input: &MediaCandidateInput,
    parsed: &ParsedMedia,
    washing_score: i32,
) -> OrganizeAuditSummary {
    let mut audit = build_base_audit(input);
    audit.title = (!parsed.title.is_empty()).then(|| parsed.title.clone());
    audit.release_year = parsed.year;
    audit.washing_score = Some(washing_score);
    audit.spec_tags = Some(parsed.spec_tags.clone());
    audit.applied_rules.clone_from(&parsed.applied_rules);
    audit
}

fn build_base_audit(input: &MediaCandidateInput) -> OrganizeAuditSummary {
    let (source_dir, source_file) = split_dir_and_file(&input.full_path);
    OrganizeAuditSummary {
        source_file_name: if source_file.is_empty() {
            input.file_name.clone()
        } else {
            source_file
        },
        source_dir,
        file_size_bytes: input.size_bytes,
        ..Default::default()
    }
}

#[allow(clippy::too_many_arguments)]
fn describe_season_rule(
    is_series: bool,
    parsed_season: Option<i32>,
    raw_ep: i32,
    mapped_season: Option<i32>,
    mapped_ep: Option<i32>,
    episode_offset: i32,
    offset_scope: Option<i32>,
    has_tmdb_seasons: bool,
) -> String {
    if !is_series {
        return "电影（无需分季）".to_owned();
    }
    let effective_season = parsed_season.unwrap_or(1);
    let applied_offset = if offset_scope.is_none_or(|scope| scope == effective_season) {
        episode_offset
    } else {
        0
    };
    let offset_note = if applied_offset != 0 {
        format!("（叠加集数偏移 {episode_offset:+}）")
    } else {
        String::new()
    };

    if parsed_season == Some(0) {
        return format!(
            "S00 特别篇（直接归入 Season 00 第 {:02} 集，不参与跨季折算）",
            mapped_ep.unwrap_or(raw_ep.max(1))
        );
    }
    if let Some(explicit_s) = parsed_season
        && explicit_s > 1
    {
        if let (Some(out_s), Some(out_e)) = (mapped_season, mapped_ep)
            && (out_s != explicit_s || out_e != raw_ep.saturating_add(applied_offset))
        {
            return format!(
                "绝对集数跨季折算（原始 S{explicit_s:02}E{raw_ep} 按 TMDb 各季总集数累计 → S{out_s:02}E{out_e:02}）{offset_note}"
            );
        }
        return format!(
            "按显式季号 S{explicit_s:02} 校验归入第 {:02} 集{offset_note}",
            mapped_ep.unwrap_or(raw_ep)
        );
    }
    let out_s = mapped_season.unwrap_or(1);
    let out_e = mapped_ep.unwrap_or(raw_ep);
    if has_tmdb_seasons && out_s > 1 {
        return format!(
            "绝对集数跨季折算（原始第 {raw_ep} 集按 TMDb 各季总集数累计 → S{out_s:02}E{out_e:02}）{offset_note}"
        );
    }
    if parsed_season == Some(1) {
        return format!("显式第 1 季校验匹配（S01E{out_e:02}）{offset_note}");
    }
    format!("缺省季号按 TMDb 分季匹配为 S{out_s:02}E{out_e:02}{offset_note}")
}

fn summarize_series_totals(
    details: &ScrapedMediaDetails,
    aligned_season: Option<i32>,
) -> (Option<i32>, Option<i32>, Option<i32>, Option<String>) {
    if details.media_kind == "movie" {
        return (None, None, None, None);
    }
    let regular: Vec<&crate::scrape::ScrapedSeason> = details
        .seasons
        .iter()
        .filter(|s| s.season_number > 0 && s.episode_count > 0)
        .collect();
    let total_seasons = i32::try_from(regular.len()).ok().filter(|&n| n > 0);
    let total_episodes = if regular.is_empty() {
        None
    } else {
        Some(regular.iter().map(|s| s.episode_count.max(0)).sum())
    };
    let season_episode_count = aligned_season.and_then(|s_num| {
        details
            .seasons
            .iter()
            .find(|s| s.season_number == s_num)
            .map(|s| s.episode_count)
    });
    let series_status = Some(
        match details.status.as_deref() {
            Some("Returning Series" | "In Production") => "连载中",
            Some("Ended") => "已完结",
            Some("Canceled") => "已取消",
            _ if details.is_returning => "连载中",
            _ => "已完结",
        }
        .to_owned(),
    );
    (
        season_episode_count,
        total_seasons,
        total_episodes,
        series_status,
    )
}

/// A video's eligible sidecar text subtitles in display order.
fn planned_sidecars(input: &MediaCandidateInput) -> Vec<(PlannedSubtitle, &CompanionSubtitle)> {
    let eligible: Vec<&CompanionSubtitle> = input
        .companion_subtitles
        .iter()
        .filter(|s| s.is_text_subtitle && s.within_size_limit)
        .collect();
    plan_subtitles(
        &input.file_name,
        eligible.iter().map(|s| s.file_name.as_str()),
    )
    .into_iter()
    .filter_map(|plan| {
        let sub = eligible.iter().find(|s| s.file_name == plan.file_name)?;
        Some((plan, *sub))
    })
    .collect()
}

/// Records a video's eligible sidecar text subtitles (`FR-05`) and returns how many are new or
/// changed; content is fetched lazily on first use.
async fn attach_sidecar_subtitles_tx(
    tx: &mut meridian_db::Transaction<'_, meridian_db::Postgres>,
    media_file_id: Uuid,
    input: &MediaCandidateInput,
) -> Result<u64, meridian_db::DbError> {
    let planned = planned_sidecars(input);
    let rows: Vec<NewSubtitleParams<'_>> = planned
        .iter()
        .map(|(plan, sub)| NewSubtitleParams {
            file_name: &plan.file_name,
            format: plan.format,
            language: plan.language,
            label: &plan.label,
            is_default: plan.is_default,
            sort_order: plan.sort_order,
            size_bytes: i64::try_from(sub.size_bytes).unwrap_or(i64::MAX),
            remote_id: sub.remote_id.as_deref(),
            pickcode: sub.pickcode.as_deref(),
            local_path: sub.local_path.as_deref(),
        })
        .collect();
    SubtitleRepo::insert_for_file_tx(tx, media_file_id, &rows).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scrape::ScrapedSeason;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn mock_tmdb(server: &MockServer) -> TmdbClient {
        TmdbClient::new(
            "fixture",
            &ScraperConfig {
                base_url: Some(server.uri()),
                ..Default::default()
            },
        )
        .unwrap()
    }

    async fn mock_reply(server: &MockServer, verb: &str, endpoint: &str, value: Value, times: u64) {
        Mock::given(method(verb))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(value))
            .expect(times)
            .mount(server)
            .await;
    }

    fn fixture_service() -> MediaPipelineService {
        let pool = PgPool::connect_lazy("postgresql://127.0.0.1/unused").unwrap();
        let vault = Arc::new(SecretVault::new(
            meridian_core::vault::MasterKey::from_bytes([0; 32]),
        ));
        MediaPipelineService::new(
            Arc::new(AppConfig::default()),
            pool.clone(),
            Arc::clone(&vault),
            StoragePool::new(pool, vault),
            LocalFsService::new(vec![]),
        )
    }

    #[tokio::test]
    async fn prewarm_window_shares_work_lookups_and_overlaps_network_wait() {
        async fn mock_series(server: &MockServer, id: i32, title: &str) {
            let delay = std::time::Duration::from_millis(40);
            for (endpoint, body) in [
                (
                    "/search/tv".to_owned(),
                    json!({"results":[{"id":id,"name":title}]}),
                ),
                (
                    format!("/tv/{id}"),
                    json!({"name":title,"seasons":[{"season_number":1,"episode_count":5}]}),
                ),
                (format!("/tv/{id}/season/1"), json!({"episodes":[]})),
            ] {
                let search = endpoint == "/search/tv";
                let mock = Mock::given(method("GET")).and(path(endpoint));
                let mock = if search {
                    mock.and(query_param("query", title))
                } else {
                    mock
                };
                mock.respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(body)
                        .set_delay(delay),
                )
                .expect(2)
                .mount(server)
                .await;
            }
        }
        let server = MockServer::start().await;
        let service = fixture_service();
        let paths = StoragePathsConfig::default_for_roots(&[]);
        let presets = ActivePresets {
            naming: CompiledNamingTemplates::new(&json!({})),
            classify: json!({}),
            washing: json!({}),
        };
        let mut files = Vec::new();
        for id in 1..=8 {
            let title = format!("Fixture Title {id}");
            mock_series(&server, id, &title).await;
            for ep in 1..=5 {
                let mut input = reconstruct_input_from_source_path(&format!(
                    "/fixture/{title}/S01E{ep:02}.mkv"
                ));
                input.size_bytes = 10 * 1024 * 1024;
                files.push(input);
            }
        }
        let start = std::time::Instant::now();
        let tmdb = mock_tmdb(&server);
        for (key, (parsed, slots)) in service.prefetch_groups(&files, &[], &presets, &[], None).0 {
            assert!(
                service
                    .prefetch_work(&tmdb, key, &parsed, &slots)
                    .await
                    .is_some()
            );
        }
        let serial = start.elapsed();
        let start = std::time::Instant::now();
        let mut run = RunState::default();
        service
            .prewarm_scan_window(
                &files,
                &[],
                &presets,
                &mock_tmdb(&server),
                &paths,
                OrganizeActionMode::DryRun,
                None,
                &mut run,
            )
            .await;
        let windowed = start.elapsed();
        assert_eq!(run.l4_cache.len(), 8);
        assert!(
            run.l4_cache
                .values()
                .all(|work| matches!(work, ResolvedWork::Matched { .. }))
        );
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 48, "24 TMDb requests per pass");
        println!(
            "TMDb-only 40 episodes / 8 series, 40ms mock latency: serial {serial:?}, windowed {windowed:?}, {:.2}x",
            serial.as_secs_f64() / windowed.as_secs_f64()
        );
        assert!(windowed < serial);
    }

    #[tokio::test]
    async fn arc_fallback_only_accepts_an_exact_series_title() {
        let server = MockServer::start().await;
        for (query, results) in [
            ("鬼灭之刃 游郭篇", json!([])),
            ("鬼灭之刃", json!([{"id":44,"name":"鬼灭之刃"}])),
        ] {
            Mock::given(method("GET"))
                .and(path("/search/tv"))
                .and(query_param("query", query))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results":results})))
                .expect(1)
                .mount(&server)
                .await;
        }
        let parsed = parse_media_filename("鬼灭之刃 游郭篇 S02E05.mkv", None, None);
        assert_eq!(series_arc_base(&parsed), Some("鬼灭之刃"));
        assert!(
            matches!(resolve_candidates_with_fallbacks(&mock_tmdb(&server), &parsed).await.unwrap(), RecognitionDecision::Matched { candidate, .. } if candidate.media_external_id == "44")
        );
        assert_eq!(
            series_arc_base(&parse_media_filename("Dune - Part 2.2024.mkv", None, None)),
            None
        );
    }

    #[tokio::test]
    async fn bangumi_bridge_uses_an_exact_anime_alias() {
        let server = MockServer::start().await;
        let mut service = fixture_service();
        service.bangumi = BangumiClient::with_base_url(&server.uri());
        mock_reply(&server, "POST", "/v0/search/subjects", json!({"data":[{"id":44,"type":2,"name":"鬼滅の刃","name_cn":"鬼灭之刃","date":"2019-04-06","platform":"TV"}]}), 1).await;
        mock_reply(
            &server,
            "GET",
            "/search/tv",
            json!({"results":[{"id":44,"name":"鬼滅の刃","first_air_date":"2019-04-06"}]}),
            1,
        )
        .await;
        mock_reply(&server, "GET", "/tv/44", json!({"name":"鬼滅の刃","first_air_date":"2019-04-06","genres":[{"id":16,"name":"Animation"}],"origin_country":["JP"]}), 1).await;
        let parsed = parse_media_filename("鬼灭之刃.2019.S01E05.mkv", None, None);
        assert_eq!(
            service
                .bridge_anime_title(&mock_tmdb(&server), &parsed)
                .await
                .unwrap()
                .unwrap()
                .tmdb_id,
            44
        );
    }

    #[test]
    fn named_episode_groups_require_a_unique_folder_match() {
        let hit = |id: &str, name: &str, slot| EpisodeGroupHit {
            group_id: id.into(),
            group_name: "合集顺序".into(),
            group_type: 7,
            part_name: name.into(),
            part_size: 12,
            canonical: slot,
            episode_name: String::new(),
        };
        let groups = [hit("a", "游郭篇", (2, 1)), hit("b", "刀匠村篇", (3, 1))];
        assert_eq!(
            named_episode_group(&groups, "鬼灭之刃 游郭篇")
                .unwrap()
                .canonical,
            (2, 1)
        );
        assert!(named_episode_group(&groups, "合集顺序").is_none());
        assert!(named_episode_group(&groups, "Season 02").is_none());
    }

    #[tokio::test]
    async fn retries_bilingual_alias_after_weak_hit_and_dedupes() {
        let server = MockServer::start().await;
        let weak = json!({"id":1,"name":"Unrelated","first_air_date":"1998-01-01"});
        let exact = json!({"id":2,"name":"DT战士","first_air_date":"1998-01-01","genre_ids":[16]});
        for (title, hits, times) in [
            ("DT战士 DT Eightron", json!([weak.clone()]), 2),
            ("DT战士", json!([weak, exact.clone(), exact]), 1),
        ] {
            Mock::given(method("GET"))
                .and(path("/search/tv"))
                .and(query_param("query", title))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results":hits})))
                .expect(times)
                .mount(&server)
                .await;
        }
        let parsed = parse_media_filename("DT战士.DT.Eightron.1998.S01E24.mkv", None, None);
        assert!(
            matches!(resolve_candidates_with_fallbacks(&mock_tmdb(&server), &parsed).await.unwrap(), RecognitionDecision::Matched { candidate, .. } if candidate.media_external_id == "2")
        );
    }

    #[tokio::test]
    async fn keeps_clear_first_hit_fast_and_same_title_remakes_unresolved() {
        let server = MockServer::start().await;
        mock_reply(
            &server,
            "GET",
            "/search/tv",
            json!({"results":[{"id":1,"name":"Test Show","first_air_date":"1998-01-01"}]}),
            1,
        )
        .await;
        let parsed = parse_media_filename("Test.Show.S01E02.mkv", None, None);
        assert!(matches!(
            resolve_candidates_with_fallbacks(&mock_tmdb(&server), &parsed)
                .await
                .unwrap(),
            RecognitionDecision::Matched { .. }
        ));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        for title in ["Dune 沙丘", "Dune", "沙丘"] {
            Mock::given(method("GET")).and(path("/search/movie")).and(query_param("query", title))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results":[{"id":3,"title":"Dune","release_date":"1984-01-01"},{"id":4,"title":"Dune","release_date":"2021-01-01","popularity":900}]}))).expect(1).mount(&server).await;
        }
        let mut ambiguous = parse_media_filename("Dune 沙丘.mkv", None, None);
        ambiguous.kind_hint = MediaKindHint::Movie;
        assert!(
            matches!(resolve_candidates_with_fallbacks(&mock_tmdb(&server), &ambiguous).await.unwrap(), RecognitionDecision::NeedsManualFix { top_candidates, .. } if top_candidates.len() == 2)
        );
    }

    async fn season_fixture(
        server: &MockServer,
    ) -> (
        TmdbClient,
        ScrapedMediaDetails,
        MediaCandidateInput,
        Vec<SeasonLayoutEntry>,
    ) {
        mock_reply(
            server,
            "GET",
            "/tv/9",
            json!({"id":9,"name":"Test Show","seasons":[]}),
            1,
        )
        .await;
        let tmdb = mock_tmdb(server);
        let details = tmdb.tv_details(9).await.unwrap();
        let input =
            reconstruct_input_from_source_path("/fixtures/Netflix Parts/Test.Show.S04E01.mkv");
        let layout = [1, 2]
            .into_iter()
            .map(|season_number| SeasonLayoutEntry {
                season_number,
                episode_count: 20,
            })
            .collect();
        (tmdb, details, input, layout)
    }

    async fn mock_groups(server: &MockServer, groups: &[(&str, i32)]) {
        let results: Vec<_> = groups
            .iter()
            .map(|(id, _)| json!({"id":id,"name":id,"type":5,"group_count":4,"episode_count":2}))
            .collect();
        mock_reply(
            server,
            "GET",
            "/tv/9/episode_groups",
            json!({"results":results}),
            1,
        )
        .await;
        for &(id, ep) in groups {
            mock_reply(server, "GET", &format!("/tv/episode_group/{id}"), json!({"id":id,"name":id,"type":5,"groups":[{"order":4,"name":"Part 4","episodes":[{"order":0,"season_number":2,"episode_number":ep,"name":"Episode A"},{"order":1,"season_number":2,"episode_number":ep + 1,"name":"Episode B"}]}]}), 1).await;
        }
    }

    fn mock_ai(server: &MockServer) -> (AiRecognitionConfig, OpenAiClient) {
        (
            AiRecognitionConfig {
                enabled: true,
                model: "fixture".into(),
                ..Default::default()
            },
            OpenAiClient::new("fixture", &server.uri(), 10).unwrap(),
        )
    }

    async fn mock_ai_decision(server: &MockServer, decision: &Value) {
        mock_reply(
            server,
            "POST",
            "/v1/chat/completions",
            json!({"choices":[{"message":{"content":decision.to_string()}}]}),
            1,
        )
        .await;
    }

    #[tokio::test]
    async fn maps_episode_groups_without_inventing_canonical_order() {
        let server = MockServer::start().await;
        let (tmdb, details, input, layout) = season_fixture(&server).await;
        mock_groups(&server, &[("NetflixParts", 9), ("DVD", 9)]).await;
        let found = resolve_season_fallback(
            &tmdb,
            &details,
            &input,
            (4, 1),
            &layout,
            None,
            &mut HashMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(found.0, (2, 9));
        assert!(found.1.contains("TMDb 剧集分组"));
    }

    #[tokio::test]
    async fn ai_resolves_conflicting_episode_groups_once_for_a_folder() {
        let server = MockServer::start().await;
        let (tmdb, details, mut input, layout) = season_fixture(&server).await;
        input.parent_dir = Some("Season 04".into());
        mock_groups(&server, &[("NetflixParts", 9), ("DVD", 14)]).await;
        mock_ai_decision(&server, &json!({"mode":"select_group","selected_group_id":"NetflixParts","confidence":0.95,"reason":"目录匹配"})).await;
        let ai = mock_ai(&server);
        let mut cache = HashMap::new();
        for (raw, canonical) in [(1, 9), (2, 10)] {
            let result = resolve_season_fallback(
                &tmdb,
                &details,
                &input,
                (4, raw),
                &layout,
                Some(&ai),
                &mut cache,
            )
            .await
            .unwrap();
            assert_eq!(result.0, (2, canonical));
        }
    }

    #[tokio::test]
    async fn ai_slot_must_be_in_canonical_bounds() {
        for episode in [9, 200] {
            let server = MockServer::start().await;
            let (tmdb, details, input, layout) = season_fixture(&server).await;
            mock_groups(&server, &[]).await;
            mock_ai_decision(&server, &json!({"mode":"map_slot","season":2,"episode":episode,"confidence":0.95,"reason":"连续集号"})).await;
            let found = resolve_season_fallback(
                &tmdb,
                &details,
                &input,
                (4, 1),
                &layout,
                Some(&mock_ai(&server)),
                &mut HashMap::new(),
            )
            .await;
            assert_eq!(found.map(|r| r.0), (episode == 9).then_some((2, 9)));
        }
    }

    /// `MERIDIAN_REIDENTIFY_TEST_DATABASE_URL=… cargo test -p meridian-media -- --ignored stale_node`.
    #[tokio::test]
    #[ignore = "needs an empty database in MERIDIAN_REIDENTIFY_TEST_DATABASE_URL"]
    #[allow(clippy::too_many_lines)]
    async fn reidentify_survives_a_stale_node_in_the_snapshot() {
        let url = std::env::var("MERIDIAN_REIDENTIFY_TEST_DATABASE_URL").unwrap();
        let pool = PgPool::connect(&url).await.unwrap();
        meridian_db::MIGRATOR.run(&pool).await.unwrap();
        let server = MockServer::start().await;
        Mock::given(path("/movie/603"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 603, "title": "The Matrix", "original_title": "The Matrix",
                "release_date": "1999-03-30"
            })))
            .mount(&server)
            .await;
        let vault = Arc::new(SecretVault::new(
            meridian_core::vault::MasterKey::from_bytes([0; 32]),
        ));
        SecretRepo::upsert_scoped_secret(
            &pool,
            &vault,
            SecretScope::System,
            TMDB_SECRET_PURPOSE,
            b"fixture",
        )
        .await
        .unwrap();
        let scraper = ScraperConfig {
            base_url: Some(server.uri()),
            ..Default::default()
        };
        let paths = StoragePathsConfig {
            external_export_enabled: false,
            ..StoragePathsConfig::default_for_roots(&[])
        };
        for (key, value) in [
            (SCRAPER_SETTINGS_KEY, json!(scraper)),
            (STORAGE_PATHS_KEY, json!(paths)),
        ] {
            SystemSettingsRepo::upsert_json(&pool, key, &value, None)
                .await
                .unwrap();
        }
        let service = MediaPipelineService::new(
            Arc::new(AppConfig::default()),
            pool.clone(),
            Arc::clone(&vault),
            StoragePool::new(pool.clone(), vault),
            LocalFsService::new(vec![]),
        );

        let account: Uuid = sqlx::query_scalar("INSERT INTO storage_accounts (driver_type, display_name, account_role) VALUES ('p115', 'fixtures', 'primary') RETURNING id")
            .fetch_one(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO libraries (name, media_kind, root_path) VALUES ('m', 'movie', '/m')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let sha1 = "A".repeat(40);
        let share_node = MediaRepo::upsert_share_nodes_batch(
            &pool,
            account,
            "code",
            None,
            &[meridian_db::BatchShareNodeItem {
                file_id: 1,
                sha1: Some(&sha1),
                name: "The.Matrix.1999.iso",
                size_bytes: 7_000_000_000,
            }],
        )
        .await
        .unwrap()["share:code:1"];
        let mut input = reconstruct_input_from_source_path("115://a/share/The.Matrix.1999.iso");
        input.size_bytes = 7_000_000_000;
        input.sha1 = Some(sha1.clone());
        input.storage_account_id = Some(account);
        input.storage_node_id = Some(share_node);
        let log = OrganizeRepo::create(
            &pool,
            NewOrganizeLogParams {
                source_path: &input.full_path,
                target_path: None,
                media_item_id: None,
                media_file_id: None,
                status: "needs_manual_fix",
                error_message: None,
                parse_snapshot: &json!({ "input": input }),
                source_parent_cid: None,
                source_remote_id: None,
                target_parent_cid: None,
                target_remote_id: None,
                action_taken: None,
                rollback_payload: &json!({}),
                share_storage_node_id: Some(share_node),
            },
        )
        .await
        .unwrap()
        .id;
        let current_node = || async {
            sqlx::query_as::<_, (Uuid, Option<Uuid>)>(
                "SELECT id, storage_node_id FROM media_files WHERE is_current",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        let matrix = || ExternalAnchor::Tmdb(603);

        // Indexed from the share, then saved to the drive: the share node is gone.
        let first = service
            .reidentify_log(log, matrix(), "movie")
            .await
            .unwrap();
        assert_eq!(first.status, "indexed");
        meridian_db::LibraryPreviewRepo::relink_to_saved_file(
            &pool,
            share_node,
            account,
            &meridian_db::SavedCloudFile {
                remote_id: "900",
                parent_cid: "800",
                pickcode: Some("pc"),
                sha1: Some(&sha1),
                name: "The Matrix (1999).iso",
                size_bytes: 7_000_000_000,
            },
        )
        .await
        .unwrap();
        let saved = current_node().await[0].1.unwrap();
        assert_ne!(saved, share_node);
        let again = service
            .reidentify_log(log, matrix(), "movie")
            .await
            .unwrap();
        assert_eq!(again.status, "indexed");
        assert_eq!(current_node().await[0].1, Some(saved));

        // What the old failure left behind: no library file, and the share node in the snapshot.
        let break_log = |input: MediaCandidateInput| {
            let pool = pool.clone();
            async move {
                sqlx::query("DELETE FROM media_files")
                    .execute(&pool)
                    .await
                    .unwrap();
                OrganizeRepo::set_snapshot_input(&pool, log, &json!(input))
                    .await
                    .unwrap();
                OrganizeRepo::mark_failed(&pool, log, "fkey").await.unwrap();
            }
        };
        break_log(input.clone()).await;
        let healed = service
            .reidentify_log(log, matrix(), "movie")
            .await
            .unwrap();
        assert_eq!(healed.status, "indexed");
        assert_eq!(current_node().await[0].1, Some(saved));

        // A drive file whose row was dropped gets it back, unless its account is gone too.
        let mut drive = input.clone();
        drive.remote_id = Some("901".to_owned());
        let record = OrganizeRepo::get(&pool, log).await.unwrap().unwrap();
        let mut failed = record.clone();
        failed.status = "failed_retry".to_owned();
        let node = service
            .live_storage_node(&failed, &drive, share_node)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(node, saved);
        let stored = MediaRepo::get_storage_node(&pool, node).await.unwrap();
        assert_eq!(stored.unwrap().remote_id, "901");
        drive.storage_account_id = Some(Uuid::now_v7());
        assert_eq!(
            service
                .live_storage_node(&failed, &drive, share_node)
                .await
                .unwrap(),
            None
        );
        // A duplicate's `media_file_id` is another file, never a source for its own node.
        failed.status = "duplicate".to_owned();
        failed.media_file_id = record.media_file_id;
        let mut other = input.clone();
        other.sha1 = Some("B".repeat(40));
        assert_eq!(
            service
                .live_storage_node(&failed, &other, share_node)
                .await
                .unwrap(),
            None
        );

        // Nothing left to store it under: the library keeps what it has.
        sqlx::query("DELETE FROM storage_nodes")
            .execute(&pool)
            .await
            .unwrap();
        let before = current_node().await;
        assert_eq!((before.len(), before[0].1), (1, None));
        let err = service
            .reidentify_log(log, matrix(), "movie")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("重新扫描"), "{err}");
        assert_eq!(current_node().await, before);
        let kept = OrganizeRepo::get(&pool, log).await.unwrap().unwrap();
        assert_eq!(kept.status, "indexed");

        // Scanned again after its account was removed and added back, the file belongs to the
        // same entry; one the library has on disk is still a duplicate.
        let entry = before[0].0;
        for (remote_id, path, sha1, status) in [
            (
                "902",
                "115://gone/m/The Matrix.iso",
                Some(sha1.clone()),
                "indexed",
            ),
            ("903", "/strm/m/The Matrix.strm", None, "indexed"),
            ("904", "/m/The Matrix.iso", Some(sha1.clone()), "duplicate"),
        ] {
            sqlx::query("UPDATE media_files SET storage_node_id = NULL, local_or_strm_path = $1")
                .bind(path)
                .execute(&pool)
                .await
                .unwrap();
            let node = MediaRepo::upsert_storage_node(
                &pool,
                UpsertStorageNodeParams {
                    account_id: account,
                    parent_node_id: None,
                    remote_id,
                    pickcode: Some("pc"),
                    sha1: sha1.as_deref(),
                    name: "The Matrix.iso",
                    is_dir: false,
                    size_bytes: 7_000_000_000,
                    remote_mtime: None,
                },
            )
            .await
            .unwrap()
            .id;
            let mut found = input.clone();
            found.full_path = "115://back/m/The Matrix.iso".to_owned();
            found.remote_id = Some(remote_id.to_owned());
            found.sha1 = sha1;
            found.storage_node_id = Some(node);
            OrganizeRepo::set_snapshot_input(&pool, log, &json!(found))
                .await
                .unwrap();
            // No file of its own, or re-identifying would remove the entry first.
            sqlx::query(
                "UPDATE organize_logs SET media_file_id = NULL, status = 'needs_manual_fix'",
            )
            .execute(&pool)
            .await
            .unwrap();
            let outcome = service
                .reidentify_log(log, matrix(), "movie")
                .await
                .unwrap();
            assert_eq!(outcome.status, status, "{path}");
            let linked = (status == "indexed").then_some(node);
            assert_eq!(current_node().await, vec![(entry, linked)], "{path}");
        }
    }

    /// A pipeline over `inbox` and `library` in a new temporary folder, with `server` as `TMDb`.
    async fn local_pipeline(pool: &PgPool, server: &MockServer) -> (MediaPipelineService, PathBuf) {
        let vault = Arc::new(SecretVault::new(
            meridian_core::vault::MasterKey::from_bytes([0; 32]),
        ));
        SecretRepo::upsert_scoped_secret(
            pool,
            &vault,
            SecretScope::System,
            TMDB_SECRET_PURPOSE,
            b"fixture",
        )
        .await
        .unwrap();
        let root = std::env::temp_dir().join(format!("meridian-upgrade-{}", Uuid::now_v7()));
        let (inbox, library) = (root.join("inbox"), root.join("library"));
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        let scraper = ScraperConfig {
            base_url: Some(server.uri()),
            ..Default::default()
        };
        let paths = StoragePathsConfig {
            external_export_enabled: false,
            cache_images_dir: root.join("images").display().to_string(),
            ..StoragePathsConfig::default_for_roots(&[])
        };
        for (key, value) in [
            (SCRAPER_SETTINGS_KEY, json!(scraper)),
            (STORAGE_PATHS_KEY, json!(paths)),
        ] {
            SystemSettingsRepo::upsert_json(pool, key, &value, None)
                .await
                .unwrap();
        }
        let service = MediaPipelineService::new(
            Arc::new(AppConfig::default()),
            pool.clone(),
            Arc::clone(&vault),
            StoragePool::new(pool.clone(), vault),
            LocalFsService::new(vec![root.clone()]),
        );
        (service, root)
    }

    /// `MERIDIAN_UPGRADE_TEST_DATABASE_URL=… cargo test -p meridian-media -- --ignored takes_over`.
    #[tokio::test]
    #[ignore = "needs an empty database in MERIDIAN_UPGRADE_TEST_DATABASE_URL"]
    #[allow(clippy::too_many_lines)]
    async fn a_better_version_takes_over_metadata_and_progress() {
        let url = std::env::var("MERIDIAN_UPGRADE_TEST_DATABASE_URL").unwrap();
        let pool = PgPool::connect(&url).await.unwrap();
        meridian_db::MIGRATOR.run(&pool).await.unwrap();
        let server = MockServer::start().await;
        Mock::given(path("/movie/603"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 603, "title": "The Matrix", "original_title": "The Matrix",
                "release_date": "1999-03-30", "overview": "A hacker."
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (service, root) = local_pipeline(&pool, &server).await;
        let (inbox, library) = (root.join("inbox"), root.join("library"));
        sqlx::query("INSERT INTO libraries (name, media_kind, root_path, delivery_mode, cloud_action) VALUES ('m', 'movie', $1, 'hardlink', 'hardlink')")
            .bind(library.display().to_string())
            .execute(&pool)
            .await
            .unwrap();
        let scan = |name: &str| {
            let file = std::fs::File::create(inbox.join(name)).unwrap();
            file.set_len(DEFAULT_MIN_MEDIA_BYTES * 2).unwrap();
            let req = OrganizeScanRequest {
                source_mode: ScanSourceMode::LocalDir,
                action_mode: OrganizeActionMode::Organize,
                library_id: None,
                account_id: None,
                remote_cid: None,
                local_dir: Some(inbox.display().to_string()),
                max_items: 10,
                run_probe: Some(false),
                share: None,
                work: None,
            };
            let service = service.clone();
            async move { service.run_scan_and_organize(req, None).await.unwrap() }
        };

        let first = scan("The.Matrix.1999.720p.WEB-DL.H264.{tmdb-603}.mkv").await;
        assert_eq!(first.indexed, 1, "{:?}", first.items);
        assert!(first.replaced_file_ids.is_empty());
        let current = || async {
            sqlx::query_as::<_, (Uuid, Uuid, String)>(
                "SELECT id, media_item_id, local_or_strm_path FROM media_files WHERE is_current",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        let (old, item, old_path) = current().await.remove(0);
        sqlx::query("UPDATE media_items SET poster_path = 'p', updated_at = 'epoch'")
            .execute(&pool)
            .await
            .unwrap();
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO users (username, password_hash, role) VALUES ('u', 'x', 'member') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO playback_progress (user_id, media_file_id, position_ms, duration_ms) VALUES ($1, $2, 42, 100)")
            .bind(user)
            .bind(old)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO acquisitions (media_item_id, release_name, link, downloader_plugin_id, status) VALUES ($1, 'r', 'l', 'x', 'done')")
            .bind(item)
            .execute(&pool)
            .await
            .unwrap();
        std::fs::remove_file(inbox.join("The.Matrix.1999.720p.WEB-DL.H264.{tmdb-603}.mkv"))
            .unwrap();

        // The mock knows no search: the file is recognised by the library alone.
        let second = scan("The.Matrix.1999.2160p.UHD.BluRay.REMUX.HEVC.mkv").await;
        assert_eq!(second.indexed, 1, "{:?}", second.items);
        assert_eq!(second.replaced_file_ids, [old]);
        let now = current().await;
        assert_eq!((now.len(), now[0].1), (1, item));
        assert_ne!(now[0].0, old);
        let (poster, untouched): (Option<String>, bool) = sqlx::query_as(
            "SELECT poster_path, updated_at = 'epoch' FROM media_items WHERE id = $1",
        )
        .bind(item)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((poster.as_deref(), untouched), (Some("p"), true));
        let position: i64 = sqlx::query_scalar(
            "SELECT position_ms FROM playback_progress WHERE media_file_id = $1",
        )
        .bind(now[0].0)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(position, 42);

        let removed = service
            .execute_dedup(&[format!("file:{old}")])
            .await
            .unwrap();
        assert!(removed[0].ok, "{removed:?}");
        assert!(!Path::new(&old_path).exists());
        assert!(Path::new(&now[0].2).exists());
        assert_eq!(current().await, now);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_chosen_works_folder_names_it() {
        let mut work = ChosenWork {
            tmdb_id: 4321,
            title: "某剧: 第一/二部 [测试]".to_owned(),
            year: Some(2020),
            movie: false,
            season: Some(2),
        };
        assert_eq!(
            work.folder_name(),
            "某剧 第一 二部 测试 (2020) S02 [tmdbid=4321]"
        );
        let path = format!("115://a/{}/03.mkv", work.folder_name());
        let input = reconstruct_input_from_source_path(&path);
        let parsed = parse_media_filename(&input.file_name, input.parent_dir.as_deref(), None);
        assert_eq!(parsed.season, Some(2), "{parsed:?}");
        assert_eq!(parsed.episodes, [3], "{parsed:?}");
        work.title = "很".repeat(200);
        assert!(work.folder_name().ends_with("S02 [tmdbid=4321]"));
        assert!(work.folder_name().len() <= 255);
    }

    /// `MERIDIAN_CHOSEN_TEST_DATABASE_URL=… cargo test -p meridian-media -- --ignored chosen`.
    #[tokio::test]
    #[ignore = "needs an empty database in MERIDIAN_CHOSEN_TEST_DATABASE_URL"]
    async fn files_go_to_the_chosen_work_whatever_their_names() {
        let url = std::env::var("MERIDIAN_CHOSEN_TEST_DATABASE_URL").unwrap();
        let pool = PgPool::connect(&url).await.unwrap();
        meridian_db::MIGRATOR.run(&pool).await.unwrap();
        // It knows no search, so a name can lead nowhere.
        let server = MockServer::start().await;
        Mock::given(path("/tv/4321"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 4321, "name": "某剧", "original_name": "Some Show",
                "first_air_date": "2020-01-01",
                "seasons": [
                    { "season_number": 1, "episode_count": 12 },
                    { "season_number": 2, "episode_count": 10 }
                ]
            })))
            .mount(&server)
            .await;
        let (service, root) = local_pipeline(&pool, &server).await;
        sqlx::query("INSERT INTO libraries (name, media_kind, root_path, delivery_mode, cloud_action) VALUES ('t', 'tv', $1, 'hardlink', 'hardlink')")
            .bind(root.join("library").display().to_string())
            .execute(&pool)
            .await
            .unwrap();
        for name in [
            "Another.Show.E03.1080p.mkv",
            "Another.Show.S01E04.1080p.mkv",
        ] {
            let file = std::fs::File::create(root.join("inbox").join(name)).unwrap();
            file.set_len(DEFAULT_MIN_MEDIA_BYTES * 2).unwrap();
        }
        let report = service
            .run_scan_and_organize(
                OrganizeScanRequest {
                    source_mode: ScanSourceMode::LocalDir,
                    action_mode: OrganizeActionMode::Organize,
                    library_id: None,
                    account_id: None,
                    remote_cid: None,
                    local_dir: Some(root.join("inbox").display().to_string()),
                    max_items: 10,
                    run_probe: Some(false),
                    share: None,
                    work: Some(ChosenWork {
                        tmdb_id: 4321,
                        title: "某剧".to_owned(),
                        year: Some(2020),
                        movie: false,
                        season: Some(2),
                    }),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(report.indexed, 2, "{:?}", report.items);
        let slots: Vec<(String, i32, i32)> = sqlx::query_as(
            "SELECT i.title, e.season_number, e.episode_number FROM media_files f \
             JOIN media_items i ON i.id = f.media_item_id \
             JOIN media_episodes e ON e.id = f.episode_id ORDER BY 2, 3",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        // A season in the name counts; the chosen one stands in where there is none.
        assert_eq!(
            slots,
            [("某剧".to_owned(), 1, 4), ("某剧".to_owned(), 2, 3)]
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn legacy_index_only_mode_reads_as_organize() {
        let mode: OrganizeActionMode = serde_json::from_value(json!("index_only")).unwrap();
        assert_eq!(mode, OrganizeActionMode::Organize);
        assert_eq!(json!(OrganizeActionMode::Organize), json!("organize"));
    }

    fn moved_log(status: &str, action: &str, payload: Value) -> OrganizeLogRecord {
        OrganizeLogRecord {
            id: Uuid::nil(),
            source_path: "115://a/待整理/Wrong.Name.2019.mkv".to_owned(),
            target_path: None,
            media_item_id: None,
            media_file_id: None,
            status: status.to_owned(),
            error_message: None,
            parse_snapshot: json!({}),
            workflow_run_id: None,
            source_parent_cid: Some("100".to_owned()),
            source_remote_id: Some("9".to_owned()),
            target_parent_cid: Some("300".to_owned()),
            target_remote_id: Some("9".to_owned()),
            action_taken: Some(action.to_owned()),
            rollback_payload: payload,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn reidentify_starts_from_where_the_file_was_moved() {
        let payload = json!({
            "source_parent_cid": "100", "source_name": "Wrong.Name.2019.mkv",
            "target_parent_cid": "200", "target_name": "错误片名 (2019).mkv",
        });
        let mut input = reconstruct_input_from_source_path("115://a/待整理/Wrong.Name.2019.mkv");
        input.parent_cid = Some("100".to_owned());
        let origin = apply_current_location(
            &moved_log("indexed", "move_and_rename", payload),
            &mut input,
        );
        assert_eq!(input.parent_cid.as_deref(), Some("200"));
        assert_eq!(input.current_name.as_deref(), Some("错误片名 (2019).mkv"));
        // Parsing still sees the original name; undo still leads to the original folder.
        assert_eq!(input.file_name, "Wrong.Name.2019.mkv");
        assert_eq!(
            origin,
            Some(("100".to_owned(), "Wrong.Name.2019.mkv".to_owned()))
        );
    }

    #[test]
    fn reidentify_keeps_location_of_unmoved_or_reverted_files() {
        let payload = json!({ "target_parent_cid": "200", "target_name": "x.mkv", "source_parent_cid": "100" });
        for log in [
            moved_log("reverted", "move_and_rename", payload.clone()),
            moved_log("indexed", "index_only", payload),
        ] {
            let mut input = reconstruct_input_from_source_path("/m/Wrong.Name.2019.mkv");
            input.parent_cid = Some("100".to_owned());
            assert_eq!(apply_current_location(&log, &mut input), None);
            assert_eq!(input.parent_cid.as_deref(), Some("100"));
            assert_eq!(input.current_name, None);
        }
        // Unrecognized moves keep the name, and fall back to the log columns.
        let mut input = reconstruct_input_from_source_path("/m/Wrong.Name.2019.mkv");
        let origin = apply_current_location(
            &moved_log("needs_manual_fix", "moved_to_unrecognized", json!({})),
            &mut input,
        );
        assert_eq!(input.parent_cid.as_deref(), Some("300"));
        assert_eq!(input.current_name, None);
        assert_eq!(
            origin,
            Some(("100".to_owned(), "Wrong.Name.2019.mkv".to_owned()))
        );
    }

    #[test]
    fn season_folders_are_recognized() {
        for name in ["Season 01", "season 1", "S02", "Specials", "第2季"] {
            assert!(is_season_dir_name(name), "{name}");
        }
        for name in ["电影", "Sherlock (2010)", "Show S01", "Season", "S"] {
            assert!(!is_season_dir_name(name), "{name}");
        }
    }

    #[test]
    fn pruning_only_removes_empty_media_folders() {
        let root = std::env::temp_dir().join(format!("mrd-prune-{}", Uuid::new_v4()));
        let season = root.join("剧集/Wrong Show (2019)/Season 01");
        let movie = root.join("电影/Wrong Movie (2019)");
        let kept = root.join("电影/Kept (2020)");
        for d in [&season, &movie, &kept] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(kept.join("movie.nfo"), b"x").expect("write");
        let gone = |d: &Path| d.join("f.strm").display().to_string();
        prune_empty_media_dirs(&[gone(&season), gone(&movie), gone(&kept)]);
        assert!(!season.exists() && !root.join("剧集/Wrong Show (2019)").exists());
        assert!(root.join("剧集").exists(), "library root stays");
        assert!(!movie.exists() && root.join("电影").exists());
        assert!(kept.exists(), "non-empty folder stays");
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn split_dir_and_file_handles_local_cloud_and_breadcrumbs() {
        assert_eq!(
            split_dir_and_file("/media/少儿/Bluey.S01E01.mkv"),
            ("/media/少儿".to_owned(), "Bluey.S01E01.mkv".to_owned())
        );
        assert_eq!(
            split_dir_and_file("115://acc1/电影/华语电影/流浪地球2.mkv"),
            (
                "115://acc1/电影/华语电影".to_owned(),
                "流浪地球2.mkv".to_owned()
            )
        );
        assert_eq!(
            split_dir_and_file("115 网盘根目录 / Meridian媒体库/剧集/国产剧/庆余年.mkv"),
            (
                "115 网盘根目录 / Meridian媒体库/剧集/国产剧".to_owned(),
                "庆余年.mkv".to_owned()
            )
        );
    }

    #[test]
    fn season_rule_and_series_totals_reflect_layout() {
        assert!(
            describe_season_rule(true, Some(3), 78, Some(3), Some(1), 0, None, true)
                .contains("S03E78 按 TMDb 各季总集数累计 → S03E01")
        );
        assert_eq!(
            describe_season_rule(false, None, 1, None, None, 0, None, false),
            "电影（无需分季）"
        );
        let rollover = describe_season_rule(true, None, 29, Some(2), Some(5), 0, None, true);
        assert!(rollover.contains("绝对集数跨季折算"));
        assert!(rollover.contains("S02E05"));

        let explicit_offset =
            describe_season_rule(true, Some(2), 1, Some(2), Some(13), 12, Some(2), true);
        assert!(explicit_offset.contains("显式季号 S02"));
        assert!(explicit_offset.contains("+12"));

        let details = ScrapedMediaDetails {
            media_source: "tmdb".to_owned(),
            media_external_id: "123".to_owned(),
            tmdb_id: 123,
            media_kind: "tv".to_owned(),
            title: "Test".to_owned(),
            original_title: None,
            release_year: Some(2024),
            content_rating: None,
            overview: None,
            poster_path: None,
            poster_url: None,
            backdrop_path: None,
            backdrop_url: None,
            logo_path: None,
            logo_url: None,
            origin_countries: vec!["JP".to_owned()],
            genre_ids: vec![16],
            rating_tmdb: Some(8.5),
            imdb_id: None,
            status: Some("Ended".to_owned()),
            is_returning: false,
            seasons: vec![
                ScrapedSeason {
                    season_number: 0,
                    name: Some("Specials".to_owned()),
                    episode_count: 2,
                    overview: None,
                    poster_path: None,
                    poster_url: None,
                },
                ScrapedSeason {
                    season_number: 1,
                    name: Some("Season 1".to_owned()),
                    episode_count: 24,
                    overview: None,
                    poster_path: None,
                    poster_url: None,
                },
                ScrapedSeason {
                    season_number: 2,
                    name: Some("Season 2".to_owned()),
                    episode_count: 12,
                    overview: None,
                    poster_path: None,
                    poster_url: None,
                },
            ],
            cast: Vec::new(),
            metadata_json: json!({}),
        };

        let (s_cnt, tot_s, tot_e, status) = summarize_series_totals(&details, Some(2));
        assert_eq!(s_cnt, Some(12));
        assert_eq!(tot_s, Some(2));
        assert_eq!(tot_e, Some(36));
        assert_eq!(status.as_deref(), Some("已完结"));
    }
}
