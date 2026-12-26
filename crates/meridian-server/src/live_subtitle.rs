//! The `简体中文（AI）` track the Web Cinema offers before anything has been translated.
//!
//! Picking it fills the video's Simplified Chinese subtitle the way the library preview
//! does ([`crate::subtitle_fill::fill_file`]) and answers once the result is stored. The
//! `<track>` element loads in the background, so the video plays meanwhile. One job runs
//! per video, and it finishes even when the viewer leaves, so the next play finds the
//! stored subtitle. Emby clients are not offered this track: several of them wait for every
//! subtitle before they start playing.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use axum::response::Response;
use meridian_db::{MediaStreamRecord, MediaSubtitleRecord, PlayableFileInfo, SubtitleRepo};
use meridian_media::subtitle_fill::{EmbeddedView, is_matroska, precheck};
use tokio::sync::watch;
use uuid::Uuid;

use crate::state::AppState;
use crate::subtitles::{readable, subtitle_response};

/// How a fill job ended: `Ok(Some(reason))` when it skipped the video.
type Finished = Option<Result<Option<String>, String>>;

/// Running jobs by media file.
static JOBS: LazyLock<Mutex<HashMap<Uuid, watch::Receiver<Finished>>>> =
    LazyLock::new(Mutex::default);

/// Whether the AI track is offered for `file` (stored as `file_name`): the same
/// [`precheck`] the fill runs first, on what the database knows.
#[must_use]
pub fn offers_track(
    file_name: &str,
    file: &PlayableFileInfo,
    streams: &[MediaStreamRecord],
    subtitles: &[MediaSubtitleRecord],
) -> bool {
    let matroska = is_matroska(file_name);
    let embedded: Vec<EmbeddedView<'_>> = streams
        .iter()
        .filter(|s| s.stream_type.eq_ignore_ascii_case("subtitle"))
        .map(|s| {
            EmbeddedView::from_stream(
                &s.codec_name,
                s.language.as_deref(),
                s.title.as_deref(),
                s.is_forced,
                matroska,
            )
        })
        .collect();
    let languages: Vec<Option<&str>> = subtitles
        .iter()
        .filter(|s| readable(file, s))
        .map(|s| s.language.as_deref())
        .collect();
    precheck(&languages, &embedded).is_none()
}

/// Serves the AI track of `file` as `WebVTT`, filling it first when nothing is stored yet.
///
/// # Errors
/// User-facing text when there is nothing to serve or translate.
pub async fn respond(state: &AppState, file: &PlayableFileInfo) -> Result<Response, String> {
    if let Some(response) = stored_chinese(state, file).await? {
        return Ok(response);
    }
    let mut finished = {
        let mut jobs = JOBS.lock().map_err(|_| "字幕任务表不可用".to_owned())?;
        if let Some(rx) = jobs.get(&file.media_file_id) {
            rx.clone()
        } else {
            let (tx, rx) = watch::channel(None);
            jobs.insert(file.media_file_id, rx.clone());
            let state = state.clone();
            let file_id = file.media_file_id;
            tokio::spawn(async move {
                let result = crate::subtitle_fill::fill_file(&state, file_id).await;
                match &result {
                    Ok(None) => tracing::info!(%file_id, "AI subtitle track stored"),
                    Ok(Some(reason)) => {
                        tracing::info!(%file_id, %reason, "AI subtitle track skipped");
                    }
                    Err(reason) => tracing::warn!(%file_id, %reason, "AI subtitle track failed"),
                }
                tx.send_replace(Some(result));
                if let Ok(mut jobs) = JOBS.lock() {
                    jobs.remove(&file_id);
                }
            });
            rx
        }
    };
    let result = finished
        .wait_for(Option::is_some)
        .await
        .map_err(|_| "字幕任务已中断".to_owned())?
        .clone()
        .unwrap_or(Ok(None));
    let skipped = result?;
    stored_chinese(state, file)
        .await?
        .ok_or_else(|| skipped.unwrap_or_else(|| "没有生成字幕".to_owned()))
}

/// The Chinese subtitle already stored for `file` (a sidecar or an earlier fill), as VTT.
async fn stored_chinese(
    state: &AppState,
    file: &PlayableFileInfo,
) -> Result<Option<Response>, String> {
    let subtitles = SubtitleRepo::list_for_file(state.db.pool(), file.media_file_id)
        .await
        .map_err(|err| err.to_string())?;
    let chinese = |s: &&MediaSubtitleRecord| {
        readable(file, s)
            && s.language
                .as_deref()
                .is_some_and(|l| l.starts_with("zh") && l != "zh-Hant")
    };
    let Some(sub) = subtitles
        .iter()
        .filter(chinese)
        .min_by_key(|s| s.language.as_deref() != Some("zh-Hans"))
    else {
        return Ok(None);
    };
    let text = state
        .media_pipeline
        .subtitle_text(file, sub)
        .await
        .map_err(|err| err.to_string())?;
    Ok(Some(subtitle_response(sub, "vtt", &text)))
}
