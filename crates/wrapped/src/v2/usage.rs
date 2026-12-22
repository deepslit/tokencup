use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{Datelike, Days, NaiveDate, Timelike};
use serde::{Deserialize, Serialize};
use tokencup_insights::{breakdown, model_days, overview, series, Ctx, ModelDays};
use tokencup_model::{
    BreakdownBy, DayHighlight, SeriesBucket, TimeRange, UsagePoint, WrappedConcurrency,
    WrappedModel, WrappedMoney, WrappedMonth, YearWrapped,
};
use tokencup_store::{wrapped::SessionKey, StoreResult};

use super::{share, MINUTE};
use crate::text::mask_secrets;

#[derive(Default)]
pub(super) struct Requests {
    minute: Option<i64>,
    sessions: HashSet<SessionKey>,
    active_minutes: u64,
    multi_minutes: u64,
    peak: Option<(usize, Reverse<i64>)>,
    night_minute: bool,
    day: Option<NaiveDate>,
    pub(super) edges: HashMap<String, ModelEdges>,
    night_requests: u64,
    pub(super) native_requests: u64,
    pub(super) native_harnesses: HashSet<tokencup_model::Harness>,
    pub(super) model_spans: HashMap<String, (i64, i64)>,
}

impl Requests {
    pub(super) fn record(
        &mut self,
        session: SessionKey,
        ms: i64,
        model: String,
        imported: bool,
        calendar: &tokencup_insights::ReportCalendar,
    ) {
        if imported {
            return;
        }
        let model = if model.ends_with(']') {
            tokencup_model::ServiceTier::base_key(&model)
        } else {
            model
        };
        self.native_requests += 1;
        self.native_harnesses.insert(session.0);
        let minute = ms.div_euclid(MINUTE) * MINUTE;
        if self.minute != Some(minute) {
            self.finish_minute();
            self.minute = Some(minute);
            // Requests arrive ordered. Convert once per active minute, even
            // when many sessions are issuing requests in that same minute.
            let local = calendar.wall_time(ms);
            self.day = local.map(|t| t.date());
            self.night_minute = local.is_some_and(|time| !(6..22).contains(&time.hour()));
        }
        // Count both boundary days in this same ordered pass. This avoids
        // up to sixteen more day scans for the eight featured models.
        if let Some(day) = self.day.map(|d| d.num_days_from_ce()) {
            let edges = self.edges.entry(model.clone()).or_insert(ModelEdges {
                first: day,
                last: day,
                first_count: 0,
                last_count: 0,
            });
            if day == edges.first {
                edges.first_count += 1;
            }
            if day != edges.last {
                edges.last = day;
                edges.last_count = 0;
            }
            edges.last_count += 1;
        }
        self.model_spans.entry(model).or_insert((ms, ms)).1 = ms;
        self.night_requests += u64::from(self.night_minute);
        self.sessions.insert(session);
    }

    pub(super) fn night_share(&self) -> Option<f64> {
        share(self.night_requests, self.native_requests)
    }

    fn finish_minute(&mut self) {
        if let Some(minute) = self.minute {
            self.active_minutes += 1;
            self.multi_minutes += u64::from(self.sessions.len() >= 2);
            self.peak = self.peak.max(Some((self.sessions.len(), Reverse(minute))));
            self.sessions.clear();
        }
    }

    pub(super) fn concurrency(&mut self) -> Option<WrappedConcurrency> {
        self.finish_minute();
        let (peak, Reverse(minute)) = self.peak?;
        Some(WrappedConcurrency {
            peak_sessions: peak.try_into().unwrap_or(u32::MAX),
            peak_ms: Some(minute),
            multi_share: share(self.multi_minutes, self.active_minutes)?,
        })
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct ModelEdges {
    first: i32,
    last: i32,
    first_count: u64,
    last_count: u64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct LocalUsage {
    #[serde(default)]
    pub(super) edges: HashMap<String, ModelEdges>,
    pub(super) lines: [u64; 12],
    pub(crate) model_spans: HashMap<String, (i64, i64)>,
}

#[derive(Default)]
struct Totals {
    cost: f64,
    tokens: u64,
    requests: u64,
}

impl Totals {
    fn add(&mut self, point: &UsagePoint) {
        self.cost += point.cost_usd;
        self.tokens += point.tokens.total();
        self.requests += point.requests;
    }

    fn highlight(&self, date: NaiveDate) -> DayHighlight {
        DayHighlight {
            date: date.to_string(),
            cost_usd: self.cost,
            tokens: self.tokens,
            requests: self.requests,
        }
    }
}

fn model_use_ms(
    ctx: &Ctx<'_>,
    model: &str,
    points: &[UsagePoint],
    index: usize,
    local_ms: Option<i64>,
    edges: Option<&ModelEdges>,
    range: TimeRange,
) -> StoreResult<i64> {
    let calendar = tokencup_insights::ReportCalendar::for_settings(ctx.settings);
    let date = |ms| calendar.wall_time(ms).map(|d| d.date());
    let day = &points[index];
    if let Some(ms) = local_ms.filter(|&ms| date(ms) == date(day.start_ms)) {
        let bounds = TimeRange {
            from_ms: day.start_ms,
            to_ms: points
                .get(index + 1)
                .map_or(range.to_ms, |day| day.start_ms),
        };
        let count = match edges {
            Some(edge) if Some(edge.first) == date(ms).map(|d| d.num_days_from_ce()) => {
                edge.first_count
            }
            Some(edge) if Some(edge.last) == date(ms).map(|d| d.num_days_from_ce()) => {
                edge.last_count
            }
            // A report produced by an older version may be refreshed for peers.
            _ => ctx.store.wrapped_model_requests(model, bounds)?,
        };
        if count == day.requests {
            return Ok(ms);
        }
    }
    // Synced and archived daily usage has calendar dates without exact timestamps.
    Ok(day.start_ms)
}

pub(crate) fn populate_scoped(
    ctx: &Ctx<'_>,
    report: &mut YearWrapped,
    local: &LocalUsage,
) -> StoreResult<()> {
    let calendar = tokencup_insights::ReportCalendar::for_settings(ctx.settings);
    let local_date = |ms| calendar.wall_time(ms).map(|d| d.date());
    let range = report.recap.range;
    let daily = series(ctx, range, SeriesBucket::Day, None)?;
    let mut models = Vec::new();
    for ModelDays { row, days: points } in model_days(ctx, range)?.into_iter().take(8) {
        let mut used = points
            .iter()
            .enumerate()
            .filter(|(_, point)| point.requests > 0);
        let (first_used_ms, last_used_ms) = if let Some((first, _)) = used.next() {
            let last = used.next_back().map_or(first, |(index, _)| index);
            let span = local.model_spans.get(&row.key);
            let edges = local.edges.get(&row.key);
            (
                model_use_ms(
                    ctx,
                    &row.key,
                    &points,
                    first,
                    span.map(|&(ms, _)| ms),
                    edges,
                    range,
                )?,
                model_use_ms(
                    ctx,
                    &row.key,
                    &points,
                    last,
                    span.map(|&(_, ms)| ms),
                    edges,
                    range,
                )?,
            )
        } else {
            (range.from_ms, range.from_ms)
        };
        models.push(WrappedModel {
            model: row.key,
            harnesses: row.harnesses,
            requests: row.requests,
            cost_usd: row.cost_usd,
            output_tokens: row.tokens.output,
            speed: row.speed,
            first_used_ms,
            last_used_ms,
        });
    }
    report.models = (!models.is_empty()).then_some(models);

    let mut months: Vec<_> = local
        .lines
        .iter()
        .enumerate()
        .map(|(month, &lines_added)| WrappedMonth {
            month: month as u8 + 1,
            requests: 0,
            cost_usd: 0.0,
            tokens: 0,
            lines_added,
        })
        .collect();
    let mut weeks = BTreeMap::<NaiveDate, Totals>::new();
    let mut weekend_requests = 0;
    let mut priciest = None;
    let mut active_days = 0;
    let mut longest_streak = 0;
    let mut streak = 0;
    let mut last = None::<NaiveDate>;
    for day in daily.points.iter().filter(|point| point.requests > 0) {
        let Some(date) = local_date(day.start_ms) else {
            continue;
        };
        let month = &mut months[date.month0() as usize];
        month.requests += day.requests;
        month.cost_usd += day.cost_usd;
        month.tokens += day.tokens.total();

        active_days += 1;
        streak = if last.and_then(|date| date.succ_opt()) == Some(date) {
            streak + 1
        } else {
            1
        };
        longest_streak = longest_streak.max(streak);
        last = Some(date);
        if active_days == 1 && report.recap.first_event_ms.and_then(local_date) != Some(date) {
            report.recap.first_event_ms = Some(day.start_ms);
        }
        if priciest.is_none_or(|other: &UsagePoint| {
            day.cost_usd
                .total_cmp(&other.cost_usd)
                .then_with(|| day.requests.cmp(&other.requests))
                .is_gt()
        }) {
            priciest = Some(day);
        }
        let weekday = date.weekday().num_days_from_monday();
        if weekday >= 5 {
            weekend_requests += day.requests;
        }
        if let Some(monday) = date.checked_sub_days(Days::new(weekday.into())) {
            weeks.entry(monday).or_default().add(day);
        }
    }
    report.recap.cost_usd = daily.totals.cost_usd;
    report.recap.tokens = daily.totals.tokens;
    report.recap.requests = daily.totals.requests;
    report.recap.sessions = daily.totals.sessions.try_into().unwrap_or(u32::MAX);
    report.recap.active_days = active_days;
    report.recap.longest_streak_days = longest_streak;
    report.money = if let Some(day) = priciest.filter(|day| day.cost_usd > 0.0) {
        let day_end = daily
            .points
            .iter()
            .find(|point| point.start_ms > day.start_ms)
            .map_or(range.to_ms, |point| point.start_ms);
        let day_range = TimeRange {
            from_ms: day.start_ms,
            to_ms: day_end,
        };
        // Use the same calendar date as the year series. A standalone "today"
        // breakdown otherwise substitutes each peer's own current date.
        let completed_day = Ctx {
            now_ms: ctx.now_ms.max(day_end),
            ..*ctx
        };
        let projects = breakdown(&completed_day, day_range, BreakdownBy::Project, None)?;
        Some(WrappedMoney {
            api_equivalent_usd: daily.totals.cost_usd,
            paid_usd: None,
            cache_savings_usd: overview(ctx, range)?.cache_savings_usd,
            priciest_day: local_date(day.start_ms).map(|date| DayHighlight {
                date: date.to_string(),
                cost_usd: day.cost_usd,
                tokens: day.tokens.total(),
                requests: day.requests,
            }),
            priciest_day_project: projects
                .into_iter()
                .find(|project| project.key != "__unknown__")
                .map(|project| mask_secrets(&project.label)),
        })
    } else {
        None
    };
    report.busiest_week = weeks
        .iter()
        .max_by(|(a_date, a), (b_date, b)| {
            a.cost
                .total_cmp(&b.cost)
                .then_with(|| a.requests.cmp(&b.requests))
                .then_with(|| b_date.cmp(a_date))
        })
        .map(|(&monday, week)| week.highlight(monday));
    report.weekend_share = share(weekend_requests, daily.totals.requests);
    report.months = Some(months);
    let peers = ctx.store.peer_summaries()?;
    let peers_with_usage = peers
        .values()
        .filter(|peer| !peer.days.is_empty() || !peer.sessions.is_empty())
        .count();
    report.devices = Some(1u32.saturating_add(peers_with_usage.try_into().unwrap_or(u32::MAX)));
    Ok(())
}
