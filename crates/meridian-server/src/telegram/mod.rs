//! Built-in Telegram bot (`org.meridian.telegram`): one bot for both notifications and
//! interaction. It long-polls Telegram (no public HTTPS endpoint needed), pushes poster cards
//! of newly indexed titles, searches titles and releases, and takes 115 share links, magnets
//! and ed2k links from allowed chats.

pub mod api;
mod bot;
pub mod render;

pub use bot::TgOut;

use std::collections::HashMap;

use meridian_db::{OrganizeRepo, PluginInstanceRecord, PluginRepo};
use meridian_plugin_host::{
    LibraryBridge, MediaCard, NOTIFY_PLUGIN_ID, NOTIFY_TOPIC_KEYS, Notification, TELEGRAM_PLUGIN_ID,
};
use serde_json::Value;
use time::OffsetDateTime;
use tokio::sync::watch;

use crate::assistant::flow::Action;
use crate::assistant::request_cards::{self, RequestOp};
use crate::library_covers::LibraryCovers;
use crate::notifications::{indexed_notification, media_card};
use crate::state::AppState;
use api::{BotApi, Photo, TgError};
use render::esc;

/// Width the artwork is scaled to before it is uploaded.
const PHOTO_WIDTH: u32 = 1280;

/// An enabled bot with a token.
pub(crate) struct BotSettings {
    pub token: String,
    /// Chats allowed to use the bot; notifications go to all of them.
    pub chats: Vec<i64>,
}

/// Chat ids from the `chat_ids` setting (comma, full-width comma or whitespace separated).
fn parse_chats(cfg: &Value) -> Vec<i64> {
    let raw = cfg
        .get("chat_ids")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut out: Vec<i64> = raw
        .split(|c: char| c == ',' || c == '，' || c.is_whitespace())
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    out.dedup();
    out
}

async fn token_of(state: &AppState, inst: &PluginInstanceRecord) -> Result<String, String> {
    state
        .plugin_runtime
        .instance_secret(inst, "bot_token")
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "请先填写机器人令牌".to_owned())
}

/// The bot's settings when it is switched on and has a token.
pub(crate) async fn load_settings(state: &AppState) -> Result<Option<BotSettings>, String> {
    let inst = PluginRepo::list_instances(state.db.pool())
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|i| i.plugin_id == TELEGRAM_PLUGIN_ID && i.enabled);
    let Some(inst) = inst else {
        return Ok(None);
    };
    let Ok(token) = token_of(state, &inst).await else {
        return Ok(None);
    };
    Ok(Some(BotSettings {
        token,
        chats: parse_chats(&inst.config_json),
    }))
}

/// The card's artwork from the image cache, as JPEG.
async fn cached_artwork(state: &AppState, card: &MediaCard) -> Option<Vec<u8>> {
    let id = card.image_id.as_ref()?;
    let covers = LibraryCovers::new(state.db.pool().clone(), state.media_pipeline.clone());
    match covers.read_image(id, PHOTO_WIDTH).await {
        Ok(jpeg) => Some(jpeg),
        Err(err) => {
            tracing::debug!(error = %err, "telegram: artwork not readable");
            None
        }
    }
}

/// Sends a title card: the cached artwork uploaded, else the public artwork URL, else text.
pub(crate) async fn send_card(
    state: &AppState,
    api: &BotApi,
    chat: i64,
    card: &MediaCard,
    caption: &str,
    markup: Option<Value>,
) -> Result<(), TgError> {
    if let Some(jpeg) = cached_artwork(state, card).await {
        match api
            .send_photo_bytes(chat, jpeg, caption, markup.clone())
            .await
        {
            Ok(()) => return Ok(()),
            Err(err) => tracing::debug!(error = %err, "telegram: photo upload failed"),
        }
    }
    if let Some(url) = &card.image_url {
        match api.send_photo_url(chat, url, caption, markup.clone()).await {
            Ok(()) => return Ok(()),
            Err(err) => tracing::debug!(error = %err, "telegram: photo by url failed"),
        }
    }
    api.send_message(chat, caption, markup).await.map(|_| ())
}

async fn send_notification(
    state: &AppState,
    api: &BotApi,
    chat: i64,
    msg: &Notification,
) -> Result<(), TgError> {
    if !msg.requests.is_empty() {
        let card = MediaCard {
            image_url: msg.poster_url.clone(),
            ..MediaCard::default()
        };
        let buttons = match &msg.requests[..] {
            [(id, _)] => request_cards::buttons(*id, "pending"),
            several => several
                .iter()
                .map(|(id, label)| {
                    let show = Action::Request {
                        id: *id,
                        op: RequestOp::Show,
                    };
                    (label.clone(), show)
                })
                .collect::<Vec<_>>()
                .chunks(3)
                .map(<[_]>::to_vec)
                .collect(),
        };
        let caption = format!("🙋 <b>{}</b>\n{}", esc(&msg.title), esc(&msg.body));
        return send_card(state, api, chat, &card, &caption, bot::keyboard(buttons)).await;
    }
    match &msg.card {
        Some(card) => {
            let tag = if msg.topic == "media.indexed" {
                crate::notifications::ingest_label(card.kind == "movie")
            } else {
                "Meridian"
            };
            let photo = match cached_artwork(state, card).await {
                Some(jpeg) => Some(Photo::Jpeg(jpeg)),
                None => card.image_url.clone().map(Photo::Url),
            };
            let html = render::rich_card(card, tag, photo.is_some());
            match api
                .send_rich(chat, &html, photo.map(|p| (render::PHOTO_ID, p)))
                .await
            {
                Ok(()) => return Ok(()),
                Err(err) => {
                    tracing::warn!(error = %err, "telegram: rich card failed, sending a plain one");
                }
            }
            let caption = render::card_caption(card, &[tag]);
            send_card(state, api, chat, card, &caption, None).await
        }
        None if !msg.digest.is_empty() => {
            let html = render::rich_digest(&msg.title, &msg.digest);
            if let Err(err) = api.send_rich(chat, &html, None).await {
                tracing::warn!(error = %err, "telegram: rich digest failed, sending a plain one");
                return api
                    .send_message(chat, &render::plain_notification(msg), None)
                    .await
                    .map(|_| ());
            }
            Ok(())
        }
        None => api
            .send_message(chat, &render::plain_notification(msg), None)
            .await
            .map(|_| ()),
    }
}

/// Delivers a notification to every allowed chat of the bot instance `inst`.
pub async fn deliver(
    state: &AppState,
    inst: &PluginInstanceRecord,
    msg: &Notification,
) -> Result<(), String> {
    let token = token_of(state, inst).await?;
    let chats = parse_chats(&inst.config_json);
    if chats.is_empty() {
        return Err("请先填写会话 ID".to_owned());
    }
    let api = BotApi::new(&token).map_err(|e| e.to_string())?;
    let mut errors = Vec::new();
    for chat in &chats {
        if let Err(err) = send_notification(state, &api, *chat, msg).await {
            errors.push(format!("{chat}：{err}"));
        }
    }
    if errors.len() == chats.len() {
        Err(errors.join("；"))
    } else {
        Ok(())
    }
}

/// The plugin's「发送测试消息」action: checks the token, then sends the card of the latest
/// indexed title (or a plain message) to every allowed chat.
pub async fn send_test(state: &AppState, inst: &PluginInstanceRecord) -> Result<String, String> {
    let token = token_of(state, inst).await?;
    let api = BotApi::new(&token).map_err(|e| e.to_string())?;
    let me = api
        .call("getMe", &serde_json::json!({}))
        .await
        .map_err(|e| e.to_string())?;
    let name = me
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or("bot")
        .to_owned();
    if parse_chats(&inst.config_json).is_empty() {
        return Ok(format!(
            "@{name} 连接正常。在 Telegram 里给它发送 /start，它会回复你的会话 ID"
        ));
    }
    let since = OffsetDateTime::now_utc() - time::Duration::days(365);
    let latest = OrganizeRepo::indexed_cards_since(state.db.pool(), since, 1)
        .await
        .ok()
        .and_then(|rows| rows.into_iter().next());
    let msg = match latest {
        Some(row) => indexed_notification(media_card(&row)),
        None => Notification {
            topic: "plugin.test".to_owned(),
            title: "Meridian 测试消息".to_owned(),
            body: "收到这条消息说明机器人已配置好。".to_owned(),
            level: "info".to_owned(),
            ..Notification::default()
        },
    };
    deliver(state, inst, &msg).await?;
    Ok(format!("@{name} 已发送测试消息"))
}

/// Moves a Telegram channel configured in the「消息通知」plugin (before the bot existed) onto
/// the bot, so one bot serves both notifications and interaction. Runs once: it does nothing
/// when the bot already has a token. The old instance is switched off and set back to Bark.
pub async fn migrate_from_notify(state: &AppState) -> Result<bool, String> {
    let instances = PluginRepo::list_instances(state.db.pool())
        .await
        .map_err(|e| e.to_string())?;
    let Some(bot) = instances.iter().find(|i| i.plugin_id == TELEGRAM_PLUGIN_ID) else {
        return Ok(false);
    };
    let runtime = &state.plugin_runtime;
    if runtime
        .instance_secret(bot, "bot_token")
        .await
        .map_err(|e| e.to_string())?
        .is_some()
    {
        return Ok(false);
    }
    for old in instances.iter().filter(|i| {
        i.plugin_id == NOTIFY_PLUGIN_ID
            && i.config_json.get("channel").and_then(Value::as_str) == Some("telegram")
    }) {
        let Some(token) = runtime
            .instance_secret(old, "telegram_token")
            .await
            .map_err(|e| e.to_string())?
        else {
            continue;
        };
        let mut cfg = bot.config_json.as_object().cloned().unwrap_or_default();
        if let Some(chat) = old
            .config_json
            .get("telegram_chat_id")
            .and_then(Value::as_str)
        {
            cfg.insert("chat_ids".to_owned(), Value::from(chat.trim()));
        }
        for (_, key) in NOTIFY_TOPIC_KEYS {
            if let Some(v) = old.config_json.get(*key) {
                cfg.insert((*key).to_owned(), v.clone());
            }
        }
        let secrets = HashMap::from([("bot_token".to_owned(), Some(token))]);
        runtime
            .update_secrets(bot, &secrets)
            .await
            .map_err(|e| e.to_string())?;
        PluginRepo::update_instance(
            state.db.pool(),
            bot.id,
            None,
            Some(old.enabled),
            Some(&Value::Object(cfg)),
        )
        .await
        .map_err(|e| e.to_string())?;
        runtime.invalidate_instances_cache();
        let mut old_cfg = old.config_json.as_object().cloned().unwrap_or_default();
        old_cfg.insert("channel".to_owned(), Value::from("bark"));
        PluginRepo::update_instance(
            state.db.pool(),
            old.id,
            None,
            Some(false),
            Some(&Value::Object(old_cfg)),
        )
        .await
        .map_err(|e| e.to_string())?;
        runtime.invalidate_instances_cache();
        return Ok(true);
    }
    Ok(false)
}

/// Starts the long-polling loop; it idles while the bot is off or has no token.
pub fn spawn_telegram_bot(state: AppState, shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(bot::run(state, shutdown_rx));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chat_ids_accept_mixed_separators() {
        let cfg = json!({ "chat_ids": "123456789, -1001234567890，42  x" });
        assert_eq!(parse_chats(&cfg), [123_456_789, -1_001_234_567_890, 42]);
    }
}
