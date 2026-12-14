mod common;

use std::sync::Arc;

use common::{event, range, Fixture, DAY, HOUR};
use tokencup_insights::{
    live, overview_scoped, project_scoped, projects_scoped, sessions_scoped,
    subscription_roi_scoped,
};
use tokencup_model::{
    Breakdown, DeviceScope, Harness, PriceSource, Pricer, SessionQuery, Subscription, TokenCounts,
    UsageSink,
};
use tokencup_peerdata::{apply_delta, build_delta, local_device, BuildOptions};

struct Prices;

impl Pricer for Prices {
    fn price_source(&self, _: Harness, model: &str) -> Option<(PriceSource, Option<String>)> {
        Some(if model == "gpt-estimated" {
            (PriceSource::Estimated, Some("gpt-previous".into()))
        } else {
            (PriceSource::None, None)
        })
    }

    fn cost_usd(&self, _: Harness, model: &str, _: &TokenCounts) -> Option<f64> {
        (model == "gpt-estimated").then_some(2.0)
    }

    fn cache_savings_usd(&self, _: Harness, _: &str, _: &TokenCounts) -> Option<f64> {
        None
    }
}

fn seed(fixture: &mut Fixture, device: &str) {
    fixture.store.set_pricer(Arc::new(Prices));
    let mixed = format!("/synthetic/{device}/mixed");
    let unlisted = format!("/synthetic/{device}/unlisted");
    let at = fixture.day + HOUR;
    let priced = |id: &str, model: &str, path: &str, session: &str, ms, cost_usd| {
        tokencup_model::UsageEvent {
            model: model.into(),
            session_id: format!("{device}-{session}"),
            cost_usd,
            ..event(
                &format!("{device}-{id}"),
                ms,
                Harness::Codex,
                Some(path),
                0.0,
            )
        }
    };
    fixture
        .store
        .insert_events(vec![
            priced("one", "gpt-estimated", &mixed, "mixed", at + 1, None),
            priced("two", "gpt-estimated", &mixed, "mixed", at + 2, None),
            priced("listed", "gpt-listed", &mixed, "mixed", at + 3, Some(3.0)),
            priced(
                "unlisted",
                "gpt-unknown",
                &unlisted,
                "unlisted",
                at + 4,
                None,
            ),
        ])
        .unwrap();
}

fn configured_plan(fixture: &mut Fixture) {
    fixture.settings.subscriptions.push(Subscription {
        id: "plan".into(),
        label: "Fixture plan".into(),
        harnesses: vec![Harness::Codex],
        model_prefixes: vec![],
        monthly_usd: 20.0,
        billing_day: 1,
        since_ms: None,
        billing_source: None,
    });
}

fn assert_parts(rows: &[Breakdown], estimated: f64, unpriced: u64) {
    assert_eq!(
        rows.iter()
            .filter_map(|row| row.estimated_cost_usd)
            .sum::<f64>(),
        estimated
    );
    assert_eq!(
        rows.iter()
            .filter_map(|row| row.unpriced_requests)
            .sum::<u64>(),
        unpriced
    );
}

#[test]
fn local_session_project_overview_payback_and_live_share_the_same_price_parts() {
    let mut local = Fixture::new();
    seed(&mut local, "local");
    configured_plan(&mut local);
    let now = local.day + 2 * HOUR + 30;
    let window = range(local.day, now + 1);
    let ctx = local.ctx(now);

    let overview = overview_scoped(&ctx, window, None).unwrap();
    assert_eq!(overview.estimated_cost_usd, Some(4.0));
    assert_eq!(overview.unpriced_requests, Some(1));
    assert_parts(&overview.by_harness, 4.0, 1);
    assert_parts(&overview.by_model, 4.0, 1);
    assert_parts(&overview.by_project, 4.0, 1);

    let projects = projects_scoped(&ctx, window, None).unwrap();
    let unlisted = projects
        .iter()
        .find(|project| project.cost_usd == 0.0)
        .unwrap();
    assert_eq!(unlisted.unpriced_requests, Some(1));
    let detail = project_scoped(&ctx, &unlisted.id, window, None)
        .unwrap()
        .unwrap();
    assert_eq!(detail.unpriced_requests, Some(1));
    assert_parts(&detail.by_harness, 0.0, 1);
    let mixed = projects
        .iter()
        .find(|project| project.cost_usd == 7.0)
        .unwrap();
    assert_eq!(mixed.estimated_cost_usd, Some(4.0));
    assert_parts(&mixed.by_model, 4.0, 0);

    for span in [window, range(local.day + HOUR + 1, local.day + HOUR + 5)] {
        let query = SessionQuery {
            range: Some(span),
            limit: 20,
            ..Default::default()
        };
        let sessions = sessions_scoped(&ctx, &query, None).unwrap();
        let unlisted = sessions
            .iter()
            .find(|row| row.session_id == "local-unlisted")
            .unwrap();
        assert_eq!(unlisted.unpriced_requests, Some(1));
        assert_eq!(unlisted.estimated_cost_usd, None);
        let mixed = sessions
            .iter()
            .find(|row| row.session_id == "local-mixed")
            .unwrap();
        assert_eq!(mixed.cost_usd, 7.0);
        assert_eq!(mixed.estimated_cost_usd, Some(4.0));
        let scope = DeviceScope {
            model: Some("gpt-unknown".into()),
            ..Default::default()
        };
        let filtered = sessions_scoped(&ctx, &query, Some(&scope)).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].unpriced_requests, Some(1));
    }

    let payback = subscription_roi_scoped(&ctx, window, None).unwrap();
    assert_parts(&payback[0].by_model, 4.0, 1);
    let current = live(&ctx).unwrap();
    assert_eq!(current.today_cost_usd, 7.0);
    assert_eq!(current.estimated_cost_usd, Some(4.0));
    assert_eq!(current.unpriced_requests, Some(1));
    let unlisted_id = unlisted.id.clone();
    let archived_window = range(local.day, local.day + DAY);
    assert_eq!(
        local
            .store
            .prune_events_before(archived_window.to_ms)
            .unwrap(),
        4
    );
    let ctx = local.ctx(now + DAY);
    let archived = overview_scoped(&ctx, range(local.day, local.day + 7 * DAY), None).unwrap();
    assert_parts(&archived.by_project, 4.0, 1);
    let detail = project_scoped(&ctx, &unlisted_id, archived_window, None)
        .unwrap()
        .unwrap();
    assert_eq!(detail.unpriced_requests, Some(1));
}

#[test]
fn peer_price_parts_follow_device_scope_and_are_available_in_cached_today() {
    let mut local = Fixture::new();
    let mut remote = Fixture::new();
    seed(&mut local, "local");
    seed(&mut remote, "remote");
    configured_plan(&mut local);
    let now = local.day + 8 * HOUR;
    let device = local_device(&remote.store).unwrap();
    let wire = build_delta(
        &remote.store,
        0,
        BuildOptions {
            now_ms: now,
            ..Default::default()
        },
    )
    .unwrap();
    apply_delta(&mut local.store, &device.id, &wire).unwrap();
    let ctx = local.ctx(now);
    let window = range(now - 2 * DAY, now + 1);
    let all = overview_scoped(&ctx, window, None).unwrap();
    assert_eq!(all.estimated_cost_usd, Some(8.0));
    assert_eq!(all.unpriced_requests, Some(2));
    assert_parts(&all.by_device.unwrap(), 8.0, 2);

    let scope = DeviceScope {
        devices: vec![device.id],
        ..Default::default()
    };
    let scoped = overview_scoped(&ctx, window, Some(&scope)).unwrap();
    assert_eq!(scoped.estimated_cost_usd, Some(4.0));
    assert_parts(&scoped.by_model, 4.0, 1);
    let projects = projects_scoped(&ctx, window, Some(&scope)).unwrap();
    assert!(projects
        .iter()
        .any(|row| row.cost_usd == 0.0 && row.unpriced_requests == Some(1)));
    let query = SessionQuery {
        range: Some(window),
        limit: 20,
        ..Default::default()
    };
    let summaries = sessions_scoped(&ctx, &query, Some(&scope)).unwrap();
    assert_eq!(summaries.len(), 2);
    assert!(summaries.iter().any(|row| row.unpriced_requests == Some(1)));
    assert!(summaries
        .iter()
        .any(|row| row.estimated_cost_usd == Some(4.0)));
    let filtered = DeviceScope {
        model: Some("gpt-unknown".into()),
        ..scope.clone()
    };
    let summaries = sessions_scoped(&ctx, &query, Some(&filtered)).unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].unpriced_requests, Some(1));

    let payback = subscription_roi_scoped(&ctx, window, Some(&scope)).unwrap();
    assert_parts(&payback[0].by_model, 4.0, 1);
    let today = tokencup_insights::peer_today(&local.store, now).unwrap();
    assert_eq!(today.usage.estimated_cost_usd, 4.0);
    assert_eq!(today.usage.unpriced_requests, 1);
    let live = live(&ctx).unwrap();
    assert_eq!(live.estimated_cost_usd, Some(8.0));
    assert_eq!(live.unpriced_requests, Some(2));
}
