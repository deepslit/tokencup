//! Offline model pricing and optional models.dev refresh.

mod catalog;
mod fetch;
mod litellm;
mod lookup;
mod models_dev;
pub mod schedule;

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::OnceLock;

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use tokencup_model::{Harness, Pricer, TokenCounts};

pub use catalog::{PriceBook, ResolvedPrice};
#[cfg(feature = "net")]
pub use fetch::{fetch_models_dev, PublicFetcher};
pub use fetch::{fetch_snapshot, fetch_snapshot_for, CatalogFetcher, CatalogSource, PriceSnapshot};

const MAX_CACHE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_MODELS: usize = 16_384;

/// USD per million tokens. Cache rates omitted from JSON default to zero.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelPrice {
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_1h: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tiers: Option<Vec<ContextTier>>,
}

/// Whole-request rates for prompts strictly above `above_input_tokens`.
/// A missing rate inherits the corresponding base price.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextTier {
    pub above_input_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_1h: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum Entry {
    Price(ModelPrice),
    Alias(String),
    Unpriced,
}

/// An offline model price catalog. JSON rows are rates, aliases, or null for
/// recognized IDs with no public rate.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PriceTable(BTreeMap<String, Entry>);

impl PriceTable {
    pub fn bundled() -> Self {
        static BUNDLED: OnceLock<PriceTable> = OnceLock::new();
        BUNDLED
            .get_or_init(|| {
                serde_json::from_str(include_str!("../data/prices.json"))
                    .expect("compiled-in price snapshot must be valid JSON")
            })
            .clone()
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let file =
            File::open(path).with_context(|| format!("open prices at {}", path.display()))?;
        ensure!(
            file.metadata()?.len() <= MAX_CACHE_BYTES,
            "price cache exceeds its size limit"
        );
        let table: Self = serde_json::from_reader(BufReader::new(file.take(MAX_CACHE_BYTES + 1)))
            .with_context(|| format!("parse prices at {}", path.display()))?;
        table.validate()?;
        Ok(table)
    }

    /// Replace the file atomically using a temporary file in the same directory.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        self.validate()?;
        let path = path.as_ref();
        let parent = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        {
            let mut writer = BufWriter::new(file.as_file_mut());
            serde_json::to_writer_pretty(&mut writer, self)?;
            writer.write_all(b"\n")?;
            writer.flush()?;
        }
        file.as_file().sync_all()?;
        file.persist(path)
            .with_context(|| format!("save prices at {}", path.display()))?;
        Ok(())
    }

    /// Replace entire rows by model ID. Aliases use the current target rates.
    pub fn merge_overrides(&mut self, user_prices: Self) {
        self.0.extend(user_prices.0);
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.0.len() <= MAX_MODELS,
            "price table has too many entries"
        );
        for (id, entry) in &self.0 {
            ensure!(
                !id.trim().is_empty() && id.len() <= 512,
                "invalid model ID in price table"
            );
            if let Entry::Price(price) = entry {
                price
                    .validate()
                    .with_context(|| format!("price for {id}"))?;
            }
        }
        Ok(())
    }
}

impl FromIterator<(String, ModelPrice)> for PriceTable {
    fn from_iter<T: IntoIterator<Item = (String, ModelPrice)>>(prices: T) -> Self {
        Self(
            prices
                .into_iter()
                .map(|(id, price)| (id, Entry::Price(price)))
                .collect(),
        )
    }
}

impl ModelPrice {
    pub fn validate(&self) -> Result<()> {
        validate_rates([
            Some(self.input),
            Some(self.output),
            Some(self.cache_read),
            Some(self.cache_write),
            self.cache_write_1h,
        ])?;
        if let Some(tiers) = &self.context_tiers {
            for tier in tiers {
                validate_rates([
                    tier.input,
                    tier.output,
                    tier.cache_read,
                    tier.cache_write,
                    tier.cache_write_1h,
                ])?;
            }
        }
        Ok(())
    }
}

fn validate_rates(rates: [Option<f64>; 5]) -> Result<()> {
    ensure!(
        rates
            .into_iter()
            .flatten()
            .all(|rate| rate.is_finite() && rate >= 0.0),
        "rates must be finite and nonnegative"
    );
    Ok(())
}

impl Pricer for PriceTable {
    fn cost_usd(&self, harness: Harness, model: &str, tokens: &TokenCounts) -> Option<f64> {
        let (_, price) = self
            .lookup(harness, model)
            .or_else(|| self.estimate(harness, model))?;
        Some(price.cost(tokens))
    }

    fn cache_savings_usd(
        &self,
        harness: Harness,
        model: &str,
        tokens: &TokenCounts,
    ) -> Option<f64> {
        let (_, price) = self
            .lookup(harness, model)
            .or_else(|| self.estimate(harness, model))?;
        Some(price.savings(tokens))
    }

    fn price_source(
        &self,
        harness: Harness,
        model: &str,
    ) -> Option<(tokencup_model::PriceSource, Option<String>)> {
        Some(self.resolve_price(harness, model).provenance())
    }
}

struct Rates {
    input: f64,
    output: f64,
    cache_read: f64,
    cache_write: f64,
    cache_write_1h: f64,
}

impl ModelPrice {
    // Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
    // Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.
    pub fn cost(&self, tokens: &TokenCounts) -> f64 {
        let rates = self.rates(tokens);
        (tokens.input as f64 * rates.input
            + tokens.output as f64 * rates.output
            + tokens.cache_read as f64 * rates.cache_read
            + tokens.cache_write as f64 * rates.cache_write
            + tokens.cache_write_1h as f64 * rates.cache_write_1h)
            / 1_000_000.0
    }

    pub fn savings(&self, tokens: &TokenCounts) -> f64 {
        let rates = self.rates(tokens);
        tokens.cache_read as f64 * (rates.input - rates.cache_read) / 1_000_000.0
    }

    fn rates(&self, tokens: &TokenCounts) -> Rates {
        let prompt_tokens = tokens
            .input
            .saturating_add(tokens.cache_read)
            .saturating_add(tokens.cache_write)
            .saturating_add(tokens.cache_write_1h);
        let tier = self.context_tiers.as_ref().and_then(|tiers| {
            tiers
                .iter()
                .filter(|tier| prompt_tokens > tier.above_input_tokens)
                .max_by_key(|tier| tier.above_input_tokens)
        });
        let cache_write = tier
            .and_then(|tier| tier.cache_write)
            .unwrap_or(self.cache_write);
        let cache_write_1h = tier
            .and_then(|tier| tier.cache_write_1h)
            .or(self.cache_write_1h)
            .unwrap_or(cache_write * 1.6);
        Rates {
            input: tier.and_then(|tier| tier.input).unwrap_or(self.input),
            output: tier.and_then(|tier| tier.output).unwrap_or(self.output),
            cache_read: tier
                .and_then(|tier| tier.cache_read)
                .unwrap_or(self.cache_read),
            cache_write,
            cache_write_1h,
        }
    }
}
