//! Subscription loop (`FR-07`): search plugins find releases for missing episodes, the
//! washing precheck filters them, a downloader fetches the best one, and finished downloads
//! are organized into the library, which in turn completes the subscription. A 115 share needs
//! no downloader: it is saved into the pending folder and organized from there.
//!
//! Downloaders: the built-in 115 cloud download (saves into the cloud workspace's pending
//! folder) or a downloader plugin such as qBittorrent (organizes its configured local folder).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use meridian_core::{CLOUD_WORKSPACE_SETTINGS_KEY, CloudWorkspaceConfig};
use meridian_db::{
    AcquisitionRecord, AcquisitionRepo, DiscoverRepo, NewAcquisitionParams, PluginInstanceRecord,
    StorageAndLibraryRepo, SubscriptionRecord, SystemSettingsRepo,
};
use meridian_media::{
    ChosenWork, DEFAULT_SCAN_MAX_ITEMS, OrganizeActionMode, OrganizeScanRequest, PrecheckCandidate,
    ScanSourceMode, WashingEvaluation, decide_upgrade, parse_media_filename, release_names_title,
};
use meridian_plugin_host::{Notification, OFFLINE115_PLUGIN_ID, ResourceCandidate, ResourceQuery};
use meridian_plugin_sdk::PluginCapability;
use p115_client::OfflineTaskStatus;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::sync::watch;
use uuid::Uuid;

use crate::notifications::notify;
use crate::rapid_ingest::{
    RapidTransferFile, RapidTransferPlan, enqueue_rapid_transfer, parse_rapid_plan,
};
use crate::resource_search::{search_by_names, search_names};
use crate::routes::shares::{ShareReceiveRequest, share_root_ids, start_share_receive};
use crate::state::AppState;
use crate::unlock::{
    Budget, Channel, Channels, Purchase, ResolveError, book, resolve_link, unlock_cost, work_key,
};

/// An episode (or a movie) is tried at most this many times.
const MAX_ATTEMPTS: usize = 2;
/// Default cap of new downloads per automatic run.
pub const DEFAULT_MAX_PER_RUN: usize = 10;
const TRACK_INTERVAL: Duration = Duration::from_mins(2);
/// Polling interval while downloads are running, so the task page shows live progress.
const ACTIVE_TRACK_INTERVAL: Duration = Duration::from_secs(20);
/// First check after a download is submitted (115 lists new tasks after a moment).
const SUBMITTED_TRACK_DELAY: Duration = Duration::from_secs(5);
/// A 115 task missing from the task list for this long counts as failed.
const MISSING_TASK_GRACE: time::Duration = time::Duration::minutes(30);
/// Indexing runs that end within this long are answered by one subscription refresh.
const REFRESH_DELAY: Duration = Duration::from_secs(5);
/// `downloader_plugin_id` of a 115 share saved into the pending folder.
pub(crate) const SHARE_DOWNLOADER: &str = "p115-share";
/// `downloader_plugin_id` of a 115 remote-signed rapid upload.
pub(crate) const RAPID_DOWNLOADER: &str = "p115-rapid";
const ORGANIZE_DELAY_SECS: i32 = 20;
/// Episodes of a download that finished this recently are assumed to still be organizing.
const INGEST_SETTLE: time::Duration = time::Duration::hours(6);
const OFFLINE_MAX_PAGES: u32 = 10;
const TAG: &str = "meridian";

/// Result of one acquisition run.
#[derive(Debug, Default, Serialize)]
pub struct AcquireReport {
    pub checked: usize,
    pub searched: usize,
    pub submitted: usize,
    pub failed: usize,
    /// Set when the run could not start (no search or downloader plugin …).
    pub skipped: Option<String>,
    /// What the last searched subscription came to.
    pub note: Option<String>,
}

/// Result of one tracking pass.
#[derive(Debug, Default)]
pub struct TrackReport {
    pub active: usize,
    pub done: usize,
    pub failed: usize,
}

pub(crate) enum Downloader {
    /// 115 cloud download into `save_cid` of `account_id`.
    Offline115 {
        inst: PluginInstanceRecord,
        account_id: Uuid,
        save_cid: String,
    },
    Plugin(PluginInstanceRecord),
}

impl Downloader {
    pub(crate) fn instance(&self) -> &PluginInstanceRecord {
        match self {
            Self::Offline115 { inst, .. } | Self::Plugin(inst) => inst,
        }
    }

    pub(crate) fn target(&self) -> Value {
        match self {
            Self::Offline115 {
                account_id,
                save_cid,
                ..
            } => json!({ "account_id": account_id, "save_cid": save_cid }),
            Self::Plugin(inst) => json!({ "local_dir": config_str(inst, "local_dir") }),
        }
    }
}

fn config_str(inst: &PluginInstanceRecord, key: &str) -> Option<String> {
    inst.config_json
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) async fn workspace_config(state: &AppState) -> Result<CloudWorkspaceConfig, String> {
    let mut cfg: CloudWorkspaceConfig =
        SystemSettingsRepo::get_typed_or_default(state.db.pool(), CLOUD_WORKSPACE_SETTINGS_KEY)
            .await
            .map_err(|e| e.to_string())?;
    cfg.normalize();
    Ok(cfg)
}

/// The cloud workspace's 115 account, or else the first enabled 115 account.
async fn account_of(state: &AppState, cfg: &CloudWorkspaceConfig) -> Result<Uuid, String> {
    let accounts = StorageAndLibraryRepo::list_storage_accounts(state.db.pool())
        .await
        .map_err(|e| e.to_string())?;
    if let Some(id) = meridian_db::workspace_account(cfg, &accounts).map_err(|e| e.to_string())? {
        return Ok(id);
    }
    accounts
        .into_iter()
        .find(|a| a.enabled && a.driver_type == "p115")
        .map(|a| a.id)
        .ok_or_else(|| "没有可用的 115 账号".to_owned())
}

/// The 115 account shares are received with.
pub(crate) async fn workspace_account(state: &AppState) -> Result<Uuid, String> {
    let cfg = workspace_config(state).await?;
    account_of(state, &cfg).await
}

/// Account and folder the 115 cloud download saves into: the cloud workspace's pending folder.
async fn offline_target(state: &AppState) -> Result<(Uuid, String), String> {
    let cfg = workspace_config(state).await?;
    let save_cid = cfg
        .pending_cid
        .clone()
        .filter(|c| c != "0")
        .ok_or_else(|| "请先在「媒体库目录」里设置 115 待整理目录".to_owned())?;
    Ok((account_of(state, &cfg).await?, save_cid))
}

/// Reads the 115 cloud download task list of the workspace account (plugin「检查连接」).
pub async fn check_offline115(state: &AppState) -> Result<String, String> {
    let (account_id, _) = offline_target(state).await?;
    let client = state
        .storage_pool
        .client_for(account_id)
        .await
        .map_err(|e| e.to_string())?;
    let page = client.offline_tasks(1).await.map_err(|e| e.to_string())?;
    Ok(format!("连接正常，115 云下载里有 {} 个任务", page.count))
}

/// The first enabled downloader, in plugin order.
pub(crate) async fn pick_downloader(state: &AppState) -> Result<Option<Downloader>, String> {
    let list = state
        .plugin_runtime
        .enabled_with(PluginCapability::Downloader)
        .await
        .map_err(|e| e.to_string())?;
    let Some(inst) = list.into_iter().next() else {
        return Ok(None);
    };
    if inst.plugin_id == OFFLINE115_PLUGIN_ID {
        let (account_id, save_cid) = offline_target(state).await?;
        return Ok(Some(Downloader::Offline115 {
            inst,
            account_id,
            save_cid,
        }));
    }
    Ok(Some(Downloader::Plugin(inst)))
}

/// The 115 cloud download, when it is switched on (whatever the plugin order).
pub(crate) async fn pick_offline115(state: &AppState) -> Result<Option<Downloader>, String> {
    let inst = state
        .plugin_runtime
        .enabled_with(PluginCapability::Downloader)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|i| i.plugin_id == OFFLINE115_PLUGIN_ID);
    let Some(inst) = inst else {
        return Ok(None);
    };
    let (account_id, save_cid) = offline_target(state).await?;
    Ok(Some(Downloader::Offline115 {
        inst,
        account_id,
        save_cid,
    }))
}

/// The cloud workspace's 115 account and pending folder, where received shares go.
pub(crate) async fn pending_target(state: &AppState) -> Result<(Uuid, String), String> {
    offline_target(state).await
}

/// Lower-case hex info hash of a magnet link (hex or base32 `btih`).
pub(crate) fn magnet_hash(link: &str) -> Option<String> {
    let query = link.trim().strip_prefix("magnet:?")?;
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        if !k.eq_ignore_ascii_case("xt") {
            return None;
        }
        let lower = v.to_ascii_lowercase();
        let hash = lower.strip_prefix("urn:btih:")?;
        match hash.len() {
            40 if hash.bytes().all(|b| b.is_ascii_hexdigit()) => Some(hash.to_owned()),
            32 => base32_to_hex(hash),
            _ => None,
        }
    })
}

fn base32_to_hex(s: &str) -> Option<String> {
    use std::fmt::Write as _;
    let (mut bits, mut nbits, mut out) = (0_u64, 0_u32, String::new());
    for c in s.bytes() {
        let v = match c.to_ascii_uppercase() {
            c @ b'A'..=b'Z' => c - b'A',
            c @ b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        bits = (bits << 5) | u64::from(v);
        nbits += 5;
        if nbits >= 8 {
            nbits -= 8;
            let _ = write!(out, "{:02x}", (bits >> nbits) & 0xff);
        }
    }
    Some(out)
}

/// A film or series releases are searched for.
pub(crate) struct Work {
    /// `movie`, `tv` or `anime`.
    pub kind: String,
    pub source: String,
    pub external_id: String,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<i16>,
}

impl Work {
    fn key(&self) -> String {
        work_key(&self.source, &self.kind, &self.external_id)
    }
}

/// Whom a fetched release is for.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Purpose {
    Subscription(Uuid),
    /// Better versions or new episodes of a library work.
    Upgrade(Uuid),
}

impl Purpose {
    /// Subscription and library work it is recorded under.
    fn ids(self) -> (Option<Uuid>, Option<Uuid>) {
        match self {
            Self::Subscription(id) => (Some(id), None),
            Self::Upgrade(id) => (None, Some(id)),
        }
    }
}

/// Versions already held, by episode ([`FILM_SLOT`] for a film): score, and whether it is locked.
pub(crate) type HeldScores = HashMap<i32, (i32, bool)>;

/// The slot of a film among [`HeldScores`].
pub(crate) const FILM_SLOT: i32 = -1;

/// What to look for.
pub(crate) struct Wanted {
    pub work: Work,
    pub purpose: Purpose,
    pub season: Option<i32>,
    /// Episodes to fetch, not covered by a running or exhausted acquisition; empty for movies.
    pub episodes: Vec<i32>,
    /// Links and info hashes tried before, never submitted again.
    pub tried: HashSet<String>,
    /// What an upgrade has to beat.
    pub held: HeldScores,
}

impl Wanted {
    fn of(sub: SubscriptionRecord) -> Self {
        Self {
            season: (sub.media_kind != "movie").then(|| sub.target_season.unwrap_or(1)),
            episodes: sub.missing_episodes,
            tried: HashSet::new(),
            held: HeldScores::new(),
            purpose: Purpose::Subscription(sub.id),
            work: Work {
                kind: sub.media_kind,
                source: sub.media_source,
                external_id: sub.media_external_id,
                title: sub.title,
                original_title: sub.original_title,
                year: sub.release_year,
            },
        }
    }

    /// The part of `episodes` a release rated `eval` is worth fetching for; `None` when it is
    /// not worth it at all.
    fn gains(&self, episodes: &[i32], eval: &WashingEvaluation) -> Option<Vec<i32>> {
        let better = |slot: i32| {
            eval.meets_min_accept && decide_upgrade(eval, self.held.get(&slot).copied()).admits()
        };
        if self.season.is_none() {
            return better(FILM_SLOT).then(Vec::new);
        }
        let episodes: Vec<i32> = episodes.iter().copied().filter(|e| better(*e)).collect();
        (!episodes.is_empty()).then_some(episodes)
    }
}

/// Links and info hashes in `history` that must not be submitted again.
pub(crate) fn tried_links(history: &[AcquisitionRecord]) -> HashSet<String> {
    history
        .iter()
        // A magnet the downloader did not accept is fine itself, and unlocked already: it may be
        // sent once more. A share that failed is mostly dead, so another release is tried.
        .filter(|a| {
            !(a.status == "failed"
                && a.task_id.is_none()
                && a.info_hash.is_some()
                && a.downloader_plugin_id != SHARE_DOWNLOADER)
        })
        .flat_map(|a| [Some(a.link.clone()), a.info_hash.clone()])
        .flatten()
        .collect()
}

/// Whether `a` is still running, or done so recently that it is probably being organized.
pub(crate) fn is_pending(a: &AcquisitionRecord) -> bool {
    let settle_since = OffsetDateTime::now_utc() - INGEST_SETTLE;
    a.status == "downloading"
        || (a.status == "done" && a.finished_at.is_some_and(|t| t > settle_since))
}

/// What to search for, or a note on why there is nothing to do.
async fn wanted_for(state: &AppState, sub: SubscriptionRecord) -> Result<Wanted, Option<String>> {
    if sub.state != "searching" {
        return Err(None);
    }
    let history = AcquisitionRepo::for_subscription(state.db.pool(), sub.id)
        .await
        .map_err(|e| Some(e.to_string()))?;
    let mut w = Wanted::of(sub);
    w.tried = tried_links(&history);
    let exhausted = || Some(format!("已自动尝试 {MAX_ATTEMPTS} 次，请手动搜资源"));
    let Some(season) = w.season else {
        if history.iter().any(is_pending) {
            return Err(None);
        }
        if history.len() >= MAX_ATTEMPTS {
            return Err(exhausted());
        }
        return Ok(w);
    };
    let mut attempts: HashMap<i32, usize> = HashMap::new();
    let mut running: HashSet<i32> = HashSet::new();
    for a in history.iter().filter(|a| a.season.unwrap_or(1) == season) {
        // A finished download is still being organized for a while: do not fetch another copy.
        let busy = is_pending(a);
        for ep in &a.episodes {
            *attempts.entry(*ep).or_default() += 1;
            if busy {
                running.insert(*ep);
            }
        }
    }
    w.episodes.retain(|e| !running.contains(e));
    if w.episodes.is_empty() {
        return Err(None);
    }
    // Searching for episodes to come would fetch the same season pack again and again.
    let aired = crate::routes::discover::aired_episodes(state, &w.work.external_id, season)
        .await
        .ok_or_else(|| Some("暂时无法从 TMDb 取得播出时间".to_owned()))?;
    w.episodes.retain(|e| aired.contains(e));
    if w.episodes.is_empty() {
        return Err(Some("缺的集还没有播出".to_owned()));
    }
    w.episodes
        .retain(|e| attempts.get(e).copied().unwrap_or(0) < MAX_ATTEMPTS);
    if w.episodes.is_empty() {
        return Err(exhausted());
    }
    Ok(w)
}

/// A search result that names the wanted work and covers some wanted episodes.
pub(crate) struct Pick {
    pub candidate: ResourceCandidate,
    pub search_instance: PluginInstanceRecord,
    /// Position of its channel in the order of preference.
    pub rank: usize,
    pub episodes: Vec<i32>,
    pub is_pack: bool,
    pub score: i32,
    /// Points unlocking it costs; for a rapid-upload pack, its share for the wanted episodes.
    pub cost: u32,
    /// What its channel calls the points.
    pub unit: String,
}

impl Pick {
    /// What the release is remembered by: its link, or its id on a site that withholds links.
    fn key(&self) -> String {
        release_key(&self.search_instance, &self.candidate)
    }
}

fn release_key(inst: &PluginInstanceRecord, c: &ResourceCandidate) -> String {
    c.link
        .clone()
        .or_else(|| c.share_code.clone())
        .unwrap_or_else(|| format!("{}:{}", inst.plugin_id, c.id))
}

/// A site that withholds the link lists releases under the work's `TMDb` id, so the release name
/// needs not repeat the title.
fn listed_by_id(work: &Work, c: &ResourceCandidate) -> bool {
    work.source == "tmdb" && c.link.is_none() && c.share_code.is_none()
}

fn is_share(c: &ResourceCandidate) -> bool {
    !is_rapid(c)
        && (c.share_code.is_some()
            || c.link
                .as_deref()
                .is_some_and(|l| p115_client::parse_share_link(l).is_some())
            || c.extra.get("pan").and_then(Value::as_str) == Some("115"))
}

fn is_rapid(c: &ResourceCandidate) -> bool {
    c.extra.get("delivery").and_then(Value::as_str) == Some("p115_rapid")
}

/// The name releases are scored by; sites listing by id keep the specs in fields of their own.
fn scored_name(c: &ResourceCandidate) -> String {
    if c.link.is_some() || c.share_code.is_some() {
        return c.title.clone();
    }
    let mut name = c.title.clone();
    for part in [&c.resolution, &c.source].into_iter().flatten() {
        if !name.to_lowercase().contains(&part.to_lowercase()) {
            name.push(' ');
            name.push_str(part);
        }
    }
    name
}

/// Where a run can send what it finds.
pub(crate) struct Routes {
    downloader: Option<Downloader>,
    /// 115 account and pending folder that shares are saved into.
    save: Option<(Uuid, String)>,
}

impl Routes {
    /// `None` when there is nowhere to send anything.
    pub(crate) async fn load(state: &AppState) -> Result<Option<Self>, String> {
        let routes = Self {
            downloader: pick_downloader(state).await?,
            save: offline_target(state).await.ok(),
        };
        Ok((routes.downloader.is_some() || routes.save.is_some()).then_some(routes))
    }
}

pub(crate) const NO_ROUTE: &str = "没有开启的下载插件，也没有设置 115 待整理目录";

/// Whether a title token marks a season (`S01`, `Season`, `第一季` …).
pub(crate) fn is_season_token(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    let digits = lower.strip_prefix('s').unwrap_or_default();
    (!digits.is_empty() && digits.len() <= 3 && digits.bytes().all(|b| b.is_ascii_digit()))
        || lower == "season"
        || (tok.starts_with('第') && tok.ends_with('季'))
}

fn covered_episodes(w: &Wanted, name: &str, by_id: bool) -> Option<(Vec<i32>, bool)> {
    let mut parsed = parse_media_filename(name, None, None);
    if parsed.season.is_some() && parsed.episodes.is_empty() {
        // Season packs keep "S01 Complete" in the parsed title; cut it at the season marker.
        let cut: Vec<&str> = parsed
            .title
            .split_whitespace()
            .take_while(|t| !is_season_token(t))
            .collect();
        if !cut.is_empty() {
            parsed.title = cut.join(" ");
        }
    }
    let mut titles = vec![w.work.title.as_str()];
    if let Some(orig) = w.work.original_title.as_deref() {
        titles.push(orig);
    }
    if !by_id && !release_names_title(&parsed, &titles) {
        return None;
    }
    let Some(season) = w.season else {
        let year_ok = match (w.work.year, parsed.year) {
            (Some(want), Some(got)) => (i32::from(want) - i32::from(got)).abs() <= 1,
            _ => true,
        };
        return year_ok.then(|| (Vec::new(), false));
    };
    let anime = w.work.kind == "anime";
    match parsed.season {
        Some(s) if s != season => return None,
        None if !anime && season != 1 => return None,
        _ => {}
    }
    if parsed.episodes.is_empty() {
        // A season pack must say which season it is.
        return parsed.season.is_some().then(|| (w.episodes.clone(), true));
    }
    let eps: Vec<i32> = parsed
        .episodes
        .iter()
        .copied()
        .filter(|e| w.episodes.contains(e))
        .collect();
    (!eps.is_empty()).then_some((eps, false))
}

/// A search result and the position of the channel it came from.
pub(crate) type Found = (ResourceCandidate, usize);

/// Asks every channel for `w`; also returns why the last one that failed did.
pub(crate) async fn search_all(
    state: &AppState,
    channels: &Channels,
    w: &Wanted,
) -> (Vec<Found>, Option<String>) {
    let work = &w.work;
    let mut failed = None;
    let names = search_names(work.original_title.as_deref(), &work.title);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (channel, Channel { inst, .. }) in channels.list.iter().enumerate() {
        let q = ResourceQuery {
            kind: Some(work.kind.clone()),
            tmdb_id: (work.source == "tmdb").then(|| work.external_id.clone()),
            season: (work.kind == "tv")
                .then_some(w.season)
                .flatten()
                .and_then(|s| u32::try_from(s).ok()),
            ..ResourceQuery::default()
        };
        let (found, error) = search_by_names(state, inst, q, &names).await;
        for c in found {
            let key = c.info_hash.clone().unwrap_or_else(|| release_key(inst, &c));
            if seen.insert(key) {
                out.push((c, channel));
            }
        }
        if let Some(err) = error {
            tracing::warn!(plugin = %inst.display_name, error = %err, "resource search failed");
            failed = Some(format!("{}：{err}", inst.display_name));
        }
    }
    (out, failed)
}

/// Releases to fetch, and the cheapest price among wanted ones over the points limits.
#[derive(Default)]
struct Chosen {
    picks: Vec<Pick>,
    /// With its currency.
    too_dear: Option<(u32, String)>,
}

/// Price of `c` when only `wanted` of its files are taken: rapid uploads are charged per file.
fn price_for(c: &ResourceCandidate, wanted: usize) -> Option<u32> {
    let cost = unlock_cost(c)?;
    let files = c
        .extra
        .get("file_count")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(1);
    let wanted = u32::try_from(wanted).unwrap_or(u32::MAX);
    if !is_rapid(c) || wanted == 0 || wanted >= files {
        return Some(cost);
    }
    let part = (u64::from(cost) * u64::from(wanted)).div_ceil(u64::from(files));
    Some(u32::try_from(part).unwrap_or(cost))
}

/// The releases among `found` that would give `w` something it needs, with their scores, and the
/// score gap below which the active preset sees no real difference.
pub(crate) async fn rate(
    state: &AppState,
    w: &Wanted,
    channels: &Channels,
    found: Vec<Found>,
    routes: &Routes,
) -> Result<(Vec<Pick>, i32), String> {
    let mut picks: Vec<Pick> = Vec::new();
    for (candidate, rank) in found {
        if candidate.seeders == Some(0) {
            continue;
        }
        let reachable = if is_share(&candidate) || is_rapid(&candidate) {
            routes.save.is_some()
        } else {
            routes.downloader.is_some()
        };
        let Some(cost) = unlock_cost(&candidate).filter(|_| reachable) else {
            continue;
        };
        let inst = &channels.list[rank].inst;
        let hash = candidate
            .info_hash
            .clone()
            .or_else(|| candidate.link.as_deref().and_then(magnet_hash));
        if w.tried.contains(&release_key(inst, &candidate))
            || hash.as_ref().is_some_and(|h| w.tried.contains(h))
        {
            continue;
        }
        let by_id = listed_by_id(&w.work, &candidate);
        if let Some((episodes, is_pack)) = covered_episodes(w, &candidate.title, by_id) {
            picks.push(Pick {
                candidate,
                search_instance: inst.clone(),
                rank,
                episodes,
                is_pack,
                score: 0,
                cost,
                unit: channels.list[rank].config.unit.clone(),
            });
        }
    }
    if picks.is_empty() {
        return Ok((picks, 0));
    }
    picks.truncate(meridian_media::MAX_PRECHECK_ITEMS);
    let names: Vec<PrecheckCandidate> = picks
        .iter()
        .map(|p| PrecheckCandidate {
            name: scored_name(&p.candidate),
            parent: None,
        })
        .collect();
    let verdicts = state
        .media_pipeline
        .precheck_releases(&names)
        .await
        .map_err(|e| e.to_string())?;
    let close = verdicts
        .first()
        .map_or(0, |v| v.evaluation.min_upgrade_delta);
    let picks = picks
        .into_iter()
        .zip(verdicts)
        .filter_map(|(mut p, v)| {
            // The library work a subscription is for is only known by name.
            if matches!(w.purpose, Purpose::Subscription(_)) && !v.admits {
                return None;
            }
            p.episodes = w.gains(&p.episodes, &v.evaluation)?;
            p.score = v.score;
            p.cost = price_for(&p.candidate, p.episodes.len())?;
            Some(p)
        })
        .collect();
    Ok((picks, close))
}

async fn choose(
    state: &AppState,
    w: &Wanted,
    channels: &Channels,
    found: Vec<Found>,
    routes: &Routes,
    budget: &mut Budget,
) -> Chosen {
    let (admitted, close) = match rate(state, w, channels, found, routes).await {
        Ok(rated) => rated,
        Err(err) => {
            tracing::warn!(error = %err, "washing precheck failed");
            return Chosen::default();
        }
    };
    let offers: Vec<Offer> = admitted
        .iter()
        .map(|p| Offer {
            rank: if channels.ranked() { p.rank } else { 0 },
            ..Offer::of(p)
        })
        .collect();
    let wanted = w.season.map(|_| w.episodes.as_slice());
    let (order, too_dear) = select(&offers, wanted, close, budget);
    let too_dear = too_dear.map(|i| (admitted[i].cost, admitted[i].unit.clone()));
    let mut admitted: Vec<Option<Pick>> = admitted.into_iter().map(Some).collect();
    Chosen {
        picks: order
            .into_iter()
            .filter_map(|i| admitted[i].take())
            .collect(),
        too_dear,
    }
}

/// What choosing between releases looks at.
struct Offer {
    channel: String,
    /// Lower ones are preferred.
    rank: usize,
    episodes: Vec<i32>,
    is_pack: bool,
    score: i32,
    cost: u32,
    seeders: Option<u64>,
}

impl Offer {
    fn of(p: &Pick) -> Self {
        Self {
            channel: p.search_instance.instance_slug.clone(),
            rank: p.rank,
            episodes: p.episodes.clone(),
            is_pack: p.is_pack,
            score: p.score,
            cost: p.cost,
            seeders: p.candidate.seeders,
        }
    }
}

/// Picks one release for a movie, or releases covering the `wanted` episodes of a season: the
/// best affordable quality wins, and among those less than `close` points of score behind it the
/// preferred channel, then the cheapest one, counted per episode it adds. Returns the picks in order, and the cheapest
/// offer seen over the points limits.
fn select(
    offers: &[Offer],
    wanted: Option<&[i32]>,
    close: i32,
    budget: &mut Budget,
) -> (Vec<usize>, Option<usize>) {
    let mut chosen: Vec<usize> = Vec::new();
    let mut too_dear: Option<usize> = None;
    let mut covered: HashSet<i32> = HashSet::new();
    loop {
        // Index, offer and how many episodes it would add.
        let mut open: Vec<(usize, &Offer, u64)> = Vec::new();
        for (i, o) in offers.iter().enumerate() {
            let adds = match wanted {
                None => 1,
                Some(_) if o.is_pack && !chosen.is_empty() => 0,
                Some(_) => o.episodes.iter().filter(|e| !covered.contains(e)).count() as u64,
            };
            if adds == 0 {
                continue;
            }
            if budget.allows(&o.channel, o.cost) {
                open.push((i, o, adds));
            } else {
                too_dear =
                    Some(too_dear.map_or(i, |c| if o.cost < offers[c].cost { i } else { c }));
            }
        }
        let Some(best) = open.iter().map(|(_, o, _)| o.score).max() else {
            break;
        };
        let Some((i, pick, _)) = open
            .into_iter()
            .filter(|(_, o, _)| best - o.score < close.max(1))
            .min_by(|(_, a, a_adds), (_, b, b_adds)| {
                a.rank
                    .cmp(&b.rank)
                    .then((u64::from(a.cost) * b_adds).cmp(&(u64::from(b.cost) * a_adds)))
                    .then(b.score.cmp(&a.score))
                    .then(b.seeders.cmp(&a.seeders))
            })
        else {
            break;
        };
        budget.take(&pick.channel, pick.cost);
        chosen.push(i);
        let Some(wanted) = wanted else { break };
        covered.extend(pick.episodes.iter().copied());
        if pick.is_pack || wanted.iter().all(|e| covered.contains(e)) {
            break;
        }
    }
    (chosen, too_dear)
}

fn describe(w: &Wanted, episodes: &[i32], is_pack: bool) -> String {
    let title = &w.work.title;
    match w.season {
        None => format!("《{title}》"),
        Some(s) if is_pack => format!("《{title}》第 {s} 季"),
        Some(s) => {
            let eps: Vec<String> = episodes.iter().map(i32::to_string).collect();
            format!("《{title}》第 {s} 季第 {} 集", eps.join("、"))
        }
    }
}

/// What resolving a chosen release yielded.
enum ResolvedRelease {
    Magnet(String),
    Share(String),
    Rapid(RapidTransferPlan),
}

/// The magnet, 115 share link, or rapid-upload plan of a pick, unlocked by its search plugin
/// where needed.
async fn link_of(state: &AppState, w: &Wanted, p: &Pick) -> Result<ResolvedRelease, ResolveError> {
    let c = &p.candidate;
    let classify = |l: &str| {
        if l.starts_with("magnet:") {
            Some(ResolvedRelease::Magnet(l.to_owned()))
        } else if p115_client::parse_share_link(l).is_some() {
            Some(ResolvedRelease::Share(l.to_owned()))
        } else {
            None
        }
    };
    if let Some(link) = c.link.as_deref().and_then(classify) {
        return Ok(link);
    }
    if let Some(code) = &c.share_code {
        return Ok(ResolvedRelease::Share(format!(
            "https://115cdn.com/s/{code}"
        )));
    }
    // A rapid upload is charged when it is sent, for the files that are left by then.
    let work = w.work.key();
    let purchase = Purchase {
        cost: if is_rapid(c) { 0 } else { p.cost },
        work: Some(&work),
    };
    let raw = resolve_link(state, &p.search_instance, c, purchase).await?;
    match parse_rapid_plan(&raw) {
        Ok(Some(plan)) => Ok(ResolvedRelease::Rapid(plan)),
        Err(msg) => Err(ResolveError::Release(msg)),
        Ok(None) => classify(&raw).ok_or_else(|| {
            ResolveError::Release("没能取得磁力链接、115 分享链接或秒传清单".to_owned())
        }),
    }
}

/// Episodes `file` holds, as far as it says.
fn episodes_of(file: &RapidTransferFile, season: i32) -> Vec<i32> {
    if let Some(ep) = file.episode_number.and_then(|e| i32::try_from(e).ok()) {
        return vec![ep];
    }
    let parsed = parse_media_filename(&file.file_name, None, None);
    if parsed.season.is_some_and(|s| s != season) {
        return Vec::new();
    }
    parsed.episodes
}

/// Leaves only the files of `plan` that `w` needs, judging an upgrade by the real file names.
/// Returns the plan, the episodes it brings and its price.
async fn trim_plan(
    state: &AppState,
    w: &Wanted,
    pick: &Pick,
    plan: RapidTransferPlan,
) -> Result<(RapidTransferPlan, Vec<i32>, u32), String> {
    let names: Vec<PrecheckCandidate> = plan
        .files
        .iter()
        .map(|f| PrecheckCandidate {
            name: f.file_name.clone(),
            parent: plan.folder_name.clone(),
        })
        .collect();
    let evals: Vec<Option<WashingEvaluation>> = match w.purpose {
        Purpose::Subscription(_) => vec![None; names.len()],
        Purpose::Upgrade(_) => state
            .media_pipeline
            .precheck_releases(&names)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|v| Some(v.evaluation))
            .collect(),
    };
    let (keep, episodes) = needed_files(w, &pick.episodes, &plan.files, &evals)
        .ok_or_else(|| "资源里没有需要的内容，或者并不比库里的版本好".to_owned())?;
    let plan = if keep.len() < plan.files.len() {
        plan.filter_selected(&keep)?
    } else {
        plan
    };
    let points = plan.files.iter().filter_map(|f| f.points);
    let cost = if plan.files.iter().any(|f| f.points.is_some()) {
        points.fold(0, u32::saturating_add)
    } else {
        price_for(&pick.candidate, plan.files.len()).unwrap_or(pick.cost)
    };
    Ok((plan, episodes, cost))
}

/// SHA-1s of the `files` worth sending for `episodes`, and the episodes they bring; `None` when
/// no file is. Files are taken as they are where none says which episode it is.
fn needed_files(
    w: &Wanted,
    episodes: &[i32],
    files: &[RapidTransferFile],
    evals: &[Option<WashingEvaluation>],
) -> Option<(Vec<String>, Vec<i32>)> {
    let worth = |eps: &[i32], eval: &Option<WashingEvaluation>| match eval {
        None => Some(eps.to_vec()),
        Some(eval) => w.gains(eps, eval),
    };
    let named: Vec<Vec<i32>> = files
        .iter()
        .map(|f| w.season.map_or_else(Vec::new, |s| episodes_of(f, s)))
        .collect();
    // Without episode numbers, or with ones counted across seasons, nothing can be left out.
    let matches = named.iter().flatten().any(|e| episodes.contains(e));
    let anime = w.work.kind == "anime";
    let whole = w.season.is_none() || named.iter().all(Vec::is_empty) || (anime && !matches);
    let (mut keep, mut brings) = (Vec::new(), Vec::new());
    for ((file, eps), eval) in files.iter().zip(&named).zip(evals) {
        let wanted: Vec<i32> = if whole {
            episodes.to_vec()
        } else {
            eps.iter()
                .copied()
                .filter(|e| episodes.contains(e))
                .collect()
        };
        if wanted.is_empty() && w.season.is_some() {
            continue;
        }
        if let Some(gained) = worth(&wanted, eval) {
            keep.push(file.sha1.clone());
            brings.extend(gained);
        }
    }
    brings.sort_unstable();
    brings.dedup();
    (!keep.is_empty()).then_some((keep, brings))
}

/// Saves everything in a share into the pending folder and queues organizing it.
async fn save_share(
    state: &AppState,
    (account_id, cid): &(Uuid, String),
    link: &str,
) -> Result<(), String> {
    let file_ids = share_root_ids(state, *account_id, link, None)
        .await
        .map_err(|e| e.to_string())?;
    if file_ids.is_empty() {
        return Err("分享里没有文件".to_owned());
    }
    let req = ShareReceiveRequest {
        account_id: *account_id,
        link: link.to_owned(),
        receive_code: None,
        file_ids,
        target_cid: cid.clone(),
        organize_after: true,
        work: None,
    };
    start_share_receive(state, req, "acquisition")
        .await
        .map(|_| ())
        .map_err(|e| e.detail)
}

/// Submits `magnet`; returns the downloader's task id.
/// `folder` is made below a downloader plugin's own save folder; the 115 cloud download has its
/// folder in `dl`.
pub(crate) async fn submit(
    state: &AppState,
    dl: &Downloader,
    magnet: &str,
    folder: &str,
) -> Result<String, String> {
    match dl {
        Downloader::Offline115 {
            account_id,
            save_cid,
            ..
        } => {
            let client = state
                .storage_pool
                .client_for(*account_id)
                .await
                .map_err(|e| e.to_string())?;
            let cid = save_cid
                .parse::<u64>()
                .map_err(|_| "待整理目录无效".to_owned())?;
            let result = client
                .offline_add_urls(&[magnet.to_owned()], cid)
                .await
                .map_err(|e| e.to_string())?;
            let first = result
                .into_iter()
                .next()
                .ok_or_else(|| "115 没有返回结果".to_owned())?;
            if !first.accepted {
                return Err(first
                    .message
                    .unwrap_or_else(|| "115 拒绝了这个链接".to_owned()));
            }
            first
                .info_hash
                .or_else(|| magnet_hash(magnet))
                .ok_or_else(|| "无法确定任务编号".to_owned())
        }
        Downloader::Plugin(inst) => state
            .plugin_runtime
            .submit_download(inst, magnet, folder, TAG)
            .await
            .map_err(|e| e.to_string()),
    }
}

/// What became of one chosen release.
pub(crate) enum Submitted {
    Yes,
    Failed(String),
    /// The site refuses the account: trying other releases of it is pointless for now.
    Refused(String),
}

/// Queues a `p115.rapid` transfer and records it for `w`.
async fn submit_rapid_pick(
    state: &AppState,
    routes: &Routes,
    w: &Wanted,
    pick: &Pick,
    plan: RapidTransferPlan,
    budget: &mut Budget,
) -> Result<Submitted, String> {
    let Some((account_id, save_cid)) = routes.save.as_ref() else {
        return Ok(Submitted::Failed("请先设置 115 待整理目录".to_owned()));
    };
    let pending_cid = save_cid
        .parse::<u64>()
        .map_err(|_| "待整理目录无效".to_owned())?;
    let key = pick.key();
    let target = json!({ "account_id": account_id, "save_cid": save_cid });
    let channel = &pick.search_instance;
    let trimmed = match trim_plan(state, w, pick, plan).await {
        Ok((_, _, cost)) if !budget.settle(&channel.instance_slug, pick.cost, cost) => {
            Err(format!("实际需要 {cost} {}，超出上限", pick.unit))
        }
        trimmed => trimmed,
    };
    let episodes = trimmed
        .as_ref()
        .map_or(&pick.episodes, |(_, episodes, _)| episodes);
    let (subscription_id, media_item_id) = w.purpose.ids();
    let params = NewAcquisitionParams {
        subscription_id,
        media_item_id,
        season: w.season,
        episodes,
        release_name: &pick.candidate.title,
        size_bytes: pick
            .candidate
            .size_bytes
            .and_then(|s| i64::try_from(s).ok()),
        link: &key,
        info_hash: None,
        score: Some(pick.score),
        source: pick.candidate.source.as_deref(),
        downloader_plugin_id: RAPID_DOWNLOADER,
        downloader_instance_id: None,
        task_id: None,
        target: &target,
    };
    let id = AcquisitionRepo::create(state.db.pool(), &params)
        .await
        .map_err(|e| e.to_string())?;
    let label = describe(w, episodes, pick.is_pack);
    let queued = match trimmed {
        Err(err) => Err(err),
        Ok((plan, _, cost)) => {
            let work = w.work.key();
            let purchase = Purchase {
                cost,
                work: Some(&work),
            };
            match book(state, channel, &pick.candidate.title, purchase).await {
                Err(err) => Err(err),
                Ok(_) => enqueue_rapid_transfer(
                    state,
                    channel,
                    *account_id,
                    pending_cid,
                    &pick.candidate.title,
                    Some(id),
                    plan,
                )
                .await
                .map(|_| ()),
            }
        }
    };
    if let Err(err) = queued {
        tracing::warn!(release = %pick.candidate.title, error = %err, "rapid release not queued");
        let _ = AcquisitionRepo::finish(state.db.pool(), id, "failed", Some(&err)).await;
        return Ok(Submitted::Failed(err));
    }
    notify(
        state,
        Notification {
            topic: "subscription.updated".to_owned(),
            title: format!("已加入秒传队列{label}"),
            body: pick.candidate.title.clone(),
            poster_url: None,
            level: "info".to_owned(),
            card: None,
            digest: Vec::new(),
            requests: Vec::new(),
        },
    );
    Ok(Submitted::Yes)
}

/// Resolves, submits and records one chosen release, whose price `budget` already set aside.
pub(crate) async fn submit_pick(
    state: &AppState,
    routes: &Routes,
    w: &Wanted,
    pick: &Pick,
    budget: &mut Budget,
) -> Result<Submitted, String> {
    let pool = state.db.pool();
    let label = describe(w, &pick.episodes, pick.is_pack);
    let resolved = match link_of(state, w, pick).await {
        Err(ResolveError::Account(err)) => {
            tracing::warn!(release = %pick.candidate.title, error = %err, "release not unlocked");
            return Ok(Submitted::Refused(err));
        }
        Err(ResolveError::Release(err)) => Err(err),
        Ok(r) => Ok(r),
    };
    if let Ok(ResolvedRelease::Rapid(plan)) = resolved {
        return submit_rapid_pick(state, routes, w, pick, plan, budget).await;
    }
    let key = pick.key();
    let link = resolved.map(|r| match r {
        ResolvedRelease::Magnet(l) | ResolvedRelease::Share(l) => l,
        ResolvedRelease::Rapid(_) => unreachable!(),
    });
    let shared = match &link {
        Ok(l) => !l.starts_with("magnet:"),
        Err(_) => is_share(&pick.candidate),
    };
    let info_hash = pick
        .candidate
        .info_hash
        .clone()
        .or_else(|| link.as_deref().ok().and_then(magnet_hash))
        .or_else(|| magnet_hash(&key));
    let dl = routes.downloader.as_ref().filter(|_| !shared);
    let task = match (&link, dl, &routes.save) {
        (Err(e), _, _) => Err(e.clone()),
        (Ok(l), Some(dl), _) => submit(state, dl, l, "").await.map(Some),
        (Ok(l), None, Some(save)) if shared => save_share(state, save, l).await.map(|()| None),
        (Ok(_), None, _) if shared => Err("请先设置 115 待整理目录".to_owned()),
        (Ok(_), None, _) => Err("没有开启的下载插件".to_owned()),
    };
    let target = match (dl, &routes.save) {
        (Some(dl), _) => dl.target(),
        (None, Some((account_id, cid))) => json!({ "account_id": account_id, "save_cid": cid }),
        (None, None) => json!({}),
    };
    let (subscription_id, media_item_id) = w.purpose.ids();
    let params = NewAcquisitionParams {
        subscription_id,
        media_item_id,
        season: w.season,
        episodes: &pick.episodes,
        release_name: &pick.candidate.title,
        size_bytes: pick
            .candidate
            .size_bytes
            .and_then(|s| i64::try_from(s).ok()),
        // As the search plugin returned it, so a later run recognises it.
        link: &key,
        info_hash: info_hash.as_deref(),
        score: Some(pick.score),
        source: pick.candidate.source.as_deref(),
        downloader_plugin_id: dl.map_or(SHARE_DOWNLOADER, |d| d.instance().plugin_id.as_str()),
        downloader_instance_id: dl.map(|d| d.instance().id),
        task_id: task.as_ref().ok().and_then(Option::as_deref),
        target: &target,
    };
    let id = AcquisitionRepo::create(pool, &params)
        .await
        .map_err(|e| e.to_string())?;
    if let Err(err) = task {
        tracing::warn!(release = %pick.candidate.title, error = %err, "release not fetched");
        let _ = AcquisitionRepo::finish(pool, id, "failed", Some(&err)).await;
        return Ok(Submitted::Failed(err));
    }
    if shared {
        let _ = AcquisitionRepo::finish(pool, id, "done", None).await;
    }
    let verb = if shared { "已转存" } else { "开始下载" };
    notify(
        state,
        Notification {
            topic: "subscription.updated".to_owned(),
            title: format!("{verb}{label}"),
            body: pick.candidate.title.clone(),
            poster_url: None,
            level: "info".to_owned(),
            card: None,
            digest: Vec::new(),
            requests: Vec::new(),
        },
    );
    Ok(Submitted::Yes)
}

/// Searches for `w` and fetches the best of what is found; returns a note on the outcome.
pub(crate) async fn fetch_wanted(
    state: &AppState,
    channels: &Channels,
    routes: &Routes,
    w: &Wanted,
    max_submit: usize,
    report: &mut AcquireReport,
) -> Result<String, String> {
    report.searched += 1;
    let (found, search_error) = search_all(state, channels, w).await;
    let mut budget = Budget::load(state, channels, &w.work.key()).await?;
    let Chosen { picks, too_dear } = choose(state, w, channels, found, routes, &mut budget).await;
    let (mut taken, mut problem) = (0, None);
    let mut refused: HashSet<usize> = HashSet::new();
    for pick in picks {
        if report.submitted >= max_submit {
            break;
        }
        if refused.contains(&pick.rank) {
            continue;
        }
        match submit_pick(state, routes, w, &pick, &mut budget).await? {
            Submitted::Yes => {
                taken += 1;
                report.submitted += 1;
            }
            Submitted::Failed(err) => {
                report.failed += 1;
                problem = Some(err);
            }
            Submitted::Refused(err) => {
                report.failed += 1;
                problem = Some(err);
                refused.insert(pick.rank);
            }
        }
    }
    Ok(if taken > 0 {
        format!("已找到并获取 {taken} 个资源")
    } else if let Some(err) = problem {
        format!("找到资源但没能获取：{err}")
    } else if let Some((points, unit)) = too_dear {
        format!("找到的资源最低需要 {points} {unit}，超出渠道的消费上限")
    } else if let Some(err) = search_error {
        format!("搜索失败：{err}")
    } else {
        "没有找到符合条件的资源".to_owned()
    })
}

/// One work at a time, across the schedule, new subscriptions and the buttons: two runs side by
/// side would fetch, and pay for, the same release twice.
pub(crate) static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The channels and routes of an automatic run, or why it cannot start.
pub(crate) async fn automatic_run(
    state: &AppState,
) -> Result<Result<(Channels, Routes), String>, String> {
    let channels = Channels::load(state).await?;
    if channels.list.is_empty() {
        return Ok(Err("没有开启的搜索插件".to_owned()));
    }
    let channels = channels.automatic();
    if channels.list.is_empty() {
        return Ok(Err("资源渠道都已停用".to_owned()));
    }
    Ok(Routes::load(state)
        .await?
        .map(|routes| (channels, routes))
        .ok_or_else(|| NO_ROUTE.to_owned()))
}

/// Searches and fetches missing media for every searching subscription (or just `only`).
pub async fn acquire_missing(
    state: &AppState,
    only: Option<Uuid>,
    max_submit: usize,
) -> Result<AcquireReport, String> {
    let mut report = AcquireReport::default();
    let (channels, routes) = match automatic_run(state).await? {
        Ok(run) => run,
        Err(why) => {
            report.skipped = Some(why);
            return Ok(report);
        }
    };
    let pool = state.db.pool();
    let ids = match only {
        Some(id) => vec![id],
        None => DiscoverRepo::list_all_subscriptions(pool, Some("searching"))
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|s| s.id)
            .collect(),
    };

    for id in ids {
        if report.submitted >= max_submit {
            break;
        }
        let _turn = TURN.lock().await;
        // Read again: an earlier turn may have changed or finished it.
        let Some(sub) = DiscoverRepo::find_subscription_by_id(pool, id)
            .await
            .map_err(|e| e.to_string())?
        else {
            continue;
        };
        report.checked += 1;
        let note = match wanted_for(state, sub).await {
            Ok(w) => {
                Some(fetch_wanted(state, &channels, &routes, &w, max_submit, &mut report).await?)
            }
            Err(note) => note,
        };
        if let Some(note) = &note {
            let _ = DiscoverRepo::note_search(pool, id, note).await;
        }
        report.note = note;
    }
    if report.submitted > 0 || report.failed > 0 {
        state.event_bus.publish_admin(
            "acquisition.updated",
            json!({ "submitted": report.submitted }),
        );
    }
    Ok(report)
}

/// Starts looking for what a new subscription misses instead of waiting for the schedule.
pub(crate) fn acquire_soon(state: &AppState, id: Uuid) {
    let state = state.clone();
    tokio::spawn(async move {
        let note = match acquire_missing(&state, Some(id), DEFAULT_MAX_PER_RUN).await {
            Ok(report) => report.skipped,
            Err(err) => {
                tracing::warn!(subscription = %id, error = %err, "search for a new subscription failed");
                Some(err)
            }
        };
        if let Some(note) = note {
            let _ = DiscoverRepo::note_search(state.db.pool(), id, &note).await;
        }
        state.event_bus.publish_admin(
            "subscription.updated",
            json!({ "action": "searched", "subscription_id": id }),
        );
    });
}

/// The subscription, season and episodes a release taken by hand serves, so that automatic
/// downloads do not fetch them again meanwhile.
pub(crate) async fn served_by(
    state: &AppState,
    tmdb_id: i64,
    kind: &str,
    c: &ResourceCandidate,
) -> Option<(Uuid, Option<i32>, Vec<i32>)> {
    let pool = state.db.pool();
    let ids = DiscoverRepo::subscription_ids_by_external(pool, "tmdb", &[tmdb_id.to_string()])
        .await
        .ok()?;
    for (_, id) in ids {
        let Ok(Some(sub)) = DiscoverRepo::find_subscription_by_id(pool, id).await else {
            continue;
        };
        if sub.state != "searching" || (sub.media_kind == "movie") != (kind == "movie") {
            continue;
        }
        let w = Wanted::of(sub);
        // Picked from the results of this very work, whatever the release is called.
        if let Some((episodes, _)) = covered_episodes(&w, &c.title, true) {
            return Some((id, w.season, episodes));
        }
    }
    None
}

/// Where a finished download is organized from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum OrganizeTarget {
    Cloud {
        account_id: Uuid,
        cid: String,
        /// What `cid` holds, when it was made for one work.
        work: Option<ChosenWork>,
    },
    Local {
        dir: String,
    },
}

fn organize_target(a: &AcquisitionRecord) -> Option<OrganizeTarget> {
    if let (Some(account), Some(cid)) = (
        a.target.get("account_id").and_then(Value::as_str),
        a.target.get("save_cid").and_then(Value::as_str),
    ) {
        return Some(OrganizeTarget::Cloud {
            account_id: account.parse().ok()?,
            cid: cid.to_owned(),
            work: a
                .target
                .get("work")
                .and_then(|w| ChosenWork::deserialize(w).ok()),
        });
    }
    a.target
        .get("local_dir")
        .and_then(Value::as_str)
        .filter(|d| !d.trim().is_empty())
        .map(|d| OrganizeTarget::Local {
            dir: d.trim().to_owned(),
        })
}

async fn organize(state: &AppState, target: OrganizeTarget) {
    let scan = match target {
        OrganizeTarget::Cloud {
            account_id,
            cid,
            work,
        } => OrganizeScanRequest {
            source_mode: ScanSourceMode::P115Dir,
            action_mode: OrganizeActionMode::Organize,
            library_id: None,
            account_id: Some(account_id),
            remote_cid: Some(cid),
            local_dir: None,
            max_items: DEFAULT_SCAN_MAX_ITEMS,
            run_probe: None,
            share: None,
            work,
        },
        OrganizeTarget::Local { dir } => OrganizeScanRequest {
            source_mode: ScanSourceMode::LocalDir,
            action_mode: OrganizeActionMode::Organize,
            library_id: None,
            account_id: None,
            remote_cid: None,
            local_dir: Some(dir),
            max_items: DEFAULT_SCAN_MAX_ITEMS,
            run_probe: None,
            share: None,
            work: None,
        },
    };
    if let Err(err) =
        crate::routes::media::enqueue_scan_job(state, scan, ORGANIZE_DELAY_SECS, "acquisition")
            .await
    {
        tracing::warn!(error = ?err, "could not queue organizing a finished download");
    }
}

/// Download state reported for one acquisition.
enum Progress {
    Running(f32),
    Done,
    Failed(String),
    Missing,
}

async fn offline_progress(
    state: &AppState,
    items: &[&AcquisitionRecord],
) -> HashMap<Uuid, Progress> {
    let mut out = HashMap::new();
    let mut by_account: HashMap<Uuid, Vec<&AcquisitionRecord>> = HashMap::new();
    for a in items {
        if let Some(OrganizeTarget::Cloud { account_id, .. }) = organize_target(a) {
            by_account.entry(account_id).or_default().push(a);
        }
    }
    for (account_id, list) in by_account {
        let client = match state.storage_pool.client_for(account_id).await {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(error = %err, "cannot track 115 cloud downloads");
                continue;
            }
        };
        let mut wanted: HashSet<String> = list.iter().filter_map(|a| a.task_id.clone()).collect();
        let mut tasks = HashMap::new();
        let mut page = 1;
        while !wanted.is_empty() && page <= OFFLINE_MAX_PAGES {
            let Ok(result) = client.offline_tasks(page).await else {
                break;
            };
            for t in result.tasks {
                wanted.remove(&t.info_hash);
                tasks.insert(t.info_hash.clone(), t);
            }
            if page >= result.page_count {
                break;
            }
            page += 1;
        }
        for a in list {
            let progress = match a.task_id.as_ref().and_then(|h| tasks.get(h)) {
                None => Progress::Missing,
                Some(t) => match t.status {
                    OfflineTaskStatus::Done => Progress::Done,
                    OfflineTaskStatus::Failed => Progress::Failed("115 云下载失败".to_owned()),
                    #[allow(clippy::cast_possible_truncation)]
                    _ => Progress::Running(t.percent_done as f32),
                },
            };
            out.insert(a.id, progress);
        }
    }
    out
}

async fn plugin_progress(state: &AppState, a: &AcquisitionRecord) -> Option<Progress> {
    let inst_id = a.downloader_instance_id?;
    let task_id = a.task_id.as_deref()?;
    let inst = state
        .plugin_runtime
        .load_enabled(inst_id, None)
        .await
        .ok()?;
    let status = match state.plugin_runtime.download_status(&inst, task_id).await {
        Ok(s) => s,
        Err(err) => {
            tracing::warn!(plugin = %inst.display_name, error = %err, "download status failed");
            return None;
        }
    };
    #[allow(clippy::cast_possible_truncation)]
    let pct = status
        .get("progress")
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    Some(match status.get("state").and_then(Value::as_str) {
        Some("done") => Progress::Done,
        Some("failed") => Progress::Failed("下载器报告下载失败".to_owned()),
        Some("missing") => Progress::Missing,
        _ => Progress::Running(pct),
    })
}

/// Checks running downloads; finished ones are queued for organizing.
pub async fn track_downloads(state: &AppState) -> Result<TrackReport, String> {
    let pool = state.db.pool();
    let active: Vec<AcquisitionRecord> = AcquisitionRepo::list_active(pool)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|a| a.downloader_plugin_id != RAPID_DOWNLOADER)
        .collect();
    let mut report = TrackReport {
        active: active.len(),
        ..TrackReport::default()
    };
    if active.is_empty() {
        return Ok(report);
    }
    let (cloud, plugins): (Vec<&AcquisitionRecord>, Vec<&AcquisitionRecord>) = active
        .iter()
        .partition(|a| a.downloader_plugin_id == OFFLINE115_PLUGIN_ID);
    let mut progress = offline_progress(state, &cloud).await;
    for a in plugins {
        if let Some(p) = plugin_progress(state, a).await {
            progress.insert(a.id, p);
        }
    }

    let now = OffsetDateTime::now_utc();
    let mut targets: HashSet<OrganizeTarget> = HashSet::new();
    let mut moved = false;
    for a in &active {
        let outcome = match progress.remove(&a.id) {
            Some(Progress::Running(pct)) => {
                if (pct - a.progress).abs() >= 0.1
                    && AcquisitionRepo::set_progress(pool, a.id, pct).await.is_ok()
                {
                    moved = true;
                }
                continue;
            }
            Some(Progress::Done) => Ok(()),
            Some(Progress::Failed(msg)) => Err(msg),
            Some(Progress::Missing) if now - a.created_at > MISSING_TASK_GRACE => {
                Err("下载任务已不在下载器的任务列表里".to_owned())
            }
            Some(Progress::Missing) | None => continue,
        };
        match outcome {
            Ok(()) => {
                if AcquisitionRepo::finish(pool, a.id, "done", None)
                    .await
                    .unwrap_or(false)
                {
                    report.done += 1;
                    if let Some(t) = organize_target(a) {
                        targets.insert(t);
                    }
                }
            }
            Err(msg) => {
                if AcquisitionRepo::finish(pool, a.id, "failed", Some(&msg))
                    .await
                    .unwrap_or(false)
                {
                    report.failed += 1;
                    notify(
                        state,
                        Notification {
                            topic: "subscription.updated".to_owned(),
                            title: format!(
                                "下载失败：{}",
                                a.subscription_title.as_deref().unwrap_or(&a.release_name)
                            ),
                            body: format!("{}\n{msg}", a.release_name),
                            poster_url: None,
                            level: "warning".to_owned(),
                            card: None,
                            digest: Vec::new(),
                            requests: Vec::new(),
                        },
                    );
                }
            }
        }
    }
    for t in targets {
        organize(state, t).await;
    }
    if moved || report.done > 0 || report.failed > 0 {
        state.event_bus.publish_admin(
            "acquisition.updated",
            json!({ "done": report.done, "failed": report.failed }),
        );
    }
    Ok(report)
}

/// Polls running downloads, and refreshes subscriptions whenever media was indexed, however it
/// got into the library, so that they can complete.
pub fn spawn_acquisition_tracker(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        let mut events = state.event_bus.subscribe();
        let mut deadline = tokio::time::Instant::now();
        let mut refresh_at: Option<tokio::time::Instant> = None;
        loop {
            tokio::select! {
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                ev = events.recv() => match ev {
                    // A new download was submitted: look at it shortly instead of minutes later.
                    Ok(e) if e.event == "acquisition.updated" && e.data.get("submitted").is_some() => {
                        deadline = deadline.min(tokio::time::Instant::now() + SUBMITTED_TRACK_DELAY);
                    }
                    Ok(e) if e.event == "media.indexed" => {
                        refresh_at.get_or_insert(tokio::time::Instant::now() + REFRESH_DELAY);
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    _ => {}
                },
                () = tokio::time::sleep_until(refresh_at.unwrap_or(deadline)), if refresh_at.is_some() => {
                    refresh_at = None;
                    if let Err(err) = crate::routes::discover::refresh_all_subscriptions(&state).await {
                        tracing::warn!(error = %err, "subscription refresh after indexing failed");
                    }
                }
                () = tokio::time::sleep_until(deadline) => {
                    let mut next = TRACK_INTERVAL;
                    match track_downloads(&state).await {
                        Ok(r) if r.active > r.done + r.failed => next = ACTIVE_TRACK_INTERVAL,
                        Ok(_) => {}
                        Err(err) => tracing::warn!(error = %err, "download tracking failed"),
                    }
                    deadline = tokio::time::Instant::now() + next;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnet_hash_reads_hex_and_base32() {
        assert_eq!(
            magnet_hash("magnet:?dn=x&xt=urn:btih:ABCDEFABCDEFABCDEFABCDEFABCDEFABCDEFABCD"),
            Some("abcdefabcdefabcdefabcdefabcdefabcdefabcd".to_owned())
        );
        // base32 of 20 zero bytes
        assert_eq!(
            magnet_hash("magnet:?xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
            Some("0".repeat(40))
        );
        assert_eq!(magnet_hash("http://x/y.torrent"), None);
    }

    fn wanted(kind: &str, season: Option<i32>, eps: &[i32]) -> Wanted {
        Wanted {
            work: Work {
                kind: kind.to_owned(),
                source: "tmdb".to_owned(),
                external_id: "1".to_owned(),
                title: "沙丘".to_owned(),
                original_title: Some("Dune".to_owned()),
                year: Some(2021),
            },
            purpose: Purpose::Subscription(Uuid::nil()),
            season,
            episodes: eps.to_vec(),
            tried: HashSet::new(),
            held: HeldScores::new(),
        }
    }

    #[test]
    fn release_names_are_matched_to_wanted_episodes() {
        let tv = wanted("tv", Some(1), &[3, 4]);
        assert_eq!(
            covered_episodes(&tv, "Dune.S01E03.1080p.WEB-DL.H264-GRP", false),
            Some((vec![3], false))
        );
        assert_eq!(
            covered_episodes(&tv, "Dune.S01E02.1080p.WEB-DL", false),
            None
        );
        assert_eq!(
            covered_episodes(&tv, "Dune.S02E03.1080p.WEB-DL", false),
            None
        );
        assert_eq!(
            covered_episodes(&tv, "Other.Show.S01E03.1080p", false),
            None
        );
        assert_eq!(
            covered_episodes(&tv, "Dune.S01.Complete.1080p.BluRay", false),
            Some((vec![3, 4], true))
        );

        let movie = wanted("movie", None, &[]);
        assert_eq!(
            covered_episodes(&movie, "Dune.2021.2160p.UHD.BluRay.x265", false),
            Some((Vec::new(), false))
        );
        assert_eq!(
            covered_episodes(&movie, "Dune.1984.1080p.BluRay", false),
            None
        );
    }

    #[test]
    fn releases_listed_by_id_need_no_title_but_still_a_season() {
        let movie = wanted("movie", None, &[]);
        assert!(covered_episodes(&movie, "4K 杜比视界 内封简中", true).is_some());
        assert_eq!(
            covered_episodes(&movie, "Dune.1984.1080p.BluRay", true),
            None
        );

        let tv = wanted("tv", Some(2), &[1, 2]);
        assert_eq!(covered_episodes(&tv, "全集 4K 内封简中", true), None);
        assert_eq!(covered_episodes(&tv, "S01 2160p WEB-DL", true), None);
        assert_eq!(
            covered_episodes(&tv, "S02 2160p WEB-DL", true),
            Some((vec![1, 2], true))
        );
    }

    fn offer(episodes: &[i32], is_pack: bool, score: i32, cost: u32) -> Offer {
        Offer {
            channel: "a".to_owned(),
            rank: 0,
            episodes: episodes.to_vec(),
            is_pack,
            score,
            cost,
            seeders: None,
        }
    }

    #[test]
    fn quality_wins_and_points_decide_between_close_releases() {
        let movie = |offers: &[(i32, u32)], per_release| {
            let offers: Vec<Offer> = offers
                .iter()
                .map(|&(score, cost)| offer(&[], false, score, cost))
                .collect();
            select(&offers, None, 70, &mut Budget::agreed("a", per_release))
        };
        assert_eq!(movie(&[(610, 8), (560, 0)], 10), (vec![1], None), "close");
        assert_eq!(movie(&[(610, 8), (540, 0)], 10), (vec![0], None), "apart");
        assert_eq!(movie(&[(580, 3), (610, 3)], 10), (vec![1], None), "tie");
        // The release over the limit does not set the bar for the others.
        assert_eq!(
            movie(&[(700, 20), (610, 8), (560, 2)], 10),
            (vec![2], Some(0))
        );
        assert_eq!(movie(&[(610, 8), (400, 5)], 0), (vec![], Some(1)));
    }

    #[test]
    fn the_preferred_channel_wins_between_close_releases() {
        let from = |channel: &str, rank, score, cost| Offer {
            channel: channel.to_owned(),
            rank,
            ..offer(&[], false, score, cost)
        };
        let pick = |offers: &[Offer]| select(offers, None, 70, &mut Budget::agreed("a", 5)).0;
        let (first, free) = (from("a", 0, 560, 5), from("b", 1, 600, 0));
        assert_eq!(pick(&[free, first]), vec![1], "worth its points");
        assert_eq!(
            pick(&[from("b", 1, 640, 0), from("a", 0, 560, 0)]),
            vec![0],
            "clearly better quality still comes first"
        );
        assert_eq!(
            pick(&[from("b", 1, 560, 0), from("a", 0, 560, 6)]),
            vec![0],
            "over the limit of its channel"
        );
    }

    fn eval(score: i32) -> WashingEvaluation {
        WashingEvaluation {
            score,
            excluded: false,
            excluded_reason: None,
            meets_min_accept: true,
            stop_upgrade_score: 900,
            min_upgrade_delta: 70,
        }
    }

    #[test]
    fn upgrades_cover_new_episodes_and_clearly_better_ones() {
        let mut w = wanted("tv", Some(1), &[1, 2, 3, 4, 5]);
        w.held = HashMap::from([
            (1, (500, false)),
            (2, (560, false)),
            (3, (500, true)),
            (4, (900, false)),
        ]);
        assert_eq!(w.gains(&[1, 2, 3, 4, 5], &eval(600)), Some(vec![1, 5]));
        assert_eq!(w.gains(&[2, 3], &eval(600)), None);

        let mut film = wanted("movie", None, &[]);
        film.held = HashMap::from([(FILM_SLOT, (500, false))]);
        assert_eq!(film.gains(&[], &eval(570)), Some(vec![]));
        assert_eq!(film.gains(&[], &eval(569)), None);
    }

    fn rapid_file(name: &str, episode: Option<u32>) -> RapidTransferFile {
        serde_json::from_value(json!({
            "file_name": name, "sha1": name, "size_bytes": 1, "episode_number": episode
        }))
        .unwrap()
    }

    #[test]
    fn only_needed_files_of_a_pack_are_sent() {
        let mut w = wanted("tv", Some(1), &[1, 2, 3]);
        let files = [
            rapid_file("a", Some(1)),
            rapid_file("Dune.S01E02.mkv", None),
            rapid_file("Dune.S02E03.mkv", None),
            rapid_file("Dune.S01E04.mkv", None),
        ];
        let any = [None, None, None, None];
        let sent = |keep: &[&str], eps: &[i32]| {
            Some((keep.iter().map(|k| (*k).to_owned()).collect(), eps.to_vec()))
        };
        assert_eq!(
            needed_files(&w, &[1, 2, 3], &files, &any),
            sent(&["a", "Dune.S01E02.mkv"], &[1, 2])
        );
        assert_eq!(needed_files(&w, &[7], &files, &any), None);
        assert_eq!(
            needed_files(&w, &[7], &[rapid_file("extras.mkv", None)], &[None]),
            sent(&["extras.mkv"], &[7]),
            "nothing says which episode it is"
        );

        w.held = HashMap::from([(1, (500, false)), (2, (500, false))]);
        let evals = [Some(eval(500)), Some(eval(600)), None, None];
        assert_eq!(
            needed_files(&w, &[1, 2], &files, &evals),
            sent(&["Dune.S01E02.mkv"], &[2]),
            "a file whose own name is no better stays out"
        );
    }

    #[test]
    fn rapid_packs_are_priced_by_the_files_taken() {
        let c = |delivery: &str| -> ResourceCandidate {
            serde_json::from_value(json!({
                "id": "r", "title": "Dune S01",
                "extra": { "delivery": delivery, "unlock_points": 12, "file_count": 12 }
            }))
            .unwrap()
        };
        assert_eq!(price_for(&c("p115_rapid"), 2), Some(2));
        assert_eq!(price_for(&c("p115_rapid"), 0), Some(12), "a film");
        assert_eq!(price_for(&c("p115_rapid"), 30), Some(12));
        assert_eq!(price_for(&c("p115_share"), 2), Some(12), "sold whole");
    }

    #[test]
    fn season_packs_are_priced_per_episode() {
        let eps = [1, 2, 3, 4];
        let offers = [
            offer(&[1], false, 560, 3),
            offer(&[2], false, 560, 3),
            offer(&eps, true, 560, 8),
        ];
        let pick = |offers: &[Offer], wanted: &[i32]| {
            select(offers, Some(wanted), 70, &mut Budget::agreed("a", 10)).0
        };
        assert_eq!(pick(&offers, &eps), vec![2]);
        assert_eq!(pick(&offers[..2], &eps), vec![0, 1]);
        let one = [offer(&[1], false, 560, 3), offer(&[1], true, 560, 8)];
        assert_eq!(pick(&one, &[1]), vec![0], "one episode missing");
    }

    #[test]
    fn withheld_releases_are_scored_by_their_fields() {
        let c: ResourceCandidate = serde_json::from_value(json!({
            "id": "a", "title": "沙丘 2160p", "resolution": "2160p", "source": "WEB-DL",
            "extra": { "pan": "115", "unlock_points": 3 }
        }))
        .unwrap();
        assert_eq!(scored_name(&c), "沙丘 2160p WEB-DL");
        assert!(is_share(&c) && listed_by_id(&wanted("movie", None, &[]).work, &c));

        let magnet: ResourceCandidate = serde_json::from_value(json!({
            "id": "b", "title": "Dune", "source": "Mikan", "link": "magnet:?xt=urn:btih:00"
        }))
        .unwrap();
        assert_eq!(scored_name(&magnet), "Dune");
        assert!(!is_share(&magnet));
        assert!(!is_rapid(&magnet));

        let rapid: ResourceCandidate = serde_json::from_value(json!({
            "id": "r", "title": "沙丘 2160p", "resolution": "2160p", "source": "Shared",
            "extra": { "pan": "115", "delivery": "p115_rapid", "unlock_points": 1 }
        }))
        .unwrap();
        assert!(is_rapid(&rapid));
        assert!(!is_share(&rapid));
        assert_eq!(unlock_cost(&rapid), Some(1));
    }
}
