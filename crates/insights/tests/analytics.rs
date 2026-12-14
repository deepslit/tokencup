mod common;

use tokencup_insights::{breakdown, breakdown_excluding, requests, requests_excluding, series};
use tokencup_model::{
    BreakdownBy, Harness, RequestQuery, RequestSort, RequestStatus, SeriesBucket, TimeRange,
    TokenCounts, UsageSink,
};

use common::{close, event, range, Fixture, DAY, HOUR};

fn query(range: TimeRange) -> RequestQuery {
    RequestQuery {
        range,
        harness: None,
        model: None,
        project_id: None,
        session_id: None,
        status: None,
        sort: None,
        limit: 100,
        offset: 0,
        cursor: None,
    }
}

#[test]
fn request_filters_sorts_and_totals() {
    let mut fixture = Fixture::new();
    let day = fixture.day;
    fixture
        .store
        .record_route(Harness::Claude, "official", day)
        .unwrap();
    fixture
        .store
        .record_route(Harness::Claude, "manual:kimi", day + 1)
        .unwrap();
    let mut a = event("a", day, Harness::Claude, Some("/work/alpha"), 4.0);
    a.model = "claude-sonnet".into();
    a.latency_ms = Some(1600);
    a.ttft_ms = Some(100);
    let mut b = event("b", day + 1, Harness::Claude, Some("/work/beta"), 2.0);
    b.model = "kimi-k2".into();
    b.tokens.output = 2_000;
    b.latency_ms = Some(999);
    b.is_error = true;
    let mut c = event("c", day + 2, Harness::Codex, Some("/work/alpha"), 3.0);
    c.model = "gpt-5".into();
    c.session_id.clone_from(&a.session_id);
    c.tokens.output = 400;
    c.latency_ms = Some(3_000);
    fixture
        .store
        .insert_events(vec![
            a,
            b,
            c,
            event("outside", day + HOUR, Harness::Claude, None, 80.0),
        ])
        .unwrap();
    let ctx = fixture.ctx(day + HOUR);
    let base = query(range(day, day + HOUR));
    let all = requests(&ctx, &base, None).unwrap();
    let a = all.rows.iter().find(|row| row.id == "a").unwrap();
    assert_eq!(a.project_name.as_deref(), Some("alpha"));
    assert_eq!(a.speed, Some(40.0));
    assert_eq!(a.tool_calls, 2);
    assert!(all.rows.iter().all(|row| row.device_id.is_none()));
    let b = &all.rows[1];
    assert_eq!(b.speed, None);
    assert_eq!(b.status, RequestStatus::Error);
    let filters = [
        (
            RequestQuery {
                harness: Some(Harness::Claude),
                ..base.clone()
            },
            vec!["b", "a"],
        ),
        (
            RequestQuery {
                model: Some("gpt-5".into()),
                ..base.clone()
            },
            vec!["c"],
        ),
        (
            RequestQuery {
                project_id: a.project_id.clone(),
                ..base.clone()
            },
            vec!["c", "a"],
        ),
        (
            RequestQuery {
                session_id: Some("a".into()),
                ..base.clone()
            },
            vec!["c", "a"],
        ),
        (
            RequestQuery {
                status: Some(RequestStatus::Ok),
                ..base.clone()
            },
            vec!["c", "a"],
        ),
        (
            RequestQuery {
                status: Some(RequestStatus::Error),
                ..base.clone()
            },
            vec!["b"],
        ),
        (
            RequestQuery {
                harness: Some(Harness::Claude),
                model: Some("kimi-k2".into()),
                project_id: b.project_id.clone(),
                session_id: Some("b".into()),
                status: Some(RequestStatus::Error),
                ..base.clone()
            },
            vec!["b"],
        ),
    ];
    for (filter, ids) in filters {
        let page = requests(&ctx, &filter, None).unwrap();
        assert_eq!(page.total, ids.len() as u64);
        assert_eq!(
            page.rows
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ids
        );
    }
    for (sort, ids) in [
        (None, ["c", "b", "a"]),
        (Some(RequestSort::Newest), ["c", "b", "a"]),
        (Some(RequestSort::Oldest), ["a", "b", "c"]),
        (Some(RequestSort::CostDesc), ["a", "c", "b"]),
        (Some(RequestSort::TokensDesc), ["b", "c", "a"]),
        (Some(RequestSort::LatencyDesc), ["c", "a", "b"]),
    ] {
        let page = requests(
            &ctx,
            &RequestQuery {
                sort,
                ..base.clone()
            },
            None,
        )
        .unwrap();
        assert_eq!(
            page.rows
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ids
        );
    }
    let page = requests(
        &ctx,
        &RequestQuery {
            limit: 1,
            offset: 1,
            ..base
        },
        None,
    )
    .unwrap();
    assert_eq!(page.total, 3);
    assert_eq!(page.rows[0].id, "b");
}

#[test]
fn request_page_clamps_and_keeps_total_past_end() {
    let mut fixture = Fixture::new();
    let day = fixture.day;
    fixture
        .store
        .insert_events(
            (0..503)
                .map(|index| event(&index.to_string(), day, Harness::Kimi, None, 1.0))
                .collect(),
        )
        .unwrap();
    let ctx = fixture.ctx(day);
    let mut query = query(range(day, day + 1));
    query.limit = 999;
    let first = requests(&ctx, &query, None).unwrap();
    assert_eq!(first.rows.len(), 500);
    assert_eq!(first.total, 503);
    query.offset = 500;
    let next = requests(&ctx, &query, None).unwrap();
    assert_eq!(next.rows.len(), 3);
    assert!(next
        .rows
        .iter()
        .all(|row| first.rows.iter().all(|prior| prior.id != row.id)));
    for (limit, offset) in [(100, 503), (0, 0)] {
        query.limit = limit;
        query.offset = offset;
        let page = requests(&ctx, &query, None).unwrap();
        assert_eq!(page.total, 503);
        assert!(page.rows.is_empty());
    }
}

#[test]
fn breakdown_formulas_and_dimensions() {
    let mut fixture = Fixture::new();
    let day = fixture.day;
    fixture
        .store
        .record_route(Harness::Claude, "official", day)
        .unwrap();
    fixture
        .store
        .record_route(Harness::Codex, "relay", day)
        .unwrap();
    let mut first = event("a", day, Harness::Claude, Some("/work/alpha"), 4.0);
    first.model = "claude-opus".into();
    first.latency_ms = Some(1_100);
    first.ttft_ms = Some(100);
    first.timing_estimated = true;
    let mut second = first.clone();
    second.id = "b".into();
    second.harness = Harness::Codex;
    second.latency_ms = Some(2_300);
    second.ttft_ms = Some(300);
    second.is_error = true;
    let mut zero = event("c", day + 4, Harness::Claude, Some("/work/beta"), 1.0);
    zero.model = "unknown-model".into();
    zero.tokens = TokenCounts::default();
    fixture
        .store
        .insert_events(vec![first, second, zero])
        .unwrap();
    let ctx = fixture.ctx(day + HOUR);
    let range = range(day, day + HOUR);
    let rows = breakdown(&ctx, range, BreakdownBy::Model, None).unwrap();
    let model = &rows[0];
    assert_eq!(model.key, "claude-opus");
    assert_eq!(model.harnesses, vec![Harness::Claude, Harness::Codex]);
    assert_eq!((model.requests, model.errors), (2, 1));
    assert_eq!(model.success_rate, Some(0.5));
    assert_eq!(model.speed, Some(45.0));
    assert_eq!(model.ttft_ms, Some(200.0));
    assert_eq!(model.speed_p90, Some(60.0));
    assert_eq!(model.ttft_p90_ms, Some(300.0));
    assert_eq!(model.trend_cost, [8.0]);
    assert!(model.timing_estimated);
    assert_eq!(model.cache_hit_rate, Some(0.7));
    close(model.cost_per_m_output.unwrap(), 8_000_000.0 / 120.0);
    assert_eq!(rows[1].speed, None);
    assert_eq!(rows[1].ttft_ms, None);
    assert_eq!(rows[1].cache_hit_rate, None);
    assert_eq!(rows[1].cost_per_m_output, None);
    assert!(!rows[1].timing_estimated);

    let harness = breakdown(&ctx, range, BreakdownBy::Harness, None).unwrap();
    assert_eq!(harness[0].key, "claude");
    assert_eq!(harness[0].requests, 2);
    let project = breakdown(&ctx, range, BreakdownBy::Project, None).unwrap();
    assert_eq!(project[0].label, "alpha");
    assert_eq!(project[1].label, "beta");
    assert_eq!(project[0].speed, Some(45.0));
    assert_eq!(project[1].speed, None);

    for by in [BreakdownBy::Model, BreakdownBy::Project] {
        let filtered = breakdown_excluding(&ctx, range, by, None, &[Harness::Codex]).unwrap();
        let row = &filtered[0];
        assert_eq!(row.harnesses, [Harness::Claude]);
        assert_eq!((row.requests, row.errors, row.cost_usd), (1, 0, 4.0));
        assert_eq!(row.ttft_ms, Some(100.0));
        assert_eq!(row.speed, Some(60.0));
        assert_eq!(row.trend_cost, [4.0]);
    }
    let mut q = query(range);
    q.limit = 1;
    let first = requests_excluding(&ctx, &q, None, &[Harness::Codex]).unwrap();
    assert_eq!(first.total, 2);
    assert_eq!(first.rows[0].harness, Harness::Claude);
    assert!(first.next_cursor.is_some());
    q.cursor = first.next_cursor;
    let last = requests_excluding(&ctx, &q, None, &[Harness::Codex]).unwrap();
    assert_eq!(last.rows.len(), 1);
    assert_eq!(last.rows[0].harness, Harness::Claude);
    assert_ne!(last.rows[0].id, first.rows[0].id);
    assert!(last.next_cursor.is_none());
    let both = requests_excluding(
        &ctx,
        &query(range),
        None,
        &[Harness::Codex, Harness::Claude],
    )
    .unwrap();
    assert_eq!(both.total, 0);
    assert!(both.rows.is_empty());
}

#[test]
fn series_zero_buckets_distinct_sessions_and_previous_range() {
    let mut fixture = Fixture::new();
    let from = fixture.day + HOUR;
    let mut earlier = event("previous", from - 4 * HOUR, Harness::Claude, None, 5.0);
    earlier.is_error = true;
    let mut first = event("first", from, Harness::Claude, None, 1.0);
    first.is_error = true;
    let mut second = event("second", from + 2 * HOUR, Harness::Claude, None, 2.0);
    second.session_id.clone_from(&first.session_id);
    fixture
        .store
        .insert_events(vec![
            earlier,
            first,
            second,
            event("too-early", from - 4 * HOUR - 1, Harness::Claude, None, 9.0),
            event("too-late", from + 4 * HOUR, Harness::Claude, None, 9.0),
        ])
        .unwrap();
    let ctx = fixture.ctx(from + 4 * HOUR);
    let report = series(&ctx, range(from, from + 4 * HOUR), SeriesBucket::Auto, None).unwrap();
    assert_eq!(report.bucket, SeriesBucket::Hour);
    assert_eq!(
        report
            .points
            .iter()
            .filter(|point| point.requests == 0)
            .count(),
        report.points.len() - 2
    );
    assert_eq!(
        (
            report.totals.requests,
            report.totals.sessions,
            report.totals.errors
        ),
        (2, 1, 1)
    );
    assert_eq!(report.totals.cost_usd, 3.0);
    assert_eq!(report.totals.cache_hit_rate, Some(0.7));
    assert_eq!(
        (
            report.previous.requests,
            report.previous.sessions,
            report.previous.errors
        ),
        (1, 1, 1)
    );
    assert_eq!(report.previous.cost_usd, 5.0);
    assert_eq!(report.previous_points.len(), report.points.len());
    for (current, previous) in report.points.iter().zip(&report.previous_points) {
        assert_eq!(current.start_ms - previous.start_ms, 4 * HOUR);
    }
    assert_eq!(
        report
            .previous_points
            .iter()
            .map(|point| point.requests)
            .sum::<u64>(),
        1
    );
    for (width, bucket) in [
        (2 * DAY, SeriesBucket::Hour),
        (2 * DAY + 1, SeriesBucket::Day),
        (90 * DAY, SeriesBucket::Day),
        (90 * DAY + 1, SeriesBucket::Week),
    ] {
        assert_eq!(
            series(&ctx, range(from, from + width), SeriesBucket::Auto, None)
                .unwrap()
                .bucket,
            bucket
        );
    }
}

#[test]
fn pruned_daily_rollups_and_retained_requests_are_counted_once() {
    let mut fixture = Fixture::new();
    let day = chrono::Local::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .earliest()
        .unwrap()
        .timestamp_millis();
    let mut retained = event("retained", day + 3 * HOUR, Harness::Claude, None, 4.0);
    retained.session_id = "pruned".into();
    fixture
        .store
        .insert_events(vec![
            event("pruned", day, Harness::Claude, None, 2.0),
            retained,
        ])
        .unwrap();
    assert_eq!(
        fixture.store.prune_events_before(day + 2 * HOUR).unwrap(),
        1
    );
    let ctx = fixture.ctx(day + DAY);
    let window = range(day - DAY, day + DAY);
    assert_eq!(requests(&ctx, &query(window), None).unwrap().total, 1);
    let groups = breakdown(&ctx, window, BreakdownBy::Model, None).unwrap();
    assert_eq!(groups[0].requests, 2);
    assert_eq!(groups[0].cost_usd, 6.0);
    let series = series(&ctx, window, SeriesBucket::Day, None).unwrap();
    assert_eq!(series.totals.requests, 2);
    assert_eq!(series.totals.sessions, 1);
    assert_eq!(
        series
            .points
            .iter()
            .map(|point| point.cost_usd)
            .sum::<f64>(),
        6.0
    );
}

#[test]
fn keyset_paging_uses_each_sort_key_and_ignores_offset() {
    for sort in [
        RequestSort::Newest,
        RequestSort::Oldest,
        RequestSort::CostDesc,
        RequestSort::TokensDesc,
        RequestSort::LatencyDesc,
    ] {
        let mut fixture = Fixture::new();
        let day = fixture.day;
        let make = |id: &str, ts, cost, output, latency| {
            let mut item = event(id, ts, Harness::Claude, None, cost);
            item.tokens.output = output;
            item.latency_ms = latency;
            item
        };
        fixture
            .store
            .insert_events(vec![
                make("a", day + 1, 3.0, 300, Some(3)),
                make("b", day + 1, 3.0, 300, Some(3)),
                make("c", day + 2, 2.0, 200, None),
                make("d", day + 3, 1.0, 100, None),
            ])
            .unwrap();
        let mut query = RequestQuery {
            sort: Some(sort),
            ..query(range(day, day + HOUR))
        };
        let expected = requests(&fixture.ctx(day), &query, None).unwrap().rows;
        query.limit = 1;
        let first = requests(&fixture.ctx(day), &query, None).unwrap();
        let new_ts = if sort == RequestSort::Oldest {
            day
        } else {
            day + 4
        };
        fixture
            .store
            .insert_events(vec![make("fresh", new_ts, 9.0, 900, Some(9))])
            .unwrap();
        let mut actual = first.rows;
        query.cursor = first.next_cursor;
        query.offset = 999;
        while query.cursor.is_some() {
            let page = requests(&fixture.ctx(day), &query, None).unwrap();
            assert_eq!(page.total, 5);
            assert_eq!(page.rows.len(), 1);
            actual.extend(page.rows);
            query.cursor = page.next_cursor;
        }
        assert_eq!(actual, expected, "{sort:?}");
    }
}

#[test]
fn model_groups_partition_every_point_and_keep_top_eight() {
    let mut fixture = Fixture::new();
    let day = fixture.day;
    fixture
        .store
        .insert_events(
            (0..12)
                .map(|i| {
                    let mut row = event(
                        &format!("ev-{i}"),
                        day + i % 3 * HOUR,
                        Harness::Codex,
                        None,
                        i as f64 + 0.125,
                    );
                    row.model = format!("gpt-fixture-{i}");
                    row.is_error = i % 2 == 0;
                    row
                })
                .collect(),
        )
        .unwrap();
    let ctx = fixture.ctx(day);
    let range = range(day, day + 4 * HOUR);
    let grouped = tokencup_insights::series_grouped(
        &ctx,
        range,
        SeriesBucket::Auto,
        Some(BreakdownBy::Model),
        None,
    )
    .unwrap();
    let ungrouped = series(&ctx, range, SeriesBucket::Auto, None).unwrap();
    assert_eq!(grouped.points, ungrouped.points);
    assert_eq!(grouped.totals, ungrouped.totals);
    let groups = grouped.groups.unwrap();
    assert_eq!(groups.len(), 9);
    assert_eq!(groups[0].key, "gpt-fixture-11");
    assert_eq!(groups[7].key, "gpt-fixture-4");
    assert_eq!(groups[8].key, "other");
    for (i, point) in grouped.points.iter().enumerate() {
        let mut tokens = TokenCounts::default();
        let mut sums = (0, 0, 0.0);
        for group in &groups {
            let contribution = &group.points[i];
            assert_eq!(contribution.start_ms, point.start_ms);
            tokens.add(&contribution.tokens);
            sums.0 += contribution.requests;
            sums.1 += contribution.errors;
            sums.2 += contribution.cost_usd;
        }
        assert_eq!(tokens, point.tokens);
        assert_eq!(sums, (point.requests, point.errors, point.cost_usd));
    }
}

#[test]
fn drill_down_intersects_model_project_device_and_subscription() {
    use tokencup_insights::{
        heatmap_scoped, model_stats_scoped, overview_scoped, project_scoped, projects_scoped,
        recap_scoped, rhythm_scoped, sessions_scoped,
    };
    use tokencup_model::{DeviceScope, RecapPeriod, SessionQuery, Subscription};

    let mut fixture = Fixture::new();
    let day = fixture.day;
    let make = |id: &str, ts, model: &str, path: &str| {
        let mut item = event(id, ts, Harness::Claude, Some(path), 1.0);
        item.model = model.into();
        item
    };
    fixture
        .store
        .record_route(Harness::Claude, "official", day)
        .unwrap();
    fixture
        .store
        .record_route(Harness::Claude, "relay", day + HOUR)
        .unwrap();
    fixture
        .store
        .insert_events(vec![
            make("official", day + 1, "claude-sonnet", "/work/beta"),
            make("model", day + HOUR + 1, "claude-opus", "/work/alpha"),
            make("project", day + HOUR + 2, "claude-sonnet", "/work/beta"),
            make("chosen", day + HOUR + 3, "claude-sonnet", "/work/alpha"),
        ])
        .unwrap();
    fixture.settings.subscriptions.push(Subscription {
        id: "fixture-sub".into(),
        label: "Fixture".into(),
        monthly_usd: 10.0,
        harnesses: vec![Harness::Claude],
        model_prefixes: vec!["claude".into()],
        billing_day: 1,
        billing_source: None,
        since_ms: None,
    });
    let ctx = fixture.ctx(day + HOUR);
    let span = range(day, day + DAY);
    let page = requests(&ctx, &query(span), None).unwrap();
    let project_id = page
        .rows
        .iter()
        .find(|row| row.id == "chosen")
        .unwrap()
        .project_id
        .clone()
        .unwrap();
    let scope = DeviceScope {
        devices: vec![fixture.store.local_device_id().unwrap()],
        subscription: Some("fixture-sub".into()),
        model: Some("claude-sonnet".into()),
        project_id: Some(project_id.clone()),
    };
    let without_subscription = DeviceScope {
        subscription: None,
        ..scope.clone()
    };
    let long = recap_scoped(
        &ctx,
        range(day, day + 7 * DAY),
        RecapPeriod::Month,
        Some(&without_subscription),
    )
    .unwrap();
    assert_eq!(long.requests, 1);
    assert_eq!(long.longest_session.unwrap().session_id, "chosen");
    let scope = Some(&scope);
    assert_eq!(
        requests(&ctx, &query(span), scope).unwrap().rows[0].id,
        "chosen"
    );
    assert_eq!(overview_scoped(&ctx, span, scope).unwrap().requests, 1);
    assert_eq!(projects_scoped(&ctx, span, scope).unwrap().len(), 1);
    assert!(project_scoped(&ctx, &project_id, span, scope)
        .unwrap()
        .is_some());
    assert_eq!(
        sessions_scoped(
            &ctx,
            &SessionQuery {
                limit: 10,
                range: Some(span),
                ..Default::default()
            },
            scope
        )
        .unwrap()[0]
            .requests,
        1
    );
    assert_eq!(
        model_stats_scoped(&ctx, span, scope).unwrap()[0].requests,
        1
    );
    assert_eq!(
        heatmap_scoped(&ctx, 2025, scope)
            .unwrap()
            .iter()
            .map(|cell| cell.requests)
            .sum::<u64>(),
        1
    );
    assert_eq!(
        rhythm_scoped(&ctx, span, scope)
            .unwrap()
            .iter()
            .map(|cell| cell.requests)
            .sum::<u64>(),
        1
    );
    assert_eq!(
        recap_scoped(&ctx, span, RecapPeriod::Month, scope)
            .unwrap()
            .requests,
        1
    );
    assert_eq!(
        breakdown(&ctx, span, BreakdownBy::Harness, scope).unwrap()[0].requests,
        1
    );
    assert_eq!(
        series(&ctx, span, SeriesBucket::Auto, scope)
            .unwrap()
            .totals
            .requests,
        1
    );
}

#[test]
fn tier_continuity_across_speed_windows_and_filtered_reads() {
    use tokencup_insights::{live, model_stats};
    use tokencup_model::{DeviceScope, PriceSource, Pricer};
    struct Prices;
    impl Pricer for Prices {
        fn cost_usd(&self, _: Harness, model: &str, _: &TokenCounts) -> Option<f64> {
            Some(if model.ends_with("[Fast]") { 3. } else { 1. })
        }
        fn price_source(&self, _: Harness, model: &str) -> Option<(PriceSource, Option<String>)> {
            Some(match model {
                "gpt-demo [Fast?]" => (PriceSource::Estimated, Some("gpt-demo".into())),
                "gpt-demo [Standard]" => (PriceSource::Manual, None),
                _ => (PriceSource::Listed, None),
            })
        }
        fn cache_savings_usd(&self, _: Harness, _: &str, _: &TokenCounts) -> Option<f64> {
            None
        }
    }
    let mut fixture = Fixture::new();
    fixture.store.set_pricer(std::sync::Arc::new(Prices));
    let day = fixture.day;
    let mut events = Vec::new();
    for (index, suffix) in ["", " [Standard]", " [Fast?]", " [Fast]"]
        .iter()
        .enumerate()
    {
        for j in 0..150 {
            let at = day + HOUR + j + if index == 0 { 0 } else { DAY };
            let mut e = event(&format!("tier-{index}-{j}"), at, Harness::Codex, None, 0.);
            e.model = format!("gpt-demo{suffix}");
            e.cost_usd = None;
            e.session_id = format!("session-{j}");
            e.ttft_ms = Some(100);
            e.latency_ms = Some(if index == 0 { 2100 } else { 1100 });
            events.push(e);
        }
    }
    fixture.store.insert_events(events).unwrap();
    let period = range(day, day + 2 * DAY);
    let ctx = fixture.ctx(period.to_ms - 1);
    let old = model_stats(&ctx, range(day, day + DAY)).unwrap();
    let recent = model_stats(&ctx, range(day + DAY, period.to_ms)).unwrap();
    assert_eq!(old.len(), 1);
    assert_eq!(recent.len(), 2);
    let ordinary = recent.iter().find(|r| r.model == old[0].model).unwrap();
    assert_eq!(old[0].output_tokens_per_sec, Some(30.));
    assert_eq!(ordinary.output_tokens_per_sec, Some(60.));
    assert_eq!(ordinary.requests, 150);
    // Requested and confirmed Fast are one row with two prices.
    let fast = recent
        .iter()
        .find(|r| r.model == "gpt-demo [Fast]")
        .unwrap();
    assert_eq!(fast.price_source, None);
    let parts = [ordinary, fast].map(|row| row.billing.as_ref().unwrap().as_slice());
    assert_eq!(parts.map(<[_]>::len), [1, 2]);
    let parts = parts.concat();
    assert!(parts.iter().any(|p| p.price_source == PriceSource::Manual));
    assert!(parts
        .iter()
        .any(|p| p.price_source == PriceSource::Estimated && p.estimated_cost_usd == 150.));
    let stats = model_stats(&ctx, period).unwrap();
    assert_eq!(stats.len(), 2);
    let fast = stats.iter().find(|r| r.model == "gpt-demo [Fast]").unwrap();
    assert_eq!((fast.requests, fast.cost_usd), (300, 600.));
    // Both rows add up to the former single row.
    let total = |f: fn(&tokencup_model::ModelStats) -> f64| stats.iter().map(f).sum::<f64>();
    assert_eq!(
        (total(|r| r.requests as f64), total(|r| r.cost_usd)),
        (600., 900.)
    );
    assert_eq!(total(|r| r.tokens.output as f64), 36000.);
    for key in ["gpt-demo [Fast?]", "gpt-demo [Fast]"] {
        let scope = DeviceScope {
            model: Some(key.into()),
            ..Default::default()
        };
        let rows = breakdown(&ctx, period, BreakdownBy::Model, Some(&scope)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].key.as_str(), rows[0].requests),
            ("gpt-demo [Fast]", 300)
        );
        assert_eq!(
            (rows[0].speed, rows[0].estimated_cost_usd),
            (Some(60.), Some(150.))
        );
        assert_eq!(
            requests(&ctx, &query(period), Some(&scope)).unwrap().total,
            300
        );
    }
    let overview = tokencup_insights::overview(&ctx, period).unwrap();
    assert_eq!(overview.by_model.len(), 2);
    let grouped = tokencup_insights::series_grouped(
        &ctx,
        period,
        SeriesBucket::Day,
        Some(BreakdownBy::Model),
        None,
    )
    .unwrap();
    assert_eq!(grouped.groups.unwrap().len(), 2);
    // The year names a model once, in whatever mode it ran.
    let recap =
        tokencup_insights::recap(&ctx, period, tokencup_model::RecapPeriod::Custom).unwrap();
    assert_eq!(recap.favorite_model.as_deref(), Some("gpt-demo"));
    assert_eq!((recap.by_model.len(), recap.by_model[0].requests), (1, 600));
    let models = tokencup_insights::model_days(&ctx, period).unwrap();
    assert_eq!((models.len(), models[0].row.key.as_str()), (1, "gpt-demo"));
    assert_eq!(
        (models[0].row.requests, models[0].row.cost_usd),
        (600, 900.)
    );
    assert_eq!(
        models[0].days.iter().map(|day| day.requests).sum::<u64>(),
        600
    );
    let scope = DeviceScope {
        model: Some("gpt-demo [Standard]".into()),
        ..Default::default()
    };
    let rows = breakdown(&ctx, period, BreakdownBy::Model, Some(&scope)).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].requests, rows[0].cost_usd, rows[0].tokens.output),
        (300, 300., 18000)
    );
    assert_eq!(rows[0].estimated_cost_usd, None);
    assert_eq!(rows[0].speed, Some(45.));
    let page = requests(&ctx, &query(period), Some(&scope)).unwrap();
    assert_eq!(page.total, 300);
    for (label, read) in [
        (
            "live",
            (&|| {
                live(&ctx).unwrap();
            }) as &dyn Fn(),
        ),
        ("stats", &|| {
            model_stats(&ctx, period).unwrap();
        }),
        ("filtered breakdown", &|| {
            breakdown(&ctx, period, BreakdownBy::Model, Some(&scope)).unwrap();
        }),
    ] {
        read();
        let mut samples: Vec<_> = (0..21)
            .map(|_| {
                let start = std::time::Instant::now();
                read();
                start.elapsed()
            })
            .collect();
        samples.sort();
        eprintln!(
            "B99 {label} 600 events median {:?} p95 {:?}",
            samples[10], samples[19]
        );
    }
}
