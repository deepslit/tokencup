#![allow(dead_code)] // shared by several test binaries
use std::sync::Arc;

use chrono::{Local, NaiveDate, NaiveTime};
use tokencup_insights::{settings, Ctx};
use tokencup_model::{AppSettings, Harness, Pricer, TimeRange, TokenCounts, UsageEvent, UsageSink};
use tokencup_store::Store;

pub const MINUTE: i64 = 60_000;
pub const HOUR: i64 = 60 * MINUTE;
pub const DAY: i64 = 24 * HOUR;

pub fn midnight(year: i32, month: u32, day: u32) -> i64 {
    let date = NaiveDate::from_ymd_opt(year, month, day).unwrap();
    date.and_time(NaiveTime::MIN).and_utc().timestamp_millis()
        - i64::from(Local::now().offset().local_minus_utc()) * 1_000
}

pub fn range(from_ms: i64, to_ms: i64) -> TimeRange {
    TimeRange { from_ms, to_ms }
}

pub fn event(id: &str, ts_ms: i64, harness: Harness, path: Option<&str>, cost: f64) -> UsageEvent {
    UsageEvent {
        id: id.into(),
        harness,
        session_id: id.into(),
        project_id: None,
        cwd: path.map(str::to_owned),
        git_branch: Some("main".into()),
        model: "model".into(),
        ts_ms,
        tokens: TokenCounts {
            input: 20,
            output: 60,
            cache_read: 70,
            cache_write: 5,
            cache_write_1h: 5,
            reasoning: 10,
        },
        cost_usd: Some(cost),
        latency_ms: None,
        ttft_ms: None,
        timing_estimated: false,
        tool_calls: 2,
        tool_names: vec!["search".into()],
        is_error: false,
        capture: Default::default(),
        is_subagent: false,
    }
}

struct TestPricer;

impl Pricer for TestPricer {
    fn cost_usd(&self, _: Harness, _: &str, _: &TokenCounts) -> Option<f64> {
        None
    }

    fn cache_savings_usd(&self, _: Harness, _: &str, _: &TokenCounts) -> Option<f64> {
        Some(0.25)
    }
}

pub struct Fixture {
    pub store: Store,
    pub settings: AppSettings,
    pub day: i64,
}

impl Fixture {
    pub fn new() -> Self {
        let mut store = Store::open_in_memory().unwrap();
        store.set_pricer(Arc::new(TestPricer));
        Self {
            store,
            settings: settings::defaults(),
            day: midnight(2025, 1, 6),
        }
    }

    pub fn seed_usage(&mut self) {
        let mut second = event(
            "second",
            self.day + 2 * HOUR,
            Harness::Claude,
            Some("/work/alpha"),
            3.0,
        );
        second.session_id = "shared".into();
        second.is_error = true;
        let mut next = event(
            "next",
            self.day + DAY,
            Harness::Claude,
            Some("/work/alpha"),
            5.0,
        );
        next.session_id = "shared".into();
        next.model = "next-model".into();
        self.store
            .insert_events(vec![
                event(
                    "previous",
                    self.day - 1,
                    Harness::Claude,
                    Some("/work/alpha"),
                    7.0,
                ),
                event(
                    "shared",
                    self.day,
                    Harness::Claude,
                    Some("/work/alpha"),
                    2.0,
                ),
                second,
                event("unknown", self.day + DAY - 1, Harness::Codex, None, 4.0),
                next,
                event(
                    "outside",
                    self.day + 3 * DAY + 5,
                    Harness::Codex,
                    Some("/work/beta"),
                    13.0,
                ),
            ])
            .unwrap();
    }

    pub fn ctx(&self, now_ms: i64) -> Ctx<'_> {
        Ctx {
            store: &self.store,
            now_ms,
            settings: &self.settings,
        }
    }
}

pub fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "expected {expected}, got {actual}"
    );
}
