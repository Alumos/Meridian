//! Unified HTTP endpoints for browsing and managing `115` Cloud and local mounted volumes.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use meridian_db::{
    EnqueueOutboxParams, OutboxJobRecord, StorageAccountSummary, StorageAndLibraryRepo,
};
use meridian_storage::{FsEntry, FsListPage, FsSourceType, LocalRootInfo, ProtectedCidSet};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth_middleware::{AdminUser, AuthUser};
use crate::error::ApiError;
use crate::outbox_worker::{self, P115UploadJobPayload, TOPIC_P115_UPLOAD};
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;

/// Combined available file-browser sources (`local` mounted roots + bound `115` accounts).
#[derive(Debug, Serialize)]
pub struct FsSourcesResponse {
    pub local_roots: Vec<LocalRootInfo>,
    pub p115_accounts: Vec<StorageAccountSummary>,
}

/// Query parameters for `GET /api/v1/fs/list`.
#[derive(Debug, Deserialize)]
pub struct FsListQuery {
    pub source_type: FsSourceType,
    pub account_id: Option<Uuid>,
    pub path: Option<String>,
    #[serde(default = "default_page")]
    pub page: u64,
    #[serde(default = "default_page_size")]
    pub page_size: u32,
    #[serde(default)]
    pub dirs_only: bool,
    pub query: Option<String>,
}

const fn default_page() -> u64 {
    1
}

const fn default_page_size() -> u32 {
    50
}

/// Request payload for `POST /api/v1/fs/mkdir`.
#[derive(Debug, Deserialize)]
pub struct FsMkdirRequest {
    pub source_type: FsSourceType,
    pub account_id: Option<Uuid>,
    pub parent_path: String,
    pub name: String,
}

/// Request payload for `POST /api/v1/fs/rename`.
#[derive(Debug, Deserialize)]
pub struct FsRenameRequest {
    pub source_type: FsSourceType,
    pub account_id: Option<Uuid>,
    pub path: String,
    pub new_name: String,
}

/// Request payload for `POST /api/v1/fs/move` and `POST /api/v1/fs/copy`.
#[derive(Debug, Deserialize)]
pub struct FsTransferRequest {
    pub source_type: FsSourceType,
    pub account_id: Option<Uuid>,
    pub paths: Vec<String>,
    pub target_dir: String,
}

/// Request payload for `POST /api/v1/fs/delete`.
#[derive(Debug, Deserialize)]
pub struct FsDeleteRequest {
    pub source_type: FsSourceType,
    pub account_id: Option<Uuid>,
    pub paths: Vec<String>,
}

/// Generic batch mutation counter returned by FS write operations.
#[derive(Debug, Serialize)]
pub struct FsMutationResponse {
    pub affected: usize,
}

/// Request payload for `POST /api/v1/fs/upload-to-115`.
#[derive(Debug, Deserialize)]
pub struct FsUploadTo115Request {
    pub account_id: Uuid,
    pub local_paths: Vec<String>,
    pub target_cid: String,
    pub target_dir_label: Option<String>,
}

/// `GET /api/v1/fs/sources` lists authorized local volume roots and bound 115 accounts.
pub async fn list_sources(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
) -> Result<ApiSuccess<FsSourcesResponse>, ApiError> {
    let local_roots = state.local_fs.list_roots();
    let p115_accounts = StorageAndLibraryRepo::list_storage_accounts(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    Ok(ApiSuccess::ok(
        FsSourcesResponse {
            local_roots,
            p115_accounts,
        },
        request_id,
    ))
}

macro_rules! dispatch_fs {
    ($state:expr, $req_id:expr, $src:expr, $acct:expr, $local:expr, |$p115:ident, $aid:ident| $cloud:expr) => {
        match $src {
            FsSourceType::Local => $local.map_err(|err| ApiError::from_storage(&err, $req_id))?,
            FsSourceType::P115 => {
                let $aid = require_p115_account_id($acct, $req_id)?;
                let $p115 = $state.p115_fs();
                $cloud
                    .await
                    .map_err(|err| ApiError::from_storage(&err, $req_id))?
            }
        }
    };
}

/// `GET /api/v1/fs/list` lists paginated entries in a 115 cloud folder or local mounted directory.
pub async fn list_entries(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _auth: AuthUser,
    Query(query): Query<FsListQuery>,
) -> Result<ApiSuccess<FsListPage>, ApiError> {
    let page = dispatch_fs!(
        state,
        &request_id,
        query.source_type,
        query.account_id,
        state.local_fs.list_dir(
            query.path.as_deref(),
            query.page,
            query.page_size,
            query.dirs_only,
            query.query.as_deref(),
        ),
        |fs, account_id| fs.list_dir(
            account_id,
            query.path.as_deref(),
            query.page,
            query.page_size,
            query.dirs_only,
            query.query.as_deref(),
        )
    );
    Ok(ApiSuccess::ok(page, request_id))
}

/// `POST /api/v1/fs/mkdir` creates a new directory in local mount or 115 cloud.
pub async fn mkdir(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<FsMkdirRequest>,
) -> Result<(StatusCode, ApiSuccess<FsEntry>), ApiError> {
    let created = dispatch_fs!(
        state,
        &request_id,
        payload.source_type,
        payload.account_id,
        state.local_fs.mkdir(&payload.parent_path, &payload.name),
        |fs, account_id| fs.mkdir(account_id, &payload.parent_path, &payload.name)
    );
    Ok((
        StatusCode::CREATED,
        ApiSuccess::created(created, request_id),
    ))
}

/// `POST /api/v1/fs/rename` renames a single file or folder.
pub async fn rename(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<FsRenameRequest>,
) -> Result<ApiSuccess<FsMutationResponse>, ApiError> {
    dispatch_fs!(
        state,
        &request_id,
        payload.source_type,
        payload.account_id,
        state.local_fs.rename(&payload.path, &payload.new_name),
        |fs, account_id| fs.rename(account_id, &payload.path, &payload.new_name)
    );
    Ok(ApiSuccess::ok(
        FsMutationResponse { affected: 1 },
        request_id,
    ))
}

/// `POST /api/v1/fs/move` moves one or more items into a target directory.
pub async fn move_items(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<FsTransferRequest>,
) -> Result<ApiSuccess<FsMutationResponse>, ApiError> {
    let affected = dispatch_fs!(
        state,
        &request_id,
        payload.source_type,
        payload.account_id,
        state
            .local_fs
            .move_items(&payload.paths, &payload.target_dir),
        |fs, account_id| fs.move_items(account_id, &payload.paths, &payload.target_dir)
    );
    Ok(ApiSuccess::ok(FsMutationResponse { affected }, request_id))
}

/// `POST /api/v1/fs/copy` copies one or more items into a target directory.
pub async fn copy_items(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<FsTransferRequest>,
) -> Result<ApiSuccess<FsMutationResponse>, ApiError> {
    let affected = dispatch_fs!(
        state,
        &request_id,
        payload.source_type,
        payload.account_id,
        state
            .local_fs
            .copy_items(&payload.paths, &payload.target_dir),
        |fs, account_id| fs.copy_items(account_id, &payload.paths, &payload.target_dir)
    );
    Ok(ApiSuccess::ok(FsMutationResponse { affected }, request_id))
}

/// `POST /api/v1/fs/delete` permanently deletes one or more items inside authorized roots.
pub async fn delete_items(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<FsDeleteRequest>,
) -> Result<ApiSuccess<FsMutationResponse>, ApiError> {
    let affected = dispatch_fs!(
        state,
        &request_id,
        payload.source_type,
        payload.account_id,
        state.local_fs.delete_items(&payload.paths),
        |fs, account_id| fs.delete_items(account_id, &payload.paths)
    );
    Ok(ApiSuccess::ok(FsMutationResponse { affected }, request_id))
}

/// `POST /api/v1/fs/upload-to-115` queues sandboxed local files for `OpenAPI` upload into 115.
pub async fn upload_to_115(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<FsUploadTo115Request>,
) -> Result<(StatusCode, ApiSuccess<OutboxJobRecord>), ApiError> {
    if payload.local_paths.is_empty() || payload.local_paths.len() > 200 {
        return Err(ApiError::bad_request(
            "INVALID_UPLOAD_BATCH",
            "每次可上传 1 到 200 个本地文件",
            &request_id,
        ));
    }
    let target_cid = payload.target_cid.trim().parse::<u64>().map_err(|_| {
        ApiError::bad_request(
            "INVALID_TARGET_CID",
            "目标 115 目录 ID 格式无效",
            &request_id,
        )
    })?;
    ProtectedCidSet::assert_writable_target(target_cid)
        .map_err(|err| ApiError::from_storage(&err, &request_id))?;
    let mut verified_paths = Vec::with_capacity(payload.local_paths.len());
    for raw in &payload.local_paths {
        let canonical = state
            .local_fs
            .ensure_file_in_sandbox(raw)
            .map_err(|err| ApiError::from_storage(&err, &request_id))?;
        verified_paths.push(canonical.to_string_lossy().into_owned());
    }
    let account = StorageAndLibraryRepo::get_storage_account(state.db.pool(), payload.account_id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .filter(|account| account.driver_type == "p115")
        .ok_or_else(|| ApiError::not_found("未找到指定的 115 存储账号", &request_id))?;
    if !account.enabled {
        return Err(ApiError::conflict(
            "STORAGE_ACCOUNT_DISABLED",
            "该 115 账号已停用",
            &request_id,
        ));
    }
    let mode = state
        .storage_pool
        .client_auth_mode(account.id)
        .await
        .map_err(|err| ApiError::from_storage(&err, &request_id))?;
    if mode != "openapi" {
        return Err(ApiError::bad_request(
            "OPENAPI_ACCOUNT_REQUIRED",
            "115 上传与秒传仅支持官方 OpenAPI 授权账号",
            &request_id,
        ));
    }
    state
        .storage_pool
        .client_for_upload(account.id)
        .await
        .map_err(|err| ApiError::from_storage(&err, &request_id))?;

    let target = payload
        .target_dir_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&payload.target_cid);
    let body = serde_json::to_value(P115UploadJobPayload {
        label: format!("上传 {} 个文件到 {target}", verified_paths.len()),
        account_id: account.id,
        local_paths: verified_paths,
        target_cid,
        target_dir_label: payload.target_dir_label,
        finished: Vec::new(),
    })
    .map_err(|_| ApiError::internal(&request_id))?;
    let job = outbox_worker::enqueue(
        &state,
        EnqueueOutboxParams {
            topic: TOPIC_P115_UPLOAD,
            dedupe_key: None,
            payload: &body,
            // A retry continues where the transfer stopped.
            max_attempts: 3,
            delay_secs: 0,
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok((StatusCode::ACCEPTED, ApiSuccess::ok(job, request_id)))
}

fn require_p115_account_id(account_id: Option<Uuid>, request_id: &str) -> Result<Uuid, ApiError> {
    account_id.ok_or_else(|| {
        ApiError::bad_request(
            "MISSING_ACCOUNT_ID",
            "操作 115 网盘目录时必须指定账号 ID",
            request_id,
        )
    })
}
