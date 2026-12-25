//! Cloud drives provided by plugins: their account rows, default folders and numeric node handles.

use std::collections::HashMap;

use serde_json::Value;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::DbError;
use crate::media::MediaDeleteScope;

/// `storage_accounts.driver_type` prefix of plugin drives; the plugin instance id follows.
pub const DRIVE_DRIVER_PREFIX: &str = "plugin:";

/// First handle given to a node of a plugin drive; lower ids belong to 115.
pub const DRIVE_HANDLE_START: u64 = 9_000_000_000_000_000_000;

/// The plugin instance behind an account, or `None` for 115 accounts.
#[must_use]
pub fn drive_instance_id(driver_type: &str) -> Option<Uuid> {
    driver_type
        .strip_prefix(DRIVE_DRIVER_PREFIX)
        .and_then(|raw| Uuid::parse_str(raw).ok())
}

/// The account row of a plugin drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, FromRow)]
pub struct CloudDriveRecord {
    pub account_id: Uuid,
    pub instance_id: Uuid,
}

/// A file or folder as the plugin reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveNode {
    pub remote_id: String,
    /// `0` is the root folder; `None` keeps what was known before.
    pub parent: Option<u64>,
    pub name: String,
}

/// What removing a drive would clear.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, FromRow, serde::Serialize)]
pub struct DriveFootprint {
    /// Indexed files that come from this drive.
    pub files: i64,
    /// Titles that have at least one of them.
    pub titles: i64,
}

pub struct CloudDriveRepo;

impl CloudDriveRepo {
    pub async fn list(pool: &PgPool) -> Result<Vec<CloudDriveRecord>, DbError> {
        Ok(
            sqlx::query_as("SELECT account_id, instance_id FROM cloud_drives")
                .fetch_all(pool)
                .await?,
        )
    }

    /// Creates the account of a plugin drive, or updates its name and switch.
    pub async fn ensure_account(
        pool: &PgPool,
        instance_id: Uuid,
        display_name: &str,
        enabled: bool,
    ) -> Result<Uuid, DbError> {
        let driver_type = format!("{DRIVE_DRIVER_PREFIX}{instance_id}");
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(&driver_type)
            .execute(&mut *tx)
            .await?;
        let updated: Option<Uuid> = sqlx::query_scalar(
            "UPDATE storage_accounts SET display_name = $2, enabled = $3, updated_at = now() \
             WHERE driver_type = $1 RETURNING id",
        )
        .bind(&driver_type)
        .bind(display_name)
        .bind(enabled)
        .fetch_optional(&mut *tx)
        .await?;
        let id = if let Some(id) = updated {
            id
        } else {
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO storage_accounts (driver_type, display_name, account_role, enabled) \
                 VALUES ($1, $2, 'primary', $3) RETURNING id",
            )
            .bind(&driver_type)
            .bind(display_name)
            .bind(enabled)
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query("INSERT INTO cloud_drives (account_id, instance_id) VALUES ($1, $2)")
                .bind(id)
                .bind(instance_id)
                .execute(&mut *tx)
                .await?;
            id
        };
        tx.commit().await?;
        Ok(id)
    }

    pub async fn set_enabled(
        pool: &PgPool,
        account_id: Uuid,
        enabled: bool,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE storage_accounts SET enabled = $2, updated_at = now() WHERE id = $1")
            .bind(account_id)
            .bind(enabled)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// `None` when `account_id` is not a plugin drive, `Some(None)` when it has no default folders.
    pub async fn workspace(
        pool: &PgPool,
        account_id: Uuid,
    ) -> Result<Option<Option<Value>>, DbError> {
        Ok(
            sqlx::query_scalar("SELECT workspace FROM cloud_drives WHERE account_id = $1")
                .bind(account_id)
                .fetch_optional(pool)
                .await?,
        )
    }

    pub async fn set_workspace(
        pool: &PgPool,
        account_id: Uuid,
        workspace: &Value,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE cloud_drives SET workspace = $2 WHERE account_id = $1")
            .bind(account_id)
            .bind(workspace)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Handles of `nodes` by remote id; new nodes get one, moved or renamed ones are updated.
    pub async fn handles(
        pool: &PgPool,
        account_id: Uuid,
        nodes: &[DriveNode],
    ) -> Result<HashMap<String, u64>, DbError> {
        if nodes.is_empty() {
            return Ok(HashMap::new());
        }
        // One row per id, or the upsert would touch a row twice.
        let nodes: HashMap<&str, &DriveNode> =
            nodes.iter().map(|n| (n.remote_id.as_str(), n)).collect();
        let ids: Vec<&str> = nodes.keys().copied().collect();
        let known: Vec<(i64, String, Option<i64>, String)> = sqlx::query_as(
            "SELECT handle, remote_id, parent_handle, name FROM cloud_drive_nodes \
             WHERE account_id = $1 AND remote_id = ANY($2)",
        )
        .bind(account_id)
        .bind(&ids)
        .fetch_all(pool)
        .await?;
        let mut out = HashMap::with_capacity(nodes.len());
        let mut current = Vec::new();
        for (handle, remote_id, parent, name) in known {
            if let Some(node) = nodes.get(remote_id.as_str())
                && node.name == name
                && (node.parent.is_none() || node.parent.map(u64::cast_signed) == parent)
            {
                current.push(remote_id.clone());
            }
            out.insert(remote_id, handle.cast_unsigned());
        }
        let stale: Vec<&DriveNode> = nodes
            .values()
            .copied()
            .filter(|n| !current.contains(&n.remote_id))
            .collect();
        if stale.is_empty() {
            return Ok(out);
        }
        let written: Vec<(i64, String)> = sqlx::query_as(
            "INSERT INTO cloud_drive_nodes (account_id, remote_id, parent_handle, name) \
             SELECT $1, * FROM unnest($2::text[], $3::bigint[], $4::text[]) \
             ON CONFLICT (account_id, remote_id) DO UPDATE SET name = EXCLUDED.name, \
                 parent_handle = COALESCE(EXCLUDED.parent_handle, cloud_drive_nodes.parent_handle) \
             RETURNING handle, remote_id",
        )
        .bind(account_id)
        .bind(
            stale
                .iter()
                .map(|n| n.remote_id.as_str())
                .collect::<Vec<_>>(),
        )
        .bind(
            stale
                .iter()
                .map(|n| n.parent.map(u64::cast_signed))
                .collect::<Vec<_>>(),
        )
        .bind(stale.iter().map(|n| n.name.as_str()).collect::<Vec<_>>())
        .fetch_all(pool)
        .await?;
        out.extend(
            written
                .into_iter()
                .map(|(handle, remote_id)| (remote_id, handle.cast_unsigned())),
        );
        Ok(out)
    }

    /// Handle of a node seen before.
    pub async fn handle(
        pool: &PgPool,
        account_id: Uuid,
        remote_id: &str,
    ) -> Result<Option<u64>, DbError> {
        let handle: Option<i64> = sqlx::query_scalar(
            "SELECT handle FROM cloud_drive_nodes WHERE account_id = $1 AND remote_id = $2",
        )
        .bind(account_id)
        .bind(remote_id)
        .fetch_optional(pool)
        .await?;
        Ok(handle.map(i64::cast_unsigned))
    }

    /// Records a completed move.
    pub async fn set_parent(
        pool: &PgPool,
        account_id: Uuid,
        handles: &[u64],
        parent: u64,
    ) -> Result<(), DbError> {
        let handles: Vec<i64> = handles.iter().copied().map(u64::cast_signed).collect();
        sqlx::query(
            "UPDATE cloud_drive_nodes SET parent_handle = $3 \
             WHERE account_id = $1 AND handle = ANY($2)",
        )
        .bind(account_id)
        .bind(&handles)
        .bind(parent.cast_signed())
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Remote ids of `handles` that belong to the account.
    pub async fn remote_ids(
        pool: &PgPool,
        account_id: Uuid,
        handles: &[u64],
    ) -> Result<HashMap<u64, String>, DbError> {
        let handles: Vec<i64> = handles.iter().copied().map(u64::cast_signed).collect();
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT handle, remote_id FROM cloud_drive_nodes \
             WHERE account_id = $1 AND handle = ANY($2)",
        )
        .bind(account_id)
        .bind(&handles)
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(handle, remote_id)| (handle.cast_unsigned(), remote_id))
            .collect())
    }

    /// Folders from below the root down to `handle`, as last seen. `None` when an ancestor is unknown.
    pub async fn path(
        pool: &PgPool,
        account_id: Uuid,
        handle: u64,
    ) -> Result<Option<Vec<(u64, String)>>, DbError> {
        let rows: Vec<(i64, Option<i64>, String)> = sqlx::query_as(
            r"
            WITH RECURSIVE up AS (
                SELECT handle, parent_handle, name, 1 AS depth FROM cloud_drive_nodes
                WHERE account_id = $1 AND handle = $2
                UNION ALL
                SELECT n.handle, n.parent_handle, n.name, up.depth + 1
                FROM cloud_drive_nodes n JOIN up ON n.handle = up.parent_handle
                WHERE n.account_id = $1 AND up.depth < 64
            )
            SELECT handle, parent_handle, name FROM up ORDER BY depth DESC
            ",
        )
        .bind(account_id)
        .bind(handle.cast_signed())
        .fetch_all(pool)
        .await?;
        let complete = rows
            .first()
            .is_some_and(|(_, parent, _)| *parent == Some(0));
        Ok(complete.then(|| {
            rows.into_iter()
                .map(|(handle, _, name)| (handle.cast_unsigned(), name))
                .collect()
        }))
    }

    pub async fn footprint(pool: &PgPool, account_id: Uuid) -> Result<DriveFootprint, DbError> {
        Ok(sqlx::query_as(
            "SELECT count(*) AS files, count(DISTINCT f.media_item_id) AS titles \
             FROM media_files f JOIN storage_nodes n ON n.id = f.storage_node_id \
             WHERE n.account_id = $1",
        )
        .bind(account_id)
        .fetch_one(pool)
        .await?)
    }

    /// One indexed file of the drive at a time, as a delete scope.
    pub async fn media_files(
        pool: &PgPool,
        account_id: Uuid,
    ) -> Result<Vec<MediaDeleteScope>, DbError> {
        let rows: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "SELECT f.media_item_id, f.id, i.library_id \
             FROM media_files f JOIN storage_nodes n ON n.id = f.storage_node_id \
             JOIN media_items i ON i.id = f.media_item_id \
             WHERE n.account_id = $1 ORDER BY f.media_item_id, f.id",
        )
        .bind(account_id)
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(media_item_id, file_id, library_id)| MediaDeleteScope::File {
                    media_item_id,
                    file_id,
                    library_id,
                },
            )
            .collect())
    }

    /// Whether a background job about this account is running right now.
    pub async fn has_running_job(pool: &PgPool, account_id: Uuid) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM outbox_jobs \
             WHERE status = 'running' AND payload::text LIKE '%' || $1 || '%')",
        )
        .bind(account_id.to_string())
        .fetch_one(pool)
        .await?)
    }

    /// Removes the account with everything that still refers to it: jobs, organize records, folder
    /// choices of libraries, nodes, handles and default folders. Media files must be gone already.
    /// Does nothing for an account that is not a plugin drive.
    pub async fn remove_account(pool: &PgPool, account_id: Uuid) -> Result<(), DbError> {
        let id = account_id.to_string();
        let mut tx = pool.begin().await?;
        let is_drive: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM storage_accounts \
             WHERE id = $1 AND driver_type LIKE 'plugin:%')",
        )
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await?;
        if !is_drive {
            return Ok(());
        }
        sqlx::query("DELETE FROM outbox_jobs WHERE payload::text LIKE '%' || $1 || '%'")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM organize_logs WHERE source_path LIKE '115://' || $1 || '/%'")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            r"
            WITH own AS (SELECT handle::text AS id FROM cloud_drive_nodes WHERE account_id = $1)
            UPDATE libraries SET
                pending_cid = CASE WHEN pending_cid IN (SELECT id FROM own) THEN NULL ELSE pending_cid END,
                target_root_cid = CASE WHEN target_root_cid IN (SELECT id FROM own) THEN NULL ELSE target_root_cid END,
                unrecognized_cid = CASE WHEN unrecognized_cid IN (SELECT id FROM own) THEN NULL ELSE unrecognized_cid END,
                storage_account_id = NULLIF(storage_account_id, $1)
            WHERE storage_account_id = $1 OR pending_cid IN (SELECT id FROM own)
               OR target_root_cid IN (SELECT id FROM own) OR unrecognized_cid IN (SELECT id FROM own)
            ",
        )
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM storage_accounts WHERE id = $1")
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{Database, DbConfig};

    #[test]
    fn only_plugin_accounts_name_an_instance() {
        let id = Uuid::now_v7();
        assert_eq!(drive_instance_id(&format!("plugin:{id}")), Some(id));
        assert_eq!(drive_instance_id("p115"), None);
        assert_eq!(drive_instance_id("plugin:nope"), None);
    }

    async fn seed_around(pool: &PgPool, account: Uuid, pending: u64) {
        for (sql, text) in [
            (
                "INSERT INTO outbox_jobs (topic, payload) VALUES ('t', jsonb_build_object('a', $1))",
                account.to_string(),
            ),
            (
                "INSERT INTO organize_logs (source_path, status) VALUES ($1, 'indexed')",
                format!("115://{account}/1"),
            ),
        ] {
            sqlx::query(sql).bind(text).execute(pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO libraries (name, media_kind, root_path, storage_account_id, pending_cid) \
             VALUES ($1, 'movie', '/x', $2, $3)",
        )
        .bind(account.to_string())
        .bind(account)
        .bind(pending.to_string())
        .execute(pool)
        .await
        .unwrap();
    }

    /// Jobs, organize records and libraries that still point at the account.
    async fn left(pool: &PgPool, account: Uuid) -> (i64, i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT count(*) FROM outbox_jobs WHERE payload->>'a' = $1::text), \
                    (SELECT count(*) FROM organize_logs WHERE source_path LIKE '115://' || $1::text || '/%'), \
                    (SELECT count(*) FROM libraries WHERE storage_account_id = $1 AND pending_cid IS NOT NULL)",
        )
        .bind(account)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// Runs on an empty throwaway database:
    /// `MERIDIAN_DRIVE_TEST_DATABASE_URL=… cargo test -p meridian-db -- --ignored removing_a_drive`.
    #[tokio::test]
    #[ignore = "needs an empty database in MERIDIAN_DRIVE_TEST_DATABASE_URL"]
    async fn removing_a_drive_leaves_115_alone() {
        let url = std::env::var("MERIDIAN_DRIVE_TEST_DATABASE_URL").unwrap();
        let db = Database::connect_and_migrate(&DbConfig::new(url))
            .await
            .unwrap();
        let pool = db.pool();
        let p115: Uuid = sqlx::query_scalar(
            "INSERT INTO storage_accounts (driver_type, display_name, account_role) \
             VALUES ('p115', '115', 'primary') RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let instance = Uuid::now_v7();
        let drive = CloudDriveRepo::ensure_account(pool, instance, "网盘", true)
            .await
            .unwrap();
        // Asking again updates the same account.
        assert_eq!(
            CloudDriveRepo::ensure_account(pool, instance, "新名字", true)
                .await
                .unwrap(),
            drive
        );

        let node = |remote_id: &str, parent, name: &str| DriveNode {
            remote_id: remote_id.into(),
            parent,
            name: name.into(),
        };
        let dir = CloudDriveRepo::handles(pool, drive, &[node("d", Some(0), "待整理")])
            .await
            .unwrap()["d"];
        let file = CloudDriveRepo::handles(pool, drive, &[node("f", Some(dir), "a.mkv")])
            .await
            .unwrap()["f"];
        assert!(dir >= DRIVE_HANDLE_START && file > dir);
        // A rename keeps the handle, and an unknown parent keeps the known one.
        let renamed = CloudDriveRepo::handles(pool, drive, &[node("f", None, "b.mkv")])
            .await
            .unwrap();
        assert_eq!(renamed["f"], file);
        assert_eq!(
            CloudDriveRepo::path(pool, drive, file).await.unwrap(),
            Some(vec![(dir, "待整理".into()), (file, "b.mkv".into())])
        );
        // Handles mean nothing under another account.
        assert!(
            CloudDriveRepo::remote_ids(pool, p115, &[file])
                .await
                .unwrap()
                .is_empty()
        );

        seed_around(pool, p115, 123).await;
        seed_around(pool, drive, dir).await;
        CloudDriveRepo::set_workspace(pool, drive, &json!({"pending_cid": dir.to_string()}))
            .await
            .unwrap();

        CloudDriveRepo::remove_account(pool, p115).await.unwrap();
        assert_eq!(left(pool, p115).await, (1, 1, 1));

        CloudDriveRepo::remove_account(pool, drive).await.unwrap();
        assert_eq!(left(pool, drive).await, (0, 0, 0));
        assert_eq!(left(pool, p115).await, (1, 1, 1));
        let rest: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM storage_accounts), (SELECT count(*) FROM cloud_drives), \
                    (SELECT count(*) FROM cloud_drive_nodes), (SELECT count(*) FROM libraries)",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(rest, (1, 0, 0, 2));
    }
}
