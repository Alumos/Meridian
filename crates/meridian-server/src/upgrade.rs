//! Upgrades of library works (`FR-04`): looks through the resource channels for new episodes and
//! clearly better versions of what is held, on demand for one work or on a schedule. The
//! download is organized like any other; ingest swaps the old version for the new one.

use std::collections::{HashMap, HashSet};

use meridian_db::{
    AcquisitionRecord, AcquisitionRepo, DbError, MediaItemRecord, MediaRepo, QualityRepo,
    SlotFileRow, SystemSettingsRepo,
};
use meridian_plugin_host::ResourceCandidate;
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::acquisition::{
    AcquireReport, FILM_SLOT, HeldScores, NO_ROUTE, Pick, Purpose, Routes, Submitted, TURN, Wanted,
    Work, automatic_run, fetch_wanted, is_pending, rate, search_all, submit_pick, tried_links,
};
use crate::routes::discover::aired_episodes;
use crate::state::AppState;
use crate::unlock::{Budget, Channels};

/// Default cap of works one scheduled run looks up.
pub const DEFAULT_MAX_CHECKS: usize = 20;
/// Default cap of releases one scheduled run fetches.
pub const DEFAULT_MAX_FETCHES: usize = 5;
/// A work checked this recently is left alone by the schedule.
const RECHECK_AFTER: time::Duration = time::Duration::days(7);
/// Automatic fetches a held version may cause before it is left to a person: release names can
/// promise more than the files keep.
const MAX_ATTEMPTS: usize = 2;

const SETTINGS_KEY: &str = "washing.replace";

/// What happens to a version once a better one took its place.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplaceSettings {
    /// Move the old file to the recycle bin instead of leaving it for the cleanup page.
    pub remove_old: bool,
}

impl Default for ReplaceSettings {
    fn default() -> Self {
        Self { remove_old: true }
    }
}

pub async fn load_settings(state: &AppState) -> Result<ReplaceSettings, DbError> {
    SystemSettingsRepo::get_typed_or_default(state.db.pool(), SETTINGS_KEY).await
}

pub async fn save_settings(
    state: &AppState,
    settings: ReplaceSettings,
    by: Uuid,
) -> Result<(), DbError> {
    SystemSettingsRepo::upsert_json(state.db.pool(), SETTINGS_KEY, &json!(settings), Some(by))
        .await?;
    Ok(())
}

/// Moves the files `replaced` by better versions to the recycle bin; returns a note on it. A
/// file being watched stays for the cleanup page, as does whatever cannot be removed.
pub async fn remove_replaced(state: &AppState, replaced: &[Uuid]) -> Option<String> {
    let keys: Vec<String> = replaced
        .iter()
        .filter(|id| !crate::now_playing::is_playing(**id))
        .map(|id| format!("file:{id}"))
        .collect();
    if keys.is_empty() {
        return None;
    }
    match load_settings(state).await {
        Ok(settings) if settings.remove_old => {}
        Ok(_) => return None,
        Err(err) => {
            tracing::warn!(error = %err, "replaced files are kept: settings not readable");
            return None;
        }
    }
    match state.media_pipeline.execute_dedup(&keys).await {
        Ok(items) => {
            for item in items.iter().filter(|i| !i.ok) {
                tracing::warn!(key = %item.key, error = ?item.error, "replaced file not removed");
            }
            let removed = items.iter().filter(|i| i.ok).count();
            let kept = items.len() - removed;
            Some(if kept == 0 {
                format!("已清理被替换的 {removed} 个旧版本")
            } else {
                format!("已清理被替换的 {removed} 个旧版本，{kept} 个没能清理，可在重复清理里处理")
            })
        }
        Err(err) => {
            tracing::warn!(error = %err, "replaced files not removed");
            None
        }
    }
}

/// A release that would improve a library work.
#[derive(Debug, Serialize)]
pub struct UpgradeOffer {
    pub instance_id: Uuid,
    pub channel: String,
    pub candidate: ResourceCandidate,
    pub score: i32,
    /// Score of the weakest version it replaces.
    pub held_score: Option<i32>,
    /// Episodes not in the library yet.
    pub new_episodes: Vec<i32>,
    /// Episodes it has a better version of.
    pub better_episodes: Vec<i32>,
    pub cost: u32,
    /// What the channel calls the points.
    pub unit: String,
}

/// What a check of one work, or one season of it, found.
#[derive(Debug, Default, Serialize)]
pub struct UpgradeCheck {
    /// Seasons in the library; empty for a film.
    pub seasons: Vec<i32>,
    /// The one checked.
    pub season: Option<i32>,
    pub offers: Vec<UpgradeOffer>,
    /// Releases found altogether.
    pub found: usize,
    /// Why nothing was searched, or which channel failed.
    pub note: Option<String>,
}

/// Body of `POST /api/v1/library-preview/items/{id}/upgrades/take`.
#[derive(Debug, Deserialize)]
pub struct TakeUpgradeRequest {
    pub season: Option<i32>,
    pub instance_id: Uuid,
    pub candidate: ResourceCandidate,
    /// Points agreed to.
    pub cost: u32,
}

/// Best version held of every slot of `season` (a film without one), and since when.
fn held_slots(files: &[SlotFileRow], season: Option<i32>) -> HashMap<i32, &SlotFileRow> {
    let mut held: HashMap<i32, &SlotFileRow> = HashMap::new();
    for f in files.iter().filter(|f| f.season_number == season) {
        let slot = f.episode_number.unwrap_or(FILM_SLOT);
        // A locked version settles its slot, whatever else is there.
        let rank = |f: &SlotFileRow| (f.manual_locked, f.washing_score);
        held.entry(slot)
            .and_modify(|h| {
                if rank(f) > rank(h) {
                    *h = f;
                }
            })
            .or_insert(f);
    }
    held
}

/// Slots something is already being fetched for, and how often each was tried for its version.
fn fetches(
    history: &[AcquisitionRecord],
    season: Option<i32>,
    held: &HashMap<i32, &SlotFileRow>,
) -> (HashSet<i32>, HashMap<i32, usize>) {
    let mut pending = HashSet::new();
    let mut attempts: HashMap<i32, usize> = HashMap::new();
    for a in history.iter().filter(|a| a.season == season) {
        let slots = if season.is_none() {
            &[FILM_SLOT]
        } else {
            a.episodes.as_slice()
        };
        for slot in slots {
            // The version held came after it: that one is over.
            if held.get(slot).is_some_and(|h| h.created_at > a.created_at) {
                continue;
            }
            *attempts.entry(*slot).or_default() += 1;
            if is_pending(a) {
                pending.insert(*slot);
            }
        }
    }
    (pending, attempts)
}

/// What could be improved about `season` of `item`, or why nothing can. `by_hand` also wants
/// new episodes and does not give up after failed attempts.
async fn wanted_for(
    state: &AppState,
    item: &MediaItemRecord,
    season: Option<i32>,
    by_hand: bool,
) -> Result<Wanted, String> {
    let pool = state.db.pool();
    if (item.media_kind == "movie") != season.is_none() {
        return Err("请选择要检查的季".to_owned());
    }
    let text = |e: DbError| e.to_string();
    let files = QualityRepo::list_current_slot_files(pool, item.id)
        .await
        .map_err(text)?;
    let history = AcquisitionRepo::for_media_item(pool, item.id)
        .await
        .map_err(text)?;
    let stop = state
        .media_pipeline
        .stop_upgrade_score()
        .await
        .map_err(|e| e.to_string())?;
    let held = held_slots(&files, season);
    let (pending, attempts) = fetches(&history, season, &held);

    let mut slots: Vec<i32> = held
        .iter()
        .filter(|(_, f)| !f.manual_locked && f.washing_score < stop)
        .map(|(slot, _)| *slot)
        .collect();
    if by_hand
        && let Some(season) = season
        && item.media_source == "tmdb"
        && let Some(aired) = aired_episodes(state, &item.media_external_id, season).await
    {
        slots.extend(aired.into_iter().filter(|e| !held.contains_key(e)));
    }
    if slots.is_empty() {
        return Err("已经是目标画质，没有缺集".to_owned());
    }
    slots.retain(|s| !pending.contains(s));
    if slots.is_empty() {
        return Err("已有资源正在获取或整理".to_owned());
    }
    if !by_hand {
        slots.retain(|s| attempts.get(s).copied().unwrap_or(0) < MAX_ATTEMPTS);
        if slots.is_empty() {
            return Err(format!("已自动尝试 {MAX_ATTEMPTS} 次，请手动检查"));
        }
    }
    slots.sort_unstable();
    let held: HeldScores = held
        .iter()
        .map(|(slot, f)| (*slot, (f.washing_score, f.manual_locked)))
        .collect();
    Ok(Wanted {
        work: Work {
            kind: item.media_kind.clone(),
            source: item.media_source.clone(),
            external_id: item.media_external_id.clone(),
            title: item.title.clone(),
            original_title: item.original_title.clone(),
            year: item.release_year,
        },
        purpose: Purpose::Upgrade(item.id),
        season,
        episodes: if season.is_some() { slots } else { Vec::new() },
        tried: if by_hand {
            HashSet::new()
        } else {
            tried_links(&history)
        },
        held,
    })
}

async fn load_item(state: &AppState, id: Uuid) -> Result<MediaItemRecord, String> {
    MediaRepo::get_media_item_detail(state.db.pool(), id)
        .await
        .map_err(|e| e.to_string())?
        .map(|detail| detail.item)
        .ok_or_else(|| "作品不存在".to_owned())
}

fn offer_of(w: &Wanted, channels: &Channels, p: Pick) -> UpgradeOffer {
    let (better, new): (Vec<i32>, Vec<i32>) =
        p.episodes.iter().partition(|e| w.held.contains_key(e));
    let held_score = if w.season.is_none() {
        w.held.get(&FILM_SLOT).map(|(score, _)| *score)
    } else {
        better.iter().map(|e| w.held[e].0).min()
    };
    let inst = &channels.list[p.rank].inst;
    UpgradeOffer {
        instance_id: inst.id,
        channel: inst.display_name.clone(),
        candidate: p.candidate,
        score: p.score,
        held_score,
        new_episodes: new,
        better_episodes: better,
        cost: p.cost,
        unit: p.unit,
    }
}

/// Searches every channel for something better than what `item_id` holds; a series is checked by
/// season, the latest one unless `season` names another. Fetches nothing.
pub async fn check(
    state: &AppState,
    item_id: Uuid,
    season: Option<i32>,
) -> Result<UpgradeCheck, String> {
    let item = load_item(state, item_id).await?;
    let (mut seasons, mut season) = (Vec::new(), season);
    if item.media_kind != "movie" {
        seasons = QualityRepo::list_current_slot_files(state.db.pool(), item_id)
            .await
            .map_err(|e| e.to_string())?
            .iter()
            .filter_map(|f| f.season_number)
            .collect();
        seasons.sort_unstable();
        seasons.dedup();
        season = season.or(seasons.last().copied());
    }
    let w = match wanted_for(state, &item, season, true).await {
        Ok(w) => w,
        Err(note) => {
            return Ok(UpgradeCheck {
                seasons,
                season,
                note: Some(note),
                ..UpgradeCheck::default()
            });
        }
    };
    let channels = Channels::load(state).await?.automatic();
    if channels.list.is_empty() {
        return Err("没有开启的资源渠道".to_owned());
    }
    let routes = Routes::load(state)
        .await?
        .ok_or_else(|| NO_ROUTE.to_owned())?;
    let (found, failed) = search_all(state, &channels, &w).await;
    let total = found.len();
    let (mut picks, _) = rate(state, &w, &channels, found, &routes).await?;
    picks.sort_by_key(|p| (std::cmp::Reverse(p.score), p.rank, p.cost));
    let _ = AcquisitionRepo::mark_upgrade_checked(
        state.db.pool(),
        item_id,
        season.unwrap_or(FILM_SLOT),
    )
    .await;
    Ok(UpgradeCheck {
        seasons,
        season,
        offers: picks
            .into_iter()
            .map(|p| offer_of(&w, &channels, p))
            .collect(),
        found: total,
        note: failed,
    })
}

/// Fetches one release a check offered.
pub async fn take(state: &AppState, item_id: Uuid, req: TakeUpgradeRequest) -> Result<(), String> {
    let _turn = TURN.lock().await;
    let item = load_item(state, item_id).await?;
    let w = wanted_for(state, &item, req.season, true).await?;
    let channels = Channels::load(state).await?.automatic();
    let rank = channels
        .list
        .iter()
        .position(|c| c.inst.id == req.instance_id)
        .ok_or_else(|| "这个资源渠道已关闭".to_owned())?;
    let routes = Routes::load(state)
        .await?
        .ok_or_else(|| NO_ROUTE.to_owned())?;
    let (picks, _) = rate(state, &w, &channels, vec![(req.candidate, rank)], &routes).await?;
    let pick = picks
        .into_iter()
        .next()
        .ok_or_else(|| "这个资源已经不比库里的版本好".to_owned())?;
    let channel = &pick.search_instance.instance_slug;
    let mut budget = Budget::agreed(channel, req.cost);
    if !budget.take(channel, pick.cost) {
        return Err(format!(
            "价格已变为 {} {}，请重新检查",
            pick.cost, pick.unit
        ));
    }
    match submit_pick(state, &routes, &w, &pick, &mut budget).await? {
        Submitted::Yes => {
            state
                .event_bus
                .publish_admin("acquisition.updated", json!({ "submitted": 1 }));
            Ok(())
        }
        Submitted::Failed(err) | Submitted::Refused(err) => Err(err),
    }
}

/// Looks up the works checked longest ago and fetches better versions of them.
pub async fn upgrade_library(
    state: &AppState,
    max_checks: usize,
    max_fetches: usize,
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
    let stop = state
        .media_pipeline
        .stop_upgrade_score()
        .await
        .map_err(|e| e.to_string())?;
    let due = AcquisitionRepo::upgrade_candidates(
        pool,
        stop,
        OffsetDateTime::now_utc() - RECHECK_AFTER,
        i64::try_from(max_checks).unwrap_or(i64::MAX),
    )
    .await
    .map_err(|e| e.to_string())?;
    for (item_id, slot) in due {
        if report.submitted >= max_fetches {
            break;
        }
        let _turn = TURN.lock().await;
        let Ok(item) = load_item(state, item_id).await else {
            continue;
        };
        report.checked += 1;
        let season = (slot != FILM_SLOT).then_some(slot);
        if let Ok(w) = wanted_for(state, &item, season, false).await {
            let note =
                fetch_wanted(state, &channels, &routes, &w, max_fetches, &mut report).await?;
            report.note = Some(format!("《{}》：{note}", item.title));
        }
        AcquisitionRepo::mark_upgrade_checked(pool, item_id, slot)
            .await
            .map_err(|e| e.to_string())?;
    }
    if report.submitted > 0 || report.failed > 0 {
        state.event_bus.publish_admin(
            "acquisition.updated",
            json!({ "submitted": report.submitted }),
        );
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(season: Option<i32>, episode: Option<i32>, score: i32, locked: bool) -> SlotFileRow {
        SlotFileRow {
            season_number: season,
            episode_number: episode,
            washing_score: score,
            manual_locked: locked,
            local_or_strm_path: String::new(),
            created_at: OffsetDateTime::UNIX_EPOCH + time::Duration::days(1),
        }
    }

    #[test]
    fn the_best_version_of_each_slot_counts() {
        let files = [
            file(Some(1), Some(1), 400, false),
            file(Some(1), Some(1), 600, false),
            file(Some(1), Some(2), 300, true),
            file(Some(1), Some(2), 700, false),
            file(Some(2), Some(1), 900, false),
        ];
        let held = held_slots(&files, Some(1));
        assert_eq!(held.len(), 2);
        assert_eq!(held[&1].washing_score, 600);
        assert!(held[&2].manual_locked);
        let film = [file(None, None, 500, false)];
        assert_eq!(held_slots(&film, None)[&FILM_SLOT].washing_score, 500);
    }
}
