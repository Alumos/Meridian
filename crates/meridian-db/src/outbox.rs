//! Durable `PostgreSQL` transactional Outbox queue repository (`outbox_jobs`).

use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// Finished statuses a job may be deleted in; queued, running and retrying jobs stay.
pub const OUTBOX_DELETABLE_STATUSES: [&str; 4] =
    ["succeeded", "needs_manual_fix", "dead_letter", "cancelled"];

/// A media entry deleted from a client, with what went with it.
pub const TOPIC_MEDIA_DELETE: &str = "media.delete";

/// Written only as finished records of work done elsewhere: never claimed, never run again.
pub const RECORD_ONLY_TOPICS: [&str; 1] = [TOPIC_MEDIA_DELETE];

/// Maximum exponential backoff delay in seconds when retrying failed Outbox jobs.
const MAX_BACKOFF_SECS: i64 = 600;

/// Columns of [`OutboxJobRecord`], in `SELECT` / `RETURNING` order.
macro_rules! job_columns {
    () => {
        "id, topic, dedupe_key, payload, result_summary, progress, status, cancel_requested, attempts,
         max_attempts, run_after, locked_by, last_error, restart_hold, created_at, updated_at"
    };
}

/// Database projection of an `outbox_jobs` record.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct OutboxJobRecord {
    pub id: Uuid,
    pub topic: String,
    pub dedupe_key: Option<String>,
    pub payload: Value,
    pub result_summary: Option<Value>,
    /// Latest `{ done, total, current }` a running job reported.
    pub progress: Option<Value>,
    pub status: String,
    pub cancel_requested: bool,
    pub attempts: i16,
    pub max_attempts: i16,
    #[serde(with = "time::serde::rfc3339")]
    pub run_after: OffsetDateTime,
    pub locked_by: Option<String>,
    pub last_error: Option<String>,
    /// Parked by a restart from the web console until an admin decides: `current` was running,
    /// `queued` was waiting.
    pub restart_hold: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Aggregated queue counters across Outbox job states.
#[derive(Debug, Clone, Default, FromRow, Serialize)]
pub struct OutboxQueueStats {
    pub pending: i64,
    pub running: i64,
    pub succeeded: i64,
    pub failed_retry: i64,
    pub needs_manual_fix: i64,
    pub dead_letter: i64,
    pub cancelled: i64,
}

/// Input parameters for inserting a new Outbox job.
#[derive(Debug, Clone)]
pub struct EnqueueOutboxParams<'a> {
    pub topic: &'a str,
    pub dedupe_key: Option<&'a str>,
    pub payload: &'a Value,
    pub max_attempts: i16,
    /// Seconds to wait before the job becomes runnable (`0` = immediately).
    pub delay_secs: i32,
}

/// Which jobs parked by a restart a decision is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestartHold {
    /// Running when the server stopped.
    Current,
    /// Waiting in the queue.
    Queued,
}

impl RestartHold {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Queued => "queued",
        }
    }
}

/// Computes bounded exponential backoff in seconds for retry attempts (`10s, 20s, 40s ... 600s`).
#[must_use]
pub fn compute_backoff_secs(attempts: i16) -> i64 {
    let exp = u32::try_from(attempts.saturating_sub(1).max(0)).unwrap_or(0);
    let multiplier = 1_i64.checked_shl(exp.min(10)).unwrap_or(1024);
    10_i64.saturating_mul(multiplier).min(MAX_BACKOFF_SECS)
}

/// Typed `PostgreSQL` repository for `outbox_jobs`.
pub struct OutboxRepo;

impl OutboxRepo {
    /// Enqueues a durable job, deduplicating active jobs sharing `(topic, dedupe_key)`.
    pub async fn enqueue(
        pool: &PgPool,
        params: EnqueueOutboxParams<'_>,
    ) -> Result<OutboxJobRecord, DbError> {
        Self::insert_job(pool, params).await
    }

    async fn insert_job(
        executor: impl sqlx::PgExecutor<'_>,
        params: EnqueueOutboxParams<'_>,
    ) -> Result<OutboxJobRecord, DbError> {
        let id = Uuid::now_v7();
        let max_attempts = params.max_attempts.clamp(1, 20);
        let row = sqlx::query_as::<_, OutboxJobRecord>(concat!(
            r"
            INSERT INTO outbox_jobs (id, topic, dedupe_key, payload, max_attempts, run_after)
            VALUES ($1, $2, $3, $4, $5, now() + make_interval(secs => $6))
            ON CONFLICT (topic, dedupe_key)
                WHERE dedupe_key IS NOT NULL AND status IN ('pending', 'running', 'failed_retry')
            DO UPDATE SET updated_at = now(), restart_hold = NULL
            RETURNING ",
            job_columns!()
        ))
        .bind(id)
        .bind(params.topic)
        .bind(params.dedupe_key)
        .bind(params.payload)
        .bind(max_attempts)
        .bind(f64::from(params.delay_secs.max(0)))
        .fetch_one(executor)
        .await?;
        Ok(row)
    }

    /// Resets interrupted `running` jobs older than `stale_after_secs` so they retry on restart.
    pub async fn recover_stale_running(
        pool: &PgPool,
        stale_after_secs: i64,
    ) -> Result<u64, DbError> {
        let safe_secs = stale_after_secs.max(0);
        let res = sqlx::query(
            r"
            UPDATE outbox_jobs
            SET status = CASE WHEN cancel_requested THEN 'cancelled' WHEN attempts >= max_attempts THEN 'dead_letter' ELSE 'failed_retry' END,
                run_after = now(),
                locked_by = NULL,
                last_error = CASE WHEN cancel_requested THEN '已手动停止' ELSE COALESCE(last_error, '服务重启中断，已自动重新排队') END,
                updated_at = now()
            WHERE status = 'running'
              AND updated_at <= now() - ($1::bigint * INTERVAL '1 second')
            ",
        )
        .bind(safe_secs)
        .execute(pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Puts running jobs back in the queue because the server is stopping; the interrupted run does
    /// not count as an attempt, and an unchanged `run_after` keeps them first in line. With `hold`, they and all queued jobs wait for
    /// [`Self::resolve_restart_hold`] instead of starting again by themselves.
    pub async fn interrupt_running(pool: &PgPool, hold: bool) -> Result<u64, DbError> {
        let res = sqlx::query(
            r"
            UPDATE outbox_jobs
            SET status = CASE WHEN status <> 'running' THEN status
                              WHEN cancel_requested THEN 'cancelled' ELSE 'pending' END,
                attempts = CASE WHEN status = 'running' THEN GREATEST(attempts - 1, 0) ELSE attempts END,
                last_error = CASE WHEN status = 'running' AND cancel_requested THEN '已手动停止' ELSE last_error END,
                restart_hold = CASE WHEN NOT $1 OR cancel_requested THEN restart_hold
                                    WHEN status = 'running' THEN 'current'
                                    ELSE COALESCE(restart_hold, 'queued') END,
                locked_by = NULL,
                updated_at = now()
            WHERE status = 'running' OR ($1 AND status IN ('pending', 'failed_retry'))
            ",
        )
        .bind(hold)
        .execute(pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Continues or cancels every job a restart parked under `hold`. Returns the changed jobs.
    pub async fn resolve_restart_hold(
        pool: &PgPool,
        hold: RestartHold,
        resume: bool,
    ) -> Result<Vec<OutboxJobRecord>, DbError> {
        Ok(sqlx::query_as(concat!(
            r"
            UPDATE outbox_jobs
            SET restart_hold = NULL,
                status = CASE WHEN $2 THEN status ELSE 'cancelled' END,
                cancel_requested = NOT $2,
                last_error = CASE WHEN $2 THEN last_error ELSE '已手动停止' END,
                updated_at = now()
            WHERE restart_hold = $1 AND status IN ('pending', 'failed_retry')
            RETURNING ",
            job_columns!()
        ))
        .bind(hold.as_str())
        .bind(resume)
        .fetch_all(pool)
        .await?)
    }

    /// Jobs waiting for a decision after a restart: the interrupted ones and how many were queued.
    pub async fn restart_holds(pool: &PgPool) -> Result<(Vec<OutboxJobRecord>, i64), DbError> {
        let current = sqlx::query_as(concat!(
            "SELECT ",
            job_columns!(),
            " FROM outbox_jobs WHERE restart_hold = 'current' ORDER BY created_at"
        ))
        .fetch_all(pool)
        .await?;
        let queued =
            sqlx::query_scalar("SELECT COUNT(*) FROM outbox_jobs WHERE restart_hold = 'queued'")
                .fetch_one(pool)
                .await?;
        Ok((current, queued))
    }

    /// Replaces a running job's payload, so that a later run continues from what it records.
    pub async fn set_payload(pool: &PgPool, id: Uuid, payload: &Value) -> Result<(), DbError> {
        sqlx::query("UPDATE outbox_jobs SET payload = $2 WHERE id = $1 AND status = 'running'")
            .bind(id)
            .bind(payload)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Atomically claims due jobs (`pending` or `failed_retry`) with `FOR UPDATE SKIP LOCKED`.
    pub async fn claim_due_jobs(
        pool: &PgPool,
        worker_id: &str,
        batch_size: i64,
    ) -> Result<Vec<OutboxJobRecord>, DbError> {
        Self::claim_due_jobs_in_lane(pool, worker_id, batch_size, &[], false).await
    }

    /// [`Self::claim_due_jobs`] limited to `topics` (`inside`) or to every other topic.
    pub async fn claim_due_jobs_in_lane(
        pool: &PgPool,
        worker_id: &str,
        batch_size: i64,
        topics: &[&str],
        inside: bool,
    ) -> Result<Vec<OutboxJobRecord>, DbError> {
        let safe_limit = batch_size.clamp(1, 20);
        let rows = sqlx::query_as::<_, OutboxJobRecord>(concat!(
            r"
            WITH due AS (
                SELECT id
                FROM outbox_jobs
                WHERE status IN ('pending', 'failed_retry')
                  AND NOT cancel_requested
                  AND restart_hold IS NULL
                  AND run_after <= now()
                  AND (topic = ANY($3)) = $4
                ORDER BY run_after ASC, id ASC
                LIMIT $1
                FOR UPDATE SKIP LOCKED
            )
            UPDATE outbox_jobs
            SET status = 'running',
                attempts = attempts + 1,
                locked_by = $2,
                progress = NULL,
                updated_at = now()
            WHERE id IN (SELECT id FROM due)
            RETURNING ",
            job_columns!()
        ))
        .bind(safe_limit)
        .bind(worker_id)
        .bind(topics)
        .bind(inside)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Commits a running batch and schedules its successor in the same transaction.
    pub async fn complete_and_enqueue_next(
        pool: &PgPool,
        id: Uuid,
        summary: &Value,
        next: EnqueueOutboxParams<'_>,
    ) -> Result<(OutboxJobRecord, Option<OutboxJobRecord>), DbError> {
        let mut tx = pool.begin().await?;
        let completed = Self::finish_job(&mut *tx, id, summary)
            .await?
            .ok_or_else(|| DbError::Conflict("任务已不在运行，未排入续扫".to_owned()))?;
        let enqueued = if completed.status == "succeeded" {
            Some(Self::insert_job(&mut *tx, next).await?)
        } else {
            None
        };
        tx.commit().await?;
        Ok((completed, enqueued))
    }

    /// Marks an Outbox job as `succeeded` with a structured summary payload.
    pub async fn mark_succeeded(
        pool: &PgPool,
        id: Uuid,
        summary: &Value,
    ) -> Result<Option<OutboxJobRecord>, DbError> {
        Self::finish_job(pool, id, summary).await
    }

    async fn finish_job(
        executor: impl sqlx::PgExecutor<'_>,
        id: Uuid,
        summary: &Value,
    ) -> Result<Option<OutboxJobRecord>, DbError> {
        let row = sqlx::query_as::<_, OutboxJobRecord>(concat!(
            r"
            UPDATE outbox_jobs
            SET status = CASE WHEN cancel_requested THEN 'cancelled' ELSE 'succeeded' END,
                result_summary = $2,
                locked_by = NULL,
                last_error = CASE WHEN cancel_requested THEN '已手动停止' ELSE NULL END,
                updated_at = now()
            WHERE id = $1 AND status = 'running'
            RETURNING ",
            job_columns!()
        ))
        .bind(id)
        .bind(summary)
        .fetch_optional(executor)
        .await?;
        Ok(row)
    }

    /// Records a job failure, scheduling exponential backoff or transitioning to `dead_letter`.
    pub async fn mark_failed(
        pool: &PgPool,
        id: Uuid,
        error_message: &str,
        backoff_secs: i64,
    ) -> Result<Option<OutboxJobRecord>, DbError> {
        let clipped_err: String = error_message.chars().take(1000).collect();
        let safe_backoff = backoff_secs.clamp(1, 86_400);
        let row = sqlx::query_as::<_, OutboxJobRecord>(
            concat!(
            r"
            UPDATE outbox_jobs
            SET status = CASE WHEN cancel_requested THEN 'cancelled' WHEN attempts >= max_attempts THEN 'dead_letter' ELSE 'failed_retry' END,
                last_error = CASE WHEN cancel_requested THEN '已手动停止' ELSE $2 END,
                locked_by = NULL,
                run_after = now() + ($3::bigint * INTERVAL '1 second'),
                updated_at = now()
            WHERE id = $1 AND status = 'running'
            RETURNING ",
            job_columns!()
        ),
        )
        .bind(id)
        .bind(&clipped_err)
        .bind(safe_backoff)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Stores the latest progress a running job reported.
    pub async fn set_progress(pool: &PgPool, id: Uuid, progress: &Value) -> Result<(), DbError> {
        sqlx::query("UPDATE outbox_jobs SET progress = $2 WHERE id = $1 AND status = 'running'")
            .bind(id)
            .bind(progress)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// `dedupe_key`s of the `topic` jobs that are queued, running or waiting to retry.
    pub async fn active_keys(pool: &PgPool, topic: &str) -> Result<Vec<String>, DbError> {
        let keys = sqlx::query_scalar(
            "SELECT dedupe_key FROM outbox_jobs
             WHERE topic = $1 AND dedupe_key IS NOT NULL
               AND status IN ('pending', 'running', 'failed_retry')",
        )
        .bind(topic)
        .fetch_all(pool)
        .await?;
        Ok(keys)
    }

    /// Payloads of the `topic` jobs that are queued, running or waiting to retry.
    pub async fn active_payloads(pool: &PgPool, topic: &str) -> Result<Vec<Value>, DbError> {
        let payloads = sqlx::query_scalar(
            "SELECT payload FROM outbox_jobs
             WHERE topic = $1 AND status IN ('pending', 'running', 'failed_retry')",
        )
        .bind(topic)
        .fetch_all(pool)
        .await?;
        Ok(payloads)
    }

    /// Stores a finished record of work done outside the queue: `succeeded`, or `dead_letter`
    /// with `error`. Use a topic from [`RECORD_ONLY_TOPICS`] so it is never run again.
    pub async fn record_finished(
        pool: &PgPool,
        topic: &str,
        payload: &Value,
        summary: &Value,
        error: Option<&str>,
        started_at: OffsetDateTime,
    ) -> Result<OutboxJobRecord, DbError> {
        let error: Option<String> = error.map(|e| e.chars().take(1000).collect());
        let row = sqlx::query_as::<_, OutboxJobRecord>(concat!(
            r"
            INSERT INTO outbox_jobs (id, topic, payload, result_summary, status, attempts,
                                     max_attempts, run_after, last_error, created_at, updated_at)
            VALUES ($1, $2, $3, $4, CASE WHEN $5::text IS NULL THEN 'succeeded' ELSE 'dead_letter' END,
                    1, 1, $6, $5, $6, now())
            RETURNING ",
            job_columns!()
        ))
        .bind(Uuid::now_v7())
        .bind(topic)
        .bind(payload)
        .bind(summary)
        .bind(error)
        .bind(started_at)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    /// Re-queues a retryable or dead-lettered job immediately for another run.
    pub async fn retry_now(pool: &PgPool, id: Uuid) -> Result<Option<OutboxJobRecord>, DbError> {
        let row = sqlx::query_as::<_, OutboxJobRecord>(concat!(
            r"
            UPDATE outbox_jobs
            SET status = 'pending',
                cancel_requested = FALSE,
                attempts = CASE WHEN status IN ('dead_letter', 'cancelled') THEN 0 ELSE attempts END,
                result_summary = NULL,
                progress = NULL,
                run_after = now(),
                locked_by = NULL,
                last_error = NULL,
                restart_hold = NULL,
                updated_at = now()
            WHERE id = $1 AND topic <> ALL($2)
              AND (status IN ('failed_retry', 'needs_manual_fix', 'dead_letter', 'cancelled')
                   OR restart_hold IS NOT NULL)
            RETURNING ",
            job_columns!()
        ))
        .bind(id)
        .bind(&RECORD_ONLY_TOPICS[..])
        .fetch_optional(pool)
        .await.map_err(|err| match &err {
            sqlx::Error::Database(db_err) if db_err.code().as_deref() == Some("23505") => {
                DbError::Conflict("已有相同的进行中任务，请等待其完成或先停止后再重试".to_owned())
            }
            _ => DbError::from(err),
        })?;
        Ok(row)
    }

    /// Stops a queued job immediately or requests a running job stop at a safe boundary.
    pub async fn request_cancel(
        pool: &PgPool,
        id: Uuid,
    ) -> Result<Option<OutboxJobRecord>, DbError> {
        Ok(sqlx::query_as(concat!(
            r"
            UPDATE outbox_jobs SET
                status = CASE WHEN status = 'running' THEN 'running' ELSE 'cancelled' END,
                cancel_requested = TRUE,
                locked_by = CASE WHEN status = 'running' THEN locked_by ELSE NULL END,
                last_error = CASE WHEN status = 'running' THEN last_error ELSE '已手动停止' END,
                restart_hold = NULL,
                updated_at = now()
            WHERE id = $1 AND status IN ('pending', 'running', 'failed_retry')
            RETURNING ",
            job_columns!()
        ))
        .bind(id)
        .fetch_optional(pool)
        .await?)
    }

    /// Finishes a stopped running job, retaining any partial result.
    pub async fn mark_cancelled(
        pool: &PgPool,
        id: Uuid,
        summary: Option<&Value>,
        note: &str,
    ) -> Result<Option<OutboxJobRecord>, DbError> {
        Ok(sqlx::query_as(concat!(
            r"
            UPDATE outbox_jobs SET status = 'cancelled', cancel_requested = TRUE,
                result_summary = COALESCE($2, result_summary), locked_by = NULL,
                last_error = $3, updated_at = now()
            WHERE id = $1 AND status = 'running'
            RETURNING ",
            job_columns!()
        ))
        .bind(id)
        .bind(summary)
        .bind(note)
        .fetch_optional(pool)
        .await?)
    }

    /// Reads the persisted stop request without loading the job payload.
    pub async fn is_cancel_requested(pool: &PgPool, id: Uuid) -> Result<bool, DbError> {
        Ok(
            sqlx::query_scalar("SELECT cancel_requested FROM outbox_jobs WHERE id = $1")
                .bind(id)
                .fetch_optional(pool)
                .await?
                .unwrap_or(false),
        )
    }

    /// Fetches a single Outbox job by primary key `id`.
    pub async fn get(pool: &PgPool, id: Uuid) -> Result<Option<OutboxJobRecord>, DbError> {
        let row = sqlx::query_as::<_, OutboxJobRecord>(concat!(
            "SELECT ",
            job_columns!(),
            r"
            FROM outbox_jobs
            WHERE id = $1
            ",
        ))
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// One page of jobs, newest first, excluding bulk details. Use `get` for a full
    /// record. An empty `statuses` matches every status.
    pub async fn list_page(
        pool: &PgPool,
        topic: Option<&str>,
        statuses: &[&str],
        offset: i64,
        limit: i64,
    ) -> Result<(Vec<OutboxJobRecord>, i64), DbError> {
        let clean_topic = topic.map(str::trim).filter(|s| !s.is_empty());
        let clean_status = (!statuses.is_empty()).then_some(statuses);
        let rows = sqlx::query_as::<_, OutboxJobRecord>(
            r"
            SELECT id, topic, dedupe_key,
                CASE WHEN jsonb_typeof(payload) = 'object' THEN payload - 'ids' - 'share_cursor' - 'finished'
                     ELSE payload END AS payload,
                CASE WHEN jsonb_typeof(result_summary) = 'object' THEN result_summary - 'items'
                     ELSE result_summary END AS result_summary,
                progress, status, cancel_requested, attempts, max_attempts, run_after, locked_by, last_error,
                restart_hold, created_at, updated_at
            FROM outbox_jobs
            WHERE ($1::text IS NULL OR topic = $1)
              AND ($2::text[] IS NULL OR status = ANY($2))
            ORDER BY created_at DESC, id DESC
            LIMIT $3 OFFSET $4
            ",
        )
        .bind(clean_topic)
        .bind(clean_status)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        let total: i64 = sqlx::query_scalar(
            r"
            SELECT COUNT(*) FROM outbox_jobs
            WHERE ($1::text IS NULL OR topic = $1)
              AND ($2::text[] IS NULL OR status = ANY($2))
            ",
        )
        .bind(clean_topic)
        .bind(clean_status)
        .fetch_one(pool)
        .await?;
        Ok((rows, total))
    }

    /// Deletes the given jobs that are finished; others are left alone. Returns the count.
    pub async fn delete_finished(pool: &PgPool, ids: &[Uuid]) -> Result<u64, DbError> {
        let done = sqlx::query("DELETE FROM outbox_jobs WHERE id = ANY($1) AND status = ANY($2)")
            .bind(ids)
            .bind(&OUTBOX_DELETABLE_STATUSES[..])
            .execute(pool)
            .await?;
        Ok(done.rows_affected())
    }

    /// Counts (`dry_run`) or deletes jobs in `statuses` last updated before `before`.
    /// Callers pass only [`OUTBOX_DELETABLE_STATUSES`].
    pub async fn cleanup(
        pool: &PgPool,
        statuses: &[String],
        before: Option<OffsetDateTime>,
        dry_run: bool,
    ) -> Result<u64, DbError> {
        macro_rules! filter {
            () => {
                " WHERE status = ANY($1) AND ($2::timestamptz IS NULL OR updated_at < $2)"
            };
        }
        if dry_run {
            let n: i64 = sqlx::query_scalar(concat!("SELECT COUNT(*) FROM outbox_jobs", filter!()))
                .bind(statuses)
                .bind(before)
                .fetch_one(pool)
                .await?;
            return Ok(u64::try_from(n).unwrap_or_default());
        }
        let done = sqlx::query(concat!("DELETE FROM outbox_jobs", filter!()))
            .bind(statuses)
            .bind(before)
            .execute(pool)
            .await?;
        Ok(done.rows_affected())
    }

    /// Computes live queue counts across all Outbox job statuses.
    pub async fn stats(pool: &PgPool) -> Result<OutboxQueueStats, DbError> {
        let row = sqlx::query_as::<_, OutboxQueueStats>(
            r"
            SELECT
                COUNT(*) FILTER (WHERE status = 'pending')::bigint AS pending,
                COUNT(*) FILTER (WHERE status = 'running')::bigint AS running,
                COUNT(*) FILTER (WHERE status = 'succeeded')::bigint AS succeeded,
                COUNT(*) FILTER (WHERE status = 'failed_retry')::bigint AS failed_retry,
                COUNT(*) FILTER (WHERE status = 'needs_manual_fix')::bigint AS needs_manual_fix,
                COUNT(*) FILTER (WHERE status = 'dead_letter')::bigint AS dead_letter,
                COUNT(*) FILTER (WHERE status = 'cancelled')::bigint AS cancelled
            FROM outbox_jobs
            ",
        )
        .fetch_one(pool)
        .await?;
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        EnqueueOutboxParams, OutboxRepo, RECORD_ONLY_TOPICS, RestartHold, TOPIC_MEDIA_DELETE,
        compute_backoff_secs,
    };
    use crate::{Database, DbConfig};

    /// Runs on an empty throwaway database:
    /// `MERIDIAN_OUTBOX_TEST_DATABASE_URL=… cargo test -p meridian-db -- --ignored restart`.
    #[tokio::test]
    #[ignore = "needs an empty database in MERIDIAN_OUTBOX_TEST_DATABASE_URL"]
    async fn restart_parks_jobs_until_an_admin_decides() {
        let url = std::env::var("MERIDIAN_OUTBOX_TEST_DATABASE_URL").unwrap();
        let db = Database::connect_and_migrate(&DbConfig::new(url))
            .await
            .unwrap();
        let pool = db.pool();
        sqlx::query("DELETE FROM outbox_jobs")
            .execute(pool)
            .await
            .unwrap();
        let enqueue = async |key: &str| {
            OutboxRepo::enqueue(
                pool,
                EnqueueOutboxParams {
                    topic: "test",
                    dedupe_key: Some(key),
                    payload: &json!({}),
                    max_attempts: 1,
                    delay_secs: 0,
                },
            )
            .await
            .unwrap()
        };
        let claim = async || OutboxRepo::claim_due_jobs(pool, "w", 1).await.unwrap();

        let running = enqueue("a").await;
        assert_eq!(claim().await[0].id, running.id);
        let queued = enqueue("b").await;
        let again = enqueue("c").await;

        // An ordinary stop: the job starts again and the lost run is not counted.
        OutboxRepo::interrupt_running(pool, false).await.unwrap();
        let reclaimed = claim().await;
        assert_eq!((reclaimed[0].id, reclaimed[0].attempts), (running.id, 1));

        // A restart from the web console: nothing starts before the decision.
        assert_eq!(OutboxRepo::interrupt_running(pool, true).await.unwrap(), 3);
        assert!(claim().await.is_empty());
        let (current, waiting) = OutboxRepo::restart_holds(pool).await.unwrap();
        assert_eq!((current.len(), current[0].id, waiting), (1, running.id, 2));

        // Asking for the same work again is a decision too.
        assert_eq!(enqueue("c").await.id, again.id);
        assert_eq!(claim().await[0].id, again.id);

        let cancelled = OutboxRepo::resolve_restart_hold(pool, RestartHold::Queued, false)
            .await
            .unwrap();
        assert_eq!(cancelled.len(), 1);
        assert_eq!(
            (cancelled[0].id, cancelled[0].status.as_str()),
            (queued.id, "cancelled")
        );
        OutboxRepo::resolve_restart_hold(pool, RestartHold::Current, true)
            .await
            .unwrap();
        assert_eq!(claim().await[0].id, running.id);

        // A record of work done elsewhere is never claimed and cannot be retried.
        let started = time::OffsetDateTime::now_utc() - time::Duration::seconds(3);
        let failed = OutboxRepo::record_finished(
            pool,
            RECORD_ONLY_TOPICS[0],
            &json!({}),
            &json!({}),
            Some("boom"),
            started,
        )
        .await
        .unwrap();
        assert_eq!(failed.status, "dead_letter");
        assert_eq!(failed.last_error.as_deref(), Some("boom"));
        assert!(failed.updated_at > failed.created_at);
        let done = OutboxRepo::record_finished(
            pool,
            TOPIC_MEDIA_DELETE,
            &json!({}),
            &json!({}),
            None,
            started,
        )
        .await
        .unwrap();
        assert_eq!(done.status, "succeeded");
        assert!(
            OutboxRepo::retry_now(pool, failed.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(claim().await.is_empty());
        sqlx::query("DELETE FROM outbox_jobs")
            .execute(pool)
            .await
            .unwrap();
    }

    #[test]
    fn exponential_backoff_scales_and_caps_at_600s() {
        assert_eq!(compute_backoff_secs(1), 10);
        assert_eq!(compute_backoff_secs(2), 20);
        assert_eq!(compute_backoff_secs(3), 40);
        assert_eq!(compute_backoff_secs(4), 80);
        assert_eq!(compute_backoff_secs(10), 600);
        assert_eq!(compute_backoff_secs(0), 10);
    }
}
