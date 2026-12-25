//! Cloud drives provided by plugins: calls into the plugin, one storage account per instance,
//! relayed playback, and clearing everything out when the plugin is removed.
//!
//! 115 never goes through here. A plugin that fails or hangs only affects its own drive.

use std::io;
use std::ops::Range;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use futures_util::TryStreamExt;
use meridian_core::CloudWorkspaceConfig;
use meridian_db::{
    CloudDriveRepo, DRIVE_HANDLE_START, DbError, DriveFootprint, PlayableFileInfo, PluginRepo,
    StorageAccountSummary, StorageAndLibraryRepo,
};
use meridian_plugin_host::{PluginHostError, PluginRuntimeService, drive as guest};
use meridian_plugin_sdk::PluginCapability;
use meridian_storage::{
    DriveAccount, DriveEntry, DriveError, DriveErrorKind, DriveHost, DriveLink, DrivePage,
    DriveSharePage, StoragePool,
};
use uuid::Uuid;

use crate::error::ApiError;
use crate::read_ahead::{HEAD_BYTES, read_ahead};
use crate::response::RequestId;
use crate::state::AppState;

/// Headers of the drive's answer passed on to the player as they are.
const RELAYED_HEADERS: [HeaderName; 4] = [
    header::CONTENT_TYPE,
    header::ETAG,
    header::LAST_MODIFIED,
    header::ACCEPT_RANGES,
];

/// For one part of a file, well above what a throttled connection needs.
const PART_TIMEOUT: Duration = Duration::from_secs(20);

/// Runs drive calls in the plugin of the instance.
pub struct PluginDriveHost(pub PluginRuntimeService);

#[allow(clippy::needless_pass_by_value)] // passed to `map_err`
fn drive_error(err: PluginHostError) -> DriveError {
    let kind = match &err {
        PluginHostError::Plugin { code, .. } => match code.as_str() {
            "AUTH_EXPIRED" => DriveErrorKind::Auth,
            "RATE_LIMITED" => DriveErrorKind::RateLimited,
            "NOT_FOUND" => DriveErrorKind::NotFound,
            "TIMEOUT" | "HTTP_FAILED" | "HTTP_LIMIT" => DriveErrorKind::Unavailable,
            _ => DriveErrorKind::Rejected,
        },
        _ => DriveErrorKind::Unavailable,
    };
    DriveError {
        kind,
        message: err.to_string(),
    }
}

fn drive_link(link: guest::DriveLink) -> DriveLink {
    DriveLink {
        url: link.url,
        headers: link.headers,
        expires_in_secs: link.expires_in_secs,
    }
}

fn entry(e: guest::DriveEntry) -> DriveEntry {
    DriveEntry {
        id: e.id,
        parent_id: e.parent_id,
        name: e.name,
        is_dir: e.is_dir,
        size_bytes: e.size_bytes,
        mtime: e.modified_at,
    }
}

impl PluginDriveHost {
    async fn instance(&self, id: Uuid) -> Result<meridian_db::PluginInstanceRecord, DriveError> {
        self.0
            .load_enabled(id, Some(PluginCapability::CloudDrive))
            .await
            .map_err(drive_error)
    }
}

#[async_trait]
impl DriveHost for PluginDriveHost {
    async fn account(&self, instance: Uuid) -> Result<DriveAccount, DriveError> {
        let inst = self.instance(instance).await?;
        let a = self.0.drive_account(&inst).await.map_err(drive_error)?;
        Ok(DriveAccount {
            name: a.name,
            is_vip: a.is_vip,
            total_bytes: a.total_bytes,
            used_bytes: a.used_bytes,
        })
    }

    async fn list(
        &self,
        instance: Uuid,
        folder: &str,
        offset: u64,
        limit: u32,
    ) -> Result<DrivePage, DriveError> {
        let inst = self.instance(instance).await?;
        let page = self
            .0
            .drive_list(&inst, folder, offset, limit)
            .await
            .map_err(drive_error)?;
        Ok(DrivePage {
            entries: page.entries.into_iter().map(entry).collect(),
            total: page.total,
            path: page.path.into_iter().map(|f| (f.id, f.name)).collect(),
        })
    }

    async fn stat(&self, instance: Uuid, id: &str) -> Result<DriveEntry, DriveError> {
        let inst = self.instance(instance).await?;
        self.0
            .drive_stat(&inst, id)
            .await
            .map(entry)
            .map_err(drive_error)
    }

    async fn create_folder(
        &self,
        instance: Uuid,
        parent: &str,
        name: &str,
    ) -> Result<String, DriveError> {
        let inst = self.instance(instance).await?;
        self.0
            .drive_create_folder(&inst, parent, name)
            .await
            .map_err(drive_error)
    }

    async fn move_entries(
        &self,
        instance: Uuid,
        ids: &[String],
        target: &str,
    ) -> Result<(), DriveError> {
        let inst = self.instance(instance).await?;
        self.0
            .drive_move(&inst, ids, target)
            .await
            .map_err(drive_error)
    }

    async fn rename(&self, instance: Uuid, id: &str, name: &str) -> Result<(), DriveError> {
        let inst = self.instance(instance).await?;
        self.0
            .drive_rename(&inst, id, name)
            .await
            .map_err(drive_error)
    }

    async fn delete(&self, instance: Uuid, ids: &[String]) -> Result<(), DriveError> {
        let inst = self.instance(instance).await?;
        self.0.drive_delete(&inst, ids).await.map_err(drive_error)
    }

    async fn link(
        &self,
        instance: Uuid,
        id: &str,
        user_agent: &str,
    ) -> Result<DriveLink, DriveError> {
        let inst = self.instance(instance).await?;
        let link = self
            .0
            .drive_link(&inst, id, user_agent)
            .await
            .map_err(drive_error)?;
        Ok(drive_link(link))
    }

    async fn playback_link(
        &self,
        instance: Uuid,
        id: &str,
        user_agent: &str,
    ) -> Result<Option<DriveLink>, DriveError> {
        let inst = self.instance(instance).await?;
        let link = self
            .0
            .drive_playback_link(&inst, id, user_agent)
            .await
            .map_err(drive_error)?;
        Ok(link.map(drive_link))
    }

    async fn list_share(
        &self,
        instance: Uuid,
        link: &str,
        passcode: Option<&str>,
        folder: &str,
        offset: u64,
        limit: u32,
    ) -> Result<DriveSharePage, DriveError> {
        let inst = self.instance(instance).await?;
        let page = self
            .0
            .drive_list_share(&inst, link, passcode, folder, offset, limit)
            .await
            .map_err(drive_error)?;
        Ok(DriveSharePage {
            title: page.title,
            entries: page.entries.into_iter().map(entry).collect(),
            total: page.total,
        })
    }

    async fn save_share(
        &self,
        instance: Uuid,
        link: &str,
        passcode: Option<&str>,
        ids: &[String],
        target: &str,
    ) -> Result<(), DriveError> {
        let inst = self.instance(instance).await?;
        self.0
            .drive_save_share(&inst, link, passcode, ids, target)
            .await
            .map_err(drive_error)
    }
}

/// Matches drive accounts to the installed plugin instances: creates missing ones, follows
/// renames and the on/off switch, and clears out drives whose plugin is gone.
pub async fn sync_drives(state: &AppState) -> Result<(), String> {
    let pool = state.db.pool();
    let instances = PluginRepo::list_instances(pool)
        .await
        .map_err(|e| e.to_string())?;
    for inst in instances.iter().filter(|i| {
        i.capabilities
            .iter()
            .any(|c| c == PluginCapability::CloudDrive.as_str())
    }) {
        let account =
            CloudDriveRepo::ensure_account(pool, inst.id, &inst.display_name, inst.enabled)
                .await
                .map_err(|e| e.to_string())?;
        state.storage_pool.invalidate(account).await;
    }
    for drive in CloudDriveRepo::list(pool)
        .await
        .map_err(|e| e.to_string())?
    {
        if !instances.iter().any(|i| i.id == drive.instance_id) {
            forget_account(state, drive.account_id).await?;
        }
    }
    Ok(())
}

/// [`sync_drives`] after a plugin change; a failure is only logged and retried at the next one.
pub async fn sync_drives_logged(state: &AppState) {
    if let Err(err) = sync_drives(state).await {
        tracing::warn!(error = %err, "failed to match cloud drives to their plugins");
    }
}

/// Renames a plugin drive together with its plugin instance, which the name is copied from;
/// `None` when the account is not a plugin drive.
pub async fn rename(
    state: &AppState,
    account_id: Uuid,
    name: &str,
) -> Result<Option<StorageAccountSummary>, DbError> {
    let pool = state.db.pool();
    let drives = CloudDriveRepo::list(pool).await?;
    let Some(drive) = drives.into_iter().find(|d| d.account_id == account_id) else {
        return Ok(None);
    };
    PluginRepo::update_instance(pool, drive.instance_id, Some(name), None, None).await?;
    state.plugin_runtime.invalidate_instances_cache();
    sync_drives_logged(state).await;
    state.event_bus.publish_admin(
        "plugin.status.changed",
        serde_json::json!({ "instance_id": drive.instance_id }),
    );
    StorageAndLibraryRepo::get_storage_account(pool, account_id).await
}

/// Drops remembered links after a button in the plugin's settings, which may have signed in or out.
pub async fn refresh_links(state: &AppState, instance_id: Uuid) {
    match drive_of(state.db.pool(), instance_id).await {
        Ok(Some(account)) => state.storage_pool.forget_playback_links(account).await,
        Ok(None) => {}
        Err(err) => tracing::warn!(error = %err, "failed to refresh the links of a drive"),
    }
}

/// What removing the drive of a plugin instance would clear; `None` when it has no drive.
pub async fn footprint(
    state: &AppState,
    instance_id: Uuid,
) -> Result<Option<DriveFootprint>, DbError> {
    let pool = state.db.pool();
    let Some(drive) = drive_of(pool, instance_id).await? else {
        return Ok(None);
    };
    CloudDriveRepo::footprint(pool, drive).await.map(Some)
}

/// Enabled drives with a pending folder, which new files are looked for in, and their names.
pub async fn watched(state: &AppState) -> Result<Vec<(Uuid, String)>, DbError> {
    let pool = state.db.pool();
    let drives = CloudDriveRepo::list(pool).await?;
    if drives.is_empty() {
        return Ok(Vec::new());
    }
    let accounts = StorageAndLibraryRepo::list_storage_accounts(pool).await?;
    let mut found = Vec::new();
    for account in accounts.into_iter().filter(|a| a.enabled) {
        if !drives.iter().any(|d| d.account_id == account.id) {
            continue;
        }
        if pending_folder(pool, account.id).await?.is_some() {
            found.push((account.id, account.display_name));
        }
    }
    Ok(found)
}

async fn pending_folder(
    pool: &meridian_db::PgPool,
    account_id: Uuid,
) -> Result<Option<String>, DbError> {
    Ok(CloudDriveRepo::workspace(pool, account_id)
        .await?
        .flatten()
        .and_then(|w| serde_json::from_value::<CloudWorkspaceConfig>(w).ok())
        .and_then(|w| w.pending_cid)
        .filter(|cid| !cid.trim().is_empty()))
}

/// A plugin drive a share can be saved into.
pub struct ShareDrive {
    pub account_id: Uuid,
    pub pending_cid: String,
}

/// The drive whose share link is in `text`, by the hosts its plugin declares; `None` when no
/// plugin knows the link. Of several accounts of one drive, the first that is ready is used.
pub async fn share_drive(state: &AppState, text: &str) -> Result<Option<ShareDrive>, String> {
    let pool = state.db.pool();
    let instances = PluginRepo::list_instances(pool)
        .await
        .map_err(|e| e.to_string())?;
    let matching: Vec<_> = instances
        .iter()
        .filter(|i| has_share_link(text, &i.manifest["drive"]["share_hosts"]))
        .collect();
    let Some(first) = matching.first() else {
        return Ok(None);
    };
    let Some(inst) = matching.iter().find(|i| i.enabled) else {
        return Err(format!(
            "「{}」已停用，请先在「插件中心」启用",
            first.display_name
        ));
    };
    for inst in matching.iter().filter(|i| i.enabled) {
        let Some(account_id) = drive_of(pool, inst.id).await.map_err(|e| e.to_string())? else {
            continue;
        };
        if let Some(pending_cid) = pending_folder(pool, account_id)
            .await
            .map_err(|e| e.to_string())?
        {
            return Ok(Some(ShareDrive {
                account_id,
                pending_cid,
            }));
        }
    }
    Err(format!(
        "「{}」还没有设置默认目录，请在「媒体库目录 → 默认目录」里把工作账号切到它，再选择「待整理」文件夹",
        inst.display_name
    ))
}

/// Whether `text` holds a link to one of `hosts` (a JSON list from the plugin's manifest).
fn has_share_link(text: &str, hosts: &serde_json::Value) -> bool {
    let text = text.to_ascii_lowercase();
    hosts
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .filter(|host| !host.is_empty())
        .any(|host| text.contains(&format!("//{}/", host.to_ascii_lowercase())))
}

async fn drive_of(pool: &meridian_db::PgPool, instance_id: Uuid) -> Result<Option<Uuid>, DbError> {
    Ok(CloudDriveRepo::list(pool)
        .await?
        .into_iter()
        .find(|d| d.instance_id == instance_id)
        .map(|d| d.account_id))
}

/// Clears everything Meridian keeps about the drive of an instance, before the instance itself
/// is deleted: catalog entries, the local files made for them, jobs, records and folder choices.
/// Files in the drive are not touched.
pub async fn forget_drive(state: &AppState, instance_id: Uuid) -> Result<(), String> {
    let found = drive_of(state.db.pool(), instance_id)
        .await
        .map_err(|e| e.to_string())?;
    match found {
        Some(account) => forget_account(state, account).await,
        None => Ok(()),
    }
}

async fn forget_account(state: &AppState, account_id: Uuid) -> Result<(), String> {
    let pool = state.db.pool();
    if CloudDriveRepo::has_running_job(pool, account_id)
        .await
        .map_err(|e| e.to_string())?
    {
        return Err("这个网盘还有任务在运行，请等它结束或先停止任务再卸载".to_owned());
    }
    // Off first, so nothing new comes in while the old entries go.
    CloudDriveRepo::set_enabled(pool, account_id, false)
        .await
        .map_err(|e| e.to_string())?;
    state.storage_pool.invalidate(account_id).await;
    let files = state
        .media_pipeline
        .forget_drive_media(account_id)
        .await
        .map_err(|e| format!("清理媒体库条目时出错，插件未卸载：{e}"))?;
    CloudDriveRepo::remove_account(pool, account_id)
        .await
        .map_err(|e| e.to_string())?;
    state.storage_pool.invalidate(account_id).await;
    tracing::info!(%account_id, files, "removed a plugin drive and everything kept about it");
    Ok(())
}

/// Whether `file` lives in a plugin drive; 115 ids are all below the handle range.
#[must_use]
pub fn is_drive_file(file: &PlayableFileInfo) -> bool {
    file.remote_id
        .as_deref()
        .and_then(|id| id.parse::<u64>().ok())
        .is_some_and(|id| id >= DRIVE_HANDLE_START)
}

pub(crate) fn drive_file(file: &PlayableFileInfo) -> Option<(Uuid, &str)> {
    is_drive_file(file).then_some((file.storage_account_id?, file.pickcode.as_deref()?))
}

/// Whether [`deliver`] will send this player to the drive. The link is remembered for it.
pub async fn has_playback_link(
    state: &AppState,
    file: &PlayableFileInfo,
    user_agent: &str,
) -> bool {
    let Some((account, pickcode)) = drive_file(file) else {
        return false;
    };
    matches!(
        state
            .storage_pool
            .drive_playback_link(account, pickcode, user_agent)
            .await,
        Ok(Some(_))
    )
}

/// Plays a file of a plugin drive; `None` when `file` is not in one.
pub async fn deliver(
    state: &AppState,
    file: &PlayableFileInfo,
    user_agent: &str,
    headers: &HeaderMap,
    is_head: bool,
    original: bool,
    request_id: &str,
) -> Result<Option<Response>, ApiError> {
    let Some((account, pickcode)) = drive_file(file) else {
        return Ok(None);
    };
    if !original
        && let Some(link) = state
            .storage_pool
            .drive_playback_link(account, pickcode, user_agent)
            .await
            .map_err(|err| ApiError::from_storage(&err, request_id))?
    {
        return redirect(link.url, request_id).map(Some);
    }
    stream(
        state, account, pickcode, user_agent, headers, is_head, request_id,
    )
    .await
    .map(Some)
}

fn redirect(url: String, request_id: &str) -> Result<Response, ApiError> {
    Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, url)
        .header(header::CACHE_CONTROL, "private, no-store")
        // For web players other than ours: Quark refuses requests that name another site.
        .header(header::REFERRER_POLICY, "no-referrer")
        .header("x-meridian-delivery", "drive-302")
        .body(Body::empty())
        .map_err(|_| ApiError::internal(request_id))
}

/// `GET /play/relay/{token}`: a drive file for Meridian's own readers (probe, subtitles), which
/// cannot send the headers its link needs. Tokens are random and never leave this machine.
pub async fn relay(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    Path(token): Path<Uuid>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let target = state
        .storage_pool
        .relay_target(token)
        .await
        .ok_or_else(|| ApiError::not_found("播放地址已失效", &request_id))?;
    stream(
        &state,
        target.account_id,
        &target.pickcode,
        "Meridian/1.0",
        &headers,
        method == Method::HEAD,
        &request_id,
    )
    .await
}

async fn stream(
    state: &AppState,
    account: Uuid,
    pickcode: &str,
    user_agent: &str,
    headers: &HeaderMap,
    is_head: bool,
    request_id: &str,
) -> Result<Response, ApiError> {
    let client = meridian_core::outbound::shared_default_client()
        .map_err(|_| ApiError::internal(request_id))?;
    let mut fresh = false;
    let mut asked = asked_span(headers);
    loop {
        let link = state
            .storage_pool
            .drive_link(account, pickcode, user_agent, fresh)
            .await
            .map_err(|err| ApiError::from_storage(&err, request_id))?;
        if link.headers.is_empty() {
            return redirect(link.url, request_id);
        }
        // GET even for HEAD: download links are often signed for one method only. The body of
        // an unread answer is dropped with the connection.
        let mut request = client.get(&link.url);
        for (name, value) in &link.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        // Only the first piece, however much the player wants: Quark slows a connection down to
        // 0.1 MB/s when asked for everything up to the end of a film.
        if let Some((first, last)) = asked {
            let last = last.min(first.saturating_add(HEAD_BYTES - 1));
            request = request.header(header::RANGE, format!("bytes={first}-{last}"));
        } else if let Some(value) = headers.get(header::RANGE) {
            request = request.header(header::RANGE, value);
        }
        if let Some(value) = headers.get(header::IF_RANGE) {
            request = request.header(header::IF_RANGE, value);
        }
        let upstream = request
            .header(header::ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(|err| unreachable_drive(&err.without_url(), request_id))?;
        let status = upstream.status();
        if matches!(
            status,
            StatusCode::UNAUTHORIZED
                | StatusCode::FORBIDDEN
                | StatusCode::GONE
                | StatusCode::PRECONDITION_FAILED
        ) && !fresh
        {
            fresh = true;
            continue;
        }
        if !status.is_success() && status != StatusCode::RANGE_NOT_SATISFIABLE {
            tracing::warn!(request_id, %status, "cloud drive refused a download link");
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "cloud-drive-error",
                "网盘返回错误",
                "CLOUD_DRIVE_ERROR",
                format!("网盘拒绝了这次播放（HTTP {}）", status.as_u16()),
                request_id,
            ));
        }
        let whole = asked.and_then(|asked| whole_span(asked, &upstream));
        if asked.is_some() && whole.is_none() && status != StatusCode::OK {
            // The piece says nothing about the whole: ask the way the player did.
            asked = None;
            continue;
        }
        let response = relayed_head(headers, &upstream, whole.as_ref());
        let body = if is_head {
            Body::empty()
        } else if let Some((span, _)) = whole {
            let (pool, pickcode, user_agent) = (
                state.storage_pool.clone(),
                pickcode.to_owned(),
                user_agent.to_owned(),
            );
            Body::from_stream(read_ahead(
                Box::pin(upstream.bytes_stream().map_err(io::Error::other)),
                span,
                move |part| {
                    fetch_part(
                        pool.clone(),
                        client.clone(),
                        account,
                        pickcode.clone(),
                        user_agent.clone(),
                        part,
                    )
                },
            ))
        } else {
            Body::from_stream(upstream.bytes_stream())
        };
        return response
            .body(body)
            .map_err(|_| ApiError::internal(request_id));
    }
}

/// Status and headers for the player: those of the whole answer, not of its first piece.
fn relayed_head(
    headers: &HeaderMap,
    upstream: &reqwest::Response,
    whole: Option<&(Range<u64>, u64)>,
) -> axum::http::response::Builder {
    let mut response = Response::builder()
        .header(header::CACHE_CONTROL, "private, no-store")
        .header("x-meridian-delivery", "drive-relay");
    for name in RELAYED_HEADERS {
        if let Some(value) = upstream.headers().get(&name) {
            response = response.header(name, value);
        }
    }
    if let Some((span, total)) = whole {
        response = response.header(header::CONTENT_LENGTH, span.end - span.start);
        response = if headers.contains_key(header::RANGE) {
            let text = format!("bytes {}-{}/{total}", span.start, span.end - 1);
            response
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::CONTENT_RANGE, text)
        } else {
            response.status(StatusCode::OK)
        };
    } else {
        response = response.status(upstream.status());
        for name in [header::CONTENT_LENGTH, header::CONTENT_RANGE] {
            if let Some(value) = upstream.headers().get(&name) {
                response = response.header(name, value);
            }
        }
    }
    response
}

/// First and last byte a player asks for; `None` for the rarer forms (the last n bytes, several
/// spans), which are passed on as they are.
fn asked_span(headers: &HeaderMap) -> Option<(u64, u64)> {
    let Some(value) = headers.get(header::RANGE) else {
        return Some((0, u64::MAX));
    };
    let (first, last) = value
        .to_str()
        .ok()?
        .strip_prefix("bytes=")?
        .split_once('-')?;
    let first = first.trim().parse().ok()?;
    let last = match last.trim() {
        "" => u64::MAX,
        text => text.parse().ok()?,
    };
    (first <= last).then_some((first, last))
}

/// What the player gets in the end, and the size of the file, going by the answer to the first
/// piece of it.
fn whole_span(asked: (u64, u64), answer: &reqwest::Response) -> Option<(Range<u64>, u64)> {
    if answer.status() != StatusCode::PARTIAL_CONTENT {
        return None;
    }
    let text = answer.headers().get(header::CONTENT_RANGE)?.to_str().ok()?;
    let total: u64 = text.rsplit_once('/')?.1.parse().ok()?;
    (content_start(text)? == asked.0 && asked.0 < total)
        .then(|| (asked.0..total.min(asked.1.saturating_add(1)), total))
}

/// `bytes 5-9/100` as `5`.
fn content_start(value: &str) -> Option<u64> {
    let (first, _) = value.strip_prefix("bytes ")?.split_once('-')?;
    first.parse().ok()
}

/// One part of a drive file, asked for again when a connection fails, at last with a new link.
async fn fetch_part(
    pool: StoragePool,
    client: reqwest::Client,
    account: Uuid,
    pickcode: String,
    user_agent: String,
    part: Range<u64>,
) -> io::Result<Bytes> {
    let mut last = io::Error::from(io::ErrorKind::UnexpectedEof);
    for fresh in [false, false, true] {
        let link = pool
            .drive_link(account, &pickcode, &user_agent, fresh)
            .await
            .map_err(io::Error::other)?;
        let mut request = client
            .get(&link.url)
            .timeout(PART_TIMEOUT)
            .header(header::ACCEPT_ENCODING, "identity")
            .header(
                header::RANGE,
                format!("bytes={}-{}", part.start, part.end - 1),
            );
        for (name, value) in &link.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let answer = match request.send().await {
            Ok(answer) if answer.status() == StatusCode::PARTIAL_CONTENT => answer.bytes().await,
            Ok(answer) => {
                last = io::Error::other(format!("HTTP {}", answer.status().as_u16()));
                continue;
            }
            Err(err) => Err(err),
        };
        match answer {
            Ok(bytes) if bytes.len() as u64 == part.end - part.start => return Ok(bytes),
            Ok(_) => {}
            Err(err) => last = io::Error::other(err.without_url()),
        }
    }
    tracing::warn!(%account, error = %last, "lost a part of a cloud drive file");
    Err(last)
}

fn unreachable_drive(err: &reqwest::Error, request_id: &str) -> ApiError {
    tracing::warn!(request_id, error = %err, "cloud drive download failed");
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        "cloud-drive-error",
        "网盘返回错误",
        "CLOUD_DRIVE_ERROR",
        "连接网盘下载服务器失败",
        request_id,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_links_are_found_by_host() {
        let hosts = serde_json::json!(["pan.example.org"]);
        assert!(has_share_link(
            "看这个 https://PAN.example.org/s/1a2b?pwd=x9 提取码：x9",
            &hosts
        ));
        assert!(!has_share_link("https://115cdn.com/s/swabc123", &hosts));
        assert!(!has_share_link(
            "https://evil-pan.example.org.cn/s/1",
            &hosts
        ));
        assert!(!has_share_link(
            "https://pan.example.org/s/1",
            &serde_json::Value::Null
        ));
    }

    fn asked(range: &str) -> Option<(u64, u64)> {
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, range.parse().expect("header"));
        asked_span(&headers)
    }

    #[test]
    fn reads_what_a_player_asks_for() {
        assert_eq!(asked_span(&HeaderMap::new()), Some((0, u64::MAX)));
        assert_eq!(asked("bytes=0-"), Some((0, u64::MAX)));
        assert_eq!(asked("bytes=5-9"), Some((5, 9)));
        assert_eq!(asked("bytes=-500"), None);
        assert_eq!(asked("bytes=0-1,5-9"), None);
        assert_eq!(asked("bytes=9-5"), None);
    }

    #[test]
    fn a_piece_tells_the_size_of_the_whole() {
        let answer = |status: u16, range: &str| {
            let answer = axum::http::Response::builder()
                .status(status)
                .header(header::CONTENT_RANGE, range)
                .body(Vec::new())
                .expect("answer");
            reqwest::Response::from(answer)
        };
        let piece = answer(206, "bytes 5-9/100");
        assert_eq!(whole_span((5, u64::MAX), &piece), Some((5..100, 100)));
        assert_eq!(whole_span((5, 49), &piece), Some((5..50, 100)));
        assert_eq!(whole_span((6, 49), &piece), None);
        assert_eq!(whole_span((5, 49), &answer(206, "bytes 5-9/*")), None);
        assert_eq!(whole_span((200, 300), &answer(416, "bytes */100")), None);
        assert_eq!(whole_span((0, u64::MAX), &answer(200, "")), None);
    }
}
