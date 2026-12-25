//! Orderly process exit, for `docker stop` as well as a restart from the web console.
//!
//! Meridian cannot restart its own container, and does not need to: the process ends and the
//! container's `restart: unless-stopped` policy starts it again.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use meridian_db::OutboxRepo;
use tokio::sync::watch;
use uuid::Uuid;

use crate::state::AppState;

/// How long running jobs get to reach a safe boundary. Stays below Docker's default 10 s between
/// `SIGTERM` and `SIGKILL`.
const JOB_GRACE: Duration = Duration::from_secs(6);
/// Lets the reply to the restart request reach the browser first.
const RESTART_DELAY: Duration = Duration::from_millis(500);

/// Tells the whole process to wind down.
#[derive(Clone)]
pub struct Shutdown {
    signal: Arc<watch::Sender<bool>>,
    hold_jobs: Arc<AtomicBool>,
}

impl Default for Shutdown {
    fn default() -> Self {
        Self {
            signal: Arc::new(watch::channel(false).0),
            hold_jobs: Arc::default(),
        }
    }
}

impl Shutdown {
    /// Turns `true` once the process is stopping.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.signal.subscribe()
    }

    #[must_use]
    pub fn is_stopping(&self) -> bool {
        *self.signal.borrow()
    }

    /// Stops the process; unfinished jobs continue by themselves after the next start.
    pub fn stop(&self) {
        self.signal.send_replace(true);
    }

    /// Stops the process shortly after; unfinished jobs wait for an admin's decision.
    pub fn restart(&self) {
        self.hold_jobs.store(true, Ordering::Relaxed);
        let this = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(RESTART_DELAY).await;
            this.stop();
        });
    }
}

/// Identifies this run of the process.
#[must_use]
pub fn boot_id() -> Uuid {
    static ID: LazyLock<Uuid> = LazyLock::new(Uuid::new_v4);
    *ID
}

/// Whether something outside starts this process again when it exits.
#[must_use]
pub fn can_restart() -> bool {
    Path::new("/.dockerenv").exists() || Path::new("/run/.containerenv").exists()
}

/// Stops running jobs and puts them back in the queue. Called once the stop signal is out.
pub async fn park_jobs(state: &AppState) {
    let deadline = tokio::time::Instant::now() + JOB_GRACE;
    while state.event_bus.has_running_outbox_jobs() && tokio::time::Instant::now() < deadline {
        // Repeated because a job can register right after the signal.
        state.event_bus.signal_all_outbox_cancels();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let hold = state.shutdown.hold_jobs.load(Ordering::Relaxed);
    match OutboxRepo::interrupt_running(state.db.pool(), hold).await {
        Ok(0) => {}
        Ok(jobs) => tracing::info!(jobs, hold, "unfinished jobs kept for the next start"),
        Err(err) => tracing::error!(error = %err, "failed to put running jobs back in the queue"),
    }
}

/// Resolves when the operating system or Docker asks the process to stop.
pub async fn stop_requested() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    if let Err(err) = tokio::signal::ctrl_c().await {
        tracing::error!(error = %err, "failed to listen for ctrl-c signal");
        std::future::pending::<()>().await;
    }
}
