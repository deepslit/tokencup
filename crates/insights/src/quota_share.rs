mod components;
mod official;
mod peer_costs;
mod plan_fits;
mod read;
mod weights;

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokencup_model::{
    Harness, QuotaModelWeight, QuotaRate, QuotaRateStatus, QuotaSnapshot, QuotaWindow,
    QuotaWindowKind, ServiceTier, Subscription, TimeRange,
};
use tokencup_store::plans::{canonical_plan, default_vendor};
use tokencup_store::quota_share::{kind_name, ClosedWindow, Rise, ShareRevision};
use tokencup_store::{model_vendor, AccountLogin, Store, StoreResult};

use crate::attribution::Attribution;
use crate::peers::Peers;
use crate::settings::AccountAliases;
use crate::subscription::{covering_subscription, plan_id, subscription_account};
use crate::subscriptions::RouteAccounts;
use crate::Ctx;
use plan_fits::{PlanFits, PlanKey};
pub use read::{visibility, Cache};
use weights::{Units, Weights};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
const RETAIN_EVIDENCE: i64 = 84 * DAY;
const RESET_TOLERANCE_MS: i64 = 2 * 60_000;
/// How much later a deadline must move to count as a new window rather than
/// a vendor's rounding of the same one.
const WINDOW_SHIFT_MS: i64 = 30 * 60_000;
const CURSOR: &str = "quota_rate:cursor";
// Replay old snapshots once to remove rises from temporary undated zeroes.
const CURSOR_VERSION: u32 = 6;
/// Older Codex fits folded accelerated requests into the base model.
const SEPARATE_TIERS_VERSION: u32 = 2;
/// 4 refits new models against token-calibrated residuals using saved buckets.
const FIT_VERSION: u32 = 4;
const EVIDENCE_VERSION: u32 = 2;
/// Requests recorded before the tier markers get theirs from a paced replay.
/// Codex fits keep their combined weight until it ends, so estimates move once.
/// A replay that cannot finish must not hold them longer than this.
const TIER_REPLAY_WAIT: i64 = 2 * DAY;

#[derive(Clone, Default, Deserialize, Serialize)]
struct Reading {
    last_ms: i64,
    used: f64,
    #[serde(default)]
    last_used: Option<f64>,
    reset_ms: Option<i64>,
}

enum Observation {
    Duplicate,
    Stale,
    Accepted {
        reset: bool,
        known_reset: Option<i64>,
    },
}

impl Reading {
    fn first(at: i64, point: &QuotaWindow) -> Self {
        Self {
            last_ms: at,
            used: point.used_percent,
            last_used: Some(point.used_percent),
            reset_ms: point.resets_at_ms,
        }
    }

    fn classify(&self, at: i64, point: &QuotaWindow) -> Observation {
        let used = point.used_percent;
        if at < self.last_ms
            || (at == self.last_ms
                && self.last_used.unwrap_or(self.used) == used
                && self.reset_ms == point.resets_at_ms)
        {
            return Observation::Duplicate;
        }
        let same_reset = match (self.reset_ms, point.resets_at_ms) {
            (Some(current), Some(incoming)) => {
                if incoming > at && current.saturating_sub(incoming) > RESET_TOLERANCE_MS {
                    return Observation::Stale;
                }
                let same = current.abs_diff(incoming) <= RESET_TOLERANCE_MS as u64;
                if same && current <= at && incoming <= at {
                    return Observation::Stale;
                }
                same
            }
            _ => false,
        };
        // A zero-use rolling window can keep moving its deadline even across a
        // long gap. The first actual use can still identify a reset boundary.
        let unstarted = self.used == 0.0
            && used == 0.0
            && point
                .resets_at_ms
                .zip(point.window_minutes)
                .is_some_and(|(end, minutes)| {
                    end.abs_diff(at.saturating_add(i64::from(minutes) * 60_000))
                        <= RESET_TOLERANCE_MS as u64
                });
        let known_reset = self
            .reset_ms
            .filter(|reset| *reset > self.last_ms && *reset <= at && !same_reset && !unstarted);
        // Two resets can be minutes apart. A new start strictly between
        // samples of an active window is stronger evidence than a deadline
        // shift alone. Allow for clock rounding at the previous observation.
        let shifted = self
            .reset_ms
            .zip(point.resets_at_ms)
            .is_some_and(|(old, new)| new.saturating_sub(old) > WINDOW_SHIFT_MS);
        let new_start = self.reported_start(at, point);
        let restarted = !unstarted
            && !same_reset
            && new_start.is_some_and(|start| {
                shifted
                    || (self.used == 0.0 && self.reset_ms.is_none())
                    || (self.used > 0.0
                        && self.reset_ms.is_some()
                        && start.saturating_sub(self.last_ms) > RESET_TOLERANCE_MS)
            });
        // Keep the high-water mark through partial refunds, even when a
        // deadline is missing or rounded differently by a second source.
        // A dated new start still wins, including short, early restarts.
        let drop_reset =
            used < self.used && !same_reset && (used == 0.0 || new_start.is_some() || shifted);
        let reset = drop_reset || known_reset.is_some() || restarted;
        Observation::Accepted { reset, known_reset }
    }

    fn accept(&mut self, at: i64, point: &QuotaWindow, reset: bool) {
        self.last_ms = at;
        self.used = if reset {
            point.used_percent
        } else {
            self.used.max(point.used_percent)
        };
        self.last_used = Some(point.used_percent);
        self.reset_ms = point.resets_at_ms.or(self.reset_ms.filter(|_| !reset));
    }

    fn reported_start(&self, at: i64, point: &QuotaWindow) -> Option<i64> {
        let length = i64::from(point.window_minutes.filter(|m| *m > 0)?) * 60_000;
        let start = point.resets_at_ms?.saturating_sub(length);
        (start > self.last_ms && start <= at).then_some(start)
    }
}

struct AttributionInputs<'a> {
    store: &'a Store,
    settings: &'a [Subscription],
    data: Rc<AttributionData>,
}

struct AttributionData {
    aliases: AccountAliases,
    logins: Vec<AccountLogin>,
    routes: RouteAccounts,
    accounts: OnceCell<BTreeMap<Harness, BTreeSet<(Harness, String)>>>,
    codex: OnceCell<tokencup_store::CodexRolloutAccounts>,
}

impl AttributionData {
    fn load(ctx: &Ctx<'_>) -> StoreResult<Self> {
        let aliases = AccountAliases::for_settings(ctx.store, ctx.settings)?;
        let logins = ctx.store.usage_account_logins()?;
        Ok(Self {
            aliases,
            logins,
            accounts: OnceCell::new(),
            routes: RouteAccounts::load(ctx.store)?,
            codex: OnceCell::new(),
        })
    }
}

impl<'a> AttributionInputs<'a> {
    fn load(ctx: &Ctx<'a>) -> StoreResult<Self> {
        Self::from_data(ctx, Rc::new(AttributionData::load(ctx)?))
    }

    fn from_data(ctx: &Ctx<'a>, data: Rc<AttributionData>) -> StoreResult<Self> {
        Ok(Self {
            store: ctx.store,
            settings: &ctx.settings.subscriptions,
            data,
        })
    }

    fn accounts(&self) -> StoreResult<&BTreeMap<Harness, BTreeSet<(Harness, String)>>> {
        if let Some(accounts) = self.data.accounts.get() {
            return Ok(accounts);
        }
        let heads = self.store.latest_quota_per_account()?;
        let mut accounts = BTreeMap::<_, BTreeSet<_>>::new();
        for (h, key) in heads
            .iter()
            .filter(|q| crate::subscription::official_quota_account(q))
            .map(|q| (q.harness, q.account_key.as_str()))
            .chain(self.settings.iter().filter_map(subscription_account))
        {
            if let Some(account) = self.data.aliases.identity(h, key) {
                accounts.entry(h).or_default().insert(account);
            }
        }
        Ok(self.data.accounts.get_or_init(|| accounts))
    }

    fn subscription(
        &self,
        snapshot: &QuotaSnapshot,
        at: i64,
    ) -> StoreResult<Option<&Subscription>> {
        let harness = snapshot.harness;
        let mut key = snapshot.account_key.as_str();
        let data = &self.data;
        let accounts = self.accounts()?.get(&harness);
        let mut account = data.aliases.identity(harness, key);
        if key == "default" {
            if harness == Harness::Codex {
                // Account inference scans historical evidence. Explicitly
                // attributed readings need no rollout account inference.
                let codex = if let Some(accounts) = data.codex.get() {
                    accounts
                } else {
                    let accounts = self.store.codex_rollout_accounts()?;
                    data.codex.get_or_init(|| accounts)
                };
                key = codex.key_at(at).unwrap_or(key);
            }
            account = data.aliases.identity(harness, key).or_else(|| {
                let known = accounts?;
                if known.len() == 1 {
                    return known.first().cloned();
                }
                let login = data.logins.iter().rev().find(|login| {
                    login.harness == harness
                        && login.from_ms <= at
                        && login.to_ms.is_none_or(|end| at < end)
                })?;
                data.aliases
                    .identity(harness, &login.account_key)
                    .filter(|identity| known.contains(identity))
            });
        }
        if let Some(sub) = account
            .as_ref()
            .and_then(|account| covering_subscription(self.settings, &data.aliases, account))
        {
            return Ok(Some(sub));
        }
        // Legacy manual entries deliberately cover all matching usage. Only bind
        // one to observed quota when it identifies a single stream for this harness.
        if accounts.is_some_and(|known| known.len() > 1) {
            return Ok(None);
        }
        Ok(self
            .settings
            .iter()
            .find(|sub| subscription_account(sub).is_none() && sub.harnesses.contains(&harness)))
    }

    fn attribution(&self, sub: &Subscription) -> Arc<Attribution> {
        let mut normalized = sub.clone();
        if let Some((harness, key)) = subscription_account(sub) {
            normalized.id = plan_id(harness, self.data.aliases.resolved_key(harness, key));
        }
        Attribution::for_subscription(
            &normalized,
            true,
            self.settings,
            &self.data.aliases,
            &self.data.logins,
            &self.data.routes,
        )
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Pool {
    id: String,
    subscription: String,
    harness: Harness,
    kind: QuotaWindowKind,
    scope: Option<String>,
    vendor: String,
    tracked_from: i64,
    increase_ms: i64,
    reading: Reading,
    window_start: i64,
    window_minutes: Option<u32>,
    plans: Vec<PlanSpan>,
    pending: BTreeSet<String>,
    #[serde(default)]
    separate_unknown: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before_zero: Option<WindowBaseline>,
}

#[derive(Clone, Deserialize, Serialize)]
struct WindowBaseline {
    reading: Reading,
    window_start: i64,
    increase_ms: i64,
}

#[derive(Clone, Deserialize, Serialize)]
struct PlanSpan {
    from: i64,
    plan: String,
}

#[derive(Deserialize, Serialize)]
struct PlanFit {
    at: i64,
    #[serde(default)]
    version: u32,
    rate: QuotaRate,
    weights: Weights,
    account_errors: BTreeMap<String, f64>,
    #[serde(default)]
    drift_errors: BTreeMap<String, f64>,
    #[serde(default)]
    members_changed: bool,
    /// This plan counts Fast at the Standard rate before this time.
    #[serde(skip)]
    fast_at_standard_until: Option<i64>,
}

impl PlanFit {
    /// Reference dollars of a cost, and the part with an unknown weight.
    fn weigh(
        &self,
        model: &str,
        cost: f64,
        tokens: [f64; 3],
        fast_at_standard: bool,
    ) -> (f64, f64) {
        self.weights
            .estimate_usage(&official::quota_key(model, fast_at_standard), cost, tokens)
    }

    fn uncertainty(&self, pool: &Pool) -> Option<f64> {
        self.rate.uncertainty.map(|base| {
            base.max(
                self.account_errors
                    .get(&pool.id)
                    .copied()
                    .unwrap_or_default(),
            )
            .max(self.drift_errors.get(&pool.id).copied().unwrap_or_default())
        })
    }
}

impl Pool {
    fn plan(&self) -> &str {
        self.plans.last().map_or("", |span| span.plan.as_str())
    }

    fn observed_window(&self) -> Option<ClosedWindow> {
        let reset = self.reading.reset_ms?;
        let minutes = self.window_minutes.filter(|minutes| *minutes > 0)?;
        let start = reset.saturating_sub(i64::from(minutes) * 60_000);
        Some(ClosedWindow {
            range: TimeRange {
                from_ms: start,
                to_ms: reset,
            },
            used: self.reading.used,
        })
    }

    fn open_range(&self, now: i64) -> Option<TimeRange> {
        let range = self.observed_window()?.range;
        (range.from_ms <= now && now < range.to_ms).then_some(TimeRange {
            from_ms: range.from_ms,
            to_ms: now.saturating_add(1),
        })
    }

    fn expired_window(&self, now: i64) -> Option<ClosedWindow> {
        let window = self.observed_window()?;
        let last = self.reading.last_ms;
        (window.range.to_ms <= now
            && (window.range.from_ms..window.range.to_ms).contains(&last)
            && (window.used > 0.0 || last > window.range.from_ms))
            .then_some(window)
    }

    fn accepts(&self, model: &str) -> bool {
        let vendor = model_vendor(model);
        match self.harness {
            Harness::Antigravity => match self.scope.as_deref() {
                Some("Gemini") => vendor == Some("google"),
                Some("Claude and GPT") => matches!(vendor, Some("anthropic" | "openai")),
                _ => false,
            },
            Harness::Claude if self.vendor == "anthropic" => {
                // Claude Code bills confirmed fast requests from usage credits.
                // Their tokens/cost remain in spend, outside subscription limits.
                if matches!(
                    tokencup_model::ServiceTier::split(model).1,
                    Some(tokencup_model::ServiceTier::Fast)
                ) || vendor != Some("anthropic")
                {
                    return false;
                }
                match self.kind {
                    QuotaWindowKind::WeeklyOpus => model.to_ascii_lowercase().contains("opus"),
                    QuotaWindowKind::WeeklySonnet => model.to_ascii_lowercase().contains("sonnet"),
                    _ => true,
                }
            }
            _ => vendor.is_none_or(|vendor| vendor == self.vendor),
        }
    }

    fn observe(
        &mut self,
        store: &Store,
        ordinal: i64,
        at: i64,
        point: &QuotaWindow,
        plan: Option<&str>,
        departed_unknown: &mut BTreeSet<PlanKey>,
    ) -> StoreResult<bool> {
        let different_plan = plan.is_some_and(|plan| plan != self.plan());
        let previous_used = self.reading.last_used;
        let previous_reset = self.reading.reset_ms;
        if at < self.reading.last_ms {
            return Ok(false);
        }
        if different_plan {
            self.before_zero = None;
        } else if let Some(old) = &self.before_zero {
            let restore = match (old.reading.reset_ms, point.resets_at_ms) {
                // A percentage without a deadline can belong to either
                // window. Show it, but wait for a dated sample to train.
                (Some(end), None) if at < end => {
                    self.reading.last_ms = at;
                    self.reading.last_used = Some(point.used_percent);
                    return Ok(previous_used != self.reading.last_used);
                }
                (None, None) if point.used_percent == 0.0 => {
                    self.reading.last_ms = at;
                    return Ok(false);
                }
                // When the original deadline is unknown, a rebound alone
                // cannot establish a second window of consumption.
                (None, _) => {
                    point.used_percent >= old.reading.used
                        && old.reading.reported_start(at, point).is_none()
                }
                // A lagging source can still report an even older week
                // while the current window is unresolved.
                (Some(end), Some(incoming))
                    if end.saturating_sub(incoming) > RESET_TOLERANCE_MS =>
                {
                    return Ok(false);
                }
                (Some(end), Some(incoming)) => {
                    end.abs_diff(incoming) <= RESET_TOLERANCE_MS as u64
                        || (end > at
                            && incoming.saturating_sub(end) <= WINDOW_SHIFT_MS
                            && old.reading.reported_start(at, point).is_none())
                }
                (Some(_), None) => false,
            };
            if restore {
                self.reading = old.reading.clone();
                self.window_start = old.window_start;
                self.increase_ms = old.increase_ms;
            }
            self.before_zero = None;
        }
        // An identical percent/reset can still announce a different plan.
        let (reset, known_reset) = match self.reading.classify(at, point) {
            Observation::Duplicate if different_plan && at >= self.reading.last_ms => (false, None),
            Observation::Duplicate => return Ok(false),
            Observation::Stale => return Ok(false),
            Observation::Accepted { reset, known_reset } => (reset, known_reset),
        };
        let mut plan_since = None;
        if let Some(plan) = plan.filter(|_| different_plan) {
            if self.plan().is_empty() {
                let adopted = store.quota_rate_adopt_plan(&self.id, plan)?;
                if adopted && !self.separate_unknown {
                    departed_unknown.insert(PlanKey::new(self, ""));
                }
                self.separate_unknown = false;
                if self.pending.remove("") || adopted {
                    self.pending.insert(plan.into());
                }
                if let Some(first) = self.plans.first_mut() {
                    first.plan = plan.into();
                }
            } else {
                plan_since = Some(at);
                self.plans.push(PlanSpan {
                    from: at,
                    plan: plan.into(),
                });
            }
        }

        if reset {
            // Any vendor can temporarily return zero without a deadline.
            // Keep the high-water mark across batches in case it rebounds.
            if !different_plan
                && point.used_percent == 0.0
                && point.resets_at_ms.is_none()
                && self.reading.reset_ms.is_none_or(|end| end > at)
            {
                self.before_zero = Some(WindowBaseline {
                    reading: self.reading.clone(),
                    window_start: self.window_start,
                    increase_ms: self.increase_ms,
                });
            }
            // While offline we may have passed a deadline that a reset
            // already replaced. Do not close the old window over new usage.
            let boundary = match (known_reset, self.reading.reported_start(at, point)) {
                (Some(end), Some(start)) if end.abs_diff(start) <= RESET_TOLERANCE_MS as u64 => {
                    Some(end)
                }
                (old, start) => start.or(old),
            };
            if let Some(window) = known_reset
                .filter(|end| boundary.is_some_and(|start| start >= *end))
                .and_then(|_| self.expired_window(at))
            {
                store.record_quota_rate_closed_window(&self.id, window)?;
            }
            self.window_start = boundary.unwrap_or(at);
            self.increase_ms = boundary.map_or(at, |start| start.saturating_sub(1));
        }
        let baseline = if reset { 0.0 } else { self.reading.used };
        let from = self.increase_ms.saturating_add(1);
        if point.used_percent > baseline {
            if from <= at && plan_since.is_none() {
                let rise = Rise {
                    from_ms: from,
                    through_ms: at,
                    window_ms: self.window_start,
                    percent: point.used_percent - baseline,
                };
                store.quota_rate_add_rise(&self.id, self.plan(), ordinal, rise)?;
                self.pending.insert(self.plan().into());
            }
            self.increase_ms = at;
        }
        if let Some(since) = plan_since {
            self.increase_ms = since;
        }
        let previous_minutes = self.window_minutes;
        self.window_minutes = point.window_minutes.or(self.window_minutes);
        self.reading.accept(at, point, reset);
        Ok(different_plan
            || previous_used != self.reading.last_used
            || previous_reset != self.reading.reset_ms
            || previous_minutes != self.window_minutes)
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Cursor {
    /// A completed generation is serving reads while this one is rebuilt.
    #[serde(default)]
    holding_previous: bool,
    #[serde(default)]
    claude_replay: bool,
    #[serde(default)]
    version: u32,
    head: i64,
    position: (i64, i64),
    live: bool,
    peers: String,
    subscriptions: BTreeSet<String>,
    snapshot_edits: i64,
    #[serde(default)]
    shared_unknown_initialized: bool,
    #[serde(default)]
    fit_version: u32,
    #[serde(default)]
    fit_schedule: Option<FitSchedule>,
    /// Set while Codex fits from before separate Fast weights remain.
    #[serde(default)]
    tiers_wait_until: Option<i64>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct FitSchedule {
    next_ms: Option<i64>,
}

#[derive(Default)]
struct ObservationChanges {
    pools: BTreeSet<String>,
    rises: BTreeSet<String>,
    departed_unknown: BTreeSet<PlanKey>,
}

#[derive(Default)]
pub struct Progress {
    pub snapshots: usize,
    pub remaining: bool,
    pub changed: bool,
    pub next_fit_ms: Option<i64>,
    pub fitted: bool,
}

/// Only the inputs to reads, never the snapshot log, rises or training buckets.
/// Persist with the cursor so reopening the app halfway through a replay is safe.
#[derive(Serialize, Deserialize)]
struct PreviousRates {
    snapshot_edits: i64,
    pools: Vec<Pool>,
    fits: Vec<(PlanKey, PlanFit)>,
    closed: BTreeMap<String, Vec<ClosedWindow>>,
}

impl PreviousRates {
    fn capture(
        store: &Store,
        cursor: &Cursor,
        subscriptions: &BTreeSet<String>,
        revision: &ShareRevision,
    ) -> StoreResult<Option<Self>> {
        // Older schemes inferred account identities. Never revive those or
        // evidence from deleted or reassigned snapshots.
        if cursor.version < 2
            || cursor.version > CURSOR_VERSION
            || cursor.snapshot_edits != revision.snapshot_edits
        {
            return Ok(None);
        }
        if cursor.holding_previous {
            return Ok(store
                .previous_quota_rates::<Self>()?
                .and_then(|old| old.retain(subscriptions)));
        }
        if !cursor.live {
            return Ok(None);
        }
        let fits: Vec<(PlanKey, PlanFit)> = store.quota_rate_plan_fits()?.unwrap_or_default();
        if fits.is_empty() {
            return Ok(None);
        }
        let pools = store.quota_rate_pools::<Pool>()?;
        let mut closed = BTreeMap::new();
        for pool in &pools {
            let windows = store.quota_rate_closed_windows(
                &pool.id,
                TimeRange {
                    from_ms: i64::MIN,
                    to_ms: i64::MAX,
                },
            )?;
            if !windows.is_empty() {
                closed.insert(pool.id.clone(), windows);
            }
        }
        Ok(Self {
            snapshot_edits: cursor.snapshot_edits,
            pools,
            fits,
            closed,
        }
        .retain(subscriptions))
    }

    /// A removed account may have contributed to a shared plan. Invalidate
    /// those fits too, without blanking unrelated subscriptions.
    fn retain(mut self, subscriptions: &BTreeSet<String>) -> Option<Self> {
        let mut removed = BTreeSet::new();
        self.pools.retain(|pool| {
            if subscriptions.contains(&pool.subscription) {
                return true;
            }
            self.closed.remove(&pool.id);
            removed.extend(pool.plans.iter().map(|span| PlanKey::new(pool, &span.plan)));
            false
        });
        self.fits.retain(|(key, _)| !removed.contains(key));
        self.fits
            .iter()
            .any(|(_, f)| !f.members_changed && f.rate.status == QuotaRateStatus::Ready)
            .then_some(self)
    }
}

fn eligible(snapshot: &QuotaSnapshot) -> bool {
    snapshot.error.is_none()
        && snapshot.provider_id.is_none()
        && crate::subscriptions::vendor(snapshot) == default_vendor(snapshot.harness)
        && !snapshot.windows.is_empty()
        && snapshot.harness != Harness::Unknown
}

fn known_plan(vendor: &str, plan: &str) -> Option<String> {
    let plan = plan.trim();
    (!plan.is_empty() && !plan.eq_ignore_ascii_case("unknown"))
        .then(|| canonical_plan(vendor, plan))
}

fn observe_snapshot(
    inputs: &AttributionInputs<'_>,
    pools: &mut BTreeMap<String, Pool>,
    changes: &mut ObservationChanges,
    ordinal: i64,
    at: i64,
    snapshot: &QuotaSnapshot,
) -> StoreResult<bool> {
    let Some(sub) = inputs.subscription(snapshot, at)? else {
        return Ok(false);
    };
    let vendor = crate::subscriptions::vendor(snapshot);
    let plan = snapshot
        .plan
        .as_deref()
        .and_then(|plan| known_plan(vendor, plan));
    let mut seen = BTreeSet::new();
    let mut changed = false;
    for point in &snapshot.windows {
        let scope = point.scope.as_deref().filter(|scope| !scope.is_empty());
        // A delayed response may describe a window that already expired
        // at collection time. Never apply it to a more recent window.
        if !(0.0..=100.0).contains(&point.used_percent)
            || point.resets_at_ms.is_some_and(|end| end <= at)
            || (snapshot.harness == Harness::Antigravity
                && !matches!(scope, Some("Gemini" | "Claude and GPT")))
        {
            continue;
        }
        let id = format!(
            "{}|{}|{}",
            sub.id,
            kind_name(&point.kind),
            scope.unwrap_or("")
        );
        if !seen.insert(id.clone()) {
            continue;
        }
        changes.pools.insert(id.clone());
        if let Some(pool) = pools.get_mut(&id) {
            let previous_increase = pool.increase_ms;
            changed |= pool.observe(
                inputs.store,
                ordinal,
                at,
                point,
                plan.as_deref(),
                &mut changes.departed_unknown,
            )?;
            if pool.increase_ms != previous_increase && !pool.pending.is_empty() {
                changes.rises.insert(id.clone());
            }
        } else {
            pools.insert(
                id.clone(),
                Pool {
                    id,
                    subscription: sub.id.clone(),
                    harness: snapshot.harness,
                    kind: point.kind.clone(),
                    scope: scope.map(str::to_owned),
                    vendor: vendor.into(),
                    tracked_from: at,
                    increase_ms: at,
                    reading: Reading::first(at, point),
                    window_start: point
                        .resets_at_ms
                        .zip(point.window_minutes)
                        .map_or(at, |(reset, minutes)| {
                            reset.saturating_sub(i64::from(minutes) * 60_000)
                        }),
                    window_minutes: point.window_minutes,
                    plans: vec![PlanSpan {
                        from: at,
                        plan: plan.clone().unwrap_or_default(),
                    }],
                    pending: BTreeSet::new(),
                    separate_unknown: false,
                    before_zero: None,
                },
            );
            changed = true;
        }
    }
    Ok(changed)
}

pub fn subscription_ids(ctx: &Ctx<'_>) -> BTreeSet<String> {
    ctx.settings
        .subscriptions
        .iter()
        .map(|sub| sub.id.clone())
        .collect()
}

pub fn has_history(store: &Store) -> StoreResult<bool> {
    Ok(store.kv_get::<Cursor>(CURSOR)?.is_none_or(|cursor| {
        !cursor.live
            || cursor.claude_replay
            || cursor.holding_previous
            || cursor.version != CURSOR_VERSION
    }))
}

pub fn needs_evidence_replay(ctx: &Ctx<'_>, snapshot_edits: i64) -> StoreResult<bool> {
    Ok(ctx.store.kv_get::<Cursor>(CURSOR)?.is_none_or(|cursor| {
        !cursor.live
            || cursor.claude_replay
            || cursor.holding_previous
            || cursor.version != CURSOR_VERSION
            || cursor.snapshot_edits != snapshot_edits
            || cursor.subscriptions != subscription_ids(ctx)
    }))
}
pub fn snapshot_progress(store: &Store) -> StoreResult<(i64, bool)> {
    let cursor = store.kv_get::<Cursor>(CURSOR)?;
    Ok(cursor.map_or((0, false), |cursor| (cursor.position.1, cursor.live)))
}

/// Fit upgrades are paced like a replay because they read the retained
/// evidence of each plan once.
pub fn upgrade_due(ctx: &Ctx<'_>) -> StoreResult<bool> {
    Ok(ctx
        .store
        .kv_get::<Cursor>(CURSOR)?
        .filter(|cursor| cursor.fit_version != FIT_VERSION || cursor.tiers_wait_until.is_some())
        .map(|cursor| -> StoreResult<_> {
            Ok(cursor
                .tiers_wait_until
                .is_some_and(|until| until <= ctx.now_ms)
                || !ctx.store.usage_replay_pending(Harness::Codex)?)
        })
        .transpose()?
        .unwrap_or(false))
}

/// A completed snapshot pass already computed its next fit deadline.
/// Older cursors without that checkpoint take the regular resume path once.
pub fn stored_fit_schedule(
    ctx: &Ctx<'_>,
    revision: &tokencup_store::quota_share::ShareRevision,
    head: i64,
) -> StoreResult<Option<Option<i64>>> {
    let cursor = ctx.store.kv_get::<Cursor>(CURSOR)?;
    Ok(cursor
        .filter(|cursor| {
            cursor.live
                && !cursor.claude_replay
                && !cursor.holding_previous
                && cursor.version == CURSOR_VERSION
                && cursor.shared_unknown_initialized
                && cursor.fit_version == FIT_VERSION
                && cursor.snapshot_edits == revision.snapshot_edits
                && cursor.subscriptions == subscription_ids(ctx)
                && cursor.peers == revision.peers
                && cursor.position.1 == head
        })
        .and_then(|cursor| cursor.fit_schedule)
        .map(|schedule| schedule.next_ms))
}

// Replaying a Claude identity repair must not discard the completed rates of
// every other harness. Only use this path when all edits are accounted for.
fn can_replay_claude(
    ctx: &Ctx<'_>,
    cursor: &Cursor,
    subscriptions: &BTreeSet<String>,
    edits: i64,
) -> StoreResult<bool> {
    if !cursor.live
        || cursor.holding_previous
        || cursor.claude_replay
        || cursor.version != CURSOR_VERSION
        || cursor.fit_version != FIT_VERSION
        || cursor
            .subscriptions
            .symmetric_difference(subscriptions)
            .any(|id| !id.starts_with("claude:"))
        || ctx
            .settings
            .subscriptions
            .iter()
            .any(|sub| sub.harnesses.contains(&Harness::Claude) && sub.harnesses.len() > 1)
        || !ctx.store.quota_merge_groups()?.is_empty()
    {
        return Ok(false);
    }
    Ok(cursor.snapshot_edits != edits
        && ctx
            .store
            .kv_get::<(i64, i64)>(tokencup_store::quota_share::CLAUDE_EDITS)?
            .is_some_and(|(start, end)| start <= cursor.snapshot_edits && end == edits))
}

/// One resumable snapshot page or one plan fit. New rises are fitted at most
/// hourly. Changing the members of a shared unknown fit invalidates it.
pub fn advance(ctx: &Ctx<'_>, limit: u32) -> StoreResult<Progress> {
    let store = ctx.store;
    store.quota_rate_transaction(|| {
        let revision = store.quota_rate_revision()?;
        let subscriptions = subscription_ids(ctx);
        let mut saved = store.kv_get::<Cursor>(CURSOR)?;
        let rebuilding = saved.as_ref().is_some_and(|cursor| {
            cursor.version != CURSOR_VERSION
                || cursor.subscriptions != subscriptions
                || cursor.snapshot_edits != revision.snapshot_edits
        });
        let mut scoped = false;
        if rebuilding {
            if let Some(old) = &mut saved {
                if can_replay_claude(ctx, old, &subscriptions, revision.snapshot_edits)? {
                    let ids = store
                        .quota_rate_pools::<Pool>()?
                        .into_iter()
                        .filter(|pool| pool.harness == Harness::Claude)
                        .map(|pool| pool.id)
                        .collect::<BTreeSet<_>>();
                    for id in &ids {
                        store.clear_quota_rate_pool(id)?;
                    }
                    PlanFits::load(store)?.forget_claude(store, &ids)?;
                    scoped = true;
                    old.claude_replay = true;
                    old.live = false;
                    // Resume the live tail at its old position, including any
                    // non-Claude rows appended before or during this replay.
                    old.head = old.position.1;
                    old.position = (i64::MIN, 0);
                    old.subscriptions.clone_from(&subscriptions);
                    old.snapshot_edits = revision.snapshot_edits;
                    store.bump_quota_rate_revision(true, true)?;
                }
            }
        }
        let mut cursor = if let Some(cursor) = saved.take_if(|_| !rebuilding || scoped) {
            cursor
        } else {
            let mut holding_previous = false;
            if let Some(old) = saved.as_ref() {
                let previous = PreviousRates::capture(store, old, &subscriptions, &revision)?;
                store.clear_quota_rate_evidence()?;
                if let Some(previous) = previous {
                    store.save_previous_quota_rates(&previous)?;
                    holding_previous = true;
                }
            }
            Cursor {
                holding_previous,
                version: CURSOR_VERSION,
                head: store.quota_rate_snapshot_head()?,
                position: (i64::MIN, 0),
                subscriptions,
                snapshot_edits: revision.snapshot_edits,
                ..Cursor::default()
            }
        };
        let page = store.quota_rate_snapshot_page(
            cursor.head,
            cursor.position,
            cursor.live,
            cursor.claude_replay,
            limit,
        )?;
        let mut pools: BTreeMap<_, _> = store
            .quota_rate_pools::<Pool>()?
            .into_iter()
            .map(|pool| (pool.id.clone(), pool))
            .collect();
        let mut changes = ObservationChanges::default();
        let mut progress = Progress {
            snapshots: page.len(),
            changed: rebuilding,
            ..Progress::default()
        };
        let mut cursor_changed = rebuilding || !page.is_empty();
        let was_live = cursor.live;
        if !cursor.shared_unknown_initialized {
            // Reuse B91's stored rises and attribution buckets on upgrade.
            for pool in pools.values_mut().filter(|pool| pool.plan().is_empty()) {
                pool.pending.insert(String::new());
                changes.pools.insert(pool.id.clone());
            }
            cursor.shared_unknown_initialized = true;
            cursor_changed = true;
        }
        if cursor.fit_version != FIT_VERSION {
            for pool in pools.values_mut() {
                pool.pending
                    .extend(pool.plans.iter().map(|span| span.plan.clone()));
                changes.pools.insert(pool.id.clone());
            }
            if cursor.fit_version < SEPARATE_TIERS_VERSION {
                cursor.tiers_wait_until = Some(ctx.now_ms.saturating_add(TIER_REPLAY_WAIT));
            }
            cursor.fit_version = FIT_VERSION;
            cursor_changed = true;
        }

        let peers_version = &revision.peers;
        let peer_changed = cursor.live && (&cursor.peers != peers_version || cursor.claude_replay);
        if peer_changed
            || page
                .iter()
                .any(|(_, _, snapshot)| snapshot.as_ref().is_some_and(eligible))
        {
            let inputs = AttributionInputs::load(ctx)?;
            for (id, at, snapshot) in &page {
                if let Some(snapshot) = snapshot.as_ref().filter(|snapshot| eligible(snapshot)) {
                    progress.changed |=
                        observe_snapshot(&inputs, &mut pools, &mut changes, *id, *at, snapshot)?;
                }
            }
            if peer_changed {
                let peers = Peers::load_devices(ctx, None)?;
                let mut snapshots: Vec<_> = peers
                    .all()
                    .flat_map(|(_, peer)| &peer.quotas)
                    .filter(|snapshot| eligible(snapshot))
                    .filter(|snapshot| {
                        !cursor.claude_replay
                            || &cursor.peers != peers_version
                            || snapshot.harness == Harness::Claude
                    })
                    .collect();
                snapshots.sort_by_key(|snapshot| snapshot.fetched_ms);
                for (index, snapshot) in snapshots.into_iter().enumerate() {
                    progress.changed |= observe_snapshot(
                        &inputs,
                        &mut pools,
                        &mut changes,
                        -(index as i64) - 1,
                        snapshot.fetched_ms,
                        snapshot,
                    )?;
                }
                cursor.claude_replay = false;
                cursor.peers.clone_from(peers_version);
                cursor_changed = true;
            }
        }
        if let Some((id, at, _)) = page.last() {
            cursor.position = (*at, *id);
        }
        if !cursor.live && page.len() < limit as usize {
            cursor.live = true;
            cursor.position = (i64::MIN, cursor.head);
            cursor_changed = true;
        }
        let mut fits = PlanFits::load(store)?;
        if let Some(until) = cursor.tiers_wait_until {
            if until > ctx.now_ms && store.usage_replay_pending(Harness::Codex)? {
                fits.hold_until(until.min(ctx.now_ms.saturating_add(HOUR)));
            }
        }
        let mut invalidated = fits.remove_departed(store, &mut pools, &mut changes)?;
        if was_live {
            invalidated |= fits.preview_drift(ctx, &pools, &changes.rises, &revision)?;
        }
        // A new live snapshot can arrive between every paced batch. Once
        // caught up, fitting must not wait for a quiet period.
        let caught_up = page.is_empty()
            || (was_live
                && (page.len() < limit as usize
                    || cursor.position.1 == store.quota_rate_snapshot_head()?));
        progress.fitted = cursor.live
            && caught_up
            && fits.fit_next(ctx, &mut pools, &mut changes.pools, &revision)?;
        for id in changes.pools {
            if let Some(pool) = pools.get(&id) {
                store.save_quota_rate_pool(&id, pool)?;
            }
        }
        let next = fits.next_fit(&pools);
        if cursor.tiers_wait_until.is_some() && cursor.live && !fits.upgrading(&pools) {
            cursor.tiers_wait_until = None;
            cursor_changed = true;
        }
        progress.remaining = cursor.claude_replay
            || !caught_up
            || !cursor.live
            || next.is_some_and(|at| at <= ctx.now_ms);
        progress.next_fit_ms = next.filter(|at| *at > ctx.now_ms);
        let schedule = FitSchedule { next_ms: next };
        if cursor.fit_schedule.as_ref() != Some(&schedule) {
            cursor.fit_schedule = Some(schedule);
            cursor_changed = true;
        }
        // The transaction publishes the new pools, windows and fits together.
        if cursor.holding_previous && !progress.remaining {
            store.discard_previous_quota_rates()?;
            cursor.holding_previous = false;
            cursor_changed = true;
            progress.changed = true;
            invalidated = true;
        }
        if cursor_changed {
            store.set_quota_rate_cursor(CURSOR, &cursor)?;
        }
        // Intermediate training writes must not invalidate every open chart.
        if cursor.holding_previous {
            progress.changed = rebuilding;
            return Ok(progress);
        }
        store.bump_quota_rate_revision(progress.fitted || invalidated, progress.changed)?;
        progress.changed |= progress.fitted || invalidated;
        Ok(progress)
    })
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Bucket {
    #[serde(skip)]
    account: usize,
    at: i64,
    window: i64,
    observed: f64,
    matched: f64,
    #[serde(deserialize_with = "read_costs")]
    costs: BTreeMap<String, f64>,
    /// Fresh input, cache reads, output (already includes reasoning).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    tokens: BTreeMap<String, [f64; 3]>,
    days: BTreeSet<i64>,
}

// Prelaunch caches can contain the Standard and the unmarked spelling in a
// single interval. Fold before dominance, validation and regression.
fn read_costs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BTreeMap<String, f64>, D::Error> {
    let mut costs = BTreeMap::<String, f64>::deserialize(d)?;
    if costs.keys().any(|k| ServiceTier::quota_key(k) != *k) {
        for (key, cost) in std::mem::take(&mut costs) {
            *costs
                .entry(ServiceTier::quota_key(&key).into_owned())
                .or_default() += cost;
        }
    }
    Ok(costs)
}

#[derive(Default, Deserialize, Serialize)]
struct BucketHistory {
    /// Version 1 split Fast, version 2 retains Codex token components.
    #[serde(default)]
    version: u32,
    width: i64,
    usage: i64,
    logins: i64,
    routes: i64,
    peers: String,
    buckets: Vec<Bucket>,
}

fn evidence_width(pool: &Pool) -> i64 {
    pool.window_minutes.map_or(6 * HOUR, |minutes| {
        (i64::from(minutes) * 60_000).clamp(1, 6 * HOUR)
    })
}

fn evidence_start(pool: &Pool, width: i64) -> i64 {
    pool.reading
        .last_ms
        .saturating_sub(RETAIN_EVIDENCE)
        .div_euclid(width)
        * width
}

/// Refresh persisted evidence affected by repricing, then queue those plans
/// for B93's existing fit cadence. The durable mark crosses restarts.
pub fn refresh_repriced_evidence(ctx: &Ctx<'_>) -> StoreResult<bool> {
    let store = ctx.store;
    if !store.price_evidence_pending()? {
        return Ok(false);
    }
    store.quota_rate_transaction(|| {
        let revision = store.quota_rate_revision()?;
        let inputs = AttributionInputs::load(ctx)?;
        let peers = Peers::load_devices(ctx, None)?;
        let mut changed = false;
        for mut pool in store.quota_rate_pools::<Pool>()? {
            let Some(sub) = inputs
                .settings
                .iter()
                .find(|sub| sub.id == pool.subscription)
            else {
                continue;
            };
            let attribution = inputs.attribution(sub);
            let mut dirty = Vec::new();
            for span in &pool.plans {
                let Some(history) =
                    store.quota_rate_evidence::<BucketHistory>(&pool.id, &span.plan)?
                else {
                    continue;
                };
                let Some(last) = history.buckets.last() else {
                    continue;
                };
                if history.width > 0
                    && history.usage != revision.usage
                    && store
                        .quota_rate_dirty_hour(
                            history.usage,
                            evidence_start(&pool, history.width),
                            last.at.saturating_add(history.width).saturating_sub(1),
                        )?
                        .is_some()
                {
                    update_evidence(
                        ctx,
                        &pool,
                        &span.plan,
                        &attribution,
                        &peers,
                        &revision,
                        false,
                    )?;
                    dirty.push(span.plan.clone());
                }
            }
            if !dirty.is_empty() {
                pool.pending.extend(dirty);
                store.save_quota_rate_pool(&pool.id, &pool)?;
                changed = true;
            }
        }
        store.clear_price_evidence_pending()?;
        Ok(changed)
    })
}

fn update_evidence(
    ctx: &Ctx<'_>,
    pool: &Pool,
    plan: &str,
    attribution: &Attribution,
    peers: &Peers,
    revision: &ShareRevision,
    pending: bool,
) -> StoreResult<Option<BucketHistory>> {
    let width = evidence_width(pool);
    let start = evidence_start(pool, width);
    let history = ctx
        .store
        .quota_rate_evidence::<BucketHistory>(&pool.id, plan)?;
    if !pending && history.is_none() {
        return Ok(None);
    }
    let mut history = history
        .filter(|history| {
            history.width == width
                && (history.version == EVIDENCE_VERSION || pool.harness != Harness::Codex)
                && history.logins == revision.attribution
                && history.routes == revision.routes
                && history.peers == revision.peers
        })
        .unwrap_or_default();
    let from = if let Some(last) = history.buckets.last() {
        let dirty = if history.usage == revision.usage {
            None
        } else {
            ctx.store.quota_rate_dirty_hour(
                history.usage,
                start,
                last.at.saturating_add(width).saturating_sub(1),
            )?
        };
        if !pending && dirty.is_none() {
            let len = history.buckets.len();
            history.buckets.retain(|bucket| bucket.at >= start);
            if history.usage != revision.usage || history.buckets.len() != len {
                history.usage = revision.usage;
                ctx.store
                    .save_quota_rate_evidence(&pool.id, plan, &history)?;
            }
            return Ok(Some(history));
        }
        last.at.min(dirty.unwrap_or(last.at)).div_euclid(width) * width
    } else {
        start
    };
    let from = from.max(start);
    history
        .buckets
        .retain(|bucket| bucket.at >= start && bucket.at < from);
    history
        .buckets
        .extend(evidence(ctx, pool, plan, attribution, peers, from)?);
    let history = BucketHistory {
        version: EVIDENCE_VERSION,
        width,
        usage: revision.usage,
        logins: revision.attribution,
        routes: revision.routes,
        peers: revision.peers.clone(),
        buckets: history.buckets,
    };
    ctx.store
        .save_quota_rate_evidence(&pool.id, plan, &history)?;
    Ok(Some(history))
}

#[derive(Default)]
struct Interval {
    costs: BTreeMap<String, f64>,
    tokens: BTreeMap<String, [f64; 3]>,
    matched: bool,
}

/// Sum contiguous Codex rises in the same bucket with one rollup read.
/// Keep a separate match bit per rise so web-only increases stay residuals.
fn codex_intervals(
    store: &Store,
    pool: &Pool,
    attribution: &Attribution,
    rises: &[Rise],
    mut intervals: &mut [Interval],
    fast_until: Option<i64>,
) -> StoreResult<()> {
    let width = evidence_width(pool);
    for batch in rises.chunk_by(|a, b| {
        a.through_ms.saturating_add(1) == b.from_ms
            && a.through_ms.div_euclid(width) == b.through_ms.div_euclid(width)
            && a.window_ms == b.window_ms
    }) {
        let (group, rest) = intervals.split_at_mut(batch.len());
        intervals = rest;
        for (rise, interval) in batch.iter().zip(group.iter_mut()) {
            let range = TimeRange {
                from_ms: rise.from_ms,
                to_ms: rise.through_ms.saturating_add(1),
            };
            for (part, filter) in attribution.local_ranges(range, Default::default()) {
                if store.quota_rate_has_usage(part, filter, |model| pool.accepts(model))? {
                    interval.matched = true;
                    break;
                }
            }
        }
        let Some(total) = group.iter_mut().find(|interval| interval.matched) else {
            continue;
        };
        let range = TimeRange {
            from_ms: batch[0].from_ms,
            to_ms: batch[batch.len() - 1].through_ms.saturating_add(1),
        };
        for (part, filter) in attribution.local_ranges(range, Default::default()) {
            for (part, standard) in read::split_at(part, fast_until.unwrap_or(i64::MIN)) {
                store.quota_rate_costs(
                    part,
                    tokencup_model::QuotaShareGroup::Total,
                    filter,
                    true,
                    |_, model, cost, counts| {
                        if pool.accepts(model) {
                            let name = official::quota_key(model, standard);
                            components::add(&mut total.tokens, &name, counts);
                            *total.costs.entry(name.into_owned()).or_default() += cost;
                        }
                    },
                )?;
            }
        }
    }
    Ok(())
}

fn evidence(
    ctx: &Ctx<'_>,
    pool: &Pool,
    plan: &str,
    attribution: &Attribution,
    peers: &Peers,
    from: i64,
) -> StoreResult<Vec<Bucket>> {
    let rises = ctx.store.quota_rate_rises(&pool.id, plan, from)?;
    let Some((first, last)) = rises.first().zip(rises.last()) else {
        return Ok(Vec::new());
    };
    let mut intervals: Vec<_> = rises.iter().map(|_| Interval::default()).collect();
    let fast_at_standard = official::fast_at_standard_until(&pool.vendor, plan);
    let key = |model: &str, at: i64| {
        official::quota_key(model, fast_at_standard.is_some_and(|until| at < until)).into_owned()
    };
    let width = evidence_width(pool);
    if pool.harness == Harness::Codex {
        codex_intervals(
            ctx.store,
            pool,
            attribution,
            &rises,
            &mut intervals,
            fast_at_standard,
        )?;
    } else {
        let mut index = 0;
        ctx.store.quota_rate_evidence_costs(
            TimeRange {
                from_ms: first.from_ms,
                to_ms: last.through_ms.saturating_add(1),
            },
            attribution.periods(),
            attribution.prefixes(),
            |at, model, cost| {
                index += rises[index..].partition_point(|rise| rise.through_ms < at);
                if let Some(rise) = rises.get(index).filter(|rise| at >= rise.from_ms) {
                    if at <= rise.through_ms && pool.accepts(model) {
                        *intervals[index].costs.entry(key(model, at)).or_default() += cost;
                    }
                }
            },
        )?;
    }
    let range = TimeRange {
        from_ms: first.from_ms,
        to_ms: last.through_ms.saturating_add(1),
    };
    for (id, peer) in peers.all() {
        peer_costs::visit(peers, id, peer, attribution, range, |slice| {
            if !pool.accepts(slice.model) {
                return;
            }
            let first = rises.partition_point(|rise| rise.through_ms < slice.range.from_ms);
            for (index, rise) in rises
                .iter()
                .enumerate()
                .skip(first)
                .take_while(|(_, rise)| rise.from_ms < slice.range.to_ms)
            {
                let overlap = slice
                    .range
                    .to_ms
                    .min(rise.through_ms.saturating_add(1))
                    .saturating_sub(slice.range.from_ms.max(rise.from_ms));
                if overlap > 0 {
                    let name = key(slice.model, rise.through_ms);
                    if pool.harness == Harness::Codex {
                        components::add(
                            &mut intervals[index].tokens,
                            &name,
                            slice.tokens_per_ms.map(|n| n * overlap as f64),
                        );
                    }
                    *intervals[index].costs.entry(name).or_default() += slice.pace * overlap as f64;
                }
            }
        });
    }

    let mut buckets = BTreeMap::<(i64, i64), Bucket>::new();
    for (rise, interval) in rises.into_iter().zip(intervals) {
        let at = rise.through_ms.div_euclid(width);
        let bucket = buckets.entry((at, rise.window_ms)).or_default();
        bucket.at = rise.through_ms;
        bucket.window = rise.window_ms;
        bucket.observed += rise.percent;
        bucket.days.insert(rise.through_ms.div_euclid(DAY));
        if interval.matched || !interval.costs.is_empty() {
            bucket.matched += rise.percent;
            for (model, counts) in interval.tokens {
                components::add(&mut bucket.tokens, &model, counts);
            }
            for (model, cost) in interval.costs {
                *bucket.costs.entry(model).or_default() += cost;
            }
        }
    }
    let mut buckets: Vec<_> = buckets.into_values().collect();
    buckets.sort_by_key(|bucket| bucket.at);
    Ok(buckets)
}

fn learning() -> QuotaRate {
    QuotaRate {
        status: QuotaRateStatus::Learning,
        percent_per_usd: None,
        uncertainty: None,
        evidence_days: 0,
        evidence_percent: 0.0,
        need_days: None,
        tracked_from_ms: None,
    }
}

fn learn(
    at: i64,
    buckets: &[Bucket],
    previous: Option<&PlanFit>,
    uncertainty: Option<f64>,
    members: &[String],
    units: &Units,
) -> PlanFit {
    let mut rate = learning();
    rate.evidence_days = buckets
        .iter()
        .flat_map(|bucket| &bucket.days)
        .collect::<BTreeSet<_>>()
        .len() as u32;
    rate.evidence_percent = buckets.iter().map(|bucket| bucket.observed).sum();
    let mut base = previous.map_or_else(Weights::default, |fit| fit.weights.clone());
    base.units.clone_from(units);
    let fit = weights::fit(buckets, &base);
    let drift_errors = fit
        .as_ref()
        .zip(uncertainty)
        .map_or_else(BTreeMap::new, |(fit, error)| {
            plan_fits::drift(buckets, fit, members, previous, error)
        });
    if let Some((fit, error)) = fit.as_ref().zip(uncertainty).filter(|(fit, error)| {
        rate.evidence_days >= 3
            && rate.evidence_percent >= 15.0
            && (*error <= 0.35
                || previous.is_some_and(|old| {
                    old.rate.status == QuotaRateStatus::Ready
                        && (!drift_errors.is_empty()
                            || !old.drift_errors.is_empty()
                            || fit.weights.has_unknown()
                            || old.weights.has_unknown())
                }))
    }) {
        rate.status = QuotaRateStatus::Ready;
        rate.percent_per_usd = Some(fit.rate);
        rate.uncertainty = Some(error);
    } else if buckets.iter().any(|bucket| !bucket.costs.is_empty()) {
        let evidence_pace = rate.evidence_percent / f64::from(rate.evidence_days.max(1));
        let days_for_percent =
            ((15.0 - rate.evidence_percent).max(0.0) / evidence_pace).ceil() as u32;
        rate.need_days = Some(
            3_u32
                .saturating_sub(rate.evidence_days)
                .max(days_for_percent)
                .max(1),
        );
    }
    PlanFit {
        at,
        version: FIT_VERSION,
        rate,
        weights: fit.map_or_else(Weights::default, |fit| fit.weights),
        account_errors: BTreeMap::new(),
        drift_errors,
        members_changed: false,
        fast_at_standard_until: None,
    }
}

pub fn weights(store: &Store) -> StoreResult<Vec<QuotaModelWeight>> {
    store.read_snapshot(|| {
        let published = read::Published::load(store)?;
        Ok(published
            .pools
            .iter()
            .flat_map(|pool| {
                published
                    .fits
                    .get(pool, pool.plan())
                    .into_iter()
                    .flat_map(|fit| fit.weights.rows(&pool.id))
            })
            .collect())
    })
}

#[cfg(test)]
mod tests;
