use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, TryLockError};

use tokencup_model::{
    Harness, LiveStats, ProviderConfig, QuotaSnapshot, QuotaView, SubscriptionUsage, TimeRange,
};
use tokencup_store::{
    timeline_vendor, AccountLogin, Store, SubscriptionRoute, SubscriptionUsageRow, UsageFilter,
};

use crate::{quota, Ctx, Result};

mod rolling;
use rolling::RollingUsage;

const MINUTE_MS: i64 = 60_000;
pub(crate) const WEEK_MS: i64 = 7 * 24 * 60 * MINUTE_MS;
const PROVIDER_ACCOUNTS_KEY: &str = "subscriptions:provider-accounts";
type Account = (Harness, String);
type ProviderAccounts = BTreeMap<String, (Option<Harness>, String)>;

/// Persist only the account identifiers behind entries. Keep inactive and
/// removed entries usable for routes that were observed while they existed.
pub fn publish_provider_accounts(store: &mut Store, configs: &[ProviderConfig]) -> Result<bool> {
    let previous = store
        .kv_get::<ProviderAccounts>(PROVIDER_ACCOUNTS_KEY)?
        .unwrap_or_default();
    let mut accounts = previous.clone();
    for config in configs
        .iter()
        .filter(|config| config.kind.as_deref() != Some("official_login"))
    {
        if let Some(key) = &config.account_key {
            accounts.insert(config.id.clone(), (config.app, key.clone()));
        }
    }
    if previous == accounts {
        return Ok(false);
    }
    store.kv_set(PROVIDER_ACCOUNTS_KEY, &accounts)?;
    Ok(true)
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct RouteAccounts {
    pub(crate) enabled: bool,
    accounts: BTreeMap<String, Account>,
    official: BTreeSet<Account>,
}

impl RouteAccounts {
    pub(crate) fn load(store: &Store) -> Result<Self> {
        if !store.has_subscription_routes()? {
            return Ok(Self::default());
        }
        let heads = store.latest_quota_per_account()?;
        let mut accounts = BTreeMap::new();
        let mut keys = BTreeMap::new();
        let mut official = BTreeSet::new();
        let mut heads: Vec<_> = heads.iter().collect();
        heads.sort_by_key(|quota| quota.fetched_ms);
        for quota in heads {
            if let Some(id) = &quota.provider_id {
                let account = (quota.harness, quota.account_key.clone());
                accounts.insert(id.clone(), account.clone());
                keys.insert(quota.account_key.as_str(), account);
            } else if crate::subscription::official_quota_account(quota) {
                official.insert((quota.harness, quota.account_key.clone()));
            }
        }
        for (id, (harness, key)) in store
            .kv_get::<ProviderAccounts>(PROVIDER_ACCOUNTS_KEY)?
            .unwrap_or_default()
        {
            if let Some(account) = keys.get(key.as_str()) {
                accounts.insert(id, account.clone());
            } else if let Some(harness) = harness {
                accounts.insert(id, (harness, key));
            }
        }
        // Reserved timeline values are never provider identifiers.
        accounts.remove("unknown");
        accounts.remove("official");
        Ok(Self {
            enabled: true,
            accounts,
            official,
        })
    }

    pub(crate) fn is_sole_official(
        &self,
        harness: Harness,
        account: &Account,
        aliases: &crate::settings::AccountAliases,
    ) -> bool {
        let mut accounts = self.official.iter().filter(|(h, _)| *h == harness);
        let same = |(_, key): &Account| aliases.identity(harness, key).as_ref() == Some(account);
        accounts.next().is_some_and(same) && accounts.all(same)
    }

    pub(crate) fn has_official(
        &self,
        harness: Harness,
        account: &Account,
        aliases: &crate::settings::AccountAliases,
    ) -> bool {
        self.official
            .iter()
            .any(|(h, key)| *h == harness && aliases.identity(*h, key).as_ref() == Some(account))
    }

    pub(crate) fn for_account<'a>(
        &'a self,
        account: &'a Account,
        aliases: &'a crate::settings::AccountAliases,
    ) -> impl Iterator<Item = &'a str> {
        self.accounts
            .iter()
            .filter_map(move |(id, (harness, key))| {
                (aliases.identity(*harness, key).as_ref() == Some(account)).then_some(id.as_str())
            })
    }
}

/// Cached seven-day usage split by account login and model vendor. The read path
/// only matches precomputed totals to quota cards.
pub struct SubscriptionCache {
    usage: RwLock<(i64, Arc<UsageByRoute>)>,
    rolling: Mutex<RollingUsage>,
    invalidated: AtomicBool,
    quotas: quota::QuotaCache,
}

impl SubscriptionCache {
    pub fn load(store: &Store, now_ms: i64) -> Result<Self> {
        let quotas = quota::QuotaCache::default();
        let mut rolling = RollingUsage::default();
        let usage = rolling.refresh(store, now_ms)?;
        Ok(Self {
            usage: RwLock::new((now_ms, Arc::new(usage))),
            rolling: Mutex::new(rolling),
            invalidated: AtomicBool::new(false),
            quotas,
        })
    }

    pub fn invalidate(&self) {
        self.invalidated.store(true, Ordering::Release);
    }

    /// Call on the background worker. Reads keep using the previous totals during the scan.
    pub fn refresh_if_due(&self, store: &Store, now_ms: i64) -> Result<bool> {
        let mut rolling = match self.rolling.try_lock() {
            Ok(rolling) => rolling,
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
        };
        let last_refresh = self.usage.read().unwrap_or_else(PoisonError::into_inner).0;
        let invalidated = self.invalidated.swap(false, Ordering::AcqRel);
        if !invalidated && (0..MINUTE_MS).contains(&now_ms.saturating_sub(last_refresh)) {
            return Ok(false);
        }
        let usage = match rolling.refresh(store, now_ms) {
            Ok(usage) => usage,
            Err(error) => {
                self.invalidate();
                return Err(error);
            }
        };
        let mut current = self.usage.write().unwrap_or_else(PoisonError::into_inner);
        current.0 = now_ms;
        let changed = !current.1.same_totals(&usage);
        if changed {
            current.1 = Arc::new(usage);
        }
        Ok(changed)
    }

    pub fn quotas(&self, ctx: &Ctx<'_>) -> Result<Vec<QuotaView>> {
        quota::quotas_with_usage(ctx, &self.usage(), Some(&self.quotas))
    }

    pub fn stale_fetch_states(&self, ctx: &Ctx<'_>) -> Result<Vec<quota::QuotaFetchState>> {
        quota::stale_fetch_states(ctx, &self.usage(), &self.quotas)
    }

    pub fn live(&self, ctx: &Ctx<'_>) -> Result<LiveStats> {
        crate::live_with_usage(ctx, &self.usage(), Some(&self.quotas), true).map(|(live, _)| live)
    }

    pub fn live_local(&self, ctx: &Ctx<'_>) -> Result<LiveStats> {
        self.live_local_with_speeds(ctx).map(|(live, _)| live)
    }

    pub fn live_local_with_speeds(
        &self,
        ctx: &Ctx<'_>,
    ) -> Result<(LiveStats, crate::RecentRequestSpeeds)> {
        crate::live_with_usage(ctx, &self.usage(), Some(&self.quotas), false)
    }

    /// Tray quota uses the last attribution snapshot without rebuilding it.
    pub fn tightest_local(&self, ctx: &Ctx<'_>) -> Result<Option<tokencup_model::TightestQuota>> {
        quota::tightest(ctx, &self.usage(), Some(&self.quotas))
    }

    /// A rollout can be recorded out of chronological order and leave the latest row unchanged.
    pub fn invalidate_codex_quotas(&self) {
        self.quotas.invalidate_codex();
    }

    /// Refresh cached history after new quota observations have been recorded.
    pub fn invalidate_quota_history(&self, harness: Harness, account_key: String, fetched_ms: i64) {
        self.quotas
            .invalidate_history(harness, account_key, fetched_ms);
    }

    fn usage(&self) -> Arc<UsageByRoute> {
        self.usage
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .1
            .clone()
    }
}

pub(crate) fn vendor(snapshot: &QuotaSnapshot) -> &str {
    tokencup_store::quota_merges::snapshot_vendor(snapshot)
}

#[derive(Clone, Default, PartialEq)]
pub(crate) struct UsageByRoute {
    logins: Vec<AccountLogin>,
    by_account: HashMap<(Harness, String, &'static str), SubscriptionUsage>,
    before_first: HashMap<(Harness, &'static str), SubscriptionUsage>,
    first_quota: HashMap<Harness, HashMap<String, i64>>,
    routed: HashMap<Account, SubscriptionUsage>,
    previous_week: Option<Box<Self>>,
}

#[derive(Default)]
pub(crate) struct Attribution {
    pub usage: SubscriptionUsage,
    pub estimated: bool,
    pub logged_in: Option<bool>,
    pub last_login_ms: Option<i64>,
}

impl UsageByRoute {
    fn same_totals(&self, other: &Self) -> bool {
        fn same<K: std::hash::Hash + Eq>(
            left: &HashMap<K, SubscriptionUsage>,
            right: &HashMap<K, SubscriptionUsage>,
        ) -> bool {
            left.len() == right.len()
                && left.iter().all(|(key, l)| {
                    right.get(key).is_some_and(|r| {
                        l.requests_7d == r.requests_7d
                            && l.tokens_7d == r.tokens_7d
                            && l.last_used_ms == r.last_used_ms
                            && (l.cost_usd_7d - r.cost_usd_7d).abs()
                                <= 1e-12 * (1.0 + l.cost_usd_7d.abs().max(r.cost_usd_7d.abs()))
                    })
                })
        }
        self.logins == other.logins
            && self.first_quota == other.first_quota
            && same(&self.by_account, &other.by_account)
            && same(&self.before_first, &other.before_first)
            && same(&self.routed, &other.routed)
            && match (&self.previous_week, &other.previous_week) {
                (Some(left), Some(right)) => left.same_totals(right),
                (None, None) => true,
                _ => false,
            }
    }

    pub(crate) fn load(store: &Store, now_ms: i64) -> Result<Self> {
        store.read_snapshot(|| {
            let logins = store.account_logins()?;
            let routes = RouteAccounts::load(store)?;
            let cutoff = now_ms.saturating_sub(WEEK_MS);
            let mut usage = Self::load_range(
                store,
                now_ms,
                TimeRange {
                    from_ms: cutoff,
                    to_ms: now_ms.saturating_add(1),
                },
                logins.clone(),
                &routes,
            )?;
            usage.previous_week = Some(Box::new(Self::load_range(
                store,
                now_ms,
                TimeRange {
                    from_ms: now_ms.saturating_sub(2 * WEEK_MS),
                    to_ms: cutoff,
                },
                logins,
                &routes,
            )?));
            Ok(usage)
        })
    }

    fn load_range(
        store: &Store,
        now_ms: i64,
        range: TimeRange,
        logins: Vec<AccountLogin>,
        routes: &RouteAccounts,
    ) -> Result<Self> {
        let mut usage = Self {
            logins,
            ..Self::default()
        };
        // Older history cannot meet a login interval. Keep it on the simpler
        // range scan, particularly during the first week after migration.
        let boundary = usage
            .logins
            .iter()
            .map(|login| login.from_ms)
            .min()
            .unwrap_or(range.to_ms)
            .clamp(range.from_ms, range.to_ms);
        let mut rows = Vec::new();
        if range.from_ms < boundary {
            let before = TimeRange {
                from_ms: range.from_ms,
                to_ms: boundary,
            };
            rows.extend(
                store
                    .subscription_usage(before, routes.enabled)?
                    .into_iter()
                    .map(|(harness, model, totals)| SubscriptionUsageRow {
                        harness,
                        model,
                        account_key: None,
                        totals,
                    }),
            );
        }
        if boundary < range.to_ms {
            rows.extend(store.subscription_usage_by_login(
                TimeRange {
                    from_ms: boundary,
                    to_ms: range.to_ms,
                },
                routes.enabled,
            )?);
        }
        for row in rows {
            let SubscriptionUsageRow {
                harness,
                model,
                account_key,
                totals,
            } = row;
            let Some(vendor) = timeline_vendor(harness, &model) else {
                continue;
            };
            let bucket = match account_key {
                Some(key) => usage.by_account.entry((harness, key, vendor)).or_default(),
                None => usage.before_first.entry((harness, vendor)).or_default(),
            };
            add_usage(bucket, &totals);
        }
        if !usage.before_first.is_empty() {
            for (harness, key, first_seen_ms) in store.quota_first_seen()? {
                usage
                    .first_quota
                    .entry(harness)
                    .or_default()
                    .insert(key, first_seen_ms);
            }
        }
        if routes.enabled {
            usage.routed = routed_usage(store, now_ms, range, &usage.logins, routes)?;
        }
        Ok(usage)
    }

    pub(crate) fn attribute(&self, snapshots: &[&QuotaSnapshot], now_ms: i64) -> Vec<Attribution> {
        let mut accounts = self.attribute_range(snapshots, now_ms);
        if let Some(previous) = &self.previous_week {
            for (account, previous) in accounts
                .iter_mut()
                .zip(previous.attribute_range(snapshots, now_ms))
            {
                account.usage.last_used_ms =
                    account.usage.last_used_ms.max(previous.usage.last_used_ms);
            }
        }
        accounts
    }

    fn attribute_range(&self, snapshots: &[&QuotaSnapshot], now_ms: i64) -> Vec<Attribution> {
        let mut accounts: Vec<_> = (0..snapshots.len())
            .map(|_| Attribution::default())
            .collect();
        let mut official = HashMap::new();
        let mut providers = HashMap::new();
        for (index, snapshot) in snapshots.iter().enumerate() {
            if snapshot.provider_id.is_some() {
                providers.insert(snapshot.account_key.as_str(), index);
            } else {
                official.insert((snapshot.harness, snapshot.account_key.as_str()), index);
            }
        }
        let lookup = |harness, key| {
            official
                .get(&(harness, key))
                .or_else(|| providers.get(key))
                .copied()
        };

        let mut earliest = HashMap::new();
        for login in &self.logins {
            if let Some(index) = lookup(login.harness, &login.account_key) {
                earliest
                    .entry((login.harness, vendor(snapshots[index])))
                    .or_insert(index);
                let account = &mut accounts[index];
                account.logged_in = Some(account.logged_in == Some(true) || login.to_ms.is_none());
                account.last_login_ms = account.last_login_ms.max(login.to_ms);
            }
        }
        for account in &mut accounts {
            if account.logged_in == Some(true) {
                account.last_login_ms = Some(now_ms);
            }
        }
        for ((harness, key, model_vendor), totals) in &self.by_account {
            if let Some(index) =
                lookup(*harness, key).filter(|&i| vendor(snapshots[i]) == *model_vendor)
            {
                add_usage(&mut accounts[index].usage, totals);
            }
        }
        let mut first_observed = HashMap::new();
        if !self.before_first.is_empty() {
            for (index, snapshot) in snapshots
                .iter()
                .enumerate()
                .filter(|(_, s)| s.error.is_none())
            {
                let first_seen = self
                    .first_quota
                    .get(&snapshot.harness)
                    .and_then(|keys| keys.get(&snapshot.account_key))
                    .copied()
                    .unwrap_or(snapshot.fetched_ms);
                let candidate = (first_seen, snapshot.account_key.as_str(), index);
                let first = first_observed
                    .entry((snapshot.harness, vendor(snapshot)))
                    .or_insert(candidate);
                *first = (*first).min(candidate);
            }
        }
        for (route, totals) in &self.before_first {
            let target = earliest
                .get(route)
                .copied()
                .or_else(|| first_observed.get(route).map(|&(_, _, index)| index));
            if let Some(index) = target {
                add_usage(&mut accounts[index].usage, totals);
                accounts[index].estimated = true;
            }
        }
        for (account, snapshot) in accounts.iter_mut().zip(snapshots) {
            if let Some(routed) = self
                .routed
                .get(&(snapshot.harness, snapshot.account_key.clone()))
            {
                add_usage(&mut account.usage, routed);
            }
        }
        accounts
    }
}

/// Use the same account intervals and route predicates as scoped reads and payback.
fn routed_plans(
    store: &Store,
    now_ms: i64,
    logins: &[AccountLogin],
    routes: &RouteAccounts,
) -> Result<BTreeMap<Account, crate::attribution::Attribution>> {
    use crate::attribution::Attribution;
    use crate::settings::{self, AccountAliases};
    use crate::subscription::{auto_subscription, plan_id, subscription_account};

    let settings = settings::load(store)?;
    let ctx = Ctx {
        store,
        now_ms,
        settings: &settings,
    };
    // Quota usage is grouped after attribution. Credit each route to its own key here.
    let aliases = AccountAliases::for_settings(store, &settings)?.without_merges();
    let snapshots = quota::latest_snapshots(&ctx)?;
    let mut plans = BTreeMap::new();
    for snapshot in &snapshots {
        let harness = snapshot.harness;
        let key = &snapshot.account_key;
        let identity = aliases.identity(harness, key);
        let configured = settings.subscriptions.iter().find(|sub| {
            identity.is_some()
                && subscription_account(sub)
                    .and_then(|(harness, key)| aliases.identity(harness, key))
                    == identity
        });
        let mut implicit;
        let subscription = match configured {
            Some(sub) => sub,
            None => {
                implicit = auto_subscription(harness, plan_id(harness, key), None, None);
                implicit.model_prefixes.clear();
                &implicit
            }
        };
        let plan = Attribution::build(
            subscription,
            configured.is_some(),
            &settings.subscriptions,
            &aliases,
            logins,
            routes,
        );
        plans.insert((harness, key.clone()), plan);
    }
    Ok(plans)
}

fn routed_ranges(
    plan: &crate::attribution::Attribution,
    range: TimeRange,
) -> impl Iterator<Item = (TimeRange, UsageFilter<'_>)> {
    plan.local_ranges(range, UsageFilter::default())
        .filter_map(|(range, mut filter)| {
            match filter.subscription_route {
                Some(SubscriptionRoute::Login) => {
                    filter.subscription_route = Some(&SubscriptionRoute::Official);
                }
                Some(SubscriptionRoute::Official | SubscriptionRoute::Provider(_)) => {}
                _ => return None,
            }
            Some((range, filter))
        })
}

fn routed_usage(
    store: &Store,
    now_ms: i64,
    range: TimeRange,
    logins: &[AccountLogin],
    routes: &RouteAccounts,
) -> Result<HashMap<Account, SubscriptionUsage>> {
    let mut usage = HashMap::new();
    for (account, plan) in routed_plans(store, now_ms, logins, routes)? {
        let mut total = SubscriptionUsage::default();
        for (range, filter) in routed_ranges(&plan, range) {
            for hour in store.hour_usage(range, filter)? {
                total.requests_7d += hour.requests;
                total.tokens_7d += hour.tokens.total();
                total.cost_usd_7d += hour.cost_usd;
                total.last_used_ms = total.last_used_ms.max(Some(hour.last_ms));
            }
        }
        if total.requests_7d != 0 {
            usage.insert(account, total);
        }
    }
    Ok(usage)
}

pub(crate) fn add_usage(total: &mut SubscriptionUsage, usage: &SubscriptionUsage) {
    total.requests_7d += usage.requests_7d;
    total.tokens_7d += usage.tokens_7d;
    total.cost_usd_7d += usage.cost_usd_7d;
    total.last_used_ms = total.last_used_ms.max(usage.last_used_ms);
}

pub(crate) fn frequent(usage: &SubscriptionUsage, total_requests: u64) -> bool {
    usage.requests_7d >= 20
        || (total_requests > 0 && u128::from(usage.requests_7d) * 50 >= u128::from(total_requests))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokencup_store::model_vendor;

    #[test]
    fn detects_model_vendors_and_provider_namespaces() {
        for (model, vendor) in [
            ("claude-opus-5-5", "anthropic"),
            ("gpt-6.2-sol", "openai"),
            ("codex-mini-latest", "openai"),
            ("o3-mini", "openai"),
            ("models/gemini-3.1-pro-preview", "google"),
            ("kimi-k2.5", "kimi"),
            ("moonshotai/K2.6", "kimi"),
            ("glm-5.2", "zhipu"),
            ("mimo-v2-pro", "mimo"),
            ("MiniMax-M2.7", "minimax"),
            ("abab6.5s-chat", "minimax"),
            ("deepseek-v4-pro", "deepseek"),
            ("doubao-seed-2.0-code", "volcengine"),
            ("ark-code-latest", "volcengine"),
            ("qwen3-coder-plus", "alibaba"),
            ("step-3.5-flash", "stepfun"),
            ("grok-4.3", "xai"),
        ] {
            assert_eq!(model_vendor(model), Some(vendor), "{model}");
        }
        for model in ["unknown", "other", "keyboard", "o", "k"] {
            assert_eq!(model_vendor(model), None, "{model}");
        }
    }

    #[test]
    fn frequency_accepts_both_inclusive_thresholds() {
        let qualifies = |requests, total| {
            frequent(
                &SubscriptionUsage {
                    requests_7d: requests,
                    ..SubscriptionUsage::default()
                },
                total,
            )
        };
        assert!(!qualifies(0, 0));
        assert!(!qualifies(19, 951));
        assert!(qualifies(19, 950));
        assert!(qualifies(20, 100_000));
    }
}
