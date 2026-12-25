//! Built-in Web Cinema feeds, `/play/{token}/{filename}` 302 direct-link forwarding,
//! sandboxed local HTTP Range delivery, and unified playback progress APIs (`DOC-04` §1, §4.1).

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::Path;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::Response;
use meridian_core::{
    encode_url_path_segment, sign_playback_token, verify_playback_token, verify_strm_token,
};
use meridian_db::{
    CinemaItemCard, CinemaItemFilters, ContinueWatchingItem, DbError, MediaEpisodeRecord,
    MediaFileRecord, MediaItemRecord, MediaRepo, MediaSeasonRecord, MediaStreamRecord,
    NextUpEpisodeItem, PlayableFileInfo, PlaybackProgressRecord, PlaybackRepo, SkipRepo,
    SkipRuleRecord, StorageAndLibraryRepo, SubtitleRepo, UserRepo,
};
use meridian_media::probe::ffprobe::PROBE_USER_AGENT;
use meridian_media::probe::is_disc_image;
use meridian_media::skip::SkipMarkers;
use meridian_storage::SHARED_CLIENT_PREFIX;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
use uuid::Uuid;

use crate::auth_middleware::{AdminUser, AuthUser};
use crate::danmaku::DanmakuWindow;
use crate::error::ApiError;
use crate::playback_pool::{PlaybackBeat, PoolCaller, deliver_from_pool, record_playback_beat};
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;
use crate::subtitles::{SessionSubtitle, load_subtitle_text, subtitle_response};
use crate::transcode::args::{TIERS, Tier};
use crate::transcode::load_settings;
use crate::viewer_network::Connection;

pub(crate) const PLAYBACK_TOKEN_TTL_SECS: i64 = 6 * 3600;
const RANGE_CHUNK_SIZE: usize = 64 * 1024;

/// Enforces `allowed_library_ids` RBAC (`empty` means unrestricted across all libraries).
pub(crate) fn verify_library_access(
    allowed_library_ids: &[Uuid],
    library_id: Uuid,
    request_id: &str,
) -> Result<(), ApiError> {
    if !allowed_library_ids.is_empty() && !allowed_library_ids.contains(&library_id) {
        return Err(ApiError::forbidden(
            "当前账号无权访问该媒体库内容",
            request_id,
        ));
    }
    Ok(())
}

/// Caller-scoped 115 playback account preference (`prefer` falls back; `strict` blocks fallback).
#[derive(Debug, Clone, Copy)]
pub(crate) struct PlaybackAccountPref<'a> {
    pub user_id: Uuid,
    pub account_id: Option<Uuid>,
    pub policy: &'a str,
}

fn player_user_agent(headers: &HeaderMap) -> &str {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Meridian/1.0")
}

/// Resolves either a 115 CDN `302 Found` redirect or a sandboxed local HTTP `Range` stream.
///
/// Shared by both `/play/{token}/{filename}` and `/emby/Videos/{id}/stream` (`ADR-008`).
/// `original` refuses the version a plugin drive converted on its own side.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn deliver_playable_file(
    state: &AppState,
    file: &PlayableFileInfo,
    user_playback_pref: Option<PlaybackAccountPref<'_>>,
    headers: &HeaderMap,
    viewer_ip: Option<IpAddr>,
    is_head: bool,
    original: bool,
    request_id: &str,
) -> Result<Response, ApiError> {
    let user_agent = player_user_agent(headers);

    let caller = PoolCaller {
        personal_account_id: user_playback_pref.and_then(|p| p.account_id),
        strict_personal: user_playback_pref.is_some_and(|p| p.policy.trim() == "strict"),
        client_key: user_playback_pref.map_or_else(
            || format!("{SHARED_CLIENT_PREFIX}{user_agent}"),
            |p| p.user_id.to_string(),
        ),
    };
    // Meridian's own transcoder reads the source like a player; it must not pose as the viewer.
    let transcoder = user_agent == PROBE_USER_AGENT && viewer_ip.is_some_and(|ip| ip.is_loopback());
    let note = |account_id: Option<Uuid>, delivery: &'static str| {
        crate::now_playing::note_stream(&crate::now_playing::StreamNote {
            client_key: &caller.client_key,
            media_file_id: file.media_file_id,
            account_id,
            delivery,
            viewer: (!transcoder).then_some((user_agent, viewer_ip)),
        });
    };
    if let Some(response) = crate::cloud_drive::deliver(
        state, file, user_agent, headers, is_head, original, request_id,
    )
    .await?
    {
        note(file.storage_account_id, "drive-302");
        return Ok(response);
    }
    if let Some(response) = deliver_from_pool(state, file, &caller, user_agent, request_id).await? {
        if let Some(pick) = response
            .extensions()
            .get::<crate::playback_pool::PoolPick>()
        {
            note(Some(pick.account_id), pick.delivery);
        }
        // 115 resets the extra connections `ffmpeg` opens when it seeks; Meridian keeps one.
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok());
        if transcoder
            && response.status().is_redirection()
            && let Some(url) = location
        {
            return crate::transcode::relay::relay(
                file.media_file_id,
                url,
                user_agent,
                headers,
                is_head,
            )
            .await
            .map_err(|detail| {
                ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "upstream",
                    "网盘读取失败",
                    "UPSTREAM_FAILED",
                    detail,
                    request_id,
                )
            });
        }
        return Ok(response);
    }

    let safe_path = state
        .local_fs
        .ensure_file_in_sandbox(&file.local_or_strm_path)
        .map_err(|err| ApiError::from_storage(&err, request_id))?;

    note(None, "local");
    serve_local_media_range(&safe_path, headers, is_head, request_id).await
}

async fn serve_local_media_range(
    path: &Path,
    headers: &HeaderMap,
    is_head: bool,
    request_id: &str,
) -> Result<Response, ApiError> {
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|_| ApiError::not_found("无法读取本地媒体文件元数据", request_id))?;
    let total_len = meta.len();
    let mime = guess_media_mime(path);

    let range_hdr = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::trim);

    let (status, start, end) = if let Some(raw_range) = range_hdr {
        match parse_single_byte_range(raw_range, total_len) {
            Some((s, e)) => (StatusCode::PARTIAL_CONTENT, s, e),
            None => {
                return Ok(Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{total_len}"))
                    .header(header::ACCEPT_RANGES, "bytes")
                    .body(Body::empty())
                    .unwrap_or_else(|_| Response::new(Body::empty())));
            }
        }
    } else if total_len == 0 {
        (StatusCode::OK, 0, 0)
    } else {
        (StatusCode::OK, 0, total_len - 1)
    };

    let content_len = if total_len == 0 {
        0
    } else {
        end.saturating_sub(start).saturating_add(1)
    };

    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, content_len.to_string())
        .header(header::CACHE_CONTROL, "private, no-store")
        .header("x-meridian-delivery", "local-range");

    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total_len}"),
        );
    }

    if is_head || content_len == 0 {
        return Ok(builder
            .body(Body::empty())
            .unwrap_or_else(|_| Response::new(Body::empty())));
    }

    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|_| ApiError::not_found("无法打开本地媒体文件", request_id))?;
    file.seek(std::io::SeekFrom::Start(start))
        .await
        .map_err(|_| ApiError::internal(request_id))?;

    let byte_stream =
        tokio_util::io::ReaderStream::with_capacity(file.take(content_len), RANGE_CHUNK_SIZE);

    Ok(builder
        .body(Body::from_stream(byte_stream))
        .unwrap_or_else(|_| Response::new(Body::empty())))
}

fn parse_single_byte_range(header_val: &str, total_len: u64) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let spec = header_val.strip_prefix("bytes=")?.trim();
    if spec.contains(',') {
        return None;
    }
    let (start_raw, end_raw) = spec.split_once('-')?;
    let start_s = start_raw.trim();
    let end_s = end_raw.trim();

    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        return Some((start, total_len - 1));
    }

    let start: u64 = start_s.parse().ok()?;
    if start >= total_len {
        return None;
    }
    let end = if end_s.is_empty() {
        total_len - 1
    } else {
        let parsed: u64 = end_s.parse().ok()?;
        if parsed < start {
            return None;
        }
        parsed.min(total_len - 1)
    };
    Some((start, end))
}

fn guess_media_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("mp4" | "m4v") => "video/mp4",
        Some("mkv") => "video/x-matroska",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("ts" | "m2ts") => "video/mp2t",
        Some("avi") => "video/x-msvideo",
        _ => "application/octet-stream",
    }
}

#[derive(Debug, Deserialize)]
pub struct PlayQuery {
    #[serde(default)]
    original: bool,
}

/// `GET/HEAD /play/{token}/{filename}` verifies HMAC signature and issues a `302 Found`
/// redirect to 115 CDN (or local HTTP Range stream).
pub async fn play_signed_media(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    method: Method,
    connection: Connection,
    headers: HeaderMap,
    AxumPath((token, _filename)): AxumPath<(String, String)>,
    Query(query): Query<PlayQuery>,
) -> Result<Response, ApiError> {
    let now_unix = OffsetDateTime::now_utc().unix_timestamp();

    let (media_file_id, token_user_id) = if token.starts_with("pt1.") {
        let claims = verify_playback_token(&state.vault, &token, now_unix)
            .map_err(|err| ApiError::unauthorized(err.to_string(), &request_id))?;
        (claims.media_file_id, Some(claims.user_id))
    } else if token.starts_with("st1.") {
        let fid = verify_strm_token(&state.vault, &token)
            .map_err(|err| ApiError::unauthorized(err.to_string(), &request_id))?;
        (fid, None)
    } else {
        return Err(ApiError::unauthorized("不支持的播放签名格式", &request_id));
    };

    let file = PlaybackRepo::get_playable_file(state.db.pool(), media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到对应的播放文件记录", &request_id))?;

    let user_opt = if let Some(uid) = token_user_id {
        let found = UserRepo::find_by_id(state.db.pool(), uid)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?;
        if let Some(ref user) = found {
            if user.disabled {
                return Err(ApiError::forbidden("当前用户已被停用", &request_id));
            }
            verify_library_access(&user.allowed_library_ids, file.library_id, &request_id)?;
        }
        found
    } else {
        None
    };

    let pref = user_opt.as_ref().map(|u| PlaybackAccountPref {
        user_id: u.id,
        account_id: u.personal_p115_acct_id,
        policy: &u.playback_account_policy,
    });

    deliver_playable_file(
        &state,
        &file,
        pref,
        &headers,
        connection.client_ip(),
        method == Method::HEAD,
        query.original,
        &request_id,
    )
    .await
}

/// Aggregated library shelf on the Web Cinema home portal.
#[derive(Debug, Serialize)]
pub struct CinemaLibraryShelf {
    pub library_id: Uuid,
    pub name: String,
    pub media_kind: String,
    pub total_items: i64,
    pub items: Vec<CinemaItemCard>,
}

/// Overall catalog counts shown on the Web Cinema hero/header.
#[derive(Debug, Serialize)]
pub struct CinemaCatalogStats {
    pub total_items: i64,
    pub movies: i64,
    pub series: i64,
    pub anime: i64,
}

/// Response payload for `GET /api/v1/cinema/home`.
#[derive(Debug, Serialize)]
pub struct CinemaHomeResponse {
    pub hero_items: Vec<CinemaItemCard>,
    pub continue_watching: Vec<ContinueWatchingItem>,
    pub recently_added: Vec<CinemaItemCard>,
    pub favorites: Vec<CinemaItemCard>,
    pub libraries: Vec<CinemaLibraryShelf>,
    pub stats: CinemaCatalogStats,
}

/// Query parameters for `GET /api/v1/cinema/items`.
#[derive(Debug, Deserialize)]
pub struct CinemaItemsQuery {
    pub library_id: Option<Uuid>,
    pub media_kind: Option<String>,
    pub q: Option<String>,
    #[serde(default = "default_cinema_sort")]
    pub sort: String,
    #[serde(default)]
    pub offset: i64,
    #[serde(default = "default_cinema_limit")]
    pub limit: i64,
    #[serde(default)]
    pub favorites: bool,
}

fn default_cinema_sort() -> String {
    "updated".to_owned()
}

const fn default_cinema_limit() -> i64 {
    48
}

/// Paginated response payload for `GET /api/v1/cinema/items`.
#[derive(Debug, Serialize)]
pub struct CinemaItemsResponse {
    pub items: Vec<CinemaItemCard>,
    pub total: i64,
}

/// Cast member with optional locally cached `avatar_sha256` from HDD store.
#[derive(Debug, Serialize)]
pub struct CinemaCastMember {
    pub name: String,
    pub character: Option<String>,
    pub avatar_sha256: Option<String>,
}

/// Episode row enriched with best playable file ID and caller resume progress.
#[derive(Debug, Serialize)]
pub struct CinemaEpisodeView {
    #[serde(flatten)]
    pub episode: MediaEpisodeRecord,
    pub primary_file_id: Option<Uuid>,
    pub duration_ms: Option<i64>,
    pub position_ms: i64,
    pub is_played: bool,
    pub spec_tags: Value,
    pub probe_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub still_thumbhash: Option<String>,
}

/// Response payload for `GET /api/v1/cinema/items/{id}`.
#[derive(Debug, Serialize)]
pub struct CinemaItemDetailResponse {
    pub item: MediaItemRecord,
    pub library_name: String,
    pub genres: Vec<String>,
    pub tagline: Option<String>,
    pub series_status: Option<String>,
    pub cast: Vec<CinemaCastMember>,
    pub seasons: Vec<MediaSeasonRecord>,
    pub episodes: Vec<CinemaEpisodeView>,
    pub files: Vec<MediaFileRecord>,
    pub streams_by_file: HashMap<Uuid, Vec<MediaStreamRecord>>,
    pub progress_by_file: HashMap<Uuid, PlaybackProgressRecord>,
    pub primary_file_id: Option<Uuid>,
    pub is_favorite: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster_thumbhash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backdrop_thumbhash: Option<String>,
}

/// Request body for `PUT /api/v1/cinema/items/{id}/favorite`.
#[derive(Debug, Deserialize)]
pub struct SetFavoriteRequest {
    pub favorite: bool,
}

/// Response payload for `PUT /api/v1/cinema/items/{id}/favorite`.
#[derive(Debug, Serialize)]
pub struct SetFavoriteResponse {
    pub is_favorite: bool,
}

/// Response payload for `POST /api/v1/playback/{media_file_id}/session`.
#[derive(Debug, Serialize)]
pub struct PlaybackSessionResponse {
    pub media_file_id: Uuid,
    pub media_item_id: Uuid,
    pub episode_id: Option<Uuid>,
    pub title: String,
    pub file_name: String,
    pub play_url: String,
    pub expires_in_secs: i64,
    pub delivery_mode: &'static str,
    pub size_bytes: i64,
    pub duration_ms: Option<i64>,
    pub spec_tags: Value,
    pub probe_status: String,
    pub streams: Vec<MediaStreamRecord>,
    pub subtitles: Vec<SessionSubtitle>,
    pub skip: Option<SkipMarkers>,
    pub resume_position_ms: i64,
    pub is_played: bool,
    pub browser_compat_warning: bool,
    pub browser_compat_hint: Option<String>,
    /// Absent when the server cannot convert this file.
    pub transcode: Option<TranscodeOffer>,
}

/// What the player may ask the server to convert to.
#[derive(Debug, Serialize)]
pub struct TranscodeOffer {
    pub hardware: bool,
    /// The viewer seems to be outside and has to agree first.
    pub confirm: bool,
    /// `subtitle_stream_index` is understood; older servers ignore it without a word.
    pub burns_subtitles: bool,
    pub tiers: &'static [Tier],
}

/// Request body for `PUT /api/v1/playback/progress`.
#[derive(Debug, Deserialize)]
pub struct UpdatePlaybackProgressRequest {
    pub media_file_id: Uuid,
    pub position_ms: i64,
    #[serde(default)]
    pub duration_ms: i64,
    pub is_played: Option<bool>,
    pub last_client: Option<String>,
    /// The player left this file; its stream no longer counts against the 115 account.
    #[serde(default)]
    pub stopped: bool,
    #[serde(default)]
    pub paused: bool,
}

/// Request body for `POST /api/v1/playback/{media_item_id}/played`.
#[derive(Debug, Deserialize)]
pub struct MarkPlayedRequest {
    pub media_file_id: Option<Uuid>,
    pub is_played: bool,
}

/// Response payload for `POST /api/v1/playback/{media_item_id}/played`.
#[derive(Debug, Serialize)]
pub struct MarkPlayedResponse {
    pub updated_files: u64,
    pub is_played: bool,
}

/// One shelf per visible library that has at least one item.
async fn build_library_shelves(
    state: &AppState,
    auth: &AuthUser,
    request_id: &str,
) -> Result<Vec<CinemaLibraryShelf>, ApiError> {
    let all_libs = StorageAndLibraryRepo::list_libraries(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    let visible = all_libs
        .into_iter()
        .filter(|lib| {
            auth.allowed_library_ids.is_empty() || auth.allowed_library_ids.contains(&lib.id)
        })
        .collect::<Vec<_>>();
    let ids = visible.iter().map(|lib| lib.id).collect::<Vec<_>>();
    let mut cards = PlaybackRepo::list_library_shelf_cards(state.db.pool(), auth.user_id, &ids, 12)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    Ok(visible
        .into_iter()
        .filter_map(|lib| {
            let (total_items, items) = cards.remove(&lib.id)?;
            Some(CinemaLibraryShelf {
                library_id: lib.id,
                name: lib.name,
                media_kind: lib.media_kind,
                total_items,
                items,
            })
        })
        .collect())
}

/// Merges in-progress items and series next-up episodes into one deduplicated shelf ordered by recency.
fn merge_continue_watching(
    in_progress: Vec<ContinueWatchingItem>,
    next_up: Vec<NextUpEpisodeItem>,
    limit: usize,
) -> Vec<ContinueWatchingItem> {
    let mut seen = HashSet::new();
    let mut merged = Vec::with_capacity(in_progress.len() + next_up.len());
    for item in in_progress {
        if seen.insert(item.media_item_id) {
            merged.push(item);
        }
    }
    for nu in next_up {
        if seen.insert(nu.media_item_id) {
            merged.push(ContinueWatchingItem {
                media_item_id: nu.media_item_id,
                library_id: nu.library_id,
                media_kind: nu.media_kind,
                title: nu.series_title,
                original_title: None,
                release_year: None,
                poster_path: nu.poster_path,
                backdrop_path: nu.backdrop_path,
                rating_tmdb: None,
                media_file_id: nu.media_file_id,
                episode_id: Some(nu.episode_id),
                season_id: Some(nu.season_id),
                season_number: Some(nu.season_number),
                episode_number: Some(nu.episode_number),
                episode_title: nu.episode_title,
                still_path: nu.still_path,
                position_ms: 0,
                duration_ms: nu.duration_ms.unwrap_or(0),
                is_played: false,
                is_favorite: nu.is_favorite,
                last_client: String::new(),
                updated_at: nu.last_watched_at,
                thumbhash: nu.thumbhash,
            });
        }
    }
    merged.sort_by_key(|item| std::cmp::Reverse(item.updated_at));
    merged.truncate(limit);
    merged
}

/// `GET /api/v1/cinema/home` returns hero highlights, continue-watching, and library shelves.
pub async fn cinema_home(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
) -> Result<ApiSuccess<CinemaHomeResponse>, ApiError> {
    let pool = state.db.pool();
    let visible = &auth.allowed_library_ids;
    let user_id = auth.user_id;
    let (continue_watching, next_up, kind_counts) = tokio::try_join!(
        PlaybackRepo::list_continue_watching(pool, user_id, visible, 12),
        PlaybackRepo::list_next_up(pool, user_id, visible, 12),
        PlaybackRepo::count_items_by_kind(pool, visible),
    )
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let continue_watching = merge_continue_watching(continue_watching, next_up, 12);
    // Keep at most two outer operations concurrently; hydration itself fans out.
    let ((recently_added, total_items), shelves) = tokio::try_join!(
        async {
            PlaybackRepo::list_cinema_items(
                pool,
                user_id,
                visible,
                None,
                None,
                None,
                "updated",
                0,
                24,
                CinemaItemFilters::default(),
            )
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))
        },
        build_library_shelves(&state, &auth, &request_id),
    )?;
    let (favorites, _) = PlaybackRepo::list_cinema_items(
        pool,
        user_id,
        visible,
        None,
        None,
        None,
        "updated",
        0,
        24,
        CinemaItemFilters {
            favorites_of: Some(user_id),
            ..Default::default()
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let mut hero_items: Vec<CinemaItemCard> = recently_added
        .iter()
        .filter(|card| card.item.backdrop_path.is_some())
        .take(6)
        .cloned()
        .collect();
    if hero_items.is_empty() {
        hero_items = recently_added.iter().take(6).cloned().collect();
    }

    let movies = kind_counts.get("movie").copied().unwrap_or(0);
    let series = kind_counts.get("tv").copied().unwrap_or(0);
    let anime = kind_counts.get("anime").copied().unwrap_or(0);

    Ok(ApiSuccess::ok(
        CinemaHomeResponse {
            hero_items,
            continue_watching,
            recently_added,
            favorites,
            libraries: shelves,
            stats: CinemaCatalogStats {
                total_items,
                movies,
                series,
                anime,
            },
        },
        request_id,
    ))
}

/// `GET /api/v1/cinema/items` lists or searches Cinema cards with sorting and pagination.
pub async fn cinema_items(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    Query(query): Query<CinemaItemsQuery>,
) -> Result<ApiSuccess<CinemaItemsResponse>, ApiError> {
    let (items, total) = PlaybackRepo::list_cinema_items(
        state.db.pool(),
        auth.user_id,
        &auth.allowed_library_ids,
        query.library_id,
        query.media_kind.as_deref(),
        query.q.as_deref(),
        &query.sort,
        query.offset,
        query.limit.clamp(1, 200),
        CinemaItemFilters {
            favorites_of: query.favorites.then_some(auth.user_id),
            genre: None,
            ..Default::default()
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    Ok(ApiSuccess::ok(
        CinemaItemsResponse { items, total },
        request_id,
    ))
}

/// `GET /api/v1/cinema/items/{id}` returns full work detail, cast with cached avatars, episodes, and progress.
#[allow(clippy::too_many_lines)]
pub async fn cinema_item_detail(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    connection: Connection,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<CinemaItemDetailResponse>, ApiError> {
    let detail = MediaRepo::get_media_item_detail(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到指定的影视条目", &request_id))?;

    verify_library_access(
        &auth.allowed_library_ids,
        detail.item.library_id,
        &request_id,
    )?;

    let library_name = StorageAndLibraryRepo::get_library(state.db.pool(), detail.item.library_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .map_or_else(|| "媒体库".to_owned(), |l| l.name);

    let is_favorite = PlaybackRepo::is_favorite(state.db.pool(), auth.user_id, id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let progress_by_file = PlaybackRepo::list_progress_for_item(state.db.pool(), auth.user_id, id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let cast =
        hydrate_cast_members(state.db.pool(), &detail.item.metadata_json, &request_id).await?;

    let genres = detail
        .item
        .metadata_json
        .get("genres")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let tagline = detail
        .item
        .metadata_json
        .get("tagline")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let series_status = detail
        .item
        .metadata_json
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let image_shas = collect_detail_image_shas(&detail.item, &detail.episodes);
    let thumb_map = MediaRepo::resolve_thumbhash_map(state.db.pool(), &image_shas)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let poster_thumbhash = detail
        .item
        .poster_path
        .as_deref()
        .and_then(|sha| thumb_map.get(sha).cloned());
    let backdrop_thumbhash = detail
        .item
        .backdrop_path
        .as_deref()
        .and_then(|sha| thumb_map.get(sha).cloned());

    let episodes = build_cinema_episode_views(
        detail.episodes,
        &detail.files,
        &progress_by_file,
        &thumb_map,
    );

    let primary_file_id = detail
        .files
        .iter()
        .max_by_key(|f| f.washing_score)
        .map(|f| f.id);
    // The viewer is looking at it: get its playback ready now, not when they press play.
    crate::playback_warm::warm_item(
        &state,
        crate::playback_warm::Viewer {
            user_id: auth.user_id,
            personal_account_id: auth.personal_p115_acct_id,
            policy: auth.playback_account_policy.clone(),
        },
        auth.allowed_library_ids.clone(),
        id,
        primary_file_id,
        !episodes.is_empty(),
        crate::playback_warm::player_user_agent(
            auth.user_id,
            connection.client_ip(),
            player_user_agent(&headers),
        ),
        true,
    );

    Ok(ApiSuccess::ok(
        CinemaItemDetailResponse {
            item: detail.item,
            library_name,
            genres,
            tagline,
            series_status,
            cast,
            seasons: detail.seasons,
            episodes,
            files: detail.files,
            streams_by_file: detail.streams_by_file,
            progress_by_file,
            primary_file_id,
            is_favorite,
            poster_thumbhash,
            backdrop_thumbhash,
        },
        request_id,
    ))
}

/// `PUT /api/v1/cinema/items/{id}/favorite` toggles the caller's favorite (shared with Emby clients).
pub async fn set_cinema_favorite(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    AxumPath(item_id): AxumPath<Uuid>,
    Json(body): Json<SetFavoriteRequest>,
) -> Result<ApiSuccess<SetFavoriteResponse>, ApiError> {
    let detail = MediaRepo::get_media_item_detail(state.db.pool(), item_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到该影片", &request_id))?;
    verify_library_access(
        &auth.allowed_library_ids,
        detail.item.library_id,
        &request_id,
    )?;
    let is_favorite =
        PlaybackRepo::set_favorite(state.db.pool(), auth.user_id, item_id, body.favorite)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        SetFavoriteResponse { is_favorite },
        request_id,
    ))
}

fn collect_detail_image_shas(
    item: &MediaItemRecord,
    episodes: &[MediaEpisodeRecord],
) -> Vec<String> {
    [item.poster_path.as_deref(), item.backdrop_path.as_deref()]
        .into_iter()
        .flatten()
        .chain(episodes.iter().filter_map(|ep| ep.still_path.as_deref()))
        .map(str::to_owned)
        .collect()
}

fn build_cinema_episode_views(
    raw_episodes: Vec<MediaEpisodeRecord>,
    files: &[MediaFileRecord],
    progress_by_file: &HashMap<Uuid, PlaybackProgressRecord>,
    thumb_map: &HashMap<String, String>,
) -> Vec<CinemaEpisodeView> {
    let mut best_file_by_ep: HashMap<Uuid, &MediaFileRecord> = HashMap::new();
    for file in files {
        if let Some(ep_id) = file.episode_id {
            best_file_by_ep
                .entry(ep_id)
                .and_modify(|prev| {
                    if file.washing_score > prev.washing_score {
                        *prev = file;
                    }
                })
                .or_insert(file);
        }
    }

    raw_episodes
        .into_iter()
        .map(|ep| {
            let matched = best_file_by_ep.get(&ep.id).copied();
            let prog = matched.and_then(|f| progress_by_file.get(&f.id));
            let still_thumbhash = ep
                .still_path
                .as_deref()
                .and_then(|sha| thumb_map.get(sha).cloned());
            CinemaEpisodeView {
                primary_file_id: matched.map(|f| f.id),
                duration_ms: matched.and_then(|f| f.duration_ms),
                position_ms: prog.map_or(0, |p| p.position_ms),
                is_played: prog.is_some_and(|p| p.is_played),
                spec_tags: matched.map_or_else(|| json!({}), |f| f.spec_tags.clone()),
                probe_status: matched.map(|f| f.probe_status.clone()),
                still_thumbhash,
                episode: ep,
            }
        })
        .collect()
}

/// Sidecar subtitles of a Web Cinema session, then the embedded text tracks Meridian can read,
/// plus the AI track when one is offered.
async fn session_subtitles(
    state: &AppState,
    file: &PlayableFileInfo,
    streams: &[MediaStreamRecord],
    file_name: &str,
    token: &str,
    request_id: &str,
) -> Result<Vec<SessionSubtitle>, ApiError> {
    let mut records = SubtitleRepo::list_for_file(state.db.pool(), file.media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    records.retain(|sub| crate::subtitles::readable(file, sub));
    let ai_track = crate::subtitle_fill::plugin_ready(state).await
        && crate::live_subtitle::offers_track(file_name, file, streams, &records);
    let sidecar_default = records.iter().any(|sub| sub.is_default);
    let mut subtitles: Vec<SessionSubtitle> = records
        .into_iter()
        .map(|sub| SessionSubtitle {
            url: format!("/play/{token}/subtitles/{}.vtt", sub.id.simple()),
            id: sub.id,
            label: sub.label,
            language: sub.language,
            format: sub.format,
            is_default: sub.is_default,
        })
        .collect();
    if crate::embedded_subtitle::readable(file, file_name) {
        let embedded = streams.iter().filter_map(embedded_text_format);
        for (n, (stream, format)) in embedded.enumerate() {
            subtitles.push(SessionSubtitle {
                url: format!("/play/{token}/subtitles/{}.vtt", stream.id.simple()),
                id: stream.id,
                label: embedded_label(stream, n + 1),
                language: stream.language.clone(),
                format: format.to_owned(),
                is_default: stream.is_default && !sidecar_default,
            });
        }
    }
    if ai_track {
        subtitles.push(SessionSubtitle {
            url: format!("/play/{token}/subtitles/{AI_SUBTITLE}.vtt"),
            id: Uuid::nil(),
            label: meridian_media::subtitle_fill::LABEL_TRANSLATED.to_owned(),
            language: Some("zh-Hans".to_owned()),
            format: "vtt".to_owned(),
            is_default: false,
        });
    }
    Ok(subtitles)
}

/// The format of an embedded subtitle stream Meridian reads as text from Matroska.
fn embedded_text_format(stream: &MediaStreamRecord) -> Option<(&MediaStreamRecord, &'static str)> {
    if stream.stream_type != "subtitle" {
        return None;
    }
    match stream.codec_name.as_str() {
        "subrip" | "text" => Some((stream, "srt")),
        "ass" | "ssa" => Some((stream, "ass")),
        _ => None,
    }
}

/// Menu name of an embedded track: its language and title, or its number among them.
fn embedded_label(stream: &MediaStreamRecord, number: usize) -> String {
    let language = stream
        .language
        .as_deref()
        .and_then(crate::routes::emby::meta::language_label);
    let title = stream
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    match (language, title) {
        (Some(language), Some(title)) if title.contains(&language) => title.to_owned(),
        (Some(language), Some(title)) => format!("{language} · {title}"),
        (Some(language), None) => language,
        (None, Some(title)) => title.to_owned(),
        (None, None) => format!("字幕 {number}"),
    }
}

/// Subtitle id of the AI track in Web Cinema sessions.
const AI_SUBTITLE: &str = "ai";

/// `GET /play/{token}/subtitles/{id}.vtt` serves a sidecar subtitle of the signed Web Cinema session as `WebVTT`.
pub async fn play_signed_subtitle(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AxumPath((token, subtitle)): AxumPath<(String, String)>,
    Query(query): Query<SubtitleQuery>,
) -> Result<Response, ApiError> {
    let now_unix = OffsetDateTime::now_utc().unix_timestamp();
    let claims = verify_playback_token(&state.vault, &token, now_unix)
        .map_err(|err| ApiError::unauthorized(err.to_string(), &request_id))?;
    let stem = subtitle.strip_suffix(".vtt").unwrap_or(&subtitle);
    if stem == AI_SUBTITLE {
        let file = PlaybackRepo::get_playable_file(state.db.pool(), claims.media_file_id)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?
            .ok_or_else(|| ApiError::not_found("未找到对应的播放文件记录", &request_id))?;
        return crate::live_subtitle::respond(&state, &file)
            .await
            .map_err(|reason| {
                ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "subtitle-unavailable",
                    "字幕暂不可用",
                    "SUBTITLE_UNAVAILABLE",
                    reason,
                    &request_id,
                )
            });
    }
    let subtitle_id = stem
        .parse::<Uuid>()
        .map_err(|_| ApiError::not_found("字幕不存在", &request_id))?;
    let sub = SubtitleRepo::get(state.db.pool(), subtitle_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .filter(|s| s.media_file_id == claims.media_file_id);
    let file = PlaybackRepo::get_playable_file(state.db.pool(), claims.media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到对应的播放文件记录", &request_id))?;
    let Some(sub) = sub else {
        return embedded_subtitle(&state, &file, subtitle_id, query.at, &request_id).await;
    };
    let text = load_subtitle_text(&state, &file, &sub, &request_id).await?;
    Ok(subtitle_response(&sub, "vtt", &text))
}

/// Query of `GET /play/{token}/subtitles/{id}.vtt`.
#[derive(Debug, Default, Deserialize)]
pub struct SubtitleQuery {
    /// Playback position in seconds; an embedded track is read from there first.
    #[serde(default)]
    pub at: f64,
}

/// An embedded text track as `WebVTT`. While it is still being read the answer holds the
/// lines read so far and `X-Subtitle-Pending: 1`; the player asks again.
async fn embedded_subtitle(
    state: &AppState,
    file: &PlayableFileInfo,
    stream_id: Uuid,
    at_secs: f64,
    request_id: &str,
) -> Result<Response, ApiError> {
    let streams = PlaybackRepo::list_streams_for_file(state.db.pool(), file.media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    let stream = streams
        .iter()
        .find(|s| s.id == stream_id)
        .and_then(embedded_text_format)
        .map(|(stream, _)| stream)
        .ok_or_else(|| ApiError::not_found("字幕不存在", request_id))?;
    let position = usize::try_from(stream.stream_index)
        .map_err(|_| ApiError::not_found("字幕不存在", request_id))?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let at_ms = (at_secs.max(0.0) * 1000.0) as u64;
    let shown = crate::embedded_subtitle::show(state, file, position, at_ms)
        .await
        .map_err(|reason| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "subtitle-unavailable",
                "字幕暂不可用",
                "SUBTITLE_UNAVAILABLE",
                reason,
                request_id,
            )
        })?;
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/vtt; charset=utf-8");
    response = if shown.pending {
        response
            .header(header::CACHE_CONTROL, "no-store")
            .header("x-subtitle-pending", "1")
    } else {
        response.header(header::CACHE_CONTROL, "private, max-age=3600")
    };
    Ok(response
        .body(Body::from(meridian_media::subtitle::to_webvtt(
            shown.format,
            &shown.text,
        )))
        .unwrap_or_else(|_| Response::new(Body::empty())))
}

/// Query of `GET /api/v1/playback/{media_file_id}/danmaku`.
#[derive(Debug, Deserialize)]
pub struct DanmakuParams {
    /// Playback position; the answer covers the two-minute window holding it.
    #[serde(default)]
    pub start_ms: u64,
}

/// `GET /api/v1/playback/{media_file_id}/danmaku` returns bullet comments from the
/// enabled danmaku plugins for one window of the track.
pub async fn get_danmaku(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    AxumPath(media_file_id): AxumPath<Uuid>,
    Query(params): Query<DanmakuParams>,
) -> Result<ApiSuccess<DanmakuWindow>, ApiError> {
    let identity = PlaybackRepo::danmaku_identity(state.db.pool(), media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到媒体文件", &request_id))?;
    verify_library_access(&auth.allowed_library_ids, identity.library_id, &request_id)?;
    let window = state
        .danmaku
        .window(&state.plugin_runtime, &identity, params.start_ms)
        .await;
    Ok(ApiSuccess::ok(window, request_id))
}

/// `POST /api/v1/playback/{media_file_id}/session` mints a signed `/play/{token}/{filename}` URL
/// and returns resume point + stream info for the Web Cinema player.
pub async fn create_playback_session(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    connection: Connection,
    headers: HeaderMap,
    AxumPath(media_file_id): AxumPath<Uuid>,
) -> Result<ApiSuccess<PlaybackSessionResponse>, ApiError> {
    let file = PlaybackRepo::get_playable_file(state.db.pool(), media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到可播放的媒体文件", &request_id))?;

    verify_library_access(&auth.allowed_library_ids, file.library_id, &request_id)?;

    let streams = PlaybackRepo::list_streams_for_file(state.db.pool(), file.media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let progress_map =
        PlaybackRepo::list_progress_for_item(state.db.pool(), auth.user_id, file.media_item_id)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let prog = progress_map.get(&file.media_file_id);

    let now_unix = OffsetDateTime::now_utc().unix_timestamp();
    let token = sign_playback_token(
        &state.vault,
        auth.user_id,
        file.media_file_id,
        now_unix,
        PLAYBACK_TOKEN_TTL_SECS,
    );

    let file_name = playable_file_name(&file);
    let encoded_name = encode_url_path_segment(&file_name);
    let play_url = format!("/play/{token}/{encoded_name}");
    let subtitles =
        session_subtitles(&state, &file, &streams, &file_name, &token, &request_id).await?;

    let converted_by_drive =
        crate::cloud_drive::has_playback_link(&state, &file, player_user_agent(&headers)).await;
    let delivery_mode = if converted_by_drive {
        "drive_302"
    } else if crate::cloud_drive::is_drive_file(&file) {
        "cloud_drive"
    } else if file.storage_account_id.is_some()
        && (file.pickcode.is_some() || file.is_zero_byte_share)
    {
        "p115_302"
    } else {
        "local_range"
    };

    let skip = crate::skip::markers_for_file(state.db.pool(), file.media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let (browser_compat_warning, browser_compat_hint) = if converted_by_drive {
        (false, None)
    } else {
        evaluate_browser_compat(&file_name, &file.spec_tags, &streams)
    };

    let transcode = transcode_offer(&state, &file_name, &connection)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    Ok(ApiSuccess::ok(
        PlaybackSessionResponse {
            media_file_id: file.media_file_id,
            media_item_id: file.media_item_id,
            episode_id: file.episode_id,
            title: file.title,
            file_name,
            play_url,
            expires_in_secs: PLAYBACK_TOKEN_TTL_SECS,
            delivery_mode,
            size_bytes: file.size_bytes,
            duration_ms: file.duration_ms,
            spec_tags: file.spec_tags,
            probe_status: file.probe_status,
            streams,
            subtitles,
            skip,
            resume_position_ms: prog.map_or(0, |p| p.position_ms),
            is_played: prog.is_some_and(|p| p.is_played),
            browser_compat_warning,
            browser_compat_hint,
            transcode,
        },
        request_id,
    ))
}

/// The video's own file name; a `.strm` path hides it, the storage node keeps it.
pub(crate) fn playable_file_name(file: &PlayableFileInfo) -> String {
    file.remote_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            file.local_or_strm_path
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("video.mkv")
        .to_owned()
}

async fn transcode_offer(
    state: &AppState,
    file_name: &str,
    connection: &Connection,
) -> Result<Option<TranscodeOffer>, DbError> {
    let settings = load_settings(state.db.pool()).await?;
    if !settings.enabled || is_disc_image(file_name) {
        return Ok(None);
    }
    let found = state.transcode.capabilities(settings.hardware).await;
    if !found.available {
        return Ok(None);
    }
    Ok(Some(TranscodeOffer {
        hardware: found.gpu.is_some(),
        confirm: state.transcode.must_confirm(settings, connection).await,
        burns_subtitles: true,
        tiers: &TIERS,
    }))
}

async fn hydrate_cast_members(
    pool: &meridian_db::PgPool,
    metadata_json: &Value,
    request_id: &str,
) -> Result<Vec<CinemaCastMember>, ApiError> {
    let raw_cast = metadata_json
        .get("cast")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut profile_paths = Vec::new();
    let mut seen_paths = HashSet::new();
    for entry in &raw_cast {
        if let Some(p) = entry.get("profile_path").and_then(Value::as_str)
            && !p.trim().is_empty()
            && seen_paths.insert(p.to_owned())
        {
            profile_paths.push(p.to_owned());
        }
    }
    let avatar_map = PlaybackRepo::resolve_image_sha_map_for_paths(pool, &profile_paths)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;

    Ok(raw_cast
        .iter()
        .filter_map(|entry| {
            let name = entry.get("name").and_then(Value::as_str)?.trim().to_owned();
            if name.is_empty() {
                return None;
            }
            let character = entry
                .get("character")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let avatar_sha256 = entry
                .get("profile_path")
                .and_then(Value::as_str)
                .and_then(|p| avatar_map.get(p).cloned());
            Some(CinemaCastMember {
                name,
                character,
                avatar_sha256,
            })
        })
        .collect())
}

/// Container / video-codec hint for the Web Cinema. Audio tracks are judged in the
/// browser with `canPlayType`, since AC-3 / E-AC-3 support differs per platform build.
fn evaluate_browser_compat(
    file_name: &str,
    spec_tags: &Value,
    streams: &[MediaStreamRecord],
) -> (bool, Option<String>) {
    let is_mkv = Path::new(file_name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mkv"));
    let has_hevc = spec_tags
        .get("video_codec")
        .and_then(Value::as_str)
        .is_some_and(|c| c.eq_ignore_ascii_case("hevc") || c.eq_ignore_ascii_case("h265"))
        || streams.iter().any(|s| {
            s.stream_type == "video" && s.codec_name.to_ascii_lowercase().contains("hevc")
        });

    if is_mkv {
        return (
            true,
            Some("Safari 不支持 MKV，Chrome / Edge 对 MKV 的支持也不完整；无法播放时可复制链接用 IINA / VLC / Infuse 打开。".to_owned()),
        );
    }
    if has_hevc {
        return (
            true,
            Some(
                "H.265 需要浏览器有硬件解码；黑屏只有声音时可复制链接用 IINA / VLC / Infuse 打开。"
                    .to_owned(),
            ),
        );
    }
    (false, None)
}

/// `PUT /api/v1/playback/progress` persists current playback position to `PostgreSQL`.
pub async fn update_playback_progress(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    Json(payload): Json<UpdatePlaybackProgressRequest>,
) -> Result<ApiSuccess<PlaybackProgressRecord>, ApiError> {
    let file = PlaybackRepo::get_playable_file(state.db.pool(), payload.media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到对应的媒体文件记录", &request_id))?;

    verify_library_access(&auth.allowed_library_ids, file.library_id, &request_id)?;

    let client = payload
        .last_client
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("web");
    let effective_duration = payload.duration_ms.max(file.duration_ms.unwrap_or(0));

    let record = PlaybackRepo::upsert_progress(
        state.db.pool(),
        auth.user_id,
        payload.media_file_id,
        payload.position_ms,
        effective_duration,
        payload.is_played,
        client,
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    record_playback_beat(
        &state,
        &auth.user_id.to_string(),
        PlaybackBeat {
            media_file_id: payload.media_file_id,
            position_ms: payload.position_ms,
            size_bytes: file.size_bytes,
            duration_ms: Some(effective_duration).filter(|&d| d > 0),
            paused: payload.paused,
        },
        payload.stopped,
    )
    .await;

    if let Ok(evt_data) = serde_json::to_value(&record) {
        state
            .event_bus
            .publish_user("playback.progress.synced", auth.user_id, evt_data);
    }

    Ok(ApiSuccess::ok(record, request_id))
}

/// `POST /api/v1/playback/{media_item_id}/played` marks a movie/series/file watched or unwatched.
pub async fn mark_media_played(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    AxumPath(media_item_id): AxumPath<Uuid>,
    Json(payload): Json<MarkPlayedRequest>,
) -> Result<ApiSuccess<MarkPlayedResponse>, ApiError> {
    let detail = MediaRepo::get_media_item_detail(state.db.pool(), media_item_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到指定的影视条目", &request_id))?;

    verify_library_access(
        &auth.allowed_library_ids,
        detail.item.library_id,
        &request_id,
    )?;

    let updated_files = PlaybackRepo::set_item_played(
        state.db.pool(),
        auth.user_id,
        media_item_id,
        payload.media_file_id,
        payload.is_played,
        "web",
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    Ok(ApiSuccess::ok(
        MarkPlayedResponse {
            updated_files,
            is_played: payload.is_played,
        },
        request_id,
    ))
}

/// Request body for `PUT /api/v1/cinema/items/{id}/skip-rules`; all-zero values remove the rule.
#[derive(Debug, Deserialize)]
pub struct SaveSkipRuleRequest {
    /// `None` applies to the whole work; a number targets one season.
    pub season_number: Option<i32>,
    #[serde(default)]
    pub intro_start_ms: i32,
    #[serde(default)]
    pub intro_end_ms: i32,
    #[serde(default)]
    pub credits_ms: i32,
}

/// Longest allowed marker value (6 hours).
const MAX_SKIP_MARKER_MS: i32 = 6 * 60 * 60 * 1000;

/// `GET /api/v1/cinema/items/{id}/skip-rules` lists a work's skip intro / credits rules.
pub async fn list_skip_rules(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    AxumPath(item_id): AxumPath<Uuid>,
) -> Result<ApiSuccess<Vec<SkipRuleRecord>>, ApiError> {
    let detail = MediaRepo::get_media_item_detail(state.db.pool(), item_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到该影片", &request_id))?;
    verify_library_access(
        &auth.allowed_library_ids,
        detail.item.library_id,
        &request_id,
    )?;
    let rules = SkipRepo::list_for_item(state.db.pool(), item_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(rules, request_id))
}

/// `PUT /api/v1/cinema/items/{id}/skip-rules` saves one rule (admin only) and returns the updated list.
pub async fn save_skip_rule(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    AxumPath(item_id): AxumPath<Uuid>,
    Json(body): Json<SaveSkipRuleRequest>,
) -> Result<ApiSuccess<Vec<SkipRuleRecord>>, ApiError> {
    let in_range = |v: i32| (0..=MAX_SKIP_MARKER_MS).contains(&v);
    if !(in_range(body.intro_start_ms) && in_range(body.intro_end_ms) && in_range(body.credits_ms))
    {
        return Err(ApiError::bad_request(
            "SKIP_RULE_OUT_OF_RANGE",
            "时间需在 0 到 6 小时之间",
            &request_id,
        ));
    }
    if body.intro_end_ms != 0 && body.intro_end_ms <= body.intro_start_ms {
        return Err(ApiError::bad_request(
            "SKIP_RULE_INTRO_ORDER",
            "片头结束时间需晚于开始时间",
            &request_id,
        ));
    }
    MediaRepo::get_media_item_detail(state.db.pool(), item_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到该影片", &request_id))?;
    SkipRepo::save(
        state.db.pool(),
        &SkipRuleRecord {
            media_item_id: item_id,
            season_number: body.season_number,
            intro_start_ms: body.intro_start_ms,
            intro_end_ms: body.intro_end_ms,
            credits_ms: body.credits_ms,
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let rules = SkipRepo::list_for_item(state.db.pool(), item_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(rules, request_id))
}

#[cfg(test)]
mod tests {
    use super::{
        ContinueWatchingItem, NextUpEpisodeItem, embedded_label, embedded_text_format,
        evaluate_browser_compat, merge_continue_watching,
    };
    use meridian_db::MediaStreamRecord;
    use serde_json::json;
    use time::OffsetDateTime;
    use uuid::Uuid;

    fn subtitle_stream(
        codec: &str,
        language: Option<&str>,
        title: Option<&str>,
    ) -> MediaStreamRecord {
        MediaStreamRecord {
            id: Uuid::now_v7(),
            media_file_id: Uuid::now_v7(),
            stream_index: 3,
            stream_type: "subtitle".to_owned(),
            codec_name: codec.to_owned(),
            codec_profile: None,
            language: language.map(str::to_owned),
            title: title.map(str::to_owned),
            width: None,
            height: None,
            frame_rate: None,
            bit_depth: None,
            color_transfer: None,
            dynamic_range: None,
            dv_profile: None,
            channels: None,
            channel_layout: None,
            is_default: false,
            is_forced: false,
            is_text_subtitle: true,
            details: meridian_db::StreamDetails::default(),
        }
    }

    #[test]
    fn embedded_text_tracks_are_named_and_bitmaps_left_out() {
        let format =
            |codec| embedded_text_format(&subtitle_stream(codec, None, None)).map(|(_, f)| f);
        assert_eq!(format("subrip"), Some("srt"));
        assert_eq!(format("ass"), Some("ass"));
        assert_eq!(format("hdmv_pgs_subtitle"), None);
        assert_eq!(format("mov_text"), None);

        let label = |language, title| embedded_label(&subtitle_stream("ass", language, title), 2);
        assert_eq!(label(Some("chi"), Some("简体中文")), "简体中文");
        assert_eq!(label(Some("chi"), Some("中文")), "中文");
        assert_eq!(label(Some("eng"), Some("SDH")), "英语 · SDH");
        assert_eq!(label(Some("jpn"), None), "日语");
        assert_eq!(label(None, Some("Signs & Songs")), "Signs & Songs");
        assert_eq!(label(Some("und"), None), "字幕 2");
    }

    #[test]
    fn browser_compat_ignores_audio_in_file_name() {
        let (warn, hint) =
            evaluate_browser_compat("Movie.2024.1080p.H264.TrueHD.Atmos.mp4", &json!({}), &[]);
        assert!(!warn);
        assert!(hint.is_none());
    }

    #[test]
    fn browser_compat_flags_mkv_and_hevc() {
        assert!(evaluate_browser_compat("a.MKV", &json!({}), &[]).0);
        assert!(evaluate_browser_compat("a.mp4", &json!({"video_codec": "HEVC"}), &[]).0);
    }

    #[test]
    fn merges_continue_watching_and_next_up_without_duplicate_series() {
        let now = OffsetDateTime::now_utc();
        let series_dup = Uuid::now_v7();
        let series_next = Uuid::now_v7();
        let movie = Uuid::now_v7();
        let cw_item = |item_id, ep, pos, secs_ago| ContinueWatchingItem {
            media_item_id: item_id,
            library_id: Uuid::now_v7(),
            media_kind: "tv".to_owned(),
            title: "Series".to_owned(),
            original_title: None,
            release_year: None,
            poster_path: None,
            backdrop_path: None,
            rating_tmdb: None,
            media_file_id: Uuid::now_v7(),
            episode_id: Some(ep),
            season_id: Some(Uuid::now_v7()),
            season_number: Some(1),
            episode_number: Some(2),
            episode_title: None,
            still_path: None,
            position_ms: pos,
            duration_ms: 1000,
            is_played: false,
            is_favorite: false,
            last_client: "web".to_owned(),
            updated_at: now - time::Duration::seconds(secs_ago),
            thumbhash: None,
        };
        let nu_item = |item_id, ep, secs_ago| NextUpEpisodeItem {
            media_item_id: item_id,
            library_id: Uuid::now_v7(),
            media_kind: "tv".to_owned(),
            series_title: "Next".to_owned(),
            poster_path: None,
            backdrop_path: None,
            season_id: Uuid::now_v7(),
            episode_id: ep,
            season_number: 1,
            episode_number: 3,
            episode_title: Some("Ep 3".to_owned()),
            overview: None,
            still_path: None,
            runtime_sec: None,
            media_file_id: Uuid::now_v7(),
            is_favorite: false,
            duration_ms: Some(2000),
            last_watched_at: now - time::Duration::seconds(secs_ago),
            thumbhash: None,
        };

        let ep_dup_cw = Uuid::now_v7();
        let ep_next = Uuid::now_v7();
        let merged = merge_continue_watching(
            vec![
                cw_item(series_dup, ep_dup_cw, 500, 30),
                cw_item(movie, Uuid::now_v7(), 300, 10),
            ],
            vec![
                nu_item(series_dup, Uuid::now_v7(), 5),
                nu_item(series_next, ep_next, 20),
            ],
            12,
        );
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].media_item_id, movie);
        assert_eq!(merged[1].media_item_id, series_next);
        assert_eq!(merged[1].episode_id, Some(ep_next));
        assert_eq!(merged[1].position_ms, 0);
        assert_eq!(merged[2].media_item_id, series_dup);
        assert_eq!(merged[2].episode_id, Some(ep_dup_cw));
        assert_eq!(merged[2].position_ms, 500);
    }
}
