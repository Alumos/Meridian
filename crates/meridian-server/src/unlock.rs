//! Resource channels (`FR-07`): in which order automatic downloads prefer the search plugins,
//! which of them they use, and how many points each may spend unlocking releases. What an
//! administrator unlocks by hand shows its price before the click: it counts as spent, but is
//! not limited here.

use std::collections::HashMap;

use meridian_db::{AcquisitionRepo, DbError, PluginInstanceRecord, PointSpend, SystemSettingsRepo};
use meridian_plugin_host::{InvocationBudget, PluginHostError, ResourceCandidate};
use meridian_plugin_sdk::PluginCapability;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::state::AppState;

const CHANNELS_KEY: &str = "acquisition.channels";
/// Limits shared by every channel, from before each had its own.
const SHARED_LIMITS_KEY: &str = "acquisition.points";
const MAX_POINTS: u32 = 100_000;
/// What a channel's currency is called unless an administrator names it.
pub const DEFAULT_UNIT: &str = "积分";
const MAX_UNIT_CHARS: usize = 8;

/// How automatic downloads use one search plugin. Zero limits take only free and already
/// unlocked releases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelConfig {
    /// `instance_slug` of the plugin instance, which a restored backup keeps.
    pub slug: String,
    pub enabled: bool,
    pub per_release: u32,
    /// Within any 24 hours.
    pub per_day: u32,
    /// On one film or series altogether; `None` is unlimited.
    pub per_title: Option<u32>,
    /// What the site calls its points.
    pub unit: String,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        Self {
            slug: String::new(),
            enabled: false,
            per_release: 0,
            per_day: 0,
            per_title: None,
            unit: DEFAULT_UNIT.to_owned(),
        }
    }
}

fn clean_unit(raw: &str) -> String {
    let unit: String = raw.trim().chars().take(MAX_UNIT_CHARS).collect();
    if unit.is_empty() {
        DEFAULT_UNIT.to_owned()
    } else {
        unit
    }
}

/// Channels in order of preference; `None` until an administrator saves them.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct ChannelSettings {
    channels: Option<Vec<ChannelConfig>>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default)]
struct SharedLimits {
    per_release: u32,
    per_day: u32,
}

/// An enabled search plugin with its settings.
#[derive(Debug, Clone)]
pub struct Channel {
    pub inst: PluginInstanceRecord,
    pub config: ChannelConfig,
}

/// Every enabled search plugin, preferred ones first.
pub struct Channels {
    pub list: Vec<Channel>,
    /// The daily limit is one for all of them together.
    shared: bool,
}

impl Channels {
    pub async fn load(state: &AppState) -> Result<Self, String> {
        let pool = state.db.pool();
        let instances = state
            .plugin_runtime
            .enabled_with(PluginCapability::Search)
            .await
            .map_err(|e| e.to_string())?;
        let saved: ChannelSettings = SystemSettingsRepo::get_typed_or_default(pool, CHANNELS_KEY)
            .await
            .map_err(|e| e.to_string())?;
        let shared: SharedLimits =
            SystemSettingsRepo::get_typed_or_default(pool, SHARED_LIMITS_KEY)
                .await
                .map_err(|e| e.to_string())?;
        let (configs, shared_day) = configure(
            instances.iter().map(|i| i.instance_slug.as_str()),
            saved.channels.as_deref(),
            shared,
        );
        let mut list: Vec<(usize, Channel)> = instances
            .into_iter()
            .zip(configs)
            .map(|(inst, (rank, config))| (rank, Channel { inst, config }))
            .collect();
        list.sort_by_key(|(rank, _)| *rank);
        Ok(Self {
            list: list.into_iter().map(|(_, c)| c).collect(),
            shared: shared_day,
        })
    }

    /// Whether an administrator put them in an order.
    #[must_use]
    pub fn ranked(&self) -> bool {
        !self.shared
    }

    /// The channels subscriptions and upgrades may use.
    #[must_use]
    pub fn automatic(mut self) -> Self {
        self.list.retain(|c| c.config.enabled);
        self
    }
}

/// Rank and settings of every plugin in `slugs`, and whether they share one daily limit. A
/// plugin added after the channels were saved comes last and spends nothing.
fn configure<'a>(
    slugs: impl Iterator<Item = &'a str>,
    saved: Option<&[ChannelConfig]>,
    shared: SharedLimits,
) -> (Vec<(usize, ChannelConfig)>, bool) {
    let configs = slugs
        .map(|slug| {
            let found =
                saved.and_then(|list| list.iter().enumerate().find(|(_, c)| c.slug == slug));
            if let Some((rank, config)) = found {
                return (rank, config.clone());
            }
            let limits = if saved.is_some() {
                SharedLimits::default()
            } else {
                shared
            };
            let config = ChannelConfig {
                slug: slug.to_owned(),
                enabled: true,
                per_release: limits.per_release.min(MAX_POINTS),
                per_day: limits.per_day.min(MAX_POINTS),
                per_title: None,
                unit: DEFAULT_UNIT.to_owned(),
            };
            (usize::MAX, config)
        })
        .collect();
    (configs, saved.is_none())
}

/// Saves `channels` in their order. Settings of plugins switched off meanwhile are kept.
pub async fn save_channels(
    state: &AppState,
    mut channels: Vec<ChannelConfig>,
    by: Uuid,
) -> Result<(), DbError> {
    let pool = state.db.pool();
    let old: ChannelSettings = SystemSettingsRepo::get_typed_or_default(pool, CHANNELS_KEY).await?;
    for c in &mut channels {
        c.per_release = c.per_release.min(MAX_POINTS);
        c.per_day = c.per_day.min(MAX_POINTS);
        c.per_title = c.per_title.map(|p| p.min(MAX_POINTS));
        c.unit = clean_unit(&c.unit);
    }
    for c in old.channels.unwrap_or_default() {
        if !channels.iter().any(|n| n.slug == c.slug) {
            channels.push(c);
        }
    }
    let value = json!(ChannelSettings {
        channels: Some(channels)
    });
    SystemSettingsRepo::upsert_json(pool, CHANNELS_KEY, &value, Some(by)).await?;
    Ok(())
}

/// Identity of a work in the points ledger.
#[must_use]
pub fn work_key(source: &str, kind: &str, external_id: &str) -> String {
    let kind = if kind == "movie" { "movie" } else { "tv" };
    format!("{source}:{kind}:{external_id}")
}

/// What one channel may still spend on the work at hand.
#[derive(Debug, Clone, Copy)]
struct Purse {
    per_release: u32,
    title_left: u32,
    day_left: u32,
}

/// Points left to spend on one work, per channel.
#[derive(Debug, Clone, Default)]
pub struct Budget {
    purses: HashMap<String, Purse>,
    /// What is left of one daily limit for all channels.
    shared_left: Option<u32>,
}

impl Budget {
    pub async fn load(state: &AppState, channels: &Channels, work: &str) -> Result<Self, String> {
        let pool = state.db.pool();
        let today = AcquisitionRepo::points_spent_today(pool)
            .await
            .map_err(|e| e.to_string())?;
        let on_work = AcquisitionRepo::points_spent_on(pool, work)
            .await
            .map_err(|e| e.to_string())?;
        let configs: Vec<&ChannelConfig> = channels.list.iter().map(|c| &c.config).collect();
        Ok(Self::new(&configs, channels.shared, &today, &on_work))
    }

    fn new(
        configs: &[&ChannelConfig],
        shared: bool,
        today: &HashMap<Option<String>, i64>,
        on_work: &HashMap<String, i64>,
    ) -> Self {
        let left = |limit: u32, spent: i64| {
            limit.saturating_sub(u32::try_from(spent.max(0)).unwrap_or(u32::MAX))
        };
        let purses = configs
            .iter()
            .map(|c| {
                let spent = today.get(&Some(c.slug.clone())).copied().unwrap_or(0);
                let spent_on_work = on_work.get(&c.slug).copied().unwrap_or(0);
                let purse = Purse {
                    per_release: c.per_release,
                    title_left: c.per_title.map_or(u32::MAX, |l| left(l, spent_on_work)),
                    day_left: left(c.per_day, spent),
                };
                (c.slug.clone(), purse)
            })
            .collect();
        let shared_left = shared.then(|| {
            let limit = configs.iter().map(|c| c.per_day).max().unwrap_or(0);
            left(limit, today.values().sum())
        });
        Self {
            purses,
            shared_left,
        }
    }

    /// Exactly `cost` points on `channel`: what someone agreed to by hand.
    #[must_use]
    pub fn agreed(channel: &str, cost: u32) -> Self {
        let purse = Purse {
            per_release: cost,
            title_left: cost,
            day_left: cost,
        };
        Self {
            purses: HashMap::from([(channel.to_owned(), purse)]),
            shared_left: None,
        }
    }

    /// Whether `cost` is within every limit of `channel`.
    #[must_use]
    pub fn allows(&self, channel: &str, cost: u32) -> bool {
        cost == 0
            || self.purses.get(channel).is_some_and(|p| {
                let day = self.shared_left.unwrap_or(p.day_left);
                cost <= p.per_release.min(p.title_left).min(day)
            })
    }

    /// Sets `cost` aside, or returns false when it is over a limit.
    pub fn take(&mut self, channel: &str, cost: u32) -> bool {
        if !self.allows(channel, cost) {
            return false;
        }
        if let Some(p) = self.purses.get_mut(channel) {
            p.title_left -= cost.min(p.title_left);
            p.day_left -= cost.min(p.day_left);
        }
        if let Some(left) = &mut self.shared_left {
            *left -= cost;
        }
        true
    }

    /// Replaces `estimate`, set aside before, with the real price; false when that is over a
    /// limit, which leaves nothing set aside.
    pub fn settle(&mut self, channel: &str, estimate: u32, real: u32) -> bool {
        if let Some(p) = self.purses.get_mut(channel) {
            p.title_left = p.title_left.saturating_add(estimate);
            p.day_left = p.day_left.saturating_add(estimate);
        }
        if let Some(left) = &mut self.shared_left {
            *left = left.saturating_add(estimate);
        }
        self.take(channel, real)
    }
}

/// Points unlocking `c` costs now. `None` when the site withholds the link without naming a
/// price, so nothing is spent blindly.
pub fn unlock_cost(c: &ResourceCandidate) -> Option<u32> {
    if c.extra.get("unlocked").and_then(Value::as_bool) == Some(true) {
        return Some(0);
    }
    match c.extra.get("unlock_points") {
        None | Some(Value::Null) => (c.link.is_some() || c.share_code.is_some()).then_some(0),
        Some(points) => points.as_u64().and_then(|p| u32::try_from(p).ok()),
    }
}

/// Why a release gave no link.
#[derive(Debug)]
pub enum ResolveError {
    /// The site refuses the account for now, whichever release is asked for.
    Account(String),
    Release(String),
}

impl ResolveError {
    #[must_use]
    pub fn into_message(self) -> String {
        match self {
            Self::Account(m) | Self::Release(m) => m,
        }
    }
}

/// A purchase about to be made.
#[derive(Debug, Clone, Copy)]
pub struct Purchase<'a> {
    pub cost: u32,
    /// See [`work_key`].
    pub work: Option<&'a str>,
}

/// Books `points` against the channel of `inst`; `None` when there is nothing to book.
pub async fn book(
    state: &AppState,
    inst: &PluginInstanceRecord,
    release_name: &str,
    p: Purchase<'_>,
) -> Result<Option<Uuid>, String> {
    if p.cost == 0 {
        return Ok(None);
    }
    let spend = PointSpend {
        release_name,
        points: i32::try_from(p.cost).map_err(|_| "积分数无效".to_owned())?,
        channel: &inst.instance_slug,
        work: p.work,
    };
    AcquisitionRepo::spend_points(state.db.pool(), &spend)
        .await
        .map(Some)
        .map_err(|e| e.to_string())
}

/// Has the search plugin hand out the link of `c`, booking its price first: a reply lost on
/// the way may still have been charged, so only a plain refusal takes the booking back.
pub async fn resolve_link(
    state: &AppState,
    inst: &PluginInstanceRecord,
    c: &ResourceCandidate,
    purchase: Purchase<'_>,
) -> Result<String, ResolveError> {
    let booked = book(state, inst, &c.title, purchase)
        .await
        .map_err(ResolveError::Account)?;
    let payload = json!({ "id": c.id, "url": c.link, "title": c.title, "extra": c.extra });
    let err = match state
        .plugin_runtime
        .handle_action_with_budget(inst, "resolve", &payload, InvocationBudget::RESOURCE)
        .await
    {
        Ok((link, _)) => return Ok(link.trim().to_owned()),
        Err(err) => err,
    };
    let refusal = refusal_of(&err);
    if let Some(id) = booked
        && refusal.is_some()
        && let Err(err) = AcquisitionRepo::refund_points(state.db.pool(), id).await
    {
        tracing::warn!(error = %err, "points of a refused unlock stay booked");
    }
    Err(match refusal {
        Some(Refusal::Account) => ResolveError::Account(err.to_string()),
        _ => ResolveError::Release(err.to_string()),
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    Account,
    Release,
}

/// Replies that certainly cost nothing.
fn refusal_of(err: &PluginHostError) -> Option<Refusal> {
    let PluginHostError::Plugin { code, .. } = err else {
        return None;
    };
    match code.as_str() {
        "RATE_LIMITED"
        | "INSUFFICIENT_POINTS"
        | "REAUTH_REQUIRED"
        | "UNAUTHORIZED"
        | "NOT_CONFIGURED"
        | "NOT_CONNECTED" => Some(Refusal::Account),
        "UNLOCK_FAILED" => Some(Refusal::Release),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(link: Option<&str>, extra: &Value) -> ResourceCandidate {
        serde_json::from_value(json!({ "id": "1", "title": "t", "link": link, "extra": extra }))
            .unwrap()
    }

    #[test]
    fn price_is_never_guessed() {
        let cost = |link, extra: Value| unlock_cost(&release(link, &extra));
        assert_eq!(cost(None, json!({ "unlock_points": 5 })), Some(5));
        assert_eq!(
            cost(None, json!({ "unlock_points": 5, "unlocked": true })),
            Some(0)
        );
        assert_eq!(cost(None, json!({ "unlock_points": 0 })), Some(0));
        assert_eq!(cost(Some("magnet:?x"), Value::Null), Some(0));
        assert_eq!(cost(None, Value::Null), None);
        assert_eq!(cost(None, json!({ "unlock_points": "5" })), None);
        assert_eq!(cost(None, json!({ "unlock_points": -1 })), None);
    }

    fn channel(
        slug: &str,
        per_release: u32,
        per_day: u32,
        per_title: Option<u32>,
    ) -> ChannelConfig {
        ChannelConfig {
            slug: slug.to_owned(),
            enabled: true,
            per_release,
            per_day,
            per_title,
            unit: DEFAULT_UNIT.to_owned(),
        }
    }

    #[test]
    fn every_channel_keeps_its_own_limits() {
        let (a, b, off) = (
            channel("a", 5, 12, None),
            channel("b", 10, 50, Some(8)),
            channel("off", 0, 50, None),
        );
        let today = HashMap::from([(Some("a".to_owned()), 3), (None, 40)]);
        let on_work = HashMap::from([("b".to_owned(), 2)]);
        let mut budget = Budget::new(&[&a, &b, &off], false, &today, &on_work);
        assert!(!budget.take("a", 6), "over the price of one release");
        assert!(budget.take("a", 5));
        assert!(!budget.take("a", 5), "4 left of 12");
        assert!(budget.take("a", 4));
        assert!(!budget.take("a", 1) && budget.take("a", 0));
        assert!(!budget.allows("b", 7), "2 of 8 already went to this work");
        assert!(budget.take("b", 6), "another channel is not affected");
        assert!(!budget.take("off", 1) && budget.take("off", 0));
        assert!(!budget.allows("unknown", 1));
    }

    #[test]
    fn channels_never_saved_share_the_former_limits() {
        let shared = SharedLimits {
            per_release: 5,
            per_day: 8,
        };
        let (configs, one_limit) = configure(["a", "b"].into_iter(), None, shared);
        assert!(one_limit);
        let configs: Vec<&ChannelConfig> = configs.iter().map(|(_, c)| c).collect();
        let mut budget = Budget::new(&configs, one_limit, &HashMap::new(), &HashMap::new());
        assert!(budget.take("a", 5));
        assert!(!budget.take("b", 5), "3 left for both");
        assert!(budget.take("b", 3));

        let saved = [channel("b", 9, 9, None), channel("a", 1, 1, None)];
        let (configs, one_limit) = configure(["a", "b", "new"].into_iter(), Some(&saved), shared);
        assert!(!one_limit);
        let ranks: Vec<usize> = configs.iter().map(|(rank, _)| *rank).collect();
        assert_eq!(ranks, [1, 0, usize::MAX]);
        assert_eq!(configs[2].1, channel("new", 0, 0, None), "spends nothing");
    }

    #[test]
    fn channels_name_their_currency() {
        let old: ChannelConfig =
            serde_json::from_value(json!({ "slug": "a", "enabled": true })).unwrap();
        assert_eq!(old.unit, "积分", "settings saved before units had names");
        assert_eq!(clean_unit("  魔力值 "), "魔力值");
        assert_eq!(clean_unit(" "), "积分");
        assert_eq!(clean_unit("一二三四五六七八九").chars().count(), 8);
    }

    #[test]
    fn a_real_price_replaces_the_estimate() {
        let mut budget = Budget::agreed("a", 4);
        assert!(budget.take("a", 4));
        assert!(budget.settle("a", 4, 3));
        assert!(!budget.settle("a", 3, 5), "dearer than agreed");
        assert!(budget.allows("a", 4), "nothing stays set aside");
    }

    #[test]
    fn only_plain_refusals_are_refunded() {
        let plugin = |code: &str| PluginHostError::Plugin {
            code: code.to_owned(),
            message: String::new(),
            retryable: false,
        };
        assert_eq!(
            refusal_of(&plugin("INSUFFICIENT_POINTS")),
            Some(Refusal::Account)
        );
        assert_eq!(refusal_of(&plugin("UNLOCK_FAILED")), Some(Refusal::Release));
        assert_eq!(refusal_of(&plugin("BAD_RESPONSE")), None);
        assert_eq!(refusal_of(&PluginHostError::Timeout), None);
    }
}
