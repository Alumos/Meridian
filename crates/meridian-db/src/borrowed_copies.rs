//! Temporary instant-upload copies that let an account play a file it does not hold.

use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::error::DbError;

/// One temporary copy.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BorrowedCopy {
    pub sha1: String,
    pub pickcode: String,
    pub media_file_id: Option<Uuid>,
    pub last_used_at: OffsetDateTime,
}

pub struct BorrowRepo;

impl BorrowRepo {
    /// The pickcode of `account_id`'s copy of `sha1`, marking it used.
    pub async fn take(
        pool: &PgPool,
        account_id: Uuid,
        sha1: &str,
        media_file_id: Uuid,
    ) -> Result<Option<String>, DbError> {
        Ok(sqlx::query_scalar(
            r"
            UPDATE borrowed_copies
            SET last_used_at = now(), media_file_id = $3
            WHERE account_id = $1 AND sha1 = $2
            RETURNING pickcode
            ",
        )
        .bind(account_id)
        .bind(sha1.trim().to_ascii_uppercase())
        .bind(media_file_id)
        .fetch_optional(pool)
        .await?)
    }

    pub async fn save(
        pool: &PgPool,
        account_id: Uuid,
        sha1: &str,
        pickcode: &str,
        media_file_id: Uuid,
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            INSERT INTO borrowed_copies (account_id, sha1, pickcode, media_file_id)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (account_id, sha1) DO UPDATE
            SET pickcode = EXCLUDED.pickcode,
                media_file_id = EXCLUDED.media_file_id,
                last_used_at = now()
            ",
        )
        .bind(account_id)
        .bind(sha1.trim().to_ascii_uppercase())
        .bind(pickcode)
        .bind(media_file_id)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn forget(pool: &PgPool, account_id: Uuid, sha1s: &[String]) -> Result<(), DbError> {
        if sha1s.is_empty() {
            return Ok(());
        }
        sqlx::query("DELETE FROM borrowed_copies WHERE account_id = $1 AND sha1 = ANY($2)")
            .bind(account_id)
            .bind(sha1s)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn list(pool: &PgPool, account_id: Uuid) -> Result<Vec<BorrowedCopy>, DbError> {
        Ok(sqlx::query_as(
            r"
            SELECT sha1, pickcode, media_file_id, last_used_at
            FROM borrowed_copies WHERE account_id = $1
            ",
        )
        .bind(account_id)
        .fetch_all(pool)
        .await?)
    }

    pub async fn dir(pool: &PgPool, account_id: Uuid) -> Result<Option<u64>, DbError> {
        let cid: Option<i64> =
            sqlx::query_scalar("SELECT cid FROM borrow_dirs WHERE account_id = $1")
                .bind(account_id)
                .fetch_optional(pool)
                .await?;
        Ok(cid.and_then(|cid| u64::try_from(cid).ok()))
    }

    pub async fn set_dir(pool: &PgPool, account_id: Uuid, cid: u64) -> Result<(), DbError> {
        sqlx::query(
            r"
            INSERT INTO borrow_dirs (account_id, cid) VALUES ($1, $2)
            ON CONFLICT (account_id) DO UPDATE SET cid = EXCLUDED.cid
            ",
        )
        .bind(account_id)
        .bind(i64::try_from(cid).unwrap_or(i64::MAX))
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Forgets a folder that is gone, with every copy recorded in it.
    pub async fn drop_dir(pool: &PgPool, account_id: Uuid) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM borrowed_copies WHERE account_id = $1")
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM borrow_dirs WHERE account_id = $1")
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Accounts with a temporary folder, for the cleanup sweep.
    pub async fn dirs(pool: &PgPool) -> Result<Vec<(Uuid, u64)>, DbError> {
        let rows: Vec<(Uuid, i64)> = sqlx::query_as("SELECT account_id, cid FROM borrow_dirs")
            .fetch_all(pool)
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(account, cid)| Some((account, u64::try_from(cid).ok()?)))
            .collect())
    }
}
