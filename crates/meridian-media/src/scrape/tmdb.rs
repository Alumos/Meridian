//! Rate-limited `TMDb` v3/v4 metadata client with URL key redaction and bounded detail cache (`DOC-08` §2.1).

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use moka::future::Cache;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Semaphore};

use meridian_db::{SeasonTotal, SeriesProgressRecord};
use time::format_description::well_known::Iso8601;
use time::{Date, OffsetDateTime};

use crate::error::MediaError;
use crate::recognize::types::CandidateMatch;

const DETAIL_CACHE_CAPACITY: u64 = 256;
/// Searches and season listings repeat once per episode during a series import.
const LOOKUP_CACHE_CAPACITY: u64 = 512;
const LOOKUP_CACHE_TTL: Duration = Duration::from_mins(20);
const MAX_CONCURRENT_REQUESTS: usize = 8;
const WINDOW_DURATION: Duration = Duration::from_secs(10);
const WINDOW_MAX_REQUESTS: usize = 40;
const DEFAULT_TMDB_BASE_URL: &str = "https://api.themoviedb.org/3";
const DEFAULT_TMDB_IMAGE_BASE_URL: &str = "https://image.tmdb.org/t/p";

/// Stored `TMDb` scraper configuration (secret API key itself resides in `secret_vault`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScraperConfig {
    pub language: String,
    pub base_url: Option<String>,
    pub image_base_url: Option<String>,
}

impl Default for ScraperConfig {
    fn default() -> Self {
        Self {
            language: "zh-CN".to_owned(),
            base_url: None,
            image_base_url: None,
        }
    }
}

impl ScraperConfig {
    /// Trims whitespace and applies default URLs / language.
    #[must_use]
    pub fn normalize(self) -> Self {
        let language = {
            let trimmed = self.language.trim();
            if trimmed.is_empty() {
                "zh-CN".to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        let clean_url = |opt: Option<String>, default: &str| {
            opt.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default)
                .trim_end_matches('/')
                .to_owned()
        };
        Self {
            language,
            base_url: Some(clean_url(self.base_url, DEFAULT_TMDB_BASE_URL)),
            image_base_url: Some(clean_url(self.image_base_url, DEFAULT_TMDB_IMAGE_BASE_URL)),
        }
    }
}

/// Normalized discovery / trending chart card returned from `TMDb`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverChartItem {
    pub tmdb_id: u64,
    pub media_kind: String,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<u16>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub rating_tmdb: Option<f32>,
    pub genre_ids: Vec<i32>,
    pub popularity: Option<f32>,
    /// Position on a ranked external chart (Bangumi).
    #[serde(default)]
    pub rank: Option<u32>,
    #[serde(default)]
    pub bangumi_id: Option<u64>,
    #[serde(default)]
    pub rating_bangumi: Option<f32>,
    #[serde(default)]
    pub external_url: Option<String>,
    /// Still being looked up on `TMDb`; asking again soon may bring the details.
    #[serde(default)]
    pub matching: bool,
}

/// Dimensions of a filtered `TMDb` discover query; values are validated by the caller.
#[derive(Debug, Clone)]
pub struct DiscoverFilter {
    /// `movie`, `tv` or `anime` (TV restricted to animation).
    pub kind: &'static str,
    pub genre: Option<u32>,
    /// Genres left out, such as variety shows on a chart of dramas.
    pub without_genres: Vec<u32>,
    /// `TMDb` networks, any of which may have aired it (series only).
    pub networks: Vec<u32>,
    /// Only series with an episode since that day.
    pub aired_since: Option<time::Date>,
    /// ISO 3166-1 country of origin.
    pub region: Option<String>,
    pub year: Option<u16>,
    /// `popular`, `rating` or `newest`.
    pub sort: &'static str,
}

/// Connectivity test result returned by `POST /api/v1/settings/scraper/test`.
#[derive(Debug, Clone, Serialize)]
pub struct TmdbProbeResult {
    pub ok: bool,
    pub auth_mode: String,
    pub language: String,
    pub sample_title: Option<String>,
    pub message: String,
}

/// Cast member metadata extracted from `TMDb` credits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrapedCastMember {
    pub id: u64,
    pub name: String,
    pub character: Option<String>,
    pub profile_path: Option<String>,
    pub profile_url: Option<String>,
    pub order: u32,
}

/// Episode metadata returned for a TV/Anime season.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrapedEpisode {
    pub season_number: i32,
    pub episode_number: i32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub runtime_sec: Option<i32>,
    pub still_path: Option<String>,
    pub still_url: Option<String>,
}

/// Season summary returned for TV/Anime works.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrapedSeason {
    pub season_number: i32,
    pub name: Option<String>,
    pub episode_count: i32,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub poster_url: Option<String>,
}

/// Normalized full media metadata fetched from `TMDb`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrapedMediaDetails {
    pub media_source: String,
    pub media_external_id: String,
    pub tmdb_id: u64,
    pub media_kind: String,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<u16>,
    pub content_rating: Option<String>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_path: Option<String>,
    pub backdrop_url: Option<String>,
    #[serde(default)]
    pub logo_path: Option<String>,
    #[serde(default)]
    pub logo_url: Option<String>,
    pub origin_countries: Vec<String>,
    pub genre_ids: Vec<i32>,
    pub rating_tmdb: Option<f32>,
    pub imdb_id: Option<String>,
    pub status: Option<String>,
    pub is_returning: bool,
    pub seasons: Vec<ScrapedSeason>,
    pub cast: Vec<ScrapedCastMember>,
    pub metadata_json: Value,
}

/// An alternate episode order published by `TMDb` for a series.
#[derive(Debug, Clone, Deserialize)]
pub struct TmdbEpisodeGroupSummary {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub group_type: u8,
    pub group_count: usize,
    pub episode_count: usize,
}

/// Alternate groups, each containing the canonical season and episode coordinates.
#[derive(Debug, Clone, Deserialize)]
pub struct TmdbEpisodeGroupDetail {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub group_type: u8,
    pub groups: Vec<TmdbEpisodeGroupPart>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TmdbEpisodeGroupPart {
    pub order: i32,
    pub name: String,
    pub episodes: Vec<TmdbEpisodeGroupEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TmdbEpisodeGroupEntry {
    pub order: i32,
    pub season_number: i32,
    pub episode_number: i32,
    pub name: String,
}

/// Sliding-window rate-limited `TMDb` API v3/v4 client.
#[derive(Clone)]
pub struct TmdbClient {
    api_key: String,
    language: String,
    base_url: String,
    image_base_url: String,
    concurrency: Arc<Semaphore>,
    window_timestamps: Arc<Mutex<VecDeque<Instant>>>,
    detail_cache: Cache<String, ScrapedMediaDetails>,
    search_cache: Cache<String, Vec<CandidateMatch>>,
    title_variant_cache: Cache<String, Vec<String>>,
    season_cache: Cache<String, Vec<ScrapedEpisode>>,
    episode_groups_cache: Cache<u64, Vec<TmdbEpisodeGroupSummary>>,
    episode_group_detail_cache: Cache<String, TmdbEpisodeGroupDetail>,
}

fn lookup_cache<
    K: std::hash::Hash + Eq + Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
>() -> Cache<K, V> {
    Cache::builder()
        .max_capacity(LOOKUP_CACHE_CAPACITY)
        .time_to_live(LOOKUP_CACHE_TTL)
        .build()
}

fn cached_error(err: Arc<MediaError>) -> MediaError {
    match Arc::try_unwrap(err) {
        Ok(err) => err,
        Err(err) => match err.as_ref() {
            MediaError::MetadataNotFound(message) => MediaError::MetadataNotFound(message.clone()),
            MediaError::ScraperNotConfigured(message) => {
                MediaError::ScraperNotConfigured(message.clone())
            }
            MediaError::TmdbRequest(message) => MediaError::TmdbRequest(message.clone()),
            other => MediaError::TmdbRequest(other.to_string()),
        },
    }
}

impl TmdbClient {
    /// Constructs a rate-limited `TMDb` client, auto-detecting v3 API Key vs v4 Bearer Token.
    pub fn new(api_key: impl Into<String>, config: &ScraperConfig) -> Result<Self, MediaError> {
        let key = api_key.into().trim().to_owned();
        if key.is_empty() {
            return Err(MediaError::ScraperNotConfigured(
                "尚未配置 TMDb API Key，请先在系统设置中填写并保存".to_owned(),
            ));
        }

        meridian_core::outbound::shared_client()
            .map_err(|err| MediaError::TmdbRequest(format!("创建 HTTP 客户端失败: {err}")))?;

        let normalized = config.clone().normalize();
        let base_url = normalized
            .base_url
            .unwrap_or_else(|| DEFAULT_TMDB_BASE_URL.to_owned());
        let image_base_url = normalized
            .image_base_url
            .unwrap_or_else(|| DEFAULT_TMDB_IMAGE_BASE_URL.to_owned());
        let language = normalized.language;

        Ok(Self {
            api_key: key,
            language,
            base_url,
            image_base_url,
            concurrency: Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS)),
            window_timestamps: Arc::new(Mutex::new(VecDeque::with_capacity(WINDOW_MAX_REQUESTS))),
            detail_cache: Cache::builder()
                .max_capacity(DETAIL_CACHE_CAPACITY)
                .time_to_live(Duration::from_mins(30))
                .build(),
            search_cache: lookup_cache(),
            title_variant_cache: lookup_cache(),
            season_cache: lookup_cache(),
            episode_groups_cache: lookup_cache(),
            episode_group_detail_cache: lookup_cache(),
        })
    }

    /// Returns whether the configured credential uses v4 Bearer (`jwt`) or v3 query `api_key`.
    #[must_use]
    pub fn auth_mode_label(&self) -> &'static str {
        if self.is_v4_bearer() {
            "v4_bearer"
        } else {
            "v3_api_key"
        }
    }

    fn is_v4_bearer(&self) -> bool {
        self.api_key.contains('.') && self.api_key.len() > 60
    }

    /// Identifies settings baked into cached results (language and image base),
    /// so caches keyed with it miss as soon as either changes.
    #[must_use]
    pub fn cache_scope(&self) -> String {
        format!("{}@{}", self.language, self.image_base_url)
    }

    /// Builds a full upstream image URL for a `TMDb` relative `file_path` (such as `/abc.jpg`).
    #[must_use]
    pub fn image_url(&self, path: &str, size_tag: &str) -> String {
        let trimmed = path.trim();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return trimmed.to_owned();
        }
        let clean = trimmed.trim_start_matches('/');
        format!("{}/{}/{}", self.image_base_url, size_tag, clean)
    }

    /// Builds a `w500` transparent PNG URL for a `ClearLogo` (converting `.svg` paths so the
    /// `image` crate always receives a rasterized PNG from `TMDb`'s CDN).
    #[must_use]
    pub fn logo_image_url(&self, path: &str) -> String {
        let trimmed = path.trim();
        let raster =
            if trimmed.len() > 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".svg") {
                format!("{}.png", &trimmed[..trimmed.len() - 4])
            } else {
                trimmed.to_owned()
            };
        self.image_url(&raster, "w500")
    }

    fn image_languages(&self) -> String {
        let primary = self
            .language
            .split('-')
            .next()
            .unwrap_or("zh")
            .trim()
            .to_ascii_lowercase();
        let mut langs = Vec::with_capacity(5);
        for code in [primary.as_str(), "en", "ja", "ko", "null"] {
            if !code.is_empty() && !langs.contains(&code) {
                langs.push(code);
            }
        }
        langs.join(",")
    }

    /// Tests live `TMDb` connectivity using a well-known movie lookup (`Fight Club` / id 550).
    pub async fn test_connection(&self) -> Result<TmdbProbeResult, MediaError> {
        let details = self.movie_details(550).await?;
        Ok(TmdbProbeResult {
            ok: true,
            auth_mode: self.auth_mode_label().to_owned(),
            language: self.language.clone(),
            sample_title: Some(details.title),
            message: "TMDb 接口连通正常".to_owned(),
        })
    }

    /// Searches `TMDb` movies by title and optional release year.
    pub async fn search_movie(
        &self,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<CandidateMatch>, MediaError> {
        self.search_kind(query, year, false).await
    }

    /// Searches `TMDb` TV/Anime series by title and optional first-air year.
    pub async fn search_tv(
        &self,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<CandidateMatch>, MediaError> {
        self.search_kind(query, year, true).await
    }

    async fn search_kind(
        &self,
        query: &str,
        year: Option<u16>,
        is_tv: bool,
    ) -> Result<Vec<CandidateMatch>, MediaError> {
        let mut params = vec![
            ("query".to_owned(), query.to_owned()),
            ("language".to_owned(), self.language.clone()),
            ("include_adult".to_owned(), "false".to_owned()),
        ];
        if let Some(y) = year {
            let key = if is_tv { "first_air_date_year" } else { "year" };
            params.push((key.to_owned(), y.to_string()));
        }
        let (path, kind) = if is_tv {
            ("/search/tv", "tv")
        } else {
            ("/search/movie", "movie")
        };
        self.cached_search(path, params, kind).await
    }

    async fn cached_search(
        &self,
        path: &str,
        params: Vec<(String, String)>,
        kind: &str,
    ) -> Result<Vec<CandidateMatch>, MediaError> {
        let key = format!("{path}?{params:?}");
        self.search_cache
            .try_get_with(key, async {
                let val = self.get_json(path, &params).await?;
                let found = parse_search_results(&val, kind);
                Ok(found)
            })
            .await
            .map_err(cached_error)
    }

    /// Every other name a work goes by on `TMDb`: its translated titles and alternative titles.
    /// `kind` is a candidate's `media_kind` (`anime` is looked up as TV).
    pub async fn title_variants(
        &self,
        kind: &str,
        tmdb_id: &str,
    ) -> Result<Vec<String>, MediaError> {
        let endpoint = if kind == "movie" { "movie" } else { "tv" };
        let key = format!("{endpoint}:{tmdb_id}");
        self.title_variant_cache
            .try_get_with(key, async {
                let params = vec![(
                    "append_to_response".to_owned(),
                    "alternative_titles,translations".to_owned(),
                )];
                let val = self
                    .get_json(&format!("/{endpoint}/{tmdb_id}"), &params)
                    .await?;
                let found = parse_title_variants(&val);
                Ok(found)
            })
            .await
            .map_err(cached_error)
    }

    /// Looks up a `TMDb` movie or TV series using an `IMDb` `tt...` identifier.
    pub async fn find_by_imdb(&self, imdb_id: &str) -> Result<Vec<CandidateMatch>, MediaError> {
        let params = vec![
            ("external_source".to_owned(), "imdb_id".to_owned()),
            ("language".to_owned(), self.language.clone()),
        ];
        let val = self.get_json(&format!("/find/{imdb_id}"), &params).await?;
        let mut results = Vec::new();
        if let Some(movies) = val.get("movie_results").and_then(Value::as_array) {
            for item in movies {
                if let Some(c) = parse_single_search_item(item, "movie") {
                    results.push(c);
                }
            }
        }
        if let Some(tvs) = val.get("tv_results").and_then(Value::as_array) {
            for item in tvs {
                if let Some(c) = parse_single_search_item(item, "tv") {
                    results.push(c);
                }
            }
        }
        Ok(results)
    }

    /// Fetches full movie details (with bounded memory cache).
    pub async fn movie_details(&self, tmdb_id: u64) -> Result<ScrapedMediaDetails, MediaError> {
        self.media_details(tmdb_id, false).await
    }

    /// Fetches full TV/Anime details (with bounded memory cache).
    pub async fn tv_details(&self, tmdb_id: u64) -> Result<ScrapedMediaDetails, MediaError> {
        self.media_details(tmdb_id, true).await
    }

    async fn media_details(
        &self,
        tmdb_id: u64,
        is_tv: bool,
    ) -> Result<ScrapedMediaDetails, MediaError> {
        let kind = if is_tv { "tv" } else { "movie" };
        let append = if is_tv {
            "credits,content_ratings,external_ids,alternative_titles,images"
        } else {
            "credits,release_dates,external_ids,alternative_titles,images"
        };
        let cache_key = format!("{kind}:{tmdb_id}:{}", self.language);
        self.detail_cache
            .try_get_with(cache_key, async {
                let params = vec![
                    ("language".to_owned(), self.language.clone()),
                    ("append_to_response".to_owned(), append.to_owned()),
                    ("include_image_language".to_owned(), self.image_languages()),
                ];
                let val = self
                    .get_json(&format!("/{kind}/{tmdb_id}"), &params)
                    .await?;
                self.parse_media_details(tmdb_id, is_tv, &val)
            })
            .await
            .map_err(cached_error)
    }

    /// Fetches the best `ClearLogo` PNG URL for a `TMDb` work (uncached, used by background backfill).
    pub async fn media_logo_url(
        &self,
        is_tv: bool,
        tmdb_id: u64,
        original_language: Option<&str>,
    ) -> Result<Option<String>, MediaError> {
        let kind = if is_tv { "tv" } else { "movie" };
        let params = vec![("include_image_language".to_owned(), self.image_languages())];
        let val = self
            .get_json(&format!("/{kind}/{tmdb_id}/images"), &params)
            .await?;
        let path = pick_best_logo(val.get("logos"), &self.language, original_language);
        Ok(path.as_deref().map(|p| self.logo_image_url(p)))
    }

    /// The film series of a movie as stored in `metadata_json.collection` (uncached).
    pub async fn movie_collection(&self, tmdb_id: u64) -> Result<Value, MediaError> {
        let params = [("language".to_owned(), self.language.clone())];
        let val = self.get_json(&format!("/movie/{tmdb_id}"), &params).await?;
        Ok(compact_collection(&val))
    }

    /// Season totals and airing position of a series as `TMDb` reports them now (uncached).
    pub async fn tv_progress(&self, tmdb_id: u64) -> Result<SeriesProgressRecord, MediaError> {
        let val = self.get_json(&format!("/tv/{tmdb_id}"), &[]).await?;
        Ok(parse_tv_progress(tmdb_id, &val))
    }

    /// Fetches a `TMDb` discovery / trending / popular chart page.
    pub async fn fetch_discover_chart(
        &self,
        chart: &str,
        page: u32,
    ) -> Result<Vec<DiscoverChartItem>, MediaError> {
        let safe_page = page.clamp(1, 20);
        let mut params = vec![
            ("language".to_owned(), self.language.clone()),
            ("page".to_owned(), safe_page.to_string()),
            ("include_adult".to_owned(), "false".to_owned()),
        ];

        let (endpoint, forced_kind) = match chart.trim() {
            "trending_movie" => ("/trending/movie/week", Some("movie")),
            "trending_tv" => ("/trending/tv/week", Some("tv")),
            "popular_movie" => ("/movie/popular", Some("movie")),
            "popular_tv" => ("/tv/popular", Some("tv")),
            "top_rated_movie" => ("/movie/top_rated", Some("movie")),
            "anime" => {
                params.push(("with_genres".to_owned(), "16".to_owned()));
                params.push(("sort_by".to_owned(), "popularity.desc".to_owned()));
                ("/discover/tv", Some("anime"))
            }
            _ => ("/trending/all/week", None),
        };

        let val = self.get_json(endpoint, &params).await?;
        Ok(self.parse_discover_results(&val, forced_kind))
    }

    /// Fetches one page of `/discover/{movie,tv}` narrowed by genre, origin country and year,
    /// ordered by popularity, rating (with a vote floor) or release date (up to today).
    pub async fn discover_filtered(
        &self,
        filter: &DiscoverFilter,
        page: u32,
    ) -> Result<Vec<DiscoverChartItem>, MediaError> {
        let movie = filter.kind == "movie";
        let p = |k: &str, v: String| (k.to_owned(), v);
        let mut params = vec![
            p("language", self.language.clone()),
            p("page", page.clamp(1, 20).to_string()),
            p("include_adult", "false".to_owned()),
        ];
        let date_field = if movie {
            "primary_release_date"
        } else {
            "first_air_date"
        };
        match filter.sort {
            "rating" => {
                params.push(p("sort_by", "vote_average.desc".to_owned()));
                let floor = if movie { 300 } else { 100 };
                params.push(p("vote_count.gte", floor.to_string()));
            }
            "newest" => {
                params.push(p("sort_by", format!("{date_field}.desc")));
                let today = time::OffsetDateTime::now_utc().date();
                params.push(p(&format!("{date_field}.lte"), today.to_string()));
            }
            _ => params.push(p("sort_by", "popularity.desc".to_owned())),
        }
        let genres: Vec<String> = (filter.kind == "anime")
            .then_some(16)
            .into_iter()
            .chain(filter.genre.filter(|g| *g != 16))
            .map(|g| g.to_string())
            .collect();
        if !genres.is_empty() {
            params.push(p("with_genres", genres.join(",")));
        }
        if !filter.without_genres.is_empty() {
            params.push(p("without_genres", join(&filter.without_genres, ",")));
        }
        if !movie && !filter.networks.is_empty() {
            params.push(p("with_networks", join(&filter.networks, "|")));
        }
        if let Some(day) = filter.aired_since.filter(|_| !movie) {
            params.push(p("air_date.gte", day.to_string()));
        }
        if let Some(region) = &filter.region {
            params.push(p("with_origin_country", region.clone()));
        }
        if let Some(year) = filter.year {
            let key = if movie {
                "primary_release_year"
            } else {
                "first_air_date_year"
            };
            params.push(p(key, year.to_string()));
        }
        let endpoint = if movie {
            "/discover/movie"
        } else {
            "/discover/tv"
        };
        let val = self.get_json(endpoint, &params).await?;
        Ok(self.parse_discover_results(&val, Some(filter.kind)))
    }

    /// Searches `TMDb` across movies, series, and animation in one request.
    pub async fn search_multi(
        &self,
        query: &str,
        page: u32,
    ) -> Result<Vec<DiscoverChartItem>, MediaError> {
        let safe_page = page.clamp(1, 20);
        let params = vec![
            ("query".to_owned(), query.trim().to_owned()),
            ("language".to_owned(), self.language.clone()),
            ("page".to_owned(), safe_page.to_string()),
            ("include_adult".to_owned(), "false".to_owned()),
        ];
        let val = self.get_json("/search/multi", &params).await?;
        Ok(self.parse_discover_results(&val, None))
    }

    /// Fetches episode details for a specific TV/Anime season.
    pub async fn tv_season_episodes(
        &self,
        tmdb_id: u64,
        season_number: i32,
    ) -> Result<Vec<ScrapedEpisode>, MediaError> {
        let cache_key = format!("{tmdb_id}:{season_number}:{}", self.language);
        self.season_cache
            .try_get_with(cache_key, async {
                let params = vec![("language".to_owned(), self.language.clone())];
                let val = self
                    .get_json(&format!("/tv/{tmdb_id}/season/{season_number}"), &params)
                    .await?;
                let episodes: Vec<ScrapedEpisode> = val
                    .get("episodes")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|ep| {
                                let ep_num = ep
                                    .get("episode_number")
                                    .and_then(Value::as_i64)
                                    .and_then(|v| i32::try_from(v).ok())?;
                                let still_path = non_empty_str(ep.get("still_path"));
                                let still_url =
                                    still_path.as_deref().map(|p| self.image_url(p, "w500"));
                                Some(ScrapedEpisode {
                                    season_number,
                                    episode_number: ep_num,
                                    name: non_empty_str(ep.get("name")),
                                    overview: non_empty_str(ep.get("overview")),
                                    air_date: non_empty_str(ep.get("air_date")),
                                    runtime_sec: ep
                                        .get("runtime")
                                        .and_then(Value::as_i64)
                                        .and_then(|m| i32::try_from(m.saturating_mul(60)).ok()),
                                    still_path,
                                    still_url,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(episodes)
            })
            .await
            .map_err(cached_error)
    }

    /// Retrieves alternate episode orders; not all series have them.
    pub async fn tv_episode_groups(
        &self,
        tv_id: u64,
    ) -> Result<Vec<TmdbEpisodeGroupSummary>, MediaError> {
        self.episode_groups_cache
            .try_get_with(tv_id, async {
                let query = [("language".to_owned(), self.language.clone())];
                let data = self
                    .get_json(&format!("/tv/{tv_id}/episode_groups"), &query)
                    .await?;
                let groups: Vec<_> = serde_json::from_value(
                    data.get("results").cloned().unwrap_or(Value::Array(vec![])),
                )
                .map_err(|err| {
                    MediaError::TmdbRequest(format!("解析 TMDb 剧集分组列表失败：{err}"))
                })?;
                Ok(groups)
            })
            .await
            .map_err(cached_error)
    }

    /// Retrieves the canonical episode mapping for an alternate order.
    pub async fn tv_episode_group_detail(
        &self,
        group_id: &str,
    ) -> Result<TmdbEpisodeGroupDetail, MediaError> {
        if group_id.is_empty()
            || group_id.len() > 64
            || !group_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(MediaError::TmdbRequest(
                "无效的 TMDb 剧集分组 ID".to_owned(),
            ));
        }
        self.episode_group_detail_cache
            .try_get_with(group_id.to_owned(), async {
                let query = [("language".to_owned(), self.language.clone())];
                let val = self
                    .get_json(&format!("/tv/episode_group/{group_id}"), &query)
                    .await?;
                let detail: TmdbEpisodeGroupDetail =
                    serde_json::from_value(val).map_err(|err| {
                        MediaError::TmdbRequest(format!("解析 TMDb 剧集分组失败：{err}"))
                    })?;
                if detail.id != group_id {
                    return Err(MediaError::TmdbRequest(
                        "TMDb 剧集分组 ID 与请求不符".to_owned(),
                    ));
                }
                Ok(detail)
            })
            .await
            .map_err(cached_error)
    }

    async fn get_json(
        &self,
        endpoint_path: &str,
        query: &[(String, String)],
    ) -> Result<Value, MediaError> {
        let mut backoff = Duration::from_millis(400);
        for attempt in 0..3 {
            let _permit = self
                .concurrency
                .acquire()
                .await
                .map_err(|_| MediaError::TmdbRequest("并发信号量已关闭".to_owned()))?;
            self.wait_window_slot().await;

            let raw_url = format!("{}{}", self.base_url, endpoint_path);
            let url = if self.is_v4_bearer() {
                reqwest::Url::parse_with_params(&raw_url, query)
            } else {
                let mut q = Vec::with_capacity(query.len() + 1);
                q.push(("api_key".to_owned(), self.api_key.clone()));
                q.extend_from_slice(query);
                reqwest::Url::parse_with_params(&raw_url, &q)
            }
            .map_err(|err| MediaError::TmdbRequest(format!("构造 TMDb 请求 URL 失败: {err}")))?;

            let mut req = meridian_core::outbound::shared_client()
                .map_err(|err| MediaError::TmdbRequest(format!("创建 HTTP 客户端失败: {err}")))?
                .get(url)
                .timeout(Duration::from_secs(20))
                .header(
                    reqwest::header::USER_AGENT,
                    "Meridian/0.1 (+https://github.com/Alumos/Meridian)",
                );
            if self.is_v4_bearer() {
                req = req.bearer_auth(&self.api_key);
            }

            let resp = match req.send().await {
                Ok(resp) => resp,
                Err(err) if attempt < 2 => {
                    let error = redact_tmdb_error(&err.to_string(), endpoint_path);
                    tracing::debug!(%error, "retrying TMDb request");
                    tokio::time::sleep(backoff).await;
                    backoff *= 2;
                    continue;
                }
                Err(err) => {
                    return Err(MediaError::TmdbRequest(redact_tmdb_error(
                        &err.to_string(),
                        endpoint_path,
                    )));
                }
            };

            let status = resp.status();
            if status == StatusCode::TOO_MANY_REQUESTS {
                let wait_secs = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(2)
                    .min(15);
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_secs(wait_secs).max(backoff)).await;
                    backoff *= 2;
                    continue;
                }
                return Err(MediaError::TmdbRequest(format!(
                    "TMDb 请求触发限流 ({endpoint_path} HTTP 429)"
                )));
            }

            if status == StatusCode::NOT_FOUND {
                return Err(MediaError::MetadataNotFound(format!(
                    "TMDb 未找到资源 {endpoint_path}"
                )));
            }

            if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                return Err(MediaError::ScraperNotConfigured(
                    "TMDb API Key 无效或无访问权限（HTTP 401/403）".to_owned(),
                ));
            }

            if !status.is_success() {
                return Err(MediaError::TmdbRequest(format!(
                    "TMDb 请求 {endpoint_path} 返回状态码 {status}"
                )));
            }

            let body: Value = resp.json().await.map_err(|err| {
                MediaError::TmdbRequest(format!("解析 TMDb JSON 响应失败: {err}"))
            })?;
            return Ok(body);
        }

        Err(MediaError::TmdbRequest(format!(
            "TMDb 请求重试耗尽 ({endpoint_path})"
        )))
    }

    async fn wait_window_slot(&self) {
        loop {
            let sleep_dur = {
                let mut guard = self.window_timestamps.lock().await;
                let now = Instant::now();
                while let Some(&front) = guard.front() {
                    if now.duration_since(front) >= WINDOW_DURATION {
                        guard.pop_front();
                    } else {
                        break;
                    }
                }
                if guard.len() < WINDOW_MAX_REQUESTS {
                    guard.push_back(now);
                    None
                } else if let Some(&oldest) = guard.front() {
                    Some(
                        WINDOW_DURATION
                            .saturating_sub(now.duration_since(oldest))
                            .max(Duration::from_millis(25)),
                    )
                } else {
                    None
                }
            };

            if let Some(dur) = sleep_dur {
                tokio::time::sleep(dur).await;
            } else {
                return;
            }
        }
    }

    fn extract_seasons(&self, val: &Value) -> Vec<ScrapedSeason> {
        val.get("seasons")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| {
                        let season_number = s
                            .get("season_number")
                            .and_then(Value::as_i64)
                            .and_then(|n| i32::try_from(n).ok())?;
                        let episode_count = s
                            .get("episode_count")
                            .and_then(Value::as_i64)
                            .and_then(|n| i32::try_from(n).ok())
                            .unwrap_or(0);
                        let sp_path = non_empty_str(s.get("poster_path"));
                        let sp_url = sp_path.as_deref().map(|p| self.image_url(p, "w780"));
                        Some(ScrapedSeason {
                            season_number,
                            name: non_empty_str(s.get("name")),
                            episode_count,
                            overview: non_empty_str(s.get("overview")),
                            poster_path: sp_path,
                            poster_url: sp_url,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn parse_media_details(
        &self,
        tmdb_id: u64,
        is_tv: bool,
        val: &Value,
    ) -> Result<ScrapedMediaDetails, MediaError> {
        let (title_key, orig_key, date_key, kind_prefix) = if is_tv {
            ("name", "original_name", "first_air_date", "tv")
        } else {
            ("title", "original_title", "release_date", "movie")
        };
        let title = non_empty_str(val.get(title_key))
            .or_else(|| non_empty_str(val.get(orig_key)))
            .ok_or_else(|| {
                MediaError::MetadataNotFound(format!("{kind_prefix}/{tmdb_id} 缺少标题"))
            })?;
        let original_title = non_empty_str(val.get(orig_key));
        let release_year = parse_year(non_empty_str(val.get(date_key)).as_deref());
        let poster_path = non_empty_str(val.get("poster_path"));
        let backdrop_path = non_empty_str(val.get("backdrop_path"));
        let poster_url = poster_path.as_deref().map(|p| self.image_url(p, "w780"));
        let backdrop_url = backdrop_path.as_deref().map(|p| self.image_url(p, "w1280"));
        let original_language = non_empty_str(val.get("original_language"));
        let logo_path = pick_best_logo(
            val.pointer("/images/logos"),
            &self.language,
            original_language.as_deref(),
        );
        let logo_url = logo_path.as_deref().map(|p| self.logo_image_url(p));

        let genre_ids = extract_genre_ids(val);
        let origin_countries = if is_tv {
            extract_origin_countries(val)
        } else {
            extract_movie_countries(val)
        };
        let media_kind = if !is_tv {
            "movie".to_owned()
        } else if genre_ids.contains(&16) {
            "anime".to_owned()
        } else {
            "tv".to_owned()
        };
        let imdb_id = val
            .get("external_ids")
            .and_then(|e| non_empty_str(e.get("imdb_id")))
            .or_else(|| {
                (!is_tv)
                    .then(|| non_empty_str(val.get("imdb_id")))
                    .flatten()
            });
        let content_rating = extract_certification(val, is_tv);
        let cast = self.extract_cast(val);
        #[allow(clippy::cast_possible_truncation)]
        let rating_tmdb = val
            .get("vote_average")
            .and_then(Value::as_f64)
            .map(|v| v as f32);
        let status = non_empty_str(val.get("status"));
        let is_returning = is_tv
            && status.as_deref().is_some_and(|s| {
                s.eq_ignore_ascii_case("Returning Series")
                    || s.eq_ignore_ascii_case("In Production")
            });
        let seasons = if is_tv {
            self.extract_seasons(val)
        } else {
            Vec::new()
        };

        Ok(ScrapedMediaDetails {
            media_source: "tmdb".to_owned(),
            media_external_id: tmdb_id.to_string(),
            tmdb_id,
            media_kind,
            title,
            original_title,
            release_year,
            content_rating,
            overview: non_empty_str(val.get("overview")),
            poster_path,
            poster_url,
            backdrop_path,
            backdrop_url,
            logo_path,
            logo_url,
            origin_countries,
            genre_ids,
            rating_tmdb,
            imdb_id,
            status,
            is_returning,
            seasons,
            cast,
            metadata_json: build_compact_metadata_json(val),
        })
    }

    fn parse_discover_results(
        &self,
        val: &Value,
        forced_kind: Option<&str>,
    ) -> Vec<DiscoverChartItem> {
        val.get("results")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| self.parse_single_discover_item(item, forced_kind))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn parse_single_discover_item(
        &self,
        item: &Value,
        forced_kind: Option<&str>,
    ) -> Option<DiscoverChartItem> {
        if let Some(mt) = item.get("media_type").and_then(Value::as_str)
            && mt != "movie"
            && mt != "tv"
        {
            return None;
        }
        let id = item.get("id").and_then(Value::as_u64)?;
        let default_kind = match forced_kind {
            Some("movie") => "movie",
            Some("tv" | "anime") => "tv",
            _ => match item.get("media_type").and_then(Value::as_str) {
                Some("tv") => "tv",
                Some("movie") => "movie",
                _ if item.get("name").is_some() => "tv",
                _ => "movie",
            },
        };
        let mut parsed = parse_single_search_item(item, default_kind)?;
        if let Some(fk) = forced_kind {
            fk.clone_into(&mut parsed.media_kind);
        } else if parsed.media_kind == "tv" && parsed.genre_ids.contains(&16) {
            "anime".clone_into(&mut parsed.media_kind);
        }

        let poster_url = parsed
            .poster_path
            .as_deref()
            .map(|p| self.image_url(p, "w500"));
        let backdrop_url =
            non_empty_str(item.get("backdrop_path")).map(|p| self.image_url(&p, "w1280"));

        Some(DiscoverChartItem {
            tmdb_id: id,
            media_kind: parsed.media_kind,
            title: parsed.title,
            original_title: parsed.original_title,
            release_year: parsed.release_year,
            overview: parsed.overview,
            poster_path: parsed.poster_path,
            poster_url,
            backdrop_url,
            rating_tmdb: parsed.vote_average,
            genre_ids: parsed.genre_ids,
            popularity: Some(parsed.popularity),
            rank: None,
            bangumi_id: None,
            rating_bangumi: None,
            external_url: None,
            matching: false,
        })
    }

    fn extract_cast(&self, val: &Value) -> Vec<ScrapedCastMember> {
        val.get("credits")
            .and_then(|c| c.get("cast"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .take(16)
                    .filter_map(|m| {
                        let id = m.get("id").and_then(Value::as_u64)?;
                        let name = non_empty_str(m.get("name"))?;
                        let profile_path = non_empty_str(m.get("profile_path"));
                        let profile_url =
                            profile_path.as_deref().map(|p| self.image_url(p, "w185"));
                        let order = m
                            .get("order")
                            .and_then(Value::as_u64)
                            .and_then(|v| u32::try_from(v).ok())
                            .unwrap_or(99);
                        Some(ScrapedCastMember {
                            id,
                            name,
                            character: non_empty_str(m.get("character")),
                            profile_path,
                            profile_url,
                            order,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn redact_tmdb_error(raw: &str, endpoint_path: &str) -> String {
    if let Some(idx) = raw.find("api_key=") {
        let prefix = &raw[..idx];
        format!("TMDb 请求 {endpoint_path} 网络异常: {prefix}api_key=[REDACTED]")
    } else {
        format!("TMDb 请求 {endpoint_path} 网络异常: {raw}")
    }
}

fn parse_search_results(val: &Value, default_kind: &str) -> Vec<CandidateMatch> {
    val.get("results")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| parse_single_search_item(item, default_kind))
                .collect()
        })
        .unwrap_or_default()
}

fn join(ids: &[u32], separator: &str) -> String {
    let ids: Vec<String> = ids.iter().map(u32::to_string).collect();
    ids.join(separator)
}

fn parse_single_search_item(item: &Value, default_kind: &str) -> Option<CandidateMatch> {
    let id = item.get("id").and_then(Value::as_u64)?;
    let is_tv = default_kind == "tv" || item.get("name").is_some();
    let title = if is_tv {
        non_empty_str(item.get("name")).or_else(|| non_empty_str(item.get("original_name")))?
    } else {
        non_empty_str(item.get("title")).or_else(|| non_empty_str(item.get("original_title")))?
    };
    let original_title = if is_tv {
        non_empty_str(item.get("original_name"))
    } else {
        non_empty_str(item.get("original_title"))
    };
    let release_year = if is_tv {
        parse_year(non_empty_str(item.get("first_air_date")).as_deref())
    } else {
        parse_year(non_empty_str(item.get("release_date")).as_deref())
    };
    let genre_ids: Vec<i32> = item
        .get("genre_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_i64().and_then(|n| i32::try_from(n).ok()))
                .collect()
        })
        .unwrap_or_default();
    let media_kind = if is_tv && genre_ids.contains(&16) {
        "anime".to_owned()
    } else if is_tv {
        "tv".to_owned()
    } else {
        "movie".to_owned()
    };
    let origin_countries = extract_origin_countries(item);

    #[allow(clippy::cast_possible_truncation)]
    let popularity = item
        .get("popularity")
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    #[allow(clippy::cast_possible_truncation)]
    let vote_average = item
        .get("vote_average")
        .and_then(Value::as_f64)
        .map(|v| v as f32);

    Some(CandidateMatch {
        media_source: "tmdb".to_owned(),
        media_external_id: id.to_string(),
        media_kind,
        title,
        original_title,
        alternate_titles: Vec::new(),
        release_year,
        popularity,
        overview: non_empty_str(item.get("overview")),
        poster_path: non_empty_str(item.get("poster_path")),
        vote_average,
        genre_ids,
        origin_countries,
    })
}

/// Collects distinct titles from `translations` (`data.title` for movies, `data.name` for TV)
/// and `alternative_titles` (listed under `titles` for movies, `results` for TV).
fn parse_title_variants(val: &Value) -> Vec<String> {
    let list = |v: Option<&Value>| v.and_then(Value::as_array).cloned().unwrap_or_default();
    let translated = list(val.pointer("/translations/translations"))
        .into_iter()
        .filter_map(|t| {
            let data = t.get("data")?;
            non_empty_str(data.get("title")).or_else(|| non_empty_str(data.get("name")))
        });
    let alternatives = val.get("alternative_titles");
    let alternative = list(alternatives.and_then(|a| a.get("titles").or_else(|| a.get("results"))))
        .into_iter()
        .filter_map(|t| non_empty_str(t.get("title")));
    let mut out: Vec<String> = Vec::new();
    for title in translated.chain(alternative) {
        if !out.contains(&title) {
            out.push(title);
        }
    }
    out
}

fn parse_tv_progress(tmdb_id: u64, val: &Value) -> SeriesProgressRecord {
    let int = |v: Option<&Value>| {
        v.and_then(Value::as_i64)
            .and_then(|n| i32::try_from(n).ok())
    };
    let seasons = val
        .get("seasons")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            Some(SeasonTotal {
                season_number: int(s.get("season_number"))?,
                episode_count: int(s.get("episode_count")).unwrap_or(0).max(0),
                air_date: non_empty_str(s.get("air_date")),
            })
        })
        .collect();
    let last = val.get("last_episode_to_air");
    let next = val.get("next_episode_to_air");
    SeriesProgressRecord {
        tmdb_id: i64::try_from(tmdb_id).unwrap_or(i64::MAX),
        status: non_empty_str(val.get("status")),
        seasons,
        last_season: last.and_then(|e| int(e.get("season_number"))),
        last_episode: last.and_then(|e| int(e.get("episode_number"))),
        next_season: next.and_then(|e| int(e.get("season_number"))),
        next_episode: next.and_then(|e| int(e.get("episode_number"))),
        next_air_date: next
            .and_then(|e| non_empty_str(e.get("air_date")))
            .and_then(|d| Date::parse(&d, &Iso8601::DEFAULT).ok()),
        fetched_at: OffsetDateTime::now_utc(),
    }
}

fn non_empty_str(val: Option<&Value>) -> Option<String> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn parse_year(date_str: Option<&str>) -> Option<u16> {
    date_str
        .and_then(|s| s.get(..4))
        .and_then(|y| y.parse::<u16>().ok())
}

fn pick_best_logo(
    logos_val: Option<&Value>,
    preferred_locale: &str,
    original_language: Option<&str>,
) -> Option<String> {
    let mut parts = preferred_locale.split('-');
    let pref_lang = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let pref_region = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase);
    let orig_lang = original_language
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    logos_val?
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let file_path = non_empty_str(entry.get("file_path"))?;
            let width = entry.get("width").and_then(Value::as_u64).unwrap_or(0);
            let height = entry.get("height").and_then(Value::as_u64).unwrap_or(0);
            if (width > 0 && width < 80) || (height > 0 && height < 20) {
                return None;
            }
            let iso_lang = non_empty_str(entry.get("iso_639_1")).map(|s| s.to_ascii_lowercase());
            let iso_region = non_empty_str(entry.get("iso_3166_1")).map(|s| s.to_ascii_uppercase());
            let lang_tier = if pref_lang.is_some()
                && iso_lang == pref_lang
                && pref_region.is_some()
                && iso_region == pref_region
            {
                6_u8
            } else if pref_lang.is_some() && iso_lang == pref_lang && iso_region.is_none() {
                5
            } else if pref_lang.is_some() && iso_lang == pref_lang {
                4
            } else if iso_lang.as_deref() == Some("en") {
                3
            } else if orig_lang.is_some() && iso_lang == orig_lang {
                2
            } else if iso_lang.is_none() {
                1
            } else {
                return None;
            };
            let vote_count = entry.get("vote_count").and_then(Value::as_u64).unwrap_or(0);
            #[allow(clippy::cast_possible_truncation)]
            let vote_score = (entry
                .get("vote_average")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                * 100.0)
                .round() as i64;
            let is_svg = file_path.len() > 4
                && file_path[file_path.len() - 4..].eq_ignore_ascii_case(".svg");
            let rank = (
                lang_tier,
                u8::from(vote_count > 0),
                vote_score,
                vote_count,
                width,
                u8::from(!is_svg),
            );
            Some((rank, file_path))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, path)| path)
}

fn extract_genre_ids(val: &Value) -> Vec<i32> {
    val.get("genres")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|g| {
                    g.get("id")
                        .and_then(Value::as_i64)
                        .and_then(|n| i32::try_from(n).ok())
                })
                .collect()
        })
        .unwrap_or_default()
}

fn extract_movie_countries(val: &Value) -> Vec<String> {
    let list = extract_origin_countries(val);
    if !list.is_empty() {
        return list;
    }
    val.get("production_countries")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|c| non_empty_str(c.get("iso_3166_1")))
                .collect()
        })
        .unwrap_or_default()
}

fn extract_origin_countries(val: &Value) -> Vec<String> {
    val.get("origin_country")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn extract_certification(val: &Value, is_tv: bool) -> Option<String> {
    let (section, preferred) = if is_tv {
        ("content_ratings", ["US", "JP", "CN", "TW"])
    } else {
        ("release_dates", ["CN", "HK", "TW", "US"])
    };
    let entries = val.get(section)?.get("results")?.as_array()?;
    for code in preferred {
        let Some(entry) = entries
            .iter()
            .find(|c| c.get("iso_3166_1").and_then(Value::as_str) == Some(code))
        else {
            continue;
        };
        if is_tv {
            if let Some(rating) = non_empty_str(entry.get("rating")) {
                return Some(rating);
            }
        } else if let Some(dates) = entry.get("release_dates").and_then(Value::as_array) {
            for d in dates {
                if let Some(cert) = non_empty_str(d.get("certification")) {
                    return Some(cert);
                }
            }
        }
    }
    None
}

fn build_compact_metadata_json(val: &Value) -> Value {
    let genres: Vec<Value> = val
        .get("genres")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|g| g.get("name").cloned()).collect())
        .unwrap_or_default();
    let cast: Vec<Value> = val
        .get("credits")
        .and_then(|c| c.get("cast"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(12)
                .map(|m| {
                    json!({
                        "id": m.get("id"),
                        "name": m.get("name"),
                        "character": m.get("character"),
                        "profile_path": m.get("profile_path"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let tagline = val.get("tagline").cloned().unwrap_or(Value::Null);
    let premiere_date =
        non_empty_str(val.get("release_date")).or_else(|| non_empty_str(val.get("first_air_date")));
    let mut meta = json!({
        "genres": genres,
        "cast": cast,
        "crew": compact_crew(val),
        "studios": compact_studios(val),
        "premiere_date": premiere_date,
        "tagline": tagline,
        "status": val.get("status"),
    });
    // Present (possibly null) on movies only.
    if val.get("belongs_to_collection").is_some() {
        meta["collection"] = compact_collection(val);
    }
    meta
}

/// The film series of a movie, `null` when it belongs to none.
fn compact_collection(val: &Value) -> Value {
    val.get("belongs_to_collection")
        .filter(|c| {
            c.get("id").is_some_and(Value::is_u64) && non_empty_str(c.get("name")).is_some()
        })
        .map_or(Value::Null, |c| {
            json!({
                "id": c["id"],
                "name": c["name"],
                "poster_path": c.get("poster_path"),
                "backdrop_path": c.get("backdrop_path"),
            })
        })
}

/// Directors, writers and (for series) creators, at most 8, each person once per job.
fn compact_crew(val: &Value) -> Vec<Value> {
    let entry = |m: &Value, job: &str| {
        let id = m.get("id").and_then(Value::as_u64)?;
        let name = non_empty_str(m.get("name"))?;
        Some((
            id,
            job.to_owned(),
            json!({
                "id": id,
                "name": name,
                "job": job,
                "profile_path": m.get("profile_path"),
            }),
        ))
    };
    let creators = val
        .get("created_by")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| entry(m, "Creator"));
    let crew = val
        .get("credits")
        .and_then(|c| c.get("crew"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let job = match m.get("job").and_then(Value::as_str)? {
                "Director" => "Director",
                "Screenplay" | "Writer" | "Teleplay" | "Story" | "Novel" => "Writer",
                _ => return None,
            };
            entry(m, job)
        });
    let mut seen = std::collections::HashSet::new();
    creators
        .chain(crew)
        .filter(|(id, job, _)| seen.insert((*id, job.clone())))
        .map(|(_, _, v)| v)
        .take(8)
        .collect()
}

/// Networks (series) followed by production companies, at most 5 distinct names.
fn compact_studios(val: &Value) -> Vec<Value> {
    let mut names: Vec<String> = Vec::new();
    for key in ["networks", "production_companies"] {
        for s in val.get(key).and_then(Value::as_array).into_iter().flatten() {
            if let Some(name) = non_empty_str(s.get("name"))
                && !names.contains(&name)
            {
                names.push(name);
            }
        }
    }
    names.into_iter().take(5).map(Value::String).collect()
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[test]
    fn tv_progress_reads_season_totals_and_airing_position() {
        let val = json!({
            "status": "Returning Series",
            "seasons": [
                {"season_number": 0, "episode_count": 2, "air_date": null},
                {"season_number": 1, "episode_count": 30, "air_date": "2024-01-05"}
            ],
            "last_episode_to_air": {"season_number": 1, "episode_number": 15},
            "next_episode_to_air": {"season_number": 1, "episode_number": 16, "air_date": "2024-04-19"}
        });
        let p = parse_tv_progress(42, &val);
        assert_eq!(p.tmdb_id, 42);
        assert_eq!(p.status.as_deref(), Some("Returning Series"));
        assert_eq!(p.seasons.len(), 2);
        assert_eq!(
            (p.seasons[1].season_number, p.seasons[1].episode_count),
            (1, 30)
        );
        assert_eq!((p.last_season, p.last_episode), (Some(1), Some(15)));
        assert_eq!(p.next_episode, Some(16));
        assert_eq!(
            p.next_air_date.map(|d| d.to_string()).as_deref(),
            Some("2024-04-19")
        );
        let ended = parse_tv_progress(1, &json!({"status": "Ended", "next_episode_to_air": null}));
        assert!(ended.seasons.is_empty() && ended.next_air_date.is_none());
    }

    /// The first two connections are dropped without an answer.
    #[tokio::test]
    async fn dropped_connections_are_retried() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for attempt in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 2048];
                let _ = socket.read(&mut request).await.unwrap();
                if attempt == 2 {
                    let body = r#"{"status":"Ended"}"#;
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(reply.as_bytes()).await.unwrap();
                }
            }
        });
        let client = TmdbClient::new(
            "fixture",
            &ScraperConfig {
                base_url: Some(base_url),
                ..Default::default()
            },
        )
        .unwrap();
        let progress = client.tv_progress(1).await.unwrap();
        assert_eq!(progress.status.as_deref(), Some("Ended"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn fetches_and_caches_episode_groups_and_details() {
        let server = MockServer::start().await;
        for (endpoint, body) in [
            (
                "/tv/9/episode_groups",
                json!({"results": [{"id":"dvd", "name":"DVD", "type":3, "group_count":1, "episode_count":1}]}),
            ),
            (
                "/tv/episode_group/dvd",
                json!({"id":"dvd", "name":"DVD", "type":3, "groups": [{"order":1, "name":"Part 1", "episodes":[{"order":0,"season_number":2,"episode_number":9,"name":"Example"}]}]}),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(endpoint))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .expect(1)
                .mount(&server)
                .await;
        }
        let client = TmdbClient::new(
            "fixture",
            &ScraperConfig {
                base_url: Some(server.uri()),
                ..Default::default()
            },
        )
        .unwrap();
        for _ in 0..2 {
            let groups = client.tv_episode_groups(9).await.unwrap();
            assert_eq!(
                (groups[0].name.as_str(), groups[0].episode_count),
                ("DVD", 1)
            );
            let detail = client.tv_episode_group_detail(&groups[0].id).await.unwrap();
            assert_eq!(
                (
                    detail.group_type,
                    detail.groups[0].episodes[0].episode_number
                ),
                (3, 9)
            );
        }
    }

    #[tokio::test]
    async fn supports_v3_and_v4_auth_and_maps_anime_vs_tv_vs_movie() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/search/movie"))
            .and(query_param("api_key", "v3_secret_demo_key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": [{
                    "id": 438_631,
                    "title": "沙丘",
                    "original_title": "Dune",
                    "release_date": "2021-09-15",
                    "popularity": 88.5,
                    "genre_ids": [878, 12]
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/tv/209867"))
            .and(header(
                "authorization",
                "Bearer eyJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJ2NCJ9.signature_payload_demo_token_long",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 209_867,
                "name": "葬送的芙莉莲",
                "original_name": "葬送のフリーレン",
                "first_air_date": "2023-09-29",
                "status": "Ended",
                "origin_country": ["JP"],
                "genres": [{ "id": 16, "name": "动画" }],
                "seasons": [{ "season_number": 1, "episode_count": 28, "name": "第 1 季" }],
                "vote_average": 8.8
            })))
            .expect(1)
            .mount(&server)
            .await;

        let v3_client = TmdbClient::new(
            "v3_secret_demo_key",
            &ScraperConfig {
                language: "zh-CN".to_owned(),
                base_url: Some(server.uri()),
                image_base_url: None,
            },
        )
        .expect("v3 client");
        assert_eq!(v3_client.auth_mode_label(), "v3_api_key");
        let movies = v3_client
            .search_movie("Dune", Some(2021))
            .await
            .expect("search");
        assert_eq!(movies.len(), 1);
        assert_eq!(movies[0].media_kind, "movie");

        let v4_client = TmdbClient::new(
            "eyJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJ2NCJ9.signature_payload_demo_token_long",
            &ScraperConfig {
                language: "zh-CN".to_owned(),
                base_url: Some(server.uri()),
                image_base_url: None,
            },
        )
        .expect("v4 client");
        assert_eq!(v4_client.auth_mode_label(), "v4_bearer");
        let anime = v4_client.tv_details(209_867).await.expect("tv_details");
        assert_eq!(anime.media_kind, "anime");
        assert_eq!(anime.seasons[0].episode_count, 28);

        // Second fetch hits bounded cache without making an extra mock request.
        let cached = v4_client
            .tv_details(209_867)
            .await
            .expect("cached tv_details");
        assert_eq!(cached.title, "葬送的芙莉莲");
    }

    #[tokio::test]
    async fn discover_chart_and_multi_search_map_kinds_and_skip_person() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/trending/all/week"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": [
                    {
                        "id": 157_336,
                        "media_type": "movie",
                        "title": "星际穿越",
                        "release_date": "2014-11-05",
                        "poster_path": "/interstellar.jpg",
                        "vote_average": 8.4,
                        "genre_ids": [12, 878]
                    },
                    {
                        "id": 99_999,
                        "media_type": "person",
                        "name": "Christopher Nolan"
                    }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/multi"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": [{
                    "id": 209_867,
                    "media_type": "tv",
                    "name": "葬送的芙莉莲",
                    "first_air_date": "2023-09-29",
                    "genre_ids": [16, 18],
                    "vote_average": 8.9
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = TmdbClient::new(
            "demo_key",
            &ScraperConfig {
                language: "zh-CN".to_owned(),
                base_url: Some(server.uri()),
                image_base_url: Some("https://img.example/t/p".to_owned()),
            },
        )
        .expect("client");

        let trending = client
            .fetch_discover_chart("trending_all", 1)
            .await
            .expect("trending");
        assert_eq!(trending.len(), 1);
        assert_eq!(trending[0].media_kind, "movie");
        assert_eq!(
            trending[0].poster_url.as_deref(),
            Some("https://img.example/t/p/w500/interstellar.jpg")
        );

        let searched = client.search_multi("芙莉莲", 1).await.expect("multi");
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].media_kind, "anime");
    }

    #[test]
    fn compact_metadata_keeps_crew_studios_and_premiere_date() {
        let val = json!({
            "first_air_date": "2023-09-29",
            "created_by": [{ "id": 1, "name": "山田钟人", "profile_path": "/a.jpg" }],
            "networks": [{ "name": "Nippon TV" }],
            "production_companies": [{ "name": "Madhouse" }, { "name": "Nippon TV" }],
            "credits": {
                "cast": [],
                "crew": [
                    { "id": 2, "name": "斋藤圭一郎", "job": "Director" },
                    { "id": 2, "name": "斋藤圭一郎", "job": "Director" },
                    { "id": 3, "name": "铃木智寻", "job": "Screenplay" },
                    { "id": 4, "name": "Someone", "job": "Editor" }
                ]
            }
        });
        let meta = build_compact_metadata_json(&val);
        assert_eq!(meta["premiere_date"], "2023-09-29");
        assert_eq!(meta["studios"], json!(["Nippon TV", "Madhouse"]));
        let jobs: Vec<&str> = meta["crew"]
            .as_array()
            .expect("crew")
            .iter()
            .filter_map(|c| c["job"].as_str())
            .collect();
        assert_eq!(jobs, ["Creator", "Director", "Writer"]);
    }

    #[test]
    fn title_variants_cover_translations_and_alternative_titles() {
        let tv = json!({
            "name": "凡人修仙传",
            "alternative_titles": { "results": [
                { "iso_3166_1": "CN", "title": "Fanren Xiu Xian Zhuan" },
                { "iso_3166_1": "US", "title": "A Record of a Mortal's Journey to Immortality" }
            ]},
            "translations": { "translations": [
                { "iso_639_1": "en", "data": { "name": "A Record of a Mortal's Journey to Immortality" } },
                { "iso_639_1": "fr", "data": { "name": "" } }
            ]}
        });
        assert_eq!(
            parse_title_variants(&tv),
            vec![
                "A Record of a Mortal's Journey to Immortality".to_owned(),
                "Fanren Xiu Xian Zhuan".to_owned(),
            ]
        );

        let movie = json!({
            "alternative_titles": { "titles": [{ "title": "Dune: Part One" }] },
            "translations": { "translations": [{ "data": { "title": "沙丘" } }] }
        });
        assert_eq!(
            parse_title_variants(&movie),
            vec!["沙丘".to_owned(), "Dune: Part One".to_owned()]
        );
    }

    #[test]
    fn picks_best_logo_by_language_votes_width_and_converts_svg_to_png() {
        let logos = json!([
            { "file_path": "/ru.png", "iso_639_1": "ru", "width": 1000, "height": 400, "vote_average": 9.0, "vote_count": 50 },
            { "file_path": "/tiny.png", "iso_639_1": "zh", "iso_3166_1": "CN", "width": 50, "height": 18, "vote_average": 10.0, "vote_count": 10 },
            { "file_path": "/none.png", "iso_639_1": null, "width": 600, "height": 200, "vote_average": 5.0, "vote_count": 1 },
            { "file_path": "/ja.png", "iso_639_1": "ja", "width": 600, "height": 200, "vote_average": 5.0, "vote_count": 1 },
            { "file_path": "/en.png", "iso_639_1": "en", "width": 600, "height": 200, "vote_average": 5.0, "vote_count": 1 },
            { "file_path": "/zh_tw.png", "iso_639_1": "zh", "iso_3166_1": "TW", "width": 600, "height": 200, "vote_average": 5.0, "vote_count": 1 },
            { "file_path": "/zh_generic.png", "iso_639_1": "zh", "width": 600, "height": 200, "vote_average": 5.0, "vote_count": 1 },
            { "file_path": "/zh_cn_low.png", "iso_639_1": "zh", "iso_3166_1": "CN", "width": 500, "height": 200, "vote_average": 4.0, "vote_count": 1 },
            { "file_path": "/zh_cn_best.svg", "iso_639_1": "zh", "iso_3166_1": "CN", "width": 800, "height": 300, "vote_average": 8.0, "vote_count": 3 }
        ]);
        assert_eq!(
            pick_best_logo(Some(&logos), "zh-CN", Some("ja")).as_deref(),
            Some("/zh_cn_best.svg")
        );
        // Strip top tiers step by step to verify fallback order: zh-CN > zh > zh-TW > en > ja > null.
        let arr = logos.as_array().unwrap();
        assert_eq!(
            pick_best_logo(Some(&json!(&arr[..7])), "zh-CN", Some("ja")).as_deref(),
            Some("/zh_generic.png")
        );
        assert_eq!(
            pick_best_logo(Some(&json!(&arr[..6])), "zh-CN", Some("ja")).as_deref(),
            Some("/zh_tw.png")
        );
        assert_eq!(
            pick_best_logo(Some(&json!(&arr[..5])), "zh-CN", Some("ja")).as_deref(),
            Some("/en.png")
        );
        assert_eq!(
            pick_best_logo(Some(&json!(&arr[..4])), "zh-CN", Some("ja")).as_deref(),
            Some("/ja.png")
        );
        assert_eq!(
            pick_best_logo(Some(&json!(&arr[..3])), "zh-CN", Some("ja")).as_deref(),
            Some("/none.png")
        );
        // Unrelated languages alone must yield None.
        assert_eq!(
            pick_best_logo(Some(&json!(&arr[..1])), "zh-CN", Some("ja")),
            None
        );

        let client = TmdbClient::new("fixture", &ScraperConfig::default()).unwrap();
        assert_eq!(
            client.logo_image_url("/zh_cn_best.svg"),
            "https://image.tmdb.org/t/p/w500/zh_cn_best.png"
        );
        assert_eq!(
            client.logo_image_url("/zh_cn_best.PNG"),
            "https://image.tmdb.org/t/p/w500/zh_cn_best.PNG"
        );
        assert_eq!(client.image_languages(), "zh,en,ja,ko,null");
    }
}
