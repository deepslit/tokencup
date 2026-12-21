//! Compare Codex token pricing with the ordinary dollar fit. Use only
//! intervals dominated by a single model and mode. Never allocate a rise
//! to requests. An account's readings at time t cannot train the
//! prediction for another account at t.
use std::collections::{BTreeMap, BTreeSet};

use tokencup_model::{Harness, TokenCounts};
use tokencup_store::Store;

use super::{Bucket, DAY};

type Parts = [f64; 3];

pub(super) fn add(totals: &mut BTreeMap<String, Parts>, name: &str, counts: Parts) {
    let sum = if let Some(sum) = totals.get_mut(name) {
        sum
    } else {
        totals.entry(name.to_owned()).or_default()
    };
    for (target, n) in sum.iter_mut().zip(counts) {
        *target += n;
    }
}

// Price a single token of each type. Pricing a whole hourly rollup as
// one prompt would incorrectly apply context tiers to short requests.
pub(super) fn prices(store: &Store, buckets: &[Bucket]) -> BTreeMap<String, Parts> {
    let names: BTreeSet<_> = buckets.iter().flat_map(|b| b.tokens.keys()).collect();
    names
        .into_iter()
        .filter_map(|name| {
            let price = |counts| store.price_tokens(Harness::Codex, name, &counts);
            let rates = [
                price(TokenCounts {
                    input: 1,
                    ..Default::default()
                })?,
                price(TokenCounts {
                    cache_read: 1,
                    ..Default::default()
                })?,
                price(TokenCounts {
                    output: 1,
                    ..Default::default()
                })?,
            ];
            rates
                .iter()
                .all(|p| p.is_finite() && *p > 0.)
                .then(|| (name.clone(), rates))
        })
        .collect()
}

struct Sample {
    at: i64,
    cost: f64,
    parts: Parts,
    used: f64,
}

impl Sample {
    fn base(&self) -> f64 {
        self.parts.iter().sum()
    }
}

#[derive(Default)]
struct Training {
    count: usize,
    cost: f64,
    base: f64,
    used: f64,
    gram: [Parts; 3],
    rhs: Parts,
}

impl Training {
    fn add(&mut self, s: &Sample, weight: f64) {
        self.count += 1;
        self.cost += weight * s.cost;
        self.base += weight * s.base();
        self.used += weight * s.used;
        for (i, x) in s.parts.iter().enumerate() {
            self.rhs[i] += weight * x * s.used;
            for (j, y) in s.parts.iter().enumerate() {
                self.gram[i][j] += weight * x * y;
            }
        }
    }

    // Ridge towards a common rate per base dollar. Sparse or nearly
    // proportional token columns should not produce extreme coefficients.
    fn split(&self) -> Parts {
        let rate = self.used / self.base;
        let penalty = 4. / rate.powi(2);
        let mut rates = [rate; 3];
        for _ in 0..12 {
            for (i, row) in self.gram.iter().enumerate() {
                let other: f64 = (0..3).filter(|&j| j != i).map(|j| row[j] * rates[j]).sum();
                rates[i] = ((self.rhs[i] + penalty * rate - other) / (row[i] + penalty)).max(0.);
            }
        }
        rates
    }

    fn ready(&self) -> bool {
        self.count >= 6 && self.used >= 15. && self.base > 0. && self.cost > 0.
    }
}

/// Return quota points per token only after beating the listed price on
/// later observations. Both selection and final fit run inside each outer
/// backtest prefix, so even model selection cannot see the held-out bucket.
pub(super) fn learn(buckets: &[Bucket], name: &str, prices: Parts) -> Option<Parts> {
    let samples: Vec<_> = buckets
        .iter()
        .filter_map(|b| {
            let cost = *b.costs.get(name)?;
            if cost <= 0. || cost < 0.999 * b.costs.values().sum::<f64>() || b.matched <= 0. {
                return None;
            }
            let counts = b.tokens.get(name)?;
            let parts = std::array::from_fn(|i| counts[i] * prices[i]);
            let sample = Sample {
                at: b.at,
                cost,
                parts,
                used: b.matched,
            };
            // Incomplete counts or a different price catalog are not evidence
            // for a context premium.
            (sample.base() > 0. && sample.base() <= cost * 1.001 && cost <= 3. * sample.base())
                .then_some(sample)
        })
        .collect();
    if samples.len() < 9 {
        return None;
    }
    let latest = samples.last()?.at;
    let mut training = Training::default();
    let mut errors = [0.; 3];
    let mut checks = 0;
    let mut premiums = 0;
    let mut remaining = samples.as_slice();
    while let Some(first) = remaining.first() {
        let (batch, rest) = remaining.split_at(remaining.partition_point(|s| s.at == first.at));
        let weight = (-latest.saturating_sub(first.at) as f64 / (14 * DAY) as f64).exp2();
        if batch.iter().any(|s| s.cost > 1.01 * s.base()) {
            premiums += 1;
        }
        if training.ready() {
            let split = training.split();
            for s in batch {
                let predictions = [
                    s.cost * training.used / training.cost,
                    s.base() * training.used / training.base,
                    (0..3).map(|i| s.parts[i] * split[i]).sum(),
                ];
                for (error, prediction) in errors.iter_mut().zip(predictions) {
                    *error += weight * (prediction - s.used).abs();
                }
            }
            checks += 1;
        }
        for s in batch {
            training.add(s, weight);
        }
        remaining = rest;
    }
    if checks < 3 {
        return None;
    }
    // Require more than a single integer tick of improvement, and demand
    // extra evidence for independent rates over the simpler base tariff.
    let beats = |a: f64, b: f64| a + 1. < b && a < 0.85 * b;
    let rates = if beats(errors[2], errors[0].min(errors[1])) {
        training.split()
    } else if premiums >= 2 && beats(errors[1], errors[0]) {
        [training.used / training.base; 3]
    } else {
        return None;
    };
    rates
        .iter()
        .all(|r| r.is_finite() && *r > 0.)
        .then(|| std::array::from_fn(|i| rates[i] * prices[i]))
}
