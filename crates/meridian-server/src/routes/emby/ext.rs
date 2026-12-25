//! Emby-protocol surface beyond the core browse/play loop (`FR-05` M2 "Emby complete subset"):
//! counts, virtual folders, filters, ancestors, images index, favorites, genres, search hints,
//! similar items, legacy `PlayingItems` progress, and handshake/aux endpoints clients call.

use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use meridian_core::hash_token;
use meridian_db::{CinemaItemFilters, MediaRepo, PlaybackRepo, StorageAndLibraryRepo};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::compat::{EmbyQueryMap, extract_client_meta};
use super::{
    EmbyAuthUser, EmbyBaseItemDto, EmbyItemsResult, EmbyProgressReport, EmbyTypeSelection,
    EmbyUserDataDto, build_emby_item_card_dto, build_library_collection_dto, build_session_info,
    default_emby_limit, emby_collection_type, emby_user_scope, ms_to_ticks, parse_emby_uuid,
    record_emby_session_report, resolve_any_item_dto, resolve_emby_user_data, server_id_hex,
    set_can_delete, verify_emby_user, write_emby_favorite,
};
use crate::diag_logs::PlaybackTrace;
use crate::error::ApiError;
use crate::response::RequestId;
use crate::routes::playback::verify_library_access;
use crate::state::AppState;

/// Stable Emby id for a genre name (genres have no table of their own).
pub(super) fn genre_id(name: &str) -> String {
    facet_id("genre", name)
}

/// Stable Emby id for a named facet value (genre, tag, year, rating) that has no table of its own.
fn facet_id(kind: &str, name: &str) -> String {
    hex::encode(
        hash_token(&format!("{kind}:{name}"))
            .get(..16)
            .unwrap_or_default(),
    )
}

/// Resolves `Genres=` / `GenreIds=` query values to one genre name visible to the caller.
pub(super) async fn resolve_genre_filter(
    state: &AppState,
    auth: &EmbyAuthUser,
    genres: Option<&str>,
    genre_ids: Option<&str>,
    request_id: &str,
) -> Result<Option<String>, ApiError> {
    if let Some(name) =
        genres.and_then(|raw| raw.split(['|', ',']).map(str::trim).find(|s| !s.is_empty()))
    {
        return Ok(Some(name.to_owned()));
    }
    let Some(wanted) = genre_ids
        .and_then(|raw| raw.split(['|', ',']).map(str::trim).find(|s| !s.is_empty()))
        .map(|s| s.replace('-', "").to_ascii_lowercase())
    else {
        return Ok(None);
    };
    let all = PlaybackRepo::list_genres(state.db.pool(), &auth.allowed_library_ids, None, None)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    // An unknown id must match nothing rather than silently dropping the filter.
    Ok(Some(
        all.into_iter()
            .map(|g| g.name)
            .find(|name| genre_id(name) == wanted)
            .unwrap_or_else(|| format!("\u{0}unknown:{wanted}")),
    ))
}

pub(super) fn folder_dto(
    server_id: &str,
    id: String,
    name: String,
    item_type: &'static str,
) -> EmbyBaseItemDto {
    EmbyBaseItemDto::new(server_id, id, name, item_type, true)
}

const fn empty_result() -> EmbyItemsResult {
    EmbyItemsResult {
        items: Vec::new(),
        total_record_count: 0,
        start_index: 0,
    }
}

// ---------------------------------------------------------------- item counts

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
#[allow(clippy::struct_field_names)] // Matches Emby `/Items/Counts` wire field names.
pub(super) struct EmbyItemCountsDto {
    movie_count: i64,
    series_count: i64,
    episode_count: i64,
    game_count: i64,
    artist_count: i64,
    program_count: i64,
    game_system_count: i64,
    trailer_count: i64,
    song_count: i64,
    album_count: i64,
    music_video_count: i64,
    box_set_count: i64,
    book_count: i64,
    item_count: i64,
}

/// `GET /Items/Counts` — movie, series, and episode totals visible to the authenticated user.
pub(super) async fn items_counts(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    query: EmbyQueryMap,
) -> Result<Json<EmbyItemCountsDto>, ApiError> {
    items_counts_inner(&state, &auth, &query, &request_id).await
}

/// `GET /Users/{uid}/Items/Counts` — alias used by some clients.
pub(super) async fn user_items_counts(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(_uid): AxumPath<String>,
    query: EmbyQueryMap,
) -> Result<Json<EmbyItemCountsDto>, ApiError> {
    items_counts_inner(&state, &auth, &query, &request_id).await
}

async fn items_counts_inner(
    state: &AppState,
    auth: &EmbyAuthUser,
    query: &EmbyQueryMap,
    request_id: &str,
) -> Result<Json<EmbyItemCountsDto>, ApiError> {
    let favorite_only = query.get_bool("isfavorite").unwrap_or(false);
    let counts = PlaybackRepo::emby_item_counts(
        state.db.pool(),
        auth.user_id,
        &auth.allowed_library_ids,
        favorite_only,
    )
    .await
    .map_err(|err| ApiError::from_db(&err, request_id))?;

    let box_set_count = if favorite_only {
        0
    } else {
        super::boxsets::visible_count(state, auth, request_id).await?
    };
    Ok(Json(EmbyItemCountsDto {
        movie_count: counts.movie_count,
        series_count: counts.series_count,
        episode_count: counts.episode_count,
        game_count: 0,
        artist_count: 0,
        program_count: 0,
        game_system_count: 0,
        trailer_count: 0,
        song_count: 0,
        album_count: 0,
        music_video_count: 0,
        box_set_count,
        book_count: 0,
        item_count: counts.movie_count + counts.series_count + counts.episode_count,
    }))
}

// ---------------------------------------------------------------- libraries & virtual folders

/// `GET /Library/VirtualFolders` — virtual folder definitions matching visible libraries.
pub(super) async fn library_virtual_folders(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
) -> Result<Json<Vec<Value>>, ApiError> {
    let items = build_virtual_folder_values(&state, &auth, &request_id).await?;
    Ok(Json(items))
}

/// `GET /Library/VirtualFolders/Query` — paged virtual folder wrapper (`Items`, `TotalRecordCount`).
pub(super) async fn library_virtual_folders_query(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
) -> Result<Json<Value>, ApiError> {
    let items = build_virtual_folder_values(&state, &auth, &request_id).await?;
    let total = items.len();
    Ok(Json(json!({
        "Items": items,
        "TotalRecordCount": total,
    })))
}

async fn build_virtual_folder_values(
    state: &AppState,
    auth: &EmbyAuthUser,
    request_id: &str,
) -> Result<Vec<Value>, ApiError> {
    let libs = StorageAndLibraryRepo::list_libraries(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    Ok(libs
        .into_iter()
        .filter(|lib| {
            auth.allowed_library_ids.is_empty() || auth.allowed_library_ids.contains(&lib.id)
        })
        .map(|lib| {
            let id = lib.id.simple().to_string();
            let mut obj = serde_json::Map::new();
            obj.insert("Name".to_owned(), json!(lib.name));
            obj.insert("Locations".to_owned(), json!([lib.root_path]));
            if let Some(ct) = emby_collection_type(&lib.media_kind) {
                obj.insert("CollectionType".to_owned(), json!(ct));
            }
            obj.insert("ItemId".to_owned(), json!(id));
            obj.insert("PrimaryImageItemId".to_owned(), json!(id));
            obj.insert("RefreshStatus".to_owned(), json!("Idle"));
            obj.insert("LibraryOptions".to_owned(), json!({}));
            Value::Object(obj)
        })
        .collect())
}

// ---------------------------------------------------------------- filters, ancestors & images list

async fn load_filter_facets(
    state: &AppState,
    auth: &EmbyAuthUser,
    query: &EmbyQueryMap,
    request_id: &str,
) -> Result<meridian_db::EmbyFilterFacets, ApiError> {
    let (library_id, work_kind) = facet_scope(query);
    PlaybackRepo::list_emby_filter_facets(
        state.db.pool(),
        &auth.allowed_library_ids,
        library_id,
        work_kind,
    )
    .await
    .map_err(|err| ApiError::from_db(&err, request_id))
}

/// `GET /Items/Filters` — genres, years, and official ratings for library filter bars.
pub(super) async fn item_filters(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    query: EmbyQueryMap,
) -> Result<Json<Value>, ApiError> {
    let facets = load_filter_facets(&state, &auth, &query, &request_id).await?;
    Ok(Json(json!({
        "Genres": facets.genres,
        "Tags": [],
        "OfficialRatings": facets.official_ratings,
        "Years": facets.years,
    })))
}

/// `GET /Items/Filters2` — Emby 4.x / Jellyfin filter facets with Name+Id genre objects.
pub(super) async fn item_filters2(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    query: EmbyQueryMap,
) -> Result<Json<Value>, ApiError> {
    let facets = load_filter_facets(&state, &auth, &query, &request_id).await?;
    let genres: Vec<Value> = facets
        .genres
        .into_iter()
        .map(|name| json!({ "Name": name, "Id": genre_id(&name) }))
        .collect();
    Ok(Json(json!({
        "Genres": genres,
        "Tags": [],
        "OfficialRatings": facets.official_ratings,
        "Years": facets.years,
    })))
}

/// `GET /Items/{id}/Ancestors` — parent chain (season → series → library) for breadcrumbs.
pub(super) async fn item_ancestors(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<Vec<EmbyBaseItemDto>>, ApiError> {
    let Ok(id) = Uuid::parse_str(raw_id.trim()) else {
        return Ok(Json(Vec::new()));
    };
    let mut ancestors = Vec::new();
    let pool = state.db.pool();

    let library_id = if let Some(ep) = PlaybackRepo::get_emby_episode_lookup(pool, auth.user_id, id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
    {
        if let Ok(Some(season)) =
            resolve_any_item_dto(&state, &auth, ep.season_id, &request_id).await
        {
            ancestors.push(season);
        }
        if let Ok(Some(series)) =
            resolve_any_item_dto(&state, &auth, ep.media_item_id, &request_id).await
        {
            ancestors.push(series);
        }
        Some(ep.library_id)
    } else if let Some(season) = PlaybackRepo::get_season_lookup(pool, id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
    {
        if let Ok(Some(series)) =
            resolve_any_item_dto(&state, &auth, season.media_item_id, &request_id).await
        {
            ancestors.push(series);
        }
        Some(season.library_id)
    } else if let Some(detail) = MediaRepo::get_media_item_detail(pool, id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
    {
        Some(detail.item.library_id)
    } else {
        None
    };

    if let Some(lib_id) = library_id
        && let Ok(Some(lib)) = StorageAndLibraryRepo::get_library(pool, lib_id).await
        && (auth.allowed_library_ids.is_empty() || auth.allowed_library_ids.contains(&lib.id))
    {
        let srv_id = server_id_hex(&state);
        let counts = PlaybackRepo::emby_library_counts(pool, &[lib.id])
            .await
            .unwrap_or_default();
        let cover = meridian_db::PluginMarketRepo::library_cover(pool, lib.id)
            .await
            .ok()
            .flatten()
            .map(|(sha, _)| sha);
        ancestors.push(build_library_collection_dto(
            &srv_id,
            lib,
            cover.as_deref(),
            counts.get(&lib_id).copied(),
        ));
    }

    Ok(Json(ancestors))
}

/// `GET /Items/{id}/Images` — metadata list of cached images for an item.
pub(super) async fn item_images_list(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<Vec<Value>>, ApiError> {
    let Ok(id) = Uuid::parse_str(raw_id.trim()) else {
        return Ok(Json(Vec::new()));
    };
    let mut images = Vec::new();
    if let Some(tmdb_id) = super::meta::collection_tmdb_id(id) {
        for (kind, sha) in super::boxsets::images(&state, &[], tmdb_id, &request_id).await? {
            images.push(json!({ "ImageType": kind, "ImageTag": sha, "ImageIndex": 0 }));
        }
        return Ok(Json(images));
    }
    for kind in ["Primary", "Backdrop", "Logo"] {
        if let Some((sha, _)) = PlaybackRepo::resolve_entity_image_sha(state.db.pool(), id, kind)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?
        {
            images.push(json!({
                "ImageType": kind,
                "ImageTag": sha,
                "ImageIndex": 0,
            }));
        }
    }
    Ok(Json(images))
}

// ---------------------------------------------------------------- favorites

/// `POST /Users/{uid}/FavoriteItems/{id}` — favorites are per user.
pub(super) async fn add_favorite(
    state: State<AppState>,
    request_id: RequestId,
    auth: EmbyAuthUser,
    AxumPath((uid, raw_id)): AxumPath<(String, String)>,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    verify_emby_user(&auth, &uid, &request_id.0)?;
    toggle_favorite(state, request_id, auth, &raw_id, true).await
}

/// `DELETE /Users/{uid}/FavoriteItems/{id}`.
pub(super) async fn remove_favorite(
    state: State<AppState>,
    request_id: RequestId,
    auth: EmbyAuthUser,
    AxumPath((uid, raw_id)): AxumPath<(String, String)>,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    verify_emby_user(&auth, &uid, &request_id.0)?;
    toggle_favorite(state, request_id, auth, &raw_id, false).await
}

pub(super) async fn add_favorite_direct(
    state: State<AppState>,
    request_id: RequestId,
    auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    toggle_favorite(state, request_id, auth, &raw_id, true).await
}

pub(super) async fn remove_favorite_direct(
    state: State<AppState>,
    request_id: RequestId,
    auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    toggle_favorite(state, request_id, auth, &raw_id, false).await
}

async fn toggle_favorite(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    raw_id: &str,
    favorite: bool,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    let id = parse_emby_uuid(raw_id, &request_id)?;
    let scope = emby_user_scope(&state, &auth, id, &request_id).await?;
    write_emby_favorite(&state, &auth, scope, favorite, &request_id).await?;
    resolve_emby_user_data(&state, &auth, id, scope, &request_id)
        .await
        .map(Json)
}

// ---------------------------------------------------------------- genres

async fn list_facet_items<T, Fut>(
    state: &AppState,
    query: &EmbyQueryMap,
    request_id: &str,
    fetch: impl FnOnce(Option<Uuid>, Option<&'static str>) -> Fut,
    mut map_dto: impl FnMut(&str, T) -> EmbyBaseItemDto,
) -> Result<Json<EmbyItemsResult>, ApiError>
where
    Fut: std::future::Future<Output = Result<Vec<T>, meridian_db::DbError>>,
{
    let (library_id, work_kind) = facet_scope(query);
    let rows = fetch(library_id, work_kind)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    let srv_id = server_id_hex(state);
    let items = rows.into_iter().map(|row| map_dto(&srv_id, row)).collect();
    Ok(Json(page_facets(query, items)))
}

/// `GET /Genres` — genres of visible items, optionally scoped to one library (`ParentId`).
pub(super) async fn list_genres(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    query: EmbyQueryMap,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    list_facet_items(
        &state,
        &query,
        &request_id,
        |lib, kind| {
            PlaybackRepo::list_genres(state.db.pool(), &auth.allowed_library_ids, lib, kind)
        },
        |srv, g| {
            let mut dto = folder_dto(srv, genre_id(&g.name), g.name, "Genre");
            dto.genres = vec![dto.name.clone()];
            dto.extras.child_count = i32::try_from(g.item_count).ok();
            dto
        },
    )
    .await
}

// ---------------------------------------------------------------- tags, years & official ratings

/// Library (`ParentId`) and work kind (`IncludeItemTypes`) scope shared by the facet lists.
/// `UserId` needs no handling (the token already limits visible libraries), facets always span
/// the whole subtree so `Recursive` changes nothing, and other parameters are ignored.
fn facet_scope(query: &EmbyQueryMap) -> (Option<Uuid>, Option<&'static str>) {
    let library_id = query
        .get("parentid")
        .and_then(|raw| Uuid::parse_str(raw).ok());
    let work_kind = EmbyTypeSelection::parse(query.get("includeitemtypes"), false).work_kind();
    (library_id, work_kind)
}

/// Applies `StartIndex` / `Limit` to a facet list; `TotalRecordCount` counts the whole list.
fn page_facets(query: &EmbyQueryMap, items: Vec<EmbyBaseItemDto>) -> EmbyItemsResult {
    let start_index = query.get_i64("startindex").unwrap_or(0).max(0);
    let total = i64::try_from(items.len()).unwrap_or(i64::MAX);
    let skip = usize::try_from(start_index).unwrap_or(usize::MAX);
    let take = query
        .get_i64("limit")
        .and_then(|l| usize::try_from(l.max(0)).ok())
        .unwrap_or(usize::MAX);
    EmbyItemsResult {
        items: items.into_iter().skip(skip).take(take).collect(),
        total_record_count: total,
        start_index,
    }
}

fn tag_dto(server_id: &str, name: String, item_count: i64) -> EmbyBaseItemDto {
    let mut dto = folder_dto(server_id, facet_id("tag", &name), name, "Tag");
    dto.extras.child_count = i32::try_from(item_count).ok();
    dto
}

fn year_dto(server_id: &str, year: i16) -> EmbyBaseItemDto {
    let name = year.to_string();
    let mut dto = folder_dto(server_id, facet_id("year", &name), name, "Year");
    dto.production_year = Some(year);
    dto
}

fn official_rating_dto(server_id: &str, rating: String) -> EmbyBaseItemDto {
    let mut dto = folder_dto(
        server_id,
        facet_id("rating", &rating),
        rating.clone(),
        "OfficialRating",
    );
    dto.official_rating = Some(rating);
    dto
}

/// `GET /Tags` — tags of visible items (`metadata_json.tags`), most common first.
pub(super) async fn list_tags(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    query: EmbyQueryMap,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    list_facet_items(
        &state,
        &query,
        &request_id,
        |lib, kind| PlaybackRepo::list_tags(state.db.pool(), &auth.allowed_library_ids, lib, kind),
        |srv, t| tag_dto(srv, t.name, t.item_count),
    )
    .await
}

/// `GET /Years` — release years of visible items, newest first.
pub(super) async fn list_years(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    query: EmbyQueryMap,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    list_facet_items(
        &state,
        &query,
        &request_id,
        |lib, kind| PlaybackRepo::list_years(state.db.pool(), &auth.allowed_library_ids, lib, kind),
        year_dto,
    )
    .await
}

/// `GET /OfficialRatings` — content ratings of visible items, alphabetical.
pub(super) async fn list_official_ratings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    query: EmbyQueryMap,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    list_facet_items(
        &state,
        &query,
        &request_id,
        |lib, kind| {
            PlaybackRepo::list_official_ratings(
                state.db.pool(),
                &auth.allowed_library_ids,
                lib,
                kind,
            )
        },
        official_rating_dto,
    )
    .await
}

/// `GET /Items/{id}/ThumbnailSet` — Emby's BIF seek-preview set. Meridian generates no trickplay
/// thumbnails, so every item answers 200 with a `ThumbnailSetInfo` whose `Thumbnails` is empty
/// (Emby documents no 204 here). `AspectRatio` is required by the schema; 16:9 keeps clients that
/// divide by it safe.
pub(super) async fn thumbnail_set(_auth: EmbyAuthUser) -> Json<Value> {
    Json(empty_thumbnail_set())
}

fn empty_thumbnail_set() -> Value {
    json!({ "AspectRatio": 16.0_f64 / 9.0, "Thumbnails": [] })
}

// ---------------------------------------------------------------- search & similar

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct SearchHint {
    item_id: String,
    id: String,
    name: String,
    #[serde(rename = "Type")]
    item_type: &'static str,
    is_folder: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    production_year: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    primary_image_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_time_ticks: Option<i64>,
    matched_term: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct SearchHintResult {
    search_hints: Vec<SearchHint>,
    total_record_count: i64,
}

/// `GET /Search/Hints` — title / pinyin search over visible works.
pub(super) async fn search_hints(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    query: EmbyQueryMap,
) -> Result<Json<SearchHintResult>, ApiError> {
    let Some(term) = query.get("searchterm") else {
        return Ok(Json(SearchHintResult {
            search_hints: Vec::new(),
            total_record_count: 0,
        }));
    };
    let start_index = query.get_i64("startindex").unwrap_or(0).max(0);
    let limit = query
        .get_i64("limit")
        .unwrap_or_else(default_emby_limit)
        .clamp(1, 200);
    let (cards, total) = PlaybackRepo::list_cinema_items(
        state.db.pool(),
        auth.user_id,
        &auth.allowed_library_ids,
        None,
        EmbyTypeSelection::parse(query.get("includeitemtypes"), false).work_kind(),
        Some(term),
        "updated",
        start_index,
        limit,
        CinemaItemFilters::default(),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let search_hints = cards
        .iter()
        .map(|card| {
            let id = card.item.id.simple().to_string();
            let is_movie = card.item.media_kind == "movie";
            SearchHint {
                item_id: id.clone(),
                id,
                name: card.item.title.clone(),
                item_type: if is_movie { "Movie" } else { "Series" },
                is_folder: !is_movie,
                production_year: card.item.release_year,
                primary_image_tag: card
                    .item
                    .poster_path
                    .clone()
                    .filter(|s| !s.trim().is_empty()),
                run_time_ticks: card.primary_duration_ms.filter(|&d| d > 0).map(ms_to_ticks),
                matched_term: term.to_owned(),
            }
        })
        .collect();
    Ok(Json(SearchHintResult {
        search_hints,
        total_record_count: total,
    }))
}

/// `GET /Items/{id}/Similar` (also `/Movies/…` and `/Shows/…`) — library works ranked by shared
/// genres and cast, then origin country, era and kind.
pub(super) async fn similar_items(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
    query: EmbyQueryMap,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    let Ok(item_id) = Uuid::parse_str(raw_id.trim()) else {
        return Ok(Json(empty_result()));
    };
    let Some(detail) = MediaRepo::get_media_item_detail(state.db.pool(), item_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
    else {
        return Ok(Json(empty_result()));
    };
    verify_library_access(
        &auth.allowed_library_ids,
        detail.item.library_id,
        &request_id,
    )?;
    let limit = query.get_i64("limit").unwrap_or(12).clamp(1, 50);
    let cards = PlaybackRepo::list_similar_cinema_items(
        state.db.pool(),
        auth.user_id,
        &auth.allowed_library_ids,
        item_id,
        limit,
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let srv_id = server_id_hex(&state);
    let items: Vec<EmbyBaseItemDto> = cards
        .iter()
        .map(|card| {
            set_can_delete(
                build_emby_item_card_dto(&srv_id, card),
                auth.role == meridian_core::UserRole::SuperAdmin,
            )
        })
        .collect();
    let total = i64::try_from(items.len()).unwrap_or(0);
    Ok(Json(EmbyItemsResult {
        items,
        total_record_count: total,
        start_index: 0,
    }))
}

// ---------------------------------------------------------------- legacy progress

fn legacy_report(item_id: String, query: &EmbyQueryMap) -> EmbyProgressReport {
    EmbyProgressReport {
        item_id: Some(item_id),
        media_source_id: query.get("mediasourceid").map(str::to_owned),
        position_ticks: query.get_i64("positionticks").unwrap_or(0),
        run_time_ticks: query.get_i64("runtimeticks"),
        ..Default::default()
    }
}

/// `POST /Users/{uid}/PlayingItems/{id}` and `/Progress` — legacy start/heartbeat.
pub(super) async fn legacy_playing_progress(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    connection: crate::viewer_network::Connection,
    headers: HeaderMap,
    AxumPath((_uid, raw_id)): AxumPath<(String, String)>,
    query: EmbyQueryMap,
) -> Result<(StatusCode, Extension<PlaybackTrace>), ApiError> {
    record_emby_session_report(
        &state,
        &auth,
        &headers,
        &connection,
        legacy_report(raw_id, &query),
        false,
        &request_id,
    )
    .await
}

/// `DELETE /Users/{uid}/PlayingItems/{id}` — legacy "playback stopped".
pub(super) async fn legacy_playing_stopped(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    connection: crate::viewer_network::Connection,
    headers: HeaderMap,
    AxumPath((_uid, raw_id)): AxumPath<(String, String)>,
    query: EmbyQueryMap,
) -> Result<(StatusCode, Extension<PlaybackTrace>), ApiError> {
    record_emby_session_report(
        &state,
        &auth,
        &headers,
        &connection,
        legacy_report(raw_id, &query),
        true,
        &request_id,
    )
    .await
}

// ---------------------------------------------------------------- handshake & aux endpoints

/// `GET /System/Endpoint` — tells clients whether the connection is local / in-network.
pub(super) async fn system_endpoint(_auth: EmbyAuthUser) -> Json<Value> {
    Json(json!({
        "IsLocal": true,
        "IsInNetwork": true,
    }))
}

/// `GET /Branding/Configuration` — pre-login branding payload.
pub(super) async fn branding_configuration() -> Json<Value> {
    Json(json!({
        "LoginDisclaimer": "",
        "CustomCss": "",
        "SplashscreenEnabled": false,
    }))
}

/// `GET /Localization/Options` — minimal locale options list.
pub(super) async fn localization_options() -> Json<Value> {
    Json(json!([
        { "Name": "Chinese Simplified", "Value": "zh-cn" },
        { "Name": "Chinese Traditional", "Value": "zh-tw" },
        { "Name": "English (United States)", "Value": "en-us" },
    ]))
}

/// `GET /Sessions` — reports the caller's active session.
pub(super) async fn list_sessions(
    State(state): State<AppState>,
    auth: EmbyAuthUser,
    headers: HeaderMap,
) -> Json<Vec<Value>> {
    let srv_id = server_id_hex(&state);
    let client = extract_client_meta(&headers);
    Json(vec![build_session_info(
        auth.token_id,
        auth.user_id,
        &auth.username,
        &srv_id,
        &client,
    )])
}

/// Shared `204 No Content` acknowledgement for logout, capabilities, and display preferences.
pub(super) async fn no_content(_auth: EmbyAuthUser) -> StatusCode {
    StatusCode::NO_CONTENT
}

/// `GET /Playback/BitrateTest` — returns zeroed payload of requested size for client bandwidth probes.
pub(super) async fn bitrate_test(_auth: EmbyAuthUser, query: EmbyQueryMap) -> Response {
    let size = query.get_i64("size").unwrap_or(100_000).clamp(1, 1_000_000);
    let len = usize::try_from(size).unwrap_or(100_000);
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/octet-stream")],
        vec![0_u8; len],
    )
        .into_response()
}

/// `GET /Persons`, `/Studios`, `/Artists`, `/Users/{uid}/Items/{id}/Intros` — empty `QueryResult`.
pub(super) async fn empty_query_result(_auth: EmbyAuthUser) -> Json<EmbyItemsResult> {
    Json(empty_result())
}

/// `GET /Users/{uid}/Items/{id}/LocalTrailers`, `/SpecialFeatures`, `/GroupingOptions`, `/Plugins`,
/// `/ScheduledTasks` — empty JSON array fallback.
pub(super) async fn empty_item_list(_auth: EmbyAuthUser) -> Json<Vec<Value>> {
    Json(Vec::new())
}

/// `GET /Items/{id}/ThemeMedia`.
pub(super) async fn theme_media(
    _auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
) -> Json<Value> {
    let empty = json!({ "Items": [], "TotalRecordCount": 0, "OwnerId": raw_id });
    Json(json!({
        "ThemeVideosResult": empty,
        "ThemeSongsResult": empty,
        "SoundtrackSongsResult": empty,
    }))
}

/// `GET /Items/{id}/ThemeSongs` and `/Items/{id}/ThemeVideos`.
pub(super) async fn theme_songs_or_videos(
    _auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
) -> Json<Value> {
    Json(json!({
        "Items": [],
        "TotalRecordCount": 0,
        "OwnerId": raw_id,
    }))
}

/// `GET /DisplayPreferences/{id}` — fixed defaults; `POST` is accepted and ignored.
pub(super) async fn display_preferences(
    _auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
) -> Json<Value> {
    Json(json!({
        "Id": raw_id,
        "SortBy": "SortName",
        "SortOrder": "Ascending",
        "RememberIndexing": false,
        "RememberSorting": false,
        "PrimaryImageHeight": 250,
        "PrimaryImageWidth": 250,
        "ScrollDirection": "Horizontal",
        "ShowBackdrop": true,
        "ShowSidebar": false,
        "Client": "emby",
        "CustomPrefs": {},
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn genre_ids_are_stable_hex_uuids() {
        let id = genre_id("科幻");
        assert_eq!(id.len(), 32);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(id, genre_id("科幻"));
        assert_ne!(id, genre_id("剧情"));
    }

    #[test]
    fn item_counts_dto_serializes_standard_emby_keys() {
        let dto = EmbyItemCountsDto {
            movie_count: 12,
            series_count: 5,
            episode_count: 84,
            game_count: 0,
            artist_count: 0,
            program_count: 0,
            game_system_count: 0,
            trailer_count: 0,
            song_count: 0,
            album_count: 0,
            music_video_count: 0,
            box_set_count: 0,
            book_count: 0,
            item_count: 101,
        };
        let v = serde_json::to_value(dto).expect("serialize");
        assert_eq!(v["MovieCount"], 12);
        assert_eq!(v["SeriesCount"], 5);
        assert_eq!(v["EpisodeCount"], 84);
        assert_eq!(v["ItemCount"], 101);
        assert_eq!(v["BoxSetCount"], 0);
    }

    #[test]
    fn facet_scope_reads_parent_and_types_and_ignores_the_rest() {
        let lib = Uuid::new_v4();
        let q = EmbyQueryMap::from_raw(Some(&format!(
            "parentId={}&IncludeItemTypes=Series&Recursive=true&UserId=abc&SortBy=Bogus&Fields=x",
            lib.simple()
        )));
        assert_eq!(facet_scope(&q), (Some(lib), Some("series")));

        let q = EmbyQueryMap::from_raw(Some("ParentId=not-a-uuid&IncludeItemTypes=Movie"));
        assert_eq!(facet_scope(&q), (None, Some("movie")));

        assert_eq!(facet_scope(&EmbyQueryMap::from_raw(None)), (None, None));
    }

    #[test]
    fn page_facets_applies_start_index_and_limit_but_counts_everything() {
        let items = || (2020..2025).map(|y| year_dto("srv", y)).collect::<Vec<_>>();
        let page = page_facets(
            &EmbyQueryMap::from_raw(Some("StartIndex=1&Limit=2")),
            items(),
        );
        assert_eq!(page.total_record_count, 5);
        assert_eq!(page.start_index, 1);
        let names: Vec<_> = page.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["2021", "2022"]);

        let all = page_facets(
            &EmbyQueryMap::from_raw(Some("Limit=&StartIndex=-3")),
            items(),
        );
        assert_eq!((all.items.len(), all.start_index), (5, 0));

        let past_end = page_facets(&EmbyQueryMap::from_raw(Some("StartIndex=99")), items());
        assert!(past_end.items.is_empty());
        assert_eq!(past_end.total_record_count, 5);
    }

    #[test]
    fn empty_facet_list_is_an_emby_query_result() {
        let v = serde_json::to_value(page_facets(&EmbyQueryMap::default(), Vec::new()))
            .expect("serialize");
        assert_eq!(v["Items"], json!([]));
        assert_eq!(v["TotalRecordCount"], 0);
    }

    #[test]
    fn facet_dtos_serialize_as_emby_base_items() {
        let year = serde_json::to_value(year_dto("srv", 2024)).expect("serialize");
        assert_eq!(year["Name"], "2024");
        assert_eq!(year["Type"], "Year");
        assert_eq!(year["ProductionYear"], 2024);
        assert_eq!(year["ServerId"], "srv");
        assert_eq!(year["Id"], facet_id("year", "2024"));

        let tag =
            serde_json::to_value(tag_dto("srv", "赛博朋克".to_owned(), 3)).expect("serialize");
        assert_eq!(tag["Name"], "赛博朋克");
        assert_eq!(tag["Type"], "Tag");
        assert_eq!(tag["ChildCount"], 3);

        let rating = serde_json::to_value(official_rating_dto("srv", "PG-13".to_owned()))
            .expect("serialize");
        assert_eq!(rating["Name"], "PG-13");
        assert_eq!(rating["OfficialRating"], "PG-13");

        // Ids differ per facet kind even for the same text.
        assert_ne!(facet_id("tag", "2024"), facet_id("year", "2024"));
        assert_eq!(genre_id("科幻"), facet_id("genre", "科幻"));
    }

    #[test]
    fn empty_thumbnail_set_matches_emby_thumbnail_set_info() {
        let v = empty_thumbnail_set();
        assert_eq!(v["Thumbnails"], json!([]));
        assert!(v["AspectRatio"].as_f64().is_some_and(|r| r > 0.0));
    }
}
