mod common;

use tokencup_insights::{
    breakdown, heatmap_scoped, model_stats_scoped, overview_scoped, project_scoped,
    projects_scoped, recap_scoped, requests, rhythm_scoped, series, sessions_scoped,
    subscription_history_scoped, subscription_roi_scoped,
};
use tokencup_model::{
    BreakdownBy, DeviceScope, Harness, RecapPeriod, RequestQuery, SeriesBucket, SessionQuery,
    Subscription, TokenCounts, UsageSink,
};
use tokencup_peerdata::{apply_delta, build_delta, BuildOptions};

use common::{close, event, midnight, range, Fixture, DAY, HOUR};

fn scope(id: &str) -> DeviceScope {
    DeviceScope {
        subscription: Some(id.into()),
        ..DeviceScope::default()
    }
}

fn subscription(id: &str, prefix: &str, since_ms: Option<i64>) -> Subscription {
    Subscription {
        id: id.into(),
        harnesses: vec![Harness::Claude],
        model_prefixes: vec![prefix.into()],
        label: id.into(),
        monthly_usd: 20.0,
        billing_day: 1,
        since_ms,
        billing_source: None,
    }
}

#[test]
fn scoped_reads_and_payback_use_the_same_usage() {
    check_scoped_reads_and_payback(2026);
}

fn check_scoped_reads_and_payback(year: i32) {
    let mut local = Fixture::new();
    let mut peer = Fixture::new();
    let month = midnight(year, 12, 1);
    let day = month + 8 * DAY;
    let now = day + 12 * HOUR;
    let switch = day + 4 * HOUR;
    let since = month - DAY + HOUR;
    let harness = Harness::Claude;
    let make = |id, ts, model: &str, dollars| {
        let mut row = event(id, ts, harness, Some("/fixture/work"), dollars);
        row.model = model.into();
        row
    };
    let anth = "Claude-Sonnet-Fixture";
    let kimi = "kimi-fixture";
    let mut local_first = make("before-switch", switch - 1, anth, 3.0);
    let mut local_second = make("after-switch", switch, anth, 5.0);
    local_first.session_id = "local-crosses-switch".into();
    local_second.session_id.clone_from(&local_first.session_id);
    local
        .store
        .insert_events(vec![
            make("before-since", since - 1, anth, 100.0),
            make("exactly-since", since, anth, 2.0),
            local_first,
            local_second,
            make("other-model", switch + HOUR, kimi, 7.0),
        ])
        .unwrap();
    local
        .store
        .record_account_login(harness, Some("first"), month)
        .unwrap();
    local
        .store
        .record_account_login(harness, Some("second"), switch)
        .unwrap();
    local
        .store
        .set_session_rating(harness, "local-crosses-switch", Some(1))
        .unwrap();
    let hidden_project = local.store.project_records().unwrap().remove(0).id;
    local
        .store
        .set_project_hidden(&hidden_project, true)
        .unwrap();
    let mut peer_first = make("peer-before-switch", switch - 1, anth, 11.0);
    let mut peer_second = make("peer-after-switch", switch, anth, 13.0);
    peer_first.session_id = "peer-crosses-switch".into();
    peer_second.session_id.clone_from(&peer_first.session_id);
    peer.store
        .insert_events(vec![
            peer_first,
            peer_second,
            make("peer-other-model", switch + HOUR, kimi, 17.0),
        ])
        .unwrap();
    peer.store
        .record_account_login(harness, Some("first"), day)
        .unwrap();
    peer.store
        .record_account_login(harness, Some("second"), switch)
        .unwrap();
    let peer_id = peer.store.local_device_id().unwrap();
    let delta = build_delta(
        &peer.store,
        0,
        BuildOptions {
            now_ms: now,
            share_project_names: false,
        },
    )
    .unwrap();
    apply_delta(&mut local.store, &peer_id, &delta).unwrap();
    local.settings.subscriptions = vec![
        subscription("claude:first", "CLAUDE-", Some(since)),
        subscription("claude:second", "claude-", None),
        subscription("manual", "kimi-", None),
    ];
    let ctx = local.ctx(now);
    let today = range(day, now);
    let query = SessionQuery {
        range: Some(today),
        limit: 100,
        ..SessionQuery::default()
    };
    let request_query: RequestQuery = serde_json::from_value(serde_json::json!({
        "range": today, "limit": 100, "offset": 0,
    }))
    .unwrap();
    for (id, current, last_month) in [
        ("claude:first", 14.0, 2.0),
        ("claude:second", 18.0, 0.0),
        ("manual", 24.0, 0.0),
    ] {
        let scope = scope(id);
        let selected = Some(&scope);
        let total = overview_scoped(&ctx, today, selected).unwrap();
        close(total.cost_usd, current);
        let series = series(&ctx, today, SeriesBucket::Auto, selected).unwrap();
        close(series.totals.cost_usd, total.cost_usd);
        assert_eq!(series.totals.tokens, total.tokens);
        assert_eq!(series.totals.requests, total.requests);
        assert_eq!(series.totals.sessions, u64::from(total.sessions));
        let logged = requests(&ctx, &request_query, selected).unwrap();
        assert_eq!(logged.total, 1);
        close(
            logged.rows[0].cost_usd,
            match id {
                "claude:first" => 3.0,
                "claude:second" => 5.0,
                _ => 7.0,
            },
        );
        for by in [
            BreakdownBy::Model,
            BreakdownBy::Harness,
            BreakdownBy::Project,
        ] {
            let groups = breakdown(&ctx, today, by, selected).unwrap();
            close(groups.iter().map(|row| row.cost_usd).sum(), current);
            assert_eq!(
                groups.iter().map(|row| row.requests).sum::<u64>(),
                total.requests
            );
            let tokens = groups
                .iter()
                .fold(TokenCounts::default(), |mut tokens, row| {
                    tokens.add(&row.tokens);
                    tokens
                });
            assert_eq!(tokens, total.tokens);
        }
        close(
            total.series.iter().map(|point| point.cost_usd).sum(),
            current,
        );
        let projects = projects_scoped(&ctx, today, selected).unwrap();
        close(projects.iter().map(|p| p.cost_usd).sum(), current);
        assert!(projects.iter().any(|p| p.id == hidden_project && p.hidden));
        for project in projects {
            let detail = project_scoped(&ctx, &project.id, today, selected)
                .unwrap()
                .unwrap();
            close(detail.cost_usd, project.cost_usd);
        }
        close(
            sessions_scoped(&ctx, &query, selected)
                .unwrap()
                .iter()
                .map(|row| row.cost_usd)
                .sum(),
            current,
        );
        for row in sessions_scoped(&ctx, &query, selected).unwrap() {
            let linked = SessionQuery {
                session_id: Some(row.session_id.clone()),
                harness: Some(row.harness),
                limit: 1,
                ..query.clone()
            };
            assert_eq!(sessions_scoped(&ctx, &linked, selected).unwrap(), vec![row]);
        }
        let models = model_stats_scoped(&ctx, today, selected).unwrap();
        close(models.iter().map(|row| row.cost_usd).sum(), current);
        assert_eq!(models[0].thumbs_up_rate, (id != "manual").then_some(1.0));
        close(
            heatmap_scoped(&ctx, year, selected)
                .unwrap()
                .iter()
                .map(|row| row.cost_usd)
                .sum(),
            current + last_month,
        );
        close(
            rhythm_scoped(&ctx, today, selected)
                .unwrap()
                .iter()
                .map(|row| row.cost_usd)
                .sum(),
            current,
        );
        close(
            recap_scoped(&ctx, today, RecapPeriod::Day, selected)
                .unwrap()
                .cost_usd,
            current,
        );

        let cycles: Vec<_> = subscription_history_scoped(&ctx, 2, selected)
            .unwrap()
            .into_iter()
            .filter(|row| row.subscription.id == id)
            .collect();
        for (cycle, expected) in cycles.iter().zip([current, last_month]) {
            close(cycle.api_equivalent_usd, expected);
            let overview = overview_scoped(&ctx, cycle.range, selected).unwrap();
            close(overview.cost_usd, cycle.api_equivalent_usd);
            assert_eq!(overview.tokens, cycle.tokens);
            assert_eq!(overview.requests, cycle.requests);
            let roi = subscription_roi_scoped(&ctx, cycle.range, selected).unwrap();
            assert_eq!(roi.len(), 3);
            close(
                roi.iter()
                    .find(|row| row.subscription.id == id)
                    .unwrap()
                    .api_equivalent_usd,
                expected,
            );
        }
        assert_eq!(cycles.len(), 2);
    }
    let peer_scope = DeviceScope {
        devices: vec![peer_id],
        ..scope("claude:second")
    };
    close(
        overview_scoped(&ctx, today, Some(&peer_scope))
            .unwrap()
            .cost_usd,
        13.0,
    );
    let peer_breakdown = breakdown(&ctx, today, BreakdownBy::Model, Some(&peer_scope)).unwrap();
    assert_eq!(peer_breakdown[0].requests, 1);
    assert_eq!(peer_breakdown[0].success_rate, None);
    assert_eq!(peer_breakdown[0].speed, None);
    assert_eq!(peer_breakdown[0].ttft_ms, None);
    assert_eq!(
        requests(&ctx, &request_query, Some(&peer_scope))
            .unwrap()
            .total,
        0
    );
}

#[test]
fn unknown_and_null_scope() {
    let mut fixture = Fixture::new();
    fixture.seed_usage();
    let now = fixture.day + DAY;
    let ctx = fixture.ctx(now);
    let range = range(fixture.day, now);
    let query = SessionQuery {
        range: Some(range),
        limit: 100,
        ..SessionQuery::default()
    };
    let project = fixture.store.project_records().unwrap().remove(0).id;
    let unknown = scope("unknown");
    let selected = Some(&unknown);
    let overview = overview_scoped(&ctx, range, selected).unwrap();
    assert_eq!(overview.requests, 0);
    assert!(overview.by_model.is_empty());
    assert!(projects_scoped(&ctx, range, selected).unwrap().is_empty());
    assert!(project_scoped(&ctx, &project, range, selected)
        .unwrap()
        .is_none());
    assert!(sessions_scoped(&ctx, &query, selected).unwrap().is_empty());
    assert!(model_stats_scoped(&ctx, range, selected)
        .unwrap()
        .is_empty());
    assert!(heatmap_scoped(&ctx, 2025, selected).unwrap().is_empty());
    assert!(rhythm_scoped(&ctx, range, selected)
        .unwrap()
        .iter()
        .all(|cell| cell.requests == 0));
    let recap = recap_scoped(&ctx, range, RecapPeriod::Day, selected).unwrap();
    assert_eq!(recap.requests, 0);
    close(recap.subscription_usd, 0.0);

    let null: DeviceScope = serde_json::from_str(r#"{"subscription":null}"#).unwrap();
    macro_rules! unchanged {
        ($read:ident, $($arg:expr),+) => {
            assert_eq!(
                serde_json::to_value($read(&ctx, $($arg,)+ None).unwrap()).unwrap(),
                serde_json::to_value($read(&ctx, $($arg,)+ Some(&null)).unwrap()).unwrap()
            );
        };
    }
    unchanged!(overview_scoped, range);
    unchanged!(projects_scoped, range);
    unchanged!(project_scoped, &project, range);
    unchanged!(sessions_scoped, &query);
    unchanged!(model_stats_scoped, range);
    unchanged!(heatmap_scoped, 2025);
    unchanged!(rhythm_scoped, range);
    unchanged!(recap_scoped, range, RecapPeriod::Day);
}

#[test]
fn settings_and_login_changes_refresh_the_filter() {
    let mut fixture = Fixture::new();
    let day = fixture.day;
    let window = range(day, day + DAY);
    let mut first = event("a", day, Harness::Claude, None, 2.0);
    let mut second = event("b", day + HOUR, Harness::Claude, None, 3.0);
    first.model = "claude-a".into();
    second.model = "claude-b".into();
    fixture.store.insert_events(vec![first, second]).unwrap();
    fixture
        .settings
        .subscriptions
        .push(subscription("claude:a", "claude-", None));
    let scope = scope("claude:a");
    let cost = |fixture: &Fixture| {
        overview_scoped(&fixture.ctx(window.to_ms), window, Some(&scope))
            .unwrap()
            .cost_usd
    };
    close(cost(&fixture), 5.0);
    fixture
        .store
        .record_account_login(Harness::Claude, Some("a"), day)
        .unwrap();
    fixture
        .store
        .record_account_login(Harness::Claude, Some("b"), day + HOUR)
        .unwrap();
    close(cost(&fixture), 2.0);
    fixture.settings.subscriptions[0].since_ms = Some(day + 1);
    close(cost(&fixture), 0.0);
}

#[test]
fn peer_cutoff_uses_recent_hours_and_session_starts() {
    check_peer_cutoff(2026);
}

fn check_peer_cutoff(year: i32) {
    let mut local = Fixture::new();
    let mut peer = Fixture::new();
    let day = midnight(year, 12, 9);
    let since = day + 4 * HOUR + HOUR / 2;
    let now = day + 8 * HOUR;
    let harness = Harness::Claude;
    peer.store
        .record_account_login(harness, Some("first"), day)
        .unwrap();
    let make = |id, at, cost, session: &str| {
        let mut row = event(id, at, harness, Some("/fixture/peer"), cost);
        row.model = "claude-fixture".into();
        row.session_id = session.into();
        row
    };
    peer.store
        .insert_events(vec![
            make("early-hour", day + HOUR, 100.0, "spans-cutoff"),
            make("late-hour", day + 5 * HOUR, 3.0, "spans-cutoff"),
            make("before-cutoff", since - 1, 100.0, "ends-before-cutoff"),
            make("at-cutoff", since, 7.0, "starts-at-cutoff"),
        ])
        .unwrap();
    let peer_id = peer.store.local_device_id().unwrap();
    let delta = build_delta(
        &peer.store,
        0,
        BuildOptions {
            now_ms: now,
            share_project_names: false,
        },
    )
    .unwrap();
    apply_delta(&mut local.store, &peer_id, &delta).unwrap();
    local
        .settings
        .subscriptions
        .push(subscription("claude:first", "claude-", Some(since)));
    let ctx = local.ctx(now);
    let scope = scope("claude:first");
    let selected = Some(&scope);
    let window = range(day, now);
    let overview = overview_scoped(&ctx, window, selected).unwrap();
    close(overview.cost_usd, 10.0);
    close(
        overview.series.iter().map(|point| point.cost_usd).sum(),
        10.0,
    );
    let roi = subscription_roi_scoped(&ctx, window, None).unwrap();
    close(roi[0].api_equivalent_usd, 10.0);
    close(
        rhythm_scoped(&ctx, window, selected)
            .unwrap()
            .iter()
            .map(|cell| cell.cost_usd)
            .sum(),
        10.0,
    );
}

#[test]
fn subscription_reads_use_the_supplied_clock_for_peer_retention() {
    // The peer data is recent relative to the supplied clock and decades old
    // relative to the host clock. Exercise export, import and the same reads.
    check_scoped_reads_and_payback(2000);
    check_peer_cutoff(2000);
}
