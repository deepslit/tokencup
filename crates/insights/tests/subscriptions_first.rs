mod common;

use common::{close, event, Fixture, DAY, MINUTE};
use tokencup_insights::{live, publish_provider_accounts, quotas, SubscriptionCache};
use tokencup_model::{
    Harness, ProviderConfig, ProviderOrigin, QuotaSink, QuotaSnapshot, QuotaSource, QuotaWindow,
    QuotaWindowKind, UsageSink,
};

fn snapshot(harness: Harness, key: &str, time: i64, percent: f64) -> QuotaSnapshot {
    QuotaSnapshot {
        harness,
        account_key: key.into(),
        account_label: Some(format!("Fixture {key}")),
        vendor: None,
        provider_id: None,
        plan: None,
        source: QuotaSource::Api,
        fetched_ms: time,
        windows: vec![QuotaWindow {
            kind: QuotaWindowKind::FiveHour,
            label: "5h".into(),
            used_percent: percent,
            resets_at_ms: None,
            window_minutes: Some(300),
            scope: None,
        }],
        credits_usd: None,
        error: None,
    }
}

fn kimi_key(
    harness: Harness,
    key: &str,
    provider_id: &str,
    time: i64,
    percent: f64,
) -> QuotaSnapshot {
    QuotaSnapshot {
        provider_id: Some(provider_id.into()),
        vendor: Some("kimi".into()),
        ..snapshot(harness, key, time, percent)
    }
}

fn provider(harness: Harness, id: &str, key: &str) -> ProviderConfig {
    ProviderConfig {
        id: id.into(),
        name: "Fixture API provider".into(),
        origin: ProviderOrigin::CcSwitch,
        app: Some(harness),
        base_url: None,
        kind: Some("kimi".into()),
        quota_supported: true,
        has_key: true,
        account_key: Some(key.into()),
        quota_enabled: true,
        active_in_harness: true,
        last_sync_ms: None,
        last_error: None,
        model: None,
        fast_model: None,
        switchable: false,
        switch_blocked: None,
    }
}

fn usage(f: &mut Fixture, harness: Harness, model: &str, time: i64, count: u32) {
    f.store
        .insert_events(
            (0..count)
                .map(|i| {
                    let mut event = event(
                        &format!("{harness:?}/{model}/{time}/{i}"),
                        time,
                        harness,
                        None,
                        0.25,
                    );
                    event.model = model.into();
                    event
                })
                .collect(),
        )
        .unwrap();
}

#[test]
fn b72_merges_quota_views_and_credits_every_key_in_payback_and_scope() {
    use common::range;
    use tokencup_insights::{
        detected_plans, overview_scoped, settings, subscription_history, subscription_roi,
    };
    use tokencup_model::{BillingSource, DeviceScope, Subscription};

    let mut f = Fixture::new();
    let day = f.day;
    let now = day + DAY;
    let key_id = "claude:provider";
    let login_id = "kimi:login";
    f.store
        .record_account_login(Harness::Kimi, Some("login"), f.day)
        .unwrap();
    f.store
        .record_route(Harness::Kimi, "official", f.day)
        .unwrap();
    f.store
        .record_route(Harness::Claude, "kimi-relay", f.day)
        .unwrap();
    usage(
        &mut f,
        Harness::Claude,
        "claude-sonnet-fixture",
        day + MINUTE,
        2,
    );
    usage(&mut f, Harness::Kimi, "kimi-fixture", day + MINUTE, 3);
    let make_sub = |id: &str, harness, source| Subscription {
        id: id.into(),
        harnesses: vec![harness],
        model_prefixes: vec!["kimi".into()],
        label: "Fixture subscription".into(),
        monthly_usd: 10.0,
        billing_day: 1,
        since_ms: None,
        billing_source: Some(source),
    };
    let provider_sub = make_sub(key_id, Harness::Claude, BillingSource::Detected);
    let login_sub = make_sub(login_id, Harness::Kimi, BillingSource::Manual);
    f.settings.subscriptions = vec![provider_sub, login_sub.clone()];
    f.settings
        .account_labels
        .insert(key_id.into(), "Fixture merged".into());
    f.settings.pinned_accounts.push(key_id.into());
    f.settings.hidden_accounts.push(login_id.into());
    settings::save(&mut f.store, &f.settings).unwrap();
    for pair in 0..3 {
        let at = now - (3 - pair) * 6 * MINUTE;
        let mut login = snapshot(Harness::Kimi, "login", at, 30.0);
        login.plan = Some("fixture".into());
        login.windows[0].resets_at_ms = Some(now + DAY);
        let mut key = kimi_key(
            Harness::Claude,
            "provider",
            "kimi-relay",
            at + MINUTE,
            30.25,
        );
        key.windows[0].resets_at_ms = Some(now + DAY + MINUTE);
        f.store.record_quota(login).unwrap();
        f.store.record_quota(key).unwrap();
        assert_eq!(
            quotas(&f.ctx(now)).unwrap().len(),
            if pair == 2 { 1 } else { 2 }
        );
    }

    let view = quotas(&f.ctx(now)).unwrap().remove(0);
    assert_eq!(view.snapshot.account_key, "login");
    assert_eq!(view.aliases, Some(vec![key_id.into()]));
    assert_eq!(
        view.snapshot.account_label.as_deref(),
        Some("Fixture merged")
    );
    assert!(view.pinned);
    assert_eq!(view.logged_in, Some(true));
    assert_eq!(view.usage.requests_7d, 5);
    assert_eq!(view.history.len(), 3);
    assert_eq!(
        live(&f.ctx(now))
            .unwrap()
            .tightest_quota
            .unwrap()
            .used_percent,
        30.0
    );
    f.settings.hidden_accounts.push(key_id.into());
    assert!(live(&f.ctx(now)).unwrap().tightest_quota.is_none());

    let saved = settings::apply_plan_dates(&mut f.store, &[])
        .unwrap()
        .unwrap();
    assert_eq!(saved.subscriptions, vec![login_sub]);
    f.settings.subscriptions = saved.subscriptions;
    assert!(settings::apply_plan_dates(&mut f.store, &[])
        .unwrap()
        .is_none());
    let ctx = f.ctx(now);
    let plans = detected_plans(&ctx).unwrap();
    assert_eq!(plans.len(), 1);
    assert!(plans[0].already_configured);
    let roi = subscription_roi(&ctx, range(f.day, now)).unwrap();
    assert_eq!(roi.len(), 1);
    assert_eq!(roi[0].requests, 5);
    close(roi[0].api_equivalent_usd, 1.25);
    let history = subscription_history(&ctx, 1).unwrap();
    assert_eq!(history[0].requests, 5);
    close(history[0].api_equivalent_usd, 1.25);
    for id in [key_id, login_id] {
        let scope = DeviceScope {
            subscription: Some(id.into()),
            ..DeviceScope::default()
        };
        let overview = overview_scoped(&ctx, range(f.day, now), Some(&scope)).unwrap();
        assert_eq!(overview.requests, 5);
        close(overview.cost_usd, 1.25);
    }
}

#[test]
fn b72_stale_requires_failed_fetches_and_two_weeks_without_usage() {
    let mut f = Fixture::new();
    let now = f.day;
    for (key, success) in [
        ("offline", Some(now - 60 * MINUTE)),
        ("unused", Some(now - 2 * DAY)),
        ("pinned", Some(now - 2 * DAY)),
        ("used", Some(now - 2 * DAY)),
        ("never", None),
    ] {
        if let Some(at) = success {
            f.store
                .record_quota(snapshot(Harness::Kimi, key, at, 80.0))
                .unwrap();
        }
        let mut failure = snapshot(Harness::Kimi, key, now, 0.0);
        failure.error = Some("fixture failure".into());
        f.store.record_quota(failure).unwrap();
    }
    f.store
        .record_quota(snapshot(Harness::Kimi, "no-retry", now - 2 * DAY, 60.0))
        .unwrap();
    f.store
        .record_account_login(Harness::Kimi, Some("used"), now - 12 * DAY)
        .unwrap();
    usage(&mut f, Harness::Kimi, "kimi-fixture", now - 10 * DAY, 1);
    f.settings.pinned_accounts.push("kimi:pinned".into());
    let views = quotas(&f.ctx(now)).unwrap();
    for view in views {
        assert_eq!(
            view.stale,
            Some(matches!(
                view.snapshot.account_key.as_str(),
                "unused" | "never"
            ))
        );
        if view.snapshot.account_key == "used" {
            assert_eq!(view.usage.requests_7d, 0);
            assert_eq!(view.usage.last_used_ms, Some(now - 10 * DAY));
        }
    }
    f.store
        .record_quota(snapshot(Harness::Kimi, "never", now + 1, 10.0))
        .unwrap();
    let view = quotas(&f.ctx(now + 1))
        .unwrap()
        .into_iter()
        .find(|view| view.snapshot.account_key == "never")
        .unwrap();
    assert_eq!(view.stale, Some(false));
}

#[test]
fn b72_primary_prefers_newest_success_then_the_older_key() {
    let mut f = Fixture::new();
    let now = f.day;
    let key = |id, at| {
        let mut quota = kimi_key(Harness::Claude, id, id, at, 25.0);
        quota.windows[0].resets_at_ms = Some(now + DAY);
        quota
    };
    f.store
        .record_quota(key("older", now - 24 * MINUTE))
        .unwrap();
    for at in [now - 12 * MINUTE, now - 6 * MINUTE, now] {
        f.store.record_quota(key("newer", at)).unwrap();
        f.store.record_quota(key("older", at)).unwrap();
    }
    let views = quotas(&f.ctx(now)).unwrap();
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].snapshot.account_key, "older");
    f.store
        .record_repeated_quota(&key("newer", now + 1))
        .unwrap();
    let views = quotas(&f.ctx(now + 1)).unwrap();
    assert_eq!(views[0].snapshot.account_key, "newer");
}

#[test]
fn routes_active_key_and_uses_frequent_or_pinned_visible_accounts() {
    let mut f = Fixture::new();
    let now = f.day;
    let mut claude = snapshot(Harness::Claude, "official", now, 73.0);
    claude.windows[0].scope = Some("All models".into());
    let antigravity = QuotaSnapshot {
        account_label: None,
        source: QuotaSource::Cli,
        ..snapshot(Harness::Antigravity, "google", now, 44.0)
    };
    for account in [
        claude,
        antigravity,
        kimi_key(
            Harness::Kimi,
            "shared",
            "representative",
            now - MINUTE,
            100.0,
        ),
        kimi_key(Harness::Claude, "unused", "other-key", now, 95.0),
    ] {
        f.store.record_quota(account).unwrap();
    }
    // The selected Claude provider shares a key with the snapshot represented by Kimi Code.
    let active = [provider(Harness::Claude, "active-alias", "shared")];
    assert!(publish_provider_accounts(&mut f.store, &active).unwrap());
    assert!(!publish_provider_accounts(&mut f.store, &active).unwrap());
    f.store
        .record_account_login(Harness::Claude, Some("official"), now - DAY)
        .unwrap();
    f.store
        .record_account_login(Harness::Claude, Some("shared"), now)
        .unwrap();
    usage(
        &mut f,
        Harness::Claude,
        "claude-sonnet-4-6",
        now - 7 * DAY,
        100,
    );
    usage(
        &mut f,
        Harness::Claude,
        "claude-sonnet-4-6",
        now - 7 * DAY - 1,
        1,
    );
    usage(&mut f, Harness::Claude, "claude-sonnet-4-6", now + 1, 1);
    usage(&mut f, Harness::Claude, "kimi-k2.5", now, 1);
    usage(&mut f, Harness::Antigravity, "claude-sonnet-4-6", now, 30);
    usage(&mut f, Harness::Pi, "claude-sonnet-4-6", now, 2);

    f.settings
        .account_labels
        .insert("claude:official".into(), "Fixture Max".into());
    let cache = SubscriptionCache::load(&f.store, now).unwrap();
    let views = cache.quotas(&f.ctx(now)).unwrap();
    assert_eq!(
        views[1].snapshot.account_label.as_deref(),
        Some("Antigravity")
    );
    assert_eq!(
        views
            .iter()
            .map(|view| (view.vendor.as_str(), view.usage.requests_7d, view.frequent))
            .collect::<Vec<_>>(),
        [
            ("anthropic", 100, true),
            ("google", 30, true),
            ("kimi", 1, false),
            ("kimi", 0, false)
        ]
    );
    assert_eq!(views[0].usage.tokens_7d, 16_000);
    assert_eq!(views[0].usage.last_used_ms, Some(now - 7 * DAY));
    close(views[0].usage.cost_usd_7d, 25.0);
    let tightest = cache.live(&f.ctx(now)).unwrap().tightest_quota.unwrap();
    assert_eq!(tightest.vendor.as_deref(), Some("anthropic"));
    assert_eq!(tightest.account_label.as_deref(), Some("Fixture Max"));
    assert_eq!(tightest.scope.as_deref(), Some("All models"));
    close(tightest.used_percent, 73.0);

    f.settings.pinned_accounts.push("claude:unused".into());
    let views = cache.quotas(&f.ctx(now)).unwrap();
    assert!(views[0].pinned && !views[0].frequent);
    assert_eq!(views[0].snapshot.account_key, "unused");
    close(
        cache
            .live(&f.ctx(now))
            .unwrap()
            .tightest_quota
            .unwrap()
            .used_percent,
        95.0,
    );

    f.settings
        .hidden_accounts
        .extend(["claude:unused".into(), "claude:official".into()]);
    let tightest = cache.live(&f.ctx(now)).unwrap().tightest_quota.unwrap();
    assert_eq!(tightest.vendor.as_deref(), Some("google"));
    f.settings.hidden_accounts.push("antigravity:google".into());
    close(
        cache
            .live(&f.ctx(now))
            .unwrap()
            .tightest_quota
            .unwrap()
            .used_percent,
        100.0,
    );
    f.settings.hidden_accounts.push("kimi:shared".into());
    assert!(cache.live(&f.ctx(now)).unwrap().tightest_quota.is_none());

    assert!(!publish_provider_accounts(&mut f.store, &[]).unwrap());
    let views = cache.quotas(&f.ctx(now)).unwrap();
    assert_eq!(views[0].usage.requests_7d, 0);
    let shared = views
        .iter()
        .find(|view| view.snapshot.account_key == "shared")
        .unwrap();
    assert_eq!(shared.usage.requests_7d, 1);
    assert_eq!(shared.logged_in, Some(true));
}

#[test]
fn codex_uses_its_observed_account_and_kimi_usage_survives_a_switch_to_a_key() {
    let mut f = Fixture::new();
    let now = f.day;
    for account in [
        snapshot(Harness::Kimi, "login", now - MINUTE, 30.0),
        kimi_key(Harness::Claude, "api", "key-provider", now, 10.0),
        snapshot(Harness::Codex, "latest", now - 2 * MINUTE, 35.0),
        QuotaSnapshot {
            source: QuotaSource::SessionLog,
            ..snapshot(Harness::Codex, "latest", now, 80.0)
        },
        snapshot(Harness::Codex, "other", now - MINUTE, 35.0),
    ] {
        f.store.record_quota(account).unwrap();
    }
    f.store
        .record_account_login(Harness::Codex, Some("latest"), now)
        .unwrap();
    f.store
        .record_account_login(Harness::Kimi, Some("login"), now)
        .unwrap();
    usage(&mut f, Harness::Kimi, "unknown", now, 3);
    usage(&mut f, Harness::Codex, "gpt-5.5", now, 20);
    let views = quotas(&f.ctx(now)).unwrap();
    assert_eq!(views[0].snapshot.account_key, "latest");
    assert_eq!(views[0].snapshot.source, QuotaSource::Api);
    assert_eq!(views[0].usage.requests_7d, 20);
    assert_eq!(views[1].snapshot.account_key, "login");
    assert_eq!(views[1].usage.requests_7d, 3);
    f.store
        .record_account_login(Harness::Kimi, Some("api"), now + 1)
        .unwrap();
    usage(&mut f, Harness::Kimi, "kimi-k2.5", now + 1, 2);
    let views = quotas(&f.ctx(now + 1)).unwrap();
    assert_eq!(views[1].snapshot.account_key, "login");
    assert_eq!(views[1].usage.requests_7d, 3);
    assert_eq!(views[1].logged_in, Some(false));
    assert_eq!(views[2].snapshot.account_key, "api");
    assert_eq!(views[2].usage.requests_7d, 2);
    assert_eq!(views[2].logged_in, Some(true));
}

#[test]
fn estimated_usage_stays_with_the_earliest_known_account_after_a_new_success() {
    let mut f = Fixture::new();
    let now = f.day;
    let failed = snapshot(Harness::Claude, "failed", now, 100.0);
    f.store
        .record_quota(snapshot(Harness::Claude, "healthy", now - MINUTE, 40.0))
        .unwrap();
    f.store
        .record_quota(QuotaSnapshot {
            error: Some("Synthetic failure".into()),
            ..failed.clone()
        })
        .unwrap();
    f.settings.pinned_accounts.push("claude:failed".into());
    usage(&mut f, Harness::Claude, "claude-opus", now, 20);
    let cache = SubscriptionCache::load(&f.store, now).unwrap();
    let views = cache.quotas(&f.ctx(now)).unwrap();
    assert_eq!(views[0].usage.requests_7d, 0);
    assert_eq!(views[1].usage.requests_7d, 20);
    assert_eq!(
        cache
            .live(&f.ctx(now))
            .unwrap()
            .tightest_quota
            .unwrap()
            .used_percent,
        40.0
    );

    f.store
        .record_quota(QuotaSnapshot {
            fetched_ms: now + MINUTE,
            ..failed
        })
        .unwrap();
    let views = cache.quotas(&f.ctx(now + MINUTE)).unwrap();
    assert_eq!(views[0].usage.requests_7d, 0);
    assert_eq!(views[1].usage.requests_7d, 20);
    assert_eq!(views[1].usage_estimated, Some(true));
    assert_eq!(views[1].logged_in, None);
    assert_eq!(views[1].last_login_ms, None);
    assert_eq!(views[0].last_error, None);
    assert_eq!(views[0].last_attempt_ms, Some(now + MINUTE));
}

#[test]
fn interleaved_claude_logins_split_usage_and_keep_logged_out_quota_history() {
    const FIRST: &str = "0000000000000001";
    const SECOND: &str = "0000000000000002";
    let mut f = Fixture::new();
    let harness = Harness::Claude;
    let start = f.day;
    let end = start + 35 * MINUTE;
    for (key, minute, percent) in [
        (FIRST, 5, 10.0),
        (SECOND, 12, 30.0),
        (SECOND, 19, 40.0),
        (FIRST, 31, 20.0),
    ] {
        f.store
            .record_quota(snapshot(harness, key, start + minute * MINUTE, percent))
            .unwrap();
    }
    f.store
        .record_quota(QuotaSnapshot {
            error: Some("Synthetic failure".into()),
            windows: Vec::new(),
            ..snapshot(harness, SECOND, end, 0.0)
        })
        .unwrap();
    f.store
        .record_account_login(harness, Some(FIRST), start)
        .unwrap();
    let cache = SubscriptionCache::load(&f.store, end).unwrap();
    for (key, minute) in [(SECOND, 10), (FIRST, 20)] {
        f.store
            .record_account_login(harness, Some(key), start + minute * MINUTE)
            .unwrap();
    }
    for (minute, requests) in [(-1, 1), (5, 2), (10, 3), (20, 4)] {
        usage(
            &mut f,
            harness,
            "claude-opus",
            start + minute * MINUTE,
            requests,
        );
    }
    // The time match alone cannot assign a Kimi event to an Anthropic account.
    usage(&mut f, harness, "kimi-k2.5", start + 11 * MINUTE, 5);
    cache.invalidate();
    assert!(cache.refresh_if_due(&f.store, end + 1).unwrap());
    let views = cache.quotas(&f.ctx(end + 1)).unwrap();
    let first = &views[0];
    assert_eq!(first.snapshot.account_key, FIRST);
    assert_eq!(first.usage.requests_7d, 7);
    assert_eq!(first.usage_estimated, Some(true));
    assert_eq!(first.logged_in, Some(true));
    assert_eq!(first.last_login_ms, Some(end + 1));
    assert!(!first.forecasts.is_empty());
    let second = &views[1];
    assert_eq!(second.snapshot.account_key, SECOND);
    assert_eq!(second.usage.requests_7d, 3);
    assert_eq!(second.usage_estimated, Some(false));
    assert_eq!(second.logged_in, Some(false));
    assert_eq!(second.last_login_ms, Some(start + 20 * MINUTE));
    assert_eq!(second.snapshot.fetched_ms, start + 19 * MINUTE);
    assert_eq!(second.history.len(), 2);
    assert!(second.forecasts.is_empty());
}

#[test]
fn cached_history_tracks_appends_and_backfills_after_failures() {
    let mut f = Fixture::new();
    let now = f.day;
    let snapshot = |ms, percent| snapshot(Harness::Claude, "fixture", ms, percent);
    let cache = SubscriptionCache::load(&f.store, now).unwrap();
    let points = |f: &Fixture| {
        cache.quotas(&f.ctx(now)).unwrap()[0]
            .history
            .iter()
            .map(|point| point.used_percent)
            .collect::<Vec<_>>()
    };
    f.store
        .record_quota(snapshot(now - 3 * MINUTE, 10.0))
        .unwrap();
    assert_eq!(points(&f), [10.0]);
    f.store.record_quota(snapshot(now - MINUTE, 30.0)).unwrap();
    assert_eq!(points(&f), [10.0, 30.0]);
    f.store
        .record_quota(QuotaSnapshot {
            error: Some("Synthetic failure".into()),
            ..snapshot(now, 100.0)
        })
        .unwrap();
    assert_eq!(points(&f), [10.0, 30.0]);
    let late = snapshot(now - 2 * MINUTE, 20.0);
    f.store.record_quota(late.clone()).unwrap();
    cache.invalidate_quota_history(late.harness, late.account_key, late.fetched_ms);
    assert_eq!(points(&f), [10.0, 20.0, 30.0]);
}

#[test]
fn unidentified_codex_rollouts_share_the_api_card_history_and_forecast() {
    let mut f = Fixture::new();
    let now = f.day;
    let mut api = snapshot(Harness::Codex, "chatgpt", now - 20 * MINUTE, 10.0);
    api.plan = Some("prolite".into());
    api.windows[0].label = "Five hours".into();
    api.windows.push(QuotaWindow {
        kind: QuotaWindowKind::Weekly,
        label: "Weekly".into(),
        used_percent: 15.0,
        window_minutes: Some(10080),
        ..api.windows[0].clone()
    });
    f.store.record_quota(api).unwrap();
    for (time, percent) in [(now - 10 * MINUTE, 50.0), (now, 85.0)] {
        f.store
            .record_quota(QuotaSnapshot {
                source: QuotaSource::SessionLog,
                plan: Some("pro".into()),
                ..snapshot(Harness::Codex, "default", time, percent)
            })
            .unwrap();
    }
    f.settings.pinned_accounts.push("codex:chatgpt".into());
    usage(&mut f, Harness::Codex, "gpt-5.5", now, 20);
    let views = quotas(&f.ctx(now)).unwrap();
    assert_eq!(views.len(), 1);
    let view = &views[0];
    assert_eq!(view.snapshot.account_key, "chatgpt");
    assert_eq!(
        view.snapshot.account_label.as_deref(),
        Some("Fixture chatgpt")
    );
    assert_eq!(view.snapshot.plan.as_deref(), Some("prolite"));
    assert_eq!(view.snapshot.source, QuotaSource::Api);
    assert_eq!(view.snapshot.windows[0].used_percent, 85.0);
    assert_eq!(view.snapshot.windows[1].used_percent, 15.0);
    assert!(view.pinned && view.frequent);
    assert_eq!(view.usage.requests_7d, 20);
    assert_eq!(
        view.history
            .iter()
            .map(|p| p.used_percent)
            .collect::<Vec<_>>(),
        [10.0, 50.0, 85.0]
    );
    close(view.forecasts[0].rate_pct_per_hour, 225.0);
    let tightest = live(&f.ctx(now)).unwrap().tightest_quota.unwrap();
    assert_eq!(tightest.account_label, view.snapshot.account_label);
    close(tightest.used_percent, 85.0);
    assert_eq!(
        tokencup_insights::detected_plans(&f.ctx(now))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn stale_api_still_supplies_metadata_and_windows_missing_from_an_identified_rollout() {
    let mut f = Fixture::new();
    let now = f.day;
    let mut api = snapshot(Harness::Codex, "chatgpt", now - 2 * DAY, 25.0);
    api.windows.push(QuotaWindow {
        kind: QuotaWindowKind::Weekly,
        label: "Weekly".into(),
        used_percent: 42.0,
        ..api.windows[0].clone()
    });
    for snapshot in [
        api,
        QuotaSnapshot {
            source: QuotaSource::SessionLog,
            account_label: None,
            ..snapshot(Harness::Codex, "chatgpt", now, 61.0)
        },
    ] {
        f.store.record_quota(snapshot).unwrap();
    }
    let cache = SubscriptionCache::load(&f.store, now).unwrap();
    let views = cache.quotas(&f.ctx(now)).unwrap();
    assert_eq!(views.len(), 1);
    let view = &views[0];
    assert_eq!(
        view.snapshot.account_label.as_deref(),
        Some("Fixture chatgpt")
    );
    assert_eq!(view.snapshot.windows[0].used_percent, 61.0);
    assert_eq!(view.snapshot.windows[1].used_percent, 42.0);

    f.store
        .record_quota(snapshot(Harness::Codex, "chatgpt", now + MINUTE, 70.0))
        .unwrap();
    let refreshed = cache.quotas(&f.ctx(now + MINUTE)).unwrap();
    assert_eq!(refreshed[0].snapshot.windows[0].used_percent, 70.0);
    assert_eq!(refreshed[0].snapshot.windows[1].used_percent, 42.0);

    let mut late = snapshot(Harness::Codex, "chatgpt", now + 1, 50.0);
    late.source = QuotaSource::SessionLog;
    late.windows[0].kind = QuotaWindowKind::Weekly;
    f.store.record_quota(late).unwrap();
    cache.invalidate_codex_quotas();
    let refreshed = cache.quotas(&f.ctx(now + MINUTE)).unwrap();
    assert_eq!(refreshed[0].snapshot.windows[0].used_percent, 70.0);
    assert_eq!(refreshed[0].snapshot.windows[1].used_percent, 50.0);
}

#[test]
fn unidentified_rollouts_follow_the_newest_api_account_even_after_a_known_rollout() {
    let mut f = Fixture::new();
    let now = f.day;
    for snapshot in [
        snapshot(Harness::Codex, "first", now - 4 * MINUTE, 10.0),
        snapshot(Harness::Codex, "second", now - 3 * MINUTE, 20.0),
        QuotaSnapshot {
            source: QuotaSource::SessionLog,
            ..snapshot(Harness::Codex, "first", now - 2 * MINUTE, 30.0)
        },
        QuotaSnapshot {
            source: QuotaSource::SessionLog,
            ..snapshot(Harness::Codex, "default", now - MINUTE, 91.0)
        },
    ] {
        f.store.record_quota(snapshot).unwrap();
    }
    usage(&mut f, Harness::Codex, "gpt-5.5", now, 20);
    let views = quotas(&f.ctx(now)).unwrap();
    assert_eq!(views.len(), 2);
    assert_eq!(views[0].snapshot.account_key, "first");
    assert_eq!(views[0].snapshot.windows[0].used_percent, 30.0);
    assert_eq!(views[0].usage.requests_7d, 20);
    assert_eq!(views[1].snapshot.account_key, "second");
    assert_eq!(views[1].snapshot.windows[0].used_percent, 91.0);
    assert_eq!(views[1].usage.requests_7d, 0);
}

#[test]
fn cached_usage_expires_with_the_rolling_window_and_refreshes_on_replacement() {
    let mut f = Fixture::new();
    let now = f.day;
    f.store
        .record_quota(snapshot(Harness::Codex, "official", now, 40.0))
        .unwrap();
    usage(&mut f, Harness::Codex, "gpt-5.5", now - 7 * DAY, 1);
    let cache = SubscriptionCache::load(&f.store, now).unwrap();
    assert!(!cache.refresh_if_due(&f.store, now + MINUTE - 1).unwrap());
    assert_eq!(
        cache.quotas(&f.ctx(now + MINUTE - 1)).unwrap()[0]
            .usage
            .requests_7d,
        1
    );
    assert!(cache.refresh_if_due(&f.store, now + MINUTE).unwrap());
    assert_eq!(
        cache.quotas(&f.ctx(now + MINUTE)).unwrap()[0]
            .usage
            .requests_7d,
        0
    );

    let mut revised = event("revised", now, Harness::Codex, None, 1.0);
    revised.model = "gpt-5.5".into();
    f.store.insert_events(vec![revised.clone()]).unwrap();
    cache.invalidate();
    assert!(cache.refresh_if_due(&f.store, now + MINUTE + 1).unwrap());
    assert_eq!(
        cache.quotas(&f.ctx(now + MINUTE + 1)).unwrap()[0]
            .usage
            .cost_usd_7d,
        1.0
    );
    revised.cost_usd = Some(5.0);
    assert_eq!(f.store.insert_events(vec![revised]).unwrap(), 0);
    cache.invalidate();
    assert!(cache.refresh_if_due(&f.store, now + MINUTE + 2).unwrap());
    assert_eq!(
        cache.quotas(&f.ctx(now + MINUTE + 2)).unwrap()[0]
            .usage
            .cost_usd_7d,
        5.0
    );
}

#[test]
fn an_expired_preferred_window_does_not_promote_a_rare_account() {
    let mut f = Fixture::new();
    let now = f.day;
    let mut preferred = snapshot(Harness::Claude, "preferred", now, 50.0);
    preferred.windows[0].resets_at_ms = Some(now - 1);
    f.store.record_quota(preferred).unwrap();
    f.store
        .record_quota(snapshot(Harness::Kimi, "rare", now, 99.0))
        .unwrap();
    f.settings.pinned_accounts.push("claude:preferred".into());
    assert!(live(&f.ctx(now)).unwrap().tightest_quota.is_none());
}

#[test]
fn routes_credit_the_same_account_in_payback_overview_requests_and_quotas() {
    use tokencup_insights::{overview_scoped, requests, settings, subscription_history};
    use tokencup_model::{DeviceScope, RequestQuery, Subscription};

    let mut f = Fixture::new();
    let harness = Harness::Claude;
    let now = f.day + 4 * 60 * MINUTE;
    let first_route = f.day + 60 * MINUTE + 1;
    let relay_start = f.day + 120 * MINUTE + 1;
    let official_id = "claude:official";
    let relay_id = "claude:relay";
    let relay_route = "manual:relay";
    f.settings.subscriptions = [(official_id, vec![]), (relay_id, vec!["kimi".into()])]
        .into_iter()
        .map(|(id, model_prefixes)| Subscription {
            id: id.into(),
            label: id.into(),
            harnesses: vec![harness],
            monthly_usd: 20.0,
            billing_day: 1,
            since_ms: None,
            billing_source: None,
            model_prefixes,
        })
        .collect();
    settings::save(&mut f.store, &f.settings).unwrap();
    f.store
        .record_quota(snapshot(harness, "official", now, 50.0))
        .unwrap();
    f.store
        .record_quota(kimi_key(harness, "relay", "representative", now, 60.0))
        .unwrap();
    f.store
        .record_account_login(harness, Some("official"), f.day)
        .unwrap();
    let mut entry = provider(harness, relay_route, "relay");
    entry.origin = ProviderOrigin::Manual;
    assert!(publish_provider_accounts(&mut f.store, &[entry]).unwrap());
    usage(&mut f, harness, "claude-test", first_route - 1, 3);
    let scope = |id: &str| DeviceScope {
        subscription: Some(id.into()),
        ..DeviceScope::default()
    };
    let legacy = common::range(f.day, first_route);
    let before = overview_scoped(&f.ctx(now), legacy, Some(&scope(official_id))).unwrap();
    assert_eq!(before.requests, 3);

    f.store
        .record_route(harness, "official", first_route)
        .unwrap();
    f.store
        .record_route(harness, relay_route, relay_start)
        .unwrap();
    usage(&mut f, harness, "claude-test", first_route, 2);
    usage(&mut f, harness, "kimi-test", relay_start - 1, 17);
    usage(&mut f, harness, "relay/claude-test", relay_start, 25);

    let ctx = f.ctx(now);
    assert_eq!(
        overview_scoped(&ctx, legacy, Some(&scope(official_id))).unwrap(),
        before
    );
    let cycles = subscription_history(&ctx, 1).unwrap();
    let quotas = quotas(&ctx).unwrap();
    assert_eq!(quotas[0].snapshot.account_key, "relay");
    for (id, key, expected) in [(official_id, "official", 5), (relay_id, "relay", 25)] {
        let selected = scope(id);
        let cycle = cycles
            .iter()
            .find(|cycle| cycle.subscription.id == id)
            .unwrap();
        let summary = overview_scoped(&ctx, cycle.range, Some(&selected)).unwrap();
        assert_eq!(cycle.requests, expected);
        assert_eq!(summary.requests, expected);
        assert_eq!(summary.tokens, cycle.tokens);
        close(summary.cost_usd, cycle.api_equivalent_usd);
        close(cycle.api_equivalent_usd, expected as f64 * 0.25);
        let query: RequestQuery = serde_json::from_value(serde_json::json!({
            "range": cycle.range, "limit": 100
        }))
        .unwrap();
        assert_eq!(
            requests(&ctx, &query, Some(&selected)).unwrap().total,
            expected
        );
        let quota = quotas
            .iter()
            .find(|quota| quota.snapshot.account_key == key)
            .unwrap();
        assert_eq!(quota.usage.requests_7d, expected);
        close(quota.usage.cost_usd_7d, cycle.api_equivalent_usd);
        assert!(quota.frequent);
    }
}
