//! Shared JSON cache: in process memory by default, in `Valkey` when `VALKEY_URL` is set.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use meridian_core::{AppConfig, CacheMode};
use moka::Expiry;
use moka::future::Cache;
use redis::AsyncCommands;
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::RwLock;

const VALKEY_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const VALKEY_OP_TIMEOUT: Duration = Duration::from_millis(500);
const SESSION_EPOCH_KEY: &str = "mrd:sess:epoch";
const MEMORY_CACHE_BYTES: u64 = 16 * 1024 * 1024;

/// One JSON payload held in process memory, with its own lifetime.
#[derive(Clone)]
struct Held {
    json: Arc<str>,
    ttl: Duration,
}

struct HeldTtl;

impl Expiry<String, Held> for HeldTtl {
    fn expire_after_create(&self, _: &String, held: &Held, _: Instant) -> Option<Duration> {
        Some(held.ttl)
    }

    fn expire_after_update(
        &self,
        _: &String,
        held: &Held,
        _: Instant,
        _: Option<Duration>,
    ) -> Option<Duration> {
        Some(held.ttl)
    }
}

/// Thread-safe cache handle: `Valkey` once connected, otherwise process memory.
#[derive(Clone)]
pub struct TieredCache {
    configured_mode: CacheMode,
    valkey_url: Option<String>,
    manager: Arc<RwLock<Option<ConnectionManager>>>,
    memory: Cache<String, Held>,
    session_epoch: Arc<AtomicU64>,
}

impl TieredCache {
    /// Creates an initialized handle (call [`Self::connect`] during startup to activate `Valkey`).
    #[must_use]
    pub fn from_config(config: &AppConfig) -> Self {
        Self {
            configured_mode: config.cache_mode,
            valkey_url: config.valkey_url.clone(),
            manager: Arc::new(RwLock::new(None)),
            memory: Cache::builder()
                .max_capacity(MEMORY_CACHE_BYTES)
                .weigher(|key: &String, held: &Held| {
                    u32::try_from(key.len() + held.json.len()).unwrap_or(u32::MAX)
                })
                .expire_after(HeldTtl)
                .build(),
            session_epoch: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Connects to `Valkey` when configured for `Tiered` mode and `VALKEY_URL` is present.
    pub async fn connect(&self) -> bool {
        if self.configured_mode != CacheMode::Tiered {
            return false;
        }
        let Some(ref raw_url) = self.valkey_url else {
            tracing::info!("VALKEY_URL not set; running in Lite (Moka-only) cache mode");
            return false;
        };

        let client = match redis::Client::open(raw_url.as_str()) {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(error = %err, "invalid VALKEY_URL; degrading cleanly to Lite cache mode");
                return false;
            }
        };

        let cfg = ConnectionManagerConfig::new()
            .set_connection_timeout(Some(VALKEY_CONNECT_TIMEOUT))
            .set_response_timeout(Some(VALKEY_OP_TIMEOUT))
            .set_number_of_retries(2);

        match tokio::time::timeout(
            VALKEY_CONNECT_TIMEOUT,
            ConnectionManager::new_with_config(client, cfg),
        )
        .await
        {
            Ok(Ok(conn)) => {
                *self.manager.write().await = Some(conn.clone());
                let mut check = conn;
                let remote_epoch = tokio::time::timeout(
                    VALKEY_OP_TIMEOUT,
                    check.get::<_, Option<u64>>(SESSION_EPOCH_KEY),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .flatten();
                if let Some(ep) = remote_epoch
                    && ep > 0
                {
                    self.session_epoch.store(ep, Ordering::SeqCst);
                }
                tracing::info!("L2 Valkey cache connected");
                true
            }
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "Valkey connection failed; degrading cleanly to Lite mode");
                false
            }
            Err(_) => {
                tracing::warn!("Valkey connection timed out; degrading cleanly to Lite mode");
                false
            }
        }
    }

    /// Returns `true` when an L2 `Valkey` connection manager is currently initialized.
    #[must_use]
    pub async fn is_connected(&self) -> bool {
        self.manager.read().await.is_some()
    }

    /// Returns the effective cache mode (`Tiered` when `Valkey` is connected, else `Lite`).
    #[must_use]
    pub async fn effective_mode(&self) -> CacheMode {
        if self.configured_mode == CacheMode::Tiered && self.is_connected().await {
            CacheMode::Tiered
        } else {
            CacheMode::Lite
        }
    }

    /// Performs a live `PING` check against `Valkey` if connected.
    #[must_use]
    pub async fn ping(&self) -> bool {
        let conn = self.manager.read().await.clone();
        let Some(mut conn) = conn else {
            return false;
        };
        matches!(
            tokio::time::timeout(
                VALKEY_OP_TIMEOUT,
                redis::cmd("PING").query_async::<String>(&mut conn)
            )
            .await,
            Ok(Ok(_))
        )
    }

    /// Memory held by the `Valkey` process, if connected.
    pub async fn memory_bytes(&self) -> Option<u64> {
        let mut conn = self.manager.read().await.clone()?;
        let info = tokio::time::timeout(
            VALKEY_OP_TIMEOUT,
            redis::cmd("INFO")
                .arg("memory")
                .query_async::<String>(&mut conn),
        )
        .await
        .ok()?
        .ok()?;
        info.lines()
            .find_map(|line| line.strip_prefix("used_memory_rss:"))?
            .trim()
            .parse()
            .ok()
    }

    /// Reads and deserializes a JSON payload (best-effort; never errors callers).
    pub async fn get_json<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let Some(mut conn) = self.manager.read().await.clone() else {
            let held = self.memory.get(key).await?;
            return serde_json::from_str(&held.json).ok();
        };
        let raw = tokio::time::timeout(VALKEY_OP_TIMEOUT, conn.get::<_, Option<String>>(key))
            .await
            .ok()?
            .ok()??;
        serde_json::from_str::<T>(&raw).ok()
    }

    /// Serializes and stores a JSON payload for `ttl_secs`.
    pub async fn set_json<T: Serialize + Sync>(&self, key: &str, value: &T, ttl_secs: u64) {
        let Ok(payload) = serde_json::to_string(value) else {
            return;
        };
        let Some(mut conn) = self.manager.read().await.clone() else {
            let held = Held {
                json: payload.into(),
                ttl: Duration::from_secs(ttl_secs),
            };
            self.memory.insert(key.to_owned(), held).await;
            return;
        };
        let _ = tokio::time::timeout(
            VALKEY_OP_TIMEOUT,
            conn.set_ex::<_, _, ()>(key, payload, ttl_secs),
        )
        .await;
    }

    /// Deletes a single key (best-effort).
    pub async fn delete_key(&self, key: &str) {
        let Some(mut conn) = self.manager.read().await.clone() else {
            self.memory.invalidate(key).await;
            return;
        };
        let _ = tokio::time::timeout(VALKEY_OP_TIMEOUT, conn.del::<_, ()>(key)).await;
    }

    /// Returns the current session namespace epoch used to O(1)-invalidate all L2 session keys.
    #[must_use]
    fn session_epoch(&self) -> u64 {
        self.session_epoch.load(Ordering::SeqCst)
    }

    /// Bumps the global session epoch so every older L2 `Valkey` session entry misses immediately.
    pub async fn bump_session_epoch(&self) -> u64 {
        let next = self.session_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(mut conn) = self.manager.read().await.clone() {
            let _ = tokio::time::timeout(
                VALKEY_OP_TIMEOUT,
                conn.set::<_, _, ()>(SESSION_EPOCH_KEY, next),
            )
            .await;
        }
        next
    }

    /// Formats the epoch-scoped `Valkey` cache key for a hashed session token.
    #[must_use]
    pub fn session_key(&self, token_hash: &[u8; 32]) -> String {
        format!(
            "mrd:sess:{}:{}",
            self.session_epoch(),
            hex::encode(token_hash)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn without_valkey_values_live_in_memory_until_their_own_ttl() {
        let cache = TieredCache::from_config(&AppConfig::default());
        assert!(!cache.connect().await);

        cache.set_json("chart", &vec![1, 2], 600).await;
        assert_eq!(cache.get_json::<Vec<i32>>("chart").await, Some(vec![1, 2]));
        cache.delete_key("chart").await;
        assert_eq!(cache.get_json::<Vec<i32>>("chart").await, None);

        cache.set_json("short", &1, 600).await;
        cache.set_json("short", &2, 1).await;
        cache.set_json("long", &3, 600).await;
        assert_eq!(cache.get_json::<i32>("short").await, Some(2));
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(cache.get_json::<i32>("short").await, None);
        assert_eq!(cache.get_json::<i32>("long").await, Some(3));
    }
}
