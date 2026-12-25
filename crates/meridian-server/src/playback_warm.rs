//! Prepares a playback before the player asks for it.
//!
//! Opening a detail page or starting an episode says what will be played next. Running the
//! account choice right then — borrowing a copy when the user's own account lacks the file and
//! caching the direct link for the player's `User-Agent` — leaves `/play` with nothing to ask
//! 115, so it answers from the database and cache alone.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use meridian_db::{PlaybackRepo, UserRepo};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::playback_pool::{PoolCaller, warm_from_pool};
use crate::state::AppState;

/// The same file is prepared for the same user at most this often.
const AGAIN_AFTER: Duration = Duration::from_mins(10);
/// At most this many preparations per user per minute: a client syncing its library opens
/// every detail page.
const PER_MINUTE: usize = 3;
/// Preparations run at most this many at once; more are skipped, not queued.
static RUNNING: Semaphore = Semaphore::const_new(2);
static RECENT: LazyLock<Mutex<HashMap<(Uuid, Uuid), Instant>>> = LazyLock::new(Mutex::default);

/// Who the playback is for.
#[derive(Debug, Clone)]
pub struct Viewer {
    pub user_id: Uuid,
    pub personal_account_id: Option<Uuid>,
    pub policy: String,
}

impl Viewer {
    fn caller(&self) -> PoolCaller {
        PoolCaller {
            personal_account_id: self.personal_account_id,
            strict_personal: self.policy.trim() == "strict",
            client_key: self.user_id.to_string(),
        }
    }
}

/// The `User-Agent` to fetch links for: the one this user's player at `ip` streamed with last,
/// else the one asking now.
#[must_use]
pub fn player_user_agent(user_id: Uuid, ip: Option<IpAddr>, asking: &str) -> String {
    crate::now_playing::stream_user_agent(user_id, ip).unwrap_or_else(|| asking.to_owned())
}

fn claim(user_id: Uuid, media_file_id: Uuid) -> bool {
    let mut recent = RECENT.lock().unwrap_or_else(PoisonError::into_inner);
    recent.retain(|_, at| at.elapsed() < AGAIN_AFTER);
    let this_minute = recent
        .iter()
        .filter(|((user, _), at)| *user == user_id && at.elapsed() < Duration::from_mins(1))
        .count();
    if this_minute >= PER_MINUTE || recent.contains_key(&(user_id, media_file_id)) {
        return false;
    }
    recent.insert((user_id, media_file_id), Instant::now());
    true
}

fn release(user_id: Uuid, media_file_id: Uuid) {
    RECENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&(user_id, media_file_id));
}

/// Prepares one file in the background. `borrow` allows an instant-upload copy for it, which
/// only a person's clear intent should cause (a detail page in the browser, the next episode).
pub fn warm_file(
    state: &AppState,
    viewer: Viewer,
    media_file_id: Uuid,
    user_agent: String,
    borrow: bool,
) {
    if !claim(viewer.user_id, media_file_id) {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let Ok(_permit) = RUNNING.try_acquire() else {
            release(viewer.user_id, media_file_id);
            return;
        };
        let started = Instant::now();
        let file = match PlaybackRepo::get_playable_file(state.db.pool(), media_file_id).await {
            Ok(Some(file)) if !crate::cloud_drive::is_drive_file(&file) => file,
            _ => return,
        };
        match warm_from_pool(&state, &file, &viewer.caller(), &user_agent, borrow).await {
            Ok(()) => tracing::debug!(
                file_id = %media_file_id,
                elapsed_ms = started.elapsed().as_millis(),
                "playback prepared ahead"
            ),
            Err(err) => {
                tracing::debug!(file_id = %media_file_id, error = %err.detail, "playback preparation failed");
            }
        }
    });
}

/// Prepares what a detail page would play: the film's best file, or the series' next episode.
#[allow(clippy::too_many_arguments)]
pub fn warm_item(
    state: &AppState,
    viewer: Viewer,
    allowed_library_ids: Vec<Uuid>,
    media_item_id: Uuid,
    best_file: Option<Uuid>,
    is_series: bool,
    user_agent: String,
    borrow: bool,
) {
    if !is_series {
        if let Some(file) = best_file {
            warm_file(state, viewer, file, user_agent, borrow);
        }
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        if let Ok(Some(next)) = PlaybackRepo::next_up_for_series(
            state.db.pool(),
            viewer.user_id,
            &allowed_library_ids,
            media_item_id,
        )
        .await
        {
            warm_file(&state, viewer, next.media_file_id, user_agent, borrow);
        }
    });
}

/// Called when an episode starts: prepares the one after it with the player's own agent.
pub fn warm_next_episode(state: &AppState, client_key: &str, media_file_id: Uuid) {
    let Ok(user_id) = Uuid::try_parse(client_key) else {
        return;
    };
    let Some(user_agent) = crate::now_playing::user_agent_of(client_key, media_file_id) else {
        return;
    };
    let state = state.clone();
    tokio::spawn(async move {
        let pool = state.db.pool();
        let Ok(Some(next)) = PlaybackRepo::next_episode_file(pool, media_file_id).await else {
            return;
        };
        let Ok(Some(user)) = UserRepo::find_by_id(pool, user_id).await else {
            return;
        };
        if user.disabled {
            return;
        }
        let viewer = Viewer {
            user_id,
            personal_account_id: user.personal_p115_acct_id,
            policy: user.playback_account_policy,
        };
        warm_file(&state, viewer, next, user_agent, true);
    });
}
