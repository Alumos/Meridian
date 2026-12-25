//! Scores from other sites next to the `TMDb` one.
//!
//! - `IMDb`: the official non-commercial dataset, downloaded once a day to
//!   `<data_dir>/imdb-ratings.tsv.gz` and matched against the works in the libraries. The file
//!   stays on disk so works added later get their score without another download.
//! - Rotten Tomatoes: `MDBList`, with the admin's own key. Its terms ask for on-demand requests
//!   and at most 7 days of local storage, so a score is fetched when a detail page opens.
//!   The `media.rating_backfill` workflow step fills in works without a stored score ahead of
//!   that, [`BACKFILL_LIMIT`] per run; it never asks again for one that is still valid.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::future::Future;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use flate2::read::MultiGzDecoder;
use meridian_core::SecretScope;
use meridian_db::{DbError, RatingRepo, SecretRepo};
use meridian_media::scrape::{MDBLIST_BATCH, MdblistClient, MdblistError};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use uuid::Uuid;

use crate::auth_middleware::{AdminUser, AuthUser};
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::routes::playback::verify_library_access;
use crate::state::AppState;

const IMDB_DATASET_URL: &str = "https://datasets.imdbws.com/title.ratings.tsv.gz";
const IMDB_FILE: &str = "imdb-ratings.tsv.gz";
/// `IMDb` publishes a new file every day.
const IMDB_MAX_AGE: Duration = Duration::from_hours(24);
/// The file is about 9 MB; anything far larger is not it.
const IMDB_MAX_BYTES: u64 = 64 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_mins(10);
const FIRST_SYNC_DELAY: Duration = Duration::from_mins(2);
const SYNC_INTERVAL: Duration = Duration::from_mins(15);
const RETRY_INTERVAL: Duration = Duration::from_hours(1);

/// Works looked up at `MDBList` per backfill run: 5 of the 1000 daily requests of a free key.
const BACKFILL_LIMIT: i64 = 1000;
const BACKFILL_PAUSE: Duration = Duration::from_secs(1);

const MDBLIST_SECRET_PURPOSE: &str = "mdblist_api_key";

/// `MDBList` is left alone until then, after a failure or a used-up quota.
static MDBLIST_PAUSED_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

fn pause_mdblist(pause: Option<Duration>) {
    *MDBLIST_PAUSED_UNTIL
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = pause.map(|p| Instant::now() + p);
}

fn mdblist_paused() -> bool {
    MDBLIST_PAUSED_UNTIL
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some_and(|until| Instant::now() < until)
}

// ---------------------------------------------------------------- IMDb

async fn download_dataset(target: &Path) -> Result<(), String> {
    let mut resp = meridian_core::outbound::shared_client()
        .map_err(|err| err.to_string())?
        .get(IMDB_DATASET_URL)
        .timeout(DOWNLOAD_TIMEOUT)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|err| err.to_string())?;
    let part = target.with_extension("part");
    let mut file = tokio::fs::File::create(&part)
        .await
        .map_err(|err| err.to_string())?;
    let mut total = 0_u64;
    while let Some(chunk) = resp.chunk().await.map_err(|err| err.to_string())? {
        total += chunk.len() as u64;
        if total > IMDB_MAX_BYTES {
            return Err("IMDb dataset is larger than expected".to_owned());
        }
        file.write_all(&chunk)
            .await
            .map_err(|err| err.to_string())?;
    }
    file.flush().await.map_err(|err| err.to_string())?;
    tokio::fs::rename(&part, target)
        .await
        .map_err(|err| err.to_string())
}

/// Picks the scores of `wanted` out of `title.ratings.tsv` (`tconst`, `averageRating`, `numVotes`).
fn scan_dataset(
    gz: impl Read,
    wanted: &HashSet<String>,
) -> std::io::Result<(Vec<String>, Vec<f32>)> {
    let mut reader = BufReader::new(MultiGzDecoder::new(gz));
    let (mut ids, mut ratings) = (Vec::new(), Vec::new());
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        let mut fields = line.split('\t');
        if let (Some(id), Some(rating)) = (fields.next(), fields.next())
            && wanted.contains(id)
            && let Ok(rating) = rating.trim().parse::<f32>()
            && (1.0..=10.0).contains(&rating)
        {
            ids.push(id.to_owned());
            ratings.push(rating);
        }
        line.clear();
    }
    Ok((ids, ratings))
}

async fn is_fresh(path: &Path) -> bool {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return false;
    };
    // A time in the future (clock set back) counts as fresh.
    meta.modified()
        .is_ok_and(|at| at.elapsed().map_or(true, |age| age < IMDB_MAX_AGE))
}

/// Brings the `IMDb` scores up to date and returns how many works changed. `last_scan` is when
/// the file was last matched; nothing happens while there is nothing new to match.
async fn sync_imdb(
    state: &AppState,
    last_scan: &mut Option<OffsetDateTime>,
) -> Result<u64, String> {
    // The background loop and a workflow run share the file.
    static RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _running = RUNNING.lock().await;

    let pool = state.db.pool();
    let db = |err: DbError| err.to_string();
    let path: PathBuf = state.config.data_dir.join(IMDB_FILE);

    let fresh = is_fresh(&path).await;
    if fresh
        && let Some(since) = *last_scan
        && !RatingRepo::has_new_without_imdb(pool, since)
            .await
            .map_err(db)?
    {
        return Ok(0);
    }
    let started = OffsetDateTime::now_utc();
    let wanted: HashSet<String> = RatingRepo::imdb_ids(pool)
        .await
        .map_err(db)?
        .into_iter()
        .collect();
    if wanted.is_empty() {
        return Ok(0);
    }
    if !fresh {
        download_dataset(&path).await?;
    }

    let file = path.clone();
    let scanned =
        tokio::task::spawn_blocking(move || scan_dataset(std::fs::File::open(file)?, &wanted))
            .await
            .map_err(|err| err.to_string())?;
    let (ids, ratings) = match scanned {
        Ok(found) => found,
        Err(err) => {
            // Damaged file: fetch it again next time.
            let _ = tokio::fs::remove_file(&path).await;
            return Err(err.to_string());
        }
    };
    let changed = RatingRepo::set_imdb(pool, &ids, &ratings)
        .await
        .map_err(db)?;
    *last_scan = Some(started);
    if changed > 0 {
        tracing::info!(changed, "IMDb scores updated");
    }
    Ok(changed)
}

/// Keeps `IMDb` scores current and drops Rotten Tomatoes scores that may no longer be kept.
pub fn spawn_rating_sync(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        let mut wait = FIRST_SYNC_DELAY;
        let mut last_scan = None;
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
            if let Err(err) = RatingRepo::purge_tomatoes(state.db.pool()).await {
                tracing::warn!(error = %err, "old Rotten Tomatoes scores not deleted");
            }
            wait = match sync_imdb(&state, &mut last_scan).await {
                Ok(_) => SYNC_INTERVAL,
                Err(err) => {
                    tracing::warn!(error = %err, "IMDb score sync failed");
                    RETRY_INTERVAL
                }
            };
        }
    });
}

// ---------------------------------------------------------------- Rotten Tomatoes

async fn mdblist_client(state: &AppState) -> Result<Option<MdblistClient>, DbError> {
    let secret = SecretRepo::get_latest_by_scope_and_purpose(
        state.db.pool(),
        &state.vault,
        SecretScope::System,
        MDBLIST_SECRET_PURPOSE,
    )
    .await?;
    Ok(secret
        .and_then(|(_, plain)| plain.into_utf8_string().ok())
        .map(MdblistClient::new))
}

async fn tomatoes(state: &AppState, is_movie: bool, tmdb_id: i64) -> Result<Option<i16>, DbError> {
    let pool = state.db.pool();
    if let Some(stored) = RatingRepo::tomatoes(pool, is_movie, tmdb_id).await? {
        return Ok(stored);
    }
    if mdblist_paused() {
        return Ok(None);
    }
    let Some(client) = mdblist_client(state).await? else {
        return Ok(None);
    };
    match client.tomatoes_critics(is_movie, tmdb_id).await {
        Ok(critics) => {
            RatingRepo::save_tomatoes(pool, is_movie, &[(tmdb_id, critics)]).await?;
            Ok(critics)
        }
        Err(err) => {
            tracing::warn!(error = %err, "Rotten Tomatoes score not fetched");
            pause_mdblist(Some(err.retry_after()));
            Ok(None)
        }
    }
}

/// Outcome of [`run_backfill`].
#[derive(Debug, Default)]
pub struct RatingBackfillReport {
    /// Works whose `IMDb` score is new or changed.
    pub imdb: u64,
    pub key_missing: bool,
    /// Works that got a Rotten Tomatoes score.
    pub scored: usize,
    /// Works looked up that have none.
    pub unscored: usize,
    /// Works left for later runs.
    pub left: usize,
    /// What went wrong, one line each.
    pub problems: Vec<String>,
}

impl RatingBackfillReport {
    /// One line for task records.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut line = format!("IMDb 更新 {} 部", self.imdb);
        let _ = if self.key_missing {
            write!(line, "，未配置 MDBList 密钥，跳过烂番茄")
        } else {
            write!(line, "，烂番茄补全 {} 部", self.scored)
        };
        if self.unscored > 0 {
            let _ = write!(line, "，未收录 {} 部", self.unscored);
        }
        if self.left > 0 {
            let _ = write!(line, "，剩余 {} 部", self.left);
        }
        line
    }
}

/// Updates `IMDb` scores and looks up works without a valid Rotten Tomatoes score, newest first.
/// `on_progress` gets the works done, their total and how many got a score.
pub async fn run_backfill<P, Fut>(
    state: &AppState,
    is_cancelled: &(impl Fn() -> bool + Sync),
    on_progress: &P,
) -> Result<RatingBackfillReport, DbError>
where
    P: Fn(usize, usize, usize) -> Fut + Sync,
    Fut: Future<Output = ()> + Send,
{
    let mut report = RatingBackfillReport::default();
    match sync_imdb(state, &mut None).await {
        Ok(changed) => report.imdb = changed,
        Err(err) => report.problems.push(format!("IMDb 评分更新失败：{err}")),
    }

    let pool = state.db.pool();
    let Some(client) = mdblist_client(state).await? else {
        report.key_missing = true;
        return Ok(report);
    };
    let (works, due) = RatingRepo::without_tomatoes(pool, BACKFILL_LIMIT).await?;
    report.left = usize::try_from(due).unwrap_or_default();
    if mdblist_paused() && !works.is_empty() {
        report
            .problems
            .push("MDBList 刚才报错或次数用完，正在等待恢复，本次跳过烂番茄".to_owned());
        return Ok(report);
    }

    let mut done = 0;
    for is_movie in [true, false] {
        let ids: Vec<i64> = works
            .iter()
            .filter(|w| w.0 == is_movie)
            .map(|w| w.1)
            .collect();
        for batch in ids.chunks(MDBLIST_BATCH) {
            if is_cancelled() {
                return Ok(report);
            }
            if done > 0 {
                tokio::time::sleep(BACKFILL_PAUSE).await;
            }
            on_progress(done, works.len(), report.scored).await;
            let scores = match client.tomatoes_critics_batch(is_movie, batch).await {
                Ok(scores) => scores,
                Err(err) => {
                    pause_mdblist(Some(err.retry_after()));
                    report.problems.push(err.to_string());
                    return Ok(report);
                }
            };
            RatingRepo::save_tomatoes(pool, is_movie, &scores).await?;
            let with_score = scores.iter().filter(|s| s.1.is_some()).count();
            report.scored += with_score;
            report.unscored += scores.len() - with_score;
            report.left = report.left.saturating_sub(scores.len());
            done += batch.len();
            on_progress(done, works.len(), report.scored).await;
        }
    }
    Ok(report)
}

#[derive(Debug, Serialize)]
pub struct ItemRatingsResponse {
    /// Rotten Tomatoes critic score in percent.
    pub tomatoes: Option<i16>,
}

/// `GET /api/v1/cinema/items/{id}/ratings` returns the scores that may have to be fetched first;
/// separate from the detail so a slow `MDBList` never holds up the page.
pub async fn get_item_ratings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    auth: AuthUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<ItemRatingsResponse>, ApiError> {
    let target = RatingRepo::target(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .ok_or_else(|| ApiError::not_found("未找到指定的影视条目", &request_id))?;
    verify_library_access(&auth.allowed_library_ids, target.library_id, &request_id)?;

    let tomatoes = match target.tmdb_id.and_then(|id| id.parse().ok()) {
        Some(tmdb_id) => tomatoes(&state, target.is_movie, tmdb_id)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?,
        None => None,
    };
    Ok(ApiSuccess::ok(ItemRatingsResponse { tomatoes }, request_id))
}

#[derive(Debug, Serialize)]
pub struct RatingSettingsResponse {
    pub mdblist_configured: bool,
}

#[derive(Debug, Deserialize)]
pub struct UpdateRatingSettingsRequest {
    /// Empty removes the stored key.
    pub mdblist_api_key: String,
}

/// `GET /api/v1/settings/ratings`
pub async fn get_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<RatingSettingsResponse>, ApiError> {
    let mdblist_configured =
        SecretRepo::has_scoped_secret(state.db.pool(), SecretScope::System, MDBLIST_SECRET_PURPOSE)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?;
    Ok(ApiSuccess::ok(
        RatingSettingsResponse { mdblist_configured },
        request_id,
    ))
}

/// `PUT /api/v1/settings/ratings` checks the `MDBList` key and stores it encrypted.
pub async fn update_settings(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(payload): Json<UpdateRatingSettingsRequest>,
) -> Result<ApiSuccess<RatingSettingsResponse>, ApiError> {
    let key = payload.mdblist_api_key.trim();
    let pool = state.db.pool();
    if key.is_empty() {
        SecretRepo::delete_scoped_secret(pool, SecretScope::System, MDBLIST_SECRET_PURPOSE)
            .await
            .map_err(|err| ApiError::from_db(&err, &request_id))?;
    } else {
        match MdblistClient::new(key.to_owned()).check_key().await {
            // A used-up quota still means the key is known.
            Ok(()) | Err(MdblistError::RateLimited { .. }) => {}
            Err(err) => {
                return Err(ApiError::bad_request(
                    "MDBLIST_KEY_CHECK_FAILED",
                    err.to_string(),
                    &request_id,
                ));
            }
        }
        SecretRepo::upsert_scoped_secret(
            pool,
            &state.vault,
            SecretScope::System,
            MDBLIST_SECRET_PURPOSE,
            key.as_bytes(),
        )
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    }
    pause_mdblist(None);
    Ok(ApiSuccess::ok(
        RatingSettingsResponse {
            mdblist_configured: !key.is_empty(),
        },
        request_id,
    ))
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    fn gz(text: &str) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(text.as_bytes()).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn only_wanted_titles_with_a_valid_score_are_taken() {
        let data = gz(
            "tconst\taverageRating\tnumVotes\ntt0000001\t5.7\t2100\ntt0133093\t8.7\t2200000\n\
             tt0903747\t\\N\t0\ntt0944947\t9.2\t2400000\n",
        );
        let wanted = ["tt0133093", "tt0903747", "tt0944947", "tt9999999"]
            .map(str::to_owned)
            .into();
        let (ids, ratings) = scan_dataset(data.as_slice(), &wanted).unwrap();
        assert_eq!(ids, ["tt0133093", "tt0944947"]);
        assert_eq!(ratings, [8.7, 9.2]);
    }

    #[test]
    fn backfill_summary_names_what_is_left() {
        let report = RatingBackfillReport {
            imdb: 3,
            scored: 700,
            unscored: 300,
            left: 1200,
            ..Default::default()
        };
        assert_eq!(
            report.summary(),
            "IMDb 更新 3 部，烂番茄补全 700 部，未收录 300 部，剩余 1200 部"
        );
        let no_key = RatingBackfillReport {
            key_missing: true,
            ..Default::default()
        };
        assert_eq!(
            no_key.summary(),
            "IMDb 更新 0 部，未配置 MDBList 密钥，跳过烂番茄"
        );
    }

    #[test]
    fn a_cut_off_file_is_an_error() {
        let data = gz(&"tt0133093\t8.7\t2200000\n".repeat(500));
        let wanted = HashSet::from(["tt0133093".to_owned()]);
        assert!(scan_dataset(&data[..data.len() / 2], &wanted).is_err());
        assert!(scan_dataset(b"<html>".as_slice(), &wanted).is_err());
    }
}
