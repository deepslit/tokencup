// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use tokencup_model::{Harness, ServiceTier};

use crate::{Entry, ModelPrice, PriceTable};

impl PriceTable {
    /// Look up a model by exact ID, normalized ID, then longest family prefix.
    /// The returned ID identifies the row supplying the rates.
    pub fn lookup(&self, harness: Harness, model: &str) -> Option<(&str, &ModelPrice)> {
        let (model, tier) = ServiceTier::split(model);
        let (canonical, price) = self.lookup_base(harness, model)?;
        // Acceleration requested on a subscription uses the quota faster but
        // costs the standard rate. API-key billing is not identified locally.
        let Some(tier) = tier.filter(|t| *t != ServiceTier::Standard && !t.is_requested()) else {
            return Some((canonical, price));
        };
        let id = ServiceTier::qualify(canonical.to_owned(), Some(tier));
        match self.0.get_key_value(&id)? {
            (key, Entry::Price(rate)) => Some((key, rate)),
            _ => None,
        }
    }

    fn lookup_base(&self, harness: Harness, model: &str) -> Option<(&str, &ModelPrice)> {
        let cleaned = model.trim().to_ascii_lowercase();
        let query = ModelId::parse(harness, &cleaned)?;
        if let Some((key, entry)) = self.same_model(harness, &[model, &cleaned], &query) {
            return self.resolve(harness, key, entry, query.vendor);
        }
        if let Some((base, speed)) = speed_ending(&query.base) {
            return self.speed_price(harness, base, speed, query.vendor);
        }

        let (key, entry) = self
            .0
            .iter()
            .filter_map(|(key, entry)| {
                if ServiceTier::split(key).1.is_some() {
                    return None;
                }
                let cleaned = key.to_ascii_lowercase();
                let candidate = ModelId::parse(harness, &cleaned)?;
                let same_version = family_version(&candidate.base).is_none_or(|(_, earlier)| {
                    family_version(&query.base).is_some_and(|(_, version)| earlier == version)
                });
                let family = candidate.vendor == query.vendor
                    && is_own_fast_model(&candidate.base) == is_own_fast_model(&query.base)
                    && candidate.unqualified == candidate.base
                    && same_version
                    && query
                        .base
                        .strip_prefix(&candidate.base)
                        .is_some_and(|suffix| suffix.starts_with('-'));
                family.then_some((candidate.base.len(), key, entry))
            })
            .max_by_key(|(rank, _, _)| *rank)
            .map(|(_, key, entry)| (key, entry))?;
        self.resolve(harness, key, entry, query.vendor)
    }

    /// The row of this model under any spelling, never of a related one.
    fn same_model(
        &self,
        harness: Harness,
        spellings: &[&str],
        query: &ModelId<'_>,
    ) -> Option<(&String, &Entry)> {
        let parsed = |key: &str, matches: &dyn Fn(&ModelId<'_>) -> bool| {
            ServiceTier::split(key).1.is_none()
                && ModelId::parse(harness, &key.to_ascii_lowercase())
                    .is_some_and(|row| row.vendor == query.vendor && matches(&row))
        };
        spellings
            .iter()
            .copied()
            .chain([query.unqualified, query.base.as_str()])
            .filter_map(|id| self.0.get_key_value(id))
            .find(|(key, _)| parsed(key, &|_| true))
            .or_else(|| {
                self.0
                    .iter()
                    .filter(|(key, _)| parsed(key, &|row| row.base == query.base))
                    .max_by_key(|(key, _)| parsed(key, &|row| row.unqualified == row.base))
            })
    }

    /// The listed rate of the model a speed ending belongs to.
    fn speed_base(
        &self,
        harness: Harness,
        base: &str,
        vendor: Option<&'static str>,
    ) -> Option<(&str, &ModelPrice)> {
        let query = ModelId {
            unqualified: base,
            base: strip_suffixes(base).to_owned(),
            vendor,
        };
        let (key, entry) = self.same_model(harness, &[], &query)?;
        self.resolve(harness, key, entry, vendor)
    }

    /// A vendor's own row for the faster model, then its price for that mode.
    fn speed_price(
        &self,
        harness: Harness,
        base: &str,
        (ending, tier): (&str, Option<ServiceTier>),
        vendor: Option<&'static str>,
    ) -> Option<(&str, &ModelPrice)> {
        let (canonical, _) = self.speed_base(harness, base, vendor)?;
        std::iter::once(format!("{canonical}{ending}"))
            .chain(tier.map(|tier| ServiceTier::qualify(canonical.to_owned(), Some(tier))))
            .find_map(|id| match self.0.get_key_value(&id)? {
                (key, Entry::Price(rate)) => Some((key.as_str(), rate)),
                _ => None,
            })
    }

    pub fn estimate(&self, harness: Harness, model: &str) -> Option<(&str, &ModelPrice)> {
        let (model, tier) = ServiceTier::split(model);
        if tier.is_some_and(|t| t != ServiceTier::Standard && !t.is_requested()) {
            if let Some(base) = self.lookup_base(harness, model) {
                return Some(base);
            }
        }
        let cleaned = model.trim().to_ascii_lowercase();
        let query = ModelId::parse(harness, &cleaned)?;
        if is_own_fast_model(&query.base) {
            return None;
        }
        if let Some((base, _)) = speed_ending(&query.base) {
            if let Some(rate) = self.speed_base(harness, base, query.vendor) {
                return Some(rate);
            }
        }
        let vendor = query.vendor?;
        let (family, version) = family_version(&query.base)?;
        let fast = query.base.ends_with("-fast");
        self.0
            .iter()
            .filter_map(|(key, entry)| {
                if ServiceTier::split(key).1.is_some() {
                    return None;
                }
                let candidate = key.to_ascii_lowercase();
                let candidate = ModelId::parse(harness, &candidate)?;
                if candidate.vendor != Some(vendor) {
                    return None;
                }
                let (other, earlier) = family_version(&candidate.base)?;
                if earlier >= version
                    || (other != family && !(fast && family.strip_suffix("-fast") == Some(&other)))
                {
                    return None;
                }
                let Entry::Price(price) = entry else {
                    return None;
                };
                Some((
                    (
                        other == family,
                        earlier,
                        candidate.base == candidate.unqualified,
                    ),
                    key,
                    price,
                ))
            })
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, key, price)| (key.as_str(), price))
    }

    /// Canonical ID used when merging public providers. Preserve real variants.
    pub(crate) fn public_key(id: &str) -> String {
        let cleaned = id.trim().to_ascii_lowercase();
        match ModelId::parse(Harness::Unknown, &cleaned) {
            Some(model) if model.base.starts_with("claude-") => model.unqualified.replace('.', "-"),
            Some(model) => model.unqualified.to_owned(),
            None => cleaned,
        }
    }

    pub(crate) fn public_identity(id: &str) -> String {
        let (id, tier) = ServiceTier::split(id);
        let cleaned = id.trim().to_ascii_lowercase();
        let base =
            ModelId::parse(Harness::Unknown, &cleaned).map_or(cleaned.clone(), |model| model.base);
        ServiceTier::qualify(base, tier)
    }

    pub(crate) fn vendor(id: &str) -> Option<&'static str> {
        ModelId::parse(Harness::Unknown, &id.to_ascii_lowercase())?.vendor
    }

    fn resolve<'a>(
        &'a self,
        harness: Harness,
        key: &'a str,
        entry: &'a Entry,
        vendor: Option<&'static str>,
    ) -> Option<(&'a str, &'a ModelPrice)> {
        match entry {
            Entry::Price(price) => Some((key, price)),
            Entry::Alias(target) => {
                let normalized = target.to_ascii_lowercase();
                if ModelId::parse(harness, &normalized)?.vendor != vendor {
                    return None;
                }
                match self.0.get_key_value(target)? {
                    (key, Entry::Price(price)) => Some((key, price)),
                    _ => None,
                }
            }
            Entry::Unpriced => None,
        }
    }
}

/// Endings tools and vendors add to a model id for another speed of that model.
const SPEED_ENDINGS: &[(&str, Option<ServiceTier>)] = &[
    ("-fast", Some(ServiceTier::Fast)),
    ("-priority", Some(ServiceTier::Fast)),
    ("-ultrafast", Some(ServiceTier::Ultrafast)),
    ("-flex", Some(ServiceTier::Flex)),
    ("-highspeed", None),
    ("-ultraspeed", None),
];

/// Models of their own whose id contains "fast". Their price has nothing to do
/// with the model named before it.
fn is_own_fast_model(id: &str) -> bool {
    let id = id.replace('.', "-");
    ["grok-code-fast", "grok-4-fast", "grok-4-1-fast"]
        .iter()
        .any(|model| {
            id.strip_prefix(model)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
        })
}

fn speed_ending(id: &str) -> Option<(&str, (&'static str, Option<ServiceTier>))> {
    if is_own_fast_model(id) {
        return None;
    }
    SPEED_ENDINGS.iter().find_map(|&(ending, tier)| {
        let base = id.strip_suffix(ending).filter(|base| !base.is_empty())?;
        Some((base, (ending, tier)))
    })
}

/// The id a speed ending was added to.
pub(crate) fn without_speed(model: &str) -> Option<&str> {
    let model = model.trim();
    let base = speed_ending(&model.to_ascii_lowercase())?.0.len();
    model.get(..base)
}

// The number can be separated by dots, or by hyphens in Anthropic IDs.
fn family_version(id: &str) -> Option<(String, Vec<u32>)> {
    let start = id.find(|c: char| c.is_ascii_digit())?;
    let mut end = start;
    let mut version = Vec::new();
    let claude = id.starts_with("claude-");
    loop {
        let digits = id[end..].bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        version.push(id[end..end + digits].parse().ok()?);
        end += digits;
        let tail = id.as_bytes().get(end..)?;
        if !matches!(tail, [b'.', next, ..] if next.is_ascii_digit())
            && !(claude && matches!(tail, [b'-', next, ..] if next.is_ascii_digit()))
        {
            break;
        }
        end += 1;
    }
    let before = id[..start].trim_end_matches('-');
    let after = id[end..].trim_start_matches('-');
    let family = if before.is_empty() || after.is_empty() {
        format!("{before}{after}")
    } else {
        format!("{before}-{after}")
    };
    Some((family, version))
}

struct ModelId<'a> {
    unqualified: &'a str,
    base: String,
    vendor: Option<&'static str>,
}

impl<'a> ModelId<'a> {
    fn parse(harness: Harness, mut id: &'a str) -> Option<Self> {
        let mut explicit_vendor = None;
        while let Some((prefix, rest)) = id.split_once('/') {
            if prefix != "models" {
                let Some(vendor) = known_vendor(prefix) else {
                    break;
                };
                if explicit_vendor.is_some_and(|explicit| explicit != vendor) {
                    return None;
                }
                explicit_vendor = Some(vendor);
            }
            id = rest;
        }
        id = id.trim();

        let base = strip_suffixes(id);
        if matches!(base, "" | "unknown" | "null" | "none") {
            return None;
        }
        let inferred = model_vendor(base);
        if explicit_vendor.zip(inferred).is_some_and(|(a, b)| a != b) {
            return None;
        }
        let vendor = explicit_vendor.or(inferred).or(match harness {
            Harness::Claude => Some("anthropic"),
            Harness::Codex => Some("openai"),
            Harness::Antigravity | Harness::Gemini => Some("google"),
            Harness::Kimi => Some("moonshotai"),
            Harness::Grokbuild => Some("xai"),
            Harness::Dsh => Some("deepseek"),
            // Multi-vendor harnesses: rely on the model id alone.
            Harness::Opencode
            | Harness::Copilot
            | Harness::Qoder
            | Harness::Zcode
            | Harness::Codebuddy
            | Harness::CodebuddyIde
            | Harness::Workbuddy
            | Harness::Mcode
            | Harness::Pi
            | Harness::Omp
            | Harness::Unknown => None,
        });
        let base = if base.starts_with("claude-") {
            base.replace('.', "-")
        } else {
            base.to_owned()
        };
        Some(Self {
            unqualified: id,
            base,
            vendor,
        })
    }
}

const MODEL_VENDORS: &[(&str, &[&str])] = &[
    ("anthropic", &["claude-"]),
    (
        "openai",
        &["gpt-", "codex-", "o1", "o3", "o4", "text-embedding-"],
    ),
    ("google", &["gemini-", "gemma-"]),
    ("moonshotai", &["kimi-", "moonshot-", "k3", "k3."]),
    ("xiaomi", &["mimo-"]),
    ("deepseek", &["deepseek-"]),
    ("zhipuai", &["glm-", "codegeex-"]),
    ("alibaba", &["qwen", "qwq-"]),
    ("minimax", &["minimax-"]),
    ("xai", &["grok-"]),
    (
        "mistral",
        &["mistral-", "devstral-", "codestral-", "ministral-"],
    ),
];

fn known_vendor(prefix: &str) -> Option<&'static str> {
    if prefix == "kimi-code" {
        return Some("moonshotai");
    }
    MODEL_VENDORS
        .iter()
        .find_map(|(vendor, _)| (*vendor == prefix).then_some(*vendor))
}

fn model_vendor(id: &str) -> Option<&'static str> {
    MODEL_VENDORS.iter().find_map(|(vendor, prefixes)| {
        prefixes
            .iter()
            .any(|prefix| {
                if matches!(*prefix, "o1" | "o3" | "o4" | "k3") {
                    id == *prefix
                        || id
                            .strip_prefix(prefix)
                            .is_some_and(|rest| rest.starts_with('-'))
                } else {
                    id.starts_with(prefix)
                }
            })
            .then_some(*vendor)
    })
}

fn strip_suffixes(mut id: &str) -> &str {
    const SUFFIXES: &[&str] = &[
        "-low",
        "-medium",
        "-high",
        "-xhigh",
        "-max",
        "-minimal",
        "-tiered",
        "-orchestrator",
    ];
    loop {
        let next = strip_context(id)
            .or_else(|| strip_date(id))
            .or_else(|| SUFFIXES.iter().find_map(|suffix| id.strip_suffix(suffix)))
            .or_else(|| id.split_once("-tiered-").map(|(base, _)| base))
            .or_else(|| {
                id.starts_with("claude-")
                    .then(|| id.strip_suffix("-thinking"))
                    .flatten()
            });
        match next {
            Some(base) => id = base.trim_end(),
            None => return id,
        }
    }
}

fn strip_context(id: &str) -> Option<&str> {
    let (base, context) = id.strip_suffix(']')?.rsplit_once('[')?;
    let digits = context.strip_suffix(['k', 'm']).unwrap_or(context);
    (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())).then_some(base)
}

fn strip_date(id: &str) -> Option<&str> {
    let (base, suffix) = id.rsplit_once('-')?;
    if suffix.len() == 8 && suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(base);
    }
    let (base, month) = base.rsplit_once('-')?;
    let (base, year) = base.rsplit_once('-')?;
    (year.len() == 4
        && year.starts_with("20")
        && month.len() == 2
        && suffix.len() == 2
        && [year, month, suffix]
            .iter()
            .all(|part| part.bytes().all(|byte| byte.is_ascii_digit())))
    .then_some(base)
}
