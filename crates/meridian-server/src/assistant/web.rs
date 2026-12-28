//! The web assistant's reply channel: every reply is a row in `assistant_messages`, pushed to
//! all of the user's open windows as an `assistant.message` event.

use meridian_db::{AssistantMessageRow, AssistantRepo, AssistantSessionRow, NewAssistantMessage};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::flow::{Action, Buttons, MsgRef, Reply};
use crate::state::AppState;

/// How long a session that started an ingest receives the cards of new additions.
pub const WATCH_HOURS: i32 = 24;

/// Longest message body kept, in characters.
pub const MAX_CONTENT_CHARS: usize = 20_000;

/// Replies into one session of one user.
#[derive(Clone)]
pub struct WebOut {
    pub state: AppState,
    pub user_id: Uuid,
    pub session_id: Uuid,
}

/// A button as the page sees it: the action stays on the server.
#[derive(Debug, Serialize)]
pub struct ButtonView {
    pub label: String,
    /// Pressing it uses up the message's one-shot buttons.
    pub consumes: bool,
    /// The one-shot buttons of the message were already used.
    pub used: bool,
}

/// A message as the page sees it.
#[derive(Debug, Serialize)]
pub struct MessageView {
    pub id: Uuid,
    pub session_id: Uuid,
    pub role: String,
    pub format: String,
    pub content: String,
    pub card: Option<Value>,
    pub buttons: Vec<Vec<ButtonView>>,
    pub meta: Option<Value>,
    pub status: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: time::OffsetDateTime,
}

/// A session as the page sees it.
#[derive(Debug, Serialize)]
pub struct SessionView {
    #[serde(flatten)]
    pub row: AssistantSessionRow,
    pub running: bool,
}

impl SessionView {
    #[must_use]
    pub fn new(row: AssistantSessionRow) -> Self {
        let running = super::is_running(row.id);
        Self { row, running }
    }
}

/// Stored `[[{label, action}]]` rows.
fn buttons_json(buttons: &Buttons) -> Option<Value> {
    if buttons.is_empty() {
        return None;
    }
    let rows: Vec<Value> = buttons
        .iter()
        .map(|row| {
            Value::Array(
                row.iter()
                    .map(|(label, action)| json!({ "label": label, "action": action }))
                    .collect(),
            )
        })
        .collect();
    Some(Value::Array(rows))
}

/// The action of the `index`-th button (counted across rows) of a stored message.
#[must_use]
pub fn button_action(row: &AssistantMessageRow, index: usize) -> Option<Action> {
    let v = row
        .buttons
        .as_ref()?
        .as_array()?
        .iter()
        .filter_map(Value::as_array)
        .flatten()
        .nth(index)?
        .get("action")?
        .clone();
    serde_json::from_value(v).ok()
}

impl From<AssistantMessageRow> for MessageView {
    fn from(row: AssistantMessageRow) -> Self {
        let buttons = row
            .buttons
            .as_ref()
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter_map(Value::as_array)
                    .map(|row_btns| {
                        row_btns
                            .iter()
                            .map(|b| {
                                let consumes = b
                                    .get("action")
                                    .cloned()
                                    .and_then(|a| serde_json::from_value::<Action>(a).ok())
                                    .is_some_and(|a| a.consumes());
                                ButtonView {
                                    label: b
                                        .get("label")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_owned(),
                                    consumes,
                                    used: consumes && row.consumed,
                                }
                            })
                            .collect()
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            id: row.id,
            session_id: row.session_id,
            role: row.role,
            format: row.format,
            content: row.content,
            card: row.card,
            buttons,
            meta: row.meta,
            status: row.status,
            created_at: row.created_at,
        }
    }
}

/// `text` cut to [`MAX_CONTENT_CHARS`].
#[must_use]
pub fn clip(text: &str) -> String {
    crate::notifications::truncate_ellipsis(text, MAX_CONTENT_CHARS)
}

impl WebOut {
    fn db_err(err: &meridian_db::DbError) -> String {
        err.to_string()
    }

    /// Pushes a message to the user's windows.
    pub fn publish(&self, row: AssistantMessageRow) {
        let view = MessageView::from(row);
        self.state.event_bus.publish_private(
            "assistant.message",
            self.user_id,
            serde_json::to_value(&view).unwrap_or(Value::Null),
        );
    }

    /// Pushes a session's state to the user's windows.
    pub fn publish_session(&self, row: AssistantSessionRow) {
        publish_session(&self.state, self.user_id, row);
    }

    /// Pushes a reply still being written, without touching the database.
    pub(crate) fn publish_draft(&self, id: Uuid, created_at: time::OffsetDateTime, content: &str) {
        self.publish(AssistantMessageRow {
            id,
            session_id: self.session_id,
            role: "assistant".to_owned(),
            format: "markdown".to_owned(),
            content: clip(content),
            card: None,
            buttons: None,
            meta: None,
            status: "streaming".to_owned(),
            consumed: false,
            created_at,
        });
    }

    pub(crate) async fn insert(
        &self,
        role: &str,
        format: &str,
        content: &str,
        meta: Option<&Value>,
        status: &str,
    ) -> Result<AssistantMessageRow, String> {
        let content = clip(content);
        let row = AssistantRepo::insert_message(
            self.state.db.pool(),
            &NewAssistantMessage {
                session_id: self.session_id,
                role,
                format,
                content: &content,
                card: None,
                buttons: None,
                meta,
                status,
            },
        )
        .await
        .map_err(|e| Self::db_err(&e))?;
        self.publish(row.clone());
        Ok(row)
    }

    pub(crate) async fn update_text(
        &self,
        id: Uuid,
        content: &str,
        meta: Option<&Value>,
        status: &str,
    ) -> Result<(), String> {
        let content = clip(content);
        if let Some(row) = AssistantRepo::update_message(
            self.state.db.pool(),
            id,
            &content,
            None,
            None,
            meta,
            status,
        )
        .await
        .map_err(|e| Self::db_err(&e))?
        {
            self.publish(row);
        }
        Ok(())
    }

    pub(crate) async fn send(&self, reply: Reply) -> Result<MsgRef, String> {
        let card = reply
            .card
            .as_ref()
            .and_then(|c| serde_json::to_value(c).ok());
        let buttons = buttons_json(&reply.buttons);
        let content = clip(&reply.html);
        let row = AssistantRepo::insert_message(
            self.state.db.pool(),
            &NewAssistantMessage {
                session_id: self.session_id,
                role: "assistant",
                format: "html",
                content: &content,
                card: card.as_ref(),
                buttons: buttons.as_ref(),
                meta: None,
                status: "done",
            },
        )
        .await
        .map_err(|e| Self::db_err(&e))?;
        let id = row.id;
        self.publish(row);
        Ok(MsgRef::Web(id))
    }

    /// Posts the cards of newly indexed works into this session for the next
    /// [`WATCH_HOURS`] hours.
    pub(crate) async fn watch(&self) {
        if let Err(err) =
            AssistantRepo::watch_session(self.state.db.pool(), self.session_id, WATCH_HOURS).await
        {
            tracing::debug!(error = %err, "assistant: cannot watch for new additions");
        }
    }

    pub(crate) async fn edit(&self, id: Uuid, reply: Reply) -> Result<(), String> {
        let card = reply
            .card
            .as_ref()
            .and_then(|c| serde_json::to_value(c).ok());
        let buttons = buttons_json(&reply.buttons);
        let content = clip(&reply.html);
        if let Some(row) = AssistantRepo::update_message(
            self.state.db.pool(),
            id,
            &content,
            card.as_ref(),
            buttons.as_ref(),
            None,
            "done",
        )
        .await
        .map_err(|e| Self::db_err(&e))?
        {
            self.publish(row);
        }
        Ok(())
    }
}

/// Pushes a session's state to the user's windows.
pub fn publish_session(state: &AppState, user_id: Uuid, row: AssistantSessionRow) {
    let view = SessionView::new(row);
    state.event_bus.publish_private(
        "assistant.session",
        user_id,
        serde_json::to_value(&view).unwrap_or(Value::Null),
    );
}

/// Tells the user's windows that sessions are gone.
pub fn publish_deleted(state: &AppState, user_id: Uuid, ids: &[Uuid]) {
    if ids.is_empty() {
        return;
    }
    state
        .event_bus
        .publish_private("assistant.session.deleted", user_id, json!({ "ids": ids }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_hide_their_actions() {
        let action = Action::Receive {
            link: "https://115cdn.com/s/swabc123".to_owned(),
            receive_code: Some("ADSB".to_owned()),
            plugin_drive: false,
            request: None,
        };
        let buttons = vec![vec![("📥 转存入库".to_owned(), action)]];
        let row = AssistantMessageRow {
            id: Uuid::nil(),
            session_id: Uuid::nil(),
            role: "assistant".to_owned(),
            format: "html".to_owned(),
            content: String::new(),
            card: None,
            buttons: buttons_json(&buttons),
            meta: None,
            status: "done".to_owned(),
            consumed: true,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        assert!(matches!(
            button_action(&row, 0),
            Some(Action::Receive { .. })
        ));
        assert!(button_action(&row, 1).is_none());
        let view = serde_json::to_value(MessageView::from(row)).unwrap();
        assert!(!view.to_string().contains("ADSB"));
        assert_eq!(view["buttons"][0][0]["used"], true);
    }

    #[test]
    fn long_bodies_are_clipped() {
        let long = "字".repeat(MAX_CONTENT_CHARS + 10);
        assert_eq!(clip(&long).chars().count(), MAX_CONTENT_CHARS + 1);
    }
}
