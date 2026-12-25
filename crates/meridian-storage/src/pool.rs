//! Vault-backed `115` [`P115Client`] connection pool, health prober, and `PostgreSQL` guard observer.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use meridian_core::{SecretScope, SecretVault};
use meridian_db::{
    PgPool, SecretRepo, StorageAccountSummary, StorageAndLibraryRepo, drive_instance_id,
};
use p115_302::{DirectLinkResolver, DirectUrlCache, InMemoryDirectUrlCache};
use p115_client::{
    Credentials, DirectUrl, OpenApiTokenResult, P115Client, ShareExpiry, TokenRefreshObserver,
};
use p115_core::{GuardEvent, GuardObserver, GuardState, P115Error};
use serde::Deserialize;
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::drive::{CloudClient, DriveClient, DriveHost, DriveLink};
use crate::error::StorageError;
use crate::playback_pool::PlaybackTelemetry;
use crate::types::AccountProbeReport;

#[derive(Deserialize)]
struct OpenApiSecretPayload {
    #[serde(default)]
    client_id: Option<String>,
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
}

#[derive(Clone)]
struct CachedClient {
    secret_id: Uuid,
    auth_mode: String,
    client: P115Client,
}

/// Persists `p115-core` circuit-breaker transitions directly to `storage_accounts`.
struct DbGuardObserver {
    pool: PgPool,
    account_id: Uuid,
}

#[async_trait]
impl GuardObserver for DbGuardObserver {
    async fn on_state_changed(&self, event: GuardEvent) {
        let (state_str, score) = guard_state_meta(event.current);
        let reason = (!event.reason.trim().is_empty()).then_some(event.reason.as_str());
        if let Err(err) = StorageAndLibraryRepo::update_storage_account_health(
            &self.pool,
            self.account_id,
            state_str,
            reason,
            score,
        )
        .await
        {
            tracing::warn!(
                account_id = %self.account_id,
                guard_state = state_str,
                error = %err,
                "failed to persist 115 guard transition"
            );
        }
    }
}

struct DbTokenRefreshObserver {
    pool: PgPool,
    vault: Arc<SecretVault>,
    account_id: Uuid,
    secret_id: Uuid,
    client_id: Option<String>,
}

#[async_trait]
impl TokenRefreshObserver for DbTokenRefreshObserver {
    async fn on_token_refreshed(&self, token: &OpenApiTokenResult) {
        let payload = serde_json::json!({
            "client_id": self.client_id,
            "access_token": token.access_token,
            "refresh_token": token.refresh_token,
            "expires_in_sec": token.expires_in_sec,
        });
        if SecretRepo::update_plaintext(
            &self.pool,
            &self.vault,
            self.secret_id,
            SecretScope::StorageAccount,
            "p115_openapi_token",
            payload.to_string().as_bytes(),
        )
        .await
        .is_err()
        {
            tracing::error!(account_id = %self.account_id, "failed to persist rotated 115 OpenAPI credentials");
        }
    }
}

/// Shared pool of vault-decrypted [`P115Client`] handles keyed by `storage_accounts.id`.
/// Outcome of a read-only share check.
#[derive(Debug, Clone)]
pub enum ShareStatus {
    Alive {
        title: Option<String>,
        expiry: ShareExpiry,
    },
    /// 115 refused the share (cancelled, expired, wrong receive code, under review).
    Dead { code: i64, message: String },
}

#[derive(Clone)]
pub struct StoragePool {
    pool: PgPool,
    vault: Arc<SecretVault>,
    clients: Arc<RwLock<HashMap<Uuid, CachedClient>>>,
    direct_url_cache: Arc<dyn DirectUrlCache>,
    telemetry: Arc<PlaybackTelemetry>,
    drives: Arc<Drives>,
}

/// Account, pickcode and user agent a drive link was made for.
type DriveLinkKey = (Uuid, String, String);
type LinkCache<T> = HashMap<DriveLinkKey, (T, Instant)>;

fn remember_link<T>(links: &mut LinkCache<T>, key: DriveLinkKey, link: T, ttl: Duration) {
    let now = Instant::now();
    if links.len() >= MAX_CACHED_LINKS {
        links.retain(|_, (_, expires)| *expires > now);
        if links.len() >= MAX_CACHED_LINKS {
            links.clear();
        }
    }
    links.insert(key, (link, now + ttl));
}

fn link_ttl(link: &DriveLink) -> Duration {
    Duration::from_secs(u64::from(link.expires_in_secs.saturating_sub(60)))
}

/// Plugin drives: the way into their plugins, live clients and links.
#[derive(Default)]
struct Drives {
    host: OnceLock<Arc<dyn DriveHost>>,
    /// Address of the server's own link relay, ending in `/`.
    relay_base: OnceLock<String>,
    clients: RwLock<HashMap<Uuid, DriveClient>>,
    links: RwLock<LinkCache<DriveLink>>,
    /// Links players open on their own; `None` while a file has none.
    playback_links: RwLock<LinkCache<Option<DriveLink>>>,
    relays: RwLock<HashMap<Uuid, RelayTarget>>,
}

/// The drive file a relay address stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayTarget {
    pub account_id: Uuid,
    pub pickcode: String,
    expires: Instant,
}

const RELAY_TTL: Duration = Duration::from_hours(12);
const MAX_CACHED_LINKS: usize = 512;
const NO_LINK_TTL: Duration = Duration::from_mins(1);

impl StoragePool {
    /// Creates an empty pool sharing the process database pool and envelope vault.
    #[must_use]
    pub fn new(pool: PgPool, vault: Arc<SecretVault>) -> Self {
        Self {
            pool,
            vault,
            clients: Arc::new(RwLock::new(HashMap::new())),
            direct_url_cache: Arc::new(InMemoryDirectUrlCache::new()),
            telemetry: Arc::new(PlaybackTelemetry::default()),
            drives: Arc::default(),
        }
    }

    /// Connects plugin drives; `relay_base` is the server's own loopback address for relayed
    /// links, ending in `/`. Only the first call takes effect.
    pub fn set_drive_host(&self, host: Arc<dyn DriveHost>, relay_base: String) {
        let _ = self.drives.host.set(host);
        let _ = self.drives.relay_base.set(relay_base);
    }

    /// File operations of an enabled account, 115 or plugin drive.
    pub async fn cloud_client_for(&self, account_id: Uuid) -> Result<CloudClient, StorageError> {
        let account = self.enabled_account(account_id).await?;
        match drive_instance_id(&account.driver_type) {
            Some(instance) => Ok(CloudClient::Drive(
                self.drive_client(&account, instance).await?,
            )),
            None => Ok(CloudClient::P115(
                self.client_for_account(&account).await?.0,
            )),
        }
    }

    /// The client of a plugin drive, or `None` for 115 accounts.
    pub async fn drive_client_for(
        &self,
        account_id: Uuid,
    ) -> Result<Option<DriveClient>, StorageError> {
        Ok(match self.cloud_client_for(account_id).await? {
            CloudClient::Drive(client) => Some(client),
            CloudClient::P115(_) => None,
        })
    }

    async fn enabled_account(
        &self,
        account_id: Uuid,
    ) -> Result<StorageAccountSummary, StorageError> {
        let account = StorageAndLibraryRepo::get_storage_account(&self.pool, account_id)
            .await?
            .ok_or_else(|| StorageError::AccountNotFound(account_id.to_string()))?;
        if !account.enabled {
            return Err(StorageError::AccountDisabled);
        }
        Ok(account)
    }

    async fn drive_client(
        &self,
        account: &StorageAccountSummary,
        instance: Uuid,
    ) -> Result<DriveClient, StorageError> {
        if let Some(client) = self.drives.clients.read().await.get(&account.id) {
            return Ok(client.clone());
        }
        let host = self.drives.host.get().ok_or_else(|| {
            StorageError::InvalidInput("网盘插件服务尚未就绪，请稍后再试".to_owned())
        })?;
        let client = DriveClient::new(
            Arc::clone(host),
            self.pool.clone(),
            account.id,
            instance,
            &account.display_name,
        );
        Ok(self
            .drives
            .clients
            .write()
            .await
            .entry(account.id)
            .or_insert(client)
            .clone())
    }

    /// Download link of a drive file, reused until shortly before it expires unless `fresh`.
    pub async fn drive_link(
        &self,
        account_id: Uuid,
        pickcode: &str,
        user_agent: &str,
        fresh: bool,
    ) -> Result<DriveLink, StorageError> {
        // The account is checked first, so a plugin turned off stops serving at once.
        let client = self
            .drive_client_for(account_id)
            .await?
            .ok_or_else(|| StorageError::InvalidInput("该账号不是插件网盘".to_owned()))?;
        let key = (account_id, pickcode.to_owned(), user_agent.to_owned());
        if !fresh
            && let Some((link, expires)) = self.drives.links.read().await.get(&key)
            && *expires > Instant::now()
        {
            return Ok(link.clone());
        }
        let link = client.link(pickcode, user_agent).await?;
        remember_link(
            &mut *self.drives.links.write().await,
            key,
            link.clone(),
            link_ttl(&link),
        );
        Ok(link)
    }

    /// A link to a drive file that players open on their own, or `None` to play the original.
    /// Trouble getting one only costs the link, and is not asked about again for a minute.
    pub async fn drive_playback_link(
        &self,
        account_id: Uuid,
        pickcode: &str,
        user_agent: &str,
    ) -> Result<Option<DriveLink>, StorageError> {
        let client = self
            .drive_client_for(account_id)
            .await?
            .ok_or_else(|| StorageError::InvalidInput("该账号不是插件网盘".to_owned()))?;
        let key = (account_id, pickcode.to_owned(), user_agent.to_owned());
        if let Some((link, expires)) = self.drives.playback_links.read().await.get(&key)
            && *expires > Instant::now()
        {
            return Ok(link.clone());
        }
        let link = client
            .playback_link(pickcode, user_agent)
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(%account_id, error = %err, "no direct playback link, relaying the original");
                None
            });
        let ttl = link.as_ref().map_or(NO_LINK_TTL, link_ttl);
        remember_link(
            &mut *self.drives.playback_links.write().await,
            key,
            link.clone(),
            ttl,
        );
        Ok(link)
    }

    /// The file behind a relay address handed out by [`Self::resolve_direct_url`].
    pub async fn relay_target(&self, token: Uuid) -> Option<RelayTarget> {
        self.drives
            .relays
            .read()
            .await
            .get(&token)
            .filter(|target| target.expires > Instant::now())
            .cloned()
    }

    /// An address this machine can read a drive file from without knowing the drive's headers.
    async fn relay_url(&self, account_id: Uuid, pickcode: &str) -> Result<String, StorageError> {
        let base = self.drives.relay_base.get().ok_or_else(|| {
            StorageError::InvalidInput("网盘插件服务尚未就绪，请稍后再试".to_owned())
        })?;
        let now = Instant::now();
        let mut relays = self.drives.relays.write().await;
        relays.retain(|_, target| target.expires > now);
        let token = relays
            .iter()
            .find(|(_, t)| t.account_id == account_id && t.pickcode == pickcode)
            .map_or_else(Uuid::new_v4, |(token, _)| *token);
        relays.insert(
            token,
            RelayTarget {
                account_id,
                pickcode: pickcode.to_owned(),
                expires: now + RELAY_TTL,
            },
        );
        Ok(format!("{base}{token}"))
    }

    /// Returns a cached or freshly decrypted [`P115Client`] for an enabled storage account.
    pub async fn client_for(&self, account_id: Uuid) -> Result<P115Client, StorageError> {
        let (client, _) = self.client_for_with_mode(account_id).await?;
        Ok(client)
    }

    /// Loads the exact account without substituting credentials if its circuit is open.
    pub async fn client_for_upload(&self, account_id: Uuid) -> Result<P115Client, StorageError> {
        let account = self.enabled_account(account_id).await?;
        let blocked = || {
            StorageError::P115(P115Error::CircuitOpen {
                reason: "115 账号风控熔断冷却中，已暂停上传".to_owned(),
                reopen_at_epoch_sec: None,
            })
        };
        if account.guard_state == "open" {
            return Err(blocked());
        }
        let (client, _) = self.client_for_account(&account).await?;
        if client.guard_state() == GuardState::Open {
            return Err(blocked());
        }
        Ok(client)
    }

    /// Returns `"cookie"` or `"openapi"` for an enabled 115 account, `"plugin"` for a plugin drive.
    pub async fn client_auth_mode(&self, account_id: Uuid) -> Result<String, StorageError> {
        let account = self.enabled_account(account_id).await?;
        if drive_instance_id(&account.driver_type).is_some() {
            return Ok("plugin".to_owned());
        }
        let (_, mode) = self.client_for_account(&account).await?;
        Ok(mode)
    }

    /// Resolves a User-Agent-pinned 115 CDN direct URL while strictly honoring account risk-guard state.
    pub async fn resolve_direct_url(
        &self,
        account_id: Uuid,
        pickcode: &str,
        user_agent: &str,
    ) -> Result<DirectUrl, StorageError> {
        self.direct_url(account_id, pickcode, user_agent, false)
            .await
    }

    /// Like [`Self::resolve_direct_url`], but asks 115 again instead of reusing a cached link
    /// (one the CDN just refused) and caches the new one.
    pub async fn refresh_direct_url(
        &self,
        account_id: Uuid,
        pickcode: &str,
        user_agent: &str,
    ) -> Result<DirectUrl, StorageError> {
        self.direct_url(account_id, pickcode, user_agent, true)
            .await
    }

    async fn direct_url(
        &self,
        account_id: Uuid,
        pickcode: &str,
        user_agent: &str,
        fresh: bool,
    ) -> Result<DirectUrl, StorageError> {
        let account = self.enabled_account(account_id).await?;
        if drive_instance_id(&account.driver_type).is_some() {
            let link = self
                .drive_link(account_id, pickcode, user_agent, fresh)
                .await?;
            let url = if link.headers.is_empty() {
                link.url
            } else {
                self.relay_url(account_id, pickcode).await?
            };
            return Ok(DirectUrl {
                file_id: 0,
                file_name: String::new(),
                file_size: 0,
                pickcode: pickcode.to_owned(),
                url,
                user_agent: user_agent.to_owned(),
                cookies: Vec::new(),
            });
        }
        if account.guard_state == "open" {
            return Err(circuit_open_error(
                account
                    .guard_reason
                    .unwrap_or_else(|| "115 账号风控熔断冷却中".to_owned()),
            ));
        }

        let (client, _) = self.client_for_account(&account).await?;
        if client.guard_state() == GuardState::Open {
            return Err(circuit_open_error("115 客户端风控熔断中，已跳过直链探测"));
        }

        let cache = if fresh {
            Arc::new(WriteOnlyCache(Arc::clone(&self.direct_url_cache))) as Arc<dyn DirectUrlCache>
        } else {
            Arc::clone(&self.direct_url_cache)
        };
        let resolver = DirectLinkResolver::new(
            account_id.to_string(),
            client,
            cache,
            Duration::from_mins(15),
        );
        Ok(resolver.resolve(pickcode, user_agent).await?)
    }

    /// Resolves a direct URL for one file inside a 115 share without saving it (0-byte share playback).
    pub async fn resolve_share_direct_url(
        &self,
        account_id: Uuid,
        share_code: &str,
        receive_code: Option<&str>,
        file_id: u64,
        user_agent: &str,
    ) -> Result<DirectUrl, StorageError> {
        let client = self.client_for(account_id).await?;
        if client.guard_state() == GuardState::Open {
            return Err(circuit_open_error(
                "115 客户端风控熔断中，已跳过分享直链解析",
            ));
        }
        Ok(client
            .share_download_url(share_code, receive_code, file_id, user_agent)
            .await?)
    }

    /// Checks with a read-only `share/snap` call whether a share still opens.
    ///
    /// A structured 115 business error (cancelled, expired, wrong receive code) yields
    /// [`ShareStatus::Dead`]; transport and risk-control failures are returned as errors so
    /// callers never mark shares dead by mistake.
    pub async fn share_check(
        &self,
        account_id: Uuid,
        share_code: &str,
        receive_code: Option<&str>,
    ) -> Result<ShareStatus, StorageError> {
        let client = self.client_for(account_id).await?;
        match client.share_snap(share_code, receive_code, 0, 0, 1).await {
            Ok(page) => Ok(ShareStatus::Alive {
                title: page.title,
                expiry: page.expiry,
            }),
            Err(P115Error::ApiError { code, message }) => Ok(ShareStatus::Dead { code, message }),
            Err(err) => Err(err.into()),
        }
    }

    /// Live playback pool telemetry (stream leases, link latency, speed tests).
    #[must_use]
    pub fn telemetry(&self) -> &PlaybackTelemetry {
        &self.telemetry
    }

    /// Evicts any cached client handle for `account_id` after mutation or deletion.
    pub async fn invalidate(&self, account_id: Uuid) {
        let mut guard = self.clients.write().await;
        guard.remove(&account_id);
        drop(guard);
        self.drives.clients.write().await.remove(&account_id);
        self.drives
            .links
            .write()
            .await
            .retain(|(id, _, _), _| *id != account_id);
        self.forget_playback_links(account_id).await;
        self.drives
            .relays
            .write()
            .await
            .retain(|_, target| target.account_id != account_id);
    }

    /// Asks the plugin again at the next playback; what is being read now goes on.
    pub async fn forget_playback_links(&self, account_id: Uuid) {
        self.drives
            .playback_links
            .write()
            .await
            .retain(|(id, _, _), _| *id != account_id);
    }

    async fn probe_drive(
        &self,
        account_id: Uuid,
        client: &DriveClient,
    ) -> Result<AccountProbeReport, StorageError> {
        let result = client.account().await;
        let error = result.as_ref().err().map(ToString::to_string);
        let score = if error.is_none() { 100.0 } else { 40.0 };
        StorageAndLibraryRepo::update_storage_account_health(
            &self.pool,
            account_id,
            "closed",
            error.as_deref(),
            score,
        )
        .await?;
        let info = result.ok();
        let total = info.as_ref().and_then(|i| i.total_bytes);
        let used = info.as_ref().and_then(|i| i.used_bytes);
        Ok(AccountProbeReport {
            account_id,
            online: info.is_some(),
            auth_mode: "plugin".to_owned(),
            user_id: None,
            is_vip: info.as_ref().map(|i| i.is_vip),
            user_name: info.map(|i| i.name),
            guard_state: "closed".to_owned(),
            health_score: score,
            total_bytes: total,
            used_bytes: used,
            remain_bytes: total.zip(used).map(|(t, u)| t.saturating_sub(u)),
            error,
        })
    }

    /// Probes live connectivity, VIP identity, quota usage, and risk-guard status for `account_id`.
    pub async fn probe_account(
        &self,
        account_id: Uuid,
    ) -> Result<AccountProbeReport, StorageError> {
        if let Some(client) = self.drive_client_for(account_id).await? {
            return self.probe_drive(account_id, &client).await;
        }
        let (client, auth_mode) = self.client_for_with_mode(account_id).await?;

        match client.user_info().await {
            Ok(user) => {
                let space = client.space_info().await.ok();
                let (gs_str, score) = guard_state_meta(client.guard_state());
                StorageAndLibraryRepo::update_storage_account_health(
                    &self.pool, account_id, gs_str, None, score,
                )
                .await?;

                Ok(AccountProbeReport {
                    account_id,
                    online: true,
                    auth_mode,
                    user_id: Some(user.user_id),
                    user_name: Some(user.user_name),
                    is_vip: Some(user.is_vip),
                    guard_state: gs_str.to_owned(),
                    health_score: score,
                    total_bytes: space.map(|s| s.total_bytes),
                    used_bytes: space.map(|s| s.used_bytes),
                    remain_bytes: space.map(|s| s.remain_bytes),
                    error: None,
                })
            }
            Err(err) => {
                let (gs_str, base_score) = guard_state_meta(client.guard_state());
                let score = if gs_str == "closed" { 40.0 } else { base_score };
                let msg = err.to_string();
                StorageAndLibraryRepo::update_storage_account_health(
                    &self.pool,
                    account_id,
                    gs_str,
                    Some(&msg),
                    score,
                )
                .await?;

                Ok(AccountProbeReport {
                    account_id,
                    online: false,
                    auth_mode,
                    user_id: None,
                    user_name: None,
                    is_vip: None,
                    guard_state: gs_str.to_owned(),
                    health_score: score,
                    total_bytes: None,
                    used_bytes: None,
                    remain_bytes: None,
                    error: Some(msg),
                })
            }
        }
    }

    /// Resets an account's circuit breaker to `half_open` so probing or requests can resume.
    pub async fn reset_guard(
        &self,
        account_id: Uuid,
    ) -> Result<StorageAccountSummary, StorageError> {
        let account = StorageAndLibraryRepo::get_storage_account(&self.pool, account_id)
            .await?
            .ok_or_else(|| StorageError::AccountNotFound(account_id.to_string()))?;

        let cached_client = {
            let guard = self.clients.read().await;
            guard.get(&account_id).map(|entry| entry.client.clone())
        };
        if let Some(client) = cached_client {
            client.reset_guard_to_half_open().await;
        }

        StorageAndLibraryRepo::update_storage_account_health(
            &self.pool,
            account_id,
            "half_open",
            Some("管理员手动重置风控熔断"),
            60.0,
        )
        .await?;

        StorageAndLibraryRepo::get_storage_account(&self.pool, account.id)
            .await?
            .ok_or_else(|| StorageError::AccountNotFound(account_id.to_string()))
    }

    async fn client_for_with_mode(
        &self,
        account_id: Uuid,
    ) -> Result<(P115Client, String), StorageError> {
        let account = self.enabled_account(account_id).await?;
        self.client_for_account(&account).await
    }

    async fn client_for_account(
        &self,
        account: &StorageAccountSummary,
    ) -> Result<(P115Client, String), StorageError> {
        let account_id = account.id;
        if !account.enabled {
            return Err(StorageError::AccountDisabled);
        }

        if drive_instance_id(&account.driver_type).is_some() {
            return Err(StorageError::InvalidInput(format!(
                "「{}」不支持这项功能，请选择 115 账号",
                account.display_name
            )));
        }

        let secret_id = account.secret_id.ok_or(StorageError::MissingSecret)?;

        {
            let guard = self.clients.read().await;
            if let Some(cached) = guard.get(&account_id)
                && cached.secret_id == secret_id
            {
                return Ok((cached.client.clone(), cached.auth_mode.clone()));
            }
        }

        let (purpose, plaintext) =
            SecretRepo::get_decrypted_with_purpose(&self.pool, &self.vault, secret_id).await?;
        let raw = plaintext
            .into_utf8_string()
            .map_err(|err| StorageError::InvalidCredential(err.to_string()))?;

        let (creds, auth_mode, client_id) = decode_credentials(&purpose, &raw)?;
        let observer: Arc<dyn GuardObserver> = Arc::new(DbGuardObserver {
            pool: self.pool.clone(),
            account_id,
        });
        let mut builder = P115Client::builder(creds).guard_observer(observer);
        if auth_mode == "openapi" {
            builder = builder.token_refresh_observer(Arc::new(DbTokenRefreshObserver {
                pool: self.pool.clone(),
                vault: Arc::clone(&self.vault),
                account_id,
                secret_id,
                client_id,
            }));
        }
        let client = builder.build()?;

        {
            let mut guard = self.clients.write().await;
            if let Some(existing) = guard.get(&account_id)
                && existing.secret_id == secret_id
            {
                return Ok((existing.client.clone(), existing.auth_mode.clone()));
            }
            guard.insert(
                account_id,
                CachedClient {
                    secret_id,
                    auth_mode: auth_mode.clone(),
                    client: client.clone(),
                },
            );
        }

        Ok((client, auth_mode))
    }
}

fn decode_credentials(
    purpose: &str,
    raw: &str,
) -> Result<(Credentials, String, Option<String>), StorageError> {
    match purpose {
        "p115_openapi_token" => {
            let parsed: OpenApiSecretPayload = serde_json::from_str(raw)
                .map_err(|err| StorageError::InvalidCredential(err.to_string()))?;
            let access = parsed.access_token.trim().to_owned();
            if access.is_empty() {
                return Err(StorageError::InvalidCredential(
                    "OpenAPI access_token 为空".to_owned(),
                ));
            }
            let refresh = parsed
                .refresh_token
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty());
            Ok((
                Credentials::OpenApi {
                    access_token: access,
                    refresh_token: refresh,
                },
                "openapi".to_owned(),
                parsed.client_id,
            ))
        }
        "p115_cookie" => {
            let cookie = raw.trim().to_owned();
            if cookie.is_empty() {
                return Err(StorageError::InvalidCredential(
                    "Cookie 凭据为空".to_owned(),
                ));
            }
            Ok((Credentials::Cookie(cookie), "cookie".to_owned(), None))
        }
        other => Err(StorageError::InvalidCredential(format!(
            "不支持的 115 凭据类型：{other}"
        ))),
    }
}

fn circuit_open_error(reason: impl Into<String>) -> StorageError {
    let now_epoch = time::OffsetDateTime::now_utc().unix_timestamp();
    StorageError::P115(P115Error::CircuitOpen {
        reason: reason.into(),
        reopen_at_epoch_sec: Some(now_epoch.saturating_add(600)),
    })
}

const fn guard_state_meta(state: GuardState) -> (&'static str, f32) {
    match state {
        GuardState::Closed => ("closed", 100.0),
        GuardState::HalfOpen => ("half_open", 60.0),
        GuardState::Open => ("open", 10.0),
    }
}

/// Never hits, so the resolver asks 115; new links still land in the shared cache.
struct WriteOnlyCache(Arc<dyn DirectUrlCache>);

#[async_trait]
impl DirectUrlCache for WriteOnlyCache {
    async fn get(&self, _key: &p115_302::CacheKey) -> Option<DirectUrl> {
        None
    }

    async fn insert(&self, key: p115_302::CacheKey, value: DirectUrl, ttl: Duration) {
        self.0.insert(key, value, ttl).await;
    }

    async fn invalidate_account(&self, account_id: &str) {
        self.0.invalidate_account(account_id).await;
    }
}
