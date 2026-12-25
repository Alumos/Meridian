//! Typed repositories for visual workflows (`workflows`, `workflow_revisions`) and their runs
//! (`workflow_runs`, `workflow_items`, `workflow_node_executions`, `workflow_run_logs`).

use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// A saved workflow.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct WorkflowRecord {
    pub id: Uuid,
    pub slug: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub enabled: bool,
    pub is_system_template: bool,
    pub template_version: Option<String>,
    pub trigger_spec: Value,
    pub graph_json: Value,
    pub current_revision: i32,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// A workflow run.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct WorkflowRunRecord {
    pub id: Uuid,
    pub workflow_id: Uuid,
    pub status: String,
    pub trigger_kind: String,
    pub summary: Option<String>,
    pub progress: Option<Value>,
    pub cancel_requested: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub finished_at: Option<OffsetDateTime>,
}

pub const WORKFLOW_RUN_DELETABLE_STATUSES: [&str; 3] = ["succeeded", "failed", "cancelled"];

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct WorkflowRunWithWorkflowRecord {
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub run: WorkflowRunRecord,
    pub workflow_name: String,
    pub is_system_template: bool,
}

#[derive(Debug, FromRow, Serialize)]
pub struct WorkflowRunStats {
    pub pending: i64,
    pub running: i64,
    pub succeeded: i64,
    pub failed: i64,
    pub cancelled: i64,
}

/// One node's execution inside a run.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct NodeExecutionRecord {
    pub id: Uuid,
    pub node_id: String,
    pub node_type: String,
    pub status: String,
    pub attempts: i16,
    pub outputs_json: Value,
    pub progress: Option<Value>,
    pub active_branch: Option<String>,
    pub error_message: Option<String>,
    pub duration_ms: Option<i32>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub started_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub finished_at: Option<OffsetDateTime>,
}

/// A run log line.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct RunLogRecord {
    pub id: i64,
    pub node_exec_id: Option<Uuid>,
    pub level: String,
    pub message: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Fields written when creating or saving a workflow.
#[derive(Debug, Clone)]
pub struct SaveWorkflowParams<'a> {
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub trigger_spec: &'a Value,
    pub graph_json: &'a Value,
}

/// Fields of a built-in workflow seeded on startup.
#[derive(Debug, Clone)]
pub struct SystemWorkflowParams<'a> {
    pub slug: &'a str,
    pub template_version: &'a str,
    pub enabled: bool,
    pub workflow: SaveWorkflowParams<'a>,
}

/// Node execution fields written when a node finishes (or is skipped).
#[derive(Debug, Clone)]
pub struct NodeExecutionParams<'a> {
    pub run_id: Uuid,
    pub item_id: Uuid,
    pub node_id: &'a str,
    pub node_type: &'a str,
    pub resource_class: &'a str,
    pub status: &'a str,
    pub attempts: i16,
    pub inputs_json: &'a Value,
    pub outputs_json: &'a Value,
    pub active_branch: Option<&'a str>,
    pub error_message: Option<&'a str>,
    pub duration_ms: Option<i32>,
    pub started_at: Option<OffsetDateTime>,
}

macro_rules! workflow_cols {
    () => {
        "id, slug, name, description, enabled, is_system_template, template_version, \
         trigger_spec, graph_json, current_revision, created_at, updated_at"
    };
}

macro_rules! run_cols {
    () => {
        "id, workflow_id, status, trigger_kind, summary, progress, cancel_requested, \
         started_at, finished_at"
    };
}

macro_rules! workflow_select {
    ($tail:literal) => {
        concat!("SELECT ", workflow_cols!(), " FROM workflows ", $tail)
    };
}

macro_rules! run_select {
    ($tail:literal) => {
        concat!("SELECT ", run_cols!(), " FROM workflow_runs ", $tail)
    };
}

/// Repository for workflows and runs.
pub struct WorkflowRepo;

impl WorkflowRepo {
    /// All workflows, built-in first, then by name.
    pub async fn list(pool: &PgPool) -> Result<Vec<WorkflowRecord>, DbError> {
        Ok(sqlx::query_as(workflow_select!(
            "ORDER BY is_system_template DESC, created_at, name"
        ))
        .fetch_all(pool)
        .await?)
    }

    /// Enabled workflows.
    pub async fn list_enabled(pool: &PgPool) -> Result<Vec<WorkflowRecord>, DbError> {
        Ok(sqlx::query_as(workflow_select!("WHERE enabled"))
            .fetch_all(pool)
            .await?)
    }

    pub async fn get(pool: &PgPool, id: Uuid) -> Result<Option<WorkflowRecord>, DbError> {
        Ok(sqlx::query_as(workflow_select!("WHERE id = $1"))
            .bind(id)
            .fetch_optional(pool)
            .await?)
    }

    pub async fn get_by_slug(pool: &PgPool, slug: &str) -> Result<Option<WorkflowRecord>, DbError> {
        Ok(sqlx::query_as(workflow_select!("WHERE slug = $1"))
            .bind(slug)
            .fetch_optional(pool)
            .await?)
    }

    /// Creates a user workflow (disabled until switched on) with revision 1.
    pub async fn create(
        pool: &PgPool,
        params: &SaveWorkflowParams<'_>,
        actor: Option<Uuid>,
    ) -> Result<WorkflowRecord, DbError> {
        let mut tx = pool.begin().await?;
        let rec: WorkflowRecord = sqlx::query_as(concat!(
            "INSERT INTO workflows (id, name, description, trigger_spec, graph_json, enabled) \
             VALUES ($1, $2, $3, $4, $5, FALSE) RETURNING ",
            workflow_cols!()
        ))
        .bind(Uuid::now_v7())
        .bind(params.name)
        .bind(params.description)
        .bind(params.trigger_spec)
        .bind(params.graph_json)
        .fetch_one(&mut *tx)
        .await?;
        insert_revision(&mut tx, &rec, "创建", actor).await?;
        tx.commit().await?;
        Ok(rec)
    }

    /// Inserts a built-in workflow unless one with the same slug already exists.
    pub async fn ensure_system(
        pool: &PgPool,
        params: &SystemWorkflowParams<'_>,
    ) -> Result<bool, DbError> {
        let mut tx = pool.begin().await?;
        let rec: Option<WorkflowRecord> = sqlx::query_as(concat!(
            "INSERT INTO workflows (id, slug, name, description, trigger_spec, graph_json, enabled, \
                                    is_system_template, template_id, template_version) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, TRUE, $2, $8) \
             ON CONFLICT (slug) DO NOTHING RETURNING ",
            workflow_cols!()
        ))
        .bind(Uuid::now_v7())
        .bind(params.slug)
        .bind(params.workflow.name)
        .bind(params.workflow.description)
        .bind(params.workflow.trigger_spec)
        .bind(params.workflow.graph_json)
        .bind(params.enabled)
        .bind(params.template_version)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(rec) = &rec {
            insert_revision(&mut tx, rec, "内置", None).await?;
        }
        tx.commit().await?;
        Ok(rec.is_some())
    }

    /// Records which built-in template version a system workflow has been reconciled with.
    pub async fn set_template_version(
        pool: &PgPool,
        id: Uuid,
        version: &str,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE workflows SET template_version = $2 WHERE id = $1")
            .bind(id)
            .bind(version)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Saves a new revision of the graph, name and description.
    pub async fn update(
        pool: &PgPool,
        id: Uuid,
        params: &SaveWorkflowParams<'_>,
        actor: Option<Uuid>,
    ) -> Result<Option<WorkflowRecord>, DbError> {
        let mut tx = pool.begin().await?;
        let rec: Option<WorkflowRecord> = sqlx::query_as(concat!(
            "UPDATE workflows \
             SET name = $2, description = $3, trigger_spec = $4, graph_json = $5, \
                 current_revision = current_revision + 1, updated_at = now() \
             WHERE id = $1 RETURNING ",
            workflow_cols!()
        ))
        .bind(id)
        .bind(params.name)
        .bind(params.description)
        .bind(params.trigger_spec)
        .bind(params.graph_json)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(rec) = &rec {
            insert_revision(&mut tx, rec, "编辑", actor).await?;
        }
        tx.commit().await?;
        Ok(rec)
    }

    /// Switches a workflow on or off; turning it on restarts its schedule from now.
    pub async fn set_enabled(
        pool: &PgPool,
        id: Uuid,
        enabled: bool,
    ) -> Result<Option<WorkflowRecord>, DbError> {
        Ok(sqlx::query_as(concat!(
            "UPDATE workflows SET enabled = $2, updated_at = now() WHERE id = $1 RETURNING ",
            workflow_cols!()
        ))
        .bind(id)
        .bind(enabled)
        .fetch_optional(pool)
        .await?)
    }

    /// Deletes a user workflow; built-in ones are kept (they can be switched off instead).
    pub async fn delete_user(pool: &PgPool, id: Uuid) -> Result<bool, DbError> {
        let done = sqlx::query("DELETE FROM workflows WHERE id = $1 AND NOT is_system_template")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// The most recent run of each workflow.
    pub async fn latest_runs(pool: &PgPool) -> Result<Vec<WorkflowRunRecord>, DbError> {
        Ok(sqlx::query_as(concat!(
            "SELECT DISTINCT ON (workflow_id) ",
            run_cols!(),
            " FROM workflow_runs ORDER BY workflow_id, started_at DESC"
        ))
        .fetch_all(pool)
        .await?)
    }

    /// Start time of the latest scheduled run of a workflow.
    pub async fn last_scheduled_start(
        pool: &PgPool,
        workflow_id: Uuid,
    ) -> Result<Option<OffsetDateTime>, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT max(started_at) FROM workflow_runs
             WHERE workflow_id = $1 AND trigger_kind = 'schedule'",
        )
        .bind(workflow_id)
        .fetch_one(pool)
        .await?)
    }

    /// Whether a run of the workflow is queued or running.
    pub async fn has_active_run(pool: &PgPool, workflow_id: Uuid) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM workflow_runs
                            WHERE workflow_id = $1 AND status IN ('pending', 'running'))",
        )
        .bind(workflow_id)
        .fetch_one(pool)
        .await?)
    }

    /// Queues a run with a snapshot of the graph it will execute.
    pub async fn create_run(
        pool: &PgPool,
        workflow_id: Uuid,
        trigger_kind: &str,
        graph_snapshot: &Value,
    ) -> Result<WorkflowRunRecord, DbError> {
        Ok(sqlx::query_as(concat!(
            "INSERT INTO workflow_runs (id, workflow_id, status, trigger_kind, graph_snapshot) \
             VALUES ($1, $2, 'pending', $3, $4) RETURNING ",
            run_cols!()
        ))
        .bind(Uuid::now_v7())
        .bind(workflow_id)
        .bind(trigger_kind)
        .bind(graph_snapshot)
        .fetch_one(pool)
        .await?)
    }

    pub async fn get_run(
        pool: &PgPool,
        run_id: Uuid,
    ) -> Result<Option<WorkflowRunRecord>, DbError> {
        Ok(sqlx::query_as(run_select!("WHERE id = $1"))
            .bind(run_id)
            .fetch_optional(pool)
            .await?)
    }

    /// The graph a run executes.
    pub async fn run_graph(pool: &PgPool, run_id: Uuid) -> Result<Option<Value>, DbError> {
        Ok(
            sqlx::query_scalar("SELECT graph_snapshot FROM workflow_runs WHERE id = $1")
                .bind(run_id)
                .fetch_optional(pool)
                .await?,
        )
    }

    /// Marks a run running and clears any partial results from an interrupted attempt;
    /// returns the id of its single work item.
    pub async fn begin_run(pool: &PgPool, run_id: Uuid) -> Result<Uuid, DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM workflow_items WHERE run_id = $1")
            .bind(run_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM workflow_run_logs WHERE run_id = $1")
            .bind(run_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE workflow_runs SET status = 'running', started_at = now(), finished_at = NULL,
                    summary = NULL, progress = NULL, total_items = 1, completed_items = 0, failed_items = 0
             WHERE id = $1",
        )
        .bind(run_id)
        .execute(&mut *tx)
        .await?;
        let item_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO workflow_items (id, run_id, item_index, item_key, status)
             VALUES ($1, $2, 0, 'run', 'running')",
        )
        .bind(item_id)
        .bind(run_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(item_id)
    }

    /// Records a run's final status and summary.
    pub async fn finish_run(
        pool: &PgPool,
        run_id: Uuid,
        status: &str,
        summary: &str,
    ) -> Result<(), DbError> {
        let failed = i32::from(status == "failed");
        sqlx::query(
            "UPDATE workflow_runs SET status = $2, summary = $3, finished_at = now(),
                    completed_items = 1 - $4, failed_items = $4
             WHERE id = $1",
        )
        .bind(run_id)
        .bind(status)
        .bind(summary)
        .bind(failed)
        .execute(pool)
        .await?;
        sqlx::query("UPDATE workflow_items SET status = $2, updated_at = now() WHERE run_id = $1")
            .bind(run_id)
            .bind(match status {
                "succeeded" => "succeeded",
                "cancelled" => "cancelled",
                _ => "failed",
            })
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Flags a queued or running run for cancellation; `false` when it already ended.
    pub async fn request_cancel(pool: &PgPool, run_id: Uuid) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE workflow_runs SET cancel_requested = TRUE
             WHERE id = $1 AND status IN ('pending', 'running')",
        )
        .bind(run_id)
        .execute(pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    pub async fn cancel_requested(pool: &PgPool, run_id: Uuid) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar::<_, bool>(
            "SELECT cancel_requested FROM workflow_runs WHERE id = $1",
        )
        .bind(run_id)
        .fetch_optional(pool)
        .await?
        .unwrap_or(true))
    }

    /// Persists one progress snapshot for the run and its current node together.
    pub async fn set_progress(
        pool: &PgPool,
        run_id: Uuid,
        item_id: Uuid,
        node_id: &str,
        progress: &Value,
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("UPDATE workflow_runs SET progress = $2 WHERE id = $1 AND status = 'running'")
            .bind(run_id)
            .bind(progress)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE workflow_node_executions SET progress = $3, updated_at = now()
                     WHERE item_id = $1 AND node_id = $2 AND status = 'running'",
        )
        .bind(item_id)
        .bind(node_id)
        .bind(progress)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Records a node that starts, finishes or is skipped; preserves its progress and identity.
    pub async fn record_node(
        pool: &PgPool,
        params: &NodeExecutionParams<'_>,
    ) -> Result<Uuid, DbError> {
        let id = sqlx::query_scalar(
            "INSERT INTO workflow_node_executions
                (id, run_id, item_id, node_id, node_type, resource_class, status, attempts,
                 inputs_json, outputs_json, active_branch, error_message, duration_ms,
                 started_at, finished_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14,
                     CASE WHEN $7 = 'running' THEN NULL ELSE now() END)
             ON CONFLICT (item_id, node_id) DO UPDATE
             SET status = EXCLUDED.status, attempts = EXCLUDED.attempts,
                 inputs_json = EXCLUDED.inputs_json, outputs_json = EXCLUDED.outputs_json,
                 active_branch = EXCLUDED.active_branch, error_message = EXCLUDED.error_message,
                 duration_ms = EXCLUDED.duration_ms,
                 started_at = COALESCE(workflow_node_executions.started_at, EXCLUDED.started_at),
                 finished_at = EXCLUDED.finished_at, updated_at = now()
             RETURNING id",
        )
        .bind(Uuid::now_v7())
        .bind(params.run_id)
        .bind(params.item_id)
        .bind(params.node_id)
        .bind(params.node_type)
        .bind(params.resource_class)
        .bind(params.status)
        .bind(params.attempts)
        .bind(params.inputs_json)
        .bind(params.outputs_json)
        .bind(params.active_branch)
        .bind(params.error_message)
        .bind(params.duration_ms)
        .bind(params.started_at)
        .fetch_one(pool)
        .await?;
        Ok(id)
    }

    /// Appends a log line to a run.
    pub async fn log(
        pool: &PgPool,
        run_id: Uuid,
        level: &str,
        message: &str,
        context: &Value,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO workflow_run_logs (run_id, level, message, context_json)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(run_id)
        .bind(level)
        .bind(message)
        .bind(context)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// One page of a workflow's runs, newest first, and the total.
    pub async fn list_runs(
        pool: &PgPool,
        workflow_id: Uuid,
        offset: i64,
        limit: i64,
    ) -> Result<(Vec<WorkflowRunRecord>, i64), DbError> {
        let rows = sqlx::query_as(run_select!(
            "WHERE workflow_id = $1 ORDER BY started_at DESC LIMIT $2 OFFSET $3"
        ))
        .bind(workflow_id)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        let total = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_runs WHERE workflow_id = $1")
            .bind(workflow_id)
            .fetch_one(pool)
            .await?;
        Ok((rows, total))
    }

    /// Node executions and log lines of a run.
    pub async fn run_detail(
        pool: &PgPool,
        run_id: Uuid,
    ) -> Result<(Vec<NodeExecutionRecord>, Vec<RunLogRecord>), DbError> {
        let nodes = sqlx::query_as(
            "SELECT id, node_id, node_type, status, attempts, outputs_json, progress, active_branch,
                    error_message, duration_ms, started_at, finished_at
             FROM workflow_node_executions WHERE run_id = $1 ORDER BY created_at, id",
        )
        .bind(run_id)
        .fetch_all(pool)
        .await?;
        let logs = sqlx::query_as(
            "SELECT id, node_exec_id, level, message, created_at
             FROM workflow_run_logs WHERE run_id = $1 ORDER BY id LIMIT 500",
        )
        .bind(run_id)
        .fetch_all(pool)
        .await?;
        Ok((nodes, logs))
    }

    /// One global page of existing workflow runs, including runs created before this feature.
    pub async fn list_all_runs(
        pool: &PgPool,
        workflow_id: Option<Uuid>,
        statuses: &[&str],
        offset: i64,
        limit: i64,
    ) -> Result<(Vec<WorkflowRunWithWorkflowRecord>, i64), DbError> {
        let rows = sqlx::query_as(
            "SELECT r.id, r.workflow_id, r.status, r.trigger_kind, r.summary, r.progress,
                    r.cancel_requested, r.started_at, r.finished_at,
                    w.name AS workflow_name, w.is_system_template
             FROM workflow_runs r JOIN workflows w ON w.id = r.workflow_id
             WHERE ($1::uuid IS NULL OR r.workflow_id = $1)
               AND (cardinality($2::text[]) = 0 OR r.status = ANY($2))
             ORDER BY r.started_at DESC, r.id DESC LIMIT $3 OFFSET $4",
        )
        .bind(workflow_id)
        .bind(statuses)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        let total = sqlx::query_scalar(
            "SELECT count(*) FROM workflow_runs
             WHERE ($1::uuid IS NULL OR workflow_id = $1)
               AND (cardinality($2::text[]) = 0 OR status = ANY($2))",
        )
        .bind(workflow_id)
        .bind(statuses)
        .fetch_one(pool)
        .await?;
        Ok((rows, total))
    }

    pub async fn run_stats(pool: &PgPool) -> Result<WorkflowRunStats, DbError> {
        Ok(sqlx::query_as(
            "SELECT count(*) FILTER (WHERE status = 'pending') AS pending,
                    count(*) FILTER (WHERE status = 'running') AS running,
                    count(*) FILTER (WHERE status = 'succeeded') AS succeeded,
                    count(*) FILTER (WHERE status = 'failed') AS failed,
                    count(*) FILTER (WHERE status = 'cancelled') AS cancelled
             FROM workflow_runs",
        )
        .fetch_one(pool)
        .await?)
    }

    pub async fn delete_finished_runs(pool: &PgPool, ids: &[Uuid]) -> Result<u64, DbError> {
        let done = sqlx::query("DELETE FROM workflow_runs WHERE id = ANY($1) AND status = ANY($2)")
            .bind(ids)
            .bind(&WORKFLOW_RUN_DELETABLE_STATUSES[..])
            .execute(pool)
            .await?;
        Ok(done.rows_affected())
    }

    pub async fn cleanup_runs_filtered(
        pool: &PgPool,
        statuses: &[String],
        before: Option<OffsetDateTime>,
        dry_run: bool,
    ) -> Result<u64, DbError> {
        let allowed: Vec<&str> = statuses
            .iter()
            .map(String::as_str)
            .filter(|status| WORKFLOW_RUN_DELETABLE_STATUSES.contains(status))
            .collect();
        if dry_run {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM workflow_runs WHERE status = ANY($1)
                                                 AND ($2::timestamptz IS NULL OR started_at < $2)",
            )
            .bind(&allowed)
            .bind(before)
            .fetch_one(pool)
            .await?;
            Ok(u64::try_from(count).unwrap_or(0))
        } else {
            let done = sqlx::query(
                "DELETE FROM workflow_runs WHERE status = ANY($1)
                                    AND ($2::timestamptz IS NULL OR started_at < $2)",
            )
            .bind(&allowed)
            .bind(before)
            .execute(pool)
            .await?;
            Ok(done.rows_affected())
        }
    }

    /// Deletes finished runs started before `before`.
    pub async fn cleanup_runs(pool: &PgPool, before: OffsetDateTime) -> Result<u64, DbError> {
        let done = sqlx::query(
            "DELETE FROM workflow_runs
             WHERE started_at < $1 AND status NOT IN ('pending', 'running')",
        )
        .bind(before)
        .execute(pool)
        .await?;
        Ok(done.rows_affected())
    }

    /// Runs execute inside the server process, so any run still `pending`/`running` at startup
    /// was cut short by a restart.
    pub async fn fail_orphaned_runs(pool: &PgPool) -> Result<u64, DbError> {
        let mut tx = pool.begin().await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE workflow_runs SET status = 'failed', summary = '服务重启，运行中断',
                    finished_at = now()
             WHERE status IN ('pending', 'running') RETURNING id",
        )
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE workflow_items SET status = 'failed', updated_at = now()
                     WHERE run_id = ANY($1) AND status = 'running'",
        )
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE workflow_node_executions SET status = 'failed_fatal',
                     error_message = '服务重启，运行中断', finished_at = now(), updated_at = now()
                     WHERE run_id = ANY($1) AND status = 'running'",
        )
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(ids.len() as u64)
    }
}

async fn insert_revision(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    rec: &WorkflowRecord,
    summary: &str,
    actor: Option<Uuid>,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO workflow_revisions
            (workflow_id, revision_no, trigger_spec, graph_json, change_summary, actor_user_id)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(rec.id)
    .bind(rec.current_revision)
    .bind(&rec.trigger_spec)
    .bind(&rec.graph_json)
    .bind(summary)
    .bind(actor)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
