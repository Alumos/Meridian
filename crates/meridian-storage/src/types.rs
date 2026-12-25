//! Shared DTOs for unified 115 Cloud and `LocalFS` browsing, batch CRUD, and account probes.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::StorageError;

/// Storage backend source discriminator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FsSourceType {
    P115,
    Local,
}

/// Breadcrumb node in either 115 (`id = cid`) or `LocalFS` (`path = canonical dir`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsBreadcrumb {
    pub id: String,
    pub name: String,
    pub path: String,
}

/// Unified directory or file entry returned across 115 Cloud and `LocalFS` browsers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsEntry {
    pub id: String,
    pub parent_id: String,
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub mtime_epoch: Option<i64>,
    pub extension: Option<String>,
    pub pickcode: Option<String>,
    pub sha1: Option<String>,
}

/// Paginated directory listing with breadcrumbs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsListPage {
    pub source_type: FsSourceType,
    pub account_id: Option<Uuid>,
    pub current_path: String,
    pub parent_path: Option<String>,
    pub breadcrumbs: Vec<FsBreadcrumb>,
    pub page: u64,
    pub page_size: u32,
    pub total: u64,
    pub items: Vec<FsEntry>,
}

/// Visible local mounted root directory exposed to the file explorer and path picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalRootInfo {
    pub id: String,
    pub label: String,
    pub path: String,
    pub description: String,
    pub exists: bool,
    pub writable: bool,
}

/// Live connectivity, quota, and guard status report for a 115 storage account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountProbeReport {
    pub account_id: Uuid,
    pub online: bool,
    pub auth_mode: String,
    pub user_id: Option<u64>,
    pub user_name: Option<String>,
    pub is_vip: Option<bool>,
    pub guard_state: String,
    pub health_score: f32,
    pub total_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
    pub remain_bytes: Option<u64>,
    pub error: Option<String>,
}

/// Extracts lowercased ASCII file extension without leading dot.
#[must_use]
pub(crate) fn extension_for_name(name: &str, is_dir: bool) -> Option<String> {
    if is_dir {
        return None;
    }
    let (_, ext) = name.rsplit_once('.')?;
    let trimmed = ext.trim();
    if trimmed.is_empty() || trimmed.len() > 16 {
        None
    } else {
        Some(trimmed.to_ascii_lowercase())
    }
}

/// Validates a single-segment entry name used by `mkdir` and `rename` across backends.
pub(crate) fn validate_entry_name(raw: &str) -> Result<&str, StorageError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err(StorageError::InvalidPath(format!(
            "文件或文件夹名称不合法：{raw}"
        )));
    }
    Ok(trimmed)
}

/// Entry inside a 115 share link listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareEntry {
    pub id: String,
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub extension: Option<String>,
}

/// One page of a 115 share link directory, with the normalized share identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareListPage {
    pub share_code: String,
    pub receive_code: Option<String>,
    pub title: Option<String>,
    pub cid: String,
    pub page: u64,
    pub page_size: u32,
    pub total: u64,
    pub entries: Vec<ShareEntry>,
}

/// One file or folder in a 115 recycle bin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecycleListEntry {
    pub id: String,
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    /// Unix seconds.
    pub deleted_at: Option<i64>,
    /// Folder it is restored to.
    pub parent_name: Option<String>,
}

/// One page of a 115 recycle bin, newest deletion first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecycleListPage {
    pub entries: Vec<RecycleListEntry>,
    pub total: u64,
    pub page: u64,
    pub page_size: u32,
    /// 115 asks for the account's security key before deleting for good.
    pub password_required: bool,
}

/// Outcome of restoring recycle bin entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecycleRestoreReport {
    pub restored: usize,
    /// 115's reason for every entry it refused.
    pub failed: Vec<String>,
}
