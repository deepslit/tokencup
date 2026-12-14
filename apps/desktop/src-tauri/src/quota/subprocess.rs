use std::time::{Duration, Instant};

use tokencup_model::{Harness, QuotaSnapshot};

const MIN_INTERVAL: Duration = Duration::from_secs(5 * 60);
const IDLE_INTERVAL: Duration = Duration::from_secs(30 * 60);

#[derive(Default)]
pub(super) struct Schedule {
    pub(super) account: Option<String>,
    pub(super) stale_until: Option<Instant>,
    last_run: Option<Instant>,
    last_result: Option<Instant>,
    has_new_events: bool,
    page_opened: bool,
    resets: Vec<Instant>,
}

impl Schedule {
    pub(super) fn restore(&mut self, snapshot: &QuotaSnapshot, now: Instant, wall_ms: i64) {
        self.account = Some(snapshot.account_key.clone());
        let age = Duration::from_millis(wall_ms.saturating_sub(snapshot.fetched_ms).max(0) as u64);
        self.last_run = now.checked_sub(age.min(IDLE_INTERVAL));
        if snapshot.error.is_none() {
            self.last_result = self.last_run;
            self.set_resets(snapshot, now, wall_ms);
        }
    }

    pub(super) fn collected(&mut self, harness: Harness, at: Instant) {
        if harness == Harness::Antigravity && self.last_run.is_none_or(|last| at > last) {
            self.has_new_events = true;
        }
    }

    pub(super) fn page_opened(&mut self, now: Instant) {
        self.page_opened |= self
            .last_result
            .is_none_or(|last| now - last > MIN_INTERVAL);
    }

    pub(super) fn due(&self, now: Instant) -> Instant {
        let Some(last) = self.last_run else {
            return now;
        };
        let interval_end = last + IDLE_INTERVAL;
        let changed = if self.has_new_events || self.page_opened {
            now
        } else {
            self.resets.iter().copied().min().unwrap_or(interval_end)
        };
        changed
            .min(interval_end)
            .max(last + MIN_INTERVAL)
            .max(self.stale_until.unwrap_or(last))
    }

    pub(super) fn run(
        &mut self,
        now: Instant,
        visible: bool,
        manual: bool,
        fetch: impl FnOnce() -> Option<(Instant, QuotaSnapshot)>,
    ) -> Option<QuotaSnapshot> {
        if !visible || (!manual && self.due(now) > now) {
            return None;
        }
        self.last_run = Some(now);
        self.has_new_events = false;
        self.page_opened = false;
        // A failed attempt consumes any passed resets. Later resets can still trigger a run.
        self.resets.retain(|reset| *reset > now);
        let (completed, snapshot) = fetch()?;
        self.account = Some(snapshot.account_key.clone());
        self.stale_until = None;
        if snapshot.error.is_none() {
            self.last_result = Some(completed);
            self.set_resets(&snapshot, completed, snapshot.fetched_ms);
        }
        Some(snapshot)
    }

    fn set_resets(&mut self, snapshot: &QuotaSnapshot, now: Instant, wall_ms: i64) {
        self.resets = snapshot
            .windows
            .iter()
            .filter_map(|window| window.resets_at_ms)
            .filter(|reset| *reset > snapshot.fetched_ms)
            .filter_map(|reset| {
                now.checked_add(Duration::from_millis(
                    reset.saturating_sub(wall_ms).max(0) as u64
                ))
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use tokencup_model::{QuotaSource, QuotaWindow, QuotaWindowKind};

    use super::*;

    struct FakeRunner {
        start: Instant,
        schedule: Schedule,
        runs: Vec<u64>,
    }

    impl FakeRunner {
        fn new() -> Self {
            Self {
                start: Instant::now(),
                schedule: Schedule::default(),
                runs: Vec::new(),
            }
        }

        fn time(&self, seconds: u64) -> Instant {
            self.start + Duration::from_secs(seconds)
        }

        fn collect(&mut self, seconds: u64, harness: Harness) {
            self.schedule.collected(harness, self.time(seconds));
        }

        fn poll(&mut self, seconds: u64, visible: bool, manual: bool, resets: &[i64]) {
            let now = self.time(seconds);
            self.schedule.run(now, visible, manual, || {
                self.runs.push(seconds);
                Some((now, snapshot(seconds, resets)))
            });
        }
    }

    fn snapshot(seconds: u64, resets: &[i64]) -> QuotaSnapshot {
        QuotaSnapshot {
            harness: Harness::Antigravity,
            account_key: "fixture".into(),
            account_label: None,
            vendor: None,
            provider_id: None,
            plan: None,
            source: QuotaSource::Cli,
            fetched_ms: seconds as i64 * 1_000,
            windows: resets
                .iter()
                .map(|reset| QuotaWindow {
                    kind: QuotaWindowKind::FiveHour,
                    label: "5h".into(),
                    used_percent: 25.0,
                    resets_at_ms: Some(*reset * 1_000),
                    window_minutes: Some(300),
                    scope: None,
                })
                .collect(),
            credits_usd: None,
            error: None,
        }
    }

    #[test]
    fn visible_widget_launches_cli_twice_per_idle_hour_and_twelve_times_per_active_hour() {
        let mut idle = FakeRunner::new();
        let mut active = FakeRunner::new();
        for seconds in (0..3600).step_by(60) {
            idle.collect(seconds, Harness::Codex);
            idle.poll(seconds, true, false, &[]);
            active.collect(seconds, Harness::Antigravity);
            active.poll(seconds, true, false, &[]);
        }
        assert_eq!(idle.runs, [0, 1800]);
        assert_eq!(active.runs, (0..3600).step_by(300).collect::<Vec<_>>());
        println!(
            "CLI runs per hour idle={} active={}",
            idle.runs.len(),
            active.runs.len()
        );
    }

    #[test]
    fn new_events_and_passed_resets_wait_for_the_five_minute_floor() {
        let mut runner = FakeRunner::new();
        runner.poll(0, true, false, &[120]);
        runner.poll(299, true, false, &[]);
        runner.poll(300, true, false, &[900]);
        runner.poll(899, true, false, &[]);
        runner.poll(900, true, false, &[900]);
        runner.poll(1200, true, false, &[]);
        assert_eq!(runner.runs, [0, 300, 900]);
        runner.collect(890, Harness::Antigravity);
        runner.poll(1201, true, false, &[]);
        runner.collect(1240, Harness::Antigravity);
        runner.poll(1240, true, false, &[]);
        assert_eq!(runner.runs, [0, 300, 900, 1240]);
    }

    #[test]
    fn hidden_blocks_all_launches_and_visible_manual_refresh_bypasses_the_floor() {
        let mut runner = FakeRunner::new();
        runner.poll(0, true, false, &[120]);
        runner.poll(200, true, true, &[500]);
        runner.collect(250, Harness::Antigravity);
        runner.poll(300, false, true, &[]);
        runner.poll(1800, false, false, &[]);
        runner.poll(2100, false, false, &[]);
        assert_eq!(runner.runs, [0, 200]);
        runner.poll(2101, true, false, &[]);
        assert_eq!(runner.runs, [0, 200, 2101]);
    }

    #[test]
    fn opening_the_quotas_page_refreshes_only_an_old_result() {
        let mut runner = FakeRunner::new();
        runner.poll(0, true, false, &[]);
        runner.schedule.page_opened(runner.time(300));
        runner.poll(300, true, false, &[]);
        runner.schedule.page_opened(runner.time(301));
        runner.poll(301, true, false, &[]);
        assert_eq!(runner.runs, [0, 301]);
    }

    #[test]
    fn restart_keeps_the_cooldown_and_a_failed_reset_refresh_is_consumed() {
        let mut runner = FakeRunner::new();
        runner
            .schedule
            .restore(&snapshot(60, &[90, 900]), runner.time(120), 120_000);
        assert_eq!(runner.schedule.due(runner.time(120)), runner.time(360));
        let now = runner.time(360);
        assert!(runner
            .schedule
            .run(now, true, false, || Some((
                now,
                QuotaSnapshot {
                    error: Some("fixture failure".into()),
                    ..snapshot(360, &[])
                }
            )))
            .is_some());
        assert_eq!(runner.schedule.due(now), runner.time(900));
    }
}
