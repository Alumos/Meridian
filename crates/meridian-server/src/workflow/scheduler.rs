//! Starts timed workflows when they are due.

use std::time::Duration;

use meridian_db::WorkflowRepo;
use time::OffsetDateTime;
use tokio::sync::watch;

use crate::state::AppState;

const TICK: Duration = Duration::from_secs(30);
const INITIAL_LOGO_BACKFILL_DELAY: Duration = Duration::from_secs(10);

/// Checks every 30 s which enabled timed workflows are due and starts them.
pub fn spawn_workflow_scheduler(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        match WorkflowRepo::fail_orphaned_runs(state.db.pool()).await {
            Ok(n) if n > 0 => tracing::warn!(n, "marked interrupted workflow runs as failed"),
            Ok(_) => {}
            Err(err) => tracing::warn!(error = %err, "failed to close interrupted workflow runs"),
        }
        super::presets::seed(&state).await;
        let startup_state = state.clone();
        let mut startup_shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = startup_shutdown.changed() => {
                    if *startup_shutdown.borrow() {
                        return;
                    }
                }
                () = tokio::time::sleep(INITIAL_LOGO_BACKFILL_DELAY) => {}
            }
            crate::logo_sync::trigger_initial_backfill_if_due(&startup_state).await;
            tokio::select! {
                _ = startup_shutdown.changed() => {
                    if *startup_shutdown.borrow() {
                        return;
                    }
                }
                () = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
            crate::season_poster_sync::trigger_initial_backfill_if_due(&startup_state).await;
        });
        loop {
            tick(&state).await;
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                () = tokio::time::sleep(TICK) => {}
            }
        }
    });
}

async fn tick(state: &AppState) {
    let pool = state.db.pool();
    let workflows = match WorkflowRepo::list_enabled(pool).await {
        Ok(list) => list,
        Err(err) => {
            tracing::warn!(error = %err, "workflow scheduler failed to list workflows");
            return;
        }
    };
    let now = OffsetDateTime::now_utc();
    for wf in workflows {
        let last = WorkflowRepo::last_scheduled_start(pool, wf.id)
            .await
            .ok()
            .flatten();
        let Some(next) = super::next_run_at(&wf.trigger_spec, true, wf.updated_at, last) else {
            continue;
        };
        if next > now
            || WorkflowRepo::has_active_run(pool, wf.id)
                .await
                .unwrap_or(true)
        {
            continue;
        }
        tracing::info!(workflow = %wf.name, "starting scheduled workflow");
        if let Err(err) = super::start_run(state, &wf, "schedule").await {
            tracing::warn!(workflow = %wf.name, error = %err, "failed to start scheduled workflow");
        }
    }
}
