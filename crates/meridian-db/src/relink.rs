//! Library files whose drive file went away with their 115 account, and how they get it back.
//!
//! An account removed by this version leaves its files in `removed_account_files`, which the same
//! 115 user picks up when added again. Files lost before that are found through organize logs or
//! their folder, see `account_relink` in the server.

use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::DbError;

/// A current library file kept in a drive that no drive file belongs to any more.
macro_rules! lost {
    () => {
        "f.is_current AND f.storage_node_id IS NULL AND f.local_or_strm_path LIKE '115://%'"
    };
}

/// The path of file `f` under account `$1`; it starts with the account it was organized by.
macro_rules! path_in_account {
    () => {
        "regexp_replace(f.local_or_strm_path, '^115://[^/]*', '115://' || $1::text)"
    };
}

/// A library file without its drive file.
#[derive(Debug, Clone, FromRow)]
pub struct LostFile {
    pub id: Uuid,
    pub library_id: Uuid,
    pub title: String,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    /// `115://<account>/<folder>/…/<name>`.
    pub path: String,
    pub sha1: Option<String>,
    pub size_bytes: i64,
}

/// What the organize log of a lost file remembers of its drive file.
#[derive(Debug, Clone, FromRow)]
pub struct LoggedFile {
    /// The account it was organized with, as written in the log.
    pub account: String,
    #[sqlx(flatten)]
    pub file: DriveFile,
}

/// The drive file of library file `media_file_id`.
#[derive(Debug, Clone, FromRow)]
pub struct DriveFile {
    pub media_file_id: Uuid,
    pub remote_id: String,
    pub pickcode: String,
    pub sha1: Option<String>,
    pub name: String,
    pub size_bytes: i64,
}

pub struct RelinkRepo;

impl RelinkRepo {
    /// Remembers the drive files of `account`, which is about to be removed.
    pub(crate) async fn keep_files_tx(
        tx: &mut Transaction<'_, Postgres>,
        account: Uuid,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO removed_account_files (media_file_id, p115_uid, remote_id, pickcode, sha1, \
                 name, size_bytes, remote_mtime, share_code, share_receive_code, \
                 is_zero_byte_share, share_valid) \
             SELECT f.id, btrim(a.p115_uid), n.remote_id, n.pickcode, n.sha1, n.name, n.size_bytes, \
                 n.remote_mtime, n.share_code, n.share_receive_code, n.is_zero_byte_share, \
                 n.share_valid \
             FROM storage_accounts a \
             JOIN storage_nodes n ON n.account_id = a.id \
             JOIN media_files f ON f.storage_node_id = n.id \
             WHERE a.id = $1 AND a.driver_type = 'p115' AND btrim(a.p115_uid) <> '' \
             ON CONFLICT (media_file_id) DO UPDATE SET p115_uid = EXCLUDED.p115_uid, \
                 remote_id = EXCLUDED.remote_id, pickcode = EXCLUDED.pickcode, \
                 sha1 = EXCLUDED.sha1, name = EXCLUDED.name, size_bytes = EXCLUDED.size_bytes, \
                 remote_mtime = EXCLUDED.remote_mtime, share_code = EXCLUDED.share_code, \
                 share_receive_code = EXCLUDED.share_receive_code, \
                 is_zero_byte_share = EXCLUDED.is_zero_byte_share, \
                 share_valid = EXCLUDED.share_valid",
        )
        .bind(account)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Gives `account`, a login of 115 user `uid`, the files an earlier one of theirs left.
    pub(crate) async fn return_files_tx(
        tx: &mut Transaction<'_, Postgres>,
        account: Uuid,
        uid: &str,
    ) -> Result<(), DbError> {
        for sql in [
            "INSERT INTO storage_nodes (account_id, remote_id, pickcode, sha1, name, is_dir, \
                 size_bytes, remote_mtime, share_code, share_receive_code, is_zero_byte_share, \
                 share_valid) \
             SELECT DISTINCT ON (r.remote_id) $1, r.remote_id, r.pickcode, r.sha1, r.name, FALSE, \
                 r.size_bytes, r.remote_mtime, r.share_code, r.share_receive_code, \
                 r.is_zero_byte_share, r.share_valid \
             FROM removed_account_files r JOIN media_files f ON f.id = r.media_file_id \
             WHERE r.p115_uid = $2 AND f.storage_node_id IS NULL \
             ON CONFLICT (account_id, remote_id) DO NOTHING",
            concat!(
                "UPDATE media_files f SET storage_node_id = n.id, updated_at = now(), \
                     local_or_strm_path = ",
                path_in_account!(),
                " FROM removed_account_files r \
                 JOIN storage_nodes n ON n.account_id = $1 AND n.remote_id = r.remote_id \
                 WHERE r.p115_uid = $2 AND f.id = r.media_file_id AND f.storage_node_id IS NULL"
            ),
            "INSERT INTO share_links (account_id, share_code, invalid_since, failed_checks) \
             SELECT $1, share_code, CASE WHEN bool_and(share_valid) THEN NULL ELSE now() END, \
                 CASE WHEN bool_and(share_valid) THEN 0 ELSE 1 END \
             FROM removed_account_files \
             WHERE p115_uid = $2 AND is_zero_byte_share AND share_code IS NOT NULL \
             GROUP BY share_code \
             ON CONFLICT DO NOTHING",
        ] {
            sqlx::query(sql)
                .bind(account)
                .bind(uid)
                .execute(&mut **tx)
                .await?;
        }
        sqlx::query("DELETE FROM removed_account_files WHERE p115_uid = $1")
            .bind(uid)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// Whether any library file lost its drive file.
    pub async fn any_lost(pool: &PgPool) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar(concat!(
            "SELECT EXISTS (SELECT 1 FROM media_files f WHERE ",
            lost!(),
            ")"
        ))
        .fetch_one(pool)
        .await?)
    }

    /// Whether there are lost files, a 115 account to look for them, and no job of `topic` has
    /// ever looked.
    pub async fn never_looked(pool: &PgPool, topic: &str) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar(concat!(
            "SELECT EXISTS (SELECT 1 FROM storage_accounts WHERE driver_type = 'p115' AND enabled) \
                AND NOT EXISTS (SELECT 1 FROM outbox_jobs WHERE topic = $1) \
                AND EXISTS (SELECT 1 FROM media_files f WHERE ",
            lost!(),
            ")"
        ))
        .bind(topic)
        .fetch_one(pool)
        .await?)
    }

    /// Every lost file, title by title.
    pub async fn lost_files(pool: &PgPool) -> Result<Vec<LostFile>, DbError> {
        Ok(sqlx::query_as(concat!(
            "SELECT f.id, i.library_id, i.title, e.season_number, e.episode_number, \
                 f.local_or_strm_path AS path, f.sha1, f.size_bytes \
             FROM media_files f JOIN media_items i ON i.id = f.media_item_id \
             LEFT JOIN media_episodes e ON e.id = f.episode_id \
             WHERE ",
            lost!(),
            " ORDER BY i.title, e.season_number, e.episode_number, f.id"
        ))
        .fetch_all(pool)
        .await?)
    }

    /// The drive files of lost files, as the latest log of organizing each one has it.
    pub async fn logged_files(pool: &PgPool) -> Result<Vec<LoggedFile>, DbError> {
        Ok(sqlx::query_as(concat!(
            "SELECT * FROM ( \
                 SELECT DISTINCT ON (f.id) f.id AS media_file_id, \
                     l.parse_snapshot#>>'{input,storage_account_id}' AS account, \
                     COALESCE(l.target_remote_id, l.parse_snapshot#>>'{input,remote_id}') AS remote_id, \
                     l.parse_snapshot#>>'{input,pickcode}' AS pickcode, \
                     COALESCE(f.sha1, l.parse_snapshot#>>'{input,sha1}') AS sha1, \
                     COALESCE(l.rollback_payload->>'target_name', \
                              l.parse_snapshot#>>'{input,file_name}') AS name, \
                     f.size_bytes \
                 FROM media_files f JOIN organize_logs l ON l.media_file_id = f.id \
                 WHERE l.status = 'indexed' AND ",
            lost!(),
            "        AND COALESCE(upper(btrim(f.sha1)) \
                         = upper(btrim(l.parse_snapshot#>>'{input,sha1}')), TRUE) \
                 ORDER BY f.id, l.updated_at DESC \
             ) logged \
             WHERE account IS NOT NULL AND remote_id <> '' AND pickcode <> '' AND name <> ''"
        ))
        .fetch_all(pool)
        .await?)
    }

    /// Gives lost files their drive files in `account`. Returns how many still needed one.
    pub async fn attach(pool: &PgPool, account: Uuid, files: &[DriveFile]) -> Result<u64, DbError> {
        let remote_ids: Vec<&str> = files.iter().map(|f| f.remote_id.as_str()).collect();
        let mut tx = pool.begin().await?;
        // What a scan already recorded is newer than a log.
        sqlx::query(
            "INSERT INTO storage_nodes (account_id, remote_id, pickcode, sha1, name, is_dir, size_bytes) \
             SELECT DISTINCT ON (r.remote_id) $1, r.remote_id, r.pickcode, r.sha1, r.name, FALSE, \
                 r.size_bytes \
             FROM UNNEST($2::text[], $3::text[], $4::text[], $5::text[], $6::bigint[]) \
                 AS r(remote_id, pickcode, sha1, name, size_bytes) \
             ON CONFLICT (account_id, remote_id) DO UPDATE \
             SET pickcode = COALESCE(storage_nodes.pickcode, EXCLUDED.pickcode), \
                 sha1 = COALESCE(storage_nodes.sha1, EXCLUDED.sha1)",
        )
        .bind(account)
        .bind(&remote_ids)
        .bind(files.iter().map(|f| f.pickcode.as_str()).collect::<Vec<_>>())
        .bind(files.iter().map(|f| f.sha1.as_deref()).collect::<Vec<_>>())
        .bind(files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>())
        .bind(files.iter().map(|f| f.size_bytes).collect::<Vec<_>>())
        .execute(&mut *tx)
        .await?;
        let done = sqlx::query(concat!(
            "UPDATE media_files f SET storage_node_id = n.id, updated_at = now(), \
                 local_or_strm_path = ",
            path_in_account!(),
            " FROM UNNEST($2::uuid[], $3::text[]) AS r(media_file_id, remote_id) \
             JOIN storage_nodes n ON n.account_id = $1 AND n.remote_id = r.remote_id \
             WHERE f.id = r.media_file_id AND f.storage_node_id IS NULL"
        ))
        .bind(account)
        .bind(files.iter().map(|f| f.media_file_id).collect::<Vec<_>>())
        .bind(&remote_ids)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected())
    }
}
