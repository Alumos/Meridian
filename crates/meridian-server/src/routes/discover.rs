//! Discovery charts (`TMDb` + L2 `Valkey` cache), tracked subscriptions, and family requests (`FR-04`).

use std::collections::{HashMap, HashSet};

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use futures_util::stream::{self, StreamExt};
use meridian_core::UserRole;
use meridian_db::{
    DiscoverRepo, MediaRequestRecord, NewMediaRequestParams, NewSubscriptionParams,
    PluginInstanceRecord, SeriesProgressRecord, SubscriptionRecord,
};
use meridian_media::scrape::{bangumi::BangumiSubject, find_tmdb_for_bangumi};
use meridian_media::{
    BangumiRankedSubject, CandidateMatch, DiscoverChartItem, DiscoverFilter, MediaError,
    ScrapedEpisode, TmdbClient,
};
use meridian_plugin_host::service::BrowseCategory;
use meridian_plugin_sdk::PluginCapability;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Date, Duration, Month, OffsetDateTime};
use uuid::Uuid;

use crate::auth_middleware::{AdminUser, AuthUser};
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::routes::records::{PageQuery, default_page_size};
use crate::state::AppState;

const DISCOVER_CACHE_TTL_SECS: u64 = 600;
const SEASON_CACHE_TTL_SECS: u64 = 6 * 3600;
const CALENDAR_MAX_DAYS: i64 = 62;
/// A fully mapped Bangumi page barely changes within a day.
const BANGUMI_RANK_CACHE_TTL_SECS: u64 = 24 * 3600;
const BANGUMI_RANK_PAGE_SIZE: u32 = 20;

/// Query parameters for `GET /api/v1/discover/charts`.
#[derive(Debug, Deserialize)]
pub struct DiscoverChartsQuery {
    #[serde(default = "default_chart")]
    pub chart: String,
    pub q: Option<String>,
    pub cursor: Option<String>,
    #[serde(default = "default_page")]
    pub page: u32,
    /// `discover` chart: `movie`, `tv` or `anime`.
    pub kind: Option<String>,
    /// `discover` chart: `TMDb` genre id.
    pub genre: Option<u32>,
    /// `discover` chart: ISO 3166-1 country of origin.
    pub region: Option<String>,
    /// `discover` and `bangumi_rank` charts: release / air year.
    pub year: Option<u16>,
    /// `discover` chart: `popular`, `rating` or `newest`.
    pub sort: Option<String>,
}

fn default_chart() -> String {
    "trending_all".to_owned()
}

const fn default_page() -> u32 {
    1
}

/// Enriched discovery chart card showing whether the title is already indexed, subscribed, or requested.
#[derive(Debug, Serialize)]
pub struct DiscoverEnrichedItem {
    #[serde(flatten)]
    pub item: DiscoverChartItem,
    pub in_library: bool,
    pub media_item_id: Option<Uuid>,
    pub subscribed: bool,
    pub subscription_id: Option<Uuid>,
    pub requested: bool,
}

/// Response payload for `GET /api/v1/discover/charts`.
#[derive(Debug, Serialize)]
pub struct DiscoverChartsResponse {
    pub tmdb_configured: bool,
    pub chart: String,
    pub page: u32,
    pub items: Vec<DiscoverEnrichedItem>,
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Request body for `POST /api/v1/subscriptions`.
#[derive(Debug, Deserialize)]
pub struct CreateSubscriptionRequest {
    pub tmdb_id: u64,
    pub media_kind: String,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub poster_path: Option<String>,
    pub overview: Option<String>,
    pub target_season: Option<i32>,
}

/// Response payload for `POST /api/v1/subscriptions`.
#[derive(Debug, Serialize)]
pub struct CreateSubscriptionResponse {
    pub created: bool,
    pub subscription: SubscriptionRecord,
}

/// Request body for `POST /api/v1/requests`.
#[derive(Debug, Deserialize)]
pub struct CreateMediaRequestPayload {
    pub tmdb_id: u64,
    pub media_kind: String,
    pub title: String,
    pub release_year: Option<i16>,
    pub poster_path: Option<String>,
    pub note: Option<String>,
}

/// Request body for `POST /api/v1/requests/{id}/review`.
#[derive(Debug, Deserialize)]
pub struct ReviewMediaRequestPayload {
    pub decision: String,
}

/// `GET /api/v1/discover/charts` fetches live `TMDb` charts or keyword search enriched with local library & tracking status.
pub async fn get_discover_charts(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    Query(query): Query<DiscoverChartsQuery>,
) -> Result<ApiSuccess<DiscoverChartsResponse>, ApiError> {
    if query.q.as_deref().is_none_or(|q| q.trim().is_empty())
        && let Some(source) = query.chart.strip_prefix("plugin:")
    {
        return plugin_chart(&state, auth.user_id, source, &query, &request_id).await;
    }
    let clean_chart = normalize_chart_name(&query.chart);
    let safe_page = query.page.clamp(1, 20);
    let clean_q = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty());

    let client = match state.media_pipeline.build_tmdb_client().await {
        Ok(c) => c,
        Err(MediaError::ScraperNotConfigured(_)) => {
            return Ok(ApiSuccess::ok(
                DiscoverChartsResponse {
                    tmdb_configured: false,
                    chart: clean_chart.to_owned(),
                    page: safe_page,
                    items: Vec::new(),
                    next_cursor: None,
                    message: Some(
                        "尚未配置 TMDb 密钥，请先前往「系统与凭据库」填写保存后再浏览实时榜单"
                            .to_owned(),
                    ),
                },
                request_id,
            ));
        }
        Err(err) => return Err(ApiError::from_media(&err, &request_id)),
    };

    let raw_items = if let Some(q) = clean_q {
        client
            .search_multi(q, safe_page)
            .await
            .map_err(|err| ApiError::from_media(&err, &request_id))?
    } else {
        let year = query
            .year
            .map(|y| {
                (1900..=2100).contains(&y).then_some(y).ok_or_else(|| {
                    ApiError::bad_request("INVALID_YEAR", "年份需在 1900 到 2100 之间", &request_id)
                })
            })
            .transpose()?;
        match clean_chart {
            "discover" => {
                let filter = discover_filter(&query, year, &request_id)?;
                filtered_chart_items(&state, &client, &filter, safe_page)
                    .await
                    .map_err(|err| ApiError::from_media(&err, &request_id))?
            }
            "bangumi_rank" => bangumi_rank_items(&state, &client, year, safe_page)
                .await
                .map_err(|err| ApiError::from_media(&err, &request_id))?,
            _ => fixed_chart_items(&state, &client, clean_chart, safe_page)
                .await
                .map_err(|err| ApiError::from_media(&err, &request_id))?,
        }
    };

    let enriched = enrich_discover_items(&state, auth.user_id, raw_items, &request_id).await?;
    Ok(ApiSuccess::ok(
        DiscoverChartsResponse {
            tmdb_configured: true,
            chart: clean_chart.to_owned(),
            page: safe_page,
            items: enriched,
            message: None,
            next_cursor: None,
        },
        request_id,
    ))
}

#[derive(Debug, Serialize)]
pub struct BrowseSourceView {
    instance_id: Uuid,
    name: String,
    plugin_id: String,
    categories: Vec<BrowseCategory>,
}

#[derive(Debug, Serialize)]
pub struct BrowseSources {
    sources: Vec<BrowseSourceView>,
}

/// Lists categories of installed and enabled browse plugins.
pub async fn browse_sources(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
) -> Result<ApiSuccess<BrowseSources>, ApiError> {
    let plugins = state
        .plugin_runtime
        .enabled_with(PluginCapability::Browse)
        .await
        .map_err(|err| ApiError::from_plugin_host(&err, &request_id))?;
    let sources = stream::iter(plugins)
        .map(|plugin| async {
            let categories = plugin_categories(&state, &plugin).await;
            (!categories.is_empty()).then_some(BrowseSourceView {
                instance_id: plugin.id,
                name: plugin.display_name,
                plugin_id: plugin.plugin_id,
                categories,
            })
        })
        .buffered(4)
        .filter_map(std::future::ready)
        .collect()
        .await;
    Ok(ApiSuccess::ok(BrowseSources { sources }, request_id))
}

async fn plugin_categories(state: &AppState, plugin: &PluginInstanceRecord) -> Vec<BrowseCategory> {
    let key = format!(
        "mrd:browse:{}:{}:{}:categories",
        plugin.id,
        plugin.package_version,
        plugin.updated_at.unix_timestamp_nanos()
    );
    if let Some(cached) = state.cache.get_json(&key).await {
        return cached;
    }
    let Ok(mut categories) = state.plugin_runtime.browse_categories(plugin).await else {
        tracing::warn!(plugin = %plugin.plugin_id, "unable to list plugin chart categories");
        return Vec::new();
    };
    categories.retain(|c| {
        valid_category(&c.id) && !c.name.trim().is_empty() && c.name.chars().count() <= 80
    });
    categories.truncate(40);
    state
        .cache
        .set_json(&key, &categories, DISCOVER_CACHE_TTL_SECS)
        .await;
    categories
}

fn valid_category(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

async fn plugin_chart(
    state: &AppState,
    user_id: Uuid,
    spec: &str,
    query: &DiscoverChartsQuery,
    rid: &str,
) -> Result<ApiSuccess<DiscoverChartsResponse>, ApiError> {
    let (instance, category) = spec
        .split_once(':')
        .and_then(|(id, cat)| Some((Uuid::parse_str(id).ok()?, cat)))
        .filter(|(_, category)| valid_category(category))
        .ok_or_else(|| ApiError::bad_request("INVALID_CHART", "插件榜单无效", rid))?;
    let plugin = state
        .plugin_runtime
        .load_enabled(instance, Some(PluginCapability::Browse))
        .await
        .map_err(|err| ApiError::from_plugin_host(&err, rid))?;
    let cursor = query.cursor.as_deref();
    if cursor.is_some_and(|c| c.len() > 512) {
        return Err(ApiError::bad_request(
            "INVALID_CURSOR",
            "榜单翻页参数无效",
            rid,
        ));
    }
    let data = state
        .plugin_runtime
        .browse_fetch_category(&plugin, category, cursor)
        .await
        .map_err(|_| {
            tracing::warn!(plugin = %plugin.plugin_id, "unable to fetch plugin chart");
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "chart-unavailable",
                "榜单暂不可用",
                "CHART_UNAVAILABLE",
                "插件未能返回榜单，请稍后再试",
                rid,
            )
        })?;
    let client = state.media_pipeline.build_tmdb_client().await.ok();
    let raw_items = stream::iter(
        data.items
            .into_iter()
            .take(100)
            .filter_map(plugin_chart_item),
    )
    .map(|item| resolve_chart_tmdb(state, client.as_ref(), item))
    .buffered(4)
    .collect()
    .await;
    let items = enrich_discover_items(state, user_id, raw_items, rid).await?;
    Ok(ApiSuccess::ok(
        DiscoverChartsResponse {
            tmdb_configured: client.is_some(),
            chart: query.chart.clone(),
            page: query.page.clamp(1, 20),
            items,
            message: None,
            next_cursor: data
                .next_cursor
                .filter(|c| !c.is_empty() && c.len() <= 512 && Some(c.as_str()) != cursor),
        },
        rid,
    ))
}

fn plugin_chart_item(value: Value) -> Option<DiscoverChartItem> {
    #[derive(Deserialize)]
    struct Item {
        title: String,
        media_kind: Option<String>,
        tmdb_id: Option<u64>,
        original_title: Option<String>,
        release_year: Option<u16>,
        poster_url: Option<String>,
        overview: Option<String>,
        vote_average: Option<f32>,
        rank: Option<u32>,
        bangumi_id: Option<u64>,
        external_url: Option<String>,
    }
    let item: Item = serde_json::from_value(value).ok()?;
    let title = item.title.trim().chars().take(300).collect::<String>();
    if title.is_empty() {
        return None;
    }
    let web_url = |raw: String| {
        let url = reqwest::Url::parse(&raw).ok()?;
        (raw.len() <= 2048
            && matches!(url.scheme(), "https" | "http")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none())
        .then_some(raw)
    };
    let kind = match item.media_kind.as_deref() {
        Some("movie") => "movie",
        Some("tv") => "tv",
        _ => "anime",
    };
    Some(DiscoverChartItem {
        title,
        media_kind: kind.to_owned(),
        tmdb_id: item.tmdb_id.unwrap_or(0),
        original_title: item.original_title.map(|s| s.chars().take(300).collect()),
        release_year: item.release_year,
        poster_url: item.poster_url.and_then(web_url),
        overview: item.overview.map(|s| s.chars().take(1000).collect()),
        rating_tmdb: None,
        rank: item.rank,
        bangumi_id: item.bangumi_id,
        rating_bangumi: item.vote_average.filter(|v| (0.0..=10.0).contains(v)),
        external_url: item.external_url.and_then(web_url),
        poster_path: None,
        backdrop_url: None,
        genre_ids: Vec::new(),
        popularity: None,
    })
}

async fn resolve_chart_tmdb(
    state: &AppState,
    client: Option<&TmdbClient>,
    mut item: DiscoverChartItem,
) -> DiscoverChartItem {
    if let (0, Some(id), Some(client)) = (item.tmdb_id, item.bangumi_id, client) {
        let key = format!(
            "mrd:browse:tmdb:{}:{id}:{}:{:?}",
            client.cache_scope(),
            item.media_kind,
            item.release_year
        );
        let hit: Option<CandidateMatch> = if let Some(value) = state.cache.get_json(&key).await {
            value
        } else {
            let subject = BangumiSubject {
                id,
                subject_type: 2,
                name: item.original_title.clone().unwrap_or_default(),
                name_cn: item.title.clone(),
                date: item.release_year.map(|year| format!("{year:04}")),
                platform: if item.media_kind == "movie" {
                    "movie".to_owned()
                } else {
                    String::new()
                },
            };
            match find_tmdb_for_bangumi(client, &subject).await {
                Ok(hit) => {
                    state
                        .cache
                        .set_json(&key, &hit, SEASON_CACHE_TTL_SECS)
                        .await;
                    hit
                }
                Err(_) => None,
            }
        };
        if let Some(hit) = hit {
            item.tmdb_id = hit.media_external_id.parse().unwrap_or(0);
            item.poster_path = hit.poster_path;
            item.rating_tmdb = hit.vote_average;
            item.genre_ids = hit.genre_ids;
        }
    }
    item
}

async fn fixed_chart_items(
    state: &AppState,
    client: &TmdbClient,
    chart: &str,
    page: u32,
) -> Result<Vec<DiscoverChartItem>, MediaError> {
    let cache_key = format!("mrd:discover:{}:{chart}:{page}", client.cache_scope());
    if let Some(cached) = state.cache.get_json(&cache_key).await {
        return Ok(cached);
    }
    let fetched = client.fetch_discover_chart(chart, page).await?;
    state
        .cache
        .set_json(&cache_key, &fetched, DISCOVER_CACHE_TTL_SECS)
        .await;
    Ok(fetched)
}

fn discover_filter(
    query: &DiscoverChartsQuery,
    year: Option<u16>,
    request_id: &str,
) -> Result<DiscoverFilter, ApiError> {
    let kind = match query.kind.as_deref().map(str::trim) {
        None | Some("" | "movie") => "movie",
        Some("tv") => "tv",
        Some("anime") => "anime",
        Some(_) => {
            return Err(ApiError::bad_request(
                "INVALID_MEDIA_KIND",
                "媒体类型仅支持 movie、tv 或 anime",
                request_id,
            ));
        }
    };
    let sort = match query.sort.as_deref().map(str::trim) {
        None | Some("" | "popular") => "popular",
        Some("rating") => "rating",
        Some("newest") => "newest",
        Some(_) => {
            return Err(ApiError::bad_request(
                "INVALID_SORT",
                "排序仅支持 popular、rating 或 newest",
                request_id,
            ));
        }
    };
    let region = match query.region.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(r) if r.len() == 2 && r.bytes().all(|b| b.is_ascii_alphabetic()) => {
            Some(r.to_ascii_uppercase())
        }
        Some(_) => {
            return Err(ApiError::bad_request(
                "INVALID_REGION",
                "地区需为两位国家代码，例如 CN、JP、US",
                request_id,
            ));
        }
    };
    Ok(DiscoverFilter {
        kind,
        genre: query.genre,
        region,
        year,
        sort,
    })
}

async fn filtered_chart_items(
    state: &AppState,
    client: &TmdbClient,
    filter: &DiscoverFilter,
    page: u32,
) -> Result<Vec<DiscoverChartItem>, MediaError> {
    let dim = |v: Option<String>| v.unwrap_or_else(|| "-".to_owned());
    let cache_key = format!(
        "mrd:discover:{}:filter:{}:{}:{}:{}:{}:{page}",
        client.cache_scope(),
        filter.kind,
        dim(filter.genre.map(|g| g.to_string())),
        dim(filter.region.clone()),
        dim(filter.year.map(|y| y.to_string())),
        filter.sort,
    );
    if let Some(cached) = state.cache.get_json(&cache_key).await {
        return Ok(cached);
    }
    let fetched = client.discover_filtered(filter, page).await?;
    state
        .cache
        .set_json(&cache_key, &fetched, DISCOVER_CACHE_TTL_SECS)
        .await;
    Ok(fetched)
}

/// One page of the Bangumi anime ranking, each subject mapped to its `TMDb` work when a strict
/// name/year match exists (unmapped entries keep `tmdb_id` 0).
async fn bangumi_rank_items(
    state: &AppState,
    client: &TmdbClient,
    year: Option<u16>,
    page: u32,
) -> Result<Vec<DiscoverChartItem>, MediaError> {
    let cache_key = format!(
        "mrd:discover:{}:bangumi_rank:{}:{page}",
        client.cache_scope(),
        year.map_or_else(|| "-".to_owned(), |y| y.to_string())
    );
    if let Some(cached) = state.cache.get_json(&cache_key).await {
        return Ok(cached);
    }
    let ranked = state
        .media_pipeline
        .bangumi
        .ranked_anime(
            (page - 1) * BANGUMI_RANK_PAGE_SIZE,
            BANGUMI_RANK_PAGE_SIZE,
            year,
        )
        .await?;
    let mapped: Vec<(
        BangumiRankedSubject,
        Result<Option<CandidateMatch>, MediaError>,
    )> = stream::iter(ranked)
        .map(|r| async move {
            let hit = find_tmdb_for_bangumi(client, &r.subject).await;
            (r, hit)
        })
        .buffered(4)
        .collect()
        .await;
    let mut complete = true;
    let items: Vec<DiscoverChartItem> = mapped
        .into_iter()
        .map(|(r, hit)| {
            let hit = hit.unwrap_or_else(|err| {
                tracing::warn!(error = %err, bgm_id = r.subject.id, "Bangumi→TMDb mapping failed");
                complete = false;
                None
            });
            bangumi_chart_item(client, &r, hit)
        })
        .collect();
    let ttl = if complete {
        BANGUMI_RANK_CACHE_TTL_SECS
    } else {
        DISCOVER_CACHE_TTL_SECS
    };
    state.cache.set_json(&cache_key, &items, ttl).await;
    Ok(items)
}

fn bangumi_chart_item(
    client: &TmdbClient,
    ranked: &BangumiRankedSubject,
    hit: Option<CandidateMatch>,
) -> DiscoverChartItem {
    let s = &ranked.subject;
    let title = [s.name_cn.trim(), s.name.trim()]
        .into_iter()
        .find(|t| !t.is_empty())
        .unwrap_or_default()
        .to_owned();
    let original_title = Some(s.name.trim().to_owned()).filter(|n| !n.is_empty() && *n != title);
    let poster_path = hit.as_ref().and_then(|h| h.poster_path.clone());
    let poster_url = poster_path
        .as_deref()
        .map(|p| client.image_url(p, "w500"))
        .or_else(|| ranked.cover_url());
    DiscoverChartItem {
        tmdb_id: hit
            .as_ref()
            .and_then(|h| h.media_external_id.parse().ok())
            .unwrap_or(0),
        media_kind: if s.is_movie() { "movie" } else { "anime" }.to_owned(),
        title,
        original_title,
        release_year: s.year(),
        overview: hit.as_ref().and_then(|h| h.overview.clone()),
        poster_path,
        poster_url,
        backdrop_url: None,
        rating_tmdb: hit.as_ref().and_then(|h| h.vote_average),
        genre_ids: hit.map(|h| h.genre_ids).unwrap_or_default(),
        popularity: None,
        rank: (ranked.rating.rank > 0).then_some(ranked.rating.rank),
        bangumi_id: Some(s.id),
        rating_bangumi: (ranked.rating.score > 0.0).then_some(ranked.rating.score),
        external_url: None,
    }
}

/// Query for `GET /api/v1/subscriptions/calendar` (`YYYY-MM-DD`, inclusive).
#[derive(Debug, Deserialize)]
pub struct CalendarQuery {
    pub from: Option<String>,
    pub to: Option<String>,
}

/// One episode of a tracked series placed on its air date.
#[derive(Debug, Serialize)]
pub struct CalendarEntry {
    pub date: String,
    pub subscription_id: Uuid,
    pub tmdb_id: String,
    pub media_kind: String,
    pub title: String,
    pub poster_path: Option<String>,
    pub season_number: i32,
    pub episode_number: i32,
    pub episode_name: Option<String>,
    /// `in_library`, `missing` (aired, not indexed) or `upcoming`.
    pub status: &'static str,
}

/// Response for `GET /api/v1/subscriptions/calendar`.
#[derive(Debug, Serialize)]
pub struct CalendarResponse {
    pub from: String,
    pub to: String,
    pub today: String,
    pub tmdb_configured: bool,
    pub entries: Vec<CalendarEntry>,
}

/// `GET /api/v1/subscriptions/calendar` lays tracked series episodes out by air date with library status.
pub async fn subscription_calendar(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
    Query(query): Query<CalendarQuery>,
) -> Result<ApiSuccess<CalendarResponse>, ApiError> {
    let today = OffsetDateTime::now_utc().date();
    let (from, to) = calendar_range(&query, today, &request_id)?;

    let mut response = CalendarResponse {
        from: from.to_string(),
        to: to.to_string(),
        today: today.to_string(),
        tmdb_configured: true,
        entries: Vec::new(),
    };
    let client = match state.media_pipeline.build_tmdb_client().await {
        Ok(c) => c,
        Err(MediaError::ScraperNotConfigured(_)) => {
            response.tmdb_configured = false;
            return Ok(ApiSuccess::ok(response, request_id));
        }
        Err(err) => return Err(ApiError::from_media(&err, &request_id)),
    };

    let pool = state.db.pool();
    let subs = DiscoverRepo::list_all_subscriptions(pool, None)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    for sub in subs.iter().filter(|s| {
        s.media_source == "tmdb"
            && s.media_kind != "movie"
            && !matches!(s.state.as_str(), "rejected" | "requested")
    }) {
        let Ok(tmdb_id) = sub.media_external_id.parse::<u64>() else {
            continue;
        };
        let season = sub.target_season.unwrap_or(1);
        let Some(episodes) =
            season_episodes_cached(&state, &client, tmdb_id, season, &request_id).await
        else {
            continue;
        };
        let indexed: HashSet<i32> = DiscoverRepo::list_indexed_episode_numbers(
            pool,
            "tmdb",
            &sub.media_external_id,
            season,
        )
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .into_iter()
        .collect();
        for ep in episodes {
            let Some(aired) = ep.air_date.as_deref().and_then(parse_ymd) else {
                continue;
            };
            if aired < from || aired > to {
                continue;
            }
            let status = if indexed.contains(&ep.episode_number) {
                "in_library"
            } else if aired > today {
                "upcoming"
            } else {
                "missing"
            };
            response.entries.push(CalendarEntry {
                date: aired.to_string(),
                subscription_id: sub.id,
                tmdb_id: sub.media_external_id.clone(),
                media_kind: sub.media_kind.clone(),
                title: sub.title.clone(),
                poster_path: sub.poster_path.clone(),
                season_number: ep.season_number,
                episode_number: ep.episode_number,
                episode_name: ep.name,
                status,
            });
        }
    }
    response.entries.sort_by(|a, b| {
        (&a.date, &a.title, a.episode_number).cmp(&(&b.date, &b.title, b.episode_number))
    });
    Ok(ApiSuccess::ok(response, request_id))
}

/// Resolves the inclusive calendar window (default: a week back to a month ahead, at most 62 days).
fn calendar_range(
    query: &CalendarQuery,
    today: Date,
    request_id: &str,
) -> Result<(Date, Date), ApiError> {
    let parse = |raw: Option<&str>, field: &str| -> Result<Option<Date>, ApiError> {
        raw.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                parse_ymd(s).ok_or_else(|| {
                    ApiError::bad_request(
                        "INVALID_DATE",
                        format!("{field} 需为 YYYY-MM-DD 格式"),
                        request_id,
                    )
                })
            })
            .transpose()
    };
    let from = parse(query.from.as_deref(), "from")?.unwrap_or(today - Duration::days(7));
    let to = parse(query.to.as_deref(), "to")?.unwrap_or(today + Duration::days(30));
    if to < from || (to - from).whole_days() > CALENDAR_MAX_DAYS {
        return Err(ApiError::bad_request(
            "INVALID_DATE_RANGE",
            format!("日期范围需在 {CALENDAR_MAX_DAYS} 天以内且起始不晚于结束"),
            request_id,
        ));
    }
    Ok((from, to))
}

/// Reads one season's episode list through a 6h `Valkey` cache; `None` when `TMDb` fails.
async fn season_episodes_cached(
    state: &AppState,
    client: &TmdbClient,
    tmdb_id: u64,
    season: i32,
    request_id: &str,
) -> Option<Vec<ScrapedEpisode>> {
    let cache_key = format!("mrd:tmdb:season:{tmdb_id}:{season}");
    if let Some(cached) = state
        .cache
        .get_json::<Vec<ScrapedEpisode>>(&cache_key)
        .await
    {
        return Some(cached);
    }
    match client.tv_season_episodes(tmdb_id, season).await {
        Ok(eps) => {
            state
                .cache
                .set_json(&cache_key, &eps, SEASON_CACHE_TTL_SECS)
                .await;
            Some(eps)
        }
        Err(err) => {
            tracing::warn!(request_id, tmdb_id, season, error = %err, "calendar: season fetch failed");
            None
        }
    }
}

/// Latest `TMDb` season that already has episodes (specials excluded), falling back to season 1.
async fn latest_season(state: &AppState, tmdb_id: u64) -> i32 {
    if tmdb_id > 0
        && let Ok(client) = state.media_pipeline.build_tmdb_client().await
        && let Ok(details) = client.tv_details(tmdb_id).await
    {
        return details
            .seasons
            .iter()
            .filter(|s| s.season_number > 0 && s.episode_count > 0)
            .map(|s| s.season_number)
            .max()
            .unwrap_or(1);
    }
    1
}

/// Parses a strict `YYYY-MM-DD` date.
fn parse_ymd(raw: &str) -> Option<Date> {
    let mut parts = raw.trim().splitn(3, '-');
    let year = parts.next()?.parse::<i32>().ok()?;
    let month = Month::try_from(parts.next()?.parse::<u8>().ok()?).ok()?;
    let day = parts.next()?.parse::<u8>().ok()?;
    Date::from_calendar_date(year, month, day).ok()
}

/// Optional paging of a list endpoint; without `page` the legacy array comes back.
#[derive(Debug, Deserialize)]
pub struct OptionalPageQuery {
    pub page: Option<i64>,
    #[serde(default = "default_page_size")]
    pub page_size: i64,
}

impl OptionalPageQuery {
    /// `(page, page_size, offset)` when a page was asked for.
    fn resolve(&self) -> Option<(i64, i64, i64)> {
        self.page.map(|page| {
            PageQuery {
                page,
                page_size: self.page_size,
            }
            .resolve()
        })
    }
}

/// A page of a list with the total across all pages; `pending` only for requests.
#[derive(Debug, Serialize)]
pub struct ListPage<T> {
    pub items: Vec<T>,
    pub total: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<i64>,
    pub page: i64,
    pub page_size: i64,
}

/// A page when one was asked for, else the legacy capped array.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum MaybePaged<T> {
    Page(ListPage<T>),
    All(Vec<T>),
}

/// `GET /api/v1/subscriptions` lists tracked series and movie subscriptions.
pub async fn list_subscriptions(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
    Query(q): Query<OptionalPageQuery>,
) -> Result<ApiSuccess<MaybePaged<SubscriptionRecord>>, ApiError> {
    let pool = state.db.pool();
    let db_err = |err| ApiError::from_db(&err, &request_id);
    let Some((page, page_size, offset)) = q.resolve() else {
        let items = DiscoverRepo::list_subscriptions(pool, None, None, 0, 100)
            .await
            .map_err(db_err)?;
        return Ok(ApiSuccess::ok(MaybePaged::All(items), request_id));
    };
    let (items, total) = tokio::try_join!(
        DiscoverRepo::list_subscriptions(pool, None, None, offset, page_size),
        DiscoverRepo::count_subscriptions(pool),
    )
    .map_err(db_err)?;
    Ok(ApiSuccess::ok(
        MaybePaged::Page(ListPage {
            items,
            total,
            pending: None,
            page,
            page_size,
        }),
        request_id,
    ))
}

/// `POST /api/v1/subscriptions` creates a tracked subscription and calculates missing episodes when applicable.
pub async fn create_subscription(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    Json(payload): Json<CreateSubscriptionRequest>,
) -> Result<(StatusCode, ApiSuccess<CreateSubscriptionResponse>), ApiError> {
    let (record, created) = subscribe_title(&state, admin.0.user_id, payload, &request_id).await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        ApiSuccess::ok(
            CreateSubscriptionResponse {
                created,
                subscription: record,
            },
            request_id,
        ),
    ))
}

/// Subscribes `user_id` to a `TMDb` title, or returns the existing subscription
/// (shared by the API and the Telegram bot).
pub(crate) async fn subscribe_title(
    state: &AppState,
    user_id: Uuid,
    payload: CreateSubscriptionRequest,
    request_id: &str,
) -> Result<(SubscriptionRecord, bool), ApiError> {
    if payload.tmdb_id == 0 || payload.title.trim().is_empty() {
        return Err(ApiError::bad_request(
            "INVALID_SUBSCRIPTION_INPUT",
            "请提供有效的 TMDb 编号与影片名称",
            request_id,
        ));
    }
    let normalized_kind = normalize_media_kind(&payload.media_kind, request_id)?;
    let target_season = if normalized_kind == "movie" {
        None
    } else {
        Some(match payload.target_season {
            Some(season) => season.max(0),
            None => latest_season(state, payload.tmdb_id).await,
        })
    };

    let (sub_state, missing_eps) =
        compute_subscription_progress(state, payload.tmdb_id, normalized_kind, target_season)
            .await
            .unwrap_or(("searching", Vec::new()));

    let ext_id = payload.tmdb_id.to_string();
    let (record, created) = DiscoverRepo::create_or_get_subscription(
        state.db.pool(),
        NewSubscriptionParams {
            user_id,
            media_source: "tmdb",
            media_external_id: &ext_id,
            media_kind: normalized_kind,
            title: payload.title.trim(),
            original_title: payload.original_title.as_deref(),
            release_year: payload.release_year,
            poster_path: payload.poster_path.as_deref(),
            overview: payload.overview.as_deref(),
            state: sub_state,
            target_season,
            missing_episodes: &missing_eps,
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, request_id))?;

    if created {
        state.event_bus.publish_admin(
            "subscription.updated",
            json!({ "action": "created", "subscription_id": record.id }),
        );
        if record.state == "fulfilled" {
            finish_if_over(state, &record)
                .await
                .map_err(|err| ApiError::from_db(&err, request_id))?;
        } else {
            crate::acquisition::acquire_soon(state, record.id);
        }
    }

    Ok((record, created))
}

/// `POST /api/v1/subscriptions/{id}/refresh` recalculates missing episodes and library fulfillment.
pub async fn refresh_subscription(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<SubscriptionRecord>, ApiError> {
    let existing = DiscoverRepo::find_subscription_by_id(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到指定的追踪订阅", &request_id))?;

    let updated = refresh_progress(&state, existing)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .record;

    state.event_bus.publish_admin(
        "subscription.updated",
        json!({ "action": "refreshed", "subscription_id": updated.id }),
    );
    Ok(ApiSuccess::ok(updated, request_id))
}

/// `DELETE /api/v1/subscriptions/{id}` removes a tracked subscription.
pub async fn delete_subscription(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<serde_json::Value>, ApiError> {
    let deleted = DiscoverRepo::delete_subscription(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    if !deleted {
        return Err(ApiError::not_found("未找到指定的追踪订阅", &request_id));
    }
    state.event_bus.publish_admin(
        "subscription.updated",
        json!({ "action": "deleted", "subscription_id": id }),
    );
    Ok(ApiSuccess::ok(json!({ "deleted": true }), request_id))
}

/// `GET /api/v1/requests` lists family requests (admins see all; members see their own).
pub async fn list_media_requests(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    Query(q): Query<OptionalPageQuery>,
) -> Result<ApiSuccess<MaybePaged<MediaRequestRecord>>, ApiError> {
    let filter_user = if auth.role == UserRole::SuperAdmin {
        None
    } else {
        Some(auth.user_id)
    };
    let pool = state.db.pool();
    let db_err = |err| ApiError::from_db(&err, &request_id);
    let Some((page, page_size, offset)) = q.resolve() else {
        let rows = DiscoverRepo::list_requests(pool, filter_user, None, 0, 100)
            .await
            .map_err(db_err)?;
        return Ok(ApiSuccess::ok(MaybePaged::All(rows), request_id));
    };
    let (items, (total, pending)) = tokio::try_join!(
        DiscoverRepo::list_requests(pool, filter_user, None, offset, page_size),
        DiscoverRepo::count_requests(pool, filter_user),
    )
    .map_err(db_err)?;
    Ok(ApiSuccess::ok(
        MaybePaged::Page(ListPage {
            items,
            total,
            pending: Some(pending),
            page,
            page_size,
        }),
        request_id,
    ))
}

/// `POST /api/v1/requests` submits a family media request.
pub async fn create_media_request(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    Json(payload): Json<CreateMediaRequestPayload>,
) -> Result<(StatusCode, ApiSuccess<MediaRequestRecord>), ApiError> {
    if payload.tmdb_id == 0 || payload.title.trim().is_empty() {
        return Err(ApiError::bad_request(
            "INVALID_MEDIA_REQUEST",
            "请提供有效的影片名称与编号",
            &request_id,
        ));
    }
    let normalized_kind = normalize_media_kind(&payload.media_kind, &request_id)?;
    let ext_id = payload.tmdb_id.to_string();
    let note = payload
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let record = DiscoverRepo::create_request(
        state.db.pool(),
        NewMediaRequestParams {
            requester_id: auth.user_id,
            media_source: "tmdb",
            media_external_id: &ext_id,
            media_kind: normalized_kind,
            title: payload.title.trim(),
            release_year: payload.release_year,
            poster_path: payload.poster_path.as_deref(),
            note,
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    state.event_bus.publish_admin(
        "request.created",
        json!({
            "request_id": record.id,
            "requester": auth.username,
            "title": record.title,
        }),
    );

    Ok((StatusCode::CREATED, ApiSuccess::ok(record, request_id)))
}

/// `POST /api/v1/requests/{id}/review` approves (auto-subscribing) or rejects a family request.
pub async fn review_media_request(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(payload): Json<ReviewMediaRequestPayload>,
) -> Result<ApiSuccess<MediaRequestRecord>, ApiError> {
    let target_status = match payload.decision.trim() {
        "approve" => "approved",
        "reject" => "rejected",
        _ => {
            return Err(ApiError::bad_request(
                "INVALID_REVIEW_DECISION",
                "审批操作仅支持 approve 或 reject",
                &request_id,
            ));
        }
    };

    let existing = DiscoverRepo::find_request_by_id(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到指定的求片记录", &request_id))?;

    let mut linked_sub = None;
    if target_status == "approved" {
        let tmdb_id = existing.media_external_id.parse::<u64>().unwrap_or(0);
        let target_season = if existing.media_kind == "movie" {
            None
        } else {
            Some(latest_season(&state, tmdb_id).await)
        };
        let (sub_state, missing) =
            compute_subscription_progress(&state, tmdb_id, &existing.media_kind, target_season)
                .await
                .unwrap_or(("searching", Vec::new()));
        let (sub_rec, created) = DiscoverRepo::create_or_get_subscription(
            state.db.pool(),
            NewSubscriptionParams {
                user_id: existing.requester_id,
                media_source: &existing.media_source,
                media_external_id: &existing.media_external_id,
                media_kind: &existing.media_kind,
                title: &existing.title,
                original_title: None,
                release_year: existing.release_year,
                poster_path: existing.poster_path.as_deref(),
                overview: None,
                state: sub_state,
                target_season,
                missing_episodes: &missing,
            },
        )
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
        linked_sub = Some((sub_rec, created));
    }

    let mut updated = DiscoverRepo::review_request(
        state.db.pool(),
        id,
        admin.0.user_id,
        target_status,
        linked_sub.as_ref().map(|(sub, _)| sub.id),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?
    .ok_or_else(|| ApiError::not_found("未找到指定的求片记录", &request_id))?;
    match linked_sub {
        Some((sub, _)) if sub.state == "fulfilled" => {
            let finished = finish_if_over(&state, &sub)
                .await
                .map_err(|err| ApiError::from_db(&err, &request_id))?;
            if finished {
                "fulfilled".clone_into(&mut updated.status);
                updated.subscription_id = None;
            }
        }
        Some((sub, true)) => crate::acquisition::acquire_soon(&state, sub.id),
        _ => {}
    }

    state.event_bus.publish_user(
        "request.updated",
        existing.requester_id,
        json!({ "request_id": updated.id, "status": updated.status }),
    );

    Ok(ApiSuccess::ok(updated, request_id))
}

async fn enrich_discover_items(
    state: &AppState,
    user_id: Uuid,
    raw_items: Vec<DiscoverChartItem>,
    request_id: &str,
) -> Result<Vec<DiscoverEnrichedItem>, ApiError> {
    let ext_ids: Vec<String> = raw_items.iter().map(|i| i.tmdb_id.to_string()).collect();
    let pool = state.db.pool();
    let indexed_map = DiscoverRepo::find_indexed_external_ids(pool, "tmdb", &ext_ids)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    let (subs, reqs) = tokio::try_join!(
        DiscoverRepo::subscription_ids_by_external(pool, "tmdb", &ext_ids),
        DiscoverRepo::requested_external_ids(pool, user_id, "tmdb", &ext_ids),
    )
    .map_err(|err| ApiError::from_db(&err, request_id))?;

    let mut sub_by_ext: HashMap<String, Uuid> = HashMap::new();
    for (ext, id) in subs {
        sub_by_ext.entry(ext).or_insert(id);
    }
    let req_set: HashSet<String> = reqs.into_iter().collect();

    Ok(raw_items
        .into_iter()
        .map(|item| {
            let ext = item.tmdb_id.to_string();
            let media_item_id = indexed_map
                .get(&(ext.clone(), item.media_kind.clone()))
                .copied()
                .or_else(|| {
                    if item.media_kind == "anime" {
                        indexed_map.get(&(ext.clone(), "tv".to_owned())).copied()
                    } else {
                        None
                    }
                });
            let subscription_id = sub_by_ext.get(&ext).copied();
            let requested = req_set.contains(&ext);
            DiscoverEnrichedItem {
                item,
                in_library: media_item_id.is_some(),
                media_item_id,
                subscribed: subscription_id.is_some(),
                subscription_id,
                requested,
            }
        })
        .collect())
}

/// Tells notifier plugins that a subscription has everything it asked for.
fn notify_fulfilled(state: &AppState, sub: &SubscriptionRecord) {
    let what = match sub.target_season {
        Some(season) if sub.media_kind != "movie" => format!("《{}》第 {season} 季", sub.title),
        _ => format!("《{}》", sub.title),
    };
    crate::notifications::notify(
        state,
        meridian_plugin_host::Notification {
            topic: "subscription.updated".to_owned(),
            title: format!("订阅完成：{what}"),
            body: "已全部入库，可以观看了".to_owned(),
            poster_url: sub
                .poster_path
                .as_deref()
                .filter(|p| p.starts_with('/'))
                .map(|p| format!("https://image.tmdb.org/t/p/w342{p}")),
            level: "info".to_owned(),
            card: None,
            digest: Vec::new(),
        },
    );
}

/// Result of [`refresh_all_subscriptions`].
#[derive(Debug, Default, Serialize)]
pub struct SubscriptionRefreshReport {
    pub checked: usize,
    pub changed: usize,
    pub fulfilled: usize,
}

/// Recomputes missing episodes for every subscription (workflow node
/// `discover.refresh_subscriptions`) and takes finished ones off the list.
pub async fn refresh_all_subscriptions(
    state: &AppState,
) -> Result<SubscriptionRefreshReport, meridian_db::DbError> {
    let subs = DiscoverRepo::list_all_subscriptions(state.db.pool(), None).await?;
    let mut report = SubscriptionRefreshReport::default();
    for sub in subs {
        if matches!(sub.state.as_str(), "rejected" | "requested") {
            continue;
        }
        report.checked += 1;
        let refreshed = refresh_progress(state, sub).await?;
        report.changed += usize::from(refreshed.changed || refreshed.finished);
        report.fulfilled += usize::from(refreshed.fulfilled);
    }
    if report.changed > 0 {
        state.event_bus.publish_admin(
            "subscription.updated",
            json!({ "action": "refreshed_all", "changed": report.changed }),
        );
    }
    Ok(report)
}

struct Refreshed {
    record: SubscriptionRecord,
    changed: bool,
    /// Became complete just now.
    fulfilled: bool,
    /// Was taken off the list.
    finished: bool,
}

/// Compares a subscription with the library, stores what changed and finishes it when nothing
/// more can come.
async fn refresh_progress(
    state: &AppState,
    sub: SubscriptionRecord,
) -> Result<Refreshed, meridian_db::DbError> {
    let tmdb_id = sub.media_external_id.parse::<u64>().unwrap_or(0);
    let mut out = Refreshed {
        record: sub,
        changed: false,
        fulfilled: false,
        finished: false,
    };
    let sub = &out.record;
    let Some((next, missing)) =
        compute_subscription_progress(state, tmdb_id, &sub.media_kind, sub.target_season).await
    else {
        return Ok(out);
    };
    if next != sub.state || missing != sub.missing_episodes {
        out.fulfilled = next == "fulfilled" && sub.state != "fulfilled";
        if out.fulfilled {
            notify_fulfilled(state, sub);
        }
        let pool = state.db.pool();
        if let Some(record) =
            DiscoverRepo::update_subscription_state(pool, sub.id, next, Some(&missing)).await?
        {
            out.record = record;
            out.changed = true;
        }
    }
    if next == "fulfilled" {
        out.finished = finish_if_over(state, &out.record).await?;
    }
    Ok(out)
}

/// Takes a complete subscription off the list: a film at once, a season only when no more
/// episodes of it can come. Returns whether it did.
async fn finish_if_over(
    state: &AppState,
    sub: &SubscriptionRecord,
) -> Result<bool, meridian_db::DbError> {
    if sub.media_kind != "movie" {
        let Ok(tmdb_id) = sub.media_external_id.parse::<u64>() else {
            return Ok(false);
        };
        let Ok(client) = state.media_pipeline.build_tmdb_client().await else {
            return Ok(false);
        };
        let over = client
            .tv_progress(tmdb_id)
            .await
            .is_ok_and(|p| season_is_over(&p, sub.target_season.unwrap_or(1)));
        if !over {
            return Ok(false);
        }
    }
    for (request_id, requester) in
        DiscoverRepo::finish_subscription(state.db.pool(), sub.id).await?
    {
        state.event_bus.publish_user(
            "request.updated",
            requester,
            json!({ "request_id": request_id, "status": "fulfilled" }),
        );
    }
    Ok(true)
}

/// Whether a season gets no more episodes: the series ended, or went on to a later season.
fn season_is_over(p: &SeriesProgressRecord, season: i32) -> bool {
    if matches!(p.status.as_deref(), Some("Ended" | "Canceled")) {
        return true;
    }
    season > 0
        && p.next_season != Some(season)
        && p.seasons
            .iter()
            .any(|s| s.season_number > season && s.episode_count > 0)
}

/// State and missing episodes as the library stands now; `None` when the library or `TMDb`
/// cannot be read, so nothing is concluded from it.
async fn compute_subscription_progress(
    state: &AppState,
    tmdb_id: u64,
    media_kind: &str,
    target_season: Option<i32>,
) -> Option<(&'static str, Vec<i32>)> {
    let ext_id = tmdb_id.to_string();
    let pool = state.db.pool();

    if media_kind == "movie" {
        let held = DiscoverRepo::movie_in_library(pool, "tmdb", &ext_id)
            .await
            .ok()?;
        return Some((if held { "fulfilled" } else { "searching" }, Vec::new()));
    }

    let season = target_season.unwrap_or(1);
    let indexed_eps: HashSet<i32> =
        DiscoverRepo::list_indexed_episode_numbers(pool, "tmdb", &ext_id, season)
            .await
            .ok()?
            .into_iter()
            .collect();
    let missing: Vec<i32> = season_episodes(state, tmdb_id, season)
        .await?
        .into_iter()
        .map(|e| e.episode_number)
        .filter(|n| !indexed_eps.contains(n))
        .collect();
    Some(if missing.is_empty() && !indexed_eps.is_empty() {
        ("fulfilled", missing)
    } else {
        ("searching", missing)
    })
}

async fn season_episodes(
    state: &AppState,
    tmdb_id: u64,
    season: i32,
) -> Option<Vec<ScrapedEpisode>> {
    if tmdb_id == 0 {
        return None;
    }
    let client = state.media_pipeline.build_tmdb_client().await.ok()?;
    client.tv_season_episodes(tmdb_id, season).await.ok()
}

/// Episode numbers of a season that have aired; `None` when `TMDb` cannot say.
pub(crate) async fn aired_episodes(
    state: &AppState,
    tmdb_id: &str,
    season: i32,
) -> Option<HashSet<i32>> {
    let tmdb_id = tmdb_id.parse::<u64>().ok()?;
    let episodes = season_episodes(state, tmdb_id, season).await?;
    Some(aired_by(&episodes, OffsetDateTime::now_utc().date()))
}

/// An episode without a date counts as aired once a later one has.
fn aired_by(episodes: &[ScrapedEpisode], today: Date) -> HashSet<i32> {
    let date = |e: &ScrapedEpisode| e.air_date.as_deref().and_then(parse_ymd);
    let latest = episodes
        .iter()
        .filter(|e| date(e).is_some_and(|d| d <= today))
        .map(|e| e.episode_number)
        .max();
    episodes
        .iter()
        .filter(|e| match date(e) {
            Some(d) => d <= today,
            None => latest.is_some_and(|l| e.episode_number < l),
        })
        .map(|e| e.episode_number)
        .collect()
}

fn normalize_chart_name(raw: &str) -> &'static str {
    match raw.trim() {
        "trending_movie" => "trending_movie",
        "trending_tv" => "trending_tv",
        "popular_movie" => "popular_movie",
        "popular_tv" => "popular_tv",
        "top_rated_movie" => "top_rated_movie",
        "anime" => "anime",
        "discover" => "discover",
        "bangumi_rank" => "bangumi_rank",
        _ => "trending_all",
    }
}

fn normalize_media_kind<'a>(raw: &'a str, request_id: &str) -> Result<&'a str, ApiError> {
    match raw.trim() {
        "movie" => Ok("movie"),
        "tv" => Ok("tv"),
        "anime" => Ok("anime"),
        _ => Err(ApiError::bad_request(
            "INVALID_MEDIA_KIND",
            "媒体类型仅支持 movie、tv 或 anime",
            request_id,
        )),
    }
}

#[cfg(test)]
mod calendar_tests {
    use super::parse_ymd;

    #[test]
    fn parse_ymd_accepts_iso_dates_only() {
        assert_eq!(
            parse_ymd("2026-12-04").map(|d| d.to_string()).as_deref(),
            Some("2026-12-04")
        );
        assert!(parse_ymd("2026-13-01").is_none());
        assert!(parse_ymd("2026-02-30").is_none());
        assert!(parse_ymd("20261204").is_none());
        assert!(parse_ymd("").is_none());
    }
}

#[cfg(test)]
mod subscription_tests {
    use meridian_db::SeasonTotal;

    use super::*;

    fn series(status: &str, seasons: &[(i32, i32)], next: Option<i32>) -> SeriesProgressRecord {
        SeriesProgressRecord {
            tmdb_id: 1,
            status: Some(status.to_owned()),
            seasons: seasons
                .iter()
                .map(|&(season_number, episode_count)| SeasonTotal {
                    season_number,
                    episode_count,
                    air_date: None,
                })
                .collect(),
            last_season: None,
            last_episode: None,
            next_season: next,
            next_episode: None,
            next_air_date: None,
            fetched_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn a_season_is_over_once_nothing_can_follow() {
        let returning = "Returning Series";
        assert!(season_is_over(&series("Ended", &[(1, 10)], None), 1));
        assert!(!season_is_over(&series(returning, &[(1, 10)], None), 1));
        assert!(!season_is_over(
            &series(returning, &[(1, 10), (2, 0)], None),
            1
        ));
        assert!(season_is_over(
            &series(returning, &[(1, 10), (2, 8)], Some(2)),
            1
        ));
        assert!(!season_is_over(
            &series(returning, &[(1, 10), (2, 8)], Some(1)),
            1
        ));
        assert!(
            !season_is_over(&series(returning, &[(0, 3), (1, 10)], None), 0),
            "specials go on with the series"
        );
    }

    #[test]
    fn only_aired_episodes_are_searched() {
        let ep = |n: i32, date: Option<&str>| ScrapedEpisode {
            season_number: 1,
            episode_number: n,
            name: None,
            overview: None,
            air_date: date.map(str::to_owned),
            runtime_sec: None,
            still_path: None,
            still_url: None,
        };
        let eps = [
            ep(1, Some("2026-12-01")),
            ep(2, None),
            ep(3, Some("2026-12-16")),
            ep(4, Some("2026-12-23")),
            ep(5, None),
        ];
        let today = parse_ymd("2026-12-16").unwrap();
        assert_eq!(aired_by(&eps, today), HashSet::from([1, 2, 3]));
    }
}

#[cfg(test)]
mod plugin_chart_tests {
    use super::*;

    #[test]
    fn plugin_items_can_render_without_tmdb_and_reject_unsafe_links() {
        let item = plugin_chart_item(
            json!({"title":"新番", "bangumi_id":1, "external_url":"javascript:alert(0)",
            "poster_url":"https://example.test/poster.jpg"}),
        )
        .unwrap();
        assert_eq!(item.tmdb_id, 0);
        assert!(item.external_url.is_none());
        assert!(item.poster_url.is_some());
        assert!(!valid_category("../bad"));
    }
}
