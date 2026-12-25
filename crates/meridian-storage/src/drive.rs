//! Cloud drives provided by plugins, presented to the ingest pipeline the way 115 is.
//!
//! [`CloudClient`] is what the pipeline talks to: the 115 client, untouched, or a [`DriveClient`]
//! that turns the opaque string ids of a plugin drive into numeric handles.

use std::sync::Arc;

use async_trait::async_trait;
use meridian_db::{CloudDriveRepo, DbError, DriveNode, PgPool};
use p115_client::{FsBreadcrumb, FsFilePage, FsNode, P115Client};
use p115_core::P115Error;
use tokio::sync::Semaphore;
use uuid::Uuid;

/// Code of [`P115Error`] values that come from a plugin drive; their message is ready to show.
const DRIVE_ERROR_CODE: i64 = -7001;

/// The message of an error that came from a plugin drive, without any 115 wording around it.
#[must_use]
pub fn drive_message(err: &P115Error) -> Option<&str> {
    match err {
        P115Error::SessionExpired {
            code: Some(DRIVE_ERROR_CODE),
            message,
        }
        | P115Error::ApiError {
            code: DRIVE_ERROR_CODE,
            message,
        }
        | P115Error::CircuitOpen {
            reopen_at_epoch_sec: Some(DRIVE_ERROR_CODE),
            reason: message,
        } => Some(message),
        _ => None,
    }
}

/// Id of the root folder, on both sides.
const ROOT: &str = "0";
/// Calls one drive account may have in flight.
const MAX_CALLS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveEntry {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub mtime: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct DrivePage {
    pub entries: Vec<DriveEntry>,
    pub total: u64,
    /// `(id, name)` from below the root down to the listed folder; empty when the drive did not say.
    pub path: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default)]
pub struct DriveAccount {
    pub name: String,
    pub is_vip: bool,
    pub total_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
}

/// A download link and the request headers it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveLink {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub expires_in_secs: u32,
}

#[derive(Debug, Clone, Default)]
pub struct DriveSharePage {
    pub title: Option<String>,
    pub entries: Vec<DriveEntry>,
    pub total: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveErrorKind {
    /// The sign-in expired or is missing.
    Auth,
    /// The drive asks to slow down.
    RateLimited,
    NotFound,
    /// The plugin is off, crashed or timed out, or the network failed.
    Unavailable,
    /// The drive refused the request.
    Rejected,
}

#[derive(Debug, Clone)]
pub struct DriveError {
    pub kind: DriveErrorKind,
    pub message: String,
}

/// Calls into the plugin behind a drive; implemented by the server.
#[async_trait]
pub trait DriveHost: Send + Sync {
    async fn account(&self, instance: Uuid) -> Result<DriveAccount, DriveError>;
    async fn list(
        &self,
        instance: Uuid,
        folder: &str,
        offset: u64,
        limit: u32,
    ) -> Result<DrivePage, DriveError>;
    async fn stat(&self, instance: Uuid, id: &str) -> Result<DriveEntry, DriveError>;
    /// Returns the id of the new folder.
    async fn create_folder(
        &self,
        instance: Uuid,
        parent: &str,
        name: &str,
    ) -> Result<String, DriveError>;
    async fn move_entries(
        &self,
        instance: Uuid,
        ids: &[String],
        target: &str,
    ) -> Result<(), DriveError>;
    async fn rename(&self, instance: Uuid, id: &str, name: &str) -> Result<(), DriveError>;
    async fn delete(&self, instance: Uuid, ids: &[String]) -> Result<(), DriveError>;
    async fn link(
        &self,
        instance: Uuid,
        id: &str,
        user_agent: &str,
    ) -> Result<DriveLink, DriveError>;
    /// A link players open on their own, if the drive has one for this file.
    async fn playback_link(
        &self,
        instance: Uuid,
        id: &str,
        user_agent: &str,
    ) -> Result<Option<DriveLink>, DriveError>;
    async fn list_share(
        &self,
        instance: Uuid,
        link: &str,
        passcode: Option<&str>,
        folder: &str,
        offset: u64,
        limit: u32,
    ) -> Result<DriveSharePage, DriveError>;
    async fn save_share(
        &self,
        instance: Uuid,
        link: &str,
        passcode: Option<&str>,
        ids: &[String],
        target: &str,
    ) -> Result<(), DriveError>;
}

/// One plugin drive, addressed by numeric handles.
#[derive(Clone)]
pub struct DriveClient {
    host: Arc<dyn DriveHost>,
    db: PgPool,
    account_id: Uuid,
    instance: Uuid,
    /// Shown in front of error messages, e.g. `夸克网盘`.
    label: Arc<str>,
    calls: Arc<Semaphore>,
}

impl DriveClient {
    pub(crate) fn new(
        host: Arc<dyn DriveHost>,
        db: PgPool,
        account_id: Uuid,
        instance: Uuid,
        label: &str,
    ) -> Self {
        Self {
            host,
            db,
            account_id,
            instance,
            label: label.into(),
            calls: Arc::new(Semaphore::new(MAX_CALLS)),
        }
    }

    async fn call<T>(
        &self,
        what: impl Future<Output = Result<T, DriveError>>,
        cid: u64,
    ) -> Result<T, P115Error> {
        let _slot = self
            .calls
            .acquire()
            .await
            .map_err(|err| P115Error::Transport(err.to_string()))?;
        what.await.map_err(|err| self.error(&err, cid))
    }

    fn error(&self, err: &DriveError, cid: u64) -> P115Error {
        let message = format!("{}：{}", self.label, err.message);
        match err.kind {
            DriveErrorKind::Auth => P115Error::SessionExpired {
                code: Some(DRIVE_ERROR_CODE),
                message,
            },
            DriveErrorKind::RateLimited => P115Error::CircuitOpen {
                // Not a time: marks the error as a drive's, see `drive_message`.
                reopen_at_epoch_sec: Some(DRIVE_ERROR_CODE),
                reason: message,
            },
            DriveErrorKind::NotFound => P115Error::DirectoryNotFound { cid },
            DriveErrorKind::Unavailable | DriveErrorKind::Rejected => P115Error::ApiError {
                code: DRIVE_ERROR_CODE,
                message,
            },
        }
    }

    fn rejected(&self, message: &str) -> P115Error {
        self.error(
            &DriveError {
                kind: DriveErrorKind::Rejected,
                message: message.to_owned(),
            },
            0,
        )
    }

    async fn remote(&self, handle: u64) -> Result<String, P115Error> {
        let mut ids = self.remotes(&[handle]).await?;
        ids.pop()
            .ok_or(P115Error::DirectoryNotFound { cid: handle })
    }

    async fn remotes(&self, handles: &[u64]) -> Result<Vec<String>, P115Error> {
        let known = CloudDriveRepo::remote_ids(&self.db, self.account_id, handles)
            .await
            .map_err(db_error)?;
        handles
            .iter()
            .map(|handle| match handle {
                0 => Ok(ROOT.to_owned()),
                _ => known
                    .get(handle)
                    .cloned()
                    .ok_or(P115Error::DirectoryNotFound { cid: *handle }),
            })
            .collect()
    }

    /// Handles of `entries`, in order. `parent` is the folder they were listed in.
    async fn nodes(&self, entries: Vec<DriveEntry>, parent: u64) -> Result<Vec<FsNode>, P115Error> {
        let rows: Vec<DriveNode> = entries
            .iter()
            .map(|e| DriveNode {
                remote_id: e.id.clone(),
                parent: Some(parent),
                name: e.name.clone(),
            })
            .collect();
        let handles = CloudDriveRepo::handles(&self.db, self.account_id, &rows)
            .await
            .map_err(db_error)?;
        Ok(entries
            .into_iter()
            .filter_map(|e| {
                let id = *handles.get(&e.id)?;
                Some(FsNode {
                    id,
                    parent_id: parent,
                    pickcode: (!e.is_dir).then(|| e.id.clone()),
                    name: e.name,
                    is_dir: e.is_dir,
                    size_bytes: e.size_bytes,
                    sha1: None,
                    mtime: e.mtime,
                })
            })
            .collect())
    }

    /// Breadcrumbs from the root down to `cid`, the way 115 returns them.
    async fn path(
        &self,
        cid: u64,
        reported: &[(String, String)],
    ) -> Result<Vec<FsBreadcrumb>, P115Error> {
        let mut path = vec![FsBreadcrumb {
            cid: 0,
            name: "根目录".to_owned(),
        }];
        if cid == 0 {
            return Ok(path);
        }
        // What the drive says now wins over what earlier listings showed.
        let mut parent = 0;
        for (id, name) in reported {
            let row = DriveNode {
                remote_id: id.clone(),
                parent: Some(parent),
                name: name.clone(),
            };
            let handles = CloudDriveRepo::handles(&self.db, self.account_id, &[row])
                .await
                .map_err(db_error)?;
            let Some(&handle) = handles.get(id) else {
                break;
            };
            parent = handle;
        }
        let mut known = self.known_path(cid).await?;
        if known.is_none() {
            // Reached without listing its ancestors, e.g. through a stored id: ask upwards.
            let mut handle = cid;
            for _ in 0..32 {
                let node = self.fs_file(handle).await?;
                if node.parent_id == 0 {
                    break;
                }
                handle = node.parent_id;
            }
            known = self.known_path(cid).await?;
        }
        path.extend(
            known
                .ok_or(P115Error::DirectoryNotFound { cid })?
                .into_iter()
                .map(|(cid, name)| FsBreadcrumb { cid, name }),
        );
        Ok(path)
    }

    async fn known_path(&self, cid: u64) -> Result<Option<Vec<(u64, String)>>, P115Error> {
        CloudDriveRepo::path(&self.db, self.account_id, cid)
            .await
            .map_err(db_error)
    }

    pub async fn account(&self) -> Result<DriveAccount, P115Error> {
        self.call(self.host.account(self.instance), 0).await
    }

    pub async fn fs_files(
        &self,
        cid: u64,
        offset: u64,
        limit: u32,
    ) -> Result<FsFilePage, P115Error> {
        let folder = self.remote(cid).await?;
        let page = self
            .call(self.host.list(self.instance, &folder, offset, limit), cid)
            .await?;
        let path = self.path(cid, &page.path).await?;
        Ok(FsFilePage {
            cid,
            offset,
            limit,
            count: page.total,
            path,
            items: self.nodes(page.entries, cid).await?,
        })
    }

    pub async fn fs_file(&self, id: u64) -> Result<FsNode, P115Error> {
        let remote = self.remote(id).await?;
        let entry = self
            .call(self.host.stat(self.instance, &remote), id)
            .await?;
        let parent = match entry.parent_id.as_deref() {
            None | Some(ROOT) => 0,
            Some(parent) => self.handle_of(parent).await?,
        };
        self.nodes(vec![entry], parent)
            .await?
            .pop()
            .ok_or(P115Error::DirectoryNotFound { cid: id })
    }

    /// Handle of a folder known only by its id; its name and parent are asked for once.
    async fn handle_of(&self, remote_id: &str) -> Result<u64, P115Error> {
        let known = CloudDriveRepo::handle(&self.db, self.account_id, remote_id)
            .await
            .map_err(db_error)?;
        if let Some(handle) = known {
            return Ok(handle);
        }
        let entry = self
            .call(self.host.stat(self.instance, remote_id), 0)
            .await?;
        let row = DriveNode {
            remote_id: remote_id.to_owned(),
            parent: entry
                .parent_id
                .as_deref()
                .is_none_or(|p| p == ROOT)
                .then_some(0),
            name: entry.name,
        };
        CloudDriveRepo::handles(&self.db, self.account_id, &[row])
            .await
            .map_err(db_error)?
            .remove(remote_id)
            .ok_or(P115Error::DirectoryNotFound { cid: 0 })
    }

    pub async fn fs_mkdir(&self, parent: u64, name: &str) -> Result<u64, P115Error> {
        let parent_id = self.remote(parent).await?;
        let id = self
            .call(
                self.host.create_folder(self.instance, &parent_id, name),
                parent,
            )
            .await?;
        let entry = DriveEntry {
            id,
            parent_id: Some(parent_id),
            name: name.to_owned(),
            is_dir: true,
            size_bytes: 0,
            mtime: None,
        };
        self.nodes(vec![entry], parent)
            .await?
            .pop()
            .map(|node| node.id)
            .ok_or(P115Error::DirectoryNotFound { cid: parent })
    }

    pub async fn fs_move(&self, ids: &[u64], target: u64) -> Result<(), P115Error> {
        if target == 0 {
            return Err(P115Error::RootMoveForbidden);
        }
        let remotes = self.remotes(ids).await?;
        let target_id = self.remote(target).await?;
        self.call(
            self.host.move_entries(self.instance, &remotes, &target_id),
            target,
        )
        .await?;
        CloudDriveRepo::set_parent(&self.db, self.account_id, ids, target)
            .await
            .map_err(db_error)
    }

    pub async fn fs_rename(&self, id: u64, name: &str) -> Result<(), P115Error> {
        let remote = self.remote(id).await?;
        self.call(self.host.rename(self.instance, &remote, name), id)
            .await?;
        CloudDriveRepo::handles(
            &self.db,
            self.account_id,
            &[DriveNode {
                remote_id: remote,
                parent: None,
                name: name.to_owned(),
            }],
        )
        .await
        .map_err(db_error)?;
        Ok(())
    }

    pub async fn fs_delete(&self, ids: &[u64]) -> Result<(), P115Error> {
        let remotes = self.remotes(ids).await?;
        self.call(
            self.host.delete(self.instance, &remotes),
            ids.first().copied().unwrap_or(0),
        )
        .await
    }

    pub async fn link(&self, pickcode: &str, user_agent: &str) -> Result<DriveLink, P115Error> {
        self.call(self.host.link(self.instance, pickcode, user_agent), 0)
            .await
    }

    pub async fn playback_link(
        &self,
        pickcode: &str,
        user_agent: &str,
    ) -> Result<Option<DriveLink>, P115Error> {
        self.call(
            self.host.playback_link(self.instance, pickcode, user_agent),
            0,
        )
        .await
    }

    pub async fn share_list(
        &self,
        link: &str,
        passcode: Option<&str>,
        folder: &str,
        offset: u64,
        limit: u32,
    ) -> Result<DriveSharePage, P115Error> {
        self.call(
            self.host
                .list_share(self.instance, link, passcode, folder, offset, limit),
            0,
        )
        .await
    }

    pub async fn share_receive(
        &self,
        link: &str,
        passcode: Option<&str>,
        ids: &[String],
        target: u64,
    ) -> Result<(), P115Error> {
        let target_id = self.remote(target).await?;
        self.call(
            self.host
                .save_share(self.instance, link, passcode, ids, &target_id),
            target,
        )
        .await
    }
}

#[allow(clippy::needless_pass_by_value)]
fn db_error(err: DbError) -> P115Error {
    P115Error::Transport(err.to_string())
}

/// File operations of one storage account, whichever drive it is.
#[derive(Clone)]
pub enum CloudClient {
    P115(P115Client),
    Drive(DriveClient),
}

impl CloudClient {
    pub async fn fs_files(
        &self,
        cid: u64,
        offset: u64,
        limit: u32,
    ) -> Result<FsFilePage, P115Error> {
        match self {
            Self::P115(c) => c.fs_files(cid, offset, limit).await,
            Self::Drive(c) => c.fs_files(cid, offset, limit).await,
        }
    }

    pub async fn fs_file(&self, id: u64) -> Result<FsNode, P115Error> {
        match self {
            Self::P115(c) => c.fs_file(id).await,
            Self::Drive(c) => c.fs_file(id).await,
        }
    }

    pub async fn fs_mkdir(&self, parent: u64, name: &str) -> Result<u64, P115Error> {
        match self {
            Self::P115(c) => c.fs_mkdir(parent, name).await,
            Self::Drive(c) => c.fs_mkdir(parent, name).await,
        }
    }

    pub async fn fs_move(&self, ids: &[u64], target: u64) -> Result<(), P115Error> {
        match self {
            Self::P115(c) => c.fs_move(ids, target).await,
            Self::Drive(c) => c.fs_move(ids, target).await,
        }
    }

    pub async fn fs_copy(&self, ids: &[u64], target: u64) -> Result<(), P115Error> {
        match self {
            Self::P115(c) => c.fs_copy(ids, target).await,
            Self::Drive(c) => Err(c.rejected("不支持在网盘内复制，请改用移动")),
        }
    }

    pub async fn fs_rename(&self, id: u64, name: &str) -> Result<(), P115Error> {
        match self {
            Self::P115(c) => c.fs_rename(id, name).await,
            Self::Drive(c) => c.fs_rename(id, name).await,
        }
    }

    pub async fn fs_delete(&self, ids: &[u64]) -> Result<(), P115Error> {
        match self {
            Self::P115(c) => c.fs_delete(ids).await,
            Self::Drive(c) => c.fs_delete(ids).await,
        }
    }

    /// Reads a folder entry by entry.
    #[must_use]
    pub fn iter_dir(&self, cid: u64, page_size: u32) -> CloudDirStream {
        match self {
            Self::P115(c) => {
                CloudDirStream::P115(Box::new(::p115_fs::iter_dir(c.clone(), cid, page_size)))
            }
            Self::Drive(c) => CloudDirStream::Drive(DriveDirStream {
                client: c.clone(),
                cid,
                page_size,
                offset: 0,
                buffer: Vec::new().into_iter(),
                done: false,
            }),
        }
    }
}

pub enum CloudDirStream {
    P115(Box<::p115_fs::DirStream>),
    Drive(DriveDirStream),
}

pub struct DriveDirStream {
    client: DriveClient,
    cid: u64,
    page_size: u32,
    offset: u64,
    buffer: std::vec::IntoIter<FsNode>,
    done: bool,
}

impl CloudDirStream {
    pub async fn next_item(&mut self) -> Option<Result<FsNode, P115Error>> {
        match self {
            Self::P115(stream) => stream.next_item().await,
            Self::Drive(stream) => stream.next_item().await,
        }
    }
}

impl DriveDirStream {
    async fn next_item(&mut self) -> Option<Result<FsNode, P115Error>> {
        loop {
            if let Some(node) = self.buffer.next() {
                return Some(Ok(node));
            }
            if self.done {
                return None;
            }
            match self
                .client
                .fs_files(self.cid, self.offset, self.page_size)
                .await
            {
                Ok(page) => {
                    self.offset += u64::from(self.page_size);
                    self.done = page.items.is_empty() || self.offset >= page.count;
                    self.buffer = page.items.into_iter();
                }
                Err(err) => {
                    self.done = true;
                    return Some(Err(err));
                }
            }
        }
    }
}
