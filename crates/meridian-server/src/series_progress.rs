//! Series completeness: `TMDb` season totals and airing position compared with the episodes in
//! the library. A background sync keeps one snapshot per series fresh (daily while it airs,
//! weekly once it has ended); the library preview reads them.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use meridian_db::{SeriesProgressRecord, SeriesProgressRepo};
use meridian_media::MediaError;
use serde::Serialize;
use tokio::sync::watch;
use uuid::Uuid;

use crate::state::AppState;

const FIRST_SYNC_DELAY: Duration = Duration::from_mins(2);
const SYNC_INTERVAL: Duration = Duration::from_hours(1);
const SYNC_BATCH: i64 = 200;
const SYNC_PAUSE: Duration = Duration::from_millis(250);

/// Episode numbers in the library, by season.
pub type IndexedSeasons = BTreeMap<i32, BTreeSet<i32>>;

/// Completeness of one regular season.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SeasonProgress {
    pub season_number: i32,
    /// Episodes `TMDb` lists, announced ones included.
    pub total: i32,
    /// Episodes aired so far.
    pub aired: i32,
    /// Episodes in the library.
    pub have: i32,
    /// Aired episodes not in the library.
    pub missing: Vec<i32>,
}

/// Completeness of a series, shown on its card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProgressSummary {
    pub have: i32,
    pub aired: i32,
    pub total: i32,
    pub missing: i32,
    /// The series has not ended or been canceled.
    pub airing: bool,
    /// `YYYY-MM-DD`.
    pub next_air_date: Option<String>,
}

/// `TMDb` still airs or produces the series.
#[must_use]
pub fn is_airing(snap: &SeriesProgressRecord) -> bool {
    !matches!(snap.status.as_deref(), Some("Ended" | "Canceled"))
}

/// Per-season completeness. Seasons before the latest aired episode count as fully aired,
/// its own season up to that episode and later seasons not at all; specials are left out.
#[must_use]
pub fn season_progress(
    snap: &SeriesProgressRecord,
    indexed: &IndexedSeasons,
) -> Vec<SeasonProgress> {
    let mut totals: BTreeMap<i32, i32> = snap
        .seasons
        .iter()
        .filter(|s| s.season_number > 0)
        .map(|s| (s.season_number, s.episode_count))
        .collect();
    for season in indexed.keys().filter(|&&s| s > 0) {
        totals.entry(*season).or_insert(0);
    }
    let last = snap.last_season.zip(snap.last_episode);
    totals
        .into_iter()
        .map(|(season_number, listed)| {
            let aired = match last {
                Some((ls, _)) if season_number < ls => listed,
                Some((ls, le)) if season_number == ls => le.max(0),
                _ => 0,
            };
            let episodes = indexed.get(&season_number);
            let missing = (1..=aired)
                .filter(|n| !episodes.is_some_and(|e| e.contains(n)))
                .collect();
            SeasonProgress {
                season_number,
                total: listed.max(aired),
                aired,
                have: episodes.map_or(0, |e| i32::try_from(e.len()).unwrap_or(i32::MAX)),
                missing,
            }
        })
        .collect()
}

/// Totals of [`season_progress`] for a card.
#[must_use]
pub fn summarize(snap: &SeriesProgressRecord, indexed: &IndexedSeasons) -> ProgressSummary {
    let seasons = season_progress(snap, indexed);
    let sum = |f: fn(&SeasonProgress) -> i32| seasons.iter().map(f).sum();
    ProgressSummary {
        have: sum(|s| s.have),
        aired: sum(|s| s.aired),
        total: sum(|s| s.total),
        missing: sum(|s| i32::try_from(s.missing.len()).unwrap_or(i32::MAX)),
        airing: is_airing(snap),
        next_air_date: snap.next_air_date.map(|d| d.to_string()),
    }
}

/// Library episodes of the given titles, by title and season.
pub async fn indexed_by_item(
    state: &AppState,
    item_ids: &[Uuid],
) -> Result<HashMap<Uuid, IndexedSeasons>, meridian_db::DbError> {
    let mut out: HashMap<Uuid, IndexedSeasons> = HashMap::new();
    for (item, season, episode) in
        SeriesProgressRepo::indexed_episodes(state.db.pool(), item_ids).await?
    {
        out.entry(item)
            .or_default()
            .entry(season)
            .or_default()
            .insert(episode);
    }
    Ok(out)
}

/// Fetches the snapshot of `tmdb_id` from `TMDb` and stores it.
pub async fn refresh_one(
    state: &AppState,
    tmdb_id: i64,
) -> Result<SeriesProgressRecord, MediaError> {
    let client = state.media_pipeline.build_tmdb_client().await?;
    let id = u64::try_from(tmdb_id)
        .map_err(|_| MediaError::MetadataNotFound(format!("tv/{tmdb_id}")))?;
    let snap = client.tv_progress(id).await?;
    SeriesProgressRepo::upsert(state.db.pool(), &snap).await?;
    Ok(snap)
}

/// Refreshes the due snapshots; stops at the first `TMDb` error other than an unknown series.
async fn sync_due(state: &AppState) {
    let Ok(client) = state.media_pipeline.build_tmdb_client().await else {
        return;
    };
    let ids = match SeriesProgressRepo::due_ids(state.db.pool(), SYNC_BATCH).await {
        Ok(ids) => ids,
        Err(err) => {
            tracing::warn!(error = %err, "series progress sync: cannot list due series");
            return;
        }
    };
    for tmdb_id in ids {
        let Ok(id) = u64::try_from(tmdb_id) else {
            continue;
        };
        let snap = match client.tv_progress(id).await {
            Ok(snap) => snap,
            // Store an empty snapshot so an unknown id is retried daily, not every hour.
            Err(MediaError::MetadataNotFound(_)) => SeriesProgressRecord {
                tmdb_id,
                status: None,
                seasons: Vec::new(),
                last_season: None,
                last_episode: None,
                next_season: None,
                next_episode: None,
                next_air_date: None,
                fetched_at: time::OffsetDateTime::now_utc(),
            },
            Err(err) => {
                tracing::warn!(tmdb_id, error = %err, "series progress sync stopped");
                return;
            }
        };
        if let Err(err) = SeriesProgressRepo::upsert(state.db.pool(), &snap).await {
            tracing::warn!(tmdb_id, error = %err, "series progress sync: cannot store snapshot");
            return;
        }
        tokio::time::sleep(SYNC_PAUSE).await;
    }
}

/// Keeps the snapshots of every series in the library fresh.
pub fn spawn_series_progress_sync(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        let mut wait = FIRST_SYNC_DELAY;
        loop {
            tokio::select! {
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
                () = tokio::time::sleep(wait) => {}
            }
            wait = SYNC_INTERVAL;
            sync_due(&state).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use meridian_db::SeasonTotal;

    use super::*;

    fn snap(
        seasons: &[(i32, i32)],
        last: Option<(i32, i32)>,
        status: &str,
    ) -> SeriesProgressRecord {
        SeriesProgressRecord {
            tmdb_id: 1,
            status: Some(status.to_owned()),
            seasons: seasons
                .iter()
                .map(|&(season_number, episode_count)| SeasonTotal {
                    season_number,
                    episode_count,
                    air_date: None,
                })
                .collect(),
            last_season: last.map(|l| l.0),
            last_episode: last.map(|l| l.1),
            next_season: None,
            next_episode: None,
            next_air_date: None,
            fetched_at: time::OffsetDateTime::now_utc(),
        }
    }

    fn have(pairs: &[(i32, &[i32])]) -> IndexedSeasons {
        pairs
            .iter()
            .map(|(s, eps)| (*s, eps.iter().copied().collect()))
            .collect()
    }

    #[test]
    fn airing_season_counts_only_aired_episodes_as_missing() {
        // S1 complete on TMDb, S2 has 30 announced episodes of which 18 aired.
        let mut s = snap(
            &[(0, 3), (1, 12), (2, 30)],
            Some((2, 18)),
            "Returning Series",
        );
        s.next_air_date = time::Date::from_calendar_date(2026, time::Month::December, 19).ok();
        let indexed = have(&[
            (1, &(1..=12).collect::<Vec<_>>()),
            (2, &(1..=15).collect::<Vec<_>>()),
        ]);
        let seasons = season_progress(&s, &indexed);
        assert_eq!(seasons.len(), 2, "specials are left out");
        assert_eq!(seasons[0].missing, Vec::<i32>::new());
        assert_eq!(
            (seasons[1].total, seasons[1].aired, seasons[1].have),
            (30, 18, 15)
        );
        assert_eq!(seasons[1].missing, vec![16, 17, 18]);
        let sum = summarize(&s, &indexed);
        assert_eq!(
            (sum.have, sum.aired, sum.total, sum.missing, sum.airing),
            (27, 30, 42, 3, true)
        );
        assert_eq!(sum.next_air_date.as_deref(), Some("2026-12-19"));
    }

    #[test]
    fn later_and_unaired_seasons_have_nothing_missing() {
        let s = snap(&[(1, 10), (2, 8)], Some((1, 10)), "Returning Series");
        let seasons = season_progress(&s, &have(&[(1, &[1, 2, 5])]));
        assert_eq!(seasons[0].missing, vec![3, 4, 6, 7, 8, 9, 10]);
        assert_eq!((seasons[1].aired, seasons[1].missing.len()), (0, 0));
        let upcoming = snap(&[(1, 10)], None, "In Production");
        assert_eq!(summarize(&upcoming, &IndexedSeasons::new()).missing, 0);
    }

    #[test]
    fn library_seasons_unknown_to_tmdb_still_show() {
        let s = snap(&[(1, 6)], Some((1, 6)), "Ended");
        let seasons = season_progress(&s, &have(&[(1, &[1, 2, 3, 4, 5, 6]), (3, &[1])]));
        assert_eq!(
            seasons[1],
            SeasonProgress {
                season_number: 3,
                total: 0,
                aired: 0,
                have: 1,
                missing: Vec::new(),
            }
        );
        assert!(!summarize(&s, &IndexedSeasons::new()).airing);
    }
}
