//! On-the-fly conversion for videos a browser cannot play directly: HLS made by `ffmpeg`, on the
//! GPU when there is one. Work only happens while somebody is watching; what was converted stays
//! in a size-limited cache for a few days, so it is not converted again.

pub mod args;
pub mod cache;
pub mod detect;
pub mod playlist;
pub mod relay;
pub mod session;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use meridian_db::{DbError, PgPool, SystemSettingsRepo};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, watch};
use uuid::Uuid;

use self::cache::Cache;
use self::detect::Capabilities;
use self::session::{Activity, Session};
use crate::state::AppState;
use crate::viewer_network::{Connection, HomeNetworks, Viewer};

const SETTINGS_KEY: &str = "transcoding";
/// Sessions live as long as the signed play addresses do.
const SESSION_TTL: Duration = Duration::from_hours(6);
const MAX_SESSIONS: usize = 64;
const TICK: Duration = Duration::from_secs(1);

/// Console-managed options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscodeSettings {
    pub enabled: bool,
    /// Use the GPU when one works.
    pub hardware: bool,
    /// Videos converted at the same time; copied ones cost next to nothing and do not count.
    pub max_jobs: u8,
    /// Viewers outside the home network are asked before their videos are converted.
    pub confirm_remote: bool,
    /// Converted segments kept for reuse, in GB; 0 keeps only what playback needs right now.
    pub cache_gb: u16,
    /// Days a converted film stays after it was last watched.
    pub cache_days: u16,
}

impl TranscodeSettings {
    pub const MAX_CACHE_GB: u16 = 4096;
    pub const MAX_CACHE_DAYS: u16 = 30;

    /// Brings stored or submitted values into range.
    #[must_use]
    pub fn clamped(mut self) -> Self {
        self.max_jobs = self.max_jobs.clamp(1, 8);
        self.cache_gb = self.cache_gb.min(Self::MAX_CACHE_GB);
        self.cache_days = self.cache_days.clamp(1, Self::MAX_CACHE_DAYS);
        self
    }

    fn cache_bytes(self) -> u64 {
        u64::from(self.cache_gb) * 1024 * 1024 * 1024
    }

    fn cache_keep(self) -> Duration {
        Duration::from_hours(24 * u64::from(self.cache_days))
    }
}

impl Default for TranscodeSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            hardware: true,
            max_jobs: 2,
            confirm_remote: true,
            cache_gb: 20,
            cache_days: 3,
        }
    }
}

/// Loads the stored options.
pub async fn load_settings(pool: &PgPool) -> Result<TranscodeSettings, DbError> {
    Ok(
        SystemSettingsRepo::get_typed_or_default::<TranscodeSettings>(pool, SETTINGS_KEY)
            .await?
            .clamped(),
    )
}

/// Stores the options.
pub async fn save_settings(
    pool: &PgPool,
    settings: TranscodeSettings,
    user_id: Uuid,
) -> Result<(), DbError> {
    let value = serde_json::to_value(settings).unwrap_or_default();
    SystemSettingsRepo::upsert_json(pool, SETTINGS_KEY, &value, Some(user_id)).await?;
    Ok(())
}

#[derive(Clone, Default)]
pub struct TranscodeService {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    sessions: StdMutex<HashMap<Uuid, Arc<Session>>>,
    capabilities: Mutex<Option<(bool, Arc<Capabilities>)>>,
    home: HomeNetworks,
    cache: Arc<Cache>,
    /// The options in force, for housekeeping.
    settings: StdMutex<TranscodeSettings>,
    /// Folder of the cache, once known.
    root: StdMutex<Option<PathBuf>>,
}

impl TranscodeService {
    /// Where the sender of a request is.
    pub async fn locate(&self, connection: &Connection) -> Viewer {
        self.inner.home.locate(connection).await
    }

    /// Whether the sender has to agree before videos are converted for them.
    pub async fn must_confirm(&self, settings: TranscodeSettings, connection: &Connection) -> bool {
        settings.confirm_remote && !self.locate(connection).await.is_local()
    }

    /// What the machine can do; detected once, and again when `hardware` changes.
    pub async fn capabilities(&self, hardware: bool) -> Arc<Capabilities> {
        let mut cached = self.inner.capabilities.lock().await;
        if let Some((wanted, found)) = cached.as_ref()
            && *wanted == hardware
        {
            return Arc::clone(found);
        }
        let found = Arc::new(detect::detect(hardware).await);
        tracing::info!(
            available = found.available,
            version = found.version.as_deref(),
            device = found.device.as_deref(),
            driver = found.driver.as_deref(),
            reason = found.reason.as_deref(),
            "transcoding capabilities detected"
        );
        *cached = Some((hardware, Arc::clone(&found)));
        found
    }

    /// Puts new options into force.
    pub fn apply(&self, settings: TranscodeSettings) {
        *self
            .inner
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = settings;
    }

    fn settings(&self) -> TranscodeSettings {
        *self
            .inner
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Where converted segments are kept.
    #[must_use]
    pub fn cache(&self) -> Arc<Cache> {
        Arc::clone(&self.inner.cache)
    }

    /// Remembers the cache folder, which the console may move.
    pub fn set_root(&self, root: PathBuf) {
        *self
            .inner
            .root
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(root);
    }

    /// Bytes of converted segments on disk.
    #[must_use]
    pub fn cache_bytes(&self) -> u64 {
        self.inner.cache.bytes()
    }

    /// Whether one more video may be re-encoded under `settings`.
    #[must_use]
    pub fn has_room(&self, settings: TranscodeSettings) -> bool {
        self.running() < usize::from(settings.max_jobs.max(1))
    }

    /// Forgets the detected capabilities.
    pub async fn redetect(&self) {
        *self.inner.capabilities.lock().await = None;
    }

    #[must_use]
    pub fn get(&self, id: Uuid) -> Option<Arc<Session>> {
        self.sessions().get(&id).cloned()
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Arc<Session>>> {
        self.inner
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn all(&self) -> Vec<Arc<Session>> {
        self.sessions().values().cloned().collect()
    }

    /// Videos being re-encoded right now.
    #[must_use]
    pub fn running(&self) -> usize {
        self.sessions()
            .values()
            .filter(|session| session.is_encoding())
            .count()
    }

    /// Registers a new session; the oldest one goes when there are too many.
    pub async fn insert(&self, session: Session) -> Arc<Session> {
        let session = Arc::new(session);
        let evicted = {
            let mut sessions = self.sessions();
            let oldest = (sessions.len() >= MAX_SESSIONS)
                .then(|| sessions.values().min_by_key(|s| s.created).cloned())
                .flatten();
            if let Some(oldest) = &oldest {
                sessions.remove(&oldest.job.id);
            }
            sessions.insert(session.job.id, Arc::clone(&session));
            oldest
        };
        if let Some(evicted) = evicted {
            evicted.close().await;
        }
        session
    }

    /// Ends one session.
    pub async fn close(&self, id: Uuid) {
        let session = self.sessions().remove(&id);
        if let Some(session) = session {
            session.close().await;
        }
    }

    async fn close_all(&self) {
        let all: Vec<_> = self
            .sessions()
            .drain()
            .map(|(_, session)| session)
            .collect();
        for session in all {
            session.close().await;
        }
    }

    async fn tick(&self) {
        let settings = self.settings();
        let root = self
            .inner
            .root
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let cache = &self.inner.cache;
        cache
            .sweep(
                root.as_deref(),
                settings.cache_bytes(),
                settings.cache_keep(),
            )
            .await;
        let has_room = || self.has_room(settings);
        for session in self.all() {
            if session.created.elapsed() >= SESSION_TTL {
                self.close(session.job.id).await;
                continue;
            }
            session.tick(&has_room, cache.is_full()).await;
        }
    }

    /// `(user, file, target)` of every open session, for the now-playing board.
    #[must_use]
    pub fn board(&self) -> Vec<(Uuid, Uuid, String)> {
        self.all()
            .iter()
            .map(|s| {
                let target = &s.job.target;
                (
                    s.job.user_id,
                    s.job.media_file_id,
                    format!(
                        "{}P · {:.1} Mbps",
                        target.height,
                        f64::from(target.kbps) / 1000.0
                    ),
                )
            })
            .collect()
    }

    /// What is being re-encoded right now, for the settings page.
    pub async fn activity(&self) -> Vec<Activity> {
        let mut out = Vec::new();
        for session in self.all() {
            if session.is_encoding() {
                out.push(session.activity().await);
            }
        }
        out
    }
}

/// Parent directory of all sessions' segments, next to the image cache.
pub async fn work_dir(state: &AppState) -> Option<PathBuf> {
    let paths = state.media_pipeline.load_storage_paths().await.ok()?;
    let dir = PathBuf::from(paths.cache_images_dir).join("transcode");
    // `ffmpeg` and the player must agree on the place whatever the working directory is.
    Some(std::path::absolute(&dir).unwrap_or(dir))
}

/// Looks after the sessions until shutdown, then ends them all.
pub fn spawn_transcode_housekeeping(state: AppState, mut shutdown: watch::Receiver<bool>) {
    tokio::spawn(async move {
        // What an earlier process converted can still be used.
        if let Some(dir) = work_dir(&state).await {
            state.transcode.cache().load(&dir).await;
            state.transcode.set_root(dir);
        }
        if let Ok(settings) = load_settings(state.db.pool()).await {
            state.transcode.apply(settings);
            // Look at the GPU before the first video needs it.
            if settings.enabled {
                state.transcode.capabilities(settings.hardware).await;
            }
        }
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                _ = shutdown.changed() => break,
            }
            state.transcode.tick().await;
        }
        state.transcode.close_all().await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_settings_still_load() {
        let saved = serde_json::json!({"enabled": true, "hardware": false, "max_jobs": 3});
        let settings: TranscodeSettings = serde_json::from_value(saved).unwrap();
        assert!(settings.confirm_remote && !settings.hardware && settings.max_jobs == 3);
        assert_eq!((settings.cache_gb, settings.cache_days), (20, 3));
    }

    #[test]
    fn keeps_options_in_range() {
        let wild = TranscodeSettings {
            max_jobs: 0,
            cache_gb: u16::MAX,
            cache_days: 0,
            ..TranscodeSettings::default()
        }
        .clamped();
        assert_eq!(
            (wild.max_jobs, wild.cache_gb, wild.cache_days),
            (1, 4096, 1)
        );
    }
}
