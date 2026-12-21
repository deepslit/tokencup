use std::time::{Duration, Instant};

use tokencup_model::{DeviceScope, QuotaShareGroup};
use tokencup_store::quota_share::thread_cpu_time;

use super::*;

#[test]
#[ignore = "requires a disposable SQLite backup in TOKENCUP_B90_COPY"]
fn rate_backtest() {
    let path = std::env::var_os("TOKENCUP_B90_COPY").expect("disposable quota-rate copy");
    let mut store = Store::open(path).expect("open disposable copy");
    store.set_price_table(tokencup_pricing::PriceTable::bundled());
    if std::env::var_os("TOKENCUP_QUOTA_REPLAY").is_some() {
        store.clear_quota_rate_evidence().unwrap();
        store
            .set_quota_rate_cursor(CURSOR, &Cursor::default())
            .unwrap();
    }
    let settings = crate::settings::load(&store).expect("load saved settings");
    let now = store
        .latest_quota_per_account()
        .unwrap()
        .iter()
        .map(|q| q.fetched_ms)
        .chain(store.last_event_ms().unwrap())
        .max()
        .unwrap();
    let mut fit_wall = Duration::ZERO;
    let mut fit_cpu = Duration::ZERO;
    let mut fit_max = Duration::ZERO;
    let mut fits = 0;
    let mut scans = 0;
    let start = Instant::now();
    loop {
        let before = thread_cpu_time();
        let wall = Instant::now();
        let progress = advance(
            &Ctx {
                store: &store,
                settings: &settings,
                now_ms: now,
            },
            96,
        )
        .unwrap();
        scans += progress.snapshots;
        if progress.fitted {
            let elapsed = wall.elapsed();
            fit_wall += elapsed;
            fit_max = fit_max.max(elapsed);
            fit_cpu += before
                .zip(thread_cpu_time())
                .map_or(elapsed, |(a, b)| b.saturating_sub(a));
            fits += 1;
        }
        if !progress.remaining {
            break;
        }
    }
    println!(
        "fit_ms calls={fits} wall={:.3} max={:.3} cpu={:.3} snapshots={scans} total_ms={:.3}",
        fit_wall.as_secs_f64() * 1000.0,
        fit_max.as_secs_f64() * 1000.0,
        fit_cpu.as_secs_f64() * 1000.0,
        start.elapsed().as_secs_f64() * 1000.0
    );

    let ctx = Ctx {
        store: &store,
        settings: &settings,
        now_ms: now,
    };
    let seven = TimeRange {
        from_ms: now - 7 * DAY,
        to_ms: now.saturating_add(1),
    };
    let thirty = TimeRange {
        from_ms: now - 30 * DAY,
        to_ms: now.saturating_add(1),
    };
    let cache = Cache::default();
    let week = cache
        .read(&ctx, seven, QuotaShareGroup::Total, None, None)
        .unwrap();
    println!("bounds_begin");
    let month = cache
        .read(&ctx, thirty, QuotaShareGroup::Total, None, None)
        .unwrap();
    for kind in [
        QuotaWindowKind::FiveHour,
        QuotaWindowKind::Daily,
        QuotaWindowKind::Monthly,
        QuotaWindowKind::Other,
    ] {
        cache
            .read(&ctx, thirty, QuotaShareGroup::Total, Some(kind), None)
            .unwrap();
    }
    println!("bounds_end");
    let totals = |shares: &tokencup_model::QuotaShares, id: &str| -> Option<f64> {
        shares
            .rows
            .iter()
            .flat_map(|row| &row.shares)
            .find(|share| share.pool_id == id)
            .map(|share| share.percent)
    };
    let mut pools = store.quota_rate_pools::<Pool>().unwrap();
    pools.sort_by_key(|pool| (pool.harness.as_str(), pool.scope.clone(), pool.tracked_from));
    let fits = PlanFits::load(&store).unwrap();
    let inputs = AttributionInputs::load(&ctx).unwrap();
    let peers = Peers::load_devices(&ctx, None).unwrap();
    let label =
        |value: Option<f64>| value.map_or_else(|| "-".into(), |value| format!("{value:.3}"));
    for (index, pool) in pools
        .iter()
        .filter(|pool| {
            matches!(
                pool.kind,
                QuotaWindowKind::Weekly
                    | QuotaWindowKind::WeeklyOpus
                    | QuotaWindowKind::WeeklySonnet
            )
        })
        .enumerate()
    {
        let Some(view) = week.pools.iter().find(|view| view.id == pool.id) else {
            continue;
        };
        let sub = settings
            .subscriptions
            .iter()
            .find(|sub| sub.id == pool.subscription)
            .unwrap();
        let attribution = inputs.attribution(sub);
        let buckets = evidence(
            &ctx,
            pool,
            pool.plan(),
            &attribution,
            &peers,
            evidence_start(pool, evidence_width(pool)),
        )
        .unwrap();
        let key = plan_fits::PlanKey::new(pool, pool.plan());
        let mut pooled = Vec::new();
        for (account, member) in pools.iter().enumerate() {
            if let Some(span) = member
                .plans
                .iter()
                .find(|span| plan_fits::PlanKey::new(member, &span.plan) == key)
            {
                if let Some(history) = store
                    .quota_rate_evidence::<BucketHistory>(&member.id, &span.plan)
                    .unwrap()
                {
                    pooled.extend(history.buckets.into_iter().map(|mut bucket| {
                        bucket.account = account;
                        bucket
                    }));
                }
            }
        }
        pooled.sort_by_key(|bucket| bucket.at);
        let units = plan_fits::confirmed_units(&store, &pooled);
        let mut initial = Weights::default();
        initial.units.clone_from(&units);
        let candidate = weights::fit(&pooled, &initial);
        let (error, _) = plan_fits::backtest(&pooled, pools.len(), &units);
        if !units.prices.is_empty() {
            let mut scalar = units.clone();
            scalar.prices.clear();
            let (dollars, _) = plan_fits::backtest(&pooled, pools.len(), &scalar);
            println!(
                "rolling_error {:02} dollars={} adaptive={}",
                index + 1,
                label(dollars),
                label(error)
            );
        }
        let weights: Vec<_> = fits
            .get(pool, pool.plan())
            .into_iter()
            .flat_map(|fit| fit.weights.rows(&pool.id))
            .map(|weight| {
                format!(
                    "{:.3}{}",
                    weight.weight,
                    if weight.reference { "*" } else { "" }
                )
            })
            .collect();
        let kind = match pool.kind {
            QuotaWindowKind::WeeklyOpus => 2,
            QuotaWindowKind::WeeklySonnet => 3,
            _ => 1,
        };
        let class = match pool.scope.as_deref() {
            Some("Gemini") => 1,
            Some("Claude and GPT") => 2,
            _ => 0,
        };
        let harness = match pool.harness {
            Harness::Antigravity => 1,
            Harness::Claude => 2,
            Harness::Codex => 3,
            _ => 0,
        };
        println!(
            "pool {:02} {harness} {class} {kind} {} {} {:.3} {} {} {} {} {} {} {:?}",
            index + 1,
            u8::from(view.rate.status == QuotaRateStatus::Ready),
            view.rate.evidence_days,
            view.rate.evidence_percent,
            label(
                view.rate
                    .percent_per_usd
                    .or_else(|| candidate.map(|fit| fit.rate))
                    .map(|rate| rate * 100.0)
            ),
            label(view.rate.uncertainty.or(error)),
            label(view.estimate_percent_now),
            label(view.used_percent_now),
            label(totals(&week, &pool.id)),
            label(totals(&month, &pool.id)),
            weights
        );
        if pool.harness == Harness::Claude {
            let model_weight = |model: &str| {
                fits.get(pool, pool.plan())
                    .map(|fit| fit.weights.weighted(model, 1.0))
            };
            println!(
                "model_weights {:02} {} {}",
                index + 1,
                label(model_weight("claude-opus-5-5")),
                label(model_weight("claude-fable-5-2"))
            );
        }
        for (ordinal, (window, raw, bound)) in
            read::closed_week_bounds(&ctx, &inputs, &peers, sub, pool, &fits, thirty)
                .unwrap()
                .into_iter()
                .enumerate()
        {
            let result = cache
                .read(&ctx, window.range, QuotaShareGroup::Total, None, None)
                .unwrap();
            let published = totals(&result, &pool.id).unwrap_or(0.0);
            assert!(published <= bound + 1e-9);
            println!(
                "week {:02} {} {:.3} {raw:.3} {bound:.3} {published:.3}",
                index + 1,
                ordinal + 1,
                window.used
            );
        }
        if view.rate.status == QuotaRateStatus::Ready && pool.kind == QuotaWindowKind::Weekly {
            let local = DeviceScope {
                devices: vec![store.local_device_id().unwrap()],
                ..Default::default()
            };
            let split = |from_ms, to_ms| {
                if from_ms >= to_ms {
                    return (0.0, 0.0);
                }
                let range = TimeRange { from_ms, to_ms };
                let total = cache
                    .read(&ctx, range, QuotaShareGroup::Total, None, None)
                    .unwrap();
                let local = cache
                    .read(&ctx, range, QuotaShareGroup::Total, None, Some(&local))
                    .unwrap();
                let local = totals(&local, &pool.id).unwrap_or(0.0);
                (local, totals(&total, &pool.id).unwrap_or(0.0) - local)
            };
            for offset in 0..5 {
                let from = thirty.from_ms.max(now - (offset + 1) * 7 * DAY);
                let to = if offset == 0 {
                    thirty.to_ms
                } else {
                    now - offset * 7 * DAY
                };
                let (local_early, peer_early) = split(from, to.min(pool.tracked_from));
                let (local_tracked, peer_tracked) = split(from.max(pool.tracked_from), to);
                println!(
                    "split {:02} {} {local_early:.3} {local_tracked:.3} {peer_early:.3} {peer_tracked:.3}",
                    index + 1,
                    offset + 1,
                );
            }
        }
        let mut by_day = BTreeMap::<i64, (f64, Option<f64>)>::new();
        let mut start = 0;
        while start < buckets.len() {
            let day = buckets[start].at.div_euclid(DAY);
            let end = start + buckets[start..].partition_point(|b| b.at.div_euclid(DAY) == day);
            let prior = &buckets[..start];
            let fit = if prior.iter().filter(|b| !b.costs.is_empty()).count() >= 3 {
                weights::fit(prior, &initial)
            } else {
                None
            };
            let predicted = fit.map(|fit| {
                buckets[start..end]
                    .iter()
                    .map(|bucket| fit.weights.predict_bucket(fit.rate, bucket))
                    .sum()
            });
            by_day.insert(
                day,
                (
                    buckets[start..end]
                        .iter()
                        .map(|bucket| bucket.observed)
                        .sum(),
                    predicted,
                ),
            );
            start = end;
        }
        for (day, (observed, predicted)) in by_day {
            let date = chrono::DateTime::from_timestamp_millis(day * DAY)
                .unwrap()
                .date_naive();
            println!(
                "day {:02} {date} {} {observed:.3}",
                index + 1,
                label(predicted)
            );
        }
    }

    let scope = DeviceScope::default();
    for group in [
        QuotaShareGroup::Total,
        QuotaShareGroup::Project,
        QuotaShareGroup::Session,
    ] {
        let mut cold = Duration::ZERO;
        let mut maximum = Duration::ZERO;
        let mut hit = Duration::ZERO;
        let mut hit_max = Duration::ZERO;
        for _ in 0..12 {
            cache.invalidate();
            let start = Instant::now();
            let result = cache.read(&ctx, thirty, group, None, Some(&scope)).unwrap();
            let elapsed = start.elapsed();
            cold += elapsed;
            maximum = maximum.max(elapsed);
            let start = Instant::now();
            let cached = cache.read(&ctx, thirty, group, None, Some(&scope)).unwrap();
            let elapsed = start.elapsed();
            hit += elapsed;
            hit_max = hit_max.max(elapsed);
            assert!(Arc::ptr_eq(&result, &cached));
        }
        println!(
            "read_ms {group:?} {:.3} {:.3} {:.3} {:.3}",
            cold.as_secs_f64() * 1000.0 / 12.0,
            maximum.as_secs_f64() * 1000.0,
            hit.as_secs_f64() * 1000.0 / 12.0,
            hit_max.as_secs_f64() * 1000.0
        );
    }
    let started = Instant::now();
    let mut cpu = Duration::ZERO;
    let mut steps = 0;
    while store.legacy_quota_rates_pending().unwrap() {
        let start = Instant::now();
        let before = thread_cpu_time();
        let (remaining, retry) = tokencup_store::quota_share::with_replay_budget(64, || {
            store.cleanup_legacy_quota_rates(128)
        });
        if let Some(remaining) = remaining {
            remaining.unwrap();
            let elapsed = before
                .zip(thread_cpu_time())
                .map_or_else(|| start.elapsed(), |(a, b)| b.saturating_sub(a));
            cpu += elapsed;
            steps += 1;
            std::thread::sleep(
                (start + elapsed.saturating_mul(64)).saturating_duration_since(Instant::now()),
            );
        } else if let Some(at) = retry {
            std::thread::sleep(at.saturating_duration_since(Instant::now()));
        }
    }
    let wall = started.elapsed().as_secs_f64();
    println!(
        "cleanup_ms calls={steps} wall={:.3} cpu={:.3} one_core={:.3}",
        wall * 1000.0,
        cpu.as_secs_f64() * 1000.0,
        100.0 * cpu.as_secs_f64() / wall
    );
}

#[test]
fn large_model_weight_jumps_need_an_agreeing_fit() {
    let buckets: Vec<_> = (0..8)
        .map(|index| {
            let (model, cost, observed) = if index % 2 == 0 {
                ("gpt-main", 10.0, 10.0)
            } else {
                ("gpt-secondary", 2.0, 6.0)
            };
            Bucket {
                at: index * DAY,
                observed,
                matched: observed,
                costs: BTreeMap::from([(model.into(), cost)]),
                ..Bucket::default()
            }
        })
        .collect();
    let first = weights::fit(&buckets, &Weights::default()).unwrap();
    assert!((first.weights.weighted("gpt-secondary", 1.0) - 3.0).abs() < 1e-6);
    let mut changed = buckets.clone();
    for bucket in changed.iter_mut().skip(1).step_by(2) {
        bucket.observed = 15.0;
        bucket.matched = 15.0;
    }
    let guarded = weights::fit(&changed, &first.weights).unwrap();
    assert!((guarded.weights.weighted("gpt-secondary", 1.0) - 3.0).abs() < 1e-6);
    let confirmed = weights::fit(&changed, &guarded.weights).unwrap();
    assert!((confirmed.weights.weighted("gpt-secondary", 1.0) - 7.5).abs() < 1e-6);
}

#[test]
fn emerging_models_need_independent_evidence() {
    let mut buckets: Vec<_> = (0..8)
        .map(|index| Bucket {
            at: index * 6 * HOUR,
            costs: BTreeMap::from([("main".into(), 10.0)]),
            observed: 10.0,
            matched: 10.0,
            ..Bucket::default()
        })
        .collect();
    let sample = |index: i64, first, second| Bucket {
        at: index * 6 * HOUR,
        costs: BTreeMap::from([
            ("main".into(), 4.0),
            ("first".into(), first),
            ("second".into(), second),
        ]),
        observed: 4.0 + 3.0 * first + 2.0 * second,
        matched: 4.0 + 3.0 * first + 2.0 * second,
        ..Bucket::default()
    };
    buckets.extend([sample(8, 4.0, 4.0), sample(9, 6.0, 6.0)]);
    let unknown = weights::fit(&buckets, &Weights::default()).unwrap();
    assert_eq!(unknown.weights.estimate("first", 4.0), (4.0, 4.0));
    assert_eq!(unknown.weights.estimate("second", 4.0), (4.0, 4.0));
    buckets.push(sample(10, 8.0, 2.0));
    let identified = weights::fit(&buckets, &unknown.weights).unwrap();
    assert!((identified.rate - 1.0).abs() < 1e-6);
    assert!((identified.weights.weighted("first", 1.0) - 3.0).abs() < 1e-6);
    assert!((identified.weights.weighted("second", 1.0) - 2.0).abs() < 1e-6);
}

#[test]
fn independent_token_rates_need_repeatable_improvement_on_later_buckets() {
    let mut samples = Vec::new();
    for i in 0..36 {
        let mut counts = [1.; 3];
        counts[i % 3] = 10.;
        let used = counts[0] * 0.5 + counts[1] * 0.25 + counts[2];
        samples.push(Bucket {
            at: i as i64 * HOUR,
            matched: used,
            observed: used,
            costs: BTreeMap::from([(MAIN.into(), 12.)]),
            tokens: BTreeMap::from([(MAIN.into(), counts)]),
            ..Default::default()
        });
    }
    let learn = |b: &[Bucket]| components::learn(b, MAIN, [1.; 3]);
    assert!(learn(&samples[..8]).is_none());
    let rates = learn(&samples).unwrap();
    for (estimated, actual) in rates.into_iter().zip([0.5, 0.25, 1.]) {
        assert!((estimated - actual).abs() < 0.05);
    }
    let mut simultaneous = samples.clone();
    for b in &mut simultaneous[6..] {
        b.at = 6 * HOUR;
    }
    assert!(learn(&simultaneous).is_none());
    for b in &mut samples {
        b.costs.insert("other".into(), 5.);
    }
    assert!(learn(&samples).is_none());
}

#[test]
fn keep_dollars_when_the_plan_charges_the_full_context_premium() {
    let mut samples = tier_buckets(&[(4., 0.), (8., 0.)].repeat(12), 2.);
    for b in &mut samples {
        b.tokens.insert(MAIN.into(), [2., 1., 1.]);
    }
    assert!(components::learn(&samples, MAIN, [1.; 3]).is_none());
}

#[test]
fn a_large_launch_bucket_does_not_outweigh_repeated_new_model_usage() {
    let mut buckets = tier_buckets(&[(5., 0.); 8], 2.0);
    for i in 8..21 {
        let (cost, used) = if i == 8 { (40., 60.) } else { (4., 4.) };
        buckets.push(Bucket {
            at: i * 6 * HOUR,
            costs: BTreeMap::from([("new".into(), cost)]),
            observed: used,
            matched: used,
            ..Bucket::default()
        });
    }
    let fit = weights::fit(&buckets, &Weights::default()).unwrap();
    assert!((fit.rate - 1.0).abs() < 1e-6);
    let next = fit.predict(&buckets[20].costs);
    assert!(next > 4.0 && next < 4.6, "{next}");
}

#[test]
fn drift_uses_the_combined_error_not_the_smallest_buckets_rounding() {
    let mut buckets = tier_buckets(&[(10., 0.), (10., 0.), (2., 0.)], 2.0);
    for (bucket, used) in buckets.iter_mut().zip([8., 8., 1.]) {
        bucket.observed = used;
        bucket.matched = used;
    }
    let fit = weights::fit(&tier_buckets(&[(5., 0.); 8], 2.0), &Weights::default()).unwrap();
    let drift =
        |buckets: &[Bucket]| plan_fits::drift(buckets, &fit, &["account".into()], None, 0.1);
    assert!((drift(&buckets)["account"] - 5.0 / 22.0).abs() < 1e-9);
    buckets[2].observed = 3.0;
    assert!(drift(&buckets).is_empty());
}

#[test]
fn drift_widens_the_band_until_predictions_recover() {
    let members = vec!["sample".to_owned()];
    let mut buckets: Vec<_> = (0..14)
        .map(|index| Bucket {
            at: index * 6 * HOUR,
            costs: BTreeMap::from([("main".into(), 10.0)]),
            observed: 10.0,
            matched: 10.0,
            days: BTreeSet::from([index / 4]),
            ..Bucket::default()
        })
        .collect();
    for bucket in buckets.iter_mut().rev().take(3) {
        bucket.observed = 17.0;
        bucket.matched = 17.0;
    }
    let fit = learn(0, &buckets, None, Some(0.12), &members, &Units::default());
    assert_eq!(fit.rate.status, QuotaRateStatus::Ready);
    assert!(fit.drift_errors[&members[0]] > 0.4);
    for bucket in buckets.iter_mut().rev().take(3) {
        bucket.observed = 10.0;
        bucket.matched = 10.0;
    }
    let fit = learn(
        0,
        &buckets,
        Some(&fit),
        Some(0.12),
        &members,
        &Units::default(),
    );
    assert!(fit.drift_errors.is_empty());
}

#[test]
fn reprice_refreshes_stored_costs_by_model_for_quota_learning() {
    use tokencup_model::{Pricer, TokenCounts, UsageEvent, UsageSink};
    use tokencup_store::quota_share::Rise;

    struct FixturePrice;
    impl Pricer for FixturePrice {
        fn cost_usd(&self, _: Harness, model: &str, _: &TokenCounts) -> Option<f64> {
            Some(if model == "gpt-6.3-astra" { 4.0 } else { 1.0 })
        }
        fn cache_savings_usd(&self, _: Harness, _: &str, _: &TokenCounts) -> Option<f64> {
            None
        }
    }

    let at = 1_800_000_000_000;
    let ts = at + HOUR;
    let mut store = Store::open_in_memory().unwrap();
    store
        .insert_events(
            ["gpt-6.3-astra", "gpt-6.2-sol"]
                .into_iter()
                .map(|model| UsageEvent {
                    id: model.into(),
                    harness: Harness::Codex,
                    session_id: "fixture".into(),
                    model: model.into(),
                    ts_ms: ts,
                    tokens: TokenCounts {
                        input: 10,
                        ..Default::default()
                    },
                    cost_usd: Some(1.0),
                    latency_ms: None,
                    ttft_ms: None,
                    timing_estimated: false,
                    tool_calls: 0,
                    tool_names: Vec::new(),
                    is_error: false,
                    is_subagent: false,
                    capture: Default::default(),
                    cwd: None,
                    git_branch: None,
                    project_id: None,
                })
                .collect(),
        )
        .unwrap();

    let mut settings = crate::settings::defaults();
    settings.subscriptions.push(Subscription {
        id: "fixture".into(),
        label: "Fixture".into(),
        harnesses: vec![Harness::Codex],
        model_prefixes: vec![],
        monthly_usd: 20.0,
        billing_day: 1,
        since_ms: None,
        billing_source: None,
    });
    let pool = Pool {
        id: "pool".into(),
        subscription: "fixture".into(),
        harness: Harness::Codex,
        kind: QuotaWindowKind::FiveHour,
        scope: None,
        vendor: "openai".into(),
        tracked_from: at,
        increase_ms: ts + 1,
        reading: Reading {
            last_ms: ts + 1,
            ..Default::default()
        },
        window_start: at,
        window_minutes: Some(300),
        plans: vec![PlanSpan {
            from: at,
            plan: "fixture".into(),
        }],
        pending: BTreeSet::new(),
        separate_unknown: false,
        before_zero: None,
    };
    store.save_quota_rate_pool(&pool.id, &pool).unwrap();
    store
        .quota_rate_add_rise(
            &pool.id,
            pool.plan(),
            1,
            Rise {
                from_ms: at,
                through_ms: ts + 1,
                window_ms: at,
                percent: 2.0,
            },
        )
        .unwrap();
    let ctx = Ctx {
        store: &store,
        settings: &settings,
        now_ms: ts + 5,
    };
    let revision = store.quota_rate_revision().unwrap();
    let inputs = AttributionInputs::load(&ctx).unwrap();
    let priors = update_evidence(
        &ctx,
        &pool,
        pool.plan(),
        &inputs.attribution(&settings.subscriptions[0]),
        &Peers::load_devices(&ctx, None).unwrap(),
        &revision,
        true,
    )
    .unwrap()
    .unwrap();
    assert_eq!(priors.buckets[0].costs["gpt-6.3-astra"], 1.0);

    store.reprice_all(&FixturePrice).unwrap();
    let ctx = Ctx {
        store: &store,
        settings: &settings,
        now_ms: ts + 5,
    };
    assert!(refresh_repriced_evidence(&ctx).unwrap());
    let evidence = store
        .quota_rate_evidence::<BucketHistory>(&pool.id, pool.plan())
        .unwrap()
        .unwrap();
    assert_eq!(evidence.buckets[0].costs["gpt-6.3-astra"], 4.0);
    assert_eq!(evidence.buckets[0].costs["gpt-6.2-sol"], 1.0);
    assert!(!refresh_repriced_evidence(&ctx).unwrap());
}

#[test]
fn a_fit_saved_before_separate_fast_weights_reads_as_it_was() {
    let mut weights: Weights = serde_json::from_value(serde_json::json!({
        "models": {
            "gpt": {"value":1.4,"confidence":"high","evidence":30.0},
            "gpt [Standard]": {"value":1.0,"confidence":"medium","evidence":15.0},
            "gpt [Fast?]": {"value":null,"confidence":"default","evidence":2.0},
            "gpt-6.3-astra": {"value":1.5,"confidence":"high","evidence":30.0}
        },
        "reference":"gpt [Standard]"
    }))
    .unwrap();
    weights.read_folded();
    let rows: Vec<_> = weights.rows("pool").collect();
    assert_eq!(rows.len(), 2);
    assert!(rows[0].reference);
    assert_eq!(weights.estimate("gpt", 3.0), (3.0, 0.0));
    // The combined weight already contains the Fast usage.
    assert_eq!(weights.estimate("gpt-6.3-astra [Fast?]", 2.0), (3.0, 0.0));

    let bucket = Bucket {
        costs: BTreeMap::from([
            ("gpt".into(), 1.),
            ("gpt [Standard]".into(), 2.),
            ("gpt [Fast?]".into(), 4.),
            ("gpt [Fast]".into(), 8.),
        ]),
        ..Default::default()
    };
    let saved: Bucket = serde_json::from_value(serde_json::to_value(bucket).unwrap()).unwrap();
    assert_eq!(
        saved.costs,
        BTreeMap::from([
            ("gpt".into(), 3.),
            ("gpt [Fast?]".into(), 4.),
            ("gpt [Fast]".into(), 8.)
        ])
    );
}

const MAIN: &str = "gpt-6.3-astra";
const FAST: &str = "gpt-6.3-astra [Fast?]";

/// One bucket per entry. Standard uses 1 % per dollar.
fn tier_buckets(costs: &[(f64, f64)], ratio: f64) -> Vec<Bucket> {
    costs
        .iter()
        .enumerate()
        .map(|(index, &(standard, fast))| {
            let used = standard + ratio * fast;
            Bucket {
                at: index as i64 * 6 * HOUR,
                window: index as i64 / 28,
                observed: used,
                matched: used,
                costs: [(MAIN, standard), (FAST, fast)]
                    .into_iter()
                    .filter(|(_, cost)| *cost > 0.0)
                    .map(|(name, cost)| (name.into(), cost))
                    .collect(),
                ..Bucket::default()
            }
        })
        .collect()
}

fn row(fit: &weights::Fit, name: &str) -> QuotaModelWeight {
    fit.weights
        .rows("pool")
        .find(|row| row.model == name)
        .unwrap()
}

#[test]
fn mixed_standard_and_fast_usage_recovers_both_weights() {
    for ratio in [2.0, 2.4, 1.3] {
        let costs = [(5., 0.), (0., 4.), (6., 1.), (1., 5.), (3., 3.)].repeat(4);
        let fit = weights::fit(&tier_buckets(&costs, ratio), &Weights::default()).unwrap();
        assert!((fit.rate - 1.0).abs() < 0.02, "{ratio} {}", fit.rate);
        let (main, fast) = (row(&fit, MAIN), row(&fit, FAST));
        assert!(main.reference && main.weight == 1.0);
        assert!(
            (fast.weight - ratio).abs() < 0.05,
            "{ratio} {}",
            fast.weight
        );
        assert_ne!(fast.confidence, "default");
        assert_eq!(
            (main.official_multiple, fast.official_multiple),
            (None, Some(2.0))
        );
    }
}

#[test]
fn the_published_multiple_applies_until_fast_has_enough_evidence() {
    // No fit has seen Fast yet.
    let fit = weights::fit(&tier_buckets(&[(5., 0.); 8], 2.0), &Weights::default()).unwrap();
    assert_eq!(fit.weights.estimate(FAST, 3.0), (6.0, 0.0));
    // A model without a published multiple keeps the rule for unknown weights.
    let unlisted = "gpt-demo [Fast?]";
    assert_eq!(fit.weights.estimate(unlisted, 3.0), (3.0, 3.0));

    // A little Fast with an odd reading must not move Standard or the weight.
    let standard = fit.rate;
    let mut buckets = tier_buckets(&[(5., 0.), (4., 1.), (5., 0.)].repeat(4), 2.0);
    buckets.extend(
        tier_buckets(&[(0., 1.)], 7.0)
            .into_iter()
            .map(|mut bucket| {
                bucket.at = 12 * 6 * HOUR;
                bucket
            }),
    );
    let fit = weights::fit(&buckets, &fit.weights).unwrap();
    assert!((fit.rate - standard).abs() < 0.03, "{}", fit.rate);
    let fast = row(&fit, FAST);
    assert_eq!((fast.weight, fast.confidence.as_str()), (2.0, "default"));
    assert_eq!(fast.evidence_percent, 7.0);

    // Only Fast: the total still fits, and Standard follows from the multiple.
    let fit = weights::fit(&tier_buckets(&[(0., 4.); 12], 2.0), &Weights::default()).unwrap();
    assert!((fit.rate - 1.0).abs() < 1e-6);
    assert!(row(&fit, MAIN).reference);
    assert_eq!(row(&fit, FAST).weight, 2.0);
}

#[test]
#[ignore = "release-mode timing of one fit"]
fn tier_fit_time() {
    // 90 days of six-hour buckets, with both modes split.
    let costs = [(5., 0.), (0., 4.), (6., 1.), (1., 5.), (3., 3.)].repeat(72);
    let buckets = tier_buckets(&costs, 2.4);
    let began = std::time::Instant::now();
    let fit = weights::fit(&buckets, &Weights::default()).unwrap();
    let first = began.elapsed();
    let began = std::time::Instant::now();
    plan_fits::backtest(&buckets, 1, &Units::default());
    println!("fit {first:?}, backtest {:?}", began.elapsed());
    assert_ne!(row(&fit, FAST).confidence, "default");
    assert!(first.as_millis() < 50);
}

#[test]
fn a_large_jump_from_the_published_multiple_needs_a_second_fit() {
    let buckets = tier_buckets(&[(5., 0.), (0., 4.)].repeat(8), 5.0);
    let first = weights::fit(&buckets, &Weights::default()).unwrap();
    assert_eq!(row(&first, FAST).confidence, "default");
    let saved: Weights =
        serde_json::from_value(serde_json::to_value(&first.weights).unwrap()).unwrap();
    let second = weights::fit(&buckets, &saved).unwrap();
    assert!((row(&second, FAST).weight - 5.0).abs() < 0.05);
    assert!((second.rate - 1.0).abs() < 0.02);
}

#[test]
fn confirmed_fast_dollars_do_not_count_the_multiple_twice() {
    let confirmed = "gpt-6.3-astra [Fast]";
    let mut weights = Weights::default();
    // Priced at twice the standard rate and charged twice the quota.
    weights.units.multiples.insert(confirmed.into(), 1.0);
    let mut buckets = tier_buckets(&[(5., 0.), (4., 0.)].repeat(4), 2.0);
    buckets[7].costs.insert(confirmed.into(), 1.0);
    buckets[7].matched += 1.0;
    let fit = weights::fit(&buckets, &weights).unwrap();
    assert_eq!(row(&fit, confirmed).weight, 1.0);
}
