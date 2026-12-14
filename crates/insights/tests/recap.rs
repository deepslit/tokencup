mod common;

use std::time::Instant;

use tokencup_insights::{model_stats, overview, projects, recap, rhythm, sessions};
use tokencup_model::{Harness, RecapPeriod, SessionMeta, SessionQuery, Subscription, UsageSink};

use common::{close, event, midnight, range, Fixture, DAY, HOUR, MINUTE};

#[test]
fn recap_matches_read_models_and_highlights_visible_usage() {
    let mut f = Fixture::new();
    let jan_30 = midnight(2025, 1, 30);
    let feb_1 = jan_30 + 2 * DAY;
    let late = feb_1 + 90 * MINUTE;
    let report_range = range(jan_30, feb_1 + 2 * DAY);
    let alpha = Some("/synthetic-recap/alpha");
    let beta = Some("/synthetic-recap/beta");
    let hidden = Some("/synthetic-recap/hidden");
    let mut first = event("first", jan_30 + 12 * HOUR, Harness::Claude, alpha, 7.0);
    first.model = "expensive".into();
    let earlier_night = event(
        "earlier-night",
        feb_1 - 10 * MINUTE,
        Harness::Claude,
        alpha,
        3.0,
    );
    let hidden_first = event("hidden-first", jan_30, Harness::Kimi, hidden, 100.0);
    let mut hidden_night = event(
        "hidden-night",
        feb_1 + 5 * HOUR,
        Harness::Kimi,
        hidden,
        100.0,
    );
    hidden_night.tool_names = vec!["secret-tool".into()];
    let mut night = event("night", late, Harness::Codex, beta, 1.0);
    night.tool_names.push("edit".into());
    f.store
        .insert_events(vec![
            event("prior", jan_30 - HOUR, Harness::Codex, beta, 5.0),
            hidden_first,
            first,
            earlier_night,
            night,
            event("repeat", feb_1 + 12 * HOUR, Harness::Claude, alpha, 6.0),
            hidden_night,
            event("outside", report_range.to_ms, Harness::Gemini, beta, 100.0),
        ])
        .unwrap();

    let records = f.store.project_records().unwrap();
    let hidden_id = &records
        .iter()
        .find(|record| record.name == "hidden")
        .unwrap()
        .id;
    let beta_id = &records
        .iter()
        .find(|record| record.name == "beta")
        .unwrap()
        .id;
    f.store.set_project_hidden(hidden_id, true).unwrap();
    f.store.rename_project(beta_id, "Renamed Beta").unwrap();
    for (id, cwd, harness, started_ms, last_active_ms) in [
        ("night", beta, Harness::Codex, jan_30 - DAY, late),
        (
            "hidden-night",
            hidden,
            Harness::Kimi,
            jan_30 - 2 * DAY,
            feb_1 + 5 * HOUR,
        ),
    ] {
        f.store
            .upsert_session(SessionMeta {
                harness,
                session_id: id.into(),
                cwd: cwd.map(str::to_owned),
                project_id: None,
                git_branch: None,
                title: Some(format!("Session {id}")),
                started_ms,
                last_active_ms,
                source_path: None,
            })
            .unwrap();
    }
    assert!(f
        .store
        .set_session_rating(Harness::Codex, "night", Some(1))
        .unwrap());
    f.settings.subscriptions = [None, Some(feb_1 + 12 * HOUR), Some(report_range.to_ms)]
        .into_iter()
        .enumerate()
        .map(|(i, since_ms)| Subscription {
            id: i.to_string(),
            harnesses: vec![Harness::Codex],
            model_prefixes: vec!["unused".into()],
            label: format!("Plan {i}"),
            monthly_usd: 30.4375,
            billing_day: 1,
            since_ms,
            billing_source: None,
        })
        .collect();

    let ctx = f.ctx(report_range.to_ms);
    let report = recap(&ctx, report_range, RecapPeriod::Year).unwrap();
    let overview = overview(&ctx, report_range).unwrap();
    assert_eq!(report.period, RecapPeriod::Year);
    assert_eq!(report.range, report_range);
    assert_eq!(report.tokens, overview.tokens);
    close(report.cost_usd, overview.cost_usd);
    assert_eq!(
        (report.requests, report.sessions, report.projects),
        (4, 4, 2)
    );
    assert_eq!(
        (report.requests, report.sessions, report.projects),
        (
            overview.requests,
            overview.sessions,
            overview.active_projects
        )
    );
    assert_eq!(report.vs_previous, overview.vs_previous);
    let delta = report.vs_previous.unwrap();
    close(delta.cost_pct.unwrap(), 240.0);
    close(delta.requests_pct.unwrap(), 300.0);
    assert_eq!(report.by_harness, overview.by_harness);
    assert_eq!(report.by_model, overview.by_model);
    assert_eq!(report.rhythm, rhythm(&ctx, report_range).unwrap());
    close(report.subscription_usd, 5.5);
    assert_eq!((report.active_days, report.longest_streak_days), (3, 3));
    assert_eq!(report.first_event_ms, Some(jan_30 + 12 * HOUR));
    assert_eq!(report.latest_night_ms, Some(late));
    assert_eq!(report.latest_night_project.as_deref(), Some("Renamed Beta"));
    let busiest = report.busiest_day.unwrap();
    assert_eq!(busiest.date, "2025-02-01");
    assert_eq!(busiest.requests, 2);
    close(busiest.cost_usd, 7.0);
    assert_eq!(report.favorite_model.as_deref(), Some("model"));
    let mut top_project = projects(&ctx, report_range).unwrap().remove(0);
    top_project.series_bucket = None;
    assert_eq!(report.top_project, Some(top_project));
    let expected = sessions(
        &ctx,
        &SessionQuery {
            range: Some(report_range),
            limit: 100,
            ..Default::default()
        },
    )
    .unwrap()
    .into_iter()
    .find(|session| session.session_id == "night");
    assert_eq!(report.longest_session, expected);
    assert_eq!(
        report
            .top_tools
            .iter()
            .map(|tool| (tool.name.as_str(), tool.count))
            .collect::<Vec<_>>(),
        [("search", 4), ("edit", 1)]
    );
    assert_eq!(
        report
            .series
            .iter()
            .map(|point| point.requests)
            .collect::<Vec<_>>(),
        [1, 1, 2, 0]
    );
}

#[test]
fn series_switches_after_92_days_and_retains_empty_buckets() {
    let mut f = Fixture::new();
    let start = midnight(2025, 1, 15);
    let mar_1 = midnight(2025, 3, 1);
    f.store
        .insert_events(vec![
            event("jan", start, Harness::Claude, None, 1.0),
            event("mar", mar_1, Harness::Kimi, None, 2.0),
        ])
        .unwrap();
    let ctx = f.ctx(start + 93 * DAY);
    let daily = recap(&ctx, range(start, start + 92 * DAY), RecapPeriod::Quarter).unwrap();
    assert_eq!(daily.series.len(), 92);
    assert_eq!(daily.series[0].ts_ms, start);
    assert_eq!(daily.series[1].requests, 0);
    let monthly = recap(
        &ctx,
        range(start, start + 92 * DAY + 1),
        RecapPeriod::Custom,
    )
    .unwrap();
    assert_eq!(
        monthly
            .series
            .iter()
            .map(|point| (point.ts_ms, point.requests))
            .collect::<Vec<_>>(),
        [
            (midnight(2025, 1, 1), 1),
            (midnight(2025, 2, 1), 0),
            (mar_1, 1),
            (midnight(2025, 4, 1), 0),
        ]
    );
    assert_eq!(daily.requests, monthly.requests);
}

#[test]
fn speed_uses_model_stats_filters_and_twenty_eligible_samples() {
    let mut f = Fixture::new();
    let mut events = Vec::new();
    for (name, count, output, generation_ms) in [
        ("quick", 20, 100, 200),
        ("frequent", 25, 100, 1_000),
        ("too-few", 19, 500, 200),
        ("short-generation", 20, 500, 199),
        ("too-few-tokens", 20, 49, 200),
    ] {
        for i in 0..count {
            let mut e = event(
                &format!("{name}-{i}"),
                f.day + HOUR,
                Harness::Claude,
                None,
                0.0,
            );
            e.model = if name == "quick" && i >= 10 {
                "quick [Standard]".into()
            } else {
                name.into()
            };
            e.tokens.output = output;
            e.ttft_ms = Some(50);
            e.latency_ms = Some(50 + generation_ms);
            events.push(e);
        }
    }
    f.store.insert_events(events).unwrap();
    let range = range(f.day, f.day + DAY);
    let ctx = f.ctx(range.to_ms);
    let expected = model_stats(&ctx, range)
        .unwrap()
        .into_iter()
        .find(|model| model.model == "quick")
        .unwrap();
    assert_eq!(expected.output_tokens_per_sec, Some(500.0));
    let report = recap(&ctx, range, RecapPeriod::Custom).unwrap();
    assert_eq!(
        report.fastest_model.as_deref(),
        Some(expected.model.as_str())
    );
    assert_eq!(report.favorite_model.as_deref(), Some("frequent"));
}

#[test]
fn a_split_model_stays_the_favorite_and_fast_can_be_the_fastest() {
    let mut f = Fixture::new();
    let mut events = Vec::new();
    for (model, count, generation_ms) in [
        ("main", 30, 1_000),
        ("main [Fast?]", 25, 400),
        ("main [Fast]", 25, 400),
        ("rival", 60, 800),
    ] {
        for i in 0..count {
            let id = format!("{model}-{i}");
            let mut e = event(&id, f.day + HOUR, Harness::Codex, None, 1.0);
            e.model = model.into();
            e.tokens.output = 100;
            e.ttft_ms = Some(50);
            e.latency_ms = Some(50 + generation_ms);
            events.push(e);
        }
    }
    f.store.insert_events(events).unwrap();
    let range = range(f.day, f.day + DAY);
    let report = recap(&f.ctx(range.to_ms), range, RecapPeriod::Year).unwrap();
    assert_eq!(report.favorite_model.as_deref(), Some("main"));
    assert_eq!(report.fastest_model.as_deref(), Some("main [Fast]"));
    let models: Vec<_> = report
        .by_model
        .iter()
        .map(|row| (row.key.as_str(), row.requests))
        .collect();
    assert_eq!(models, [("main", 80), ("rival", 60)]);
}

#[test]
fn breakdowns_and_tools_fold_only_after_their_limits() {
    let mut f = Fixture::new();
    let events = Harness::ALL[..12]
        .iter()
        .enumerate()
        .map(|(i, &harness)| {
            let mut row = event(
                &format!("event-{i}"),
                f.day + 12 * HOUR,
                harness,
                None,
                i as f64,
            );
            row.model = format!("model-{i}");
            row.tool_names.push(format!("tool-{i:02}"));
            row
        })
        .collect();
    f.store.insert_events(events).unwrap();
    let report = recap(
        &f.ctx(f.day + DAY),
        range(f.day, f.day + DAY),
        RecapPeriod::Week,
    )
    .unwrap();
    for breakdown in [report.by_harness, report.by_model] {
        assert_eq!(breakdown.len(), 11);
        assert_eq!(breakdown[10].key, "__other__");
        assert_eq!(breakdown[10].sessions, 2);
        assert_eq!(breakdown[10].requests, 2);
        close(breakdown[10].cost_usd, 1.0);
    }
    assert_eq!(report.top_tools.len(), 8);
    assert_eq!(report.top_tools[0].name, "search");
    assert_eq!(report.top_tools[0].count, 12);
    assert_eq!(report.top_tools[7].name, "tool-06");
    assert_eq!(report.persona.id, "polyglot");
}

#[test]
fn pruned_detail_keeps_rollup_totals_and_streaks() {
    let mut f = Fixture::new();
    f.store
        .insert_events(vec![
            event(
                "a",
                f.day,
                Harness::Claude,
                Some("/synthetic-recap/kept"),
                1.0,
            ),
            event(
                "b",
                f.day + DAY,
                Harness::Claude,
                Some("/synthetic-recap/kept"),
                2.0,
            ),
        ])
        .unwrap();
    assert_eq!(f.store.prune_events_older_than(0).unwrap(), 2);
    let report = recap(
        &f.ctx(f.day + 3 * DAY),
        range(f.day, f.day + 3 * DAY),
        RecapPeriod::Month,
    )
    .unwrap();
    assert_eq!(report.requests, 2);
    assert_eq!((report.active_days, report.longest_streak_days), (2, 2));
    assert_eq!(report.first_event_ms, None);
    assert_eq!(report.latest_night_ms, None);
    assert!(report.top_tools.is_empty());
    assert_eq!(report.top_project.unwrap().requests, 2);
}

#[test]
fn empty_range_has_zeros_and_default_persona() {
    let mut f = Fixture::new();
    f.seed_usage();
    let report = recap(&f.ctx(f.day), range(f.day, f.day), RecapPeriod::Custom).unwrap();
    assert_eq!(report.requests, 0);
    assert_eq!(report.tokens.total(), 0);
    close(report.cost_usd, 0.0);
    close(report.subscription_usd, 0.0);
    assert_eq!(
        (
            report.sessions,
            report.projects,
            report.active_days,
            report.longest_streak_days
        ),
        (0, 0, 0, 0)
    );
    assert!(report.vs_previous.is_none());
    assert!(report.first_event_ms.is_none());
    assert!(report.busiest_day.is_none());
    assert!(report.latest_night_ms.is_none());
    assert!(report.latest_night_project.is_none());
    assert!(report.favorite_model.is_none());
    assert!(report.fastest_model.is_none());
    assert!(report.top_project.is_none());
    assert!(report.longest_session.is_none());
    assert!(report.token_equivalence.is_none());
    assert!(
        report.by_model.is_empty()
            && report.by_harness.is_empty()
            && report.top_tools.is_empty()
            && report.series.is_empty()
    );
    assert_eq!(report.rhythm.len(), 168);
    assert!(report
        .rhythm
        .iter()
        .all(|cell| cell.requests == 0 && cell.cost_usd == 0.0));
    assert_eq!(report.persona.id, "architect");
}

#[test]
#[ignore = "release-mode performance check"]
fn year_recap_performance() {
    let mut f = Fixture::new();
    let start = midnight(2025, 1, 1);
    let end = start + 365 * DAY;
    let events = (0..365)
        .flat_map(|day| {
            (0..300).map(move |i| {
                let mut row = event(
                    &format!("{day}-{i}"),
                    start + day * DAY + i as i64 * DAY / 300,
                    Harness::ALL[i % 6],
                    Some(&format!("/synthetic-recap/project-{}", i % 20)),
                    0.25,
                );
                row.model = format!("model-{}", i % 15);
                row.session_id = format!("{day}-session-{}", i % 40);
                row.latency_ms = Some(450);
                row.ttft_ms = Some(50);
                row
            })
        })
        .collect();
    assert_eq!(f.store.insert_events(events).unwrap(), 109_500);
    let now = Instant::now();
    let report = recap(&f.ctx(end), range(start, end), RecapPeriod::Year).unwrap();
    let elapsed = now.elapsed();
    println!("year recap = {elapsed:?}");
    // Also exercise the same page and single-session paths as the desktop.
    // Keep these measurements outside the recap's own timing window.
    let query = SessionQuery {
        range: Some(range(start, end)),
        limit: 61,
        ..SessionQuery::default()
    };
    let now = Instant::now();
    let page = f.store.sessions(&query).unwrap();
    let page_time = now.elapsed();
    assert_eq!(page.len(), 61);
    let top = &page[0];
    let now = Instant::now();
    let single = f
        .store
        .sessions(&SessionQuery {
            harness: Some(top.meta.harness),
            session_id: Some(top.meta.session_id.clone()),
            ..query
        })
        .unwrap();
    println!(
        "year sessions page = {page_time:?}, single = {:?}",
        now.elapsed()
    );
    assert_eq!(single.as_slice(), std::slice::from_ref(top));
    assert_eq!(report.requests, 109_500);
    assert_eq!(report.series.len(), 12);
    assert!(elapsed.as_secs_f64() < 0.300, "year recap took {elapsed:?}");
}
