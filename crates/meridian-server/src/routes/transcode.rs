//! Converted playback: `/api/v1/playback/{file}/transcode`, its playlist and segments, and
//! `/api/v1/settings/transcoding`.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use meridian_core::{encode_url_path_segment, sign_playback_token};
use meridian_db::{MediaRepo, MediaStreamRecord, PlayableFileInfo, PlaybackRepo};
use meridian_media::MediaError;
use meridian_media::probe::ffprobe::PROBE_USER_AGENT;
use meridian_media::probe::is_disc_image;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth_middleware::{AdminUser, AuthUser};
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::routes::playback::{PLAYBACK_TOKEN_TTL_SECS, playable_file_name, verify_library_access};
use crate::state::AppState;
use crate::transcode::args::{Burn, Input, Limits, Pipeline, Target, Video};
use crate::transcode::detect::Capabilities;
use crate::transcode::playlist::Plan;
use crate::transcode::session::{Activity, Job, SegmentError, Session, Source};
use crate::transcode::{TranscodeSettings, load_settings, save_settings, work_dir};
use crate::viewer_network::{Connection, Viewer};

/// Longest on-demand look into a file that was never probed.
const PROBE_TIMEOUT: Duration = Duration::from_secs(40);

/// Body of `POST /api/v1/playback/{media_file_id}/transcode`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct CreateTranscodeRequest {
    pub start_ms: i64,
    /// Output limits; all absent lets the server decide, including to keep the video as it is.
    pub height: Option<u32>,
    pub video_kbps: Option<u32>,
    pub max_fps: Option<u32>,
    pub audio_stream_index: Option<i32>,
    /// A picture subtitle to draw into the video. Text ones are sent apart instead.
    pub subtitle_stream_index: Option<i32>,
    /// Video codecs (`h264`, `hevc`) this browser plays and shows correctly for this file.
    pub copy_codecs: Vec<String>,
    /// The player found the server close by, or the viewer agreed to use the home's upload.
    pub confirmed: bool,
    /// The player found the server close by. Only decides how far ahead to convert.
    pub near: bool,
}

/// A running conversion.
#[derive(Debug, Serialize)]
pub struct TranscodeResponse {
    pub session_id: Uuid,
    pub playlist_url: String,
    pub duration_ms: i64,
    /// `copy`, `gpu`, `gpu_cpu_tone` or `software`.
    pub mode: &'static str,
    pub width: u32,
    pub height: u32,
    pub video_kbps: u32,
}

/// Response of `GET/PUT /api/v1/settings/transcoding`.
#[derive(Debug, Serialize)]
pub struct TranscodeSettingsResponse {
    #[serde(flatten)]
    pub settings: TranscodeSettings,
    pub detected: Capabilities,
    pub running: Vec<Activity>,
    /// Bytes of converted segments kept on disk.
    pub cache_bytes: u64,
    /// Where this request itself comes from.
    pub viewer: Viewer,
}

/// `POST /api/v1/playback/{media_file_id}/transcode`
pub async fn create_transcode(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    connection: Connection,
    headers: axum::http::HeaderMap,
    AxumPath(media_file_id): AxumPath<Uuid>,
    Json(request): Json<CreateTranscodeRequest>,
) -> Result<ApiSuccess<TranscodeResponse>, ApiError> {
    let settings = load_settings(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let unavailable =
        |detail: &str| ApiError::conflict("TRANSCODE_UNAVAILABLE", detail, request_id.as_str());
    if !settings.enabled {
        return Err(unavailable("管理员没有开启转码"));
    }
    state.transcode.apply(settings);
    let home = state.transcode.locate(&connection).await.is_local();
    if !request.confirmed && settings.confirm_remote && !home {
        return Err(unconfirmed(&request_id));
    }
    let found = state.transcode.capabilities(settings.hardware).await;
    if !found.available {
        return Err(unavailable("服务器上没有 ffmpeg，无法转码"));
    }

    let file = playable(&state, &auth, media_file_id, &request_id).await?;
    let user_agent = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let client = (!user_agent.is_empty()).then(|| crate::now_playing::client_label(user_agent));
    crate::now_playing::note_client(
        &auth.user_id.to_string(),
        file.media_file_id,
        client.as_deref(),
        None,
        connection.client_ip(),
    );
    if is_disc_image(&playable_file_name(&file)) {
        return Err(unavailable("ISO 原盘不支持转码，请用播放器打开"));
    }
    let (streams, duration_ms) = probed_streams(&state, &file, &request_id).await?;
    let video = streams
        .iter()
        .filter(|s| s.stream_type == "video")
        .find_map(Video::from_stream)
        .ok_or_else(|| unavailable("没有读到视频轨信息，无法转码"))?;
    let audio = pick_audio(&streams, request.audio_stream_index);
    let burn = pick_burn(&streams, request.subtitle_stream_index, &request_id)?;

    let (target, pipelines) = conversion(
        &request,
        &found,
        &video,
        source_kbps(file.size_bytes, duration_ms),
    );
    let copies = pipelines[0] == Pipeline::Copy;
    if !copies && !state.transcode.has_room(settings) {
        return Err(busy(settings, &request_id));
    }

    let plan = Plan::new(millis_to_secs(duration_ms), pipelines[0].segment_secs());
    let id = Uuid::now_v7();
    let root = work_dir(&state)
        .await
        .ok_or_else(|| ApiError::internal(&request_id))?;
    state.transcode.set_root(root.clone());
    let source: Source = {
        let (state, user_id, file) = (state.clone(), auth.user_id, file.clone());
        Arc::new(move || source_input(&state, user_id, &file))
    };
    let response = TranscodeResponse {
        session_id: id,
        playlist_url: format!("/api/v1/playback/transcode/{id}/index.m3u8"),
        duration_ms,
        mode: pipelines[0].name(),
        width: if copies { video.width } else { target.width },
        height: if copies { video.height } else { target.height },
        video_kbps: if copies { 0 } else { target.kbps },
    };
    let start_segment = plan.segment_at(millis_to_secs(request.start_ms));
    let job = Job {
        id,
        user_id: auth.user_id,
        media_file_id,
        file_key: format!("{}-{}", media_file_id.simple(), file.size_bytes),
        title: file.title,
        video,
        target,
        plan,
        audio,
        burn,
        pipelines,
        start_segment,
        source,
        confirmed: request.confirmed,
        local: home || request.near,
    };
    let session = state
        .transcode
        .insert(Session::new(job, state.transcode.cache(), root))
        .await;
    // `ffmpeg` gets going while the player loads.
    session.kick(&|| state.transcode.has_room(settings)).await;
    Ok(ApiSuccess::ok(response, request_id))
}

/// The output picture and the ways to get there, best first.
fn conversion(
    request: &CreateTranscodeRequest,
    found: &Capabilities,
    video: &Video,
    source_kbps: Option<u32>,
) -> (Target, Vec<Pipeline>) {
    let limits = Limits {
        height: request.height,
        video_kbps: request.video_kbps,
        max_fps: request.max_fps,
    };
    let cores = std::thread::available_parallelism().map_or(2, std::num::NonZero::get);
    let auto_height = if found.gpu.is_some() || cores >= 8 {
        1080
    } else {
        720
    };
    let target = Target::new(video, limits, auto_height, source_kbps);
    let mut pipelines = Pipeline::candidates(video, found.gpu.as_ref());
    // A subtitle can only be drawn into a picture that is encoded again.
    let untouched = limits == Limits::default() && request.subtitle_stream_index.is_none();
    if untouched && video.can_copy(&request.copy_codecs) {
        pipelines.insert(0, Pipeline::Copy);
    }
    (target, pipelines)
}

/// `GET /api/v1/playback/transcode/{session_id}/{name}`: `index.m3u8` or `{number}.ts`.
pub async fn transcode_file(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    connection: Connection,
    AxumPath((session_id, name)): AxumPath<(Uuid, String)>,
) -> Result<Response, ApiError> {
    let gone = || ApiError::not_found("转码会话已结束", request_id.as_str());
    let session = state
        .transcode
        .get(session_id)
        .filter(|session| session.job.user_id == auth.user_id)
        .ok_or_else(gone)?;
    let settings = load_settings(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    // The viewer may have left home since the session began.
    if !session.job.confirmed && state.transcode.must_confirm(settings, &connection).await {
        return Err(unconfirmed(&request_id));
    }
    // Access may have been taken away since the session began.
    playable(&state, &auth, session.job.media_file_id, &request_id).await?;
    let has_room = || state.transcode.has_room(settings);
    let failed = |err: SegmentError| match err {
        SegmentError::End => ApiError::new(
            StatusCode::GONE,
            "transcode-end",
            "播放结束",
            "TRANSCODE_END",
            "影片到这里就结束了",
            request_id.as_str(),
        ),
        SegmentError::Busy => busy(settings, &request_id),
        SegmentError::Failed(log) => {
            tracing::error!(title = %session.job.title, %log, "transcoding gave up");
            ApiError::conflict(
                "TRANSCODE_FAILED",
                "这个文件转码失败，详情见应用日志",
                request_id.as_str(),
            )
        }
        SegmentError::Timeout => ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "transcode-timeout",
            "转码超时",
            "TRANSCODE_TIMEOUT",
            "等待转码超时",
            request_id.as_str(),
        ),
    };

    if name == "index.m3u8" {
        let anchor = session.anchor(&has_room).await.map_err(failed)?;
        return Ok(reply(
            "application/vnd.apple.mpegurl",
            None,
            Body::from(session.job.plan.render(anchor)),
        ));
    }
    let index = name
        .strip_suffix(".ts")
        .and_then(|number| number.parse::<u32>().ok())
        .ok_or_else(gone)?;
    let path = session.segment(index, &has_room).await.map_err(failed)?;
    let segment = tokio::fs::File::open(path).await.map_err(|_| gone())?;
    let length = segment.metadata().await.map_err(|_| gone())?.len();
    Ok(reply(
        "video/mp2t",
        Some(length),
        Body::from_stream(tokio_util::io::ReaderStream::with_capacity(
            segment,
            64 * 1024,
        )),
    ))
}

/// `DELETE /api/v1/playback/transcode/{session_id}`
pub async fn close_transcode(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    AxumPath(session_id): AxumPath<Uuid>,
) -> ApiSuccess<()> {
    let own = state
        .transcode
        .get(session_id)
        .is_some_and(|session| session.job.user_id == auth.user_id);
    if own {
        state.transcode.close(session_id).await;
    }
    ApiSuccess::ok((), request_id)
}

/// `GET /api/v1/settings/transcoding`
pub async fn get_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    connection: Connection,
) -> Result<ApiSuccess<TranscodeSettingsResponse>, ApiError> {
    let settings = load_settings(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        describe(&state, settings, &connection).await,
        request_id,
    ))
}

/// `PUT /api/v1/settings/transcoding` saves the options and looks at the hardware again.
pub async fn update_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    admin: AdminUser,
    connection: Connection,
    Json(settings): Json<TranscodeSettings>,
) -> Result<ApiSuccess<TranscodeSettingsResponse>, ApiError> {
    let settings = settings.clamped();
    save_settings(state.db.pool(), settings, admin.0.user_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    state.transcode.apply(settings);
    state.transcode.redetect().await;
    Ok(ApiSuccess::ok(
        describe(&state, settings, &connection).await,
        request_id,
    ))
}

async fn describe(
    state: &AppState,
    settings: TranscodeSettings,
    connection: &Connection,
) -> TranscodeSettingsResponse {
    let detected = state.transcode.capabilities(settings.hardware).await;
    TranscodeSettingsResponse {
        viewer: state.transcode.locate(connection).await,
        settings,
        detected: (*detected).clone(),
        running: state.transcode.activity().await,
        cache_bytes: state.transcode.cache_bytes(),
    }
}

fn unconfirmed(request_id: &str) -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "forbidden",
        "权限不足",
        "TRANSCODE_CONFIRM",
        "不在家里的局域网，转码前需要确认",
        request_id,
    )
}

fn busy(settings: TranscodeSettings, request_id: &str) -> ApiError {
    ApiError::conflict(
        "TRANSCODE_BUSY",
        format!(
            "同时转码的影片已达上限（{} 部），请稍后再试",
            settings.max_jobs.max(1)
        ),
        request_id,
    )
}

fn reply(content_type: &'static str, length: Option<u64>, body: Body) -> Response {
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "private, no-store");
    if let Some(length) = length {
        builder = builder.header(header::CONTENT_LENGTH, length);
    }
    builder
        .body(body)
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn playable(
    state: &AppState,
    auth: &AuthUser,
    media_file_id: Uuid,
    request_id: &str,
) -> Result<PlayableFileInfo, ApiError> {
    let file = PlaybackRepo::get_playable_file(state.db.pool(), media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
        .ok_or_else(|| ApiError::not_found("未找到可播放的媒体文件", request_id))?;
    verify_library_access(&auth.allowed_library_ids, file.library_id, request_id)?;
    Ok(file)
}

/// Local files are read from disk; 115 files through Meridian's own play address, which applies
/// the viewer's account preference and keeps the link bound to `ffmpeg`'s `User-Agent`. The
/// streams picked from the probe only exist in the original.
fn source_input(state: &AppState, user_id: Uuid, file: &PlayableFileInfo) -> Result<Input, String> {
    if file.storage_account_id.is_none() && !file.local_or_strm_path.starts_with("115://") {
        return state
            .local_fs
            .ensure_file_in_sandbox(&file.local_or_strm_path)
            .map(|path| Input::Local(path.to_string_lossy().into_owned()))
            .map_err(|err| err.to_string());
    }
    let token = sign_playback_token(
        &state.vault,
        user_id,
        file.media_file_id,
        OffsetDateTime::now_utc().unix_timestamp(),
        PLAYBACK_TOKEN_TTL_SECS,
    );
    let name = encode_url_path_segment(&playable_file_name(file));
    Ok(Input::Http {
        url: format!(
            "http://127.0.0.1:{}/play/{token}/{name}?original=true",
            state.config.port
        ),
        user_agent: PROBE_USER_AGENT,
    })
}

/// The file's streams and duration, looked up now if that never happened.
async fn probed_streams(
    state: &AppState,
    file: &PlayableFileInfo,
    request_id: &str,
) -> Result<(Vec<MediaStreamRecord>, i64), ApiError> {
    let pool = state.db.pool();
    let load = || async {
        PlaybackRepo::list_streams_for_file(pool, file.media_file_id)
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))
    };
    let streams = load().await?;
    if let Some(duration) = file.duration_ms.filter(|d| *d > 0)
        && streams.iter().any(|s| s.stream_type == "video")
    {
        return Ok((streams, duration));
    }
    let record = MediaRepo::get_media_file(pool, file.media_file_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
        .ok_or_else(|| ApiError::not_found("未找到可播放的媒体文件", request_id))?;
    let probe = state.media_pipeline.probe_runner.probe_media_file(
        pool,
        &state.storage_pool,
        &state.local_fs,
        &record,
    );
    let probed = tokio::time::timeout(PROBE_TIMEOUT, probe)
        .await
        .map_err(|_| ApiError::conflict("TRANSCODE_UNAVAILABLE", "读取影片信息超时", request_id))?
        .map_err(|err| match err {
            // Names paths on the server, which are none of the viewer's business.
            MediaError::FfprobeFailed(detail) => {
                tracing::warn!(title = %file.title, %detail, "cannot read the streams to transcode");
                ApiError::conflict(
                    "TRANSCODE_UNAVAILABLE",
                    "影片文件读不出来，可能已损坏，无法转码",
                    request_id,
                )
            }
            err => ApiError::from_media(&err, request_id),
        })?;
    let duration = probed.duration_ms.filter(|d| *d > 0).ok_or_else(|| {
        ApiError::conflict(
            "TRANSCODE_UNAVAILABLE",
            "没有读到影片时长，无法转码",
            request_id,
        )
    })?;
    Ok((load().await?, duration))
}

/// Position of the wanted track among the audio tracks, else of the default one.
fn pick_audio(streams: &[MediaStreamRecord], wanted: Option<i32>) -> Option<usize> {
    let mut tracks: Vec<_> = streams
        .iter()
        .filter(|s| s.stream_type == "audio")
        .collect();
    tracks.sort_by_key(|s| s.stream_index);
    wanted
        .and_then(|index| tracks.iter().position(|s| s.stream_index == index))
        .or_else(|| tracks.iter().position(|s| s.is_default))
        .or_else(|| (!tracks.is_empty()).then_some(0))
}

/// The subtitle to draw into the picture, if one is wanted.
fn pick_burn(
    streams: &[MediaStreamRecord],
    wanted: Option<i32>,
    request_id: &str,
) -> Result<Option<Burn>, ApiError> {
    let Some(index) = wanted else {
        return Ok(None);
    };
    Burn::pick(streams, index).map(Some).ok_or_else(|| {
        ApiError::bad_request(
            "SUBTITLE_NOT_BURNABLE",
            "只有图形字幕可以烧录到画面里",
            request_id,
        )
    })
}

fn source_kbps(size_bytes: i64, duration_ms: i64) -> Option<u32> {
    // Bits per millisecond are kilobits per second.
    u32::try_from(size_bytes.checked_mul(8)? / duration_ms.max(1))
        .ok()
        .filter(|kbps| *kbps > 0)
}

#[allow(clippy::cast_precision_loss)] // Durations stay far below 2^52 ms.
fn millis_to_secs(ms: i64) -> f64 {
    ms.max(0) as f64 / 1000.0
}
