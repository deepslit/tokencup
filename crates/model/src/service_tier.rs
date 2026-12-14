//! Exact billing identity used by local rollups, model prices and sync.
//! Keep the terminal markers in sync with apps/desktop/src/lib/modelTier.ts.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceTier {
    Standard,
    Fast,
    Ultrafast,
    Flex,
    FastRequested,
    UltrafastRequested,
}

impl ServiceTier {
    const RAW: &str = " [Raw]";
    const ALL: [Self; 6] = [
        Self::Standard,
        Self::Fast,
        Self::Ultrafast,
        Self::Flex,
        Self::FastRequested,
        Self::UltrafastRequested,
    ];

    /// OpenAI response tier or a catalog's explicit service tier.
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.trim();
        if name.eq_ignore_ascii_case("fast") || name.eq_ignore_ascii_case("priority") {
            Some(Self::Fast)
        } else if name.eq_ignore_ascii_case("ultrafast") {
            Some(Self::Ultrafast)
        } else if name.eq_ignore_ascii_case("standard") || name.eq_ignore_ascii_case("default") {
            Some(Self::Standard)
        } else if name.eq_ignore_ascii_case("flex") {
            Some(Self::Flex)
        } else {
            None
        }
    }

    /// A configuration is evidence of intent only. Unspecified or automatic is unknown.
    pub fn requested(name: &str) -> Option<Self> {
        match Self::from_name(name)? {
            Self::Fast => Some(Self::FastRequested),
            Self::Ultrafast => Some(Self::UltrafastRequested),
            _ => None,
        }
    }

    /// Claude's usage.speed is independent of its service_tier.
    pub fn claude_speed(speed: &str) -> Option<Self> {
        if speed.eq_ignore_ascii_case("fast") {
            Some(Self::Fast)
        } else if speed.eq_ignore_ascii_case("standard") {
            Some(Self::Standard)
        } else {
            None
        }
    }

    pub fn suffix(self) -> &'static str {
        match self {
            Self::Standard => " [Standard]",
            Self::Fast => " [Fast]",
            Self::Ultrafast => " [Ultrafast]",
            Self::Flex => " [Flex]",
            Self::FastRequested => " [Fast?]",
            Self::UltrafastRequested => " [Ultrafast?]",
        }
    }

    /// Accept untrusted vendor identifiers once, at the ingestion boundary.
    pub fn qualify(mut raw: String, tier: Option<Self>) -> String {
        if let Some(tier) = tier {
            raw.push_str(tier.suffix());
        } else if raw.ends_with(']') && Self::split(&raw).0 != raw {
            raw.push_str(Self::RAW);
        }
        raw
    }

    /// Key of the row this usage is listed, grouped and filtered under.
    /// Unmarked and Standard usage share a row. So do requested and confirmed
    /// usage of one accelerated mode.
    pub fn identity(key: &str) -> std::borrow::Cow<'_, str> {
        let (base, tier) = Self::split(key);
        match tier {
            Some(Self::Standard) => Self::qualify(base.into(), None).into(),
            Some(Self::FastRequested) => Self::qualify(base.into(), Some(Self::Fast)).into(),
            Some(Self::UltrafastRequested) => {
                Self::qualify(base.into(), Some(Self::Ultrafast)).into()
            }
            _ => key.into(),
        }
    }

    pub fn is_requested(self) -> bool {
        matches!(self, Self::FastRequested | Self::UltrafastRequested)
    }

    /// Key inside the quota fit. A requested mode costs the Standard rate and a
    /// confirmed one its own, so a dollar of each uses a different share of the quota.
    pub fn quota_key(key: &str) -> std::borrow::Cow<'_, str> {
        match Self::split(key).1 {
            Some(Self::Standard) => Self::identity(key),
            _ => key.into(),
        }
    }

    /// The model itself, whatever its mode. For answers about which model was
    /// used, and for counting models.
    pub fn base_key(key: &str) -> String {
        Self::qualify(Self::split(key).0.into(), None)
    }

    /// Stored keys of a row, for filters. Accepts any of them, so old links work.
    pub fn aliases(key: &str) -> Vec<String> {
        let (base, tier) = Self::split(key);
        let tiers: &[Option<Self>] = match tier {
            None | Some(Self::Standard) => &[None, Some(Self::Standard)],
            Some(Self::Fast | Self::FastRequested) => {
                &[Some(Self::Fast), Some(Self::FastRequested)]
            }
            Some(Self::Ultrafast | Self::UltrafastRequested) => {
                &[Some(Self::Ultrafast), Some(Self::UltrafastRequested)]
            }
            Some(Self::Flex) => &[Some(Self::Flex)],
        };
        tiers
            .iter()
            .map(|tier| Self::qualify(base.into(), *tier))
            .collect()
    }

    /// Stored keys of a model in every mode.
    pub fn all_modes(key: &str) -> Vec<String> {
        let base = Self::split(key).0;
        std::iter::once(None)
            .chain(Self::ALL.map(Some))
            .map(|tier| Self::qualify(base.into(), tier))
            .collect()
    }

    pub fn split(key: &str) -> (&str, Option<Self>) {
        if key.ends_with(']') {
            for tier in Self::ALL {
                if let Some(raw) = key.strip_suffix(tier.suffix()).filter(|s| !s.is_empty()) {
                    return (raw, Some(tier));
                }
            }
            if let Some(raw) = key.strip_suffix(Self::RAW) {
                return (raw, None);
            }
        }
        (key, None)
    }
}

#[cfg(test)]
mod tests {
    use super::ServiceTier as Tier;

    #[test]
    fn filters_round_trip_literal_and_marked_keys() {
        for base in ["demo", "demo [Fast]", "demo [Raw]"] {
            for tier in Tier::ALL.into_iter().map(Some).chain([None]) {
                let key = Tier::qualify(base.into(), tier);
                let aliases = Tier::aliases(&key);
                assert!(aliases.contains(&key));
                for alias in aliases {
                    assert_eq!(Tier::identity(&alias), Tier::identity(&key));
                }
            }
        }
    }

    #[test]
    fn rows_quota_keys_and_models_split_differently() {
        for (key, row, quota) in [
            ("demo", "demo", "demo"),
            ("demo [Standard]", "demo", "demo"),
            ("demo [Fast?]", "demo [Fast]", "demo [Fast?]"),
            ("demo [Fast]", "demo [Fast]", "demo [Fast]"),
            ("demo [Ultrafast?]", "demo [Ultrafast]", "demo [Ultrafast?]"),
            ("demo [Flex]", "demo [Flex]", "demo [Flex]"),
        ] {
            assert_eq!(Tier::identity(key), row);
            assert_eq!(Tier::quota_key(key), quota);
            assert_eq!(Tier::base_key(key), "demo");
            assert!(Tier::all_modes("demo [Fast]").contains(&key.to_owned()));
        }
        let literal = "demo [Fast] [Raw]";
        assert_eq!(Tier::identity("demo [Fast] [Standard]"), literal);
        assert_eq!(Tier::quota_key("demo [Fast] [Standard]"), literal);
        assert_eq!(Tier::base_key("demo [Fast] [Fast?]"), literal);
        assert_eq!(
            Tier::aliases("demo [Fast?]"),
            ["demo [Fast]", "demo [Fast?]"]
        );
        assert_eq!(
            Tier::aliases("demo [Standard]"),
            ["demo", "demo [Standard]"]
        );
    }

    #[test]
    fn vendor_identifiers_never_select_a_tier_themselves() {
        for raw in [
            "model-fast",
            "vendor/priority",
            "opus[1m]",
            "custom [Fast]",
            "x [Raw]",
            "模型 [Fast?]",
        ] {
            for tier in Tier::ALL.into_iter().map(Some).chain([None]) {
                let key = Tier::qualify(raw.into(), tier);
                assert_eq!(Tier::split(&key), (raw, tier));
            }
        }
        assert_eq!(Tier::requested("priority"), Some(Tier::FastRequested));
        assert_eq!(Tier::from_name("priority"), Some(Tier::Fast));
        assert_eq!(Tier::from_name("auto"), None);
        assert_eq!(Tier::claude_speed("priority"), None);
    }
}
