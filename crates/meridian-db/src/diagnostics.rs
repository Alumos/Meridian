//! Aggregate counts used by the Doctor health check.

use sqlx::{FromRow, PgPool};

use crate::DbError;

/// Counts of things that usually need a person's attention.
#[derive(Debug, Clone, Copy, FromRow)]
pub struct DiagnosticCounts {
    /// Organize logs waiting for a manual match.
    pub manual_logs: i64,
    /// Share-ingested nodes whose share has expired.
    pub invalid_shares: i64,
    /// Distinct shares among them.
    pub invalid_share_links: i64,
    /// Workflow runs that failed in the last 24 hours.
    pub failed_runs_24h: i64,
    /// Outbox jobs queued for more than 30 minutes.
    pub stale_jobs: i64,
}

/// Repository for diagnostics.
pub struct DiagnosticsRepo;

impl DiagnosticsRepo {
    /// `(usage, stat)` of the cgroup the database runs in (v2, then v1). `None` when it does not
    /// run in a container of its own, or the role may not read server files.
    pub async fn database_cgroup_memory(
        pool: &PgPool,
    ) -> Result<Option<(String, String)>, DbError> {
        // Asked first: for other roles the function call itself is an error, even in a dead branch.
        let readable: bool = sqlx::query_scalar("SELECT current_setting('is_superuser') = 'on'")
            .fetch_one(pool)
            .await?;
        if !readable {
            return Ok(None);
        }
        let (usage, stat) = sqlx::query_as::<_, (Option<String>, Option<String>)>(
            r"
            SELECT COALESCE(
                       pg_read_file('/sys/fs/cgroup/memory.current', true),
                       pg_read_file('/sys/fs/cgroup/memory/memory.usage_in_bytes', true)),
                   COALESCE(
                       pg_read_file('/sys/fs/cgroup/memory.stat', true),
                       pg_read_file('/sys/fs/cgroup/memory/memory.stat', true))
            ",
        )
        .fetch_one(pool)
        .await?;
        Ok(usage.zip(stat))
    }

    pub async fn counts(pool: &PgPool) -> Result<DiagnosticCounts, DbError> {
        Ok(sqlx::query_as(
            "SELECT
                (SELECT COUNT(*) FROM organize_logs
                  WHERE status IN ('needs_manual_fix', 'failed_retry')) AS manual_logs,
                (SELECT COUNT(*) FROM storage_nodes
                  WHERE is_zero_byte_share AND NOT share_valid) AS invalid_shares,
                (SELECT COUNT(DISTINCT (account_id, share_code)) FROM storage_nodes
                  WHERE is_zero_byte_share AND NOT share_valid) AS invalid_share_links,
                (SELECT COUNT(*) FROM workflow_runs
                  WHERE status = 'failed' AND started_at > now() - interval '24 hours')
                  AS failed_runs_24h,
                (SELECT COUNT(*) FROM outbox_jobs
                  WHERE status = 'pending' AND run_after < now() - interval '30 minutes')
                  AS stale_jobs",
        )
        .fetch_one(pool)
        .await?)
    }

    /// Server version and current time zone of the database, as a liveness probe.
    pub async fn ping(pool: &PgPool) -> Result<String, DbError> {
        Ok(
            sqlx::query_scalar("SELECT current_setting('server_version')")
                .fetch_one(pool)
                .await?,
        )
    }
}
