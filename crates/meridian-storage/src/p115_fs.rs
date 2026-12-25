//! Unified 115 Cloud filesystem browser and batch CRUD service via [`StoragePool`].

use std::collections::HashMap;
use std::path::Path;

use p115_core::P115Error;
use p115_fs::{UploadOptions, UploadProgress, UploadResult, upload_file};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::drive::{CloudClient, DriveClient};
use crate::error::StorageError;
use crate::guard::ProtectedCidSet;
use crate::pool::StoragePool;
use crate::types::{
    FsBreadcrumb, FsEntry, FsListPage, FsSourceType, RecycleListEntry, RecycleListPage,
    RecycleRestoreReport, ShareEntry, ShareListPage, extension_for_name, validate_entry_name,
};

const RECYCLE_PAGE_SIZE: u32 = 50;

/// High-level 115 directory browser and batch file mutation service backed by [`StoragePool`].
#[derive(Clone)]
pub struct P115FsService {
    pool: StoragePool,
}

impl P115FsService {
    /// Creates a 115 filesystem service sharing [`StoragePool`].
    #[must_use]
    pub const fn new(pool: StoragePool) -> Self {
        Self { pool }
    }

    /// Uploads a mounted file to an explicit 115 subdirectory via the selected account.
    ///
    /// Unfinished transfers are remembered under `checkpoints` and continued by the next call.
    pub async fn upload_local_file<F>(
        &self,
        account_id: Uuid,
        path: &Path,
        target_cid: u64,
        checkpoints: &Path,
        on_progress: F,
    ) -> Result<UploadResult, StorageError>
    where
        F: FnMut(UploadProgress) + Send,
    {
        ProtectedCidSet::assert_writable_target(target_cid)?;
        let client = self.pool.client_for_upload(account_id).await?;
        Ok(upload_file(
            &client,
            path,
            target_cid,
            UploadOptions {
                checkpoint_dir: Some(checkpoints.join(account_id.to_string())),
                ..UploadOptions::default()
            },
            on_progress,
        )
        .await?)
    }

    /// Lists paginated directory entries on `115`, returning normalized breadcrumbs starting at `"0"`.
    pub async fn list_dir(
        &self,
        account_id: Uuid,
        cid_raw: Option<&str>,
        page: u64,
        page_size: u32,
        dirs_only: bool,
        query: Option<&str>,
    ) -> Result<FsListPage, StorageError> {
        let cid = match cid_raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => parse_u64_id(raw, "path")?,
            None => 0,
        };

        let (safe_page, safe_size, offset) = clamp_page(page, page_size);
        let query_lower = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let client = self.pool.cloud_client_for(account_id).await?;
        let fs_page = client.fs_files(cid, offset, safe_size).await?;

        let raw_count = fs_page.items.len();
        let mut entries: Vec<FsEntry> = Vec::with_capacity(raw_count);
        for item in fs_page.items {
            if dirs_only && !item.is_dir {
                continue;
            }
            if let Some(ref q) = query_lower
                && !item.name.to_lowercase().contains(q)
            {
                continue;
            }
            let id_str = item.id.to_string();
            entries.push(FsEntry {
                id: id_str.clone(),
                parent_id: item.parent_id.to_string(),
                extension: extension_for_name(&item.name, item.is_dir),
                name: item.name,
                path: id_str,
                is_dir: item.is_dir,
                size_bytes: item.size_bytes,
                mtime_epoch: item.mtime,
                pickcode: item.pickcode,
                sha1: item.sha1,
            });
        }

        // Because 115 sorts folders before files (`fc_mix=0`), encountering fewer directories than
        // raw returned items means there are no more subdirectories on subsequent pages.
        let total = if query_lower.is_some() {
            u64::try_from(entries.len()).unwrap_or(u64::MAX)
        } else if dirs_only && entries.len() < raw_count {
            offset.saturating_add(u64::try_from(entries.len()).unwrap_or(u64::MAX))
        } else {
            fs_page.count
        };

        let mut breadcrumbs = vec![FsBreadcrumb {
            id: "0".to_owned(),
            name: match client {
                CloudClient::P115(_) => "115 网盘根目录",
                CloudClient::Drive(_) => "网盘根目录",
            }
            .to_owned(),
            path: "0".to_owned(),
        }];
        for crumb in fs_page.path {
            if crumb.cid == 0 {
                continue;
            }
            let cid_str = crumb.cid.to_string();
            breadcrumbs.push(FsBreadcrumb {
                id: cid_str.clone(),
                name: crumb.name,
                path: cid_str,
            });
        }
        if cid != 0 && breadcrumbs.last().is_none_or(|b| b.id != cid.to_string()) {
            let cid_str = cid.to_string();
            breadcrumbs.push(FsBreadcrumb {
                id: cid_str.clone(),
                name: format!("目录 #{cid}"),
                path: cid_str,
            });
        }

        let parent_path = if cid == 0 {
            None
        } else if breadcrumbs.len() >= 2 {
            Some(breadcrumbs[breadcrumbs.len() - 2].id.clone())
        } else {
            Some("0".to_owned())
        };

        Ok(FsListPage {
            source_type: FsSourceType::P115,
            account_id: Some(account_id),
            current_path: cid.to_string(),
            parent_path,
            breadcrumbs,
            page: safe_page,
            page_size: safe_size,
            total,
            items: entries,
        })
    }

    /// Creates a new directory under `parent_cid` on `115`.
    pub async fn mkdir(
        &self,
        account_id: Uuid,
        parent_cid_raw: &str,
        name: &str,
    ) -> Result<FsEntry, StorageError> {
        let parent_cid = parse_u64_id(parent_cid_raw, "parent_path")?;
        let clean_name = validate_entry_name(name)?;
        let client = self.pool.cloud_client_for(account_id).await?;
        let new_cid = client.fs_mkdir(parent_cid, clean_name).await?;
        let id_str = new_cid.to_string();
        Ok(FsEntry {
            id: id_str.clone(),
            parent_id: parent_cid.to_string(),
            name: clean_name.to_owned(),
            path: id_str,
            is_dir: true,
            size_bytes: 0,
            mtime_epoch: None,
            extension: None,
            pickcode: None,
            sha1: None,
        })
    }

    /// Renames a `115` file or folder (`"0"` root cannot be renamed).
    pub async fn rename(
        &self,
        account_id: Uuid,
        file_id_raw: &str,
        new_name: &str,
    ) -> Result<(), StorageError> {
        let file_id = parse_non_root_u64_id(file_id_raw, "path")?;
        let clean_name = validate_entry_name(new_name)?;
        let client = self.pool.cloud_client_for(account_id).await?;
        client.fs_rename(file_id, clean_name).await?;
        Ok(())
    }

    /// Moves `115` items into `target_cid` (`target_cid == 0` is strictly blocked by Root-Zero guard).
    pub async fn move_items(
        &self,
        account_id: Uuid,
        file_ids_raw: &[String],
        target_cid_raw: &str,
    ) -> Result<usize, StorageError> {
        if file_ids_raw.is_empty() {
            return Ok(0);
        }
        let target_cid = parse_u64_id(target_cid_raw, "target_dir")?;
        let file_ids = parse_non_root_id_list(file_ids_raw)?;
        let client = self.pool.cloud_client_for(account_id).await?;
        client.fs_move(&file_ids, target_cid).await?;
        Ok(file_ids.len())
    }

    /// Copies `115` items into `target_cid` (`target_cid == 0` is strictly blocked by Root-Zero guard).
    pub async fn copy_items(
        &self,
        account_id: Uuid,
        file_ids_raw: &[String],
        target_cid_raw: &str,
    ) -> Result<usize, StorageError> {
        if file_ids_raw.is_empty() {
            return Ok(0);
        }
        let target_cid = parse_u64_id(target_cid_raw, "target_dir")?;
        let file_ids = parse_non_root_id_list(file_ids_raw)?;
        let client = self.pool.cloud_client_for(account_id).await?;
        client.fs_copy(&file_ids, target_cid).await?;
        Ok(file_ids.len())
    }

    /// Deletes `115` items (`"0"` root is strictly protected).
    pub async fn delete_items(
        &self,
        account_id: Uuid,
        file_ids_raw: &[String],
    ) -> Result<usize, StorageError> {
        self.delete_inner(account_id, file_ids_raw, None).await
    }

    /// Deletes `115` items only after verifying none belong to the fourth-layer [`ProtectedCidSet`].
    pub async fn delete_items_checked(
        &self,
        account_id: Uuid,
        file_ids_raw: &[String],
        protected: &ProtectedCidSet,
    ) -> Result<usize, StorageError> {
        self.delete_inner(account_id, file_ids_raw, Some(protected))
            .await
    }

    async fn delete_inner(
        &self,
        account_id: Uuid,
        file_ids_raw: &[String],
        protected: Option<&ProtectedCidSet>,
    ) -> Result<usize, StorageError> {
        if file_ids_raw.is_empty() {
            return Ok(0);
        }
        let file_ids = parse_non_root_id_list(file_ids_raw)?;
        if let Some(protected) = protected {
            for &cid in &file_ids {
                protected.assert_deletable(cid)?;
            }
        }
        let client = self.pool.cloud_client_for(account_id).await?;
        client.fs_delete(&file_ids).await?;
        Ok(file_ids.len())
    }

    /// Lists one page of the account's recycle bin, newest deletion first. `page` starts at 1.
    pub async fn recycle_list(
        &self,
        account_id: Uuid,
        page: u64,
    ) -> Result<RecycleListPage, StorageError> {
        let page = page.max(1);
        let client = self.pool.client_for(account_id).await?;
        let offset = (page - 1).saturating_mul(u64::from(RECYCLE_PAGE_SIZE));
        let found = client.recycle_list(offset, RECYCLE_PAGE_SIZE).await?;
        Ok(RecycleListPage {
            entries: found
                .entries
                .into_iter()
                .map(|entry| RecycleListEntry {
                    id: entry.id.to_string(),
                    name: entry.name,
                    is_dir: entry.is_dir,
                    size_bytes: entry.size_bytes,
                    deleted_at: entry.deleted_at,
                    parent_name: entry.parent_name,
                })
                .collect(),
            total: found.count,
            page,
            page_size: RECYCLE_PAGE_SIZE,
            password_required: found.password_required,
        })
    }

    /// Restores recycle bin entries; 115 may refuse some of them.
    pub async fn recycle_restore(
        &self,
        account_id: Uuid,
        ids: &[String],
    ) -> Result<RecycleRestoreReport, StorageError> {
        let ids = parse_non_root_id_list(ids)?;
        let client = self.pool.client_for(account_id).await?;
        let refused = client.recycle_restore(&ids).await?;
        Ok(RecycleRestoreReport {
            restored: ids.len().saturating_sub(refused.len()),
            failed: refused.into_iter().map(|entry| entry.message).collect(),
        })
    }

    /// Deletes recycle bin entries for good.
    pub async fn recycle_delete(
        &self,
        account_id: Uuid,
        ids: &[String],
        password: Option<&str>,
    ) -> Result<usize, StorageError> {
        let ids = parse_non_root_id_list(ids)?;
        let client = self.pool.client_for(account_id).await?;
        client.recycle_delete(&ids, password).await?;
        Ok(ids.len())
    }

    /// Empties the recycle bin for good.
    pub async fn recycle_clear(
        &self,
        account_id: Uuid,
        password: Option<&str>,
    ) -> Result<(), StorageError> {
        let client = self.pool.client_for(account_id).await?;
        Ok(client.recycle_clear(password).await?)
    }

    /// Idempotently locates or creates nested subdirectories under `base_cid` (`base_cid != 0`).
    ///
    /// Uses `dir_cache` protected by a mutex so concurrent episodes never create duplicate folders
    /// (such as two `Season 01` directories), and heals stale cached CIDs automatically.
    pub async fn ensure_dir_path(
        &self,
        account_id: Uuid,
        base_cid: u64,
        segments: &[String],
        dir_cache: &Mutex<HashMap<(u64, String), u64>>,
    ) -> Result<u64, StorageError> {
        ProtectedCidSet::assert_writable_target(base_cid)?;
        let client = self.pool.cloud_client_for(account_id).await?;
        let mut current_cid = base_cid;

        for raw_segment in segments {
            let segment = validate_entry_name(raw_segment)?;
            let mut guard = dir_cache.lock().await;
            if let Some(&cached_cid) = guard.get(&(current_cid, segment.to_owned())) {
                current_cid = cached_cid;
                continue;
            }

            let child_cid = match find_child_dir_cid(&client, current_cid, segment).await {
                Ok(Some(found)) => found,
                Ok(None) => client.fs_mkdir(current_cid, segment).await?,
                Err(StorageError::P115(P115Error::DirectoryNotFound { .. }))
                    if current_cid != base_cid =>
                {
                    guard.retain(|_, cid| *cid != current_cid);
                    return Err(StorageError::NotFound(format!(
                        "115 缓存目录 {current_cid} 已失效，需要重新定位"
                    )));
                }
                Err(err) => return Err(err),
            };

            guard.insert((current_cid, segment.to_owned()), child_cid);
            current_cid = child_cid;
        }

        Ok(current_cid)
    }

    /// Lists one page of a 115 share link (`link` may be a URL, `code-pass` or a pasted share message).
    pub async fn share_list(
        &self,
        account_id: Uuid,
        link: &str,
        receive_code: Option<&str>,
        cid_raw: Option<&str>,
        page: u64,
        page_size: u32,
    ) -> Result<ShareListPage, StorageError> {
        if let Some(client) = self.pool.drive_client_for(account_id).await? {
            return list_drive_share(&client, link, receive_code, cid_raw, page, page_size).await;
        }
        let (share_code, receive_code) = resolve_share_identity(link, receive_code)?;
        let cid = match cid_raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => parse_u64_id(raw, "cid")?,
            None => 0,
        };
        let (safe_page, safe_size, offset) = clamp_page(page, page_size);

        let client = self.pool.client_for(account_id).await?;
        let snap = client
            .share_snap(&share_code, receive_code.as_deref(), cid, offset, safe_size)
            .await?;

        let entries = collect_share_entries(
            snap.items
                .into_iter()
                .map(|node| (node.id.to_string(), node.name, node.is_dir, node.size_bytes)),
        );

        Ok(ShareListPage {
            share_code,
            receive_code,
            title: snap.title,
            cid: cid.to_string(),
            page: safe_page,
            page_size: safe_size,
            total: snap.count,
            entries,
        })
    }

    /// Saves selected share entries into the account's own 115 directory `target_cid`.
    pub async fn share_receive(
        &self,
        account_id: Uuid,
        link: &str,
        receive_code: Option<&str>,
        file_ids: &[String],
        target_cid_raw: &str,
    ) -> Result<usize, StorageError> {
        if file_ids.is_empty() {
            return Err(StorageError::InvalidInput(
                "请至少选择一个要转存的文件或目录".to_owned(),
            ));
        }
        if let Some(client) = self.pool.drive_client_for(account_id).await? {
            let target = parse_u64_id(target_cid_raw, "target_cid")?;
            client
                .share_receive(link, clean_passcode(receive_code), file_ids, target)
                .await?;
            return Ok(file_ids.len());
        }
        let (share_code, receive_code) = resolve_share_identity(link, receive_code)?;
        let ids = file_ids
            .iter()
            .map(|raw| parse_non_root_u64_id(raw, "file_id"))
            .collect::<Result<Vec<u64>, _>>()?;
        let target_cid = parse_u64_id(target_cid_raw, "target_cid")?;

        let client = self.pool.client_for(account_id).await?;
        client
            .share_receive(&share_code, receive_code.as_deref(), &ids, target_cid)
            .await?;
        Ok(ids.len())
    }
}

/// Normalizes a pasted share link plus optional explicit receive code (explicit code wins).
pub fn resolve_share_identity(
    link: &str,
    receive_code: Option<&str>,
) -> Result<(String, Option<String>), StorageError> {
    let parsed = p115_client::parse_share_link(link).ok_or_else(|| {
        StorageError::InvalidInput(
            "无法识别的 115 分享链接，请粘贴完整链接或「分享码-访问码」".to_owned(),
        )
    })?;
    let explicit = receive_code
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_owned);
    Ok((parsed.share_code, explicit.or(parsed.receive_code)))
}

fn clean_passcode(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|code| !code.is_empty())
}

async fn list_drive_share(
    client: &DriveClient,
    link: &str,
    passcode: Option<&str>,
    folder: Option<&str>,
    page: u64,
    page_size: u32,
) -> Result<ShareListPage, StorageError> {
    let link = link.trim();
    let passcode = clean_passcode(passcode);
    let folder = folder
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("0");
    let (page, page_size, offset) = clamp_page(page, page_size);
    let found = client
        .share_list(link, passcode, folder, offset, page_size)
        .await?;
    let entries = collect_share_entries(
        found
            .entries
            .into_iter()
            .map(|e| (e.id, e.name, e.is_dir, e.size_bytes)),
    );
    Ok(ShareListPage {
        share_code: link.to_owned(),
        receive_code: passcode.map(str::to_owned),
        title: found.title,
        cid: folder.to_owned(),
        page,
        page_size,
        total: found.total,
        entries,
    })
}

fn clamp_page(page: u64, page_size: u32) -> (u64, u32, u64) {
    let safe_page = page.max(1);
    let safe_size = page_size.clamp(1, 200);
    let offset = (safe_page - 1).saturating_mul(u64::from(safe_size));
    (safe_page, safe_size, offset)
}

fn collect_share_entries(
    items: impl IntoIterator<Item = (String, String, bool, u64)>,
) -> Vec<ShareEntry> {
    let mut entries: Vec<ShareEntry> = items
        .into_iter()
        .map(|(id, name, is_dir, size_bytes)| ShareEntry {
            id,
            extension: extension_for_name(&name, is_dir),
            name,
            is_dir,
            size_bytes,
        })
        .collect();
    entries.sort_by_key(|e| !e.is_dir);
    entries
}

async fn find_child_dir_cid(
    client: &CloudClient,
    parent_cid: u64,
    target_name: &str,
) -> Result<Option<u64>, StorageError> {
    let mut offset = 0_u64;
    let page_size = 200_u32;
    loop {
        let page = client.fs_files(parent_cid, offset, page_size).await?;
        if page.items.is_empty() {
            return Ok(None);
        }
        let fetched = page.items.len();
        for item in page.items {
            if item.is_dir && item.name == target_name {
                return Ok(Some(item.id));
            }
            if !item.is_dir {
                // Folders appear before files when `fc_mix=0`; once files start, folders are done.
                return Ok(None);
            }
        }
        offset = offset.saturating_add(u64::try_from(fetched).unwrap_or(u64::MAX));
        if offset >= page.count {
            return Ok(None);
        }
    }
}

fn parse_u64_id(raw: &str, field: &str) -> Result<u64, StorageError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StorageError::InvalidPath(format!("{field} 不能为空")));
    }
    trimmed.parse::<u64>().map_err(|_| {
        StorageError::InvalidPath(format!("115 目录/文件 ID 格式无效（需为数字）：{trimmed}"))
    })
}

fn parse_non_root_u64_id(raw: &str, field: &str) -> Result<u64, StorageError> {
    let id = parse_u64_id(raw, field)?;
    if id == 0 {
        return Err(StorageError::ProtectedRoot);
    }
    Ok(id)
}

fn parse_non_root_id_list(raw_ids: &[String]) -> Result<Vec<u64>, StorageError> {
    let mut parsed = Vec::with_capacity(raw_ids.len());
    for raw in raw_ids {
        parsed.push(parse_non_root_u64_id(raw, "paths")?);
    }
    Ok(parsed)
}
