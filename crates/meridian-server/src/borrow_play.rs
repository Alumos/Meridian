//! Playing a file from an account that does not hold it (shared library, `FR-02`).
//!
//! A 115 link only serves the account that owns the file. To let a user's own account play a
//! file stored on another account, Meridian instant-uploads ("秒传") a temporary copy by SHA-1
//! into a folder of that account. No bytes move, but 115 asks for the hash of a random range,
//! which an account holding the file answers by reading that range through its direct link.
//! Copies nobody has used for an hour are deleted by [`spawn_borrow_sweeper`].

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use axum::http::{StatusCode, header};
use meridian_db::{BorrowRepo, BorrowedCopy, PlayableFileInfo};
use meridian_storage::StorageError;
use p115_client::{DirectUrl, FsNode, P115Client, UploadInitOutcome, UploadInitRequest};
use p115_core::P115Error;
use time::OffsetDateTime;
use tokio::sync::watch;
use uuid::Uuid;

use crate::playback_pool::is_upstream_denial;
use crate::state::AppState;

/// Folder in the root of the borrowing account.
pub const BORROW_DIR_NAME: &str = "Meridian 临时播放";
/// How long an unused copy is kept, so replays and reconnects need no new instant upload.
const KEEP_AFTER_USE: Duration = Duration::from_hours(1);
const SWEEP_EVERY: Duration = Duration::from_mins(10);
/// Every this many sweeps, folders are listed even without expired copies, to catch leftovers.
const FULL_SWEEP_EVERY: u32 = 6;
/// Files this young are left alone by the sweep: their record may not be saved yet.
const FRESH_GRACE_SECS: i64 = 15 * 60;
/// `OpenAPI` instant uploads also want the hash of the first 128 KiB.
const PRE_HASH_LEN: u64 = 128 * 1024;
const RANGE_UA: &str = "Meridian/1.0";
const PAGE: u32 = 1000;

type CopyLocks = HashMap<(Uuid, String), Arc<tokio::sync::Mutex<()>>>;

static LOCKS: LazyLock<Mutex<CopyLocks>> = LazyLock::new(Mutex::default);

fn lock_for(account_id: Uuid, sha1: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    Arc::clone(locks.entry((account_id, sha1.to_owned())).or_default())
}

fn fail(message: impl Into<String>) -> StorageError {
    StorageError::P115(P115Error::ApiError {
        code: -1,
        message: message.into(),
    })
}

/// The uppercase SHA-1 `file` can be instant-uploaded by, when it has one and a size.
#[must_use]
pub fn borrowable_sha1(file: &PlayableFileInfo) -> Option<String> {
    let sha1 = file.sha1.as_deref()?.trim();
    (file.size_bytes > 0 && sha1.len() == 40 && sha1.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| sha1.to_ascii_uppercase())
}

/// A direct link to `account_id`'s copy of `file`, instant-uploading the copy when needed.
///
/// `signers` are `(account, pickcode)` pairs that hold the file, best first.
pub async fn resolve(
    state: &AppState,
    account_id: Uuid,
    file: &PlayableFileInfo,
    sha1: &str,
    signers: &[(Uuid, String)],
    user_agent: &str,
) -> Result<DirectUrl, StorageError> {
    let (pickcode, reused) =
        borrowed_pickcode(state, account_id, file, sha1, signers, false).await?;
    match state
        .storage_pool
        .resolve_direct_url(account_id, &pickcode, user_agent)
        .await
    {
        // A copy recorded earlier may have been deleted on 115 since.
        Err(err) if reused && !is_upstream_denial(&err) => {
            tracing::info!(%account_id, error = %err, "borrowed copy unusable, uploading it again");
            let (pickcode, _) =
                borrowed_pickcode(state, account_id, file, sha1, signers, true).await?;
            state
                .storage_pool
                .resolve_direct_url(account_id, &pickcode, user_agent)
                .await
        }
        other => other,
    }
}

/// Returns the pickcode and whether it is an earlier copy.
async fn borrowed_pickcode(
    state: &AppState,
    account_id: Uuid,
    file: &PlayableFileInfo,
    sha1: &str,
    signers: &[(Uuid, String)],
    replace: bool,
) -> Result<(String, bool), StorageError> {
    let lock = lock_for(account_id, sha1);
    let _guard = lock.lock().await;
    let pool = state.db.pool();
    if replace {
        BorrowRepo::forget(pool, account_id, &[sha1.to_owned()]).await?;
    } else if let Some(pickcode) =
        BorrowRepo::take(pool, account_id, sha1, file.media_file_id).await?
    {
        return Ok((pickcode, true));
    }
    if signers.is_empty() {
        return Err(fail("没有持有这部影片的 115 账号可以协助秒传"));
    }

    let started = std::time::Instant::now();
    let client = state.storage_pool.client_for_upload(account_id).await?;
    let dir = borrow_dir(state, &client, account_id, false).await?;
    let size = u64::try_from(file.size_bytes).unwrap_or(0);
    let pre_sha1 = if state.storage_pool.client_auth_mode(account_id).await? == "openapi" {
        range_sha1(state, signers, 0, PRE_HASH_LEN.min(size) - 1).await?
    } else {
        String::new()
    };
    let mut req = UploadInitRequest {
        file_name: copy_name(file, sha1),
        file_size: size,
        target_cid: dir,
        file_sha1: sha1.to_owned(),
        pre_sha1,
        sign_key: None,
        sign_val: None,
        pick_code: None,
    };
    // The signer's link is fetched while 115 answers, so the range check does not wait for it.
    let (first_signer, first_pickcode) = &signers[0];
    let (mut outcome, _) = tokio::join!(
        client.upload_init(&req),
        state
            .storage_pool
            .resolve_direct_url(*first_signer, first_pickcode, RANGE_UA),
    );
    // The remembered folder is not checked up front; a refusal may mean it is gone.
    if matches!(outcome, Err(P115Error::ApiError { code, .. }) if code != 1) {
        req.target_cid = borrow_dir(state, &client, account_id, true).await?;
        outcome = client.upload_init(&req).await;
    }
    let mut challenged = false;
    loop {
        match outcome? {
            UploadInitOutcome::InstantSuccess { pickcode, .. } => {
                let pickcode = match pickcode {
                    Some(pickcode) => pickcode,
                    None => list_dir(&client, req.target_cid)
                        .await?
                        .into_iter()
                        .find(|node| {
                            node.sha1
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(sha1))
                        })
                        .and_then(|node| node.pickcode)
                        .ok_or_else(|| fail("秒传完成，但临时目录里找不到这个文件"))?,
                };
                BorrowRepo::save(pool, account_id, sha1, &pickcode, file.media_file_id).await?;
                tracing::info!(
                    %account_id,
                    file_id = %file.media_file_id,
                    elapsed_ms = started.elapsed().as_millis(),
                    "borrowed a copy by instant upload"
                );
                return Ok((pickcode, false));
            }
            UploadInitOutcome::RangeChallenge { .. } if challenged => break,
            UploadInitOutcome::RangeChallenge {
                sign_key,
                start,
                end_inclusive,
            } => {
                challenged = true;
                req.sign_val = Some(range_sha1(state, signers, start, end_inclusive).await?);
                req.sign_key = Some(sign_key);
                outcome = client.upload_init(&req).await;
            }
            UploadInitOutcome::OssUpload(_) => return Err(fail("115 上没有这个文件可供秒传")),
        }
    }
    Err(fail("115 秒传校验没有通过"))
}

fn copy_name(file: &PlayableFileInfo, sha1: &str) -> String {
    file.remote_name
        .as_deref()
        .or_else(|| file.local_or_strm_path.rsplit('/').next())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map_or_else(|| sha1.to_owned(), str::to_owned)
}

/// The temporary folder of `account_id`, found or created in its root. A remembered folder is
/// asked about only with `verify`.
async fn borrow_dir(
    state: &AppState,
    client: &P115Client,
    account_id: Uuid,
    verify: bool,
) -> Result<u64, StorageError> {
    let pool = state.db.pool();
    if let Some(cid) = BorrowRepo::dir(pool, account_id).await? {
        if !verify {
            return Ok(cid);
        }
        match client.fs_file(cid).await {
            Ok(node) if node.is_dir => return Ok(cid),
            Ok(_) | Err(P115Error::ApiError { .. }) => {
                BorrowRepo::drop_dir(pool, account_id).await?;
            }
            Err(err) => return Err(err.into()),
        }
    }
    let existing = list_dir(client, 0)
        .await?
        .into_iter()
        .find(|node| node.is_dir && node.name == BORROW_DIR_NAME)
        .map(|node| node.id);
    let cid = match existing {
        Some(cid) => cid,
        None => client.fs_mkdir(0, BORROW_DIR_NAME).await?,
    };
    BorrowRepo::set_dir(pool, account_id, cid).await?;
    Ok(cid)
}

async fn list_dir(client: &P115Client, cid: u64) -> Result<Vec<FsNode>, P115Error> {
    let mut nodes = Vec::new();
    loop {
        let page = client.fs_files(cid, nodes.len() as u64, PAGE).await?;
        let done =
            page.items.is_empty() || nodes.len() as u64 + page.items.len() as u64 >= page.count;
        nodes.extend(page.items);
        if done {
            return Ok(nodes);
        }
    }
}

/// Uppercase SHA-1 of bytes `start..=end` of the file, read through the first signer that works.
async fn range_sha1(
    state: &AppState,
    signers: &[(Uuid, String)],
    start: u64,
    end: u64,
) -> Result<String, StorageError> {
    let http =
        meridian_core::outbound::shared_default_client().map_err(|_| fail("无法创建网络客户端"))?;
    for (account_id, pickcode) in signers {
        let link = match state
            .storage_pool
            .resolve_direct_url(*account_id, pickcode, RANGE_UA)
            .await
        {
            Ok(link) => link,
            Err(err) => {
                tracing::warn!(%account_id, error = %err, "borrow: signer cannot get a link");
                continue;
            }
        };
        match read_range(&http, &link, start, end).await {
            Ok(bytes) => return Ok(p115_cipher::sha1_hex_upper(&bytes)),
            Err(reason) => {
                tracing::warn!(%account_id, %reason, "borrow: signer cannot read the file");
            }
        }
    }
    Err(fail(
        "持有这部影片的 115 账号暂时无法读取文件（可能已停用、失效或在风控冷却），小号无法完成秒传",
    ))
}

async fn read_range(
    http: &reqwest::Client,
    link: &DirectUrl,
    start: u64,
    end: u64,
) -> Result<Vec<u8>, String> {
    let response = http
        .get(&link.url)
        .timeout(Duration::from_secs(30))
        .header(header::USER_AGENT, &link.user_agent)
        .header(header::RANGE, format!("bytes={start}-{end}"))
        .send()
        .await
        // Causes only: the outer message carries the signed link.
        .map_err(|err| {
            std::error::Error::source(&err)
                .map_or_else(|| "request failed".to_owned(), ToString::to_string)
        })?;
    if response.status() != StatusCode::PARTIAL_CONTENT {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| "body read failed".to_owned())?;
    if bytes.len() as u64 != end - start + 1 {
        return Err(format!("got {} bytes", bytes.len()));
    }
    Ok(bytes.to_vec())
}

/// Deletes temporary copies nobody plays and nobody used for [`KEEP_AFTER_USE`].
pub fn spawn_borrow_sweeper(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        let mut round: u32 = 0;
        loop {
            tokio::select! {
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
                () = tokio::time::sleep(SWEEP_EVERY) => {}
            }
            round = round.wrapping_add(1);
            if let Err(err) = sweep(&state, round.is_multiple_of(FULL_SWEEP_EVERY)).await {
                tracing::warn!(error = %err, "borrow sweep failed");
            }
        }
    });
}

async fn sweep(state: &AppState, full: bool) -> Result<(), StorageError> {
    let pool = state.db.pool();
    let telemetry = state.storage_pool.telemetry();
    let cutoff = OffsetDateTime::now_utc() - KEEP_AFTER_USE;
    for (account_id, cid) in BorrowRepo::dirs(pool).await? {
        let copies = BorrowRepo::list(pool, account_id).await?;
        let in_use = |copy: &BorrowedCopy| {
            copy.last_used_at > cutoff
                || copy
                    .media_file_id
                    .is_some_and(|id| telemetry.is_streaming(id))
        };
        if !full && copies.iter().all(in_use) {
            continue;
        }
        let keep: HashSet<String> = copies
            .iter()
            .filter(|copy| in_use(copy))
            .map(|copy| copy.pickcode.clone())
            .collect();
        if let Err(err) = sweep_account(state, account_id, cid, &copies, &keep).await {
            tracing::info!(%account_id, error = %err, "borrow sweep skipped an account");
        }
    }
    Ok(())
}

async fn sweep_account(
    state: &AppState,
    account_id: Uuid,
    cid: u64,
    copies: &[BorrowedCopy],
    keep: &HashSet<String>,
) -> Result<(), StorageError> {
    let pool = state.db.pool();
    let client = state.storage_pool.client_for_upload(account_id).await?;
    let nodes = match list_dir(&client, cid).await {
        Ok(nodes) => nodes,
        Err(P115Error::ApiError { .. }) => {
            // The folder is gone; leftovers in a folder found again later go on a full sweep.
            BorrowRepo::drop_dir(pool, account_id).await?;
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    };
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let expired: Vec<u64> = nodes
        .iter()
        .filter(|node| !node.is_dir)
        .filter(|node| !node.pickcode.as_ref().is_some_and(|pc| keep.contains(pc)))
        .filter(|node| node.mtime.is_none_or(|t| now - t > FRESH_GRACE_SECS))
        .map(|node| node.id)
        .collect();
    for chunk in expired.chunks(100) {
        client.fs_delete(chunk).await?;
    }
    let present: HashSet<&str> = nodes
        .iter()
        .filter_map(|node| node.pickcode.as_deref())
        .collect();
    let gone: Vec<String> = copies
        .iter()
        .filter(|copy| !keep.contains(&copy.pickcode) || !present.contains(copy.pickcode.as_str()))
        .map(|copy| copy.sha1.clone())
        .collect();
    BorrowRepo::forget(pool, account_id, &gone).await?;
    if !expired.is_empty() {
        tracing::info!(%account_id, count = expired.len(), "deleted unused borrowed copies");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(sha1: Option<&str>, size: i64) -> PlayableFileInfo {
        PlayableFileInfo {
            media_file_id: Uuid::nil(),
            media_item_id: Uuid::nil(),
            library_id: Uuid::nil(),
            episode_id: None,
            title: String::new(),
            media_kind: "movie".to_owned(),
            local_or_strm_path: "115://dir/Movie.mkv".to_owned(),
            size_bytes: size,
            duration_ms: None,
            washing_score: 0,
            spec_tags: serde_json::Value::Null,
            probe_status: "probed".to_owned(),
            storage_account_id: None,
            pickcode: None,
            remote_id: None,
            remote_name: None,
            sha1: sha1.map(str::to_owned),
            share_code: None,
            share_receive_code: None,
            is_zero_byte_share: false,
            share_valid: true,
        }
    }

    #[test]
    fn only_files_with_a_real_sha1_and_size_are_borrowable() {
        let sha1 = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            borrowable_sha1(&file(Some(sha1), 10)).as_deref(),
            Some("0123456789ABCDEF0123456789ABCDEF01234567")
        );
        assert!(borrowable_sha1(&file(Some(sha1), 0)).is_none());
        assert!(borrowable_sha1(&file(Some("abc"), 10)).is_none());
        assert!(borrowable_sha1(&file(None, 10)).is_none());
    }

    #[test]
    fn copies_keep_the_file_name() {
        let mut f = file(None, 1);
        assert_eq!(copy_name(&f, "S"), "Movie.mkv");
        f.remote_name = Some("Remote.mkv".to_owned());
        assert_eq!(copy_name(&f, "S"), "Remote.mkv");
        f.remote_name = None;
        f.local_or_strm_path = "115://dir/".to_owned();
        assert_eq!(copy_name(&f, "S"), "S");
    }
}
