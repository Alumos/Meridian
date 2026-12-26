//! Multi-account 115 playback scheduling (`DOC-08` §6, `FR-02`).
//!
//! Every 115-backed playback goes through one path: collect the accounts able to serve the file
//! (the origin pickcode, same-`sha1` copies on other accounts, and — for 0-byte share nodes — any
//! account via the share direct link), apply hard gates, rank by the 7-factor score, then resolve
//! links best-first and fail over on errors. A user's own account that lacks the file borrows a
//! temporary instant-upload copy ([`crate::borrow_play`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::Response;
use meridian_db::{
    MediaRepo, PlayableFileInfo, PlaybackRepo, ShareCheckResult, ShareRepo, StorageAccountSummary,
    StorageAndLibraryRepo, SystemSettingsRepo, parse_share_node_file_id,
};
use meridian_media::ProbeLink;
use meridian_storage::{
    PoolCandidateStats, ShareStatus, StorageError, estimate_served_bytes, owner_affinity,
    rank_candidates,
};
use p115_core::P115Error;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::ApiError;
use crate::state::AppState;

/// Files whose playback-triggered probe is waiting or running, so repeated requests start only one.
static PLAY_PROBES: LazyLock<Mutex<HashSet<Uuid>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
/// How often a waiting probe looks whether playback has ended.
const PLAY_PROBE_POLL: Duration = Duration::from_secs(15);
/// A probe still waiting after this long is dropped; the next playback starts another.
const PLAY_PROBE_GIVE_UP: Duration = Duration::from_hours(6);

/// Probes a not-yet-probed file once nobody is playing it, with the direct link playback
/// resolved, so it costs no extra 115 link request. It must wait: 115 serves one file over two
/// connections at most, and the player needs both. A failure leaves the file as it was.
fn probe_after_playback(state: &AppState, file: &PlayableFileInfo, url: &str, user_agent: &str) {
    if file.probe_status == "probed" {
        return;
    }
    let id = file.media_file_id;
    if !PLAY_PROBES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(id)
    {
        return;
    }
    let state = state.clone();
    let (url, user_agent) = (url.to_owned(), user_agent.to_owned());
    tokio::spawn(async move {
        let started = Instant::now();
        let idle = loop {
            tokio::time::sleep(PLAY_PROBE_POLL).await;
            if !state.storage_pool.telemetry().is_streaming(id) {
                break true;
            }
            if started.elapsed() > PLAY_PROBE_GIVE_UP {
                break false;
            }
        };
        let pool = state.db.pool();
        if idle
            && let Ok(Some(record)) = MediaRepo::get_media_file(pool, id).await
            && record.probe_status != "probed"
        {
            match state
                .media_pipeline
                .probe_runner
                .probe_media_file_with_link(
                    pool,
                    &state.storage_pool,
                    &state.local_fs,
                    &record,
                    ProbeLink::Given {
                        url: &url,
                        user_agent: &user_agent,
                    },
                )
                .await
            {
                Ok(_) => tracing::info!(file_id = %id, "probed media info after playback"),
                Err(err) => {
                    tracing::debug!(file_id = %id, error = %err, "playback-time probe skipped");
                }
            }
        }
        PLAY_PROBES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
    });
}

/// `system_settings` key for pool-wide switches.
pub const POOL_SETTINGS_KEY: &str = "playback_pool";

/// Pool-wide settings.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct PoolSettings {
    /// "播放仅走小号分流池": never play from the primary account; exhaustion returns `503` (`I-10`).
    #[serde(default)]
    pub pool_only: bool,
}

/// Loads pool settings, defaulting when unset or malformed.
pub async fn load_pool_settings(state: &AppState) -> PoolSettings {
    if let Some(settings) = state.pool_settings.load_full() {
        return *settings;
    }
    let _fill = state.pool_settings_fill.lock().await;
    if let Some(settings) = state.pool_settings.load_full() {
        return *settings;
    }
    match SystemSettingsRepo::get_typed_or_default(state.db.pool(), POOL_SETTINGS_KEY).await {
        Ok(settings) => {
            state
                .pool_settings
                .store(Some(std::sync::Arc::new(settings)));
            settings
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to load playback pool settings");
            PoolSettings::default()
        }
    }
}

/// Who is asking to play, for affinity, strict binding and stream leases.
#[derive(Debug, Clone)]
pub struct PoolCaller {
    pub personal_account_id: Option<Uuid>,
    /// User policy `strict`: only the personal account may serve (no fallback).
    pub strict_personal: bool,
    /// Lease identity: the user id, or the client user agent for unsigned STRM playback.
    pub client_key: String,
}

#[derive(Debug, Clone)]
enum Source {
    Pickcode(String),
    Share {
        code: String,
        receive: Option<String>,
        file_id: u64,
    },
    /// Instant-upload a temporary copy by this SHA-1, signed by an account holding the file.
    Borrow {
        sha1: String,
    },
}

fn pool_error(detail: &str, request_id: &str) -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "playback-pool-exhausted",
        "暂无可用的 115 播放账号",
        "PLAYBACK_POOL_EXHAUSTED",
        detail.to_owned(),
        request_id,
    )
}

fn share_expired_error(request_id: &str) -> ApiError {
    ApiError::new(
        StatusCode::GONE,
        "share-expired",
        "分享已失效",
        "SHARE_EXPIRED",
        "该影片来自 115 分享直连，原分享已取消或过期，请重新入库或转存一份",
        request_id,
    )
}

/// Which account and route served a 302, for the now-playing board.
#[derive(Debug, Clone, Copy)]
pub struct PoolPick {
    pub account_id: Uuid,
    pub delivery: &'static str,
}

fn redirect_found(
    location: String,
    delivery: &'static str,
    route_tag: Option<&str>,
    pick: PoolPick,
    started: Instant,
) -> Response {
    let mut builder = Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, location)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(
            "server-timing",
            format!("pool;dur={:.1}", started.elapsed().as_secs_f64() * 1000.0),
        )
        .header("x-meridian-delivery", delivery)
        .extension(pick);
    if let Some(tag) = route_tag {
        builder = builder.header("x-meridian-playback-route", tag);
    }
    builder
        .body(Body::empty())
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// Collects account -> source options able to serve `file` (owned copies win over share links).
async fn collect_sources(
    state: &AppState,
    file: &PlayableFileInfo,
    accounts: &[StorageAccountSummary],
    blocked_uids: &HashSet<String>,
    request_id: &str,
) -> Result<BTreeMap<Uuid, Source>, ApiError> {
    let mut sources = BTreeMap::new();
    if let (Some(acct), Some(pc)) = (
        file.storage_account_id,
        file.pickcode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        sources.insert(acct, Source::Pickcode(pc.to_owned()));
    }
    if let Some(sha1) = file.sha1.as_deref() {
        for (acct, pc) in PlaybackRepo::list_sha1_copies(state.db.pool(), sha1)
            .await
            .map_err(|err| ApiError::from_db(&err, request_id))?
        {
            sources.entry(acct).or_insert(Source::Pickcode(pc));
        }
    }
    expand_same_uid_sources(&mut sources, accounts, blocked_uids);
    if file.is_zero_byte_share
        && file.share_valid
        && let (Some(code), Some(file_id)) = (
            file.share_code.as_deref(),
            file.remote_id.as_deref().and_then(parse_share_node_file_id),
        )
    {
        for acct in accounts
            .iter()
            .filter(|account| account.driver_type == "p115")
        {
            sources.entry(acct.id).or_insert_with(|| Source::Share {
                code: code.to_owned(),
                receive: file.share_receive_code.clone(),
                file_id,
            });
        }
    }
    Ok(sources)
}

fn account_uid(account: &StorageAccountSummary) -> Option<&str> {
    account
        .p115_uid
        .as_deref()
        .map(str::trim)
        .filter(|uid| !uid.is_empty())
}

fn blocked_account_uids(accounts: &[StorageAccountSummary]) -> HashSet<String> {
    accounts
        .iter()
        .filter(|account| account.driver_type == "p115" && account.guard_state == "open")
        .filter_map(account_uid)
        .map(str::to_owned)
        .collect()
}

fn candidate_stats(
    account: &StorageAccountSummary,
    guard_open: bool,
    is_personal: bool,
    live: &meridian_storage::AccountTelemetry,
    daily_used_bytes: i64,
) -> PoolCandidateStats {
    PoolCandidateStats {
        account_id: account.id,
        enabled: account.enabled,
        guard_open,
        affinity: owner_affinity(&account.account_role, is_personal),
        active_streams: live.active_streams,
        max_concurrency: u32::try_from(account.max_concurrency).unwrap_or(1),
        health_score: f64::from(account.health_score),
        bandwidth_mbps: live.bandwidth_mbps,
        latency_p95_ms: live.latency_p95_ms,
        daily_used_bytes,
        daily_limit_bytes: account.daily_traffic_limit_bytes,
        secs_since_scheduled: live.secs_since_scheduled,
    }
}

fn account_guard_open(account: &StorageAccountSummary, blocked: &HashSet<String>) -> bool {
    account.guard_state == "open" || account_uid(account).is_some_and(|uid| blocked.contains(uid))
}

fn expand_same_uid_sources(
    sources: &mut BTreeMap<Uuid, Source>,
    accounts: &[StorageAccountSummary],
    blocked: &HashSet<String>,
) {
    let mut owned = HashMap::new();
    for account in accounts
        .iter()
        .filter(|account| account.driver_type == "p115")
    {
        if let Some(uid) = account_uid(account)
            && !blocked.contains(uid)
            && let Some(Source::Pickcode(pc)) = sources.get(&account.id)
        {
            owned.entry(uid).or_insert_with(|| pc.clone());
        }
    }
    for account in accounts
        .iter()
        .filter(|account| account.driver_type == "p115")
    {
        if let Some(pc) = account_uid(account).and_then(|uid| owned.get(uid)) {
            sources
                .entry(account.id)
                .or_insert_with(|| Source::Pickcode(pc.clone()));
        }
    }
}

pub(crate) const fn is_upstream_denial(error: &StorageError) -> bool {
    matches!(
        error,
        StorageError::P115(
            P115Error::CircuitOpen { .. }
                | P115Error::RateLimited { .. }
                | P115Error::CaptchaRequired
                | P115Error::SessionExpired { .. }
                | P115Error::ApiError {
                    code: 401 | 403 | 429,
                    ..
                }
        )
    )
}

/// Whether an account may serve this caller at all (before gates and scoring).
///
/// - `strict` users with a personal account only ever use that account (no fallback);
/// - `user_alt` accounts belong to the user bound to them;
/// - pool-only mode never uses the primary account (`I-10`).
fn account_eligible(role: &str, is_personal: bool, caller: &PoolCaller, pool_only: bool) -> bool {
    if caller.strict_personal && caller.personal_account_id.is_some() {
        return is_personal;
    }
    if role == "user_alt" && !is_personal {
        return false;
    }
    !(pool_only && role == "primary")
}

/// One progress report from any player (Web Cinema, Emby sessions, legacy `PlayingItems`).
#[derive(Debug, Clone, Copy)]
pub struct PlaybackBeat {
    pub media_file_id: Uuid,
    pub position_ms: i64,
    pub size_bytes: i64,
    pub duration_ms: Option<i64>,
    pub paused: bool,
}

/// Bills each 115 account serving `client` on this file for the bytes implied by the real playback
/// time since the previous beat (average bitrate `size / duration`), then extends or, when
/// `stopped`, drops the stream lease.
pub async fn record_playback_beat(
    state: &AppState,
    client: &str,
    beat: PlaybackBeat,
    stopped: bool,
) {
    let started = crate::now_playing::note_beat(
        client,
        beat.media_file_id,
        beat.position_ms,
        beat.duration_ms,
        beat.paused,
        stopped,
    );
    if started {
        crate::playback_warm::warm_next_episode(state, client, beat.media_file_id);
    }
    let telemetry = state.storage_pool.telemetry();
    let played = telemetry.heartbeat(beat.media_file_id, client, beat.position_ms);
    if stopped {
        telemetry.release(beat.media_file_id, client);
    }
    for (account_id, ms) in played {
        let bytes = estimate_served_bytes(ms, beat.size_bytes, beat.duration_ms);
        if bytes > 0
            && let Err(err) =
                PlaybackRepo::add_account_usage(state.db.pool(), account_id, bytes, 0).await
        {
            tracing::warn!(error = %err, "failed to record playback traffic");
        }
    }
}

/// Serves a 115-backed file through the playback pool.
///
/// Returns `Ok(None)` when the file has no 115 source at all (local media).
pub async fn deliver_from_pool(
    state: &AppState,
    file: &PlayableFileInfo,
    caller: &PoolCaller,
    user_agent: &str,
    request_id: &str,
) -> Result<Option<Response>, ApiError> {
    pool_pass(state, file, caller, user_agent, request_id, Pass::Play).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    Play,
    /// `borrow`: an instant-upload copy may be made for this.
    Warm {
        borrow: bool,
    },
}

/// Runs the whole account choice for `file` ahead of playback so the link the player asks for
/// next is already cached. With `borrow`, a copy is borrowed when the user's own account lacks
/// the file; without it such a file is left alone. Opens no lease, bills nothing.
pub async fn warm_from_pool(
    state: &AppState,
    file: &PlayableFileInfo,
    caller: &PoolCaller,
    user_agent: &str,
    borrow: bool,
) -> Result<(), ApiError> {
    pool_pass(
        state,
        file,
        caller,
        user_agent,
        "warm",
        Pass::Warm { borrow },
    )
    .await
    .map(drop)
}

#[allow(clippy::too_many_lines)]
async fn pool_pass(
    state: &AppState,
    file: &PlayableFileInfo,
    caller: &PoolCaller,
    user_agent: &str,
    request_id: &str,
    pass: Pass,
) -> Result<Option<Response>, ApiError> {
    let warm = pass != Pass::Play;
    let started = Instant::now();
    let is_cloud =
        file.storage_account_id.is_some() || file.local_or_strm_path.starts_with("115://");
    if !is_cloud {
        return Ok(None);
    }

    let accounts = StorageAndLibraryRepo::list_storage_accounts(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    let blocked_uids = blocked_account_uids(&accounts);
    let (sources, usage) = tokio::join!(
        collect_sources(state, file, &accounts, &blocked_uids, request_id),
        PlaybackRepo::list_today_usage(state.db.pool()),
    );
    let mut sources = sources?;
    if let Some(personal) = caller.personal_account_id
        && !sources.contains_key(&personal)
        && sources.values().any(|s| matches!(s, Source::Pickcode(_)))
        && accounts
            .iter()
            .any(|a| a.id == personal && a.driver_type == "p115")
        && let Some(sha1) = crate::borrow_play::borrowable_sha1(file)
    {
        if pass == (Pass::Warm { borrow: false }) {
            return Ok(None);
        }
        sources.insert(personal, Source::Borrow { sha1 });
    }
    if sources.is_empty() {
        if file.is_zero_byte_share && !file.share_valid {
            return Err(share_expired_error(request_id));
        }
        if file.storage_account_id.is_none() {
            return Ok(None);
        }
        return Err(ApiError::conflict(
            "MISSING_115_PICKCODE",
            "该云盘文件缺少 115 pickcode 凭证，请在媒体库重新扫描或整理后再播放",
            request_id,
        ));
    }

    let settings = load_pool_settings(state).await;
    let usage = usage.map_err(|err| ApiError::from_db(&err, request_id))?;
    let by_id: HashMap<Uuid, _> = accounts.iter().map(|a| (a.id, a)).collect();

    let mut candidates = Vec::new();
    for acct_id in sources.keys() {
        let Some(acct) = by_id.get(acct_id) else {
            continue;
        };
        let is_personal = caller.personal_account_id == Some(acct.id);
        if !account_eligible(&acct.account_role, is_personal, caller, settings.pool_only) {
            continue;
        }
        let live = state
            .storage_pool
            .telemetry()
            .snapshot_for(acct.id, &caller.client_key);
        candidates.push(candidate_stats(
            acct,
            account_guard_open(acct, &blocked_uids),
            is_personal,
            &live,
            usage.get(&acct.id).map_or(0, |u| u.0),
        ));
    }

    if candidates.is_empty() {
        if caller.strict_personal && caller.personal_account_id.is_some() {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "playback-account-unavailable",
                "专属 115 播放账号缺片",
                "PLAYBACK_ACCOUNT_UNAVAILABLE",
                "当前账号已设置为严格仅用指定的 115 播放账号，但这部影片缺少秒传所需的校验信息，该账号无法播放，已按保护规则阻止回退主号",
                request_id,
            ));
        }
        return Err(pool_error(
            "播放分流池中没有能播放这部影片的账号（已开启仅走小号时不会使用主号）",
            request_id,
        ));
    }

    let ranked = rank_candidates(&candidates, settings.pool_only);
    if ranked.is_empty() {
        return Err(pool_error(
            "所有可用的 115 播放账号都已停用、风控冷却、并发已满或今日流量用完",
            request_id,
        ));
    }

    let mut last_err: Option<ApiError> = None;
    let mut share_attempted: Option<(Uuid, String, Option<String>)> = None;
    let mut denied_uids = HashSet::new();
    let mut hit_upstream_denial = false;
    for pick in &ranked {
        let uid = by_id
            .get(&pick.account_id)
            .and_then(|acct| account_uid(acct));
        if uid.is_some_and(|uid| denied_uids.contains(uid)) {
            continue;
        }
        let Some(source) = sources.get(&pick.account_id) else {
            continue;
        };
        let link_started = Instant::now();
        let (resolved, delivery) = match source {
            Source::Pickcode(pc) => (
                state
                    .storage_pool
                    .resolve_direct_url(pick.account_id, pc, user_agent)
                    .await,
                "p115-302",
            ),
            Source::Share {
                code,
                receive,
                file_id,
            } => {
                share_attempted.get_or_insert((pick.account_id, code.clone(), receive.clone()));
                (
                    state
                        .storage_pool
                        .resolve_share_direct_url(
                            pick.account_id,
                            code,
                            receive.as_deref(),
                            *file_id,
                            user_agent,
                        )
                        .await,
                    "p115-share-302",
                )
            }
            Source::Borrow { sha1 } => {
                let mut signers: Vec<(Uuid, String)> = sources
                    .iter()
                    .filter(|(id, _)| **id != pick.account_id)
                    .filter_map(|(id, s)| match s {
                        Source::Pickcode(pc) => Some((*id, pc.clone())),
                        _ => None,
                    })
                    .collect();
                signers.sort_by_key(|(id, _)| file.storage_account_id != Some(*id));
                (
                    crate::borrow_play::resolve(
                        state,
                        pick.account_id,
                        file,
                        sha1,
                        &signers,
                        user_agent,
                    )
                    .await,
                    "p115-borrow-302",
                )
            }
        };
        match resolved {
            Ok(url) => {
                let telemetry = state.storage_pool.telemetry();
                telemetry.record_latency(pick.account_id, link_started.elapsed());
                if warm {
                    return Ok(None);
                }
                // Only the stream count here; bytes follow real playback time via progress beats.
                if telemetry.open_lease(pick.account_id, file.media_file_id, &caller.client_key)
                    && let Err(err) =
                        PlaybackRepo::add_account_usage(state.db.pool(), pick.account_id, 0, 1)
                            .await
                {
                    tracing::warn!(error = %err, "failed to record playback usage");
                }
                probe_after_playback(state, file, &url.url, &url.user_agent);
                let tag = if pick.gate.is_some() {
                    Some("over-capacity")
                } else if caller.personal_account_id == Some(pick.account_id) {
                    Some("personal-account")
                } else if file.storage_account_id == Some(pick.account_id) {
                    None
                } else {
                    Some("pool-account")
                };
                let chosen = PoolPick {
                    account_id: pick.account_id,
                    delivery,
                };
                return Ok(Some(redirect_found(
                    url.url, delivery, tag, chosen, started,
                )));
            }
            Err(err) => {
                if is_upstream_denial(&err) {
                    hit_upstream_denial = true;
                    if let Some(uid) = uid {
                        denied_uids.insert(uid);
                    } else {
                        return Err(ApiError::from_storage(&err, request_id));
                    }
                }
                tracing::warn!(account_id = %pick.account_id, error = %err, "playback pool: link resolution failed, trying next account");
                last_err = Some(ApiError::from_storage(&err, request_id));
            }
        }
    }

    if !hit_upstream_denial
        && let Some((acct, code, receive)) = share_attempted
        && let Ok(ShareStatus::Dead {
            code: err_code,
            message,
        }) = state
            .storage_pool
            .share_check(acct, &code, receive.as_deref())
            .await
    {
        let owner = file.storage_account_id.unwrap_or(acct);
        let result = ShareCheckResult::Dead {
            error: format!("{message}（{err_code}）"),
        };
        if let Err(db_err) = ShareRepo::record_check(state.db.pool(), owner, &code, &result).await {
            tracing::warn!(error = %db_err, "failed to mark share expired");
        }
        return Err(share_expired_error(request_id));
    }
    Err(last_err.unwrap_or_else(|| pool_error("115 直链解析失败", request_id)))
}

/// Live pool status of one 115 account.
#[derive(Debug, Serialize)]
pub struct PoolAccountStatus {
    pub id: Uuid,
    pub display_name: String,
    pub account_role: String,
    pub enabled: bool,
    pub guard_state: String,
    pub health_score: f32,
    pub max_concurrency: i32,
    pub daily_traffic_limit_bytes: Option<i64>,
    pub today_bytes: i64,
    pub today_streams: i32,
    pub active_streams: u32,
    pub latency_p95_ms: Option<f64>,
    pub bandwidth_mbps: Option<f64>,
    /// Score for a caller without personal binding; `None` when a gate currently excludes it.
    pub score: Option<f64>,
    pub gate: Option<&'static str>,
}

/// Pool overview: settings plus per-account live status.
#[derive(Debug, Serialize)]
pub struct PoolOverview {
    pub settings: PoolSettings,
    pub accounts: Vec<PoolAccountStatus>,
}

/// Builds the pool overview shown on the storage page.
pub async fn pool_overview(state: &AppState) -> Result<PoolOverview, meridian_db::DbError> {
    let settings = load_pool_settings(state).await;
    let accounts = StorageAndLibraryRepo::list_storage_accounts(state.db.pool()).await?;
    let usage = PlaybackRepo::list_today_usage(state.db.pool()).await?;
    let p115: Vec<_> = accounts
        .into_iter()
        .filter(|a| a.driver_type == "p115")
        .collect();

    let candidates: Vec<PoolCandidateStats> = p115
        .iter()
        .map(|acct| {
            let live = state.storage_pool.telemetry().snapshot(acct.id);
            candidate_stats(
                acct,
                acct.guard_state == "open",
                false,
                &live,
                usage.get(&acct.id).map_or(0, |u| u.0),
            )
        })
        .collect();
    let bench_max = candidates
        .iter()
        .filter_map(|c| c.bandwidth_mbps)
        .fold(0.0_f64, f64::max);

    let accounts = p115
        .into_iter()
        .zip(candidates)
        .map(|(acct, c)| {
            let gate = meridian_storage::pool_gate(&c);
            let excluded_by_mode = settings.pool_only && acct.account_role == "primary";
            PoolAccountStatus {
                id: acct.id,
                display_name: acct.display_name,
                account_role: acct.account_role,
                enabled: acct.enabled,
                guard_state: acct.guard_state,
                health_score: acct.health_score,
                max_concurrency: acct.max_concurrency,
                daily_traffic_limit_bytes: acct.daily_traffic_limit_bytes,
                today_bytes: c.daily_used_bytes,
                today_streams: usage.get(&c.account_id).map_or(0, |u| u.1),
                active_streams: c.active_streams,
                latency_p95_ms: c.latency_p95_ms,
                bandwidth_mbps: c.bandwidth_mbps,
                score: (gate.is_none() && !excluded_by_mode)
                    .then(|| meridian_storage::pool_score(&c, bench_max)),
                gate: if excluded_by_mode {
                    Some("仅走小号时不使用主号")
                } else {
                    gate.map(meridian_storage::PoolGate::label)
                },
            }
        })
        .collect();
    Ok(PoolOverview { settings, accounts })
}

/// Bytes downloaded by a speed test.
const SPEEDTEST_BYTES: u64 = 8 * 1024 * 1024;
const SPEEDTEST_UA: &str = "Meridian-Speedtest/1.0";

/// Speed test result for one account.
#[derive(Debug, Serialize)]
pub struct SpeedtestResult {
    pub account_id: Uuid,
    pub bytes: u64,
    pub elapsed_ms: u64,
    pub mbps: f64,
    pub link_ms: u64,
}

/// Downloads the first few MiB of a sample file through `account_id` and records its throughput.
pub async fn run_speedtest(
    state: &AppState,
    account_id: Uuid,
    request_id: &str,
) -> Result<SpeedtestResult, ApiError> {
    let sample = PlaybackRepo::pick_speedtest_sample(state.db.pool(), account_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
        .ok_or_else(|| {
            ApiError::bad_request(
                "NO_SPEEDTEST_SAMPLE",
                "这个账号下还没有可用于测速的大文件（≥ 64 MB），也没有可用的分享直连影片",
                request_id,
            )
        })?;

    let link_started = Instant::now();
    let resolved = match sample {
        (Some(pickcode), _, _, _) => {
            state
                .storage_pool
                .resolve_direct_url(account_id, &pickcode, SPEEDTEST_UA)
                .await
        }
        (None, Some(code), receive, remote_id) => {
            let file_id = parse_share_node_file_id(&remote_id).ok_or_else(|| {
                ApiError::conflict("SHARE_NODE_INCOMPLETE", "测速样本缺少分享凭证", request_id)
            })?;
            state
                .storage_pool
                .resolve_share_direct_url(
                    account_id,
                    &code,
                    receive.as_deref(),
                    file_id,
                    SPEEDTEST_UA,
                )
                .await
        }
        _ => {
            return Err(ApiError::conflict(
                "NO_SPEEDTEST_SAMPLE",
                "测速样本无效",
                request_id,
            ));
        }
    }
    .map_err(|err| ApiError::from_storage(&err, request_id))?;
    let link_elapsed = link_started.elapsed();
    state
        .storage_pool
        .telemetry()
        .record_latency(account_id, link_elapsed);

    let client = meridian_core::outbound::shared_default_client()
        .map_err(|_| ApiError::internal(request_id))?;
    let started = Instant::now();
    let mut response = client
        .get(&resolved.url)
        .timeout(std::time::Duration::from_secs(30))
        .header(header::USER_AGENT, SPEEDTEST_UA)
        .header(header::RANGE, format!("bytes=0-{}", SPEEDTEST_BYTES - 1))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|err| speedtest_error(&err, request_id))?;
    let mut received = 0_u64;
    while received < SPEEDTEST_BYTES {
        match response.chunk().await {
            Ok(Some(chunk)) => received += chunk.len() as u64,
            Ok(None) => break,
            Err(err) => return Err(speedtest_error(&err, request_id)),
        }
    }
    let elapsed = started.elapsed();
    #[allow(clippy::cast_precision_loss)]
    let mbps = (received as f64 * 8.0) / elapsed.as_secs_f64().max(0.001) / 1_000_000.0;
    state
        .storage_pool
        .telemetry()
        .record_bandwidth(account_id, mbps);

    Ok(SpeedtestResult {
        account_id,
        bytes: received,
        elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        mbps,
        link_ms: u64::try_from(link_elapsed.as_millis()).unwrap_or(u64::MAX),
    })
}

fn speedtest_error(err: &reqwest::Error, request_id: &str) -> ApiError {
    // The causes only: the outer message carries the signed link.
    let error = std::error::Error::source(err).map_or_else(
        || "unknown".to_owned(),
        meridian_core::outbound::error_chain,
    );
    tracing::warn!(%error, "speedtest download failed");
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        "speedtest-failed",
        "测速失败",
        "SPEEDTEST_FAILED",
        "从 115 CDN 下载测速数据失败，请稍后再试",
        request_id,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller(personal: Option<Uuid>, strict: bool) -> PoolCaller {
        PoolCaller {
            personal_account_id: personal,
            strict_personal: strict,
            client_key: "u".to_owned(),
        }
    }

    #[test]
    fn prefer_users_may_use_any_shared_account() {
        let c = caller(Some(Uuid::from_u128(1)), false);
        assert!(account_eligible("primary", false, &c, false));
        assert!(account_eligible("playback_pool", false, &c, false));
        assert!(account_eligible("user_alt", true, &c, false));
        assert!(!account_eligible("user_alt", false, &c, false));
    }

    #[test]
    fn strict_users_only_use_their_personal_account() {
        let c = caller(Some(Uuid::from_u128(1)), true);
        assert!(account_eligible("user_alt", true, &c, false));
        assert!(!account_eligible("primary", false, &c, false));
        assert!(!account_eligible("playback_pool", false, &c, false));
        // strict without a binding behaves like prefer
        let unbound = caller(None, true);
        assert!(account_eligible("primary", false, &unbound, false));
    }

    #[test]
    fn pool_only_never_uses_the_primary_account() {
        let c = caller(None, false);
        assert!(!account_eligible("primary", false, &c, true));
        assert!(account_eligible("playback_pool", false, &c, true));
    }
    fn test_account(id: u128, uid: Option<&str>, guard: &str) -> StorageAccountSummary {
        StorageAccountSummary {
            id: Uuid::from_u128(id),
            driver_type: "p115".into(),
            display_name: "test".into(),
            account_role: "primary".into(),
            p115_uid: uid.map(str::to_owned),
            p115_ssoent: None,
            secret_id: None,
            guard_state: guard.into(),
            guard_reason: None,
            health_score: 100.0,
            max_concurrency: 4,
            enabled: true,
            daily_traffic_limit_bytes: None,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn healthy_siblings_share_owned_sources_without_replacing_explicit_entries() {
        let accounts = [
            test_account(1, Some("1"), "closed"),
            test_account(2, Some("1"), "closed"),
            test_account(3, Some("2"), "closed"),
            test_account(4, None, "closed"),
            test_account(5, Some("1"), "closed"),
        ];
        let mut sources = BTreeMap::from([
            (accounts[0].id, Source::Pickcode("owned".into())),
            (accounts[4].id, Source::Pickcode("explicit".into())),
        ]);
        expand_same_uid_sources(&mut sources, &accounts, &blocked_account_uids(&accounts));
        assert!(
            matches!(sources.get(&accounts[1].id), Some(Source::Pickcode(pc)) if pc == "owned")
        );
        assert!(!sources.contains_key(&accounts[2].id));
        assert!(!sources.contains_key(&accounts[3].id));
        assert!(
            matches!(sources.get(&accounts[4].id), Some(Source::Pickcode(pc)) if pc == "explicit")
        );
    }

    #[test]
    fn open_sibling_blocks_uid_for_expansion_and_existing_sources() {
        let accounts = [
            test_account(1, Some("1"), "closed"),
            test_account(2, Some("1"), "open"),
            test_account(3, Some("2"), "closed"),
        ];
        let blocked = blocked_account_uids(&accounts);
        let mut sources = BTreeMap::from([(accounts[0].id, Source::Pickcode("owned".into()))]);
        expand_same_uid_sources(&mut sources, &accounts, &blocked);
        assert_eq!(sources.len(), 1);
        assert!(account_guard_open(&accounts[0], &blocked));
        assert!(account_guard_open(&accounts[1], &blocked));
        assert!(!account_guard_open(&accounts[2], &blocked));
    }

    #[test]
    fn upstream_denials_are_not_treated_as_network_failures() {
        for error in [
            P115Error::CircuitOpen {
                reason: String::new(),
                reopen_at_epoch_sec: None,
            },
            P115Error::RateLimited {
                status: 429,
                retry_after_sec: None,
            },
            P115Error::CaptchaRequired,
            P115Error::SessionExpired {
                code: None,
                message: String::new(),
            },
        ] {
            assert!(is_upstream_denial(&StorageError::P115(error)));
        }
        assert!(!is_upstream_denial(&StorageError::P115(
            P115Error::Transport("network error".into())
        )));
    }
}
