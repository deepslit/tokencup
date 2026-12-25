use std::collections::{BTreeMap, HashSet};

use tokencup_model::{DeviceScope, Harness, ModelBilling, ModelStats, ServiceTier, TimeRange};
use tokencup_store::TimingSample;

use crate::peers::Peers;
use crate::usage::{attributed_buckets, complete_groups, heavy_buckets, Calendar, Totals};
use crate::{Ctx, Result};

#[derive(Default)]
struct Model {
    totals: Totals,
    billing: BTreeMap<String, Totals>,
    ttfts: Vec<(f64, u64)>,
    speeds: Vec<(f64, u64)>,
    timed: u64,
    estimated: u64,
    rated: u64,
    thumbs_up: u64,
}

impl Model {
    fn add_timings(&mut self, samples: &[TimingSample]) {
        for sample in samples {
            self.timed += sample.count;
            self.estimated += sample.count * u64::from(sample.estimated);
            if let Some(ttft) = sample.ttft_ms {
                self.ttfts.push((ttft as f64, sample.count));
            }
            if let Some(speed) = sample.speed {
                self.speeds.push((speed, sample.count));
            }
        }
    }

    fn stats(mut self, model: String, harness: Harness) -> ModelStats {
        let ttft_count: u64 = self.ttfts.iter().map(|&(_, count)| count).sum();
        let sum: f64 = self
            .ttfts
            .iter()
            .map(|&(value, count)| value * count as f64)
            .sum();
        let avg_ttft_ms = if ttft_count != 0 {
            Some(sum / ttft_count as f64)
        } else {
            None
        };
        ModelStats {
            billing: None,
            price_source: None,
            price_from: None,
            model,
            harness,
            requests: self.totals.requests,
            tokens: self.totals.tokens,
            cost_usd: self.totals.cost,
            avg_ttft_ms,
            p50_ttft_ms: median(&mut self.ttfts),
            output_tokens_per_sec: median(&mut self.speeds),
            cost_per_m_output: if self.totals.tokens.output > 0 {
                Some(self.totals.cost * 1_000_000.0 / self.totals.tokens.output as f64)
            } else {
                None
            },
            cache_hit_rate: self.totals.tokens.cache_hit_rate(),
            error_rate: self.totals.error_rate(),
            thumbs_up_rate: if self.rated > 0 {
                Some(self.thumbs_up as f64 / self.rated as f64)
            } else {
                None
            },
            timing_estimated: self.estimated > self.timed / 2,
        }
    }
}

pub(crate) fn median(values: &mut [(f64, u64)]) -> Option<f64> {
    let count: u64 = values.iter().map(|&(_, count)| count).sum();
    values.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    sorted_median(values, count)
}

pub(crate) fn median_and_p90(values: &mut [(f64, u64)]) -> (Option<f64>, Option<f64>) {
    let count: u64 = values.iter().map(|&(_, count)| count).sum();
    values.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let p90 = count
        .checked_sub(count / 10)
        .and_then(|rank| rank.checked_sub(1));
    (
        sorted_median(values, count),
        p90.and_then(|rank| weighted_rank(values, rank)),
    )
}

fn sorted_median(values: &[(f64, u64)], count: u64) -> Option<f64> {
    let low = count.checked_sub(1)? / 2;
    let high = count / 2;
    Some((weighted_rank(values, low)? + weighted_rank(values, high)?) / 2.0)
}

fn weighted_rank(values: &[(f64, u64)], rank: u64) -> Option<f64> {
    let mut seen = 0;
    for &(value, weight) in values {
        seen += weight;
        if seen > rank {
            return Some(value);
        }
    }
    None
}

pub fn model_stats(ctx: &Ctx<'_>, range: TimeRange) -> Result<Vec<ModelStats>> {
    model_stats_scoped(ctx, range, None)
}

pub fn model_stats_scoped(
    ctx: &Ctx<'_>,
    range: TimeRange,
    scope: Option<&DeviceScope>,
) -> Result<Vec<ModelStats>> {
    ctx.store
        .read_snapshot(|| model_stats_snapshot(ctx, range, scope))
}

fn model_stats_snapshot(
    ctx: &Ctx<'_>,
    range: TimeRange,
    scope: Option<&DeviceScope>,
) -> Result<Vec<ModelStats>> {
    if range.from_ms >= range.to_ms {
        return Ok(Vec::new());
    }
    let mut models = BTreeMap::<(Harness, String), Model>::new();
    let peers = Peers::load(ctx, scope)?;
    let calendar = Calendar::for_settings(ctx.settings);
    let mut entries = if peers.local {
        let mut read_timing = |harness, model: &str, samples: &[TimingSample]| {
            models
                .entry((harness, ServiceTier::identity(model).into_owned()))
                .or_default()
                .add_timings(samples);
        };
        if let Some(filter) = peers.attribution.as_deref() {
            for (range, filter) in filter.local_ranges(range, peers.filter()) {
                ctx.store
                    .timing_histograms(range, filter, &mut read_timing)?;
            }
            attributed_buckets(ctx.store, &calendar, range, peers.filter(), filter)?
        } else {
            ctx.store
                .timing_histograms(range, peers.filter(), read_timing)?;
            // Models only consume totals. Avoid reading session identities
            // and last activity for fully retained dates.
            if let Some(groups) = complete_groups(ctx.store, &calendar, range, peers.filter())? {
                groups
            } else {
                heavy_buckets(ctx.store, &calendar, range, peers.filter())?
            }
        }
    } else {
        BTreeMap::new()
    };
    peers.add_buckets(ctx, &calendar, range, None, &mut entries, false)?;
    for (key, bucket) in entries {
        let stats = models
            .entry((key.harness, ServiceTier::identity(&key.model).into_owned()))
            .or_default();
        stats.totals.add(bucket.totals);
        stats
            .billing
            .entry(key.model)
            .or_default()
            .add(bucket.totals);
    }

    if !models.is_empty() {
        // A rated session may contain more than one spelling of the same model.
        let mut seen = HashSet::new();
        for (range, filter) in crate::analytics::local_ranges(&peers, range, peers.filter()) {
            ctx.store
                .for_each_model_rating(range, filter, |harness, model, id, rating| {
                    let key = (harness, ServiceTier::identity(&model).into_owned());
                    if let Some(stats) = models.get_mut(&key) {
                        if seen.insert((key, id)) {
                            stats.rated += 1;
                            stats.thumbs_up += u64::from(rating == 1);
                        }
                    }
                })?;
        }
    }

    let mut result: Vec<_> = models
        .into_iter()
        .map(|((harness, model), mut stats)| {
            let mut provenance = None;
            let mut mixed = false;
            let mut parts = Vec::new();
            for (key, totals) in std::mem::take(&mut stats.billing) {
                let current = ctx.store.current_price_source(harness, &key);
                mixed |= provenance.as_ref().is_some_and(|p| p != &current);
                provenance = Some(current.clone());
                parts.push(ModelBilling {
                    model: key,
                    requests: totals.requests,
                    cost_usd: totals.cost,
                    estimated_cost_usd: totals.estimated_cost,
                    unpriced_requests: totals.unpriced,
                    price_source: current.0,
                    price_from: current.1,
                });
            }
            let mut row = stats.stats(model, harness);
            if let Some((source, from)) = provenance.filter(|_| !mixed) {
                row.price_source = Some(source);
                row.price_from = from;
            }
            if parts.iter().any(|p| p.model != row.model) {
                row.billing = Some(parts);
            }
            row
        })
        .collect();
    result.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| a.model.cmp(&b.model))
            .then_with(|| a.harness.cmp(&b.harness))
    });
    Ok(result)
}
