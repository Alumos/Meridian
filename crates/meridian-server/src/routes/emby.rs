//! Emby / Jellyfin compatible protocol subset (`/emby/*` & root-compatible paths, `DOC-04` §3).
//!
//! Shares the exact same `PostgreSQL` catalog, HDD image cache, RBAC library scoping,
//! `playback_progress` persistence, and 115 CDN `302 Found` delivery path as the built-in Web Cinema.

use std::collections::HashMap;

use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path as AxumPath, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use meridian_core::{TokenKind, UserRole, generate_session_token, hash_token};
use meridian_db::{
    CinemaItemCard, CinemaItemFilters, EmbyChildFilters, EmbyLibraryCounts, LibraryRecord,
    MediaDeleteScope, MediaFileRecord, MediaRepo, MediaStreamRecord, MediaSubtitleRecord,
    OutboxRepo, PlayableFileInfo, PlaybackRepo, SeasonUserStats, StorageAndLibraryRepo,
    SubtitleRepo, TOPIC_MEDIA_DELETE, TokenRepo,
};
use meridian_media::{MediaDeleteReport, MediaError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::auth_middleware::resolve_active_session;
use crate::diag_logs::PlaybackTrace;
use crate::error::ApiError;
use crate::playback_pool::{PlaybackBeat, record_playback_beat};
use crate::response::RequestId;
use crate::routes::playback::{PlaybackAccountPref, deliver_playable_file, verify_library_access};
use crate::state::{AppState, CachedSessionUser};
use crate::subtitles::{load_subtitle_text, readable as readable_subtitle, subtitle_response};

mod boxsets;
pub(crate) mod compat;
mod ext;
pub(crate) mod meta;

pub(crate) use meta::language_label;

use compat::{
    EmbyClientMeta, EmbyQueryMap, extract_client_meta, parse_emby_auth_header, parse_emby_bool,
    percent_decode_query_val, request_origin,
};

const EMBY_VERSION: &str = "4.8.10.0";
const TICKS_PER_MS: i64 = 10_000;
const EMBY_TOKEN_TTL_DAYS: i64 = 180;

/// Stable lowercase hex `ServerId` derived deterministically from the vault master key.
fn server_id_hex(state: &AppState) -> String {
    state
        .vault
        .derive_deterministic_id("emby_server_id")
        .simple()
        .to_string()
}

/// Converts milliseconds to Emby/Jellyfin 100-nanosecond ticks (`1 ms = 10_000 ticks`).
#[must_use]
pub const fn ms_to_ticks(ms: i64) -> i64 {
    ms.saturating_mul(TICKS_PER_MS)
}

/// Converts Emby/Jellyfin ticks back to clamped non-negative milliseconds.
#[must_use]
pub fn ticks_to_ms(ticks: i64) -> i64 {
    if ticks <= 0 { 0 } else { ticks / TICKS_PER_MS }
}

/// Authenticated Emby/Jellyfin client identity parsed from Emby headers or `api_key` query param.
#[derive(Debug, Clone)]
pub struct EmbyAuthUser {
    pub token_id: Uuid,
    pub user_id: Uuid,
    pub username: String,
    pub role: UserRole,
    pub allowed_library_ids: Vec<Uuid>,
    pub personal_p115_acct_id: Option<Uuid>,
    pub playback_account_policy: String,
    pub raw_token: String,
}

impl FromRequestParts<AppState> for EmbyAuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let RequestId(request_id) = RequestId::from_request_parts(parts, state)
            .await
            .unwrap_or_else(|_| RequestId(format!("req_{}", Uuid::now_v7())));

        let raw_token = extract_emby_token(&parts.headers, parts.uri.query()).ok_or_else(|| {
            ApiError::unauthorized("缺少 Emby 访问令牌 (api_key / X-Emby-Token)", &request_id)
        })?;
        let token_hash = hash_token(&raw_token);

        let session = resolve_active_session(
            state,
            token_hash,
            "Emby 客户端令牌无效或已过期，请重新登录",
            &request_id,
        )
        .await?;

        Ok(Self {
            token_id: session.token_id,
            user_id: session.user_id,
            username: session.username,
            role: session.role,
            allowed_library_ids: session.allowed_library_ids,
            personal_p115_acct_id: session.personal_p115_acct_id,
            playback_account_policy: session.playback_account_policy,
            raw_token,
        })
    }
}

/// Extracts an access token from standard Emby/Jellyfin headers or query parameters.
#[must_use]
pub fn extract_emby_token(headers: &HeaderMap, raw_query: Option<&str>) -> Option<String> {
    for header_name in ["x-emby-token", "x-mediabrowser-token"] {
        if let Some(val) = headers
            .get(header_name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(val.to_owned());
        }
    }

    for header_name in ["x-emby-authorization", "authorization"] {
        if let Some(val) = headers.get(header_name).and_then(|v| v.to_str().ok())
            && let Some(tok) = parse_emby_auth_header(val).token
        {
            return Some(tok);
        }
    }

    if let Some(q) = raw_query {
        for pair in q.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if (k.eq_ignore_ascii_case("api_key")
                || k.eq_ignore_ascii_case("apikey")
                || k.eq_ignore_ascii_case("x-emby-token")
                || k.eq_ignore_ascii_case("x-mediabrowser-token")
                || k.eq_ignore_ascii_case("token"))
                && !v.trim().is_empty()
            {
                return Some(percent_decode_query_val(v.trim()));
            }
        }
    }

    None
}

/// Mounts the complete Emby / Jellyfin protocol subset router (canonical lowercase paths; pre-routing
/// normalization in [`compat::normalize_emby_request`] maps `/emby/*`, `/jellyfin/*`, and root
/// paths of any casing here).
#[allow(clippy::too_many_lines)] // One unified Emby/Jellyfin route table.
pub fn emby_router() -> Router<AppState> {
    Router::new()
        .route("/api/danmu/{id}", get(super::danmaku_compat::emby_meta))
        .route("/api/danmu/{id}/raw", get(super::danmaku_compat::emby_raw))
        .route("/system/info/public", get(system_info_public))
        .route("/system/info", get(system_info))
        .route("/system/ping", get(system_ping).post(system_ping))
        .route("/system/endpoint", get(ext::system_endpoint))
        .route("/branding/configuration", get(ext::branding_configuration))
        .route("/localization/options", get(ext::localization_options))
        .route("/users/public", get(users_public))
        .route("/users/authenticatebyname", post(authenticate_by_name))
        .route("/users/me", get(get_current_user))
        .route("/users", get(list_users))
        .route("/users/{uid}", get(get_user_by_id))
        .route("/users/{uid}/views", get(user_views))
        .route("/userviews", get(user_views_direct))
        .route("/users/{uid}/groupingoptions", get(ext::empty_item_list))
        .route("/library/mediafolders", get(user_views_direct))
        .route("/library/virtualfolders", get(ext::library_virtual_folders))
        .route(
            "/library/virtualfolders/query",
            get(ext::library_virtual_folders_query),
        )
        .route("/items/counts", get(ext::items_counts))
        .route("/users/{uid}/items/counts", get(ext::user_items_counts))
        .route("/items/filters", get(ext::item_filters))
        .route("/items/filters2", get(ext::item_filters2))
        .route("/users/{uid}/items", get(query_user_items))
        .route(
            "/items",
            get(query_items_global).delete(delete_emby_items_batch),
        )
        .route("/items/delete", post(delete_emby_items_batch))
        .route("/users/{uid}/items/latest", get(latest_items))
        .route("/items/latest", get(latest_items_direct))
        .route("/users/{uid}/items/resume", get(resume_items))
        .route("/users/{uid}/items/{id}", get(get_user_item_detail))
        .route("/items/{id}", get(get_item_detail).delete(delete_emby_item))
        .route("/items/{id}/delete", post(delete_emby_item))
        .route("/items/{id}/ancestors", get(ext::item_ancestors))
        .route("/items/{id}/images", get(ext::item_images_list))
        .route("/items/{id}/thumbnailset", get(ext::thumbnail_set))
        .route(
            "/users/{uid}/items/{id}/userdata",
            get(get_emby_user_data).post(update_emby_user_data),
        )
        .route(
            "/items/{id}/userdata",
            get(get_emby_user_data_direct).post(update_emby_user_data_direct),
        )
        .route("/shows/nextup", get(shows_next_up))
        .route("/shows/{id}/seasons", get(shows_seasons))
        .route("/shows/{id}/episodes", get(shows_episodes))
        .route(
            "/items/{id}/playbackinfo",
            get(playback_info).post(playback_info),
        )
        .route(
            "/users/{uid}/items/{id}/playbackinfo",
            get(user_playback_info).post(user_playback_info),
        )
        .route(
            "/videos/{id}/{stream_seg}",
            get(stream_video).head(stream_video),
        )
        .route(
            "/items/{id}/download",
            get(download_item).head(download_item),
        )
        .route(
            "/videos/{id}/{msid}/subtitles/{index}/{stream_file}",
            get(subtitle_stream),
        )
        .route(
            "/videos/{id}/{msid}/subtitles/{index}/{ticks}/{stream_file}",
            get(subtitle_stream_with_ticks),
        )
        .route(
            "/items/{id}/images/{image_type}",
            get(serve_entity_image).head(serve_entity_image),
        )
        .route(
            "/items/{id}/images/{image_type}/{index}",
            get(serve_entity_image_indexed).head(serve_entity_image_indexed),
        )
        .route("/sessions", get(ext::list_sessions))
        .route("/sessions/logout", post(ext::no_content))
        .route("/sessions/playing", post(session_playing_progress))
        .route("/sessions/playing/progress", post(session_playing_progress))
        .route("/sessions/playing/stopped", post(session_playing_stopped))
        .route(
            "/users/{uid}/playeditems/{id}",
            post(mark_emby_played).delete(unmark_emby_played),
        )
        .route(
            "/users/{uid}/favoriteitems/{id}",
            post(ext::add_favorite).delete(ext::remove_favorite),
        )
        .route(
            "/users/{uid}/playeditems/{id}/delete",
            post(unmark_emby_played),
        )
        .route(
            "/userplayeditems/{id}",
            post(mark_emby_played_direct).delete(unmark_emby_played_direct),
        )
        .route(
            "/users/{uid}/favoriteitems/{id}/delete",
            post(ext::remove_favorite),
        )
        .route(
            "/userfavoriteitems/{id}",
            post(ext::add_favorite_direct).delete(ext::remove_favorite_direct),
        )
        .route(
            "/users/{uid}/playingitems/{id}",
            post(ext::legacy_playing_progress).delete(ext::legacy_playing_stopped),
        )
        .route(
            "/users/{uid}/playingitems/{id}/progress",
            post(ext::legacy_playing_progress),
        )
        .route(
            "/users/{uid}/items/{id}/intros",
            get(ext::empty_query_result),
        )
        .route(
            "/users/{uid}/items/{id}/localtrailers",
            get(ext::empty_item_list),
        )
        .route(
            "/users/{uid}/items/{id}/specialfeatures",
            get(ext::empty_item_list),
        )
        .route("/genres", get(ext::list_genres))
        .route("/tags", get(ext::list_tags))
        .route("/years", get(ext::list_years))
        .route("/officialratings", get(ext::list_official_ratings))
        .route("/search/hints", get(ext::search_hints))
        .route("/items/{id}/similar", get(ext::similar_items))
        .route("/movies/{id}/similar", get(ext::similar_items))
        .route("/shows/{id}/similar", get(ext::similar_items))
        .route("/items/{id}/thememedia", get(ext::theme_media))
        .route("/items/{id}/themesongs", get(ext::theme_songs_or_videos))
        .route("/items/{id}/themevideos", get(ext::theme_songs_or_videos))
        .route("/sessions/capabilities", post(ext::no_content))
        .route("/sessions/capabilities/full", post(ext::no_content))
        .route(
            "/displaypreferences/{id}",
            get(ext::display_preferences).post(ext::no_content),
        )
        .route("/playback/bitratetest", get(ext::bitrate_test))
        .route("/plugins", get(ext::empty_item_list))
        .route("/scheduledtasks", get(ext::empty_item_list))
        .route("/persons", get(ext::empty_query_result))
        .route("/studios", get(ext::empty_query_result))
        .route("/artists", get(ext::empty_query_result))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct EmbyPublicSystemInfo {
    local_address: String,
    server_name: String,
    version: &'static str,
    product_name: &'static str,
    operating_system: &'static str,
    id: String,
    startup_wizard_completed: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
#[allow(clippy::struct_excessive_bools)]
struct EmbyUserConfiguration {
    play_default_audio_track: bool,
    display_missing_episodes: bool,
    grouped_folders: Vec<String>,
    subtitle_mode: &'static str,
    display_collections_view: bool,
    enable_local_password: bool,
    ordered_views: Vec<String>,
    latest_items_excludes: Vec<String>,
    my_media_excludes: Vec<String>,
    hide_played_in_latest: bool,
    remember_audio_selections: bool,
    remember_subtitle_selections: bool,
    enable_next_episode_auto_play: bool,
}

impl Default for EmbyUserConfiguration {
    fn default() -> Self {
        Self {
            play_default_audio_track: true,
            display_missing_episodes: false,
            grouped_folders: Vec::new(),
            subtitle_mode: "Default",
            display_collections_view: false,
            enable_local_password: false,
            ordered_views: Vec::new(),
            latest_items_excludes: Vec::new(),
            my_media_excludes: Vec::new(),
            hide_played_in_latest: true,
            remember_audio_selections: true,
            remember_subtitle_selections: true,
            enable_next_episode_auto_play: true,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
#[allow(clippy::struct_excessive_bools)]
struct EmbyUserPolicy {
    is_administrator: bool,
    is_hidden: bool,
    is_disabled: bool,
    enable_user_preference_access: bool,
    access_schedules: Vec<Value>,
    block_unrated_items: Vec<String>,
    enable_remote_control_of_other_users: bool,
    enable_shared_device_control: bool,
    enable_remote_access: bool,
    enable_live_tv_management: bool,
    enable_live_tv_access: bool,
    enable_all_folders: bool,
    enabled_folders: Vec<String>,
    enable_media_playback: bool,
    enable_content_deletion: bool,
    enable_content_deletion_from_folders: Vec<String>,
    enable_content_downloading: bool,
    enable_subtitle_downloading: bool,
    enable_subtitle_management: bool,
    enable_sync_transcoding: bool,
    enable_media_conversion: bool,
    enabled_devices: Vec<String>,
    enable_all_devices: bool,
    enabled_channels: Vec<String>,
    enable_all_channels: bool,
    invalid_login_attempt_count: i32,
    enable_public_sharing: bool,
    enable_playback_remuxing: bool,
    enable_video_playback_transcoding: bool,
    enable_audio_playback_transcoding: bool,
    authentication_provider_id: &'static str,
    password_reset_provider_id: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
#[allow(clippy::struct_excessive_bools)] // Matches Emby `UserDto` wire schema.
struct EmbyUserDto {
    name: String,
    server_id: String,
    id: String,
    has_password: bool,
    has_configured_password: bool,
    has_configured_easy_password: bool,
    enable_auto_login: bool,
    configuration: EmbyUserConfiguration,
    policy: EmbyUserPolicy,
}

/// Login body; clients differ wildly (`Username`/`Pw`/`Password` in JSON or form encoding, often
/// sending `Pw` and `Password` together, sometimes `null`), so it is parsed leniently.
#[derive(Debug, Default, PartialEq, Eq)]
struct AuthByNameRequest {
    username: String,
    pw: String,
}

fn parse_auth_by_name(body: &[u8]) -> AuthByNameRequest {
    let fields: Vec<(String, String)> = match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(map)) => map
            .into_iter()
            .filter_map(|(k, v)| match v {
                Value::String(s) => Some((k, s)),
                Value::Number(n) => Some((k, n.to_string())),
                _ => None,
            })
            .collect(),
        _ => serde_urlencoded::from_bytes(body).unwrap_or_default(),
    };
    let pick = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| {
                fields
                    .iter()
                    .find(|(k, v)| k.eq_ignore_ascii_case(name) && !v.is_empty())
                    .map(|(_, v)| v.clone())
            })
            .unwrap_or_default()
    };
    AuthByNameRequest {
        username: pick(&["Username", "Name"]),
        pw: pick(&["Pw", "Password"]),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct EmbyAuthResponse {
    user: EmbyUserDto,
    session_info: Value,
    access_token: String,
    server_id: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct EmbyUserDataDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    unplayed_item_count: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_played_date: Option<String>,
    playback_position_ticks: i64,
    play_count: i32,
    is_favorite: bool,
    played: bool,
    key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    played_percentage: Option<f64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct EmbyBaseItemDto {
    name: String,
    server_id: String,
    id: String,
    #[serde(rename = "Type")]
    item_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    collection_type: Option<&'static str>,
    is_folder: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    media_type: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    series_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    series_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    season_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    index_number: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_index_number: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    production_year: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    community_rating: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    official_rating: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    overview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_time_ticks: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    container: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    genres: Vec<String>,
    image_tags: Value,
    backdrop_image_tags: Vec<String>,
    provider_ids: Value,
    user_data: EmbyUserDataDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    media_sources: Option<Vec<EmbyMediaSourceDto>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    location_type: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chapters: Option<Vec<EmbyChapterDto>>,
    #[serde(flatten)]
    extras: meta::EmbyItemExtras,
}

impl EmbyUserDataDto {
    fn empty(key: String) -> Self {
        Self {
            unplayed_item_count: None,
            last_played_date: None,
            playback_position_ticks: 0,
            play_count: 0,
            is_favorite: false,
            played: false,
            key,
            played_percentage: None,
        }
    }
}

impl EmbyBaseItemDto {
    fn new(
        server_id: &str,
        id: String,
        name: String,
        item_type: &'static str,
        is_folder: bool,
    ) -> Self {
        let user_data = EmbyUserDataDto::empty(id.clone());
        Self {
            name,
            server_id: server_id.to_owned(),
            id,
            item_type,
            collection_type: None,
            is_folder,
            media_type: None,
            parent_id: None,
            series_id: None,
            series_name: None,
            season_id: None,
            index_number: None,
            parent_index_number: None,
            production_year: None,
            community_rating: None,
            official_rating: None,
            overview: None,
            run_time_ticks: None,
            container: None,
            path: None,
            genres: Vec::new(),
            image_tags: json!({}),
            backdrop_image_tags: Vec::new(),
            provider_ids: json!({}),
            user_data,
            media_sources: None,
            location_type: Some("FileSystem"),
            chapters: None,
            extras: meta::EmbyItemExtras::default(),
        }
    }
}

#[derive(Clone, Copy)]
struct SeasonDtoSpec<'a> {
    server_id: &'a str,
    series_title: &'a str,
    season_id: Uuid,
    series_id: Uuid,
    season_number: i32,
    season_title: Option<&'a str>,
    overview: Option<&'a str>,
    poster_path: Option<&'a str>,
}

/// Emby 4.8 chapter marker; Infuse and Emby apps use `MarkerType` for skip intro / credits.
#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct EmbyChapterDto {
    start_position_ticks: i64,
    name: &'static str,
    marker_type: &'static str,
    chapter_index: i32,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "PascalCase")]
#[allow(clippy::struct_excessive_bools)]
struct EmbyMediaStreamDto {
    codec: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_title: Option<String>,
    #[serde(rename = "Type")]
    stream_type: &'static str,
    index: i32,
    is_default: bool,
    is_forced: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    height: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    width: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    channels: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    video_range: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    video_range_type: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bit_depth: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    average_frame_rate: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    real_frame_rate: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    channel_layout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bit_rate: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sample_rate: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    aspect_ratio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pixel_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    level: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    color_space: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    color_transfer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    color_primaries: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_interlaced: Option<bool>,
    is_external: bool,
    is_text_subtitle_stream: bool,
    supports_external_stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivery_method: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivery_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
#[allow(clippy::struct_excessive_bools)]
struct EmbyMediaSourceDto {
    protocol: &'static str,
    id: String,
    path: String,
    #[serde(rename = "Type")]
    source_type: &'static str,
    container: String,
    size: i64,
    name: String,
    is_remote: bool,
    is_infinite_stream: bool,
    requires_looping: bool,
    supports_transcoding: bool,
    supports_direct_stream: bool,
    supports_direct_play: bool,
    direct_stream_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_time_ticks: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bitrate: Option<i64>,
    video_type: &'static str,
    formats: Vec<String>,
    requires_opening: bool,
    requires_closing: bool,
    supports_probing: bool,
    read_at_native_framerate: bool,
    ignore_dts: bool,
    ignore_index: bool,
    gen_pts_input: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_audio_stream_index: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_subtitle_stream_index: Option<i32>,
    media_streams: Vec<EmbyMediaStreamDto>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct EmbyItemsResult {
    items: Vec<EmbyBaseItemDto>,
    total_record_count: i64,
    start_index: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct EmbyPlaybackInfoResponse {
    media_sources: Vec<EmbyMediaSourceDto>,
    play_session_id: String,
}

#[derive(Debug, Default)]
struct EmbyItemsQuery {
    parent_id: Option<String>,
    include_item_types: Option<String>,
    search_term: Option<String>,
    sort_by: Option<String>,
    sort_order: Option<String>,
    filters: Option<String>,
    ids: Option<String>,
    is_favorite: Option<String>,
    is_played: Option<String>,
    genres: Option<String>,
    genre_ids: Option<String>,
    person_ids: Option<String>,
    years: Option<String>,
    official_ratings: Vec<String>,
    recursive: Option<bool>,
    wants_media_sources: bool,
    start_index: i64,
    limit: i64,
    limit_is_zero: bool,
}

impl EmbyItemsQuery {
    fn from_map(map: &EmbyQueryMap) -> Self {
        let raw_limit = map.get_i64("limit");
        Self {
            parent_id: map.get("parentid").map(str::to_owned),
            include_item_types: map.get("includeitemtypes").map(str::to_owned),
            search_term: map.get("searchterm").map(str::to_owned),
            sort_by: map.get("sortby").map(str::to_owned),
            sort_order: map.get("sortorder").map(str::to_owned),
            filters: map.get("filters").map(str::to_owned),
            ids: map.get("ids").map(str::to_owned),
            is_favorite: map.get("isfavorite").map(str::to_owned),
            is_played: map.get("isplayed").map(str::to_owned),
            genres: map.get("genres").map(str::to_owned),
            genre_ids: map.get("genreids").map(str::to_owned),
            person_ids: map.get("personids").map(str::to_owned),
            years: map.get("years").map(str::to_owned),
            // Emby joins name lists with `|` only, since names may contain commas.
            official_ratings: map
                .get("officialratings")
                .unwrap_or_default()
                .split('|')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            recursive: map.get_bool("recursive"),
            wants_media_sources: map.has_field("MediaSources") || map.has_field("MediaStreams"),
            start_index: map.get_i64("startindex").unwrap_or(0).max(0),
            limit: raw_limit.map_or(EMBY_NO_LIMIT, |l| l.clamp(1, EMBY_MAX_LIMIT)),
            limit_is_zero: raw_limit == Some(0),
        }
    }
}

const fn default_emby_limit() -> i64 {
    60
}

/// Largest page a client gets when it sends `Limit`.
const EMBY_MAX_LIMIT: i64 = 1000;
/// Without `Limit`, Emby returns everything from `StartIndex` on.
const EMBY_NO_LIMIT: i64 = i64::MAX;

const fn default_emby_resume_limit() -> i64 {
    24
}

#[derive(Debug, Default)]
struct EmbyProgressReport {
    item_id: Option<String>,
    media_source_id: Option<String>,
    position_ticks: i64,
    run_time_ticks: Option<i64>,
    is_paused: Option<bool>,
    event_name: Option<String>,
    play_method: Option<String>,
}

/// One-line summary of a playback report for the diagnostics trace, e.g.
/// `pos=00:12:34/01:30:00 paused event=Pause method=DirectPlay`. A seek shows as a jump between
/// consecutive positions.
fn playback_trace(report: &EmbyProgressReport) -> Extension<PlaybackTrace> {
    let mut out = format!("pos={}", ticks_clock(report.position_ticks));
    if let Some(total) = report.run_time_ticks.filter(|&t| t > 0) {
        out.push('/');
        out.push_str(&ticks_clock(total));
    }
    if report.is_paused == Some(true) {
        out.push_str(" paused");
    }
    for (key, value) in [
        ("event", &report.event_name),
        ("method", &report.play_method),
    ] {
        if let Some(value) = value {
            out.push(' ');
            out.push_str(key);
            out.push('=');
            out.push_str(value);
        }
    }
    Extension(PlaybackTrace(out))
}

fn ticks_clock(ticks: i64) -> String {
    let secs = ticks.max(0) / 10_000_000;
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

/// Lenient parser for `/Sessions/Playing*` payloads: tolerates explicit `null` for `PositionTicks`,
/// camelCase/PascalCase keys, empty bodies, and query-string fallbacks.
fn parse_progress_report(body: &[u8], query: &EmbyQueryMap) -> EmbyProgressReport {
    let mut report = EmbyProgressReport {
        item_id: query.get("itemid").map(str::to_owned),
        media_source_id: query.get("mediasourceid").map(str::to_owned),
        position_ticks: query.get_i64("positionticks").unwrap_or(0),
        run_time_ticks: query.get_i64("runtimeticks"),
        ..Default::default()
    };
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(body) else {
        return report;
    };
    let find_val = |target: &str| {
        map.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(target))
            .map(|(_, v)| v)
    };
    if let Some(s) = find_val("ItemId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        report.item_id = Some(s.to_owned());
    }
    if let Some(s) = find_val("MediaSourceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        report.media_source_id = Some(s.to_owned());
    }
    if let Some(ticks) = find_val("PositionTicks").and_then(Value::as_i64) {
        report.position_ticks = ticks;
    }
    if let Some(ticks) = find_val("RunTimeTicks").and_then(Value::as_i64) {
        report.run_time_ticks = Some(ticks);
    }
    report.is_paused = find_val("IsPaused").and_then(Value::as_bool);
    let text = |key: &str| {
        find_val(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    report.event_name = text("EventName");
    report.play_method = text("PlayMethod");
    report
}

async fn system_info_public(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Json<EmbyPublicSystemInfo> {
    let origin = request_origin(&headers, state.config.port);
    let server_name = crate::routes::system::load_branding(state.db.pool())
        .await
        .emby_server_name;
    Json(EmbyPublicSystemInfo {
        local_address: origin,
        server_name,
        version: EMBY_VERSION,
        product_name: "Emby Server",
        operating_system: "Linux",
        id: server_id_hex(&state),
        startup_wizard_completed: true,
    })
}

async fn system_info(
    State(state): State<AppState>,
    headers: HeaderMap,
    _auth: EmbyAuthUser,
) -> Json<Value> {
    let port = state.config.port;
    let pub_info = system_info_public(State(state), headers).await.0;
    let is_https = pub_info.local_address.starts_with("https://");
    Json(json!({
        "LocalAddress": pub_info.local_address,
        "WanAddress": pub_info.local_address,
        "ServerName": pub_info.server_name,
        "Version": pub_info.version,
        "ProductName": pub_info.product_name,
        "OperatingSystem": pub_info.operating_system,
        "OperatingSystemDisplayName": "Linux",
        "Id": pub_info.id,
        "StartupWizardCompleted": true,
        "CanSelfRestart": false,
        "CanSelfUpdate": false,
        "CanLaunchWebBrowser": false,
        "SupportsLibraryMonitor": true,
        "SupportsAutoRunAtStartup": false,
        "HasPendingRestart": false,
        "HasUpdateAvailable": false,
        "IsShuttingDown": false,
        "SupportsHttps": is_https,
        "HttpServerPortNumber": port,
        "HttpsPortNumber": if is_https { 443 } else { port },
        "WebSocketPortNumber": port,
        "EncoderLocationType": "System",
        "SystemArchitecture": std::env::consts::ARCH,
    }))
}

async fn system_ping() -> &'static str {
    "Emby Server"
}

async fn users_public() -> Json<Vec<EmbyUserDto>> {
    Json(Vec::new())
}

fn build_session_info(
    token_id: Uuid,
    user_id: Uuid,
    username: &str,
    server_id: &str,
    client: &EmbyClientMeta,
) -> Value {
    let now = OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    json!({
        "PlayState": {
            "CanSeek": true,
            "IsPaused": false,
            "IsMuted": false,
            "RepeatMode": "RepeatNone",
        },
        "AdditionalUsers": [],
        "RemoteEndPoint": "",
        "PlayableMediaTypes": ["Video"],
        "Id": token_id.simple().to_string(),
        "UserId": user_id.simple().to_string(),
        "UserName": username,
        "Client": client.client.as_deref().unwrap_or("EmbyCompat"),
        "LastActivityDate": now,
        "DeviceName": client.device.as_deref().unwrap_or("Emby Client"),
        "DeviceId": client.device_id.as_deref().unwrap_or("meridian-emby-device"),
        "ApplicationVersion": client.version.as_deref().unwrap_or("1.0.0"),
        "ServerId": server_id,
        "SupportedCommands": [],
        "IsActive": true,
        "SupportsMediaControl": false,
        "SupportsRemoteControl": false,
        "HasCustomDeviceName": false,
    })
}

async fn authenticate_by_name(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<EmbyAuthResponse>, ApiError> {
    let payload = parse_auth_by_name(&body);
    let username = payload.username.trim();
    if username.is_empty() || payload.pw.is_empty() {
        return Err(ApiError::bad_request(
            "MISSING_CREDENTIALS",
            "请提供 Emby 用户名与密码",
            &request_id,
        ));
    }

    let user = crate::routes::auth::verify_user_credentials(
        &state,
        username,
        payload.pw,
        "当前用户已被管理员停用",
        &request_id,
    )
    .await?;

    let (raw_token, token_hash) =
        generate_session_token().map_err(|err| ApiError::from_auth(&err, &request_id))?;
    let expires_at = OffsetDateTime::now_utc() + Duration::days(EMBY_TOKEN_TTL_DAYS);
    let device_name: Option<String> = headers
        .get("x-emby-authorization")
        .or_else(|| headers.get(header::USER_AGENT))
        .and_then(|v| v.to_str().ok())
        .map(|ua| ua.chars().take(120).collect());

    let scopes = vec!["emby:read".to_owned(), "playback:write".to_owned()];
    let token_id = TokenRepo::create(
        state.db.pool(),
        user.id,
        TokenKind::EmbyClient,
        &token_hash,
        &scopes,
        device_name.as_deref(),
        Some(expires_at),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let role = user
        .parsed_role()
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let cached = CachedSessionUser {
        token_id,
        user_id: user.id,
        username: user.username.clone(),
        role,
        allowed_library_ids: user.allowed_library_ids.clone(),
        max_content_rating: user.max_content_rating.clone(),
        max_concurrent_streams: user.max_concurrent_streams,
        personal_p115_acct_id: user.personal_p115_acct_id,
        playback_account_policy: user.playback_account_policy.clone(),
        can_request: user.can_request,
        expires_at: Some(expires_at),
    };
    state.session_cache.insert(token_hash, cached.clone()).await;
    let l2_key = state.cache.session_key(&token_hash);
    state.cache.set_json(&l2_key, &cached, 60).await;

    let srv_id = server_id_hex(&state);
    let user_dto = build_emby_user_dto(
        &srv_id,
        user.id,
        &user.username,
        role,
        &user.allowed_library_ids,
    );
    let client_meta = extract_client_meta(&headers);
    let session_info = build_session_info(token_id, user.id, &user.username, &srv_id, &client_meta);

    Ok(Json(EmbyAuthResponse {
        session_info,
        user: user_dto,
        access_token: raw_token,
        server_id: srv_id,
    }))
}

async fn get_current_user(State(state): State<AppState>, auth: EmbyAuthUser) -> Json<EmbyUserDto> {
    let srv_id = server_id_hex(&state);
    Json(build_emby_user_dto(
        &srv_id,
        auth.user_id,
        &auth.username,
        auth.role,
        &auth.allowed_library_ids,
    ))
}

async fn list_users(State(state): State<AppState>, auth: EmbyAuthUser) -> Json<Vec<EmbyUserDto>> {
    let srv_id = server_id_hex(&state);
    Json(vec![build_emby_user_dto(
        &srv_id,
        auth.user_id,
        &auth.username,
        auth.role,
        &auth.allowed_library_ids,
    )])
}

async fn get_user_by_id(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(uid): AxumPath<String>,
) -> Result<Json<EmbyUserDto>, ApiError> {
    let parsed_uid = parse_emby_uuid(&uid, &request_id)?;
    if parsed_uid != auth.user_id && auth.role != UserRole::SuperAdmin {
        return Err(ApiError::forbidden("无权查看其他用户资料", &request_id));
    }
    let srv_id = server_id_hex(&state);
    Ok(Json(build_emby_user_dto(
        &srv_id,
        auth.user_id,
        &auth.username,
        auth.role,
        &auth.allowed_library_ids,
    )))
}

/// Maps Meridian's library `media_kind` to a standard Emby `CollectionType`.
/// Mixed libraries omit `CollectionType` (`None`) per Emby/Jellyfin schema (`"mixed"` is invalid).
fn emby_collection_type(media_kind: &str) -> Option<&'static str> {
    match media_kind {
        "movie" => Some("movies"),
        "tv" | "anime" => Some("tvshows"),
        _ => None,
    }
}

fn build_library_collection_dto(
    srv_id: &str,
    lib: LibraryRecord,
    cover_sha: Option<&str>,
    counts: Option<EmbyLibraryCounts>,
) -> EmbyBaseItemDto {
    let simple_id = lib.id.simple().to_string();
    let child_count = counts.and_then(|c| i32::try_from(c.work_count).ok());
    let recursive_item_count = counts.and_then(|c| {
        let total = if c.episode_count > 0 {
            c.work_count.saturating_add(c.episode_count)
        } else {
            c.work_count
        };
        i32::try_from(total).ok()
    });
    EmbyBaseItemDto {
        collection_type: emby_collection_type(&lib.media_kind),
        image_tags: non_empty_tag(cover_sha)
            .map_or_else(|| json!({}), |sha| json!({ "Primary": sha })),
        path: Some(lib.root_path),
        extras: meta::EmbyItemExtras {
            play_access: Some("Full"),
            sort_name: Some(lib.name.clone()),
            etag: Some(simple_id.clone()),
            display_preferences_id: Some(simple_id.clone()),
            child_count,
            recursive_item_count,
            ..Default::default()
        },
        ..EmbyBaseItemDto::new(srv_id, simple_id, lib.name, "CollectionFolder", true)
    }
}

async fn list_visible_library_dtos(
    state: &AppState,
    auth: &EmbyAuthUser,
    request_id: &str,
) -> Result<EmbyItemsResult, ApiError> {
    let pool = state.db.pool();
    let (libs, summaries, counts) = tokio::try_join!(
        StorageAndLibraryRepo::list_libraries(pool),
        meridian_db::PluginMarketRepo::library_summaries(pool),
        PlaybackRepo::emby_library_counts(pool, &auth.allowed_library_ids),
    )
    .map_err(|err| ApiError::from_db(&err, request_id))?;

    let srv_id = server_id_hex(state);
    let covers: HashMap<Uuid, String> = summaries
        .into_iter()
        .filter_map(|l| l.cover_sha256.map(|sha| (l.id, sha)))
        .collect();

    let mut items: Vec<EmbyBaseItemDto> = libs
        .into_iter()
        .filter(|lib| {
            auth.allowed_library_ids.is_empty() || auth.allowed_library_ids.contains(&lib.id)
        })
        .map(|lib| {
            let lib_id = lib.id;
            build_library_collection_dto(
                &srv_id,
                lib,
                covers.get(&lib_id).map(String::as_str),
                counts.get(&lib_id).copied(),
            )
        })
        .collect();
    items.extend(boxsets::view(state, auth, &srv_id, request_id).await?);

    let total = i64::try_from(items.len()).unwrap_or(0);
    Ok(EmbyItemsResult {
        items,
        total_record_count: total,
        start_index: 0,
    })
}

async fn user_views(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(_uid): AxumPath<String>,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    list_visible_library_dtos(&state, &auth, &request_id)
        .await
        .map(Json)
}

async fn user_views_direct(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    list_visible_library_dtos(&state, &auth, &request_id)
        .await
        .map(Json)
}

async fn query_items_global(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    map: EmbyQueryMap,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    let query = EmbyItemsQuery::from_map(&map);
    query_items_inner(&state, &auth, query, &request_id).await
}

async fn query_user_items(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(_uid): AxumPath<String>,
    map: EmbyQueryMap,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    let query = EmbyItemsQuery::from_map(&map);
    query_items_inner(&state, &auth, query, &request_id).await
}

/// Resolves `Ids=a,b,c`; items outside the caller's libraries are skipped instead of failing the batch.
async fn items_by_ids(
    state: &AppState,
    auth: &EmbyAuthUser,
    raw_ids: &str,
    request_id: &str,
) -> EmbyItemsResult {
    let mut items = Vec::new();
    for raw in raw_ids.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let Ok(id) = Uuid::parse_str(raw) else {
            continue;
        };
        if let Ok(Some(dto)) = resolve_any_item_dto(state, auth, id, request_id).await {
            items.push(dto);
        }
    }
    let total = i64::try_from(items.len()).unwrap_or(0);
    EmbyItemsResult {
        items,
        total_record_count: total,
        start_index: 0,
    }
}

/// Lists a series' seasons or a season's episodes when `ParentId` names one; `None` otherwise.
async fn children_of_parent(
    state: &AppState,
    auth: &EmbyAuthUser,
    pid: Uuid,
    query: &EmbyItemsQuery,
    srv_id: &str,
    request_id: &str,
) -> Result<Option<EmbyItemsResult>, ApiError> {
    if let Ok(Some(detail)) = MediaRepo::get_media_item_detail(state.db.pool(), pid).await {
        verify_library_access(
            &auth.allowed_library_ids,
            detail.item.library_id,
            request_id,
        )?;
        if detail.item.media_kind != "movie" && !detail.seasons.is_empty() {
            let season_state =
                PlaybackRepo::list_season_user_stats(state.db.pool(), auth.user_id, detail.item.id)
                    .await
                    .map_err(|err| ApiError::from_db(&err, request_id))?;
            let mut seasons_dto = Vec::with_capacity(detail.seasons.len());
            for s in &detail.seasons {
                let mut dto = build_emby_season_dto(SeasonDtoSpec {
                    server_id: srv_id,
                    series_title: &detail.item.title,
                    season_id: s.id,
                    series_id: detail.item.id,
                    season_number: s.season_number,
                    season_title: s.title.as_deref(),
                    overview: s.overview.as_deref(),
                    poster_path: non_empty_tag(s.poster_path.as_deref())
                        .or_else(|| non_empty_tag(detail.item.poster_path.as_deref())),
                });
                dto.extras.child_count = Some(s.episode_count);
                dto.extras.series_primary_image_tag =
                    non_empty_tag(detail.item.poster_path.as_deref()).map(str::to_owned);
                if let Some(bg) = non_empty_tag(detail.item.backdrop_path.as_deref()) {
                    dto.extras.parent_backdrop_item_id = Some(detail.item.id.simple().to_string());
                    dto.extras.parent_backdrop_image_tags = vec![bg.to_owned()];
                }
                seasons_dto.push(grade_season_dto(
                    dto,
                    season_state
                        .get(&s.id)
                        .unwrap_or(&SeasonUserStats::default()),
                    auth.role == UserRole::SuperAdmin,
                ));
            }
            let total = i64::try_from(seasons_dto.len()).unwrap_or(0);
            let items = slice_emby_page(
                seasons_dto,
                query.start_index,
                query.limit,
                query.limit_is_zero,
            );
            return Ok(Some(EmbyItemsResult {
                items,
                total_record_count: total,
                start_index: query.start_index,
            }));
        }
    }
    if let Ok(Some(season)) = PlaybackRepo::get_season_lookup(state.db.pool(), pid).await {
        verify_library_access(&auth.allowed_library_ids, season.library_id, request_id)?;
        let eps = PlaybackRepo::list_emby_episodes_for_series(
            state.db.pool(),
            auth.user_id,
            season.media_item_id,
            Some(season.season_id),
            None,
        )
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
        let total = i64::try_from(eps.len()).unwrap_or(0);
        let paged = slice_emby_page(eps, query.start_index, query.limit, query.limit_is_zero);
        let mut items: Vec<EmbyBaseItemDto> = paged
            .iter()
            .map(|ep| {
                set_can_delete(
                    build_emby_episode_dto(srv_id, ep),
                    auth.role == UserRole::SuperAdmin,
                )
            })
            .collect();
        if query.wants_media_sources {
            let file_ids: Vec<(usize, Uuid)> = paged
                .iter()
                .enumerate()
                .filter_map(|(idx, ep)| ep.primary_file_id.map(|fid| (idx, fid)))
                .collect();
            attach_batch_media_sources(state, auth, &mut items, &file_ids, request_id).await?;
        }
        return Ok(Some(EmbyItemsResult {
            items,
            total_record_count: total,
            start_index: query.start_index,
        }));
    }
    Ok(None)
}

fn slice_emby_page<T>(items: Vec<T>, start_index: i64, limit: i64, limit_is_zero: bool) -> Vec<T> {
    if limit_is_zero {
        return Vec::new();
    }
    let skip = usize::try_from(start_index.max(0)).unwrap_or(0);
    let take = usize::try_from(limit.max(1)).unwrap_or(usize::MAX);
    items.into_iter().skip(skip).take(take).collect()
}

/// Batch-attaches `MediaSources`, `MediaStreams`, `Path`, and `Container` to a page of item DTOs
/// in three constant queries (zero N+1), used when a client requests `Fields=MediaSources`.
async fn attach_batch_media_sources(
    state: &AppState,
    auth: &EmbyAuthUser,
    dtos: &mut [EmbyBaseItemDto],
    targets: &[(usize, Uuid)],
    request_id: &str,
) -> Result<(), ApiError> {
    if targets.is_empty() {
        return Ok(());
    }
    let file_ids: Vec<Uuid> = targets.iter().map(|&(_, fid)| fid).collect();
    let pool = state.db.pool();
    let (files, streams_by_file, subs) = tokio::try_join!(
        PlaybackRepo::list_playable_files_by_ids(pool, &file_ids),
        PlaybackRepo::list_streams_for_files(pool, &file_ids),
        SubtitleRepo::list_for_files(pool, &file_ids),
    )
    .map_err(|err| ApiError::from_db(&err, request_id))?;

    let mut subs_by_file: HashMap<Uuid, Vec<MediaSubtitleRecord>> = HashMap::new();
    for sub in subs {
        subs_by_file.entry(sub.media_file_id).or_default().push(sub);
    }

    for &(idx, fid) in targets {
        let Some(playable) = files.get(&fid) else {
            continue;
        };
        let streams = streams_by_file.get(&fid).map_or(&[][..], Vec::as_slice);
        let subtitles = subs_by_file.get(&fid).map_or(&[][..], Vec::as_slice);
        let source = build_media_source_dto(playable, streams, subtitles, &auth.raw_token);
        if let Some(dto) = dtos.get_mut(idx) {
            dto.container = Some(source.container.clone());
            dto.path = Some(source.path.clone());
            dto.media_sources = Some(vec![source]);
            attach_media_info(dto);
        }
    }
    Ok(())
}

async fn query_items_inner(
    state: &AppState,
    auth: &EmbyAuthUser,
    query: EmbyItemsQuery,
    request_id: &str,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    if let Some(ids) = query.ids.as_deref().filter(|s| !s.trim().is_empty()) {
        return Ok(Json(items_by_ids(state, auth, ids, request_id).await));
    }
    let filters = EmbyFilters::from_query(&query);
    if filters.resumable {
        return resume_items_inner(
            state,
            auth,
            query.limit,
            None,
            query.wants_media_sources,
            request_id,
        )
        .await;
    }

    let types = EmbyTypeSelection::parse(
        query.include_item_types.as_deref(),
        filters.favorite == Some(true),
    );
    let has_any_filter = query.search_term.is_some()
        || filters.favorite.is_some()
        || filters.played.is_some()
        || query.genres.is_some()
        || query.genre_ids.is_some()
        || query.person_ids.is_some()
        || query.years.is_some()
        || !query.official_ratings.is_empty();

    // Standard Emby root listing: requesting `/Users/{uid}/Items` without `ParentId`, without
    // `Recursive=true`, and without explicit media type/search filters returns the top-level
    // `CollectionFolder` libraries (instead of dumping flat shows/movies). Also triggered when a
    // client explicitly asks for `IncludeItemTypes=CollectionFolder` or `UserView`.
    let wants_folders_only =
        types.collection_folder && !types.movie && !types.series && !types.season && !types.episode;
    let is_root_folder_browse = query.parent_id.is_none()
        && query.recursive != Some(true)
        && query
            .include_item_types
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        && !has_any_filter;
    if wants_folders_only || is_root_folder_browse {
        let mut views = list_visible_library_dtos(state, auth, request_id).await?;
        views.items = slice_emby_page(
            views.items,
            query.start_index,
            query.limit,
            query.limit_is_zero,
        );
        views.start_index = query.start_index;
        return Ok(Json(views));
    }

    let raw_parent = query
        .parent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let parent = raw_parent.and_then(|s| Uuid::parse_str(s).ok());
    let catalog_parent = raw_parent.map(|_| parent.unwrap_or(Uuid::nil()));
    let parent_collection = parent.and_then(meta::collection_tmdb_id);
    if parent_collection == Some(0)
        || (parent_collection.is_none() && types.box_set && !types.movie && !types.series)
    {
        return list_boxsets_page(
            state,
            auth,
            &query,
            filters,
            parent.filter(|_| parent_collection.is_none()),
            request_id,
        )
        .await
        .map(Json);
    }

    if query
        .include_item_types
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
        && parent_collection.is_none()
        && filters.favorite.is_none()
        && filters.played.is_none()
        && let Some(pid) = parent
        && let Some(children) =
            children_of_parent(state, auth, pid, &query, &server_id_hex(state), request_id).await?
    {
        return Ok(Json(children));
    }
    query_catalog(
        state,
        auth,
        &query,
        filters,
        types,
        catalog_parent,
        None,
        request_id,
    )
    .await
    .map(Json)
}

async fn list_boxsets_page(
    state: &AppState,
    auth: &EmbyAuthUser,
    query: &EmbyItemsQuery,
    filters: EmbyFilters,
    library: Option<Uuid>,
    request_id: &str,
) -> Result<EmbyItemsResult, ApiError> {
    if let Some(id) = library {
        verify_library_access(&auth.allowed_library_ids, id, request_id)?;
    }
    let scope = library.map_or_else(|| auth.allowed_library_ids.clone(), |id| vec![id]);
    let mut page = boxsets::list(
        state,
        &scope,
        &server_id_hex(state),
        query.search_term.as_deref(),
        (query.start_index, query.limit),
        request_id,
    )
    .await?;
    if query.limit_is_zero || filters.favorite == Some(true) {
        page.items.clear();
    }
    Ok(page)
}

#[derive(Clone, Copy)]
#[allow(clippy::struct_excessive_bools)] // Clients can request any combination of types.
struct EmbyTypeSelection {
    movie: bool,
    series: bool,
    season: bool,
    episode: bool,
    collection_folder: bool,
    box_set: bool,
}

impl EmbyTypeSelection {
    fn parse(raw: Option<&str>, favorite_feed: bool) -> Self {
        if raw.is_none_or(|s| s.trim().is_empty()) {
            return Self {
                movie: true,
                series: true,
                season: favorite_feed,
                episode: favorite_feed,
                collection_folder: false,
                box_set: false,
            };
        }
        let has = |name| tokens(raw).any(|s| s.eq_ignore_ascii_case(name));
        Self {
            movie: has("Movie") || has("Video"),
            series: has("Series"),
            season: has("Season"),
            episode: has("Episode"),
            collection_folder: has("CollectionFolder") || has("UserView") || has("Folder"),
            box_set: has("BoxSet"),
        }
    }

    const fn work_kind(self) -> Option<&'static str> {
        match (self.movie, self.series) {
            (true, false) => Some("movie"),
            (false, true) => Some("series"),
            _ => None,
        }
    }
}

fn tokens(raw: Option<&str>) -> impl Iterator<Item = &str> {
    raw.unwrap_or_default()
        .split([',', '|'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[derive(Clone, Copy)]
struct EmbyFilters {
    played: Option<bool>,
    favorite: Option<bool>,
    resumable: bool,
}

impl EmbyFilters {
    fn from_query(query: &EmbyItemsQuery) -> Self {
        let has = |name| tokens(query.filters.as_deref()).any(|s| s.eq_ignore_ascii_case(name));
        Self {
            favorite: query
                .is_favorite
                .as_deref()
                .and_then(parse_emby_bool)
                .or_else(|| (has("IsFavorite") || has("IsFavoriteOrLikes")).then_some(true)),
            played: query
                .is_played
                .as_deref()
                .and_then(parse_emby_bool)
                .or_else(|| {
                    if has("IsPlayed") {
                        Some(true)
                    } else if has("IsUnplayed") {
                        Some(false)
                    } else {
                        None
                    }
                }),
            resumable: has("IsResumable"),
        }
    }
}

fn parse_sort_ascending(raw: Option<&str>) -> Option<bool> {
    let lower = raw?.trim().to_ascii_lowercase();
    if lower.starts_with("asc") {
        Some(true)
    } else if lower.starts_with("desc") {
        Some(false)
    } else {
        None
    }
}

fn parse_first_year(raw: Option<&str>) -> Option<i16> {
    tokens(raw).find_map(|tok| tok.parse::<i16>().ok())
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)] // A single page is assembled across the requested types.
async fn query_catalog(
    state: &AppState,
    auth: &EmbyAuthUser,
    query: &EmbyItemsQuery,
    filters: EmbyFilters,
    types: EmbyTypeSelection,
    parent_id: Option<Uuid>,
    force_sort: Option<&str>,
    request_id: &str,
) -> Result<EmbyItemsResult, ApiError> {
    let srv = server_id_hex(state);
    let pool = state.db.pool();
    let can_delete = auth.role == UserRole::SuperAdmin;
    let db_error = |err| ApiError::from_db(&err, request_id);
    let collection = parent_id.and_then(meta::collection_tmdb_id);
    let start_index = query.start_index.max(0);
    let mut offset = start_index;
    let limit = if query.limit_is_zero {
        0
    } else {
        query.limit.max(1)
    };
    let mut total = 0;
    let mut items = Vec::new();
    let mut media_source_targets: Vec<(usize, Uuid)> = Vec::new();
    if types.movie || types.series {
        let genre = ext::resolve_genre_filter(
            state,
            auth,
            query.genres.as_deref(),
            query.genre_ids.as_deref(),
            request_id,
        )
        .await?;
        let (cards, count) = PlaybackRepo::list_cinema_items(
            pool,
            auth.user_id,
            &auth.allowed_library_ids,
            parent_id.filter(|_| collection.is_none()),
            types.work_kind(),
            query.search_term.as_deref(),
            force_sort.unwrap_or_else(|| match query.sort_by.as_deref() {
                // A series opens in release order.
                None if collection.is_some() => "year",
                sort_by => map_emby_sort_by(sort_by),
            }),
            offset,
            limit.max(1),
            CinemaItemFilters {
                favorites_of: (filters.favorite == Some(true)).then_some(auth.user_id),
                played: filters.played,
                genre: genre.as_deref(),
                person_tmdb_id: person_filter(query.person_ids.as_deref()),
                collection_tmdb_id: collection,
                year: parse_first_year(query.years.as_deref()),
                official_ratings: (!query.official_ratings.is_empty())
                    .then_some(query.official_ratings.as_slice()),
                ascending: if force_sort.is_some() {
                    None
                } else {
                    parse_sort_ascending(query.sort_order.as_deref())
                        .or_else(|| collection.map(|_| true))
                },
            },
        )
        .await
        .map_err(db_error)?;
        if limit > 0 {
            for c in &cards {
                let idx = items.len();
                if query.wants_media_sources
                    && c.item.media_kind == "movie"
                    && let Some(fid) = c.primary_file_id
                {
                    media_source_targets.push((idx, fid));
                }
                items.push(set_can_delete(
                    build_emby_item_card_dto(&srv, c),
                    can_delete,
                ));
            }
        }
        total += count;
        offset = offset.saturating_sub(count).max(0);
    }
    let child_filters = EmbyChildFilters {
        parent_id,
        favorite: filters.favorite,
        played: filters.played,
        search_term: query.search_term.as_deref(),
    };
    if types.season {
        let available = limit - i64::try_from(items.len()).unwrap_or(limit);
        let (seasons, count) = PlaybackRepo::list_emby_seasons_filtered(
            pool,
            auth.user_id,
            &auth.allowed_library_ids,
            child_filters,
            offset,
            available.max(1),
        )
        .await
        .map_err(db_error)?;
        if available > 0 {
            items.extend(seasons.iter().map(|(s, season_state)| {
                build_season_lookup_dto(&srv, s, season_state, can_delete)
            }));
        }
        total += count;
        offset = offset.saturating_sub(count).max(0);
    }
    if types.episode {
        let available = limit - i64::try_from(items.len()).unwrap_or(limit);
        let (episodes, count) = PlaybackRepo::list_emby_episodes_filtered(
            pool,
            auth.user_id,
            &auth.allowed_library_ids,
            child_filters,
            offset,
            available.max(1),
        )
        .await
        .map_err(db_error)?;
        if available > 0 {
            for ep in &episodes {
                let idx = items.len();
                if query.wants_media_sources
                    && let Some(fid) = ep.primary_file_id
                {
                    media_source_targets.push((idx, fid));
                }
                items.push(set_can_delete(build_emby_episode_dto(&srv, ep), can_delete));
            }
        }
        total += count;
    }
    if query.wants_media_sources && !media_source_targets.is_empty() {
        attach_batch_media_sources(state, auth, &mut items, &media_source_targets, request_id)
            .await?;
    }
    Ok(EmbyItemsResult {
        items,
        total_record_count: total,
        start_index,
    })
}

async fn latest_items(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(_uid): AxumPath<String>,
    map: EmbyQueryMap,
) -> Result<Json<Vec<EmbyBaseItemDto>>, ApiError> {
    latest_items_inner(&state, &auth, &map, &request_id).await
}

async fn latest_items_direct(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    map: EmbyQueryMap,
) -> Result<Json<Vec<EmbyBaseItemDto>>, ApiError> {
    latest_items_inner(&state, &auth, &map, &request_id).await
}

async fn latest_items_inner(
    state: &AppState,
    auth: &EmbyAuthUser,
    map: &EmbyQueryMap,
    request_id: &str,
) -> Result<Json<Vec<EmbyBaseItemDto>>, ApiError> {
    let mut query = EmbyItemsQuery::from_map(map);
    query.start_index = 0;
    query.limit = query.limit.clamp(1, 50);
    query.limit_is_zero = false;
    let filters = EmbyFilters::from_query(&query);
    let types = EmbyTypeSelection::parse(
        query.include_item_types.as_deref(),
        filters.favorite == Some(true),
    );
    let parent_id = query
        .parent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| Uuid::parse_str(s).unwrap_or(Uuid::nil()));
    let page = query_catalog(
        state,
        auth,
        &query,
        filters,
        types,
        parent_id,
        Some("created"),
        request_id,
    )
    .await?;
    Ok(Json(page.items))
}

async fn resume_items(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(_uid): AxumPath<String>,
    map: EmbyQueryMap,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    let limit = map
        .get_i64("limit")
        .unwrap_or_else(default_emby_resume_limit);
    let parent_id = map.get("parentid").and_then(|s| Uuid::parse_str(s).ok());
    let wants_media_sources = map.has_field("MediaSources") || map.has_field("MediaStreams");
    resume_items_inner(
        &state,
        &auth,
        limit,
        parent_id,
        wants_media_sources,
        &request_id,
    )
    .await
}

async fn resume_items_inner(
    state: &AppState,
    auth: &EmbyAuthUser,
    limit: i64,
    parent_id: Option<Uuid>,
    wants_media_sources: bool,
    request_id: &str,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    let srv_id = server_id_hex(state);
    let list = PlaybackRepo::list_continue_watching(
        state.db.pool(),
        auth.user_id,
        &auth.allowed_library_ids,
        limit,
    )
    .await
    .map_err(|err| ApiError::from_db(&err, request_id))?;

    let can_delete = auth.role == UserRole::SuperAdmin;
    let mut targets = Vec::new();
    let mut items: Vec<EmbyBaseItemDto> = Vec::new();
    for row in list {
        if let Some(pid) = parent_id
            && row.library_id != pid
            && row.media_item_id != pid
        {
            continue;
        }
        if wants_media_sources {
            targets.push((items.len(), row.media_file_id));
        }
        items.push(build_resume_item_dto(&srv_id, row, can_delete));
    }

    if wants_media_sources && !targets.is_empty() {
        attach_batch_media_sources(state, auth, &mut items, &targets, request_id).await?;
    }

    let total = i64::try_from(items.len()).unwrap_or(0);
    Ok(Json(EmbyItemsResult {
        items,
        total_record_count: total,
        start_index: 0,
    }))
}

fn build_resume_item_dto(
    srv_id: &str,
    row: meridian_db::ContinueWatchingItem,
    can_delete: bool,
) -> EmbyBaseItemDto {
    let is_ep = row.episode_id.is_some();
    let id = row.episode_id.unwrap_or(row.media_item_id);
    let dur_ticks = (row.duration_ms > 0).then(|| ms_to_ticks(row.duration_ms));
    let pos_ticks = ms_to_ticks(row.position_ms);
    #[allow(clippy::cast_precision_loss)]
    let pct = if row.duration_ms > 0 {
        Some(((row.position_ms as f64 / row.duration_ms as f64) * 100.0).min(100.0))
    } else {
        None
    };
    let primary_tag = if is_ep {
        non_empty_tag(row.still_path.as_deref())
            .or_else(|| non_empty_tag(row.poster_path.as_deref()))
    } else {
        non_empty_tag(row.poster_path.as_deref())
    };
    let backdrop = non_empty_tag(row.backdrop_path.as_deref()).map(str::to_owned);
    let season_id = row.season_id.map(|s| s.simple().to_string());
    let parent = if is_ep {
        season_id
            .clone()
            .unwrap_or_else(|| row.media_item_id.simple().to_string())
    } else {
        row.library_id.simple().to_string()
    };

    let name = if is_ep {
        row.episode_title
            .clone()
            .unwrap_or_else(|| row.title.clone())
    } else {
        row.title.clone()
    };
    EmbyBaseItemDto {
        media_type: Some("Video"),
        parent_id: Some(parent),
        series_id: is_ep.then(|| row.media_item_id.simple().to_string()),
        series_name: is_ep.then_some(row.title),
        season_id,
        index_number: row.episode_number,
        parent_index_number: row.season_number,
        production_year: row.release_year,
        community_rating: row.rating_tmdb,
        run_time_ticks: dur_ticks,
        image_tags: primary_tag.map_or_else(|| json!({}), |t| json!({ "Primary": t })),
        backdrop_image_tags: backdrop.iter().cloned().collect(),
        user_data: EmbyUserDataDto {
            last_played_date: emby_date_string(Some(row.updated_at)),
            playback_position_ticks: pos_ticks,
            play_count: i32::from(row.is_played),
            is_favorite: row.is_favorite,
            played: row.is_played,
            played_percentage: pct,
            ..EmbyUserDataDto::empty(id.simple().to_string())
        },
        extras: meta::EmbyItemExtras {
            can_delete: Some(can_delete),
            can_download: Some(true),
            play_access: Some("Full"),
            series_primary_image_tag: is_ep
                .then(|| non_empty_tag(row.poster_path.as_deref()).map(str::to_owned))
                .flatten(),
            parent_backdrop_item_id: (is_ep && backdrop.is_some())
                .then(|| row.media_item_id.simple().to_string()),
            parent_backdrop_image_tags: if is_ep {
                backdrop.into_iter().collect()
            } else {
                Vec::new()
            },
            ..Default::default()
        },
        ..EmbyBaseItemDto::new(
            srv_id,
            id.simple().to_string(),
            name,
            if is_ep { "Episode" } else { "Movie" },
            false,
        )
    }
}

async fn delete_emby_item(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    let client = extract_client_meta(&headers);
    delete_emby_targets(&state, &auth, &client, &id, &request_id).await
}

async fn delete_emby_items_batch(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    headers: HeaderMap,
    map: EmbyQueryMap,
) -> Result<StatusCode, ApiError> {
    let ids = map.get("ids").unwrap_or_default();
    let client = extract_client_meta(&headers);
    delete_emby_targets(&state, &auth, &client, ids, &request_id).await
}

fn covered_by_scope(
    scope: MediaDeleteScope,
    other: MediaDeleteScope,
    season: Option<Uuid>,
    episode: Option<Uuid>,
) -> bool {
    if scope == other || scope.media_item_id() != other.media_item_id() {
        return false;
    }
    match other {
        MediaDeleteScope::Item { .. } => true,
        MediaDeleteScope::Season { season_id, .. } => season == Some(season_id),
        MediaDeleteScope::Episode { episode_id, .. } => episode == Some(episode_id),
        MediaDeleteScope::File { .. } => false,
    }
}

async fn delete_emby_targets(
    state: &AppState,
    auth: &EmbyAuthUser,
    client: &EmbyClientMeta,
    raw: &str,
    request_id: &str,
) -> Result<StatusCode, ApiError> {
    if auth.role != UserRole::SuperAdmin {
        return Err(ApiError::forbidden("只有超级管理员能删除媒体", request_id));
    }
    let count = raw.split(',').count();
    if raw.trim().is_empty() || count > 50 {
        return Err(ApiError::bad_request(
            "INVALID_DELETE_BATCH",
            "请选择 1–50 个媒体条目",
            request_id,
        ));
    }
    let mut ids = Vec::with_capacity(count);
    for id in raw.split(',') {
        let id = parse_emby_uuid(id, request_id)?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let pool = state.db.pool();
    let db_error = |err| ApiError::from_db(&err, request_id);
    let mut scopes = Vec::new();
    for id in ids {
        if meta::person_tmdb_id(id).is_some()
            || StorageAndLibraryRepo::get_library(pool, id)
                .await
                .map_err(db_error)?
                .is_some()
        {
            return Err(ApiError::forbidden("不能删除媒体库或演职员", request_id));
        }
        scopes.push(emby_user_scope(state, auth, id, request_id).await?);
    }
    let mut targets = Vec::new();
    for scope in scopes.iter().copied() {
        let episode = match scope {
            MediaDeleteScope::File { file_id, .. } => MediaRepo::get_media_file(pool, file_id)
                .await
                .map_err(db_error)?
                .and_then(|f| f.episode_id),
            _ => None,
        };
        let season = match scope {
            MediaDeleteScope::Episode { episode_id, .. } => Some(episode_id),
            _ => episode,
        };
        let season = if let Some(id) = season {
            PlaybackRepo::get_emby_episode_lookup(pool, auth.user_id, id)
                .await
                .map_err(db_error)?
                .map(|e| e.season_id)
        } else {
            None
        };
        if !scopes
            .iter()
            .copied()
            .any(|other| covered_by_scope(scope, other, season, episode))
        {
            targets.push(scope);
        }
    }
    for scope in targets {
        let label = MediaRepo::delete_scope_label(pool, &scope)
            .await
            .ok()
            .flatten();
        let started = OffsetDateTime::now_utc();
        let result = state.media_pipeline.delete_for_user(&scope).await;
        record_media_delete(state, auth, client, scope, label, started, &result).await;
        result.map_err(|err| ApiError::from_media(&err, request_id))?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Leaves a finished task record of a delete from a client, so it can be looked up later. A
/// failure to write it is only logged: the delete itself has already happened.
async fn record_media_delete(
    state: &AppState,
    auth: &EmbyAuthUser,
    client: &EmbyClientMeta,
    scope: MediaDeleteScope,
    label: Option<String>,
    started: OffsetDateTime,
    result: &Result<MediaDeleteReport, MediaError>,
) {
    let kind = match scope {
        MediaDeleteScope::Item { .. } => "item",
        MediaDeleteScope::Season { .. } => "season",
        MediaDeleteScope::Episode { .. } => "episode",
        MediaDeleteScope::File { .. } => "file",
    };
    let name = label.unwrap_or_else(|| "已不在媒体库中的条目".to_owned());
    let payload = json!({ "label": format!("删除 {name}"), "scope": kind });
    let mut summary = json!({
        "user": auth.username,
        "client": client.client,
        "device": client.device,
    });
    if let (Ok(report), Some(map)) = (result, summary.as_object_mut()) {
        map.extend([
            ("cloud_files".to_owned(), json!(report.cloud_files)),
            (
                "cloud_directories".to_owned(),
                json!(report.cloud_directories),
            ),
            ("local_files".to_owned(), json!(report.local_files)),
            ("image_files".to_owned(), json!(report.image_files)),
            ("organize_logs".to_owned(), json!(report.organize_logs)),
        ]);
    }
    let error = result.as_ref().err().map(ToString::to_string);
    match OutboxRepo::record_finished(
        state.db.pool(),
        TOPIC_MEDIA_DELETE,
        &payload,
        &summary,
        error.as_deref(),
        started,
    )
    .await
    {
        Ok(job) => {
            crate::outbox_worker::publish_job_event(state, &job);
            crate::outbox_worker::publish_queue_stats(state).await;
        }
        Err(err) => tracing::warn!(error = %err, %name, "failed to record a media delete"),
    }
}

async fn get_user_item_detail(
    state: State<AppState>,
    request_id: RequestId,
    auth: EmbyAuthUser,
    connection: crate::viewer_network::Connection,
    headers: HeaderMap,
    AxumPath((_uid, raw_id)): AxumPath<(String, String)>,
) -> Result<Json<EmbyBaseItemDto>, ApiError> {
    get_item_detail(
        state,
        request_id,
        auth,
        connection,
        headers,
        AxumPath(raw_id),
    )
    .await
}

/// `GET /Items/{id}` — the same item detail for clients that pass the user as a query parameter.
async fn get_item_detail(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    connection: crate::viewer_network::Connection,
    headers: HeaderMap,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<EmbyBaseItemDto>, ApiError> {
    let target_id = parse_emby_uuid(&raw_id, &request_id)?;
    let dto = resolve_any_item_dto(&state, &auth, target_id, &request_id)
        .await?
        .ok_or_else(|| ApiError::not_found("未找到指定的 Emby 媒体条目", &request_id))?;
    warm_for_detail(&state, &auth, &dto, &headers, &connection);
    Ok(Json(dto))
}

/// Gets what an item page would play ready, as far as no copy has to be borrowed: clients
/// syncing their library open every page.
fn warm_for_detail(
    state: &AppState,
    auth: &EmbyAuthUser,
    dto: &EmbyBaseItemDto,
    headers: &HeaderMap,
    connection: &crate::viewer_network::Connection,
) {
    let (best_file, is_series) = match dto.item_type {
        "Movie" | "Episode" => (
            dto.media_sources
                .as_ref()
                .and_then(|sources| sources.first())
                .and_then(|source| Uuid::try_parse(&source.id).ok()),
            false,
        ),
        "Series" => (None, true),
        _ => return,
    };
    let Ok(item_id) = Uuid::try_parse(&dto.id) else {
        return;
    };
    let asking = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    crate::playback_warm::warm_item(
        state,
        crate::playback_warm::Viewer {
            user_id: auth.user_id,
            personal_account_id: auth.personal_p115_acct_id,
            policy: auth.playback_account_policy.clone(),
        },
        auth.allowed_library_ids.clone(),
        item_id,
        best_file,
        is_series,
        crate::playback_warm::player_user_agent(auth.user_id, connection.client_ip(), asking),
        false,
    );
}

/// Resolves a work, season, episode, library, or person id into its Emby item DTO.
async fn resolve_any_item_dto(
    state: &AppState,
    auth: &EmbyAuthUser,
    target_id: Uuid,
    request_id: &str,
) -> Result<Option<EmbyBaseItemDto>, ApiError> {
    let srv_id = server_id_hex(state);

    if let Some(dto) = resolve_emby_work_detail(state, auth, target_id, &srv_id, request_id).await?
    {
        return Ok(Some(dto));
    }

    if let Some(season) = PlaybackRepo::get_season_lookup(state.db.pool(), target_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
    {
        verify_library_access(&auth.allowed_library_ids, season.library_id, request_id)?;
        let season_state = PlaybackRepo::list_season_user_stats(
            state.db.pool(),
            auth.user_id,
            season.media_item_id,
        )
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
        return Ok(Some(build_season_lookup_dto(
            &srv_id,
            &season,
            season_state
                .get(&season.season_id)
                .unwrap_or(&SeasonUserStats::default()),
            auth.role == UserRole::SuperAdmin,
        )));
    }

    if let Some(ep) =
        PlaybackRepo::get_emby_episode_lookup(state.db.pool(), auth.user_id, target_id)
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))?
    {
        verify_library_access(&auth.allowed_library_ids, ep.library_id, request_id)?;
        let mut dto = set_can_delete(
            build_emby_episode_dto(&srv_id, &ep),
            auth.role == UserRole::SuperAdmin,
        );
        if let Some(fid) = ep.primary_file_id {
            dto.chapters = emby_skip_chapters(state, fid, None, request_id).await?;
        }
        if let Some(fid) = ep.primary_file_id
            && let Some(playable) = PlaybackRepo::get_playable_file(state.db.pool(), fid)
                .await
                .map_err(|err| ApiError::from_db(&err, request_id))?
        {
            let streams = PlaybackRepo::list_streams_for_file(state.db.pool(), fid)
                .await
                .map_err(|err| ApiError::from_db(&err, request_id))?;
            let subtitles = SubtitleRepo::list_for_file(state.db.pool(), fid)
                .await
                .map_err(|err| ApiError::from_db(&err, request_id))?;
            let source = build_media_source_dto(&playable, &streams, &subtitles, &auth.raw_token);
            dto.container = Some(source.container.clone());
            dto.path = Some(source.path.clone());
            dto.media_sources = Some(vec![source]);
            attach_media_info(&mut dto);
        }
        return Ok(Some(dto));
    }

    if let Some(lib) = StorageAndLibraryRepo::get_library(state.db.pool(), target_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
    {
        verify_library_access(&auth.allowed_library_ids, lib.id, request_id)?;
        let counts = PlaybackRepo::emby_library_counts(state.db.pool(), &[lib.id])
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))?;
        let cover = meridian_db::PluginMarketRepo::library_cover(state.db.pool(), lib.id)
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))?
            .map(|(sha, _)| sha);
        let lib_id = lib.id;
        return Ok(Some(build_library_collection_dto(
            &srv_id,
            lib,
            cover.as_deref(),
            counts.get(&lib_id).copied(),
        )));
    }

    if let Some(tmdb_id) = meta::collection_tmdb_id(target_id) {
        return boxsets::item(state, auth, &srv_id, tmdb_id, request_id).await;
    }

    if let Some(tmdb_person_id) = meta::person_tmdb_id(target_id)
        && let Some(person) = PlaybackRepo::find_credited_person(
            state.db.pool(),
            &auth.allowed_library_ids,
            tmdb_person_id,
        )
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
    {
        let image_sha = person_image_sha(state, &person, request_id).await?;
        return Ok(Some(meta::person_item_dto(
            &srv_id, target_id, person, image_sha,
        )));
    }

    Ok(None)
}

/// Copies the primary media source's streams, size, and video dimensions to the item, where clients read media info.
fn attach_media_info(dto: &mut EmbyBaseItemDto) {
    let Some(source) = dto.media_sources.as_ref().and_then(|v| v.first()) else {
        return;
    };
    let video = source
        .media_streams
        .iter()
        .find(|s| s.stream_type == "Video");
    dto.extras.width = video.and_then(|v| v.width);
    dto.extras.height = video.and_then(|v| v.height);
    dto.extras.size = (source.size > 0).then_some(source.size);
    dto.extras.media_streams = Some(source.media_streams.clone());
}

/// Cached avatar sha for a credited person, if their profile image was downloaded.
async fn person_image_sha(
    state: &AppState,
    person: &meridian_db::CreditedPerson,
    request_id: &str,
) -> Result<Option<String>, ApiError> {
    let Some(path) = person.profile_path.clone() else {
        return Ok(None);
    };
    let map =
        PlaybackRepo::resolve_image_sha_map_for_paths(state.db.pool(), std::slice::from_ref(&path))
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))?;
    Ok(map.get(&path).cloned())
}

async fn resolve_emby_work_detail(
    state: &AppState,
    auth: &EmbyAuthUser,
    target_id: Uuid,
    srv_id: &str,
    request_id: &str,
) -> Result<Option<EmbyBaseItemDto>, ApiError> {
    let Some(detail) = MediaRepo::get_media_item_detail(state.db.pool(), target_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
    else {
        return Ok(None);
    };

    verify_library_access(
        &auth.allowed_library_ids,
        detail.item.library_id,
        request_id,
    )?;
    let prog_map =
        PlaybackRepo::list_progress_for_item(state.db.pool(), auth.user_id, detail.item.id)
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))?;

    let primary_file = detail.files.iter().max_by_key(|f| f.washing_score);
    let primary_prog = primary_file.and_then(|f| prog_map.get(&f.id));
    let mut media_sources = None;
    if let Some(pf) = primary_file
        && detail.item.media_kind == "movie"
        && let Some(playable) = PlaybackRepo::get_playable_file(state.db.pool(), pf.id)
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))?
    {
        let streams = detail
            .streams_by_file
            .get(&pf.id)
            .cloned()
            .unwrap_or_default();
        let subtitles = SubtitleRepo::list_for_file(state.db.pool(), pf.id)
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))?;
        media_sources = Some(vec![build_media_source_dto(
            &playable,
            &streams,
            &subtitles,
            &auth.raw_token,
        )]);
    }

    let genres = extract_genres(&detail.item.metadata_json);
    let season_count = i32::try_from(detail.seasons.len()).ok();
    let is_movie = detail.item.media_kind == "movie";
    let dur_ms = primary_file.and_then(|f| f.duration_ms);
    let pos_ms = primary_prog.map_or(0, |p| p.position_ms);
    let (_, unplayed_episode_count, is_played) =
        PlaybackRepo::get_item_play_stats(state.db.pool(), auth.user_id, target_id)
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))?;
    let is_favorite = PlaybackRepo::is_favorite(state.db.pool(), auth.user_id, detail.item.id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    let card = CinemaItemCard {
        item: detail.item,
        library_name: String::new(),
        file_count: i64::try_from(detail.files.len()).unwrap_or(0),
        episode_count_indexed: i64::try_from(detail.episodes.len()).unwrap_or(0),
        primary_file_id: primary_file.map(|f| f.id),
        primary_duration_ms: dur_ms,
        best_spec_tags: primary_file.map_or_else(|| json!({}), |f| f.spec_tags.clone()),
        probe_status: primary_file.map(|f| f.probe_status.clone()),
        resume_file_id: primary_file.map(|f| f.id),
        resume_position_ms: pos_ms,
        resume_duration_ms: dur_ms.unwrap_or(0),
        is_played,
        is_favorite,
        unplayed_episode_count,
        poster_thumbhash: None,
        backdrop_thumbhash: None,
    };
    let mut dto = set_can_delete(
        build_emby_item_card_dto(srv_id, &card),
        auth.role == UserRole::SuperAdmin,
    );
    if !is_movie {
        dto.extras.child_count = season_count;
    }
    dto.user_data.last_played_date = emby_date_string(
        prog_map
            .values()
            .filter(|p| p.is_played)
            .map(|p| p.updated_at)
            .max(),
    );
    dto.genres = genres;
    if let Some(first) = media_sources.as_ref().and_then(|s| s.first()) {
        dto.container = Some(first.container.clone());
        dto.path = Some(first.path.clone());
    }
    dto.media_sources = media_sources;
    attach_media_info(&mut dto);
    dto.extras.people = meta::work_people(state.db.pool(), &card.item.metadata_json)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    if is_movie && let Some(pf) = primary_file {
        dto.chapters = emby_skip_chapters(state, pf.id, pf.duration_ms, request_id).await?;
    }
    Ok(Some(dto))
}

/// Skip intro / credits markers as Emby chapters (`None` when no rule or chapter applies).
async fn emby_skip_chapters(
    state: &AppState,
    media_file_id: Uuid,
    duration_ms: Option<i64>,
    request_id: &str,
) -> Result<Option<Vec<EmbyChapterDto>>, ApiError> {
    let Some(markers) = crate::skip::markers_for_file(state.db.pool(), media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
    else {
        return Ok(None);
    };
    Ok(Some(skip_chapters_from_markers(&markers, duration_ms)).filter(|c| !c.is_empty()))
}

fn skip_chapters_from_markers(
    markers: &meridian_media::skip::SkipMarkers,
    duration_ms: Option<i64>,
) -> Vec<EmbyChapterDto> {
    let mut chapters = Vec::new();
    if let (Some(start), Some(end)) = (markers.intro_start_ms, markers.intro_end_ms) {
        chapters.push(("片头", "IntroStart", start));
        chapters.push(("正片", "IntroEnd", end));
    }
    let credits = markers.credits_start_ms.or_else(|| {
        duration_ms
            .filter(|&d| d > 0)
            .zip(markers.credits_from_end_ms)
            .map(|(d, len)| d - len)
    });
    if let Some(start) = credits.filter(|&s| s > 0) {
        chapters.push(("片尾", "CreditsStart", start));
    }
    chapters
        .into_iter()
        .enumerate()
        .map(|(idx, (name, marker_type, ms))| EmbyChapterDto {
            start_position_ticks: ms_to_ticks(ms),
            name,
            marker_type,
            chapter_index: i32::try_from(idx).unwrap_or(0),
        })
        .collect()
}

async fn shows_next_up(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    map: EmbyQueryMap,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    let srv_id = server_id_hex(&state);
    let series_filter = map.get("seriesid").and_then(|s| Uuid::parse_str(s).ok());
    let parent_filter = map.get("parentid").and_then(|s| Uuid::parse_str(s).ok());
    let raw_limit = map.get_i64("limit");
    if raw_limit == Some(0) {
        return Ok(Json(EmbyItemsResult {
            items: Vec::new(),
            total_record_count: 0,
            start_index: 0,
        }));
    }
    let limit = raw_limit.unwrap_or_else(default_emby_resume_limit).max(1);
    let wants_media_sources = map.has_field("MediaSources") || map.has_field("MediaStreams");
    let next_list = if let Some(sid) = series_filter {
        PlaybackRepo::next_up_for_series(
            state.db.pool(),
            auth.user_id,
            &auth.allowed_library_ids,
            sid,
        )
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .into_iter()
        .collect()
    } else {
        let fetch_limit = if parent_filter.is_some() { 50 } else { limit };
        PlaybackRepo::list_next_up(
            state.db.pool(),
            auth.user_id,
            &auth.allowed_library_ids,
            fetch_limit,
        )
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
    };

    let can_delete = auth.role == UserRole::SuperAdmin;
    let max_items = usize::try_from(limit).unwrap_or(24);
    let mut targets = Vec::new();
    let mut items: Vec<EmbyBaseItemDto> = Vec::new();
    for n in next_list {
        if let Some(sid) = series_filter
            && sid != n.media_item_id
        {
            continue;
        }
        if let Some(pid) = parent_filter
            && pid != n.library_id
            && pid != n.media_item_id
        {
            continue;
        }
        if wants_media_sources {
            targets.push((items.len(), n.media_file_id));
        }
        items.push(build_next_up_item_dto(&srv_id, n, can_delete));
        if items.len() >= max_items {
            break;
        }
    }

    if wants_media_sources && !targets.is_empty() {
        attach_batch_media_sources(&state, &auth, &mut items, &targets, &request_id).await?;
    }

    let total = i64::try_from(items.len()).unwrap_or(0);
    Ok(Json(EmbyItemsResult {
        items,
        total_record_count: total,
        start_index: 0,
    }))
}

fn build_next_up_item_dto(
    srv_id: &str,
    n: meridian_db::NextUpEpisodeItem,
    can_delete: bool,
) -> EmbyBaseItemDto {
    let dur_ms = n
        .duration_ms
        .or_else(|| n.runtime_sec.map(|s| i64::from(s) * 1000));
    let primary_tag =
        non_empty_tag(n.still_path.as_deref()).or_else(|| non_empty_tag(n.poster_path.as_deref()));
    let backdrop = non_empty_tag(n.backdrop_path.as_deref()).map(str::to_owned);
    let ep_id = n.episode_id.simple().to_string();
    let name = n
        .episode_title
        .unwrap_or_else(|| format!("第 {} 集", n.episode_number));
    EmbyBaseItemDto {
        media_type: Some("Video"),
        parent_id: Some(n.season_id.simple().to_string()),
        series_id: Some(n.media_item_id.simple().to_string()),
        series_name: Some(n.series_title),
        season_id: Some(n.season_id.simple().to_string()),
        index_number: Some(n.episode_number),
        parent_index_number: Some(n.season_number),
        overview: n.overview,
        run_time_ticks: dur_ms.filter(|&d| d > 0).map(ms_to_ticks),
        image_tags: primary_tag.map_or_else(|| json!({}), |t| json!({ "Primary": t })),
        backdrop_image_tags: backdrop.iter().cloned().collect(),
        user_data: EmbyUserDataDto {
            is_favorite: n.is_favorite,
            ..EmbyUserDataDto::empty(ep_id.clone())
        },
        extras: meta::EmbyItemExtras {
            can_delete: Some(can_delete),
            can_download: Some(true),
            play_access: Some("Full"),
            series_primary_image_tag: non_empty_tag(n.poster_path.as_deref()).map(str::to_owned),
            season_name: Some(format_season_name(n.season_number)),
            parent_backdrop_item_id: backdrop
                .as_ref()
                .map(|_| n.media_item_id.simple().to_string()),
            parent_backdrop_image_tags: backdrop.into_iter().collect(),
            ..Default::default()
        },
        ..EmbyBaseItemDto::new(srv_id, ep_id, name, "Episode", false)
    }
}

async fn shows_seasons(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
    map: EmbyQueryMap,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    let series_id = parse_emby_uuid(&raw_id, &request_id)?;
    let srv_id = server_id_hex(&state);
    let wants_chapters = map.has_field("Chapters");

    let detail = MediaRepo::get_media_item_detail(state.db.pool(), series_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到剧集条目", &request_id))?;

    verify_library_access(
        &auth.allowed_library_ids,
        detail.item.library_id,
        &request_id,
    )?;

    let season_state =
        PlaybackRepo::list_season_user_stats(state.db.pool(), auth.user_id, series_id)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let series_poster = non_empty_tag(detail.item.poster_path.as_deref()).map(str::to_owned);
    let series_backdrop = non_empty_tag(detail.item.backdrop_path.as_deref()).map(str::to_owned);
    let items: Vec<EmbyBaseItemDto> = detail
        .seasons
        .iter()
        .map(|s| {
            let mut dto = build_emby_season_dto(SeasonDtoSpec {
                server_id: &srv_id,
                series_title: &detail.item.title,
                season_id: s.id,
                series_id: detail.item.id,
                season_number: s.season_number,
                season_title: s.title.as_deref(),
                overview: s.overview.as_deref(),
                poster_path: non_empty_tag(s.poster_path.as_deref())
                    .or_else(|| non_empty_tag(detail.item.poster_path.as_deref())),
            });
            dto.extras.child_count = Some(s.episode_count);
            dto.extras
                .series_primary_image_tag
                .clone_from(&series_poster);
            if let Some(bg) = &series_backdrop {
                dto.extras.parent_backdrop_item_id = Some(detail.item.id.simple().to_string());
                dto.extras.parent_backdrop_image_tags = vec![bg.clone()];
            }
            let mut graded = grade_season_dto(
                dto,
                season_state
                    .get(&s.id)
                    .unwrap_or(&SeasonUserStats::default()),
                auth.role == UserRole::SuperAdmin,
            );
            if wants_chapters {
                graded.chapters = Some(Vec::new());
            }
            graded
        })
        .collect();

    let total = i64::try_from(items.len()).unwrap_or(0);
    let start_index = map.get_i64("startindex").unwrap_or(0).max(0);
    let raw_limit = map.get_i64("limit");
    let limit = raw_limit.map_or(EMBY_NO_LIMIT, |l| l.clamp(1, EMBY_MAX_LIMIT));
    Ok(Json(EmbyItemsResult {
        items: slice_emby_page(items, start_index, limit, raw_limit == Some(0)),
        total_record_count: total,
        start_index,
    }))
}

async fn shows_episodes(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
    map: EmbyQueryMap,
) -> Result<Json<EmbyItemsResult>, ApiError> {
    let series_id = parse_emby_uuid(&raw_id, &request_id)?;
    let srv_id = server_id_hex(&state);

    let detail = MediaRepo::get_media_item_detail(state.db.pool(), series_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到剧集条目", &request_id))?;

    verify_library_access(
        &auth.allowed_library_ids,
        detail.item.library_id,
        &request_id,
    )?;

    let season_uuid = map.get("seasonid").and_then(|s| Uuid::parse_str(s).ok());
    let season_num = map.get_i32("season");
    let is_missing = map.get_bool("ismissing");
    let start_index = map.get_i64("startindex").unwrap_or(0).max(0);
    let raw_limit = map.get_i64("limit");
    let limit_is_zero = raw_limit == Some(0);
    let wants_media_sources = map.has_field("MediaSources") || map.has_field("MediaStreams");
    let wants_chapters = map.has_field("Chapters");

    let mut eps = PlaybackRepo::list_emby_episodes_for_series(
        state.db.pool(),
        auth.user_id,
        series_id,
        season_uuid,
        season_num,
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    if let Some(want_missing) = is_missing {
        eps.retain(|ep| ep.primary_file_id.is_none() == want_missing);
    }

    let total = i64::try_from(eps.len()).unwrap_or(0);
    let limit = raw_limit.map_or(EMBY_NO_LIMIT, |l| l.clamp(1, EMBY_MAX_LIMIT));
    let paged = slice_emby_page(eps, start_index, limit, limit_is_zero);

    let mut items: Vec<EmbyBaseItemDto> = paged
        .iter()
        .map(|ep| {
            set_can_delete(
                build_emby_episode_dto(&srv_id, ep),
                auth.role == UserRole::SuperAdmin,
            )
        })
        .collect();

    if wants_media_sources {
        let targets: Vec<(usize, Uuid)> = paged
            .iter()
            .enumerate()
            .filter_map(|(idx, ep)| ep.primary_file_id.map(|fid| (idx, fid)))
            .collect();
        attach_batch_media_sources(&state, &auth, &mut items, &targets, &request_id).await?;
    }
    if wants_chapters {
        for item in &mut items {
            if item.chapters.is_none() {
                item.chapters = Some(Vec::new());
            }
        }
    }

    Ok(Json(EmbyItemsResult {
        items,
        total_record_count: total,
        start_index,
    }))
}

async fn user_playback_info(
    state: State<AppState>,
    request_id: RequestId,
    auth: EmbyAuthUser,
    AxumPath((_uid, raw_id)): AxumPath<(String, String)>,
) -> Result<Json<EmbyPlaybackInfoResponse>, ApiError> {
    playback_info(state, request_id, auth, AxumPath(raw_id)).await
}

async fn playback_info(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<EmbyPlaybackInfoResponse>, ApiError> {
    let target_id = parse_emby_uuid(&raw_id, &request_id)?;
    let files = collect_playable_files_for_emby_target(&state, target_id, &request_id).await?;
    if let Some(first) = files.first() {
        verify_library_access(&auth.allowed_library_ids, first.library_id, &request_id)?;
    } else {
        return Err(ApiError::not_found(
            "该条目下暂无可播放视频文件",
            &request_id,
        ));
    }

    let file_ids: Vec<Uuid> = files.iter().map(|f| f.media_file_id).collect();
    let pool = state.db.pool();
    let (streams_by_file, subs) = tokio::try_join!(
        PlaybackRepo::list_streams_for_files(pool, &file_ids),
        SubtitleRepo::list_for_files(pool, &file_ids),
    )
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let mut subs_by_file: HashMap<Uuid, Vec<MediaSubtitleRecord>> = HashMap::new();
    for sub in subs {
        subs_by_file.entry(sub.media_file_id).or_default().push(sub);
    }

    let sources: Vec<EmbyMediaSourceDto> = files
        .iter()
        .map(|file| {
            let streams = streams_by_file
                .get(&file.media_file_id)
                .map_or(&[][..], Vec::as_slice);
            let subtitles = subs_by_file
                .get(&file.media_file_id)
                .map_or(&[][..], Vec::as_slice);
            build_media_source_dto(file, streams, subtitles, &auth.raw_token)
        })
        .collect();

    Ok(Json(EmbyPlaybackInfoResponse {
        media_sources: sources,
        play_session_id: Uuid::now_v7().simple().to_string(),
    }))
}

async fn collect_playable_files_for_emby_target(
    state: &AppState,
    target_id: Uuid,
    request_id: &str,
) -> Result<Vec<PlayableFileInfo>, ApiError> {
    if let Some(direct) = PlaybackRepo::get_playable_file(state.db.pool(), target_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
    {
        return Ok(vec![direct]);
    }
    if let Some(detail) = MediaRepo::get_media_item_detail(state.db.pool(), target_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
    {
        let mut sorted_files: Vec<MediaFileRecord> = detail.files;
        sorted_files.sort_by_key(|f| std::cmp::Reverse(f.washing_score));
        let ids: Vec<Uuid> = sorted_files.iter().map(|f| f.id).collect();
        let mut by_id = PlaybackRepo::list_playable_files_by_ids(state.db.pool(), &ids)
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))?;
        return Ok(ids.into_iter().filter_map(|id| by_id.remove(&id)).collect());
    }
    if let Some(ep_file) = PlaybackRepo::resolve_playable_file_by_any_id(state.db.pool(), target_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
    {
        return Ok(vec![ep_file]);
    }
    Ok(Vec::new())
}

#[allow(clippy::too_many_arguments)]
async fn stream_video(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    method: Method,
    connection: crate::viewer_network::Connection,
    headers: HeaderMap,
    AxumPath((raw_id, stream_seg)): AxumPath<(String, String)>,
    map: EmbyQueryMap,
) -> Result<Response, ApiError> {
    let seg_lower = stream_seg.to_ascii_lowercase();
    if seg_lower != "stream"
        && !seg_lower.starts_with("stream.")
        && seg_lower != "original"
        && !seg_lower.starts_with("original.")
    {
        return Err(ApiError::not_found("不支持的视频流端点", &request_id));
    }

    let lookup_id = map
        .get("mediasourceid")
        .and_then(|s| Uuid::parse_str(s).ok())
        .unwrap_or(parse_emby_uuid(&raw_id, &request_id)?);

    deliver_emby_file(
        &state,
        &auth,
        lookup_id,
        method,
        &headers,
        connection.client_ip(),
        &request_id,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn download_item(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    method: Method,
    connection: crate::viewer_network::Connection,
    headers: HeaderMap,
    AxumPath(raw_id): AxumPath<String>,
    map: EmbyQueryMap,
) -> Result<Response, ApiError> {
    let lookup_id = map
        .get("mediasourceid")
        .and_then(|s| Uuid::parse_str(s).ok())
        .unwrap_or(parse_emby_uuid(&raw_id, &request_id)?);

    deliver_emby_file(
        &state,
        &auth,
        lookup_id,
        method,
        &headers,
        connection.client_ip(),
        &request_id,
    )
    .await
}

async fn deliver_emby_file(
    state: &AppState,
    auth: &EmbyAuthUser,
    lookup_id: Uuid,
    method: Method,
    headers: &HeaderMap,
    viewer_ip: Option<std::net::IpAddr>,
    request_id: &str,
) -> Result<Response, ApiError> {
    let file = PlaybackRepo::resolve_playable_file_by_any_id(state.db.pool(), lookup_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
        .ok_or_else(|| ApiError::not_found("未找到可播放视频文件", request_id))?;

    verify_library_access(&auth.allowed_library_ids, file.library_id, request_id)?;
    let pref = PlaybackAccountPref {
        user_id: auth.user_id,
        account_id: auth.personal_p115_acct_id,
        policy: &auth.playback_account_policy,
    };
    deliver_playable_file(
        state,
        &file,
        Some(pref),
        headers,
        viewer_ip,
        method == Method::HEAD,
        false,
        request_id,
    )
    .await
}

async fn serve_entity_image_indexed(
    state: State<AppState>,
    request_id: RequestId,
    AxumPath((raw_id, image_type, _index)): AxumPath<(String, String, String)>,
    map: EmbyQueryMap,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    serve_entity_image(
        state,
        request_id,
        AxumPath((raw_id, image_type)),
        map,
        headers,
    )
    .await
}

async fn serve_entity_image(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AxumPath((raw_id, image_type)): AxumPath<(String, String)>,
    map: EmbyQueryMap,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let max_width = map
        .get_u32("maxwidth")
        .or_else(|| map.get_u32("width"))
        .or_else(|| map.get_u32("fillwidth"));
    serve_entity_image_inner(
        &state,
        &raw_id,
        &image_type,
        max_width,
        &headers,
        &request_id,
    )
    .await
}

async fn serve_entity_image_inner(
    state: &AppState,
    raw_id: &str,
    image_type: &str,
    max_width: Option<u32>,
    headers: &HeaderMap,
    request_id: &str,
) -> Result<Response, ApiError> {
    let entity_id = parse_emby_uuid(raw_id, request_id)?;
    let found = if let Some(tmdb_person_id) = meta::person_tmdb_id(entity_id) {
        person_image_asset(state, tmdb_person_id, request_id).await?
    } else if let Some(tmdb_id) = meta::collection_tmdb_id(entity_id) {
        boxsets::image_asset(state, tmdb_id, image_type, request_id).await?
    } else {
        PlaybackRepo::resolve_entity_image_sha(state.db.pool(), entity_id, image_type)
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))?
    };
    let found = match found {
        Some(found) => Some(found),
        None if image_type.eq_ignore_ascii_case("primary") => {
            meridian_db::PluginMarketRepo::library_cover(state.db.pool(), entity_id)
                .await
                .map_err(|err| ApiError::from_db(&err, request_id))?
        }
        None => None,
    };
    let (sha256_hex, mime_type) =
        found.ok_or_else(|| ApiError::not_found("未找到缓存图片资源", request_id))?;

    crate::routes::media::serve_resolved_image(
        state,
        &sha256_hex,
        &mime_type,
        max_width,
        headers,
        "public, max-age=31536000, immutable",
        None,
        request_id,
    )
    .await
}

/// `(sha256, mime)` of a person's cached avatar.
async fn person_image_asset(
    state: &AppState,
    tmdb_person_id: i64,
    request_id: &str,
) -> Result<Option<(String, String)>, ApiError> {
    let Some(person) = PlaybackRepo::find_credited_person(state.db.pool(), &[], tmdb_person_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
    else {
        return Ok(None);
    };
    let Some(sha) = person_image_sha(state, &person, request_id).await? else {
        return Ok(None);
    };
    Ok(MediaRepo::get_image_asset_by_sha256(state.db.pool(), &sha)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
        .map(|asset| (asset.sha256_hex, asset.mime_type)))
}

async fn record_emby_session_report(
    state: &AppState,
    auth: &EmbyAuthUser,
    headers: &HeaderMap,
    connection: &crate::viewer_network::Connection,
    payload: EmbyProgressReport,
    stopped: bool,
    request_id: &str,
) -> Result<(StatusCode, Extension<PlaybackTrace>), ApiError> {
    if let Some(beat) = persist_emby_progress(state, auth, &payload, None, request_id).await? {
        note_emby_client(auth, beat.media_file_id, headers, connection);
        record_playback_beat(state, &auth.user_id.to_string(), beat, stopped).await;
    }
    Ok((StatusCode::NO_CONTENT, playback_trace(&payload)))
}

async fn session_playing_progress(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    connection: crate::viewer_network::Connection,
    headers: HeaderMap,
    query: EmbyQueryMap,
    body: Bytes,
) -> Result<(StatusCode, Extension<PlaybackTrace>), ApiError> {
    record_emby_session_report(
        &state,
        &auth,
        &headers,
        &connection,
        parse_progress_report(&body, &query),
        false,
        &request_id,
    )
    .await
}

async fn session_playing_stopped(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    connection: crate::viewer_network::Connection,
    headers: HeaderMap,
    query: EmbyQueryMap,
    body: Bytes,
) -> Result<(StatusCode, Extension<PlaybackTrace>), ApiError> {
    record_emby_session_report(
        &state,
        &auth,
        &headers,
        &connection,
        parse_progress_report(&body, &query),
        true,
        &request_id,
    )
    .await
}

/// Names the client of a playback on the now-playing board.
pub(crate) fn note_emby_client(
    auth: &EmbyAuthUser,
    media_file_id: Uuid,
    headers: &HeaderMap,
    connection: &crate::viewer_network::Connection,
) {
    let meta = compat::extract_client_meta(headers);
    crate::now_playing::note_client(
        &auth.user_id.to_string(),
        media_file_id,
        meta.client.as_deref(),
        meta.device.as_deref(),
        connection.client_ip(),
    );
}

async fn persist_emby_progress(
    state: &AppState,
    auth: &EmbyAuthUser,
    payload: &EmbyProgressReport,
    explicit_played: Option<bool>,
    request_id: &str,
) -> Result<Option<PlaybackBeat>, ApiError> {
    let raw_target = payload
        .media_source_id
        .as_deref()
        .or(payload.item_id.as_deref())
        .ok_or_else(|| ApiError::bad_request("MISSING_ITEM_ID", "缺少 ItemId", request_id))?;
    let target_uuid = parse_emby_uuid(raw_target, request_id)?;
    let Some(file) = PlaybackRepo::resolve_playable_file_by_any_id(state.db.pool(), target_uuid)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
    else {
        return Ok(None);
    };
    verify_library_access(&auth.allowed_library_ids, file.library_id, request_id)?;

    let pos_ms = ticks_to_ms(payload.position_ticks);
    let dur_ms = payload
        .run_time_ticks
        .map_or(0, ticks_to_ms)
        .max(file.duration_ms.unwrap_or(0));

    let record = PlaybackRepo::upsert_progress(
        state.db.pool(),
        auth.user_id,
        file.media_file_id,
        pos_ms,
        dur_ms,
        explicit_played,
        "emby_compat",
    )
    .await
    .map_err(|err| ApiError::from_db(&err, request_id))?;

    if let Ok(evt_data) = serde_json::to_value(&record) {
        state
            .event_bus
            .publish_user("playback.progress.synced", auth.user_id, evt_data);
    }
    Ok(Some(PlaybackBeat {
        media_file_id: file.media_file_id,
        position_ms: pos_ms,
        size_bytes: file.size_bytes,
        duration_ms: Some(dur_ms).filter(|&d| d > 0),
        paused: payload.is_paused == Some(true),
    }))
}

async fn mark_emby_played(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath((uid, raw_id)): AxumPath<(String, String)>,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    verify_emby_user(&auth, &uid, &request_id)?;
    set_emby_played_inner(&state, &auth, &raw_id, true, &request_id).await
}

async fn unmark_emby_played(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath((uid, raw_id)): AxumPath<(String, String)>,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    verify_emby_user(&auth, &uid, &request_id)?;
    set_emby_played_inner(&state, &auth, &raw_id, false, &request_id).await
}

async fn mark_emby_played_direct(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    set_emby_played_inner(&state, &auth, &raw_id, true, &request_id).await
}

async fn unmark_emby_played_direct(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    set_emby_played_inner(&state, &auth, &raw_id, false, &request_id).await
}

fn verify_emby_user(auth: &EmbyAuthUser, uid: &str, request_id: &str) -> Result<(), ApiError> {
    if parse_emby_uuid(uid, request_id)? != auth.user_id {
        return Err(ApiError::forbidden(
            "不能读写其他账号的播放状态",
            request_id,
        ));
    }
    Ok(())
}

async fn emby_user_scope(
    state: &AppState,
    auth: &EmbyAuthUser,
    id: Uuid,
    request_id: &str,
) -> Result<MediaDeleteScope, ApiError> {
    let scope = MediaRepo::resolve_delete_scope(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
        .ok_or_else(|| ApiError::not_found("未找到指定的 Emby 媒体条目", request_id))?;
    verify_library_access(&auth.allowed_library_ids, scope.library_id(), request_id)?;
    Ok(scope)
}

async fn set_emby_played_inner(
    state: &AppState,
    auth: &EmbyAuthUser,
    raw_id: &str,
    played: bool,
    request_id: &str,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    let id = parse_emby_uuid(raw_id, request_id)?;
    let scope = emby_user_scope(state, auth, id, request_id).await?;
    write_emby_played(state, auth, scope, played, request_id).await?;
    resolve_emby_user_data(state, auth, id, scope, request_id)
        .await
        .map(Json)
}

async fn write_emby_played(
    state: &AppState,
    auth: &EmbyAuthUser,
    scope: MediaDeleteScope,
    played: bool,
    request_id: &str,
) -> Result<(), ApiError> {
    let pool = state.db.pool();
    let user = auth.user_id;
    let client = "emby_compat";
    let updated = match scope {
        MediaDeleteScope::Item { media_item_id, .. } => {
            PlaybackRepo::set_item_played(pool, user, media_item_id, None, played, client).await
        }
        MediaDeleteScope::Season { season_id, .. } => {
            PlaybackRepo::set_season_played(pool, user, season_id, played, client).await
        }
        MediaDeleteScope::Episode { episode_id, .. } => {
            PlaybackRepo::set_episode_played(pool, user, episode_id, played, client).await
        }
        MediaDeleteScope::File {
            media_item_id,
            file_id,
            ..
        } => {
            PlaybackRepo::set_item_played(pool, user, media_item_id, Some(file_id), played, client)
                .await
        }
    }
    .map_err(|err| ApiError::from_db(&err, request_id))?;
    if updated == 0 {
        return Err(ApiError::not_found(
            "该条目暂无可标记的媒体文件",
            request_id,
        ));
    }
    state.event_bus.publish_user(
        "playback.progress.synced",
        user,
        json!({ "media_item_id": scope.media_item_id() }),
    );
    Ok(())
}

async fn write_emby_favorite(
    state: &AppState,
    auth: &EmbyAuthUser,
    scope: MediaDeleteScope,
    favorite: bool,
    request_id: &str,
) -> Result<(), ApiError> {
    let pool = state.db.pool();
    let user = auth.user_id;
    match scope {
        MediaDeleteScope::Item { media_item_id, .. } => {
            PlaybackRepo::set_favorite(pool, user, media_item_id, favorite)
                .await
                .map(|_| ())
        }
        MediaDeleteScope::Season { season_id, .. } => {
            PlaybackRepo::set_season_favorite(pool, user, season_id, favorite).await
        }
        MediaDeleteScope::Episode { episode_id, .. } => {
            PlaybackRepo::set_episode_favorite(pool, user, episode_id, favorite).await
        }
        MediaDeleteScope::File {
            file_id,
            media_item_id,
            ..
        } => {
            let file = MediaRepo::get_media_file(pool, file_id)
                .await
                .map_err(|err| ApiError::from_db(&err, request_id))?
                .ok_or_else(|| ApiError::not_found("媒体文件不存在", request_id))?;
            if let Some(episode) = file.episode_id {
                PlaybackRepo::set_episode_favorite(pool, user, episode, favorite).await
            } else {
                PlaybackRepo::set_favorite(pool, user, media_item_id, favorite)
                    .await
                    .map(|_| ())
            }
        }
    }
    .map_err(|err| ApiError::from_db(&err, request_id))
}

fn emby_date_string(date: Option<OffsetDateTime>) -> Option<String> {
    date.map(meta::format_emby_timestamp)
}

fn user_data_state(
    id: Uuid,
    favorite: bool,
    played: bool,
    position: i64,
    duration: i64,
    unplayed: Option<i32>,
    date: Option<OffsetDateTime>,
) -> EmbyUserDataDto {
    #[allow(clippy::cast_precision_loss)]
    let percentage = if played {
        Some(100.0)
    } else if duration > 0 && position > 0 {
        Some((100.0 * position as f64 / duration as f64).min(100.0))
    } else {
        None
    };
    EmbyUserDataDto {
        unplayed_item_count: unplayed,
        last_played_date: emby_date_string(date),
        playback_position_ticks: if played { 0 } else { ms_to_ticks(position) },
        play_count: i32::from(played),
        is_favorite: favorite,
        played,
        key: id.simple().to_string(),
        played_percentage: percentage,
    }
}

async fn resolve_emby_user_data(
    state: &AppState,
    auth: &EmbyAuthUser,
    id: Uuid,
    scope: MediaDeleteScope,
    request_id: &str,
) -> Result<EmbyUserDataDto, ApiError> {
    let pool = state.db.pool();
    let user = auth.user_id;
    let db_error = |err| ApiError::from_db(&err, request_id);
    let item = scope.media_item_id();
    match scope {
        MediaDeleteScope::Season { season_id, .. } => {
            let season_state = PlaybackRepo::list_season_user_stats(pool, user, item)
                .await
                .map_err(db_error)?
                .remove(&season_id)
                .unwrap_or_default();
            Ok(user_data_state(
                id,
                season_state.is_favorite,
                season_state.is_played,
                0,
                0,
                Some(season_state.unplayed_episodes),
                None,
            ))
        }
        MediaDeleteScope::Episode { episode_id, .. } => {
            let episode = PlaybackRepo::get_emby_episode_lookup(pool, user, episode_id)
                .await
                .map_err(db_error)?
                .ok_or_else(|| ApiError::not_found("单集不存在", request_id))?;
            Ok(user_data_state(
                id,
                episode.is_favorite,
                episode.is_played,
                episode.position_ms,
                episode.duration_ms.unwrap_or_default(),
                None,
                episode.last_played_at,
            ))
        }
        MediaDeleteScope::Item { .. } | MediaDeleteScope::File { .. } => {
            let progress = PlaybackRepo::list_progress_for_item(pool, user, item)
                .await
                .map_err(db_error)?;
            let (favorite, played, unplayed, record) =
                if let MediaDeleteScope::File { file_id, .. } = scope {
                    let file = MediaRepo::get_media_file(pool, file_id)
                        .await
                        .map_err(db_error)?
                        .ok_or_else(|| ApiError::not_found("媒体文件不存在", request_id))?;
                    let favorite = if let Some(episode) = file.episode_id {
                        PlaybackRepo::is_episode_favorite(pool, user, episode).await
                    } else {
                        PlaybackRepo::is_favorite(pool, user, item).await
                    }
                    .map_err(db_error)?;
                    let record = progress.get(&file_id);
                    (favorite, record.is_some_and(|r| r.is_played), None, record)
                } else {
                    let favorite = PlaybackRepo::is_favorite(pool, user, item)
                        .await
                        .map_err(db_error)?;
                    let (total, unplayed, played) =
                        PlaybackRepo::get_item_play_stats(pool, user, item)
                            .await
                            .map_err(db_error)?;
                    (
                        favorite,
                        played,
                        (total > 0).then_some(unplayed),
                        progress.values().max_by_key(|r| r.updated_at),
                    )
                };
            let position = record.map_or(0, |r| r.position_ms);
            let duration = record.map_or(0, |r| r.duration_ms);
            let date = record.filter(|r| r.is_played).map(|r| r.updated_at);
            Ok(user_data_state(
                id, favorite, played, position, duration, unplayed, date,
            ))
        }
    }
}

async fn get_emby_user_data(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath((uid, raw_id)): AxumPath<(String, String)>,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    verify_emby_user(&auth, &uid, &request_id)?;
    get_emby_user_data_inner(&state, &auth, &raw_id, &request_id).await
}

async fn get_emby_user_data_direct(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    get_emby_user_data_inner(&state, &auth, &raw_id, &request_id).await
}

async fn get_emby_user_data_inner(
    state: &AppState,
    auth: &EmbyAuthUser,
    raw_id: &str,
    request_id: &str,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    let id = parse_emby_uuid(raw_id, request_id)?;
    let scope = emby_user_scope(state, auth, id, request_id).await?;
    resolve_emby_user_data(state, auth, id, scope, request_id)
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct EmbyUserDataUpdate {
    #[serde(alias = "IsFavorite", alias = "isFavorite")]
    is_favorite: Option<bool>,
    #[serde(alias = "Played")]
    played: Option<bool>,
    #[serde(alias = "PlaybackPositionTicks", alias = "playbackPositionTicks")]
    playback_position_ticks: Option<i64>,
}

async fn update_emby_user_data(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath((uid, raw_id)): AxumPath<(String, String)>,
    Json(update): Json<EmbyUserDataUpdate>,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    verify_emby_user(&auth, &uid, &request_id)?;
    update_emby_user_data_inner(&state, &auth, raw_id, update, &request_id).await
}

async fn update_emby_user_data_direct(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(raw_id): AxumPath<String>,
    Json(update): Json<EmbyUserDataUpdate>,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    update_emby_user_data_inner(&state, &auth, raw_id, update, &request_id).await
}

async fn update_emby_user_data_inner(
    state: &AppState,
    auth: &EmbyAuthUser,
    raw_id: String,
    update: EmbyUserDataUpdate,
    request_id: &str,
) -> Result<Json<EmbyUserDataDto>, ApiError> {
    let id = parse_emby_uuid(&raw_id, request_id)?;
    let scope = emby_user_scope(state, auth, id, request_id).await?;
    if let Some(played) = update.played {
        write_emby_played(state, auth, scope, played, request_id).await?;
    }
    if let Some(position_ticks) = update.playback_position_ticks.filter(|&p| p > 0)
        && !matches!(scope, MediaDeleteScope::Season { .. })
    {
        persist_emby_progress(
            state,
            auth,
            &EmbyProgressReport {
                item_id: Some(raw_id),
                media_source_id: None,
                position_ticks,
                run_time_ticks: None,
                ..Default::default()
            },
            update.played,
            request_id,
        )
        .await?;
    }
    if let Some(favorite) = update.is_favorite {
        write_emby_favorite(state, auth, scope, favorite, request_id).await?;
    }
    resolve_emby_user_data(state, auth, id, scope, request_id)
        .await
        .map(Json)
}

pub(crate) fn parse_emby_uuid(raw: &str, request_id: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw.trim()).map_err(|_| {
        ApiError::bad_request(
            "INVALID_EMBY_ID",
            format!("无效的媒体 ID 格式：{raw}"),
            request_id,
        )
    })
}

fn non_empty_tag(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn format_season_name(season_number: i32) -> String {
    if season_number == 0 {
        "特别篇".to_owned()
    } else {
        format!("第 {season_number} 季")
    }
}

fn build_emby_user_dto(
    server_id: &str,
    user_id: Uuid,
    username: &str,
    role: UserRole,
    allowed_library_ids: &[Uuid],
) -> EmbyUserDto {
    let is_admin = role == UserRole::SuperAdmin;
    EmbyUserDto {
        name: username.to_owned(),
        server_id: server_id.to_owned(),
        id: user_id.simple().to_string(),
        has_password: true,
        has_configured_password: true,
        has_configured_easy_password: false,
        enable_auto_login: false,
        configuration: EmbyUserConfiguration::default(),
        policy: EmbyUserPolicy {
            is_administrator: is_admin,
            is_hidden: false,
            is_disabled: false,
            enable_user_preference_access: true,
            access_schedules: Vec::new(),
            block_unrated_items: Vec::new(),
            enable_remote_control_of_other_users: false,
            enable_shared_device_control: false,
            enable_remote_access: true,
            enable_live_tv_management: false,
            enable_live_tv_access: false,
            enable_all_folders: allowed_library_ids.is_empty(),
            enabled_folders: allowed_library_ids
                .iter()
                .map(|id| id.simple().to_string())
                .collect(),
            enable_media_playback: true,
            enable_content_deletion: is_admin,
            enable_content_deletion_from_folders: Vec::new(),
            enable_content_downloading: true,
            enable_subtitle_downloading: true,
            enable_subtitle_management: is_admin,
            enable_sync_transcoding: false,
            enable_media_conversion: false,
            enabled_devices: Vec::new(),
            enable_all_devices: true,
            enabled_channels: Vec::new(),
            enable_all_channels: false,
            invalid_login_attempt_count: 0,
            enable_public_sharing: false,
            enable_playback_remuxing: false,
            enable_video_playback_transcoding: false,
            enable_audio_playback_transcoding: false,
            authentication_provider_id: "Emby.Server.Implementations.Library.DefaultAuthenticationProvider",
            password_reset_provider_id: "Emby.Server.Implementations.Library.DefaultPasswordResetProvider",
        },
    }
}

fn set_can_delete(mut dto: EmbyBaseItemDto, can_delete: bool) -> EmbyBaseItemDto {
    dto.extras.can_delete = Some(can_delete);
    dto
}

fn build_season_lookup_dto(
    server: &str,
    s: &meridian_db::EmbySeasonLookup,
    season_state: &SeasonUserStats,
    can_delete: bool,
) -> EmbyBaseItemDto {
    let mut dto = build_emby_season_dto(SeasonDtoSpec {
        server_id: server,
        series_title: &s.series_title,
        season_id: s.season_id,
        series_id: s.media_item_id,
        season_number: s.season_number,
        season_title: s.season_title.as_deref(),
        overview: s.overview.as_deref(),
        poster_path: non_empty_tag(s.poster_path.as_deref())
            .or_else(|| non_empty_tag(s.series_poster_path.as_deref())),
    });
    dto.extras.child_count = Some(s.episode_count);
    dto.extras.series_primary_image_tag =
        non_empty_tag(s.series_poster_path.as_deref()).map(str::to_owned);
    if let Some(bg) = non_empty_tag(s.series_backdrop_path.as_deref()) {
        dto.extras.parent_backdrop_item_id = Some(s.media_item_id.simple().to_string());
        dto.extras.parent_backdrop_image_tags = vec![bg.to_owned()];
    }
    grade_season_dto(dto, season_state, can_delete)
}

fn grade_season_dto(
    mut dto: EmbyBaseItemDto,
    season_state: &SeasonUserStats,
    can_delete: bool,
) -> EmbyBaseItemDto {
    dto.user_data.is_favorite = season_state.is_favorite;
    dto.user_data.played = season_state.is_played;
    dto.user_data.play_count = i32::from(season_state.is_played);
    dto.user_data.played_percentage = season_state.is_played.then_some(100.0);
    dto.user_data.unplayed_item_count = Some(season_state.unplayed_episodes);
    set_can_delete(dto, can_delete)
}

fn build_emby_item_card_dto(server_id: &str, card: &CinemaItemCard) -> EmbyBaseItemDto {
    let is_movie = card.item.media_kind == "movie";
    let simple_id = card.item.id.simple().to_string();
    let dur_ticks = card.primary_duration_ms.filter(|&d| d > 0).map(ms_to_ticks);
    let genres = extract_genres(&card.item.metadata_json);
    let mut extras = meta::work_extras(&card.item, &genres);
    if !is_movie && card.episode_count_indexed > 0 {
        extras.recursive_item_count = i32::try_from(card.episode_count_indexed).ok();
    }

    let mut image_tags = serde_json::Map::new();
    if let Some(tag) = non_empty_tag(card.item.poster_path.as_deref()) {
        image_tags.insert("Primary".to_owned(), json!(tag));
    }
    if let Some(logo_tag) = card
        .item
        .metadata_json
        .get("logo_sha")
        .and_then(Value::as_str)
        .and_then(|s| non_empty_tag(Some(s)))
    {
        image_tags.insert("Logo".to_owned(), json!(logo_tag));
    }

    EmbyBaseItemDto {
        media_type: is_movie.then_some("Video"),
        parent_id: Some(card.item.library_id.simple().to_string()),
        production_year: card.item.release_year,
        community_rating: card.item.rating_tmdb,
        official_rating: card.item.content_rating.clone(),
        overview: card.item.overview.clone(),
        run_time_ticks: dur_ticks,
        genres,
        image_tags: Value::Object(image_tags),
        backdrop_image_tags: non_empty_tag(card.item.backdrop_path.as_deref())
            .map(str::to_owned)
            .into_iter()
            .collect(),
        provider_ids: meta::provider_ids(&card.item),
        user_data: user_data_state(
            card.item.id,
            card.is_favorite,
            card.is_played,
            card.resume_position_ms,
            card.resume_duration_ms,
            (!is_movie).then_some(card.unplayed_episode_count),
            None,
        ),
        extras,
        ..EmbyBaseItemDto::new(
            server_id,
            simple_id,
            card.item.title.clone(),
            if is_movie { "Movie" } else { "Series" },
            !is_movie,
        )
    }
}

fn build_emby_season_dto(spec: SeasonDtoSpec<'_>) -> EmbyBaseItemDto {
    let name = spec
        .season_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| format_season_name(spec.season_number), str::to_owned);
    EmbyBaseItemDto {
        parent_id: Some(spec.series_id.simple().to_string()),
        series_id: Some(spec.series_id.simple().to_string()),
        series_name: Some(spec.series_title.to_owned()),
        index_number: Some(spec.season_number),
        overview: spec.overview.map(str::to_owned),
        image_tags: non_empty_tag(spec.poster_path)
            .map_or_else(|| json!({}), |t| json!({ "Primary": t })),
        extras: meta::EmbyItemExtras {
            play_access: Some("Full"),
            sort_name: Some(format!("{:04} {name}", spec.season_number)),
            ..Default::default()
        },
        ..EmbyBaseItemDto::new(
            spec.server_id,
            spec.season_id.simple().to_string(),
            name,
            "Season",
            true,
        )
    }
}

fn build_emby_episode_dto(server_id: &str, ep: &meridian_db::EmbyEpisodeLookup) -> EmbyBaseItemDto {
    let dur_ms = ep
        .duration_ms
        .or_else(|| ep.runtime_sec.map(|s| i64::from(s) * 1000));
    let primary_tag = non_empty_tag(ep.still_path.as_deref())
        .or_else(|| non_empty_tag(ep.series_poster_path.as_deref()));
    let backdrop = non_empty_tag(ep.series_backdrop_path.as_deref()).map(str::to_owned);
    let name = ep
        .title
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("第 {} 集", ep.episode_number));

    EmbyBaseItemDto {
        media_type: Some("Video"),
        parent_id: Some(ep.season_id.simple().to_string()),
        series_id: Some(ep.media_item_id.simple().to_string()),
        series_name: Some(ep.series_title.clone()),
        season_id: Some(ep.season_id.simple().to_string()),
        index_number: Some(ep.episode_number),
        parent_index_number: Some(ep.season_number),
        overview: ep.overview.clone(),
        run_time_ticks: dur_ms.filter(|&d| d > 0).map(ms_to_ticks),
        image_tags: primary_tag.map_or_else(|| json!({}), |t| json!({ "Primary": t })),
        backdrop_image_tags: backdrop.iter().cloned().collect(),
        user_data: user_data_state(
            ep.episode_id,
            ep.is_favorite,
            ep.is_played,
            ep.position_ms,
            dur_ms.unwrap_or(0),
            None,
            ep.last_played_at,
        ),
        location_type: Some(if ep.primary_file_id.is_some() {
            "FileSystem"
        } else {
            "Virtual"
        }),
        extras: meta::EmbyItemExtras {
            can_download: Some(ep.primary_file_id.is_some()),
            play_access: Some("Full"),
            sort_name: Some(format!(
                "{:04} {:04} {name}",
                ep.season_number, ep.episode_number
            )),
            series_primary_image_tag: non_empty_tag(ep.series_poster_path.as_deref())
                .map(str::to_owned),
            season_name: Some(format_season_name(ep.season_number)),
            parent_backdrop_item_id: backdrop
                .as_ref()
                .map(|_| ep.media_item_id.simple().to_string()),
            parent_backdrop_image_tags: backdrop.into_iter().collect(),
            ..Default::default()
        },
        ..EmbyBaseItemDto::new(
            server_id,
            ep.episode_id.simple().to_string(),
            name.clone(),
            "Episode",
            false,
        )
    }
}

/// Emby stream for an embedded (probed or name-derived) stream.
fn embedded_stream_dto(s: &MediaStreamRecord) -> EmbyMediaStreamDto {
    EmbyMediaStreamDto {
        codec: s.codec_name.clone(),
        language: s.language.as_deref().map(emby_language_code),
        display_language: s.language.as_deref().and_then(language_label),
        display_title: Some(meta::stream_display_title(s)),
        stream_type: match s.stream_type.as_str() {
            "video" => "Video",
            "audio" => "Audio",
            "subtitle" => "Subtitle",
            _ => "Attachment",
        },
        index: s.stream_index,
        is_default: s.is_default,
        is_forced: s.is_forced,
        height: s.height,
        width: s.width,
        channels: s.channels,
        video_range: (s.stream_type == "video")
            .then(|| meta::video_range(s.dynamic_range.as_deref()).0),
        video_range_type: (s.stream_type == "video")
            .then(|| meta::video_range(s.dynamic_range.as_deref()).1),
        profile: s.codec_profile.clone(),
        bit_depth: s.bit_depth,
        average_frame_rate: s.frame_rate,
        real_frame_rate: s.frame_rate,
        channel_layout: s.channel_layout.clone(),
        bit_rate: s.details.bit_rate,
        sample_rate: s.details.sample_rate,
        aspect_ratio: s.details.aspect_ratio.clone(),
        pixel_format: s.details.pixel_format.clone(),
        level: s.details.codec_level,
        color_space: s.details.color_space.clone(),
        color_transfer: s.color_transfer.clone(),
        color_primaries: s.details.color_primaries.clone(),
        is_interlaced: (s.stream_type == "video").then_some(s.details.is_interlaced),
        is_external: false,
        is_text_subtitle_stream: s.stream_type == "subtitle" && s.is_text_subtitle,
        supports_external_stream: false,
        delivery_method: None,
        delivery_url: None,
        title: s.title.clone(),
    }
}

fn build_media_source_dto(
    file: &PlayableFileInfo,
    streams: &[MediaStreamRecord],
    subtitles: &[MediaSubtitleRecord],
    raw_token: &str,
) -> EmbyMediaSourceDto {
    let file_name = crate::routes::playback::playable_file_name(file);
    let container = file_name
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| "mkv".to_owned());

    let from_name;
    let streams = if streams.is_empty() {
        from_name = meta::streams_from_spec_tags(file.media_file_id, &file.spec_tags);
        from_name.as_slice()
    } else {
        streams
    };

    let fid_simple = file.media_file_id.simple().to_string();
    let direct_stream_url = format!(
        "/Videos/{fid_simple}/stream.{container}?Static=true&MediaSourceId={fid_simple}&api_key={raw_token}"
    );

    let mut mapped_streams: Vec<EmbyMediaStreamDto> =
        streams.iter().map(embedded_stream_dto).collect();
    mapped_streams.extend(external_subtitle_dtos(
        file,
        &fid_simple,
        external_subtitle_base_index(streams),
        subtitles,
        raw_token,
    ));

    let default_index = |kind: &str| {
        let of_kind = || mapped_streams.iter().filter(move |s| s.stream_type == kind);
        of_kind()
            .find(|s| s.is_default)
            .or_else(|| of_kind().next())
            .map(|s| s.index)
    };
    let default_audio_stream_index = default_index("Audio");
    let default_subtitle_stream_index = mapped_streams
        .iter()
        .find(|s| s.stream_type == "Subtitle" && s.is_default)
        .map(|s| s.index);
    let run_time_ticks = file.duration_ms.filter(|&d| d > 0).map(ms_to_ticks);
    // Whole-file average: what Emby reports as the source bitrate.
    let bitrate = file
        .duration_ms
        .filter(|&d| d > 0 && file.size_bytes > 0)
        .map(|d| i64::try_from(i128::from(file.size_bytes) * 8_000 / i128::from(d)).unwrap_or(0))
        .filter(|&b| b > 0);
    let video_type = if container == "iso" {
        "Iso"
    } else {
        "VideoFile"
    };

    EmbyMediaSourceDto {
        protocol: "File",
        id: fid_simple,
        path: file.local_or_strm_path.clone(),
        source_type: "Default",
        container,
        size: file.size_bytes,
        name: file_name,
        is_remote: false,
        is_infinite_stream: false,
        requires_looping: false,
        supports_transcoding: false,
        supports_direct_stream: true,
        supports_direct_play: true,
        direct_stream_url,
        run_time_ticks,
        bitrate,
        video_type,
        formats: Vec::new(),
        requires_opening: false,
        requires_closing: false,
        supports_probing: true,
        read_at_native_framerate: false,
        ignore_dts: false,
        ignore_index: false,
        gen_pts_input: false,
        default_audio_stream_index,
        default_subtitle_stream_index,
        media_streams: mapped_streams,
    }
}

/// Emby `External` subtitle streams for sidecar subtitles, delivered through `/Videos/.../Subtitles/...`.
fn external_subtitle_dtos(
    file: &PlayableFileInfo,
    fid_simple: &str,
    base_index: i32,
    subtitles: &[MediaSubtitleRecord],
    raw_token: &str,
) -> Vec<EmbyMediaStreamDto> {
    let mut out = Vec::with_capacity(subtitles.len());
    let readable = subtitles.iter().filter(|sub| readable_subtitle(file, sub));
    for (offset, sub) in readable.enumerate() {
        let index = base_index.saturating_add(i32::try_from(offset).unwrap_or(i32::MAX));
        out.push(EmbyMediaStreamDto {
            codec: sub.format.clone(),
            language: sub.language.as_deref().map(emby_language_code),
            display_title: Some(sub.label.clone()),
            stream_type: "Subtitle",
            index,
            is_default: sub.is_default,
            is_forced: false,
            is_external: true,
            is_text_subtitle_stream: true,
            supports_external_stream: true,
            delivery_method: Some("External"),
            delivery_url: Some(format!(
                "/Videos/{fid_simple}/{fid_simple}/Subtitles/{index}/Stream.{}?api_key={raw_token}",
                sub.format
            )),
            title: Some(sub.label.clone()),
            ..EmbyMediaStreamDto::default()
        });
    }
    out
}

/// External sidecar subtitles are numbered after the probed embedded streams so indexes never collide.
fn external_subtitle_base_index(streams: &[MediaStreamRecord]) -> i32 {
    streams
        .iter()
        .map(|s| s.stream_index)
        .max()
        .map_or(0, |m| m.saturating_add(1))
}

/// Maps Meridian language tags to the ISO 639-2 codes Emby clients expect.
fn emby_language_code(code: &str) -> String {
    match code {
        "zh" | "zh-Hans" | "zh-Hant" => "chi".to_owned(),
        "en" => "eng".to_owned(),
        "ja" => "jpn".to_owned(),
        "ko" => "kor".to_owned(),
        "yue" | "zh-yue" => "yue".to_owned(),
        "fr" => "fre".to_owned(),
        "de" => "ger".to_owned(),
        "es" => "spa".to_owned(),
        "it" => "ita".to_owned(),
        "ru" => "rus".to_owned(),
        "th" => "tha".to_owned(),
        other => other.to_owned(),
    }
}

/// Path segments of `/Videos/{id}/{msid}/Subtitles/{index}/Stream.{fmt}`.
#[derive(Debug, Deserialize)]
struct EmbySubtitlePath {
    id: String,
    msid: String,
    index: i32,
    stream_file: String,
}

async fn subtitle_stream_with_ticks(
    state: State<AppState>,
    request_id: RequestId,
    auth: EmbyAuthUser,
    AxumPath((id, msid, index, _ticks, stream_file)): AxumPath<(
        String,
        String,
        i32,
        String,
        String,
    )>,
) -> Result<Response, ApiError> {
    subtitle_stream(
        state,
        request_id,
        auth,
        AxumPath(EmbySubtitlePath {
            id,
            msid,
            index,
            stream_file,
        }),
    )
    .await
}

/// Serves an external sidecar subtitle in its original format or as `WebVTT` (`Stream.vtt`).
async fn subtitle_stream(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: EmbyAuthUser,
    AxumPath(path): AxumPath<EmbySubtitlePath>,
) -> Result<Response, ApiError> {
    let lookup_id = Uuid::parse_str(path.msid.trim())
        .ok()
        .map_or_else(|| parse_emby_uuid(&path.id, &request_id), Ok)?;
    let file = PlaybackRepo::resolve_playable_file_by_any_id(state.db.pool(), lookup_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到可播放视频文件", &request_id))?;
    verify_library_access(&auth.allowed_library_ids, file.library_id, &request_id)?;
    let wanted = path
        .stream_file
        .rsplit_once('.')
        .map_or("vtt", |(_, ext)| ext);
    let streams = PlaybackRepo::list_streams_for_file(state.db.pool(), file.media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let subtitles = SubtitleRepo::list_for_file(state.db.pool(), file.media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let sub = path
        .index
        .checked_sub(external_subtitle_base_index(&streams))
        .and_then(|offset| usize::try_from(offset).ok())
        .and_then(|offset| {
            subtitles
                .iter()
                .filter(|sub| readable_subtitle(&file, sub))
                .nth(offset)
        })
        .ok_or_else(|| ApiError::not_found("字幕不存在", &request_id))?;
    let text = load_subtitle_text(&state, &file, sub, &request_id).await?;
    Ok(subtitle_response(sub, wanted, &text))
}

fn extract_genres(metadata: &Value) -> Vec<String> {
    metadata
        .get("genres")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// First `PersonIds=` value as a `TMDb` person id; an id that is not a person matches nothing.
fn person_filter(raw: Option<&str>) -> Option<i64> {
    let first = raw?
        .split([',', '|'])
        .map(str::trim)
        .find(|s| !s.is_empty())?;
    Some(
        Uuid::parse_str(first)
            .ok()
            .and_then(meta::person_tmdb_id)
            .unwrap_or(-1),
    )
}

fn map_emby_sort_by(raw: Option<&str>) -> &'static str {
    let lower = raw.unwrap_or_default().to_ascii_lowercase();
    if lower.contains("communityrating") {
        "rating"
    } else if lower.contains("premieredate") || lower.contains("productionyear") {
        "year"
    } else if lower.contains("sortname") || lower.contains("name") {
        "title"
    } else if lower.contains("datecreated") {
        "created"
    } else {
        "updated"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn official_ratings_filter_splits_on_pipes_only() {
        let q = EmbyItemsQuery::from_map(&EmbyQueryMap::from_raw(Some(
            "officialRatings=PG-13%7C%20R%20%7C%7CTV-14%2C%20MA",
        )));
        assert_eq!(q.official_ratings, ["PG-13", "R", "TV-14, MA"]);
        let none = EmbyItemsQuery::from_map(&EmbyQueryMap::from_raw(Some("OfficialRatings=")));
        assert!(none.official_ratings.is_empty());
    }

    #[test]
    fn items_limit_follows_emby_paging() {
        let limit = |raw: &str| EmbyItemsQuery::from_map(&EmbyQueryMap::from_raw(Some(raw))).limit;
        assert_eq!(limit("Recursive=true"), EMBY_NO_LIMIT);
        assert_eq!(limit("Limit=20"), 20);
        assert_eq!(limit("Limit=5000"), EMBY_MAX_LIMIT);
        let all: Vec<i32> = (0..10).collect();
        assert_eq!(
            slice_emby_page(all.clone(), 8, EMBY_NO_LIMIT, false),
            vec![8, 9]
        );
        assert_eq!(slice_emby_page(all.clone(), 2, 3, false), vec![2, 3, 4]);
        assert!(slice_emby_page(all, 0, 1, true).is_empty());
    }

    #[test]
    fn user_filters_accept_client_casing_and_exact_types() {
        let q = EmbyItemsQuery::from_map(&EmbyQueryMap::from_raw(Some(
            "IsFavorite=True&isPlayed=FALSE&includeItemTypes=Episode%2CPerson&Filters=IsResumable%2CIsPlayed&Limit=&StartIndex=",
        )));
        let filters = EmbyFilters::from_query(&q);
        assert_eq!(filters.favorite, Some(true));
        assert_eq!(filters.played, Some(false));
        assert!(filters.resumable);
        assert_eq!(q.limit, EMBY_NO_LIMIT);
        assert_eq!(q.start_index, 0);
        assert_eq!(parse_emby_bool(" yes "), Some(true));
        assert_eq!(parse_emby_bool("0"), Some(false));
        assert_eq!(parse_emby_bool("something"), None);
        let types = EmbyTypeSelection::parse(q.include_item_types.as_deref(), false);
        assert!(types.episode && !types.series && !types.season && !types.movie);
        let unsupported = EmbyTypeSelection::parse(Some("Person|BoxSet"), true);
        assert!(
            !unsupported.episode
                && !unsupported.series
                && !unsupported.season
                && !unsupported.movie
        );
        let q = EmbyItemsQuery::from_map(&EmbyQueryMap::from_raw(Some(
            "filters=isfavoriteorlikes%7CIsUnplayed&Limit=0&Recursive=true&Fields=Overview,MediaSources",
        )));
        let filters = EmbyFilters::from_query(&q);
        assert_eq!(filters.favorite, Some(true));
        assert_eq!(filters.played, Some(false));
        assert!(q.limit_is_zero);
        assert_eq!(q.recursive, Some(true));
        assert!(q.wants_media_sources);
    }

    #[test]
    fn deletion_policy_and_user_state_serialize_for_clients() {
        let id = Uuid::now_v7();
        for (role, expected) in [
            (UserRole::SuperAdmin, true),
            (UserRole::Member, false),
            (UserRole::Guest, false),
        ] {
            let dto =
                serde_json::to_value(build_emby_user_dto("server", id, "user", role, &[])).unwrap();
            assert_eq!(dto["Policy"]["EnableContentDeletion"], expected);
            assert_eq!(dto["Policy"]["EnableContentDownloading"], true);
            assert_eq!(dto["Policy"]["IsDisabled"], false);
            assert_eq!(dto["Configuration"]["PlayDefaultAudioTrack"], true);
        }
        let dto =
            serde_json::to_value(user_data_state(id, true, true, 15, 30, Some(0), None)).unwrap();
        assert_eq!(dto["IsFavorite"], true);
        assert_eq!(dto["Played"], true);
        assert_eq!(dto["UnplayedItemCount"], 0);
        assert_eq!(dto["PlaybackPositionTicks"], 0);
    }

    #[test]
    fn library_views_and_progress_report_match_emby_wire_contract() {
        let lib_id = Uuid::now_v7();
        let make_lib = |media_kind: &str| LibraryRecord {
            id: lib_id,
            name: "混合片库".to_owned(),
            media_kind: media_kind.to_owned(),
            root_path: "/media/mixed".to_owned(),
            delivery_mode: "direct".to_owned(),
            cloud_action: "copy".to_owned(),
            local_artifacts: json!({}),
            pending_cid: None,
            target_root_cid: None,
            unrecognized_cid: None,
            storage_account_id: None,
            created_at: OffsetDateTime::now_utc(),
        };
        let mixed = serde_json::to_value(build_library_collection_dto(
            "srv",
            make_lib("mixed"),
            None,
            Some(EmbyLibraryCounts {
                library_id: lib_id,
                work_count: 10,
                episode_count: 42,
            }),
        ))
        .unwrap();
        assert!(mixed.get("CollectionType").is_none());
        assert_eq!(mixed["LocationType"], "FileSystem");
        assert_eq!(mixed["ChildCount"], 10);
        assert_eq!(mixed["RecursiveItemCount"], 52);

        let tv = serde_json::to_value(build_library_collection_dto(
            "srv",
            make_lib("tv"),
            Some("abc"),
            None,
        ))
        .unwrap();
        assert_eq!(tv["CollectionType"], "tvshows");
        assert_eq!(tv["ImageTags"]["Primary"], "abc");

        // Explicit `PositionTicks: null` must never fail progress parsing.
        let report = parse_progress_report(
            br#"{"ItemId":"abc","PositionTicks":null,"RunTimeTicks":10000}"#,
            &EmbyQueryMap::default(),
        );
        assert_eq!(report.item_id.as_deref(), Some("abc"));
        assert_eq!(report.position_ticks, 0);
        assert_eq!(report.run_time_ticks, Some(10_000));
    }

    #[test]
    fn playback_trace_summarizes_position_pause_and_event() {
        let report = parse_progress_report(
            br#"{"ItemId":"abc","PositionTicks":45240000000,"RunTimeTicks":54000000000,
                "isPaused":true,"EventName":"Pause","PlayMethod":"DirectPlay"}"#,
            &EmbyQueryMap::default(),
        );
        assert_eq!(
            playback_trace(&report).0.0,
            "pos=01:15:24/01:30:00 paused event=Pause method=DirectPlay"
        );

        // Bare heartbeats keep only the position; blank strings are dropped.
        let report = parse_progress_report(
            br#"{"PositionTicks":12345678,"IsPaused":false,"EventName":" "}"#,
            &EmbyQueryMap::default(),
        );
        assert_eq!(playback_trace(&report).0.0, "pos=00:00:01");
    }

    #[test]
    fn batch_covers_only_the_requested_hierarchy() {
        let library_id = Uuid::now_v7();
        let media_item_id = Uuid::now_v7();
        let season_id = Uuid::now_v7();
        let episode_id = Uuid::now_v7();
        let item = MediaDeleteScope::Item {
            media_item_id,
            library_id,
        };
        let season = MediaDeleteScope::Season {
            media_item_id,
            season_id,
            library_id,
        };
        let episode = MediaDeleteScope::Episode {
            media_item_id,
            episode_id,
            library_id,
        };
        let file = MediaDeleteScope::File {
            media_item_id,
            file_id: Uuid::now_v7(),
            library_id,
        };
        assert!(covered_by_scope(file, item, None, None));
        assert!(covered_by_scope(episode, season, Some(season_id), None));
        assert!(covered_by_scope(
            file,
            episode,
            Some(season_id),
            Some(episode_id)
        ));
        assert!(!covered_by_scope(
            episode,
            season,
            Some(Uuid::now_v7()),
            None
        ));
        assert!(!covered_by_scope(season, season, Some(season_id), None));
    }

    fn sample_subtitle(format: &str, label: &str, language: Option<&str>) -> MediaSubtitleRecord {
        MediaSubtitleRecord {
            id: Uuid::now_v7(),
            media_file_id: Uuid::now_v7(),
            file_name: format!("Movie.{format}"),
            format: format.to_owned(),
            language: language.map(str::to_owned),
            label: label.to_owned(),
            is_default: language == Some("zh-Hans"),
            sort_order: 0,
            size_bytes: 10,
            remote_id: None,
            pickcode: Some("pc".to_owned()),
            local_path: None,
            fetched_at: None,
            fetch_error: None,
            generated: false,
        }
    }

    fn sample_playable(file_id: Uuid) -> PlayableFileInfo {
        PlayableFileInfo {
            media_file_id: file_id,
            media_item_id: Uuid::now_v7(),
            library_id: Uuid::now_v7(),
            episode_id: Some(Uuid::now_v7()),
            title: "Show".to_owned(),
            media_kind: "tv".to_owned(),
            local_or_strm_path: "/strm/Show.S01E01.strm".to_owned(),
            size_bytes: 7_983_526_135,
            duration_ms: Some(2_734_823),
            washing_score: 100,
            spec_tags: json!({ "resolution": "2160p", "video_codec": "HEVC" }),
            probe_status: "probed".to_owned(),
            storage_account_id: None,
            pickcode: None,
            remote_id: None,
            remote_name: Some("Show.S01E01.mkv".to_owned()),
            sha1: None,
            share_code: None,
            share_receive_code: None,
            is_zero_byte_share: false,
            share_valid: true,
        }
    }

    #[test]
    fn external_subtitles_follow_embedded_streams_with_delivery_urls() {
        let embedded = MediaStreamRecord {
            id: Uuid::now_v7(),
            media_file_id: Uuid::now_v7(),
            stream_index: 4,
            stream_type: "subtitle".to_owned(),
            codec_name: "subrip".to_owned(),
            codec_profile: None,
            language: None,
            title: None,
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
        };
        let base = external_subtitle_base_index(std::slice::from_ref(&embedded));
        assert_eq!(base, 5);
        assert_eq!(external_subtitle_base_index(&[]), 0);

        // A sidecar left without a 115 id (its share was saved into the drive) is hidden,
        // and the readable ones keep consecutive indexes.
        let mut lost = sample_subtitle("srt", "字幕", None);
        lost.pickcode = None;
        let subs = [
            sample_subtitle("srt", "简体中文", Some("zh-Hans")),
            lost,
            sample_subtitle("ass", "English", Some("en")),
        ];
        let dtos =
            external_subtitle_dtos(&sample_playable(Uuid::now_v7()), "abc", base, &subs, "tok");
        assert_eq!(dtos.len(), 2);
        let json = serde_json::to_value(&dtos).expect("serialize");
        assert_eq!(json[0]["Index"], 5);
        assert_eq!(json[0]["IsExternal"], true);
        assert_eq!(json[0]["DeliveryMethod"], "External");
        assert_eq!(json[0]["Language"], "chi");
        assert_eq!(json[0]["IsDefault"], true);
        assert_eq!(
            json[0]["DeliveryUrl"],
            "/Videos/abc/abc/Subtitles/5/Stream.srt?api_key=tok"
        );
        assert_eq!(json[1]["Index"], 6);
        assert_eq!(json[1]["Codec"], "ass");
        assert_eq!(json[1]["Language"], "eng");
    }

    #[tokio::test]
    async fn subtitle_response_keeps_original_format_or_converts_to_vtt() {
        let srt = sample_subtitle("srt", "简体中文", Some("zh-Hans"));
        let text = "1\n00:00:01,000 --> 00:00:02,000\n你好\n";
        let raw = subtitle_response(&srt, "srt", text);
        assert_eq!(
            raw.headers()[header::CONTENT_TYPE],
            "application/x-subrip; charset=utf-8"
        );
        let body = axum::body::to_bytes(raw.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(body, text.as_bytes());

        let vtt = subtitle_response(&srt, "vtt", text);
        assert_eq!(
            vtt.headers()[header::CONTENT_TYPE],
            "text/vtt; charset=utf-8"
        );
        let body = axum::body::to_bytes(vtt.into_body(), usize::MAX)
            .await
            .expect("body");
        assert!(body.starts_with(b"WEBVTT\n\n1\n00:00:01.000 --> 00:00:02.000"));
    }

    #[test]
    fn skip_markers_become_emby_marker_chapters() {
        let markers = meridian_media::skip::SkipMarkers {
            intro_start_ms: Some(60_000),
            intro_end_ms: Some(150_000),
            credits_start_ms: None,
            credits_from_end_ms: Some(120_000),
        };
        let json = serde_json::to_value(skip_chapters_from_markers(&markers, Some(1_500_000)))
            .expect("serialize");
        assert_eq!(json[0]["MarkerType"], "IntroStart");
        assert_eq!(json[0]["StartPositionTicks"], 600_000_000_i64);
        assert_eq!(json[1]["MarkerType"], "IntroEnd");
        assert_eq!(json[2]["MarkerType"], "CreditsStart");
        assert_eq!(json[2]["StartPositionTicks"], 13_800_000_000_i64);
        assert_eq!(json[2]["ChapterIndex"], 2);
        // Without a duration, a length-from-end rule cannot be placed for Emby clients.
        assert_eq!(skip_chapters_from_markers(&markers, None).len(), 2);
    }

    #[test]
    fn extracts_emby_tokens_from_all_standard_headers_and_queries() {
        let mut h1 = HeaderMap::new();
        h1.insert("x-emby-token", HeaderValue::from_static("tok_header_1"));
        assert_eq!(
            extract_emby_token(&h1, None).as_deref(),
            Some("tok_header_1")
        );

        let mut h2 = HeaderMap::new();
        h2.insert(
            "x-emby-authorization",
            HeaderValue::from_static(
                r#"MediaBrowser Client="Infuse", Device="AppleTV", DeviceId="123", Version="8.0", Token="tok_auth_hdr""#,
            ),
        );
        assert_eq!(
            extract_emby_token(&h2, None).as_deref(),
            Some("tok_auth_hdr")
        );

        let empty = HeaderMap::new();
        assert_eq!(
            extract_emby_token(&empty, Some("Static=true&api_key=tok_query_42&foo=bar")).as_deref(),
            Some("tok_query_42")
        );
    }

    #[test]
    fn ticks_and_hyphenless_uuid_conversions_are_consistent() {
        assert_eq!(ms_to_ticks(12_345), 123_450_000);
        assert_eq!(ticks_to_ms(123_450_000), 12_345);
        assert_eq!(ticks_to_ms(-5), 0);

        let u = Uuid::now_v7();
        let simple = u.simple().to_string();
        assert_eq!(simple.len(), 32);
        assert_eq!(Uuid::parse_str(&simple).expect("parse simple"), u);
    }

    #[test]
    fn auth_by_name_accepts_client_body_variants() {
        let expect = |user: &str, pw: &str| AuthByNameRequest {
            username: user.to_owned(),
            pw: pw.to_owned(),
        };
        // Pw and Password together (common), Password null, lowercase keys, form encoding.
        assert_eq!(
            parse_auth_by_name(br#"{"Username":"alice","Pw":"secret","Password":"5ebe2294"}"#),
            expect("alice", "secret")
        );
        assert_eq!(
            parse_auth_by_name(br#"{"Username":"alice","Pw":"secret","Password":null}"#),
            expect("alice", "secret")
        );
        assert_eq!(
            parse_auth_by_name(br#"{"username":"bob","password":"pw2"}"#),
            expect("bob", "pw2")
        );
        assert_eq!(
            parse_auth_by_name(b"Username=carol&Pw=p%40ss&Password="),
            expect("carol", "p@ss")
        );
        assert_eq!(parse_auth_by_name(b""), AuthByNameRequest::default());
    }

    #[test]
    fn embedded_stream_serializes_integer_level_and_explicit_booleans() {
        let details = meridian_db::StreamDetails {
            codec_level: Some(153),
            bit_rate: Some(23_093_667),
            aspect_ratio: Some("240:101".to_owned()),
            pixel_format: Some("yuv420p10le".to_owned()),
            color_space: Some("bt709".to_owned()),
            color_primaries: Some("bt709".to_owned()),
            ..Default::default()
        };

        let record = MediaStreamRecord {
            id: Uuid::now_v7(),
            media_file_id: Uuid::now_v7(),
            stream_index: 0,
            stream_type: "video".to_owned(),
            codec_name: "hevc".to_owned(),
            codec_profile: Some("Main 10".to_owned()),
            language: Some("chi".to_owned()),
            title: Some("Mandarin".to_owned()),
            width: Some(3840),
            height: Some(1616),
            frame_rate: Some(60.0),
            bit_depth: Some(10),
            color_transfer: Some("bt709".to_owned()),
            dynamic_range: None,
            dv_profile: None,
            channels: None,
            channel_layout: None,
            is_default: true,
            is_forced: false,
            is_text_subtitle: false,
            details,
        };

        let val = serde_json::to_value(embedded_stream_dto(&record)).expect("serialize stream");
        assert_eq!(val["Level"], 153);
        assert!(val["Level"].is_i64(), "Level must serialize as integer");
        assert!(!val["Level"].is_f64(), "Level must not serialize as float");
        assert_eq!(val["IsExternal"], false);
        assert_eq!(val["IsTextSubtitleStream"], false);
        assert_eq!(val["SupportsExternalStream"], false);
    }

    #[test]
    fn media_source_and_attach_media_info_populate_size_and_emby48_flags() {
        let file_id = Uuid::now_v7();
        let playable = sample_playable(file_id);

        let stream = MediaStreamRecord {
            id: Uuid::now_v7(),
            media_file_id: file_id,
            stream_index: 0,
            stream_type: "video".to_owned(),
            codec_name: "hevc".to_owned(),
            codec_profile: Some("Main 10".to_owned()),
            language: None,
            title: None,
            width: Some(3840),
            height: Some(1616),
            frame_rate: Some(60.0),
            bit_depth: Some(10),
            color_transfer: None,
            dynamic_range: None,
            dv_profile: None,
            channels: None,
            channel_layout: None,
            is_default: true,
            is_forced: false,
            is_text_subtitle: false,
            details: meridian_db::StreamDetails {
                codec_level: Some(153),
                ..Default::default()
            },
        };

        let source = build_media_source_dto(&playable, &[stream], &[], "tok123");
        let source_val = serde_json::to_value(&source).expect("serialize source");
        assert_eq!(source_val["IsInfiniteStream"], false);
        assert_eq!(source_val["RequiresLooping"], false);
        assert_eq!(source_val["IgnoreDts"], false);
        assert_eq!(source_val["IgnoreIndex"], false);
        assert_eq!(source_val["GenPtsInput"], false);

        let ep = meridian_db::EmbyEpisodeLookup {
            episode_id: Uuid::now_v7(),
            season_id: Uuid::now_v7(),
            media_item_id: playable.media_item_id,
            library_id: playable.library_id,
            series_title: "Show".to_owned(),
            season_number: 1,
            episode_number: 1,
            title: Some("Ep 1".to_owned()),
            overview: None,
            runtime_sec: Some(2734),
            still_path: None,
            series_poster_path: None,
            series_backdrop_path: None,
            primary_file_id: Some(file_id),
            duration_ms: Some(2_734_823),
            is_favorite: false,
            last_played_at: None,
            position_ms: 0,
            is_played: false,
        };
        let mut dto = build_emby_episode_dto("srv", &ep);
        dto.media_sources = Some(vec![source]);
        attach_media_info(&mut dto);
        let dto_val = serde_json::to_value(&dto).expect("serialize episode");
        assert_eq!(dto_val["Size"], 7_983_526_135_i64);
        assert_eq!(dto_val["Width"], 3840);
        assert_eq!(dto_val["Height"], 1616);
        assert_eq!(dto_val["MediaStreams"][0]["Level"], 153);
    }

    #[test]
    fn emby_date_string_uses_seven_digit_utc_timestamp() {
        let dt = OffsetDateTime::from_unix_timestamp_nanos(1_796_641_605_052_880_000).unwrap();
        assert_eq!(
            emby_date_string(Some(dt)).as_deref(),
            Some("2026-12-07T11:06:45.0528800Z")
        );
        assert_eq!(emby_date_string(None), None);
    }

    #[test]
    fn emby_item_card_exposes_logo_image_tag_only_when_present() {
        let now = OffsetDateTime::now_utc();
        let make_card = |meta: Value| CinemaItemCard {
            item: meridian_db::MediaItemRecord {
                id: Uuid::now_v7(),
                library_id: Uuid::now_v7(),
                media_kind: "anime".to_owned(),
                media_source: "tmdb".to_owned(),
                media_external_id: "1".to_owned(),
                title: "夜樱家的大作战".to_owned(),
                original_title: None,
                release_year: Some(2024),
                content_rating: None,
                overview: None,
                poster_path: Some("poster_sha".to_owned()),
                backdrop_path: Some("backdrop_sha".to_owned()),
                origin_countries: vec!["JP".to_owned()],
                genre_ids: vec![16],
                pinyin_initials: String::new(),
                pinyin_full: String::new(),
                rating_douban: None,
                rating_tmdb: Some(7.5),
                imdb_id: None,
                douban_id: None,
                bangumi_id: None,
                rating_imdb: None,
                rating_community: None,
                locked_fields: Vec::new(),
                manual_image_types: Vec::new(),
                metadata_json: meta,
                created_at: now,
                updated_at: now,
            },
            library_name: "动画".to_owned(),
            file_count: 1,
            episode_count_indexed: 1,
            primary_file_id: None,
            primary_duration_ms: None,
            best_spec_tags: json!({}),
            probe_status: None,
            resume_file_id: None,
            resume_position_ms: 0,
            resume_duration_ms: 0,
            unplayed_episode_count: 1,
            is_played: false,
            is_favorite: false,
            poster_thumbhash: None,
            backdrop_thumbhash: None,
        };

        let with_logo =
            build_emby_item_card_dto("srv", &make_card(json!({ "logo_sha": "logo123" })));
        assert_eq!(with_logo.image_tags["Primary"], "poster_sha");
        assert_eq!(with_logo.image_tags["Logo"], "logo123");

        let without_logo = build_emby_item_card_dto("srv", &make_card(json!({ "logo_sha": null })));
        assert_eq!(without_logo.image_tags["Primary"], "poster_sha");
        assert!(without_logo.image_tags.get("Logo").is_none());
    }

    #[test]
    fn emby_season_dtos_preserve_distinct_posters_and_fallback_when_empty() {
        let series_id = Uuid::now_v7();
        let make_season = |num: i32, poster: Option<&str>| meridian_db::EmbySeasonLookup {
            season_id: Uuid::now_v7(),
            media_item_id: series_id,
            library_id: Uuid::now_v7(),
            series_title: "测试剧集".to_owned(),
            series_poster_path: Some("series_poster_sha".to_owned()),
            series_backdrop_path: None,
            season_number: num,
            season_title: Some(format!("第 {num} 季")),
            episode_count: 10,
            overview: None,
            poster_path: poster.map(str::to_owned),
        };
        let stats = SeasonUserStats::default();
        let s1 = build_season_lookup_dto("srv", &make_season(1, Some("s1_poster")), &stats, false);
        let s2 = build_season_lookup_dto("srv", &make_season(2, Some("s2_poster")), &stats, false);
        let s3 = build_season_lookup_dto("srv", &make_season(3, Some("")), &stats, false);
        let s4 = build_season_lookup_dto("srv", &make_season(4, None), &stats, false);

        assert_eq!(s1.image_tags["Primary"], "s1_poster");
        assert_eq!(s2.image_tags["Primary"], "s2_poster");
        assert_eq!(s3.image_tags["Primary"], "series_poster_sha");
        assert_eq!(s4.image_tags["Primary"], "series_poster_sha");
        assert_eq!(
            s1.extras.series_primary_image_tag.as_deref(),
            Some("series_poster_sha")
        );
        assert_eq!(
            s2.extras.series_primary_image_tag.as_deref(),
            Some("series_poster_sha")
        );
    }
}
