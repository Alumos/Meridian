//! Fourth-layer 115 Root-Zero (`cid = "0"`) and configured ancestor path whitelist protection (`DOC-08` `I-04`).

use std::collections::HashSet;

use meridian_core::{CLOUD_WORKSPACE_SETTINGS_KEY, CloudWorkspaceConfig};
use meridian_db::{
    CloudDriveRepo, DRIVE_HANDLE_START, LibraryRecord, PgPool, StorageAndLibraryRepo,
    SystemSettingsRepo,
};
use uuid::Uuid;

use crate::error::StorageError;
use crate::pool::StoragePool;

/// Immutable set of protected 115 directory CIDs (root `"0"`, configured library roots,
/// pending/unrecognized folders, and every ancestor directory leading down to them).
#[derive(Debug, Clone)]
pub struct ProtectedCidSet {
    protected: HashSet<u64>,
}

impl ProtectedCidSet {
    /// Constructs a baseline set protecting root `"0"` and explicit configured library CIDs.
    #[must_use]
    pub fn from_libraries(libraries: &[LibraryRecord]) -> Self {
        let mut protected = HashSet::new();
        protected.insert(0);
        for lib in libraries {
            for raw in [
                lib.pending_cid.as_deref(),
                lib.target_root_cid.as_deref(),
                lib.unrecognized_cid.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                if let Ok(cid) = raw.trim().parse::<u64>() {
                    protected.insert(cid);
                }
            }
        }
        Self { protected }
    }

    /// Builds the full protection set for `account_id` by fetching ancestor breadcrumbs from 115
    /// for all configured library directories (`pending_cid`, `target_root_cid`, `unrecognized_cid`).
    pub async fn build(
        db_pool: &PgPool,
        storage_pool: &StoragePool,
        account_id: Uuid,
    ) -> Result<Self, StorageError> {
        let libraries = StorageAndLibraryRepo::list_libraries(db_pool).await?;
        let mut set = Self::from_libraries(&libraries);

        let drive_workspace = CloudDriveRepo::workspace(db_pool, account_id).await?;
        let is_drive = drive_workspace.is_some();
        let workspace = match drive_workspace {
            Some(own) => Ok(own),
            None => SystemSettingsRepo::get_json(db_pool, CLOUD_WORKSPACE_SETTINGS_KEY).await,
        };
        if let Ok(Some(val)) = workspace
            && let Ok(ws) = serde_json::from_value::<CloudWorkspaceConfig>(val)
        {
            for raw in [
                ws.pending_cid.as_deref(),
                ws.library_root_cid.as_deref(),
                ws.unrecognized_cid.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                if let Ok(cid) = raw.trim().parse::<u64>()
                    && cid != 0
                {
                    set.insert(cid);
                }
            }
        }

        // Folders of another kind of drive stay protected by id, but this one cannot look them up.
        let mut configured_cids: Vec<u64> = set
            .protected
            .iter()
            .copied()
            .filter(|&c| c != 0 && (c >= DRIVE_HANDLE_START) == is_drive)
            .collect();
        if is_drive {
            let own = CloudDriveRepo::remote_ids(db_pool, account_id, &configured_cids).await?;
            configured_cids.retain(|cid| own.contains_key(cid));
        }
        if configured_cids.is_empty() {
            return Ok(set);
        }

        let client = storage_pool.cloud_client_for(account_id).await?;
        for cid in configured_cids {
            match client.fs_files(cid, 0, 1).await {
                Ok(page) => {
                    for crumb in page.path {
                        set.protected.insert(crumb.cid);
                    }
                    set.protected.insert(cid);
                }
                Err(err) => {
                    tracing::warn!(
                        account_id = %account_id,
                        cid,
                        error = %err,
                        "failed to resolve breadcrumb ancestors for protected CID; retaining direct CID protection"
                    );
                }
            }
        }

        Ok(set)
    }

    /// Inserts an extra CID (such as a known parent directory) into the protection set.
    pub fn insert(&mut self, cid: u64) {
        self.protected.insert(cid);
    }

    /// Returns `true` when `cid` must never be deleted or recycled.
    #[must_use]
    pub fn is_protected(&self, cid: u64) -> bool {
        cid == 0 || self.protected.contains(&cid)
    }

    /// Rejects deleting or recycling any protected directory or root `"0"`.
    pub fn assert_deletable(&self, cid: u64) -> Result<(), StorageError> {
        if self.is_protected(cid) {
            return Err(StorageError::ProtectedRoot);
        }
        Ok(())
    }

    /// Rejects writing automated organize outputs directly into 115 root `"0"`.
    pub const fn assert_writable_target(cid: u64) -> Result<(), StorageError> {
        if cid == 0 {
            return Err(StorageError::ProtectedRoot);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use time::OffsetDateTime;

    use super::*;

    fn sample_lib(
        pending: Option<&str>,
        target: Option<&str>,
        unrecognized: Option<&str>,
    ) -> LibraryRecord {
        LibraryRecord {
            id: Uuid::now_v7(),
            name: "电影".to_owned(),
            media_kind: "movie".to_owned(),
            root_path: "/media/movies".to_owned(),
            delivery_mode: "strm".to_owned(),
            cloud_action: "move_and_rename".to_owned(),
            local_artifacts: json!({}),
            pending_cid: pending.map(str::to_owned),
            target_root_cid: target.map(str::to_owned),
            unrecognized_cid: unrecognized.map(str::to_owned),
            storage_account_id: None,
            created_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn protected_cid_set_blocks_root_zero_configured_and_ancestors() {
        let libs = vec![sample_lib(Some("101"), Some("202"), Some("303"))];
        let mut set = ProtectedCidSet::from_libraries(&libs);
        // Simulate ancestor breadcrumbs `0 -> 50 -> 202`
        set.insert(50);

        assert!(set.is_protected(0));
        assert!(set.is_protected(50));
        assert!(set.is_protected(101));
        assert!(set.is_protected(202));
        assert!(set.is_protected(303));
        assert!(!set.is_protected(999));

        assert!(matches!(
            set.assert_deletable(0),
            Err(StorageError::ProtectedRoot)
        ));
        assert!(matches!(
            set.assert_deletable(50),
            Err(StorageError::ProtectedRoot)
        ));
        assert!(matches!(
            set.assert_deletable(202),
            Err(StorageError::ProtectedRoot)
        ));
        set.assert_deletable(999)
            .expect("non-protected leaf dir allowed");

        assert!(matches!(
            ProtectedCidSet::assert_writable_target(0),
            Err(StorageError::ProtectedRoot)
        ));
        ProtectedCidSet::assert_writable_target(202).expect("non-root target allowed");
    }
}
