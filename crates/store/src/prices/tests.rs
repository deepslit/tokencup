use std::time::{Duration, Instant};

use tokencup_model::{RequestQuery, SessionQuery, TimeRange, TokenCounts, UsageEvent, UsageSink};

use super::*;

const TS: i64 = 1_800_000_000_000;
const NEW: &str = "gpt-6.3-astra";
const OTHER: &str = "gpt-6.2-sol";
const FIXTURE: &[u8] = include_bytes!("../../../../fixtures/pricing/b96-models-dev.json");

fn event(id: usize, model: &str) -> UsageEvent {
    UsageEvent {
        id: format!("fixture-{id}"),
        harness: Harness::Codex,
        session_id: format!("fixture-session-{}", id / 100),
        model: model.into(),
        ts_ms: TS + id as i64,
        tokens: TokenCounts {
            input: 10_000,
            output: 2_000,
            cache_read: 2_000,
            ..TokenCounts::default()
        },
        cost_usd: None,
        latency_ms: None,
        ttft_ms: None,
        timing_estimated: false,
        tool_calls: 0,
        tool_names: vec![],
        is_error: false,
        is_subagent: false,
        capture: Default::default(),
        cwd: None,
        git_branch: None,
        project_id: None,
    }
}

fn snapshot(fetched_ms: i64) -> PriceSnapshot {
    PriceSnapshot {
        rows: PriceTable::from_models_dev(FIXTURE).unwrap(),
        fetched_ms,
        source: tokencup_model::PriceTableSource::ModelsDev,
    }
}

#[test]
fn service_tier_confirmation_moves_one_request_and_its_quota_evidence() -> StoreResult<()> {
    const BASE: &str = "gpt-7-demo";
    const FAST: &str = "gpt-7-demo [Fast]";
    const REQUESTED: &str = "gpt-7-demo [Fast?]";
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("prelaunch.db");
    let mut store = Store::open(&path)?;
    let rates = include_bytes!("../../../../fixtures/pricing/service-tiers.json");
    store.set_price_table(PriceTable::from_models_dev(rates.as_slice()).unwrap());
    assert_eq!(
        store.write_events(vec![event(1, BASE), event(2, REQUESTED), event(3, BASE)])?,
        3
    );
    let range = TimeRange {
        from_ms: TS,
        to_ms: TS + 3_600_000,
    };
    let revision = store.quota_rate_revision()?.usage;
    assert_eq!(store.write_events(vec![event(1, FAST), event(1, FAST)])?, 0);
    assert!(store.quota_rate_revision()?.usage > revision);

    drop(store);
    let store = Store::open(&path)?;
    let groups = store.rollup_groups("2000-01-01", "2100-01-01", Default::default())?;
    assert_eq!(groups.len(), 3);
    let mut costs = HashMap::<String, f64>::new();
    store.quota_rate_evidence_costs(
        range,
        &[crate::UsagePeriod {
            harness: Some(Harness::Codex),
            range,
            route: None,
        }],
        &[],
        |_, model, cost| *costs.entry(model.into()).or_default() += cost,
    )?;
    assert_eq!(costs.len(), 3);
    for (model, expected, source) in [
        (FAST, 0.0804, PriceSource::Listed),
        (REQUESTED, 0.0402, PriceSource::Listed),
        (BASE, 0.0402, PriceSource::Listed),
    ] {
        let query: RequestQuery = serde_json::from_value(serde_json::json!({
            "range": range, "model": model, "limit": 10, "offset": 0
        }))?;
        let page = store.request_page(&query, None, &[])?;
        assert_eq!(page.total, if model == BASE { 1 } else { 2 });
        let request = page.rows.iter().find(|r| r.model == model).unwrap();
        assert_eq!(request.price_source, Some(source));
        let group = groups.iter().find(|g| g.model == model).unwrap();
        assert_eq!(group.tokens.output, 2_000);
        for amount in [costs[model], group.cost_usd, request.cost_usd] {
            assert!((amount - expected).abs() < 1e-9, "{model} {amount}");
        }
        let estimate = if source == PriceSource::Estimated {
            expected
        } else {
            0.0
        };
        assert!((group.estimated_cost_usd - estimate).abs() < 1e-9);
    }
    Ok(())
}

#[test]
fn the_upgrade_reprices_speed_endings_once() -> StoreResult<()> {
    // What the release before migration 26 stored: ordinary rates, as listed.
    struct Old(PriceTable);
    impl Old {
        fn base(model: &str) -> &str {
            let model = model.trim_start_matches("kimi-code/");
            let model = model.trim_end_matches("-fast");
            model.trim_end_matches("-highspeed")
        }
    }
    impl Pricer for Old {
        fn cost_usd(&self, h: Harness, model: &str, tokens: &TokenCounts) -> Option<f64> {
            self.0.cost_usd(h, Self::base(model), tokens)
        }
        fn cache_savings_usd(&self, _: Harness, _: &str, _: &TokenCounts) -> Option<f64> {
            None
        }
        fn price_source(&self, _: Harness, _: &str) -> Option<(PriceSource, Option<String>)> {
            Some((PriceSource::Listed, None))
        }
    }
    const MODELS: [&str; 4] = [
        NEW,
        "gpt-6.3-astra-fast",
        "k3.1-pro",
        "kimi-code/k3.1-pro-highspeed",
    ];
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("speed.db");
    let mut store = Store::open(&db)?;
    store.set_pricer(Arc::new(Old(PriceTable::bundled())));
    let events = (0..80).map(|i| {
        let model = MODELS[i % 4];
        UsageEvent {
            harness: Harness::Opencode,
            ..event(i, model)
        }
    });
    store.insert_events(events.collect()).unwrap();
    store.conn.pragma_update(None, "user_version", 25)?;
    drop(store);

    let mut store = Store::open(&db)?;
    let costs = |store: &Store| -> StoreResult<HashMap<String, f64>> {
        let rows = store.rollup_groups("2000-01-01", "2100-01-01", Default::default())?;
        Ok(rows
            .into_iter()
            .map(|row| (row.model, row.cost_usd))
            .collect())
    };
    let before = costs(&store)?;
    assert_eq!(before[MODELS[0]], before[MODELS[1]]);
    let book = store.price_catalog()?.book(&[]);
    let mut patched = 0;
    while let Some(batch) = store.next_price_batch(&book)? {
        patched += store.apply_price_batch(batch, &book)?;
    }
    assert_eq!(patched, 40);
    let after = costs(&store)?;
    for model in MODELS {
        let one = book.cost_usd(Harness::Opencode, model, &event(0, model).tokens);
        assert!((after[model] - one.unwrap() * 20.0).abs() < 1e-9, "{model}");
    }
    assert_eq!(after[MODELS[0]], before[MODELS[0]]);
    assert_eq!(after[MODELS[2]], before[MODELS[2]]);
    assert!(after[MODELS[1]] > before[MODELS[1]]);
    assert!(after[MODELS[3]] > before[MODELS[3]]);
    drop(store);
    assert!(Store::open(&db)?.next_price_batch(&book)?.is_none());
    Ok(())
}

#[test]
fn repricing_updates_targeted_rollups_requests_and_quota_evidence_inputs() -> StoreResult<()> {
    const COUNT: usize = 10_000;
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("synthetic.db");
    let mut writer = Store::open(&db)?;
    let mut old = PriceTable::bundled();
    old.merge_overrides(serde_json::from_str(r#"{"gpt-6.3-astra":null}"#)?);
    writer.set_price_table(old);
    writer
        .insert_events(
            (0..COUNT)
                .map(|i| event(i, NEW))
                .chain((COUNT..COUNT + 100).map(|i| event(i, OTHER)))
                .collect(),
        )
        .unwrap();
    let reader = Store::open_read_only(&db)?;
    let range = TimeRange {
        from_ms: TS,
        to_ms: TS + 3_600_000,
    };
    let query = SessionQuery {
        range: Some(range),
        limit: 200,
        ..Default::default()
    };
    let before_session_estimate = reader
        .sessions(&query)?
        .iter()
        .map(|row| row.estimated_cost_usd)
        .sum::<f64>();
    assert!(before_session_estimate > 0.0);
    let initial = reader.rollup_groups("2000-01-01", "2100-01-01", Default::default())?;
    let old = initial.iter().find(|r| r.model == NEW).unwrap();
    assert!(old.cost_usd > 0.0);
    assert_eq!(old.cost_usd, old.estimated_cost_usd);
    let recurring = initial.iter().find(|r| r.model == OTHER).unwrap();
    let usage_revision = reader.quota_rate_revision()?.usage;

    let catalog = Catalog {
        snapshot: Some(snapshot(TS)),
        from_peer: false,
    };
    let book = catalog.book(&[]);
    let key = ModelKey {
        harness: Harness::Codex,
        model: NEW.into(),
    };
    writer.install_prices(Some(&catalog), None, Arc::clone(&book), &[key])?;
    let started = Instant::now();
    let mut write_max = Duration::ZERO;
    let mut patched = 0;
    while let Some(batch) = reader.next_price_batch(&book)? {
        let lock = Instant::now();
        patched += writer.apply_price_batch(batch, &book)?;
        write_max = write_max.max(lock.elapsed());
    }
    println!(
        "b96 changed={patched} reprice_ms={:.3} max_write_ms={:.3}",
        started.elapsed().as_secs_f64() * 1e3,
        write_max.as_secs_f64() * 1e3
    );
    assert_eq!(patched, COUNT);
    let finish = reader.rollup_groups("2000-01-01", "2100-01-01", Default::default())?;
    let listed = finish.iter().find(|r| r.model == NEW).unwrap();
    let expected = 0.1456 * COUNT as f64;
    assert!((listed.cost_usd - expected).abs() < 1e-6);
    assert_eq!(listed.estimated_cost_usd, 0.0);
    let after_sessions = reader.sessions(&query)?;
    assert!(after_sessions
        .iter()
        .all(|row| row.estimated_cost_usd == 0.0));
    assert_eq!(after_sessions.len(), 101);
    assert_eq!(finish.iter().find(|r| r.model == OTHER).unwrap(), recurring);

    let mut costs = HashMap::<String, f64>::new();
    reader.quota_rate_evidence_costs(
        range,
        &[crate::UsagePeriod {
            harness: Some(Harness::Codex),
            range,
            route: None,
        }],
        &[],
        |_, model, cost| *costs.entry(model.into()).or_default() += cost,
    )?;
    assert!((costs[NEW] - expected).abs() < 1e-6);
    assert_eq!(costs[OTHER], recurring.cost_usd);
    assert_eq!(
        reader.quota_rate_dirty_hour(usage_revision, TS, TS + 1)?,
        Some(TS)
    );

    let requests: RequestQuery = serde_json::from_value(serde_json::json!({
        "range": range, "model": NEW, "limit": 1, "offset": 0
    }))?;
    let rows = reader.request_page(&requests, None, &[])?.rows;
    assert_eq!(rows[0].price_source, Some(PriceSource::Listed));
    assert_eq!(rows[0].price_from, None);
    assert!(reader.next_price_batch(&book)?.is_none());
    Ok(())
}

#[test]
fn legacy_unpriced_requests_use_bundled_rates_and_update_evidence() -> StoreResult<()> {
    const COUNT: usize = 289;
    const EXPECTED: f64 = 46.4712;
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("legacy.db");
    let mut store = Store::open(&db)?;
    let mut old_listed = event(0, OTHER);
    old_listed.cost_usd = Some(4.25);
    store
        .insert_events(
            std::iter::once(old_listed)
                .chain((1..=COUNT).map(|i| event(i, NEW)))
                .collect(),
        )
        .unwrap();
    crate::tests::undo_price_schema(&store.conn)?;
    store.conn.pragma_update(None, "user_version", 22)?;
    drop(store);
    let mut store = Store::open(&db)?;
    let book = store.price_catalog()?.book(&[]);
    store.reconcile_unlisted_prices(&book)?;
    assert!(store.next_price_batch(&book)?.is_none());
    let range = TimeRange {
        from_ms: TS,
        to_ms: TS + 3_600_000,
    };
    let query: RequestQuery = serde_json::from_value(serde_json::json!({
        "range": range, "model": NEW, "limit": 500, "offset": 0
    }))?;
    let before = store.request_page(&query, None, &[])?.rows;
    assert_eq!(before.len(), COUNT);
    assert!(before
        .iter()
        .all(|row| row.price_source == Some(PriceSource::None) && row.cost_usd == 0.0));
    let hourly = SessionQuery {
        range: Some(range),
        limit: 10,
        ..Default::default()
    };
    assert_eq!(
        store
            .sessions(&hourly)?
            .iter()
            .map(|s| s.unpriced_requests)
            .sum::<u64>(),
        COUNT as u64
    );
    let usage_revision = store.quota_rate_revision()?.usage;
    let started = Instant::now();
    let first_page = store.next_price_upgrade(&book)?.unwrap();
    assert_eq!(store.apply_price_batch(first_page, &book)?, COUNT);
    println!(
        "b96b legacy_rows={COUNT} legacy_cost_usd={EXPECTED:.4} legacy_page_ms={:.3}",
        started.elapsed().as_secs_f64() * 1e3
    );
    drop(store);
    let mut store = Store::open(&db)?;
    let last_page = store.next_price_upgrade(&book)?.unwrap();
    assert_eq!(store.apply_price_batch(last_page, &book)?, 0);
    assert!(!store.price_upgrade_pending()?);
    let after = store.request_page(&query, None, &[])?.rows;
    assert_eq!(after.len(), COUNT);
    assert!(after
        .iter()
        .all(|row| row.price_source == Some(PriceSource::Listed) && row.cost_usd > 0.0));
    let sessions = store.sessions(&hourly)?;
    assert!(sessions.iter().all(|s| s.unpriced_requests == 0));
    assert!((sessions.iter().map(|s| s.cost_usd).sum::<f64>() - EXPECTED - 4.25).abs() < 1e-9);
    let rows = store.rollup_groups("2000-01-01", "2100-01-01", Default::default())?;
    let repaired = rows.iter().find(|r| r.model == NEW).unwrap();
    assert_eq!(repaired.unpriced_requests, 0);
    assert!((repaired.cost_usd - EXPECTED).abs() < 1e-9);
    assert_eq!(
        rows.iter().find(|r| r.model == OTHER).unwrap().cost_usd,
        4.25
    );
    let mut evidence = 0.0;
    store.quota_rate_evidence_costs(
        range,
        &[crate::UsagePeriod {
            harness: Some(Harness::Codex),
            range,
            route: None,
        }],
        &[],
        |_, model, cost| {
            if model == NEW {
                evidence += cost;
            }
        },
    )?;
    assert!((evidence - EXPECTED).abs() < 1e-9);
    assert!(store.price_evidence_pending()?);
    assert_eq!(
        store.quota_rate_dirty_hour(usage_revision, TS, TS + 1)?,
        Some(TS)
    );
    Ok(())
}

#[test]
fn peer_inbox_accepts_only_the_latest_public_snapshot() -> StoreResult<()> {
    let mut store = Store::open_in_memory()?;
    receive_snapshot(&store.conn, &snapshot(20))?;
    receive_snapshot(&store.conn, &snapshot(10))?;
    assert_eq!(store.price_peer_inbox()?.unwrap().fetched_ms, 20);
    let catalog = Catalog {
        snapshot: store.price_peer_inbox()?,
        from_peer: true,
    };
    store.install_prices(Some(&catalog), None, catalog.book(&[]), &[])?;
    receive_snapshot(&store.conn, &snapshot(20))?;
    receive_snapshot(&store.conn, &snapshot(10))?;
    assert_eq!(store.price_peer_inbox()?, None);
    assert_eq!(store.price_catalog()?.snapshot.unwrap().fetched_ms, 20);
    receive_snapshot(&store.conn, &snapshot(30))?;
    assert_eq!(store.price_peer_inbox()?.unwrap().fetched_ms, 30);
    Ok(())
}

#[test]
fn peer_install_reconciles_stale_estimates_even_without_a_catalog_diff() -> StoreResult<()> {
    let mut store = Store::open_in_memory()?;
    let peer = snapshot(20);
    let catalog = Catalog {
        snapshot: Some(peer.clone()),
        from_peer: false,
    };
    let book = catalog.book(&[]);
    store.install_prices(Some(&catalog), None, Arc::clone(&book), &[])?;

    // The book already lists the model, but a row retains provenance from
    // before the table included it. The peer supplies identical rates.
    let earlier = serde_json::from_str(r#"{"gpt-6.2-astra":{"input":4.0,"output":20.0}}"#)?;
    store.set_price_table(earlier);
    store.insert_events(vec![event(1, NEW)]).unwrap();
    assert_eq!(
        store
            .price_unlisted(&PriceBook::new(PriceTable::default(), &[]))?
            .len(),
        1
    );
    assert!(store.next_price_batch(&book)?.is_none());

    receive_snapshot(
        &store.conn,
        &PriceSnapshot {
            fetched_ms: 30,
            ..peer
        },
    )?;
    let catalog = Catalog {
        snapshot: store.price_peer_inbox()?,
        from_peer: true,
    };
    let book = catalog.book(&[]);
    store.install_prices(Some(&catalog), None, Arc::clone(&book), &[])?;
    let mut changed = 0;
    while let Some(batch) = store.next_price_batch(&book)? {
        changed += store.apply_price_batch(batch, &book)?;
    }
    assert_eq!(changed, 1);
    let rollups = store.rollup_groups("2000-01-01", "2100-01-01", Default::default())?;
    assert!((rollups[0].cost_usd - 0.1456).abs() < 1e-9);
    assert_eq!(rollups[0].estimated_cost_usd, 0.0);
    Ok(())
}

#[test]
fn reconcile_checks_estimate_origins_and_reads_only_summaries_when_unchanged() -> StoreResult<()> {
    const MODEL: &str = "gpt-8.3-fixture";
    const EARLIER: &str = "gpt-8.1-fixture";
    const CLOSER: &str = "gpt-8.2-fixture";
    let mut store = Store::open_in_memory()?;
    let estimate = |from: &str| -> PriceTable {
        let mut table = PriceTable::bundled();
        table.merge_overrides(
            [(
                from.into(),
                tokencup_pricing::ModelPrice {
                    input: 2.0,
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
        );
        table
    };
    store.set_price_table(estimate(EARLIER));
    store.insert_events(vec![event(0, MODEL)]).unwrap();
    let closer = Arc::new(PriceBook::new(estimate(CLOSER), &[]));
    store.set_pricer(closer.clone());
    store
        .insert_events(vec![event(1, MODEL), event(2, "private-fixture")])
        .unwrap();
    store.reconcile_unlisted_prices(&closer)?;
    assert_eq!(
        store.apply_price_batch(store.next_price_batch(&closer)?.unwrap(), &closer)?,
        1
    );
    // A second reconciliation must preserve the in-progress cursor.
    store.reconcile_unlisted_prices(&closer)?;
    assert_eq!(
        store.apply_price_batch(store.next_price_batch(&closer)?.unwrap(), &closer)?,
        0
    );
    assert!(store.next_price_batch(&closer)?.is_none());
    let remaining = store.price_unlisted(&closer)?;
    assert_eq!(remaining.len(), 2);
    assert_eq!(remaining[0].model.price_from.as_deref(), Some(CLOSER));
    assert_eq!(remaining[0].model.requests, 2);

    // Schema 24 remembered the total but had no estimate-origin counts.
    store.conn.execute("DELETE FROM price_seen_estimates", [])?;
    store.reconcile_unlisted_prices(&closer)?;
    let mut verified = 0;
    while let Some(batch) = store.next_price_batch(&closer)? {
        assert_eq!(store.apply_price_batch(batch, &closer)?, 0);
        verified += 1;
    }
    assert_eq!(verified, 2);

    // Shadow detail sources so that any attempted detail read fails.
    store.conn.execute_batch(
        "CREATE TEMP VIEW events AS SELECT missing_column FROM main.events;
         CREATE TEMP VIEW routed_events AS SELECT missing_column FROM main.events;",
    )?;
    let mut samples = Vec::new();
    for _ in 0..100 {
        let cold_book = PriceBook::new(estimate(CLOSER), &[]);
        let started = Instant::now();
        store.reconcile_unlisted_prices(&cold_book)?;
        samples.push(started.elapsed());
        assert!(store.next_price_batch(&cold_book)?.is_none());
    }
    samples.sort_unstable();
    println!(
        "b96b unchanged_models=2 cold_book_reconcile_p95_ms={:.3}",
        samples[94].as_secs_f64() * 1e3
    );
    Ok(())
}
