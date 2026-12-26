//! FR-05 sidecar subtitle delivery shared by the Web Cinema player and the Emby protocol.
//!
//! The text comes from [`meridian_media::subtitle_files`] and is converted per request.

use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::Response;
use meridian_db::{MediaSubtitleRecord, PlayableFileInfo};
use meridian_media::subtitle::to_webvtt;
pub use meridian_media::subtitle_files::{SubtitleTextError, readable};
use serde::Serialize;
use uuid::Uuid;

use crate::error::ApiError;
use crate::state::AppState;

/// Subtitle entry exposed to the Web Cinema player.
#[derive(Debug, Serialize)]
pub struct SessionSubtitle {
    pub id: Uuid,
    pub label: String,
    pub language: Option<String>,
    pub format: String,
    pub is_default: bool,
    pub url: String,
}

/// Returns the decoded subtitle text, fetching and caching it on first use.
pub async fn load_subtitle_text(
    state: &AppState,
    file: &PlayableFileInfo,
    sub: &MediaSubtitleRecord,
    request_id: &str,
) -> Result<String, ApiError> {
    state
        .media_pipeline
        .subtitle_text(file, sub)
        .await
        .map_err(|err| match err {
            SubtitleTextError::Db(err) => ApiError::from_db(&err, request_id),
            SubtitleTextError::Fetch(reason) => ApiError::new(
                StatusCode::BAD_GATEWAY,
                "subtitle-unavailable",
                "字幕暂不可用",
                "SUBTITLE_UNAVAILABLE",
                reason,
                request_id,
            ),
        })
}

/// Renders subtitle text as `wanted` (`vtt`, or the original `srt` / `ass` / `ssa`); unknown targets fall back to VTT.
#[must_use]
pub fn subtitle_response(sub: &MediaSubtitleRecord, wanted: &str, text: &str) -> Response {
    let wanted = wanted.to_ascii_lowercase();
    let (body, content_type) = if wanted != "vtt" && wanted == sub.format {
        let mime = match sub.format.as_str() {
            "srt" => "application/x-subrip; charset=utf-8",
            "ass" | "ssa" => "text/x-ssa; charset=utf-8",
            _ => "text/plain; charset=utf-8",
        };
        (text.to_owned(), mime)
    } else {
        (to_webvtt(&sub.format, text), "text/vtt; charset=utf-8")
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "private, max-age=3600")
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}
