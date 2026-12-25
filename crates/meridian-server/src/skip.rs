//! FR-05 skip intro / credits: loads one file's marker sources and resolves them.

use meridian_db::{DbError, PgPool, SkipRepo};
use meridian_media::skip::{SkipMarkers, SkipRule, SkipSources, resolve_skip_markers};
use serde_json::Value;
use uuid::Uuid;

fn rule(start: Option<i32>, end: Option<i32>, credits: Option<i32>) -> Option<SkipRule> {
    if start.is_none() && end.is_none() && credits.is_none() {
        return None;
    }
    Some(SkipRule {
        intro_start_ms: i64::from(start.unwrap_or(0)),
        intro_end_ms: i64::from(end.unwrap_or(0)),
        credits_ms: i64::from(credits.unwrap_or(0)),
    })
}

/// Resolves skip markers for a media file (episode markers → season rule → whole-work rule → chapters).
pub async fn markers_for_file(
    pool: &PgPool,
    media_file_id: Uuid,
) -> Result<Option<SkipMarkers>, DbError> {
    let Some(row) = SkipRepo::sources_for_file(pool, media_file_id).await? else {
        return Ok(None);
    };
    let chapters: Vec<Value> = row
        .chapters_json
        .as_ref()
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let episode_intro = match (row.ep_intro_start_ms, row.ep_intro_end_ms) {
        (Some(s), Some(e)) => Some((i64::from(s), i64::from(e))),
        _ => None,
    };
    Ok(resolve_skip_markers(&SkipSources {
        duration_ms: row.duration_ms,
        episode_intro,
        episode_credits_start_ms: row.ep_outro_start_ms.map(i64::from),
        season_rule: rule(
            row.season_intro_start_ms,
            row.season_intro_end_ms,
            row.season_credits_ms,
        ),
        item_rule: rule(
            row.item_intro_start_ms,
            row.item_intro_end_ms,
            row.item_credits_ms,
        ),
        chapters: &chapters,
    }))
}
