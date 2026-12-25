//! Backfill engine that fetches `ClearLogo` artwork for `TMDb` works scraped without one.
//!
//! Invoked by the built-in `system.logo-backfill` workflow so users can schedule, toggle, run,
//! cancel, and track progress directly from Automation and Task Records.

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use meridian_db::{LogoSyncDue, MediaRepo, WorkflowRepo};
use meridian_media::MediaError;
use meridian_media::scrape::{ImageVariant, TmdbClient};

use crate::state::AppState;

const SYNC_PAUSE: Duration = Duration::from_millis(120);
const MAX_CONSECUTIVE_ERRORS: usize = 3;

/// Live progress snapshot reported while [`run_backfill`] scans pending works.
#[derive(Debug, Clone)]
pub struct LogoBackfillProgress {
    pub done: usize,
    pub total: usize,
    pub cached: usize,
    pub failed: usize,
    pub current: Option<String>,
}

/// Outcome returned by [`run_backfill`].
#[derive(Debug, Clone, Default)]
pub struct LogoBackfillReport {
    pub total: usize,
    pub processed: usize,
    pub cached: usize,
    pub missing: usize,
    /// One line per work that failed transiently and will retry next run.
    pub failed: Vec<String>,
    pub tmdb_unconfigured: bool,
}

impl LogoBackfillReport {
    fn snapshot(&self, done: usize, current: Option<String>) -> LogoBackfillProgress {
        LogoBackfillProgress {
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
pub fn format_backfill_summary(report: &LogoBackfillReport) -> String {
    if report.tmdb_unconfigured {
        return "未配置 TMDb 密钥，已跳过".to_owned();
    }
    if report.total == 0 {
        return "全部作品已完成艺术字检查，无需补全".to_owned();
    }
    let mut parts = vec![format!("检查 {} 部", report.processed)];
    if report.cached > 0 {
        parts.push(format!("获取 {} 个艺术字", report.cached));
    }
    if report.missing > 0 {
        parts.push(format!("无图 {} 部", report.missing));
    }
    if !report.failed.is_empty() {
        parts.push(format!("失败 {} 部", report.failed.len()));
    }
    parts.join("，")
}

fn infer_original_language(countries: &[String]) -> Option<&'static str> {
    match countries.first().map(String::as_str)? {
        "JP" => Some("ja"),
        "KR" => Some("ko"),
        "CN" | "TW" | "HK" => Some("zh"),
        "US" | "GB" | "AU" | "CA" => Some("en"),
        _ => None,
    }
}

enum SyncOutcome {
    Cached,
    Missing,
    Failed(String),
}

async fn sync_one(
    state: &AppState,
    client: &TmdbClient,
    root: &Path,
    due: &LogoSyncDue,
) -> Result<SyncOutcome, MediaError> {
    let pool = state.db.pool();
    let Ok(tmdb_id) = due.media_external_id.parse::<u64>() else {
        MediaRepo::set_work_logo_sha(pool, &due.media_kind, &due.media_external_id, None).await?;
        return Ok(SyncOutcome::Missing);
    };
    let is_tv = due.media_kind != "movie";
    match client
        .media_logo_url(
            is_tv,
            tmdb_id,
            infer_original_language(&due.origin_countries),
        )
        .await
    {
        Ok(Some(url)) => match state
            .media_pipeline
            .image_store
            .ingest_url(pool, root, &url, ImageVariant::Logo)
            .await
        {
            Ok(asset) => {
                MediaRepo::set_work_logo_sha(
                    pool,
                    &due.media_kind,
                    &due.media_external_id,
                    Some(&asset.sha256_hex),
                )
                .await?;
                Ok(SyncOutcome::Cached)
            }
            // Keep the key absent so a transient image download failure retries next cycle.
            Err(err) => {
                tracing::debug!(
                    tmdb_id,
                    media_kind = %due.media_kind,
                    error = %err,
                    "clearlogo image not cached"
                );
                Ok(SyncOutcome::Failed(err.to_string()))
            }
        },
        Ok(None) | Err(MediaError::MetadataNotFound(_)) => {
            MediaRepo::set_work_logo_sha(pool, &due.media_kind, &due.media_external_id, None)
                .await?;
            Ok(SyncOutcome::Missing)
        }
        Err(err) => {
            tracing::warn!(
                tmdb_id,
                media_kind = %due.media_kind,
                error = %err,
                "clearlogo lookup failed"
            );
            Err(err)
        }
    }
}

/// Fetches and caches `ClearLogo` artwork for every `TMDb` work missing `logo_sha`.
pub async fn run_backfill<F, P, Fut>(
    state: &AppState,
    is_cancelled: &F,
    on_progress: &P,
) -> Result<LogoBackfillReport, String>
where
    F: Fn() -> bool + Sync,
    P: Fn(LogoBackfillProgress) -> Fut + Sync,
    Fut: Future<Output = ()> + Send,
{
    let works = MediaRepo::list_works_due_for_logo(state.db.pool())
        .await
        .map_err(|err| err.to_string())?;
    if works.is_empty() {
        return Ok(LogoBackfillReport::default());
    }

    let client = match state.media_pipeline.build_tmdb_client().await {
        Ok(client) => client,
        Err(MediaError::ScraperNotConfigured(_)) => {
            return Ok(LogoBackfillReport {
                total: works.len(),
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

    let total = works.len();
    let mut report = LogoBackfillReport {
        total,
        ..Default::default()
    };
    let mut consecutive_errors = 0_usize;

    for (idx, due) in works.iter().enumerate() {
        if is_cancelled() {
            break;
        }
        let current_label = format!("《{}》", due.title);
        on_progress(report.snapshot(idx, Some(current_label.clone()))).await;

        match sync_one(state, &client, root, due).await {
            Ok(SyncOutcome::Cached) => {
                consecutive_errors = 0;
                report.cached += 1;
            }
            Ok(SyncOutcome::Missing) => {
                consecutive_errors = 0;
                report.missing += 1;
            }
            Ok(SyncOutcome::Failed(msg)) => {
                consecutive_errors = 0;
                report.failed.push(format!("{current_label}：{msg}"));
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
                        "连续获取失败：{err}（已处理 {}/{}，获取 {} 个）",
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
        "clearlogo backfill finished"
    );
    Ok(report)
}

/// Starts the built-in `system.logo-backfill` workflow once on boot when enabled and work is waiting.
pub async fn trigger_initial_backfill_if_due(state: &AppState) {
    let pool = state.db.pool();
    let wf =
        match WorkflowRepo::get_by_slug(pool, crate::workflow::presets::SLUG_LOGO_BACKFILL).await {
            Ok(Some(wf)) if wf.enabled => wf,
            Ok(_) => return,
            Err(err) => {
                tracing::warn!(error = %err, "clearlogo startup check: cannot load workflow");
                return;
            }
        };
    if WorkflowRepo::has_active_run(pool, wf.id)
        .await
        .unwrap_or(true)
    {
        return;
    }
    match MediaRepo::count_works_due_for_logo(pool).await {
        Ok(due) if due > 0 => {}
        Ok(_) => return,
        Err(err) => {
            tracing::warn!(error = %err, "clearlogo startup check: cannot count due works");
            return;
        }
    }
    if state.media_pipeline.build_tmdb_client().await.is_err() {
        return;
    }
    tracing::info!(workflow = %wf.name, "starting initial clearlogo backfill workflow");
    if let Err(err) = crate::workflow::start_run(state, &wf, "schedule").await {
        tracing::warn!(error = %err, "clearlogo startup check: failed to start workflow");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_language_from_primary_origin_country() {
        assert_eq!(infer_original_language(&["JP".into()]), Some("ja"));
        assert_eq!(
            infer_original_language(&["TW".into(), "US".into()]),
            Some("zh")
        );
        assert_eq!(infer_original_language(&["FR".into()]), None);
        assert_eq!(infer_original_language(&[]), None);
    }

    #[test]
    fn formats_backfill_summary_for_empty_and_mixed_runs() {
        assert_eq!(
            format_backfill_summary(&LogoBackfillReport::default()),
            "全部作品已完成艺术字检查，无需补全"
        );
        assert_eq!(
            format_backfill_summary(&LogoBackfillReport {
                total: 2,
                tmdb_unconfigured: true,
                ..Default::default()
            }),
            "未配置 TMDb 密钥，已跳过"
        );
        assert_eq!(
            format_backfill_summary(&LogoBackfillReport {
                total: 5,
                processed: 5,
                cached: 3,
                missing: 1,
                failed: vec!["《测试片》：超时".into()],
                tmdb_unconfigured: false,
            }),
            "检查 5 部，获取 3 个艺术字，无图 1 部，失败 1 部"
        );
    }
}
