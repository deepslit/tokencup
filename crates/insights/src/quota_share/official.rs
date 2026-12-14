//! Published quota rates of accelerated Codex requests on ChatGPT plans.

use tokencup_model::ServiceTier;

/// Included usage relative to Standard on the same model: (model, Fast, Ultrafast).
/// Source: https://learn.chatgpt.com/docs/pricing, read 2026-12-13.
const MULTIPLES: &[(&str, f64, Option<f64>)] = &[
    ("gpt-6.3-astra", 2.0, None),
    ("gpt-6.2-astra", 2.0, Some(6.0)),
    ("gpt-6.2-sol", 2.0, Some(6.0)),
    ("gpt-6.1-sol", 2.5, Some(8.0)),
    ("gpt-6.1-terra", 2.5, None),
    ("gpt-6-astra", 2.5, Some(8.0)),
    ("gpt-6-sol", 2.5, None),
    ("gpt-6-luna", 2.5, None),
];

/// Same source: ChatGPT Business counts Fast at the Standard rate through
/// 2026-12-31. The page gives no time zone, so this is the end of that day in UTC.
const BUSINESS_STANDARD_UNTIL: i64 = 1_798_761_600_000;

/// How much faster this accelerated key uses the quota than Standard, for the
/// same tokens. None for other keys and for models the source does not list.
pub(super) fn multiple(key: &str) -> Option<f64> {
    let (base, tier) = ServiceTier::split(key);
    let base = base.trim().to_ascii_lowercase();
    let base = base.strip_prefix("openai/").unwrap_or(&base);
    let (_, fast, ultrafast) = MULTIPLES.iter().find(|(model, ..)| *model == base)?;
    match tier? {
        ServiceTier::Fast | ServiceTier::FastRequested => Some(*fast),
        ServiceTier::Ultrafast | ServiceTier::UltrafastRequested => *ultrafast,
        _ => None,
    }
}

/// Until when this plan counts Fast like Standard.
pub(super) fn fast_at_standard_until(vendor: &str, plan: &str) -> Option<i64> {
    (vendor == "openai" && (plan == "team" || plan.starts_with("self_serve_business")))
        .then_some(BUSINESS_STANDARD_UNTIL)
}

/// The exception names Fast only, so Ultrafast keeps its own weight.
pub(super) fn quota_key(model: &str, fast_at_standard: bool) -> std::borrow::Cow<'_, str> {
    if fast_at_standard && ServiceTier::split(model).1 == Some(ServiceTier::FastRequested) {
        ServiceTier::base_key(model).into()
    } else {
        ServiceTier::quota_key(model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiples_follow_the_exact_model_and_mode() {
        for (key, expected) in [
            ("gpt-6.3-astra [Fast?]", Some(2.0)),
            ("openai/gpt-6.3-astra [Fast]", Some(2.0)),
            ("gpt-6.3-astra [Ultrafast?]", None),
            ("gpt-6.2-sol [Ultrafast?]", Some(6.0)),
            ("gpt-6-sol [Fast?]", Some(2.5)),
            ("gpt-6-sol", None),
            ("gpt-6-sol [Standard]", None),
            ("gpt-6-sol [Flex]", None),
            ("gpt-6-sol [Fast] [Raw]", None),
            ("gpt-7 [Fast?]", None),
        ] {
            assert_eq!(multiple(key), expected, "{key}");
        }
        let end = chrono::DateTime::parse_from_rfc3339("2027-01-01T00:00:00Z").unwrap();
        assert_eq!(BUSINESS_STANDARD_UNTIL, end.timestamp_millis());
        assert!(fast_at_standard_until("openai", "team").is_some());
        // The vendor's raw "business" type is an Enterprise workspace.
        for plan in ["pro", "business", "enterprise", ""] {
            assert_eq!(fast_at_standard_until("openai", plan), None);
        }
        assert_eq!(quota_key("m [Fast?]", true), "m");
        assert_eq!(quota_key("m [Fast?]", false), "m [Fast?]");
        assert_eq!(quota_key("m [Ultrafast?]", true), "m [Ultrafast?]");
    }
}
