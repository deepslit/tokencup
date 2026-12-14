mod common;

use chrono::{Datelike, Local, TimeZone, Utc};
use common::{event, midnight, range, Fixture, DAY, HOUR};
use tokencup_insights::{
    detected_plans, heatmap_scoped, model_stats_scoped, overview_scoped, project_scoped,
    projects_scoped, quotas, recap_scoped, rhythm_scoped, sessions_scoped, settings,
    subscription_history_scoped, subscription_roi_scoped, Ctx,
};
use tokencup_model::{
    BillingSource, DeviceScope, Harness, QuotaSink, QuotaSnapshot, QuotaSource, RecapPeriod,
    SessionQuery, Subscription, UsageSink,
};
use tokencup_peerdata::{
    apply_delta, build_delta, forget_device, local_device, overlapping_sessions, BuildOptions,
    Delta,
};
use tokencup_store::plans::{PlanObservation, PlanSource};

#[test]
fn claude_profile_repair_replaces_the_stale_peer_point_and_reprices_payback() {
    let mut local = Fixture::new();
    let mut peer = Fixture::new();
    let harness = Harness::Claude;
    let account = "0123456789abcdef";
    let created = midnight(2026, 10, 31);
    let upgrade = midnight(2026, 11, 6);
    let stale = midnight(2026, 11, 26);
    let first_max = midnight(2026, 12, 5);
    let range_end = midnight(2026, 12, 6);
    let now = range_end - 1;
    let observation = |at_ms, plan: &str, source| PlanObservation {
        harness,
        account_key: account.into(),
        vendor: "anthropic".into(),
        plan: plan.into(),
        at_ms,
        source,
    };
    local
        .store
        .record_plans(&[observation(first_max, "max_5x", PlanSource::QuotaApi)])
        .unwrap();
    peer.store
        .record_plans(&[observation(stale, "pro", PlanSource::Login)])
        .unwrap();
    local.settings.subscriptions.push(Subscription {
        id: format!("claude:{account}"),
        label: "Fixture".into(),
        monthly_usd: 100.0,
        billing_day: 6,
        harnesses: vec![harness],
        model_prefixes: vec!["claude-".into()],
        since_ms: Some(created),
        billing_source: Some(BillingSource::Manual),
    });

    let opts = BuildOptions {
        now_ms: now,
        ..BuildOptions::default()
    };
    let id = peer.store.local_device_id().unwrap();
    let bytes = build_delta(&peer.store, 0, opts.clone()).unwrap();
    let applied = apply_delta(&mut local.store, &id, &bytes).unwrap();
    let window = range(upgrade, range_end);
    let contains_stale = |fixture: &Fixture| {
        fixture
            .store
            .peer_summaries()
            .unwrap()
            .values()
            .any(|device| {
                device.plans.iter().any(|(h, _, point)| {
                    *h == harness
                        && point.at_ms == stale
                        && point.to_plan == "pro"
                        && point.from_plan.is_none()
                })
            })
    };
    assert!(contains_stale(&local));
    let read = |fixture: &Fixture| {
        let start = std::time::Instant::now();
        let roi = subscription_roi_scoped(&fixture.ctx(now), window, None).unwrap();
        let roi_elapsed = start.elapsed();
        let start = std::time::Instant::now();
        let history = subscription_history_scoped(&fixture.ctx(now), 2, None).unwrap();
        eprintln!(
            "Synthetic payback: ROI ${:.2} ({roi_elapsed:?}), current cycle ${:.2} ({:?} for two cycles)",
            roi[0].price_usd, history[0].price_usd, start.elapsed(),
        );
        (roi, history)
    };
    let (before, before_history) = read(&local);
    assert_eq!(before[0].plan_changed_ms, Some(first_max));
    assert_eq!(before_history[0].range.from_ms, upgrade);
    assert!((before[0].price_usd - 22.340_862_422_997_948).abs() < 0.000_001);

    let provisional = "1111111111111111";
    assert_eq!(
        peer.store
            .repair_legacy_claude_plan_identity(account, "max_5x", provisional, stale)
            .unwrap()
            .plans,
        1
    );
    assert_eq!(
        peer.store
            .repair_legacy_claude_plan_identity(account, "max_5x", provisional, stale)
            .unwrap()
            .plans,
        0
    );
    let bytes = build_delta(&peer.store, applied.revision, opts).unwrap();
    let applied_after = apply_delta(&mut local.store, &id, &bytes).unwrap();
    assert!(applied_after.revision > applied.revision);
    let received = local.store.peer_summaries().unwrap();
    let old_shared = tokencup_store::devices::account_key_for_sync(account);
    assert!(received
        .values()
        .all(|device| device.plans.iter().all(|(h, key, point)| {
            *h != harness || point.at_ms != stale || key.as_str() != old_shared.as_ref()
        })));
    let (after, after_history) = read(&local);
    assert_eq!(after[0].plan_changed_ms, Some(upgrade));
    assert_eq!(after[0].plan.as_deref(), Some("max_5x"));
    assert!((after[0].price_usd - 98.562_628_336_755_64).abs() < 0.000_001);
    assert!((before_history[0].price_usd - 22.666_666_666_666_668).abs() < 0.000_001);
    assert_eq!(after_history[0].price_usd, 100.0);
    assert_eq!(after_history[0].range.from_ms, upgrade);
    assert_eq!(after_history[0].plan_changed_ms, Some(upgrade));
}

#[test]
fn tier_aliases_filter_both_local_and_peer_usage_before_ranking() {
    for (local_key, remote_key, row_key) in [
        ("gpt-demo", "gpt-demo [Standard]", "gpt-demo"),
        ("gpt-demo [Standard]", "gpt-demo", "gpt-demo"),
        ("gpt-demo [Fast?]", "gpt-demo [Fast]", "gpt-demo [Fast]"),
        ("gpt-demo [Fast]", "gpt-demo [Fast?]", "gpt-demo [Fast]"),
    ] {
        let mut peer = Fixture::new();
        let mut receiver = Fixture::new();
        let now = Utc::now().timestamp_millis();
        for (fixture, id, key) in [
            (&mut peer, "remote", remote_key),
            (&mut receiver, "local", local_key),
        ] {
            let mut row = event(id, now - HOUR, Harness::Codex, None, 2.0);
            row.model = key.into();
            fixture.store.insert_events(vec![row]).unwrap();
        }
        let bytes = build_delta(
            &peer.store,
            0,
            BuildOptions {
                now_ms: now,
                ..Default::default()
            },
        )
        .unwrap();
        apply_delta(
            &mut receiver.store,
            &peer.store.local_device_id().unwrap(),
            &bytes,
        )
        .unwrap();
        let ctx = receiver.ctx(now);
        let period = range(now - 3 * DAY, now + DAY);
        for key in [None, Some(local_key), Some(remote_key)] {
            let scope = DeviceScope {
                model: key.map(str::to_owned),
                ..Default::default()
            };
            let rows = tokencup_insights::breakdown(
                &ctx,
                period,
                tokencup_model::BreakdownBy::Model,
                Some(&scope),
            )
            .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].key, row_key);
            assert_eq!((rows[0].requests, rows[0].cost_usd), (2, 4.0));
            let overview = overview_scoped(&ctx, period, Some(&scope)).unwrap();
            assert_eq!(overview.by_model.len(), 1);
            assert_eq!(overview.by_model[0].requests, 2);
        }
    }
}

#[test]
fn scoped_read_models_merge_usage_and_choose_one_owner_per_session() {
    let mut peer = Fixture::new();
    let mut receiver = Fixture::new();
    let now = Utc::now().timestamp_millis();
    let older = now - HOUR;
    let account = "0123456789abcdef";
    for store in [&mut peer.store, &mut receiver.store] {
        store
            .record_account_login(Harness::Codex, Some(account), now - DAY)
            .unwrap();
        store
            .insert_events(vec![event(
                "000-shared-session",
                older,
                Harness::Codex,
                None,
                4.0,
            )])
            .unwrap();
    }
    peer.store
        .insert_events(vec![event(
            "peer-only",
            older,
            Harness::Codex,
            Some("/fixture/peer-project"),
            2.0,
        )])
        .unwrap();
    let device = local_device(&peer.store).unwrap();
    let opts = BuildOptions {
        now_ms: now,
        ..BuildOptions::default()
    };
    let bytes = build_delta(&peer.store, 0, opts).unwrap();
    apply_delta(&mut receiver.store, &device.id, &bytes).unwrap();
    receiver.settings.subscriptions.push(Subscription {
        id: format!("codex:{account}"),
        label: "Fixture".into(),
        monthly_usd: 100.0,
        billing_day: 1,
        harnesses: vec![Harness::Codex],
        model_prefixes: Vec::new(),
        since_ms: None,
        billing_source: Some(BillingSource::Detected),
    });

    let ctx = Ctx {
        store: &receiver.store,
        settings: &receiver.settings,
        now_ms: now,
    };
    let both = range(now - 3 * DAY, now + 1);
    let scope = DeviceScope {
        devices: vec![device.id.clone()],
        ..DeviceScope::default()
    };
    let local = DeviceScope {
        devices: vec![receiver.store.local_device_id().unwrap()],
        ..DeviceScope::default()
    };
    assert_eq!(overview_scoped(&ctx, both, None).unwrap().requests, 2);
    let all = overview_scoped(&ctx, both, Some(&DeviceScope::default())).unwrap();
    assert_eq!(all.by_device.unwrap().len(), 2);
    assert_eq!(all.cost_usd, 6.0);
    assert_eq!(
        overview_scoped(&ctx, both, Some(&scope)).unwrap().cost_usd,
        2.0
    );
    assert_eq!(
        overlapping_sessions(&receiver.store, now).unwrap()[&device.id],
        1
    );
    let sessions = sessions_scoped(
        &ctx,
        &SessionQuery {
            limit: 20,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(sessions.len(), 2);
    let first_page = sessions_scoped(
        &ctx,
        &SessionQuery {
            limit: 1,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(first_page.len(), 1);
    assert_eq!(first_page[0].session_id, "000-shared-session");
    assert_eq!(first_page[0].device_id, None);
    let remote = sessions.iter().find(|row| row.device_id.is_some()).unwrap();
    assert_eq!(remote.device_id.as_deref(), Some(device.id.as_str()));
    assert!(remote.cwd.is_none() && remote.title.is_none() && remote.git_branch.is_none());
    let projects = projects_scoped(&ctx, both, Some(&scope)).unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(
        project_scoped(&ctx, &projects[0].id, both, None)
            .unwrap()
            .unwrap()
            .requests,
        1
    );
    assert_eq!(model_stats_scoped(&ctx, both, None).unwrap()[0].requests, 2);
    let query = SessionQuery {
        range: Some(both),
        limit: 20,
        ..Default::default()
    };
    for (scope, expected, project_requests, payback) in [
        (None, 2, 1, 6.0),
        (Some(&local), 1, 0, 4.0),
        (Some(&scope), 1, 1, 2.0),
    ] {
        assert_eq!(
            overview_scoped(&ctx, both, scope).unwrap().requests,
            expected
        );
        assert_eq!(
            projects_scoped(&ctx, both, scope)
                .unwrap()
                .iter()
                .map(|p| p.requests)
                .sum::<u64>(),
            project_requests
        );
        assert_eq!(
            model_stats_scoped(&ctx, both, scope)
                .unwrap()
                .iter()
                .map(|m| m.requests)
                .sum::<u64>(),
            expected
        );
        let sessions = sessions_scoped(&ctx, &query, scope).unwrap();
        assert_eq!(sessions.len() as u64, expected);
        for row in sessions {
            let linked = SessionQuery {
                session_id: Some(row.session_id.clone()),
                limit: 1,
                ..query.clone()
            };
            assert_eq!(sessions_scoped(&ctx, &linked, scope).unwrap(), vec![row]);
        }
        assert_eq!(
            heatmap_scoped(&ctx, Local::now().year(), scope)
                .unwrap()
                .iter()
                .map(|cell| cell.requests)
                .sum::<u64>(),
            expected
        );
        assert_eq!(
            subscription_roi_scoped(&ctx, both, scope).unwrap()[0].api_equivalent_usd,
            payback
        );
    }
    assert_eq!(
        heatmap_scoped(&ctx, Local::now().year(), None)
            .unwrap()
            .iter()
            .map(|c| c.requests)
            .sum::<u64>(),
        2
    );
    assert_eq!(
        rhythm_scoped(&ctx, both, None)
            .unwrap()
            .iter()
            .map(|c| c.requests)
            .sum::<u64>(),
        2
    );
    assert_eq!(
        recap_scoped(&ctx, both, RecapPeriod::Week, None)
            .unwrap()
            .requests,
        2
    );

    let mut second =
        serde_json::from_slice::<Delta>(&zstd::stream::decode_all(bytes.as_slice()).unwrap())
            .unwrap();
    second.device.id = "second-fixture-device".into();
    let second_bytes =
        zstd::stream::encode_all(serde_json::to_vec(&second).unwrap().as_slice(), 1).unwrap();
    apply_delta(&mut receiver.store, &second.device.id, &second_bytes).unwrap();
    let ctx = Ctx {
        store: &receiver.store,
        settings: &receiver.settings,
        now_ms: now,
    };
    assert_eq!(overview_scoped(&ctx, both, None).unwrap().requests, 2);
    assert_eq!(
        overlapping_sessions(&receiver.store, now)
            .unwrap()
            .values()
            .copied()
            .collect::<Vec<_>>(),
        vec![2, 2]
    );
    forget_device(&mut receiver.store, &device.id).unwrap();
    forget_device(&mut receiver.store, &second.device.id).unwrap();
    let ctx = Ctx {
        store: &receiver.store,
        settings: &receiver.settings,
        now_ms: now,
    };
    assert_eq!(overview_scoped(&ctx, both, None).unwrap().requests, 1);
}

#[test]
fn payback_merges_plan_timelines_and_uses_device_login_evidence() {
    let mut peer = Fixture::new();
    let mut local = Fixture::new();
    let now = Utc::now().timestamp_millis();
    let today = Local::now();
    let day = midnight(today.year(), today.month(), today.day());
    let shared = "shared-fixture";
    let second = "other-fixture";
    let harness = Harness::Claude;
    let observation = |key: &str, plan: &str, at_ms| PlanObservation {
        harness,
        account_key: key.into(),
        vendor: "anthropic".into(),
        plan: plan.into(),
        at_ms,
        source: PlanSource::Login,
    };
    local
        .store
        .record_plans(&[observation(shared, "pro", day - 6 * DAY)])
        .unwrap();
    peer.store
        .record_plans(&[
            observation(shared, "max_5x", day - 4 * DAY + HOUR),
            observation(second, "pro", day - 2 * DAY),
        ])
        .unwrap();
    peer.store
        .record_account_login(harness, Some(second), day - 2 * DAY)
        .unwrap();
    peer.store
        .record_account_login(harness, None, day - DAY)
        .unwrap();
    let claude = |id, ts, cost| {
        let mut row = event(id, ts, harness, None, cost);
        row.model = "claude-opus-5-5".into();
        row
    };
    peer.store
        .insert_events(vec![
            claude("peer-before-login", day - 3 * DAY + HOUR, 5.0),
            claude("peer-after-login", day - 2 * DAY + HOUR, 3.0),
            claude("peer-logged-out", day - DAY + HOUR, 100.0),
        ])
        .unwrap();
    local
        .store
        .record_account_login(harness, Some(shared), day - DAY)
        .unwrap();
    local
        .store
        .insert_events(vec![claude("local-usage", day - DAY + HOUR, 7.0)])
        .unwrap();
    let snapshot = build_delta(&peer.store, 0, BuildOptions::default()).unwrap();
    let peer_id = peer.store.local_device_id().unwrap();
    apply_delta(&mut local.store, &peer_id, &snapshot).unwrap();
    let window = range(day - 3 * DAY, day);
    assert_eq!(
        subscription_roi_scoped(&local.ctx(now), window, None)
            .unwrap()
            .len(),
        2
    );
    local.settings.subscriptions.push(Subscription {
        id: format!("claude:{shared}"),
        label: "Fixture".into(),
        monthly_usd: 20.0,
        billing_day: 1,
        harnesses: vec![harness],
        model_prefixes: vec!["claude-".into()],
        since_ms: None,
        billing_source: Some(BillingSource::Detected),
    });
    let ctx = local.ctx(now);
    let local_scope = DeviceScope {
        devices: vec![local.store.local_device_id().unwrap()],
        ..DeviceScope::default()
    };
    let peer_scope = DeviceScope {
        devices: vec![peer_id],
        ..DeviceScope::default()
    };
    let all = subscription_roi_scoped(&ctx, window, None).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].plan.as_deref(), Some("max_5x"));
    assert_eq!(all[0].subscription.monthly_usd, 100.0);
    assert_eq!(all[0].api_equivalent_usd, 12.0);
    assert_eq!(all[1].api_equivalent_usd, 3.0);
    for (scope, shared_usage, peer_only_usage) in
        [(&local_scope, 7.0, 0.0), (&peer_scope, 5.0, 3.0)]
    {
        let scoped = subscription_roi_scoped(&ctx, window, Some(scope)).unwrap();
        assert_eq!(scoped[0].api_equivalent_usd, shared_usage);
        assert_eq!(scoped[1].api_equivalent_usd, peer_only_usage);
        for (scoped, all) in scoped.iter().zip(&all) {
            assert_eq!(scoped.subscription, all.subscription);
            assert_eq!(scoped.price_usd, all.price_usd);
        }
    }
    let history = subscription_history_scoped(&ctx, 2, None).unwrap();
    let a = subscription_history_scoped(&ctx, 2, Some(&local_scope)).unwrap();
    let b = subscription_history_scoped(&ctx, 2, Some(&peer_scope)).unwrap();
    assert_eq!(history[0].price_usd, 100.0);
    for ((all, a), b) in history.iter().zip(a).zip(b) {
        assert_eq!(all.range, a.range);
        assert_eq!(all.range, b.range);
        assert_eq!(all.price_usd, a.price_usd);
        assert_eq!(all.price_usd, b.price_usd);
        assert_eq!(
            all.api_equivalent_usd,
            a.api_equivalent_usd + b.api_equivalent_usd
        );
    }
    let plans = detected_plans(&ctx).unwrap();
    assert_eq!(plans.len(), 2);
    assert_eq!(plans.iter().filter(|p| p.already_configured).count(), 1);
    assert!(plans
        .iter()
        .any(|p| p.plan == "max_5x" && p.already_configured));

    // Billing dates selected by the user stay in effect while the
    // observed account tier still applies to the scoped price.
    local.settings.subscriptions[0].billing_source = Some(BillingSource::Manual);
    local.settings.subscriptions[0].billing_day = 28;
    let ctx = local.ctx(now);
    let manual = subscription_roi_scoped(&ctx, window, Some(&peer_scope)).unwrap();
    assert_eq!(manual[0].subscription.billing_day, 28);
    assert_eq!(manual[0].price_usd, all[0].price_usd);
    let manual = subscription_history_scoped(&ctx, 1, None).unwrap();
    assert_eq!(
        Local
            .timestamp_millis_opt(manual[0].range.from_ms)
            .unwrap()
            .day(),
        28
    );
}

#[test]
fn quotas_use_the_newest_device_and_payback_uses_its_account() {
    let mut peer = Fixture::new();
    let mut receiver = Fixture::new();
    let now = Utc::now().timestamp_millis();
    let account = "0123456789abcdef";
    let mut quota = QuotaSnapshot {
        harness: Harness::Claude,
        account_key: account.into(),
        account_label: None,
        vendor: None,
        provider_id: None,
        plan: None,
        source: QuotaSource::Api,
        fetched_ms: now - 30_000,
        windows: Vec::new(),
        credits_usd: Some(1.0),
        error: None,
    };
    receiver.store.record_quota(quota.clone()).unwrap();
    quota.fetched_ms += 10_000;
    quota.credits_usd = Some(2.0);
    peer.store.record_quota(quota.clone()).unwrap();
    peer.store
        .record_account_login(Harness::Claude, Some(account), now - DAY)
        .unwrap();
    peer.store
        .insert_events(vec![event(
            "peer-billed",
            now - 10_000,
            Harness::Claude,
            None,
            3.0,
        )])
        .unwrap();
    let device = local_device(&peer.store).unwrap();
    let bytes = build_delta(&peer.store, 0, BuildOptions::default()).unwrap();
    apply_delta(&mut receiver.store, &device.id, &bytes).unwrap();
    receiver.settings.subscriptions.push(Subscription {
        id: format!("claude:{account}"),
        label: "Fixture".into(),
        monthly_usd: 20.0,
        billing_day: 1,
        harnesses: vec![Harness::Claude],
        model_prefixes: Vec::new(),
        since_ms: None,
        billing_source: Some(BillingSource::Detected),
    });
    let ctx = Ctx {
        store: &receiver.store,
        settings: &receiver.settings,
        now_ms: now,
    };
    let quotas = quotas(&ctx).unwrap();
    assert_eq!(quotas.len(), 1);
    assert_eq!(quotas[0].snapshot.fetched_ms, quota.fetched_ms);
    assert_eq!(quotas[0].snapshot.credits_usd, Some(2.0));
    let range = range(now - DAY, now + 1);
    assert_eq!(
        subscription_roi_scoped(&ctx, range, None).unwrap()[0].api_equivalent_usd,
        3.0
    );
    assert_eq!(
        subscription_history_scoped(&ctx, 1, None).unwrap()[0].api_equivalent_usd,
        3.0
    );
}

#[test]
fn payback_includes_a_peer_unknown_cli_plan_and_excludes_api_keys() {
    let mut peer = Fixture::new();
    let mut receiver = Fixture::new();
    let now = Utc::now().timestamp_millis();
    let mut quota = QuotaSnapshot {
        harness: Harness::Antigravity,
        account_key: "peer-fixture".into(),
        account_label: None,
        vendor: Some("google".into()),
        provider_id: None,
        plan: None,
        source: QuotaSource::Cli,
        fetched_ms: now - 30_000,
        windows: Vec::new(),
        credits_usd: None,
        error: None,
    };
    peer.store.record_quota(quota.clone()).unwrap();
    peer.store
        .record_account_login(Harness::Antigravity, Some("peer-fixture"), now - DAY)
        .unwrap();
    let mut usage = event(
        "fixture-usage",
        now - 30_000,
        Harness::Antigravity,
        None,
        3.0,
    );
    usage.model = "claude-sonnet-fixture".into();
    peer.store.insert_events(vec![usage]).unwrap();
    receiver.store.record_quota(quota.clone()).unwrap();
    receiver.settings = settings::apply_plan_dates(&mut receiver.store, &[])
        .unwrap()
        .unwrap();
    quota.harness = Harness::Kimi;
    quota.vendor = Some("kimi".into());
    quota.account_key = "provider-fixture".into();
    quota.provider_id = Some("key-provider".into());
    quota.plan = Some("standard".into());
    quota.source = QuotaSource::Api;
    peer.store.record_quota(quota).unwrap();
    let device = local_device(&peer.store).unwrap();
    let bytes = build_delta(&peer.store, 0, BuildOptions::default()).unwrap();
    apply_delta(&mut receiver.store, &device.id, &bytes).unwrap();
    let range = range(now - DAY, now + 1);
    let rows = subscription_roi_scoped(&receiver.ctx(now), range, None).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].subscription.label, "Antigravity 订阅");
    assert_eq!(rows[0].subscription.monthly_usd, 0.0);
    assert_eq!(rows[0].api_equivalent_usd, 3.0);
    receiver.settings.subscriptions.clear();
    let rows = subscription_roi_scoped(&receiver.ctx(now), range, None).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].subscription.label, "Antigravity 订阅");
    assert_eq!(rows[0].subscription.monthly_usd, 0.0);
    assert_eq!(rows[0].api_equivalent_usd, 3.0);
}

#[test]
fn offline_today_and_month_follow_the_peers_calendar() {
    let mut peer = Fixture::new();
    let mut receiver = Fixture::new();
    let local_offset = i64::from(Local::now().offset().local_minus_utc()) * 1000;
    let utc_february = midnight(2026, 2, 1) + local_offset;
    let (boundary, zone) = if local_offset > -12 * HOUR {
        (utc_february + 12 * HOUR, "Etc/GMT+12")
    } else {
        (utc_february - 14 * HOUR, "Pacific/Kiritimati")
    };
    let event_time = boundary - 30_000;
    peer.store
        .insert_events(vec![event(
            "old-day",
            event_time,
            Harness::Codex,
            None,
            2.0,
        )])
        .unwrap();
    let opts = BuildOptions {
        now_ms: event_time + 1,
        ..BuildOptions::default()
    };
    let bytes = build_delta(&peer.store, 0, opts).unwrap();
    let mut snapshot: Delta =
        serde_json::from_slice(&zstd::stream::decode_all(bytes.as_slice()).unwrap()).unwrap();
    snapshot.device.time_zone = zone.into();
    for change in &mut snapshot.changes {
        if let Some(tokencup_store::devices::SummaryRow::Day(day)) = &mut change.row {
            day.date = "2026-01-31".into();
        }
    }
    let bytes =
        zstd::stream::encode_all(serde_json::to_vec(&snapshot).unwrap().as_slice(), 1).unwrap();
    apply_delta(&mut receiver.store, &snapshot.device.id, &bytes).unwrap();
    for (now_ms, requests) in [(boundary - 1, 1), (boundary + 1, 0)] {
        let today = tokencup_insights::peer_today(&receiver.store, now_ms).unwrap();
        assert_eq!(today.usage.requests, requests);
        assert_eq!(
            today.next_midnight_ms,
            Some(if requests == 1 {
                boundary
            } else {
                boundary + DAY
            })
        );
        let ctx = Ctx {
            store: &receiver.store,
            settings: &receiver.settings,
            now_ms,
        };
        let local = chrono::DateTime::from_timestamp_millis(now_ms + local_offset).unwrap();
        let start = midnight(local.year(), local.month(), local.day());
        let month = midnight(local.year(), local.month(), 1);
        assert_eq!(
            overview_scoped(&ctx, range(start, start + DAY), None)
                .unwrap()
                .requests,
            requests
        );
        assert_eq!(
            overview_scoped(&ctx, range(month, start + DAY), None)
                .unwrap()
                .requests,
            requests
        );
    }
}
