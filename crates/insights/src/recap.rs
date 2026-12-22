//! Range-based usage recaps over daily rollups and retained event detail.

use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Months, NaiveDate};
use tokencup_model::{
    Breakdown, DayHighlight, DeviceScope, Harness, NamedCount, Persona, ProjectSummary,
    RecapPeriod, RecapReport, RhythmCell, SeriesPoint, SessionQuery, SessionSummary, TimeRange,
};
use tokencup_store::{ProjectRecord, Store, StoreError, UsageFilter};

use crate::attribution::Attribution;
use crate::models::median;
use crate::peers::{peer_hour, project_record, Peers};
use crate::subscription::AVG_MONTH_DAYS;
use crate::usage::{
    attributed_buckets, event_buckets, heavy_buckets, previous_delta, top_breakdowns, Bucket,
    BucketKey, Calendar, Project, Summary, Totals, DAY, HOUR, OVERVIEW_HOURLY_LIMIT, UNKNOWN,
};
use crate::{count_u32, Ctx, Result};

const DAILY_SERIES_LIMIT: i64 = 92 * DAY;
const MIN_SPEED_SAMPLES: usize = 20;
const NIGHT_SHARE: u64 = 30; // 22:00–05:59
const EARLY_SHARE: u64 = 30; // 05:00–09:59
const WEEKEND_SHARE: u64 = 40;
const POLYGLOT_HARNESSES: usize = 4;
const POLYGLOT_SHARE: u64 = 5; // per harness
const CACHE_HIT_RATE: f64 = 0.85;
const MARATHON_SESSION_MS: i64 = 4 * HOUR;
const MARATHON_STREAK_DAYS: u32 = 14;
const SPEND_MULTIPLE: f64 = 3.0;

/// Approximate token counts with English labels, ordered largest first.
/// Consumers can translate the labels or use the counts to choose an equivalent.
pub const TOKEN_EQUIVALENCES: &[(u64, &str, &str)] = &[
    (1_400_000, "Harry Potter series", "Harry Potter series"),
    (
        270_000,
        "copy of The Three-Body Problem",
        "copies of The Three-Body Problem",
    ),
    (1_000, "Wikipedia article", "Wikipedia articles"),
];

/// Build a recap for the half-open `range`. `period` labels the report.
pub fn recap(ctx: &Ctx<'_>, range: TimeRange, period: RecapPeriod) -> Result<RecapReport> {
    recap_scoped(ctx, range, period, None)
}

pub fn recap_scoped(
    ctx: &Ctx<'_>,
    range: TimeRange,
    period: RecapPeriod,
    scope: Option<&DeviceScope>,
) -> Result<RecapReport> {
    ctx.store
        .read_snapshot(|| recap_snapshot(ctx, range, period, scope))
}

fn recap_snapshot(
    ctx: &Ctx<'_>,
    range: TimeRange,
    period: RecapPeriod,
    scope: Option<&DeviceScope>,
) -> Result<RecapReport> {
    let peers = Peers::load(ctx, scope)?;
    let calendar = Calendar::for_settings(ctx.settings);
    let width = range.to_ms.saturating_sub(range.from_ms);
    let mut detail = EventDetails::new();
    let hourly = width <= OVERVIEW_HOURLY_LIMIT;
    let mut hours = BTreeMap::<i64, Totals>::new();
    let mut scanned = None;
    let mut buckets = if peers.local {
        let mut read_details = |range, filter| {
            detail.read(
                ctx.store,
                &calendar,
                range,
                filter,
                hourly.then_some(&mut hours),
            )
        };
        if let Some(filter) = peers.attribution.as_deref() {
            for (range, filter) in filter.local_ranges(range, peers.filter()) {
                read_details(range, filter)?;
            }
            attributed_buckets(ctx.store, &calendar, range, peers.filter(), filter)?
        } else if hourly && !calendar.has_archived_days(ctx.store, range)? {
            read_details(range, peers.filter())?;
            event_buckets(ctx.store, &calendar, range, peers.filter())?
        } else {
            read_details(range, peers.filter())?;
            let complete = if peers.filter() == UsageFilter::default() {
                crate::usage::complete_recap_buckets(ctx.store, &calendar, range)?
            } else {
                None
            };
            if let Some(usage) = complete {
                scanned = Some(usage.longest);
                usage.groups
            } else {
                heavy_buckets(ctx.store, &calendar, range, peers.filter())?
            }
        }
    } else {
        BTreeMap::new()
    };
    peers.add_buckets(ctx, &calendar, range, None, &mut buckets, false)?;
    for (id, peer) in peers.iter() {
        let (rows, shift) = peers.chart_hours(peer, &calendar, range)?;
        for (row, allocations, total) in peers.usage_hours(rows, peer, &calendar) {
            let usage = peers.usage(id, &allocations, total);
            if hourly {
                hours
                    .entry(calendar.floor(row.start_ms.saturating_add(shift), HOUR))
                    .or_default()
                    .add(Totals::from_peer(usage, 0.0));
            }
            if let Some((weekday, hour)) = calendar
                .zone
                .as_ref()
                .and_then(|_| calendar.weekday_hour(row.start_ms))
                .or_else(|| peer_hour(peer, row.start_ms))
            {
                let cell = &mut detail.rhythm[usize::from(weekday) * 24 + usize::from(hour)];
                cell.requests += usage.requests;
                cell.cost_usd += usage.cost_usd;
            }
        }
    }
    let mut total = Summary::default();
    let mut harnesses = BTreeMap::<Harness, Summary<'_>>::new();
    let mut models = BTreeMap::<_, Summary<'_>>::new();
    let mut project_costs = BTreeMap::<&str, f64>::new();
    let mut days = BTreeMap::<&str, Totals>::new();

    for (key, bucket) in &buckets {
        total.add(key.harness, bucket);
        harnesses
            .entry(key.harness)
            .or_default()
            .add(key.harness, bucket);
        // Which model was used, whatever its speed.
        models
            .entry(tokencup_model::ServiceTier::base_key(&key.model))
            .or_default()
            .add(key.harness, bucket);
        if key.project_id != UNKNOWN {
            *project_costs.entry(&key.project_id).or_default() += bucket.totals.cost;
        }
        days.entry(&key.day).or_default().add(bucket.totals);
    }

    let totals = total.totals;
    let subscription_usd = subscription_cost(ctx, range, peers.attribution.as_deref());
    let (active_days, longest_streak_days, busiest_day) = day_highlights(&days)?;
    // Day recaps (≤ 48 h) get hourly buckets like `overview`.
    let series = if hourly {
        if width <= 0 {
            Vec::new()
        } else {
            (calendar.floor(range.from_ms, HOUR)..range.to_ms)
                .step_by(HOUR as usize)
                .map(|ts| hours.get(&ts).copied().unwrap_or_default().point(ts))
                .collect()
        }
    } else if width <= DAILY_SERIES_LIMIT {
        calendar.daily_series(range, &days)?
    } else {
        monthly_series(&calendar, range, &days)?
    };

    let mut records = if project_costs.is_empty() {
        Vec::new()
    } else {
        ctx.store.project_records()?
    };
    let peer_records = peers.projects();
    for &id in project_costs.keys() {
        if !records.iter().any(|rec| rec.id == id) {
            records.push(
                peer_records
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| project_record(id, id.into())),
            );
        }
    }
    let latest_night_project = detail.latest_night.as_ref().and_then(|night| {
        let id = night.project_id.as_deref()?;
        records
            .iter()
            .find(|record| record.id == id)
            .map(|record| record.name.clone())
    });
    let top_project = top_project(&calendar, range, &buckets, &project_costs, records)?;
    let longest_session = longest_session(ctx, range, &peers, scanned)?;

    let persona = PersonaMetrics {
        requests: totals.requests,
        rhythm: &detail.rhythm,
        harnesses: &harnesses,
        cache_hit_rate: totals.tokens.cache_hit_rate(),
        longest_session_ms: longest_session
            .as_ref()
            .map(session_duration)
            .unwrap_or_default(),
        longest_streak_days,
        cost_usd: totals.cost,
        subscription_usd,
    }
    .classify();
    let favorite_model = models
        .iter()
        .max_by(|(a_key, a), (b_key, b)| {
            a.totals
                .requests
                .cmp(&b.totals.requests)
                .then_with(|| b_key.cmp(a_key))
        })
        .map(|(name, _)| name.clone());

    Ok(RecapReport {
        period,
        range,
        vs_previous: previous_delta(ctx.store, &calendar, range, totals, &peers)?,
        tokens: totals.tokens,
        cost_usd: totals.cost,
        subscription_usd,
        requests: totals.requests,
        sessions: total.sessions(),
        projects: count_u32(project_costs.len() as u64),
        active_days,
        longest_streak_days,
        first_event_ms: detail.first_event_ms,
        busiest_day,
        latest_night_ms: detail.latest_night.map(|night| night.ts_ms),
        latest_night_project,
        favorite_model,
        fastest_model: fastest_model(detail.speeds),
        top_project,
        longest_session,
        top_tools: top_tools(detail.tools),
        by_harness: harness_breakdown(harnesses),
        by_model: top_breakdowns(models, str::to_owned),
        series,
        rhythm: detail.rhythm,
        persona,
        token_equivalence: token_equivalence(totals.tokens.total()),
    })
}

struct NightEvent {
    local_clock_ms: i64,
    ts_ms: i64,
    project_id: Option<String>,
}

struct EventDetails {
    first_event_ms: Option<i64>,
    latest_night: Option<NightEvent>,
    rhythm: Vec<RhythmCell>,
    tools: HashMap<String, u64>,
    speeds: HashMap<(Harness, String), Vec<(f64, u64)>>,
}

impl EventDetails {
    fn new() -> Self {
        Self {
            first_event_ms: None,
            latest_night: None,
            rhythm: (0..7)
                .flat_map(|weekday| {
                    (0..24).map(move |hour| RhythmCell {
                        weekday,
                        hour,
                        requests: 0,
                        cost_usd: 0.0,
                    })
                })
                .collect(),
            tools: HashMap::new(),
            speeds: HashMap::new(),
        }
    }

    #[cfg(test)]
    fn record(&mut self, calendar: &Calendar, row: &tokencup_store::EventRow) {
        let event = &row.event;
        self.first_event_ms.get_or_insert(event.ts_ms);
        let cell = &mut self.rhythm[usize::from(row.weekday) * 24 + usize::from(row.local_hour)];
        cell.requests += 1;
        cell.cost_usd += event.cost_usd.unwrap_or_default();

        let hour = i64::from(row.local_hour) + 24 * i64::from(row.local_hour < 6);
        let millis_in_hour = event.ts_ms - calendar.floor(event.ts_ms, HOUR);
        let local_clock_ms = hour * HOUR + millis_in_hour;
        if self.latest_night.as_ref().is_none_or(|current| {
            (local_clock_ms, event.ts_ms) > (current.local_clock_ms, current.ts_ms)
        }) {
            self.latest_night = Some(NightEvent {
                local_clock_ms,
                ts_ms: event.ts_ms,
                project_id: event.project_id.clone(),
            });
        }
        for name in &event.tool_names {
            if let Some(count) = self.tools.get_mut(name) {
                *count += 1;
            } else {
                self.tools.insert(name.clone(), 1);
            }
        }
        let timing = tokencup_store::TimingSample::new(
            event.tokens.output,
            event.ttft_ms,
            event.latency_ms,
            event.timing_estimated,
        );
        if let Some(speed) = timing.speed {
            self.speeds
                .entry((
                    event.harness,
                    tokencup_model::ServiceTier::identity(&event.model).into_owned(),
                ))
                .or_default()
                .push((speed, 1));
        }
    }

    fn read(
        &mut self,
        store: &Store,
        calendar: &Calendar,
        range: TimeRange,
        filter: UsageFilter<'_>,
        mut series: Option<&mut BTreeMap<i64, Totals>>,
    ) -> Result<()> {
        let mut first = None::<i64>;
        let mut latest = None::<(i64, i64, u8)>;
        let mut record_hour = |hour: tokencup_store::HourUsage| {
            first = Some(first.map_or(hour.first_ms, |ts| ts.min(hour.first_ms)));
            let cell =
                &mut self.rhythm[usize::from(hour.weekday) * 24 + usize::from(hour.local_hour)];
            cell.requests += hour.requests;
            cell.cost_usd += hour.cost_usd;
            if let Some(series) = series.as_deref_mut() {
                series
                    .entry(calendar.floor(hour.first_ms, HOUR))
                    .or_default()
                    .add(Totals::from_hour(&hour));
            }
            let hour_of_night = i64::from(hour.local_hour) + 24 * i64::from(hour.local_hour < 6);
            let local_clock =
                hour_of_night * HOUR + hour.last_ms - calendar.floor(hour.last_ms, HOUR);
            latest = latest.max(Some((local_clock, hour.last_ms, hour.local_hour)));
        };
        if calendar.zone.is_none() && calendar.offset_ms % HOUR == 0 {
            store.visit_hour_usage(range, filter, record_hour)?;
        } else {
            // A fractional offset can split a UTC hour into two local hours.
            for hour in calendar.local_hours(store, range, filter)? {
                record_hour(hour);
            }
        }
        self.first_event_ms = self.first_event_ms.or(first);
        if let Some((local_clock_ms, ts_ms, hour)) = latest {
            if self
                .latest_night
                .as_ref()
                .is_none_or(|cur| (local_clock_ms, ts_ms) > (cur.local_clock_ms, cur.ts_ms))
            {
                self.latest_night = Some(NightEvent {
                    local_clock_ms,
                    ts_ms,
                    project_id: store.first_project_at(
                        ts_ms,
                        calendar.zone.is_none().then_some(hour),
                        filter,
                    )?,
                });
            }
        }
        store.tool_counts(range, filter, |name, count| {
            *self.tools.entry(name).or_default() += count;
        })?;
        store.timing_histograms(range, filter, |harness, model, samples| {
            let speeds = self
                .speeds
                .entry((
                    harness,
                    tokencup_model::ServiceTier::identity(model).into_owned(),
                ))
                .or_default();
            speeds.extend(
                samples
                    .iter()
                    .filter_map(|sample| Some((sample.speed?, sample.count))),
            );
        })
    }
}

fn session_duration(session: &SessionSummary) -> i64 {
    session.last_active_ms.saturating_sub(session.started_ms)
}

fn longest_session(
    ctx: &Ctx<'_>,
    range: TimeRange,
    peers: &Peers,
    scanned: Option<Option<tokencup_store::SessionRow>>,
) -> Result<Option<SessionSummary>> {
    if range.from_ms >= range.to_ms {
        return Ok(None);
    }
    let query = SessionQuery {
        range: Some(range),
        limit: u32::MAX,
        ..SessionQuery::default()
    };
    let mut rows = crate::peer_sessions(ctx, &query, peers, query.limit)?;
    if peers.local {
        let attribution = peers.attribution.as_deref();
        let filter = peers.filter();
        let local = if attribution.is_some() || filter != UsageFilter::default() {
            ctx.store.longest_filtered_session(
                range,
                attribution.map(Attribution::periods),
                attribution.map_or(&[], Attribution::prefixes),
                filter,
            )?
        } else if let Some(longest) = scanned {
            longest
        } else {
            ctx.store.longest_session(range)?
        };
        rows.extend(local.map(crate::session_summary));
    }
    Ok(rows.into_iter().max_by(|a, b| {
        session_duration(a)
            .cmp(&session_duration(b))
            .then_with(|| a.last_active_ms.cmp(&b.last_active_ms))
            .then_with(|| b.harness.cmp(&a.harness))
            .then_with(|| b.session_id.cmp(&a.session_id))
    }))
}

fn top_tools(tools: HashMap<String, u64>) -> Vec<NamedCount> {
    let mut tools: Vec<_> = tools
        .into_iter()
        .map(|(name, count)| NamedCount { name, count })
        .collect();
    tools.sort_unstable_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    tools.truncate(8);
    tools
}

fn fastest_model(speeds: HashMap<(Harness, String), Vec<(f64, u64)>>) -> Option<String> {
    speeds
        .into_iter()
        .filter_map(|((_, model), mut samples)| {
            if samples.iter().map(|&(_, count)| count).sum::<u64>() < MIN_SPEED_SAMPLES as u64 {
                return None;
            }
            Some((model, median(&mut samples)?))
        })
        .max_by(|(a, a_speed), (b, b_speed)| a_speed.total_cmp(b_speed).then_with(|| b.cmp(a)))
        .map(|(model, _)| model)
}

fn subscription_cost(ctx: &Ctx<'_>, range: TimeRange, attribution: Option<&Attribution>) -> f64 {
    let prorate = |monthly_usd, since_ms: Option<i64>| {
        let start = range.from_ms.max(since_ms.unwrap_or(range.from_ms));
        let days = range.to_ms.saturating_sub(start).max(0) as f64 / DAY as f64;
        monthly_usd * days / AVG_MONTH_DAYS
    };
    if let Some(filter) = attribution {
        return prorate(filter.monthly_usd, filter.since_ms());
    }
    ctx.settings
        .subscriptions
        .iter()
        .map(|sub| prorate(sub.monthly_usd, sub.since_ms))
        .sum()
}

fn parse_date(day: &str) -> Result<NaiveDate> {
    day.parse().map_err(|error| {
        StoreError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, error))
    })
}

fn day_highlights(days: &BTreeMap<&str, Totals>) -> Result<(u32, u32, Option<DayHighlight>)> {
    let (mut active, mut streak, mut longest) = (0, 0, 0);
    let mut previous: Option<NaiveDate> = None;
    let mut busiest: Option<DayHighlight> = None;
    for (&day, total) in days.iter().filter(|(_, total)| total.requests > 0) {
        let date = parse_date(day)?;
        active += 1;
        streak = if previous.and_then(|date| date.succ_opt()) == Some(date) {
            streak + 1
        } else {
            1
        };
        longest = longest.max(streak);
        previous = Some(date);
        if busiest.as_ref().is_none_or(|best| {
            total
                .cost
                .total_cmp(&best.cost_usd)
                .then_with(|| total.requests.cmp(&best.requests))
                .is_gt()
        }) {
            busiest = Some(DayHighlight {
                date: day.to_owned(),
                cost_usd: total.cost,
                tokens: total.tokens.total(),
                requests: total.requests,
            });
        }
    }
    Ok((active, longest, busiest))
}

fn monthly_series(
    calendar: &Calendar,
    range: TimeRange,
    days: &BTreeMap<&str, Totals>,
) -> Result<Vec<SeriesPoint>> {
    let mut months = BTreeMap::<(i32, u32), Totals>::new();
    for (&day, &total) in days {
        let date = parse_date(day)?;
        months
            .entry((date.year(), date.month()))
            .or_default()
            .add(total);
    }
    let first = parse_date(&calendar.date(range.from_ms)?)?;
    let mut start = first
        .with_day(1)
        .ok_or(StoreError::Timestamp(range.from_ms))?;
    let mut series = Vec::new();
    while calendar.start_of_date(start) < range.to_ms {
        let total = months
            .get(&(start.year(), start.month()))
            .copied()
            .unwrap_or_default();
        series.push(total.point(calendar.start_of_date(start)));
        start = start
            .checked_add_months(Months::new(1))
            .ok_or(StoreError::Timestamp(range.to_ms))?;
    }
    Ok(series)
}

fn top_project(
    calendar: &Calendar,
    range: TimeRange,
    buckets: &BTreeMap<BucketKey, Bucket>,
    costs: &BTreeMap<&str, f64>,
    records: Vec<ProjectRecord>,
) -> Result<Option<ProjectSummary>> {
    let best = records
        .into_iter()
        .filter_map(|record| costs.get(record.id.as_str()).map(|&cost| (record, cost)))
        .max_by(|(a, a_cost), (b, b_cost)| a_cost.total_cmp(b_cost).then_with(|| b.id.cmp(&a.id)));
    let Some((record, _)) = best else {
        return Ok(None);
    };
    let mut project = Project::default();
    for (key, bucket) in buckets
        .iter()
        .filter(|(key, _)| key.project_id == record.id)
    {
        project.add(calendar, key, bucket)?;
    }
    Ok(Some(project.finish(calendar, range, record)?))
}

fn harness_breakdown(harnesses: BTreeMap<Harness, Summary<'_>>) -> Vec<Breakdown> {
    let mut harnesses: Vec<_> = harnesses.into_iter().collect();
    harnesses.sort_unstable_by(|(a, a_group), (b, b_group)| {
        b_group
            .totals
            .cost
            .total_cmp(&a_group.totals.cost)
            .then_with(|| a.as_str().cmp(b.as_str()))
    });
    let mut other = Summary::default();
    let mut breakdown = Vec::new();
    for (index, (harness, group)) in harnesses.into_iter().enumerate() {
        if index < 10 {
            breakdown.push(group.breakdown(
                harness.as_str(),
                harness.display_name().into(),
                Some(harness),
            ));
        } else {
            other.merge(group);
        }
    }
    if other.totals.requests > 0 {
        breakdown.push(other.breakdown("__other__", "Other".into(), None));
    }
    breakdown
}

struct PersonaMetrics<'a> {
    requests: u64,
    rhythm: &'a [RhythmCell],
    harnesses: &'a BTreeMap<Harness, Summary<'a>>,
    cache_hit_rate: f64,
    longest_session_ms: i64,
    longest_streak_days: u32,
    cost_usd: f64,
    subscription_usd: f64,
}

impl PersonaMetrics<'_> {
    fn has_share(&self, requests: u64, percent: u64) -> bool {
        self.requests > 0
            && u128::from(requests) * 100 >= u128::from(self.requests) * u128::from(percent)
    }

    fn rhythm_requests(&self, matches: impl Fn(&RhythmCell) -> bool) -> u64 {
        self.rhythm
            .iter()
            .filter(|cell| matches(cell))
            .map(|cell| cell.requests)
            .sum()
    }

    fn classify(&self) -> Persona {
        let (id, title, description) = if self.has_share(
            self.rhythm_requests(|cell| cell.hour >= 22 || cell.hour < 6),
            NIGHT_SHARE,
        ) {
            (
                "night_owl",
                "Night Owl",
                "A large share of your requests comes in late at night.",
            )
        } else if self.has_share(
            self.rhythm_requests(|cell| (5..10).contains(&cell.hour)),
            EARLY_SHARE,
        ) {
            (
                "early_bird",
                "Early Bird",
                "You get a head start with a burst of coding in the morning.",
            )
        } else if self.has_share(
            self.rhythm_requests(|cell| cell.weekday >= 5),
            WEEKEND_SHARE,
        ) {
            (
                "weekend_warrior",
                "Weekend Warrior",
                "Saturday and Sunday are big coding days for you.",
            )
        } else if self
            .harnesses
            .values()
            .filter(|group| self.has_share(group.totals.requests, POLYGLOT_SHARE))
            .count()
            >= POLYGLOT_HARNESSES
        {
            (
                "polyglot",
                "Polyglot",
                "You put several coding harnesses to work.",
            )
        } else if self.cache_hit_rate >= CACHE_HIT_RATE {
            (
                "cache_whisperer",
                "Cache Whisperer",
                "Your coding harnesses serve most of their input from cache.",
            )
        } else if self.longest_session_ms >= MARATHON_SESSION_MS
            || self.longest_streak_days >= MARATHON_STREAK_DAYS
        {
            (
                "marathoner",
                "Marathoner",
                "You keep going through long sessions or long runs of active days.",
            )
        } else if self.subscription_usd > 0.0
            && self.cost_usd >= SPEND_MULTIPLE * self.subscription_usd
        {
            (
                "big_spender",
                "Big Spender",
                "Your usage at API prices is worth several times your subscription spend.",
            )
        } else {
            (
                "architect",
                "Architect",
                "You use coding harnesses at your own pace.",
            )
        };
        Persona {
            id: id.into(),
            title: title.into(),
            description: description.into(),
        }
    }
}

fn token_equivalence(tokens: u64) -> Option<String> {
    if tokens == 0 {
        return None;
    }
    for &(size, singular, plural) in TOKEN_EQUIVALENCES {
        if tokens < size {
            continue;
        }
        let count = tokens as f64 / size as f64;
        let number = if count < 10.0 {
            format!("{count:.1}")
        } else {
            format!("{count:.0}")
        };
        let label = if number == "1.0" { singular } else { plural };
        return Some(format!("≈ {number} {label}"));
    }
    let label = if tokens == 1 { "token" } else { "tokens" };
    Some(format!("{tokens} {label}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recap_detail_matches_the_event_scan_across_partial_hours_and_offsets() {
        let (store, start) = crate::usage::heavy_read_tests::fixture();
        let range = TimeRange {
            from_ms: start + 19,
            to_ms: start + 2 * DAY + 29,
        };
        for offset_ms in [0, HOUR / 2, -HOUR / 2] {
            let calendar = Calendar {
                offset_ms,
                zone: None,
            };
            let filter = UsageFilter::default();
            let mut expected = EventDetails::new();
            let mut expected_series: BTreeMap<i64, Totals> = BTreeMap::new();
            store
                .for_each_event_in_range(range, filter, |row| {
                    expected.record(&calendar, &row);
                    expected_series
                        .entry(calendar.floor(row.event.ts_ms, HOUR))
                        .or_default()
                        .add(Totals::from_event(&row));
                })
                .unwrap();
            let mut actual = EventDetails::new();
            let mut series = BTreeMap::new();
            actual
                .read(&store, &calendar, range, filter, Some(&mut series))
                .unwrap();
            assert_eq!(actual.first_event_ms, expected.first_event_ms);
            assert_eq!(actual.tools, expected.tools);
            assert_eq!(actual.rhythm, expected.rhythm);
            let night = |detail: EventDetails| {
                (
                    detail.latest_night.map(|n| (n.ts_ms, n.project_id)),
                    fastest_model(detail.speeds),
                )
            };
            assert_eq!(night(actual), night(expected));
            assert_eq!(series.len(), expected_series.len());
            for (hour, expected) in expected_series {
                assert_eq!(series[&hour].point(hour), expected.point(hour));
            }
        }
    }

    #[test]
    fn persona_rules_apply_in_order_at_inclusive_thresholds() {
        let mut harnesses = BTreeMap::new();
        for harness in Harness::ALL[..4].iter().copied() {
            let mut summary = Summary::default();
            summary.totals.requests = 5;
            harnesses.insert(harness, summary);
        }
        let night = RhythmCell {
            weekday: 6,
            hour: 5,
            requests: 30,
            cost_usd: 0.0,
        };
        let early = RhythmCell {
            weekday: 6,
            hour: 9,
            requests: 30,
            cost_usd: 0.0,
        };
        let weekend = RhythmCell {
            weekday: 5,
            hour: 12,
            requests: 10,
            cost_usd: 0.0,
        };
        let night_rhythm = [night, early.clone(), weekend.clone()];
        let early_rhythm = [early.clone(), weekend.clone()];
        let weekend_rhythm = [
            RhythmCell {
                hour: 10,
                ..early.clone()
            },
            weekend.clone(),
        ];
        let below_thresholds = [
            RhythmCell {
                requests: 29,
                ..early
            },
            weekend,
        ];
        let empty_harnesses = BTreeMap::new();
        let mut metrics = PersonaMetrics {
            requests: 100,
            rhythm: &night_rhythm,
            harnesses: &harnesses,
            cache_hit_rate: 0.85,
            longest_session_ms: 4 * HOUR,
            longest_streak_days: 14,
            cost_usd: 30.0,
            subscription_usd: 10.0,
        };
        assert_eq!(metrics.classify().id, "night_owl");
        metrics.rhythm = &early_rhythm;
        assert_eq!(metrics.classify().id, "early_bird");
        metrics.rhythm = &weekend_rhythm;
        assert_eq!(metrics.classify().id, "weekend_warrior");
        metrics.rhythm = &below_thresholds;
        assert_eq!(metrics.classify().id, "polyglot");
        metrics.harnesses = &empty_harnesses;
        assert_eq!(metrics.classify().id, "cache_whisperer");
        metrics.cache_hit_rate = 0.849;
        assert_eq!(metrics.classify().id, "marathoner");
        metrics.longest_session_ms -= 1;
        assert_eq!(metrics.classify().id, "marathoner");
        metrics.longest_session_ms += 1;
        metrics.longest_streak_days -= 1;
        assert_eq!(metrics.classify().id, "marathoner");
        metrics.longest_session_ms -= 1;
        assert_eq!(metrics.classify().id, "big_spender");
        metrics.cost_usd = 29.99;
        assert_eq!(metrics.classify().id, "architect");
        metrics.subscription_usd = 0.0;
        assert_eq!(metrics.classify().id, "architect");
    }

    #[test]
    fn equivalences_choose_largest_matching_unit_and_format_the_number() {
        for (tokens, expected) in [
            (0, None),
            (1, Some("1 token")),
            (999, Some("999 tokens")),
            (1_000, Some("≈ 1.0 Wikipedia article")),
            (9_500, Some("≈ 9.5 Wikipedia articles")),
            (10_000, Some("≈ 10 Wikipedia articles")),
            (540_000, Some("≈ 2.0 copies of The Three-Body Problem")),
            (1_400_000, Some("≈ 1.0 Harry Potter series")),
            (14_000_000, Some("≈ 10 Harry Potter series")),
        ] {
            assert_eq!(token_equivalence(tokens).as_deref(), expected);
        }
    }
}
