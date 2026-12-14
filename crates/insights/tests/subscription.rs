mod common;

use common::{close, event, midnight, range, Fixture, HOUR};
use tokencup_insights::{detected_plans, subscription_history, subscription_roi};
use tokencup_model::{
    Harness, QuotaSink, QuotaSnapshot, QuotaSource, Subscription, UsageEvent, UsageSink,
};

fn ev(id: &str, ts: i64, harness: Harness, model: &str, cost: f64) -> UsageEvent {
    let mut e = event(id, ts, harness, Some("c:/work/app"), cost);
    e.model = model.into();
    e
}

fn claude_max() -> Subscription {
    Subscription {
        id: "claude-max".into(),
        harnesses: vec![Harness::Claude],
        model_prefixes: vec!["claude-".into()],
        label: "Claude Max".into(),
        monthly_usd: 200.0,
        billing_day: 10,
        since_ms: None,
        billing_source: None,
    }
}

#[test]
fn billing_cycles_only_count_covered_models() {
    let mut f = Fixture::new();
    f.store
        .insert_events(vec![
            ev(
                "prev",
                midnight(2026, 11, 12) + HOUR,
                Harness::Claude,
                "claude-opus-5-5",
                5.0,
            ),
            ev(
                "cur",
                midnight(2026, 12, 11) + HOUR,
                Harness::Claude,
                "claude-opus-5-5",
                8.0,
            ),
            // Kimi model run through Claude Code: not paid for by the Claude plan.
            ev(
                "kimi",
                midnight(2026, 12, 12) + HOUR,
                Harness::Claude,
                "kimi-k3",
                100.0,
            ),
            // Other harness: not covered.
            ev(
                "codex",
                midnight(2026, 12, 11) + HOUR,
                Harness::Codex,
                "gpt-6.2-sol",
                50.0,
            ),
        ])
        .unwrap();
    f.settings.subscriptions = vec![claude_max()];
    let now = midnight(2026, 12, 15) + 12 * HOUR;
    let ctx = f.ctx(now);

    let h = subscription_history(&ctx, 2).unwrap();
    assert_eq!(h.len(), 2);
    let (cur, prev) = (&h[0], &h[1]);

    assert!(cur.in_progress);
    assert_eq!(
        cur.range,
        range(midnight(2026, 12, 10), midnight(2027, 1, 10))
    );
    close(cur.api_equivalent_usd, 8.0);
    close(cur.price_usd, 200.0);
    close(cur.multiple, 8.0 / 200.0);
    let elapsed = (now - midnight(2026, 12, 10)) as f64;
    let full = (midnight(2027, 1, 10) - midnight(2026, 12, 10)) as f64;
    close(
        cur.projected_api_equivalent_usd.unwrap(),
        8.0 * full / elapsed,
    );
    assert_eq!(cur.by_model.len(), 1);
    assert_eq!(cur.by_model[0].key, "claude-opus-5-5");
    assert_eq!(cur.requests, 1);

    assert!(!prev.in_progress);
    assert_eq!(
        prev.range,
        range(midnight(2026, 11, 10), midnight(2026, 12, 10))
    );
    close(prev.api_equivalent_usd, 5.0);
    assert!(prev.projected_api_equivalent_usd.is_none());

    // since_ms cuts older cycles.
    f.settings.subscriptions[0].since_ms = Some(midnight(2026, 12, 1));
    let ctx = f.ctx(now);
    assert_eq!(subscription_history(&ctx, 6).unwrap().len(), 2);
    f.settings.subscriptions[0].since_ms = Some(midnight(2026, 12, 10));
    let ctx = f.ctx(now);
    assert_eq!(subscription_history(&ctx, 6).unwrap().len(), 1);

    // Exact range query uses the same coverage rule.
    let roi =
        subscription_roi(&ctx, range(midnight(2026, 12, 11), midnight(2026, 12, 13))).unwrap();
    close(roi[0].api_equivalent_usd, 8.0);
    close(roi[0].price_usd, 200.0 * 2.0 / 30.4375);
}

#[test]
fn detected_plans_suggest_known_prices() {
    let mut f = Fixture::new();
    for (harness, plan) in [(Harness::Claude, "max_20x"), (Harness::Codex, "prolite")] {
        f.store
            .record_quota(QuotaSnapshot {
                harness,
                account_key: "acct".into(),
                account_label: None,
                vendor: None,
                provider_id: None,
                plan: Some(plan.into()),
                source: QuotaSource::SessionLog,
                fetched_ms: 1,
                windows: vec![],
                credits_usd: None,
                error: None,
            })
            .unwrap();
    }
    f.settings.subscriptions = vec![claude_max()];
    let ctx = f.ctx(10);
    let mut plans = detected_plans(&ctx).unwrap();
    plans.sort_by_key(|p| p.harness);
    assert_eq!(plans.len(), 2);
    assert_eq!(plans[0].harness, Harness::Claude);
    close(plans[0].suggestion.monthly_usd, 200.0);
    assert!(plans[0].already_configured);
    assert_eq!(plans[1].plan, "prolite");
    close(plans[1].suggestion.monthly_usd, 100.0);
    assert!(!plans[1].already_configured);
    assert!(plans[1]
        .suggestion
        .model_prefixes
        .contains(&"gpt-".to_string()));
}

#[test]
fn anonymous_codex_is_never_offered_and_distinct_claude_is() {
    let mut fixture = Fixture::new();
    let codex = Harness::Codex;
    let claude = Harness::Claude;
    for (harness, key, plan) in [
        (codex, "default", "prolite"),
        (codex, "real", "pro"),
        (claude, "primary", "max_5x"),
        (claude, "separate", "pro"),
    ] {
        fixture
            .store
            .record_quota(QuotaSnapshot {
                harness,
                account_key: key.into(),
                account_label: None,
                vendor: None,
                provider_id: None,
                plan: Some(plan.into()),
                fetched_ms: 1,
                source: QuotaSource::SessionLog,
                windows: Vec::new(),
                credits_usd: None,
                error: None,
            })
            .unwrap();
    }
    for (harness, id) in [(codex, "codex:real"), (claude, "claude:primary")] {
        fixture.settings.subscriptions.push(Subscription {
            id: id.into(),
            harnesses: vec![harness],
            ..claude_max()
        });
    }
    let plans = detected_plans(&fixture.ctx(10)).unwrap();
    let offered: Vec<_> = plans
        .into_iter()
        .filter(|plan| !plan.already_configured)
        .collect();
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0].suggestion.id, "claude:separate");
}

#[test]
fn hidden_usage_counts_in_local_model_breakdown_and_history() {
    let mut fixture = Fixture::new();
    let day = midnight(2026, 12, 12);
    let project = "c:/work/hidden";
    let mut e = event("hidden", day + HOUR, Harness::Claude, Some(project), 19.0);
    e.model = "claude-sonnet-4-5".into();
    fixture.store.insert_events(vec![e]).unwrap();
    let listings = fixture.store.project_records().unwrap();
    let id = &listings.iter().find(|p| p.root_path == project).unwrap().id;
    fixture.store.set_project_hidden(id, true).unwrap();
    fixture.settings.subscriptions = vec![claude_max()];
    let ctx = fixture.ctx(day + 2 * HOUR);
    let usage = subscription_roi(&ctx, range(day, day + 2 * HOUR)).unwrap();
    close(usage[0].api_equivalent_usd, 19.0);
    close(usage[0].by_model[0].cost_usd, 19.0);
    let cycles = subscription_history(&ctx, 1).unwrap();
    close(cycles[0].api_equivalent_usd, 19.0);
    assert!(fixture
        .store
        .event_usage_by_model(range(day, day + 2 * HOUR))
        .unwrap()
        .is_empty());

    let mut other = Fixture::new();
    other.settings.subscriptions = vec![claude_max()];
    let now = day + 2 * HOUR;
    let options = tokencup_peerdata::BuildOptions {
        now_ms: now,
        share_project_names: false,
    };
    let delta = tokencup_peerdata::build_delta(&fixture.store, 0, options).unwrap();
    let device = fixture.store.local_device_id().unwrap();
    tokencup_peerdata::apply_delta(&mut other.store, &device, &delta).unwrap();
    let ctx = other.ctx(now);
    let roi = subscription_roi(&ctx, range(day, now)).unwrap();
    close(roi[0].by_model[0].cost_usd, 19.0);
    close(
        subscription_history(&ctx, 1).unwrap()[0].api_equivalent_usd,
        19.0,
    );
}

#[test]
fn payback_attributes_local_usage_to_login_intervals() {
    let mut fixture = Fixture::new();
    let day = midnight(2026, 12, 12);
    let harness = Harness::Claude;
    for (key, at) in [
        (Some("first"), day + HOUR),
        (None, day + 2 * HOUR),
        (Some("second"), day + 3 * HOUR),
    ] {
        fixture
            .store
            .record_account_login(harness, key, at)
            .unwrap();
    }
    for (key, monthly_usd) in [("first", 100.0), ("second", 20.0)] {
        fixture.settings.subscriptions.push(Subscription {
            id: format!("claude:{key}"),
            monthly_usd,
            ..claude_max()
        });
    }
    fixture
        .store
        .insert_events(vec![
            ev("before-tracking", day, harness, "claude-opus-5-5", 2.0),
            ev("first", day + HOUR, harness, "claude-opus-5-5", 3.0),
            ev(
                "logged-out",
                day + 2 * HOUR,
                harness,
                "claude-opus-5-5",
                100.0,
            ),
            ev("second", day + 3 * HOUR, harness, "claude-opus-5-5", 7.0),
        ])
        .unwrap();
    let ctx = fixture.ctx(day + 4 * HOUR);
    let roi = subscription_roi(&ctx, range(day, day + 4 * HOUR)).unwrap();
    let history = subscription_history(&ctx, 1).unwrap();
    for rows in [roi, history] {
        assert_eq!(rows.len(), 2);
        close(rows[0].api_equivalent_usd, 5.0);
        close(rows[1].api_equivalent_usd, 7.0);
        assert_eq!(rows[0].requests, 2);
        assert_eq!(rows[1].requests, 1);
    }
}
