//! The assistant: one conversation ([`flow`]) for the Telegram bot and the web page, where the
//! configured AI model ([`llm`]) can also answer questions and read recent logs.
//!
//! Web sessions live in `PostgreSQL` only. In memory the server keeps just the ids of
//! sessions with a reply in progress, and a periodic cleanup bounds the space they take up.

pub mod flow;
pub mod llm;
pub mod logs;
pub mod picker;
pub mod request_cards;
pub mod web;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use meridian_db::{AssistantRepo, SystemSettingsRepo};
use meridian_plugin_host::Notification;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::watch;
use uuid::Uuid;

use crate::state::AppState;
use crate::telegram::render::{esc, rich_card, rich_digest};
use flow::{Action, Out, Reply};
use web::WebOut;

/// `system_settings` key of [`AssistantSettings`].
pub const SETTINGS_KEY: &str = "assistant";
const CLEANUP_EVERY: Duration = Duration::from_hours(1);

/// How much the assistant may keep.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct AssistantSettings {
    /// Sessions idle this many days are removed.
    pub retention_days: i32,
    /// Sessions kept per user; the least recently active go first.
    pub max_sessions: i64,
    /// Messages kept per session; the oldest go first.
    pub max_messages: i64,
}

impl Default for AssistantSettings {
    fn default() -> Self {
        Self {
            retention_days: 30,
            max_sessions: 50,
            max_messages: 200,
        }
    }
}

impl AssistantSettings {
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            retention_days: self.retention_days.clamp(1, 365),
            max_sessions: self.max_sessions.clamp(1, 500),
            max_messages: self.max_messages.clamp(20, 1000),
        }
    }
}

pub async fn load_settings(state: &AppState) -> AssistantSettings {
    SystemSettingsRepo::get_typed_or_default::<AssistantSettings>(state.db.pool(), SETTINGS_KEY)
        .await
        .unwrap_or_default()
        .clamped()
}

/// Sessions with a reply in progress, and the flag that stops it.
static RUNNING: LazyLock<Mutex<HashMap<Uuid, Arc<AtomicBool>>>> = LazyLock::new(Mutex::default);

fn running() -> std::sync::MutexGuard<'static, HashMap<Uuid, Arc<AtomicBool>>> {
    RUNNING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[must_use]
pub fn is_running(session_id: Uuid) -> bool {
    running().contains_key(&session_id)
}

/// Asks the reply in progress in a session to stop.
#[must_use]
pub fn stop(session_id: Uuid) -> bool {
    running()
        .get(&session_id)
        .inspect(|flag| flag.store(true, Ordering::Relaxed))
        .is_some()
}

/// Marks the session busy until dropped.
struct Busy(Uuid);

impl Drop for Busy {
    fn drop(&mut self) {
        running().remove(&self.0);
    }
}

fn begin(session_id: Uuid) -> Option<(Busy, Arc<AtomicBool>)> {
    let mut map = running();
    if map.contains_key(&session_id) {
        return None;
    }
    let flag = Arc::new(AtomicBool::new(false));
    map.insert(session_id, Arc::clone(&flag));
    Some((Busy(session_id), flag))
}

/// What a turn of the web assistant answers.
pub enum Turn {
    Text(String),
    Press(Box<Action>),
}

/// Answers `turn` in the background. `false` when the session is still busy.
#[must_use]
pub fn spawn_turn(out: WebOut, turn: Turn) -> bool {
    let Some((busy, cancel)) = begin(out.session_id) else {
        return false;
    };
    tokio::spawn(async move {
        publish_turn(&out, true);
        let wrapped = Out::Web(out.clone());
        let result = match turn {
            Turn::Text(text) => answer_text(&out, &wrapped, &text, &cancel).await,
            Turn::Press(action) => flow::on_action(&wrapped, *action).await,
        };
        if let Err(err) = result {
            let _ = wrapped.say(format!("⚠️ {}", esc(&err))).await;
        }
        let settings = load_settings(&out.state).await;
        if let Err(err) =
            AssistantRepo::trim_session(out.state.db.pool(), out.session_id, settings.max_messages)
                .await
        {
            tracing::debug!(error = %err, "assistant: trimming the session failed");
        }
        drop(busy);
        publish_turn(&out, false);
    });
    true
}

fn publish_turn(out: &WebOut, running: bool) {
    out.state.event_bus.publish_private(
        "assistant.turn",
        out.user_id,
        json!({ "session_id": out.session_id, "running": running }),
    );
}

async fn answer_text(
    out: &WebOut,
    wrapped: &Out,
    text: &str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if flow::on_command_or_link(wrapped, text).await? {
        return Ok(());
    }
    match llm::Ai::load(&out.state).await {
        Some(ai) => llm::answer(out, &ai, cancel).await,
        None => flow::search_titles(wrapped, text).await.map(|_| ()),
    }
}

/// The web reply of an indexed-work announcement: the same rich card or digest the Telegram
/// bot sends. The page draws the artwork itself, from `card`.
fn announcement(msg: &Notification) -> Reply {
    match &msg.card {
        Some(card) => {
            let label = crate::notifications::ingest_label(card.kind == "movie");
            Reply {
                html: rich_card(card, label, false),
                card: Some(card.clone()),
                ..Reply::default()
            }
        }
        None if !msg.digest.is_empty() => Reply::text(rich_digest(&msg.title, &msg.digest)),
        None => Reply::text(format!("<b>🆕 {}</b>\n{}", esc(&msg.title), esc(&msg.body))),
    }
}

/// Posts indexed-work announcements into each user's watching session (one that started an
/// ingest in the last [`web::WATCH_HOURS`] hours), in the background.
pub fn announce_indexed(state: &AppState, msgs: &[Notification]) {
    let msgs: Vec<Notification> = msgs
        .iter()
        .filter(|m| m.topic == "media.indexed")
        .cloned()
        .collect();
    if msgs.is_empty() {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let watching = match AssistantRepo::watching_sessions(state.db.pool()).await {
            Ok(w) => w,
            Err(err) => {
                tracing::warn!(error = %err, "assistant: cannot read watching sessions");
                return;
            }
        };
        let settings = load_settings(&state).await;
        for (user_id, session_id) in watching {
            let out = WebOut {
                state: state.clone(),
                user_id,
                session_id,
            };
            for msg in &msgs {
                if let Err(err) = out.send(announcement(msg)).await {
                    tracing::debug!(error = %err, "assistant: cannot post an announcement");
                }
            }
            if let Ok(Some(row)) =
                AssistantRepo::touch_session(state.db.pool(), session_id, None).await
            {
                out.publish_session(row);
            }
            let _ = AssistantRepo::trim_session(state.db.pool(), session_id, settings.max_messages)
                .await;
        }
    });
}

/// Removes idle and excess sessions every hour, after marking replies a restart cut off.
pub fn spawn_assistant_cleanup(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        if let Err(err) = AssistantRepo::fail_streaming(state.db.pool()).await {
            tracing::warn!(error = %err, "assistant: cannot mark interrupted replies");
        }
        loop {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_mins(2)) => {}
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() { return; }
                }
            }
            let s = load_settings(&state).await;
            match AssistantRepo::cleanup(
                state.db.pool(),
                s.retention_days,
                s.max_sessions,
                s.max_messages,
            )
            .await
            {
                Ok(done) if done.sessions + done.messages > 0 => tracing::info!(
                    sessions = done.sessions,
                    messages = done.messages,
                    "assistant: cleaned up conversations"
                ),
                Ok(_) => {}
                Err(err) => tracing::warn!(error = %err, "assistant: cleanup failed"),
            }
            tokio::select! {
                () = tokio::time::sleep(CLEANUP_EVERY.saturating_sub(Duration::from_mins(2))) => {}
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() { return; }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_runs_one_turn_at_a_time() {
        let id = Uuid::now_v7();
        let (busy, flag) = begin(id).expect("free");
        assert!(begin(id).is_none());
        assert!(stop(id));
        assert!(flag.load(Ordering::Relaxed));
        drop(busy);
        assert!(!is_running(id));
        assert!(begin(id).is_some());
    }

    #[test]
    fn announcements_match_the_telegram_cards() {
        let card = meridian_plugin_host::MediaCard {
            kind: "tv".to_owned(),
            title: "沙丘：预言".to_owned(),
            ..Default::default()
        };
        let reply = announcement(&Notification {
            topic: "media.indexed".to_owned(),
            card: Some(card),
            ..Notification::default()
        });
        assert!(reply.html.contains("<h3>📺 沙丘：预言 · 剧集更新</h3>"));
        assert!(reply.card.is_some());
        let digest = announcement(&Notification {
            topic: "media.indexed".to_owned(),
            title: "新入库 8 部".to_owned(),
            body: "A\nB".to_owned(),
            digest: vec![meridian_plugin_host::MediaCard {
                title: "沙丘".to_owned(),
                ..Default::default()
            }],
            ..Notification::default()
        });
        assert!(digest.card.is_none());
        assert!(digest.html.contains("新入库 8 部"));
        assert!(digest.html.contains("<td>📺 沙丘</td>"));
    }

    #[test]
    fn settings_are_bounded() {
        let s = AssistantSettings {
            retention_days: 0,
            max_sessions: 10_000,
            max_messages: 1,
        }
        .clamped();
        assert_eq!(
            (s.retention_days, s.max_sessions, s.max_messages),
            (1, 500, 20)
        );
    }
}
