//! Subscription value: what the usage a plan paid for would have cost at API
//! list prices, per billing cycle.
//!
//! Only usage matching a subscription's `harnesses` **and** `model_prefixes`
//! counts for history without recorded routes. Observed routes take precedence.
//! Paired devices contribute summary rows using the account evidence they
//! observed locally. Range queries use exact local totals and peer day
//! summaries. History uses whole billing days.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use chrono::{DateTime, Datelike, Months, NaiveDate};
use tokencup_model::{
    BillingSource, Breakdown, DetectedPlan, DeviceScope, Harness, QuotaSnapshot, QuotaSource,
    Subscription, SubscriptionRoi, TimeRange, TokenCounts,
};
use tokencup_store::devices::account_key_for_sync;
use tokencup_store::plans::{
    default_vendor, plan_direction, PlanHistory, PlanObservation, PlanPoint, PlanSource,
};
use tokencup_store::{AccountLogin, StoreError, UsageFilter};

use crate::attribution::Attribution;
use crate::peers::Peers;
use crate::settings::AccountAliases;
use crate::subscriptions::RouteAccounts;
use crate::usage::{attributed_buckets, Calendar, Summary};
use crate::{Ctx, Result};

const DAY: i64 = 86_400_000;
pub(crate) const AVG_MONTH_DAYS: f64 = 30.4375;

/// Fixed-offset local calendar, consistent with how the store buckets days.
struct Cal {
    offset_ms: i64,
}

impl Cal {
    fn current() -> Self {
        Self {
            offset_ms: i64::from(chrono::Local::now().offset().local_minus_utc()) * 1_000,
        }
    }

    fn date(&self, ts: i64) -> Result<NaiveDate> {
        ts.checked_add(self.offset_ms)
            .and_then(DateTime::from_timestamp_millis)
            .map(|d| d.date_naive())
            .ok_or(StoreError::Timestamp(ts))
    }

    fn start_ms(&self, date: NaiveDate) -> i64 {
        date.and_hms_opt(0, 0, 0)
            .map(|d| d.and_utc().timestamp_millis() - self.offset_ms)
            .unwrap_or_default()
    }
}

fn billing_day(sub: &Subscription) -> u32 {
    u32::from(sub.billing_day.clamp(1, 28))
}

/// Start date of the cycle containing `date`.
fn cycle_start(date: NaiveDate, day: u32) -> NaiveDate {
    let this_month = date.with_day(day).unwrap_or(date);
    if date.day() >= day {
        this_month
    } else {
        this_month
            .checked_sub_months(Months::new(1))
            .unwrap_or(this_month)
    }
}

fn next_cycle(start: NaiveDate) -> NaiveDate {
    start.checked_add_months(Months::new(1)).unwrap_or(start)
}

fn renewal_resets(cal: &Cal, timeline: &[PlanPoint], now_ms: i64) -> Result<Vec<NaiveDate>> {
    let mut out = Vec::new();
    for point in timeline.iter().take_while(|point| point.at_ms <= now_ms) {
        if !point.restarts_billing() {
            continue;
        }
        let date = cal.date(point.at_ms)?;
        out.extend(date.with_day(date.day().min(28)));
    }
    Ok(out)
}

/// Does this subscription pay for usage of `model` in `harness`?
#[derive(Default)]
struct Acc {
    cost: f64,
    tokens: TokenCounts,
    requests: u64,
    by_model: Vec<Breakdown>,
}

pub(crate) fn subscription_account(sub: &Subscription) -> Option<(Harness, &str)> {
    let (prefix, key) = sub.id.split_once(':')?;
    sub.harnesses
        .iter()
        .find(|harness| harness.as_str() == prefix)
        .map(|harness| (*harness, key))
}

type PeerPlans = BTreeMap<(Harness, String), Vec<PlanPoint>>;

fn peer_plans(peers: &Peers, now_ms: i64) -> PeerPlans {
    let mut plans = PeerPlans::new();
    for (_, peer) in peers.all() {
        let api_keys: BTreeSet<_> = peer
            .quotas
            .iter()
            .filter(|quota| quota.provider_id.is_some())
            .map(|quota| (quota.harness, quota.account_key.as_str()))
            .collect();
        // The sync projection strips provider IDs. Quota API evidence for a
        // vendor that also has key providers needs independent login evidence.
        let logins: BTreeSet<_> = peer
            .plans
            .iter()
            .filter(|(harness, _, point)| {
                point.vendor == default_vendor(*harness)
                    && matches!(
                        point.source,
                        PlanSource::Login | PlanSource::QuotaCli | PlanSource::Rollout
                    )
            })
            .map(|(harness, key, _)| (*harness, key.as_str()))
            .collect();
        let oauth_api = |harness| {
            matches!(
                harness,
                Harness::Claude | Harness::Codex | Harness::Antigravity | Harness::Gemini
            )
        };
        for (harness, key, point) in &peer.plans {
            let account = (*harness, key.as_str());
            if point.at_ms <= now_ms
                && point.vendor == default_vendor(*harness)
                && !api_keys.contains(&account)
                && (oauth_api(*harness) || logins.contains(&account))
            {
                plans
                    .entry((*harness, key.clone()))
                    .or_default()
                    .push(point.clone());
            }
        }
        for quota in peer.quotas.iter().filter(|q| {
            official_quota_account(q)
                && q.fetched_ms <= now_ms
                && (q.source != QuotaSource::Api
                    || oauth_api(q.harness)
                    || logins.contains(&(q.harness, q.account_key.as_str())))
        }) {
            // Keep the account even when there is no plan evidence yet.
            let points = plans
                .entry((quota.harness, quota.account_key.clone()))
                .or_default();
            let Some(plan) = PlanObservation::from_snapshot(quota) else {
                continue;
            };
            if peer.plans.iter().any(|(h, key, point)| {
                *h == plan.harness && *key == plan.account_key && point.at_ms <= now_ms
            }) {
                continue;
            }
            points.push(PlanPoint {
                vendor: plan.vendor,
                from_plan: None,
                to_plan: plan.plan,
                at_ms: plan.at_ms,
                source: plan.source,
            });
        }
    }
    plans.retain(|(_, key), _| !key.trim().is_empty() && key != "default");
    plans
}

fn merged_timeline(local: &[PlanPoint], peer: &[PlanPoint], now_ms: i64) -> Vec<PlanPoint> {
    let mut points = BTreeMap::new();
    for point in local.iter().chain(peer).filter(|p| p.at_ms <= now_ms) {
        let selected = points.entry(point.at_ms).or_insert(point);
        if selected.source < point.source {
            *selected = point;
        }
    }
    let mut timeline: Vec<PlanPoint> = Vec::new();
    for mut point in points.into_values().cloned() {
        if let Some(previous) = timeline.last() {
            if previous.to_plan == point.to_plan {
                continue;
            }
            // Each device's first observation can be a transition in the
            // merged history even when its own timeline has no earlier plan.
            point.from_plan = Some(previous.to_plan.clone());
        }
        timeline.push(point);
    }
    timeline
}

/// Move effective upgrades into the interval allowed by direct evidence.
fn infer_claude_upgrade(
    cal: &Cal,
    sub: &Subscription,
    timeline: &mut Vec<PlanPoint>,
    local: &[PlanPoint],
    peer: &[PlanPoint],
    mut latest_quota: impl FnMut(i64, i64) -> Result<Option<(i64, String)>>,
) -> Result<()> {
    let Some(since_ms) = sub.since_ms else {
        return Ok(());
    };
    let day = billing_day(sub);
    let created = cal.date(since_ms)?;
    if day == created.day().min(28) {
        return Ok(());
    }
    // Insert from the end so each earlier transition is still bounded by
    // original observations.
    for index in (0..timeline.len()).rev() {
        let higher = &timeline[index];
        let baseline = index == 0 && higher.from_plan.is_none();
        let lower = higher.from_plan.as_deref().unwrap_or("pro");
        if higher.vendor != "anthropic"
            || plan_direction("anthropic", lower, &higher.to_plan) != Some(Ordering::Greater)
        {
            continue;
        }
        let start = index
            .checked_sub(1)
            .map_or(since_ms, |i| timeline[i].at_ms)
            .max(since_ms);
        let date = cycle_start(cal.date(higher.at_ms)?, day);
        if date < cal.date(start)? {
            continue;
        }
        let direct = local.iter().chain(peer).filter(|p| {
            p.vendor == "anthropic"
                && p.source != PlanSource::Inferred
                && (start..higher.at_ms).contains(&p.at_ms)
        });
        // A confirmation absent from compacted history can still rule out a
        // date. Any intervening different tier is also a reason to keep the
        // directly observed boundary.
        let last = direct
            .map(|p| (p.at_ms, p.to_plan.as_str()))
            .max_by_key(|(at_ms, _)| *at_ms);
        let recent_quota = latest_quota(start, higher.at_ms)?;
        let latest = last
            .into_iter()
            .chain(recent_quota.as_ref().map(|(at, plan)| (*at, plan.as_str())))
            .max_by_key(|(at, _)| *at);
        let mut boundary = start;
        if let Some((at, plan)) = latest {
            if plan_direction("anthropic", lower, plan) != Some(Ordering::Equal)
                || date < cal.date(at)?
            {
                continue;
            }
            // Keep direct observations at the same timestamp authoritative.
            boundary = at.saturating_add(1);
        }
        let at_ms = cal.start_ms(date).max(boundary);
        if at_ms >= higher.at_ms
            || (baseline && at_ms <= since_ms)
            || local.iter().chain(peer).any(|point| point.at_ms == at_ms)
        {
            continue;
        }
        let inferred = PlanPoint {
            at_ms,
            from_plan: Some(lower.into()),
            source: PlanSource::Inferred,
            ..higher.clone()
        };
        timeline[index].from_plan = Some(inferred.to_plan.clone());
        timeline.insert(index, inferred);
        if baseline {
            timeline.insert(
                0,
                PlanPoint {
                    vendor: "anthropic".into(),
                    from_plan: None,
                    to_plan: "pro".into(),
                    at_ms: since_ms,
                    source: PlanSource::Inferred,
                },
            );
        }
    }
    Ok(())
}

fn by_model(acc: &Acc) -> Vec<Breakdown> {
    let mut out = acc.by_model.clone();
    out.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| a.key.cmp(&b.key))
    });
    out
}

fn ratio(value: f64, price: f64) -> f64 {
    if price > 0.0 {
        value / price
    } else {
        0.0
    }
}

struct Payback {
    subscription: Subscription,
    timeline: Vec<PlanPoint>,
    fallback_usd: f64,
    configured: bool,
}

fn payback_accounts(
    ctx: &Ctx<'_>,
    peers: &Peers,
    history: &PlanHistory,
    logins: &[AccountLogin],
    aliases: &AccountAliases,
) -> Result<Vec<Payback>> {
    let mut peer_plans = peer_plans(peers, ctx.now_ms);
    let cal = Cal::current();
    let mut seen = BTreeSet::new();
    let mut accounts = Vec::new();
    for sub in &ctx.settings.subscriptions {
        let mut timeline = Vec::new();
        let mut subscription = sub.clone();
        if let Some((harness, key)) = subscription_account(sub) {
            let Some(account) = aliases.identity(harness, key) else {
                continue;
            };
            if covering_subscription(&ctx.settings.subscriptions, aliases, &account)
                .is_some_and(|winner| !std::ptr::eq(winner, sub))
            {
                continue;
            }
            if !seen.insert(account.clone()) {
                continue;
            }
            let key = aliases.resolved_key(harness, key);
            subscription.id = plan_id(harness, key);
            let points = peer_plans.remove(&account);
            let local = history.for_account(harness, key);
            let peer = points.as_deref().unwrap_or_default();
            timeline = merged_timeline(local, peer, ctx.now_ms);
            if harness == Harness::Claude {
                infer_claude_upgrade(&cal, sub, &mut timeline, local, peer, |from, to| {
                    let local = ctx.store.last_claude_quota_plan(key, from, to)?;
                    let newest_peer = peers
                        .all()
                        .flat_map(|(_, peer)| &peer.quotas)
                        .filter(|quota| {
                            quota.harness == harness
                                && quota.account_key == account.1
                                && quota.vendor.as_deref().unwrap_or("anthropic") == "anthropic"
                                && quota.provider_id.is_none()
                                && quota.error.is_none()
                                && (from..to).contains(&quota.fetched_ms)
                        })
                        .filter_map(|quota| Some((quota.fetched_ms, quota.plan.as_deref()?)))
                        .max_by_key(|(at, _)| *at);
                    Ok(match (local, newest_peer) {
                        (Some(local), Some((at, _))) if local.0 >= at => Some(local),
                        (_, Some((at, plan))) => Some((at, plan.into())),
                        (local, None) => local,
                    })
                })?;
            }
            if sub.billing_source == Some(BillingSource::Detected) {
                if let Some(point) = timeline.last() {
                    subscription.monthly_usd =
                        plan_price(&point.vendor, &point.to_plan).unwrap_or(sub.monthly_usd);
                    if local
                        .last()
                        .is_none_or(|local| local.to_plan != point.to_plan)
                    {
                        subscription.label = plan_label(harness, &point.to_plan);
                    }
                }
            }
        }
        accounts.push(Payback {
            subscription,
            timeline,
            fallback_usd: sub.monthly_usd,
            configured: true,
        });
    }
    for ((harness, key), points) in peer_plans {
        let Some(identity) = aliases.identity(harness, &key) else {
            continue;
        };
        if !seen.insert(identity.clone()) {
            continue;
        }
        let local_key = logins
            .iter()
            .find(|login| {
                login.harness == harness && account_key_for_sync(&login.account_key) == key
            })
            .map_or(key.as_str(), |login| login.account_key.as_str());
        let id = plan_id(harness, local_key);
        if aliases.dismissed(ctx.settings, harness, local_key)
            || ctx
                .settings
                .subscriptions
                .iter()
                .any(|sub| aliases.covers(sub, &identity))
        {
            continue;
        }
        let timeline =
            merged_timeline(history.for_account(harness, local_key), &points, ctx.now_ms);
        let subscription = auto_subscription(
            harness,
            id,
            timeline.last().map(|point| point.to_plan.as_str()),
            None,
        );
        accounts.push(Payback {
            fallback_usd: subscription.monthly_usd,
            subscription,
            timeline,
            configured: false,
        });
    }
    Ok(accounts)
}

pub(crate) fn covering_subscription<'a>(
    subscriptions: &'a [Subscription],
    aliases: &AccountAliases,
    account: &(Harness, String),
) -> Option<&'a Subscription> {
    subscriptions
        .iter()
        .enumerate()
        .filter(|(_, sub)| {
            subscription_account(sub)
                .and_then(|(h, key)| aliases.identity(h, key))
                .as_ref()
                == Some(account)
        })
        .max_by_key(|(index, sub)| {
            (
                crate::settings::billing_rank(sub),
                std::cmp::Reverse(*index),
            )
        })
        .map(|(_, sub)| sub)
}

pub(crate) fn scope_filter(ctx: &Ctx<'_>, peers: &Peers, id: &str) -> Result<Arc<Attribution>> {
    let aliases = AccountAliases::for_settings(ctx.store, ctx.settings)?;
    let subscriptions = &ctx.settings.subscriptions;
    let selected = subscriptions.iter().find(|sub| sub.id == id);
    let identity = |sub: &Subscription| {
        subscription_account(sub).and_then(|(h, key)| aliases.identity(h, key))
    };
    let canonical = selected.and_then(identity).or_else(|| {
        let (prefix, key) = id.split_once(':')?;
        let harness = Harness::parse(prefix);
        (harness.as_str() == prefix)
            .then(|| aliases.identity(harness, key))
            .flatten()
    });
    let normalized = || {
        subscriptions.iter().find(|sub| {
            subscription_account(sub).is_some_and(|(harness, key)| {
                let (prefix, requested) = id.split_once(':').unwrap_or_default();
                prefix == harness.as_str() && requested == aliases.resolved_key(harness, key)
            })
        })
    };
    let matched = canonical
        .as_ref()
        .and_then(|account| covering_subscription(subscriptions, &aliases, account))
        .or(selected)
        .or_else(normalized);
    let logins = ctx.store.usage_account_logins()?;
    let routes = RouteAccounts::load(ctx.store)?;
    if let Some(sub) = matched {
        return Ok(attribution(ctx, sub, true, &aliases, &logins, &routes));
    }
    if id.contains(':') && peers.all().next().is_some() {
        let history = ctx.store.plan_history()?;
        for account in payback_accounts(ctx, peers, &history, &logins, &aliases)? {
            if account.subscription.id == id {
                return Ok(attribution(
                    ctx,
                    &account.subscription,
                    account.configured,
                    &aliases,
                    &logins,
                    &routes,
                ));
            }
        }
    }
    Ok(Arc::default())
}

fn attribution(
    ctx: &Ctx<'_>,
    sub: &Subscription,
    configured: bool,
    aliases: &AccountAliases,
    logins: &[AccountLogin],
    routes: &RouteAccounts,
) -> Arc<Attribution> {
    let mut normalized = sub.clone();
    if let Some((harness, key)) = subscription_account(sub) {
        normalized.id = plan_id(harness, aliases.resolved_key(harness, key));
    }
    Attribution::for_subscription(
        &normalized,
        configured,
        &ctx.settings.subscriptions,
        aliases,
        logins,
        routes,
    )
}

fn credited_usage(ctx: &Ctx<'_>, peers: &Peers, range: TimeRange) -> Result<Acc> {
    let calendar = Calendar::current();
    let mut buckets = BTreeMap::new();
    if let Some(filter) = peers.attribution.as_deref().filter(|_| peers.local) {
        buckets = attributed_buckets(ctx.store, &calendar, range, UsageFilter::default(), filter)?;
    }
    peers.add_buckets(ctx, &calendar, range, None, &mut buckets, false)?;
    let mut models = BTreeMap::<_, Summary<'_>>::new();
    for (key, bucket) in &buckets {
        models
            .entry((
                key.harness,
                tokencup_model::ServiceTier::identity(&key.model),
            ))
            .or_default()
            .add(key.harness, bucket);
    }
    let mut acc = Acc::default();
    for ((harness, model), summary) in models {
        let totals = summary.totals;
        acc.cost += totals.cost;
        acc.tokens.add(&totals.tokens);
        acc.requests += totals.requests;
        acc.by_model
            .push(summary.breakdown(&model, model.to_string(), Some(harness)));
    }
    Ok(acc)
}

struct PlanCost {
    price: f64,
    plan: Option<String>,
    changed_ms: Option<i64>,
}

/// Split the price at each observed transition. Billing history uses local
/// whole days, matching the usage rollups. Exact range queries use epoch ms.
fn cost_for_range(
    fallback_usd: f64,
    points: &[PlanPoint],
    range: TimeRange,
    denominator_ms: f64,
    now_ms: i64,
    calendar: Option<&Cal>,
) -> Result<PlanCost> {
    let mut cost = PlanCost {
        price: 0.0,
        plan: None,
        changed_ms: None,
    };
    let mut monthly = fallback_usd;
    let mut start = range.from_ms;
    for point in points {
        if point.at_ms > now_ms || point.at_ms >= range.to_ms {
            break;
        }
        if point.from_plan.as_deref() == Some(point.to_plan.as_str()) {
            continue;
        }
        let at = match (point.from_plan.is_some(), calendar) {
            // The first reading establishes a baseline for the containing
            // cycle. Earlier cycles still use the configured fallback.
            (false, _) => range.from_ms,
            (true, Some(cal)) => cal.start_ms(cal.date(point.at_ms)?),
            (true, None) => point.at_ms,
        };
        let boundary = at.max(start);
        cost.price += monthly * (boundary - start) as f64 / denominator_ms;
        start = boundary;
        monthly = plan_price(&point.vendor, &point.to_plan).unwrap_or(fallback_usd);
        cost.plan = Some(point.to_plan.clone());
        if point.at_ms >= range.from_ms && point.from_plan.is_some() {
            cost.changed_ms = Some(point.at_ms);
        }
    }
    cost.price += monthly * (range.to_ms - start) as f64 / denominator_ms;
    Ok(cost)
}

/// `get_subscription_roi(range)`: covered usage in an arbitrary range, with the
/// price prorated by days.
pub fn subscription_roi(ctx: &Ctx<'_>, range: TimeRange) -> Result<Vec<SubscriptionRoi>> {
    subscription_roi_scoped(ctx, range, None)
}

pub fn subscription_roi_scoped(
    ctx: &Ctx<'_>,
    range: TimeRange,
    scope: Option<&DeviceScope>,
) -> Result<Vec<SubscriptionRoi>> {
    if range.from_ms >= range.to_ms {
        return Ok(Vec::new());
    }
    ctx.store.read_snapshot(|| roi_snapshot(ctx, range, scope))
}

fn roi_snapshot(
    ctx: &Ctx<'_>,
    range: TimeRange,
    scope: Option<&DeviceScope>,
) -> Result<Vec<SubscriptionRoi>> {
    let history = ctx.store.plan_history()?;
    let mut peers = Peers::load_devices(ctx, scope)?;
    let logins = ctx.store.usage_account_logins()?;
    let routes = RouteAccounts::load(ctx.store)?;
    let aliases = AccountAliases::for_settings(ctx.store, ctx.settings)?;
    let accounts = payback_accounts(ctx, &peers, &history, &logins, &aliases)?;
    let mut out = Vec::with_capacity(accounts.len());
    for account in accounts {
        peers.attribution = Some(attribution(
            ctx,
            &account.subscription,
            account.configured,
            &aliases,
            &logins,
            &routes,
        ));
        let acc = credited_usage(ctx, &peers, range)?;
        let cost = cost_for_range(
            account.fallback_usd,
            &account.timeline,
            range,
            AVG_MONTH_DAYS * DAY as f64,
            ctx.now_ms,
            None,
        )?;
        out.push(SubscriptionRoi {
            subscription: account.subscription,
            range,
            in_progress: range.to_ms > ctx.now_ms,
            api_equivalent_usd: acc.cost,
            price_usd: cost.price,
            multiple: ratio(acc.cost, cost.price),
            projected_api_equivalent_usd: None,
            by_model: by_model(&acc),
            tokens: acc.tokens,
            requests: acc.requests,
            plan: cost.plan,
            plan_changed_ms: cost.changed_ms,
        });
    }
    Ok(out)
}

/// `get_subscription_history(cycles)`: one entry per subscription per billing
/// cycle, newest first. The running cycle is `in_progress` and carries a
/// projection at the pace so far; the full monthly price is charged per cycle.
pub fn subscription_history(ctx: &Ctx<'_>, cycles: u32) -> Result<Vec<SubscriptionRoi>> {
    subscription_history_scoped(ctx, cycles, None)
}

pub fn subscription_history_scoped(
    ctx: &Ctx<'_>,
    cycles: u32,
    scope: Option<&DeviceScope>,
) -> Result<Vec<SubscriptionRoi>> {
    if cycles == 0 {
        return Ok(Vec::new());
    }
    ctx.store
        .read_snapshot(|| history_snapshot(ctx, cycles, scope))
}

fn history_snapshot(
    ctx: &Ctx<'_>,
    cycles: u32,
    scope: Option<&DeviceScope>,
) -> Result<Vec<SubscriptionRoi>> {
    let cal = Cal::current();
    let today = cal.date(ctx.now_ms)?;
    let mut peers = Peers::load_devices(ctx, scope)?;
    let history = ctx.store.plan_history()?;
    let logins = ctx.store.usage_account_logins()?;
    let routes = RouteAccounts::load(ctx.store)?;
    let aliases = AccountAliases::for_settings(ctx.store, ctx.settings)?;
    let accounts = payback_accounts(ctx, &peers, &history, &logins, &aliases)?;
    let mut out = Vec::new();
    for account in accounts {
        let sub = &account.subscription;
        peers.attribution = Some(attribution(
            ctx,
            sub,
            account.configured,
            &aliases,
            &logins,
            &routes,
        ));
        let since = sub.since_ms.map(|ms| cal.date(ms)).transpose()?;
        let timeline = &account.timeline;
        let resets = if sub.billing_source == Some(BillingSource::Detected) {
            renewal_resets(&cal, timeline, ctx.now_ms)?
        } else {
            Vec::new()
        };
        let initial_day = if resets.is_empty() {
            billing_day(sub)
        } else {
            since.map_or(billing_day(sub), |date| date.day().min(28))
        };
        let mut date = today;
        for _ in 0..cycles.min(120) {
            let used_resets = resets.partition_point(|reset| *reset <= date);
            let day = resets[..used_resets]
                .last()
                .map_or(initial_day, |reset| reset.day());
            let start = cycle_start(date, day);
            let nominal_end = next_cycle(start);
            let end = resets
                .get(used_resets)
                .map_or(nominal_end, |reset| nominal_end.min(*reset));
            if since.is_some_and(|s| end <= s) {
                break;
            }
            let from_ms = cal.start_ms(start);
            let to_ms = cal.start_ms(end);
            let range = TimeRange { from_ms, to_ms };
            let in_progress = to_ms > ctx.now_ms;
            let acc = credited_usage(ctx, &peers, range)?;
            let cost = cost_for_range(
                account.fallback_usd,
                timeline,
                range,
                (cal.start_ms(nominal_end) - from_ms) as f64,
                ctx.now_ms,
                Some(&cal),
            )?;
            let projected = if in_progress {
                let elapsed = (ctx.now_ms - from_ms).max(DAY) as f64;
                Some(acc.cost * (to_ms - from_ms) as f64 / elapsed)
            } else {
                None
            };
            out.push(SubscriptionRoi {
                subscription: sub.clone(),
                range,
                in_progress,
                api_equivalent_usd: acc.cost,
                price_usd: cost.price,
                multiple: ratio(acc.cost, cost.price),
                projected_api_equivalent_usd: projected,
                by_model: by_model(&acc),
                tokens: acc.tokens,
                requests: acc.requests,
                plan: cost.plan,
                plan_changed_ms: cost.changed_ms,
            });
            let Some(previous) = start.pred_opt() else {
                break;
            };
            date = previous;
        }
    }
    Ok(out)
}

/// Public list prices (USD / month) for plan names seen in quota data. Only
/// well-known tiers; anything else is suggested at 0 for the user to fill in.
pub(crate) fn plan_price(vendor: &str, plan: &str) -> Option<f64> {
    if vendor == "google" {
        if let Some((_, price)) = google_plan(plan) {
            return Some(price);
        }
    }
    tokencup_store::plans::plan_price(vendor, plan)
}

fn google_plan(plan: &str) -> Option<(&'static str, f64)> {
    let plan = plan.to_ascii_lowercase();
    match plan.as_str() {
        "g1-pro-tier" | "google ai pro" => Some(("Google AI Pro", 19.99)),
        "free-tier" | "standard-tier" | "google ai free" => Some(("Google AI（无付费订阅）", 0.0)),
        plan if plan.contains("ultra") && plan.ends_with("-tier") => {
            Some(("Google AI Ultra", 249.99))
        }
        "google ai ultra" => Some(("Google AI Ultra", 249.99)),
        _ => None,
    }
}

pub(crate) fn plan_label(harness: Harness, plan: &str) -> String {
    if default_vendor(harness) == "google" {
        return google_plan(plan).map_or_else(|| plan.into(), |(label, _)| label.into());
    }
    format!("{} {plan}", harness.display_name())
}

pub(crate) fn official_quota_account(quota: &QuotaSnapshot) -> bool {
    quota.provider_id.is_none()
        && quota.harness != Harness::Unknown
        && crate::subscriptions::vendor(quota) == default_vendor(quota.harness)
        && quota.account_key != "default"
        && !quota.account_key.trim().is_empty()
}

pub(crate) fn auto_subscription(
    harness: Harness,
    id: String,
    plan: Option<&str>,
    dates: Option<crate::settings::PlanDates>,
) -> Subscription {
    let mut sub = suggestion(harness, plan.unwrap_or_default(), id, dates);
    if plan.is_none() {
        let name = match harness {
            Harness::Gemini => "Gemini",
            _ => harness.display_name(),
        };
        sub.label = format!("{name} 订阅");
    }
    sub.billing_source = Some(BillingSource::Detected);
    sub
}

/// Model families a plan of this harness usually pays for.
pub(crate) fn default_prefixes(harness: Harness) -> Vec<String> {
    let v: &[&str] = match harness {
        Harness::Claude => &["claude-"],
        Harness::Codex => &["gpt-", "codex-", "o1", "o3", "o4"],
        Harness::Gemini => &["gemini-"],
        Harness::Kimi => &["kimi-", "k2", "k3"],
        Harness::Grokbuild => &["grok-"],
        Harness::Dsh => &["deepseek-"],
        _ => &[],
    };
    v.iter().map(|s| (*s).to_owned()).collect()
}

pub(crate) fn plan_id(harness: Harness, account_key: &str) -> String {
    format!("{}:{account_key}", harness.as_str())
}

pub(crate) fn suggestion(
    harness: Harness,
    plan: &str,
    id: String,
    dates: Option<crate::settings::PlanDates>,
) -> Subscription {
    let mut sub = Subscription {
        id,
        harnesses: vec![harness],
        model_prefixes: default_prefixes(harness),
        label: plan_label(harness, plan),
        monthly_usd: plan_price(default_vendor(harness), plan).unwrap_or_default(),
        billing_day: 1,
        since_ms: None,
        billing_source: None,
    };
    if let Some(dates) = dates {
        dates.apply(&mut sub);
    }
    sub
}

/// `get_detected_plans()`: plans reported by quota providers, as pre-filled
/// subscriptions for the user to confirm.
pub fn detected_plans(ctx: &Ctx<'_>) -> Result<Vec<DetectedPlan>> {
    ctx.store.read_snapshot(|| {
        let dates = crate::settings::plan_dates(ctx.store)?;
        let peers = Peers::load(ctx, None)?;
        let history = ctx.store.plan_history()?;
        let aliases = crate::settings::AccountAliases::for_settings(ctx.store, ctx.settings)?;
        let mut points = BTreeMap::<_, Vec<_>>::new();
        for ((harness, key), history) in peer_plans(&peers, ctx.now_ms) {
            if let Some(account) = aliases.identity(harness, &key) {
                points.entry(account).or_default().extend(history);
            }
        }
        let mut candidates = BTreeMap::new();
        for (harness, key, history) in history.keyed_accounts() {
            if let Some(account) = aliases.identity(harness, key) {
                points
                    .entry(account.clone())
                    .or_default()
                    .extend(history.iter().cloned());
                candidates.entry(account).or_insert((
                    (false, i64::MIN),
                    harness,
                    key.into(),
                    None,
                    false,
                ));
            }
        }
        for snap in crate::quota::latest_snapshots(ctx)? {
            if snap.account_key == "default" || snap.account_key.trim().is_empty() {
                continue;
            }
            let Some(account) = aliases.identity(snap.harness, &snap.account_key) else {
                continue;
            };
            if let Some(plan) = PlanObservation::from_snapshot(&snap) {
                points.entry(account.clone()).or_default().push(PlanPoint {
                    vendor: plan.vendor,
                    from_plan: None,
                    to_plan: plan.plan,
                    at_ms: plan.at_ms,
                    source: plan.source,
                });
            }
            let rank = (official_quota_account(&snap), snap.fetched_ms);
            let candidate = candidates.entry(account).or_insert_with(|| {
                (
                    (false, i64::MIN),
                    snap.harness,
                    snap.account_key.clone(),
                    None,
                    false,
                )
            });
            if rank >= candidate.0 {
                *candidate = (
                    rank,
                    snap.harness,
                    snap.account_key,
                    snap.account_label,
                    snap.provider_id.is_some(),
                );
            }
        }
        let mut out = Vec::new();
        for (canonical, points) in points {
            let (_, harness, local_key, label, provider) =
                candidates.remove(&canonical).unwrap_or_else(|| {
                    (
                        (false, i64::MIN),
                        canonical.0,
                        canonical.1.clone(),
                        None,
                        false,
                    )
                });
            let local_key = aliases.resolved_key(harness, &local_key);
            let timeline =
                merged_timeline(history.for_account(harness, local_key), &points, ctx.now_ms);
            let Some(point) = timeline.last() else {
                continue;
            };
            let id = plan_id(harness, local_key);
            if aliases.dismissed(ctx.settings, harness, local_key) {
                continue;
            }
            let dates = (!provider)
                .then(|| dates.accounts.get(&id).copied())
                .flatten();
            let already_configured = ctx
                .settings
                .subscriptions
                .iter()
                .any(|sub| aliases.covers(sub, &canonical));
            let mut suggestion = suggestion(harness, &point.to_plan, id, dates);
            suggestion.monthly_usd = plan_price(&point.vendor, &point.to_plan).unwrap_or_default();
            out.push(DetectedPlan {
                harness,
                suggestion,
                plan: point.to_plan.clone(),
                account_label: label,
                already_configured,
            });
        }
        Ok(out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn cycle_boundaries() {
        assert_eq!(cycle_start(d(2026, 12, 5), 10), d(2026, 11, 10));
        assert_eq!(cycle_start(d(2026, 12, 10), 10), d(2026, 12, 10));
        assert_eq!(cycle_start(d(2026, 1, 3), 28), d(2025, 12, 28));
        assert_eq!(next_cycle(d(2026, 1, 28)), d(2026, 2, 28));
    }

    #[test]
    fn claude_upgrade_inference_respects_observations_and_billing_day() -> Result<()> {
        let cal = Cal { offset_ms: 0 };
        let created = cal.start_ms(d(2026, 10, 31));
        let first_max = cal.start_ms(d(2026, 12, 5));
        let expected = cal.start_ms(d(2026, 11, 6));
        let mut sub = suggestion(Harness::Claude, "max_5x", "claude:fixture".into(), None);
        sub.since_ms = Some(created);
        for (billing_day, lower, higher, later_lower, infer) in [
            (6, "pro", "max_5x", None, true),
            (28, "pro", "max_5x", None, false),
            (6, "max_5x", "pro", None, false),
            (
                6,
                "pro",
                "max_5x",
                Some(cal.start_ms(d(2026, 11, 26))),
                false,
            ),
        ] {
            sub.billing_day = billing_day;
            let observed = [
                PlanPoint {
                    vendor: "anthropic".into(),
                    from_plan: None,
                    to_plan: lower.into(),
                    at_ms: created,
                    source: PlanSource::Login,
                },
                PlanPoint {
                    vendor: "anthropic".into(),
                    from_plan: Some(lower.into()),
                    to_plan: higher.into(),
                    at_ms: first_max,
                    source: PlanSource::QuotaApi,
                },
            ];
            let mut timeline = observed.to_vec();
            infer_claude_upgrade(&cal, &sub, &mut timeline, &observed, &[], |_, _| {
                Ok(later_lower.map(|at_ms| (at_ms, lower.into())))
            })?;
            if infer {
                assert_eq!(timeline[1].at_ms, expected);
                assert_eq!(timeline[1].source, PlanSource::Inferred);
                assert_eq!(timeline[1].to_plan, higher);
                assert_eq!(timeline[2].at_ms, first_max);
                assert_eq!(timeline[2].source, PlanSource::QuotaApi);
            } else {
                assert_eq!(timeline, observed);
            }
        }
        Ok(())
    }

    #[test]
    fn prices_only_for_known_tiers() {
        assert_eq!(plan_price("anthropic", "max_20x"), Some(200.0));
        assert_eq!(plan_price("openai", "prolite"), Some(100.0));
        assert_eq!(plan_price("openai", "future"), None);
        assert_eq!(plan_price("google", "g1-pro-tier"), Some(19.99));
        assert_eq!(plan_price("google", "g1-ultra-tier"), Some(249.99));
        assert_eq!(plan_price("google", "standard-tier"), Some(0.0));
        assert_eq!(plan_price("google", "free-tier"), Some(0.0));
        assert_eq!(plan_price("google", "future-tier"), None);
    }

    #[test]
    fn prorates_multiple_plan_segments_and_reports_the_latest_change() {
        use tokencup_store::plans::{PlanObservation, PlanSource};
        let mut store = tokencup_store::Store::open_in_memory().unwrap();
        let cal = Cal::current();
        let first = cal.start_ms(d(2024, 4, 1));
        let transition = cal.start_ms(d(2024, 4, 11)) + DAY / 2;
        let last = cal.start_ms(d(2024, 4, 21));
        let end = cal.start_ms(d(2024, 5, 1));
        let harness = Harness::Codex;
        let account = "fixture";
        store
            .record_plans(
                &[
                    ("plus", first + 2 * DAY),
                    ("pro", transition),
                    ("unpriced", last),
                ]
                .map(|(plan, at_ms)| PlanObservation {
                    harness,
                    account_key: account.into(),
                    vendor: "openai".into(),
                    plan: plan.into(),
                    at_ms,
                    source: PlanSource::Rollout,
                }),
            )
            .unwrap();
        let mut prefs = crate::settings::defaults();
        let mut sub = suggestion(harness, "unpriced", plan_id(harness, account), None);
        sub.billing_source = Some(BillingSource::Detected);
        sub.monthly_usd = 50.0;
        prefs.subscriptions.push(sub);
        let ctx = Ctx {
            store: &store,
            settings: &prefs,
            now_ms: end - DAY,
        };
        let rows = subscription_history(&ctx, 2).unwrap();
        assert!((rows[0].price_usd - 90.0).abs() < 1e-9);
        assert_eq!(rows[0].plan.as_deref(), Some("unpriced"));
        assert_eq!(rows[0].plan_changed_ms, Some(last));
        assert_eq!(rows[1].plan_changed_ms, None);
        let roi = subscription_roi(
            &ctx,
            TimeRange {
                from_ms: first,
                to_ms: last,
            },
        )
        .unwrap();
        assert_eq!(roi[0].plan.as_deref(), Some("pro"));
        assert_eq!(roi[0].plan_changed_ms, Some(transition));
        assert!((roi[0].price_usd - (10.5 * 20.0 + 9.5 * 200.0) / AVG_MONTH_DAYS).abs() < 1e-9);
    }

    #[test]
    fn claude_renewal_reset_preserves_the_prior_cycle_start() {
        use tokencup_store::plans::{PlanObservation, PlanSource};
        let mut store = tokencup_store::Store::open_in_memory().unwrap();
        let cal = Cal::current();
        let first = cal.start_ms(d(2024, 4, 1));
        let upgrade = cal.start_ms(d(2024, 4, 7));
        let harness = Harness::Claude;
        let account = "fixture";
        store
            .record_plans(&[("pro", first), ("max_5x", upgrade)].map(|(plan, at_ms)| {
                PlanObservation {
                    harness,
                    account_key: account.into(),
                    vendor: "anthropic".into(),
                    plan: plan.into(),
                    at_ms,
                    source: PlanSource::Login,
                }
            }))
            .unwrap();
        let mut prefs = crate::settings::defaults();
        let mut sub = suggestion(harness, "max_5x", plan_id(harness, account), None);
        sub.billing_source = Some(BillingSource::Detected);
        sub.billing_day = 7;
        sub.since_ms = Some(first);
        prefs.subscriptions.push(sub);
        let ctx = Ctx {
            store: &store,
            settings: &prefs,
            now_ms: upgrade + DAY,
        };
        let rows = subscription_history(&ctx, 12).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].range.from_ms, upgrade);
        assert_eq!(rows[0].plan_changed_ms, Some(upgrade));
        assert_eq!(rows[0].price_usd, 100.0);
        assert_eq!(
            rows[1].range,
            TimeRange {
                from_ms: first,
                to_ms: upgrade
            }
        );
        assert_eq!(rows[1].plan.as_deref(), Some("pro"));
        assert_eq!(rows[1].price_usd, 4.0);
    }
}
