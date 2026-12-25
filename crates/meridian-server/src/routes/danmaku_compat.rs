//! Client-facing dandanplay JSON and `emby-plugin-danmu` XML backed by the Web Cinema service.

use axum::extract::{FromRequestParts, OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header, request::Parts};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use meridian_core::{generate_session_token, hash_token};
use meridian_db::{MediaRepo, PlaybackRepo, SystemSettingsRepo};
use meridian_media::recognize::l3_lexer::{loose_title, parse_media_filename};
use meridian_plugin_host::DanmakuRequest;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::auth_middleware::{AdminUser, extract_token_from_headers, resolve_active_session};
use crate::danmaku::{
    DanmakuAnimeEntry, DanmakuBuffer, DanmakuEpisodeEntry, DanmakuStatus, DanmakuTrack,
    stable_numeric_id, stream_bilibili_xml, stream_dandanplay_json,
};
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::routes::emby::{extract_emby_token, parse_emby_uuid};
use crate::routes::playback::verify_library_access;
use crate::state::AppState;

const TOKEN_KEY: &str = "danmaku_client_api_token";
const TOKEN_PREFIX: &str = "mrd_dm_";
static TOKEN_WRITES: Mutex<()> = Mutex::const_new(());

pub fn dandanplay_router() -> Router<AppState> {
    Router::new()
        .route("/match", post(match_file))
        .route("/search/episodes", get(search_episodes))
        .route("/search/anime", get(search_anime))
        .route("/bangumi/{anime_id}", get(bangumi))
        .route("/comment/{episode_id}", get(comments))
}

async fn stored_token(state: &AppState, request_id: &str) -> Result<Option<String>, ApiError> {
    Ok(SystemSettingsRepo::get_json(state.db.pool(), TOKEN_KEY)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
        .and_then(|value| {
            value
                .as_str()
                .filter(|s| s.starts_with(TOKEN_PREFIX))
                .map(str::to_owned)
        }))
}

async fn client_endpoint(
    state: &AppState,
    admin_id: Uuid,
    rotate: bool,
    request_id: String,
) -> Result<ApiSuccess<Value>, ApiError> {
    let _guard = TOKEN_WRITES.lock().await;
    let token = if let Some(token) = stored_token(state, &request_id).await?.filter(|_| !rotate) {
        token
    } else {
        let (token, _) =
            generate_session_token().map_err(|err| ApiError::from_auth(&err, &request_id))?;
        let token = token.replacen("mrd_sess_", TOKEN_PREFIX, 1);
        SystemSettingsRepo::upsert_json(state.db.pool(), TOKEN_KEY, &json!(&token), Some(admin_id))
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?;
        token
    };
    Ok(ApiSuccess::ok(
        json!({"token": token, "path_prefix": format!("/danmaku/{token}"), "emby_raw_pattern": "/api/danmu/{id}/raw"}),
        request_id,
    ))
}

pub async fn get_client_endpoint(
    State(state): State<AppState>,
    RequestId(id): RequestId,
    AdminUser(admin): AdminUser,
) -> Result<Response, ApiError> {
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        client_endpoint(&state, admin.user_id, false, id).await?,
    )
        .into_response())
}

pub async fn rotate_client_token(
    State(state): State<AppState>,
    RequestId(id): RequestId,
    AdminUser(admin): AdminUser,
) -> Result<Response, ApiError> {
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        client_endpoint(&state, admin.user_id, true, id).await?,
    )
        .into_response())
}

#[derive(Debug)]
pub(crate) enum DanmakuCallerScope {
    ServerToken,
    User {
        user_id: Uuid,
        allowed_library_ids: Vec<Uuid>,
    },
}

impl DanmakuCallerScope {
    fn key(&self) -> String {
        match self {
            Self::ServerToken => "server".to_owned(),
            Self::User { user_id, .. } => format!("user:{user_id}"),
        }
    }

    fn verify(&self, library_id: Option<Uuid>, id: &str) -> Result<(), ApiError> {
        if let (
            Self::User {
                allowed_library_ids,
                ..
            },
            Some(library),
        ) = (self, library_id)
        {
            verify_library_access(allowed_library_ids, library, id)?;
        }
        Ok(())
    }
}

fn equivalent_token(candidate: &str, expected: &str) -> bool {
    hash_token(candidate)
        .into_iter()
        .zip(hash_token(expected))
        .fold(0, |diff, (a, b)| diff | (a ^ b))
        == 0
}

async fn authenticate(
    state: &AppState,
    path_token: Option<&str>,
    headers: &HeaderMap,
    query: Option<&str>,
    id: &str,
) -> Result<DanmakuCallerScope, ApiError> {
    if let Some(token) = path_token.filter(|t| t.starts_with(TOKEN_PREFIX)) {
        return if stored_token(state, id)
            .await?
            .is_some_and(|expected| equivalent_token(token, &expected))
        {
            Ok(DanmakuCallerScope::ServerToken)
        } else {
            Err(ApiError::unauthorized("弹幕访问令牌无效", id))
        };
    }
    let token = path_token
        .map(str::to_owned)
        .or_else(|| extract_emby_token(headers, query))
        .or_else(|| extract_token_from_headers(headers))
        .ok_or_else(|| ApiError::unauthorized("缺少弹幕访问令牌", id))?;
    let session =
        resolve_active_session(state, hash_token(&token), "登录会话已失效或已过期", id).await?;
    Ok(DanmakuCallerScope::User {
        user_id: session.user_id,
        allowed_library_ids: session.allowed_library_ids,
    })
}

fn path_token(path: &str) -> Option<&str> {
    let (token, rest) = path.strip_prefix("/danmaku/")?.split_once('/')?;
    (!token.is_empty() && rest.starts_with("api/v2/")).then_some(token)
}

impl FromRequestParts<AppState> for DanmakuCallerScope {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let id = RequestId::from_request_parts(parts, state)
            .await
            .map_or_else(|_| "danmaku".to_owned(), |RequestId(id)| id);
        let original = OriginalUri::from_request_parts(parts, state).await.ok();
        let uri = original.as_ref().map_or(&parts.uri, |uri| &uri.0);
        let token = path_token(uri.path());
        authenticate(state, token, &parts.headers, parts.uri.query(), &id).await
    }
}

async fn emby_track(
    state: &AppState,
    scope: &DanmakuCallerScope,
    raw: &str,
    id: &str,
) -> Result<(Uuid, DanmakuTrack), ApiError> {
    let uuid = parse_emby_uuid(raw, id)?;
    let file = PlaybackRepo::resolve_playable_file_by_any_id(state.db.pool(), uuid)
        .await
        .map_err(|err| ApiError::from_db(&err, id))?
        .ok_or_else(|| ApiError::not_found("未找到媒体文件", id))?;
    scope.verify(Some(file.library_id), id)?;
    let identity = PlaybackRepo::danmaku_identity(state.db.pool(), file.media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, id))?
        .ok_or_else(|| ApiError::not_found("未找到媒体文件", id))?;
    Ok((
        uuid,
        state
            .danmaku
            .full_track_for_identity(
                &state.plugin_runtime,
                &identity,
                file.duration_ms.and_then(|ms| u64::try_from(ms).ok()),
            )
            .await,
    ))
}

fn xml_response(track: DanmakuTrack) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/xml; charset=utf-8"),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        stream_bilibili_xml(track.comments),
    )
        .into_response()
}

fn ensure_available(track: &DanmakuTrack, request_id: &str) -> Result<(), ApiError> {
    if matches!(
        track.status,
        DanmakuStatus::Busy | DanmakuStatus::Unavailable
    ) {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "danmaku-unavailable",
            "弹幕来源暂不可用",
            "DANMAKU_UNAVAILABLE",
            "弹幕来源暂不可用，请稍后重试",
            request_id,
        ));
    }
    Ok(())
}

pub(crate) async fn emby_raw(
    State(state): State<AppState>,
    RequestId(id): RequestId,
    scope: DanmakuCallerScope,
    Path(item): Path<String>,
) -> Result<Response, ApiError> {
    let (_, track) = emby_track(&state, &scope, &item, &id).await?;
    ensure_available(&track, &id)?;
    Ok(xml_response(track))
}

pub(crate) async fn emby_meta(
    State(state): State<AppState>,
    RequestId(id): RequestId,
    scope: DanmakuCallerScope,
    Path(item): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let (uuid, track) = emby_track(&state, &scope, &item, &id).await?;
    ensure_available(&track, &id)?;
    Ok(Json(
        json!({"url": format!("/api/danmu/{}/raw", uuid.simple()), "count": track.comments.len(), "sources": track.sources}),
    ))
}

fn parse_request(filename: &str) -> Option<DanmakuRequest> {
    let base = filename.rsplit(['/', '\\']).next()?.trim();
    if base.is_empty() || base.len() > 1024 {
        return None;
    }
    let parsed = parse_media_filename(base, None, None);
    let title = parsed.title.trim();
    if title.is_empty() {
        return None;
    }
    let episode = parsed.episodes.first().and_then(|&e| u32::try_from(e).ok());
    let season = parsed.season.and_then(|s| u32::try_from(s).ok());
    Some(DanmakuRequest {
        kind: if episode.is_some() || season.is_some() {
            "tv"
        } else {
            "movie"
        }
        .to_owned(),
        title: title.to_owned(),
        original_title: parsed.alternate_title,
        year: parsed.year,
        season,
        episode,
    })
}

fn kind(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "movie" => ("movie", "电影"),
        "anime" => ("tvseries", "动画"),
        _ => ("tvseries", "剧集"),
    }
}

fn label(req: &DanmakuRequest) -> String {
    match req.episode {
        Some(ep) => format!("S{:02}E{ep:02}", req.season.unwrap_or(1)),
        None => req.title.clone(),
    }
}

fn duration(seconds: f64) -> Option<u64> {
    if !seconds.is_finite() || !(0.0..=10_800.0).contains(&seconds) || seconds == 0.0 {
        return None;
    }
    std::time::Duration::try_from_secs_f64(seconds)
        .ok()
        .and_then(|value| u64::try_from(value.as_millis()).ok())
}

async fn register(
    state: &AppState,
    scope: &DanmakuCallerScope,
    catalog_id: Option<(Uuid, Uuid)>,
    requests: Vec<(DanmakuRequest, Option<u64>)>,
) -> Vec<Value> {
    let Some((first, _)) = requests.first() else {
        return vec![];
    };
    let (title, media_type) = (first.title.clone(), kind(&first.kind).0.to_owned());
    let key = scope.key();
    let seed = catalog_id.map_or_else(
        || format!("query:{title}:{}:{:?}", first.kind, first.year),
        |(item, _)| format!("catalog:{item}"),
    );
    let anime_id = stable_numeric_id(&key, &seed);
    let library_id = catalog_id.map(|(_, library)| library);
    let mut anime = state
        .danmaku
        .get_anime(&key, anime_id)
        .await
        .unwrap_or_else(|| DanmakuAnimeEntry {
            anime_id,
            anime_title: title.clone(),
            media_type: media_type.clone(),
            episodes: vec![],
            library_id,
        });
    let mut output = Vec::with_capacity(requests.len());
    for (req, duration_ms) in requests {
        let episode_title = label(&req);
        let episode_number = req.episode.unwrap_or(1).to_string();
        let description = kind(&req.kind).1;
        let episode_id = state
            .danmaku
            .register_episode(
                &key,
                DanmakuEpisodeEntry {
                    request: req,
                    anime_id,
                    anime_title: title.clone(),
                    episode_title: episode_title.clone(),
                    media_type: media_type.clone(),
                    duration_ms,
                    library_id,
                },
            )
            .await;
        if anime.episodes.len() < 500 && !anime.episodes.iter().any(|(id, _, _)| *id == episode_id)
        {
            anime
                .episodes
                .push((episode_id, episode_number.clone(), episode_title.clone()));
        }
        output.push(json!({"episodeId": episode_id, "episodeNumber": episode_number, "animeId": anime_id, "animeTitle": title, "episodeTitle": episode_title, "type": media_type, "typeDescription": description, "shift": 0}));
    }
    state.danmaku.register_anime(&key, anime).await;
    output
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MatchRequest {
    #[serde(default)]
    file_name: String,
    video_duration: Option<f64>,
}

async fn match_file(
    State(state): State<AppState>,
    RequestId(id): RequestId,
    scope: DanmakuCallerScope,
    Json(body): Json<MatchRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut matches = Vec::new();
    if let Some(req) = parse_request(&body.file_name) {
        let mut candidates = catalog_requests(&state, &scope, &req, &id).await?;
        candidates.retain(|(_, item_reqs)| {
            item_reqs.first().is_some_and(|(r, _)| {
                let title = loose_title(&req.title);
                loose_title(&r.title) == title
                    || r.original_title
                        .as_deref()
                        .is_some_and(|name| loose_title(name) == title)
            })
        });
        for (catalog, mut entries) in candidates
            .into_iter()
            .take(1)
            .chain(std::iter::once((None, vec![(req, None)])))
        {
            if let Some((req, ms)) = entries.first_mut() {
                *ms = body.video_duration.and_then(duration).or(*ms);
                if state.danmaku.has_feeds(&state.plugin_runtime, req).await {
                    entries.truncate(1);
                    matches = register(&state, &scope, catalog, entries).await;
                    break;
                }
            }
        }
    }
    Ok(Json(
        json!({"isMatched": !matches.is_empty(), "matches": matches, "success": true, "errorCode": 0, "errorMessage": ""}),
    ))
}

type CatalogRequests = Vec<(Option<(Uuid, Uuid)>, Vec<(DanmakuRequest, Option<u64>)>)>;

async fn catalog_requests(
    state: &AppState,
    scope: &DanmakuCallerScope,
    query: &DanmakuRequest,
    id: &str,
) -> Result<CatalogRequests, ApiError> {
    let rows = MediaRepo::search_media_items(state.db.pool(), Some(&query.title), None, None, 24)
        .await
        .map_err(|err| ApiError::from_db(&err, id))?;
    let mut out = Vec::new();
    for row in rows
        .into_iter()
        .filter(|r| {
            r.primary_file_id.is_some() && scope.verify(Some(r.item.library_id), id).is_ok()
        })
        .take(5)
    {
        let item = row.item;
        let year = item.release_year.and_then(|y| u16::try_from(y).ok());
        if query.year.is_some() && year.is_some() && query.year != year {
            continue;
        }
        let base = DanmakuRequest {
            kind: item.media_kind,
            title: item.title,
            original_title: item.original_title,
            year,
            ..DanmakuRequest::default()
        };
        let items = if base.kind == "movie" {
            if query.episode.is_some() {
                vec![]
            } else {
                vec![(base, None)]
            }
        } else {
            PlaybackRepo::list_raw_episodes_for_item(state.db.pool(), item.id)
                .await
                .map_err(|err| ApiError::from_db(&err, id))?
                .into_iter()
                .filter_map(|e| {
                    let season = u32::try_from(e.season_number).ok()?;
                    let episode = u32::try_from(e.episode_number).ok()?;
                    if query.season.is_some_and(|s| s != season)
                        || query.episode.is_some_and(|n| n != episode)
                    {
                        return None;
                    }
                    Some((
                        DanmakuRequest {
                            season: Some(season),
                            episode: Some(episode),
                            ..base.clone()
                        },
                        e.runtime_sec
                            .and_then(|s| u64::try_from(s).ok())
                            .map(|s| s * 1000),
                    ))
                })
                .take(100)
                .collect()
        };
        if !items.is_empty() {
            out.push((Some((item.id, item.library_id)), items));
        }
    }
    Ok(out)
}

#[derive(Deserialize)]
struct SearchQuery {
    anime: Option<String>,
    keyword: Option<String>,
    episode: Option<String>,
}

async fn search(
    state: &AppState,
    scope: &DanmakuCallerScope,
    q: SearchQuery,
    episode_search: bool,
    id: &str,
) -> Result<Json<Value>, ApiError> {
    let title = if episode_search { q.anime } else { q.keyword };
    let mut animes = Vec::new();
    if let Some(mut req) = title.as_deref().and_then(parse_request) {
        if let Some(ep) = q
            .episode
            .as_deref()
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|n| *n > 0)
        {
            req.season = req.season.or(Some(1));
            req.episode = Some(ep);
            "tv".clone_into(&mut req.kind);
        }
        let mut catalog = catalog_requests(state, scope, &req, id).await?;
        if req.kind != "movie" && req.episode.is_none() {
            req.episode = Some(1);
        }
        if catalog.is_empty() {
            catalog.push((None, vec![(req, None)]));
        }
        for (library, entries) in catalog {
            let episodes = register(state, scope, library, entries).await;
            if let Some(first) = episodes.first() {
                animes.push(json!({"animeId": first["animeId"], "animeTitle": first["animeTitle"], "type": first["type"], "typeDescription": first["typeDescription"], "episodes": episodes}));
            }
        }
    }
    Ok(Json(
        json!({"animes": animes, "hasMore": false, "success": true, "errorCode": 0, "errorMessage": ""}),
    ))
}

async fn search_episodes(
    State(state): State<AppState>,
    RequestId(id): RequestId,
    scope: DanmakuCallerScope,
    Query(q): Query<SearchQuery>,
) -> Result<Json<Value>, ApiError> {
    search(&state, &scope, q, true, &id).await
}

async fn search_anime(
    State(state): State<AppState>,
    RequestId(id): RequestId,
    scope: DanmakuCallerScope,
    Query(q): Query<SearchQuery>,
) -> Result<Json<Value>, ApiError> {
    search(&state, &scope, q, false, &id).await
}

async fn bangumi(
    State(state): State<AppState>,
    RequestId(id): RequestId,
    scope: DanmakuCallerScope,
    Path(anime_id): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    let entry = state
        .danmaku
        .get_anime(&scope.key(), anime_id)
        .await
        .ok_or_else(|| ApiError::not_found("弹幕搜索结果已过期，请重新搜索", &id))?;
    scope.verify(entry.library_id, &id)?;
    let episodes: Vec<_> = entry.episodes.iter().map(|(id, number, title)| json!({"episodeId": id, "episodeNumber": number, "episodeTitle": title})).collect();
    Ok(Json(
        json!({"bangumi": {"animeId": entry.anime_id, "animeTitle": entry.anime_title, "type": entry.media_type, "episodes": episodes}, "success": true, "errorCode": 0, "errorMessage": ""}),
    ))
}

#[derive(Deserialize)]
struct CommentQuery {
    from: Option<u32>,
    format: Option<String>,
}

async fn comments(
    State(state): State<AppState>,
    RequestId(id): RequestId,
    scope: DanmakuCallerScope,
    Path(episode_id): Path<u32>,
    Query(q): Query<CommentQuery>,
) -> Result<Response, ApiError> {
    let entry = state
        .danmaku
        .get_episode(&scope.key(), episode_id)
        .await
        .ok_or_else(|| ApiError::not_found("弹幕搜索结果已过期，请重新匹配", &id))?;
    scope.verify(entry.library_id, &id)?;
    let track = if q.from.unwrap_or_default() > 0 {
        DanmakuTrack {
            status: DanmakuStatus::Ready,
            sources: vec![],
            comments: DanmakuBuffer::default(),
        }
    } else {
        state
            .danmaku
            .full_track(&state.plugin_runtime, &entry.request, entry.duration_ms)
            .await
    };
    ensure_available(&track, &id)?;
    if q.format.as_deref() == Some("xml") {
        return Ok(xml_response(track));
    }
    Ok((
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_TYPE, "application/json"),
        ],
        stream_dandanplay_json(track.comments),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_token_from_original_path_only() {
        assert_eq!(
            path_token("/danmaku/mrd_dm_123/api/v2/match"),
            Some("mrd_dm_123")
        );
        assert_eq!(path_token("/api/v2/match"), None);
        assert_eq!(path_token("/danmaku/mrd_dm_123/other"), None);
    }

    #[test]
    fn parses_movie_and_episode_filenames() {
        let movie = parse_request("Dune.2021.1080p.mkv").unwrap();
        assert_eq!(
            (movie.title.as_str(), movie.year, movie.kind.as_str()),
            ("Dune", Some(2021), "movie")
        );
        let episode = parse_request("Frieren.S01E02.1080p.mkv").unwrap();
        assert_eq!(
            (episode.title.as_str(), episode.season, episode.episode),
            ("Frieren", Some(1), Some(2))
        );
        assert!(parse_request("  ").is_none());
    }

    #[test]
    fn rechecks_current_library_scope() {
        let library = Uuid::now_v7();
        let scope = DanmakuCallerScope::User {
            user_id: Uuid::now_v7(),
            allowed_library_ids: vec![library],
        };
        assert!(scope.verify(Some(library), "test").is_ok());
        assert!(scope.verify(Some(Uuid::now_v7()), "test").is_err());
        assert!(scope.verify(None, "test").is_ok());
        assert!(equivalent_token("secret", "secret"));
        assert!(!equivalent_token("secret", "secreT"));
    }
}
