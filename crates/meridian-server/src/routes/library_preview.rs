//! Admin library preview: libraries with their counts, title cards tagged with how each title
//! entered the library, saving a share-ingested title into the drive and fetching a title's
//! metadata again, and filling in missing Simplified Chinese subtitles. All run as Outbox
//! jobs, listed on the task page.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use meridian_db::{
    DbError, LibraryPreviewEpisode, LibraryPreviewFilter, LibraryPreviewItem, LibraryPreviewRepo,
    LibraryPreviewSummary, MediaDeleteScope, MediaRepo, OutboxJobRecord, SeasonSubscription,
    SeriesProgressRecord, SeriesProgressRepo,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth_middleware::AdminUser;
use crate::error::ApiError;
use crate::outbox_worker::{
    LibraryDeleteTarget, TOPIC_CONVERT, TOPIC_REFRESH_METADATA, TOPIC_SUBTITLE_FILL, active_items,
    active_library_deletes, enqueue_item_job, enqueue_library_delete,
};
use crate::response::{ApiSuccess, RequestId};
use crate::routes::discover::{CreateSubscriptionRequest, subscribe_title};
use crate::series_progress::{
    IndexedSeasons, ProgressSummary, SeasonProgress, indexed_by_item, is_airing, refresh_one,
    season_progress, summarize,
};
use crate::state::AppState;
use crate::upgrade::{TakeUpgradeRequest, UpgradeCheck};

/// A stored snapshot younger than this is shown as is when a series is opened.
const LIVE_PROGRESS_MAX_AGE: time::Duration = time::Duration::hours(1);

/// Query of `GET /api/v1/library-preview/items`.
#[derive(Debug, Deserialize)]
pub struct ItemsQuery {
    pub library_id: Option<Uuid>,
    /// `share`, `cloud`, `local`, `mixed` or `expired`.
    pub ingest: Option<String>,
    pub kind: Option<String>,
    pub q: Option<String>,
    pub sort: Option<String>,
    #[serde(default = "first_page")]
    pub page: i64,
    #[serde(default = "default_page_size")]
    pub page_size: i64,
}

const fn first_page() -> i64 {
    1
}

const fn default_page_size() -> i64 {
    48
}

/// Response of `GET /api/v1/library-preview/items`.
#[derive(Debug, Serialize)]
pub struct ItemsPage {
    pub items: Vec<PreviewCard>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
    /// Titles whose share files are being saved into the drive.
    pub converting: Vec<Uuid>,
    /// Titles whose metadata is being fetched again.
    pub refreshing: Vec<Uuid>,
    /// Titles whose Simplified Chinese subtitles are being filled in.
    pub subtitling: Vec<Uuid>,
    /// Titles queued for or undergoing deletion.
    pub deleting: Vec<Uuid>,
    /// A subtitle translation plugin is enabled.
    pub subtitle_fill_ready: bool,
}

/// Body of `POST /api/v1/library-preview/items/delete`.
#[derive(Debug, Deserialize)]
pub struct DeleteItemsRequest {
    pub item_ids: Vec<Uuid>,
}

const MAX_BATCH_DELETE_ITEMS: usize = 200;

/// A title card; series carry their completeness once `TMDb` has been asked.
#[derive(Debug, Serialize)]
pub struct PreviewCard {
    #[serde(flatten)]
    pub item: LibraryPreviewItem,
    pub progress: Option<ProgressSummary>,
}

/// One row of `GET /api/v1/library-preview/items/{id}/episodes`.
#[derive(Debug, Serialize)]
pub struct EpisodeRow {
    #[serde(flatten)]
    pub episode: LibraryPreviewEpisode,
    /// Queued for or undergoing deletion, alone or with its series.
    pub deleting: bool,
}

/// One season of [`SeriesProgressDetail`].
#[derive(Debug, Serialize)]
pub struct SeasonRow {
    #[serde(flatten)]
    pub progress: SeasonProgress,
    pub subscription: Option<SeasonSubscription>,
}

/// Response of `GET /api/v1/library-preview/items/{id}/progress`.
#[derive(Debug, Serialize)]
pub struct SeriesProgressDetail {
    pub status: Option<String>,
    pub airing: bool,
    pub next_season: Option<i32>,
    pub next_episode: Option<i32>,
    /// `YYYY-MM-DD`.
    pub next_air_date: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub fetched_at: OffsetDateTime,
    pub seasons: Vec<SeasonRow>,
}

/// Body of `POST /api/v1/library-preview/items/{id}/subscribe`.
#[derive(Debug, Deserialize)]
pub struct SubscribeSeasonRequest {
    pub season: i32,
}

/// `TMDb` id of a series title; `None` for films and titles matched elsewhere.
fn series_tmdb_id(source: &str, kind: &str, external_id: &str) -> Option<i64> {
    (source == "tmdb" && kind != "movie")
        .then(|| external_id.parse::<i64>().ok())
        .flatten()
        .filter(|&id| id > 0)
}

async fn with_progress(
    state: &AppState,
    items: Vec<LibraryPreviewItem>,
) -> Result<Vec<PreviewCard>, DbError> {
    let series: Vec<(Uuid, i64)> = items
        .iter()
        .filter_map(|i| {
            series_tmdb_id(&i.media_source, &i.media_kind, &i.media_external_id).map(|t| (i.id, t))
        })
        .collect();
    let (snaps, indexed) = if series.is_empty() {
        (HashMap::new(), HashMap::new())
    } else {
        let tmdb_ids: Vec<i64> = series.iter().map(|s| s.1).collect();
        let item_ids: Vec<Uuid> = series.iter().map(|s| s.0).collect();
        let snaps: HashMap<i64, SeriesProgressRecord> =
            SeriesProgressRepo::by_ids(state.db.pool(), &tmdb_ids)
                .await?
                .into_iter()
                .map(|s| (s.tmdb_id, s))
                .collect();
        (snaps, indexed_by_item(state, &item_ids).await?)
    };
    let tmdb_of: HashMap<Uuid, i64> = series.into_iter().collect();
    let empty = IndexedSeasons::new();
    Ok(items
        .into_iter()
        .map(|item| {
            let progress = tmdb_of
                .get(&item.id)
                .and_then(|t| snaps.get(t))
                .filter(|s| !s.seasons.is_empty())
                .map(|s| summarize(s, indexed.get(&item.id).unwrap_or(&empty)));
            PreviewCard { item, progress }
        })
        .collect())
}

fn clean(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty() && *s != "all")
}

/// `GET /api/v1/library-preview/libraries`
pub async fn list_libraries(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<Vec<LibraryPreviewSummary>>, ApiError> {
    let rows = LibraryPreviewRepo::summaries(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(rows, request_id))
}

/// `GET /api/v1/library-preview/items`
pub async fn list_items(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Query(q): Query<ItemsQuery>,
) -> Result<ApiSuccess<ItemsPage>, ApiError> {
    let filter = LibraryPreviewFilter {
        library_id: q.library_id,
        ingest: clean(q.ingest.as_deref()),
        media_kind: clean(q.kind.as_deref()),
        q: clean(q.q.as_deref()),
        sort: clean(q.sort.as_deref()),
        page: q.page.max(1),
        page_size: q.page_size.clamp(1, 120),
    };
    let db_err = |err| ApiError::from_db(&err, &request_id);
    let (items, total) = LibraryPreviewRepo::items(state.db.pool(), &filter)
        .await
        .map_err(db_err)?;
    let items = with_progress(&state, items).await.map_err(db_err)?;
    let converting = active_items(&state, TOPIC_CONVERT).await.map_err(db_err)?;
    let refreshing = active_items(&state, TOPIC_REFRESH_METADATA)
        .await
        .map_err(db_err)?;
    let subtitling = active_items(&state, TOPIC_SUBTITLE_FILL)
        .await
        .map_err(db_err)?;
    let deleting = active_library_deletes(&state).await.map_err(db_err)?;
    let subtitle_fill_ready = crate::subtitle_fill::plugin_ready(&state).await;
    Ok(ApiSuccess::ok(
        ItemsPage {
            items,
            total,
            page: filter.page,
            page_size: filter.page_size,
            converting,
            refreshing,
            subtitling,
            deleting,
            subtitle_fill_ready,
        },
        request_id,
    ))
}

/// `POST /api/v1/library-preview/items/delete` queues deleting one or more titles and their
/// owned cloud files, local files, metadata, caches, and organize logs.
pub async fn delete_items(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(admin): AdminUser,
    Json(body): Json<DeleteItemsRequest>,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    let mut seen = std::collections::HashSet::new();
    let unique_ids: Vec<Uuid> = body
        .item_ids
        .into_iter()
        .filter(|id| seen.insert(*id))
        .collect();
    if unique_ids.is_empty() {
        return Err(ApiError::bad_request(
            "EMPTY_SELECTION",
            "请至少选择一部作品",
            &request_id,
        ));
    }
    if unique_ids.len() > MAX_BATCH_DELETE_ITEMS {
        return Err(ApiError::bad_request(
            "TOO_MANY_ITEMS",
            format!("单次最多删除 {MAX_BATCH_DELETE_ITEMS} 部作品"),
            &request_id,
        ));
    }
    let rows = MediaRepo::list_delete_targets_by_ids(state.db.pool(), &unique_ids)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    if rows.is_empty() {
        return Err(ApiError::not_found("所选作品已不在媒体库中", &request_id));
    }
    let targets = rows
        .into_iter()
        .map(|(media_item_id, library_id, title)| LibraryDeleteTarget {
            media_item_id,
            library_id,
            title,
            episode_id: None,
        })
        .collect();
    let job = enqueue_library_delete(&state, &admin.username, targets)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(job, request_id))
}

/// `GET /api/v1/library-preview/items/{id}/episodes` lists the episodes in the library, specials
/// included.
pub async fn list_episodes(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<Vec<EpisodeRow>>, ApiError> {
    let db_err = |err| ApiError::from_db(&err, &request_id);
    let deleting = active_library_deletes(&state).await.map_err(db_err)?;
    let rows = LibraryPreviewRepo::episodes(state.db.pool(), id)
        .await
        .map_err(db_err)?
        .into_iter()
        .map(|episode| EpisodeRow {
            deleting: deleting.contains(&episode.id) || deleting.contains(&id),
            episode,
        })
        .collect();
    Ok(ApiSuccess::ok(rows, request_id))
}

/// `POST /api/v1/library-preview/items/{id}/episodes/{episode_id}/delete` queues deleting one
/// episode with every version of it.
pub async fn delete_episode(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(admin): AdminUser,
    AxumPath((id, episode_id)): AxumPath<(Uuid, Uuid)>,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    let db_err = |err| ApiError::from_db(&err, &request_id);
    let scope = MediaRepo::resolve_delete_scope(state.db.pool(), episode_id)
        .await
        .map_err(db_err)?
        .filter(|s| matches!(s, MediaDeleteScope::Episode { media_item_id, .. } if *media_item_id == id))
        .ok_or_else(|| ApiError::not_found("这一集已不在媒体库中", &request_id))?;
    let title = MediaRepo::delete_scope_label(state.db.pool(), &scope)
        .await
        .map_err(db_err)?
        .unwrap_or_default();
    let target = LibraryDeleteTarget {
        media_item_id: id,
        library_id: scope.library_id(),
        title,
        episode_id: Some(episode_id),
    };
    let job = enqueue_library_delete(&state, &admin.username, vec![target])
        .await
        .map_err(db_err)?;
    Ok(ApiSuccess::ok(job, request_id))
}

/// `POST /api/v1/library-preview/items/{id}/save-share` queues saving the title's share
/// files into the drive.
pub async fn save_share(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    let files = LibraryPreviewRepo::share_backed_files(state.db.pool(), Some(id), None)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let Some(first) = files.first() else {
        return Err(ApiError::bad_request(
            "NO_SHARE_FILES",
            "这部作品没有分享入库的文件",
            &request_id,
        ));
    };
    let job = enqueue_item_job(&state, TOPIC_CONVERT, id, &first.item_title)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(job, request_id))
}

/// `POST /api/v1/library-preview/items/{id}/refresh-metadata` queues fetching the title's
/// metadata and images again.
pub async fn refresh_metadata(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    let detail = MediaRepo::get_media_item_detail(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("作品不存在", &request_id))?;
    let job = enqueue_item_job(&state, TOPIC_REFRESH_METADATA, id, &detail.item.title)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(job, request_id))
}

/// `POST /api/v1/library-preview/items/{id}/fill-subtitles` queues filling in the title's
/// missing Simplified Chinese subtitles.
pub async fn fill_subtitles(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    if !crate::subtitle_fill::plugin_ready(&state).await {
        return Err(ApiError::bad_request(
            "NO_SUBTITLE_PLUGIN",
            "请先在插件中心安装并开启字幕翻译插件",
            &request_id,
        ));
    }
    let detail = MediaRepo::get_media_item_detail(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("作品不存在", &request_id))?;
    let job = enqueue_item_job(&state, TOPIC_SUBTITLE_FILL, id, &detail.item.title)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(job, request_id))
}

/// `GET /api/v1/library-preview/items/{id}/progress` compares a series with `TMDb`, season by
/// season, asking `TMDb` again when the stored snapshot is over an hour old.
pub async fn series_progress(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<SeriesProgressDetail>, ApiError> {
    let db_err = |err| ApiError::from_db(&err, &request_id);
    let (item, tmdb_id) = series_of(&state, id, &request_id).await?;
    let item_kind = item.media_kind;
    let stored = SeriesProgressRepo::by_ids(state.db.pool(), &[tmdb_id])
        .await
        .map_err(db_err)?
        .into_iter()
        .next();
    let snap = match stored {
        Some(s) if OffsetDateTime::now_utc() - s.fetched_at < LIVE_PROGRESS_MAX_AGE => s,
        stored => match refresh_one(&state, tmdb_id).await {
            Ok(fresh) => fresh,
            Err(err) => stored.ok_or_else(|| ApiError::from_media(&err, &request_id))?,
        },
    };
    let indexed = indexed_by_item(&state, &[id])
        .await
        .map_err(db_err)?
        .remove(&id)
        .unwrap_or_default();
    let mut subs: HashMap<i32, SeasonSubscription> = HashMap::new();
    for sub in SeriesProgressRepo::season_subscriptions(state.db.pool(), tmdb_id, &item_kind)
        .await
        .map_err(db_err)?
    {
        subs.entry(sub.target_season).or_insert(sub);
    }
    let seasons = season_progress(&snap, &indexed)
        .into_iter()
        .map(|progress| SeasonRow {
            subscription: subs.remove(&progress.season_number),
            progress,
        })
        .collect();
    Ok(ApiSuccess::ok(
        SeriesProgressDetail {
            airing: is_airing(&snap),
            status: snap.status,
            next_season: snap.next_season,
            next_episode: snap.next_episode,
            next_air_date: snap.next_air_date.map(|d| d.to_string()),
            fetched_at: snap.fetched_at,
            seasons,
        },
        request_id,
    ))
}

/// `POST /api/v1/library-preview/items/{id}/subscribe` subscribes one season of a series, or
/// returns the subscription it already has.
pub async fn subscribe_season(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(body): Json<SubscribeSeasonRequest>,
) -> Result<ApiSuccess<SeasonSubscription>, ApiError> {
    if body.season < 1 {
        return Err(ApiError::bad_request(
            "INVALID_SEASON",
            "请选择要订阅的季",
            &request_id,
        ));
    }
    let (item, tmdb_id_i64) = series_of(&state, id, &request_id).await?;
    let tmdb_id = u64::try_from(tmdb_id_i64).map_err(|_| not_a_series(&request_id))?;
    // Subscriptions show TMDb artwork; the library keeps only cached image hashes.
    let poster_path = match state.media_pipeline.build_tmdb_client().await {
        Ok(client) => client
            .tv_details(tmdb_id)
            .await
            .ok()
            .and_then(|d| d.poster_path),
        Err(_) => None,
    };
    let payload = CreateSubscriptionRequest {
        tmdb_id,
        media_kind: item.media_kind,
        title: item.title,
        original_title: item.original_title,
        release_year: item.release_year,
        poster_path,
        overview: item.overview,
        target_season: Some(body.season),
    };
    let (record, _) = subscribe_title(&state, admin.0.user_id, payload, &request_id).await?;
    Ok(ApiSuccess::ok(
        SeasonSubscription {
            id: record.id,
            target_season: body.season,
            state: record.state,
        },
        request_id,
    ))
}

/// Body of `POST /api/v1/library-preview/items/{id}/upgrades`.
#[derive(Debug, Deserialize)]
pub struct CheckUpgradesRequest {
    pub season: Option<i32>,
}

/// `POST /api/v1/library-preview/items/{id}/upgrades` looks for new episodes and better versions
/// of a title, without fetching anything.
pub async fn check_upgrades(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(body): Json<CheckUpgradesRequest>,
) -> Result<ApiSuccess<UpgradeCheck>, ApiError> {
    let check = crate::upgrade::check(&state, id, body.season)
        .await
        .map_err(|msg| ApiError::bad_request("UPGRADE_CHECK_FAILED", msg, &request_id))?;
    Ok(ApiSuccess::ok(check, request_id))
}

/// `POST /api/v1/library-preview/items/{id}/upgrades/take` fetches one release a check offered.
pub async fn take_upgrade(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(body): Json<TakeUpgradeRequest>,
) -> Result<ApiSuccess<()>, ApiError> {
    crate::upgrade::take(&state, id, body)
        .await
        .map_err(|msg| ApiError::bad_request("UPGRADE_FAILED", msg, &request_id))?;
    Ok(ApiSuccess::ok((), request_id))
}

fn not_a_series(request_id: &str) -> ApiError {
    ApiError::bad_request(
        "NOT_A_TMDB_SERIES",
        "只有按 TMDb 识别的剧集才有季集进度",
        request_id,
    )
}

/// Work record and `TMDb` id of the series `id`.
async fn series_of(
    state: &AppState,
    id: Uuid,
    request_id: &str,
) -> Result<(meridian_db::MediaItemRecord, i64), ApiError> {
    let detail = MediaRepo::get_media_item_detail(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
        .ok_or_else(|| ApiError::not_found("作品不存在", request_id))?;
    let item = detail.item;
    let tmdb_id = series_tmdb_id(
        &item.media_source,
        &item.media_kind,
        &item.media_external_id,
    )
    .ok_or_else(|| not_a_series(request_id))?;
    Ok((item, tmdb_id))
}
