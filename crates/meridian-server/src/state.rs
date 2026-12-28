//! Shared application state, L1 `Moka` + L2 `Valkey` session cache, event bus, and QR pending stores.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use meridian_core::{AppConfig, SecretVault, UserRole};
use meridian_db::Database;
use meridian_media::{
    MediaPipelineService, OrganizeActionMode, OrganizeBatchReport, ScanSourceMode,
};
use meridian_plugin_host::PluginRuntimeService;
use meridian_storage::{LocalFsService, StoragePool};
use moka::future::Cache;
use p115_client::{OpenApiQrSession, P115Client, QrSession};
use p115_core::ClientApp;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::cache::TieredCache;
use crate::danmaku::DanmakuService;
use crate::events::EventBus;

/// Cached authenticated user entry stored in L1 `Moka` and L2 `Valkey` keyed by SHA-256 token hash.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedSessionUser {
    pub token_id: Uuid,
    pub user_id: Uuid,
    pub username: String,
    pub role: UserRole,
    pub allowed_library_ids: Vec<Uuid>,
    pub max_content_rating: Option<String>,
    pub max_concurrent_streams: i32,
    pub personal_p115_acct_id: Option<Uuid>,
    pub playback_account_policy: String,
    #[serde(default)]
    pub can_request: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
}

/// Active Cookie QR login session held server-side during wizard or console binding.
#[derive(Clone)]
pub struct PendingQrSession {
    pub session: QrSession,
    pub client: P115Client,
}

/// Active `OpenAPI` PKCE QR authorization session held server-side.
#[derive(Clone)]
pub struct PendingOpenApiQrSession {
    pub session: OpenApiQrSession,
    pub client: P115Client,
}

/// Confirmed 115 Cookie credential held strictly in server memory until persisted.
#[derive(Clone)]
pub struct ConfirmedP115Pending {
    pub p115_uid: u64,
    pub user_name: String,
    pub ssoent: String,
    pub app: ClientApp,
    pub cookie_plaintext: String,
}

/// Confirmed 115 `OpenAPI` token pair held strictly in server memory until persisted.
#[derive(Clone)]
pub struct ConfirmedOpenApiPending {
    pub p115_uid: Option<u64>,
    pub user_name: String,
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in_sec: u64,
}

/// Tracked status of a background or synchronous media scan & organize task.
#[derive(Debug, Clone, Serialize)]
pub struct MediaScanTaskStatus {
    pub task_id: Uuid,
    pub status: String,
    pub source_mode: ScanSourceMode,
    pub action_mode: OrganizeActionMode,
    pub label: String,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub finished_at: Option<OffsetDateTime>,
    pub report: Option<OrganizeBatchReport>,
    pub error: Option<String>,
}

/// Small, bounded, expiring in-memory map for transient flows (login QR, pickers, bot buttons).
#[derive(Clone)]
pub struct ExpiringStore<K, V> {
    inner: Arc<Mutex<HashMap<K, (Instant, V)>>>,
    ttl: Duration,
    max_entries: usize,
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> ExpiringStore<K, V> {
    #[must_use]
    pub fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            inner: Arc::default(),
            ttl,
            max_entries,
        }
    }

    fn with_live_entries<T>(
        &self,
        f: impl FnOnce(&mut HashMap<K, (Instant, V)>, Instant) -> T,
    ) -> T {
        let mut entries = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        entries.retain(|_, (expires, _)| *expires > now);
        f(&mut entries, now)
    }

    #[must_use]
    pub fn get(&self, id: &K) -> Option<V> {
        self.with_live_entries(|entries, _| entries.get(id).map(|(_, value)| value.clone()))
    }

    /// Reads an entry and extends its expiration by `ttl` (sliding expiration).
    #[must_use]
    pub fn touch(&self, id: &K) -> Option<V> {
        self.with_live_entries(|entries, now| {
            let (expires, value) = entries.get_mut(id)?;
            *expires = now + self.ttl;
            Some(value.clone())
        })
    }

    pub fn insert(&self, id: K, value: V) {
        self.with_live_entries(|entries, now| {
            if entries.len() >= self.max_entries
                && !entries.contains_key(&id)
                && let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, (expiration, _))| *expiration)
                    .map(|(k, _)| k.clone())
            {
                entries.remove(&oldest);
            }
            entries.insert(id, (now + self.ttl, value));
        });
    }

    pub fn remove(&self, id: &K) -> Option<V> {
        self.with_live_entries(|entries, _| entries.remove(id).map(|(_, value)| value))
    }
}

/// Shared state injected into all Axum route handlers.
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub db: Database,
    pub vault: Arc<SecretVault>,
    pub cache: TieredCache,
    pub event_bus: EventBus,
    pub storage_pool: StoragePool,
    pub local_fs: LocalFsService,
    pub media_pipeline: MediaPipelineService,
    pub plugin_runtime: PluginRuntimeService,
    pub danmaku: DanmakuService,
    pub plugin_theme: crate::plugin_theme::PluginThemeService,
    pub plugin_badges: crate::plugin_badges::PluginBadgesService,
    pub usage: crate::usage::UsageMonitor,
    pub shutdown: crate::shutdown::Shutdown,
    pub transcode: crate::transcode::TranscodeService,
    pub pool_settings: Arc<arc_swap::ArcSwapOption<crate::playback_pool::PoolSettings>>,
    pub(crate) pool_settings_fill: Arc<tokio::sync::Mutex<()>>,
    pub session_cache: Cache<[u8; 32], CachedSessionUser>,
    pub qr_sessions: ExpiringStore<Uuid, PendingQrSession>,
    pub pending_p115_creds: ExpiringStore<Uuid, ConfirmedP115Pending>,
    pub openapi_qr_sessions: ExpiringStore<Uuid, PendingOpenApiQrSession>,
    pub pending_openapi_creds: ExpiringStore<Uuid, ConfirmedOpenApiPending>,
}

impl AppState {
    /// Constructs a new [`AppState`] with bounded L1 caches and L2 `Valkey` handle.
    #[must_use]
    pub fn new(config: AppConfig, db: Database, vault: SecretVault) -> Self {
        let cache = TieredCache::from_config(&config);
        let event_bus = EventBus::new();
        let config_arc = Arc::new(config);
        let vault_arc = Arc::new(vault);
        let storage_pool = StoragePool::new(db.pool().clone(), Arc::clone(&vault_arc));
        let local_fs = LocalFsService::new(config_arc.local_roots.clone());
        let media_pipeline = MediaPipelineService::new(
            Arc::clone(&config_arc),
            db.pool().clone(),
            Arc::clone(&vault_arc),
            storage_pool.clone(),
            local_fs.clone(),
        );
        let plugin_runtime = PluginRuntimeService::new(db.pool().clone(), Arc::clone(&vault_arc));
        plugin_runtime.set_packages_dir(config_arc.data_dir.join("plugins"));
        media_pipeline.set_plugin_hooks(Arc::new(crate::plugin_hooks::ServerMediaPluginHooks(
            plugin_runtime.clone(),
        )));
        storage_pool.set_drive_host(
            Arc::new(crate::cloud_drive::PluginDriveHost(plugin_runtime.clone())),
            format!("http://127.0.0.1:{}/play/relay/", config_arc.port),
        );
        plugin_runtime.set_library_bridge(Arc::new(
            crate::library_covers::LibraryCovers::new(db.pool().clone(), media_pipeline.clone())
                .with_event_bus(event_bus.clone()),
        ));
        let session_cache = Cache::builder()
            .max_capacity(1024)
            .time_to_live(Duration::from_mins(15))
            .build();
        let qr_sessions = ExpiringStore::new(Duration::from_mins(5), 64);
        let pending_p115_creds = ExpiringStore::new(Duration::from_mins(15), 64);
        let openapi_qr_sessions = ExpiringStore::new(Duration::from_mins(5), 64);
        let pending_openapi_creds = ExpiringStore::new(Duration::from_mins(15), 64);

        let plugin_theme = crate::plugin_theme::PluginThemeService::new(
            config_arc.data_dir.join("theme_wallpapers"),
        );
        let plugin_badges =
            crate::plugin_badges::PluginBadgesService::new(config_arc.data_dir.join("badge_cache"));
        Self {
            config: config_arc,
            db,
            vault: vault_arc,
            cache,
            event_bus,
            storage_pool,
            local_fs,
            media_pipeline,
            plugin_runtime,
            danmaku: DanmakuService::new(),
            plugin_theme,
            plugin_badges,
            usage: crate::usage::UsageMonitor::default(),
            shutdown: crate::shutdown::Shutdown::default(),
            transcode: crate::transcode::TranscodeService::default(),
            pool_settings: Arc::default(),
            pool_settings_fill: Arc::default(),
            session_cache,
            qr_sessions,
            pending_p115_creds,
            openapi_qr_sessions,
            pending_openapi_creds,
        }
    }

    #[must_use]
    pub fn p115_fs(&self) -> meridian_storage::P115FsService {
        meridian_storage::P115FsService::new(self.storage_pool.clone())
    }

    pub fn invalidate_active_theme(&self) {
        self.plugin_theme.invalidate();
        self.plugin_badges.invalidate();
        self.event_bus
            .publish_all("theme.updated", serde_json::json!({}));
        self.event_bus
            .publish_all("badges.updated", serde_json::json!({}));
    }

    /// Connects the optional L2 `Valkey` backend when configured for `Tiered` cache mode.
    pub async fn connect_valkey(&self) -> bool {
        self.cache.connect().await
    }

    /// Invalidates all cached user sessions across both L1 `Moka` and L2 `Valkey`.
    pub async fn invalidate_all_sessions(&self) {
        self.session_cache.invalidate_all();
        self.session_cache.run_pending_tasks().await;
        self.cache.bump_session_epoch().await;
    }

    /// Invalidates a single session token across both L1 `Moka` and L2 `Valkey`.
    pub async fn invalidate_session(&self, token_hash: &[u8; 32]) {
        self.session_cache.invalidate(token_hash).await;
        let key = self.cache.session_key(token_hash);
        self.cache.delete_key(&key).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_entries_expire_and_stay_bounded() {
        let expired = ExpiringStore::new(Duration::ZERO, 64);
        let id = Uuid::now_v7();
        expired.insert(id, 42);
        assert_eq!(expired.get(&id), None);
        assert!(expired.inner.lock().unwrap().is_empty());

        let live = ExpiringStore::new(Duration::from_mins(5), 64);
        live.insert(id, 42);
        assert_eq!(live.get(&id), Some(42));
        live.remove(&id);
        assert_eq!(live.get(&id), None);
        for value in 0..65 {
            live.insert(Uuid::now_v7(), value);
        }
        assert_eq!(live.inner.lock().unwrap().len(), 64);
    }
}
