// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::BTreeMap;
use std::io::{BufReader, Read};

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::Value;
use tokencup_model::ServiceTier;

use crate::{ContextTier, Entry, ModelPrice, PriceTable};

// Listed in precedence order for models priced by more than one provider.
const PROVIDERS: &[&str] = &[
    "anthropic",
    "openai",
    "google",
    "moonshotai",
    "xiaomi",
    "deepseek",
    "zhipuai",
    "minimax",
    "xai",
    "mistral",
    "alibaba",
];
pub(crate) const MAX_CATALOG_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Deserialize)]
struct Provider {
    models: BTreeMap<String, Model>,
}

#[derive(Deserialize)]
struct Model {
    cost: Option<Cost>,
    experimental: Option<Value>,
}

#[derive(Deserialize)]
struct Cost {
    input: f64,
    output: f64,
    #[serde(default)]
    cache_read: f64,
    #[serde(default)]
    cache_write: f64,
    cache_write_1h: Option<f64>,
    #[serde(default)]
    tiers: Vec<Tier>,
    context_over_200k: Option<TierRates>,
}

#[derive(Deserialize)]
struct Tier {
    tier: TierCondition,
    #[serde(flatten)]
    rates: TierRates,
}

#[derive(Deserialize)]
struct TierCondition {
    #[serde(rename = "type")]
    kind: String,
    size: Option<u64>,
    name: Option<Value>,
}

#[derive(Deserialize)]
struct TierRates {
    input: Option<f64>,
    output: Option<f64>,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
    cache_write_1h: Option<f64>,
}

impl TierRates {
    fn at(self, above_input_tokens: u64) -> ContextTier {
        ContextTier {
            above_input_tokens,
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
            cache_write_1h: self.cache_write_1h,
        }
    }
}

impl TierRates {
    /// A truncated experimental row must not turn paid tokens into free tokens.
    fn service(&self, base: &Cost) -> Option<ModelPrice> {
        let required = |rate: Option<f64>, normal: f64| rate.or((normal == 0.0).then_some(0.0));
        let price = ModelPrice {
            input: self.input.filter(|x| *x > 0.0)?,
            output: self.output.filter(|x| *x > 0.0)?,
            cache_read: required(self.cache_read, base.cache_read)?,
            cache_write: required(self.cache_write, base.cache_write)?,
            cache_write_1h: self.cache_write_1h,
            context_tiers: None,
        };
        price.validate().ok()?;
        Some(price)
    }
}

/// v1 exposes the mode's text prices separately from context overrides.
/// Propagate a single proportional change only when every published rate agrees.
/// A mode's own explicit context overrides take precedence.
fn inherit_context(base: &ModelPrice, mode: &mut ModelPrice) {
    let Some(tiers) = base.context_tiers.as_ref() else {
        return;
    };
    if mode.context_tiers.is_some() || base.input <= 0.0 {
        return;
    }
    let factor = mode.input / base.input;
    let same = |a: f64, b: f64| (a * factor - b).abs() <= 1e-9;
    if !factor.is_finite()
        || !same(base.output, mode.output)
        || !same(base.cache_read, mode.cache_read)
        || !same(base.cache_write, mode.cache_write)
        || base
            .cache_write_1h
            .zip(mode.cache_write_1h)
            .is_some_and(|(a, b)| !same(a, b))
    {
        return;
    }
    let scale = |v: f64| v * factor;
    mode.context_tiers = Some(
        tiers
            .iter()
            .map(|tier| ContextTier {
                above_input_tokens: tier.above_input_tokens,
                input: tier.input.map(scale),
                output: tier.output.map(scale),
                cache_read: tier.cache_read.map(scale),
                cache_write: tier.cache_write.map(scale),
                cache_write_1h: tier.cache_write_1h.map(scale),
            })
            .collect(),
    );
}

impl From<Cost> for ModelPrice {
    fn from(cost: Cost) -> Self {
        let mut tiers: Vec<_> = cost
            .tiers
            .into_iter()
            .filter(|tier| tier.tier.kind == "context")
            .filter_map(|tier| Some(tier.rates.at(tier.tier.size?)))
            .collect();
        if tiers.is_empty() {
            tiers.extend(cost.context_over_200k.map(|rates| rates.at(200_000)));
        }
        tiers.sort_by_key(|tier| tier.above_input_tokens);
        Self {
            input: cost.input,
            output: cost.output,
            cache_read: cost.cache_read,
            cache_write: cost.cache_write,
            cache_write_1h: cost.cache_write_1h,
            context_tiers: (!tiers.is_empty()).then_some(tiers),
        }
    }
}

impl PriceTable {
    /// Build a price table from a models.dev API JSON response.
    pub fn from_models_dev(reader: impl Read) -> Result<Self> {
        let mut providers: BTreeMap<String, Provider> =
            serde_json::from_reader(BufReader::new(reader.take(MAX_CATALOG_BYTES + 1)))
                .context("parse models.dev prices")?;
        let mut table = Self::default();
        for provider in PROVIDERS.iter().filter_map(|id| providers.remove(*id)) {
            for (id, model) in provider.models {
                if let Some(cost) = model.cost {
                    let key = ServiceTier::qualify(id.clone(), None);
                    if table.0.contains_key(&key) {
                        continue;
                    }
                    let mut modes = Vec::new();
                    // The public models.dev v1 feed supplies experimental.modes.<name>.cost.
                    // Ignore unknown or incomplete variants without losing the standard row.
                    if let Some(values) = model
                        .experimental
                        .as_ref()
                        .and_then(|v| v.get("modes"))
                        .and_then(Value::as_object)
                    {
                        for (name, mode) in values {
                            let Some(tier) = ServiceTier::from_name(name) else {
                                continue;
                            };
                            let Some(rates) = mode.get("cost") else {
                                continue;
                            };
                            let Ok(row) = serde_json::from_value::<TierRates>(rates.clone()) else {
                                continue;
                            };
                            if let Some(mut price) = row.service(&cost) {
                                if let Ok(explicit) = serde_json::from_value::<Cost>(rates.clone())
                                {
                                    price.context_tiers = ModelPrice::from(explicit).context_tiers;
                                }
                                modes.push((tier, price));
                            }
                        }
                    }
                    for item in cost.tiers.iter().filter(|row| row.tier.kind == "service") {
                        let Some(tier) = item
                            .tier
                            .name
                            .as_ref()
                            .and_then(Value::as_str)
                            .and_then(ServiceTier::from_name)
                        else {
                            continue;
                        };
                        if let Some(price) = item.rates.service(&cost) {
                            modes.push((tier, price));
                        }
                    }
                    let base = ModelPrice::from(cost);
                    for (tier, mut price) in modes {
                        if tier == ServiceTier::Standard {
                            continue;
                        }
                        inherit_context(&base, &mut price);
                        let variant = ServiceTier::qualify(id.clone(), Some(tier));
                        if variant.len() <= 512 && price.validate().is_ok() {
                            table.0.entry(variant).or_insert(Entry::Price(price));
                        }
                    }
                    table.0.insert(key, Entry::Price(base));
                }
            }
        }
        ensure!(
            !table.0.is_empty(),
            "models.dev response has no usable prices"
        );

        let aliases: BTreeMap<String, Option<String>> =
            serde_json::from_str(include_str!("../data/harness-models.json"))
                .context("parse compiled-in harness model aliases")?;
        for (id, target) in aliases {
            let entry = match target {
                Some(target) if table.0.contains_key(&target) => Entry::Alias(target),
                Some(_) => continue,
                None => Entry::Unpriced,
            };
            table.0.entry(id).or_insert(entry);
        }
        table.validate()?;
        Ok(table)
    }
}
