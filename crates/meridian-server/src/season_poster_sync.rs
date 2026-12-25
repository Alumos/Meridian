//! Backfill engine that fetches per-season posters for existing `TMDb` series.
//!
//! Invoked by the built-in `system.season-poster-backfill` workflow so users can schedule,
//! toggle, run, cancel, and track progress directly from Automation and Task Records.

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use meridian_db::{MediaRepo, SeasonPosterSyncDue, WorkflowRepo};
use meridian_media::MediaError;
use meridian_media::scrape::{ImageVariant, TmdbClient};

use crate::state::AppState;

const SYNC_PAUSE: Duration = Duration::from_millis(120);
const MAX_CONSECUTIVE_ERRORS: usize = 3;

/// Live progress snapshot reported while [`run_backfill`] scans pending series.
#[derive(Debug, Clone)]
pub struct SeasonPosterBackfillProgress {
    pub done: usize,
    pub total: usize,
    pub cached: usize,
    pub failed: usize,
    pub current: Option<String>,
}

/// Outcome returned by [`run_backfill`].
#[derive(Debug, Clone, Default)]
pub struct SeasonPosterBackfillReport {
    pub total: usize,
    pub processed: usize,
    pub cached: usize,
    pub missing: usize,
    pub failed: Vec<String>,
    pub tmdb_unconfigured: bool,
}

impl SeasonPosterBackfillReport {
    fn snapshot(&self, done: usize, current: Option<String>) -> SeasonPosterBackfillProgress {
        SeasonPosterBackfillProgress {
            done,
            total: self.total,
            cached: self.cached,
            failed: self.failed.len(),
            current,
        }
    }
}

/// Formats a concise Chinese summary line for workflow logs and run history.
#[must_use]
pub fn format_backfill_summary(report: &SeasonPosterBackfillReport) -> String {
    if report.tmdb_unconfigured {
        return "未配置 TMDb 密钥，已跳过".to_owned();
    }
    if report.total == 0 {
        return "全部剧集已完成季封面检查，无需补全".to_owned();
    }
    let mut parts = vec![format!("检查 {} 部", report.processed)];
    if report.cached > 0 {
        parts.push(format!("补全 {} 张季封面", report.cached));
    }
    if report.missing > 0 {
        parts.push(format!("无图 {} 季", report.missing));
    }
    if !report.failed.is_empty() {
        parts.push(format!("失败 {} 处", report.failed.len()));
    }
    parts.join("，")
}

struct SeriesOutcome {
    cached: usize,
    missing: usize,
    failed: Vec<String>,
}

async fn sync_one(
    state: &AppState,
    client: &TmdbClient,
    root: &Path,
    due: &SeasonPosterSyncDue,
) -> Result<SeriesOutcome, MediaError> {
    let pool = state.db.pool();
    let Ok(tmdb_id) = due.media_external_id.parse::<u64>() else {
        MediaRepo::apply_series_season_posters(
            pool,
            &due.media_kind,
            &due.media_external_id,
            &[],
            &due.season_numbers,
        )
        .await?;
        return Ok(SeriesOutcome {
            cached: 0,
            missing: due.season_numbers.len(),
            failed: Vec::new(),
        });
    };

    let details = match client.tv_details(tmdb_id).await {
        Ok(d) => d,
        Err(MediaError::MetadataNotFound(_)) => {
            MediaRepo::apply_series_season_posters(
                pool,
                &due.media_kind,
                &due.media_external_id,
                &[],
                &due.season_numbers,
            )
            .await?;
            return Ok(SeriesOutcome {
                cached: 0,
                missing: due.season_numbers.len(),
                failed: Vec::new(),
            });
        }
        Err(err) => return Err(err),
    };

    let mut pairs: Vec<(i32, Option<String>)> = Vec::new();
    let mut checked: Vec<i32> = Vec::new();
    let mut cached = 0_usize;
    let mut missing = 0_usize;
    let mut failed = Vec::new();

    for &season_num in &due.season_numbers {
        let poster_url = details
            .seasons
            .iter()
            .find(|s| s.season_number == season_num)
            .and_then(|s| s.poster_url.as_deref());
        if let Some(url) = poster_url {
            match state
                .media_pipeline
                .image_store
                .ingest_url(pool, root, url, ImageVariant::Poster)
                .await
            {
                Ok(asset) => {
                    pairs.push((season_num, Some(asset.sha256_hex)));
                    checked.push(season_num);
                    cached += 1;
                }
                Err(err) => {
                    // Keep unchecked so transient download failures retry on the next run.
                    tracing::debug!(
                        tmdb_id,
                        season_num,
                        error = %err,
                        "season poster image not cached"
                    );
                    failed.push(format!("《{}》第 {season_num} 季：{err}", due.title));
                }
            }
        } else {
            pairs.push((season_num, None));
            checked.push(season_num);
            missing += 1;
        }
    }

    let borrowed: Vec<(i32, Option<&str>)> =
        pairs.iter().map(|(n, sha)| (*n, sha.as_deref())).collect();
    MediaRepo::apply_series_season_posters(
        pool,
        &due.media_kind,
        &due.media_external_id,
        &borrowed,
        &checked,
    )
    .await?;

    Ok(SeriesOutcome {
        cached,
        missing,
        failed,
    })
}

/// Fetches and caches missing per-season posters for every unchecked `TMDb` series.
pub async fn run_backfill<F, P, Fut>(
    state: &AppState,
    is_cancelled: &F,
    on_progress: &P,
) -> Result<SeasonPosterBackfillReport, String>
where
    F: Fn() -> bool + Sync,
    P: Fn(SeasonPosterBackfillProgress) -> Fut + Sync,
    Fut: Future<Output = ()> + Send,
{
    let series = MediaRepo::list_series_due_for_season_posters(state.db.pool())
        .await
        .map_err(|err| err.to_string())?;
    if series.is_empty() {
        return Ok(SeasonPosterBackfillReport::default());
    }

    let client = match state.media_pipeline.build_tmdb_client().await {
        Ok(client) => client,
        Err(MediaError::ScraperNotConfigured(_)) => {
            return Ok(SeasonPosterBackfillReport {
                total: series.len(),
                tmdb_unconfigured: true,
                ..Default::default()
            });
        }
        Err(err) => return Err(err.to_string()),
    };
    let paths = state
        .media_pipeline
        .load_storage_paths()
        .await
        .map_err(|err| err.to_string())?;
    let root = Path::new(&paths.cache_images_dir);

    let total = series.len();
    let mut report = SeasonPosterBackfillReport {
        total,
        ..Default::default()
    };
    let mut consecutive_errors = 0_usize;

    for (idx, due) in series.iter().enumerate() {
        if is_cancelled() {
            break;
        }
        let current_label = format!("《{}》", due.title);
        on_progress(report.snapshot(idx, Some(current_label.clone()))).await;

        match sync_one(state, &client, root, due).await {
            Ok(outcome) => {
                consecutive_errors = 0;
                report.cached += outcome.cached;
                report.missing += outcome.missing;
                report.failed.extend(outcome.failed);
            }
            Err(err @ MediaError::ScraperNotConfigured(_)) => {
                report.tmdb_unconfigured = true;
                return Err(err.to_string());
            }
            Err(err) => {
                consecutive_errors += 1;
                report.failed.push(format!("{current_label}：{err}"));
                if consecutive_errors >= MAX_CONSECUTIVE_ERRORS {
                    report.processed += 1;
                    return Err(format!(
                        "连续获取失败：{err}（已处理 {}/{}，补全 {} 张）",
                        report.processed, report.total, report.cached
                    ));
                }
            }
        }

        report.processed += 1;
        on_progress(report.snapshot(report.processed, Some(current_label))).await;
        if !is_cancelled() && idx + 1 < total {
            tokio::time::sleep(SYNC_PAUSE).await;
        }
    }

    on_progress(report.snapshot(report.processed, None)).await;
    tracing::info!(
        total = report.total,
        processed = report.processed,
        cached = report.cached,
        missing = report.missing,
        failed = report.failed.len(),
        "season poster backfill finished"
    );
    Ok(report)
}

/// Starts the built-in `system.season-poster-backfill` workflow once on boot when due.
pub async fn trigger_initial_backfill_if_due(state: &AppState) {
    let pool = state.db.pool();
    let wf = match WorkflowRepo::get_by_slug(
        pool,
        crate::workflow::presets::SLUG_SEASON_POSTER_BACKFILL,
    )
    .await
    {
        Ok(Some(wf)) if wf.enabled => wf,
        Ok(_) => return,
        Err(err) => {
            tracing::warn!(error = %err, "season poster startup check: cannot load workflow");
            return;
        }
    };
    if WorkflowRepo::has_active_run(pool, wf.id)
        .await
        .unwrap_or(true)
    {
        return;
    }
    match MediaRepo::count_series_due_for_season_posters(pool).await {
        Ok(due) if due > 0 => {}
        Ok(_) => return,
        Err(err) => {
            tracing::warn!(error = %err, "season poster startup check: cannot count due series");
            return;
        }
    }
    if state.media_pipeline.build_tmdb_client().await.is_err() {
        return;
    }
    tracing::info!(workflow = %wf.name, "starting initial season poster backfill workflow");
    if let Err(err) = crate::workflow::start_run(state, &wf, "schedule").await {
        tracing::warn!(error = %err, "season poster startup check: failed to start workflow");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_backfill_summary_variants() {
        assert_eq!(
            format_backfill_summary(&SeasonPosterBackfillReport::default()),
            "全部剧集已完成季封面检查，无需补全"
        );
        assert_eq!(
            format_backfill_summary(&SeasonPosterBackfillReport {
                total: 2,
                tmdb_unconfigured: true,
                ..Default::default()
            }),
            "未配置 TMDb 密钥，已跳过"
        );
        assert_eq!(
            format_backfill_summary(&SeasonPosterBackfillReport {
                total: 4,
                processed: 4,
                cached: 7,
                missing: 1,
                failed: vec!["《测试剧》第 2 季：超时".into()],
                tmdb_unconfigured: false,
            }),
            "检查 4 部，补全 7 张季封面，无图 1 季，失败 1 处"
        );
    }
}
