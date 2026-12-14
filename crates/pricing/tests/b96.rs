use tokencup_model::{
    Harness, ManualPrice, ManualPriceInput, PriceError, PriceSource, PriceTableSource,
};
use tokencup_pricing::schedule::{Schedule, DAY_MS};
use tokencup_pricing::{
    fetch_snapshot, CatalogFetcher, CatalogSource, ModelPrice, PriceBook, PriceTable,
};

const PRIMARY: &[u8] = include_bytes!("../../../fixtures/pricing/b96-models-dev.json");
const BACKUP: &[u8] = include_bytes!("../../../fixtures/pricing/b96-litellm.json");

#[test]
fn estimates_only_the_closest_earlier_version_and_preserves_suffix_rules() {
    let mut table = PriceTable::bundled();
    table.merge_overrides(serde_json::from_str(r#"{"gpt-6.3-astra":null}"#).unwrap());
    for (harness, id, expected) in [
        (
            Harness::Codex,
            "openai/gpt-6.3-astra-2026-12-12-xhigh[1m]",
            "gpt-6.2-astra",
        ),
        (Harness::Claude, "claude-opus-5-6", "claude-opus-5-5"),
    ] {
        let price = table.resolve_price(harness, id);
        assert_eq!(price.source, PriceSource::Estimated);
        assert_eq!(price.from.as_deref(), Some(expected));
    }
    let table: PriceTable = [
        "gemini-3.0-pro-preview",
        "gemini-3.1-pro-preview",
        "gemini-3.2-pro",
        "gemini-3.3-pro-preview",
        "gpt-6.2-sol",
        "gpt-6.4-astra",
    ]
    .into_iter()
    .map(|id| (id.into(), ModelPrice::default()))
    .collect();
    assert_eq!(
        table
            .estimate(Harness::Gemini, "gemini-3.2-pro-preview")
            .map(|(id, _)| id),
        Some("gemini-3.1-pro-preview")
    );
    assert_eq!(table.estimate(Harness::Codex, "gpt-6.3-astra"), None);
    assert_eq!(
        table.estimate(Harness::Gemini, "openai/gemini-4.0-pro-preview"),
        None
    );
}

struct Fake {
    calls: Vec<CatalogSource>,
    primary: Result<&'static [u8], PriceError>,
    cdn: Result<&'static [u8], PriceError>,
    raw: Result<&'static [u8], PriceError>,
}

impl CatalogFetcher for Fake {
    fn get(&mut self, source: CatalogSource) -> Result<Vec<u8>, PriceError> {
        self.calls.push(source);
        match source {
            CatalogSource::ModelsDev => self.primary,
            CatalogSource::LiteLlmCdn => self.cdn,
            CatalogSource::LiteLlmRaw => self.raw,
        }
        .map(<[u8]>::to_vec)
    }
}

#[test]
fn catalog_precedence_litellm_context_rates_and_disabled_gate() {
    use CatalogSource::*;
    let mut fake = Fake {
        calls: vec![],
        primary: Ok(PRIMARY),
        cdn: Err(PriceError::Blocked),
        raw: Ok(BACKUP),
    };
    assert_eq!(
        fetch_snapshot(false, 10, &mut fake),
        Err(PriceError::Disabled)
    );
    assert!(fake.calls.is_empty());
    let catalog = fetch_snapshot(true, 11, &mut fake).unwrap();
    assert_eq!(fake.calls, [ModelsDev, LiteLlmCdn, LiteLlmRaw]);
    assert_eq!(catalog.source, PriceTableSource::ModelsDev);
    assert_eq!(
        catalog
            .rows
            .lookup(Harness::Codex, "gpt-6.3-astra")
            .unwrap()
            .1
            .input,
        8.0
    );
    let (_, price) = catalog
        .rows
        .lookup(Harness::Claude, "claude-opus-5-6")
        .unwrap();
    assert_eq!(
        (
            price.input,
            price.output,
            price.cache_read,
            price.cache_write,
            price.cache_write_1h
        ),
        (5.0, 25.0, 0.5, 6.25, Some(10.0))
    );
    let tier = &price.context_tiers.as_ref().unwrap()[0];
    assert_eq!(
        (
            tier.above_input_tokens,
            tier.input,
            tier.cache_read,
            tier.output
        ),
        (200_000, Some(10.0), Some(1.0), Some(37.5))
    );
    fake.calls.clear();
    fake.primary = Ok(b"<html>");
    fake.cdn = Ok(BACKUP);
    let fallback = fetch_snapshot(true, 12, &mut fake).unwrap();
    assert_eq!(fallback.source, PriceTableSource::Litellm);
    assert_eq!(fake.calls, [ModelsDev, LiteLlmCdn]);
    fake.cdn = Err(PriceError::Offline);
    fake.raw = Err(PriceError::Offline);
    assert_eq!(
        fetch_snapshot(true, 13, &mut fake),
        Err(PriceError::BadResponse)
    );
    fake.primary = Err(PriceError::Offline);
    assert_eq!(
        fetch_snapshot(true, 14, &mut fake),
        Err(PriceError::Offline)
    );
}

#[test]
fn scoped_manual_prices_override_public_and_family_prices() {
    let manual = |harness, input_per_m| ManualPrice {
        model: "gpt-6.3-astra".into(),
        harness,
        set_ms: 1,
        price: ManualPriceInput {
            input_per_m,
            output_per_m: 42.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
        },
    };
    let table = PriceTable::from_models_dev(PRIMARY).unwrap();
    let book = PriceBook::new(
        table.clone(),
        &[manual(None, 20.0), manual(Some(Harness::Codex), 30.0)],
    );
    for (harness, input) in [(Harness::Codex, 30.0), (Harness::Opencode, 20.0)] {
        let resolved = book.resolve(harness, "gpt-6.3-astra");
        assert_eq!(resolved.source, PriceSource::Manual);
        assert_eq!(resolved.rates.as_ref().unwrap().input, input);
    }
    assert_eq!(
        PriceBook::new(table, &[])
            .resolve(Harness::Codex, "gpt-6.3-astra")
            .source,
        PriceSource::Listed
    );
}

#[test]
fn early_lookup_retries_pause_at_a_day_and_resume_at_startup() {
    const MIN: i64 = 60_000;
    let start = 2 * DAY_MS;
    let mut schedule = Schedule::default();
    schedule.last_attempt_ms = Some(start - 9 * MIN);
    schedule.observe(Harness::Codex, "astra".into(), start, start);
    assert_eq!(schedule.next(start, true), Some(start + MIN));
    assert_eq!(schedule.next(start, false), None);
    schedule.attempted(start + MIN);
    assert_eq!(schedule.next(start + MIN, true), Some(start + 121 * MIN));
    schedule.observe(Harness::Claude, "opus".into(), start + MIN, start + MIN);
    assert_eq!(schedule.next(start + MIN, true), Some(start + 11 * MIN));
    schedule.retain(|h, _| h != Harness::Claude);
    assert_eq!(
        schedule.next(start + DAY_MS, true),
        Some(start + DAY_MS + MIN)
    );

    let now = start + 180 * MIN;
    let mut restarted = Schedule::default();
    restarted.last_attempt_ms = Some(now - 11 * MIN);
    restarted.observe(Harness::Codex, "astra".into(), start, now);
    restarted.observe(Harness::Claude, "old".into(), now - DAY_MS, now);
    assert_eq!(restarted.next(now, true), Some(now));
    restarted.retain(|_, _| false);
    assert_eq!(restarted.next(now, true), Some(now - 11 * MIN + DAY_MS));
}
