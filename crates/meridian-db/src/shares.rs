//! Validity state of 0-byte ingested shares (`share_links`) and the records a cleanup removes.

use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// One ingested share with its validity state.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ShareLinkRow {
    pub account_id: Uuid,
    pub account_name: String,
    pub share_code: String,
    pub receive_code: Option<String>,
    pub title: Option<String>,
    pub valid: bool,
    /// The share has no end date.
    pub long_term: bool,
    /// When the share closes; empty for long-term shares and while 115 has not said.
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub checked_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub invalid_since: Option<OffsetDateTime>,
    pub failed_checks: i32,
    pub last_error: Option<String>,
}

/// Identifies one share of one account.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, FromRow, Serialize, Deserialize)]
pub struct ShareKey {
    pub account_id: Uuid,
    pub share_code: String,
}

/// Result of one `share/snap` check.
#[derive(Debug, Clone)]
pub enum ShareCheckResult {
    Alive {
        title: Option<String>,
        long_term: bool,
        expires_at: Option<OffsetDateTime>,
    },
    Dead {
        error: String,
    },
}

/// A library file that plays from a share.
#[derive(Debug, Clone, FromRow)]
pub struct ShareMediaFile {
    pub media_file_id: Uuid,
    pub media_item_id: Uuid,
    pub library_id: Uuid,
    pub work: String,
}

/// Records removed by [`ShareRepo::delete_share_leftovers`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ShareLeftovers {
    pub organize_logs: u64,
    pub nodes: u64,
}

/// `片名 (年份)` of the joined `media_items i`.
macro_rules! work_label {
    () => {
        "CASE WHEN i.release_year IS NULL THEN i.title ELSE i.title || ' (' || i.release_year || ')' END"
    };
}

/// Shares as [`ShareLinkRow`], expired first; `$1`/`$2` (account, share code) pick one.
macro_rules! share_rows {
    () => {
        r"
        WITH nodes AS (
            SELECT account_id, share_code,
                   MAX(share_receive_code) AS receive_code,
                   BOOL_AND(share_valid) AS valid
            FROM storage_nodes
            WHERE is_zero_byte_share AND share_code IS NOT NULL
              AND ($1::uuid IS NULL OR (account_id = $1 AND share_code = $2::text))
            GROUP BY account_id, share_code
        )
        SELECT n.account_id, a.display_name AS account_name, n.share_code, n.receive_code,
               l.title, n.valid, COALESCE(l.long_term, FALSE) AS long_term, l.expires_at,
               l.checked_at, l.invalid_since,
               COALESCE(l.failed_checks, 0) AS failed_checks, l.last_error
        FROM nodes n
        JOIN storage_accounts a ON a.id = n.account_id
        LEFT JOIN share_links l USING (account_id, share_code)
        ORDER BY n.valid, l.invalid_since NULLS LAST, l.title NULLS LAST, n.share_code
        "
    };
}

/// Repository for share validity state.
pub struct ShareRepo;

impl ShareRepo {
    /// Lists every ingested share, expired ones first.
    pub async fn list(pool: &PgPool) -> Result<Vec<ShareLinkRow>, DbError> {
        Ok(sqlx::query_as::<_, ShareLinkRow>(share_rows!())
            .bind(None::<Uuid>)
            .bind(None::<&str>)
            .fetch_all(pool)
            .await?)
    }

    /// One page of ingested shares in [`Self::list`] order.
    pub async fn list_page(
        pool: &PgPool,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<ShareLinkRow>, DbError> {
        Ok(
            sqlx::query_as::<_, ShareLinkRow>(concat!(share_rows!(), " LIMIT $3 OFFSET $4"))
                .bind(None::<Uuid>)
                .bind(None::<&str>)
                .bind(limit.max(1))
                .bind(offset.max(0))
                .fetch_all(pool)
                .await?,
        )
    }

    /// One share, if any of its files is still indexed.
    pub async fn get(
        pool: &PgPool,
        account_id: Uuid,
        share_code: &str,
    ) -> Result<Option<ShareLinkRow>, DbError> {
        Ok(sqlx::query_as::<_, ShareLinkRow>(share_rows!())
            .bind(account_id)
            .bind(share_code)
            .fetch_optional(pool)
            .await?)
    }

    /// `(shares, expired shares)`.
    pub async fn counts(pool: &PgPool) -> Result<(i64, i64), DbError> {
        Ok(sqlx::query_as(
            r"
            SELECT COUNT(*), COUNT(*) FILTER (WHERE NOT valid)
            FROM (SELECT BOOL_AND(share_valid) AS valid
                  FROM storage_nodes
                  WHERE is_zero_byte_share AND share_code IS NOT NULL
                  GROUP BY account_id, share_code) s
            ",
        )
        .fetch_one(pool)
        .await?)
    }

    /// Stores a check result on the share and its nodes; returns the nodes whose flag changed.
    pub async fn record_check(
        pool: &PgPool,
        account_id: Uuid,
        share_code: &str,
        result: &ShareCheckResult,
    ) -> Result<u64, DbError> {
        let mut tx = pool.begin().await?;
        let alive = matches!(result, ShareCheckResult::Alive { .. });
        let changed = sqlx::query(
            r"
            UPDATE storage_nodes
            SET share_valid = $3, synced_at = now()
            WHERE account_id = $1 AND share_code = $2 AND is_zero_byte_share
              AND share_valid IS DISTINCT FROM $3
            ",
        )
        .bind(account_id)
        .bind(share_code)
        .bind(alive)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        match result {
            ShareCheckResult::Alive {
                title,
                long_term,
                expires_at,
            } => {
                sqlx::query(
                    r"
                    INSERT INTO share_links
                        (account_id, share_code, title, checked_at, long_term, expires_at)
                    VALUES ($1, $2, $3, now(), $4, $5)
                    ON CONFLICT (account_id, share_code) DO UPDATE
                    SET title = COALESCE(EXCLUDED.title, share_links.title),
                        long_term = CASE
                            WHEN EXCLUDED.long_term OR EXCLUDED.expires_at IS NOT NULL
                            THEN EXCLUDED.long_term ELSE share_links.long_term END,
                        expires_at = CASE
                            WHEN EXCLUDED.long_term OR EXCLUDED.expires_at IS NOT NULL
                            THEN EXCLUDED.expires_at ELSE share_links.expires_at END,
                        checked_at = now(), invalid_since = NULL, failed_checks = 0,
                        last_error = NULL
                    ",
                )
                .bind(account_id)
                .bind(share_code)
                .bind(title.as_deref())
                .bind(long_term)
                .bind(expires_at)
                .execute(&mut *tx)
                .await?;
            }
            ShareCheckResult::Dead { error } => {
                sqlx::query(
                    r"
                    INSERT INTO share_links
                        (account_id, share_code, checked_at, invalid_since, failed_checks, last_error)
                    VALUES ($1, $2, now(), now(), 1, $3)
                    ON CONFLICT (account_id, share_code) DO UPDATE
                    SET checked_at = now(),
                        invalid_since = COALESCE(share_links.invalid_since, now()),
                        failed_checks = share_links.failed_checks + 1,
                        last_error = EXCLUDED.last_error
                    ",
                )
                .bind(account_id)
                .bind(share_code)
                .bind(error)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(changed)
    }

    /// Shares that failed at least `min_checks` checks in a row and have been failing for at
    /// least `grace_hours`: the ones an automatic cleanup may remove.
    pub async fn list_due_for_cleanup(
        pool: &PgPool,
        min_checks: i32,
        grace_hours: i32,
    ) -> Result<Vec<ShareKey>, DbError> {
        Ok(sqlx::query_as::<_, ShareKey>(
            r"
            SELECT l.account_id, l.share_code
            FROM share_links l
            WHERE l.failed_checks >= $1
              AND l.invalid_since <= now() - make_interval(hours => $2)
              AND EXISTS (SELECT 1 FROM storage_nodes n
                          WHERE n.account_id = l.account_id AND n.share_code = l.share_code
                            AND n.is_zero_byte_share AND NOT n.share_valid)
            ORDER BY l.invalid_since
            ",
        )
        .bind(min_checks)
        .bind(grace_hours)
        .fetch_all(pool)
        .await?)
    }

    /// Every share whose nodes are flagged expired.
    pub async fn list_expired(pool: &PgPool) -> Result<Vec<ShareKey>, DbError> {
        Ok(sqlx::query_as::<_, ShareKey>(
            r"
            SELECT account_id, share_code
            FROM storage_nodes
            WHERE is_zero_byte_share AND share_code IS NOT NULL
            GROUP BY account_id, share_code
            HAVING NOT BOOL_AND(share_valid)
            ORDER BY share_code
            ",
        )
        .fetch_all(pool)
        .await?)
    }

    /// Open shares with an end date that still serve a current library file.
    pub async fn list_expiring(pool: &PgPool) -> Result<Vec<ShareKey>, DbError> {
        Ok(sqlx::query_as::<_, ShareKey>(
            r"
            SELECT l.account_id, l.share_code
            FROM share_links l
            WHERE l.expires_at IS NOT NULL AND NOT l.long_term
              AND EXISTS (SELECT 1 FROM storage_nodes n
                          JOIN media_files f ON f.storage_node_id = n.id AND f.is_current
                          WHERE n.account_id = l.account_id AND n.share_code = l.share_code
                            AND n.is_zero_byte_share AND n.share_valid)
            ORDER BY l.expires_at
            ",
        )
        .fetch_all(pool)
        .await?)
    }

    /// The library files that play from `share_code`.
    pub async fn media_files(
        pool: &PgPool,
        account_id: Uuid,
        share_code: &str,
    ) -> Result<Vec<ShareMediaFile>, DbError> {
        const SQL: &str = concat!(
            r"
            SELECT f.id AS media_file_id, i.id AS media_item_id, i.library_id, ",
            work_label!(),
            r" AS work
            FROM storage_nodes n
            JOIN media_files f ON f.storage_node_id = n.id
            JOIN media_items i ON i.id = f.media_item_id
            WHERE n.account_id = $1 AND n.share_code = $2 AND n.is_zero_byte_share
            ORDER BY i.title, f.local_or_strm_path
            "
        );
        Ok(sqlx::query_as::<_, ShareMediaFile>(SQL)
            .bind(account_id)
            .bind(share_code)
            .fetch_all(pool)
            .await?)
    }

    /// Removes one share node nothing uses any more (no library file, no record waiting for a
    /// match) and the share's state row once it was the last node.
    pub async fn delete_unused_node(
        pool: &PgPool,
        account_id: Uuid,
        remote_id: &str,
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        let share_code: Option<Option<String>> = sqlx::query_scalar(
            r"
            DELETE FROM storage_nodes n
            WHERE n.account_id = $1 AND n.remote_id = $2 AND n.is_zero_byte_share
              AND NOT EXISTS (SELECT 1 FROM media_files f WHERE f.storage_node_id = n.id)
              AND NOT EXISTS (SELECT 1 FROM organize_logs l
                              WHERE l.share_storage_node_id = n.id AND l.status = 'needs_manual_fix')
            RETURNING n.share_code
            ",
        )
        .bind(account_id)
        .bind(remote_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(Some(share_code)) = share_code {
            delete_empty_link(&mut tx, account_id, &share_code).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Once no library file plays from a share any more, removes its nodes, except those of
    /// records waiting for a match, and with the last node the share's state row.
    pub async fn delete_unused_nodes(
        pool: &PgPool,
        account_id: Uuid,
        share_code: &str,
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query(
            r"
            DELETE FROM storage_nodes n
            WHERE n.account_id = $1 AND n.share_code = $2 AND n.is_zero_byte_share
              AND NOT EXISTS (SELECT 1 FROM storage_nodes used
                              JOIN media_files f ON f.storage_node_id = used.id
                              WHERE used.account_id = $1 AND used.share_code = $2)
              AND NOT EXISTS (SELECT 1 FROM organize_logs l
                              WHERE l.share_storage_node_id = n.id AND l.status = 'needs_manual_fix')
            ",
        )
        .bind(account_id)
        .bind(share_code)
        .execute(&mut *tx)
        .await?;
        delete_empty_link(&mut tx, account_id, share_code).await?;
        tx.commit().await?;
        Ok(())
    }

    /// After its library files are gone, removes the share's remaining organize logs, its nodes
    /// no file uses and, once no node is left, its state row.
    pub async fn delete_share_leftovers(
        pool: &PgPool,
        account_id: Uuid,
        share_code: &str,
    ) -> Result<ShareLeftovers, DbError> {
        let mut tx = pool.begin().await?;
        let organize_logs = sqlx::query(
            r"
            DELETE FROM organize_logs l
            USING storage_nodes n
            WHERE l.share_storage_node_id = n.id
              AND n.account_id = $1 AND n.share_code = $2 AND n.is_zero_byte_share
              AND NOT EXISTS (SELECT 1 FROM media_files f WHERE f.storage_node_id = n.id)
            ",
        )
        .bind(account_id)
        .bind(share_code)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let nodes = sqlx::query(
            r"
            DELETE FROM storage_nodes n
            WHERE n.account_id = $1 AND n.share_code = $2 AND n.is_zero_byte_share
              AND NOT EXISTS (SELECT 1 FROM media_files f WHERE f.storage_node_id = n.id)
            ",
        )
        .bind(account_id)
        .bind(share_code)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        delete_empty_link(&mut tx, account_id, share_code).await?;
        tx.commit().await?;
        Ok(ShareLeftovers {
            organize_logs,
            nodes,
        })
    }
}

/// Removes a share's state row once none of its nodes is left.
async fn delete_empty_link(
    tx: &mut Transaction<'_, Postgres>,
    account_id: Uuid,
    share_code: &str,
) -> Result<(), DbError> {
    sqlx::query(
        r"
        DELETE FROM share_links l
        WHERE l.account_id = $1 AND l.share_code = $2
          AND NOT EXISTS (SELECT 1 FROM storage_nodes n
                          WHERE n.account_id = l.account_id AND n.share_code = l.share_code)
        ",
    )
    .bind(account_id)
    .bind(share_code)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
