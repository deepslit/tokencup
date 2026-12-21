use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use tokencup_model::QuotaModelWeight;

use super::{components, official, Bucket, ServiceTier, DAY};

const DOMINANCE: f64 = 0.7;
const AGREEMENT: f64 = 1.25;
const MAX_MODELS: usize = 12;
const PRIOR_SHARE: f64 = 0.02;
const NEW_SHARE: f64 = 0.25;
const SIGNIFICANT_SHARE: f64 = 0.10;
const RELATIVE_NOISE: f64 = 0.15;
/// Window percent an accelerated mode needs on its own before learning
/// replaces its published multiple (the Medium confidence threshold).
const ACCELERATED_EVIDENCE: f64 = 12.0;

/// Quota one dollar of an accelerated key uses, relative to a Standard dollar
/// of the same model. Only for confirmed keys, whose dollars use another price.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(transparent)]
pub(super) struct Units {
    pub multiples: BTreeMap<String, f64>,
    // Training only. Saved rules already include the price conversion.
    #[serde(skip)]
    pub prices: BTreeMap<String, [f64; 3]>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub(super) struct Weights {
    models: BTreeMap<String, Model>,
    reference: Option<String>,
    #[serde(default)]
    pub(super) units: Units,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    per_token: BTreeMap<String, [f64; 3]>,
    /// Saved before accelerated requests had their own weight: both kinds are
    /// in the model's one value. Read it that way until the next fit.
    #[serde(skip)]
    folded: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Model {
    value: Option<f64>,
    confidence: Confidence,
    evidence: f64,
    pending: Option<f64>,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            value: Some(1.0),
            confidence: Confidence::Default,
            evidence: 0.0,
            pending: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Confidence {
    #[default]
    Default,
    Low,
    Medium,
    High,
}

impl Confidence {
    const fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

pub(super) struct Fit {
    pub rate: f64,
    pub weights: Weights,
}

#[cfg(test)]
impl Fit {
    pub fn predict(&self, costs: &BTreeMap<String, f64>) -> f64 {
        self.weights.predict(self.rate, costs)
    }
}

/// The key before accelerated requests had their own weight.
fn folded_key(key: &str) -> std::borrow::Cow<'_, str> {
    if ServiceTier::split(key)
        .1
        .is_some_and(ServiceTier::is_requested)
    {
        ServiceTier::base_key(key).into()
    } else {
        ServiceTier::quota_key(key)
    }
}

impl Weights {
    pub(super) fn uses_tokens(&self) -> bool {
        !self.per_token.is_empty()
    }

    pub(super) fn estimate_usage(&self, name: &str, cost: f64, counts: [f64; 3]) -> (f64, f64) {
        if self.per_token.is_empty() {
            return self.estimate(name, cost);
        }
        // Before an accelerated mode has an independent fit, the published
        // multiple compares identical tokens. Its dollar unit may already
        // include a price premium, so never apply that unit to token rates.
        let calibrated = self
            .per_token
            .get(name)
            .map(|rates| dot(rates, &counts))
            .or_else(|| {
                if self
                    .models
                    .get(name)
                    .is_some_and(|m| m.confidence != Confidence::Default)
                {
                    return None;
                }
                let multiple = official::multiple(name)?;
                let base = ServiceTier::base_key(name);
                self.per_token
                    .get(&base)
                    .map(|rates| dot(rates, &counts) * multiple)
            });
        if let Some(weighted) = calibrated {
            if weighted.is_finite() && weighted > 0.0 {
                return (weighted, 0.);
            }
        }
        self.estimate(name, cost)
    }

    pub(super) fn predict_bucket(&self, rate: f64, bucket: &Bucket) -> f64 {
        if !self.uses_tokens() {
            return self.predict(rate, &bucket.costs);
        }
        rate * bucket
            .costs
            .iter()
            .map(|(name, cost)| {
                let counts = bucket.tokens.get(name).copied().unwrap_or_default();
                self.estimate_usage(name, *cost, counts).0
            })
            .sum::<f64>()
    }

    pub(super) fn read_folded(&mut self) {
        self.merge_aliases();
        self.folded = true;
    }

    // Keep the saved reference (it defines the scale of the fitted rate).
    // Otherwise prefer a learned value with the most evidence until the
    // next ordinary fit can use the combined interval costs.
    fn merge_aliases(&mut self) {
        if !self.models.keys().any(|k| folded_key(k) != *k) {
            return;
        }
        let reference = self.reference.take();
        self.reference = reference.as_deref().map(|r| folded_key(r).into_owned());
        for (name, model) in std::mem::take(&mut self.models) {
            let key = folded_key(&name).into_owned();
            let is_reference = reference.as_ref() == Some(&name);
            let reference_key = self.reference.as_ref() == Some(&key);
            self.models
                .entry(key)
                .and_modify(|old| {
                    if is_reference
                        || (!reference_key
                            && (model.value.is_some(), model.evidence)
                                > (old.value.is_some(), old.evidence))
                    {
                        *old = model.clone();
                    }
                })
                .or_insert(model);
        }
    }

    pub(super) fn has_unknown(&self) -> bool {
        self.models.values().any(|model| model.value.is_none())
    }

    pub(super) fn predict(&self, rate: f64, costs: &BTreeMap<String, f64>) -> f64 {
        costs
            .iter()
            .map(|(model, cost)| self.weighted(model, *cost))
            .sum::<f64>()
            * rate
    }

    pub(super) fn estimate(&self, name: &str, cost: f64) -> (f64, f64) {
        let folded;
        let name = if self.folded {
            folded = folded_key(name);
            &*folded
        } else {
            name
        };
        if let Some(weight) = self.value(name) {
            return (cost * weight, 0.0);
        }
        // Use the reference rate as the provisional point estimate.
        let Some(unit) = self.unit(name) else {
            return (cost, cost);
        };
        match self.value(&ServiceTier::base_key(name)) {
            Some(weight) => (cost * unit * weight, 0.0),
            None => (cost * unit, cost),
        }
    }

    fn value(&self, name: &str) -> Option<f64> {
        self.models.get(name)?.value
    }

    fn unit(&self, name: &str) -> Option<f64> {
        self.units.multiples.get(name).copied().or_else(|| {
            // A requested mode is priced at the standard rate.
            ServiceTier::split(name).1.filter(|t| t.is_requested())?;
            official::multiple(name)
        })
    }

    pub(super) fn weighted(&self, name: &str, cost: f64) -> f64 {
        self.estimate(name, cost).0
    }

    pub(super) fn rows(&self, pool: &str) -> impl Iterator<Item = QuotaModelWeight> + '_ {
        let pool = pool.to_owned();
        self.models.iter().filter_map(move |(name, model)| {
            Some(QuotaModelWeight {
                pool_id: pool.clone(),
                model: name.clone(),
                weight: model.value?,
                reference: self.reference.as_ref() == Some(name),
                confidence: model.confidence.name().into(),
                evidence_percent: model.evidence,
                official_multiple: official::multiple(name),
            })
        })
    }
}

fn ratio(a: f64, b: f64) -> f64 {
    if a == b {
        1.0
    } else {
        a.max(b) / a.min(b)
    }
}

#[derive(Default)]
struct Evidence {
    volume: f64,
    dominated: f64,
}

struct Sample {
    costs: Vec<f64>,
    observed: f64,
    recency: f64,
}

/// Fit every model, with accelerated modes tied to their model by the known
/// multiple. A mode is fitted on its own only when both it and its model have
/// enough evidence, so a little Fast usage cannot move the Standard weight.
pub(super) fn fit(buckets: &[Bucket], previous: &Weights) -> Option<Fit> {
    let mut fit = fit_dollars(buckets, previous)?;
    fit.weights.units.clone_from(&previous.units);
    Some(fit)
}

fn calibrate(
    fit: &mut Fit,
    buckets: &[Bucket],
    previous: &Weights,
    include: impl Fn(&str) -> bool,
) {
    for (name, prices) in &previous.units.prices {
        if !include(name) {
            continue;
        }
        let Some(model) = fit.weights.models.get(name) else {
            continue;
        };
        // Keep unknown rates, unconfirmed jumps and tied accelerated
        // modes on the same fallback as the dollar model.
        if model.value.is_none()
            || model.pending.is_some()
            || (model.confidence == Confidence::Default && previous.unit(name).is_some())
        {
            continue;
        }
        if let Some(rates) = components::learn(buckets, name, *prices) {
            fit.weights
                .per_token
                .insert(name.clone(), rates.map(|x| x / fit.rate));
        }
    }
}

fn fit_dollars(buckets: &[Bucket], previous: &Weights) -> Option<Fit> {
    let mut tied = BTreeMap::<&str, (String, f64)>::new();
    for name in buckets.iter().flat_map(|bucket| bucket.costs.keys()) {
        if !tied.contains_key(name.as_str()) {
            if let Some(unit) = previous.unit(name) {
                tied.insert(name, (ServiceTier::base_key(name), unit));
            }
        }
    }
    if tied.is_empty() {
        return fit_models(buckets, previous, buckets);
    }
    let mut evidence = BTreeMap::<&str, f64>::new();
    for bucket in buckets {
        let total: f64 = bucket.costs.values().sum();
        if let Some((name, _)) = bucket
            .costs
            .iter()
            .find(|(_, cost)| **cost > 0.0 && **cost / total >= DOMINANCE)
        {
            *evidence.entry(name).or_default() += bucket.matched;
        }
    }
    let seen = |name: &str| evidence.get(name).copied().unwrap_or_default();
    let mut split: BTreeSet<&str> = tied
        .iter()
        .filter(|(name, (base, _))| seen(name) >= ACCELERATED_EVIDENCE && seen(base) >= 3.0)
        .map(|(name, _)| *name)
        .collect();
    let mut pending = BTreeMap::new();
    loop {
        let columns: Vec<_> = buckets
            .iter()
            .map(|bucket| {
                let mut costs = BTreeMap::new();
                let mut tokens = BTreeMap::new();
                for (name, cost) in &bucket.costs {
                    let (key, unit, multiple) = match tied.get(name.as_str()) {
                        Some((base, unit)) if !split.contains(name.as_str()) => {
                            (base, *unit, official::multiple(name).unwrap_or(1.))
                        }
                        _ => (name, 1., 1.),
                    };
                    *costs.entry(key.clone()).or_default() += cost * unit;
                    if let Some(parts) = bucket.tokens.get(name) {
                        components::add(&mut tokens, key, parts.map(|v| v * multiple));
                    }
                }
                Bucket {
                    costs,
                    tokens,
                    days: BTreeSet::new(),
                    ..*bucket
                }
            })
            .collect();
        let mut fit = fit_models(&columns, previous, buckets)?;
        let scale = previous.scale(fit.weights.reference.as_deref());
        let count = split.len();
        split.retain(|name| {
            let (base, unit) = &tied[name];
            let Some(learned) = fit
                .weights
                .models
                .get(*name)
                .filter(|model| model.confidence != Confidence::Default)
                .and_then(|model| model.value)
                .filter(|value| *value > 0.0)
            else {
                return false;
            };
            // `confirm` guards a learned weight against jumps. Give the
            // published multiple the same protection.
            let old = previous.models.get(*name);
            if old.is_some_and(|old| old.confidence != Confidence::Default) {
                return true;
            }
            let published = fit.weights.value(base).unwrap_or(1.0) * unit;
            if ratio(published, learned) <= 2.0
                || old
                    .and_then(|old| old.pending)
                    .is_some_and(|value| ratio(value / scale, learned) <= AGREEMENT)
            {
                return true;
            }
            pending.insert(*name, learned);
            false
        });
        if split.len() != count {
            continue;
        }
        for (name, (base, unit)) in &tied {
            if !split.contains(name) {
                let model = Model {
                    value: fit.weights.value(base).map(|weight| weight * unit),
                    confidence: Confidence::Default,
                    evidence: seen(name),
                    pending: pending.get(name).copied(),
                };
                fit.weights.models.insert((*name).into(), model);
            }
        }
        return Some(fit);
    }
}

fn fit_models(buckets: &[Bucket], previous: &Weights, original: &[Bucket]) -> Option<Fit> {
    let latest = buckets.last()?.at;
    let emerging = emerging_models(buckets);
    let established: Vec<_> = buckets
        .iter()
        .filter(|bucket| {
            !bucket.costs.keys().any(|name| {
                emerging
                    .get(name.as_str())
                    .is_some_and(|since| bucket.at >= *since)
            })
        })
        .collect();
    let mut fit = fit_established(&established, previous, latest)?;
    // Select the established rules on the original, unpooled evidence.
    // Reuse those exact coefficients when publishing the completed fit.
    calibrate(&mut fit, original, previous, |name| {
        !emerging.contains_key(name)
    });
    if emerging.is_empty() {
        return Some(fit);
    }

    // Subtract the estimate for established models before fitting new columns.
    // Fit their scale before judging the size of a new-model observation.
    let names: Vec<_> = emerging.keys().copied().take(MAX_MODELS).collect();
    let mut columns = vec![Vec::new(); names.len()];
    let mut significant = vec![(0, None, 0.0); names.len()];
    let mut targets = Vec::new();
    let mut offsets = Vec::new();
    for bucket in buckets {
        let total: f64 = bucket.costs.values().sum();
        let mut known = fit.weights.predict_bucket(fit.rate, bucket);
        let recency = recency(latest, bucket.at).sqrt();
        let mut has_emerging = false;
        for (index, name) in names.iter().enumerate() {
            let cost = bucket.costs.get(*name).copied().unwrap_or_default();
            let cost = if bucket.at >= emerging[name] {
                cost
            } else {
                0.0
            };
            columns[index].push(cost * recency);
            if cost > 0.0 {
                has_emerging = true;
                known -= fit.weights.weighted(name, cost) * fit.rate;
            }
            if cost > 0.0 && cost >= SIGNIFICANT_SHARE * total {
                let (count, last, volume) = &mut significant[index];
                *count += usize::from(*last != Some(bucket.at));
                *last = Some(bucket.at);
                *volume += bucket.matched * cost / total;
            }
        }
        offsets.push((known, recency));
        targets.push(if has_emerging {
            (bucket.matched - known) * recency
        } else {
            0.0
        });
    }
    // Least squares gives a bucket twice as large four times the influence
    // on the rate. Once the new columns are identifiable, allow for both
    // integer rounding and proportional noise, using the predicted usage
    // (weighting by the observed rise would favour low readings).
    let initial: Option<Vec<_>> = (0..names.len())
        .map(|i| identifiable_coefficient(&columns, &targets, i))
        .collect();
    if let Some(initial) = initial {
        for (row, (known, recency)) in offsets.into_iter().enumerate() {
            let predicted = known
                + columns
                    .iter()
                    .zip(&initial)
                    .map(|(column, rate)| column[row] * rate)
                    .sum::<f64>()
                    / recency;
            let scale = 1.0_f64.hypot(RELATIVE_NOISE * predicted);
            targets[row] /= scale;
            for column in &mut columns {
                column[row] /= scale;
            }
        }
    }
    for name in emerging.keys() {
        fit.weights.models.insert(
            (*name).into(),
            Model {
                value: None,
                ..Model::default()
            },
        );
    }
    let old_scale = previous.scale(fit.weights.reference.as_deref());
    for (index, name) in names.into_iter().enumerate() {
        let (count, _, volume) = significant[index];
        if count < 2 {
            continue;
        }
        let Some(coefficient) = identifiable_coefficient(&columns, &targets, index) else {
            continue;
        };
        fit.weights.models.insert(
            name.into(),
            confirm(
                previous.models.get(name),
                old_scale,
                coefficient / fit.rate,
                Confidence::Low,
                volume,
            ),
        );
    }
    calibrate(&mut fit, original, previous, |name| {
        emerging.contains_key(name)
    });
    Some(fit)
}

fn emerging_models(buckets: &[Bucket]) -> BTreeMap<&str, i64> {
    let mut emerging = BTreeMap::new();
    let mut prior = BTreeMap::<&str, f64>::new();
    let mut total_prior = 0.0;
    let mut history = 0;
    for bucket in buckets {
        let total: f64 = bucket.costs.values().sum();
        if total <= 0.0 {
            continue;
        }
        for (name, cost) in &bucket.costs {
            let previous = prior.entry(name).or_default();
            if history >= 6 && *previous <= PRIOR_SHARE * total_prior && *cost >= NEW_SHARE * total
            {
                emerging.entry(name.as_str()).or_insert(bucket.at);
            }
            *previous += cost;
        }
        total_prior += total;
        history += 1;
    }
    emerging
}

// Remove the component explainable by other new models. Two models that
// always appear in nearly the same proportions need more evidence.
fn identifiable_coefficient(columns: &[Vec<f64>], targets: &[f64], index: usize) -> Option<f64> {
    let mut basis: Vec<Vec<f64>> = Vec::new();
    for (other, column) in columns
        .iter()
        .enumerate()
        .filter(|(other, _)| *other != index)
    {
        let mut column = column.clone();
        remove_projection(&mut column, &basis);
        let norm = dot(&column, &column).sqrt();
        if norm > 1e-6 * dot(&columns[other], &columns[other]).sqrt() {
            column.iter_mut().for_each(|value| *value /= norm);
            basis.push(column);
        }
    }
    let mut independent = columns[index].clone();
    remove_projection(&mut independent, &basis);
    let energy = dot(&independent, &independent);
    (energy > 0.01 * dot(&columns[index], &columns[index]))
        .then(|| (dot(&independent, targets) / energy).max(0.0))
}

fn remove_projection(column: &mut [f64], basis: &[Vec<f64>]) {
    for direction in basis {
        let projection = dot(column, direction);
        for (value, axis) in column.iter_mut().zip(direction) {
            *value -= projection * axis;
        }
    }
}

impl Weights {
    fn scale(&self, reference: Option<&str>) -> f64 {
        reference
            .and_then(|name| self.models.get(name))
            .and_then(|model| model.value)
            .filter(|weight| *weight > 0.0)
            .unwrap_or(1.0)
    }
}

fn confirm(
    old: Option<&Model>,
    old_scale: f64,
    candidate: f64,
    confidence: Confidence,
    evidence: f64,
) -> Model {
    if let Some((old, value)) = old
        .filter(|old| old.confidence != Confidence::Default)
        .and_then(|old| Some((old, old.value? / old_scale)))
    {
        let pending = old.pending.map(|pending| pending / old_scale);
        if ratio(value, candidate) > 2.0
            && pending.is_none_or(|pending| ratio(pending, candidate) > AGREEMENT)
        {
            return Model {
                value: Some(value),
                confidence: old.confidence,
                evidence,
                pending: Some(candidate),
            };
        }
    }
    Model {
        value: Some(candidate),
        confidence,
        evidence,
        pending: None,
    }
}

fn fit_established(buckets: &[&Bucket], previous: &Weights, latest: i64) -> Option<Fit> {
    let mut evidence = BTreeMap::<&str, Evidence>::new();
    let mut windows = BTreeSet::new();
    for bucket in buckets {
        if bucket.costs.is_empty() {
            continue;
        }
        let total: f64 = bucket.costs.values().sum();
        let dominant = bucket.costs.iter().max_by(|a, b| a.1.total_cmp(b.1));
        for (model, cost) in &bucket.costs {
            let entry = evidence.entry(model).or_default();
            entry.volume += cost * recency(latest, bucket.at);
            if dominant.is_some_and(|(name, value)| model == name && value / total >= DOMINANCE) {
                entry.dominated += bucket.matched;
            }
        }
        windows.insert((bucket.account, bucket.window));
    }

    // Keep the reference stable once it has enough evidence. The remaining
    // low-evidence costs share its coefficient, which gives them weight 1.
    let mut names: Vec<_> = evidence.keys().copied().collect();
    names.sort_unstable_by(|a, b| {
        evidence[b]
            .volume
            .total_cmp(&evidence[a].volume)
            .then(a.cmp(b))
    });
    let reference = previous
        .reference
        .as_deref()
        .filter(|name| {
            evidence
                .get(name)
                .is_some_and(|stats| stats.dominated >= 3.0)
        })
        .or_else(|| {
            // Prefer a model over one of its accelerated modes as the unit.
            let mut ready = names
                .iter()
                .copied()
                .filter(|name| evidence[name].dominated >= 3.0);
            let first = ready.clone().next();
            ready.find(|name| previous.unit(name).is_none()).or(first)
        })
        .or_else(|| names.first().copied())?;
    names.retain(|name| *name != reference && evidence[name].dominated >= 3.0);
    names.truncate(MAX_MODELS - 1);
    names.insert(0, reference);

    let samples: Vec<_> = buckets
        .iter()
        .filter(|bucket| !bucket.costs.is_empty())
        .map(|bucket| {
            let mut costs = vec![0.0; names.len()];
            for (model, cost) in &bucket.costs {
                let index = names.iter().position(|name| *name == model).unwrap_or(0);
                costs[index] += cost;
            }
            Sample {
                costs,
                observed: bucket.matched,
                recency: recency(latest, bucket.at),
            }
        })
        .collect();

    let initial = robust_nnls(&samples, &vec![1.0; names.len()], &vec![false; names.len()]);
    let scale = initial[0];
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let residual = relative_error(&samples, &initial);
    let mut weights = Weights {
        reference: Some(reference.into()),
        ..Weights::default()
    };
    let old_scale = previous.scale(Some(reference));
    let mut coefficients = initial;
    let mut fixed = vec![false; names.len()];
    for (name, stats) in evidence {
        let mut model = Model {
            evidence: stats.dominated,
            ..Model::default()
        };
        let confidence = match stats.dominated {
            x if x >= 35.0 && windows.len() >= 2 && residual <= 0.15 => Confidence::High,
            x if x >= 12.0 && residual <= 0.30 => Confidence::Medium,
            x if x >= 3.0 && residual <= 0.55 => Confidence::Low,
            _ => Confidence::Default,
        };
        if let Some(index) = names.iter().position(|candidate| *candidate == name) {
            if index > 0 && confidence != Confidence::Default && coefficients[index] > 0.0 {
                let candidate = coefficients[index] / scale;
                model = confirm(
                    previous.models.get(name),
                    old_scale,
                    candidate,
                    confidence,
                    stats.dominated,
                );
                fixed[index] = model.pending.is_some();
            } else {
                model.confidence = if index == 0 {
                    confidence
                } else {
                    Confidence::Default
                };
                fixed[index] = index != 0;
            }
            coefficients[index] = model.value.unwrap_or(1.0);
        }
        weights.models.insert(name.into(), model);
    }
    let rate = if fixed.iter().any(|value| *value) {
        robust_nnls(&samples, &coefficients, &vec![true; names.len()])[0]
    } else {
        scale
    };
    (rate.is_finite() && rate > 0.0).then_some(Fit { rate, weights })
}

fn recency(latest: i64, at: i64) -> f64 {
    (-latest.saturating_sub(at) as f64 / (14 * DAY) as f64).exp2()
}

fn relative_error(samples: &[Sample], coefficients: &[f64]) -> f64 {
    let (error, total) = samples.iter().fold((0.0, 0.0), |(error, total), sample| {
        let prediction = dot(&sample.costs, coefficients);
        (
            error + sample.recency * (prediction - sample.observed).powi(2),
            total + sample.recency * sample.observed.powi(2),
        )
    });
    (error / total.max(f64::EPSILON)).sqrt()
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

fn robust_nnls(samples: &[Sample], weights: &[f64], fixed: &[bool]) -> Vec<f64> {
    let n = weights.len();
    let folded: Vec<Vec<f64>> = samples
        .iter()
        .map(|sample| {
            let mut costs = sample.costs.clone();
            for i in 1..n {
                if fixed[i] {
                    costs[0] += costs[i] * weights[i];
                    costs[i] = 0.0;
                }
            }
            costs
        })
        .collect();
    let mut coefficients = vec![0.0; n];
    let mut gram = vec![vec![0.0; n]; n];
    let mut rhs = vec![0.0; n];
    // Reweight residuals with a Huber loss. One percentage point allows
    // integer reports to quantize normally. Larger buckets get more slack.
    for pass in 0..5 {
        rhs.fill(0.0);
        for row in &mut gram {
            row.fill(0.0);
        }
        for (sample, costs) in samples.iter().zip(&folded) {
            let mut importance = sample.recency;
            if pass != 0 {
                let residual = (dot(costs, &coefficients) - sample.observed).abs();
                importance *= ((1.0 + RELATIVE_NOISE * sample.observed) / residual).min(1.0);
            }
            for (i, a) in costs.iter().enumerate().filter(|(_, a)| **a > 0.0) {
                rhs[i] += importance * a * sample.observed;
                for (j, b) in costs.iter().enumerate() {
                    gram[i][j] += importance * a * b;
                }
            }
        }
        for _ in 0..48 {
            let mut change = 0.0_f64;
            for (i, row) in gram.iter().enumerate() {
                let diagonal = row[i];
                if diagonal > 0.0 {
                    let next =
                        (coefficients[i] + (rhs[i] - dot(row, &coefficients)) / diagonal).max(0.0);
                    change = change.max((next - coefficients[i]).abs() * diagonal.sqrt());
                    coefficients[i] = next;
                }
            }
            if change < 1e-5 {
                break;
            }
        }
    }
    coefficients
}
