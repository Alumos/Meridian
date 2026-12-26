//! Version quality across the library: acquisition precheck and stock recompute against the
//! washing gate (`FR-04`), and the confirm-before-delete duplicate cleanup plan (`FR-03`).

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use meridian_db::{
    CurrentBodyRow, DedupFileRow, FileBodyRow, FileOwnerRow, ItemIdentityRow, MediaRepo,
    OrganizeRepo, QualityRepo, RecognitionRuleRepo, ShareRepo, SkippedSourceRow, SlotFileRow,
};
use meridian_storage::{ProtectedCidSet, StorageError};
use p115_core::P115Error;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::delete::stop_cloud;
use crate::error::MediaError;
use crate::naming::{UpgradeVerdict, WashingEvaluation, compute_washing_score, decide_upgrade};
use crate::organizer::MediaPipelineService;
use crate::recognize::{ExternalAnchor, MediaKindHint, MediaSpecTags, ParsedMedia};
use crate::recognize::{loose_title, parse_media_filename};

/// Most release names one precheck call accepts.
pub const MAX_PRECHECK_ITEMS: usize = 500;
/// Hidden folder (skipped by local scans) that receives local copies removed by a dedup plan.
const LOCAL_RECYCLE_DIR: &str = ".meridian-recycle";
/// Most 115 ids one recycle call carries during dedup cleanup.
const DEDUP_CLOUD_BATCH: usize = 100;

/// One release name to precheck, with the folder it sits in when known.
#[derive(Debug, Clone, Deserialize)]
pub struct PrecheckCandidate {
    pub name: String,
    #[serde(default)]
    pub parent: Option<String>,
}

/// Library work a precheck matched.
#[derive(Debug, Clone, Serialize)]
pub struct PrecheckMatch {
    pub media_item_id: Uuid,
    pub title: String,
    pub release_year: Option<i16>,
    pub media_kind: String,
}

/// Precheck verdict for one release name.
#[derive(Debug, Clone, Serialize)]
pub struct PrecheckResult {
    pub name: String,
    pub verdict: UpgradeVerdict,
    pub admits: bool,
    pub score: i32,
    pub meets_min_accept: bool,
    /// Score with the thresholds of the active preset, to compare it with other versions.
    #[serde(skip)]
    pub evaluation: WashingEvaluation,
    pub held_score: Option<i32>,
    pub held_path: Option<String>,
    pub matched: Option<PrecheckMatch>,
    pub reason: String,
}

/// Result of re-scoring every current file under the active washing preset.
#[derive(Debug, Clone, Serialize)]
pub struct WashingRecomputeReport {
    pub scanned: usize,
    pub changed: u64,
    pub raised: usize,
    pub lowered: usize,
    pub stop_upgrade_score: i32,
    pub pending_before: i64,
    pub pending_after: i64,
}

/// Why a copy is proposed for removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DedupOrigin {
    /// An older version replaced by a washing upgrade but still on disk / in the drive.
    Superseded,
    /// A second current file in the same slot.
    Parallel,
    /// A copy skipped at ingest (worse or identical) whose source file is still there.
    SkippedSource,
}

/// One copy a dedup plan proposes to remove.
#[derive(Debug, Clone, Serialize)]
pub struct DedupEntry {
    /// `file:<media_file_id>` or `log:<organize_log_id>`; pass it back to execute.
    pub key: String,
    pub origin: DedupOrigin,
    pub path: String,
    pub storage: &'static str,
    pub washing_score: Option<i32>,
    pub size_bytes: Option<i64>,
}

/// The version a dedup group keeps.
#[derive(Debug, Clone, Serialize)]
pub struct DedupKeep {
    pub file_id: Uuid,
    pub path: String,
    pub washing_score: i32,
    pub manual_locked: bool,
    pub size_bytes: i64,
}

/// Copies of one slot (a movie, or one episode): the version kept and those to remove.
#[derive(Debug, Clone, Serialize)]
pub struct DedupGroup {
    pub media_item_id: Uuid,
    pub title: String,
    pub release_year: Option<i16>,
    pub media_kind: String,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub keep: DedupKeep,
    pub remove: Vec<DedupEntry>,
}

/// Duplicate cleanup plan. Computing it never touches storage.
#[derive(Debug, Clone, Serialize)]
pub struct DedupPlan {
    pub groups: Vec<DedupGroup>,
    pub total_remove: usize,
    pub reclaim_bytes: i64,
}

/// Outcome of one confirmed dedup entry.
#[derive(Debug, Clone, Serialize)]
pub struct DedupExecItem {
    pub key: String,
    pub ok: bool,
    pub error: Option<String>,
}

/// Physical body of a copy to remove.
#[derive(Debug, Clone)]
enum Body {
    Cloud {
        account_id: Uuid,
        remote_id: String,
    },
    Local(String),
    /// A file of someone else's share: there are only library records to remove.
    Share {
        account_id: Uuid,
        remote_id: String,
    },
    /// Nothing left to delete besides library records (e.g. a `.strm`-only leftover).
    None,
}

#[derive(Debug, Clone)]
enum CleanupTarget {
    File {
        file_id: Uuid,
        log_id: Option<Uuid>,
        body: Body,
    },
    Source {
        source: SkippedSourceRow,
        body: Body,
    },
}

/// Recycles `ids` through `delete` in batches of `batch`; returns the ids that failed with why.
///
/// A batch failing with an API or not-found error is split in halves and retried, so one bad id
/// costs about `2·log2(batch)` extra calls instead of one call per id. A single id already gone
/// counts as done. A risk or session signal fails everything not yet sent.
async fn recycle_in_batches<F, Fut>(ids: &[u64], batch: usize, mut delete: F) -> Vec<(u64, String)>
where
    F: FnMut(&[u64]) -> Fut,
    Fut: std::future::Future<Output = Result<(), StorageError>>,
{
    let mut failed = Vec::new();
    let mut stopped: Option<String> = None;
    let mut stack: Vec<&[u64]> = ids.chunks(batch.max(1)).rev().collect();
    while let Some(part) = stack.pop() {
        if let Some(err) = &stopped {
            failed.extend(part.iter().map(|&id| (id, err.clone())));
            continue;
        }
        let err = match delete(part).await {
            Ok(()) => continue,
            Err(StorageError::P115(P115Error::DirectoryNotFound { cid })) if part == [cid] => {
                continue;
            }
            Err(StorageError::P115(
                P115Error::ApiError { .. } | P115Error::DirectoryNotFound { .. },
            )) if part.len() > 1 => {
                let (head, tail) = part.split_at(part.len() / 2);
                stack.push(tail);
                stack.push(head);
                continue;
            }
            Err(err) => err,
        };
        let stop = matches!(&err, StorageError::P115(e) if stop_cloud(e));
        let err = MediaError::from(err).to_string();
        failed.extend(part.iter().map(|&id| (id, err.clone())));
        if stop {
            stopped = Some(err);
        }
    }
    failed
}

impl CleanupTarget {
    fn body(&self) -> &Body {
        match self {
            Self::File { body, .. } | Self::Source { body, .. } => body,
        }
    }
}

type SlotKey = (Uuid, Option<Uuid>, String);
/// Current files of a work plus `(season, episode_count)` of its seasons.
type SlotHoldings = (Vec<SlotFileRow>, Vec<(i32, i32)>);

impl MediaPipelineService {
    /// Prechecks release names against the library and the active washing gate, without any
    /// network call: matching is by explicit id anchors, else by title and year.
    pub async fn precheck_releases(
        &self,
        candidates: &[PrecheckCandidate],
    ) -> Result<Vec<PrecheckResult>, MediaError> {
        let presets = self.load_active_presets().await?;
        let rules = RecognitionRuleRepo::list_enabled(&self.db_pool).await?;
        let items = QualityRepo::list_item_identities(&self.db_pool).await?;
        let mut slot_cache: HashMap<Uuid, SlotHoldings> = HashMap::new();
        let mut out = Vec::with_capacity(candidates.len());

        for cand in candidates {
            let name = cand.name.trim();
            let rule_out = self.rule_engine.apply(name, &rules)?;
            let parsed =
                parse_media_filename(&rule_out.transformed_name, cand.parent.as_deref(), None);
            let mut eval = compute_washing_score(&presets.washing, name, &parsed.spec_tags);
            eval.excluded |= rule_out.excluded;
            let mut result = PrecheckResult {
                name: cand.name.clone(),
                verdict: UpgradeVerdict::New,
                admits: true,
                score: eval.score,
                meets_min_accept: eval.meets_min_accept,
                evaluation: eval.clone(),
                held_score: None,
                held_path: None,
                matched: None,
                reason: String::new(),
            };
            if eval.excluded {
                result.verdict = UpgradeVerdict::Excluded;
                result.admits = false;
                result.reason = rule_out
                    .excluded_by
                    .map(|r| format!("命中自定义排除规则：{r}"))
                    .or(eval.excluded_reason.clone())
                    .unwrap_or_else(|| "命中排除词".to_owned());
                out.push(result);
                continue;
            }

            let item = match match_library_item(&parsed, &items) {
                ItemMatch::None => {
                    "库内未找到对应作品".clone_into(&mut result.reason);
                    out.push(result);
                    continue;
                }
                ItemMatch::Ambiguous => {
                    "库内有多部同名作品，无法自动判定".clone_into(&mut result.reason);
                    out.push(result);
                    continue;
                }
                ItemMatch::One(item) => item,
            };
            result.matched = Some(PrecheckMatch {
                media_item_id: item.id,
                title: item.title.clone(),
                release_year: item.release_year,
                media_kind: item.media_kind.clone(),
            });

            if let Entry::Vacant(slot) = slot_cache.entry(item.id) {
                let files = QualityRepo::list_current_slot_files(&self.db_pool, item.id).await?;
                let seasons =
                    QualityRepo::list_season_episode_counts(&self.db_pool, item.id).await?;
                slot.insert((files, seasons));
            }
            let (files, seasons) = &slot_cache[&item.id];
            let held = held_versions(&parsed, item.media_kind == "movie", files, seasons);
            apply_held(&mut result, &eval, &held);
            out.push(result);
        }
        Ok(out)
    }

    /// Score from which a held version is no longer upgraded.
    pub async fn stop_upgrade_score(&self) -> Result<i32, MediaError> {
        let presets = self.load_active_presets().await?;
        Ok(
            compute_washing_score(&presets.washing, "", &MediaSpecTags::default())
                .stop_upgrade_score,
        )
    }

    /// Re-scores every current file from its stored spec tags under the active washing preset.
    pub async fn recompute_washing(&self) -> Result<WashingRecomputeReport, MediaError> {
        let presets = self.load_active_presets().await?;
        let stop = compute_washing_score(&presets.washing, "", &MediaSpecTags::default())
            .stop_upgrade_score;
        let pending_before = QualityRepo::count_washing_pending(&self.db_pool, stop).await?;
        let rows = QualityRepo::list_rescore_files(&self.db_pool).await?;

        let (mut ids, mut scores) = (Vec::new(), Vec::new());
        let (mut raised, mut lowered) = (0, 0);
        for row in &rows {
            let tags: MediaSpecTags =
                serde_json::from_value(row.spec_tags.clone()).unwrap_or_default();
            let name = row
                .source_name
                .clone()
                .unwrap_or_else(|| file_name_of(&row.local_or_strm_path).to_owned());
            let score = compute_washing_score(&presets.washing, &name, &tags).score;
            if score != row.washing_score {
                if score > row.washing_score {
                    raised += 1;
                } else {
                    lowered += 1;
                }
                ids.push(row.id);
                scores.push(score);
            }
        }
        let changed = QualityRepo::update_washing_scores(&self.db_pool, &ids, &scores).await?;
        let pending_after = QualityRepo::count_washing_pending(&self.db_pool, stop).await?;
        Ok(WashingRecomputeReport {
            scanned: rows.len(),
            changed,
            raised,
            lowered,
            stop_upgrade_score: stop,
            pending_before,
            pending_after,
        })
    }

    /// Builds the duplicate cleanup plan. Read-only: nothing is deleted here.
    pub async fn dedup_plan(&self) -> Result<DedupPlan, MediaError> {
        Ok(self.build_dedup_plan().await?.0)
    }

    /// Removes the confirmed entries of a freshly computed plan; keys no longer in the plan fail.
    ///
    /// 115 copies are recycled in batches first (one write call per batch instead of per copy, so
    /// a few hundred entries stay well within a request), then local copies and library records
    /// are handled per entry.
    pub async fn execute_dedup(&self, keys: &[String]) -> Result<Vec<DedupExecItem>, MediaError> {
        let (_, targets) = self.build_dedup_plan().await?;
        let cloud_failed = self.recycle_dedup_cloud(keys, &targets).await;
        let mut out = Vec::with_capacity(keys.len());
        for key in keys {
            let result = match (targets.get(key), cloud_failed.get(key.as_str())) {
                (None, _) => Err(MediaError::SafetyBlocked(
                    "该条目已不在当前清理计划中（可能已处理或状态已变化）".to_owned(),
                )
                .to_string()),
                (Some(_), Some(err)) => Err(err.clone()),
                (Some(target), None) => self
                    .finish_cleanup(key, target)
                    .await
                    .map_err(|e| e.to_string()),
            };
            out.push(DedupExecItem {
                key: key.clone(),
                ok: result.is_ok(),
                error: result.err(),
            });
        }
        Ok(out)
    }

    /// Recycles the 115 bodies of `keys` in batches per account; returns the keys that failed.
    ///
    /// A failed batch is split in halves and retried, so one bad id costs a few extra calls
    /// rather than one call per copy. A risk or session signal stops the rest of that account.
    async fn recycle_dedup_cloud<'k>(
        &self,
        keys: &'k [String],
        targets: &HashMap<String, CleanupTarget>,
    ) -> HashMap<&'k str, String> {
        let mut failed: HashMap<&'k str, String> = HashMap::new();
        let mut by_account: HashMap<Uuid, BTreeMap<u64, Vec<&'k str>>> = HashMap::new();
        for key in keys {
            if let Some(Body::Cloud {
                account_id,
                remote_id,
            }) = targets.get(key).map(CleanupTarget::body)
            {
                match remote_id.trim().parse::<u64>() {
                    Ok(id) if id != 0 => by_account
                        .entry(*account_id)
                        .or_default()
                        .entry(id)
                        .or_default()
                        .push(key),
                    _ => {
                        failed.insert(key, format!("无效的 115 文件 ID：{remote_id}"));
                    }
                }
            }
        }

        for (account, ids) in by_account {
            let mut fail = |id: u64, err: &str| {
                for key in &ids[&id] {
                    failed.insert(key, err.to_owned());
                }
            };
            let guard =
                match ProtectedCidSet::build(&self.db_pool, &self.storage_pool, account).await {
                    Ok(guard) => guard,
                    Err(err) => {
                        let err = MediaError::from(err).to_string();
                        for &id in ids.keys() {
                            fail(id, &err);
                        }
                        continue;
                    }
                };
            let mut deletable = Vec::with_capacity(ids.len());
            for &id in ids.keys() {
                match guard.assert_deletable(id) {
                    Ok(()) => deletable.push(id),
                    Err(err) => fail(id, &MediaError::from(err).to_string()),
                }
            }

            let fs = &self.p115_fs;
            let guard = &guard;
            let errors = recycle_in_batches(&deletable, DEDUP_CLOUD_BATCH, |part| {
                let raw: Vec<String> = part.iter().map(u64::to_string).collect();
                async move {
                    fs.delete_items_checked(account, &raw, guard)
                        .await
                        .map(|_| ())
                }
            })
            .await;
            for (id, err) in errors {
                fail(id, &err);
            }
        }
        failed
    }

    /// Removes the local body (if any) and the library records of one entry whose 115 body, if
    /// any, is already recycled.
    async fn finish_cleanup(&self, key: &str, target: &CleanupTarget) -> Result<(), MediaError> {
        if let Body::Local(path) = target.body() {
            self.recycle_local(path, key)?;
        }

        let note = "已按重复清理计划移除该副本";
        match target {
            CleanupTarget::File {
                file_id,
                log_id,
                body,
            } => {
                let log = match log_id {
                    Some(id) => OrganizeRepo::get(&self.db_pool, *id).await?,
                    None => None,
                };
                if let Some(log) = log {
                    self.detach_log_result(&log).await?;
                    OrganizeRepo::mark_deduplicated(&self.db_pool, log.id, note).await?;
                } else {
                    MediaRepo::delete_media_file_and_orphans(&self.db_pool, *file_id).await?;
                }
                if let Body::Share {
                    account_id,
                    remote_id,
                } = body
                {
                    ShareRepo::delete_unused_node(&self.db_pool, *account_id, remote_id).await?;
                }
            }
            CleanupTarget::Source { source, .. } => {
                OrganizeRepo::mark_deduplicated(&self.db_pool, source.id, note).await?;
                OrganizeRepo::mark_source_deduplicated(
                    &self.db_pool,
                    source.source_remote_id.as_deref(),
                    &source.source_path,
                    note,
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Moves a local copy into `<its folder>/.meridian-recycle/<date>-<key>/` (same file system).
    fn recycle_local(&self, path: &str, key: &str) -> Result<(), MediaError> {
        let parent = Path::new(path)
            .parent()
            .ok_or_else(|| MediaError::SafetyBlocked(format!("无效的本地路径：{path}")))?;
        let parent = self
            .local_fs
            .ensure_dir_in_sandbox(&parent.display().to_string())?;
        let tag = key.rsplit(':').next().unwrap_or(key);
        let short = tag.get(tag.len().saturating_sub(8)..).unwrap_or(tag);
        let bin = parent
            .join(LOCAL_RECYCLE_DIR)
            .join(format!("{}-{short}", OffsetDateTime::now_utc().date()));
        std::fs::create_dir_all(&bin).map_err(|e| {
            MediaError::SafetyBlocked(format!("无法创建回收目录 {}：{e}", bin.display()))
        })?;
        self.local_fs
            .move_items(&[path.to_owned()], &bin.display().to_string())?;
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    async fn build_dedup_plan(
        &self,
    ) -> Result<(DedupPlan, HashMap<String, CleanupTarget>), MediaError> {
        let crowded = QualityRepo::list_crowded_slot_files(&self.db_pool).await?;
        let skipped = OrganizeRepo::list_skipped_sources(&self.db_pool).await?;
        let bodies = QualityRepo::list_current_bodies(&self.db_pool).await?;
        let crowded_ids: Vec<Uuid> = crowded.iter().map(|f| f.id).collect();
        let owner: HashMap<Uuid, FileOwnerRow> =
            OrganizeRepo::list_file_owners(&self.db_pool, &crowded_ids)
                .await?
                .into_iter()
                .map(|o| (o.media_file_id, o))
                .collect();

        // Slots with more than one file: keep the locked / best / newest current one.
        let mut slots: HashMap<SlotKey, Vec<&DedupFileRow>> = HashMap::new();
        let mut slot_order: Vec<SlotKey> = Vec::new();
        for f in &crowded {
            let k = (f.media_item_id, f.episode_id, f.version_slot.clone());
            if !slots.contains_key(&k) {
                slot_order.push(k.clone());
            }
            slots.entry(k).or_default().push(f);
        }
        let mut groups: Vec<DedupGroup> = Vec::new();
        let mut group_of: HashMap<SlotKey, usize> = HashMap::new();
        let mut removing: Vec<(usize, &DedupFileRow, DedupOrigin)> = Vec::new();
        for k in &slot_order {
            let files = &slots[k];
            let Some(keep) = files
                .iter()
                .filter(|f| f.is_current)
                .max_by_key(|f| (f.manual_locked, f.washing_score, f.created_at))
            else {
                continue;
            };
            group_of.insert(k.clone(), groups.len());
            groups.push(new_group(keep));
            for f in files.iter().filter(|f| f.id != keep.id) {
                let origin = if f.is_current {
                    DedupOrigin::Parallel
                } else {
                    DedupOrigin::Superseded
                };
                removing.push((groups.len() - 1, f, origin));
            }
        }
        let removed_ids: HashSet<Uuid> = removing.iter().map(|(_, f, _)| f.id).collect();
        let in_use = InUse::new(&bodies, &removed_ids);

        let mut targets: HashMap<String, CleanupTarget> = HashMap::new();
        for (gi, f, origin) in removing {
            let owned_by = owner.get(&f.id);
            let body = file_body(f, owned_by.map(|o| o.source_path.as_str()));
            if in_use.blocks(&body) {
                continue;
            }
            let key = format!("file:{}", f.id);
            groups[gi].remove.push(DedupEntry {
                key: key.clone(),
                origin,
                path: match &body {
                    Body::Local(p) => p.clone(),
                    _ => f.local_or_strm_path.clone(),
                },
                storage: body.storage(),
                washing_score: Some(f.washing_score),
                size_bytes: Some(f.size_bytes),
            });
            targets.insert(
                key,
                CleanupTarget::File {
                    file_id: f.id,
                    log_id: owned_by.map(|o| o.log_id),
                    body,
                },
            );
        }

        // Copies skipped at ingest whose source is still around.
        let pointed: Vec<Uuid> = skipped
            .iter()
            .map(|l| l.media_file_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let pointed_files: HashMap<Uuid, FileBodyRow> =
            QualityRepo::list_file_bodies(&self.db_pool, &pointed)
                .await?
                .into_iter()
                .map(|f| (f.id, f))
                .collect();
        let current_ids: HashSet<Uuid> = bodies.iter().map(|b| b.id).collect();
        let mut seen_sources: HashSet<String> = HashSet::new();
        for source in &skipped {
            let Some(file) = pointed_files.get(&source.media_file_id) else {
                continue;
            };
            let body = skipped_source_body(source);
            let identity = match &body {
                Body::Cloud { remote_id, .. } => format!("p115:{remote_id}"),
                Body::Local(p) => format!("local:{p}"),
                Body::Share { .. } | Body::None => continue,
            };
            if !seen_sources.insert(identity) || in_use.blocks(&body) {
                continue;
            }
            let slot = (
                file.media_item_id,
                file.episode_id,
                file.version_slot.clone(),
            );
            let gi = if let Some(gi) = group_of.get(&slot) {
                *gi
            } else if current_ids.contains(&file.id) {
                group_of.insert(slot, groups.len());
                groups.push(group_from_body(file));
                groups.len() - 1
            } else {
                continue;
            };
            let key = format!("log:{}", source.id);
            groups[gi].remove.push(DedupEntry {
                key: key.clone(),
                origin: DedupOrigin::SkippedSource,
                path: source.source_path.clone(),
                storage: body.storage(),
                washing_score: source
                    .washing_score
                    .as_ref()
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok()),
                size_bytes: source.size_bytes.as_ref().and_then(Value::as_i64),
            });
            targets.insert(
                key,
                CleanupTarget::Source {
                    source: source.clone(),
                    body,
                },
            );
        }

        groups.retain(|g| !g.remove.is_empty());
        let total_remove = groups.iter().map(|g| g.remove.len()).sum();
        let reclaim_bytes = groups
            .iter()
            .flat_map(|g| &g.remove)
            .filter(|e| matches!(e.storage, "p115" | "local"))
            .filter_map(|e| e.size_bytes)
            .sum();
        Ok((
            DedupPlan {
                groups,
                total_remove,
                reclaim_bytes,
            },
            targets,
        ))
    }
}

impl Body {
    const fn storage(&self) -> &'static str {
        match self {
            Self::Cloud { .. } => "p115",
            Self::Local(_) => "local",
            Self::Share { .. } => "share",
            Self::None => "none",
        }
    }
}

/// Physical copies still backing a kept file; cleanup must never touch them.
struct InUse {
    remote: HashSet<String>,
    local: HashSet<String>,
}

impl InUse {
    fn new(bodies: &[CurrentBodyRow], removed: &HashSet<Uuid>) -> Self {
        let mut remote = HashSet::new();
        let mut local = HashSet::new();
        for b in bodies.iter().filter(|b| !removed.contains(&b.id)) {
            if let Some(rid) = &b.remote_id {
                remote.insert(rid.clone());
            }
            local.insert(b.local_or_strm_path.clone());
            if let Some(src) = &b.source_path {
                local.insert(src.clone());
            }
        }
        Self { remote, local }
    }

    fn blocks(&self, body: &Body) -> bool {
        match body {
            Body::Cloud { remote_id, .. } => self.remote.contains(remote_id),
            Body::Local(p) => self.local.contains(p),
            Body::Share { .. } | Body::None => false,
        }
    }
}

macro_rules! build_dedup_group {
    ($keep:expr) => {
        DedupGroup {
            media_item_id: $keep.media_item_id,
            title: $keep.title.clone(),
            release_year: $keep.release_year,
            media_kind: $keep.media_kind.clone(),
            season_number: $keep.season_number,
            episode_number: $keep.episode_number,
            keep: DedupKeep {
                file_id: $keep.id,
                path: $keep.local_or_strm_path.clone(),
                washing_score: $keep.washing_score,
                manual_locked: $keep.manual_locked,
                size_bytes: $keep.size_bytes,
            },
            remove: Vec::new(),
        }
    };
}

fn new_group(keep: &DedupFileRow) -> DedupGroup {
    build_dedup_group!(keep)
}

fn group_from_body(keep: &FileBodyRow) -> DedupGroup {
    build_dedup_group!(keep)
}

/// Where a library file's media actually lives: its 115 node, else the local source it was
/// linked / copied from (or the indexed path itself for index-only local files).
fn file_body(f: &DedupFileRow, source_path: Option<&str>) -> Body {
    if let (Some(account_id), Some(remote_id)) = (f.account_id, f.remote_id.clone()) {
        return if is_share_file(&remote_id) {
            Body::Share {
                account_id,
                remote_id,
            }
        } else {
            Body::Cloud {
                account_id,
                remote_id,
            }
        };
    }
    let candidate = source_path.unwrap_or(&f.local_or_strm_path);
    if is_local_media_file(candidate) {
        Body::Local(candidate.to_owned())
    } else {
        Body::None
    }
}

/// Source of a skipped / duplicate ingest: the 115 file it was scanned from, else the local path.
fn skipped_source_body(source: &SkippedSourceRow) -> Body {
    let account = source
        .account_id
        .as_deref()
        .and_then(|s| Uuid::parse_str(s).ok());
    match (account, source.source_remote_id.clone()) {
        (_, Some(remote_id)) if is_share_file(&remote_id) => Body::None,
        (Some(account_id), Some(remote_id)) => Body::Cloud {
            account_id,
            remote_id,
        },
        (None, None) if is_local_media_file(&source.source_path) => {
            Body::Local(source.source_path.clone())
        }
        _ => Body::None,
    }
}

/// `share:<code>:<fid>`: the id of a share node, which is no file in the drive.
fn is_share_file(remote_id: &str) -> bool {
    remote_id.starts_with("share:")
}

/// Extension first: it is free, while the file check may go out to a network mount.
fn is_local_media_file(path: &str) -> bool {
    let p = Path::new(path);
    p.is_absolute()
        && !p
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("strm"))
        && p.is_file()
}

fn file_name_of(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

pub(crate) enum ItemMatch<'a> {
    None,
    Ambiguous,
    One(&'a ItemIdentityRow),
}

/// Matches a parsed release to a library work: id anchors first, then title + year + kind.
pub(crate) fn match_library_item<'a>(
    parsed: &ParsedMedia,
    items: &'a [ItemIdentityRow],
) -> ItemMatch<'a> {
    for anchor in &parsed.anchors {
        let hit = items.iter().find(|i| match anchor {
            ExternalAnchor::Tmdb(id) => {
                i.media_source == "tmdb" && i.media_external_id == id.to_string()
            }
            ExternalAnchor::Imdb(id) => i.imdb_id.as_deref() == Some(id.as_str()),
            ExternalAnchor::Bangumi(id) => i.bangumi_id.as_deref() == Some(&id.to_string()),
            ExternalAnchor::Douban(_) => false,
        });
        if let Some(item) = hit {
            return ItemMatch::One(item);
        }
    }

    let keys = title_keys(parsed);
    if keys.is_empty() {
        return ItemMatch::None;
    }
    let wants_series = parsed.season.is_some()
        || !parsed.episodes.is_empty()
        || matches!(parsed.kind_hint, MediaKindHint::Series);
    let wants_movie = matches!(parsed.kind_hint, MediaKindHint::Movie) && !wants_series;
    let year = parsed.year.map(i32::from);

    let hits: Vec<&ItemIdentityRow> = items
        .iter()
        .filter(|i| {
            let is_movie = i.media_kind == "movie";
            (!wants_series || !is_movie) && (!wants_movie || is_movie)
        })
        .filter(|i| {
            [Some(i.title.as_str()), i.original_title.as_deref()]
                .into_iter()
                .flatten()
                .map(loose_title)
                .any(|t| keys.contains(&t))
        })
        .filter(|i| match (year, i.release_year) {
            (Some(y), Some(iy)) => (y - i32::from(iy)).abs() <= 1,
            _ => true,
        })
        .collect();
    let exact: Vec<&&ItemIdentityRow> = hits
        .iter()
        .filter(|i| year.is_some() && i.release_year.map(i32::from) == year)
        .collect();
    match (hits.len(), exact.len()) {
        (0, _) => ItemMatch::None,
        (1, _) => ItemMatch::One(hits[0]),
        (_, 1) => ItemMatch::One(exact[0]),
        _ => ItemMatch::Ambiguous,
    }
}

/// Whether a parsed release name refers to one of `titles` (loose comparison that also
/// splits mixed `中文 English` release titles).
#[must_use]
pub fn release_names_title(parsed: &ParsedMedia, titles: &[&str]) -> bool {
    let keys = title_keys(parsed);
    titles
        .iter()
        .map(|t| loose_title(t))
        .any(|t| !t.is_empty() && keys.contains(&t))
}

/// Loose match keys of a parsed release; a mixed `中文 English` title also yields each half, and
/// `中文 / Romaji` each name.
fn title_keys(parsed: &ParsedMedia) -> Vec<String> {
    let mut parts = Vec::new();
    for raw in std::iter::once(&parsed.title).chain(&parsed.alternate_title) {
        parts.push(raw.as_str());
        if let Some(at) = script_boundary(raw) {
            parts.extend([&raw[..at], &raw[at..]]);
        }
    }
    parts.extend(parsed.title_aliases.iter().map(String::as_str));
    let mut keys = Vec::new();
    for part in parts {
        let key = loose_title(part);
        if !key.is_empty() && !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// Byte index where a mixed title first switches between Latin letters and non-ASCII script.
fn script_boundary(raw: &str) -> Option<usize> {
    let (mut seen_latin, mut seen_native) = (false, false);
    for (i, c) in raw.char_indices() {
        if c.is_ascii_alphabetic() {
            if seen_native {
                return Some(i);
            }
            seen_latin = true;
        } else if !c.is_ascii() {
            if seen_latin {
                return Some(i);
            }
            seen_native = true;
        }
    }
    None
}

/// What the library holds for the slot(s) a release covers.
enum Held<'a> {
    /// At least one covered slot has no file (new title, missing episodes, missing season).
    Gap,
    /// The weakest held version among the covered slots (`None` = nothing held at all).
    Weakest(Option<&'a SlotFileRow>),
}

fn held_versions<'a>(
    parsed: &ParsedMedia,
    is_movie: bool,
    files: &'a [SlotFileRow],
    seasons: &[(i32, i32)],
) -> Held<'a> {
    if is_movie {
        let movie_files: Vec<&SlotFileRow> = files
            .iter()
            .filter(|f| f.episode_number.is_none())
            .collect();
        return Held::Weakest(weakest(&movie_files));
    }
    let covered: Vec<&SlotFileRow> = if parsed.episodes.is_empty() {
        let season_filter = parsed.season;
        let in_scope: Vec<&SlotFileRow> = files
            .iter()
            .filter(|f| season_filter.is_none_or(|s| f.season_number == Some(s)))
            .collect();
        let expected: i32 = seasons
            .iter()
            .filter(|(s, _)| season_filter.map_or(*s > 0, |want| *s == want))
            .map(|(_, n)| *n)
            .sum();
        let held_eps: HashSet<(Option<i32>, Option<i32>)> = in_scope
            .iter()
            .map(|f| (f.season_number, f.episode_number))
            .collect();
        if expected == 0 || i32::try_from(held_eps.len()).unwrap_or(i32::MAX) < expected {
            return Held::Gap;
        }
        in_scope
    } else {
        let season = parsed.season.unwrap_or(1);
        let mut covered = Vec::new();
        for ep in &parsed.episodes {
            let held: Vec<&SlotFileRow> = files
                .iter()
                .filter(|f| f.season_number == Some(season) && f.episode_number == Some(*ep))
                .collect();
            if held.is_empty() {
                return Held::Gap;
            }
            covered.extend(held);
        }
        covered
    };
    Held::Weakest(weakest(&covered))
}

/// The held version easiest to beat: lowest-scoring unlocked one, else any locked one.
fn weakest<'a>(files: &[&'a SlotFileRow]) -> Option<&'a SlotFileRow> {
    files
        .iter()
        .filter(|f| !f.manual_locked)
        .min_by_key(|f| f.washing_score)
        .or_else(|| files.first())
        .copied()
}

fn apply_held(result: &mut PrecheckResult, eval: &WashingEvaluation, held: &Held<'_>) {
    let file = match *held {
        Held::Gap => {
            "库内缺少该版本覆盖的集数，可补全".clone_into(&mut result.reason);
            return;
        }
        Held::Weakest(None) => {
            "作品已入库但尚无可用文件".clone_into(&mut result.reason);
            return;
        }
        Held::Weakest(Some(f)) => f,
    };
    result.verdict = decide_upgrade(eval, Some((file.washing_score, file.manual_locked)));
    result.admits = result.verdict.admits();
    result.held_score = Some(file.washing_score);
    result.held_path = Some(file.local_or_strm_path.clone());
    result.reason = match result.verdict {
        UpgradeVerdict::Upgrade => format!(
            "比库内版本高 {} 分，建议洗版",
            eval.score - file.washing_score
        ),
        UpgradeVerdict::Locked => "库内版本已锁定".to_owned(),
        UpgradeVerdict::StopReached => format!(
            "库内版本 {} 分已达止洗线 {}",
            file.washing_score, eval.stop_upgrade_score
        ),
        UpgradeVerdict::NotBetter => format!(
            "未比库内版本 {} 分高出 {} 分",
            file.washing_score, eval.min_upgrade_delta
        ),
        UpgradeVerdict::New | UpgradeVerdict::Excluded => String::new(),
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs [`recycle_in_batches`] against a fake 115 that rejects any batch holding a `bad` id
    /// and reports `gone` ids as not found; returns the failures and the batches sent.
    async fn run_batches(
        ids: &[u64],
        batch: usize,
        bad: &[u64],
        gone: &[u64],
        risk_on_call: Option<usize>,
    ) -> (Vec<(u64, String)>, Vec<Vec<u64>>) {
        let calls = std::cell::RefCell::new(Vec::new());
        let failed = recycle_in_batches(ids, batch, |part| {
            calls.borrow_mut().push(part.to_vec());
            let n = calls.borrow().len();
            let result = if risk_on_call == Some(n) {
                Err(StorageError::P115(P115Error::CaptchaRequired))
            } else if let Some(&cid) = part.iter().find(|id| gone.contains(id)) {
                Err(StorageError::P115(P115Error::DirectoryNotFound { cid }))
            } else if part.iter().any(|id| bad.contains(id)) {
                Err(StorageError::P115(P115Error::ApiError {
                    code: 990_002,
                    message: "bad".to_owned(),
                }))
            } else {
                Ok(())
            };
            async move { result }
        })
        .await;
        (failed, calls.into_inner())
    }

    #[test]
    fn fansub_names_are_matched_by_either_title() {
        let names = |release: &str, titles: &[&str]| {
            release_names_title(&parse_media_filename(release, None, None), titles)
        };
        for release in [
            "[示例字幕组] 星之旅人 restart / Hoshi no Tabibito Restart [11][WebRip][1080p]",
            "[示例组] 星之旅人 restart / Hoshi no Tabibito: Restart - 12 (Web 1920x1080 AVC AAC MKV)",
        ] {
            assert!(names(release, &["星之旅人 restart"]), "{release}");
            assert!(!names(release, &["星之旅途"]), "{release}");
        }
    }

    #[tokio::test]
    async fn batches_cut_write_calls() {
        let ids: Vec<u64> = (1..=320).collect();
        let (failed, calls) = run_batches(&ids, 100, &[], &[], None).await;
        assert!(failed.is_empty());
        assert_eq!(calls.len(), 4);
        assert_eq!(calls.concat(), ids);
    }

    #[tokio::test]
    async fn bisect_isolates_bad_and_gone_ids() {
        let ids: Vec<u64> = (1..=100).collect();
        let (failed, calls) = run_batches(&ids, 100, &[37], &[80], None).await;
        assert_eq!(failed.iter().map(|f| f.0).collect::<Vec<_>>(), vec![37]);
        assert!(calls.len() < 30, "{} calls", calls.len());
        let done: HashSet<u64> = calls
            .iter()
            .filter(|c| c.len() == 1)
            .flatten()
            .copied()
            .collect();
        assert!(done.contains(&37) && done.contains(&80));
    }

    #[tokio::test]
    async fn risk_signal_stops_remaining_batches() {
        let ids: Vec<u64> = (1..=250).collect();
        let (failed, calls) = run_batches(&ids, 100, &[], &[], Some(2)).await;
        assert_eq!(calls.len(), 2);
        let failed: Vec<u64> = failed.into_iter().map(|f| f.0).collect();
        assert_eq!(failed, (101..=250).collect::<Vec<_>>());
    }

    #[test]
    fn share_files_are_records_only() {
        let account = Uuid::from_u128(9);
        let mut file = DedupFileRow {
            id: Uuid::from_u128(1),
            media_item_id: Uuid::from_u128(2),
            episode_id: None,
            version_slot: "default".to_owned(),
            title: "t".to_owned(),
            release_year: None,
            media_kind: "movie".to_owned(),
            season_number: None,
            episode_number: None,
            local_or_strm_path: "/strm/a.strm".to_owned(),
            size_bytes: 1,
            washing_score: 1,
            manual_locked: false,
            is_current: false,
            created_at: OffsetDateTime::UNIX_EPOCH,
            account_id: Some(account),
            remote_id: Some("share:swabc123xyz:3000000000000000002".to_owned()),
        };
        assert!(matches!(file_body(&file, None), Body::Share { .. }));
        file.remote_id = Some("3000000000000000002".to_owned());
        assert!(matches!(file_body(&file, None), Body::Cloud { .. }));

        let mut source = SkippedSourceRow {
            id: Uuid::from_u128(3),
            media_file_id: file.id,
            source_path: "/a.mkv".to_owned(),
            source_remote_id: Some("share:a:1".to_owned()),
            account_id: Some(account.to_string()),
            washing_score: None,
            size_bytes: None,
        };
        assert!(matches!(skipped_source_body(&source), Body::None));
        source.source_remote_id = Some("1".to_owned());
        assert!(matches!(skipped_source_body(&source), Body::Cloud { .. }));
    }

    fn item(
        id: u128,
        kind: &str,
        title: &str,
        original: Option<&str>,
        year: i16,
    ) -> ItemIdentityRow {
        ItemIdentityRow {
            id: Uuid::from_u128(id),
            media_kind: kind.to_owned(),
            media_source: "tmdb".to_owned(),
            media_external_id: id.to_string(),
            title: title.to_owned(),
            original_title: original.map(str::to_owned),
            release_year: Some(year),
            imdb_id: None,
            bangumi_id: None,
        }
    }

    fn slot(season: Option<i32>, ep: Option<i32>, score: i32, locked: bool) -> SlotFileRow {
        SlotFileRow {
            season_number: season,
            episode_number: ep,
            washing_score: score,
            manual_locked: locked,
            local_or_strm_path: format!("/lib/{score}.mkv"),
            created_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn matches_by_anchor_then_title_year_and_kind() {
        let items = vec![
            item(693_134, "movie", "沙丘2", Some("Dune: Part Two"), 2024),
            item(2, "movie", "沙丘", Some("Dune"), 2021),
            item(3, "tv", "沙丘：预言", Some("Dune: Prophecy"), 2024),
        ];
        let p = parse_media_filename("Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.mkv", None, None);
        assert!(
            matches!(match_library_item(&p, &items), ItemMatch::One(i) if i.id == Uuid::from_u128(693_134))
        );
        let p = parse_media_filename("Dune.2021.1080p.WEB-DL.mkv", None, None);
        assert!(
            matches!(match_library_item(&p, &items), ItemMatch::One(i) if i.id == Uuid::from_u128(2))
        );
        let p = parse_media_filename("Something.Else.2021.1080p.[tmdbid=3].mkv", None, None);
        assert!(
            matches!(match_library_item(&p, &items), ItemMatch::One(i) if i.id == Uuid::from_u128(3))
        );
        let p = parse_media_filename("沙丘2.Dune.Part.Two.2024.1080p.WEB-DL.mkv", None, None);
        assert!(
            matches!(match_library_item(&p, &items), ItemMatch::One(i) if i.id == Uuid::from_u128(693_134))
        );
        let p = parse_media_filename("Unknown.Film.2020.1080p.mkv", None, None);
        assert!(matches!(match_library_item(&p, &items), ItemMatch::None));
    }

    #[test]
    fn held_versions_detect_gaps_and_pick_weakest() {
        let files = vec![
            slot(Some(1), Some(1), 700, false),
            slot(Some(1), Some(2), 400, false),
            slot(Some(1), Some(3), 900, true),
        ];
        let seasons = vec![(1, 3), (2, 8)];
        let ep2 = parse_media_filename("Show.S01E02.2160p.WEB-DL.mkv", None, None);
        assert!(
            matches!(held_versions(&ep2, false, &files, &seasons), Held::Weakest(Some(f)) if f.washing_score == 400)
        );
        let ep5 = parse_media_filename("Show.S01E05.1080p.mkv", None, None);
        assert!(matches!(
            held_versions(&ep5, false, &files, &seasons),
            Held::Gap
        ));
        let s1 = parse_media_filename("Show.S01.2160p.WEB-DL", None, None);
        assert!(
            matches!(held_versions(&s1, false, &files, &seasons), Held::Weakest(Some(f)) if f.washing_score == 400)
        );
        let s2 = parse_media_filename("Show.S02.1080p.WEB-DL", None, None);
        assert!(matches!(
            held_versions(&s2, false, &files, &seasons),
            Held::Gap
        ));

        let locked_only = vec![slot(None, None, 300, true)];
        let movie = parse_media_filename("Film.2024.1080p.mkv", None, None);
        assert!(
            matches!(held_versions(&movie, true, &locked_only, &[]), Held::Weakest(Some(f)) if f.manual_locked)
        );
    }
}
