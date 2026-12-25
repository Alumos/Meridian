//! Sessions and messages of the web assistant (`assistant_sessions`, `assistant_messages`).

use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// One conversation.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct AssistantSessionRow {
    pub id: Uuid,
    pub title: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// One message as stored.
#[derive(Debug, Clone, FromRow)]
pub struct AssistantMessageRow {
    pub id: Uuid,
    pub session_id: Uuid,
    pub role: String,
    pub format: String,
    pub content: String,
    pub card: Option<Value>,
    pub buttons: Option<Value>,
    pub meta: Option<Value>,
    pub status: String,
    pub consumed: bool,
    pub created_at: OffsetDateTime,
}

/// A message to insert.
#[derive(Debug, Clone)]
pub struct NewAssistantMessage<'a> {
    pub session_id: Uuid,
    pub role: &'a str,
    pub format: &'a str,
    pub content: &'a str,
    pub card: Option<&'a Value>,
    pub buttons: Option<&'a Value>,
    pub meta: Option<&'a Value>,
    pub status: &'a str,
}

/// Space the assistant takes up for one user.
#[derive(Debug, Clone, Copy, Default, FromRow, Serialize)]
pub struct AssistantUsage {
    pub sessions: i64,
    pub messages: i64,
    pub bytes: i64,
}

/// A background job that failed recently.
#[derive(Debug, Clone, FromRow)]
pub struct FailedJobRow {
    pub topic: String,
    pub status: String,
    pub attempts: i16,
    pub last_error: Option<String>,
    pub updated_at: OffsetDateTime,
}

/// Rows a cleanup removed.
#[derive(Debug, Clone, Copy, Default)]
pub struct AssistantCleanup {
    pub sessions: u64,
    pub messages: u64,
}

/// Columns of [`AssistantMessageRow`].
macro_rules! message_columns {
    () => {
        "id, session_id, role, format, content, card, buttons, meta, status, consumed, created_at"
    };
}

/// Repository of the assistant's conversations.
pub struct AssistantRepo;

impl AssistantRepo {
    /// The user's sessions, most recently active first.
    pub async fn list_sessions(
        pool: &PgPool,
        user_id: Uuid,
        limit: i64,
    ) -> Result<Vec<AssistantSessionRow>, DbError> {
        Ok(sqlx::query_as::<_, AssistantSessionRow>(
            "SELECT id, title, created_at, updated_at FROM assistant_sessions \
             WHERE user_id = $1 ORDER BY updated_at DESC, id DESC LIMIT $2",
        )
        .bind(user_id)
        .bind(limit.max(1))
        .fetch_all(pool)
        .await?)
    }

    /// One session of the user.
    pub async fn get_session(
        pool: &PgPool,
        user_id: Uuid,
        id: Uuid,
    ) -> Result<Option<AssistantSessionRow>, DbError> {
        Ok(sqlx::query_as::<_, AssistantSessionRow>(
            "SELECT id, title, created_at, updated_at FROM assistant_sessions \
             WHERE id = $1 AND user_id = $2",
        )
        .bind(id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?)
    }

    /// Creates a session, first dropping the user's oldest ones beyond `max_sessions - 1`.
    /// Returns the new session and the ids of the dropped ones.
    pub async fn create_session(
        pool: &PgPool,
        user_id: Uuid,
        title: &str,
        max_sessions: i64,
    ) -> Result<(AssistantSessionRow, Vec<Uuid>), DbError> {
        let mut tx = pool.begin().await?;
        let dropped: Vec<Uuid> = sqlx::query_scalar(
            "DELETE FROM assistant_sessions WHERE id IN ( \
                 SELECT id FROM assistant_sessions WHERE user_id = $1 \
                 ORDER BY updated_at DESC, id DESC OFFSET $2) \
             RETURNING id",
        )
        .bind(user_id)
        .bind((max_sessions - 1).max(0))
        .fetch_all(&mut *tx)
        .await?;
        let row = sqlx::query_as::<_, AssistantSessionRow>(
            "INSERT INTO assistant_sessions (user_id, title) VALUES ($1, $2) \
             RETURNING id, title, created_at, updated_at",
        )
        .bind(user_id)
        .bind(title)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((row, dropped))
    }

    /// Renames a session of the user.
    pub async fn rename_session(
        pool: &PgPool,
        user_id: Uuid,
        id: Uuid,
        title: &str,
    ) -> Result<Option<AssistantSessionRow>, DbError> {
        Ok(sqlx::query_as::<_, AssistantSessionRow>(
            "UPDATE assistant_sessions SET title = $3 WHERE id = $1 AND user_id = $2 \
             RETURNING id, title, created_at, updated_at",
        )
        .bind(id)
        .bind(user_id)
        .bind(title)
        .fetch_optional(pool)
        .await?)
    }

    /// Marks the session active now; gives it `title` if it has none yet.
    pub async fn touch_session(
        pool: &PgPool,
        id: Uuid,
        title: Option<&str>,
    ) -> Result<Option<AssistantSessionRow>, DbError> {
        Ok(sqlx::query_as::<_, AssistantSessionRow>(
            "UPDATE assistant_sessions \
             SET updated_at = now(), \
                 title = CASE WHEN title = '' AND $2::text IS NOT NULL THEN $2 ELSE title END \
             WHERE id = $1 RETURNING id, title, created_at, updated_at",
        )
        .bind(id)
        .bind(title)
        .fetch_optional(pool)
        .await?)
    }

    /// Makes the session watch for newly indexed works for the next `hours`.
    pub async fn watch_session(pool: &PgPool, id: Uuid, hours: i32) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE assistant_sessions SET watch_until = now() + make_interval(hours => $2) \
             WHERE id = $1",
        )
        .bind(id)
        .bind(hours.max(1))
        .execute(pool)
        .await?;
        Ok(())
    }

    /// `(user, session)` of each user's most recently active watching session.
    pub async fn watching_sessions(pool: &PgPool) -> Result<Vec<(Uuid, Uuid)>, DbError> {
        Ok(sqlx::query_as::<_, (Uuid, Uuid)>(
            "SELECT DISTINCT ON (user_id) user_id, id FROM assistant_sessions \
             WHERE watch_until > now() ORDER BY user_id, updated_at DESC, id DESC",
        )
        .fetch_all(pool)
        .await?)
    }

    /// Deletes a session of the user with its messages.
    pub async fn delete_session(pool: &PgPool, user_id: Uuid, id: Uuid) -> Result<bool, DbError> {
        let done = sqlx::query("DELETE FROM assistant_sessions WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user_id)
            .execute(pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    pub async fn insert_message(
        pool: &PgPool,
        msg: &NewAssistantMessage<'_>,
    ) -> Result<AssistantMessageRow, DbError> {
        Ok(sqlx::query_as::<_, AssistantMessageRow>(concat!(
            "INSERT INTO assistant_messages \
                 (session_id, role, format, content, card, buttons, meta, status) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING ",
            message_columns!()
        ))
        .bind(msg.session_id)
        .bind(msg.role)
        .bind(msg.format)
        .bind(msg.content)
        .bind(msg.card)
        .bind(msg.buttons)
        .bind(msg.meta)
        .bind(msg.status)
        .fetch_one(pool)
        .await?)
    }

    /// Replaces the body of a message.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_message(
        pool: &PgPool,
        id: Uuid,
        content: &str,
        card: Option<&Value>,
        buttons: Option<&Value>,
        meta: Option<&Value>,
        status: &str,
    ) -> Result<Option<AssistantMessageRow>, DbError> {
        Ok(sqlx::query_as::<_, AssistantMessageRow>(concat!(
            "UPDATE assistant_messages \
             SET content = $2, card = $3, buttons = $4, meta = $5, status = $6, \
                 consumed = FALSE, updated_at = now() \
             WHERE id = $1 RETURNING ",
            message_columns!()
        ))
        .bind(id)
        .bind(content)
        .bind(card)
        .bind(buttons)
        .bind(meta)
        .bind(status)
        .fetch_optional(pool)
        .await?)
    }

    /// One message of a session.
    pub async fn get_message(
        pool: &PgPool,
        session_id: Uuid,
        id: Uuid,
    ) -> Result<Option<AssistantMessageRow>, DbError> {
        Ok(sqlx::query_as::<_, AssistantMessageRow>(concat!(
            "SELECT ",
            message_columns!(),
            " FROM assistant_messages WHERE id = $1 AND session_id = $2"
        ))
        .bind(id)
        .bind(session_id)
        .fetch_optional(pool)
        .await?)
    }

    /// Uses up the one-shot buttons of a message. `false` when they were already used.
    pub async fn consume_message(pool: &PgPool, id: Uuid) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE assistant_messages SET consumed = TRUE WHERE id = $1 AND NOT consumed",
        )
        .bind(id)
        .execute(pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// The latest `limit` messages of a session before `before` (oldest first), and whether
    /// older ones exist.
    pub async fn list_messages(
        pool: &PgPool,
        session_id: Uuid,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<(Vec<AssistantMessageRow>, bool), DbError> {
        let limit = limit.clamp(1, 500);
        let mut rows = sqlx::query_as::<_, AssistantMessageRow>(concat!(
            "SELECT ",
            message_columns!(),
            " FROM assistant_messages \
             WHERE session_id = $1 \
               AND ($2::uuid IS NULL OR (created_at, id) < ( \
                   SELECT created_at, id FROM assistant_messages WHERE id = $2)) \
             ORDER BY created_at DESC, id DESC LIMIT $3"
        ))
        .bind(session_id)
        .bind(before)
        .bind(limit + 1)
        .fetch_all(pool)
        .await?;
        let more = i64::try_from(rows.len()).unwrap_or(i64::MAX) > limit;
        rows.truncate(usize::try_from(limit).unwrap_or(0));
        rows.reverse();
        Ok((rows, more))
    }

    /// Drops a session's oldest messages beyond `max_messages`.
    pub async fn trim_session(
        pool: &PgPool,
        session_id: Uuid,
        max_messages: i64,
    ) -> Result<u64, DbError> {
        let done = sqlx::query(
            "DELETE FROM assistant_messages WHERE id IN ( \
                 SELECT id FROM assistant_messages WHERE session_id = $1 \
                 ORDER BY created_at DESC, id DESC OFFSET $2)",
        )
        .bind(session_id)
        .bind(max_messages.max(1))
        .execute(pool)
        .await?;
        Ok(done.rows_affected())
    }

    /// Sessions, messages and bytes stored for the user.
    pub async fn usage(pool: &PgPool, user_id: Uuid) -> Result<AssistantUsage, DbError> {
        Ok(sqlx::query_as::<_, AssistantUsage>(
            "SELECT \
                 (SELECT COUNT(*) FROM assistant_sessions WHERE user_id = $1) AS sessions, \
                 COUNT(m.id) AS messages, \
                 COALESCE(SUM(pg_column_size(m.*)), 0)::bigint AS bytes \
             FROM assistant_messages m \
             JOIN assistant_sessions s ON s.id = m.session_id \
             WHERE s.user_id = $1",
        )
        .bind(user_id)
        .fetch_one(pool)
        .await?)
    }

    /// Removes sessions idle for `retention_days`, each user's sessions beyond
    /// `max_sessions`, and each session's messages beyond `max_messages`.
    pub async fn cleanup(
        pool: &PgPool,
        retention_days: i32,
        max_sessions: i64,
        max_messages: i64,
    ) -> Result<AssistantCleanup, DbError> {
        let idle = sqlx::query(
            "DELETE FROM assistant_sessions \
             WHERE updated_at < now() - make_interval(days => $1)",
        )
        .bind(retention_days.max(1))
        .execute(pool)
        .await?
        .rows_affected();
        let extra = sqlx::query(
            "DELETE FROM assistant_sessions WHERE id IN ( \
                 SELECT id FROM ( \
                     SELECT id, row_number() OVER ( \
                         PARTITION BY user_id ORDER BY updated_at DESC, id DESC) AS n \
                     FROM assistant_sessions) ranked \
                 WHERE n > $1)",
        )
        .bind(max_sessions.max(1))
        .execute(pool)
        .await?
        .rows_affected();
        let messages = sqlx::query(
            "DELETE FROM assistant_messages WHERE id IN ( \
                 SELECT id FROM ( \
                     SELECT id, row_number() OVER ( \
                         PARTITION BY session_id ORDER BY created_at DESC, id DESC) AS n \
                     FROM assistant_messages) ranked \
                 WHERE n > $1)",
        )
        .bind(max_messages.max(1))
        .execute(pool)
        .await?
        .rows_affected();
        Ok(AssistantCleanup {
            sessions: idle + extra,
            messages,
        })
    }

    /// Background jobs that failed in the last `hours`, latest first.
    pub async fn recent_failed_jobs(
        pool: &PgPool,
        hours: i32,
        limit: i64,
    ) -> Result<Vec<FailedJobRow>, DbError> {
        Ok(sqlx::query_as::<_, FailedJobRow>(
            "SELECT topic, status, attempts, last_error, updated_at FROM outbox_jobs \
             WHERE status IN ('failed_retry', 'needs_manual_fix', 'dead_letter') \
               AND updated_at > now() - make_interval(hours => $1) \
             ORDER BY updated_at DESC LIMIT $2",
        )
        .bind(hours.max(1))
        .bind(limit.clamp(1, 100))
        .fetch_all(pool)
        .await?)
    }

    /// Marks replies left streaming by a restart as failed.
    pub async fn fail_streaming(pool: &PgPool) -> Result<u64, DbError> {
        let done = sqlx::query(
            "UPDATE assistant_messages SET status = 'error', updated_at = now() \
             WHERE status = 'streaming'",
        )
        .execute(pool)
        .await?;
        Ok(done.rows_affected())
    }
}
