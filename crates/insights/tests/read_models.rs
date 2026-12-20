mod common;

use std::time::Instant;

use common::{close, event, midnight, range, Fixture, DAY, HOUR, MINUTE};
use serde_json::json;
use tokencup_insights::{
    heatmap, live, model_stats, overview, project, projects, quotas, rhythm, series, sessions,
    settings, subscription_roi, sync_status, SyncSource,
};
use tokencup_model::{
    DeviceScope, Harness, QuotaSink, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind,
    SeriesBucket, SessionMeta, SessionQuery, Subscription, ThemePref, UsageSink, WidgetSize,
};

#[test]
fn full_project_lists_match_individual_timestamp_reads_on_all_chart_grains() {
    let mut f = Fixture::new();
    let start = f.day;
    let mut rows = Vec::new();
    for day in [0, 1, 3, 45, 89, 91, 120] {
        for i in 0..6 {
            let mut row = event(
                &format!("point-{day}-{i}"),
                start + day * DAY + i as i64 * 3 * HOUR + 5,
                Harness::ALL[i % 2],
                Some(&format!("/synthetic-projects/group-{}", i % 3)),
                i as f64 + 0.25,
            );
            row.session_id = format!("shared-{}", i % 2);
            row.model = format!("model-{}", i % 4);
            rows.push(row);
        }
    }
    f.store.insert_events(rows).unwrap();
    let compare = |f: &Fixture| {
        let ctx = f.ctx(start + 125 * DAY);
        for (from, to) in [
            (0, DAY),
            (1, 5 * DAY),
            (0, 90 * DAY),
            (0, 121 * DAY),
            (HOUR, 120 * DAY + HOUR),
            (42 * DAY, 124 * DAY),
        ] {
            let period = range(start + from, start + to);
            let all = projects(&ctx, period).unwrap();
            let project_requests = all.iter().map(|p| p.requests).sum::<u64>();
            for summary in all {
                let scoped = project(&ctx, &summary.id, period).unwrap().unwrap();
                assert!(scoped.task_stats.is_some());
                assert_eq!(
                    summary,
                    tokencup_model::ProjectSummary {
                        task_stats: None,
                        ..scoped
                    }
                );
                assert_eq!(
                    summary.series.iter().map(|p| p.requests).sum::<u64>(),
                    summary.requests
                );
            }
            let models = model_stats(&ctx, period).unwrap();
            assert_eq!(
                models.iter().map(|m| m.requests).sum::<u64>(),
                project_requests,
                "model requests for {from}..{to}"
            );
            assert_eq!(
                overview(&ctx, period).unwrap().requests,
                project_requests,
                "overview requests for {from}..{to}"
            );
        }
    };
    compare(&f);
    let hidden = f.store.project_records().unwrap().remove(0);
    f.store.set_project_hidden(&hidden.id, true).unwrap();
    compare(&f);
    f.store.prune_events_before(start + 3 * DAY).unwrap();
    compare(&f);
}

#[test]
fn overview_at_hourly_cutoff_and_midnight() {
    let mut f = Fixture::new();
    f.seed_usage();
    let ctx = f.ctx(f.day + 2 * DAY);
    let result = overview(&ctx, range(f.day, f.day + 2 * DAY)).unwrap();
    assert_eq!(result.series.len(), 48);
    assert!(result.series_by_harness.is_none());
    assert_eq!(result.series[0].ts_ms, f.day);
    close(result.series[0].cost_usd, 2.0);
    assert_eq!(result.series[1].requests, 0);
    assert_eq!(result.series[2].tokens, 160);
    assert_eq!(result.series[23].requests, 1);
    assert_eq!(result.series[24].ts_ms, f.day + DAY);
    assert_eq!(result.series[24].requests, 1);
    assert_eq!(result.series[47].requests, 0);
    assert_eq!(
        (result.requests, result.sessions, result.active_projects),
        (4, 2, 1)
    );
    assert_eq!(result.tokens.total(), 640);
    close(result.cost_usd, 14.0);
    close(result.cache_hit_rate, 0.7);
    close(result.cache_savings_usd, 1.0);
    close(result.error_rate, 0.25);
    assert_eq!(result.by_harness[0].label, "Claude Code");
    assert_eq!(result.by_harness[0].harness, Some(Harness::Claude));
    assert_eq!(result.by_project[1].label, "No project");
    assert_eq!(result.by_model[0].key, "model");
    let delta = result.vs_previous.unwrap();
    close(delta.cost_pct.unwrap(), 100.0);
    close(delta.tokens_pct.unwrap(), 300.0);
    close(delta.requests_pct.unwrap(), 300.0);
}

#[test]
fn long_range_trims_both_edges_and_fills_empty_days() {
    let mut f = Fixture::new();
    f.seed_usage();
    let ctx = f.ctx(f.day + 4 * DAY);
    let query = range(f.day + 1, f.day + 3 * DAY + 5);
    let result = overview(&ctx, query).unwrap();
    assert_eq!(
        result.series.iter().map(|p| p.requests).collect::<Vec<_>>(),
        [2, 1, 0, 0]
    );
    assert_eq!(result.series[0].ts_ms, f.day);
    close(result.cost_usd, 12.0);
    assert_eq!(result.requests, 3);
    let stacks = result.series_by_harness.as_ref().unwrap();
    assert_eq!(
        stacks.iter().map(|stack| stack.harness).collect::<Vec<_>>(),
        [Harness::Claude, Harness::Codex]
    );
    for (index, point) in result.series.iter().enumerate() {
        assert!(stacks.iter().all(|stack| {
            stack.points.len() == result.series.len() && stack.points[index].ts_ms == point.ts_ms
        }));
        assert_eq!(
            stacks
                .iter()
                .map(|stack| stack.points[index].tokens)
                .sum::<u64>(),
            point.tokens
        );
        assert_eq!(
            stacks
                .iter()
                .map(|stack| stack.points[index].requests)
                .sum::<u64>(),
            point.requests
        );
        close(
            stacks
                .iter()
                .map(|stack| stack.points[index].cost_usd)
                .sum(),
            point.cost_usd,
        );
    }
    let delta = result.vs_previous.unwrap();
    close(delta.cost_pct.unwrap(), 100.0 / 3.0);
    close(delta.requests_pct.unwrap(), 50.0);

    let summaries = projects(&ctx, query).unwrap();
    assert_eq!(summaries.len(), 1);
    let first = &summaries[0];
    assert_eq!(first.root_path, "/work/alpha");
    assert_eq!(first.name, "alpha");
    assert_eq!(first.last_active_ms, f.day + DAY);
    assert_eq!(first.harnesses, [Harness::Claude]);
    assert_eq!(first.top_model.as_deref(), Some("next-model"));
    assert_eq!(
        first.series.iter().map(|p| p.requests).collect::<Vec<_>>(),
        [1, 1, 0, 0]
    );
    assert_eq!(first.sessions, 1);
    let scoped = project(&ctx, &first.id, query).unwrap().unwrap();
    assert!(scoped.task_stats.is_some());
    assert_eq!(
        tokencup_model::ProjectSummary {
            task_stats: None,
            ..scoped
        },
        *first
    );
    let beta = f
        .store
        .project_records()
        .unwrap()
        .into_iter()
        .find(|p| p.root_path == "/work/beta")
        .unwrap();
    assert!(project(&ctx, &beta.id, query).unwrap().is_none());
}

#[test]
fn project_series_uses_auto_buckets_and_clips_both_edges() {
    let zone = jiff::tz::TimeZone::system();
    let start = "2025-01-06"
        .parse::<jiff::civil::Date>()
        .unwrap()
        .to_zoned(zone)
        .unwrap()
        .timestamp()
        .as_millisecond()
        + 8 * HOUR
        + 51 * MINUTE;
    for (days, bucket, count) in [
        (1, SeriesBucket::Hour, 25),
        (7, SeriesBucket::Day, 8),
        (365, SeriesBucket::Week, 53),
    ] {
        let mut f = Fixture::new();
        let end = start + days * DAY;
        let path = Some("/work/bucket-test");
        f.store
            .insert_events(
                [
                    ("before", start - 1, 99.0),
                    ("first", start, 2.0),
                    ("middle", start + 16 * HOUR, 3.0),
                    ("last", end - 1, 5.0),
                    ("after", end, 99.0),
                ]
                .map(|(id, ts, cost)| event(id, ts, Harness::Claude, path, cost))
                .into(),
            )
            .unwrap();
        let query = range(start, end);
        let ctx = f.ctx(end);
        let cards = projects(&ctx, query).unwrap();
        assert_eq!(cards.len(), 1);
        let card = &cards[0];
        assert_eq!(card.series_bucket, Some(bucket));
        assert_eq!(card.series.len(), count);
        assert_eq!(card.requests, 3);
        assert_eq!(card.tokens.total(), 480);
        close(card.cost_usd, 10.0);
        assert_eq!(card.series[0].requests, if days == 365 { 2 } else { 1 });
        assert_eq!(card.series[count - 1].requests, 1);
        assert!(card.series.iter().any(|point| point.requests == 0));
        assert_eq!(
            card.series.iter().map(|p| p.requests).sum::<u64>(),
            card.requests
        );
        assert_eq!(
            card.series.iter().map(|p| p.tokens).sum::<u64>(),
            card.tokens.total()
        );
        close(card.series.iter().map(|p| p.cost_usd).sum(), card.cost_usd);
        let scoped = project(&ctx, &card.id, query).unwrap().unwrap();
        assert!(scoped.task_stats.is_some());
        assert_eq!(
            tokencup_model::ProjectSummary {
                task_stats: None,
                ..scoped
            },
            *card
        );

        let scope = DeviceScope {
            project_id: Some(card.id.clone()),
            ..DeviceScope::default()
        };
        let expected = series(&ctx, query, SeriesBucket::Auto, Some(&scope)).unwrap();
        assert_eq!(expected.bucket, bucket);
        assert_eq!(expected.points.len(), count);
        for (point, expected) in card.series.iter().zip(expected.points) {
            assert_eq!(point.ts_ms, expected.start_ms);
            assert_eq!(point.requests, expected.requests);
            assert_eq!(point.tokens, expected.tokens.total());
            close(point.cost_usd, expected.cost_usd);
        }
    }
}

#[test]
fn empty_delta_fields_and_ranges() {
    let mut f = Fixture::new();
    let mut prior = event("free", f.day - 1, Harness::Kimi, None, 0.0);
    prior.tokens = Default::default();
    f.store.insert_events(vec![prior]).unwrap();
    let ctx = f.ctx(f.day);
    let result = overview(&ctx, range(f.day, f.day + HOUR)).unwrap();
    let delta = result.vs_previous.unwrap();
    assert_eq!(delta.cost_pct, None);
    assert_eq!(delta.tokens_pct, None);
    close(delta.requests_pct.unwrap(), -100.0);
    let empty = overview(&ctx, range(f.day, f.day)).unwrap();
    assert!(empty.series.is_empty());
    assert!(empty.vs_previous.is_none());
}

#[test]
fn daily_overview_includes_a_complete_partial_day() {
    let mut f = Fixture::new();
    f.seed_usage();
    let to = f.day + 3 * DAY + 6;
    let result = overview(&f.ctx(to), range(f.day + 1, to)).unwrap();
    assert_eq!(result.requests, 4);
    assert_eq!(result.sessions, 3);
    assert_eq!(result.series[3].requests, 1);
    close(result.series[3].cost_usd, 13.0);
    let stacked = result.series_by_harness.unwrap();
    assert_eq!(stacked[1].harness, Harness::Codex);
    assert_eq!(stacked[1].points[3], result.series[3]);
}

#[test]
fn breakdown_other_folds_totals_and_distinct_sessions() {
    let mut f = Fixture::new();
    let rows = (1..=13)
        .map(|n| {
            let mut row = event(
                &format!("event-{n}"),
                f.day,
                Harness::Gemini,
                Some(&format!("c:/work/project-{n}")),
                f64::from(n),
            );
            row.model = format!("model-{n}");
            row.session_id = "shared".into();
            row
        })
        .collect();
    f.store.insert_events(rows).unwrap();
    let result = overview(&f.ctx(f.day), range(f.day, f.day + DAY)).unwrap();
    assert_eq!(result.sessions, 1);
    assert_eq!(result.active_projects, 13);
    for list in [result.by_model, result.by_project] {
        assert_eq!(list.len(), 11);
        close(list[0].cost_usd, 13.0);
        close(list[9].cost_usd, 4.0);
        let folded = &list[10];
        assert_eq!(
            (folded.key.as_str(), folded.label.as_str()),
            ("__other__", "Other")
        );
        assert_eq!(
            (folded.requests, folded.sessions, folded.tokens.total()),
            (3, 1, 480)
        );
        close(folded.cost_usd, 6.0);
    }
}

#[test]
fn maps_session_rows_and_reports_sync_state() {
    let mut f = Fixture::new();
    f.seed_usage();
    f.store
        .upsert_session(SessionMeta {
            harness: Harness::Claude,
            session_id: "shared".into(),
            project_id: None,
            cwd: Some("/work/alpha".into()),
            git_branch: Some("feature".into()),
            title: Some("Debug search".into()),
            started_ms: f.day - 20,
            last_active_ms: f.day + DAY,
            source_path: None,
        })
        .unwrap();
    assert!(f
        .store
        .set_session_rating(Harness::Claude, "shared", Some(1))
        .unwrap());
    let ctx = f.ctx(f.day + DAY);
    let result = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range(f.day, f.day + DAY)),
            search: Some("DEBUG".into()),
            project_id: f
                .store
                .get_session(Harness::Claude, "shared")
                .unwrap()
                .unwrap()
                .project_id,
            limit: 1,
            ..SessionQuery::default()
        },
    )
    .unwrap();
    let row = &result[0];
    assert_eq!(row.session_id, "shared");
    assert_eq!(row.harness, Harness::Claude);
    assert_eq!(row.started_ms, f.day - 20);
    assert_eq!(row.last_active_ms, f.day + DAY);
    assert_eq!(row.cwd.as_deref(), Some("/work/alpha"));
    assert_eq!(row.title.as_deref(), Some("Debug search"));
    assert_eq!(row.git_branch.as_deref(), Some("feature"));
    assert_eq!(row.models, ["model"]);
    assert_eq!(row.rating, Some(1));
    assert_eq!(
        (row.requests, row.tool_calls, row.tokens.total()),
        (2, 4, 320)
    );
    close(row.cost_usd, 5.0);

    let status = sync_status(
        &ctx,
        true,
        &[SyncSource {
            harness: Harness::Claude,
            detected: true,
            last_sync_ms: Some(f.day),
            last_error: Some("synthetic failure".into()),
        }],
    )
    .unwrap();
    assert!(status.syncing);
    let claude = &status.sources[0];
    assert_eq!(claude.harness, Harness::Claude);
    assert!(claude.detected);
    assert_eq!(claude.events_total, 4);
    assert_eq!(claude.last_sync_ms, Some(f.day));
    assert_eq!(claude.last_error.as_deref(), Some("synthetic failure"));
    let codex = &status.sources[1];
    assert_eq!(codex.events_total, 2);
    assert!(!codex.detected);
    assert_eq!(codex.last_sync_ms, None);
}

#[test]
fn live_reports_per_request_median_for_parallel_sessions() {
    let mut f = Fixture::new();
    let now = f.day + 10_000;
    let rows = (0..102)
        .map(|i| {
            let id = format!("parallel-{i}");
            let mut row = event(&id, now, Harness::Codex, None, 0.0);
            row.session_id = id;
            // Codex logs no first-token time, so timed requests are long.
            (row.tokens.output, row.latency_ms) = match i {
                100 => (400, Some(999)),
                101 => (2_000, Some(1_000)),
                _ => (4_000, Some(80_000)),
            };
            row.tokens.reasoning = row.tokens.output / 2;
            row
        })
        .collect();
    f.store.insert_events(rows).unwrap();
    let ctx = f.ctx(now);
    let subscriptions = tokencup_insights::SubscriptionCache::load(ctx.store, now).unwrap();
    let (result, speeds) = subscriptions.live_local_with_speeds(&ctx).unwrap();
    assert_eq!(result.active_sessions, 102);
    assert_eq!(result.session_output_tokens_per_sec, Some(50.0));
    assert_eq!(speeds.rejected(), 2);
    assert_eq!(speeds.median_at(now + 300_000), Some(50.0));
    assert_eq!(speeds.median_at(now + 300_001), None);
    assert!(result.output_tokens_per_sec > 700.0);
    let model = model_stats(&ctx, range(f.day, f.day + HOUR)).unwrap();
    assert_eq!(model[0].output_tokens_per_sec, Some(50.0));
}

#[test]
fn live_median_counts_untimed_requests_only_when_long() {
    let mut f = Fixture::new();
    let now = f.day + 10_000;
    let mut rows = Vec::new();
    // Short Codex replies: the wait before output would read as ~24 tok/s.
    for i in 0..5 {
        let mut row = event(&format!("short-{i}"), now - i, Harness::Codex, None, 0.0);
        row.session_id = format!("short-{i}");
        row.tokens.output = 120;
        row.latency_ms = Some(5_000);
        row.timing_estimated = true;
        rows.push(row);
    }
    let mut long = event("long", now, Harness::Codex, None, 0.0);
    long.tokens.output = tokencup_store::UNTIMED_MIN_OUTPUT * 2;
    long.latency_ms = Some(40_000);
    long.timing_estimated = true;
    rows.push(long);
    // A short request with a first-token time keeps the plain rule.
    let mut timed = event("timed", now, Harness::Claude, None, 0.0);
    timed.tokens.output = 120;
    timed.ttft_ms = Some(2_000);
    timed.latency_ms = Some(3_000);
    timed.timing_estimated = true;
    rows.push(timed);
    f.store.insert_events(rows).unwrap();
    let ctx = f.ctx(now);
    let subscriptions = tokencup_insights::SubscriptionCache::load(ctx.store, now).unwrap();
    let (result, speeds) = subscriptions.live_local_with_speeds(&ctx).unwrap();
    assert_eq!(speeds.sample_count(), 2);
    assert_eq!(speeds.rejected(), 0);
    assert_eq!(result.session_output_tokens_per_sec, Some(85.0));
}

#[test]
fn model_stats_filters_timing_and_counts_rated_sessions_once() {
    let mut f = Fixture::new();
    let data = [
        ("up", 50, Some(100), Some(300), true),
        ("up", 200, Some(200), Some(1200), true),
        ("down", 49, Some(300), Some(2000), false),
        ("down", 400, Some(400), Some(599), false),
        ("unrated", 0, None, Some(600), true),
        ("unrated", 0, None, None, false),
    ];
    let mut rows: Vec<_> = data
        .into_iter()
        .enumerate()
        .map(|(i, (session, output, ttft, latency, estimated))| {
            let mut row = event(
                &format!("claude-{i}"),
                f.day + i as i64,
                Harness::Claude,
                Some("/work/alpha"),
                1.0,
            );
            row.session_id = session.into();
            row.tokens.output = output;
            row.ttft_ms = ttft;
            row.latency_ms = latency;
            row.timing_estimated = estimated;
            row.is_error = i == 0;
            row
        })
        .collect();
    let mut codex = event("codex", f.day, Harness::Codex, None, 0.0);
    codex.tokens.output = 1_800;
    codex.latency_ms = Some(30_000);
    codex.timing_estimated = true;
    codex.session_id = "up".into();
    rows.push(codex);
    f.store.insert_events(rows).unwrap();
    f.store
        .set_session_rating(Harness::Claude, "up", Some(1))
        .unwrap();
    f.store
        .set_session_rating(Harness::Claude, "down", Some(-1))
        .unwrap();
    f.store
        .set_session_rating(Harness::Codex, "up", Some(-1))
        .unwrap();
    let result = model_stats(&f.ctx(f.day), range(f.day, f.day + HOUR)).unwrap();
    let claude = &result[0];
    assert_eq!(
        (claude.model.as_str(), claude.harness),
        ("model", Harness::Claude)
    );
    assert_eq!(claude.requests, 6);
    assert_eq!(claude.tokens.output, 699);
    close(claude.avg_ttft_ms.unwrap(), 250.0);
    close(claude.p50_ttft_ms.unwrap(), 250.0);
    close(claude.output_tokens_per_sec.unwrap(), 225.0);
    close(claude.cost_per_m_output.unwrap(), 6_000_000.0 / 699.0);
    close(claude.cache_hit_rate, 0.7);
    close(claude.error_rate, 1.0 / 6.0);
    close(claude.thumbs_up_rate.unwrap(), 0.5);
    assert!(claude.timing_estimated);
    let codex = &result[1];
    assert_eq!(codex.harness, Harness::Codex);
    assert_eq!(codex.avg_ttft_ms, None);
    assert_eq!(codex.p50_ttft_ms, None);
    assert_eq!(codex.output_tokens_per_sec, Some(60.0));
    assert_eq!(codex.cost_per_m_output, Some(0.0));
    assert_eq!(codex.thumbs_up_rate, Some(0.0));
    assert!(codex.timing_estimated);
}

#[test]
fn live_separates_recent_sessions_from_output_contributors_and_request_speeds() {
    let mut f = Fixture::new();
    let now = f.day + HOUR;
    let mut rows = vec![];
    for i in 0..5 {
        let mut row = event(
            &format!("session-{i}"),
            now - i * MINUTE,
            Harness::Codex,
            None,
            0.0,
        );
        row.tokens.output = 1_560;
        row.latency_ms = Some(40_000);
        rows.push(row);
    }
    f.store.insert_events(rows).unwrap();
    let view = live(&f.ctx(now)).unwrap();
    close(view.output_tokens_per_sec, 26.0);
    assert_eq!(view.active_sessions, 5);
    assert_eq!(view.session_output_tokens_per_sec, Some(39.0));
    let output = view.output_by_harness.unwrap();
    assert_eq!(output.len(), 1);
    assert_eq!(output[0].harness, Harness::Codex);
    assert_eq!(output[0].sessions, 1);
    assert_eq!(output[0].last_output_ms, now);
    close(output[0].output_tokens, 1_560.0);

    let mut other = event("other", now + 1, Harness::Claude, None, 0.0);
    other.session_id = "session-0".into();
    let mut repeat = event("repeat", now + 1, Harness::Codex, None, 0.0);
    repeat.session_id = "session-0".into();
    let mut blank = event("empty", now + 5, Harness::Claude, None, 0.0);
    blank.tokens.output = 0;
    f.store.insert_events(vec![other, repeat, blank]).unwrap();
    let next = live(&f.ctx(now + 5)).unwrap();
    let output = next.output_by_harness.unwrap();
    assert_eq!(output.len(), 2);
    assert_eq!(next.active_sessions, 7);
    assert!(output
        .iter()
        .all(|h| h.sessions == 1 && h.last_output_ms == now + 1));
    close(
        output.iter().map(|h| h.output_tokens).sum(),
        next.output_tokens_per_sec * 60.0,
    );

    let quiet = live(&f.ctx(now + MINUTE + 2)).unwrap();
    assert!(quiet.output_by_harness.unwrap().is_empty());
    assert!(quiet.active_sessions > 0);
    close(quiet.output_tokens_per_sec, 0.0);
}

#[test]
fn live_distributes_a_forty_second_response_across_two_buckets() {
    let mut f = Fixture::new();
    let now = f.day + HOUR;
    let mut response = event("timed", now - 30_000, Harness::Claude, None, 1.0);
    response.tokens.output = 400;
    response.latency_ms = Some(40_000);
    response.timing_estimated = true;
    f.store.insert_events(vec![response]).unwrap();
    let result = live(&f.ctx(now)).unwrap();
    assert_eq!(result.tokens_per_sec_series.len(), 20);
    assert!(result.tokens_per_sec_series[..17]
        .iter()
        .all(|&rate| rate == 0.0));
    close(result.tokens_per_sec_series[17], 100.0 / 30.0);
    close(result.tokens_per_sec_series[18], 10.0);
    close(result.tokens_per_sec_series[19], 0.0);
    close(result.output_tokens_per_sec, 5.0);
    close(result.output_by_harness.unwrap()[0].output_tokens, 300.0);
}

#[test]
fn live_recent_speed_ages_out_with_the_five_minute_series_buckets() {
    let mut f = Fixture::new();
    let now = f.day + HOUR;
    let mut response = event("timed", now - 290_000, Harness::Codex, None, 1.0);
    response.tokens.output = 600;
    response.latency_ms = Some(20_000);
    let mut last_output = event("untimed", now - 70_000, Harness::Claude, None, 1.0);
    last_output.tokens.output = 150;
    let mut tool_use = event("tool", now, Harness::Claude, None, 0.0);
    tool_use.tokens.output = 0;
    f.store
        .insert_events(vec![response, last_output, tool_use])
        .unwrap();

    let read_at = |age_ms| live(&f.ctx(now + age_ms)).unwrap();
    let starting = read_at(0);
    assert_eq!(starting.output_tokens_per_sec, 0.0);
    close(starting.recent_output_tokens_per_sec.unwrap(), 1.5);
    close(read_at(5_000).recent_output_tokens_per_sec.unwrap(), 1.0);
    assert_eq!(read_at(10_000).recent_output_tokens_per_sec, Some(0.5));
    assert_eq!(read_at(230_000).recent_output_tokens_per_sec, Some(0.5));
    let expired = read_at(235_000);
    assert!(expired.active_sessions > 0);
    assert_eq!(expired.recent_output_tokens_per_sec, None);
    assert!(expired
        .tokens_per_sec_series
        .iter()
        .any(|&speed| speed > 0.0));
}

fn window(kind: QuotaWindowKind, label: &str, used: f64, reset: Option<i64>) -> QuotaWindow {
    QuotaWindow {
        kind,
        label: label.into(),
        used_percent: used,
        resets_at_ms: reset,
        window_minutes: None,
        scope: None,
    }
}

fn snapshot(at: i64, harness: Harness, key: &str, windows: Vec<QuotaWindow>) -> QuotaSnapshot {
    QuotaSnapshot {
        harness,
        account_key: key.into(),
        account_label: None,
        vendor: None,
        provider_id: None,
        plan: None,
        source: QuotaSource::SessionLog,
        fetched_ms: at,
        windows,
        credits_usd: None,
        error: None,
    }
}

#[test]
fn quota_forecasts_use_only_current_reset_period_and_fit_a_line() {
    use QuotaWindowKind::{Daily, FiveHour, Monthly, Weekly, WeeklyOpus, WeeklySonnet};
    let mut f = Fixture::new();
    let now = f.day;
    let reset = now + 20 * MINUTE;
    for (i, (age, rising, changed)) in [
        (105, 5.0, 2.0),
        (30, 20.0, 10.0),
        (20, 40.0, 25.0),
        (0, 50.0, 45.0),
    ]
    .into_iter()
    .enumerate()
    {
        f.store
            .record_quota(snapshot(
                now - age * MINUTE,
                Harness::Claude,
                "main",
                vec![
                    window(FiveHour, "5h", rising, None),
                    window(Weekly, "Weekly", 75.0, None),
                    window(WeeklyOpus, "Opus", rising, Some(reset)),
                    window(
                        WeeklySonnet,
                        "Sonnet",
                        changed,
                        Some(if i < 2 { reset } else { now + DAY }),
                    ),
                ],
            ))
            .unwrap();
    }
    // With unchanged reset timestamps a drop also starts a new period.
    for (age, used) in [(25, 90.0), (8, 10.0), (0, 20.0)] {
        f.store
            .record_quota(snapshot(
                now - age * MINUTE,
                Harness::Codex,
                "main",
                vec![window(Daily, "Daily", used, None)],
            ))
            .unwrap();
    }
    f.store
        .record_quota(snapshot(
            now,
            Harness::Codex,
            "other",
            vec![window(Monthly, "Monthly", 10.0, None)],
        ))
        .unwrap();

    let results = quotas(&f.ctx(now)).unwrap();
    assert_eq!(results.len(), 3);
    let claude = &results[0];
    let rate = 60.0 * 13.0 / 14.0;
    close(claude.forecasts[0].rate_pct_per_hour, rate);
    assert_eq!(
        claude.forecasts[0].hits_limit_at_ms,
        Some(now + ((50.0 / rate) * HOUR as f64).ceil() as i64)
    );
    assert!(!claude.forecasts[0].resets_first);
    close(claude.forecasts[1].rate_pct_per_hour, 0.0);
    assert_eq!(claude.forecasts[1].hits_limit_at_ms, None);
    assert!(claude.forecasts[2].resets_first);
    assert_eq!(claude.forecasts[2].hits_limit_at_ms, None);
    close(claude.forecasts[3].rate_pct_per_hour, 20.0 / 24.0);
    assert_eq!(claude.history.len(), 4);
    assert!(claude
        .history
        .iter()
        .all(|point| point.used_percent == 75.0));
    for codex in &results[1..] {
        close(codex.forecasts[0].rate_pct_per_hour, 0.0);
        assert_eq!(codex.forecasts[0].hits_limit_at_ms, None);
    }
}

#[test]
fn long_quota_forecasts_average_the_entire_current_window() {
    use QuotaWindowKind::{Monthly, Other, Weekly};

    let mut f = Fixture::new();
    let now = f.day;
    for (age, used) in [(30 * MINUTE, 14.0), (0, 26.0)] {
        f.store
            .record_quota(snapshot(
                now - age,
                Harness::Codex,
                "main",
                vec![
                    QuotaWindow {
                        window_minutes: Some(7 * 1440),
                        ..window(Weekly, "Weekly", used, Some(now + 118 * HOUR))
                    },
                    window(Monthly, "Monthly", used, None),
                    QuotaWindow {
                        window_minutes: Some(1440),
                        ..window(Other, "24h", used, None)
                    },
                ],
            ))
            .unwrap();
    }

    let views = quotas(&f.ctx(now)).unwrap();
    let forecasts = &views[0].forecasts;
    close(forecasts[0].rate_pct_per_hour, 0.52);
    assert!(forecasts[0].resets_first);
    assert_eq!(forecasts[0].hits_limit_at_ms, None);
    close(forecasts[1].rate_pct_per_hour, 0.5);
    close(forecasts[2].rate_pct_per_hour, 24.0);
}

#[test]
fn quota_history_retains_endpoints_and_uses_the_tightest_window() {
    use QuotaWindowKind::Other;
    let mut f = Fixture::new();
    for minute in (0..=120).rev().chain([26 * 60]) {
        f.store
            .record_quota(snapshot(
                f.day - minute * MINUTE,
                Harness::Kimi,
                "main",
                vec![
                    window(Other, "A", 10.0, None),
                    window(Other, "B", 30.0, None),
                ],
            ))
            .unwrap();
    }
    let views = quotas(&f.ctx(f.day)).unwrap();
    let history = &views[0].history;
    assert_eq!(history.len(), 96);
    assert_eq!(history[0].ts_ms, f.day - 120 * MINUTE);
    assert_eq!(history[95].ts_ms, f.day);
    assert!(history
        .windows(2)
        .all(|points| points[0].ts_ms < points[1].ts_ms));
    assert!(history.iter().all(|point| point.used_percent == 30.0));
}

#[test]
fn live_edges_cross_midnight_and_expired_quota_can_change_account() {
    use QuotaWindowKind::{FiveHour, Weekly};
    let mut f = Fixture::new();
    let now = f.day + 2 * MINUTE;
    let mut at_now = event("now", now, Harness::Claude, None, 3.0);
    at_now.session_id = "minute".into();
    let mut same_id = event("same-id", now - 1, Harness::Codex, None, 2.0);
    same_id.session_id = "minute".into();
    f.store
        .insert_events(vec![
            event(
                "inactive",
                now - 5 * MINUTE - 1,
                Harness::Claude,
                None,
                20.0,
            ),
            event("active", now - 5 * MINUTE, Harness::Claude, None, 20.0),
            event("slow", now - MINUTE - 1, Harness::Claude, None, 1.0),
            event("minute", now - MINUTE, Harness::Claude, None, 4.0),
            same_id,
            at_now,
            event("future", now + 1, Harness::Claude, None, 10.0),
        ])
        .unwrap();
    f.store
        .record_quota(snapshot(
            now,
            Harness::Claude,
            "main",
            vec![
                window(FiveHour, "Expired", 100.0, Some(now - 1)),
                window(Weekly, "Weekly", 70.0, None),
            ],
        ))
        .unwrap();
    f.store
        .record_quota(snapshot(
            now,
            Harness::Codex,
            "main",
            vec![window(FiveHour, "Available", 80.0, Some(now))],
        ))
        .unwrap();
    let result = live(&f.ctx(now)).unwrap();
    assert_eq!(result.ts_ms, now);
    assert_eq!(result.last_event_ms, Some(now + 1));
    close(result.output_tokens_per_sec, 3.0);
    // 10-minute sparkline: 20 buckets of 30 s, and the last minute's tokens land in the last two buckets.
    assert_eq!(result.tokens_per_sec_series.len(), 20);
    let recent: f64 = result.tokens_per_sec_series[18..].iter().sum::<f64>() * 30.0;
    assert!(recent >= 180.0 - 1e-9, "{:?}", result.tokens_per_sec_series);
    assert_eq!(result.active_sessions, 4);
    close(result.today_cost_usd, 10.0);
    assert_eq!(result.today_tokens, 640);
    let quota = result.tightest_quota.unwrap();
    assert_eq!(
        (quota.harness, quota.label.as_str()),
        (Harness::Codex, "Available")
    );
    assert_eq!(quota.resets_at_ms, Some(now));
    close(quota.used_percent, 80.0);
}

#[test]
fn heatmap_rhythm_and_roi() {
    let mut f = Fixture::new();
    f.seed_usage();
    f.settings.subscriptions = vec![
        Subscription {
            id: "plan".into(),
            harnesses: vec![Harness::Claude],
            model_prefixes: vec![],
            label: "Plan".into(),
            monthly_usd: 30.4375,
            billing_day: 1,
            since_ms: None,
            billing_source: None,
        },
        Subscription {
            id: "free".into(),
            harnesses: vec![Harness::Codex],
            model_prefixes: vec![],
            label: "Free".into(),
            monthly_usd: 0.0,
            billing_day: 1,
            since_ms: None,
            billing_source: None,
        },
        Subscription {
            id: "unused".into(),
            harnesses: vec![Harness::Opencode],
            model_prefixes: vec![],
            label: "Unused".into(),
            monthly_usd: 30.4375,
            billing_day: 1,
            since_ms: None,
            billing_source: None,
        },
    ];
    let ctx = f.ctx(f.day + DAY);
    let query = range(f.day, f.day + DAY + 12 * HOUR);
    let days = heatmap(&ctx, 2025).unwrap();
    assert_eq!(
        days.iter().map(|d| d.date.as_str()).collect::<Vec<_>>(),
        ["2025-01-05", "2025-01-06", "2025-01-07", "2025-01-09"]
    );
    assert_eq!((days[1].tokens, days[1].requests), (480, 3));
    close(days[1].cost_usd, 9.0);
    assert!(heatmap(&ctx, 2024).unwrap().is_empty());
    let cells = rhythm(&ctx, query).unwrap();
    assert_eq!(cells.len(), 168);
    assert_eq!(cells.iter().map(|c| c.requests).sum::<u64>(), 4);
    close(cells[0].cost_usd, 2.0);
    assert_eq!(
        (cells[23].weekday, cells[23].hour, cells[23].requests),
        (0, 23, 1)
    );
    assert_eq!(
        (cells[24].weekday, cells[24].hour, cells[24].requests),
        (1, 0, 1)
    );
    let roi = subscription_roi(&ctx, query).unwrap();
    close(roi[0].api_equivalent_usd, 10.0);
    close(roi[0].multiple, 10.0 / 1.5);
    assert_eq!(roi[0].range, query);
    close(roi[1].api_equivalent_usd, 4.0);
    close(roi[1].multiple, 0.0);
    close(roi[2].multiple, 0.0);
}

#[test]
fn archived_days_keep_overview_recap_and_previous_totals_without_guessing_hours() {
    use tokencup_insights::{overview_scoped, recap};
    use tokencup_model::RecapPeriod;

    let mut f = Fixture::new();
    f.seed_usage();
    let day = range(f.day, f.day + DAY);
    let following = range(f.day + DAY, f.day + 2 * DAY);
    let expected = overview(&f.ctx(f.day + 5 * DAY), day).unwrap();
    let expected_delta = overview(&f.ctx(f.day + 5 * DAY), following)
        .unwrap()
        .vs_previous;
    for (cutoff, retained) in [(HOUR, 2), (DAY, 0), (3 * DAY, 0)] {
        f.store.prune_events_before(f.day + cutoff).unwrap();
        let ctx = f.ctx(f.day + 5 * DAY);
        let current = overview(&ctx, day).unwrap();
        let report = recap(&ctx, day, RecapPeriod::Day).unwrap();
        assert_eq!(current.requests, expected.requests);
        assert_eq!(current.tokens, expected.tokens);
        assert_eq!(current.sessions, expected.sessions);
        close(current.cache_savings_usd, expected.cache_savings_usd);
        close(current.cost_usd, expected.cost_usd);
        close(current.error_rate, expected.error_rate);
        assert_eq!(report.requests, expected.requests);
        assert_eq!(report.tokens, expected.tokens);
        assert_eq!(report.sessions, expected.sessions);
        assert_eq!(report.series, current.series);
        assert_eq!(
            current.series.iter().map(|p| p.requests).sum::<u64>(),
            retained
        );
        let scope = DeviceScope {
            project_id: Some(expected.by_project[0].key.clone()),
            ..Default::default()
        };
        let scoped = overview_scoped(&ctx, day, Some(&scope)).unwrap();
        assert_eq!(scoped.requests, 2);
        close(scoped.cost_usd, 5.);
        assert_eq!(
            overview(&ctx, following).unwrap().vs_previous,
            expected_delta
        );
        assert_eq!(
            recap(&ctx, following, RecapPeriod::Day)
                .unwrap()
                .vs_previous,
            expected_delta
        );
        let partial = range(f.day + HOUR, f.day + DAY);
        assert_eq!(overview(&ctx, partial).unwrap().requests, retained);
        assert_eq!(
            recap(&ctx, partial, RecapPeriod::Day).unwrap().requests,
            retained
        );
    }
}

#[test]
fn full_days_keep_usage_and_session_lower_bound_after_pruning() {
    let mut f = Fixture::new();
    f.seed_usage();
    assert_eq!(f.store.prune_events_older_than(0).unwrap(), 6);
    let ctx = f.ctx(f.day + 4 * DAY);
    let query = range(f.day, f.day + 4 * DAY);
    let result = overview(&ctx, query).unwrap();
    close(result.cost_usd, 27.0);
    assert_eq!(result.requests, 5);
    assert_eq!(result.sessions, 2);
    assert_eq!(
        result.series.iter().map(|p| p.requests).collect::<Vec<_>>(),
        [3, 1, 0, 1]
    );
    let alpha = projects(&ctx, query)
        .unwrap()
        .into_iter()
        .find(|project| project.root_path == "/work/alpha")
        .unwrap();
    assert_eq!(alpha.last_active_ms, f.day + DAY);
    assert_eq!(alpha.requests, 3);
    close(alpha.cost_usd, 10.0);

    let short = range(f.day, f.day + DAY);
    let cards = projects(&ctx, short).unwrap();
    let [alpha] = cards.as_slice() else {
        panic!("expected one project in the archived day");
    };
    assert_eq!(alpha.series_bucket, Some(SeriesBucket::Hour));
    assert_eq!(alpha.sessions, 1);
    assert_eq!(alpha.requests, 2);
    assert_eq!(alpha.series.iter().map(|p| p.requests).sum::<u64>(), 2);
    close(alpha.series.iter().map(|p| p.cost_usd).sum(), 5.0);
}

#[test]
fn settings_round_trip_and_field_defaults() {
    let mut f = Fixture::new();
    let default = settings::defaults();
    assert_eq!(settings::load(&f.store).unwrap(), default);
    assert_eq!(
        serde_json::to_value(&default).unwrap(),
        json!({
            "language": "zh-CN", "theme": "system", "currency": "USD", "budgetDailyUsd": null,
            "budgetMonthlyUsd": null, "subscriptions": [], "dismissedPlans": null, "quotaNetworkEnabled": [],
            "quotaNetworkAuto": true, "quotaNetworkDisabled": [],
            "quotaPollMinutes": 5, "quotaAlertPercent": 90, "widgetHotkey": "CmdOrCtrl+Shift+U",
            "launchOnStartup": false, "redactProjectsInShare": true, "workspaceRoots": [], "accountLabels": {}, "hiddenAccounts": [], "pinnedAccounts": [], "readCcSwitch": true, "historySources": null, "discoverySeen": null, "motion": null, "sync": null, "git": null, "dashboardVariant": null, "palette": null, "widget": {
                "enabled": true, "size": "regular", "alwaysOnTop": true, "clickThrough": false,
                "hideOnFullscreen": true, "opacity": 0.92, "hiddenModules": [], "hiddenModulesBySize": null, "variant": null
            }
        })
    );
    f.store.kv_set("settings", &json!({
        "language": "en", "theme": "future-theme", "quotaNetworkEnabled": ["future-harness", "claude"],
        "widget": {"enabled": false, "size": "compact", "opacity": "bad"}, "newField": true
    })).unwrap();
    let mut loaded = settings::load(&f.store).unwrap();
    assert_eq!(loaded.language, "en");
    assert_eq!(loaded.theme, ThemePref::System);
    assert_eq!(loaded.quota_network_enabled, [Harness::Claude]);
    assert_eq!(loaded.widget.size, WidgetSize::Compact);
    assert!(!loaded.widget.enabled);
    assert!(loaded.widget.always_on_top);
    close(loaded.widget.opacity, 0.92);
    assert!(loaded.git.is_none());
    loaded.launch_on_startup = true;
    loaded.git = Some(tokencup_model::GitSettings {
        project_ids: vec!["fixture-project".into()],
    });
    settings::save(&mut f.store, &loaded).unwrap();
    assert_eq!(settings::load(&f.store).unwrap(), loaded);
}

#[test]
#[ignore = "release performance benchmark"]
fn year_of_usage_performance() {
    let mut f = Fixture::new();
    let start = midnight(2025, 1, 1);
    let now = start + 364 * DAY + DAY - 1;
    let events = (0..365)
        .flat_map(|day| {
            (0..300).map(move |i| {
                let harness = Harness::ALL[i % 6];
                let mut row = event(
                    &format!("{day}-{i}"),
                    start + day * DAY + i as i64 * DAY / 300,
                    harness,
                    Some(&format!("/work/project-{}", i % 20)),
                    0.25,
                );
                row.model = format!("model-{}", i % 15);
                row.session_id = format!("{day}-session-{}", i % 40);
                row
            })
        })
        .collect();
    assert_eq!(f.store.insert_events(events).unwrap(), 109_500);
    f.store
        .record_quota(snapshot(
            now,
            Harness::Codex,
            "main",
            vec![window(
                QuotaWindowKind::FiveHour,
                "5h",
                70.0,
                Some(now + HOUR),
            )],
        ))
        .unwrap();
    let ctx = f.ctx(now);
    let start = Instant::now();
    let status = live(&ctx).unwrap();
    let live_time = start.elapsed();
    let start = Instant::now();
    let result = overview(&ctx, range(now + 1 - 30 * DAY, now + 1)).unwrap();
    let overview_time = start.elapsed();
    println!("live = {live_time:?}; 30-day overview = {overview_time:?}");
    close(status.today_cost_usd, 75.0);
    assert_eq!(result.requests, 9_000);
    assert!(live_time.as_secs_f64() < 0.005, "live took {live_time:?}");
    assert!(
        overview_time.as_secs_f64() < 0.100,
        "overview took {overview_time:?}"
    );
}

#[test]
fn project_summary_splits_cross_harness_usage_and_resolves_aliases() {
    let mut f = Fixture::new();
    let paths = [
        "g:/synthetic-cross-harness/Work Folder",
        "/mnt/g/synthetic-cross-harness/Work Folder",
        "file:///G:/synthetic-cross-harness/Work%20Folder",
        r"\\?\G:\synthetic-cross-harness\WORK FOLDER",
    ];
    let harnesses = [
        Harness::Claude,
        Harness::Codex,
        Harness::Antigravity,
        Harness::Kimi,
    ];
    let mut rows: Vec<_> = paths
        .into_iter()
        .zip(harnesses)
        .enumerate()
        .map(|(i, (path, harness))| {
            let mut row = event(&format!("cross-{i}"), f.day, harness, Some(path), 2.0);
            row.model = if i < 2 { "one" } else { "two" }.into();
            row
        })
        .collect();
    rows.push(event(
        "separate",
        f.day,
        Harness::Kimi,
        Some("g:/synthetic-merge-target"),
        3.0,
    ));
    f.store.insert_events(rows).unwrap();
    let active = range(f.day, f.day + DAY);
    let original = projects(&f.ctx(f.day), active).unwrap();
    assert_eq!(original.len(), 2);
    let shared = &original[0];
    assert_eq!(shared.requests, 4);
    assert_eq!(shared.paths.len(), 4);
    assert_eq!(shared.by_harness.len(), 4);
    assert!(shared
        .by_harness
        .iter()
        .all(|slice| slice.requests == 1 && slice.sessions == 1));
    assert_eq!(
        shared
            .by_model
            .iter()
            .map(|slice| slice.requests)
            .collect::<Vec<_>>(),
        [2, 2]
    );

    f.store
        .merge_projects(&[shared.id.clone(), original[1].id.clone()], None)
        .unwrap();
    let ctx = f.ctx(f.day);
    let merged = project(&ctx, &original[1].id, active).unwrap().unwrap();
    assert_eq!(merged.id, shared.id);
    assert_eq!(merged.requests, 5);
    assert_eq!(merged.sessions, 5);
    assert_eq!(merged.series_bucket, Some(SeriesBucket::Hour));
    assert_eq!(
        merged
            .series
            .iter()
            .map(|point| point.requests)
            .sum::<u64>(),
        5
    );
    assert_eq!(
        merged.series.iter().map(|point| point.tokens).sum::<u64>(),
        800
    );
    close(merged.series.iter().map(|point| point.cost_usd).sum(), 11.0);
    assert!(merged.task_stats.is_some());
    assert_eq!(
        projects(&ctx, active).unwrap().as_slice(),
        std::slice::from_ref(&tokencup_model::ProjectSummary {
            task_stats: None,
            ..merged.clone()
        })
    );
    let listed = sessions(
        &ctx,
        &SessionQuery {
            project_id: Some(original[1].id.clone()),
            limit: 10,
            ..SessionQuery::default()
        },
    )
    .unwrap();
    assert_eq!(listed.len(), 5);
    assert_eq!(
        listed
            .iter()
            .filter(|row| row.project_id.as_deref() == Some(&shared.id))
            .count(),
        5
    );
    assert_eq!(
        listed
            .iter()
            .find(|row| row.harness == Harness::Antigravity)
            .unwrap()
            .cwd
            .as_deref(),
        Some(paths[2])
    );
    assert_eq!(listed[0].project_name.as_ref(), Some(&merged.name));
    close(overview(&ctx, active).unwrap().cost_usd, 11.0);

    let hide = f.store.set_project_hidden(&shared.id, true).unwrap();
    let ctx = f.ctx(f.day);
    assert_eq!(overview(&ctx, active).unwrap().requests, 0);
    assert!(projects(&ctx, active).unwrap().is_empty());
    assert!(project(&ctx, &shared.id, active).unwrap().unwrap().hidden);
    assert!(sessions(
        &ctx,
        &SessionQuery {
            limit: 10,
            ..SessionQuery::default()
        }
    )
    .unwrap()
    .is_empty());
    f.store.delete_project_rule(&hide.id).unwrap();
    assert_eq!(overview(&f.ctx(f.day), active).unwrap().requests, 5);
}
