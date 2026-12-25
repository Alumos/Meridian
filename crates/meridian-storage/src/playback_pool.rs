//! Multi-account 115 playback pool: hard gates and the 7-factor score (`DOC-08` §6).
//!
//! Scoring is a pure function so the scheduler stays deterministic and testable; live telemetry
//! (stream leases, link latency, speed tests, last pick time) is kept in memory per process.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use uuid::Uuid;

/// A stream counts as active for this long after its last `/play` request or progress report.
const STREAM_LEASE_TTL: Duration = Duration::from_mins(20);
/// How long a stream keeps counting after its client started another file. A second device on
/// the same login keeps reporting progress, which extends its stream again.
const SUPERSEDED_LEASE_TTL: Duration = Duration::from_mins(1);
/// Client keys made from a user agent: one may stand for several viewers.
pub const SHARED_CLIENT_PREFIX: &str = "ua:";
/// Latency at or above this value scores 0 on the latency factor.
const LATENCY_WORST_MS: f64 = 2000.0;
/// Seconds without being scheduled after which the fairness factor reaches 1.0.
const FAIRNESS_FULL_SECS: f64 = 600.0;
/// Neutral score for factors without samples yet.
const NEUTRAL: f64 = 0.5;
const LATENCY_SAMPLES: usize = 32;

/// Fastest playback speed credited between two beats; larger jumps are seeks, not playback.
const MAX_PLAYBACK_SPEED: i64 = 2;
/// Runtime assumed when a file's duration is unknown, so its bitrate can still be estimated.
const FALLBACK_RUNTIME_MS: i64 = 2 * 60 * 60 * 1000;

/// Milliseconds actually played between two progress beats `wall_ms` apart.
///
/// Pauses and backward seeks count as 0; forward progress is capped at `MAX_PLAYBACK_SPEED`
/// times the wall clock (and the lease TTL) so seeking ahead is not billed as watched time.
/// Without a previous position (first beat) the time since the lease opened is used, bounded by
/// the current position.
#[must_use]
fn played_ms(wall_ms: i64, prev_position_ms: Option<i64>, position_ms: i64) -> i64 {
    let ttl_ms = i64::try_from(STREAM_LEASE_TTL.as_millis()).unwrap_or(i64::MAX);
    let wall = wall_ms.clamp(0, ttl_ms);
    match prev_position_ms {
        Some(prev) => (position_ms - prev).clamp(0, wall.saturating_mul(MAX_PLAYBACK_SPEED)),
        None => wall.min(position_ms.max(0)),
    }
}

/// Converts played time into transferred bytes using the file's average bitrate
/// (`size / duration`), never exceeding the file size.
#[must_use]
pub fn estimate_served_bytes(played_ms: i64, size_bytes: i64, duration_ms: Option<i64>) -> i64 {
    if played_ms <= 0 || size_bytes <= 0 {
        return 0;
    }
    let runtime = duration_ms
        .filter(|&d| d > 0)
        .unwrap_or(FALLBACK_RUNTIME_MS);
    let bytes = i128::from(played_ms) * i128::from(size_bytes) / i128::from(runtime);
    i64::try_from(bytes).unwrap_or(i64::MAX).min(size_bytes)
}

/// Why a candidate account was excluded before scoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolGate {
    Disabled,
    GuardOpen,
    ConcurrencyFull,
    DailyQuotaExhausted,
}

impl PoolGate {
    /// Short Chinese label for reports.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Disabled => "已停用",
            Self::GuardOpen => "风控冷却中",
            Self::ConcurrencyFull => "并发已满",
            Self::DailyQuotaExhausted => "今日流量已用完",
        }
    }

    /// Soft gates are estimates and may be relaxed outside strict pool-only mode.
    #[must_use]
    const fn is_soft(self) -> bool {
        matches!(self, Self::ConcurrencyFull | Self::DailyQuotaExhausted)
    }
}

/// Inputs for gating and scoring one candidate account.
#[derive(Debug, Clone, PartialEq)]
pub struct PoolCandidateStats {
    pub account_id: Uuid,
    pub enabled: bool,
    pub guard_open: bool,
    /// Owner affinity in `0.0..=1.0` (personal 1.0 > shared pool 0.75 > public/primary 0.5).
    pub affinity: f64,
    pub active_streams: u32,
    pub max_concurrency: u32,
    /// Risk-control health in `0.0..=100.0`.
    pub health_score: f64,
    pub bandwidth_mbps: Option<f64>,
    pub latency_p95_ms: Option<f64>,
    pub daily_used_bytes: i64,
    pub daily_limit_bytes: Option<i64>,
    pub secs_since_scheduled: Option<f64>,
}

/// Owner affinity for an account given its role and the caller's personal binding.
#[must_use]
pub fn owner_affinity(account_role: &str, is_personal: bool) -> f64 {
    if is_personal {
        1.0
    } else if account_role == "playback_pool" {
        0.75
    } else {
        0.5
    }
}

/// Returns the first hard gate the candidate fails, if any.
#[must_use]
pub fn pool_gate(c: &PoolCandidateStats) -> Option<PoolGate> {
    if !c.enabled {
        return Some(PoolGate::Disabled);
    }
    if c.guard_open {
        return Some(PoolGate::GuardOpen);
    }
    if c.active_streams >= c.max_concurrency.max(1) {
        return Some(PoolGate::ConcurrencyFull);
    }
    if let Some(limit) = c.daily_limit_bytes
        && c.daily_used_bytes >= limit
    {
        return Some(PoolGate::DailyQuotaExhausted);
    }
    None
}

/// 7-factor score in `0.0..=100.0`; `bench_max_mbps` normalizes bandwidth across candidates.
#[must_use]
pub fn pool_score(c: &PoolCandidateStats, bench_max_mbps: f64) -> f64 {
    let max_conc = f64::from(c.max_concurrency.max(1));
    let headroom = ((max_conc - f64::from(c.active_streams)) / max_conc).clamp(0.0, 1.0);
    let health = (c.health_score / 100.0).clamp(0.0, 1.0);
    let bandwidth = match c.bandwidth_mbps {
        Some(mbps) if bench_max_mbps > 0.0 => (mbps / bench_max_mbps).clamp(0.0, 1.0),
        _ => NEUTRAL,
    };
    let latency = c
        .latency_p95_ms
        .map_or(NEUTRAL, |ms| (1.0 - ms / LATENCY_WORST_MS).clamp(0.0, 1.0));
    #[allow(clippy::cast_precision_loss)]
    let quota = match c.daily_limit_bytes {
        Some(limit) if limit > 0 => {
            (1.0 - c.daily_used_bytes as f64 / limit as f64).clamp(0.0, 1.0)
        }
        _ => 1.0,
    };
    let fairness = c
        .secs_since_scheduled
        .map_or(1.0, |secs| (secs / FAIRNESS_FULL_SECS).clamp(0.0, 1.0));

    25.0 * c.affinity.clamp(0.0, 1.0)
        + 20.0 * headroom
        + 20.0 * health
        + 15.0 * bandwidth
        + 10.0 * latency
        + 5.0 * quota
        + 5.0 * fairness
}

/// Scored candidate after gating.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RankedCandidate {
    pub account_id: Uuid,
    pub score: f64,
    /// Set when the candidate failed a soft gate and was only kept as a relaxed fallback.
    pub gate: Option<PoolGate>,
}

/// Gates and ranks candidates, best first (ties broken by account id for determinism).
///
/// With `strict = false`, candidates failing only soft gates (estimated concurrency/quota) are
/// kept after all passing ones so playback degrades gracefully; hard gates always exclude.
#[must_use]
pub fn rank_candidates(candidates: &[PoolCandidateStats], strict: bool) -> Vec<RankedCandidate> {
    let bench_max = candidates
        .iter()
        .filter_map(|c| c.bandwidth_mbps)
        .fold(0.0_f64, f64::max);
    let mut passing = Vec::new();
    let mut relaxed = Vec::new();
    for c in candidates {
        let score = pool_score(c, bench_max);
        match pool_gate(c) {
            None => passing.push(RankedCandidate {
                account_id: c.account_id,
                score,
                gate: None,
            }),
            Some(gate) if gate.is_soft() && !strict => relaxed.push(RankedCandidate {
                account_id: c.account_id,
                score,
                gate: Some(gate),
            }),
            Some(_) => {}
        }
    }
    let by_score = |a: &RankedCandidate, b: &RankedCandidate| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.account_id.cmp(&b.account_id))
    };
    passing.sort_by(by_score);
    relaxed.sort_by(by_score);
    passing.extend(relaxed);
    passing
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LeaseKey {
    account_id: Uuid,
    media_file_id: Uuid,
    client: String,
}

/// Live stream lease plus the last progress beat used for traffic accounting.
#[derive(Debug, Clone, Copy)]
struct Lease {
    expires: Instant,
    opened: Instant,
    /// `(when, position_ms)` of the previous progress report.
    last_beat: Option<(Instant, i64)>,
}

#[derive(Debug, Default)]
struct TelemetryInner {
    leases: HashMap<LeaseKey, Lease>,
    /// `(media_file_id, client)` -> `(account_id, released at)` of streams a stop report ended.
    /// Clients resume with the link they still hold (after a seek or a pause) without asking
    /// for the stream again, so their next report reopens the lease on the same account.
    released: HashMap<(Uuid, String), (Uuid, Instant)>,
    latency: HashMap<Uuid, VecDeque<u32>>,
    bandwidth: HashMap<Uuid, f64>,
    last_scheduled: HashMap<Uuid, Instant>,
}

impl TelemetryInner {
    fn prune(&mut self, now: Instant) {
        self.leases.retain(|_, lease| lease.expires > now);
        self.released
            .retain(|_, (_, at)| now.saturating_duration_since(*at) < STREAM_LEASE_TTL);
    }
}

/// In-memory live telemetry for the playback pool.
#[derive(Debug, Default)]
pub struct PlaybackTelemetry {
    inner: Mutex<TelemetryInner>,
}

/// Snapshot of one account's live telemetry.
#[derive(Debug, Clone, Default, Serialize)]
pub struct AccountTelemetry {
    pub active_streams: u32,
    pub latency_p95_ms: Option<f64>,
    pub bandwidth_mbps: Option<f64>,
    pub secs_since_scheduled: Option<f64>,
}

impl PlaybackTelemetry {
    fn lock(&self) -> std::sync::MutexGuard<'_, TelemetryInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Opens or refreshes a stream lease; returns `true` when this is a new stream.
    ///
    /// A client moving on to another file (the next episode) leaves the previous one: that
    /// stream soon stops counting unless it still reports progress.
    pub fn open_lease(&self, account_id: Uuid, media_file_id: Uuid, client: &str) -> bool {
        let now = Instant::now();
        let mut inner = self.lock();
        inner.prune(now);
        inner.last_scheduled.insert(account_id, now);
        inner.released.remove(&(media_file_id, client.to_owned()));
        let key = LeaseKey {
            account_id,
            media_file_id,
            client: client.to_owned(),
        };
        if let Some(lease) = inner.leases.get_mut(&key) {
            lease.expires = now + STREAM_LEASE_TTL;
            return false;
        }
        if !client.starts_with(SHARED_CLIENT_PREFIX) {
            for (other, lease) in &mut inner.leases {
                if other.client == client && other.media_file_id != media_file_id {
                    lease.expires = lease.expires.min(now + SUPERSEDED_LEASE_TTL);
                }
            }
        }
        inner.leases.insert(
            key,
            Lease {
                expires: now + STREAM_LEASE_TTL,
                opened: now,
                last_beat: None,
            },
        );
        true
    }

    /// Progress heartbeat: extends the leases of `client` on `media_file_id` and returns, per
    /// serving account, how many milliseconds were actually played since the previous beat.
    pub fn heartbeat(
        &self,
        media_file_id: Uuid,
        client: &str,
        position_ms: i64,
    ) -> Vec<(Uuid, i64)> {
        self.heartbeat_at(Instant::now(), media_file_id, client, position_ms)
    }

    fn heartbeat_at(
        &self,
        now: Instant,
        media_file_id: Uuid,
        client: &str,
        position_ms: i64,
    ) -> Vec<(Uuid, i64)> {
        let mut inner = self.lock();
        inner.prune(now);
        let mut played = Vec::new();
        let mut matched = false;
        for (key, lease) in &mut inner.leases {
            if key.media_file_id != media_file_id || key.client != client {
                continue;
            }
            matched = true;
            let since = lease.last_beat.map_or(lease.opened, |(at, _)| at);
            let wall_ms =
                i64::try_from(now.saturating_duration_since(since).as_millis()).unwrap_or(i64::MAX);
            let ms = played_ms(wall_ms, lease.last_beat.map(|(_, pos)| pos), position_ms);
            lease.expires = now + STREAM_LEASE_TTL;
            lease.last_beat = Some((now, position_ms.max(0)));
            if ms > 0 {
                played.push((key.account_id, ms));
            }
        }
        if !matched
            && let Some((account_id, _)) =
                inner.released.remove(&(media_file_id, client.to_owned()))
        {
            // Resumed on the link it already had: the time in between is not credited.
            inner.leases.insert(
                LeaseKey {
                    account_id,
                    media_file_id,
                    client: client.to_owned(),
                },
                Lease {
                    expires: now + STREAM_LEASE_TTL,
                    opened: now,
                    last_beat: Some((now, position_ms.max(0))),
                },
            );
        }
        played
    }

    /// Drops leases of `client` on `media_file_id` (playback stopped), remembering the serving
    /// account so a progress report resuming on the same link can reopen the lease.
    pub fn release(&self, media_file_id: Uuid, client: &str) {
        let now = Instant::now();
        let mut inner = self.lock();
        let mut served_by = None;
        inner.leases.retain(|key, _| {
            let hit = key.media_file_id == media_file_id && key.client == client;
            if hit {
                served_by = Some(key.account_id);
            }
            !hit
        });
        if let Some(account_id) = served_by {
            inner
                .released
                .insert((media_file_id, client.to_owned()), (account_id, now));
        }
    }

    /// Whether anyone is playing `media_file_id` right now.
    #[must_use]
    pub fn is_streaming(&self, media_file_id: Uuid) -> bool {
        let mut inner = self.lock();
        inner.prune(Instant::now());
        inner
            .leases
            .keys()
            .any(|key| key.media_file_id == media_file_id)
    }

    /// Records the time taken to resolve a direct link on `account_id`.
    pub fn record_latency(&self, account_id: Uuid, elapsed: Duration) {
        let ms = u32::try_from(elapsed.as_millis()).unwrap_or(u32::MAX);
        let mut inner = self.lock();
        let samples = inner.latency.entry(account_id).or_default();
        if samples.len() >= LATENCY_SAMPLES {
            samples.pop_front();
        }
        samples.push_back(ms);
    }

    /// Stores the latest speed-test throughput for `account_id`.
    pub fn record_bandwidth(&self, account_id: Uuid, mbps: f64) {
        self.lock().bandwidth.insert(account_id, mbps.max(0.0));
    }

    /// [`Self::snapshot`] as seen by `client` about to start a stream: the one it replaces (the
    /// same file again, or the episode it is leaving) does not count against it.
    #[must_use]
    pub fn snapshot_for(&self, account_id: Uuid, client: &str) -> AccountTelemetry {
        let mut live = self.snapshot(account_id);
        let inner = self.lock();
        if inner
            .leases
            .keys()
            .any(|key| key.account_id == account_id && key.client == client)
        {
            live.active_streams = live.active_streams.saturating_sub(1);
        }
        live
    }

    /// Snapshot of `account_id`'s live telemetry.
    #[must_use]
    pub fn snapshot(&self, account_id: Uuid) -> AccountTelemetry {
        let now = Instant::now();
        let mut inner = self.lock();
        inner.prune(now);
        let active = inner
            .leases
            .keys()
            .filter(|k| k.account_id == account_id)
            .count();
        AccountTelemetry {
            active_streams: u32::try_from(active).unwrap_or(u32::MAX),
            latency_p95_ms: inner.latency.get(&account_id).and_then(p95),
            bandwidth_mbps: inner.bandwidth.get(&account_id).copied(),
            secs_since_scheduled: inner
                .last_scheduled
                .get(&account_id)
                .map(|t| now.duration_since(*t).as_secs_f64()),
        }
    }
}

fn p95(samples: &VecDeque<u32>) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted: Vec<u32> = samples.iter().copied().collect();
    sorted.sort_unstable();
    let idx = (sorted.len() * 95).div_ceil(100).saturating_sub(1);
    sorted.get(idx).map(|v| f64::from(*v))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(id: u128) -> PoolCandidateStats {
        PoolCandidateStats {
            account_id: Uuid::from_u128(id),
            enabled: true,
            guard_open: false,
            affinity: 0.75,
            active_streams: 0,
            max_concurrency: 4,
            health_score: 100.0,
            bandwidth_mbps: None,
            latency_p95_ms: None,
            daily_used_bytes: 0,
            daily_limit_bytes: None,
            secs_since_scheduled: None,
        }
    }

    #[test]
    fn idle_healthy_candidate_scores_per_weights() {
        // 25*0.75 + 20*1 + 20*1 + 15*0.5 + 10*0.5 + 5*1 + 5*1
        let score = pool_score(&cand(1), 0.0);
        assert!((score - 81.25).abs() < 1e-9, "{score}");
    }

    #[test]
    fn gates_exclude_unavailable_accounts() {
        let mut busy = cand(1);
        busy.active_streams = 4;
        assert_eq!(pool_gate(&busy), Some(PoolGate::ConcurrencyFull));
        let mut quota = cand(2);
        quota.daily_limit_bytes = Some(100);
        quota.daily_used_bytes = 100;
        assert_eq!(pool_gate(&quota), Some(PoolGate::DailyQuotaExhausted));
        let mut open = cand(3);
        open.guard_open = true;
        assert_eq!(pool_gate(&open), Some(PoolGate::GuardOpen));
        let mut off = cand(4);
        off.enabled = false;
        assert_eq!(pool_gate(&off), Some(PoolGate::Disabled));
    }

    #[test]
    fn busy_account_is_skipped_for_the_next_best() {
        // AC: account A at its concurrency cap or cooling down -> pick B.
        let mut a = cand(1);
        a.affinity = 1.0;
        a.active_streams = 4;
        let b = cand(2);
        let mut c = cand(3);
        c.health_score = 40.0;
        let ranked = rank_candidates(&[a.clone(), b, c], true);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].account_id, Uuid::from_u128(2));

        let relaxed = rank_candidates(&[a], false);
        assert_eq!(relaxed.len(), 1);
        assert_eq!(relaxed[0].gate, Some(PoolGate::ConcurrencyFull));
    }

    #[test]
    fn hard_gates_never_relax() {
        let mut open = cand(1);
        open.guard_open = true;
        assert!(rank_candidates(&[open], false).is_empty());
    }

    #[test]
    fn personal_affinity_and_fairness_shape_ranking() {
        let mut personal = cand(1);
        personal.affinity = 1.0;
        personal.secs_since_scheduled = Some(0.0);
        let pool = cand(2);
        let ranked = rank_candidates(&[pool, personal], true);
        // personal: 25 + ... + 0 fairness = 83.75; pool: 81.25
        assert_eq!(ranked[0].account_id, Uuid::from_u128(1));
    }

    #[test]
    fn telemetry_counts_leases_and_latency() {
        let t = PlaybackTelemetry::default();
        let acct = Uuid::from_u128(9);
        let file = Uuid::from_u128(7);
        assert!(t.open_lease(acct, file, "u1"));
        assert!(!t.open_lease(acct, file, "u1"));
        assert!(t.open_lease(acct, file, "u2"));
        assert_eq!(t.snapshot(acct).active_streams, 2);
        t.release(file, "u1");
        assert_eq!(t.snapshot(acct).active_streams, 1);
        for ms in [100, 200, 300, 400] {
            t.record_latency(acct, Duration::from_millis(ms));
        }
        assert_eq!(t.snapshot(acct).latency_p95_ms, Some(400.0));
        assert!(t.snapshot(acct).secs_since_scheduled.is_some());
    }

    #[test]
    fn next_episode_replaces_the_previous_stream() {
        let t = PlaybackTelemetry::default();
        let acct = Uuid::from_u128(9);
        let (ep1, ep2) = (Uuid::from_u128(1), Uuid::from_u128(2));
        assert!(t.open_lease(acct, ep1, "u"));
        assert!(t.open_lease(acct, ep1, "other"));
        assert_eq!(t.snapshot(acct).active_streams, 2);
        assert_eq!(t.snapshot_for(acct, "u").active_streams, 1);
        assert_eq!(t.snapshot_for(acct, "new").active_streams, 2);

        assert!(t.open_lease(acct, ep2, "u"));
        let later = Instant::now() + SUPERSEDED_LEASE_TTL + Duration::from_secs(1);
        t.lock().prune(later);
        assert_eq!(
            t.snapshot(acct).active_streams,
            2,
            "episode 1 of `u` is gone"
        );
        assert!(t.is_streaming(ep2) && t.is_streaming(ep1));
        t.release(ep1, "other");
        assert!(!t.is_streaming(ep1));
    }

    #[test]
    fn a_second_device_still_playing_keeps_its_stream() {
        let t = PlaybackTelemetry::default();
        let acct = Uuid::from_u128(9);
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        assert!(t.open_lease(acct, a, "u"));
        assert!(t.open_lease(acct, b, "u"));
        t.heartbeat(a, "u", 10_000);
        t.lock()
            .prune(Instant::now() + SUPERSEDED_LEASE_TTL + Duration::from_secs(1));
        assert_eq!(t.snapshot(acct).active_streams, 2);

        // One user agent may stand for several viewers, so its streams stay.
        assert!(t.open_lease(acct, a, "ua:x"));
        assert!(t.open_lease(acct, b, "ua:x"));
        t.lock()
            .prune(Instant::now() + SUPERSEDED_LEASE_TTL + Duration::from_secs(1));
        assert_eq!(t.snapshot(acct).active_streams, 4);
    }

    #[test]
    fn played_time_follows_position_not_wall_clock() {
        // Normal playback, pause, backward seek, forward seek capped at 2x wall time.
        assert_eq!(played_ms(9_000, Some(60_000), 69_000), 9_000);
        assert_eq!(played_ms(9_000, Some(60_000), 60_000), 0);
        assert_eq!(played_ms(9_000, Some(60_000), 30_000), 0);
        assert_eq!(played_ms(9_000, Some(60_000), 1_800_000), 18_000);
        // First beat: time since the lease opened, bounded by the position (resume vs. fresh start).
        assert_eq!(played_ms(10_000, None, 3_610_000), 10_000);
        assert_eq!(played_ms(10_000, None, 4_000), 4_000);
        // A beat after a long gap is bounded by the lease TTL.
        assert_eq!(played_ms(i64::MAX, Some(0), i64::MAX), 2 * 20 * 60 * 1000);
    }

    #[test]
    fn served_bytes_use_average_bitrate() {
        // 60 GB over 2 h: 5 minutes is 2.5 GB, not the whole file.
        let size = 60_000_000_000;
        let two_hours = 7_200_000;
        assert_eq!(
            estimate_served_bytes(300_000, size, Some(two_hours)),
            2_500_000_000
        );
        assert_eq!(estimate_served_bytes(300_000, size, None), 2_500_000_000);
        assert_eq!(
            estimate_served_bytes(99_999_999, size, Some(two_hours)),
            size
        );
        assert_eq!(estimate_served_bytes(0, size, Some(two_hours)), 0);
    }

    #[test]
    fn heartbeat_credits_the_serving_account() {
        let t = PlaybackTelemetry::default();
        let (acct, file) = (Uuid::from_u128(3), Uuid::from_u128(4));
        assert!(t.open_lease(acct, file, "u"));
        let start = t.lock().leases.values().next().expect("lease").opened;
        let beat =
            |secs: u64, pos: i64| t.heartbeat_at(start + Duration::from_secs(secs), file, "u", pos);
        assert_eq!(beat(10, 10_000), vec![(acct, 10_000)]);
        assert_eq!(beat(19, 19_000), vec![(acct, 9_000)]);
        assert!(beat(28, 19_000).is_empty());
        assert!(t.heartbeat(file, "other", 50_000).is_empty());
        // Re-opening an existing lease keeps its beat history.
        assert!(!t.open_lease(acct, file, "u"));
        assert_eq!(beat(37, 28_000), vec![(acct, 9_000)]);
    }

    #[test]
    fn resuming_after_a_stop_reopens_the_lease_on_the_same_account() {
        let t = PlaybackTelemetry::default();
        let (acct, file) = (Uuid::from_u128(5), Uuid::from_u128(6));
        assert!(t.open_lease(acct, file, "u"));
        t.release(file, "u");
        assert!(!t.is_streaming(file));
        assert_eq!(t.snapshot(acct).active_streams, 0);

        // Another viewer's report never revives someone else's stream.
        assert!(t.heartbeat(file, "other", 60_000).is_empty());
        assert!(!t.is_streaming(file));

        // The resumed report reopens it without crediting the gap; later beats count again.
        assert!(t.heartbeat(file, "u", 60_000).is_empty());
        assert!(t.is_streaming(file));
        assert_eq!(t.snapshot(acct).active_streams, 1);
        let reopened = t.lock().leases.values().next().expect("lease").opened;
        assert_eq!(
            t.heartbeat_at(reopened + Duration::from_secs(10), file, "u", 70_000),
            vec![(acct, 10_000)]
        );
    }

    #[test]
    fn a_stopped_stream_stays_closed_once_its_ttl_passes() {
        let t = PlaybackTelemetry::default();
        let (acct, file) = (Uuid::from_u128(7), Uuid::from_u128(8));
        assert!(t.open_lease(acct, file, "u"));
        t.release(file, "u");
        let later = Instant::now() + STREAM_LEASE_TTL + Duration::from_secs(1);
        assert!(t.heartbeat_at(later, file, "u", 60_000).is_empty());
        assert!(!t.is_streaming(file));
    }
}
