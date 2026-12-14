use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use tokencup_model::{
    Harness, ManualPrice, ManualPriceInput, PriceSource, Pricer, ServiceTier, TokenCounts,
};

use crate::{Entry, ModelPrice, PriceTable};

#[derive(Debug, Default, Clone, PartialEq)]
pub struct ResolvedPrice {
    pub rates: Option<ModelPrice>,
    pub source: PriceSource,
    pub from: Option<String>,
}

impl ResolvedPrice {
    pub fn provenance(&self) -> (PriceSource, Option<String>) {
        (self.source, self.from.clone())
    }
}

impl PriceTable {
    pub fn resolve_price(&self, harness: Harness, model: &str) -> ResolvedPrice {
        if let Some((_, rates)) = self.lookup(harness, model) {
            ResolvedPrice {
                rates: Some(rates.clone()),
                source: PriceSource::Listed,
                from: None,
            }
        } else if let Some((id, rates)) = self.estimate(harness, model) {
            ResolvedPrice {
                rates: Some(rates.clone()),
                source: PriceSource::Estimated,
                from: Some(id.into()),
            }
        } else {
            ResolvedPrice::default()
        }
    }

    pub(crate) fn fill_missing(&mut self, backup: Self) {
        let primary_keys: HashSet<_> = self
            .0
            .iter()
            .filter(|(_, entry)| !matches!(entry, Entry::Unpriced))
            .map(|(id, _)| Self::public_identity(id))
            .collect();
        for (id, entry) in backup.0 {
            if !primary_keys.contains(&Self::public_identity(&id)) {
                self.0.insert(id, entry);
            }
        }
    }

    /// Update the vendors represented in the bundled catalog and retain existing
    /// rows (including aliases and explicit unpriced markers) on partial responses.
    pub fn refresh_bundled(&mut self, fetched: Self) {
        let vendors: HashSet<_> = self.0.keys().filter_map(|id| Self::vendor(id)).collect();
        for (id, entry) in fetched.0 {
            if !matches!(entry, Entry::Price(_))
                || !Self::vendor(&id).is_some_and(|v| vendors.contains(v))
            {
                continue;
            }
            if !matches!(self.0.get(&id), Some(Entry::Alias(_) | Entry::Unpriced)) {
                self.0.insert(id, entry);
            }
        }
    }
}

impl From<&ManualPriceInput> for ModelPrice {
    fn from(p: &ManualPriceInput) -> Self {
        Self {
            input: p.input_per_m,
            output: p.output_per_m,
            cache_read: p.cache_read_per_m.unwrap_or_default(),
            cache_write: p.cache_write_per_m.unwrap_or_default(),
            ..Self::default()
        }
    }
}

/// Effective catalog and exact manual overrides, with a bounded model lookup cache.
pub struct PriceBook {
    table: PriceTable,
    manual: HashMap<(Option<Harness>, String), ModelPrice>,
    resolved: Mutex<HashMap<Harness, HashMap<String, Arc<ResolvedPrice>>>>,
}

impl PriceBook {
    pub fn new(table: PriceTable, manual: &[ManualPrice]) -> Self {
        Self {
            table,
            manual: manual
                .iter()
                .map(|p| {
                    (
                        (p.harness, Self::manual_key(&p.model)),
                        ModelPrice::from(&p.price),
                    )
                })
                .collect(),
            resolved: Mutex::default(),
        }
    }

    pub fn manual_key(model: &str) -> String {
        model.trim().to_ascii_lowercase()
    }

    fn manual_rates(&self, harness: Harness, model: &str) -> Option<&ModelPrice> {
        let key = Self::manual_key(model);
        self.manual
            .get(&(Some(harness), key.clone()))
            .or_else(|| self.manual.get(&(None, key)))
    }

    fn resolve_uncached(&self, harness: Harness, model: &str) -> ResolvedPrice {
        let (base, tier) = ServiceTier::split(model);
        if let Some(rates) = self.manual_rates(harness, model).or_else(|| {
            // An exact price on the requested key wins above. Otherwise both
            // are the standard rate.
            tier.is_some_and(|t| t == ServiceTier::Standard || t.is_requested())
                .then(|| self.manual_rates(harness, base))
                .flatten()
        }) {
            return ResolvedPrice {
                rates: Some(rates.clone()),
                source: PriceSource::Manual,
                from: None,
            };
        }
        let public = self.table.resolve_price(harness, model);
        if public.source != PriceSource::Listed {
            let slower = [tier.map(|_| base), crate::lookup::without_speed(base)];
            for model in slower.into_iter().flatten() {
                if let Some(rates) = self.manual_rates(harness, model) {
                    return ResolvedPrice {
                        rates: Some(rates.clone()),
                        source: PriceSource::Estimated,
                        from: Some(model.into()),
                    };
                }
            }
        }
        public
    }

    pub fn resolve(&self, harness: Harness, model: &str) -> Arc<ResolvedPrice> {
        if let Some(price) = self
            .resolved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&harness)
            .and_then(|cache| cache.get(model))
            .cloned()
        {
            return price;
        }
        let price = Arc::new(self.resolve_uncached(harness, model));
        let mut cache = self.resolved.lock().unwrap_or_else(PoisonError::into_inner);
        let cache = cache.entry(harness).or_default();
        if cache.len() >= 2_048 {
            cache.clear();
        }
        cache.insert(model.into(), Arc::clone(&price));
        price
    }
}

impl Pricer for PriceBook {
    fn cost_usd(&self, harness: Harness, model: &str, tokens: &TokenCounts) -> Option<f64> {
        Some(self.resolve(harness, model).rates.as_ref()?.cost(tokens))
    }

    fn cache_savings_usd(
        &self,
        harness: Harness,
        model: &str,
        tokens: &TokenCounts,
    ) -> Option<f64> {
        Some(self.resolve(harness, model).rates.as_ref()?.savings(tokens))
    }

    fn price_source(&self, harness: Harness, model: &str) -> Option<(PriceSource, Option<String>)> {
        Some(self.resolve(harness, model).provenance())
    }
}
