//! FR-05 sidecar subtitle delivery shared by the Web Cinema player and the Emby protocol.
//!
//! Subtitle text is fetched lazily on first use (local sandbox read, owned 115 pickcode, or share direct
//! link — all read-only), decoded to UTF-8, cached in `media_subtitles.content`, and converted per request.

use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::Response;
use meridian_db::{
    DbError, MediaSubtitleRecord, PlayableFileInfo, SubtitleRepo, parse_share_node_file_id,
};
use meridian_media::subtitle::{MAX_SUBTITLE_FETCH_BYTES, decode_subtitle_bytes, to_webvtt};
use serde::Serialize;
use uuid::Uuid;

use crate::error::ApiError;
use crate::state::AppState;

const SUBTITLE_FETCH_UA: &str = "Meridian-Subtitle/1.0";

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

/// Whether a sidecar's text can be read at all: cached, local, or with the 115 id its video
/// is reached by. Sidecars of a share saved into the drive keep the share id and lose the
/// share with it; such rows are left out of subtitle lists.
#[must_use]
pub fn readable(file: &PlayableFileInfo, sub: &MediaSubtitleRecord) -> bool {
    sub.fetched_at.is_some()
        || sub.local_path.is_some()
        || if file.is_zero_byte_share {
            sub.remote_id.as_deref().and_then(share_file_id).is_some()
        } else {
            sub.pickcode.is_some()
        }
}

/// A share file id, bare or as a share node id (`share:{code}:{id}`).
fn share_file_id(raw: &str) -> Option<u64> {
    raw.parse().ok().or_else(|| parse_share_node_file_id(raw))
}

/// Returns the decoded subtitle text, fetching and caching it on first use.
pub async fn load_subtitle_text(
    state: &AppState,
    file: &PlayableFileInfo,
    sub: &MediaSubtitleRecord,
    request_id: &str,
) -> Result<String, ApiError> {
    subtitle_text(state, file, sub)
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

/// Why a subtitle's text could not be read.
#[derive(Debug)]
pub enum SubtitleTextError {
    Db(DbError),
    /// The storage fetch failed; user-facing text.
    Fetch(String),
}

impl std::fmt::Display for SubtitleTextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(err) => write!(f, "{err}"),
            Self::Fetch(reason) => f.write_str(reason),
        }
    }
}

/// [`load_subtitle_text`] for background work: the cached text, or a read-only fetch
/// that is cached for the next caller.
pub async fn subtitle_text(
    state: &AppState,
    file: &PlayableFileInfo,
    sub: &MediaSubtitleRecord,
) -> Result<String, SubtitleTextError> {
    let pool = state.db.pool();
    if let Some(cached) = SubtitleRepo::get_content(pool, sub.id)
        .await
        .map_err(SubtitleTextError::Db)?
    {
        return Ok(cached);
    }
    match fetch_subtitle_bytes(state, file, sub).await {
        Ok(bytes) => {
            let text = decode_subtitle_bytes(&bytes);
            SubtitleRepo::store_content(pool, sub.id, &text)
                .await
                .map_err(SubtitleTextError::Db)?;
            Ok(text)
        }
        Err(reason) => {
            tracing::warn!(subtitle_id = %sub.id, %reason, "sidecar subtitle fetch failed");
            let _ = SubtitleRepo::record_fetch_error(pool, sub.id, &reason).await;
            Err(SubtitleTextError::Fetch(reason))
        }
    }
}

async fn fetch_subtitle_bytes(
    state: &AppState,
    file: &PlayableFileInfo,
    sub: &MediaSubtitleRecord,
) -> Result<Vec<u8>, String> {
    if let Some(local) = sub.local_path.as_deref() {
        let safe = state
            .local_fs
            .ensure_file_in_sandbox(local)
            .map_err(|err| err.to_string())?;
        let meta = tokio::fs::metadata(&safe)
            .await
            .map_err(|err| format!("读取本地字幕失败：{err}"))?;
        if meta.len() > MAX_SUBTITLE_FETCH_BYTES as u64 {
            return Err("字幕文件超过 10 MiB 上限".to_owned());
        }
        return tokio::fs::read(&safe)
            .await
            .map_err(|err| format!("读取本地字幕失败：{err}"));
    }

    let account_id = file
        .storage_account_id
        .ok_or_else(|| "字幕所属文件缺少 115 账号".to_owned())?;
    let direct = if file.is_zero_byte_share {
        let share_code = file
            .share_code
            .as_deref()
            .ok_or_else(|| "分享节点缺少分享码".to_owned())?;
        let file_id = sub
            .remote_id
            .as_deref()
            .and_then(share_file_id)
            .ok_or_else(|| "字幕缺少分享文件 ID".to_owned())?;
        state
            .storage_pool
            .resolve_share_direct_url(
                account_id,
                share_code,
                file.share_receive_code.as_deref(),
                file_id,
                SUBTITLE_FETCH_UA,
            )
            .await
    } else {
        let pickcode = sub
            .pickcode
            .as_deref()
            .ok_or_else(|| "字幕缺少 pickcode，请重新整理该影片".to_owned())?;
        state
            .storage_pool
            .resolve_direct_url(account_id, pickcode, SUBTITLE_FETCH_UA)
            .await
    }
    .map_err(|err| err.to_string())?;

    download_capped(&direct.url).await
}

async fn download_capped(url: &str) -> Result<Vec<u8>, String> {
    let client = meridian_core::outbound::shared_default_client()
        .map_err(|_| "无法创建下载客户端".to_owned())?;
    let mut response = client
        .get(url)
        .timeout(std::time::Duration::from_secs(30))
        .header(header::USER_AGENT, SUBTITLE_FETCH_UA)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|err| format!("下载字幕失败：{}", err.without_url()))?;
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| format!("下载字幕失败：{}", err.without_url()))?
    {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_SUBTITLE_FETCH_BYTES {
            return Err("字幕文件超过 10 MiB 上限".to_owned());
        }
    }
    Ok(body)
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
