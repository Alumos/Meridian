//! `/api/v1/assistant/*`: the web assistant's sessions, messages and storage limits.
//! Each `SuperAdmin` sees only their own sessions.

use axum::Json;
use axum::extract::{Path, Query, State};
use meridian_db::{AssistantRepo, AssistantUsage, SystemSettingsRepo};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::assistant::web::{
    MessageView, SessionView, WebOut, button_action, publish_deleted, publish_session,
};
use crate::assistant::{self, AssistantSettings, Turn, llm::Ai};
use crate::auth_middleware::AdminUser;
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;
use crate::telegram::render::shorten;

const MAX_INPUT_CHARS: usize = 8_000;

/// Model, limits and usage shown on the page.
#[derive(Debug, Serialize)]
pub struct AssistantStateView {
    /// The configured AI model; `None` sends free text to title search.
    pub ai_model: Option<String>,
    pub settings: AssistantSettings,
    pub usage: AssistantUsage,
}

async fn state_view(
    state: &AppState,
    user_id: Uuid,
    request_id: &str,
) -> Result<AssistantStateView, ApiError> {
    let usage = AssistantRepo::usage(state.db.pool(), user_id)
        .await
        .map_err(|e| ApiError::from_db(&e, request_id))?;
    Ok(AssistantStateView {
        ai_model: Ai::load(state).await.map(|ai| ai.model),
        settings: assistant::load_settings(state).await,
        usage,
    })
}

/// `GET /api/v1/assistant/state`
pub async fn get_state(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(user): AdminUser,
) -> Result<ApiSuccess<AssistantStateView>, ApiError> {
    let view = state_view(&state, user.user_id, &request_id).await?;
    Ok(ApiSuccess::ok(view, request_id))
}

/// `PUT /api/v1/assistant/settings` saves the limits and applies them at once.
pub async fn update_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(user): AdminUser,
    Json(req): Json<AssistantSettings>,
) -> Result<ApiSuccess<AssistantStateView>, ApiError> {
    let clean = req.clamped();
    let value = serde_json::to_value(clean).unwrap_or(Value::Null);
    SystemSettingsRepo::upsert_json(
        state.db.pool(),
        assistant::SETTINGS_KEY,
        &value,
        Some(user.user_id),
    )
    .await
    .map_err(|e| ApiError::from_db(&e, &request_id))?;
    AssistantRepo::cleanup(
        state.db.pool(),
        clean.retention_days,
        clean.max_sessions,
        clean.max_messages,
    )
    .await
    .map_err(|e| ApiError::from_db(&e, &request_id))?;
    let view = state_view(&state, user.user_id, &request_id).await?;
    Ok(ApiSuccess::ok(view, request_id))
}

/// `GET /api/v1/assistant/sessions`
pub async fn list_sessions(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(user): AdminUser,
) -> Result<ApiSuccess<Vec<SessionView>>, ApiError> {
    let settings = assistant::load_settings(&state).await;
    let rows = AssistantRepo::list_sessions(state.db.pool(), user.user_id, settings.max_sessions)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?;
    Ok(ApiSuccess::ok(
        rows.into_iter().map(SessionView::new).collect(),
        request_id,
    ))
}

#[derive(Debug, Default, Deserialize)]
pub struct SessionTitle {
    #[serde(default)]
    pub title: String,
}

/// `POST /api/v1/assistant/sessions`
pub async fn create_session(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(user): AdminUser,
    body: Option<Json<SessionTitle>>,
) -> Result<ApiSuccess<SessionView>, ApiError> {
    let title = body.map(|Json(b)| b.title).unwrap_or_default();
    let settings = assistant::load_settings(&state).await;
    let (row, dropped) = AssistantRepo::create_session(
        state.db.pool(),
        user.user_id,
        &shorten(&title, 60),
        settings.max_sessions,
    )
    .await
    .map_err(|e| ApiError::from_db(&e, &request_id))?;
    for id in &dropped {
        let _ = assistant::stop(*id);
    }
    publish_deleted(&state, user.user_id, &dropped);
    publish_session(&state, user.user_id, row.clone());
    Ok(ApiSuccess::created(SessionView::new(row), request_id))
}

async fn owned_session(
    state: &AppState,
    user_id: Uuid,
    id: Uuid,
    request_id: &str,
) -> Result<meridian_db::AssistantSessionRow, ApiError> {
    AssistantRepo::get_session(state.db.pool(), user_id, id)
        .await
        .map_err(|e| ApiError::from_db(&e, request_id))?
        .ok_or_else(|| ApiError::not_found("会话不存在或已被清理", request_id))
}

/// `PATCH /api/v1/assistant/sessions/{id}`
pub async fn rename_session(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(user): AdminUser,
    Path(id): Path<Uuid>,
    Json(req): Json<SessionTitle>,
) -> Result<ApiSuccess<SessionView>, ApiError> {
    let title = shorten(&req.title, 60);
    if title.is_empty() {
        return Err(ApiError::bad_request(
            "assistant-title-empty",
            "名称不能为空",
            request_id,
        ));
    }
    let row = AssistantRepo::rename_session(state.db.pool(), user.user_id, id, &title)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?
        .ok_or_else(|| ApiError::not_found("会话不存在或已被清理", &request_id))?;
    publish_session(&state, user.user_id, row.clone());
    Ok(ApiSuccess::ok(SessionView::new(row), request_id))
}

/// `DELETE /api/v1/assistant/sessions/{id}`
pub async fn delete_session(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(user): AdminUser,
    Path(id): Path<Uuid>,
) -> Result<ApiSuccess<Value>, ApiError> {
    let deleted = AssistantRepo::delete_session(state.db.pool(), user.user_id, id)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?;
    if deleted {
        let _ = assistant::stop(id);
        publish_deleted(&state, user.user_id, &[id]);
    }
    Ok(ApiSuccess::ok(json!({ "deleted": deleted }), request_id))
}

#[derive(Debug, Deserialize)]
pub struct MessagesQuery {
    pub before: Option<Uuid>,
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct MessagesPage {
    pub messages: Vec<MessageView>,
    pub has_more: bool,
}

/// `GET /api/v1/assistant/sessions/{id}/messages`: the latest messages, oldest first.
pub async fn list_messages(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(user): AdminUser,
    Path(id): Path<Uuid>,
    Query(q): Query<MessagesQuery>,
) -> Result<ApiSuccess<MessagesPage>, ApiError> {
    owned_session(&state, user.user_id, id, &request_id).await?;
    let (rows, has_more) =
        AssistantRepo::list_messages(state.db.pool(), id, q.before, q.limit.unwrap_or(60))
            .await
            .map_err(|e| ApiError::from_db(&e, &request_id))?;
    Ok(ApiSuccess::ok(
        MessagesPage {
            messages: rows.into_iter().map(MessageView::from).collect(),
            has_more,
        },
        request_id,
    ))
}

#[derive(Debug, Deserialize)]
pub struct SendMessage {
    pub text: String,
}

fn busy(request_id: &str) -> ApiError {
    ApiError::conflict(
        "assistant-busy",
        "上一条消息还在处理，等它完成或先停止",
        request_id,
    )
}

/// `POST /api/v1/assistant/sessions/{id}/messages`: stores the message and answers it in the
/// background; replies arrive as `assistant.message` events.
pub async fn send_message(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(user): AdminUser,
    Path(id): Path<Uuid>,
    Json(req): Json<SendMessage>,
) -> Result<ApiSuccess<MessageView>, ApiError> {
    let text = req.text.trim();
    if text.is_empty() {
        return Err(ApiError::bad_request(
            "assistant-empty",
            "消息不能为空",
            request_id,
        ));
    }
    if text.chars().count() > MAX_INPUT_CHARS {
        return Err(ApiError::bad_request(
            "assistant-too-long",
            format!("消息太长，最多 {MAX_INPUT_CHARS} 个字符"),
            request_id,
        ));
    }
    owned_session(&state, user.user_id, id, &request_id).await?;
    if assistant::is_running(id) {
        return Err(busy(&request_id));
    }
    let out = WebOut {
        state: state.clone(),
        user_id: user.user_id,
        session_id: id,
    };
    let row = out
        .insert("user", "plain", text, None, "done")
        .await
        .map_err(|_| ApiError::internal(&request_id))?;
    let title = (!text.starts_with('/')).then(|| shorten(text.lines().next().unwrap_or(text), 30));
    if let Ok(Some(session)) =
        AssistantRepo::touch_session(state.db.pool(), id, title.as_deref()).await
    {
        out.publish_session(session);
    }
    if !assistant::spawn_turn(out, Turn::Text(text.to_owned())) {
        return Err(busy(&request_id));
    }
    Ok(ApiSuccess::created(MessageView::from(row), request_id))
}

#[derive(Debug, Deserialize)]
pub struct PressButton {
    pub index: usize,
}

/// `POST /api/v1/assistant/sessions/{id}/messages/{message_id}/press`
pub async fn press_button(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(user): AdminUser,
    Path((id, message_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<PressButton>,
) -> Result<ApiSuccess<Value>, ApiError> {
    owned_session(&state, user.user_id, id, &request_id).await?;
    let row = AssistantRepo::get_message(state.db.pool(), id, message_id)
        .await
        .map_err(|e| ApiError::from_db(&e, &request_id))?
        .ok_or_else(|| ApiError::not_found("消息已被清理", &request_id))?;
    let action = button_action(&row, req.index)
        .ok_or_else(|| ApiError::not_found("按钮已失效", &request_id))?;
    if assistant::is_running(id) {
        return Err(busy(&request_id));
    }
    let out = WebOut {
        state: state.clone(),
        user_id: user.user_id,
        session_id: id,
    };
    if action.consumes() {
        let first = AssistantRepo::consume_message(state.db.pool(), message_id)
            .await
            .map_err(|e| ApiError::from_db(&e, &request_id))?;
        if !first {
            return Err(ApiError::conflict(
                "assistant-used",
                "这条分享已经处理过了",
                &request_id,
            ));
        }
        if let Ok(Some(updated)) = AssistantRepo::get_message(state.db.pool(), id, message_id).await
        {
            out.publish(updated);
        }
    }
    if let Ok(Some(session)) = AssistantRepo::touch_session(state.db.pool(), id, None).await {
        out.publish_session(session);
    }
    if !assistant::spawn_turn(out, Turn::Press(Box::new(action))) {
        return Err(busy(&request_id));
    }
    Ok(ApiSuccess::ok(json!({ "started": true }), request_id))
}

/// `POST /api/v1/assistant/sessions/{id}/stop`
pub async fn stop_turn(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(user): AdminUser,
    Path(id): Path<Uuid>,
) -> Result<ApiSuccess<Value>, ApiError> {
    owned_session(&state, user.user_id, id, &request_id).await?;
    Ok(ApiSuccess::ok(
        json!({ "stopped": assistant::stop(id) }),
        request_id,
    ))
}
