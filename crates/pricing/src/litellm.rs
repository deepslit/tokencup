use std::collections::BTreeMap;
use std::io::{BufReader, Read};

use anyhow::{ensure, Context, Result};

use crate::{ContextTier, Entry, ModelPrice, PriceTable};

const INPUT: &str = "input_cost_per_token";
const OUTPUT: &str = "output_cost_per_token";
const READ: &str = "cache_read_input_token_cost";
const WRITE: &str = "cache_creation_input_token_cost";
const WRITE_1H: &str = "cache_creation_input_token_cost_above_1hr";

impl PriceTable {
    pub fn from_litellm(reader: impl Read) -> Result<Self> {
        let raw: BTreeMap<String, serde_json::Value> = serde_json::from_reader(BufReader::new(
            reader.take(crate::models_dev::MAX_CATALOG_BYTES + 1),
        ))
        .context("parse LiteLLM prices")?;
        let mut table = Self::default();
        // Native rows win over namespaced rows, which may carry relay rates.
        let mut rows = raw.into_iter().collect::<Vec<_>>();
        // Use Vertex AI's standard Gemini rates only after direct Google rows.
        rows.sort_by_key(|(id, _)| (id.starts_with("vertex_ai/"), id.contains('/')));
        for (id, entry) in rows {
            let Some(fields) = entry.as_object() else {
                continue;
            };
            let rate = |name: &str| fields.get(name)?.as_f64().map(|rate| rate * 1e6);
            let (Some(input), Some(output)) = (rate(INPUT), rate(OUTPUT)) else {
                continue;
            };
            if id == "sample_spec"
                || fields
                    .get("mode")
                    .and_then(|m| m.as_str())
                    .is_some_and(|mode| {
                        !matches!(mode, "chat" | "responses" | "completion" | "embedding")
                    })
            {
                continue;
            }
            let id = match id.split_once('/') {
                Some((vendor, model)) => {
                    let vendor = match vendor {
                        "gemini" => "google",
                        "vertex_ai" if model.starts_with("gemini-") && !model.contains('/') => {
                            "google"
                        }
                        "moonshot" => "moonshotai",
                        "zai" => "zhipuai",
                        "dashscope" => "alibaba",
                        vendor => vendor,
                    };
                    if Self::vendor(model) != Some(vendor) {
                        continue;
                    }
                    model.to_owned()
                }
                None => id,
            };
            let all_rates = [INPUT, OUTPUT, READ, WRITE, WRITE_1H];
            let bounds: std::collections::BTreeSet<u64> = fields
                .keys()
                .filter_map(|key| {
                    let (base, suffix) = key.split_once("_above_")?;
                    if !all_rates.contains(&base) {
                        return None;
                    }
                    suffix
                        .trim_end_matches("_tokens")
                        .strip_suffix('k')?
                        .parse::<u64>()
                        .ok()?
                        .checked_mul(1_000)
                })
                .collect();
            let tiers = bounds
                .into_iter()
                .map(|above_input_tokens| {
                    let at = |name| {
                        let prefix = format!("{name}_above_{}k", above_input_tokens / 1_000);
                        rate(&prefix).or_else(|| rate(&format!("{prefix}_tokens")))
                    };
                    ContextTier {
                        above_input_tokens,
                        input: at(INPUT),
                        output: at(OUTPUT),
                        cache_read: at(READ),
                        cache_write: at(WRITE),
                        cache_write_1h: at(WRITE_1H),
                    }
                })
                .collect::<Vec<_>>();
            let price = ModelPrice {
                input,
                output,
                cache_read: rate(READ).unwrap_or_default(),
                cache_write: rate(WRITE).unwrap_or_default(),
                cache_write_1h: rate(WRITE_1H),
                context_tiers: (!tiers.is_empty()).then_some(tiers),
            };
            if price.validate().is_ok() {
                table
                    .0
                    .entry(Self::public_key(&id))
                    .or_insert(Entry::Price(price));
            }
        }
        ensure!(!table.0.is_empty(), "LiteLLM response has no usable prices");
        table.validate()?;
        Ok(table)
    }
}
