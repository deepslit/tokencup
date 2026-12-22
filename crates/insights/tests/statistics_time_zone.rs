mod common;

use common::{event, range, Fixture, DAY, HOUR};
use tokencup_insights::{heatmap, live, overview, recap, rhythm, series, settings, ReportCalendar};
use tokencup_model::{Harness, RecapPeriod, SeriesBucket, UsageSink};

fn ms(iso: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(iso)
        .unwrap()
        .timestamp_millis()
}

#[test]
fn midnight_moves_dates_without_changing_history_or_rolling_totals() {
    let mut f = Fixture::new();
    let midnight = ms("2026-12-31T16:00:00Z");
    f.store
        .insert_events(vec![
            event("first", midnight - 1, Harness::Claude, None, 1.),
            event("second", midnight, Harness::Claude, None, 2.),
            event("third", midnight + HOUR, Harness::Codex, None, 3.),
        ])
        .unwrap();
    let now = midnight + 2 * HOUR;
    let full = range(midnight - 2 * DAY, midnight + 2 * DAY);
    let before = overview(&f.ctx(now), full).unwrap();
    assert_eq!(before.requests, 3);
    for (zone, cost) in [
        ("America/Los_Angeles", 6.),
        ("Asia/Shanghai", 5.),
        ("America/Los_Angeles", 6.),
    ] {
        f.settings.statistics_time_zone = Some(zone.into());
        settings::save(&mut f.store, &f.settings).unwrap();
        assert_eq!(
            settings::load(&f.store)
                .unwrap()
                .statistics_time_zone
                .as_deref(),
            Some(zone)
        );
        let ctx = f.ctx(now);
        let all = overview(&ctx, full).unwrap();
        assert_eq!(
            (all.requests, all.tokens, all.cost_usd, all.sessions),
            (
                before.requests,
                before.tokens,
                before.cost_usd,
                before.sessions
            )
        );
        assert_eq!(live(&ctx).unwrap().today_cost_usd, cost);
        let today = ReportCalendar::for_settings(ctx.settings)
            .day_start(now)
            .unwrap();
        assert_eq!(overview(&ctx, range(today, now)).unwrap().cost_usd, cost);
        if zone == "Asia/Shanghai" {
            assert_eq!(today, midnight);
            let points = series(&ctx, full, SeriesBucket::Day, None).unwrap().points;
            assert_eq!(
                points.iter().map(|p| p.requests).collect::<Vec<_>>(),
                [0, 1, 2, 0]
            );
            assert_eq!(
                all.series.iter().map(|p| p.requests).collect::<Vec<_>>(),
                [0, 1, 2, 0]
            );
            assert_eq!(
                heatmap(&ctx, 2026)
                    .unwrap()
                    .iter()
                    .map(|d| d.requests)
                    .sum::<u64>(),
                1
            );
            let days = heatmap(&ctx, 2027).unwrap();
            assert_eq!(days[0].date, "2027-01-01");
            assert_eq!(days[0].requests, 2);
            let report = recap(&ctx, full, RecapPeriod::Custom).unwrap();
            assert_eq!(report.busiest_day.unwrap().date, "2027-01-01");
            let hours = rhythm(&ctx, full).unwrap();
            assert_eq!(
                hours
                    .iter()
                    .find(|h| h.weekday == 4 && h.hour == 0)
                    .unwrap()
                    .requests,
                1
            );
        }
    }
    f.settings.statistics_time_zone = None;
    let after = overview(&f.ctx(now), full).unwrap();
    assert_eq!(before, after);
}

#[test]
fn daylight_saving_and_partial_utc_hours_use_actual_local_midnights() {
    let mut f = Fixture::new();
    for (zone, start, hours) in [
        ("America/Los_Angeles", "2026-03-08T08:00:00Z", 23),
        ("America/Los_Angeles", "2026-11-01T07:00:00Z", 25),
        ("Asia/Kathmandu", "2026-12-20T18:15:00Z", 24),
    ] {
        let t = ms(start);
        f.settings.statistics_time_zone = Some(zone.into());
        f.store
            .insert_events(vec![
                event(&format!("{start}-before"), t - 1, Harness::Claude, None, 1.),
                event(start, t, Harness::Claude, None, 2.),
            ])
            .unwrap();
        let ctx = f.ctx(t + HOUR);
        let cal = ReportCalendar::for_settings(ctx.settings);
        assert_eq!(cal.day_start(t + hours * HOUR - 1).unwrap(), t);
        assert_eq!(cal.day_start(t + hours * HOUR).unwrap(), t + hours * HOUR);
        let report = overview(&ctx, range(t, t + hours * HOUR)).unwrap();
        assert_eq!(report.requests, 1);
        assert_eq!(report.series.len(), hours as usize);
        let daily = overview(&ctx, range(t - DAY, t + hours * HOUR + DAY)).unwrap();
        assert_eq!(
            daily.series.iter().map(|p| p.requests).collect::<Vec<_>>(),
            [1, 1, 0]
        );
    }
}

#[test]
fn archived_and_retained_requests_are_counted_once() {
    let mut f = Fixture::new();
    let t = ms("2026-01-20T16:00:00Z");
    f.store
        .insert_events(vec![
            event("old", t - 1, Harness::Claude, None, 1.),
            event("new", t, Harness::Claude, None, 2.),
        ])
        .unwrap();
    f.store.prune_events_before(t).unwrap();
    f.settings.statistics_time_zone = Some("Asia/Shanghai".into());
    let ctx = f.ctx(t + HOUR);
    let report = overview(&ctx, range(t - 2 * DAY, t + 2 * DAY)).unwrap();
    assert_eq!(report.requests, 2);
    assert_eq!(report.cost_usd, 3.);
    assert_eq!(
        heatmap(&ctx, 2026)
            .unwrap()
            .iter()
            .map(|d| d.requests)
            .sum::<u64>(),
        2
    );
}

#[test]
fn reporting_read_budget() {
    let mut f = Fixture::new();
    f.settings.statistics_time_zone = Some("Asia/Shanghai".into());
    let t = ms("2026-12-21T16:00:00Z");
    f.store
        .insert_events(
            (0..720)
                .map(|i| event(&i.to_string(), t - i * HOUR, Harness::Claude, None, 1.))
                .collect(),
        )
        .unwrap();
    let ctx = f.ctx(t + HOUR);
    let period = range(t - 29 * DAY, t + DAY);
    let check = || overview(&ctx, period).unwrap();
    assert_eq!(check().requests, 697);
    live(&ctx).unwrap();
    let start = std::time::Instant::now();
    for _ in 0..20 {
        std::hint::black_box(check());
    }
    let overview = start.elapsed() / 20;
    let start = std::time::Instant::now();
    for _ in 0..100 {
        std::hint::black_box(live(&ctx).unwrap());
    }
    eprintln!(
        "720 synthetic rows: overview={overview:?}, live={:?}",
        start.elapsed() / 100
    );
}
