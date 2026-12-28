//! Metadata scraping, deduplicated content-addressed image caching, and NFO parsing/rendering.

pub mod ai_translate;
pub mod bangumi;
pub mod chart_match;
pub mod imagestore;
pub mod mdblist;
pub mod nfo;
pub mod thumbhash;
pub mod tmdb;

pub use ai_translate::{
    AiTranslateMediaReport, MetadataTranslationOutput, MetadataTranslationRequest,
    TranslatedCastItem, TranslatedEpisodeItem, TranslatedSeasonItem, TranslationCastInput,
    TranslationEpisodeInput, TranslationSeasonInput, clean_opt, collect_cast_translation_inputs,
    merge_translated_metadata_json, needs_chinese_translation, parse_translation_output_json,
    translate_work_if_needed,
};
pub use bangumi::{BangumiClient, BangumiRankedSubject, BangumiSubject, find_tmdb_for_bangumi};
pub use chart_match::find_tmdb_by_title;
pub use imagestore::{ImageStore, ImageVariant, PrewarmReport};
pub use mdblist::{MDBLIST_BATCH, MdblistClient, MdblistError};
pub use nfo::{parse_nfo_ids, render_episode_nfo, render_movie_nfo, render_tvshow_nfo};
pub use tmdb::{
    DiscoverChartItem, DiscoverFilter, ScrapedCastMember, ScrapedEpisode, ScrapedMediaDetails,
    ScrapedSeason, ScraperConfig, TmdbClient, TmdbProbeResult,
};
