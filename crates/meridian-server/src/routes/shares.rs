//! 115 share links: browse a pasted share and save selected entries into the user's own drive (`FR-01`).

use axum::Json;
use axum::extract::{Query, State};
use meridian_db::{OutboxJobRecord, ShareKey, ShareLinkRow, ShareRepo};
use meridian_media::{
    ChosenWork, DEFAULT_SCAN_MAX_ITEMS, OrganizeActionMode, OrganizeScanRequest, ScanSourceMode,
    ShareScanSource,
};
use meridian_storage::{
    ShareExpiry, ShareListPage, ShareStatus, StorageError, resolve_share_identity,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::acquisition::pending_target;
use crate::auth_middleware::AdminUser;
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::routes::media::{enqueue_scan_job, outbox_job_to_media_task};
use crate::routes::records::{PageQuery, default_page_size as default_record_page_size};
use crate::share_patrol::{
    alive_result, check_share, enqueue_convert, enqueue_patrol, enqueue_purge,
    share_direct_settings,
};
use crate::state::{AppState, MediaScanTaskStatus};

const ENTRY_PAGE_SIZE: u32 = 100;
const ENTRY_MAX_PAGES: u64 = 20;
/// Seconds to wait before organizing a freshly received folder, giving 115 time to materialize files.
const ORGANIZE_AFTER_RECEIVE_DELAY_SECS: i32 = 20;

/// Request body for `POST /api/v1/shares/list`.
#[derive(Debug, Deserialize)]
pub struct ShareListRequest {
    pub account_id: Uuid,
    pub link: String,
    pub receive_code: Option<String>,
    pub cid: Option<String>,
    #[serde(default = "default_page")]
    pub page: u64,
    #[serde(default = "default_page_size")]
    pub page_size: u32,
}

const fn default_page() -> u64 {
    1
}

const fn default_page_size() -> u32 {
    100
}

/// Request body for `POST /api/v1/shares/receive`.
#[derive(Debug, Deserialize)]
pub struct ShareReceiveRequest {
    pub account_id: Uuid,
    pub link: String,
    pub receive_code: Option<String>,
    pub file_ids: Vec<String>,
    pub target_cid: String,
    #[serde(default)]
    pub organize_after: bool,
    /// What the files are, when known: they go into a folder of their own below `target_cid`.
    #[serde(skip)]
    pub work: Option<ChosenWork>,
}

/// Response of `POST /api/v1/shares/receive`.
#[derive(Debug, Serialize)]
pub struct ShareReceiveResponse {
    pub received: usize,
    pub organize_task: Option<MediaScanTaskStatus>,
}

/// `POST /api/v1/shares/list` resolves a pasted share link and lists one directory page of it.
pub async fn list_share(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<ShareListRequest>,
) -> Result<ApiSuccess<ShareListPage>, ApiError> {
    let page = state
        .p115_fs()
        .share_list(
            req.account_id,
            &req.link,
            req.receive_code.as_deref(),
            req.cid.as_deref(),
            req.page,
            req.page_size,
        )
        .await
        .map_err(|err| ApiError::from_storage(&err, &request_id))?;
    Ok(ApiSuccess::ok(page, request_id))
}

/// `POST /api/v1/shares/receive` saves selected share entries and optionally queues an organize run.
pub async fn receive_share(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<ShareReceiveRequest>,
) -> Result<ApiSuccess<ShareReceiveResponse>, ApiError> {
    let (received, job) = start_share_receive(&state, req, &request_id).await?;
    let organize_task = job.as_ref().map(outbox_job_to_media_task);
    Ok(ApiSuccess::ok(
        ShareReceiveResponse {
            received,
            organize_task,
        },
        request_id,
    ))
}

/// The folder below `parent_cid` that only holds files of `work`, created when missing.
pub(crate) async fn work_folder(
    state: &AppState,
    account_id: Uuid,
    parent_cid: &str,
    work: &ChosenWork,
) -> Result<String, StorageError> {
    let parent = parent_cid
        .trim()
        .parse::<u64>()
        .map_err(|_| StorageError::InvalidInput("目标目录无效".to_owned()))?;
    let cid = state
        .p115_fs()
        .ensure_dir_path(
            account_id,
            parent,
            &[work.folder_name()],
            &tokio::sync::Mutex::default(),
        )
        .await?;
    Ok(cid.to_string())
}

/// Saves share entries into the drive and optionally queues an organize run of `target_cid`
/// (shared by the API and the Telegram bot).
pub(crate) async fn start_share_receive(
    state: &AppState,
    req: ShareReceiveRequest,
    request_id: &str,
) -> Result<(usize, Option<OutboxJobRecord>), ApiError> {
    let mut target_cid = req.target_cid.trim().to_owned();
    if req.organize_after && (target_cid.is_empty() || target_cid == "0") {
        return Err(ApiError::bad_request(
            "ORGANIZE_TARGET_IS_ROOT",
            "转存后自动整理需要选择一个非根目录（建议使用待整理目录）",
            request_id,
        ));
    }

    if let Some(work) = &req.work {
        target_cid = work_folder(state, req.account_id, &target_cid, work)
            .await
            .map_err(|err| ApiError::from_storage(&err, request_id))?;
    }

    let received = state
        .p115_fs()
        .share_receive(
            req.account_id,
            &req.link,
            req.receive_code.as_deref(),
            &req.file_ids,
            &target_cid,
        )
        .await
        .map_err(|err| ApiError::from_storage(&err, request_id))?;

    let job = if req.organize_after {
        let scan = OrganizeScanRequest {
            source_mode: ScanSourceMode::P115Dir,
            action_mode: OrganizeActionMode::Organize,
            library_id: None,
            account_id: Some(req.account_id),
            remote_cid: Some(target_cid),
            local_dir: None,
            max_items: DEFAULT_SCAN_MAX_ITEMS,
            run_probe: None,
            share: None,
            work: req.work,
        };
        Some(enqueue_scan_job(state, scan, ORGANIZE_AFTER_RECEIVE_DELAY_SECS, request_id).await?)
    } else {
        None
    };

    Ok((received, job))
}

/// Request body for `POST /api/v1/shares/ingest` (0-byte share ingestion, `FR-02`).
#[derive(Debug, Deserialize)]
pub struct ShareIngestRequest {
    pub account_id: Uuid,
    pub link: String,
    pub receive_code: Option<String>,
    /// Share directory the selection was made in; empty or `"0"` is the share root.
    pub cid: Option<String>,
    /// Breadcrumb label of `cid`, used as the parent folder name for recognition.
    pub dir_name: Option<String>,
    /// Selected entries inside `cid`; empty ingests everything in `cid`.
    #[serde(default)]
    pub file_ids: Vec<String>,
    /// What the files are, when known.
    #[serde(skip)]
    pub work: Option<ChosenWork>,
}

/// Response of `POST /api/v1/shares/ingest`.
#[derive(Debug, Serialize)]
pub struct ShareIngestResponse {
    pub task: MediaScanTaskStatus,
    /// The share has an end date and was saved into the drive instead (plugin setting).
    pub saved: bool,
}

/// What an ingest request turned into.
pub(crate) struct ShareIngestOutcome {
    pub job: OutboxJobRecord,
    pub saved: bool,
}

/// `POST /api/v1/shares/ingest` indexes a share into the library without saving it into the drive.
///
/// Recognition, scraping and `.strm` projection run as an outbox job; playback later resolves
/// share direct links on demand.
pub async fn ingest_share(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<ShareIngestRequest>,
) -> Result<ApiSuccess<ShareIngestResponse>, ApiError> {
    let outcome = start_share_ingest(&state, req, &request_id).await?;
    Ok(ApiSuccess::ok(
        ShareIngestResponse {
            task: outbox_job_to_media_task(&outcome.job),
            saved: outcome.saved,
        },
        request_id,
    ))
}

/// Ids of every entry directly under the root of a share.
pub(crate) async fn share_root_ids(
    state: &AppState,
    account_id: Uuid,
    link: &str,
    receive_code: Option<&str>,
) -> Result<Vec<String>, StorageError> {
    let fs = state.p115_fs();
    let mut ids = Vec::new();
    for page in 1..=ENTRY_MAX_PAGES {
        let listed = fs
            .share_list(account_id, link, receive_code, None, page, ENTRY_PAGE_SIZE)
            .await?;
        let done = listed.entries.len() < ENTRY_PAGE_SIZE as usize;
        ids.extend(listed.entries.into_iter().map(|e| e.id));
        if done || ids.len() as u64 >= listed.total {
            break;
        }
    }
    Ok(ids)
}

/// Saves what an ingest request selected into the pending folder and organizes it there.
async fn save_instead_of_ingest(
    state: &AppState,
    req: ShareIngestRequest,
    request_id: &str,
) -> Result<OutboxJobRecord, ApiError> {
    let (account_id, pending_cid) = pending_target(state)
        .await
        .map_err(|err| ApiError::bad_request("NO_PENDING_DIR", err, request_id))?;
    let dir = req
        .cid
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty() && *c != "0");
    let file_ids = match dir {
        _ if !req.file_ids.is_empty() => req.file_ids,
        // The folder itself, so the files keep the name they are recognized by.
        Some(dir) => vec![dir.to_owned()],
        None => share_root_ids(state, account_id, &req.link, req.receive_code.as_deref())
            .await
            .map_err(|err| ApiError::from_storage(&err, request_id))?,
    };
    let receive = ShareReceiveRequest {
        account_id,
        link: req.link,
        receive_code: req.receive_code,
        file_ids,
        target_cid: pending_cid,
        organize_after: true,
        work: req.work,
    };
    let (_, job) = start_share_receive(state, receive, request_id).await?;
    job.ok_or_else(|| ApiError::internal(request_id))
}

/// Checks the share and queues its 0-byte ingestion (shared by the API and the Telegram bot).
/// With the plugin's setting on, a share that has an end date is saved into the drive instead.
pub(crate) async fn start_share_ingest(
    state: &AppState,
    req: ShareIngestRequest,
    request_id: &str,
) -> Result<ShareIngestOutcome, ApiError> {
    let settings = share_direct_settings(state)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    if !settings.enabled {
        return Err(ApiError::conflict(
            "PLUGIN_DISABLED",
            "「分享直连」插件已关闭，请先在插件中心开启",
            request_id,
        ));
    }

    let (share_code, receive_code) = resolve_share_identity(&req.link, req.receive_code.as_deref())
        .map_err(|err| ApiError::from_storage(&err, request_id))?;

    let status = state
        .storage_pool
        .share_check(req.account_id, &share_code, receive_code.as_deref())
        .await
        .map_err(|err| ApiError::from_storage(&err, request_id))?;
    let ShareStatus::Alive { title, expiry } = status else {
        return Err(ApiError::bad_request(
            "SHARE_UNAVAILABLE",
            "分享已失效、已取消或访问码不正确",
            request_id,
        ));
    };
    if settings.save_expiring && matches!(expiry, ShareExpiry::At(_)) {
        let job = save_instead_of_ingest(state, req, request_id).await?;
        return Ok(ShareIngestOutcome { job, saved: true });
    }
    ShareRepo::record_check(
        state.db.pool(),
        req.account_id,
        &share_code,
        &alive_result(title, expiry),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, request_id))?;

    let scan = OrganizeScanRequest {
        source_mode: ScanSourceMode::P115Share,
        action_mode: OrganizeActionMode::Organize,
        library_id: None,
        account_id: Some(req.account_id),
        remote_cid: None,
        local_dir: None,
        max_items: DEFAULT_SCAN_MAX_ITEMS,
        run_probe: None,
        share: Some(ShareScanSource {
            share_code,
            receive_code,
            cid: req
                .cid
                .map(|c| c.trim().to_owned())
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "0".to_owned()),
            dir_name: req.dir_name.filter(|n| !n.trim().is_empty()),
            file_ids: req.file_ids,
        }),
        work: req.work,
    };
    let job = enqueue_scan_job(state, scan, 0, request_id).await?;
    Ok(ShareIngestOutcome { job, saved: false })
}

/// Query of `GET /api/v1/shares/ingested`; without `page` every share comes back as an array.
#[derive(Debug, Deserialize)]
pub struct IngestedSharesQuery {
    pub page: Option<i64>,
    #[serde(default = "default_record_page_size")]
    pub page_size: i64,
}

/// One page of ingested shares with the counts across all of them.
#[derive(Debug, Serialize)]
pub struct IngestedSharesPage {
    pub items: Vec<ShareLinkRow>,
    pub total: i64,
    pub expired: i64,
    pub page: i64,
    pub page_size: i64,
}

/// Body of `GET /api/v1/shares/ingested`: a page when one was asked for, else the whole list.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum IngestedShares {
    Page(IngestedSharesPage),
    All(Vec<ShareLinkRow>),
}

/// `GET /api/v1/shares/ingested` lists the shares already indexed, expired ones first, with
/// what the patrol last found.
pub async fn list_ingested_shares(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Query(q): Query<IngestedSharesQuery>,
) -> Result<ApiSuccess<IngestedShares>, ApiError> {
    let pool = state.db.pool();
    let db_err = |err| ApiError::from_db(&err, &request_id);
    let Some(page) = q.page else {
        let rows = ShareRepo::list(pool).await.map_err(db_err)?;
        return Ok(ApiSuccess::ok(IngestedShares::All(rows), request_id));
    };
    let (page, page_size, offset) = PageQuery {
        page,
        page_size: q.page_size,
    }
    .resolve();
    let (items, (total, expired)) = tokio::try_join!(
        ShareRepo::list_page(pool, offset, page_size),
        ShareRepo::counts(pool),
    )
    .map_err(db_err)?;
    Ok(ApiSuccess::ok(
        IngestedShares::Page(IngestedSharesPage {
            items,
            total,
            expired,
            page,
            page_size,
        }),
        request_id,
    ))
}

/// `POST /api/v1/shares/validate` queues a patrol over every ingested share.
pub async fn validate_shares(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    let job = enqueue_patrol(&state)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(job, request_id))
}

/// Request body for `POST /api/v1/shares/check`.
#[derive(Debug, Deserialize)]
pub struct ShareCheckRequest {
    pub account_id: Uuid,
    pub share_code: String,
}

/// `POST /api/v1/shares/check` checks one share now and returns its refreshed row.
pub async fn check_one_share(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<ShareCheckRequest>,
) -> Result<ApiSuccess<ShareLinkRow>, ApiError> {
    let find = || ShareRepo::get(state.db.pool(), req.account_id, &req.share_code);
    let share = find()
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("没有找到这个分享", &request_id))?;
    let checked = check_share(
        &state,
        share.account_id,
        &share.share_code,
        share.receive_code.as_deref(),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    if checked.is_none() {
        return Err(ApiError::conflict(
            "SHARE_CHECK_UNAVAILABLE",
            "暂时无法检查：115 账号未登录、风控或网络异常",
            &request_id,
        ));
    }
    let row = find()
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("没有找到这个分享", &request_id))?;
    Ok(ApiSuccess::ok(row, request_id))
}

/// Request body for `POST /api/v1/shares/purge`; no shares means every expired one.
#[derive(Debug, Default, Deserialize)]
pub struct SharePurgeRequest {
    #[serde(default)]
    pub shares: Vec<ShareKey>,
}

/// `POST /api/v1/shares/purge` queues the removal of expired shares from the library.
pub async fn purge_expired_shares(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<SharePurgeRequest>,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    let expired = ShareRepo::list_expired(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let shares: Vec<ShareKey> = if req.shares.is_empty() {
        expired
    } else {
        req.shares
            .into_iter()
            .filter(|s| expired.contains(s))
            .collect()
    };
    if shares.is_empty() {
        return Err(ApiError::bad_request(
            "NO_EXPIRED_SHARES",
            "没有需要清理的失效分享",
            &request_id,
        ));
    }
    let job = enqueue_purge(&state, shares)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(job, request_id))
}

/// Request body for `POST /api/v1/shares/convert`.
#[derive(Debug, Deserialize)]
pub struct ShareConvertRequest {
    pub shares: Vec<ShareKey>,
}

/// `POST /api/v1/shares/convert` queues saving the selected shares' library files into the
/// drive.
pub async fn convert_shares(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(req): Json<ShareConvertRequest>,
) -> Result<ApiSuccess<OutboxJobRecord>, ApiError> {
    let expired = ShareRepo::list_expired(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let shares: Vec<ShareKey> = req
        .shares
        .into_iter()
        .filter(|s| !expired.contains(s))
        .collect();
    if shares.is_empty() {
        return Err(ApiError::bad_request(
            "NO_VALID_SHARES",
            "没有可以转存的有效分享",
            &request_id,
        ));
    }
    let job = enqueue_convert(&state, shares, None)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(job, request_id))
}
