//! Film series ("合集"): cinema endpoints and the background sync that records the series of
//! movies scraped without one and caches the series' images.

use std::path::Path;
use std::time::Duration;

use axum::extract::{Path as AxumPath, Query, State};
use meridian_db::{
    CinemaItemCard, CinemaItemFilters, CollectionFilter, CollectionRepo, CollectionSummary,
    DbError, PlaybackRepo,
};
use meridian_media::MediaError;
use meridian_media::scrape::ImageVariant;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;
use uuid::Uuid;

use crate::auth_middleware::AuthUser;
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;

const FIRST_SYNC_DELAY: Duration = Duration::from_mins(1);
const SYNC_INTERVAL: Duration = Duration::from_mins(30);
/// Pause between batches while a backlog is being worked off.
const BACKLOG_INTERVAL: Duration = Duration::from_secs(10);
const SYNC_BATCH: i64 = 200;
const SYNC_PAUSE: Duration = Duration::from_millis(120);

#[derive(Debug, Deserialize)]
pub struct CollectionsQuery {
    pub q: Option<String>,
    #[serde(default)]
    pub offset: i64,
    #[serde(default = "default_limit")]
    pub limit: i64,
}

const fn default_limit() -> i64 {
    60
}

#[derive(Debug, Serialize)]
pub struct CollectionsResponse {
    pub items: Vec<CollectionSummary>,
    pub total: i64,
}

#[derive(Debug, Serialize)]
pub struct CollectionDetailResponse {
    pub collection: CollectionSummary,
    /// The films by release year.
    pub items: Vec<CinemaItemCard>,
}

/// `GET /api/v1/cinema/collections` pages through the series with at least two visible films.
pub async fn list_collections(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    Query(query): Query<CollectionsQuery>,
) -> Result<ApiSuccess<CollectionsResponse>, ApiError> {
    let (items, total) = CollectionRepo::list(
        state.db.pool(),
        &auth.allowed_library_ids,
        CollectionFilter {
            query: query.q.as_deref(),
            offset: query.offset,
            limit: query.limit.clamp(1, 200),
            ..Default::default()
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        CollectionsResponse { items, total },
        request_id,
    ))
}

/// `GET /api/v1/cinema/collections/{tmdb_id}` returns a series and its visible films.
pub async fn get_collection(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    AxumPath(tmdb_id): AxumPath<i64>,
) -> Result<ApiSuccess<CollectionDetailResponse>, ApiError> {
    let pool = state.db.pool();
    let collection = CollectionRepo::get(pool, &auth.allowed_library_ids, tmdb_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到该合集", &request_id))?;
    let items = films(&state, auth.user_id, &auth.allowed_library_ids, tmdb_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        CollectionDetailResponse { collection, items },
        request_id,
    ))
}

async fn films(
    state: &AppState,
    user_id: Uuid,
    allowed_library_ids: &[Uuid],
    tmdb_id: i64,
) -> Result<Vec<CinemaItemCard>, DbError> {
    let (items, _) = PlaybackRepo::list_cinema_items(
        state.db.pool(),
        user_id,
        allowed_library_ids,
        None,
        None,
        None,
        "year",
        0,
        500,
        CinemaItemFilters {
            collection_tmdb_id: Some(tmdb_id),
            ascending: Some(true),
            ..Default::default()
        },
    )
    .await?;
    Ok(items)
}

/// Records series for one batch of movies and caches missing series images. Returns whether
/// another batch is waiting.
async fn sync_due(state: &AppState) -> Result<bool, MediaError> {
    let pool = state.db.pool();
    let movies = CollectionRepo::movies_due(pool, SYNC_BATCH).await?;
    let backlog = i64::try_from(movies.len()).unwrap_or(i64::MAX) >= SYNC_BATCH;
    let series = CollectionRepo::images_due(pool, SYNC_BATCH).await?;
    if movies.is_empty() && series.is_empty() {
        return Ok(false);
    }
    let client = state.media_pipeline.build_tmdb_client().await?;
    for raw_id in movies {
        let collection = match raw_id.parse::<u64>() {
            Ok(id) => match client.movie_collection(id).await {
                Err(MediaError::MetadataNotFound(_)) => Value::Null,
                other => other?,
            },
            Err(_) => Value::Null,
        };
        CollectionRepo::set_for_movie(pool, &raw_id, &collection).await?;
        tokio::time::sleep(SYNC_PAUSE).await;
    }

    let paths = state.media_pipeline.load_storage_paths().await?;
    let root = Path::new(&paths.cache_images_dir);
    for due in series {
        let mut shas = [None, None];
        let images = [
            (due.poster_path, "w780", ImageVariant::Poster),
            (due.backdrop_path, "w1280", ImageVariant::Backdrop),
        ];
        let mut failed = false;
        for (slot, (path, size, variant)) in shas.iter_mut().zip(images) {
            let Some(path) = path.filter(|p| !p.is_empty()) else {
                continue;
            };
            let url = client.image_url(&path, size);
            match state
                .media_pipeline
                .image_store
                .ingest_url(pool, root, &url, variant)
                .await
            {
                Ok(asset) => *slot = Some(asset.sha256_hex),
                Err(err) => {
                    failed = true;
                    tracing::debug!(tmdb_id = due.tmdb_id, error = %err, "collection image not cached");
                }
            }
        }
        // A failed download is tried again by the next sync; films' own posters stand in.
        if !failed {
            CollectionRepo::set_images(pool, due.tmdb_id, shas[0].as_deref(), shas[1].as_deref())
                .await?;
        }
    }
    Ok(backlog)
}

/// Keeps the series of every movie in the library recorded.
pub fn spawn_collection_sync(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        let mut wait = FIRST_SYNC_DELAY;
        loop {
            tokio::select! {
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
                () = tokio::time::sleep(wait) => {}
            }
            wait = match sync_due(&state).await {
                Ok(true) => BACKLOG_INTERVAL,
                Ok(false) => SYNC_INTERVAL,
                Err(err) => {
                    tracing::warn!(error = %err, "collection sync stopped");
                    SYNC_INTERVAL
                }
            };
        }
    });
}
