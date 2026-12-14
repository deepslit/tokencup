use std::collections::HashMap;
use std::time::{Duration, Instant};

use tokencup_model::{Harness, QuotaSnapshot, QuotaWindowKind};

use super::Account;

const INTERVAL: Duration = Duration::from_secs(15 * 60);
const BEFORE_RESET_MS: i64 = 30 * 60 * 1_000;

#[derive(Default)]
pub(super) struct Schedule(HashMap<Harness, Activity>);

#[derive(Default)]
struct Activity {
    usage_ms: Option<i64>,
    last_attempt: Option<Instant>,
    last_reading_ms: Option<i64>,
    weekly: HashMap<Account, Vec<(i64, i64)>>,
}

impl Schedule {
    pub(super) fn collected(&mut self, harness: Harness, usage_ms: i64) {
        let activity = self.0.entry(harness).or_default();
        activity.usage_ms = activity.usage_ms.max(Some(usage_ms));
    }

    pub(super) fn attempted(&mut self, harness: Harness, at: Instant) {
        let last = &mut self.0.entry(harness).or_default().last_attempt;
        *last = (*last).max(Some(at));
    }

    pub(super) fn reading(&mut self, snapshot: &QuotaSnapshot, at: Instant) {
        let harness = snapshot.harness;
        self.attempted(harness, at);
        if snapshot.error.is_some() {
            return;
        }
        let activity = self.0.entry(harness).or_default();
        let read = snapshot.fetched_ms;
        activity.last_reading_ms = activity.last_reading_ms.max(Some(read));
        let weekly = snapshot
            .windows
            .iter()
            .filter_map(|window| {
                if window.window_minutes != Some(10_080)
                    && !matches!(
                        window.kind,
                        QuotaWindowKind::Weekly
                            | QuotaWindowKind::WeeklyOpus
                            | QuotaWindowKind::WeeklySonnet
                    )
                {
                    return None;
                }
                let reset = window.resets_at_ms?;
                if reset.saturating_sub(read) <= BEFORE_RESET_MS {
                    return None;
                }
                let span = i64::from(window.window_minutes.unwrap_or(7 * 24 * 60)) * 60_000;
                Some((reset.saturating_sub(span), reset))
            })
            .collect::<Vec<_>>();
        let key = Account::of(snapshot);
        if weekly.is_empty() {
            activity.weekly.remove(&key);
        } else {
            activity.weekly.insert(key, weekly);
        }
    }

    pub(super) fn restore(&mut self, snapshot: &QuotaSnapshot, now: Instant, wall: i64) {
        let age = Duration::from_millis(wall.saturating_sub(snapshot.fetched_ms).max(0) as u64);
        if let Some(at) = now.checked_sub(age.min(INTERVAL)) {
            self.reading(snapshot, at);
        }
    }

    pub(super) fn deadlines(
        &self,
        now: Instant,
        wall: i64,
    ) -> impl Iterator<Item = (Harness, Instant)> + '_ {
        self.0.iter().filter_map(move |(harness, activity)| {
            activity.due(now, wall).map(|due| (*harness, due))
        })
    }
}

impl Activity {
    fn due(&self, now: Instant, wall: i64) -> Option<Instant> {
        let usage = self.usage_ms?;
        let floor = self
            .last_attempt
            .map_or(now, |last| last + INTERVAL)
            .max(now);
        if self.last_reading_ms.is_none_or(|last| usage > last) {
            return Some(floor);
        }
        self.weekly
            .values()
            .flatten()
            .filter_map(|&(start, reset)| {
                if usage < start || reset <= wall {
                    return None;
                }
                let until_start = reset
                    .saturating_sub(BEFORE_RESET_MS)
                    .saturating_sub(wall)
                    .max(0);
                let until_reset = reset.saturating_sub(wall);
                let at = now
                    .checked_add(Duration::from_millis(until_start as u64))?
                    .max(floor);
                (at - now < Duration::from_millis(until_reset as u64)).then_some(at)
            })
            .min()
    }
}

#[cfg(test)]
mod tests {
    use tokencup_model::{QuotaSource, QuotaWindow};

    use super::*;

    fn reading(harness: Harness, at: i64, reset: Option<i64>) -> QuotaSnapshot {
        QuotaSnapshot {
            harness,
            account_key: "fixture".into(),
            account_label: None,
            vendor: None,
            provider_id: None,
            plan: None,
            source: QuotaSource::Api,
            fetched_ms: at,
            windows: reset
                .into_iter()
                .map(|reset| QuotaWindow {
                    kind: QuotaWindowKind::Weekly,
                    label: String::new(),
                    used_percent: 5.0,
                    resets_at_ms: Some(reset),
                    window_minutes: Some(10_080),
                    scope: None,
                })
                .collect(),
            credits_usd: None,
            error: None,
        }
    }

    #[test]
    fn hidden_only_fetches_used_harnesses_four_times_per_active_hour() {
        let start = Instant::now();
        let mut schedule = Schedule::default();
        schedule.reading(&reading(Harness::Codex, 0, None), start);
        let mut polls = Vec::new();
        for minutes in 0..120 {
            let now = start + Duration::from_secs(minutes * 60);
            let wall = minutes as i64 * 60_000;
            if minutes < 60 {
                schedule.collected(Harness::Claude, wall);
            }
            let ready: Vec<_> = schedule
                .deadlines(now, wall)
                .filter_map(|(harness, at)| (at <= now).then_some(harness))
                .collect();
            for harness in ready {
                assert_eq!(harness, Harness::Claude);
                schedule.reading(&reading(harness, wall, None), now);
                polls.push(minutes);
            }
        }
        assert_eq!(polls, [0, 15, 30, 45, 60]);
        let end = start + Duration::from_secs(7_200);
        assert_eq!(schedule.deadlines(end, 7_200_000).count(), 0);
        println!("mock calls first active hour=4 after pending reading=0");
    }

    #[test]
    fn a_used_week_gets_one_pre_reset_reading_even_if_usage_was_already_read() {
        let start = Instant::now();
        let mut schedule = Schedule::default();
        let reset = 3_600_000;
        let window = reading(Harness::Antigravity, 60_000, Some(reset));
        schedule.restore(&window, start, 60_000);
        assert_eq!(schedule.deadlines(start, 60_000).count(), 0);
        schedule.collected(Harness::Antigravity, 30_000);
        let due = start + Duration::from_secs(1_740);
        assert_eq!(
            schedule.deadlines(start, 60_000).next(),
            Some((Harness::Antigravity, due))
        );
        schedule.reading(&reading(Harness::Antigravity, 1_800_000, Some(reset)), due);
        assert_eq!(schedule.deadlines(due, 1_800_000).count(), 0);
    }
}
