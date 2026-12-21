use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use tokencup_model::{
    DeviceScope, QuotaRateStatus, QuotaShare, QuotaShareGroup, QuotaSharePool, QuotaShareRow,
    QuotaShares, QuotaWindowKind, Subscription, TimeRange,
};
use tokencup_store::quota_share::{kind_name, ClosedWindow, ShareRevision};
use tokencup_store::{Store, StoreResult, SubscriptionRoute};

use super::{
    known_plan, learning, AttributionInputs, PlanFit, PlanFits, PlanSpan, Pool, PreviousRates, HOUR,
};
use crate::peers::Peers;
use crate::subscription::{covering_subscription, subscription_account};
use crate::Ctx;

/// All share consumers must see the same generation inside their read snapshot.
pub(super) struct Published {
    pub(super) pools: Vec<Pool>,
    pub(super) fits: PlanFits,
    closed: Option<BTreeMap<String, Vec<ClosedWindow>>>,
}

impl Published {
    pub(super) fn load(store: &Store) -> StoreResult<Self> {
        if let Some(previous) = store.previous_quota_rates::<PreviousRates>()? {
            if previous.snapshot_edits == store.quota_rate_revision()?.snapshot_edits
                && store
                    .kv_get::<super::Cursor>(super::CURSOR)?
                    .is_some_and(|c| c.holding_previous)
            {
                return Ok(Self {
                    pools: previous.pools,
                    fits: PlanFits::from_rows(previous.fits),
                    closed: Some(previous.closed),
                });
            }
        }
        Ok(Self {
            pools: store.quota_rate_pools()?,
            fits: PlanFits::load(store)?,
            closed: None,
        })
    }
}

#[derive(PartialEq, Eq)]
struct Query {
    range: TimeRange,
    group: QuotaShareGroup,
    kind: QuotaWindowKind,
    scope: DeviceScope,
}

struct Entry {
    query: Query,
    revision: ShareRevision,
    expires: i64,
    inputs: Option<TimeRange>,
    subscriptions: Vec<Subscription>,
    response: Arc<QuotaShares>,
}

#[derive(Default)]
pub struct Cache(Mutex<VecDeque<Arc<Entry>>>);

impl Cache {
    pub fn invalidate(&self) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }

    pub fn read(
        &self,
        ctx: &Ctx<'_>,
        range: TimeRange,
        group: QuotaShareGroup,
        window: Option<QuotaWindowKind>,
        scope: Option<&DeviceScope>,
    ) -> StoreResult<Arc<QuotaShares>> {
        let query = Query {
            range,
            group,
            kind: window.unwrap_or(QuotaWindowKind::Weekly),
            scope: scope.cloned().unwrap_or_default(),
        };
        ctx.store.read_snapshot(|| {
            let revision = ctx.store.quota_rate_revision()?;
            let old = self
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .iter()
                .find(|entry| entry.query == query)
                .cloned();
            let (response, expires, inputs) = match old.as_ref().filter(|entry| {
                ctx.now_ms < entry.expires && entry.subscriptions == ctx.settings.subscriptions
            }) {
                Some(entry) if entry.revision == revision => {
                    return Ok(Arc::clone(&entry.response))
                }
                Some(entry)
                    if revision.differs_only_in_usage(&entry.revision)
                        && !usage_changed(ctx.store, entry.revision.usage, entry.inputs)? =>
                {
                    (Arc::clone(&entry.response), entry.expires, entry.inputs)
                }
                _ => {
                    let (response, expires, inputs) = read(ctx, &query)?;
                    (Arc::new(response), expires, inputs)
                }
            };
            let mut cache = self.0.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(index) = cache.iter().position(|entry| entry.query == query) {
                if old
                    .as_ref()
                    .is_none_or(|old| !Arc::ptr_eq(old, &cache[index]))
                {
                    return Ok(response);
                }
                cache.remove(index);
            }
            cache.push_front(Arc::new(Entry {
                query,
                revision,
                expires,
                inputs,
                subscriptions: ctx.settings.subscriptions.clone(),
                response: Arc::clone(&response),
            }));
            cache.truncate(24);
            Ok(response)
        })
    }
}

fn usage_changed(store: &Store, after: i64, inputs: Option<TimeRange>) -> StoreResult<bool> {
    let Some(range) = inputs else {
        return Ok(false);
    };
    Ok(store
        .quota_rate_dirty_hour(
            after,
            range.from_ms.div_euclid(HOUR).saturating_mul(HOUR),
            range
                .to_ms
                .saturating_sub(1)
                .div_euclid(HOUR)
                .saturating_mul(HOUR),
        )?
        .is_some())
}

fn read(ctx: &Ctx<'_>, query: &Query) -> StoreResult<(QuotaShares, i64, Option<TimeRange>)> {
    let mut result = QuotaShares {
        recalculating: None,
        pools: Vec::new(),
        rows: Vec::new(),
    };
    let mut expires = i64::MAX;
    let mut usage_range: Option<TimeRange> = None;
    let mut include = |range: TimeRange| {
        usage_range = Some(usage_range.map_or(range, |old| TimeRange {
            from_ms: old.from_ms.min(range.from_ms),
            to_ms: old.to_ms.max(range.to_ms),
        }));
    };
    let mut rows = BTreeMap::<String, Vec<QuotaShare>>::new();
    if query.range.from_ms >= query.range.to_ms {
        return Ok((result, expires, None));
    }
    let Published {
        pools,
        fits,
        closed: previous,
    } = Published::load(ctx.store)?;
    result.recalculating = previous.is_some().then_some(true);
    if pools.is_empty() {
        return Ok((result, expires, None));
    }
    let inputs = AttributionInputs::load(ctx)?;
    let requested = query.scope.subscription.as_deref().and_then(|id| {
        inputs.settings.iter().find(|sub| sub.id == id).or_else(|| {
            let (harness, key) = id.split_once(':')?;
            let account = inputs
                .data
                .aliases
                .identity(tokencup_model::Harness::parse(harness), key)?;
            covering_subscription(inputs.settings, &inputs.data.aliases, &account)
        })
    });
    if query.scope.subscription.is_some() && requested.is_none() {
        return Ok((result, expires, None));
    }
    let mut scope = query.scope.clone();
    if let Some(project) = scope.project_id.as_mut() {
        if let Some(canonical) = ctx.store.canonical_project_id(project)? {
            *project = canonical;
        }
    }
    let peers = Peers::load_devices(ctx, Some(&scope))?;
    let all_devices = (!scope.devices.is_empty())
        .then(|| Peers::load_devices(ctx, None))
        .transpose()?;
    for pool in pools {
        if !matches_kind(&pool.kind, &query.kind)
            || requested.is_some_and(|sub| sub.id != pool.subscription)
        {
            continue;
        }
        let Some(sub) = inputs
            .settings
            .iter()
            .find(|sub| sub.id == pool.subscription)
        else {
            continue;
        };
        let open = pool.open_range(ctx.now_ms);
        let mut closed = match &previous {
            Some(all) => all
                .get(&pool.id)
                .into_iter()
                .flatten()
                .filter(|w| {
                    w.range.to_ms > query.range.from_ms && w.range.from_ms < query.range.to_ms
                })
                .copied()
                .collect(),
            None => ctx.store.quota_rate_closed_windows(&pool.id, query.range)?,
        };
        if let Some(window) = pool.expired_window(ctx.now_ms).filter(|window| {
            window.range.to_ms > query.range.from_ms && window.range.from_ms < query.range.to_ms
        }) {
            closed.push(window);
        }
        let early = if query.range.from_ms < pool.tracked_from
            || open.is_some_and(|range| range.from_ms < pool.tracked_from)
            || closed
                .iter()
                .any(|window| window.range.from_ms < pool.tracked_from)
        {
            early_plans(&inputs, sub, &pool)?
        } else {
            Vec::new()
        };
        let attribution = inputs.attribution(sub);
        let calculation = Calculation {
            store: ctx.store,
            pool: &pool,
            peers: &peers,
            attribution: &attribution,
        };
        let all_devices = Calculation {
            peers: all_devices.as_ref().unwrap_or(&peers),
            ..calculation
        };
        let mut excluded = Vec::new();
        for window in closed {
            include(window.range);
            let (estimate, limit) = all_devices.closed_window_bound(&fits, &early, window)?;
            if estimate > limit + 1e-9 {
                eprintln!(
                    "quota share excluded closed window harness={} kind={} end_ms={} estimate={estimate:.3} observed={:.3} limit={limit:.3}",
                    pool.harness.as_str(),
                    kind_name(&pool.kind),
                    window.range.to_ms,
                    window.used
                );
                excluded.push(window.range);
            }
        }
        excluded.sort_unstable_by_key(|range| range.from_ms);
        let mut parts = BTreeMap::<String, (f64, bool)>::new();
        let mut rate = None;
        let mut selected_cost = Costs::default();
        for (fit, range) in fit_ranges(&fits, &pool, &early, query.range) {
            // Expose the latest relevant ready rate if a newer plan is still learning.
            if rate.is_none_or(|old: &PlanFit| old.rate.status == QuotaRateStatus::Learning)
                || fit.rate.status == QuotaRateStatus::Ready
            {
                rate = Some(fit);
            }
            if fit.rate.status != QuotaRateStatus::Ready {
                continue;
            }
            include(range);
            for (range, extrapolated) in split_at(range, pool.tracked_from) {
                for range in included_ranges(range, &excluded) {
                    calculation.add(
                        fit,
                        range,
                        query.group,
                        Some(&scope),
                        |key, percent, cost, unknown| {
                            selected_cost.add(cost, unknown);
                            let part = parts.entry(key.to_owned()).or_default();
                            part.0 += percent;
                            part.1 |= extrapolated;
                        },
                    )?;
                }
            }
        }
        for (key, (percent, extrapolated)) in parts {
            if percent > 0.0 {
                rows.entry(key).or_default().push(QuotaShare {
                    pool_id: pool.id.clone(),
                    percent,
                    extrapolated,
                });
            }
        }
        let mut estimate_percent_now = None;
        let mut open_cost = Costs::default();
        if let Some(range) = open {
            if fits
                .get(&pool, pool.plan())
                .is_some_and(|fit| fit.rate.status == QuotaRateStatus::Ready)
            {
                include(range);
                let mut estimate = 0.0;
                for (fit, range) in fit_ranges(&fits, &pool, &early, range) {
                    all_devices.add(
                        fit,
                        range,
                        QuotaShareGroup::Total,
                        None,
                        |_, percent, cost, unknown| {
                            estimate += percent;
                            open_cost.add(cost, unknown);
                        },
                    )?;
                }
                estimate_percent_now = Some(estimate);
            }
        }
        if let Some(reset) = pool.reading.reset_ms.filter(|reset| *reset > ctx.now_ms) {
            expires = expires.min(reset);
        }
        let mut rate = rate
            .or_else(|| fits.get(&pool, pool.plan()))
            .map_or_else(learning, |fit| {
                let mut rate = fit.rate.clone();
                rate.uncertainty = fit.uncertainty(&pool).map(|error| {
                    error + selected_cost.unknown_share().max(open_cost.unknown_share())
                });
                rate
            });
        rate.tracked_from_ms = Some(pool.tracked_from);
        result.pools.push(QuotaSharePool {
            id: pool.id,
            subscription_id: pool.subscription,
            label: pool.scope.as_ref().map_or_else(
                || sub.label.clone(),
                |scope| format!("{} · {scope}", sub.label),
            ),
            harness: pool.harness,
            window_kind: pool.kind,
            scope: pool.scope,
            used_percent_now: pool.reading.last_used,
            estimate_percent_now,
            rate,
        });
    }
    result.rows = rows
        .into_iter()
        .map(|(key, mut shares)| {
            shares.sort_by(|a, b| {
                b.percent
                    .total_cmp(&a.percent)
                    .then(a.pool_id.cmp(&b.pool_id))
            });
            QuotaShareRow { key, shares }
        })
        .collect();
    Ok((result, expires, usage_range))
}

fn matches_kind(actual: &QuotaWindowKind, requested: &QuotaWindowKind) -> bool {
    actual == requested
        || (*requested == QuotaWindowKind::Weekly
            && matches!(
                actual,
                QuotaWindowKind::WeeklyOpus | QuotaWindowKind::WeeklySonnet
            ))
}

fn early_plans(
    inputs: &AttributionInputs<'_>,
    sub: &Subscription,
    pool: &Pool,
) -> StoreResult<Vec<PlanSpan>> {
    let Some(identity) = subscription_account(sub)
        .and_then(|(harness, key)| inputs.data.aliases.identity(harness, key))
    else {
        return Ok(Vec::new());
    };
    let history = inputs.store.plan_history()?;
    let mut points = Vec::new();
    for (harness, key) in inputs.data.aliases.members(&identity) {
        points.extend(
            history
                .for_account(harness, &key)
                .iter()
                .filter(|point| point.vendor == pool.vendor && point.at_ms < pool.tracked_from),
        );
    }
    points.sort_by_key(|point| (point.at_ms, point.source));
    let Some(first) = pool.plans.first() else {
        return Ok(Vec::new());
    };
    let mut early = vec![PlanSpan {
        from: i64::MIN,
        plan: first.plan.clone(),
    }];
    for point in points {
        if let Some(plan) = known_plan(&pool.vendor, &point.to_plan)
            .filter(|plan| early.last().is_none_or(|last| last.plan != *plan))
        {
            early.push(PlanSpan {
                from: point.at_ms,
                plan,
            });
        }
    }
    if early.len() == 1 {
        early.clear();
    }
    Ok(early)
}

fn fit_ranges<'a>(
    fits: &'a PlanFits,
    pool: &'a Pool,
    early: &'a [PlanSpan],
    range: TimeRange,
) -> impl Iterator<Item = (&'a PlanFit, TimeRange)> {
    let spans = early.iter().chain(&pool.plans);
    spans
        .clone()
        .zip(spans.skip(1).map(Some).chain(std::iter::once(None)))
        .enumerate()
        .filter_map(move |(index, (span, next))| {
            let from_ms = if index == 0 {
                range.from_ms
            } else {
                range.from_ms.max(span.from)
            };
            let to_ms = next.map_or(range.to_ms, |next| range.to_ms.min(next.from));
            (from_ms < to_ms).then_some(())?;
            Some((fits.get(pool, &span.plan)?, TimeRange { from_ms, to_ms }))
        })
}

pub(super) fn split_at(range: TimeRange, at: i64) -> impl Iterator<Item = (TimeRange, bool)> {
    [
        (
            TimeRange {
                from_ms: range.from_ms,
                to_ms: range.to_ms.min(at),
            },
            true,
        ),
        (
            TimeRange {
                from_ms: range.from_ms.max(at),
                to_ms: range.to_ms,
            },
            false,
        ),
    ]
    .into_iter()
    .filter(|(range, _)| range.from_ms < range.to_ms)
}

fn included_ranges(
    range: TimeRange,
    excluded: &[TimeRange],
) -> impl Iterator<Item = TimeRange> + '_ {
    let mut from_ms = range.from_ms;
    excluded
        .iter()
        .copied()
        .chain(std::iter::once(TimeRange {
            from_ms: range.to_ms,
            to_ms: range.to_ms,
        }))
        .filter_map(move |excluded| {
            let part = TimeRange {
                from_ms,
                to_ms: range.to_ms.min(excluded.from_ms),
            };
            from_ms = from_ms.max(excluded.to_ms);
            (part.from_ms < part.to_ms).then_some(part)
        })
}

struct Calculation<'a> {
    store: &'a Store,
    pool: &'a Pool,
    peers: &'a Peers,
    attribution: &'a crate::attribution::Attribution,
}

#[derive(Default)]
struct Costs {
    total: f64,
    unknown: f64,
}

impl Costs {
    fn add(&mut self, cost: f64, unknown: f64) {
        self.total += cost;
        self.unknown += unknown;
    }

    fn unknown_share(&self) -> f64 {
        if self.total > 0.0 {
            self.unknown / self.total
        } else {
            0.0
        }
    }
}

impl Calculation<'_> {
    fn closed_window_bound(
        &self,
        fits: &PlanFits,
        early: &[PlanSpan],
        window: ClosedWindow,
    ) -> StoreResult<(f64, f64)> {
        let (mut estimate, mut band): (f64, f64) = (0.0, 0.0);
        for (fit, range) in fit_ranges(fits, self.pool, early, window.range) {
            if let Some(uncertainty) = fit.uncertainty(self.pool) {
                self.add(
                    fit,
                    range,
                    QuotaShareGroup::Total,
                    None,
                    |_, percent, _, _| {
                        estimate += percent;
                        band += percent * uncertainty;
                    },
                )?;
            }
        }
        // Blend the relative uncertainty by each plan's contribution within the window.
        let limit = window.used * (1.0 + if estimate > 0.0 { band / estimate } else { 0.0 });
        Ok((estimate, limit))
    }

    /// Visits key, percent, cost and cost of unknown weight.
    fn add(
        &self,
        fit: &PlanFit,
        range: TimeRange,
        group: QuotaShareGroup,
        scope: Option<&DeviceScope>,
        mut visit: impl FnMut(&str, f64, f64, f64),
    ) -> StoreResult<()> {
        // An exception with an end date can apply to a part of the range.
        let until = fit.fast_at_standard_until.unwrap_or(i64::MIN);
        for (range, fast_at_standard) in split_at(range, until) {
            self.add_part(fit, range, fast_at_standard, group, scope, &mut visit)?;
        }
        Ok(())
    }

    fn add_part(
        &self,
        fit: &PlanFit,
        range: TimeRange,
        fast_at_standard: bool,
        group: QuotaShareGroup,
        scope: Option<&DeviceScope>,
        visit: &mut impl FnMut(&str, f64, f64, f64),
    ) -> StoreResult<()> {
        let Some(rate) = fit.rate.percent_per_usd else {
            return Ok(());
        };
        let by_model = scope.and_then(|scope| scope.model.as_deref());
        let by_project = scope.and_then(|scope| scope.project_id.as_deref());
        if self.peers.local {
            let filter = tokencup_store::UsageFilter {
                model: by_model,
                project_id: by_project,
                ..Default::default()
            };
            for (part, filter) in self.attribution.local_ranges(range, filter) {
                if matches!(
                    filter.subscription_route,
                    Some(SubscriptionRoute::Provider(_))
                ) {
                    continue;
                }
                self.store.quota_rate_costs(
                    part,
                    group,
                    filter,
                    fit.weights.uses_tokens(),
                    |key, model, cost, tokens| {
                        if self.pool.accepts(model) {
                            let identity = super::ServiceTier::identity(model);
                            let key = if group == QuotaShareGroup::Model {
                                &*identity
                            } else {
                                key
                            };
                            let (weighted, unknown) =
                                fit.weigh(model, cost, tokens, fast_at_standard);
                            visit(key, weighted * rate, cost, unknown);
                        }
                    },
                )?;
            }
        }
        for (device, peer) in self.peers.iter() {
            super::peer_costs::visit(self.peers, device, peer, self.attribution, range, |slice| {
                let project = slice.project.unwrap_or("__unknown__");
                let identity = super::ServiceTier::identity(slice.model);
                if by_model.is_some_and(|model| super::ServiceTier::identity(model) != identity)
                    || !self.pool.accepts(slice.model)
                    || by_project.is_some_and(|id| id != project)
                {
                    return;
                }
                let (weighted, unknown) = fit.weigh(
                    slice.model,
                    slice.pace,
                    slice.tokens_per_ms,
                    fast_at_standard,
                );
                let mut add = |key: &str, duration: i64| {
                    let duration = duration as f64;
                    visit(
                        key,
                        weighted * rate * duration,
                        slice.pace * duration,
                        unknown * duration,
                    );
                };
                let span = slice.range;
                if group == QuotaShareGroup::Hour {
                    let mut from = span.from_ms;
                    while from < span.to_ms {
                        let hour = from.div_euclid(HOUR).saturating_mul(HOUR);
                        let to = hour.saturating_add(HOUR).min(span.to_ms);
                        add(&hour.to_string(), to.saturating_sub(from));
                        from = to;
                    }
                } else {
                    let key = match group {
                        QuotaShareGroup::Total => String::new(),
                        QuotaShareGroup::Harness => slice.harness.as_str().into(),
                        QuotaShareGroup::Model => identity.into_owned(),
                        QuotaShareGroup::Project => project.into(),
                        QuotaShareGroup::Session => format!(
                            "{}:{}",
                            slice.harness.as_str(),
                            slice.session.unwrap_or("__unknown__")
                        ),
                        QuotaShareGroup::Day => slice.day.into(),
                        QuotaShareGroup::Hour => unreachable!(),
                    };
                    add(&key, span.to_ms.saturating_sub(span.from_ms));
                }
            });
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn closed_week_bounds(
    ctx: &Ctx<'_>,
    inputs: &AttributionInputs<'_>,
    peers: &Peers,
    sub: &Subscription,
    pool: &Pool,
    fits: &PlanFits,
    range: TimeRange,
) -> StoreResult<Vec<(ClosedWindow, f64, f64)>> {
    let mut closed = ctx.store.quota_rate_closed_windows(&pool.id, range)?;
    if let Some(window) = pool
        .expired_window(ctx.now_ms)
        .filter(|window| window.range.to_ms > range.from_ms && window.range.from_ms < range.to_ms)
    {
        closed.push(window);
    }
    let early = early_plans(inputs, sub, pool)?;
    let attribution = inputs.attribution(sub);
    let calculation = Calculation {
        store: ctx.store,
        pool,
        peers,
        attribution: &attribution,
    };
    closed
        .into_iter()
        .map(|window| {
            let (estimate, limit) = calculation.closed_window_bound(fits, &early, window)?;
            Ok((window, estimate, limit))
        })
        .collect()
}

/// Determine whether a committed change can affect a published share. Test
/// changed hours against the same account, route and model rules as reads.
pub fn visibility(ctx: &Ctx<'_>, previous: &ShareRevision) -> StoreResult<(ShareRevision, bool)> {
    ctx.store.read_snapshot(|| {
        let revision = ctx.store.quota_rate_revision()?;
        if revision.usage == previous.usage
            && revision.peers == previous.peers
            && revision.routes == previous.routes
            && revision.attribution == previous.attribution
        {
            return Ok((revision, false));
        }
        let Published { pools, fits, .. } = Published::load(ctx.store)?;
        if !fits.any_ready() {
            return Ok((revision, false));
        }
        if revision.peers != previous.peers
            || revision.routes != previous.routes
            || revision.attribution != previous.attribution
        {
            return Ok((revision, true));
        }
        let inputs = AttributionInputs::load(ctx)?;
        let mut filters = Vec::new();
        for pool in &pools {
            if let Some(sub) = inputs
                .settings
                .iter()
                .find(|sub| sub.id == pool.subscription)
            {
                let early = early_plans(&inputs, sub, pool)?;
                if early.iter().chain(&pool.plans).any(|span| {
                    fits.get(pool, &span.plan)
                        .is_some_and(|fit| fit.rate.status == QuotaRateStatus::Ready)
                }) {
                    filters.push((pool, early, inputs.attribution(sub)));
                }
            }
        }
        let affected =
            ctx.store
                .quota_rate_usage_changes(previous.usage, |hour, harness, model, route| {
                    let range = TimeRange {
                        from_ms: hour,
                        to_ms: hour.saturating_add(HOUR),
                    };
                    filters.iter().any(|(pool, early, attribution)| {
                        pool.accepts(model)
                            && fit_ranges(&fits, pool, early, range)
                                .filter(|(fit, _)| fit.rate.status == QuotaRateStatus::Ready)
                                .any(|(_, part)| {
                                    attribution.local_ranges(part, Default::default()).any(
                                        |(_, filter)| {
                                            filter.harness.is_none_or(|value| value == harness)
                                                && matches_model(filter.model_prefixes, model)
                                                && match filter.subscription_route {
                                                    None | Some(SubscriptionRoute::Login) => true,
                                                    Some(SubscriptionRoute::Legacy) => {
                                                        route == "unknown"
                                                    }
                                                    Some(SubscriptionRoute::Official) => {
                                                        route == "official"
                                                    }
                                                    Some(SubscriptionRoute::Provider(_)) => false,
                                                }
                                        },
                                    )
                                })
                    })
                })?;
        Ok((revision, affected))
    })
}

fn matches_model(prefixes: &[String], model: &str) -> bool {
    prefixes.is_empty()
        || prefixes.iter().any(|prefix| {
            model
                .as_bytes()
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix.as_bytes()))
        })
}
