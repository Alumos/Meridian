//! Generic 115 remote-signed rapid upload (`p115.rapid`) for search plugins.
//!
//! A search plugin whose `resolve` action returns a JSON object with `"kind": "p115_rapid"`
//! hands Meridian a list of `(file_name, sha1, size_bytes, optional pre_sha1, token)` entries
//! instead of a magnet or share link. Meridian executes `upload_init` with its own 115 account
//! (credentials never leave the host) and calls optional plugin hooks:
//! - `rapid_prepare`: pre-flight authorization / lease before calling 115.
//! - `rapid_sign`: answers a 115 secondary range challenge (`sign_key` / `sign_check`).
//! - `rapid_report`: best-effort completion callback (`success` / `failed`).

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use meridian_db::{
    AcquisitionRepo, EnqueueOutboxParams, OutboxJobRecord, OutboxRepo, PluginInstanceRecord,
};
use meridian_media::{
    DEFAULT_SCAN_MAX_ITEMS, OrganizeActionMode, OrganizeScanRequest, ScanSourceMode, TaskProgress,
};
use meridian_plugin_host::{InvocationBudget, PluginHostError};
use meridian_plugin_sdk::PluginCapability;
use p115_client::{FsNode, P115Client, UploadInitOutcome, UploadInitRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use uuid::Uuid;

use crate::outbox_worker::{TOPIC_P115_RAPID, enqueue};
use crate::playback_pool::is_upstream_denial;
use crate::state::AppState;

const MAX_FILES: usize = 500;
const MAX_FOLDER_CHARS: usize = 160;
const MAX_FILE_NAME_CHARS: usize = 200;
const RETRY_WINDOW: Duration = Duration::from_secs(45);
const RETRY_DELAY: Duration = Duration::from_secs(5);
const CANCEL_TICK: Duration = Duration::from_millis(500);
const LIST_PAGE: u32 = 1000;
const ORGANIZE_DELAY_SECS: i32 = 10;

/// One file in a plugin-supplied rapid-upload plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RapidTransferFile {
    pub file_name: String,
    pub sha1: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_number: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<u32>,
    #[serde(default)]
    pub token: Value,
}

/// Generic rapid-upload plan returned by a search plugin's `resolve` action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RapidTransferPlan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_name: Option<String>,
    #[serde(default)]
    pub atomic: bool,
    pub files: Vec<RapidTransferFile>,
}

impl RapidTransferPlan {
    /// Returns a subset plan containing only the requested SHA-1 entries (case-insensitive).
    pub fn filter_selected(&self, selected_sha1s: &[String]) -> Result<Self, String> {
        let wanted: HashSet<String> = selected_sha1s
            .iter()
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty())
            .collect();
        if wanted.is_empty() {
            return Err("请至少选择一个要秒传的文件".to_owned());
        }
        let available: HashSet<String> = self
            .files
            .iter()
            .map(|f| f.sha1.trim().to_ascii_uppercase())
            .collect();
        if wanted.iter().any(|sha| !available.contains(sha)) {
            return Err("所选文件不在当前资源清单中".to_owned());
        }
        let mut seen = HashSet::new();
        let files: Vec<RapidTransferFile> = self
            .files
            .iter()
            .filter(|f| {
                let sha = f.sha1.trim().to_ascii_uppercase();
                wanted.contains(&sha) && seen.insert(sha)
            })
            .cloned()
            .collect();
        if files.is_empty() {
            return Err("请至少选择一个要秒传的文件".to_owned());
        }
        let is_subset = files.len() < self.files.len();
        let folder_name = if is_subset && files.len() == 1 {
            None
        } else {
            self.folder_name.clone()
        };
        Ok(Self {
            folder_name,
            atomic: !is_subset && self.atomic,
            files,
        })
    }
}

/// Outbox payload for [`TOPIC_P115_RAPID`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct P115RapidJobPayload {
    pub label: String,
    pub instance_id: Uuid,
    pub account_id: Uuid,
    pub pending_cid: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acquisition_id: Option<Uuid>,
    pub plan: RapidTransferPlan,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finished: Vec<String>,
}

struct PrepContext {
    lease_id: Option<String>,
    state: Value,
}

impl PrepContext {
    fn empty() -> Self {
        Self {
            lease_id: None,
            state: Value::Null,
        }
    }
}

struct CompletedFile {
    file: RapidTransferFile,
    prep: PrepContext,
    job_id: Option<String>,
}

enum PrepareOutcome {
    Allow(PrepContext),
    Deny { message: String, stop_all: bool },
}

fn is_hex_40(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Strips path separators and control characters from a folder or file name.
fn sanitize_segment(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(['.', ' ']);
    trimmed.chars().take(max_chars).collect()
}

/// Parses a `resolve` response as a `p115_rapid` plan.
///
/// Returns `Ok(None)` when `raw` is a plain link or a JSON object with a different `kind`,
/// and `Err(...)` when it declares `"kind": "p115_rapid"` but violates the contract.
pub fn parse_rapid_plan(raw: &str) -> Result<Option<RapidTransferPlan>, String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') {
        return Ok(None);
    }
    let value: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    if value.get("kind").and_then(Value::as_str) != Some("p115_rapid") {
        return Ok(None);
    }
    let mut plan: RapidTransferPlan =
        serde_json::from_value(value).map_err(|err| format!("秒传清单格式无效：{err}"))?;
    if plan.files.is_empty() {
        return Err("秒传清单没有包含任何文件".to_owned());
    }
    if plan.files.len() > MAX_FILES {
        return Err(format!("单次秒传最多支持 {MAX_FILES} 个文件"));
    }
    plan.folder_name = plan
        .folder_name
        .as_deref()
        .map(|s| sanitize_segment(s, MAX_FOLDER_CHARS))
        .filter(|s| !s.is_empty());
    for file in &mut plan.files {
        file.file_name = sanitize_segment(&file.file_name, MAX_FILE_NAME_CHARS);
        if file.file_name.is_empty() {
            return Err("秒传清单包含无效文件名".to_owned());
        }
        let sha1 = file.sha1.trim();
        if !is_hex_40(sha1) {
            return Err(format!("文件 {} 缺少有效的 40 位 SHA-1", file.file_name));
        }
        file.sha1 = sha1.to_ascii_uppercase();
        if file.size_bytes == 0 {
            return Err(format!("文件 {} 的大小无效", file.file_name));
        }
        file.pre_sha1 = match file.pre_sha1.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(pre) if is_hex_40(pre) => Some(pre.to_ascii_uppercase()),
            Some(_) => {
                return Err(format!(
                    "文件 {} 的 pre_sha1 不是有效的 40 位哈希",
                    file.file_name
                ));
            }
        };
    }
    Ok(Some(plan))
}

/// Queues a background `p115.rapid` outbox job.
pub async fn enqueue_rapid_transfer(
    state: &AppState,
    inst: &PluginInstanceRecord,
    account_id: Uuid,
    pending_cid: u64,
    label: &str,
    acquisition_id: Option<Uuid>,
    plan: RapidTransferPlan,
) -> Result<OutboxJobRecord, String> {
    let payload = serde_json::to_value(P115RapidJobPayload {
        label: label.to_owned(),
        instance_id: inst.id,
        account_id,
        pending_cid,
        acquisition_id,
        plan,
        finished: Vec::new(),
    })
    .map_err(|err| format!("秒传任务序列化失败：{err}"))?;
    enqueue(
        state,
        EnqueueOutboxParams {
            topic: TOPIC_P115_RAPID,
            dedupe_key: None,
            payload: &payload,
            max_attempts: 1,
            delay_secs: 0,
        },
    )
    .await
    .map_err(|err| err.to_string())
}

async fn sleep_cancelable(dur: Duration, cancel: &AtomicBool) -> bool {
    let deadline = Instant::now() + dur;
    while !cancel.load(Ordering::Relaxed) {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        tokio::time::sleep(left.min(CANCEL_TICK)).await;
    }
    true
}

async fn list_dir(client: &P115Client, cid: u64) -> Result<Vec<FsNode>, String> {
    let mut nodes = Vec::new();
    loop {
        let page = client
            .fs_files(cid, nodes.len() as u64, LIST_PAGE)
            .await
            .map_err(|err| err.to_string())?;
        let done =
            page.items.is_empty() || nodes.len() as u64 + page.items.len() as u64 >= page.count;
        nodes.extend(page.items);
        if done {
            return Ok(nodes);
        }
    }
}

fn is_unknown_action(err: &PluginHostError) -> bool {
    matches!(err, PluginHostError::Plugin { code, .. } if code == "UNKNOWN_ACTION")
}

fn is_account_stop_code(code: &str) -> bool {
    matches!(
        code,
        "INSUFFICIENT_POINTS" | "UNAUTHORIZED" | "REAUTH_REQUIRED" | "NOT_CONFIGURED"
    )
}

async fn wait_retry(deadline: Instant, delay: Duration, cancel: &AtomicBool) -> Option<bool> {
    let left = deadline.checked_duration_since(Instant::now())?;
    Some(!sleep_cancelable(delay.min(left), cancel).await)
}

async fn call_prepare(
    state: &AppState,
    inst: &PluginInstanceRecord,
    file: &RapidTransferFile,
    deadline: Instant,
    cancel: &AtomicBool,
) -> PrepareOutcome {
    let req = json!({
        "file_name": file.file_name,
        "sha1": file.sha1,
        "size_bytes": file.size_bytes,
        "token": file.token,
    });
    loop {
        let (code, message, retryable, delay) = match state
            .plugin_runtime
            .handle_action_with_budget(inst, "rapid_prepare", &req, InvocationBudget::DEFAULT)
            .await
        {
            Ok((raw, _)) => {
                let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                if parsed.get("allow").and_then(Value::as_bool).unwrap_or(true) {
                    let lease_id = parsed
                        .get("lease_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    return PrepareOutcome::Allow(PrepContext {
                        lease_id,
                        state: parsed.get("state").cloned().unwrap_or(Value::Null),
                    });
                }
                let delay = parsed
                    .get("retry_after_secs")
                    .and_then(Value::as_u64)
                    .map_or(RETRY_DELAY, |s| Duration::from_secs(s.clamp(1, 15)));
                (
                    parsed
                        .get("code")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    parsed
                        .get("message")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("插件拒绝了秒传许可")
                        .to_owned(),
                    parsed
                        .get("retryable")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    delay,
                )
            }
            Err(err) if is_unknown_action(&err) => {
                return PrepareOutcome::Allow(PrepContext::empty());
            }
            Err(PluginHostError::Plugin {
                code,
                message,
                retryable,
            }) => (code, message, retryable, RETRY_DELAY),
            Err(err) => (
                String::new(),
                err.to_string(),
                matches!(err, PluginHostError::Timeout),
                RETRY_DELAY,
            ),
        };
        if retryable {
            match wait_retry(deadline, delay, cancel).await {
                Some(true) => continue,
                Some(false) => {
                    return PrepareOutcome::Deny {
                        message: "已手动停止".to_owned(),
                        stop_all: true,
                    };
                }
                None => {}
            }
        }
        return PrepareOutcome::Deny {
            stop_all: is_account_stop_code(&code),
            message,
        };
    }
}

async fn call_remote_sign(
    state: &AppState,
    inst: &PluginInstanceRecord,
    file: &RapidTransferFile,
    challenge: (&str, &str),
    prep: &PrepContext,
    cancel: &AtomicBool,
) -> Result<(String, Option<String>), String> {
    let (sign_key, sign_check) = challenge;
    let deadline = Instant::now() + RETRY_WINDOW;
    let payload = json!({
        "file_name": file.file_name,
        "sha1": file.sha1,
        "size_bytes": file.size_bytes,
        "pre_sha1": file.pre_sha1,
        "sign_key": sign_key,
        "sign_check": sign_check,
        "lease_id": prep.lease_id,
        "token": file.token,
        "state": prep.state,
    });
    loop {
        match state
            .plugin_runtime
            .handle_action_with_budget(inst, "rapid_sign", &payload, InvocationBudget::REMOTE_SIGN)
            .await
        {
            Ok((raw, _)) => {
                let parsed: Value = serde_json::from_str(&raw)
                    .map_err(|err| format!("远端签名结果格式无效：{err}"))?;
                let sign_val = parsed
                    .get("sign_val")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| is_hex_40(s))
                    .ok_or_else(|| "远端签名结果缺少有效的 40 位 sign_val".to_owned())?
                    .to_ascii_uppercase();
                let job_id = parsed
                    .get("job_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                return Ok((sign_val, job_id));
            }
            Err(err) => {
                let retryable = matches!(
                    err,
                    PluginHostError::Plugin {
                        retryable: true,
                        ..
                    } | PluginHostError::Timeout
                );
                if retryable {
                    match wait_retry(deadline, RETRY_DELAY, cancel).await {
                        Some(true) => continue,
                        Some(false) => return Err("已手动停止".to_owned()),
                        None => {}
                    }
                }
                return Err(err.to_string());
            }
        }
    }
}

async fn call_report(
    state: &AppState,
    inst: &PluginInstanceRecord,
    file: &RapidTransferFile,
    result: &str,
    prep: &PrepContext,
    job_id: Option<&str>,
    message: Option<&str>,
) {
    let payload = json!({
        "result": result,
        "file_name": file.file_name,
        "sha1": file.sha1,
        "size_bytes": file.size_bytes,
        "lease_id": prep.lease_id,
        "job_id": job_id,
        "token": file.token,
        "state": prep.state,
        "message": message,
    });
    if let Err(err) = state
        .plugin_runtime
        .handle_action_with_budget(inst, "rapid_report", &payload, InvocationBudget::DEFAULT)
        .await
        && !is_unknown_action(&err)
    {
        tracing::debug!(
            plugin = %inst.display_name,
            file = %file.file_name,
            error = %err,
            "rapid_report callback failed"
        );
    }
}

async fn finish_acquisition(
    state: &AppState,
    acquisition_id: Option<Uuid>,
    ok: bool,
    error: Option<&str>,
) {
    if let Some(id) = acquisition_id {
        let status = if ok { "done" } else { "failed" };
        if let Err(err) = AcquisitionRepo::finish(state.db.pool(), id, status, error).await {
            tracing::warn!(%id, error = %err, "failed to finish rapid acquisition record");
        }
        state.event_bus.publish_admin(
            "acquisition.updated",
            json!({ "done": usize::from(ok), "failed": usize::from(!ok) }),
        );
    }
}

/// Runs a queued `p115.rapid` job, executing 115 instant uploads with remote plugin signing.
#[allow(clippy::too_many_lines)]
pub async fn run_p115_rapid_job(
    state: &AppState,
    job: &OutboxJobRecord,
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    let mut payload: P115RapidJobPayload = serde_json::from_value(job.payload.clone())
        .map_err(|err| format!("秒传任务参数无效：{err}"))?;
    let inst = match state
        .plugin_runtime
        .load_enabled(payload.instance_id, Some(PluginCapability::Search))
        .await
    {
        Ok(inst) => inst,
        Err(err) => {
            let msg = err.to_string();
            finish_acquisition(state, payload.acquisition_id, false, Some(&msg)).await;
            return Err(msg);
        }
    };
    let client = match state
        .storage_pool
        .client_for_upload(payload.account_id)
        .await
    {
        Ok(client) => client,
        Err(err) => {
            let msg = err.to_string();
            finish_acquisition(state, payload.acquisition_id, false, Some(&msg)).await;
            return Err(msg);
        }
    };
    let auth_mode = state
        .storage_pool
        .client_auth_mode(payload.account_id)
        .await
        .map_err(|err| err.to_string())?;

    let mut created_folder: Option<u64> = None;
    let target_cid = if let Some(name) = payload.plan.folder_name.as_deref() {
        let existing = list_dir(&client, payload.pending_cid)
            .await?
            .into_iter()
            .find(|node| node.is_dir && node.name == name)
            .map(|node| node.id);
        if let Some(cid) = existing {
            cid
        } else {
            let cid = client
                .fs_mkdir(payload.pending_cid, name)
                .await
                .map_err(|err| format!("创建秒传目录失败：{err}"))?;
            created_folder = Some(cid);
            cid
        }
    } else {
        payload.pending_cid
    };

    let existing_files: HashSet<(String, String)> = list_dir(&client, target_cid)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|node| !node.is_dir)
        .filter_map(|node| {
            let sha1 = node.sha1?.trim().to_ascii_uppercase();
            Some((node.name, sha1))
        })
        .collect();

    let total = payload.plan.files.len();
    let mut succeeded: Vec<CompletedFile> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let prepare_deadline = Instant::now() + RETRY_WINDOW;

    for (done, file) in payload.plan.files.clone().into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        progress.send_replace(TaskProgress {
            done,
            total,
            current: Some(format!("{} · 准备秒传", file.file_name)),
        });
        let file_key = format!("{}:{}", file.sha1, file.file_name);
        if payload.finished.iter().any(|k| k == &file_key)
            || existing_files.contains(&(file.file_name.clone(), file.sha1.clone()))
        {
            succeeded.push(CompletedFile {
                file,
                prep: PrepContext::empty(),
                job_id: None,
            });
            continue;
        }

        let prep = match call_prepare(state, &inst, &file, prepare_deadline, cancel).await {
            PrepareOutcome::Allow(prep) => prep,
            PrepareOutcome::Deny { message, stop_all } => {
                failed.push(format!("{}：{message}", file.file_name));
                if payload.plan.atomic || stop_all {
                    break;
                }
                continue;
            }
        };

        if auth_mode == "openapi" && file.pre_sha1.is_none() {
            let msg =
                "当前 115 OpenAPI 账号秒传需要文件前 128 KiB 哈希（pre_sha1），该资源未提供，请改用 Cookie 账号"
                    .to_owned();
            failed.push(format!("{}：{msg}", file.file_name));
            call_report(state, &inst, &file, "failed", &prep, None, Some(&msg)).await;
            break;
        }

        let mut req = UploadInitRequest {
            file_name: file.file_name.clone(),
            file_size: file.size_bytes,
            target_cid,
            file_sha1: file.sha1.clone(),
            pre_sha1: file.pre_sha1.clone().unwrap_or_default(),
            sign_key: None,
            sign_val: None,
            pick_code: None,
        };
        let mut sign_job_id: Option<String> = None;
        let mut challenges = 0_u8;
        let upload_res: Result<(), (String, bool)> = loop {
            match client.upload_init(&req).await {
                Ok(UploadInitOutcome::InstantSuccess { .. }) => break Ok(()),
                Ok(UploadInitOutcome::RangeChallenge { .. }) if challenges >= 2 => {
                    break Err(("115 秒传二次校验未通过".to_owned(), false));
                }
                Ok(UploadInitOutcome::RangeChallenge {
                    sign_key,
                    start,
                    end_inclusive,
                }) => {
                    challenges += 1;
                    progress.send_replace(TaskProgress {
                        done,
                        total,
                        current: Some(format!("{} · 获取远端校验签名", file.file_name)),
                    });
                    let sign_check = format!("{start}-{end_inclusive}");
                    match call_remote_sign(
                        state,
                        &inst,
                        &file,
                        (&sign_key, &sign_check),
                        &prep,
                        cancel,
                    )
                    .await
                    {
                        Ok((sign_val, job_id)) => {
                            sign_job_id = job_id;
                            req.sign_key = Some(sign_key);
                            req.sign_val = Some(sign_val);
                        }
                        Err(err) => break Err((err, false)),
                    }
                }
                Ok(UploadInitOutcome::OssUpload(_)) => {
                    break Err(("115 云端未命中该文件，无法秒传".to_owned(), false));
                }
                Err(err) => {
                    let denied =
                        is_upstream_denial(&meridian_storage::StorageError::P115(err.clone()));
                    break Err((err.to_string(), denied));
                }
            }
        };

        match upload_res {
            Ok(()) => {
                payload.finished.push(file_key);
                if let Ok(saved) = serde_json::to_value(&payload)
                    && let Err(err) = OutboxRepo::set_payload(state.db.pool(), job.id, &saved).await
                {
                    tracing::warn!(error = %err, "failed to checkpoint finished rapid file");
                }
                if !payload.plan.atomic {
                    call_report(
                        state,
                        &inst,
                        &file,
                        "success",
                        &prep,
                        sign_job_id.as_deref(),
                        None,
                    )
                    .await;
                }
                succeeded.push(CompletedFile {
                    file,
                    prep,
                    job_id: sign_job_id,
                });
            }
            Err((err, upstream_denied)) => {
                failed.push(format!("{}：{err}", file.file_name));
                call_report(
                    state,
                    &inst,
                    &file,
                    "failed",
                    &prep,
                    sign_job_id.as_deref(),
                    Some(&err),
                )
                .await;
                if payload.plan.atomic {
                    break;
                }
                if upstream_denied {
                    failed.push("上游触发风控或鉴权拒绝，已停止剩余文件秒传".to_owned());
                    break;
                }
            }
        }
    }

    let cancelled = cancel.load(Ordering::Relaxed);
    if payload.plan.atomic && (!failed.is_empty() || cancelled) {
        if let Some(cid) = created_folder
            && let Err(err) = client.fs_delete(&[cid]).await
        {
            tracing::warn!(%cid, error = %err, "failed to remove incomplete rapid folder");
        }
        for item in &succeeded {
            call_report(
                state,
                &inst,
                &item.file,
                "failed",
                &item.prep,
                item.job_id.as_deref(),
                Some("整季秒传未全部完成，已清理临时目录"),
            )
            .await;
        }
        let reason = if cancelled {
            "已手动停止".to_owned()
        } else {
            failed.join("；")
        };
        finish_acquisition(state, payload.acquisition_id, false, Some(&reason)).await;
        progress.send_replace(TaskProgress {
            done: 0,
            total,
            current: None,
        });
        if cancelled {
            return Ok(json!({
                "total": total,
                "succeeded": 0,
                "failed": failed,
                "folder_name": payload.plan.folder_name,
            }));
        }
        return Err(reason);
    }

    if payload.plan.atomic && failed.is_empty() {
        for item in &succeeded {
            call_report(
                state,
                &inst,
                &item.file,
                "success",
                &item.prep,
                item.job_id.as_deref(),
                None,
            )
            .await;
        }
    }

    if !succeeded.is_empty() {
        let scan = OrganizeScanRequest {
            source_mode: ScanSourceMode::P115Dir,
            action_mode: OrganizeActionMode::Organize,
            library_id: None,
            account_id: Some(payload.account_id),
            remote_cid: Some(payload.pending_cid.to_string()),
            local_dir: None,
            max_items: DEFAULT_SCAN_MAX_ITEMS,
            run_probe: None,
            share: None,
            work: None,
        };
        if let Err(err) =
            crate::routes::media::enqueue_scan_job(state, scan, ORGANIZE_DELAY_SECS, "p115-rapid")
                .await
        {
            tracing::warn!(error = ?err, "failed to queue organize after rapid upload");
        }
    }

    let acq_ok = !succeeded.is_empty() && failed.is_empty();
    let acq_err = (!failed.is_empty()).then(|| failed.join("；"));
    finish_acquisition(state, payload.acquisition_id, acq_ok, acq_err.as_deref()).await;

    progress.send_replace(TaskProgress {
        done: total,
        total,
        current: None,
    });
    if succeeded.is_empty() && !failed.is_empty() && !cancelled {
        return Err(failed.join("；"));
    }
    Ok(json!({
        "total": total,
        "succeeded": succeeded.len(),
        "failed": failed,
        "folder_name": payload.plan.folder_name,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ignores_plain_links_and_other_kinds() {
        assert_eq!(parse_rapid_plan("magnet:?xt=urn:btih:abc").unwrap(), None);
        assert_eq!(
            parse_rapid_plan("https://115cdn.com/s/sw123?password=ab12").unwrap(),
            None
        );
        assert_eq!(
            parse_rapid_plan(r#"{"kind":"other","files":[]}"#).unwrap(),
            None
        );
        assert_eq!(parse_rapid_plan("{not json").unwrap(), None);
    }

    #[test]
    fn parse_normalizes_valid_plan_and_sanitizes_names() {
        let raw = json!({
            "kind": "p115_rapid",
            "folder_name": "Show: S01 / Special?..",
            "atomic": true,
            "files": [
                {
                    "file_name": "ep/01:*.mkv",
                    "sha1": "a".repeat(40),
                    "size_bytes": 1024,
                    "pre_sha1": "b".repeat(40),
                    "token": { "id": "f1" }
                },
                {
                    "file_name": "ep02.mkv",
                    "sha1": "C".repeat(40),
                    "size_bytes": 2048,
                    "pre_sha1": ""
                }
            ]
        })
        .to_string();
        let plan = parse_rapid_plan(&raw).unwrap().expect("rapid plan");
        assert!(plan.atomic);
        assert_eq!(plan.folder_name.as_deref(), Some("Show S01 Special"));
        assert_eq!(plan.files.len(), 2);
        assert_eq!(plan.files[0].file_name, "ep 01 .mkv");
        assert_eq!(plan.files[0].sha1, "A".repeat(40));
        assert_eq!(plan.files[0].pre_sha1.as_deref(), Some(&*"B".repeat(40)));
        assert_eq!(plan.files[1].pre_sha1, None);
    }

    #[test]
    fn parse_rejects_bad_plans() {
        assert!(parse_rapid_plan(r#"{"kind":"p115_rapid","files":[]}"#).is_err());
        assert!(
            parse_rapid_plan(
                &json!({
                    "kind": "p115_rapid",
                    "files": [{ "file_name": "a.mkv", "sha1": "short", "size_bytes": 1 }]
                })
                .to_string()
            )
            .is_err()
        );
        assert!(
            parse_rapid_plan(
                &json!({
                    "kind": "p115_rapid",
                    "files": [{ "file_name": "a.mkv", "sha1": "A".repeat(40), "size_bytes": 0 }]
                })
                .to_string()
            )
            .is_err()
        );
        assert!(
            parse_rapid_plan(
                &json!({
                    "kind": "p115_rapid",
                    "files": [{ "file_name": "a.mkv", "sha1": "A".repeat(40), "size_bytes": 10, "pre_sha1": "zz" }]
                })
                .to_string()
            )
            .is_err()
        );
    }

    #[test]
    fn filter_selected_handles_single_subset_full_and_errors() {
        let sha1_a = "A".repeat(40);
        let sha1_b = "B".repeat(40);
        let sha1_c = "C".repeat(40);
        let plan = RapidTransferPlan {
            folder_name: Some("Show S01".to_owned()),
            atomic: true,
            files: vec![
                RapidTransferFile {
                    file_name: "E01.mkv".to_owned(),
                    sha1: sha1_a.clone(),
                    size_bytes: 100,
                    pre_sha1: None,
                    episode_number: Some(1),
                    points: Some(1),
                    token: json!({ "id": "1" }),
                },
                RapidTransferFile {
                    file_name: "E02.mkv".to_owned(),
                    sha1: sha1_b.clone(),
                    size_bytes: 200,
                    pre_sha1: None,
                    episode_number: Some(2),
                    points: Some(1),
                    token: json!({ "id": "2" }),
                },
                RapidTransferFile {
                    file_name: "E03.mkv".to_owned(),
                    sha1: sha1_c.clone(),
                    size_bytes: 300,
                    pre_sha1: None,
                    episode_number: Some(3),
                    points: Some(1),
                    token: json!({ "id": "3" }),
                },
            ],
        };

        let single = plan
            .filter_selected(&[sha1_b.to_ascii_lowercase()])
            .unwrap();
        assert!(!single.atomic);
        assert_eq!(single.folder_name, None);
        assert_eq!(single.files.len(), 1);
        assert_eq!(single.files[0].file_name, "E02.mkv");

        let subset = plan
            .filter_selected(&[sha1_c.clone(), sha1_a.clone()])
            .unwrap();
        assert!(!subset.atomic);
        assert_eq!(subset.folder_name.as_deref(), Some("Show S01"));
        assert_eq!(
            subset
                .files
                .iter()
                .map(|f| f.file_name.as_str())
                .collect::<Vec<_>>(),
            vec!["E01.mkv", "E03.mkv"]
        );

        let full = plan.filter_selected(&[sha1_a, sha1_b, sha1_c]).unwrap();
        assert!(full.atomic);
        assert_eq!(full.folder_name.as_deref(), Some("Show S01"));
        assert_eq!(full.files.len(), 3);

        assert!(plan.filter_selected(&[]).is_err());
        assert!(plan.filter_selected(&["  ".to_owned()]).is_err());
        assert!(plan.filter_selected(&["D".repeat(40)]).is_err());
    }
}
