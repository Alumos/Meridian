//! Turns server events into notifications for notifier plugins and sanitized events for
//! event-hook plugins.
//!
//! - `media.indexed`: once organizing has finished (or indexing has been quiet for two
//!   minutes while it still runs), one card per work indexed since the last announcement (artwork, `TMDb` id, seasons and episodes, quality, ingest
//!   mode, overview), so a whole series is one notification; one digest when many arrived;
//! - `request.created`: a family member asked for a title;
//! - `workflow.failed`: a workflow run ended in failure.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use meridian_db::{IndexedCardRow, OrganizeRepo, PluginInstanceRecord, WorkflowRepo};
use meridian_media::probe::audio_label;
use meridian_plugin_host::{
    MediaCard, MediaSpecs, NOTIFY_TOPIC_KEYS, Notification, TELEGRAM_PLUGIN_ID,
    instance_permissions,
};
use meridian_plugin_sdk::PluginCapability;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

use crate::requests::season_name;
use crate::routes::emby::language_label;
use crate::state::AppState;
use crate::telegram::render::human_size;

const INDEXED_POLL: Duration = Duration::from_secs(15);
/// With no scan or workflow left to run, indexing must be quiet this long before works are
/// announced.
const INDEXED_IDLE_SETTLE: Duration = Duration::from_secs(10);
/// While organizing still runs, indexing must be quiet this long, so a series organized
/// over many minutes becomes one notification.
const INDEXED_SETTLE: Duration = Duration::from_mins(2);
/// Announce anyway once works have waited this long.
const INDEXED_MAX_HOLD: Duration = Duration::from_mins(30);
const INDEXED_MAX_LINES: usize = 8;
/// Titles handed to channels that lay a digest out as a table.
const INDEXED_MAX_DIGEST: usize = 20;
/// Up to this many works indexed within one poll each get their own card.
const INDEXED_MAX_CARDS: usize = 6;

fn opted_in(inst: &PluginInstanceRecord, topic: &str) -> bool {
    let Some((_, key)) = NOTIFY_TOPIC_KEYS.iter().find(|(t, _)| *t == topic) else {
        return true;
    };
    inst.config_json
        .get(*key)
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Result of delivering one notification through one notifier instance.
pub struct Delivery {
    pub plugin: String,
    pub result: Result<(), String>,
}

/// Sends `msg` to every enabled notifier instance opted into `msg.topic` and to every
/// event-hook instance subscribed to it, without waiting for the deliveries.
pub fn notify(state: &AppState, msg: Notification) {
    notify_in_order(state, vec![msg]);
}

/// Sends several notifications one after another, keeping their order on every channel.
pub fn notify_in_order(state: &AppState, msgs: Vec<Notification>) {
    let state = state.clone();
    tokio::spawn(async move {
        for msg in msgs {
            for d in deliver_all(&state, &msg, None).await {
                if let Err(err) = d.result {
                    tracing::warn!(plugin = %d.plugin, error = %err, "notification not delivered");
                }
            }
        }
    });
}

/// Delivers `msg` and waits for every notifier. With `only`, just that instance is used
/// and topic opt-in is ignored (the caller picked the channel explicitly).
pub async fn deliver_all(
    state: &AppState,
    msg: &Notification,
    only: Option<Uuid>,
) -> Vec<Delivery> {
    let runtime = &state.plugin_runtime;
    let notifiers = match runtime.enabled_with(PluginCapability::Notifier).await {
        Ok(list) => list,
        Err(err) => {
            tracing::warn!(error = %err, "notify: cannot list notifier plugins");
            return Vec::new();
        }
    };
    let mut handles = Vec::new();
    for inst in notifiers {
        let selected = match only {
            Some(id) => inst.id == id,
            None => opted_in(&inst, &msg.topic),
        };
        if !selected {
            continue;
        }
        let runtime = runtime.clone();
        let msg = msg.clone();
        let state = state.clone();
        handles.push(tokio::spawn(async move {
            let result = if inst.plugin_id == TELEGRAM_PLUGIN_ID {
                crate::telegram::deliver(&state, &inst, &msg).await
            } else {
                runtime
                    .deliver(&inst, &msg)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            };
            Delivery {
                plugin: inst.display_name,
                result,
            }
        }));
    }

    if only.is_none()
        && let Ok(hooks) = runtime.enabled_with(PluginCapability::EventHook).await
    {
        let occurred = OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .unwrap_or_default();
        let payload = json!({ "title": msg.title, "body": msg.body, "level": msg.level });
        for inst in hooks {
            if !instance_permissions(&inst).events.contains(&msg.topic) {
                continue;
            }
            let runtime = runtime.clone();
            let (topic, occurred, payload) = (msg.topic.clone(), occurred.clone(), payload.clone());
            tokio::spawn(async move {
                if let Err(err) = runtime.on_event(&inst, &topic, &occurred, &payload).await {
                    tracing::warn!(plugin = %inst.display_name, error = %err, "event hook failed");
                }
            });
        }
    }

    let mut out = Vec::new();
    for h in handles {
        if let Ok(d) = h.await {
            out.push(d);
        }
    }
    out
}

pub(crate) fn poster_url(path: Option<&str>) -> Option<String> {
    let path = path?.trim();
    if path.starts_with("http://") || path.starts_with("https://") {
        Some(path.to_owned())
    } else if path.starts_with('/') {
        Some(format!("https://image.tmdb.org/t/p/w780{path}"))
    } else {
        None
    }
}

/// A cached image id (`SHA-256` hex) as stored in `poster_path`/`backdrop_path`.
fn image_id(path: Option<&str>) -> Option<String> {
    let path = path?.trim();
    meridian_media::scrape::imagestore::is_valid_sha256_hex(path).then(|| path.to_owned())
}

/// Seasons and episode count from `season * 10000 + episode` keys:
/// `S01 E01–E12 · 12 集` for one season, `S01–S05 · 5 季 · 86 集` for several.
fn episode_summary(keys: &[i32]) -> Option<String> {
    let mut keys = keys.to_vec();
    keys.sort_unstable();
    keys.dedup();
    if keys.is_empty() {
        return None;
    }
    let mut seasons: Vec<i32> = keys.iter().map(|k| k / 10_000).collect();
    seasons.dedup();
    let count = keys.len();
    if let [season] = seasons[..] {
        let eps: Vec<i32> = keys.iter().map(|k| k % 10_000).collect();
        let ranges = ranges(&eps, |n| format!("E{n:02}"));
        return Some(format!("S{season:02} {ranges} · {count} 集"));
    }
    let ranges = ranges(&seasons, |n| format!("S{n:02}"));
    Some(format!("{ranges} · {} 季 · {count} 集", seasons.len()))
}

/// `E01–E03, E05` from a sorted, deduplicated list.
fn ranges(nums: &[i32], label: impl Fn(i32) -> String) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < nums.len() {
        let mut j = i;
        while j + 1 < nums.len() && nums[j + 1] == nums[j] + 1 {
            j += 1;
        }
        parts.push(if j > i {
            format!("{}–{}", label(nums[i]), label(nums[j]))
        } else {
            label(nums[i])
        });
        i = j + 1;
    }
    parts.join(", ")
}

fn spec(row: &IndexedCardRow, key: &str) -> Option<String> {
    row.spec_tags
        .as_ref()?
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[allow(clippy::cast_precision_loss)]
fn media_specs(row: &IndexedCardRow) -> MediaSpecs {
    let bit_rate = row.bit_rate.filter(|b| *b > 0).or_else(|| {
        let (size, ms) = (row.size_bytes?, row.duration_ms?);
        (size > 0 && ms > 0).then(|| size.saturating_mul(8_000) / ms)
    });
    let audio = match row.audio_codec.as_deref() {
        Some(codec) => {
            let format = audio_label(
                codec,
                row.audio_profile.as_deref(),
                row.audio_layout.as_deref(),
                row.audio_channels,
            );
            let language = row.audio_language.as_deref().and_then(language_label);
            Some(match language {
                Some(l) => format!("{l} · {format}"),
                None => format,
            })
        }
        None => spec(row, "audio_codec").map(|a| a.replace('.', " ")),
    };
    MediaSpecs {
        resolution: spec(row, "resolution").or_else(|| {
            row.video_height.map(|h| match h {
                h if h >= 2000 => "2160p".to_owned(),
                h if h >= 1000 => "1080p".to_owned(),
                h if h >= 700 => "720p".to_owned(),
                h => format!("{h}p"),
            })
        }),
        source: spec(row, "source"),
        video_codec: spec(row, "video_codec")
            .or_else(|| row.video_codec.as_deref().map(str::to_uppercase)),
        dynamic_range: spec(row, "dynamic_range")
            .or_else(|| row.dynamic_range.clone())
            .filter(|d| !d.eq_ignore_ascii_case("sdr")),
        audio,
        subtitles: subtitle_summary(&row.subtitle_languages, &row.subtitle_titles)
            .or_else(|| spec(row, "subtitle_tag")),
        bit_rate: bit_rate.map(|bps| format!("{:.1} Mb/s", bps as f64 / 1_000_000.0)),
        size: row
            .total_bytes
            .or(row.size_bytes)
            .and_then(|s| u64::try_from(s).ok())
            .filter(|s| *s > 0)
            .map(human_size),
    }
}

/// Languages of the subtitle streams, Chinese first: `简中 · 繁中 · 英语`.
fn subtitle_summary(languages: &[String], titles: &[String]) -> Option<String> {
    const MAX_SHOWN: usize = 4;
    let mut chinese: Vec<&str> = Vec::new();
    let mut others: Vec<String> = Vec::new();
    for (i, code) in languages.iter().enumerate() {
        let title = titles.get(i).map(|t| t.to_lowercase()).unwrap_or_default();
        let label = language_label(code);
        let marked = |keys: &[&str]| keys.iter().any(|k| title.contains(k));
        let simplified = marked(&["简", "chs", "simplified", "hans"]);
        let traditional = marked(&["繁", "cht", "traditional", "hant"]);
        if simplified || traditional || label.as_deref() == Some("中文") {
            let name = match (simplified, traditional) {
                (true, false) => "简中",
                (false, true) => "繁中",
                _ => "中文",
            };
            if !chinese.contains(&name) {
                chinese.push(name);
            }
        } else if let Some(label) = label
            && !others.contains(&label)
        {
            others.push(label);
        }
    }
    let all: Vec<String> = chinese
        .into_iter()
        .map(str::to_owned)
        .chain(others)
        .collect();
    if all.is_empty() {
        return None;
    }
    let shown = all[..all.len().min(MAX_SHOWN)].join(" · ");
    Some(if all.len() > MAX_SHOWN {
        format!("{shown} 等 {} 种", all.len())
    } else {
        shown
    })
}

/// The facts as one list, in display order.
fn quality_facts(specs: &MediaSpecs) -> Vec<String> {
    [
        &specs.resolution,
        &specs.source,
        &specs.video_codec,
        &specs.dynamic_range,
        &specs.audio,
        &specs.bit_rate,
        &specs.size,
    ]
    .into_iter()
    .flatten()
    .cloned()
    .collect()
}

/// Builds the structured card of one newly indexed work.
#[must_use]
pub fn media_card(row: &IndexedCardRow) -> MediaCard {
    let wide = row.backdrop_path.as_deref().or(row.poster_path.as_deref());
    let specs = media_specs(row);
    MediaCard {
        kind: row.media_kind.clone(),
        title: row.title.clone(),
        original_title: row
            .original_title
            .clone()
            .filter(|o| !o.trim().is_empty() && o.trim() != row.title.trim()),
        year: row.release_year.and_then(|y| u16::try_from(y).ok()),
        tmdb_id: (row.media_source == "tmdb").then(|| row.media_external_id.clone()),
        rating: row.rating_tmdb.filter(|r| *r > 0.0),
        genres: row
            .genres
            .as_ref()
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .take(3)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        episodes: if row.media_kind == "movie" {
            None
        } else {
            episode_summary(&row.episode_keys)
        },
        quality: quality_facts(&specs),
        specs,
        ingest: Some(
            match row.ingest.as_str() {
                "share" => "分享入库",
                "cloud" => "转存入库",
                _ => "本地入库",
            }
            .to_owned(),
        ),
        overview: row
            .overview
            .as_deref()
            .map(str::trim)
            .filter(|o| !o.is_empty())
            .map(str::to_owned),
        image_url: poster_url(wide),
        image_id: image_id(row.backdrop_path.as_deref())
            .or_else(|| image_id(row.poster_path.as_deref())),
        library: Some(row.library_name.clone()),
    }
}

pub(crate) fn truncate_ellipsis(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn shorten(text: &str, max_chars: usize) -> String {
    truncate_ellipsis(text, max_chars)
}

pub(crate) fn ingest_label(is_movie: bool) -> &'static str {
    if is_movie {
        "新片入库"
    } else {
        "剧集更新"
    }
}

/// Heading of a card: `挽救计划 (2026)`.
fn card_heading(card: &MediaCard) -> String {
    match card.year {
        Some(y) => format!("{} ({y})", card.title),
        None => card.title.clone(),
    }
}

/// Plain-text body of a card for channels without rich layout.
fn card_text(card: &MediaCard) -> String {
    let mut lines = Vec::new();
    if let Some(o) = &card.original_title {
        lines.push(o.clone());
    }
    let mut facts = Vec::new();
    if let Some(id) = &card.tmdb_id {
        facts.push(format!("TMDB {id}"));
    }
    if let Some(r) = card.rating {
        facts.push(format!("评分 {r:.1}"));
    }
    if !card.genres.is_empty() {
        facts.push(card.genres.join(" / "));
    }
    if !facts.is_empty() {
        lines.push(facts.join(" · "));
    }
    if let Some(e) = &card.episodes {
        lines.push(e.clone());
    }
    if !card.quality.is_empty() {
        lines.push(card.quality.join(" · "));
    }
    let place: Vec<&str> = [card.ingest.as_deref(), card.library.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    if !place.is_empty() {
        lines.push(place.join(" · "));
    }
    if let Some(o) = &card.overview {
        lines.push(String::new());
        lines.push(shorten(o, 160));
    }
    lines.join("\n")
}

/// Notification of one newly indexed work.
#[must_use]
pub fn indexed_notification(card: MediaCard) -> Notification {
    let label = ingest_label(card.kind == "movie");
    Notification {
        topic: "media.indexed".to_owned(),
        title: format!("{label}：{}", card_heading(&card)),
        body: card_text(&card),
        poster_url: card.image_url.clone(),
        level: "info".to_owned(),
        card: Some(card),
        digest: Vec::new(),
        requests: Vec::new(),
    }
}

/// Works indexed after `since`, newest first.
async fn indexed_rows(state: &AppState, since: OffsetDateTime) -> Option<Vec<IndexedCardRow>> {
    match OrganizeRepo::indexed_cards_since(state.db.pool(), since, 50).await {
        Ok(rows) => Some(rows),
        Err(err) => {
            tracing::warn!(error = %err, "notify: cannot read indexed items");
            None
        }
    }
}

/// Whether pending indexed works should be announced now: shortly after organizing has
/// finished, after [`INDEXED_SETTLE`] of quiet while it still runs, or after
/// [`INDEXED_MAX_HOLD`] so a long bulk run still reports.
fn indexed_ready(
    latest: OffsetDateTime,
    now: OffsetDateTime,
    held_for: std::time::Duration,
    busy: bool,
) -> bool {
    let quiet = now - latest;
    quiet >= INDEXED_SETTLE
        || (!busy && quiet >= INDEXED_IDLE_SETTLE)
        || held_for >= INDEXED_MAX_HOLD
}

/// One card per work, or a single digest when a bulk run indexed many at once.
fn indexed_notifications(rows: &[IndexedCardRow]) -> Vec<Notification> {
    if rows.len() <= INDEXED_MAX_CARDS {
        return rows
            .iter()
            .rev()
            .map(|r| indexed_notification(media_card(r)))
            .collect();
    }
    let mut body = String::new();
    for row in rows.iter().take(INDEXED_MAX_LINES) {
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&row.title);
        if let Some(year) = row.release_year {
            let _ = write!(body, "（{year}）");
        }
        if row.media_kind != "movie"
            && let Some(eps) = episode_summary(&row.episode_keys)
        {
            let _ = write!(body, " · {eps}");
        }
    }
    if rows.len() > INDEXED_MAX_LINES {
        let _ = write!(body, "\n等 {} 部", rows.len());
    }
    let first = rows.first();
    vec![Notification {
        topic: "media.indexed".to_owned(),
        title: format!("新入库 {} 部", rows.len()),
        body,
        poster_url: first.and_then(|r| poster_url(r.poster_path.as_deref())),
        level: "info".to_owned(),
        card: None,
        digest: rows
            .iter()
            .take(INDEXED_MAX_DIGEST)
            .map(media_card)
            .collect(),
        requests: Vec::new(),
    }]
}

async fn workflow_failed(state: &AppState, data: &Value) -> Option<Notification> {
    if data.get("status").and_then(Value::as_str) != Some("failed") {
        return None;
    }
    let run_id = data.get("run_id")?.as_str()?.parse::<Uuid>().ok()?;
    let run = WorkflowRepo::get_run(state.db.pool(), run_id)
        .await
        .ok()??;
    let wf = WorkflowRepo::get(state.db.pool(), run.workflow_id)
        .await
        .ok()??;
    Some(Notification {
        topic: "workflow.failed".to_owned(),
        title: format!("工作流「{}」运行失败", wf.name),
        body: run.summary.unwrap_or_default(),
        level: "warning".to_owned(),
        ..Notification::default()
    })
}

fn request_created(data: &Value) -> Option<Notification> {
    let text = |key: &str| data.get(key).and_then(Value::as_str);
    let title = text("title")?;
    let seasons: Vec<i32> = data
        .get("seasons")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| i32::try_from(s.as_i64()?).ok())
        .collect();
    let requests = data
        .get("request_ids")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, id)| {
            let season = seasons.get(i).copied();
            let name = season.map(season_name).unwrap_or_default();
            Some((Uuid::try_parse(id.as_str()?).ok()?, name))
        })
        .collect();
    let mut body = format!("《{title}》");
    if let Some(year) = data.get("year").and_then(Value::as_i64) {
        let _ = write!(body, "({year})");
    }
    if !seasons.is_empty() {
        let names: Vec<String> = seasons.into_iter().map(season_name).collect();
        let _ = write!(body, " {}", names.join("、"));
    }
    if let Some(note) = text("note") {
        let _ = write!(body, "\n{note}");
    }
    Some(Notification {
        topic: "request.created".to_owned(),
        title: format!("{} 求片", text("requester").unwrap_or("家人")),
        body,
        poster_url: poster_url(text("poster_path")),
        level: "info".to_owned(),
        requests,
        ..Notification::default()
    })
}

/// Starts the dispatcher task.
pub fn spawn_notification_dispatcher(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        let mut events = state.event_bus.subscribe();
        let mut watermark = OffsetDateTime::now_utc();
        // When the first not-yet-announced indexed work was seen.
        let mut held_since: Option<Instant> = None;
        let mut ticker = tokio::time::interval(INDEXED_POLL);
        ticker.tick().await;
        loop {
            tokio::select! {
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let Some(rows) = indexed_rows(&state, watermark).await else { continue };
                    let Some(latest) = rows.iter().map(|r| r.last_at).max() else {
                        held_since = None;
                        continue;
                    };
                    let held_for = held_since.get_or_insert_with(Instant::now).elapsed();
                    let now = OffsetDateTime::now_utc();
                    // Only ask whether organizing is still running when that decides it.
                    let busy = now - latest < INDEXED_SETTLE
                        && OrganizeRepo::ingest_busy(state.db.pool()).await.unwrap_or(true);
                    if indexed_ready(latest, now, held_for, busy) {
                        watermark = latest;
                        held_since = None;
                        let msgs = indexed_notifications(&rows);
                        crate::assistant::announce_indexed(&state, &msgs);
                        notify_in_order(&state, msgs);
                    }
                }
                received = events.recv() => {
                    let evt = match received {
                        Ok(evt) => evt,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    };
                    let msg = match evt.event.as_str() {
                        "request.created" => request_created(&evt.data),
                        "workflow.run.updated" => workflow_failed(&state, &evt.data).await,
                        _ => None,
                    };
                    if let Some(msg) = msg {
                        notify(&state, msg);
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_names_who_wants_what() {
        let id = Uuid::now_v7();
        let msg = request_created(&json!({
            "request_ids": [id, Uuid::now_v7()], "requester": "小明", "title": "沙丘：预言",
            "year": 2024, "seasons": [1, 0], "note": "要国语", "poster_path": "/p.jpg"
        }))
        .unwrap();
        assert_eq!(msg.title, "小明 求片");
        assert_eq!(msg.body, "《沙丘：预言》(2024) 第 1 季、特别篇\n要国语");
        assert_eq!(msg.requests[0], (id, "第 1 季".to_owned()));
        assert_eq!(msg.requests.len(), 2);
    }

    #[test]
    fn one_season_lists_episode_ranges() {
        assert_eq!(
            episode_summary(&[10_003, 10_001, 10_002, 10_005]).as_deref(),
            Some("S01 E01–E03, E05 · 4 集")
        );
    }

    #[test]
    fn subtitles_list_chinese_first_and_once() {
        let of = |tracks: &[(&str, &str)]| {
            let (languages, titles): (Vec<String>, Vec<String>) = tracks
                .iter()
                .map(|(l, t)| ((*l).to_owned(), (*t).to_owned()))
                .unzip();
            subtitle_summary(&languages, &titles)
        };
        assert_eq!(
            of(&[
                ("en", ""),
                ("zh", "简英双语"),
                ("zh", "繁體中文"),
                ("zh", "简体中文"),
                ("", ""),
            ])
            .as_deref(),
            Some("简中 · 繁中 · 英语")
        );
        assert_eq!(of(&[("zh", "")]).as_deref(), Some("中文"));
        assert_eq!(
            of(&[("en", ""), ("fr", ""), ("de", ""), ("es", ""), ("it", "")]).as_deref(),
            Some("英语 · 法语 · 德语 · 西班牙语 等 5 种")
        );
        assert_eq!(of(&[]), None);
    }

    #[test]
    fn several_seasons_collapse_to_season_ranges() {
        let keys: Vec<i32> = (1..=5)
            .flat_map(|s| (1..=10).map(move |e| s * 10_000 + e))
            .chain([70_001])
            .collect();
        assert_eq!(
            episode_summary(&keys).as_deref(),
            Some("S01–S05, S07 · 6 季 · 51 集")
        );
        assert_eq!(episode_summary(&[]), None);
    }

    #[test]
    fn waits_for_quiet_or_max_hold() {
        let now = OffsetDateTime::now_utc();
        let busy = now - time::Duration::seconds(30);
        let quiet = now - time::Duration::minutes(3);
        let just_now = now - time::Duration::seconds(5);
        assert!(!indexed_ready(busy, now, Duration::from_mins(5), true));
        assert!(indexed_ready(quiet, now, Duration::ZERO, true));
        assert!(indexed_ready(busy, now, INDEXED_MAX_HOLD, true));
        // Organizing is done: announce right away, but not mid-write.
        assert!(indexed_ready(busy, now, Duration::ZERO, false));
        assert!(!indexed_ready(just_now, now, Duration::ZERO, false));
    }
}
