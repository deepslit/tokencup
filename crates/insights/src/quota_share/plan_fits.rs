use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use tokencup_model::{Harness, QuotaRateStatus, ServiceTier, TokenCounts};
use tokencup_store::quota_share::{kind_name, ShareRevision};
use tokencup_store::{Store, StoreResult};

use super::{
    evidence, learn, official, update_evidence, weights, AttributionInputs, Bucket, BucketHistory,
    ObservationChanges, PlanFit, Pool, Units, Weights, FIT_VERSION, HOUR, RETAIN_EVIDENCE,
};
use crate::peers::Peers;
use crate::Ctx;

const VALIDATION_BUCKETS: usize = 28;

#[derive(Clone, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(super) enum PlanKey {
    #[serde(alias = "Known")]
    Shared {
        vendor: String,
        plan: String,
        kind: String,
        scope: Option<String>,
    },
    Account(String),
}

impl PlanKey {
    pub(super) fn new(pool: &Pool, plan: &str) -> Self {
        if plan.is_empty() && pool.separate_unknown {
            Self::Account(pool.id.clone())
        } else {
            Self::Shared {
                vendor: pool.vendor.clone(),
                plan: plan.into(),
                kind: kind_name(&pool.kind).into(),
                scope: pool.scope.clone(),
            }
        }
    }
}

#[derive(Default)]
pub(super) struct PlanFits(BTreeMap<PlanKey, PlanFit>, Option<i64>);

impl PlanFits {
    pub(super) fn load(store: &Store) -> StoreResult<Self> {
        let rows = store.quota_rate_plan_fits::<Vec<(PlanKey, PlanFit)>>()?;
        Ok(Self::from_rows(rows.unwrap_or_default()))
    }

    pub(super) fn from_rows(rows: Vec<(PlanKey, PlanFit)>) -> Self {
        let mut fits = Self(rows.into_iter().collect(), None);
        for (key, fit) in &mut fits.0 {
            if fit.version < super::SEPARATE_TIERS_VERSION {
                fit.weights.read_folded();
            }
            if let PlanKey::Shared { vendor, plan, .. } = key {
                fit.fast_at_standard_until = official::fast_at_standard_until(vendor, plan);
            }
        }
        fits
    }

    /// Keep earlier Codex fits in use until the requests behind them are marked.
    pub(super) fn hold_until(&mut self, at: i64) {
        self.1 = Some(at);
    }

    pub(super) fn upgrading(&self, pools: &BTreeMap<String, Pool>) -> bool {
        self.pending(pools).any(|(key, pool)| {
            pool.harness == Harness::Codex
                && self
                    .0
                    .get(&key)
                    .is_some_and(|fit| fit.version < FIT_VERSION)
        })
    }

    pub(super) fn get(&self, pool: &Pool, plan: &str) -> Option<&PlanFit> {
        self.0
            .get(&PlanKey::new(pool, plan))
            .filter(|fit| !fit.members_changed)
    }

    pub(super) fn any_ready(&self) -> bool {
        self.0
            .values()
            .any(|fit| !fit.members_changed && fit.rate.status == QuotaRateStatus::Ready)
    }

    pub(super) fn remove_departed(
        &mut self,
        store: &Store,
        pools: &mut BTreeMap<String, Pool>,
        changes: &mut ObservationChanges,
    ) -> StoreResult<bool> {
        let count = self.0.len();
        self.0.retain(|key, _| match key {
            PlanKey::Account(id) => pools
                .get(id)
                .is_some_and(|pool| pool.plan().is_empty() && pool.separate_unknown),
            PlanKey::Shared { .. } => true,
        });
        let mut invalidated = count != self.0.len();
        for key in &changes.departed_unknown {
            let Some(fit) = self.0.get_mut(key) else {
                continue;
            };
            if let Some(member) = pools
                .values_mut()
                .find(|pool| pool.plan().is_empty() && PlanKey::new(pool, "") == *key)
            {
                fit.members_changed = true;
                member.pending.insert(String::new());
                changes.pools.insert(member.id.clone());
            } else {
                self.0.remove(key);
            }
            invalidated = true;
        }
        if invalidated {
            self.save(store)?;
        }
        Ok(invalidated)
    }

    pub(super) fn forget_claude(
        &mut self,
        store: &Store,
        ids: &BTreeSet<String>,
    ) -> StoreResult<()> {
        self.0.retain(|key, _| match key {
            PlanKey::Account(id) => !ids.contains(id),
            PlanKey::Shared { vendor, .. } => vendor != "anthropic",
        });
        self.save(store)
    }

    fn save(&self, store: &Store) -> StoreResult<()> {
        store.save_quota_rate_plan_fits(&self.0.iter().collect::<Vec<_>>())
    }

    pub(super) fn next_fit(&self, pools: &BTreeMap<String, Pool>) -> Option<i64> {
        self.pending(pools)
            .map(|(key, pool)| self.due(&key, pool))
            .min()
    }

    fn pending<'a>(
        &self,
        pools: &'a BTreeMap<String, Pool>,
    ) -> impl Iterator<Item = (PlanKey, &'a Pool)> {
        pools.values().flat_map(|pool| {
            pool.pending
                .iter()
                .map(move |plan| (PlanKey::new(pool, plan), pool))
        })
    }

    fn due(&self, key: &PlanKey, pool: &Pool) -> i64 {
        let Some(fit) = self.0.get(key).filter(|fit| !fit.members_changed) else {
            return i64::MIN;
        };
        match fit.version {
            FIT_VERSION => fit.at.saturating_add(HOUR),
            1 if pool.harness == Harness::Codex => self.1.unwrap_or(i64::MIN),
            _ => i64::MIN,
        }
    }

    // A live rise can change the last bucket during the fit cooldown. Reuse
    // the saved buckets and rebuild only their tail before the next fit.
    pub(super) fn preview_drift(
        &mut self,
        ctx: &Ctx<'_>,
        pools: &BTreeMap<String, Pool>,
        rises: &BTreeSet<String>,
        revision: &ShareRevision,
    ) -> StoreResult<bool> {
        let mut changed = false;
        for id in rises {
            let Some(pool) = pools.get(id) else {
                continue;
            };
            let key = PlanKey::new(pool, pool.plan());
            if self.due(&key, pool) <= ctx.now_ms {
                continue;
            }
            let Some(fit) = self.0.get_mut(&key) else {
                continue;
            };
            let Some((rate, baseline)) = fit.rate.percent_per_usd.zip(fit.rate.uncertainty) else {
                continue;
            };
            let Some(history) = ctx
                .store
                .quota_rate_evidence::<BucketHistory>(id, pool.plan())?
                .filter(|history| {
                    history.width > 0
                        && history.logins == revision.attribution
                        && history.routes == revision.routes
                        && history.peers == revision.peers
                })
            else {
                continue;
            };
            let Some(last) = history
                .buckets
                .last()
                .filter(|_| history.buckets.len() >= 2)
            else {
                continue;
            };
            let Some(sub) = ctx
                .settings
                .subscriptions
                .iter()
                .find(|sub| sub.id == pool.subscription)
            else {
                continue;
            };
            let inputs = AttributionInputs::load(ctx)?;
            let peers = Peers::load_devices(ctx, None)?;
            let from = last.at.div_euclid(history.width) * history.width;
            let tail = evidence(
                ctx,
                pool,
                pool.plan(),
                &inputs.attribution(sub),
                &peers,
                from,
            )?;
            let recent = tail.iter().rev().chain(
                history
                    .buckets
                    .iter()
                    .rev()
                    .filter(|bucket| bucket.at < from),
            );
            let baseline = fit.account_errors.get(id).copied().unwrap_or(baseline);
            let Some(error) = recent_drift(recent, baseline, |bucket| {
                fit.weights.predict_bucket(rate, bucket)
            }) else {
                continue;
            };
            let old = fit.drift_errors.entry(id.clone()).or_default();
            if error > *old {
                if *old == 0.0 {
                    eprintln!("quota rate adjusting relative_error={error:.3}");
                }
                *old = error;
                changed = true;
            }
        }
        if changed {
            self.save(ctx.store)?;
        }
        Ok(changed)
    }

    pub(super) fn fit_next(
        &mut self,
        ctx: &Ctx<'_>,
        pools: &mut BTreeMap<String, Pool>,
        dirty: &mut BTreeSet<String>,
        revision: &ShareRevision,
    ) -> StoreResult<bool> {
        let next = self
            .pending(pools)
            .filter(|(key, pool)| self.due(key, pool) <= ctx.now_ms)
            .min_by_key(|(_, pool)| {
                (
                    pool.open_range(ctx.now_ms).is_none(),
                    std::cmp::Reverse(pool.reading.last_ms),
                )
            });
        let Some((key, _)) = next else {
            return Ok(false);
        };

        let inputs = AttributionInputs::load(ctx)?;
        let peers = Peers::load_devices(ctx, None)?;
        let mut buckets = Vec::new();
        let mut members = Vec::new();
        for pool in pools.values_mut() {
            let Some(plan) = pool
                .plans
                .iter()
                .find(|span| PlanKey::new(pool, &span.plan) == key)
                .map(|span| span.plan.clone())
            else {
                continue;
            };
            let pending = pool.pending.remove(&plan);
            if pending {
                dirty.insert(pool.id.clone());
            }
            let Some(sub) = inputs
                .settings
                .iter()
                .find(|sub| sub.id == pool.subscription)
            else {
                continue;
            };
            let attribution = inputs.attribution(sub);
            // An observed plan with no rises still uses the shared fit.
            let Some(history) =
                update_evidence(ctx, pool, &plan, &attribution, &peers, revision, pending)?
            else {
                continue;
            };
            let account = members.len();
            members.push(pool.id.clone());
            buckets.extend(history.buckets.into_iter().map(|mut bucket| {
                bucket.account = account;
                bucket
            }));
        }
        buckets.sort_by_key(|bucket| bucket.at);
        let units = confirmed_units(ctx.store, &buckets);
        let (mut uncertainty, mut errors) = backtest(recent(&buckets), members.len(), &units);
        if let PlanKey::Shared { plan, kind, .. } = &key {
            if let Some(plan_error) = uncertainty.filter(|_| plan.is_empty()) {
                let mut detached = BTreeSet::new();
                for (account, error) in disagreements(&errors, plan_error) {
                    let Some(own_fit) =
                        independent_fit(ctx.now_ms, &buckets, account, &members[account], &units)
                    else {
                        continue;
                    };
                    let id = &members[account];
                    if let Some(pool) = pools.get_mut(id) {
                        pool.separate_unknown = true;
                        dirty.insert(id.clone());
                    }
                    self.0.insert(PlanKey::Account(id.clone()), own_fit);
                    detached.insert(account);
                    eprintln!("quota rate split kind={kind} plan_error={plan_error:.3} account_error={error:.3}");
                }
                if !detached.is_empty() {
                    buckets.retain(|bucket| !detached.contains(&bucket.account));
                    (uncertainty, errors) = backtest(recent(&buckets), members.len(), &units);
                }
            }
        }
        let previous = self.0.get(&key);
        let mut fit = learn(
            ctx.now_ms,
            recent(&buckets),
            previous,
            uncertainty,
            &members,
            &units,
        );
        if fit.rate.status == QuotaRateStatus::Ready {
            for (id, error) in &fit.drift_errors {
                if previous.is_none_or(|old| !old.drift_errors.contains_key(id)) {
                    eprintln!("quota rate adjusting relative_error={error:.3}");
                }
            }
        }
        if let (PlanKey::Shared { kind, .. }, Some(uncertainty)) = (&key, fit.rate.uncertainty) {
            for (account, error) in disagreements(&errors, uncertainty) {
                let id = &members[account];
                if previous.is_none_or(|fit| !fit.account_errors.contains_key(id)) {
                    eprintln!("quota rate disagreement kind={kind} plan_error={uncertainty:.3} account_error={error:.3}");
                }
                fit.account_errors.insert(id.clone(), error);
            }
        }
        self.0.insert(key, fit);
        self.save(ctx.store)?;
        Ok(true)
    }
}

/// A confirmed mode's dollars already include its price multiple. Divide it out
/// of the published quota multiple, which compares the same tokens.
pub(super) fn confirmed_units(store: &Store, buckets: &[Bucket]) -> Units {
    let sample = TokenCounts {
        output: 1_000_000,
        ..TokenCounts::default()
    };
    let keys: BTreeSet<_> = buckets
        .iter()
        .flat_map(|bucket| bucket.costs.keys())
        .filter(|key| {
            ServiceTier::split(key)
                .1
                .is_some_and(|tier| !tier.is_requested())
        })
        .collect();
    let multiples = keys
        .into_iter()
        .filter_map(|key| {
            let multiple = official::multiple(key)?;
            let price = |model: &str| store.price_tokens(Harness::Codex, model, &sample);
            let ratio = price(key)? / price(&ServiceTier::base_key(key))?;
            (ratio.is_finite() && ratio > 0.0).then(|| (key.clone(), multiple / ratio))
        })
        .collect();
    Units {
        multiples,
        prices: super::components::prices(store, buckets),
    }
}

fn recent(buckets: &[Bucket]) -> &[Bucket] {
    let Some(latest) = buckets.last() else {
        return buckets;
    };
    let cutoff = latest.at.saturating_sub(RETAIN_EVIDENCE);
    &buckets[buckets.partition_point(|bucket| bucket.at < cutoff)..]
}

fn disagreements(errors: &[Option<f64>], shared: f64) -> impl Iterator<Item = (usize, f64)> + '_ {
    errors
        .iter()
        .enumerate()
        .filter_map(move |(account, error)| {
            error
                .filter(|error| *error > 2.0 * shared)
                .map(|error| (account, error))
        })
}

fn independent_fit(
    now: i64,
    buckets: &[Bucket],
    account: usize,
    id: &str,
    units: &Units,
) -> Option<PlanFit> {
    let mut own: Vec<_> = buckets
        .iter()
        .filter(|bucket| bucket.account == account)
        .cloned()
        .collect();
    for bucket in &mut own {
        bucket.account = 0;
    }
    let own = recent(&own);
    let (error, _) = backtest(own, 1, units);
    let fit = learn(now, own, None, error, &[id.to_owned()], units);
    (fit.rate.status == QuotaRateStatus::Ready).then_some(fit)
}

pub(super) fn drift(
    buckets: &[Bucket],
    fit: &weights::Fit,
    members: &[String],
    previous: Option<&PlanFit>,
    uncertainty: f64,
) -> BTreeMap<String, f64> {
    let mut errors = BTreeMap::new();
    for (account, id) in members.iter().enumerate() {
        let baseline = previous
            .and_then(|fit| fit.rate.uncertainty)
            .map_or(uncertainty, |old| uncertainty.min(old));
        let recent = buckets
            .iter()
            .rev()
            .filter(|bucket| bucket.account == account);
        if let Some(needed) = recent_drift(recent, baseline, |bucket| {
            fit.weights.predict_bucket(fit.rate, bucket)
        }) {
            errors.insert(id.clone(), needed);
        }
    }
    errors
}

fn recent_drift<'a>(
    mut recent: impl Iterator<Item = &'a Bucket>,
    baseline: f64,
    predict: impl Fn(&Bucket) -> f64,
) -> Option<f64> {
    let mut direction = None;
    let mut total_predicted = 0.0;
    let mut total_observed = 0.0;
    for _ in 0..3 {
        let bucket = recent.next()?;
        let predicted = predict(bucket);
        if predicted <= 0.0 {
            return None;
        }
        let relative = (bucket.observed - predicted) / predicted;
        if !relative.is_finite()
            || relative.abs() <= baseline
            || direction.is_some_and(|sign| relative.signum() != sign)
        {
            return None;
        }
        direction = Some(relative.signum());
        total_predicted += predicted;
        total_observed += bucket.observed;
    }
    // All three errors have the same sign. Size the band by the error
    // across that usage, so a one-point tail cannot set it on its own.
    Some((total_observed - total_predicted).abs() / total_predicted)
}

#[derive(Default)]
struct Error {
    observed: f64,
    absolute: f64,
}

impl Error {
    fn add(&mut self, observed: f64, predicted: f64) {
        self.observed += observed;
        self.absolute += (observed - predicted).abs();
    }

    fn relative(&self) -> Option<f64> {
        if self.observed > 0.0 {
            Some(self.absolute / self.observed)
        } else {
            None
        }
    }
}

pub(super) fn backtest(
    buckets: &[Bucket],
    accounts: usize,
    units: &Units,
) -> (Option<f64>, Vec<Option<f64>>) {
    let mut remaining = vec![0; accounts];
    for bucket in buckets {
        remaining[bucket.account] += 1;
    }
    let mut errors: Vec<_> = (0..accounts).map(|_| Error::default()).collect();
    let mut plan = Error::default();
    let mut weights = Weights::default();
    weights.units.clone_from(units);
    let mut training = 0;
    let mut start = 0;
    let plan_start = buckets.len().saturating_sub(VALIDATION_BUCKETS);
    while let Some(first) = buckets.get(start) {
        // Hold simultaneous readings out together so one account cannot leak
        // the result of a validation period into the training of another.
        let end = start + buckets[start..].partition_point(|bucket| bucket.at == first.at);
        let mut fit = None;
        for (index, bucket) in (start..end).zip(&buckets[start..end]) {
            let left = &mut remaining[bucket.account];
            *left -= 1;
            if training < 3 || (index < plan_start && *left >= VALIDATION_BUCKETS) {
                continue;
            }
            if let Some(fit) = fit.get_or_insert_with(|| weights::fit(&buckets[..start], &weights))
            {
                let predicted = fit.weights.predict_bucket(fit.rate, bucket);
                if index >= plan_start {
                    plan.add(bucket.observed, predicted);
                }
                if *left < VALIDATION_BUCKETS {
                    errors[bucket.account].add(bucket.observed, predicted);
                }
            }
        }
        if let Some(Some(fit)) = fit {
            weights = fit.weights;
        }
        training += buckets[start..end]
            .iter()
            .filter(|bucket| !bucket.costs.is_empty())
            .count();
        start = end;
    }
    (
        plan.relative(),
        errors.iter().map(Error::relative).collect(),
    )
}
