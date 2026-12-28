//! Long-polling loop of the Telegram bot and its reply channel.
//!
//! The conversation itself lives in [`crate::assistant::flow`]. Button payloads are limited to
//! 64 bytes, so the actions of a message are kept in memory for [`PENDING_TTL`] and buttons
//! carry `a:id:index`. Those of media requests carry the request itself and work at any time.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::watch;

use super::api::BotApi;
use super::render::{self, esc};
use crate::assistant::flow::{self, Action, Buttons, MsgRef, Out, Reply};
use crate::assistant::request_cards;
use crate::state::{AppState, ExpiringStore};

const POLL_TIMEOUT_SECS: u32 = 25;
const PENDING_TTL: Duration = Duration::from_mins(30);
/// Every press in a release list re-sends its buttons, so one list can use dozens of entries.
const PENDING_MAX: usize = 2000;

static NEXT_ACTION_ID: AtomicU64 = AtomicU64::new(1);
static STORE: LazyLock<ExpiringStore<String, Vec<Action>>> =
    LazyLock::new(|| ExpiringStore::new(PENDING_TTL, PENDING_MAX));

fn put(actions: Vec<Action>) -> String {
    let id = format!("{:x}", NEXT_ACTION_ID.fetch_add(1, Ordering::Relaxed));
    STORE.insert(id.clone(), actions);
    id
}

fn get(id: &str, index: usize) -> Option<Action> {
    STORE
        .get(&id.to_owned())
        .and_then(|actions| actions.get(index).cloned())
}

fn take(id: &str) -> bool {
    STORE.remove(&id.to_owned()).is_some()
}

/// Inline keyboard of `buttons`, their actions kept in the store.
pub(super) fn keyboard(buttons: Buttons) -> Option<Value> {
    if buttons.is_empty() {
        return None;
    }
    let mut actions = Vec::new();
    let mut rows = Vec::with_capacity(buttons.len());
    for row in buttons {
        let mut labels = Vec::with_capacity(row.len());
        for (label, action) in row {
            if let Action::Request { id, op } = action {
                labels.push((label, Err(request_cards::callback_data(id, op))));
            } else {
                labels.push((label, Ok(actions.len())));
                actions.push(action);
            }
        }
        rows.push(labels);
    }
    let id = if actions.is_empty() {
        String::new()
    } else {
        put(actions)
    };
    Some(render::inline(
        rows.into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|(label, target)| match target {
                        Ok(n) => (label, format!("a:{id}:{n}")),
                        Err(data) => (label, data),
                    })
                    .collect()
            })
            .collect(),
    ))
}

/// Replies to one Telegram chat.
#[derive(Clone)]
pub struct TgOut {
    pub state: AppState,
    api: BotApi,
    chat: i64,
}

impl TgOut {
    pub(crate) const fn chat(&self) -> i64 {
        self.chat
    }

    pub(crate) async fn send(&self, reply: Reply) -> Result<MsgRef, String> {
        let markup = if reply.menu {
            Some(render::menu_keyboard())
        } else {
            keyboard(reply.buttons)
        };
        if let Some(card) = &reply.card {
            super::send_card(&self.state, &self.api, self.chat, card, &reply.html, markup)
                .await
                .map_err(|e| e.to_string())?;
            return Ok(MsgRef::Telegram(0));
        }
        self.api
            .send_message(self.chat, &reply.html, markup)
            .await
            .map(MsgRef::Telegram)
            .map_err(|e| e.to_string())
    }

    pub(crate) async fn edit(&self, id: i64, reply: Reply) -> Result<(), String> {
        let markup = keyboard(reply.buttons);
        self.api
            .edit_message(self.chat, id, &reply.html, markup)
            .await
            .map_err(|e| e.to_string())
    }
}

async fn wait_or_shutdown(rx: &mut watch::Receiver<bool>, d: Duration) -> bool {
    tokio::select! {
        () = tokio::time::sleep(d) => false,
        res = rx.changed() => res.is_err() || *rx.borrow(),
    }
}

async fn setup(api: &BotApi) {
    let commands = json!({
        "commands": [
            { "command": "search", "description": "搜片" },
            { "command": "requests", "description": "处理求片" },
            { "command": "recent", "description": "最近入库" },
            { "command": "tasks", "description": "下载任务" },
            { "command": "help", "description": "帮助" }
        ]
    });
    if let Err(err) = api.call("setMyCommands", &commands).await {
        tracing::warn!(error = %err, "telegram: setMyCommands failed");
    }
}

pub(super) async fn run(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    let mut current: Option<(String, BotApi)> = None;
    let mut offset: i64 = 0;
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let settings = match super::load_settings(&state).await {
            Ok(Some(s)) => s,
            Ok(None) => {
                current = None;
                if wait_or_shutdown(&mut shutdown_rx, Duration::from_secs(15)).await {
                    break;
                }
                continue;
            }
            Err(err) => {
                tracing::warn!(error = %err, "telegram: cannot read settings");
                if wait_or_shutdown(&mut shutdown_rx, Duration::from_secs(30)).await {
                    break;
                }
                continue;
            }
        };
        if current.as_ref().is_none_or(|(t, _)| *t != settings.token) {
            match BotApi::new(&settings.token) {
                Ok(api) => {
                    setup(&api).await;
                    offset = 0;
                    current = Some((settings.token.clone(), api));
                }
                Err(err) => {
                    tracing::warn!(error = %err, "telegram: cannot build client");
                    if wait_or_shutdown(&mut shutdown_rx, Duration::from_mins(1)).await {
                        break;
                    }
                    continue;
                }
            }
        }
        let Some((_, api)) = current.as_ref() else {
            continue;
        };
        let api = api.clone();
        let polled = tokio::select! {
            res = api.get_updates(offset, POLL_TIMEOUT_SECS) => res,
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
        };
        let pause = match polled {
            Ok(updates) => {
                for update in updates {
                    if let Some(id) = update.get("update_id").and_then(Value::as_i64) {
                        offset = offset.max(id + 1);
                    }
                    let (state, api, chats) = (state.clone(), api.clone(), settings.chats.clone());
                    tokio::spawn(async move {
                        Box::pin(handle_update(state, api, &chats, update)).await;
                    });
                }
                None
            }
            Err(err) if err.code == 401 || err.code == 404 => {
                tracing::warn!(error = %err, "telegram: the bot token is invalid");
                Some(Duration::from_mins(1))
            }
            Err(err) if err.code == 409 => {
                tracing::warn!(error = %err, "telegram: another client or a webhook uses this bot");
                Some(Duration::from_secs(30))
            }
            Err(err) => {
                tracing::debug!(error = %err, "telegram: getUpdates failed");
                Some(Duration::from_secs(5))
            }
        };
        if let Some(d) = pause
            && wait_or_shutdown(&mut shutdown_rx, d).await
        {
            break;
        }
    }
}

async fn handle_update(state: AppState, api: BotApi, chats: &[i64], update: Value) {
    if let Some(msg) = update.get("message") {
        let Some(chat) = msg.pointer("/chat/id").and_then(Value::as_i64) else {
            return;
        };
        let text = msg
            .get("text")
            .or_else(|| msg.get("caption"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let out = Out::Telegram(TgOut { state, api, chat });
        if !chats.contains(&chat) {
            let private = msg.pointer("/chat/type").and_then(Value::as_str) == Some("private");
            if private || text.starts_with('/') {
                let _ = out
                    .say(format!(
                        "这个会话还没有授权。\n会话 ID：<code>{chat}</code>\n\n把它填进 Meridian 插件中心「Telegram 机器人」的会话 ID 后即可使用。"
                    ))
                    .await;
            }
            return;
        }
        if text.is_empty() {
            return;
        }
        if let Err(err) = on_text(&out, &text).await {
            let _ = out.say(format!("⚠️ {}", esc(&err))).await;
        }
        return;
    }

    if let Some(cq) = update.get("callback_query") {
        let id = cq
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let Some(chat) = cq.pointer("/message/chat/id").and_then(Value::as_i64) else {
            api.answer_callback(&id, None).await;
            return;
        };
        if !chats.contains(&chat) {
            api.answer_callback(&id, Some("这个会话没有授权")).await;
            return;
        }
        let data = cq.get("data").and_then(Value::as_str).unwrap_or_default();
        let Some(action) = pressed(data) else {
            api.answer_callback(&id, Some("已过期，请重新发送")).await;
            return;
        };
        let note = (!action.is_instant()).then_some("处理中…");
        api.answer_callback(&id, note).await;
        let out = Out::Telegram(TgOut { state, api, chat });
        if let Err(err) = flow::on_action(&out, action).await {
            let _ = out.say(format!("⚠️ {}", esc(&err))).await;
        }
    }
}

/// The action of a pressed button (`a:id:index`, or a request's); one that uses up its message is taken out.
fn pressed(data: &str) -> Option<Action> {
    if let Some(action) = request_cards::parse_callback(data) {
        return Some(action);
    }
    let mut parts = data.split(':');
    if parts.next() != Some("a") {
        return None;
    }
    let id = parts.next()?;
    let index: usize = parts.next()?.parse().ok()?;
    let action = get(id, index)?;
    if action.consumes() && !take(id) {
        return None;
    }
    Some(action)
}

async fn on_text(out: &Out, text: &str) -> Result<(), String> {
    if !flow::on_command_or_link(out, text).await? {
        flow::search_titles(out, text).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consuming_buttons_work_once() {
        let receive = Action::Receive {
            link: "https://115cdn.com/s/swabc123".to_owned(),
            receive_code: None,
            plugin_drive: false,
            request: None,
        };
        let id = put(vec![receive.clone(), receive]);
        assert!(pressed(&format!("a:{id}:1")).is_some());
        assert!(pressed(&format!("a:{id}:0")).is_none());
        assert!(pressed("t:1:0").is_none());
    }
}
