use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;
use tokencup_insights::{settings, Ctx};
use tokencup_model::{AppSettings, Harness, LiveStats, QuotaSnapshot, QuotaWindow};
use tokencup_store::quota_display::remaining_percent;
use tokencup_store::{Store, StoreResult, UsageFilter};

use crate::state::{now_ms, AppState, QUOTA_UPDATED};
use crate::windows;

const ALERTS_KEY: &str = "notification_periods";
const UPDATE_INTERVAL: Duration = Duration::from_secs(1);
const AGING_INTERVAL: Duration = Duration::from_secs(5);
const IDLE_INTERVAL: Duration = Duration::from_secs(60);
const SUBSCRIPTION_INTERVAL: Duration = Duration::from_secs(15);
const TRAY_INTERVAL: Duration = Duration::from_secs(30);

struct MarkStopped<'a>(&'a AtomicBool);

impl Drop for MarkStopped<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn usage_ages(live: &LiveStats) -> bool {
    // Requests contributing to speed are also counted as active sessions.
    live.active_sessions > 0 || live.tokens_per_sec_series.iter().any(|&speed| speed > 0.0)
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct Dedupe {
    quota: BTreeMap<String, Option<i64>>,
    daily: Option<NaiveDate>,
    monthly: Option<NaiveDate>,
}

#[derive(Clone, Copy)]
enum BudgetPeriod {
    Daily,
    Monthly,
}

impl Dedupe {
    fn quota_alerts(
        &mut self,
        snapshots: &[QuotaSnapshot],
        threshold: u8,
        now: i64,
        language: &str,
    ) -> Vec<String> {
        let mut alerts = Vec::new();
        for snapshot in snapshots.iter().filter(|snapshot| snapshot.error.is_none()) {
            for window in &snapshot.windows {
                if window.resets_at_ms.is_some_and(|reset| reset <= now) {
                    continue;
                }
                let key = format!(
                    "{}:{}:{:?}:{}",
                    snapshot.harness.as_str(),
                    snapshot.account_key,
                    window.kind,
                    window.label
                );
                if window.used_percent < f64::from(threshold) {
                    if window.resets_at_ms.is_none() {
                        self.quota.remove(&key);
                    }
                    continue;
                }
                if self.quota.get(&key) != Some(&window.resets_at_ms) {
                    self.quota.insert(key, window.resets_at_ms);
                    alerts.push(quota_alert_text(snapshot.harness, window, now, language));
                }
            }
        }
        alerts
    }

    fn budget_alert(
        seen: &mut Option<NaiveDate>,
        period: NaiveDate,
        limit: Option<f64>,
        cost: f64,
        cadence: BudgetPeriod,
        language: &str,
    ) -> Option<String> {
        let limit = limit.filter(|limit| cost > *limit && *limit >= 0.0)?;
        if *seen == Some(period) {
            return None;
        }
        *seen = Some(period);
        if language.starts_with("zh") {
            let label = match cadence {
                BudgetPeriod::Daily => "今日",
                BudgetPeriod::Monthly => "本月",
            };
            Some(format!(
                "本机{label}用量已超预算。已使用 ${cost:.2}，预算 ${limit:.2}。"
            ))
        } else {
            let label = match cadence {
                BudgetPeriod::Daily => "Daily",
                BudgetPeriod::Monthly => "Monthly",
            };
            Some(format!(
                "{label} budget exceeded. Usage on this device is ${cost:.2} against ${limit:.2}."
            ))
        }
    }
}

fn quota_alert_text(harness: Harness, window: &QuotaWindow, now: i64, language: &str) -> String {
    let name = harness.display_name();
    let left = remaining_percent(window.used_percent);
    let minutes = window
        .resets_at_ms
        .map(|reset| (reset.saturating_sub(now).max(0) as u64).div_ceil(60_000));
    if language.starts_with("zh") {
        let label = match window.label.as_str() {
            "3h" => "3 小时".to_owned(),
            "5h" => "5 小时".to_owned(),
            "Daily" => "每日".to_owned(),
            "Weekly" => "每周".to_owned(),
            "Monthly" => "每月".to_owned(),
            label => {
                if let Some(scope) = label.strip_suffix(" weekly") {
                    format!("{scope} 每周")
                } else if let Some(scope) = label.strip_suffix(" 5h") {
                    format!("{scope} 5 小时")
                } else {
                    label.to_owned()
                }
            }
        };
        let mut text = if left == 0 {
            format!("{name} {label}额度已用完")
        } else {
            format!("{name} {label}额度只剩 {left}%")
        };
        if let Some(minutes) = minutes {
            let duration = if minutes < 60 {
                format!("{minutes}分")
            } else {
                format!("{}小时{}分", minutes / 60, minutes % 60)
            };
            let action = if left == 0 { "恢复" } else { "重置" };
            text.push_str(&format!("，⟳ {duration}后{action}"));
        }
        text
    } else {
        let label = &window.label;
        let mut text = if left == 0 {
            format!("{name} {label}: used up")
        } else {
            format!("{name} {label}: {left}% left")
        };
        if let Some(minutes) = minutes {
            let duration = if minutes < 60 {
                format!("{minutes}m")
            } else {
                format!("{}h{:02}m", minutes / 60, minutes % 60)
            };
            let action = if left == 0 { "back" } else { "resets" };
            text.push_str(&format!(", {action} in {duration}"));
        }
        text
    }
}

fn alert_state(
    reader: &Store,
    mut dedupe: Dedupe,
    prefs: &AppSettings,
    today: NaiveDate,
    now: i64,
) -> StoreResult<(Dedupe, Vec<String>, Option<i64>)> {
    let quotas = reader.latest_quota_per_account()?;
    let reset = quotas
        .iter()
        .flat_map(|quota| &quota.windows)
        .filter_map(|window| window.resets_at_ms)
        .filter(|reset| *reset > now)
        .min();
    let mut alerts = dedupe.quota_alerts(&quotas, prefs.quota_alert_percent, now, &prefs.language);
    if prefs.budget_daily_usd.is_some() || prefs.budget_monthly_usd.is_some() {
        let month = today.with_day(1).unwrap_or(today);
        let today_key = today.to_string();
        let cost = |date: NaiveDate| {
            if prefs.statistics_time_zone.is_some() {
                let cal = tokencup_insights::ReportCalendar::for_settings(prefs);
                let mut cost = 0.;
                reader.analytics_usage(
                    tokencup_model::TimeRange {
                        from_ms: cal.start_of_date(date),
                        to_ms: now.saturating_add(1),
                    },
                    UsageFilter::default(),
                    None,
                    |_, _, _, total| cost += total.cost_usd,
                )?;
                return Ok(cost);
            }
            let first = &date.to_string();
            reader
                .rollup_usage_totals(first, &today_key, UsageFilter::default())
                .map(|(_, cost, _)| cost)
        };
        if prefs.budget_daily_usd.is_some() {
            alerts.extend(Dedupe::budget_alert(
                &mut dedupe.daily,
                today,
                prefs.budget_daily_usd,
                cost(today)?,
                BudgetPeriod::Daily,
                &prefs.language,
            ));
        }
        if prefs.budget_monthly_usd.is_some() {
            alerts.extend(Dedupe::budget_alert(
                &mut dedupe.monthly,
                month,
                prefs.budget_monthly_usd,
                cost(month)?,
                BudgetPeriod::Monthly,
                &prefs.language,
            ));
        }
    }
    Ok((dedupe, alerts, reset))
}

fn check_alerts(
    state: &AppState,
    reader: &Store,
    prefs: &AppSettings,
    today: NaiveDate,
    now: i64,
    notify: &mut impl FnMut(String),
) -> StoreResult<(bool, Option<i64>)> {
    let (changed, dedupe, alerts, reset) = reader.read_snapshot(|| {
        let previous = reader.kv_get::<Dedupe>(ALERTS_KEY)?.unwrap_or_default();
        let (dedupe, alerts, reset) = alert_state(reader, previous.clone(), prefs, today, now)?;
        Ok((dedupe != previous, dedupe, alerts, reset))
    })?;
    if changed {
        let Ok(mut writer) = state.writer.try_lock() else {
            return Ok((false, reset));
        };
        writer.kv_set(ALERTS_KEY, &dedupe)?;
    }
    alerts.into_iter().for_each(notify);
    Ok((true, reset))
}

fn until_ms(instant: Instant, now: i64, due: i64) -> Instant {
    let wait = due.saturating_sub(now).max(0) as u64;
    // Calendar deadlines are within a day. Clamp malformed far-future resets.
    instant + Duration::from_millis(wait.min(86_400_000))
}

fn day_start(day: NaiveDate) -> Option<i64> {
    Some(
        day.and_hms_opt(0, 0, 0)?
            .and_local_timezone(Local)
            .earliest()?
            .timestamp_millis(),
    )
}

pub fn run(app: AppHandle, updates: Receiver<()>) {
    let state = app.state::<AppState>();
    run_loop(
        &state,
        updates,
        |text| {
            let handle = app.clone();
            let _ = app.run_on_main_thread(move || windows::set_tray_text(&handle, &text));
        },
        |alert| {
            if app
                .notification()
                .builder()
                .title("Tokencup")
                .body(alert)
                .show()
                .is_err()
            {
                log::warn!("Could not display a budget or quota notification");
            }
        },
        || {
            let _cpu = crate::cpu::measure("event_emit");
            let _ = app.emit(QUOTA_UPDATED, ());
        },
    );
}

pub(super) fn run_loop(
    state: &AppState,
    updates: Receiver<()>,
    mut set_tray: impl FnMut(String),
    mut notify: impl FnMut(String),
    mut quota_changed: impl FnMut(),
) {
    let _stopped = MarkStopped(&state.metrics_stopped);
    let Ok(reader) = Store::open_read_only(&state.db) else {
        log::warn!("Live metrics could not open the database");
        return;
    };
    let mut live_pending = false;
    let mut alerts_due = true;
    let mut last_day = None;
    let mut calendar_revision = None;
    let mut calendar = None;
    let mut current: Option<LiveStats> = None;
    let mut last_tray = String::new();
    let mut last_update = Instant::now();
    let mut last_live_update = last_update;
    let mut last_subscription_check = None;
    let mut next_subscription_check = last_update;
    let mut visible_before = false;
    let mut alert_reset = None;
    let mut tray_reset = None;
    let mut tray_pending = true;
    let mut tray_allowed = last_update;
    let mut speed_pending = !reader.speed_histograms_ready().unwrap_or(false);
    let mut requests_pending = !reader.request_index_ready().unwrap_or(false);
    let mut read_repair_due = (speed_pending || requests_pending).then_some(last_update);
    let mut rejected_speeds = 0;
    while !state.metrics_stopped.load(Ordering::Acquire) {
        let instant = Instant::now();
        if state.metrics_dirty.load(Ordering::Acquire) && visible_before && state.is_usage_visible()
        {
            std::thread::sleep((last_update + UPDATE_INTERVAL).saturating_duration_since(instant));
        }
        let cpu = crate::cpu::measure("metrics");
        // The one-slot channel wakes us. Consume dirtiness separately so all
        // notifications coalesced before this pass are covered by its read.
        let _ = updates.try_recv();
        // Cover the gap between consuming the dirty flag and publishing the
        // cache. Otherwise the last event of a burst can leave a stale zero.
        state.refreshing_live.store(true, Ordering::Release);
        let dirty = state.metrics_dirty.swap(false, Ordering::AcqRel);
        let visible = state.is_usage_visible();
        let became_visible = visible && !visible_before;
        let instant = Instant::now();
        let now = now_ms();
        let revision = state.settings_revision();
        if calendar_revision != Some(revision) {
            if let Ok(prefs) = state.cached_settings(&reader) {
                calendar = prefs
                    .statistics_time_zone
                    .as_ref()
                    .map(|_| tokencup_insights::ReportCalendar::for_settings(&prefs));
                calendar_revision = Some(revision);
            }
        }
        let today = calendar
            .as_ref()
            .and_then(|cal| cal.wall_time(now))
            .map_or_else(|| Local::now().date_naive(), |t| t.date());
        let midnight_for = |date| {
            calendar
                .as_ref()
                .map(|cal| cal.start_of_date(date))
                .or_else(|| day_start(date))
        };
        if visible_before && !visible {
            current = None;
            live_pending = false;
            let _ = reader.release_cached_pages();
        }
        visible_before = visible;
        if visible && read_repair_due.is_some_and(|due| instant >= due) {
            let _cpu = crate::cpu::measure("metrics_index_repair");
            let deadline = Instant::now() + Duration::from_millis(25);
            if requests_pending {
                if let Ok(mut writer) = state.writer.try_lock() {
                    match writer.backfill_request_index() {
                        Ok(done) => requests_pending = !done,
                        Err(_) => {
                            log::warn!("Could not backfill the request index");
                            requests_pending = false;
                        }
                    }
                }
            }
            let mut timings_changed = false;
            for _ in 0..8 {
                if !speed_pending || Instant::now() >= deadline {
                    break;
                }
                let Ok(mut writer) = state.writer.try_lock() else {
                    break;
                };
                match writer.rebuild_speed_histograms_day() {
                    Ok(done) => {
                        timings_changed = true;
                        speed_pending = !done;
                    }
                    Err(_) => {
                        log::warn!("Could not refresh output speed histograms");
                        speed_pending = false;
                        break;
                    }
                }
            }
            if timings_changed {
                state.analytics.invalidate();
            }
            read_repair_due =
                (speed_pending || requests_pending).then_some(instant + UPDATE_INTERVAL);
        }
        let day_changed = last_day != Some(today);
        alerts_due |= dirty || day_changed || alert_reset.is_some_and(|reset| reset <= now);
        tray_pending |= dirty || day_changed || tray_reset.is_some_and(|reset| reset <= now);
        let check_tray = !visible && tray_pending && instant >= tray_allowed;

        let mut subscribers_changed = false;
        if visible {
            if dirty {
                if let Some(last) = last_subscription_check {
                    next_subscription_check =
                        next_subscription_check.min(last + SUBSCRIPTION_INTERVAL);
                }
            }
            if became_visible || instant >= next_subscription_check {
                let _cpu = crate::cpu::measure("subscription_usage");
                last_subscription_check = Some(instant);
                next_subscription_check = instant + IDLE_INTERVAL;
                match state.subscription_usage.refresh_if_due(&reader, now) {
                    Ok(changed) => subscribers_changed = changed,
                    Err(_) => log::warn!("Could not refresh subscription usage"),
                }
            }
        }
        let live_aging = current
            .as_ref()
            .is_some_and(|live| usage_ages(live) && instant >= last_live_update + AGING_INTERVAL);
        let reset_due = current.as_ref().is_some_and(|live| {
            live.tightest_quota
                .as_ref()
                .and_then(|quota| quota.resets_at_ms)
                .is_some_and(|reset| reset < now)
                || live
                    .last_event_ms
                    .is_some_and(|event| live.ts_ms < event && event <= now)
        });
        let refresh_live = visible
            && (became_visible
                || dirty
                || day_changed
                || reset_due
                || current.is_none()
                || live_pending
                || subscribers_changed);
        let update_live = refresh_live || (visible && live_aging);
        live_pending |= update_live;
        if update_live || alerts_due || check_tray {
            last_update = instant;
            last_day = Some(today);
            match settings::load(&reader) {
                Ok(prefs) => {
                    let ctx = Ctx {
                        store: &reader,
                        now_ms: now,
                        settings: &prefs,
                    };
                    if update_live {
                        let next =
                            if let Some(previous) = current.as_ref().filter(|_| !refresh_live) {
                                let mut live = previous.clone();
                                live.ts_ms = now;
                                tokencup_insights::refresh_recent_live(&reader, now, &mut live)
                                    .and_then(|speeds| {
                                        live.tightest_quota =
                                            state.subscription_usage.tightest_local(&ctx)?;
                                        Ok((live, speeds))
                                    })
                            } else {
                                state.subscription_usage.live_local_with_speeds(&ctx)
                            };
                        match next {
                            Ok((live, speeds)) => {
                                if speeds.rejected() != rejected_speeds {
                                    rejected_speeds = speeds.rejected();
                                    if rejected_speeds > 0 {
                                        log::debug!("Rejected {rejected_speeds} implausible output speed samples in the last five minutes");
                                    }
                                }
                                let title = windows::tray_text(
                                    live.today_cost_usd,
                                    live.tightest_quota.as_ref(),
                                );
                                if title != last_tray {
                                    set_tray(title.clone());
                                    last_tray = title;
                                }
                                if let Ok(mut cache) = state.live.write() {
                                    *cache = (live.clone(), speeds);
                                    state.live_ready.store(true, Ordering::Release);
                                }
                                current = Some(live);
                                last_live_update = instant;
                                live_pending = false;
                                tray_pending = false;
                            }
                            Err(_) => log::warn!("Could not query live usage"),
                        }
                    }
                    if alerts_due {
                        match check_alerts(state, &reader, &prefs, today, now, &mut notify) {
                            Ok((checked, reset)) => {
                                alerts_due = !checked;
                                alert_reset = reset;
                            }
                            Err(_) => {
                                log::warn!("Could not check budget or quota notifications");
                                alerts_due = false;
                                alert_reset = None;
                            }
                        }
                    }
                    if check_tray {
                        if let Some(midnight) = midnight_for(today) {
                            let tray = reader.read_snapshot(|| {
                                let totals =
                                    reader.live_usage_totals(tokencup_model::TimeRange {
                                        from_ms: midnight,
                                        to_ms: now.saturating_add(1),
                                    })?;
                                let quota = state.subscription_usage.tightest_local(&ctx)?;
                                Ok((totals.cost_usd, quota))
                            });
                            match tray {
                                Ok((cost, quota)) => {
                                    let title = windows::tray_text(cost, quota.as_ref());
                                    tray_reset = quota
                                        .and_then(|quota| quota.resets_at_ms)
                                        .map(|reset| reset.saturating_add(1));
                                    if title != last_tray {
                                        set_tray(title.clone());
                                        last_tray = title;
                                    }
                                }
                                Err(_) => log::warn!("Could not update tray usage"),
                            }
                        }
                        tray_allowed = instant + TRAY_INTERVAL;
                        tray_pending = false;
                    }
                }
                Err(_) => {
                    log::warn!("Could not read live usage settings");
                    alerts_due = false;
                    alert_reset = None;
                    tray_pending = false;
                    tray_reset = None;
                }
            }
        }
        state.refreshing_live.store(false, Ordering::Release);
        if subscribers_changed {
            quota_changed();
        }

        let instant = Instant::now();
        let next_day = today
            .succ_opt()
            .and_then(midnight_for)
            .map_or(instant + Duration::from_secs(60 * 60), |reset| {
                until_ms(instant, now, reset)
            });
        let mut due = next_day;
        if let Some(reset) = alert_reset {
            due = due.min(until_ms(instant, now, reset));
        }
        if alerts_due {
            due = due.min(last_update + UPDATE_INTERVAL);
        }
        if visible {
            due = due.min(next_subscription_check);
            if let Some(repair) = read_repair_due {
                due = due.min(repair);
            }
            if current.as_ref().is_some_and(usage_ages) {
                due = due.min(last_live_update + AGING_INTERVAL);
            }
            if let Some(reset) = current
                .as_ref()
                .and_then(|live| live.tightest_quota.as_ref())
                .and_then(|quota| quota.resets_at_ms)
            {
                due = due.min(until_ms(instant, now, reset.saturating_add(1)));
            }
            if live_pending || current.is_none() {
                due = due.min(last_update + UPDATE_INTERVAL);
            }
        } else if tray_pending {
            due = due.min(tray_allowed);
        } else if let Some(reset) = tray_reset {
            due = due.min(until_ms(instant, now, reset).max(tray_allowed));
        }
        let wait = if visible {
            due.max(last_update + UPDATE_INTERVAL)
        } else {
            due
        };
        drop(cpu);
        if updates.recv_timeout(wait.saturating_duration_since(Instant::now()))
            == Err(RecvTimeoutError::Disconnected)
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use tokencup_model::{
        QuotaSink, QuotaSource, QuotaWindowKind, TokenCounts, UsageEvent, UsageSink,
    };

    use super::*;

    fn fixture_event(cost_usd: Option<f64>) -> UsageEvent {
        UsageEvent {
            id: "fixture".into(),
            harness: Harness::Claude,
            session_id: "fixture".into(),
            ts_ms: now_ms(),
            model: "claude-fixture".into(),
            tokens: TokenCounts {
                output: 120,
                ..Default::default()
            },
            cwd: None,
            project_id: None,
            git_branch: None,
            cost_usd,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: Vec::new(),
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        }
    }

    #[test]
    fn recent_history_imports_do_not_light_the_live_indicator() {
        use tokencup_collector::history::{Cursor, Page, Row, Unit};

        let mut store = Store::open_in_memory().unwrap();
        let mut event = fixture_event(Some(1.0));
        event.id = "token-monitor:synthetic".into();
        event.latency_ms = Some(2_000);
        let now = event.ts_ms;
        let changes = store
            .apply_history_page(
                "token-monitor",
                Page {
                    part: "main",
                    rows: vec![Row {
                        event,
                        unit: Unit::Session { rank: 2 },
                        message_id: None,
                    }],
                    position: None,
                    skipped: 0,
                    reset: false,
                    complete: true,
                },
                &Cursor::default(),
            )
            .unwrap();
        assert!(changes.changed());
        let prefs = settings::defaults();
        let live = tokencup_insights::live(&Ctx {
            store: &store,
            now_ms: now,
            settings: &prefs,
        })
        .unwrap();
        assert_eq!(live.active_sessions, 0);
        assert_eq!(live.output_tokens_per_sec, 0.0);
        assert!(live.output_by_harness.unwrap().is_empty());
        assert!(live.session_output_tokens_per_sec.is_none());
        assert!(live.last_event_ms.is_none());
    }

    #[test]
    fn visible_reads_keep_speed_while_the_metrics_worker_is_throttled() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _workers, prefs) = AppState::open(dir.path().join("fixture.db")).unwrap();
        let reader = Store::open_read_only(&state.db).unwrap();
        state.set_usage_visible(true);
        let start = now_ms();

        // Each request completes half a second before the previous sample expires.
        // A UI read during the worker's one-second throttle must see the new sample.
        for step in 0..4 {
            let completed = start + step * 299_500;
            let mut event = fixture_event(None);
            event.id = format!("fixture-{step}");
            event.ts_ms = completed;
            event.ttft_ms = (step % 2 == 0).then_some(1_000);
            // Without a first-token time only long outputs are timed.
            let scale = if event.ttft_ms.is_some() { 1 } else { 10 };
            event.latency_ms = Some(event.ttft_ms.unwrap_or(0) + 1_000 * scale);
            event.timing_estimated = true;
            event.is_subagent = step % 2 != 0;
            event.tokens.output = (event.tokens.output + step as u64 * 10) * scale as u64;
            state
                .writer
                .lock()
                .unwrap()
                .insert_events(vec![event])
                .unwrap();
            state.invalidate_usage();

            let speed_at = |now| {
                state
                    .live_stats_at(now)
                    .unwrap()
                    .session_output_tokens_per_sec
            };
            let expected = Some(120.0 + step as f64 * 10.0);
            if step != 0 {
                assert!(speed_at(completed).is_some());
                assert!(speed_at(completed + 500).is_some());
                assert_eq!(speed_at(completed + 501), expected);
                assert_eq!(speed_at(completed + 999), expected);
            } else {
                assert_eq!(speed_at(completed), expected);
            }
            let refreshed = completed + 1_000;
            let snapshot = state
                .subscription_usage
                .live_local_with_speeds(&Ctx {
                    store: &reader,
                    now_ms: refreshed,
                    settings: &prefs,
                })
                .unwrap();
            *state.live.write().unwrap() = snapshot;
            state.live_ready.store(true, Ordering::Release);
            assert_eq!(speed_at(refreshed), expected);
        }
        assert_eq!(
            state
                .live_stats_at(start + 3 * 299_500 + 300_001)
                .unwrap()
                .session_output_tokens_per_sec,
            None,
        );
    }

    #[test]
    fn a_visible_cached_read_racing_publication_requests_a_trailing_read() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _workers, _) = AppState::open(dir.path().join("race.db")).unwrap();
        state.set_usage_visible(true);
        state.live_ready.store(true, Ordering::Release);
        state.live.write().unwrap().0.session_output_tokens_per_sec = Some(39.0);
        assert_eq!(state.live_stats().unwrap().refresh_pending, Some(true));
        state.refreshing_live.store(true, Ordering::Release);
        state.metrics_dirty.store(false, Ordering::Release);
        assert_eq!(state.live_stats().unwrap().refresh_pending, Some(true));
        state.refreshing_live.store(false, Ordering::Release);
        assert_eq!(state.live_stats().unwrap().refresh_pending, None);
        state.set_usage_visible(false);
        assert_eq!(state.live_stats().unwrap().refresh_pending, None);
    }

    #[test]
    fn hidden_metrics_deliver_budget_and_quota_alerts_without_building_live_stats() {
        let dir = tempfile::tempdir().unwrap();
        let (state, workers, mut prefs) = AppState::open(dir.path().join("fixture.db")).unwrap();
        prefs.language = "zh-CN".into();
        prefs.budget_daily_usd = Some(1.0);
        prefs.budget_monthly_usd = Some(1.0);
        settings::save(&mut state.writer.lock().unwrap(), &prefs).unwrap();
        let (ready, started) = std::sync::mpsc::channel();
        let (send, alerts) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let state = &state;
            scope.spawn(move || {
                run_loop(
                    state,
                    workers.metrics,
                    |_| {
                        let _ = ready.send(());
                    },
                    |alert| {
                        let _ = send.send(alert);
                    },
                    || {},
                )
            });
            let result = (|| {
                started.recv_timeout(Duration::from_secs(2)).ok()?;
                let now = now_ms();
                let mut writer = state.writer.lock().ok()?;
                writer.insert_events(vec![fixture_event(Some(2.0))]).ok()?;
                writer
                    .record_quota(QuotaSnapshot {
                        harness: Harness::Codex,
                        account_key: "fixture".into(),
                        account_label: None,
                        vendor: None,
                        provider_id: None,
                        plan: None,
                        source: QuotaSource::SessionLog,
                        fetched_ms: now,
                        windows: vec![QuotaWindow {
                            kind: QuotaWindowKind::FiveHour,
                            label: "5h".into(),
                            used_percent: 95.0,
                            resets_at_ms: Some(now + 60_000),
                            window_minutes: Some(300),
                            scope: None,
                        }],
                        credits_usd: None,
                        error: None,
                    })
                    .ok()?;
                drop(writer);
                state.invalidate_usage();
                let alerts = (0..3)
                    .map(|_| alerts.recv_timeout(Duration::from_secs(2)))
                    .collect::<Result<Vec<_>, _>>()
                    .ok()?;
                Some(
                    alerts
                        .iter()
                        .any(|alert| alert.starts_with("本机今日用量已超预算"))
                        && alerts
                            .iter()
                            .any(|alert| alert.starts_with("本机本月用量已超预算"))
                        && alerts.iter().any(|alert| alert.contains("额度只剩 5%")),
                )
            })();
            state.metrics_stopped.store(true, Ordering::Release);
            state.invalidate_live();
            assert_eq!(result, Some(true));
            assert!(state.live.read().unwrap().0.last_event_ms.is_none());
        });
    }

    #[test]
    fn a_panicked_metrics_worker_falls_back_to_an_inline_read() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _workers, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        state
            .writer
            .lock()
            .unwrap()
            .insert_events(vec![fixture_event(None)])
            .unwrap();
        assert_eq!(state.live_stats().unwrap().output_tokens_per_sec, 0.0);
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _stopped = MarkStopped(&state.metrics_stopped);
            panic!("synthetic worker panic");
        }));
        assert!(panic.is_err());
        assert_eq!(state.live_stats().unwrap().output_tokens_per_sec, 2.0);
    }

    #[test]
    fn quota_dedupe_survives_a_reload_and_rearms_at_the_next_reset() {
        let snapshot = |used_percent, resets_at_ms| QuotaSnapshot {
            harness: Harness::Codex,
            account_key: "fixture".into(),
            account_label: None,
            vendor: None,
            provider_id: None,
            plan: None,
            source: QuotaSource::SessionLog,
            fetched_ms: 0,
            windows: vec![QuotaWindow {
                kind: QuotaWindowKind::FiveHour,
                label: "5h".into(),
                used_percent,
                resets_at_ms,
                window_minutes: Some(300),
                scope: None,
            }],
            credits_usd: None,
            error: None,
        };
        let mut dedupe = Dedupe::default();
        assert!(dedupe
            .quota_alerts(&[snapshot(89.0, Some(100))], 90, 1, "en")
            .is_empty());
        assert_eq!(
            dedupe
                .quota_alerts(&[snapshot(90.0, Some(100))], 90, 2, "en")
                .len(),
            1
        );
        let stored = serde_json::to_string(&dedupe).unwrap();
        let mut dedupe: Dedupe = serde_json::from_str(&stored).unwrap();
        assert!(dedupe
            .quota_alerts(&[snapshot(95.0, Some(100))], 90, 3, "en")
            .is_empty());
        assert!(dedupe
            .quota_alerts(&[snapshot(99.0, Some(100))], 90, 100, "en")
            .is_empty());
        assert_eq!(
            dedupe
                .quota_alerts(&[snapshot(95.0, Some(200))], 90, 101, "en")
                .len(),
            1
        );
        assert_eq!(
            dedupe
                .quota_alerts(&[snapshot(95.0, None)], 90, 105, "en")
                .len(),
            1
        );
        assert!(dedupe
            .quota_alerts(&[snapshot(85.0, None)], 90, 106, "en")
            .is_empty());
        assert_eq!(
            dedupe
                .quota_alerts(&[snapshot(95.0, None)], 90, 107, "en")
                .len(),
            1
        );
    }

    #[test]
    fn quota_alerts_localize_remaining_time_and_exhaustion() {
        let mut window = QuotaWindow {
            kind: QuotaWindowKind::FiveHour,
            label: "5h".into(),
            used_percent: 92.0,
            resets_at_ms: Some(107 * 60_000),
            window_minutes: None,
            scope: None,
        };
        assert_eq!(
            quota_alert_text(Harness::Claude, &window, 0, "en-GB"),
            "Claude Code 5h: 8% left, resets in 1h47m"
        );
        assert_eq!(
            quota_alert_text(Harness::Claude, &window, 0, "zh-CN"),
            "Claude Code 5 小时额度只剩 8%，⟳ 1小时47分后重置"
        );
        window.used_percent = 99.6;
        assert_eq!(
            quota_alert_text(Harness::Claude, &window, 0, "en"),
            "Claude Code 5h: used up, back in 1h47m"
        );
        assert_eq!(
            quota_alert_text(Harness::Claude, &window, 0, "zh"),
            "Claude Code 5 小时额度已用完，⟳ 1小时47分后恢复"
        );
        window.label = "Opus weekly".into();
        window.resets_at_ms = Some(1);
        assert_eq!(
            quota_alert_text(Harness::Claude, &window, 0, "zh-CN"),
            "Claude Code Opus 每周额度已用完，⟳ 1分后恢复"
        );
        window.label = "5h".into();
        window.resets_at_ms = None;
        assert_eq!(
            quota_alert_text(Harness::Claude, &window, 0, "en"),
            "Claude Code 5h: used up"
        );
    }

    #[test]
    fn budgets_alert_once_per_calendar_period_when_exceeded() {
        let jan = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let feb = NaiveDate::from_ymd_opt(2026, 2, 1).unwrap();
        let mut seen = None;
        assert!(Dedupe::budget_alert(
            &mut seen,
            jan,
            Some(12.0),
            12.0,
            BudgetPeriod::Monthly,
            "en-US"
        )
        .is_none());
        let alert = Dedupe::budget_alert(
            &mut seen,
            jan,
            Some(12.0),
            13.0,
            BudgetPeriod::Monthly,
            "en-US",
        );
        assert_eq!(
            alert.as_deref(),
            Some("Monthly budget exceeded. Usage on this device is $13.00 against $12.00.")
        );
        assert!(Dedupe::budget_alert(
            &mut seen,
            jan,
            Some(5.0),
            31.0,
            BudgetPeriod::Monthly,
            "en-US"
        )
        .is_none());
        assert!(Dedupe::budget_alert(
            &mut seen,
            feb,
            Some(12.0),
            13.0,
            BudgetPeriod::Monthly,
            "en-US"
        )
        .is_some());
    }
}
