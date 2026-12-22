mod common;

use std::time::Instant;

use common::{event, range, Fixture, DAY, HOUR, MINUTE};
use tokencup_insights::quota_share::{advance, stored_fit_schedule, visibility, weights, Cache};
use tokencup_model::{
    DeviceScope, Harness, QuotaRateStatus, QuotaShareGroup, QuotaShares, QuotaSink, QuotaSnapshot,
    QuotaSource, QuotaWindow, QuotaWindowKind, Subscription, TimeRange, UsageSink,
};
use tokencup_peerdata::{apply_delta, build_delta, BuildOptions};
use tokencup_store::devices::{Delta, SummaryRow};

const START: i64 = 1_797_552_000_000;
const ACCOUNT: &str = "0123456789abcdef";
const SECOND_ACCOUNT: &str = "fedcba9876543210";

fn subscription(fixture: &mut Fixture, harness: Harness, account: &str) -> String {
    let id = format!("{}:{account}", harness.as_str());
    fixture.settings.subscriptions.push(Subscription {
        id: id.clone(),
        harnesses: vec![harness],
        model_prefixes: Vec::new(),
        label: "Fixture plan".into(),
        monthly_usd: 20.0,
        billing_day: 1,
        since_ms: None,
        billing_source: None,
    });
    id
}

fn point(kind: QuotaWindowKind, scope: Option<&str>, used: f64, reset: i64) -> QuotaWindow {
    QuotaWindow {
        kind,
        label: "Fixture window".into(),
        used_percent: used,
        resets_at_ms: Some(reset),
        window_minutes: Some(10_080),
        scope: scope.map(str::to_owned),
    }
}

fn snapshot(harness: Harness, account: &str, at: i64, windows: Vec<QuotaWindow>) -> QuotaSnapshot {
    QuotaSnapshot {
        harness,
        account_key: account.into(),
        account_label: None,
        vendor: None,
        provider_id: None,
        plan: None,
        source: QuotaSource::Api,
        fetched_ms: at,
        windows,
        credits_usd: None,
        error: None,
    }
}

fn weekly(fixture: &mut Fixture, at: i64, used: f64, reset: i64) {
    weekly_plan(fixture, at, used, reset, "plus");
}

fn weekly_plan(fixture: &mut Fixture, at: i64, used: f64, reset: i64, plan: &str) {
    account_week(fixture, ACCOUNT, at, used, reset, Some(plan));
}

fn account_week(
    fixture: &mut Fixture,
    account: &str,
    at: i64,
    used: f64,
    reset: i64,
    plan: Option<&str>,
) {
    let mut quota = snapshot(
        Harness::Codex,
        account,
        at,
        vec![point(QuotaWindowKind::Weekly, None, used, reset)],
    );
    quota.plan = plan.map(str::to_owned);
    fixture.store.record_quota(quota).unwrap();
}

fn agy_weekly(fixture: &mut Fixture, account: &str, at: i64, used: f64, reset: i64) {
    let mut quota = snapshot(
        Harness::Antigravity,
        account,
        at,
        vec![point(QuotaWindowKind::Weekly, Some("Gemini"), used, reset)],
    );
    quota.source = QuotaSource::Cli;
    fixture.store.record_quota(quota).unwrap();
}

fn usage(fixture: &mut Fixture, id: &str, harness: Harness, model: &str, at: i64, cost: f64) {
    let mut row = event(id, at, harness, None, cost);
    row.model = model.into();
    fixture.store.insert_events(vec![row]).unwrap();
}

fn drain(fixture: &Fixture, now: i64, batch: u32) {
    for _ in 0..1024 {
        let progress = advance(&fixture.ctx(now), batch).unwrap();
        if !progress.remaining {
            return;
        }
    }
    panic!("quota snapshot cursor stalled");
}

fn read(
    fixture: &Fixture,
    time: TimeRange,
    group: QuotaShareGroup,
    scope: Option<&DeviceScope>,
) -> QuotaShares {
    Cache::default()
        .read(&fixture.ctx(time.to_ms), time, group, None, scope)
        .unwrap()
        .as_ref()
        .clone()
}

fn sum(shares: &QuotaShares) -> f64 {
    shares
        .rows
        .iter()
        .flat_map(|r| &r.shares)
        .map(|s| s.percent)
        .sum()
}

#[test]
fn share_cache_reuses_unrelated_usage_and_refreshes_its_costs_and_label() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    train(&mut fixture, START, 12, false);
    let now = START + 4 * DAY;
    drain(&fixture, now, 48);
    let revision = fixture.store.quota_rate_revision().unwrap();
    let head = fixture.store.quota_rate_snapshot_head().unwrap();
    assert_eq!(
        stored_fit_schedule(&fixture.ctx(now), &revision, head).unwrap(),
        Some(None)
    );

    let cache = Cache::default();
    let read = |fixture: &Fixture| {
        cache
            .read(
                &fixture.ctx(now),
                range(START, now),
                QuotaShareGroup::Total,
                None,
                None,
            )
            .unwrap()
    };
    let initial = read(&fixture);
    assert!(sum(&initial) > 0.0);
    usage(
        &mut fixture,
        "before-window",
        Harness::Codex,
        "gpt-main",
        START - DAY,
        5.0,
    );
    assert!(std::sync::Arc::ptr_eq(&initial, &read(&fixture)));
    usage(
        &mut fixture,
        "inside-window",
        Harness::Codex,
        "gpt-main",
        now - HOUR,
        5.0,
    );
    let updated = read(&fixture);
    assert!(sum(&updated) > sum(&initial));
    fixture.settings.subscriptions[0].label = "Updated label".into();
    assert_eq!(read(&fixture).pools[0].label, "Updated label");
}

const WEEK: i64 = 7 * DAY;

fn train(fixture: &mut Fixture, start: i64, intervals: i64, outlier: bool) {
    train_on_plan(fixture, start, intervals, outlier, Some("plus"));
}

fn train_on_plan(
    fixture: &mut Fixture,
    start: i64,
    intervals: i64,
    outlier: bool,
    plan: Option<&str>,
) {
    account_week(fixture, ACCOUNT, start, 0.0, start + WEEK, plan);
    let mut expected = 0.0_f64;
    for i in 1..=intervals {
        let at = start + i * 6 * HOUR;
        let (model, rate) = if i % 2 == 0 {
            ("gpt-secondary", 1.5)
        } else {
            ("gpt-main", 1.0)
        };
        let cost = if i % 2 == 0 { 3.1 } else { 5.4 };
        usage(
            fixture,
            &format!("sample-{i}"),
            Harness::Codex,
            model,
            at - HOUR,
            cost,
        );
        expected += cost * rate;
        account_week(fixture, ACCOUNT, at, expected.round(), start + WEEK, plan);
        if i == 6 && outlier {
            expected += 20.0;
            account_week(
                fixture,
                ACCOUNT,
                at + MINUTE,
                expected.round(),
                start + WEEK,
                plan,
            );
        }
    }
}

fn restore_v2_cursor(fixture: &mut Fixture) {
    let mut cursor: serde_json::Value = fixture.store.kv_get("quota_rate:cursor").unwrap().unwrap();
    cursor["version"] = 2.into();
    cursor.as_object_mut().unwrap().remove("holding_previous");
    fixture.store.kv_set("quota_rate:cursor", &cursor).unwrap();
}

#[test]
fn upgrade_serves_one_generation_through_restarts_and_publishes_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("quota.db");
    let mut fixture = Fixture::new();
    fixture.store = tokencup_store::Store::open(&db).unwrap();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    train(&mut fixture, START, 12, false);
    let now = START + 4 * DAY;
    drain(&fixture, now, 32);
    let time = range(START, now);
    let cache = Cache::default();
    let total = |f: &Fixture| {
        cache
            .read(&f.ctx(now), time, QuotaShareGroup::Total, None, None)
            .unwrap()
    };
    let before = total(&fixture);
    assert!(sum(&before) > 0.);
    let models = weights(&fixture.store).unwrap();
    assert!(!models.is_empty());
    let groups = [
        QuotaShareGroup::Session,
        QuotaShareGroup::Model,
        QuotaShareGroup::Day,
        QuotaShareGroup::Project,
    ];
    let earlier = groups.map(|group| read(&fixture, time, group, None));
    restore_v2_cursor(&mut fixture);
    let first = advance(&fixture.ctx(now), 2).unwrap();
    assert!(first.changed && first.remaining);
    let held = total(&fixture);
    assert_eq!(held.recalculating, Some(true));
    assert_eq!(held.rows, before.rows);
    assert_eq!(held.pools, before.pools);
    // A new writer and cold caches must see the same results as the original reader.
    drop(fixture.store);
    fixture.store = tokencup_store::Store::open(&db).unwrap();
    for (group, old) in groups.into_iter().zip(earlier) {
        let fresh = read(&fixture, time, group, None);
        assert_eq!(fresh.rows, old.rows);
        assert_eq!(fresh.recalculating, Some(true));
    }
    assert_eq!(weights(&fixture.store).unwrap(), models);
    let last = fixture.store.quota_rate_revision().unwrap();
    usage(
        &mut fixture,
        "during-replay",
        Harness::Codex,
        "gpt-main",
        now - HOUR,
        2.,
    );
    assert!(visibility(&fixture.ctx(now), &last).unwrap().1);
    let updated = total(&fixture);
    assert!(sum(&updated) > sum(&before));
    let start = Instant::now();
    for _ in 0..25 {
        assert_eq!(
            read(&fixture, time, QuotaShareGroup::Total, None).rows,
            updated.rows
        );
    }
    eprintln!(
        "quota replay: mean uncached read {:?}",
        start.elapsed() / 25
    );
    for _ in 0..32 {
        let step = advance(&fixture.ctx(now), 2).unwrap();
        if !step.remaining {
            assert!(step.changed);
            break;
        }
        assert!(!step.changed);
        assert!(std::sync::Arc::ptr_eq(&updated, &total(&fixture)));
        assert_eq!(weights(&fixture.store).unwrap(), models);
        let rev = fixture.store.quota_rate_revision().unwrap();
        let head = fixture.store.quota_rate_snapshot_head().unwrap();
        assert!(stored_fit_schedule(&fixture.ctx(now), &rev, head)
            .unwrap()
            .is_none());
    }
    let after = total(&fixture);
    assert_eq!(after.recalculating, None);
    assert_eq!(after.rows, updated.rows);
    assert!(fixture
        .store
        .kv_json("quota_rate:previous")
        .unwrap()
        .is_none());
    let steady = advance(&fixture.ctx(now), 2).unwrap();
    assert!(!steady.changed && !steady.remaining && steady.snapshots == 0);
}

#[test]
fn claude_repair_keeps_codex_fits_and_resumes_the_live_tail() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    subscription(&mut fixture, Harness::Claude, SECOND_ACCOUNT);
    train(&mut fixture, START, 12, false);
    let now = START + 4 * DAY;
    for i in 0..3 {
        let mut row = snapshot(
            Harness::Claude,
            SECOND_ACCOUNT,
            START + i * HOUR,
            vec![point(
                QuotaWindowKind::Weekly,
                None,
                10. + i as f64,
                START + WEEK,
            )],
        );
        row.plan = Some("pro".into());
        fixture.store.record_quota(row).unwrap();
    }
    drain(&fixture, now, 32);
    let view = |f: &Fixture| read(f, range(START, now), QuotaShareGroup::Total, None);
    let codex = |f: &Fixture| {
        view(f)
            .pools
            .into_iter()
            .find(|pool| pool.subscription_id.starts_with("codex:"))
            .unwrap()
    };
    let before = codex(&fixture);
    let real = "aaaaaaaabbbbbbbb";
    assert_eq!(
        fixture
            .store
            .rekey_claude_account(SECOND_ACCOUNT, real)
            .unwrap()
            .quotas,
        3
    );
    fixture.settings.subscriptions.pop();
    subscription(&mut fixture, Harness::Claude, real);
    let first = advance(&fixture.ctx(now), 1).unwrap();
    assert_eq!(first.snapshots, 1);
    assert_eq!(codex(&fixture), before);
    assert_eq!(view(&fixture).recalculating, None);
    weekly(&mut fixture, now - MINUTE, 65., START + WEEK);
    let mut total = first.snapshots;
    for _ in 0..16 {
        let progress = advance(&fixture.ctx(now), 1).unwrap();
        total += progress.snapshots;
        if !progress.remaining {
            break;
        }
    }
    assert_eq!(total, 4);
    assert_eq!(codex(&fixture).used_percent_now, Some(65.));
    assert_eq!(
        fixture
            .store
            .rekey_claude_account(SECOND_ACCOUNT, real)
            .unwrap()
            .quotas,
        0
    );
    let idle = advance(&fixture.ctx(now), 1).unwrap();
    assert_eq!(idle.snapshots, 0);
    assert!(!idle.remaining && !idle.changed);
}

#[test]
fn replay_keeps_existing_subscriptions_on_addition_but_drops_removed_accounts() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    train(&mut fixture, START, 12, false);
    let now = START + 4 * DAY;
    drain(&fixture, now, 32);
    let view = |f: &Fixture| read(f, range(START, now), QuotaShareGroup::Total, None);
    let before = view(&fixture);
    subscription(&mut fixture, Harness::Claude, SECOND_ACCOUNT);
    advance(&fixture.ctx(now), 1).unwrap();
    assert_eq!(view(&fixture).rows, before.rows);
    assert_eq!(view(&fixture).recalculating, Some(true));
    fixture.settings.subscriptions.pop();
    advance(&fixture.ctx(now), 1).unwrap();
    assert_eq!(view(&fixture).rows, before.rows);
    assert_eq!(view(&fixture).recalculating, Some(true));
    fixture.settings.subscriptions.remove(0);
    advance(&fixture.ctx(now), 1).unwrap();
    assert!(view(&fixture).pools.is_empty());
    assert!(weights(&fixture.store).unwrap().is_empty());
    assert_eq!(view(&fixture).recalculating, None);
}

#[test]
fn continuous_snapshots_cannot_starve_publication_and_rekeys_discard_the_old_fit() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    train(&mut fixture, START, 12, false);
    let now = START + 4 * DAY;
    drain(&fixture, now, 32);
    let view = |f: &Fixture| read(f, range(START, now), QuotaShareGroup::Total, None);
    restore_v2_cursor(&mut fixture);
    assert!(advance(&fixture.ctx(now), 32).unwrap().remaining);
    assert_eq!(view(&fixture).recalculating, Some(true));
    weekly(&mut fixture, now - MINUTE, 65., START + WEEK);
    let live = advance(&fixture.ctx(now), 1).unwrap();
    assert!(live.fitted && live.changed && !live.remaining);
    let after = view(&fixture);
    assert_eq!(after.recalculating, None);
    assert_eq!(after.pools[0].used_percent_now, Some(65.));

    agy_weekly(&mut fixture, "default", now, 2., START + WEEK);
    restore_v2_cursor(&mut fixture);
    advance(&fixture.ctx(now), 1).unwrap();
    assert_eq!(view(&fixture).recalculating, Some(true));
    assert_eq!(
        fixture
            .store
            .rekey_legacy_antigravity_quota(SECOND_ACCOUNT)
            .unwrap(),
        1
    );
    assert_eq!(view(&fixture).recalculating, None);
    advance(&fixture.ctx(now), 1).unwrap();
    assert!(fixture
        .store
        .kv_json("quota_rate:previous")
        .unwrap()
        .is_none());
}

#[test]
fn noisy_integer_rises_recover_rates_and_weights() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    train(&mut fixture, START, 12, false);
    let now = START + 3 * DAY + 1;
    drain(&fixture, now, 5);
    let shares = read(&fixture, range(START, now), QuotaShareGroup::Total, None);
    let rate = &shares.pools[0].rate;
    assert_eq!(rate.status, QuotaRateStatus::Ready);
    assert!((rate.percent_per_usd.unwrap() - 1.0).abs() < 0.12);
    assert!(rate.uncertainty.unwrap() < 0.20);
    let models = weights(&fixture.store).unwrap();
    assert!(models
        .iter()
        .any(|m| m.reference && m.model == "gpt-main" && m.weight == 1.0));
    assert!(models
        .iter()
        .any(|m| m.model == "gpt-secondary" && (m.weight - 1.5).abs() < 0.2));
    assert!((sum(&shares) - 60.3).abs() < 2.0);
}

#[test]
fn first_standard_interval_uses_the_existing_weight_even_before_refit() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    train(&mut fixture, START, 12, false);
    let now = START + 3 * DAY + 1;
    drain(&fixture, now, 32);
    let old = weights(&fixture.store).unwrap();
    let secondary = old.iter().find(|row| row.model == "gpt-secondary").unwrap();
    assert!(secondary.weight > 1.3);
    let at = now + 6 * HOUR;
    usage(
        &mut fixture,
        "standard",
        Harness::Codex,
        "gpt-secondary [Standard]",
        at - MINUTE,
        4.0,
    );
    let scope = DeviceScope {
        model: Some("gpt-secondary".into()),
        ..Default::default()
    };
    let shares = read(
        &fixture,
        range(now, at),
        QuotaShareGroup::Model,
        Some(&scope),
    );
    assert_eq!(shares.rows.len(), 1);
    assert_eq!(shares.rows[0].key, "gpt-secondary");
    assert!((sum(&shares) - 6.).abs() < 0.6);
    weekly(&mut fixture, at, 66., START + WEEK);
    drain(&fixture, at + 1, 32);
    let updated = weights(&fixture.store).unwrap();
    assert_eq!(updated.len(), old.len());
    assert!(updated
        .iter()
        .any(|w| w.model == "gpt-secondary" && w.weight > 1.3));
}

#[test]
fn a_single_model_can_learn_separate_standard_and_fast_weights() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let reset = START + WEEK;
    weekly(&mut fixture, START, 0.0, reset);
    let mut used = 0.0;
    for i in 1..=12 {
        let at = START + i * 6 * HOUR;
        // Synthetic plan only. No specific ratio is built into the estimator.
        let (model, cost, rise) = if i % 2 == 0 {
            ("gpt-main [Fast]", 2.0, 4.0)
        } else {
            let key = match i {
                1 | 3 | 5 => "gpt-main",
                _ => "gpt-main [Standard]",
            };
            (key, 5.0, 5.0)
        };
        usage(
            &mut fixture,
            &format!("mode-{i}"),
            Harness::Codex,
            model,
            at - MINUTE,
            cost,
        );
        used += rise;
        weekly(&mut fixture, at, used, reset);
    }
    let now = START + 3 * DAY + 1;
    drain(&fixture, now, 64);
    let by_model = weights(&fixture.store).unwrap();
    assert_eq!(by_model.len(), 2);
    let weight = |id| by_model.iter().find(|m| m.model == id).unwrap().weight;
    assert!((weight("gpt-main [Fast]") / weight("gpt-main") - 2.0).abs() < 0.1);
    let shares = read(&fixture, range(START, now), QuotaShareGroup::Model, None);
    assert_eq!(shares.rows.len(), 2);
    assert!((sum(&shares) - used).abs() < 1.0);
}

#[test]
fn claude_fast_credits_do_not_train_or_consume_the_subscription_pool() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Claude, ACCOUNT);
    for i in 0..=12 {
        let at = START + i * 6 * HOUR;
        if i > 0 {
            for (suffix, cost) in [("Standard", 4.0), ("Fast", 36.0)] {
                usage(
                    &mut fixture,
                    &format!("{suffix}-{i}"),
                    Harness::Claude,
                    &format!("claude-opus-demo [{suffix}]"),
                    at - MINUTE,
                    cost,
                );
            }
        }
        let window = point(QuotaWindowKind::Weekly, None, i as f64 * 4.0, START + WEEK);
        let mut quota = snapshot(Harness::Claude, ACCOUNT, at, vec![window]);
        quota.plan = Some("pro".into());
        fixture.store.record_quota(quota).unwrap();
    }
    let now = START + 3 * DAY + 1;
    drain(&fixture, now, 64);
    let shares = read(&fixture, range(START, now), QuotaShareGroup::Model, None);
    assert_eq!(shares.rows.len(), 1);
    assert_eq!(shares.rows[0].key, "claude-opus-demo");
    assert!((shares.pools[0].rate.percent_per_usd.unwrap() - 1.0).abs() < 0.01);
    assert!((sum(&shares) - 48.0).abs() < 1.0);
    let overview = tokencup_insights::overview(&fixture.ctx(now), range(START, now)).unwrap();
    assert_eq!(overview.requests, 24);
    assert!((overview.cost_usd - 480.0).abs() < 0.01);
}

#[test]
fn new_model_widens_its_share_before_two_buckets_identify_its_weight() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let reset = START + WEEK;
    weekly(&mut fixture, START, 0.0, reset);
    for index in 1..=12 {
        let at = START + index * 6 * HOUR;
        usage(
            &mut fixture,
            &format!("base-{index}"),
            Harness::Codex,
            "gpt-main",
            at - MINUTE,
            4.0,
        );
        weekly(&mut fixture, at, index as f64 * 4.0, reset);
    }
    let start = START + 12 * 6 * HOUR;
    drain(&fixture, start + 1, 64);
    for index in 1..=2 {
        let at = start + index * 6 * HOUR;
        usage(
            &mut fixture,
            &format!("main-{index}"),
            Harness::Codex,
            "gpt-main",
            at - MINUTE,
            2.0,
        );
        usage(
            &mut fixture,
            &format!("new-{index}"),
            Harness::Codex,
            "gpt-new",
            at - MINUTE,
            4.0,
        );
        weekly(&mut fixture, at, 48.0 + index as f64 * 14.0, reset);
        drain(&fixture, at + 1, 64);
        let shares = read(&fixture, range(start, at + 1), QuotaShareGroup::Total, None);
        let pool = &shares.pools[0];
        assert_eq!(pool.rate.status, QuotaRateStatus::Ready);
        assert!((pool.rate.percent_per_usd.unwrap() - 1.0).abs() < 1e-6);
        let model = weights(&fixture.store)
            .unwrap()
            .into_iter()
            .find(|model| model.model == "gpt-new");
        if index == 1 {
            assert!(model.is_none());
            assert!(pool.rate.uncertainty.unwrap() >= 2.0 / 3.0);
        } else {
            assert!((model.unwrap().weight - 3.0).abs() < 1e-6);
            assert!(
                (pool.estimate_percent_now.unwrap() - pool.used_percent_now.unwrap()).abs() < 1e-6
            );
            assert!(pool.rate.uncertainty.unwrap() < 0.35);
        }
    }
}

#[test]
fn live_drift_widens_the_published_fit_before_its_cooldown_ends() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let reset = START + WEEK;
    weekly(&mut fixture, START, 0.0, reset);
    for index in 1..=12 {
        let at = START + index * 6 * HOUR;
        usage(
            &mut fixture,
            &format!("base-{index}"),
            Harness::Codex,
            "gpt-main",
            at - MINUTE,
            4.0,
        );
        weekly(&mut fixture, at, index as f64 * 4.0, reset);
    }
    let fit_at = START + 4 * DAY;
    drain(&fixture, fit_at, 64);
    let trained = read(&fixture, range(START, fit_at), QuotaShareGroup::Total, None);
    let prior = &trained.pools[0].rate;
    for index in 13..=15 {
        let at = START + index * 6 * HOUR;
        usage(
            &mut fixture,
            &format!("drift-{index}"),
            Harness::Codex,
            "gpt-main",
            at - MINUTE,
            4.0,
        );
        weekly(&mut fixture, at, 48.0 + (index - 12) as f64 * 8.0, reset);
    }
    let now = fit_at + 5 * MINUTE;
    drain(&fixture, now, 64);
    let shares = read(&fixture, range(START, now), QuotaShareGroup::Total, None);
    let adjusted = &shares.pools[0].rate;
    assert_eq!(adjusted.percent_per_usd, prior.percent_per_usd);
    assert!(adjusted.uncertainty.unwrap() > 0.9);
}

#[test]
fn web_burst_does_not_move_fit_and_retains_vendor_gap() {
    let make = |outlier| {
        let mut fixture = Fixture::new();
        subscription(&mut fixture, Harness::Codex, ACCOUNT);
        train(&mut fixture, START, 16, outlier);
        let now = START + 4 * DAY + 1;
        drain(&fixture, now, 48);
        read(&fixture, range(START, now), QuotaShareGroup::Total, None)
    };
    let normal = make(false);
    let burst = make(true);
    let pool = &burst.pools[0];
    assert!(
        (pool.rate.percent_per_usd.unwrap() - normal.pools[0].rate.percent_per_usd.unwrap()).abs()
            < 1e-6
    );
    assert!(
        (pool.used_percent_now.unwrap() - pool.estimate_percent_now.unwrap() - 20.0).abs() < 2.0
    );
}

#[test]
fn learning_days_and_plan_transitions() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    train(&mut fixture, START, 4, false);
    let now = START + DAY + 1;
    drain(&fixture, now, 8);
    let shares = read(&fixture, range(START, now), QuotaShareGroup::Total, None);
    assert_eq!(shares.pools[0].rate.status, QuotaRateStatus::Learning);
    assert_eq!(shares.pools[0].rate.need_days, Some(1));
    assert!(shares.rows.is_empty());

    train(&mut fixture, START, 12, false);
    let later = START + 3 * DAY + 1;
    drain(&fixture, later, 8);
    let ready = read(&fixture, range(START, later), QuotaShareGroup::Total, None);
    assert_eq!(ready.pools[0].rate.status, QuotaRateStatus::Ready);
    let reset = START + WEEK;
    weekly_plan(&mut fixture, later + MINUTE, 61.0, reset, "pro");
    usage(
        &mut fixture,
        "new-plan",
        Harness::Codex,
        "gpt-main",
        later + 2 * MINUTE,
        2.0,
    );
    weekly_plan(&mut fixture, later + 3 * MINUTE, 65.0, reset, "pro");
    let revision = fixture.store.quota_rate_revision().unwrap();
    drain(&fixture, later + 4 * MINUTE, 8);
    assert!(fixture.store.quota_rate_revision().unwrap().fit > revision.fit);
    let current = read(
        &fixture,
        range(later + MINUTE, later + HOUR),
        QuotaShareGroup::Total,
        None,
    );
    assert_eq!(current.pools[0].rate.status, QuotaRateStatus::Learning);
    assert_eq!(current.pools[0].rate.evidence_percent, 4.0);
    assert!(current.pools[0].rate.need_days.is_some());
    assert!(current.rows.is_empty());
    let old = read(&fixture, range(START, later), QuotaShareGroup::Total, None);
    assert!((sum(&old) - sum(&ready)).abs() < 1e-9);
}

fn switch(fixture: &mut Fixture, account: &str, at: i64) {
    fixture
        .store
        .record_account_login(Harness::Codex, Some(account), at)
        .unwrap();
}

fn pool_for<'a>(shares: &'a QuotaShares, subscription: &str) -> &'a tokencup_model::QuotaSharePool {
    shares
        .pools
        .iter()
        .find(|pool| pool.subscription_id == subscription)
        .unwrap()
}

fn account_total(shares: &QuotaShares, subscription: &str) -> f64 {
    let pool = pool_for(shares, subscription);
    shares
        .rows
        .iter()
        .flat_map(|row| &row.shares)
        .filter(|share| share.pool_id == pool.id)
        .map(|share| share.percent)
        .sum()
}

#[test]
fn accounts_share_the_published_fit_and_invalidate_together() {
    let mut fixture = Fixture::new();
    let first = subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let second = subscription(&mut fixture, Harness::Codex, SECOND_ACCOUNT);
    let second_at = START + 3 * DAY + MINUTE;
    let reset = START + WEEK;
    switch(&mut fixture, ACCOUNT, START);
    train(&mut fixture, START, 12, false);
    drain(&fixture, second_at, 5);
    let first_fit = fixture.store.quota_rate_revision().unwrap().fit;

    switch(&mut fixture, SECOND_ACCOUNT, second_at);
    account_week(
        &mut fixture,
        SECOND_ACCOUNT,
        second_at,
        0.0,
        reset,
        Some("PLUS"),
    );
    usage(
        &mut fixture,
        "second-sample",
        Harness::Codex,
        "gpt-main",
        second_at + MINUTE,
        5.0,
    );
    let now = second_at + 3 * MINUTE;
    drain(&fixture, now, 5);
    let cache = Cache::default();
    let query = |now| {
        cache
            .read(
                &fixture.ctx(now),
                range(START, reset - DAY),
                QuotaShareGroup::Total,
                None,
                None,
            )
            .unwrap()
    };
    let initial = query(now);
    let a = &pool_for(&initial, &first).rate;
    let b = &pool_for(&initial, &second).rate;
    assert_eq!(b.status, QuotaRateStatus::Ready);
    assert_eq!(a.percent_per_usd, b.percent_per_usd);
    assert_eq!(a.uncertainty, b.uncertainty);
    assert_eq!(a.evidence_days, b.evidence_days);
    assert_eq!(a.evidence_percent, b.evidence_percent);
    assert_ne!(a.tracked_from_ms, b.tracked_from_ms);
    assert!(account_total(&initial, &first) > 50.0);
    assert!((account_total(&initial, &second) - 5.0 * b.percent_per_usd.unwrap()).abs() < 1e-9);

    account_week(
        &mut fixture,
        SECOND_ACCOUNT,
        second_at + 2 * MINUTE,
        5.0,
        reset,
        Some("plus"),
    );
    drain(&fixture, now, 5);
    assert_eq!(fixture.store.quota_rate_revision().unwrap().fit, first_fit);
    assert_eq!(
        advance(&fixture.ctx(now), 5).unwrap().next_fit_ms,
        Some(second_at + HOUR)
    );
    let before = cache
        .read(
            &fixture.ctx(now),
            range(START, reset - DAY),
            QuotaShareGroup::Total,
            None,
            None,
        )
        .unwrap();
    let progress = advance(&fixture.ctx(second_at + HOUR), 5).unwrap();
    assert!(progress.fitted && progress.changed);
    let after = cache
        .read(
            &fixture.ctx(second_at + HOUR),
            range(START, reset - DAY),
            QuotaShareGroup::Total,
            None,
            None,
        )
        .unwrap();
    assert!(!std::sync::Arc::ptr_eq(&before, &after));
    for id in [&first, &second] {
        assert_eq!(
            pool_for(&after, id).rate.evidence_percent,
            a.evidence_percent + 5.0
        );
    }
}

#[test]
fn different_plans_stay_separate_and_unknown_accounts_share_until_identified() {
    for (primary_plan, secondary_plan) in [(Some("plus"), Some("pro")), (None, Some("unknown"))] {
        let mut fixture = Fixture::new();
        let first = subscription(&mut fixture, Harness::Codex, ACCOUNT);
        let second = subscription(&mut fixture, Harness::Codex, SECOND_ACCOUNT);
        let reset = START + WEEK;
        switch(&mut fixture, ACCOUNT, START);
        account_week(&mut fixture, ACCOUNT, START, 0.0, reset, primary_plan);
        for index in 1..=12 {
            let at = START + index * 6 * HOUR;
            usage(
                &mut fixture,
                &format!("first-{index}"),
                Harness::Codex,
                "gpt-main",
                at - HOUR,
                5.0,
            );
            account_week(
                &mut fixture,
                ACCOUNT,
                at,
                5.0 * index as f64,
                reset,
                primary_plan,
            );
        }
        let change = START + 3 * DAY + MINUTE;
        switch(&mut fixture, SECOND_ACCOUNT, change);
        account_week(
            &mut fixture,
            SECOND_ACCOUNT,
            change,
            0.0,
            reset,
            secondary_plan,
        );
        usage(
            &mut fixture,
            "second-sample",
            Harness::Codex,
            "gpt-main",
            change + MINUTE,
            5.0,
        );
        account_week(
            &mut fixture,
            SECOND_ACCOUNT,
            change + 2 * MINUTE,
            3.0,
            reset,
            secondary_plan,
        );
        let now = change + 3 * MINUTE;
        drain(&fixture, now, 5);
        let shares = read(&fixture, range(START, now), QuotaShareGroup::Total, None);
        assert_eq!(
            pool_for(&shares, &first).rate.status,
            QuotaRateStatus::Ready
        );
        let second_rate = &pool_for(&shares, &second).rate;
        if primary_plan.is_some() {
            assert_eq!(second_rate.status, QuotaRateStatus::Learning);
            assert_eq!(second_rate.evidence_percent, 3.0);
            assert_eq!(account_total(&shares, &second), 0.0);
        } else {
            assert_eq!(second_rate.status, QuotaRateStatus::Ready);
            assert_eq!(second_rate.evidence_percent, 63.0);
            assert_eq!(
                second_rate.percent_per_usd,
                pool_for(&shares, &first).rate.percent_per_usd
            );
            assert!(account_total(&shares, &second) > 0.0);

            // Relabeling a snapshot moves its earlier evidence even without a rise.
            account_week(&mut fixture, ACCOUNT, now, 60.0, reset, Some("plus"));
            drain(&fixture, now, 5);
            let moved = read(&fixture, range(START, now), QuotaShareGroup::Total, None);
            assert_eq!(pool_for(&moved, &first).rate.evidence_percent, 60.0);
            assert_eq!(pool_for(&moved, &second).rate.evidence_percent, 3.0);
            assert_eq!(
                pool_for(&moved, &second).rate.status,
                QuotaRateStatus::Learning
            );

            account_week(&mut fixture, SECOND_ACCOUNT, now, 3.0, reset, Some("plus"));
            drain(&fixture, now + HOUR, 5);
            let joined = read(
                &fixture,
                range(START, now + HOUR),
                QuotaShareGroup::Total,
                None,
            );
            let second_rate = &pool_for(&joined, &second).rate;
            assert_eq!(second_rate.status, QuotaRateStatus::Ready);
            assert_eq!(second_rate.evidence_percent, 63.0);
            assert_eq!(
                second_rate.percent_per_usd,
                pool_for(&joined, &first).rate.percent_per_usd
            );
        }
    }
}

#[test]
fn self_sufficient_unknown_account_splits_and_keeps_its_own_fit() {
    let mut fixture = Fixture::new();
    let first = subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let second = subscription(&mut fixture, Harness::Codex, SECOND_ACCOUNT);
    let reset = START + WEEK;
    switch(&mut fixture, ACCOUNT, START);
    account_week(&mut fixture, ACCOUNT, START, 0.0, reset, None);
    for index in 1..=12 {
        let at = START + index * 6 * HOUR;
        usage(
            &mut fixture,
            &format!("primary-{index}"),
            Harness::Codex,
            "gpt-main",
            at - HOUR,
            5.0,
        );
        account_week(&mut fixture, ACCOUNT, at, 5.0 * index as f64, reset, None);
    }
    let change = START + 3 * DAY + MINUTE;
    switch(&mut fixture, SECOND_ACCOUNT, change);
    account_week(&mut fixture, SECOND_ACCOUNT, change, 0.0, reset, None);
    for index in 1..=5 {
        let at = change + (index - 1) * 18 * HOUR + 6 * HOUR;
        usage(
            &mut fixture,
            &format!("secondary-{index}"),
            Harness::Codex,
            "gpt-main",
            at - HOUR,
            0.5,
        );
        account_week(
            &mut fixture,
            SECOND_ACCOUNT,
            at,
            5.0 * index as f64,
            reset,
            None,
        );
        if index >= 4 {
            drain(&fixture, at, 8);
            let shares = read(&fixture, range(START, at), QuotaShareGroup::Total, None);
            let a = &pool_for(&shares, &first).rate;
            let b = &pool_for(&shares, &second).rate;
            assert_eq!(a.status, QuotaRateStatus::Ready);
            assert_eq!(b.status, QuotaRateStatus::Ready);
            assert_eq!(a.evidence_percent, 60.0);
            assert_eq!(b.evidence_percent, 5.0 * index as f64);
            assert!((a.percent_per_usd.unwrap() - 1.0).abs() < 1e-6);
            assert!((b.percent_per_usd.unwrap() - 10.0).abs() < 1e-6);
        }
    }
}

fn sparse_account_keeps_shared_fit_and_wider_uncertainty(plan: Option<&str>) {
    let mut fixture = Fixture::new();
    let first = subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let second = subscription(&mut fixture, Harness::Codex, SECOND_ACCOUNT);
    let reset = START + WEEK;
    switch(&mut fixture, ACCOUNT, START);
    train_on_plan(&mut fixture, START, 16, false, plan);
    let change = START + 4 * DAY + MINUTE;
    switch(&mut fixture, SECOND_ACCOUNT, change);
    account_week(&mut fixture, SECOND_ACCOUNT, change, 0.0, reset, plan);
    usage(
        &mut fixture,
        "second-sample",
        Harness::Codex,
        "gpt-main",
        change + MINUTE,
        5.0,
    );
    account_week(
        &mut fixture,
        SECOND_ACCOUNT,
        change + 2 * MINUTE,
        18.0,
        reset,
        plan,
    );
    let now = change + 3 * MINUTE;
    drain(&fixture, now, 8);
    let shares = read(&fixture, range(START, now), QuotaShareGroup::Total, None);
    let a = &pool_for(&shares, &first).rate;
    let b = &pool_for(&shares, &second).rate;
    assert_eq!(a.status, QuotaRateStatus::Ready);
    assert_eq!(b.status, QuotaRateStatus::Ready);
    assert_eq!(a.percent_per_usd, b.percent_per_usd);
    assert_eq!(a.evidence_percent, b.evidence_percent);
    assert!(b.uncertainty.unwrap() > 2.0 * a.uncertainty.unwrap());
    assert!((account_total(&shares, &second) - 5.0 * b.percent_per_usd.unwrap()).abs() < 1e-9);
}

#[test]
fn sparse_accounts_remain_in_shared_known_and_unknown_fits() {
    for plan in [None, Some("plus")] {
        sparse_account_keeps_shared_fit_and_wider_uncertainty(plan);
    }
}

fn assert_independent_closed_window_bounds(plan: Option<&str>) {
    let mut fixture = Fixture::new();
    let first = subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let second = subscription(&mut fixture, Harness::Codex, SECOND_ACCOUNT);
    let reset = START + WEEK;
    switch(&mut fixture, ACCOUNT, START);
    train_on_plan(&mut fixture, START, 12, false, plan);
    let change = START + 3 * DAY + MINUTE;
    switch(&mut fixture, SECOND_ACCOUNT, change);
    account_week(&mut fixture, SECOND_ACCOUNT, change, 0.0, reset, plan);
    usage(
        &mut fixture,
        "second-sample",
        Harness::Codex,
        "gpt-main",
        change + MINUTE,
        5.0,
    );
    account_week(
        &mut fixture,
        SECOND_ACCOUNT,
        change + 2 * MINUTE,
        5.0,
        reset,
        plan,
    );
    usage(
        &mut fixture,
        "unobserved-tail",
        Harness::Codex,
        "gpt-main",
        reset - MINUTE,
        80.0,
    );
    drain(&fixture, reset - 1, 8);
    let open = read(
        &fixture,
        range(START, reset - 1),
        QuotaShareGroup::Total,
        None,
    );
    assert!(account_total(&open, &first) > 50.0);
    assert!(account_total(&open, &second) > 80.0);
    let closed = read(
        &fixture,
        range(START, reset),
        QuotaShareGroup::Session,
        None,
    );
    assert!((account_total(&closed, &first) - account_total(&open, &first)).abs() < 1e-9);
    assert_eq!(account_total(&closed, &second), 0.0);
    // Both accounts move into the next week. The previously closed week
    // must remain bounded even before replay reaches its reset.
    for key in [ACCOUNT, SECOND_ACCOUNT] {
        account_week(&mut fixture, key, reset + MINUTE, 0., reset + WEEK, plan);
    }
    let now = reset + HOUR;
    drain(&fixture, now, 8);
    let weekly_view = |f: &Fixture| read(f, range(START, now), QuotaShareGroup::Session, None);
    let before = weekly_view(&fixture);
    assert_eq!(account_total(&before, &second), 0.);
    restore_v2_cursor(&mut fixture);
    advance(&fixture.ctx(now), 1).unwrap();
    let during = weekly_view(&fixture);
    assert_eq!(during.recalculating, Some(true));
    assert_eq!(during.rows, before.rows);
}

#[test]
fn closed_window_guardrail_is_independent_for_accounts_on_one_plan() {
    for plan in [None, Some("plus")] {
        assert_independent_closed_window_bounds(plan);
    }
}

#[test]
fn empty_and_weak_evidence_stay_learning() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    weekly(&mut fixture, START, 0.0, START + WEEK);
    weekly(&mut fixture, START + DAY, 25.0, START + WEEK);
    let now = START + DAY + 1;
    drain(&fixture, now, 8);
    let share = read(&fixture, range(START, now), QuotaShareGroup::Total, None);
    assert_eq!(share.pools[0].rate.status, QuotaRateStatus::Learning);
    assert_eq!(share.pools[0].rate.evidence_percent, 25.0);
    assert_eq!(share.pools[0].rate.need_days, None);
    assert!(share.rows.is_empty());
}

#[test]
fn historical_extrapolation_session_linearity_and_usage_revision() {
    let mut fixture = Fixture::new();
    let subscription = subscription(&mut fixture, Harness::Codex, ACCOUNT);
    train(&mut fixture, START, 12, false);
    usage(
        &mut fixture,
        "historic",
        Harness::Codex,
        "gpt-main",
        START - 15 * DAY,
        2.0,
    );
    let now = START + 3 * DAY + 1;
    drain(&fixture, now, 8);
    let seven = range(now - 7 * DAY, now);
    let thirty = range(now - 30 * DAY, now);
    let scope = DeviceScope {
        subscription: Some(subscription),
        ..DeviceScope::default()
    };
    let a = read(&fixture, seven, QuotaShareGroup::Total, Some(&scope));
    let b = read(&fixture, thirty, QuotaShareGroup::Total, Some(&scope));
    assert!(sum(&b) > sum(&a));
    assert!(!a.rows[0].shares[0].extrapolated);
    assert!(b.rows[0].shares[0].extrapolated);
    for group in [
        QuotaShareGroup::Session,
        QuotaShareGroup::Model,
        QuotaShareGroup::Project,
        QuotaShareGroup::Harness,
        QuotaShareGroup::Day,
        QuotaShareGroup::Hour,
    ] {
        assert!((sum(&b) - sum(&read(&fixture, thirty, group, Some(&scope)))).abs() < 1e-9);
    }
    let cache = Cache::default();
    let original = cache
        .read(
            &fixture.ctx(now),
            thirty,
            QuotaShareGroup::Session,
            None,
            None,
        )
        .unwrap();
    let started = Instant::now();
    let hit = cache
        .read(
            &fixture.ctx(now),
            thirty,
            QuotaShareGroup::Session,
            None,
            None,
        )
        .unwrap();
    assert!(std::sync::Arc::ptr_eq(&original, &hit));
    assert!(started.elapsed().as_micros() < 1_000);

    let revision = fixture.store.quota_rate_revision().unwrap();
    usage(
        &mut fixture,
        "unrelated",
        Harness::Claude,
        "claude-sonnet",
        START,
        2.0,
    );
    let (revision, visible) = visibility(&fixture.ctx(now), &revision).unwrap();
    assert!(!visible);
    usage(
        &mut fixture,
        "late",
        Harness::Codex,
        "gpt-main",
        START + 1,
        2.0,
    );
    assert!(visibility(&fixture.ctx(now), &revision).unwrap().1);
    let updated = cache
        .read(
            &fixture.ctx(now),
            thirty,
            QuotaShareGroup::Session,
            None,
            None,
        )
        .unwrap();
    assert!(sum(&updated) > sum(&original));
}

#[test]
fn peer_costs_partition_by_device_and_sessions() {
    let mut first = Fixture::new();
    let mut second = Fixture::new();
    for fixture in [&mut first, &mut second] {
        subscription(fixture, Harness::Codex, ACCOUNT);
        fixture
            .store
            .record_account_login(Harness::Codex, Some(ACCOUNT), START - 16 * DAY)
            .unwrap();
    }
    train(&mut first, START, 12, false);
    usage(
        &mut second,
        "peer-only",
        Harness::Codex,
        "gpt-main",
        START + 3 * DAY + HOUR / 2,
        3.0,
    );
    usage(
        &mut second,
        "older-peer",
        Harness::Codex,
        "gpt-main",
        START - 15 * DAY,
        7.0,
    );
    let now = START + 3 * DAY + HOUR;
    let second_id = second.store.local_device_id().unwrap();
    let data = build_delta(
        &second.store,
        0,
        BuildOptions {
            now_ms: now,
            ..Default::default()
        },
    )
    .unwrap();
    apply_delta(&mut first.store, &second_id, &data).unwrap();
    drain(&first, now, 16);
    let local = DeviceScope {
        devices: vec![first.store.local_device_id().unwrap()],
        ..Default::default()
    };
    let peer = DeviceScope {
        devices: vec![second_id],
        ..Default::default()
    };
    let time = range(START - 20 * DAY, now);
    let a = read(&first, time, QuotaShareGroup::Total, Some(&local));
    let b = read(&first, time, QuotaShareGroup::Total, Some(&peer));
    let all = read(&first, time, QuotaShareGroup::Session, None);
    assert!((sum(&b) - b.pools[0].rate.percent_per_usd.unwrap() * 10.0).abs() < 1e-9);
    assert!(b.rows[0].shares[0].extrapolated);
    assert!((sum(&all) - sum(&a) - sum(&b)).abs() < 1e-9);
}

#[test]
fn quota_shares_require_an_explicit_matching_peer_account() {
    let mut local = Fixture::new();
    let mut peer = Fixture::new();
    subscription(&mut local, Harness::Codex, ACCOUNT);
    train(&mut local, START, 12, false);
    let now = START + 4 * DAY;
    let other = "fedcba9876543210";
    for (slot, key, cost) in [
        (1, None, 100.0),
        (2, Some("default"), 100.0),
        (3, Some(other), 100.0),
        (4, Some(ACCOUNT), 4.0),
    ] {
        let at = START - (5 - slot) * DAY;
        peer.store
            .record_account_login(Harness::Codex, key, at)
            .unwrap();
        usage(
            &mut peer,
            &format!("older-{slot}"),
            Harness::Codex,
            "gpt-main",
            at + MINUTE,
            cost,
        );
    }
    weekly(&mut peer, START + DAY, 0.0, START + WEEK);
    let id = peer.store.local_device_id().unwrap();
    let delta = build_delta(
        &peer.store,
        0,
        BuildOptions {
            now_ms: now,
            ..Default::default()
        },
    )
    .unwrap();
    apply_delta(&mut local.store, &id, &delta).unwrap();
    drain(&local, now, 48);
    let scope = DeviceScope {
        devices: vec![id],
        ..Default::default()
    };
    let shares = read(
        &local,
        range(START - WEEK, now),
        QuotaShareGroup::Total,
        Some(&scope),
    );
    let rate = shares.pools[0].rate.percent_per_usd.unwrap();
    assert!((sum(&shares) - 4.0 * rate).abs() < 1e-9);
    assert!(shares.rows[0].shares[0].extrapolated);
}

#[test]
fn daily_allocations_deduplicate_without_a_session_summary() {
    let mut local = Fixture::new();
    let mut peer = Fixture::new();
    subscription(&mut local, Harness::Codex, ACCOUNT);
    train(&mut local, START, 12, false);
    let at = START - WEEK;
    peer.store
        .record_account_login(Harness::Codex, Some(ACCOUNT), at - HOUR)
        .unwrap();
    for fixture in [&mut local, &mut peer] {
        usage(fixture, "shared-old", Harness::Codex, "gpt-main", at, 8.0);
    }
    usage(&mut peer, "peer-old", Harness::Codex, "gpt-main", at, 3.0);
    let now = START + 4 * DAY;
    let data = build_delta(
        &peer.store,
        0,
        BuildOptions {
            now_ms: now,
            ..Default::default()
        },
    )
    .unwrap();
    let decoded = zstd::decode_all(data.as_slice()).unwrap();
    let mut delta: Delta = serde_json::from_slice(&decoded).unwrap();
    let id = delta.device.id.clone();
    delta
        .changes
        .retain(|change| !matches!(change.row, Some(SummaryRow::Session(_))));
    local.store.store_peer_delta(delta, "2025-01-01").unwrap();
    drain(&local, now, 48);

    let scope = DeviceScope {
        devices: vec![id],
        ..Default::default()
    };
    let time = range(at - DAY, START);
    let shares = Cache::default()
        .read(
            &local.ctx(now),
            time,
            QuotaShareGroup::Total,
            None,
            Some(&scope),
        )
        .unwrap();
    let rate = shares.pools[0].rate.percent_per_usd.unwrap();
    assert!((sum(&shares) - 3.0 * rate).abs() < 1e-9);
    let all = Cache::default()
        .read(&local.ctx(now), time, QuotaShareGroup::Total, None, None)
        .unwrap();
    assert!((sum(&all) - 11.0 * rate).abs() < 1e-9);
}

#[test]
fn closed_window_guardrail_uses_all_devices_even_for_a_local_slice() {
    let mut local = Fixture::new();
    let mut peer = Fixture::new();
    subscription(&mut local, Harness::Codex, ACCOUNT);
    train(&mut local, START, 12, false);
    let reset = START + WEEK;
    let now = reset + DAY;
    let range_of_window = range(START, reset);
    weekly(&mut local, reset - 2 * HOUR, 30.0, reset);
    drain(&local, now, 48);
    let cache = Cache::default();
    let local_scope = DeviceScope {
        devices: vec![local.store.local_device_id().unwrap()],
        ..Default::default()
    };
    let slice = range(START, START + HOUR * 12);
    let cached_read = |fixture: &Fixture, now, time, scope| {
        cache
            .read(
                &fixture.ctx(now),
                time,
                QuotaShareGroup::Session,
                None,
                scope,
            )
            .unwrap()
    };
    // The vendor's revised reading leaves the earlier high water in force.
    assert!(sum(&cached_read(&local, now, range_of_window, None)) > 50.0);

    peer.store
        .record_account_login(Harness::Codex, Some(ACCOUNT), reset - DAY)
        .unwrap();
    usage(
        &mut peer,
        "peer-tail",
        Harness::Codex,
        "gpt-main",
        reset - HOUR,
        75.0,
    );
    let id = peer.store.local_device_id().unwrap();
    let data = build_delta(
        &peer.store,
        0,
        BuildOptions {
            now_ms: now,
            ..Default::default()
        },
    )
    .unwrap();
    apply_delta(&mut local.store, &id, &data).unwrap();
    assert!(sum(&cached_read(&local, reset - 1, slice, Some(&local_scope))) > 0.0);
    assert!(cached_read(&local, now, slice, Some(&local_scope))
        .rows
        .is_empty());
    assert!(cached_read(&local, now, range_of_window, None)
        .rows
        .is_empty());

    weekly(&mut local, reset + MINUTE / 2, 10.0, reset);
    drain(&local, now, 48);
    assert!(cached_read(&local, now, slice, None).rows.is_empty());

    weekly(&mut local, reset + MINUTE, 0.0, reset + WEEK);
    usage(
        &mut local,
        "next-window",
        Harness::Codex,
        "gpt-main",
        now - HOUR,
        4.0,
    );
    drain(&local, now, 48);
    assert!(cache
        .read(&local.ctx(now), slice, QuotaShareGroup::Day, None, None)
        .unwrap()
        .rows
        .is_empty());
    let following = read(&local, range(reset, now), QuotaShareGroup::Total, None);
    let both = read(&local, range(START, now), QuotaShareGroup::Total, None);
    assert!(sum(&following) > 0.0);
    assert!((sum(&both) - sum(&following)).abs() < 1e-9);
}

#[test]
fn stale_and_same_window_antigravity_revisions_are_not_rises() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Antigravity, ACCOUNT);
    let later = START + HOUR;
    let stale = START + WEEK;
    let reset = stale + DAY;
    agy_weekly(&mut fixture, ACCOUNT, START, 5.0, reset);
    agy_weekly(&mut fixture, ACCOUNT, START + MINUTE, 4.0, reset);
    agy_weekly(&mut fixture, ACCOUNT, START + 2 * MINUTE, 7.0, reset);
    agy_weekly(&mut fixture, ACCOUNT, START + 3 * MINUTE, 21.0, stale);
    agy_weekly(&mut fixture, ACCOUNT, START + 4 * MINUTE, 8.0, reset);
    drain(&fixture, later, 2);
    let share = read(&fixture, range(START, later), QuotaShareGroup::Total, None);
    assert_eq!(share.pools[0].rate.evidence_percent, 3.0);
    assert_eq!(share.pools[0].used_percent_now, Some(8.0));
}

#[test]
fn all_quota_pools_distinguish_corrections_rebounds_and_real_resets() {
    let mut fixture = Fixture::new();
    let harnesses: Vec<_> = Harness::ALL
        .into_iter()
        .filter(|h| *h != Harness::Unknown)
        .collect();
    for &h in &harnesses {
        subscription(&mut fixture, h, ACCOUNT);
    }
    let end = START + WEEK;
    let next = end + DAY;
    let samples = [
        (START, 75.0, Some(end)),
        (START + MINUTE, 74.5, Some(end + 1000)),
        (START + 2 * MINUTE, 75.0, Some(end)),
        (START + 3 * MINUTE, 74.0, None),
        (START + 4 * MINUTE, 76.0, Some(end)),
        (START + 5 * MINUTE, 0.0, None),
        (START + 6 * MINUTE, 76.0, Some(end)),
        (START + 7 * MINUTE, 0.0, None),
        (START + 8 * MINUTE, 76.0, Some(end + 3 * MINUTE)),
        (START + DAY, 0.0, Some(next)),
        (START + DAY + HOUR, 4.0, Some(next)),
        (next, 0.0, None),
        (next + MINUTE, 2.0, Some(next + WEEK)),
        (next + 2 * MINUTE, 90.0, Some(next)),
        (next + 3 * MINUTE, 3.0, Some(next + WEEK)),
    ];
    for (at, used, reset) in samples {
        for &h in &harnesses {
            let scope = (h == Harness::Antigravity).then_some("Gemini");
            let mut w = point(QuotaWindowKind::Weekly, scope, used, 0);
            w.resets_at_ms = reset;
            fixture
                .store
                .record_quota(snapshot(h, ACCOUNT, at, vec![w]))
                .unwrap();
        }
    }
    let now = next + HOUR;
    drain(&fixture, now, 23);
    let shares = read(&fixture, range(START, now), QuotaShareGroup::Total, None);
    for h in harnesses {
        let pool = shares
            .pools
            .iter()
            .find(|p| p.harness == h)
            .unwrap_or_else(|| panic!("missing {h:?}"));
        let rises = fixture.store.quota_rate_rises(&pool.id, "", START).unwrap();
        assert_eq!(
            rises.iter().map(|r| r.percent).collect::<Vec<_>>(),
            [1.0, 4.0, 2.0, 1.0],
            "{h:?}"
        );
        assert_eq!(pool.used_percent_now, Some(3.0));
    }
}

#[test]
fn undated_five_hour_corrections_do_not_inflate_usage() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Claude, ACCOUNT);
    for (index, used) in [60.0, 59.5, 60.0, 0.0, 0.0, 60.0, 61.0, 0.0, 2.0]
        .into_iter()
        .enumerate()
    {
        let mut w = point(QuotaWindowKind::FiveHour, None, used, 0);
        w.window_minutes = Some(300);
        w.resets_at_ms = None;
        fixture
            .store
            .record_quota(snapshot(
                Harness::Claude,
                ACCOUNT,
                START + index as i64 * MINUTE,
                vec![w],
            ))
            .unwrap();
    }
    let now = START + HOUR;
    drain(&fixture, now, 1);
    let shares = Cache::default()
        .read(
            &fixture.ctx(now),
            range(START, now),
            QuotaShareGroup::Total,
            Some(QuotaWindowKind::FiveHour),
            None,
        )
        .unwrap();
    let rises = fixture
        .store
        .quota_rate_rises(&shares.pools[0].id, "", START)
        .unwrap();
    assert_eq!(
        rises.iter().map(|r| r.percent).collect::<Vec<_>>(),
        [1.0, 2.0]
    );
}

fn undated_zero(fixture: &mut Fixture, at: i64) {
    undated_week(fixture, at, 0.0);
}

fn undated_week(fixture: &mut Fixture, at: i64, used: f64) {
    let mut window = point(QuotaWindowKind::Weekly, None, used, 0);
    window.resets_at_ms = None;
    let mut quota = snapshot(Harness::Codex, ACCOUNT, at, vec![window]);
    quota.plan = Some("plus".into());
    fixture.store.record_quota(quota).unwrap();
}

#[test]
fn codex_weekly_reset_does_not_charge_a_returning_window_twice() {
    for early in [true, false] {
        let mut fixture = Fixture::new();
        subscription(&mut fixture, Harness::Codex, ACCOUNT);
        train(&mut fixture, START, 12, false);
        let deadline = START + WEEK;
        let at = if early { START + 4 * DAY } else { deadline };
        drain(&fixture, at - MINUTE, 48);
        let before = read(&fixture, range(START, at), QuotaShareGroup::Total, None);
        let pool = &before.pools[0];
        assert_eq!(pool.rate.status, QuotaRateStatus::Ready);
        let used = pool.used_percent_now.unwrap();
        undated_zero(&mut fixture, at);
        if early {
            undated_zero(&mut fixture, at + MINUTE);
            weekly(&mut fixture, at + 5 * MINUTE, used, deadline);
            undated_zero(&mut fixture, at + 6 * MINUTE);
        }
        usage(
            &mut fixture,
            "new-week",
            Harness::Codex,
            "gpt-main",
            at + HOUR,
            5.0,
        );
        weekly(&mut fixture, at + 2 * HOUR, 5.0, at + WEEK);
        let now = at + 10 * HOUR;
        // Each snapshot crosses a persisted cursor boundary.
        drain(&fixture, now, 1);
        let rises = fixture
            .store
            .quota_rate_rises(&pool.id, "plus", at)
            .unwrap();
        assert_eq!(rises.iter().map(|r| r.percent).collect::<Vec<_>>(), [5.0]);
        let after = read(&fixture, range(at, now), QuotaShareGroup::Total, None);
        assert_eq!(after.pools[0].rate.status, QuotaRateStatus::Ready);
        assert!(sum(&after) > 0.0);
    }
}

#[test]
fn codex_mixed_sources_and_repeated_early_resets_preserve_exact_rises() {
    for batch in [1, 48] {
        let mut fixture = Fixture::new();
        subscription(&mut fixture, Harness::Codex, ACCOUNT);
        weekly(&mut fixture, START, 72.0, START + WEEK);
        // A later fetch can still describe the previous week, even after
        // the old deadline. Neither its percentage nor its zero is current.
        for day in 1..=3 {
            let at = START + day * DAY;
            let end = at + WEEK;
            weekly(&mut fixture, at, 0.0, end);
            undated_zero(&mut fixture, at + MINUTE);
            weekly(&mut fixture, at + 2 * MINUTE, 4.0, end);
            weekly(&mut fixture, at + 3 * MINUTE, 3.0, end + 1000);
            weekly(&mut fixture, at + 4 * MINUTE, 92.0, end - DAY);
            weekly(&mut fixture, at + 5 * MINUTE, 6.0, end);
        }
        let end = START + 3 * DAY + WEEK;
        weekly(&mut fixture, end, 0.0, end + WEEK);
        weekly(&mut fixture, end + HOUR, 2.0, end + WEEK);
        weekly(&mut fixture, end + 2 * HOUR, 98.0, end);
        weekly(&mut fixture, end + 3 * HOUR, 0.0, end);
        weekly(&mut fixture, end + 4 * HOUR, 3.0, end + WEEK);
        let now = end + DAY;
        drain(&fixture, now, batch);
        let shares = read(&fixture, range(START, now), QuotaShareGroup::Total, None);
        let rises = fixture
            .store
            .quota_rate_rises(&shares.pools[0].id, "plus", START)
            .unwrap();
        assert_eq!(
            rises.iter().map(|r| r.percent).collect::<Vec<_>>(),
            [4.0, 2.0, 4.0, 2.0, 4.0, 2.0, 2.0, 1.0]
        );
    }
}

#[test]
fn codex_undated_rebound_waits_for_window_identity() {
    for same in [true, false] {
        let mut fixture = Fixture::new();
        subscription(&mut fixture, Harness::Codex, ACCOUNT);
        let end = START + WEEK;
        weekly(&mut fixture, START, 81.0, end);
        undated_zero(&mut fixture, START + HOUR);
        let mut stale = snapshot(
            Harness::Codex,
            ACCOUNT,
            START + HOUR + MINUTE,
            vec![point(QuotaWindowKind::Weekly, None, 99.0, end - DAY)],
        );
        stale.source = QuotaSource::SessionLog;
        stale.plan = Some("plus".into());
        fixture.store.record_quota(stale).unwrap();
        undated_week(&mut fixture, START + 2 * HOUR, 81.0);
        let now = START + 3 * HOUR;
        drain(&fixture, now, 1);
        let shares = read(&fixture, range(START, now), QuotaShareGroup::Total, None);
        let pool = &shares.pools[0];
        assert_eq!(pool.used_percent_now, Some(81.0));
        assert!(fixture
            .store
            .quota_rate_rises(&pool.id, "plus", START)
            .unwrap()
            .is_empty());
        if same {
            weekly(&mut fixture, now, 83.0, end + 1000);
        } else {
            weekly(&mut fixture, now, 2.0, end + HOUR);
        }
        drain(&fixture, now + DAY, 1);
        let rises = fixture
            .store
            .quota_rate_rises(&pool.id, "plus", START)
            .unwrap();
        assert_eq!(rises.len(), 1);
        assert_eq!(rises[0].percent, 2.0);
    }
}

#[test]
fn replay_removes_a_legacy_false_rise_and_preserves_real_growth() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let end = START + WEEK;
    weekly(&mut fixture, START, 80.0, end);
    undated_zero(&mut fixture, START + HOUR);
    weekly(&mut fixture, START + 2 * HOUR, 82.0, end);
    let now = START + DAY;
    drain(&fixture, now, 8);
    let shares = read(&fixture, range(START, now), QuotaShareGroup::Total, None);
    let id = &shares.pools[0].id;
    let mut cursor: serde_json::Value = fixture.store.kv_get("quota_rate:cursor").unwrap().unwrap();
    cursor["version"] = 3.into();
    fixture.store.kv_set("quota_rate:cursor", &cursor).unwrap();
    fixture
        .store
        .quota_rate_add_rise(
            id,
            "plus",
            99,
            tokencup_store::quota_share::Rise {
                from_ms: START + HOUR,
                through_ms: START + 2 * HOUR,
                window_ms: START + HOUR,
                percent: 82.0,
            },
        )
        .unwrap();
    drain(&fixture, now, 1);
    let rises = fixture.store.quota_rate_rises(id, "plus", START).unwrap();
    assert_eq!(rises.len(), 1);
    assert_eq!(rises[0].percent, 2.0);
    assert_eq!(rises[0].from_ms, START + 1);
}

#[test]
fn today_adds_multiple_weeks_but_current_estimate_only_uses_the_latest() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    train(&mut fixture, START, 12, false);
    let today = START + 4 * DAY;
    drain(&fixture, today, 48);
    for (i, amount) in [70.0, 50.0, 5.0].into_iter().enumerate() {
        let start = today + i as i64 * 3 * HOUR;
        weekly(&mut fixture, start, 0.0, start + WEEK);
        usage(
            &mut fixture,
            &format!("period-{i}"),
            Harness::Codex,
            "gpt-main",
            start + MINUTE,
            amount,
        );
        weekly(&mut fixture, start + HOUR, amount, start + WEEK);
    }
    let now = today + 8 * HOUR;
    drain(&fixture, now, 1);
    let view = read(&fixture, range(today, now), QuotaShareGroup::Total, None);
    let pool = &view.pools[0];
    assert_eq!(pool.rate.status, QuotaRateStatus::Ready);
    assert_eq!(pool.used_percent_now, Some(5.0));
    assert!(sum(&view) > 100.0);
    let current = pool.estimate_percent_now.unwrap();
    assert!((sum(&view) - 25.0 * current).abs() < 1e-6);
}

#[test]
fn banked_then_automatic_reset_without_a_zero_keeps_the_other_pool_intact() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let first = START + DAY;
    let second = first + 12 * MINUTE;
    let short_end = first + 3 * HOUR;
    for (at, weekly_used, weekly_end, short_used) in [
        (first - HOUR, 87.0, START + WEEK, 20.0),
        (first + MINUTE, 3.0, first + WEEK, 21.0),
        // Neither reset was sampled at zero. The second new week has
        // already used more than the last reading of the first one.
        (second + MINUTE, 5.0, second + WEEK, 23.0),
    ] {
        let mut short = point(QuotaWindowKind::FiveHour, None, short_used, short_end);
        short.window_minutes = Some(300);
        let week = point(QuotaWindowKind::Weekly, None, weekly_used, weekly_end);
        fixture
            .store
            .record_quota(snapshot(Harness::Codex, ACCOUNT, at, vec![week, short]))
            .unwrap();
    }
    let now = second + HOUR;
    drain(&fixture, now, 1);
    let rises = |kind| {
        let view = Cache::default()
            .read(
                &fixture.ctx(now),
                range(START, now),
                QuotaShareGroup::Total,
                Some(kind),
                None,
            )
            .unwrap();
        fixture
            .store
            .quota_rate_rises(&view.pools[0].id, "", START)
            .unwrap()
    };
    let week = rises(QuotaWindowKind::Weekly);
    assert_eq!(
        week.iter().map(|r| r.percent).collect::<Vec<_>>(),
        [3.0, 5.0]
    );
    assert_eq!((week[0].from_ms, week[1].from_ms), (first, second));
    let short = rises(QuotaWindowKind::FiveHour);
    assert_eq!(
        short.iter().map(|r| r.percent).collect::<Vec<_>>(),
        [1.0, 2.0]
    );
    assert_eq!(short[0].window_ms, short[1].window_ms);
}

#[test]
fn restart_during_offline_gap_replaces_superseded_deadline() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let old_end = START + WEEK;
    let restart = old_end - HOUR;
    weekly(&mut fixture, old_end - DAY, 90.0, old_end);
    weekly(&mut fixture, old_end + HOUR, 7.0, restart + WEEK);
    let now = old_end + 2 * HOUR;
    drain(&fixture, now, 1);
    let shares = read(&fixture, range(START, now), QuotaShareGroup::Total, None);
    let id = &shares.pools[0].id;
    let rises = fixture.store.quota_rate_rises(id, "plus", START).unwrap();
    assert_eq!(rises[0].from_ms, restart);
    assert!(fixture
        .store
        .quota_rate_closed_windows(id, range(restart, now))
        .unwrap()
        .is_empty());
}

#[test]
fn first_use_after_undated_zero_excludes_costs_before_the_confirmed_start() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let restart = START + DAY;
    weekly(&mut fixture, START, 90.0, START + WEEK);
    undated_zero(&mut fixture, restart - HOUR);
    weekly(&mut fixture, restart + MINUTE, 3.0, restart + WEEK);
    let now = restart + HOUR;
    drain(&fixture, now, 1);
    let shares = read(&fixture, range(START, now), QuotaShareGroup::Total, None);
    let rises = fixture
        .store
        .quota_rate_rises(&shares.pools[0].id, "plus", START)
        .unwrap();
    assert_eq!(rises[0].from_ms, restart);
    assert_eq!(rises[0].window_ms, restart);
}

#[test]
fn a_window_restarted_early_counts_from_its_own_start() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let restart = START + 8 * HOUR;
    let later = START + DAY;
    weekly(&mut fixture, START, 2.0, START + 5 * DAY);
    // Spending in the old window that no reading saw rise.
    usage(
        &mut fixture,
        "old",
        Harness::Codex,
        "gpt-fixture",
        START + HOUR,
        50.0,
    );
    usage(
        &mut fixture,
        "new",
        Harness::Codex,
        "gpt-fixture",
        restart + HOUR,
        10.0,
    );
    // The vendor restarted the week before its deadline; usage still went up.
    weekly(&mut fixture, restart + 2 * HOUR, 5.0, restart + WEEK);
    drain(&fixture, later, 8);
    let share = read(&fixture, range(START, later), QuotaShareGroup::Total, None);
    // The whole 5 % belongs to the new window, not a 3 % rise over both.
    assert_eq!(share.pools[0].rate.evidence_percent, 5.0);
}

#[test]
fn switch_and_api_routes_partition_even_inside_an_hour() {
    let mut fixture = Fixture::new();
    let subscribed = subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let other = "fedcba9876543210";
    fixture
        .store
        .record_account_login(Harness::Codex, Some(ACCOUNT), START)
        .unwrap();
    train(&mut fixture, START, 12, false);
    let at = START + 3 * DAY + 15 * MINUTE;
    fixture
        .store
        .record_account_login(Harness::Codex, Some(other), at + 2)
        .unwrap();
    fixture
        .store
        .record_route(Harness::Codex, "provider:fixture", at - 10)
        .unwrap();
    usage(
        &mut fixture,
        "api",
        Harness::Codex,
        "gpt-main",
        at - 5,
        40.0,
    );
    fixture
        .store
        .record_route(Harness::Codex, "official", at)
        .unwrap();
    usage(
        &mut fixture,
        "subscribed",
        Harness::Codex,
        "gpt-main",
        at + 1,
        1.0,
    );
    usage(
        &mut fixture,
        "unknown",
        Harness::Codex,
        "gpt-main",
        at + 3,
        20.0,
    );
    let now = at + HOUR;
    drain(&fixture, now, 32);
    let scope = DeviceScope {
        subscription: Some(subscribed),
        ..Default::default()
    };
    let shares = read(
        &fixture,
        range(at - 10, now),
        QuotaShareGroup::Total,
        Some(&scope),
    );
    assert!((sum(&shares) - shares.pools[0].rate.percent_per_usd.unwrap()).abs() < 1e-9);
}

#[test]
fn incremental_evidence_rebuilds_edited_hours_and_matches_a_fresh_fit() {
    let scenario = |prime| {
        let mut fixture = Fixture::new();
        subscription(&mut fixture, Harness::Codex, ACCOUNT);
        train(&mut fixture, START, 12, false);
        if prime {
            drain(&fixture, START + 3 * DAY + 1, 32);
        }
        usage(
            &mut fixture,
            "sample-1",
            Harness::Codex,
            "gpt-main",
            START + 5 * HOUR,
            5.0,
        );
        usage(
            &mut fixture,
            "extra",
            Harness::Codex,
            "gpt-main",
            START + 3 * DAY + 5 * HOUR,
            5.0,
        );
        weekly(&mut fixture, START + 3 * DAY + 6 * HOUR, 65.0, START + WEEK);
        let now = START + 3 * DAY + 6 * HOUR + 1;
        drain(&fixture, now, 16);
        read(&fixture, range(START, now), QuotaShareGroup::Total, None)
    };
    let incremental = scenario(true);
    let fresh = scenario(false);
    assert_eq!(incremental.pools[0].rate, fresh.pools[0].rate);
    assert!((sum(&incremental) - sum(&fresh)).abs() < 1e-9);
}

#[test]
#[ignore = "release-mode latency check with 120,000 synthetic requests"]
fn thirty_day_sessions_stay_within_the_read_budget() {
    time_session_read(false);
}

#[test]
#[ignore = "release-mode latency check with per-token calibration"]
fn thirty_day_sessions_with_token_rates_stay_within_the_read_budget() {
    time_session_read(true);
}

fn time_session_read(calibrated: bool) {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let mut batch = Vec::with_capacity(4_000);
    const REQUESTS: i64 = 120_000;
    for request in 0..REQUESTS {
        let mut row = event(
            &format!("request-{request}"),
            START + request * 21_000 + 1,
            Harness::Codex,
            None,
            0.01,
        );
        if calibrated {
            // Alternate context premiums while keeping the quota rise flat.
            let long = (request * 21_000 / (6 * HOUR)) % 2 == 1;
            row.model = MAIN.into();
            row.cost_usd = Some(if long { 0.008 } else { 0.004 });
            row.tokens = if long {
                tokencup_model::TokenCounts {
                    cache_read: 10_000,
                    ..Default::default()
                }
            } else {
                tokencup_model::TokenCounts {
                    output: 100,
                    ..Default::default()
                }
            };
        } else {
            row.model = [MAIN, FAST][request as usize % 2].into();
        }
        row.session_id = format!("fixture-session-{}", request / 40);
        batch.push(row);
        if batch.len() == 4_000 {
            fixture
                .store
                .insert_events(std::mem::take(&mut batch))
                .unwrap();
        }
    }
    let date = START + 30 * DAY;
    for slot in 0..=116 {
        let at = START + slot * 6 * HOUR;
        if slot > 0 && slot % 28 == 0 {
            // Supply the closing high-water reading for the final six hours.
            weekly(&mut fixture, at - 1, 84.1, at);
        }
        weekly(
            &mut fixture,
            at,
            (slot % 28) as f64 * 3.0,
            START + (slot / 28 + 1) * WEEK,
        );
    }
    if calibrated {
        fixture
            .store
            .set_price_table(tokencup_pricing::PriceTable::bundled());
    }
    drain(&fixture, date, 96);
    if calibrated {
        let fits: serde_json::Value = fixture
            .store
            .kv_get("quota_rate:plan_fits")
            .unwrap()
            .unwrap();
        assert!(fits[0][1]["weights"]["per_token"][MAIN].is_array());
    }
    let ctx = fixture.ctx(date);
    let cache = Cache::default();
    let time = range(START, date);
    let began = Instant::now();
    let cold = cache
        .read(&ctx, time, QuotaShareGroup::Session, None, None)
        .unwrap();
    let cold_time = began.elapsed();
    let began = Instant::now();
    let hit = cache
        .read(&ctx, time, QuotaShareGroup::Session, None, None)
        .unwrap();
    let hit_time = began.elapsed();
    assert!(std::sync::Arc::ptr_eq(&cold, &hit));
    assert_eq!(cold.rows.len(), 3_000);
    println!(
        "synthetic 30-day sessions={} cold_ms={:.3} hit_ms={:.3}",
        cold.rows.len(),
        cold_time.as_secs_f64() * 1000.0,
        hit_time.as_secs_f64() * 1000.0
    );
    assert!(cold_time.as_micros() < 20_000);
    assert!(hit_time.as_micros() < 1_000);
}

#[test]
fn the_fit_can_learn_from_peer_days_and_hours_without_local_requests() {
    let mut local = Fixture::new();
    let mut peer = Fixture::new();
    for fixture in [&mut local, &mut peer] {
        subscription(fixture, Harness::Codex, ACCOUNT);
        fixture
            .store
            .record_account_login(Harness::Codex, Some(ACCOUNT), START - HOUR)
            .unwrap();
    }
    weekly(&mut local, START, 0.0, START + WEEK);
    for slot in 1..=16 {
        let at = START + slot * 6 * HOUR;
        usage(
            &mut peer,
            &format!("peer-{slot}"),
            Harness::Codex,
            "gpt-main",
            at - HOUR,
            4.0,
        );
        weekly(&mut local, at, 4.0 * slot as f64, START + WEEK);
    }
    let now = START + 4 * DAY + HOUR;
    let id = peer.store.local_device_id().unwrap();
    let delta = build_delta(
        &peer.store,
        0,
        BuildOptions {
            now_ms: now,
            ..Default::default()
        },
    )
    .unwrap();
    apply_delta(&mut local.store, &id, &delta).unwrap();
    drain(&local, now, 32);
    let shares = read(&local, range(START, now), QuotaShareGroup::Session, None);
    assert_eq!(shares.pools[0].rate.status, QuotaRateStatus::Ready);
    assert!((shares.pools[0].rate.percent_per_usd.unwrap() - 1.0).abs() < 1e-6);
    assert!((sum(&shares) - 64.0).abs() < 1e-6);
}

const MAIN: &str = "gpt-6.3-astra";
const FAST: &str = "gpt-6.3-astra [Fast?]";
const FAST_ROW: &str = "gpt-6.3-astra [Fast]";
const REPLAY: &str = "sync.parser.usage.codex";

/// Six-hour intervals of Standard and Fast usage with the given true ratio.
/// `fast_key` is how this build recorded the Fast requests.
fn train_tiers(
    fixture: &mut Fixture,
    from: i64,
    intervals: i64,
    plan: &str,
    ratio: f64,
    fast_key: &str,
) -> f64 {
    let (mut used, mut window, mut total) = (0.0, from, 0.0);
    weekly_plan(fixture, from, 0.0, from + WEEK, plan);
    for i in 1..=intervals {
        let at = from + i * 6 * HOUR;
        let fast = i % 2 == 0;
        let (model, cost) = if fast { (fast_key, 1.5) } else { (MAIN, 3.0) };
        let id = format!("{}-{from}-{i}", if fast { "fast" } else { "standard" });
        usage(fixture, &id, Harness::Codex, model, at - HOUR, cost);
        let percent = if fast { cost * ratio } else { cost };
        used += percent;
        total += percent;
        weekly_plan(fixture, at, used, window + WEEK, plan);
        if at >= window + WEEK - 6 * HOUR {
            window += WEEK;
            used = 0.0;
            weekly_plan(fixture, window + MINUTE, 0.0, window + WEEK, plan);
        }
    }
    total
}

/// The same requests again, now with the marker, as a replay writes them.
fn mark_fast(fixture: &mut Fixture, from: i64, intervals: std::ops::RangeInclusive<i64>) {
    for i in intervals.filter(|i| i % 2 == 0) {
        let at = from + i * 6 * HOUR - HOUR;
        usage(
            fixture,
            &format!("fast-{from}-{i}"),
            Harness::Codex,
            FAST,
            at,
            1.5,
        );
    }
}

fn weight(fixture: &Fixture, model: &str) -> tokencup_model::QuotaModelWeight {
    weights(&fixture.store)
        .unwrap()
        .into_iter()
        .find(|row| row.model == model)
        .unwrap()
}

#[test]
fn standard_and_fast_are_two_rows_with_their_own_quota() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    let used = train_tiers(&mut fixture, START, 24, "pro", 2.0, FAST);
    let now = START + 6 * DAY + 1;
    drain(&fixture, now, 64);
    assert!((weight(&fixture, FAST).weight - 2.0).abs() < 0.05);
    assert_ne!(weight(&fixture, FAST).confidence, "default");

    let time = range(START, now);
    let models = read(&fixture, time, QuotaShareGroup::Model, None);
    let keys: Vec<_> = models.rows.iter().map(|row| row.key.as_str()).collect();
    assert_eq!(keys, [MAIN, FAST_ROW]);
    // 12 intervals each: $36, and $18 at twice the rate.
    for row in &models.rows {
        assert!((row.shares[0].percent - 36.0).abs() < 1.0);
    }
    assert!((sum(&models) - used).abs() < 1.0);
    for group in [
        QuotaShareGroup::Total,
        QuotaShareGroup::Session,
        QuotaShareGroup::Day,
    ] {
        let shares = read(&fixture, time, group, None);
        assert!((sum(&shares) - sum(&models)).abs() < 1e-6);
    }
    // Any stored key in a filter selects its whole row.
    for (model, index) in [
        (MAIN, 0),
        ("gpt-6.3-astra [Standard]", 0),
        (FAST, 1),
        (FAST_ROW, 1),
    ] {
        let scope = DeviceScope {
            model: Some(model.into()),
            ..Default::default()
        };
        let filtered = read(&fixture, time, QuotaShareGroup::Model, Some(&scope));
        assert_eq!(filtered.rows, models.rows[index..=index]);
    }
}

fn flat_context_fixture() -> Fixture {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    weekly(&mut fixture, START, 0., START + WEEK);
    for i in 1..=20 {
        let at = START + i * 6 * HOUR;
        let long = i % 2 == 0;
        let mut row = event(
            &format!("context-{i}"),
            at - MINUTE,
            Harness::Codex,
            None,
            if long { 8. } else { 4. },
        );
        row.model = MAIN.into();
        row.tokens = if long {
            tokencup_model::TokenCounts {
                cache_read: 10_000_000,
                ..Default::default()
            }
        } else {
            tokencup_model::TokenCounts {
                output: 100_000,
                reasoning: 60_000,
                ..Default::default()
            }
        };
        fixture.store.insert_events(vec![row]).unwrap();
        weekly(&mut fixture, at, i as f64 * 4., START + WEEK);
    }
    fixture
        .store
        .set_price_table(tokencup_pricing::PriceTable::bundled());
    fixture
}

#[test]
fn default_fast_uses_the_same_token_basis_as_standard() {
    let mut fixture = flat_context_fixture();
    let now = START + 5 * DAY + HOUR;
    drain(&fixture, now, 64);
    for (model, cost) in [(MAIN, 8.), (FAST, 8.), (FAST_ROW, 16.)] {
        let mut row = event(model, now - MINUTE, Harness::Codex, None, cost);
        row.model = model.into();
        row.tokens = tokencup_model::TokenCounts {
            cache_read: 10_000_000,
            ..Default::default()
        };
        fixture.store.insert_events(vec![row]).unwrap();
    }
    let result = read(
        &fixture,
        range(now - 2 * MINUTE, now),
        QuotaShareGroup::Model,
        None,
    );
    assert_eq!(result.rows.len(), 2);
    for row in result.rows {
        let expected = if row.key == MAIN { 4. } else { 16. };
        assert!((row.shares[0].percent - expected).abs() < 1e-6, "{row:?}");
    }
}

#[test]
fn new_model_residual_subtracts_the_calibrated_context_cost() {
    let mut fixture = flat_context_fixture();
    for i in 21..=23 {
        let at = START + i * 6 * HOUR;
        let mut old = event(&format!("old-{i}"), at - MINUTE, Harness::Codex, None, 8.);
        old.model = MAIN.into();
        old.tokens = tokencup_model::TokenCounts {
            cache_read: 10_000_000,
            ..Default::default()
        };
        let mut new = event(&format!("new-{i}"), at - MINUTE, Harness::Codex, None, 4.);
        new.model = "gpt-new".into();
        fixture.store.insert_events(vec![old, new]).unwrap();
        weekly(&mut fixture, at, 80. + (i - 20) as f64 * 6., START + WEEK);
    }
    let now = START + 23 * 6 * HOUR + 1;
    drain(&fixture, now, 64);
    let result = read(
        &fixture,
        range(now - 2 * MINUTE, now),
        QuotaShareGroup::Model,
        None,
    );
    assert_eq!(result.rows.len(), 2);
    for row in result.rows {
        let expected = if row.key == MAIN { 4. } else { 2. };
        assert!((row.shares[0].percent - expected).abs() < 1e-6, "{row:?}");
    }
}

#[test]
fn flat_quota_across_context_tiers_uses_tokens_in_rollups_and_partial_hours() {
    let fixture = flat_context_fixture();
    let now = START + 5 * DAY + 1;
    drain(&fixture, now, 64);
    for group in [
        QuotaShareGroup::Session,
        QuotaShareGroup::Model,
        QuotaShareGroup::Total,
    ] {
        let result = read(&fixture, range(START, now), group, None);
        assert!((sum(&result) - 80.).abs() < 1e-6);
        assert!((result.pools[0].estimate_percent_now.unwrap() - 80.).abs() < 1e-6);
        let tail = read(&fixture, range(now - 2 * MINUTE, now), group, None);
        assert!((sum(&tail) - 4.).abs() < 1e-6);
    }
}

#[test]
fn recalibration_keeps_existing_fast_weights_and_needs_no_new_reading() {
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    train_tiers(&mut fixture, START, 24, "pro", 2.0, FAST);
    let now = START + 6 * DAY + 1;
    drain(&fixture, now, 64);
    let mut cursor: serde_json::Value = fixture.store.kv_get("quota_rate:cursor").unwrap().unwrap();
    cursor["fit_version"] = 2.into();
    fixture.store.kv_set("quota_rate:cursor", &cursor).unwrap();
    let mut fits: serde_json::Value = fixture
        .store
        .kv_get("quota_rate:plan_fits")
        .unwrap()
        .unwrap();
    fits[0][1]["version"] = 2.into();
    fits[0][1]["drift_errors"][format!("codex:{ACCOUNT}|weekly|")] = 0.75.into();
    fixture.store.kv_set("quota_rate:plan_fits", &fits).unwrap();

    let error = || {
        read(&fixture, range(START, now), QuotaShareGroup::Total, None).pools[0]
            .rate
            .uncertainty
            .unwrap()
    };
    assert_eq!(error(), 0.75);
    assert!((weight(&fixture, FAST).weight - 2.0).abs() < 0.05);
    let step = advance(&fixture.ctx(now), 64).unwrap();
    assert!(step.fitted);
    assert_eq!(step.snapshots, 0);
    assert!(error() < 0.01);
    assert!((weight(&fixture, FAST).weight - 2.0).abs() < 0.05);
    assert!(!advance(&fixture.ctx(now), 64).unwrap().fitted);
}

#[test]
fn an_upgrade_keeps_the_saved_fit_until_old_requests_are_marked() {
    let build = || {
        let mut fixture = Fixture::new();
        subscription(&mut fixture, Harness::Codex, ACCOUNT);
        // An earlier build recorded Fast requests without a marker.
        let used = train_tiers(&mut fixture, START, 24, "pro", 2.0, MAIN);
        let now = START + 6 * DAY + 1;
        fixture
            .store
            .kv_set(REPLAY, &serde_json::json!({"version": 1, "pending": false}))
            .unwrap();
        drain(&fixture, now, 64);
        // Restore the shape that 2ec5f72 saved.
        let mut cursor: serde_json::Value =
            fixture.store.kv_get("quota_rate:cursor").unwrap().unwrap();
        cursor["fit_version"] = 1.into();
        cursor.as_object_mut().unwrap().remove("tiers_wait_until");
        fixture.store.kv_set("quota_rate:cursor", &cursor).unwrap();
        let mut fits: serde_json::Value = fixture
            .store
            .kv_get("quota_rate:plan_fits")
            .unwrap()
            .unwrap();
        for fit in fits.as_array_mut().unwrap() {
            fit[1]["version"] = 1.into();
            fit[1]["weights"].as_object_mut().unwrap().remove("units");
        }
        fixture.store.kv_set("quota_rate:plan_fits", &fits).unwrap();
        let pool = format!("codex:{ACCOUNT}|weekly|");
        let mut history: serde_json::Value = fixture
            .store
            .quota_rate_evidence(&pool, "pro")
            .unwrap()
            .unwrap();
        history.as_object_mut().unwrap().remove("version");
        fixture
            .store
            .save_quota_rate_evidence(&pool, "pro", &history)
            .unwrap();
        fixture
            .store
            .kv_set(REPLAY, &serde_json::json!({"version": 1, "pending": true}))
            .unwrap();
        (fixture, now, used)
    };

    let (mut fixture, now, used) = build();
    let time = range(START, now);
    let total = |fixture: &Fixture| sum(&read(fixture, time, QuotaShareGroup::Total, None));
    let before = total(&fixture);
    // Payback lists Fast as a row of its own. Nothing else changes.
    let roi = |fixture: &Fixture| {
        let mut plans = serde_json::to_value(
            tokencup_insights::subscription_roi(&fixture.ctx(now), time).unwrap(),
        )
        .unwrap();
        let rows = plans[0].as_object_mut().unwrap().remove("byModel").unwrap();
        let rows = rows.as_array().unwrap();
        let cost: f64 = rows
            .iter()
            .map(|row| row["costUsd"].as_f64().unwrap())
            .sum();
        (plans, cost)
    };
    let payback = roi(&fixture);
    let overview = tokencup_insights::overview(&fixture.ctx(now), time).unwrap();

    drain(&fixture, now, 64);
    assert_eq!(total(&fixture), before);
    // Half of the files are done. The estimate must not move yet, including
    // after the hourly fit time.
    mark_fast(&mut fixture, START, 1..=12);
    drain(&fixture, now + 2 * HOUR, 64);
    assert!((total(&fixture) - before).abs() < 1e-9);
    assert_eq!(weights(&fixture.store).unwrap().len(), 1);

    mark_fast(&mut fixture, START, 13..=24);
    fixture
        .store
        .kv_set(REPLAY, &serde_json::json!({"version": 1, "pending": false}))
        .unwrap();
    drain(&fixture, now + 4 * HOUR, 64);
    assert!((weight(&fixture, FAST).weight - 2.0).abs() < 0.05);
    assert!((total(&fixture) - used).abs() < 1.0);
    // Marking changes neither money nor counts.
    assert_eq!(roi(&fixture), payback);
    let after = tokencup_insights::overview(&fixture.ctx(now), time).unwrap();
    assert_eq!(
        (after.requests, after.cost_usd, after.tokens),
        (overview.requests, overview.cost_usd, overview.tokens)
    );

    // A replay that never ends only delays the separate weights.
    let (mut fixture, now, _) = build();
    drain(&fixture, now, 64);
    mark_fast(&mut fixture, START, 1..=24);
    drain(&fixture, now + DAY, 64);
    assert_eq!(weights(&fixture.store).unwrap().len(), 1);
    drain(&fixture, now + 2 * DAY + 1, 64);
    assert!((weight(&fixture, FAST).weight - 2.0).abs() < 0.05);
}

#[test]
fn business_fast_counts_like_standard_only_until_its_end_date() {
    const END: i64 = 1_798_761_600_000; // 2027-01-01 UTC
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    train_tiers(&mut fixture, START, 24, "team", 1.0, FAST);
    drain(&fixture, START + 6 * DAY + 1, 64);
    assert!(weights(&fixture.store)
        .unwrap()
        .iter()
        .all(|row| row.model == MAIN));
    for (id, at) in [("before", END - HOUR), ("after", END + HOUR)] {
        usage(&mut fixture, id, Harness::Codex, FAST, at, 4.0);
    }
    let percent = |from, to| {
        let shares = read(&fixture, range(from, to), QuotaShareGroup::Model, None);
        assert_eq!(shares.rows[0].key, FAST_ROW);
        sum(&shares)
    };
    let before = percent(END - DAY, END);
    let after = percent(END, END + DAY);
    assert!((before - 4.0).abs() < 0.2);
    assert!((after - 8.0).abs() < 0.4);
    let both = percent(END - DAY, END + DAY);
    assert!((both - before - after).abs() < 1e-9);

    // Another plan has no exception.
    let mut fixture = Fixture::new();
    subscription(&mut fixture, Harness::Codex, ACCOUNT);
    train_tiers(&mut fixture, START, 24, "plus", 2.0, FAST);
    drain(&fixture, START + 6 * DAY + 1, 64);
    assert!((weight(&fixture, FAST).weight - 2.0).abs() < 0.05);
}

/// Two peers on the same account, each with one request before the first
/// reading: unmarked from an older build, then marked. Read in turn.
fn peer_tier_shares(ids: [&str; 2], sessions: [&str; 2]) -> (Vec<QuotaShares>, QuotaShares) {
    let mut local = Fixture::new();
    subscription(&mut local, Harness::Codex, ACCOUNT);
    train_tiers(&mut local, START, 24, "pro", 2.0, FAST);
    let now = START + 7 * DAY;
    for ((id, session), model) in ids.into_iter().zip(sessions).zip([MAIN, FAST]) {
        let mut peer = Fixture::new();
        peer.store.kv_set("device:id", id).unwrap();
        peer.store
            .record_account_login(Harness::Codex, Some(ACCOUNT), START - 16 * DAY)
            .unwrap();
        let at = START - 2 * DAY;
        usage(&mut peer, session, Harness::Codex, model, at, 4.0);
        let options = BuildOptions {
            now_ms: now,
            ..Default::default()
        };
        let delta = build_delta(&peer.store, 0, options).unwrap();
        apply_delta(&mut local.store, id, &delta).unwrap();
    }
    drain(&local, now, 64);
    let peers = |devices: &[&str]| {
        let scope = DeviceScope {
            devices: devices.iter().map(|id| id.to_string()).collect(),
            ..Default::default()
        };
        let time = range(START - WEEK, now);
        read(&local, time, QuotaShareGroup::Model, Some(&scope))
    };
    (ids.iter().map(|id| peers(&[id])).collect(), peers(&ids))
}

// The lower device id owns a session found on two peers, so check both orders.
const PEER_ORDERS: [[&str; 2]; 2] = [["peer-a", "peer-b"], ["peer-b", "peer-a"]];

#[test]
fn unmarked_usage_of_an_older_peer_keeps_the_standard_weight() {
    for ids in PEER_ORDERS {
        let (shares, both) = peer_tier_shares(ids, ["older", "newer"]);
        for (share, key) in shares.iter().zip([MAIN, FAST_ROW]) {
            assert_eq!((share.rows.len(), share.rows[0].key.as_str()), (1, key));
        }
        let [older, newer] = [0, 1].map(|index| shares[index].rows[0].shares[0].clone());
        assert!((older.percent - 4.0).abs() < 0.2);
        assert!((newer.percent - 8.0).abs() < 0.4);
        assert!((sum(&both) - older.percent - newer.percent).abs() < 1e-9);
    }
}

#[test]
fn a_session_found_on_two_peers_is_counted_once() {
    for ids in PEER_ORDERS {
        let (shares, both) = peer_tier_shares(ids, ["copied", "copied"]);
        let owner = usize::from(ids[1] < ids[0]);
        assert!((sum(&shares[owner]) - [4.0, 8.0][owner]).abs() < 0.4);
        assert!(shares[1 - owner].rows.is_empty());
        assert_eq!(both.rows, shares[owner].rows);
    }
}
