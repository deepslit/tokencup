// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use tokencup_model::{Harness, Pricer, TokenCounts};
use tokencup_pricing::{ModelPrice, PriceTable};

fn price(input: f64, output: f64, cache_read: f64, cache_write: f64) -> ModelPrice {
    ModelPrice {
        input,
        output,
        cache_read,
        cache_write,
        ..ModelPrice::default()
    }
}

fn assert_usd(actual: Option<f64>, expected: f64) {
    let actual = actual.expect("expected a known model price");
    assert!((actual - expected).abs() <= 1e-9, "{actual} != {expected}");
}

#[test]
fn calculator_matches_cc_switch_on_normalized_buckets() {
    let table: PriceTable = [
        ("claude-basic".into(), price(3.0, 15.0, 0.3, 3.75)),
        ("gpt-basic".into(), price(3.0, 15.0, 0.3, 3.75)),
        ("gemini-basic".into(), price(3.0, 15.0, 0.3, 3.75)),
        ("grok-basic".into(), price(10.0, 0.0, 1.0, 0.0)),
        ("claude-precision".into(), price(0.075, 0.3, 0.01875, 0.075)),
        ("claude-4-8".into(), price(5.0, 25.0, 0.5, 6.25)),
    ]
    .into_iter()
    .collect();

    let claude = TokenCounts {
        input: 1_000,
        output: 500,
        cache_read: 200,
        cache_write: 100,
        reasoning: 50,
        ..TokenCounts::default()
    };
    assert_usd(
        table.cost_usd(Harness::Claude, "claude-basic", &claude),
        0.010935,
    );
    assert_usd(
        table.cache_savings_usd(Harness::Claude, "claude-basic", &claude),
        0.00054,
    );

    // cc-switch's Codex fixture starts with 1,000 inclusive input tokens.
    let inclusive = TokenCounts {
        input: 700,
        ..claude
    };
    for (harness, id) in [
        (Harness::Codex, "gpt-basic"),
        (Harness::Gemini, "gemini-basic"),
    ] {
        assert_usd(table.cost_usd(harness, id, &inclusive), 0.010035);
    }
    let grok = TokenCounts {
        input: 400,
        cache_read: 600,
        ..TokenCounts::default()
    };
    assert_usd(
        table.cost_usd(Harness::Unknown, "grok-basic", &grok),
        0.0046,
    );

    let tiny = TokenCounts {
        input: 1,
        output: 1,
        cache_read: 1,
        cache_write: 1,
        ..TokenCounts::default()
    };
    assert_usd(
        table.cost_usd(Harness::Claude, "claude-precision", &tiny),
        0.00000046875,
    );

    // The reference applies its multiplier to a $0.003 base cost.
    let input_only = TokenCounts {
        input: 1_000,
        ..TokenCounts::default()
    };
    assert_usd(
        table.cost_usd(Harness::Claude, "claude-basic", &input_only),
        0.003,
    );
    assert_usd(
        table
            .cost_usd(Harness::Claude, "claude-basic", &input_only)
            .map(|usd| usd * 1.5),
        0.0045,
    );

    let writes = TokenCounts {
        cache_write: 400,
        cache_write_1h: 600,
        ..TokenCounts::default()
    };
    assert_usd(
        table.cost_usd(Harness::Claude, "claude-4-8", &writes),
        0.0085,
    );
    for (output, expected) in [(1, 0.008535), (5, 0.008635)] {
        let request = TokenCounts {
            input: 2,
            output,
            ..writes
        };
        assert_usd(
            table.cost_usd(Harness::Claude, "claude-4-8", &request),
            expected,
        );
    }
}

#[test]
fn bundled_model_normalization() {
    use Harness::{Antigravity as Agy, Claude, Codex, Gemini, Kimi, Opencode};

    let table = PriceTable::bundled();
    let cases = [
        (Claude, "claude-fable-5-2", "claude-fable-5-2"),
        (Claude, "claude-haiku-5-5", "claude-haiku-5-5"),
        (Claude, "claude-opus-5-5", "claude-opus-5-5"),
        (Claude, "claude-sonnet-5-5", "claude-sonnet-5-5"),
        (Agy, "claude-sonnet-5-5-medium", "claude-sonnet-5-5"),
        (Agy, "gemini-3.8-flash-medium", "gemini-3.8-flash"),
        (Agy, "gemini-4-carbon-high", "gemini-4-carbon"),
        (Agy, "gemini-4-carbon-low", "gemini-4-carbon"),
        (Agy, "gemini-4-hydrogen-high", "gemini-4-hydrogen"),
        (Agy, "gemini-4-hydrogen-low", "gemini-4-hydrogen"),
        (Agy, "gemini-4-hydrogen-medium", "gemini-4-hydrogen"),
        (Agy, "gemini-4-hydrogen-orchestrator", "gemini-4-hydrogen"),
        (Agy, "gemini-4-hydrogen-tiered-high", "gemini-4-hydrogen"),
        (Agy, "gemini-4-hydrogen-xhigh", "gemini-4-hydrogen"),
        (Agy, "gemini-4-neon", "gemini-4-neon"),
        (Agy, "gemini-4-neon-high", "gemini-4-neon"),
        (Agy, "gemini-4-neon-low", "gemini-4-neon"),
        (Agy, "gemini-4-neon-medium", "gemini-4-neon"),
        (Agy, "gemini-4-neon-xhigh", "gemini-4-neon"),
        (Codex, "gpt-6.1-terra", "gpt-6.1-terra"),
        (Codex, "gpt-6.2-astra", "gpt-6.2-astra"),
        (Codex, "gpt-6.2-sol", "gpt-6.2-sol"),
        (Kimi, "k3.1-pro", "kimi-k3.1-pro"),
        (Kimi, "k3", "kimi-k3"),
        (Kimi, "kimi-code/k3", "kimi-k3"),
        (Claude, "k3", "kimi-k3"),
        (Claude, "kimi-code/k3", "kimi-k3"),
        (Claude, "KIMI-CODE/K3-20261203[1m]", "kimi-k3"),
        (Claude, "mimo-v2.6-pro", "mimo-v2.6-pro"),
        (
            Claude,
            "  ANTHROPIC/CLAUDE-OPUS-5.5[1M]  ",
            "claude-opus-5-5",
        ),
        (Claude, "claude-opus-5-5-20251001", "claude-opus-5-5"),
        (Claude, "claude-sonnet-5.5-thinking", "claude-sonnet-5-5"),
        (
            Claude,
            "claude-haiku-4-5-20251001",
            "claude-haiku-4-5-20251001",
        ),
        (Codex, "openai/gpt-6.2-sol-max[1m]", "gpt-6.2-sol"),
        (Codex, "gpt-6.2-sol-2026-11-06-minimal", "gpt-6.2-sol"),
        (Codex, "gpt-6.2-sol-preview", "gpt-6.2-sol"),
        (
            Codex,
            "gpt-6.2-sol-healthcare-preview",
            "gpt-6.2-sol-healthcare",
        ),
        (Gemini, "models/GEMINI-4-NEON [200K]", "gemini-4-neon"),
        (
            Opencode,
            "GOOGLE/models/GEMINI-4-HYDROGEN-TIERED-CUSTOM-BURST",
            "gemini-4-hydrogen",
        ),
        (Kimi, "moonshotai/K3.1-PRO-20261203", "kimi-k3.1-pro"),
        (Claude, "xiaomi/MIMO-V2.6-PRO", "mimo-v2.6-pro"),
    ];
    for (harness, reported, matched) in cases {
        assert_eq!(
            table.lookup(harness, reported).map(|(id, _)| id),
            Some(matched),
            "{reported}"
        );
    }

    for (harness, id) in [
        (Codex, "codex-auto-review"),
        (Claude, "made-up"),
        (Kimi, "kimi-for-coding"),
        (Kimi, "kimi-code/kimi-for-coding"),
        (Claude, "kimi-for-coding"),
        (Claude, "kimi-code/kimi-for-coding"),
        (Claude, "anthropic/k3"),
        (Claude, "anthropic/gpt-6.2-sol"),
        (Codex, "openai/claude-opus-5-5"),
        (Gemini, "google/openai/gpt-6.2-sol"),
        (Gemini, "gemini-4-neonish"),
        (Gemini, "unrecognized/gemini-4-neon"),
        (Claude, "  UNKNOWN  "),
    ] {
        assert_eq!(table.lookup(harness, id), None, "{id}");
        assert_eq!(
            table.cost_usd(harness, id, &TokenCounts::default()),
            None,
            "{id}"
        );
        assert_eq!(
            table.cache_savings_usd(harness, id, &TokenCounts::default()),
            None,
            "{id}"
        );
    }
}

#[test]
fn bundled_refresh_preserves_kimi_alias_and_updates_its_target_rates() {
    let mut bundled = PriceTable::bundled();
    let fetched = PriceTable::from_models_dev(
        br#"{"moonshotai":{"models":{
            "k3":{"cost":{"input":9.0,"output":19.0}},
            "kimi-k3":{"cost":{"input":4.0,"output":16.0}}
        }}}"#
            .as_slice(),
    )
    .unwrap();
    assert_eq!(fetched.lookup(Harness::Kimi, "k3").unwrap().0, "k3");

    bundled.refresh_bundled(fetched);

    let (id, rates) = bundled.lookup(Harness::Claude, "kimi-code/k3").unwrap();
    assert_eq!(id, "kimi-k3");
    assert_eq!((rates.input, rates.output), (4.0, 16.0));
}

#[test]
fn overrides_persist_and_take_precedence() -> anyhow::Result<()> {
    let table_dir = tempfile::tempdir()?;
    let path = table_dir.path().join("prices.json");
    let mut table = PriceTable::bundled();
    table.save(&path)?;

    let override_price = ModelPrice {
        cache_write_1h: Some(7.0),
        ..price(1.0, 2.0, 0.1, 5.0)
    };
    table.merge_overrides(
        [
            ("claude-sonnet-5-5".into(), override_price.clone()),
            ("gemini-4-neon-high".into(), override_price.clone()),
            ("openai/shared-model".into(), override_price.clone()),
        ]
        .into_iter()
        .collect(),
    );
    table.save(&path)?;
    let loaded = PriceTable::load(&path)?;
    assert_eq!(loaded, table);
    assert_eq!(
        loaded.lookup(Harness::Antigravity, "claude-sonnet-5-5-medium"),
        Some(("claude-sonnet-5-5", &override_price))
    );
    assert_eq!(
        loaded.lookup(Harness::Antigravity, "google/gemini-4-neon-high"),
        Some(("gemini-4-neon-high", &override_price))
    );
    assert_eq!(
        loaded.lookup(Harness::Codex, "openai/shared-model-preview"),
        Some(("openai/shared-model", &override_price))
    );
    assert_eq!(
        loaded.lookup(Harness::Gemini, "google/shared-model-preview"),
        None
    );
    assert_eq!(loaded.lookup(Harness::Gemini, "shared-model-preview"), None);
    let writes = TokenCounts {
        cache_write: 400,
        cache_write_1h: 600,
        ..TokenCounts::default()
    };
    assert_usd(
        loaded.cost_usd(Harness::Claude, "claude-sonnet-5-5", &writes),
        0.0062,
    );

    std::fs::write(&path, r#"{"bad":{"input":-1,"output":2}}"#)?;
    assert!(PriceTable::load(&path).is_err());
    Ok(())
}

#[test]
fn service_rates_use_the_exact_variant_and_never_contaminate_other_models() -> anyhow::Result<()> {
    use tokencup_model::{ManualPrice, ManualPriceInput, PriceSource};
    use tokencup_pricing::PriceBook;

    let bytes = include_bytes!("../../../fixtures/pricing/service-tiers.json");
    let table = PriceTable::from_models_dev(bytes.as_slice())?;
    let h = Harness::Codex;
    let main = "gpt-7-demo";
    let fast = "gpt-7-demo [Fast]";
    let requested = "gpt-7-demo [Fast?]";
    let long = TokenCounts {
        input: 300_000,
        ..TokenCounts::default()
    };
    let short = TokenCounts {
        input: 1_000,
        cache_read: 1_000,
        output: 500,
        ..TokenCounts::default()
    };
    assert_usd(table.cost_usd(h, main, &short), 0.0071);
    assert_usd(table.cost_usd(h, fast, &short), 0.0142);
    assert_usd(table.cost_usd(h, fast, &long), 2.4);
    assert_usd(
        table.cost_usd(h, "openai/gpt-7-demo [Fast]", &short),
        0.0142,
    );
    assert_usd(table.cost_usd(h, "gpt-7-demo [Standard]", &short), 0.0071);
    assert_usd(table.cost_usd(h, "gpt-7-demo [Flex]", &short), 0.00355);
    assert_usd(table.cost_usd(h, requested, &short), 0.0071);
    assert_usd(table.cache_savings_usd(h, fast, &short), 0.0038);
    assert_eq!(table.resolve_price(h, fast).source, PriceSource::Listed);
    let rate = table.resolve_price(h, "gpt-7-demo [Ultrafast]");
    assert_eq!(rate.source, PriceSource::Estimated);
    assert_eq!(rate.from.as_deref(), Some(main));
    // A requested mode has the standard rate and its source, not a guess.
    for (model, requested) in [
        (main, requested),
        (main, "gpt-7-demo [Ultrafast?]"),
        ("gpt-8-demo", "gpt-8-demo [Fast?]"),
        ("no-such-model", "no-such-model [Fast?]"),
    ] {
        assert_eq!(
            table.resolve_price(h, requested),
            table.resolve_price(h, model)
        );
    }
    assert_eq!(table.estimate(h, "gpt-8-demo").unwrap().0, main);
    assert_eq!(
        table.resolve_price(h, "gpt-8-demo [Fast]").from.as_deref(),
        Some(main)
    );
    assert!(table.lookup(h, "google/gpt-7-demo [Fast]").is_none());
    assert_eq!(
        table.resolve_price(h, "no-such-model [Fast]").source,
        PriceSource::None
    );
    let manual = |name: &str, input| ManualPrice {
        model: name.into(),
        harness: Some(h),
        price: ManualPriceInput {
            input_per_m: input,
            output_per_m: 3.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
        },
        set_ms: 1,
    };
    let book = PriceBook::new(table.clone(), &[manual(main, 7.0)]);
    assert_eq!(book.resolve(h, fast).source, PriceSource::Listed);
    assert_eq!(
        book.resolve(h, "gpt-7-demo [Standard]").source,
        PriceSource::Manual
    );
    assert_eq!(book.resolve(h, requested).source, PriceSource::Manual);
    assert_usd(book.cost_usd(h, requested, &long), 2.1);
    let book = PriceBook::new(table.clone(), &[manual(main, 7.0), manual(requested, 8.0)]);
    assert_usd(book.cost_usd(h, requested, &long), 2.4);
    let book = PriceBook::new(table, &[manual(fast, 9.0)]);
    assert_eq!(book.resolve(h, fast).source, PriceSource::Manual);
    assert_usd(book.cost_usd(h, fast, &long), 2.7);
    assert_eq!(book.resolve(h, main).source, PriceSource::Listed);
    Ok(())
}

#[test]
fn a_speed_ending_never_takes_the_ordinary_price_as_listed() {
    use tokencup_model::{ManualPrice, ManualPriceInput, PriceSource};
    use tokencup_pricing::PriceBook;
    use Harness::{Claude, Codex, Grokbuild, Kimi, Mcode, Omp, Opencode};
    use PriceSource::{Estimated, Listed, None as Unpriced};

    let mut table = PriceTable::bundled();
    table.merge_overrides(
        [
            // Synthetic rates. These models are priced apart from Grok 4.
            ("grok-4".into(), price(3.0, 15.0, 0.75, 0.0)),
            ("grok-code-fast-1".into(), price(0.2, 1.5, 0.02, 0.0)),
        ]
        .into_iter()
        .collect(),
    );
    let input = |harness, model: &str| {
        let found = table.resolve_price(harness, model);
        (found.source, found.rates.map(|rates| rates.input))
    };
    for (harness, model, source, same_as) in [
        (
            Opencode,
            "gpt-6.3-astra-fast",
            Listed,
            "gpt-6.3-astra [Fast]",
        ),
        (
            Opencode,
            "openai/gpt-6.3-astra-priority",
            Listed,
            "gpt-6.3-astra [Fast]",
        ),
        (
            Opencode,
            "gpt-6.1-sol-ultrafast",
            Listed,
            "gpt-6.1-sol [Ultrafast]",
        ),
        (Opencode, "gpt-6.1-sol-flex", Listed, "gpt-6.1-sol [Flex]"),
        (
            Opencode,
            "claude-opus-5-5-fast",
            Listed,
            "claude-opus-5-5 [Fast]",
        ),
        (
            Opencode,
            "anthropic/claude-opus-5.5-fast",
            Listed,
            "claude-opus-5-5 [Fast]",
        ),
        (
            Opencode,
            "claude-opus-5-5-20261101-fast",
            Listed,
            "claude-opus-5-5 [Fast]",
        ),
        // No published price for this mode.
        (
            Opencode,
            "gpt-6.3-astra-ultrafast",
            Estimated,
            "gpt-6.3-astra",
        ),
        (
            Opencode,
            "claude-haiku-5-5-fast",
            Estimated,
            "claude-haiku-5-5",
        ),
        (Mcode, "MiniMax-M2.7-ultraspeed", Estimated, "MiniMax-M2.7"),
        // Vendors that sell the faster model under its own id.
        (
            Kimi,
            "kimi-code/k3.1-pro-highspeed",
            Listed,
            "kimi-k3.1-pro-highspeed",
        ),
        (
            Claude,
            "k3.1-pro-highspeed",
            Listed,
            "kimi-k3.1-pro-highspeed",
        ),
        (
            Mcode,
            "minimax-m2.7-highspeed",
            Listed,
            "MiniMax-M2.7-highspeed",
        ),
        (
            Omp,
            "mimo-v2.6-pro-ultraspeed",
            Listed,
            "mimo-v2.6-pro-ultraspeed",
        ),
        (Grokbuild, "grok-4.7-fast", Listed, "grok-4.7 [Fast]"),
        (Grokbuild, "xai/grok-4.7-fast", Listed, "grok-4.7 [Fast]"),
        (Grokbuild, "grok-4.6-fast", Estimated, "grok-4.6"),
        // A model of its own.
        (Grokbuild, "grok-code-fast-1", Listed, "grok-code-fast-1"),
        (
            Grokbuild,
            "grok-code-fast-1-0825",
            Listed,
            "grok-code-fast-1",
        ),
        // The older rule for a model that is not listed at all.
        (Codex, "gpt-6.4-astra-fast", Estimated, "gpt-6.3-astra"),
    ] {
        let expected = input(harness, same_as).1;
        assert!(expected.is_some(), "{same_as}");
        assert_eq!(input(harness, model), (source, expected), "{model}");
    }
    assert_ne!(
        input(Opencode, "gpt-6.3-astra-fast").1,
        input(Opencode, "gpt-6.3-astra").1
    );
    for (harness, model) in [
        (Grokbuild, "grok-4-fast"),
        (Grokbuild, "grok-4-fast-reasoning"),
        (Grokbuild, "grok-4-1-fast"),
        (Grokbuild, "grok-4.1-fast-non-reasoning"),
        (Kimi, "kimi-for-coding-highspeed"),
        (Codex, "codex-auto-review-fast"),
    ] {
        assert_eq!(input(harness, model), (Unpriced, None), "{model}");
    }
    let tokens = |input| TokenCounts {
        input,
        output: 1_000,
        ..TokenCounts::default()
    };
    let grok = |tokens| table.cost_usd(Grokbuild, "grok-4.7-fast", &tokens);
    assert_usd(grok(tokens(100_000)), 0.412);
    assert_usd(grok(tokens(300_000)), 1.818);

    let manual = |model: &str, input| ManualPrice {
        model: model.into(),
        harness: None,
        price: ManualPriceInput {
            input_per_m: input,
            output_per_m: 0.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
        },
        set_ms: 1,
    };
    let book = PriceBook::new(
        table.clone(),
        &[
            manual("gpt-6.3-astra-fast", 77.0),
            manual("relay-model", 5.0),
        ],
    );
    let found = book.resolve(Opencode, "gpt-6.3-astra-fast");
    assert_eq!(found.source, PriceSource::Manual);
    assert_eq!(found.rates.as_ref().unwrap().input, 77.0);
    let found = book.resolve(Opencode, "relay-model-fast");
    assert_eq!(
        (found.source, found.from.as_deref()),
        (Estimated, Some("relay-model"))
    );
}

#[test]
fn models_dev_uses_explicit_thresholds_and_legacy_fallback() -> anyhow::Result<()> {
    let source = br#"{
        "openai": {"models": {
            "gpt-tier-test": {"cost": {
                "input":2, "output":10, "cache_read":0.1, "cache_write":2.5, "cache_write_1h":4.5,
                "context_over_200k": {"input": 4, "output": 15},
                "tiers":[
                    {"tier":{"type":"context","size":272000}, "input":4,"output":15,"cache_read":0.2,"cache_write":3},
                    {"tier":{"type":"context","size":400000}, "input":8,"cache_write_1h":6},
                    {"tier":{"type":"service","name":"fast"}, "input":99}
                ]
            }},
            "gpt-legacy-test":{"cost":{
                "input":1,"output":2,"context_over_200k":{"input":3,"output":4}
            }},
            "gpt-unpriced-test":{}
        }},
        "router":{"models":{"gpt-tier-test":{"cost":{"input":0,"output":0}}}}
    }"#;
    let table = PriceTable::from_models_dev(source.as_slice())?;
    let input = |input| TokenCounts {
        input,
        cache_read: 1_000,
        cache_write: 500,
        cache_write_1h: 500,
        output: 20_000,
        ..TokenCounts::default()
    };
    for (tokens, cost, savings) in [
        (input(270_000), 0.7436, 0.0019),
        (input(270_001), 1.383954, 0.0038),
        (input(398_001), 3.388358, 0.0079),
    ] {
        assert_usd(
            table.cost_usd(Harness::Codex, "gpt-tier-test", &tokens),
            cost,
        );
        assert_usd(
            table.cache_savings_usd(Harness::Codex, "gpt-tier-test", &tokens),
            savings,
        );
    }
    assert_usd(
        table.cost_usd(Harness::Codex, "gpt-legacy-test", &input(200_000)),
        0.68,
    );
    assert!(table.lookup(Harness::Codex, "gpt-unpriced-test").is_none());
    assert!(PriceTable::from_models_dev(b"{}".as_slice()).is_err());
    Ok(())
}
