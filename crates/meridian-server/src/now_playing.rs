//! Who plays what right now, for the admin "播放状态" board.
//!
//! Filled from three places: every 302 / local stream (`deliver_playable_file`) notes the account
//! and route, every progress report notes the position, and Emby reports name the client. Entries
//! live in memory only; one without news for a few minutes and no open stream lease is dropped.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use meridian_db::{DbError, PlaybackRepo, StorageAndLibraryRepo, UserRepo};
use serde::Serialize;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::state::AppState;

/// An entry without reports or streams for this long is gone.
const STALE_AFTER: Duration = Duration::from_mins(3);
/// Even with an open lease, nothing heard for this long means the player left.
const GONE_AFTER: Duration = Duration::from_mins(30);

#[derive(Debug, Clone)]
struct Entry {
    user_id: Option<Uuid>,
    client: Option<String>,
    device: Option<String>,
    /// The player's own `User-Agent` on stream requests.
    user_agent: Option<String>,
    ip: Option<IpAddr>,
    account_id: Option<Uuid>,
    delivery: Option<&'static str>,
    started_at: OffsetDateTime,
    seen: Instant,
    position_ms: Option<i64>,
    duration_ms: Option<i64>,
    paused: bool,
}

impl Entry {
    fn new(user_id: Option<Uuid>) -> Self {
        Self {
            user_id,
            client: None,
            device: None,
            user_agent: None,
            ip: None,
            account_id: None,
            delivery: None,
            started_at: OffsetDateTime::now_utc(),
            seen: Instant::now(),
            position_ms: None,
            duration_ms: None,
            paused: false,
        }
    }
}

type Key = (String, Uuid);

static BOARD: LazyLock<Mutex<HashMap<Key, Entry>>> = LazyLock::new(Mutex::default);

fn board() -> std::sync::MutexGuard<'static, HashMap<Key, Entry>> {
    BOARD.lock().unwrap_or_else(PoisonError::into_inner)
}

fn user_of(client_key: &str) -> Option<Uuid> {
    Uuid::try_parse(client_key).ok()
}

/// A stream request was answered.
pub struct StreamNote<'a> {
    /// The user id, or a key for unsigned STRM playback.
    pub client_key: &'a str,
    pub media_file_id: Uuid,
    pub account_id: Option<Uuid>,
    pub delivery: &'static str,
    /// `None` for Meridian's own transcoder, which must not replace the viewer's details.
    pub viewer: Option<(&'a str, Option<IpAddr>)>,
}

pub fn note_stream(note: &StreamNote<'_>) {
    let mut board = board();
    let entry = board
        .entry((note.client_key.to_owned(), note.media_file_id))
        .or_insert_with(|| Entry::new(user_of(note.client_key)));
    entry.seen = Instant::now();
    if note.account_id.is_some() {
        entry.account_id = note.account_id;
    }
    if let Some((user_agent, ip)) = note.viewer {
        entry.delivery = Some(note.delivery);
        entry.user_agent = Some(user_agent.to_owned());
        if ip.is_some() {
            entry.ip = ip;
        }
    } else if entry.delivery.is_none() {
        entry.delivery = Some(note.delivery);
    }
}

/// A client named itself (Emby reports, a transcode request).
pub fn note_client(
    client_key: &str,
    media_file_id: Uuid,
    client: Option<&str>,
    device: Option<&str>,
    ip: Option<IpAddr>,
) {
    let mut board = board();
    let entry = board
        .entry((client_key.to_owned(), media_file_id))
        .or_insert_with(|| Entry::new(user_of(client_key)));
    entry.seen = Instant::now();
    let clean = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    if let Some(client) = clean(client) {
        entry.client = Some(client);
    }
    if let Some(device) = clean(device) {
        entry.device = Some(device);
    }
    if ip.is_some() {
        entry.ip = ip;
    }
}

/// A progress report. Returns whether this playback was not on the board before.
#[must_use]
pub fn note_beat(
    client_key: &str,
    media_file_id: Uuid,
    position_ms: i64,
    duration_ms: Option<i64>,
    paused: bool,
    stopped: bool,
) -> bool {
    let mut board = board();
    let key = (client_key.to_owned(), media_file_id);
    if stopped {
        board.remove(&key);
        return false;
    }
    let mut fresh = false;
    let entry = board.entry(key).or_insert_with(|| {
        fresh = true;
        Entry::new(user_of(client_key))
    });
    fresh |= entry.position_ms.is_none();
    entry.seen = Instant::now();
    entry.position_ms = Some(position_ms);
    if duration_ms.is_some() {
        entry.duration_ms = duration_ms;
    }
    entry.paused = paused;
    fresh
}

/// The stream `User-Agent` this user's player at `ip` used last, to fetch links it can use.
#[must_use]
pub fn stream_user_agent(user_id: Uuid, ip: Option<IpAddr>) -> Option<String> {
    board()
        .values()
        .filter(|e| e.user_id == Some(user_id) && e.user_agent.is_some())
        .filter(|e| ip.is_none() || e.ip == ip)
        .max_by_key(|e| e.seen)
        .and_then(|e| e.user_agent.clone())
}

/// The stream `User-Agent` of one playback, if seen.
#[must_use]
pub fn user_agent_of(client_key: &str, media_file_id: Uuid) -> Option<String> {
    board()
        .get(&(client_key.to_owned(), media_file_id))
        .and_then(|e| e.user_agent.clone())
}

/// Whether anybody is watching this file right now.
#[must_use]
pub fn is_playing(media_file_id: Uuid) -> bool {
    board()
        .iter()
        .any(|((_, id), e)| *id == media_file_id && e.seen.elapsed() < GONE_AFTER)
}

/// One row of the board.
#[derive(Debug, Serialize)]
pub struct NowPlayingRow {
    pub user_id: Option<Uuid>,
    pub username: Option<String>,
    pub client: Option<String>,
    pub device: Option<String>,
    pub ip: Option<String>,
    pub account_name: Option<String>,
    /// `direct` | `share` | `borrow` | `drive` | `local` | `transcode`
    pub delivery: &'static str,
    /// Target of a running transcode, e.g. `1080P · 8 Mbps`.
    pub transcode: Option<String>,
    pub media_file_id: Uuid,
    pub media_item_id: Option<Uuid>,
    pub title: String,
    pub episode: Option<String>,
    pub poster_path: Option<String>,
    pub position_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    /// `playing` | `paused` | `starting`
    pub state: &'static str,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    pub idle_secs: u64,
}

fn delivery_kind(delivery: Option<&str>) -> &'static str {
    match delivery {
        Some("p115-share-302") => "share",
        Some("p115-borrow-302") => "borrow",
        Some("drive-302") => "drive",
        Some("local") => "local",
        _ => "direct",
    }
}

/// Short client name from a `User-Agent`.
#[must_use]
pub fn client_label(user_agent: &str) -> String {
    const APPS: [(&str, &str); 14] = [
        ("Infuse", "Infuse"),
        ("VidHub", "VidHub"),
        ("Filmly", "网易爆米花"),
        ("SenPlayer", "SenPlayer"),
        ("Fileball", "Fileball"),
        ("Forward", "Forward"),
        ("Hills", "Hills"),
        ("Yamby", "Yamby"),
        ("Jellyfin", "Jellyfin"),
        ("Emby", "Emby"),
        ("Kodi", "Kodi"),
        ("mpv", "mpv"),
        ("VLC", "VLC"),
        ("AppleCoreMedia", "Apple 播放器"),
    ];
    if let Some((_, name)) = APPS.iter().find(|(needle, _)| {
        user_agent
            .to_ascii_lowercase()
            .contains(&needle.to_ascii_lowercase())
    }) {
        return (*name).to_owned();
    }
    let browser = if user_agent.contains("Edg/") {
        Some("Edge")
    } else if user_agent.contains("Firefox/") {
        Some("Firefox")
    } else if user_agent.contains("Chrome/") {
        Some("Chrome")
    } else if user_agent.contains("Safari/") {
        Some("Safari")
    } else {
        None
    };
    let system = [
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android"),
        ("Mac OS X", "macOS"),
        ("Windows", "Windows"),
        ("Linux", "Linux"),
    ]
    .iter()
    .find(|(needle, _)| user_agent.contains(needle))
    .map(|(_, name)| *name);
    match (browser, system) {
        (Some(b), Some(s)) => format!("{b} · {s}"),
        (Some(b), None) => b.to_owned(),
        _ => user_agent
            .split('/')
            .next()
            .unwrap_or(user_agent)
            .trim()
            .to_owned(),
    }
}

/// Current playbacks, newest first; stale entries are dropped on the way.
pub async fn snapshot(state: &AppState) -> Result<Vec<NowPlayingRow>, DbError> {
    let telemetry = state.storage_pool.telemetry();
    let entries: Vec<(Key, Entry)> = {
        let mut board = board();
        board.retain(|(_, file), e| {
            let quiet = e.seen.elapsed();
            quiet < STALE_AFTER || (quiet < GONE_AFTER && telemetry.is_streaming(*file))
        });
        board.iter().map(|(k, e)| (k.clone(), e.clone())).collect()
    };
    let transcodes = state.transcode.board();
    if entries.is_empty() && transcodes.is_empty() {
        return Ok(Vec::new());
    }

    let pool = state.db.pool();
    let accounts: HashMap<Uuid, String> = StorageAndLibraryRepo::list_storage_accounts(pool)
        .await?
        .into_iter()
        .map(|a| (a.id, a.display_name))
        .collect();
    let mut rows_by_key: HashMap<Key, Entry> = entries.into_iter().collect();
    for (user_id, file, _) in &transcodes {
        rows_by_key
            .entry((user_id.to_string(), *file))
            .or_insert_with(|| Entry::new(Some(*user_id)));
    }
    let file_ids: Vec<Uuid> = rows_by_key.keys().map(|(_, f)| *f).collect();
    let labels = PlaybackRepo::describe_files(pool, &file_ids).await?;
    let mut usernames: HashMap<Uuid, String> = HashMap::new();
    for user_id in rows_by_key.values().filter_map(|e| e.user_id) {
        if let std::collections::hash_map::Entry::Vacant(slot) = usernames.entry(user_id)
            && let Some(user) = UserRepo::find_by_id(pool, user_id).await?
        {
            slot.insert(user.username);
        }
    }

    let mut rows: Vec<NowPlayingRow> = rows_by_key
        .into_iter()
        .map(|((_, file), e)| {
            let label = labels.get(&file);
            let transcode = transcodes
                .iter()
                .find(|(u, f, _)| Some(*u) == e.user_id && *f == file)
                .map(|(_, _, target)| target.clone());
            let state = match (e.position_ms, e.paused) {
                (None, _) => "starting",
                (Some(_), true) => "paused",
                (Some(_), false) => "playing",
            };
            NowPlayingRow {
                user_id: e.user_id,
                username: e.user_id.and_then(|u| usernames.get(&u).cloned()),
                client: e
                    .client
                    .clone()
                    .or_else(|| e.user_agent.as_deref().map(client_label)),
                device: e.device.clone(),
                ip: e.ip.map(|ip| ip.to_canonical().to_string()),
                account_name: e.account_id.and_then(|a| accounts.get(&a).cloned()),
                delivery: if transcode.is_some() {
                    "transcode"
                } else {
                    delivery_kind(e.delivery)
                },
                transcode,
                media_file_id: file,
                media_item_id: label.map(|l| l.media_item_id),
                title: label.map_or_else(String::new, |l| l.title.clone()),
                episode: label.and_then(meridian_db::PlayingFileLabel::episode_label),
                poster_path: label.and_then(|l| l.poster_path.clone()),
                position_ms: e.position_ms,
                duration_ms: e.duration_ms.or_else(|| label.and_then(|l| l.duration_ms)),
                state,
                started_at: e.started_at,
                idle_secs: e.seen.elapsed().as_secs(),
            }
        })
        .collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.started_at));
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_labels_name_apps_and_browsers() {
        assert_eq!(client_label("Infuse-Direct/8.1"), "Infuse");
        assert_eq!(client_label("Filmly/2.6.17 (Android 9)"), "网易爆米花");
        assert_eq!(
            client_label(
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36"
            ),
            "Chrome · macOS"
        );
        assert_eq!(client_label("Lavf/61.1.100"), "Lavf");
    }

    #[test]
    fn board_follows_a_playback_from_stream_to_stop() {
        let user = Uuid::from_u128(7);
        let key = user.to_string();
        let file = Uuid::from_u128(99);
        let ip: IpAddr = "192.168.1.20".parse().unwrap();
        note_stream(&StreamNote {
            client_key: &key,
            media_file_id: file,
            account_id: Some(Uuid::from_u128(1)),
            delivery: "p115-borrow-302",
            viewer: Some(("Infuse-Direct/8.1", Some(ip))),
        });
        // The transcoder fetching the same file keeps the viewer's details.
        note_stream(&StreamNote {
            client_key: &key,
            media_file_id: file,
            account_id: Some(Uuid::from_u128(1)),
            delivery: "p115-302",
            viewer: None,
        });
        assert_eq!(
            stream_user_agent(user, Some(ip)).as_deref(),
            Some("Infuse-Direct/8.1")
        );
        assert_eq!(
            board().get(&(key.clone(), file)).unwrap().delivery,
            Some("p115-borrow-302")
        );
        assert!(note_beat(&key, file, 1_000, Some(60_000), false, false));
        assert!(!note_beat(&key, file, 2_000, None, true, false));
        assert!(board().get(&(key.clone(), file)).unwrap().paused);
        let _ = note_beat(&key, file, 3_000, None, false, true);
        assert!(!board().contains_key(&(key, file)));
    }
}
