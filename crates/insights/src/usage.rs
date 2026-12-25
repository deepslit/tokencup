use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveTime};
use tokencup_model::{
    Breakdown, Delta, DeviceScope, Harness, HarnessSeries, HeatmapCell, Overview,
    ProjectActivityBucket, ProjectHarnessCount, ProjectLongestItem, ProjectSummary,
    ProjectTaskStats, SeriesBucket, SeriesPoint, SessionQuery, TimeRange, TokenCounts,
};
use tokencup_store::{DailyRollup, EventRow, ProjectRecord, Store, StoreError, UsageFilter};

use crate::analytics::{local_ranges, Axis};
use crate::attribution::Attribution;
use crate::peers::{local_name, project_record, Peers};
use crate::{count_u32, Ctx, Result};

pub(crate) const HOUR: i64 = 3_600_000;
pub(crate) const DAY: i64 = 24 * HOUR;
pub(crate) const OVERVIEW_HOURLY_LIMIT: i64 = 48 * HOUR;
pub(crate) const UNKNOWN: &str = "__unknown__";

pub struct Calendar {
    pub(crate) zone: Option<jiff::tz::TimeZone>,
    pub(crate) offset_ms: i64,
}

impl Calendar {
    pub(crate) fn current() -> Self {
        Self {
            zone: None,
            offset_ms: i64::from(Local::now().offset().local_minus_utc()) * 1_000,
        }
    }

    pub fn valid_name(name: &str) -> bool {
        !name.is_empty() && name.len() <= 128 && jiff::tz::TimeZone::get(name).is_ok()
    }

    pub fn for_settings(settings: &tokencup_model::AppSettings) -> Self {
        Self::for_zone(settings.statistics_time_zone.as_deref())
    }

    pub fn for_zone(name: Option<&str>) -> Self {
        let mut calendar = Self::current();
        calendar.zone = name.and_then(|name| jiff::tz::TimeZone::get(name).ok());
        calendar
    }

    pub fn time_zone(&self) -> jiff::tz::TimeZone {
        self.zone.clone().unwrap_or_else(jiff::tz::TimeZone::system)
    }

    fn offset(&self, ms: i64) -> i64 {
        self.zone
            .as_ref()
            .and_then(|zone| {
                let instant = jiff::Timestamp::from_millisecond(ms).ok()?;
                Some(i64::from(zone.to_offset(instant).seconds()) * 1000)
            })
            .unwrap_or(self.offset_ms)
    }

    pub fn wall_time(&self, ms: i64) -> Option<chrono::NaiveDateTime> {
        if self.zone.is_none() {
            return DateTime::from_timestamp_millis(ms)
                .map(|time| time.with_timezone(&Local).naive_local());
        }
        self.local_time(ms)
    }

    pub(crate) fn local_time(&self, ms: i64) -> Option<chrono::NaiveDateTime> {
        DateTime::from_timestamp_millis(ms.checked_add(self.offset(ms))?)
            .map(|time| time.naive_utc())
    }

    pub(crate) fn weekday_hour(&self, ms: i64) -> Option<(u8, u8)> {
        use chrono::Timelike;
        let time = self.local_time(ms)?;
        Some((
            time.weekday().num_days_from_monday() as u8,
            time.hour() as u8,
        ))
    }

    pub(crate) fn date(&self, ts: i64) -> Result<String> {
        ts.checked_add(self.offset(ts))
            .and_then(DateTime::from_timestamp_millis)
            .filter(|date| (0..=9999).contains(&date.year()))
            .map(|date| date.date_naive().to_string())
            .ok_or(StoreError::Timestamp(ts))
    }

    pub(crate) fn floor(&self, ts: i64, step: i64) -> i64 {
        if step == DAY && self.zone.is_some() {
            if let Some(time) = self.local_time(ts) {
                return self.start_of_date(time.date());
            }
        }
        let offset = self.offset(ts);
        let local_ts = ts + offset;
        local_ts.div_euclid(step) * step - offset
    }

    pub(crate) fn is_day_start(&self, ts: i64) -> Result<bool> {
        Ok(self.day_start(ts)? == ts)
    }

    pub fn day_start(&self, ts: i64) -> Result<i64> {
        self.date(ts)?;
        Ok(self.floor(ts, DAY))
    }

    pub fn start_of_date(&self, date: NaiveDate) -> i64 {
        if let Some(zone) = &self.zone {
            if let Ok(midnight) =
                jiff::civil::Date::new(date.year() as i16, date.month() as i8, date.day() as i8)
                    .and_then(|day| day.to_zoned(zone.clone()))
            {
                return midnight.timestamp().as_millisecond();
            }
        }
        date.and_time(NaiveTime::MIN).and_utc().timestamp_millis() - self.offset_ms
    }

    // A UTC hour belongs to one reporting date unless midnight falls inside it.
    // Keep the indexed hourly reads and query only split hours from event detail.
    fn date_segments(&self, range: TimeRange) -> Result<Vec<(TimeRange, Option<i32>)>> {
        let Some(zone) = &self.zone else {
            return Ok(vec![(range, None)]);
        };
        if range.from_ms >= range.to_ms {
            return Ok(Vec::new());
        }
        let start = jiff::Timestamp::from_millisecond(range.from_ms)
            .map_err(|_| StoreError::Timestamp(range.from_ms))?;
        let mut boundaries = vec![range.from_ms, range.to_ms];
        for change in zone.following(start) {
            let ts = change.timestamp().as_millisecond();
            if ts >= range.to_ms {
                break;
            }
            boundaries.push(ts);
        }
        if boundaries.iter().any(|t| self.offset(*t) % HOUR != 0) {
            boundaries.extend(
                crate::analytics::bucket_starts(range, SeriesBucket::Day, zone)?
                    .into_iter()
                    .filter(|t| *t > range.from_ms && t.rem_euclid(HOUR) != 0),
            );
        }
        boundaries.sort_unstable();
        boundaries.dedup();
        Ok(boundaries
            .windows(2)
            .map(|pair| {
                (
                    TimeRange {
                        from_ms: pair[0],
                        to_ms: pair[1],
                    },
                    Some((self.offset(pair[0]) / 1000) as i32),
                )
            })
            .collect())
    }

    fn usage_rows(
        &self,
        store: &Store,
        range: TimeRange,
        filter: UsageFilter<'_>,
    ) -> Result<Vec<(DailyRollup, i64)>> {
        if self.zone.is_none() {
            return store.filtered_daily_usage(range, filter);
        }
        let mut rows = Vec::new();
        for (span, offset) in self.date_segments(range)? {
            rows.extend(store.filtered_daily_usage_with_offset(span, filter, offset)?);
        }
        Ok(rows)
    }

    fn session_rows(
        &self,
        store: &Store,
        range: TimeRange,
        filter: UsageFilter<'_>,
    ) -> Result<Vec<tokencup_store::DailySession>> {
        if self.zone.is_none() {
            return store.filtered_daily_sessions(range, filter);
        }
        let mut rows = Vec::new();
        for (span, offset) in self.date_segments(range)? {
            rows.extend(store.filtered_daily_sessions_with_offset(span, filter, offset)?);
        }
        Ok(rows)
    }

    fn full_days(&self, range: TimeRange) -> Result<Option<TimeRange>> {
        if range.from_ms >= range.to_ms {
            return Ok(None);
        }
        let first = self.day_start(range.from_ms)?;
        let from_ms = if first == range.from_ms {
            first
        } else {
            local_day_start_offset(self, first, 1)?
        };
        let last = self.day_start(range.to_ms - 1)?;
        let to_ms = if range.to_ms == local_day_start_offset(self, last, 1)? {
            range.to_ms
        } else {
            last
        };
        Ok((from_ms < to_ms).then_some(TimeRange { from_ms, to_ms }))
    }

    // A daily total cannot tell us which hour a request belongs to. For
    // short periods only include archived usage from complete dates, and
    // keep the hourly chart based on retained timestamps.
    pub(crate) fn has_archived_days(&self, store: &Store, range: TimeRange) -> Result<bool> {
        let Some(days) = self.full_days(range)? else {
            return Ok(false);
        };
        store.has_archived_usage(&self.date(days.from_ms)?, &self.date(days.to_ms - 1)?)
    }

    fn rollups(
        &self,
        store: &Store,
        days: TimeRange,
        filter: UsageFilter<'_>,
    ) -> Result<Vec<DailyRollup>> {
        store.rollups_by_local_date(
            &self.date(days.from_ms)?,
            &self.date(days.to_ms - 1)?,
            filter,
        )
    }

    pub(crate) fn local_hours(
        &self,
        store: &Store,
        range: TimeRange,
        filter: UsageFilter<'_>,
    ) -> Result<Vec<tokencup_store::HourUsage>> {
        let mut hours = store.hour_usage(range, filter)?;
        if self.zone.is_some() || self.offset_ms % HOUR != 0 {
            let mut split = std::collections::BTreeSet::new();
            for hour in &hours {
                if self.floor(hour.first_ms, HOUR) != self.floor(hour.last_ms, HOUR) {
                    split.insert(hour.hour_ms);
                }
            }
            hours.retain(|hour| !split.contains(&hour.hour_ms));
            for start in split {
                let boundary = self.floor(start, HOUR) + HOUR;
                for (from_ms, to_ms) in [(start, boundary), (boundary, start + HOUR)] {
                    hours.extend(store.hour_usage(
                        TimeRange {
                            from_ms: from_ms.max(range.from_ms),
                            to_ms: to_ms.min(range.to_ms),
                        },
                        filter,
                    )?);
                }
            }
        }
        if self.zone.is_some() {
            for hour in &mut hours {
                if let Some((weekday, local_hour)) = self.weekday_hour(hour.first_ms) {
                    hour.weekday = weekday;
                    hour.local_hour = local_hour;
                }
            }
        }
        Ok(hours)
    }

    pub(crate) fn daily_series(
        &self,
        range: TimeRange,
        days: &BTreeMap<&str, Totals>,
    ) -> Result<Vec<SeriesPoint>> {
        if range.from_ms >= range.to_ms {
            return Ok(Vec::new());
        }
        let first = self.day_start(range.from_ms)?;
        let last = self.day_start(range.to_ms - 1)?;
        if let Some(zone) = &self.zone {
            let starts = crate::analytics::bucket_starts(range, SeriesBucket::Day, zone)?;
            return starts
                .into_iter()
                .map(|ts| {
                    let date = self.date(ts)?;
                    Ok(days
                        .get(date.as_str())
                        .copied()
                        .unwrap_or_default()
                        .point(ts))
                })
                .collect();
        }
        let mut series: Vec<_> = (first..=last)
            .step_by(DAY as usize)
            .map(|ts| Totals::default().point(ts))
            .collect();
        for (&day, &total) in days {
            let ts = self.start_of_date(parse_stored_date(day)?);
            if (first..=last).contains(&ts) {
                series[((ts - first) / DAY) as usize] = total.point(ts);
            }
        }
        Ok(series)
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Totals {
    pub(crate) cost: f64,
    pub(crate) tokens: TokenCounts,
    pub(crate) requests: u64,
    pub(crate) errors: u64,
    savings: f64,
    pub(crate) estimated_cost: f64,
    pub(crate) unpriced: u64,
}

impl Totals {
    pub(crate) fn from_event(row: &EventRow) -> Self {
        Self {
            cost: row.event.cost_usd.unwrap_or_default(),
            tokens: row.event.tokens,
            requests: 1,
            errors: u64::from(row.event.is_error),
            savings: row.cache_savings_usd,
            estimated_cost: row.event.cost_usd.unwrap_or_default()
                * f64::from(row.price_source == tokencup_model::PriceSource::Estimated),
            unpriced: u64::from(row.price_source == tokencup_model::PriceSource::None),
        }
    }

    pub(crate) fn from_peer(usage: tokencup_store::devices::Usage, savings: f64) -> Self {
        Self {
            tokens: usage.token_counts(),
            cost: usage.cost_usd,
            requests: usage.requests,
            savings,
            estimated_cost: usage.estimated_cost_usd,
            unpriced: usage.unpriced_requests,
            ..Self::default()
        }
    }

    fn from_rollup(row: &DailyRollup) -> Self {
        Self {
            cost: row.cost_usd,
            tokens: row.tokens,
            requests: row.requests,
            errors: row.errors,
            savings: row.cache_savings_usd,
            estimated_cost: row.estimated_cost_usd,
            unpriced: row.unpriced_requests,
        }
    }

    pub(crate) fn from_hour(row: &tokencup_store::HourUsage) -> Self {
        Self {
            cost: row.cost_usd,
            tokens: row.tokens,
            requests: row.requests,
            ..Self::default()
        }
    }

    pub(crate) fn add(&mut self, other: Self) {
        self.cost += other.cost;
        self.tokens.add(&other.tokens);
        self.requests += other.requests;
        self.errors += other.errors;
        self.savings += other.savings;
        self.estimated_cost += other.estimated_cost;
        self.unpriced += other.unpriced;
    }

    pub(crate) fn error_rate(self) -> f64 {
        if self.requests == 0 {
            0.0
        } else {
            self.errors as f64 / self.requests as f64
        }
    }

    pub(crate) fn point(self, ts_ms: i64) -> SeriesPoint {
        SeriesPoint {
            ts_ms,
            cost_usd: self.cost,
            tokens: self.tokens.total(),
            requests: self.requests,
        }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct BucketKey {
    pub(crate) day: String,
    pub(crate) harness: Harness,
    pub(crate) project_id: String,
    pub(crate) model: String,
}

#[derive(Default)]
pub(crate) struct Bucket {
    pub(crate) totals: Totals,
    rollup_sessions: Option<u64>,
    sessions: HashSet<String>,
    last_active_ms: Option<i64>,
}

impl Bucket {
    fn merge(&mut self, other: Bucket) {
        self.totals.add(other.totals);
        self.rollup_sessions = self.rollup_sessions.max(other.rollup_sessions);
        self.sessions.extend(other.sessions);
        self.last_active_ms = self.last_active_ms.max(other.last_active_ms);
    }

    pub(crate) fn add_peer<'a>(
        &mut self,
        totals: Totals,
        hashes: impl IntoIterator<Item = &'a str>,
    ) {
        self.totals.add(totals);
        self.sessions.extend(hashes.into_iter().map(str::to_owned));
    }
}

fn rollup_bucket(row: DailyRollup) -> (BucketKey, Bucket) {
    let totals = Totals::from_rollup(&row);
    (
        BucketKey {
            day: row.local_date,
            harness: row.harness,
            project_id: row.project_id,
            model: row.model,
        },
        Bucket {
            totals,
            rollup_sessions: Some(row.sessions),
            ..Bucket::default()
        },
    )
}

pub(crate) fn buckets(
    store: &Store,
    calendar: &Calendar,
    range: TimeRange,
    filter: UsageFilter<'_>,
    use_rollups: bool,
    mut inspect: impl FnMut(&EventRow),
) -> Result<BTreeMap<BucketKey, Bucket>> {
    let mut buckets = BTreeMap::new();
    if range.from_ms >= range.to_ms {
        return Ok(buckets);
    }
    let first = calendar.date(range.from_ms)?;
    let last = calendar.date(range.to_ms - 1)?;
    let full_days = if use_rollups && calendar.zone.is_none() {
        calendar.full_days(range)?
    } else {
        None
    };
    if let Some(days) = full_days {
        buckets.extend(
            calendar
                .rollups(store, days, filter)?
                .into_iter()
                .map(rollup_bucket),
        );
    }
    store.for_each_event_in_range(range, filter, |row| {
        inspect(&row);
        let totals = Totals::from_event(&row);
        let event = row.event;
        // A stored day can fall outside the range after a timezone change.
        let day = if calendar.zone.is_none()
            && (first.as_str()..=last.as_str()).contains(&row.local_date.as_str())
        {
            row.local_date
        } else {
            calendar.date(event.ts_ms).unwrap_or_else(|_| first.clone())
        };
        let bucket = buckets
            .entry(BucketKey {
                day,
                harness: event.harness,
                project_id: event.project_id.unwrap_or_else(|| UNKNOWN.to_owned()),
                model: event.model,
            })
            .or_default();
        if bucket.rollup_sessions.is_none() {
            bucket.totals.add(totals);
        }
        bucket.sessions.insert(event.session_id);
        bucket.last_active_ms = Some(event.ts_ms);
    })?;
    Ok(buckets)
}

fn overview_days(
    store: &Store,
    calendar: &Calendar,
    range: TimeRange,
    filter: UsageFilter<'_>,
    exact_boundaries: bool,
    track_activity: bool,
) -> Result<BTreeMap<BucketKey, Bucket>> {
    if calendar.zone.is_some() || filter.subscription_route.is_some() {
        return filtered_buckets(store, calendar, range, filter);
    }
    let Some(full_days) = calendar.full_days(range)? else {
        if track_activity {
            return event_buckets(store, calendar, range, filter);
        }
        return buckets(store, calendar, range, filter, false, |_| {});
    };
    let full_first = calendar.date(full_days.from_ms)?;
    let full_last = calendar.date(full_days.to_ms - 1)?;
    let query_first = calendar.date(range.from_ms)?;
    let query_last = calendar.date(range.to_ms - 1)?;
    if track_activity && store.rollup_activity_spills(&full_first, &full_last, range)? {
        // Preserve stored-day attribution after a timezone change, even
        // when timestamps assigned to those days cross a request edge.
        return buckets(store, calendar, range, filter, true, |_| {});
    }
    let mut covered_days = full_days;
    let detail_complete = store
        .complete_rollup_detail(&full_first, &full_last, range)?
        .is_some();
    // A partial date can use rollups when every event on that date is still
    // retained and falls inside the query. This is typical for today's edge.
    if query_first != full_first
        && store
            .complete_rollup_detail(&query_first, &query_first, range)?
            .is_some()
    {
        covered_days.from_ms -= DAY;
    }
    if query_last != full_last
        && store
            .complete_rollup_detail(&query_last, &query_last, range)?
            .is_some()
    {
        covered_days.to_ms += DAY;
    }
    if exact_boundaries && !detail_complete {
        // Stored dates can differ from the current calendar by less than two
        // days. If such an edge contains usage outside its login interval,
        // query the edge by timestamp instead of crediting the entire day.
        let first = calendar.date(covered_days.from_ms)?;
        let last = calendar.date(covered_days.to_ms - 1)?;
        let left = calendar.date(calendar.day_start(range.from_ms)? + 2 * DAY)?;
        let right = calendar.date(calendar.day_start(range.to_ms - 1)? - 2 * DAY)?;
        if let Some(date) = store.rollup_spill_date(
            &first,
            left.as_str().min(&last),
            range.from_ms,
            true,
            filter,
        )? {
            covered_days.from_ms = calendar.start_of_date(parse_stored_date(&date)?) + DAY;
        }
        if let Some(date) = store.rollup_spill_date(
            right.as_str().max(&first),
            &last,
            range.to_ms,
            false,
            filter,
        )? {
            covered_days.to_ms = calendar.start_of_date(parse_stored_date(&date)?);
        }
        if covered_days.from_ms >= covered_days.to_ms {
            return buckets(store, calendar, range, filter, false, |_| {});
        }
    }
    let first = &calendar.date(covered_days.from_ms)?;
    let last = &calendar.date(covered_days.to_ms - 1)?;
    let mut buckets: BTreeMap<_, _> = store
        .rollup_groups(first, last, filter)?
        .into_iter()
        .map(rollup_bucket)
        .map(|(key, mut bucket)| {
            if key.day < full_first || key.day > full_last {
                // The existing query treats these as event-backed buckets.
                // Include any additional detail mapped here after an offset change.
                bucket.rollup_sessions = None;
            }
            (key, bucket)
        })
        .collect();
    for row in store.rollup_sessions(first, last, range, filter, detail_complete)? {
        let key = BucketKey {
            day: row.local_date,
            harness: row.harness,
            project_id: row.project_id,
            model: row.model,
        };
        if let Some(bucket) = buckets.get_mut(&key) {
            if let Some(count) = &mut bucket.rollup_sessions {
                *count += 1;
            }
            if row.retained {
                bucket.sessions.insert(row.session_id);
            }
        }
    }
    if track_activity {
        for row in store.rollup_last_activity(first, last, filter)? {
            let key = BucketKey {
                day: row.local_date,
                harness: row.harness,
                project_id: row.project_id,
                model: row.model,
            };
            if let Some(bucket) = buckets.get_mut(&key) {
                bucket.last_active_ms = Some(row.last_ms);
            }
        }
    }
    if !exact_boundaries
        && detail_complete
        && !store.may_have_detail_outside_days(first, last, range)?
    {
        return Ok(buckets);
    }
    let query_dates = [query_first.as_str(), query_last.as_str()];
    // A stored offset is less than one day away from UTC. These limits
    // bound the indexed date scan even if the user changed timezones.
    let utc = Calendar {
        offset_ms: 0,
        zone: None,
    };
    let earliest = utc
        .date(range.from_ms.saturating_sub(DAY))
        .unwrap_or_else(|_| "0000-01-01".into());
    let latest = utc
        .date(range.to_ms.saturating_add(DAY).saturating_sub(1))
        .unwrap_or_else(|_| "9999-12-31".into());
    let date_ranges = [
        calendar
            .date(covered_days.from_ms - 1)
            .ok()
            .map(|end| (earliest, end)),
        calendar
            .date(covered_days.to_ms)
            .ok()
            .map(|start| (start, latest)),
    ];
    for (start, end) in date_ranges.into_iter().flatten() {
        for (row, session, last_active_ms) in store.daily_edge_usage(
            range,
            Some([&start, &end]),
            query_dates,
            calendar.offset_ms / 1_000,
            filter,
        )? {
            let (key, detail) = rollup_bucket(row);
            let bucket = buckets.entry(key).or_default();
            if exact_boundaries || bucket.rollup_sessions.is_none() {
                bucket.totals.add(detail.totals);
            }
            bucket.sessions.insert(session);
            if track_activity {
                bucket.last_active_ms = bucket.last_active_ms.max(Some(last_active_ms));
            }
        }
    }
    Ok(buckets)
}

fn filtered_buckets(
    store: &Store,
    calendar: &Calendar,
    range: TimeRange,
    filter: UsageFilter<'_>,
) -> Result<BTreeMap<BucketKey, Bucket>> {
    let mut result = retained_buckets(calendar, store, range, filter)?;
    if let Some(days) = calendar.full_days(range)? {
        let first = calendar.date(days.from_ms)?;
        let last = calendar.date(days.to_ms - 1)?;
        store.analytics_archived_usage(
            &first,
            &last,
            filter,
            |day, harness, model, project, usage| {
                let bucket = result
                    .entry(BucketKey {
                        day: day.into(),
                        harness,
                        model: model.into(),
                        project_id: project.unwrap_or(UNKNOWN).into(),
                    })
                    .or_default();
                bucket.totals.add(Totals {
                    tokens: usage.tokens,
                    cost: usage.cost_usd,
                    requests: usage.requests,
                    errors: usage.errors,
                    estimated_cost: usage.estimated_cost_usd,
                    unpriced: usage.unpriced_requests,
                    ..Totals::default()
                });
                Ok(())
            },
        )?;
    }
    Ok(result)
}

fn retained_totals(
    calendar: &Calendar,
    store: &Store,
    range: TimeRange,
    filter: UsageFilter<'_>,
) -> Result<BTreeMap<BucketKey, Bucket>> {
    let mut result = BTreeMap::<BucketKey, Bucket>::new();
    if range.from_ms >= range.to_ms {
        return Ok(result);
    }
    for (row, activity) in calendar.usage_rows(store, range, filter)? {
        let (key, detail) = rollup_bucket(row);
        let bucket = result.entry(key).or_default();
        bucket.totals.add(detail.totals);
        bucket.last_active_ms = bucket.last_active_ms.max(Some(activity));
    }
    Ok(result)
}

fn retained_buckets(
    calendar: &Calendar,
    store: &Store,
    range: TimeRange,
    filter: UsageFilter<'_>,
) -> Result<BTreeMap<BucketKey, Bucket>> {
    let mut result = retained_totals(calendar, store, range, filter)?;
    for row in calendar.session_rows(store, range, filter)? {
        let key = BucketKey {
            day: row.local_date,
            harness: row.harness,
            project_id: row.project_id,
            model: row.model,
        };
        if let Some(bucket) = result.get_mut(&key) {
            bucket.sessions.insert(row.session_id);
        }
    }
    Ok(result)
}

pub(crate) fn event_buckets(
    store: &Store,
    calendar: &Calendar,
    range: TimeRange,
    filter: UsageFilter<'_>,
) -> Result<BTreeMap<BucketKey, Bucket>> {
    if calendar.zone.is_some() {
        return retained_buckets(calendar, store, range, filter);
    }
    let mut result = BTreeMap::<BucketKey, Bucket>::new();
    if range.from_ms < range.to_ms {
        let first = calendar.date(range.from_ms)?;
        let last = calendar.date(range.to_ms - 1)?;
        for (row, session, last_active) in store.daily_edge_usage(
            range,
            None,
            [&first, &last],
            calendar.offset_ms / 1_000,
            filter,
        )? {
            let (key, detail) = rollup_bucket(row);
            let bucket = result.entry(key).or_default();
            bucket.totals.add(detail.totals);
            bucket.sessions.insert(session);
            bucket.last_active_ms = bucket.last_active_ms.max(Some(last_active));
        }
    }
    Ok(result)
}

/// Use daily totals only when every contributing detail row still exists
/// and falls within exactly the requested stored dates.
pub(crate) fn complete_groups(
    store: &Store,
    calendar: &Calendar,
    range: TimeRange,
    filter: UsageFilter<'_>,
) -> Result<Option<BTreeMap<BucketKey, Bucket>>> {
    if calendar.zone.is_some() {
        return Ok(None);
    }
    if range.from_ms >= range.to_ms || filter.subscription_route.is_some() {
        return Ok(None);
    }
    let first = &calendar.date(range.from_ms)?;
    let last = &calendar.date(range.to_ms - 1)?;
    if store.complete_rollup_detail(first, last, range)?.is_none()
        || store.may_have_detail_outside_days(first, last, range)?
    {
        return Ok(None);
    }
    Ok(Some(
        store
            .rollup_groups(first, last, filter)?
            .into_iter()
            .map(rollup_bucket)
            .collect(),
    ))
}

// A range cutting through a day can still use hourly totals if all its
// detail survives and no timezone shift moves usage across the date bounds.
fn retained_groups(
    store: &Store,
    calendar: &Calendar,
    range: TimeRange,
    filter: UsageFilter<'_>,
) -> Result<Option<BTreeMap<BucketKey, Bucket>>> {
    if calendar.zone.is_some() {
        return Ok(None);
    }
    if let Some(groups) = complete_groups(store, calendar, range, filter)? {
        return Ok(Some(groups));
    }
    if range.from_ms >= range.to_ms || filter.subscription_route.is_some() {
        return Ok(None);
    }
    let first = calendar.date(range.from_ms)?;
    let last = calendar.date(range.to_ms - 1)?;
    if store.has_archived_usage(&first, &last)?
        || store.may_have_detail_outside_days(&first, &last, range)?
    {
        return Ok(None);
    }
    if let Some(days) = calendar.full_days(range)? {
        if store.rollup_activity_spills(
            &calendar.date(days.from_ms)?,
            &calendar.date(days.to_ms - 1)?,
            range,
        )? {
            return Ok(None);
        }
    }
    Ok(Some(retained_totals(calendar, store, range, filter)?))
}

pub(crate) struct RecapBuckets {
    pub(crate) groups: BTreeMap<BucketKey, Bucket>,
    pub(crate) longest: Option<tokencup_store::SessionRow>,
}

pub(crate) fn complete_recap_buckets(
    store: &Store,
    calendar: &Calendar,
    range: TimeRange,
) -> Result<Option<RecapBuckets>> {
    let Some(mut groups) = retained_groups(store, calendar, range, UsageFilter::default())? else {
        return Ok(None);
    };
    let longest = fill_activity(store, range, &mut groups, true)?;
    Ok(Some(RecapBuckets { groups, longest }))
}

// One pass over the session hours supplies membership, last activity, and
// optionally longest session. The projects page doesn't need session metadata.
fn fill_activity(
    store: &Store,
    range: TimeRange,
    buckets: &mut BTreeMap<BucketKey, Bucket>,
    rank_longest: bool,
) -> Result<Option<tokencup_store::SessionRow>> {
    let mut slots = Vec::with_capacity(buckets.len());
    let mut index = std::collections::HashMap::with_capacity(buckets.len());
    for (key, bucket) in buckets {
        // Borrow these keys so repeated hours never clone all four columns.
        index.insert(
            (
                key.day.as_str(),
                key.harness,
                key.project_id.as_str(),
                key.model.as_str(),
            ),
            slots.len(),
        );
        slots.push(bucket);
    }
    let longest =
        store.session_activity(range, rank_longest, |day, h, project, model, id, last| {
            let project = if project.is_empty() { UNKNOWN } else { project };
            if let Some(&pos) = index.get(&(day, h, project, model)) {
                let bucket = &mut slots[pos];
                bucket.last_active_ms = bucket.last_active_ms.max(Some(last));
                if !bucket.sessions.contains(id) {
                    bucket.sessions.insert(id.to_owned());
                }
            }
        })?;
    Ok(longest)
}

pub(crate) fn heavy_buckets(
    store: &Store,
    calendar: &Calendar,
    range: TimeRange,
    filter: UsageFilter<'_>,
) -> Result<BTreeMap<BucketKey, Bucket>> {
    overview_days(store, calendar, range, filter, false, true)
}

fn parse_stored_date(date: &str) -> Result<NaiveDate> {
    date.parse().map_err(|error| {
        StoreError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, error))
    })
}

/// Apply the login ranges to the existing rollup reader. Whole days use
/// rollups, while a switch or subscription start inside a day uses detail.
pub(crate) fn attributed_buckets(
    store: &Store,
    calendar: &Calendar,
    range: TimeRange,
    filter: UsageFilter<'_>,
    attribution: &Attribution,
) -> Result<BTreeMap<BucketKey, Bucket>> {
    let mut result = BTreeMap::<BucketKey, Bucket>::new();
    for (range, filter) in attribution.local_ranges(range, filter) {
        for (key, bucket) in overview_days(store, calendar, range, filter, true, false)? {
            result.entry(key).or_default().merge(bucket);
        }
    }
    Ok(result)
}

fn scan_totals(
    store: &Store,
    range: TimeRange,
    filter: UsageFilter<'_>,
    totals: &mut Totals,
) -> Result<()> {
    let (tokens, cost, requests) = store.event_usage_totals(range, filter)?;
    totals.add(Totals {
        tokens,
        cost,
        requests,
        ..Totals::default()
    });
    Ok(())
}

fn range_totals(
    store: &Store,
    calendar: &Calendar,
    range: TimeRange,
    filter: UsageFilter<'_>,
) -> Result<Totals> {
    if calendar.zone.is_some() {
        let mut totals = Totals::default();
        for bucket in filtered_buckets(store, calendar, range, filter)?.values() {
            totals.add(bucket.totals);
        }
        return Ok(totals);
    }
    let mut totals = Totals::default();
    if let Some(days) = calendar.full_days(range)? {
        let (tokens, cost, requests) = store.rollup_usage_totals(
            &calendar.date(days.from_ms)?,
            &calendar.date(days.to_ms - 1)?,
            filter,
        )?;
        totals.add(Totals {
            tokens,
            cost,
            requests,
            ..Totals::default()
        });
        for edge in [
            TimeRange {
                from_ms: range.from_ms,
                to_ms: days.from_ms,
            },
            TimeRange {
                from_ms: days.to_ms,
                to_ms: range.to_ms,
            },
        ] {
            if edge.from_ms < edge.to_ms {
                scan_totals(store, edge, filter, &mut totals)?;
            }
        }
    } else {
        scan_totals(store, range, filter, &mut totals)?;
    }
    Ok(totals)
}

#[derive(Default)]
pub(crate) struct Summary<'a> {
    pub(crate) totals: Totals,
    sessions: BTreeMap<Harness, SessionCount<'a>>,
}

#[derive(Default)]
struct SessionCount<'a> {
    ids: HashSet<&'a str>,
    lower_bound: u64,
}

impl<'a> Summary<'a> {
    pub(crate) fn add(&mut self, harness: Harness, bucket: &'a Bucket) {
        self.totals.add(bucket.totals);
        let count = self.sessions.entry(harness).or_default();
        count.ids.extend(bucket.sessions.iter().map(String::as_str));
        count.lower_bound = count
            .lower_bound
            .max(bucket.rollup_sessions.unwrap_or_default());
    }

    pub(crate) fn add_peer(
        &mut self,
        harness: Harness,
        totals: Totals,
        hashes: impl Iterator<Item = &'a str>,
    ) {
        self.totals.add(totals);
        self.sessions.entry(harness).or_default().ids.extend(hashes);
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.totals.add(other.totals);
        for (harness, sessions) in other.sessions {
            let count = self.sessions.entry(harness).or_default();
            count.ids.extend(sessions.ids);
            count.lower_bound = count.lower_bound.max(sessions.lower_bound);
        }
    }

    pub(crate) fn sessions(&self) -> u32 {
        count_u32(
            self.sessions
                .values()
                .map(|c| c.lower_bound.max(c.ids.len() as u64))
                .sum(),
        )
    }

    pub(crate) fn breakdown(self, key: &str, label: String, harness: Option<Harness>) -> Breakdown {
        Breakdown {
            key: key.to_owned(),
            label,
            harness,
            cost_usd: self.totals.cost,
            estimated_cost_usd: (self.totals.estimated_cost > 0.0)
                .then_some(self.totals.estimated_cost),
            unpriced_requests: (self.totals.unpriced != 0).then_some(self.totals.unpriced),
            tokens: self.totals.tokens,
            requests: self.totals.requests,
            sessions: self.sessions(),
        }
    }
}

fn harness_label(harness: Harness) -> &'static str {
    harness.display_name()
}

fn compare_breakdowns(a: &Breakdown, b: &Breakdown) -> std::cmp::Ordering {
    b.cost_usd
        .total_cmp(&a.cost_usd)
        .then_with(|| a.key.cmp(&b.key))
}

pub(crate) fn top_breakdowns<K: Ord + AsRef<str>>(
    groups: BTreeMap<K, Summary<'_>>,
    label: impl Fn(&str) -> String,
) -> Vec<Breakdown> {
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by(|(ka, a), (kb, b)| {
        b.totals
            .cost
            .total_cmp(&a.totals.cost)
            .then_with(|| ka.cmp(kb))
    });
    let mut other = Summary::default();
    let mut result = Vec::new();
    for (index, (key, totals)) in groups.into_iter().enumerate() {
        if index < 10 {
            result.push(totals.breakdown(key.as_ref(), label(key.as_ref()), None));
        } else {
            other.merge(totals);
        }
    }
    if other.totals.requests > 0 {
        result.push(other.breakdown("__other__", "Other".into(), None));
    }
    result
}

pub fn overview(ctx: &Ctx<'_>, range: TimeRange) -> Result<Overview> {
    overview_scoped(ctx, range, None)
}

#[derive(PartialEq)]
pub struct OverviewPeerClock {
    revision: String,
    label: String,
    local_day: i64,
    peer_days: Vec<Option<NaiveDate>>,
    current: bool,
    previous: bool,
}

/// Daily peer charts depend on each device's calendar, and can switch to a
/// relative range when the clock enters the current or comparison interval.
pub fn overview_peer_clock(ctx: &Ctx<'_>, range: TimeRange) -> Result<Option<OverviewPeerClock>> {
    let peers = ctx.store.peer_summaries()?;
    if peers.is_empty() {
        return Ok(None);
    }
    let now = ctx.now_ms;
    let width = range.to_ms.saturating_sub(range.from_ms);
    Ok(Some(OverviewPeerClock {
        revision: ctx.store.peer_summary_version()?,
        label: local_name(ctx),
        local_day: Calendar::for_settings(ctx.settings).day_start(now)?,
        peer_days: peers
            .values()
            .map(|peer| crate::peers::peer_date(peer, now))
            .collect(),
        current: (range.from_ms..range.to_ms).contains(&now),
        previous: (range.from_ms.saturating_sub(width)..range.from_ms).contains(&now),
    }))
}

pub fn overview_uses_hourly_series(range: TimeRange) -> bool {
    range.to_ms.saturating_sub(range.from_ms) <= OVERVIEW_HOURLY_LIMIT
}

pub fn overview_scoped(
    ctx: &Ctx<'_>,
    range: TimeRange,
    scope: Option<&DeviceScope>,
) -> Result<Overview> {
    ctx.store
        .read_snapshot(|| overview_snapshot(ctx, range, scope))
}

fn overview_snapshot(
    ctx: &Ctx<'_>,
    range: TimeRange,
    scope: Option<&DeviceScope>,
) -> Result<Overview> {
    let peers = Peers::load(ctx, scope)?;
    let calendar = Calendar::for_settings(ctx.settings);
    let width = range.to_ms.saturating_sub(range.from_ms);
    let hourly = overview_uses_hourly_series(range);
    let mut hours = BTreeMap::<i64, Totals>::new();
    let filter = peers.filter();
    let mut buckets = if !peers.local {
        BTreeMap::new()
    } else if hourly && filter != UsageFilter::default() {
        let attribution = peers.attribution.as_deref();
        let ranges = attribution
            .into_iter()
            .flat_map(|attribution| attribution.local_ranges(range, filter))
            .chain(attribution.is_none().then_some((range, filter)));
        let mut buckets = BTreeMap::<BucketKey, Bucket>::new();
        for (range, filter) in ranges {
            for hour in calendar.local_hours(ctx.store, range, filter)? {
                hours
                    .entry(calendar.floor(hour.first_ms, HOUR))
                    .or_default()
                    .add(Totals::from_hour(&hour));
            }
            let totals = if attribution.is_none() && calendar.has_archived_days(ctx.store, range)? {
                overview_days(ctx.store, &calendar, range, filter, false, false)?
            } else {
                filtered_buckets(ctx.store, &calendar, range, filter)?
            };
            for (key, bucket) in totals {
                buckets.entry(key).or_default().merge(bucket);
            }
        }
        buckets
    } else if let Some(attribution) = peers.attribution.as_deref() {
        if hourly {
            for (range, filter) in attribution.local_ranges(range, filter) {
                for hour in calendar.local_hours(ctx.store, range, filter)? {
                    hours
                        .entry(calendar.floor(hour.first_ms, HOUR))
                        .or_default()
                        .add(Totals::from_hour(&hour));
                }
            }
        }
        attributed_buckets(ctx.store, &calendar, range, filter, attribution)?
    } else if hourly && width > 0 {
        for hour in calendar.local_hours(ctx.store, range, filter)? {
            hours
                .entry(calendar.floor(hour.first_ms, HOUR))
                .or_default()
                .add(Totals::from_hour(&hour));
        }
        let first = calendar.date(range.from_ms)?;
        let last = calendar.date(range.to_ms - 1)?;
        if calendar.has_archived_days(ctx.store, range)? {
            overview_days(ctx.store, &calendar, range, filter, false, false)?
        } else if ctx
            .store
            .may_have_detail_outside_days(&first, &last, range)?
        {
            event_buckets(ctx.store, &calendar, range, filter)?
        } else {
            retained_buckets(&calendar, ctx.store, range, filter)?
        }
    } else if filter == UsageFilter::default() {
        if let Some(mut groups) = retained_groups(ctx.store, &calendar, range, filter)? {
            fill_activity(ctx.store, range, &mut groups, false)?;
            groups
        } else {
            overview_days(ctx.store, &calendar, range, filter, false, false)?
        }
    } else {
        overview_days(ctx.store, &calendar, range, filter, false, false)?
    };
    let mut by_device = Vec::new();
    if !buckets.is_empty() && peers.iter().next().is_some() {
        let mut local = Summary::default();
        for (key, bucket) in &buckets {
            local.add(key.harness, bucket);
        }
        by_device.push(local.breakdown(&ctx.store.local_device_id()?, local_name(ctx), None));
    }
    by_device.extend(peers.add_buckets(ctx, &calendar, range, None, &mut buckets, true)?);
    for (id, peer) in peers.iter() {
        if hourly {
            let (rows, shift) = peers.chart_hours(peer, &calendar, range)?;
            for (row, allocations, total) in peers.usage_hours(rows, peer, &calendar) {
                let time = calendar.floor(row.start_ms.saturating_add(shift), HOUR);
                let usage = peers.usage(id, &allocations, total);
                hours
                    .entry(time)
                    .or_default()
                    .add(Totals::from_peer(usage, 0.0));
            }
        }
    }
    by_device.sort_by(compare_breakdowns);
    let mut all = Summary::default();
    let mut harnesses = BTreeMap::<Harness, Summary>::new();
    let mut projects = BTreeMap::<&str, Summary>::new();
    let mut models = BTreeMap::<_, Summary>::new();
    let mut days = BTreeMap::<&str, Totals>::new();
    let mut harness_days = BTreeMap::<Harness, BTreeMap<&str, Totals>>::new();
    for (key, bucket) in &buckets {
        all.add(key.harness, bucket);
        harnesses
            .entry(key.harness)
            .or_default()
            .add(key.harness, bucket);
        projects
            .entry(&key.project_id)
            .or_default()
            .add(key.harness, bucket);
        models
            .entry(tokencup_model::ServiceTier::identity(&key.model))
            .or_default()
            .add(key.harness, bucket);
        if !hourly {
            days.entry(&key.day).or_default().add(bucket.totals);
            harness_days
                .entry(key.harness)
                .or_default()
                .entry(&key.day)
                .or_default()
                .add(bucket.totals);
        }
    }
    let mut by_harness: Vec<_> = harnesses
        .into_iter()
        .map(|(h, group)| group.breakdown(h.as_str(), harness_label(h).into(), Some(h)))
        .collect();
    by_harness.sort_by(compare_breakdowns);
    let series = if hourly {
        if width <= 0 {
            Vec::new()
        } else {
            (calendar.floor(range.from_ms, HOUR)..range.to_ms)
                .step_by(HOUR as usize)
                .map(|ts| hours.get(&ts).copied().unwrap_or_default().point(ts))
                .collect()
        }
    } else {
        calendar.daily_series(range, &days)?
    };
    let series_by_harness = if hourly {
        None
    } else {
        Some(
            harness_days
                .into_iter()
                .map(|(harness, days)| {
                    Ok(HarnessSeries {
                        harness,
                        points: calendar.daily_series(range, &days)?,
                    })
                })
                .collect::<Result<_>>()?,
        )
    };
    let vs_previous = previous_delta(ctx.store, &calendar, range, all.totals, &peers)?;

    let mut names = ctx.store.project_names()?;
    for (id, record) in peers.projects() {
        names.entry(id).or_insert(record.name);
    }
    Ok(Overview {
        range,
        cost_usd: all.totals.cost,
        estimated_cost_usd: (all.totals.estimated_cost > 0.0).then_some(all.totals.estimated_cost),
        unpriced_requests: (all.totals.unpriced != 0).then_some(all.totals.unpriced),
        tokens: all.totals.tokens,
        requests: all.totals.requests,
        sessions: all.sessions(),
        active_projects: count_u32(
            (projects.len() - usize::from(projects.contains_key(UNKNOWN))) as u64,
        ),
        cache_hit_rate: all.totals.tokens.cache_hit_rate(),
        cache_savings_usd: all.totals.savings,
        error_rate: all.totals.error_rate(),
        by_harness,
        by_project: top_breakdowns(projects, |id| {
            names
                .get(id)
                .map_or(
                    if id == UNKNOWN { "No project" } else { id },
                    String::as_str,
                )
                .to_owned()
        }),
        by_model: top_breakdowns(models, str::to_owned),
        series,
        vs_previous,
        series_by_harness,
        by_device: (by_device.len() > 1).then_some(by_device),
    })
}

pub(crate) fn previous_delta(
    store: &Store,
    calendar: &Calendar,
    range: TimeRange,
    current: Totals,
    peers: &Peers,
) -> Result<Option<Delta>> {
    let width = range.to_ms.saturating_sub(range.from_ms);
    if width <= 0 {
        return Ok(None);
    }
    let previous_range = TimeRange {
        from_ms: range.from_ms.saturating_sub(width),
        to_ms: range.from_ms,
    };
    let filter = peers.filter();
    let mut previous = if !peers.local {
        Totals::default()
    } else if let Some(attribution) = peers.attribution.as_deref() {
        let mut total = Totals::default();
        for bucket in
            attributed_buckets(store, calendar, previous_range, filter, attribution)?.values()
        {
            total.add(bucket.totals);
        }
        total
    } else if width <= OVERVIEW_HOURLY_LIMIT
        && !calendar.has_archived_days(store, previous_range)?
    {
        let mut totals = Totals::default();
        store.analytics_usage(previous_range, filter, None, |_, _, _, usage| {
            totals.tokens.add(&usage.tokens);
            totals.cost += usage.cost_usd;
            totals.requests += usage.requests;
        })?;
        totals
    } else {
        range_totals(store, calendar, previous_range, filter)?
    };
    for (id, peer) in peers.iter() {
        for (_, allocations, total) in
            peers.usage_days(peer, calendar, previous_range, peers.attribution.as_deref())?
        {
            previous.add(Totals::from_peer(peers.usage(id, &allocations, total), 0.0));
        }
    }
    Ok(Some(Delta {
        cost_pct: change(current.cost, previous.cost),
        tokens_pct: change(
            current.tokens.total() as f64,
            previous.tokens.total() as f64,
        ),
        requests_pct: change(current.requests as f64, previous.requests as f64),
    }))
}

fn change(current: f64, previous: f64) -> Option<f64> {
    if previous != 0.0 {
        Some((current - previous) / previous * 100.0)
    } else {
        None
    }
}

#[derive(Default)]
pub(crate) struct Project<'a> {
    summary: Summary<'a>,
    days: BTreeMap<&'a str, Totals>,
    models: BTreeMap<std::borrow::Cow<'a, str>, Summary<'a>>,
    harnesses: BTreeMap<Harness, Summary<'a>>,
    last_active_ms: Option<i64>,
}

pub fn projects(ctx: &Ctx<'_>, range: TimeRange) -> Result<Vec<ProjectSummary>> {
    projects_scoped(ctx, range, None)
}

pub fn projects_scoped(
    ctx: &Ctx<'_>,
    range: TimeRange,
    scope: Option<&DeviceScope>,
) -> Result<Vec<ProjectSummary>> {
    ctx.store.read_snapshot(|| {
        let peers = Peers::load(ctx, scope)?;
        projects_for(ctx, range, peers.filter(), &peers)
    })
}

pub fn project(ctx: &Ctx<'_>, id: &str, range: TimeRange) -> Result<Option<ProjectSummary>> {
    project_scoped(ctx, id, range, None)
}

pub fn project_scoped(
    ctx: &Ctx<'_>,
    id: &str,
    range: TimeRange,
    scope: Option<&DeviceScope>,
) -> Result<Option<ProjectSummary>> {
    ctx.store.read_snapshot(|| {
        let id = ctx
            .store
            .canonical_project_id(id)?
            .unwrap_or_else(|| id.to_owned());
        let peers = Peers::load(ctx, scope)?;
        if peers.filter().project_id.is_some_and(|scoped| scoped != id) {
            return Ok(None);
        }
        let filter = UsageFilter {
            project_id: Some(&id),
            include_hidden: true,
            ..peers.filter()
        };
        let mut summary = projects_for(ctx, range, filter, &peers)?.into_iter().next();
        if let Some(proj) = &mut summary {
            proj.task_stats = Some(compute_project_task_stats(ctx, &id, range, &peers)?);
        }
        Ok(summary)
    })
}

fn local_day_start_offset(calendar: &Calendar, ts_ms: i64, add_days: i64) -> Result<i64> {
    let tz = calendar.time_zone();
    let zoned_ms = jiff::Timestamp::from_millisecond(ts_ms)
        .ok()
        .and_then(|ts| {
            let date = ts.to_zoned(tz.clone()).date();
            let shifted = date.checked_add(jiff::ToSpan::days(add_days)).ok()?;
            let zoned = shifted.at(0, 0, 0, 0).to_zoned(tz).ok()?;
            Some(zoned.timestamp().as_millisecond())
        });
    if let Some(ms) = zoned_ms {
        return Ok(ms);
    }
    Ok(calendar
        .day_start(ts_ms)?
        .saturating_add(add_days.saturating_mul(DAY)))
}

fn project_stats_buckets(calendar: &Calendar, range: TimeRange) -> Result<(i64, Vec<i64>)> {
    let span = range.to_ms.saturating_sub(range.from_ms);
    if span <= 0 {
        return Ok((HOUR, Vec::new()));
    }
    let d0 = local_day_start_offset(calendar, range.from_ms, 0)?;
    let d1 = local_day_start_offset(calendar, range.to_ms - 1, 1)?;
    let days = ((d1.saturating_sub(d0)) as f64 / DAY as f64).round() as i64;
    let bucket_ms = if days <= 1 || span <= DAY {
        HOUR
    } else if days <= 62 {
        DAY
    } else {
        7 * DAY
    };
    let step_days = (bucket_ms / DAY).max(1);
    let n = if bucket_ms == HOUR {
        (span as u64).div_ceil(HOUR as u64).max(1) as usize
    } else {
        (days.max(1) as u64).div_ceil(step_days as u64).max(1) as usize
    };
    let mut starts = Vec::with_capacity(n);
    for i in 0..n {
        let start = if bucket_ms == HOUR {
            range
                .from_ms
                .saturating_add((i as i64).saturating_mul(HOUR))
        } else {
            local_day_start_offset(
                calendar,
                range.from_ms,
                (i as i64).saturating_mul(step_days),
            )?
        };
        starts.push(start);
    }
    Ok((bucket_ms, starts))
}

fn compute_project_task_stats(
    ctx: &Ctx<'_>,
    id: &str,
    range: TimeRange,
    peers: &Peers,
) -> Result<ProjectTaskStats> {
    let calendar = Calendar::for_settings(ctx.settings);
    let (bucket_ms, starts) = project_stats_buckets(&calendar, range)?;
    let mut stats = if !peers.local {
        ProjectTaskStats {
            root_tasks: 0,
            raw_sessions: 0,
            avg_task_duration_ms: 0.0,
            avg_session_duration_ms: 0.0,
            longest_task: None,
            longest_session: None,
            busy_ms: None,
            awaiting_user_ms: None,
            bucket_ms,
            buckets: starts
                .iter()
                .map(|&ts_ms| ProjectActivityBucket {
                    ts_ms,
                    tasks: 0,
                    sessions: 0,
                })
                .collect(),
            by_harness_counts: Vec::new(),
        }
    } else if peers.attribution.is_none() && peers.filter() == UsageFilter::default() {
        ctx.store
            .project_task_stats(id, range, bucket_ms, &starts)?
    } else {
        let attribution = peers.attribution.as_deref();
        let query = SessionQuery {
            range: Some(range),
            project_id: Some(id.to_owned()),
            group_by_task: Some(false),
            limit: u32::MAX,
            offset: 0,
            ..SessionQuery::default()
        };
        let rows = ctx.store.sessions_filtered(
            &query,
            attribution.map(Attribution::periods),
            attribution.map_or(&[], Attribution::prefixes),
            i64::MIN,
            peers.filter(),
        )?;
        ctx.store.project_task_stats_from_filtered_rows(
            rows,
            Some(id),
            range,
            bucket_ms,
            &starts,
        )?
    };

    if peers.iter().next().is_some() {
        let peer_query = SessionQuery {
            range: Some(range),
            project_id: Some(id.to_owned()),
            limit: u32::MAX,
            offset: 0,
            ..SessionQuery::default()
        };
        let peer_rows = crate::peer_sessions(ctx, &peer_query, peers, u32::MAX)?;
        if !peer_rows.is_empty() {
            let mut task_dur_sum = stats.avg_task_duration_ms * f64::from(stats.root_tasks);
            let mut raw_dur_sum = stats.avg_session_duration_ms * f64::from(stats.raw_sessions);
            let mut by_h: BTreeMap<Harness, (u32, u32)> = stats
                .by_harness_counts
                .iter()
                .map(|c| (c.harness, (c.tasks, c.sessions)))
                .collect();
            for p in peer_rows {
                let dur = p.last_active_ms.saturating_sub(p.started_ms).max(0);
                stats.root_tasks = stats.root_tasks.saturating_add(1);
                stats.raw_sessions = stats.raw_sessions.saturating_add(1);
                task_dur_sum += dur as f64;
                raw_dur_sum += dur as f64;
                let item = ProjectLongestItem {
                    harness: p.harness,
                    session_id: p.session_id,
                    title: p.title,
                    duration_ms: dur,
                };
                if stats
                    .longest_task
                    .as_ref()
                    .is_none_or(|cur| dur > cur.duration_ms)
                {
                    stats.longest_task = Some(item.clone());
                }
                if stats
                    .longest_session
                    .as_ref()
                    .is_none_or(|cur| dur > cur.duration_ms)
                {
                    stats.longest_session = Some(item);
                }
                let entry = by_h.entry(p.harness).or_default();
                entry.0 += 1;
                entry.1 += 1;
                if !starts.is_empty() {
                    let clamped = p.started_ms.max(range.from_ms);
                    let pos = starts.partition_point(|&b| b <= clamped);
                    let idx = pos.saturating_sub(1);
                    if let Some(bucket) = stats.buckets.get_mut(idx) {
                        bucket.tasks += 1;
                        bucket.sessions += 1;
                    }
                }
            }
            stats.avg_task_duration_ms = if stats.root_tasks > 0 {
                task_dur_sum / f64::from(stats.root_tasks)
            } else {
                0.0
            };
            stats.avg_session_duration_ms = if stats.raw_sessions > 0 {
                raw_dur_sum / f64::from(stats.raw_sessions)
            } else {
                0.0
            };
            stats.by_harness_counts = by_h
                .into_iter()
                .map(|(harness, (tasks, sessions))| ProjectHarnessCount {
                    harness,
                    tasks,
                    sessions,
                })
                .collect();
        }
    }

    Ok(stats)
}

/// A stored day can straddle the chart's local day or week after a
/// timezone change. Both ends must map to the same chart point to batch it.
fn complete_project_groups(
    store: &Store,
    calendar: &Calendar,
    axis: &Axis,
    range: TimeRange,
) -> Result<Option<BTreeMap<BucketKey, Bucket>>> {
    if axis.bucket == SeriesBucket::Hour {
        return Ok(None);
    }
    let Some(mut groups) = complete_groups(store, calendar, range, UsageFilter::default())? else {
        return Ok(None);
    };
    for (first, last) in store.retained_day_spans(range)? {
        if axis.index(first) != axis.index(last) {
            return Ok(None);
        }
    }
    fill_activity(store, range, &mut groups, false)?;
    // Fall back to the timestamp reads if a dirty summary has no activity.
    Ok(groups
        .values()
        .all(|bucket| bucket.last_active_ms.and_then(|t| axis.index(t)).is_some())
        .then_some(groups))
}

fn projects_for_complete_fast(
    ctx: &Ctx<'_>,
    calendar: &Calendar,
    axis: &Axis,
    range: TimeRange,
    filter: UsageFilter<'_>,
) -> Result<Option<Vec<ProjectSummary>>> {
    if calendar.zone.is_some() {
        return Ok(None);
    }
    if axis.bucket == SeriesBucket::Hour
        || range.from_ms >= range.to_ms
        || filter.subscription_route.is_some()
        || filter.harness.is_some()
        || filter.model.is_some()
        || !filter.model_prefixes.is_empty()
        || filter.project_id == Some(UNKNOWN)
    {
        return Ok(None);
    }
    let first = calendar.date(range.from_ms)?;
    let last = calendar.date(range.to_ms - 1)?;
    if ctx
        .store
        .complete_rollup_detail(&first, &last, range)?
        .is_none()
        || ctx
            .store
            .may_have_detail_outside_days(&first, &last, range)?
    {
        return Ok(None);
    }
    let day_bounds = ctx.store.retained_day_bounds_in_range(range)?;
    let mut day_axis_idx: std::collections::HashMap<String, usize> =
        std::collections::HashMap::with_capacity(day_bounds.len());
    for (day, d_first, d_last) in day_bounds {
        let idx_first = axis.index(d_first);
        let idx_last = axis.index(d_last);
        if idx_first != idx_last {
            return Ok(None);
        }
        let Some(idx) = idx_last else {
            return Ok(None);
        };
        day_axis_idx.insert(day, idx);
    }
    let Some(activity) = ctx.store.project_activity_fast(
        range,
        &first,
        &last,
        filter.project_id,
        filter.include_hidden,
    )?
    else {
        return Ok(None);
    };
    let rollups = ctx.store.rollup_groups(&first, &last, filter)?;

    #[derive(Default)]
    struct FastProject {
        totals: Totals,
        by_harness: BTreeMap<Harness, Totals>,
        by_model: BTreeMap<String, Totals>,
        series: Vec<SeriesPoint>,
    }

    let mut by_proj: BTreeMap<String, FastProject> = BTreeMap::new();
    for row in rollups {
        if row.requests == 0 || row.project_id == UNKNOWN {
            continue;
        }
        let Some(&idx) = day_axis_idx.get(&row.local_date) else {
            return Ok(None);
        };
        if !activity
            .last_active_by_project
            .contains_key(&row.project_id)
        {
            return Ok(None);
        }
        let totals = Totals::from_rollup(&row);
        let entry = by_proj
            .entry(row.project_id)
            .or_insert_with(|| FastProject {
                series: axis
                    .starts
                    .iter()
                    .map(|&ts| Totals::default().point(ts))
                    .collect(),
                ..FastProject::default()
            });
        entry.totals.add(totals);
        entry.by_harness.entry(row.harness).or_default().add(totals);
        let base_model = tokencup_model::ServiceTier::identity(&row.model);
        if let Some(m_totals) = entry.by_model.get_mut(base_model.as_ref()) {
            m_totals.add(totals);
        } else {
            entry.by_model.insert(base_model.into_owned(), totals);
        }
        let pt = &mut entry.series[idx];
        pt.cost_usd += totals.cost;
        pt.tokens += totals.tokens.total();
        pt.requests += totals.requests;
    }

    let make_breakdown =
        |key: &str, label: String, harness: Option<Harness>, totals: Totals, sessions: u64| {
            Breakdown {
                key: key.to_owned(),
                label,
                harness,
                cost_usd: totals.cost,
                estimated_cost_usd: (totals.estimated_cost > 0.0).then_some(totals.estimated_cost),
                unpriced_requests: (totals.unpriced != 0).then_some(totals.unpriced),
                tokens: totals.tokens,
                requests: totals.requests,
                sessions: count_u32(sessions),
            }
        };

    let finish_one = |record: ProjectRecord, proj: FastProject| -> ProjectSummary {
        let harnesses: Vec<Harness> = proj.by_harness.keys().copied().collect();
        let mut total_sessions = 0_u64;
        let mut by_harness: Vec<Breakdown> = proj
            .by_harness
            .into_iter()
            .map(|(h, t)| {
                let s = activity
                    .harness_sessions
                    .get(&(record.id.clone(), h))
                    .copied()
                    .unwrap_or(0);
                total_sessions = total_sessions.saturating_add(s);
                make_breakdown(h.as_str(), harness_label(h).into(), Some(h), t, s)
            })
            .collect();
        by_harness.sort_by(compare_breakdowns);

        let mut by_model: Vec<Breakdown> = proj
            .by_model
            .into_iter()
            .map(|(model, t)| {
                let s = activity
                    .model_sessions
                    .get(&(record.id.clone(), model.clone()))
                    .copied()
                    .unwrap_or(0);
                make_breakdown(&model, model.clone(), None, t, s)
            })
            .collect();
        by_model.sort_by(compare_breakdowns);
        by_model.truncate(5);
        let top_model = by_model.first().map(|item| item.key.clone());
        let last_active_ms = activity
            .last_active_by_project
            .get(&record.id)
            .copied()
            .unwrap_or(range.from_ms);
        ProjectSummary {
            id: record.id,
            name: record.name,
            root_path: record.root_path,
            remote: record.remote,
            paths: record.paths,
            hidden: record.hidden,
            by_harness,
            by_model,
            cost_usd: proj.totals.cost,
            estimated_cost_usd: (proj.totals.estimated_cost > 0.0)
                .then_some(proj.totals.estimated_cost),
            unpriced_requests: (proj.totals.unpriced != 0).then_some(proj.totals.unpriced),
            tokens: proj.totals.tokens,
            requests: proj.totals.requests,
            sessions: count_u32(total_sessions),
            last_active_ms,
            harnesses,
            top_model,
            series: proj.series,
            series_bucket: Some(axis.bucket),
            task_stats: None,
        }
    };

    let mut result = Vec::with_capacity(by_proj.len());
    for record in ctx.store.project_records()? {
        if let Some(proj) = by_proj.remove(record.id.as_str()) {
            result.push(finish_one(record, proj));
        }
    }
    for (id, proj) in by_proj {
        let record = project_record(&id, id.clone());
        result.push(finish_one(record, proj));
    }
    result.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(Some(result))
}

fn projects_for(
    ctx: &Ctx<'_>,
    range: TimeRange,
    filter: UsageFilter<'_>,
    peers: &Peers,
) -> Result<Vec<ProjectSummary>> {
    let calendar = Calendar::for_settings(ctx.settings);
    let axis = Axis::in_zone(range, SeriesBucket::Auto, calendar.time_zone())?;
    if axis.starts.is_empty() {
        return Ok(Vec::new());
    }
    if peers.local && peers.attribution.is_none() && peers.iter().next().is_none() {
        if let Some(fast) = projects_for_complete_fast(ctx, &calendar, &axis, range, filter)? {
            return Ok(fast);
        }
    }
    let mut buckets = BTreeMap::<BucketKey, Bucket>::new();
    let mut points = BTreeMap::new();
    for (period, filter) in local_ranges(peers, range, filter) {
        if peers.attribution.is_none() && filter == UsageFilter::default() {
            if let Some(groups) = complete_project_groups(ctx.store, &calendar, &axis, period)? {
                for (key, bucket) in &groups {
                    if let Some(index) = bucket.last_active_ms.and_then(|t| axis.index(t)) {
                        add_project_point(
                            &axis,
                            &mut points,
                            &key.project_id,
                            index,
                            bucket.totals,
                        );
                    }
                }
                buckets = groups;
                continue;
            }
        }
        for (index, span) in axis.spans(period) {
            for (row, last_active) in calendar.usage_rows(ctx.store, span, filter)? {
                let (key, detail) = rollup_bucket(row);
                add_project_point(&axis, &mut points, &key.project_id, index, detail.totals);
                let bucket = buckets.entry(key).or_default();
                bucket.totals.add(detail.totals);
                bucket.last_active_ms = bucket.last_active_ms.max(Some(last_active));
            }
        }
        for row in calendar.session_rows(ctx.store, period, filter)? {
            let key = BucketKey {
                day: row.local_date,
                harness: row.harness,
                project_id: row.project_id,
                model: row.model,
            };
            if let Some(bucket) = buckets.get_mut(&key) {
                bucket.sessions.insert(row.session_id);
            }
        }
        if let Some((first, last)) = axis.full_dates(period)? {
            let mut archived = BTreeMap::<_, u64>::new();
            ctx.store.analytics_archived_usage(
                &first,
                &last,
                filter,
                |day, harness, model, project, usage| {
                    let project_id = project.unwrap_or(UNKNOWN);
                    let totals = Totals {
                        tokens: usage.tokens,
                        cost: usage.cost_usd,
                        requests: usage.requests,
                        errors: usage.errors,
                        estimated_cost: usage.estimated_cost_usd,
                        unpriced: usage.unpriced_requests,
                        ..Totals::default()
                    };
                    if let Some(index) = axis.date_index(day)? {
                        // Only the date survives pruning. Use its first bucket.
                        add_project_point(&axis, &mut points, project_id, index, totals);
                        let key = BucketKey {
                            day: day.into(),
                            harness,
                            project_id: project_id.into(),
                            model: model.into(),
                        };
                        archived.insert(key.clone(), 0);
                        buckets.entry(key).or_default().totals.add(totals);
                    }
                    Ok(())
                },
            )?;
            if !archived.is_empty() && filter.subscription_route.is_none() {
                for row in ctx
                    .store
                    .rollup_sessions(&first, &last, period, filter, true)?
                {
                    let key = BucketKey {
                        day: row.local_date,
                        harness: row.harness,
                        project_id: row.project_id,
                        model: row.model,
                    };
                    if let Some(count) = archived.get_mut(&key) {
                        *count += 1;
                    }
                }
                for (key, count) in archived {
                    if let Some(bucket) = buckets.get_mut(&key) {
                        bucket.rollup_sessions = bucket.rollup_sessions.max(Some(count));
                    }
                }
            }
        }
    }
    if peers.iter().next().is_some() {
        let mut peer_buckets = BTreeMap::new();
        peers.add_buckets(
            ctx,
            &calendar,
            range,
            filter.project_id,
            &mut peer_buckets,
            false,
        )?;
        for (key, bucket) in peer_buckets {
            // Project attribution in synced summaries is daily. A date
            // selected by the peer calendar can straddle the caller's edge.
            let index = axis.date_index(&key.day)?.unwrap_or(axis.starts.len() - 1);
            add_project_point(&axis, &mut points, &key.project_id, index, bucket.totals);
            buckets.entry(key).or_default().merge(bucket);
        }
    }
    let mut projects = BTreeMap::<&str, Project>::new();
    for (key, bucket) in &buckets {
        if bucket.totals.requests == 0
            || (key.project_id == UNKNOWN
                && peers.attribution.is_none()
                && filter.project_id != Some(UNKNOWN))
        {
            continue;
        }
        projects
            .entry(&key.project_id)
            .or_default()
            .add(&calendar, key, bucket)?;
    }
    let mut result = Vec::with_capacity(projects.len());
    for record in ctx.store.project_records()? {
        if let Some(project) = projects.remove(record.id.as_str()) {
            let series = points.remove(record.id.as_str()).unwrap_or_default();
            result.push(project.finish_with_series(range, record, series, Some(axis.bucket)));
        }
    }
    let mut peer_records = peers.projects();
    for (id, project) in projects {
        let record = peer_records.remove(id).unwrap_or_else(|| {
            project_record(id, if id == UNKNOWN { "No project" } else { id }.into())
        });
        let series = points.remove(id).unwrap_or_default();
        result.push(project.finish_with_series(range, record, series, Some(axis.bucket)));
    }
    result.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(result)
}

fn add_project_point(
    axis: &Axis,
    points: &mut BTreeMap<String, Vec<SeriesPoint>>,
    project: &str,
    index: usize,
    totals: Totals,
) {
    let series = points.entry(project.to_owned()).or_insert_with(|| {
        axis.starts
            .iter()
            .map(|&ts| Totals::default().point(ts))
            .collect()
    });
    let point = &mut series[index];
    point.cost_usd += totals.cost;
    point.tokens += totals.tokens.total();
    point.requests += totals.requests;
}

impl<'a> Project<'a> {
    pub(crate) fn add(
        &mut self,
        calendar: &Calendar,
        key: &'a BucketKey,
        bucket: &'a Bucket,
    ) -> Result<()> {
        self.summary.add(key.harness, bucket);
        self.days.entry(&key.day).or_default().add(bucket.totals);
        self.models
            .entry(tokencup_model::ServiceTier::identity(&key.model))
            .or_default()
            .add(key.harness, bucket);
        self.harnesses
            .entry(key.harness)
            .or_default()
            .add(key.harness, bucket);
        // Rollups retain the day, but no timestamp, once all its detail is pruned.
        let last_active = match bucket.last_active_ms {
            Some(ts) => ts,
            None => {
                let date = parse_stored_date(&key.day)?;
                calendar.start_of_date(date)
            }
        };
        self.last_active_ms = self.last_active_ms.max(Some(last_active));
        Ok(())
    }
    pub(crate) fn finish(
        self,
        calendar: &Calendar,
        range: TimeRange,
        record: ProjectRecord,
    ) -> Result<ProjectSummary> {
        let series = calendar.daily_series(range, &self.days)?;
        Ok(self.finish_with_series(range, record, series, None))
    }

    fn finish_with_series(
        self,
        range: TimeRange,
        record: ProjectRecord,
        series: Vec<SeriesPoint>,
        series_bucket: Option<SeriesBucket>,
    ) -> ProjectSummary {
        let harnesses = self.harnesses.keys().copied().collect();
        let mut by_harness: Vec<_> = self
            .harnesses
            .into_iter()
            .map(|(h, summary)| summary.breakdown(h.as_str(), harness_label(h).into(), Some(h)))
            .collect();
        by_harness.sort_by(compare_breakdowns);
        let mut by_model: Vec<_> = self
            .models
            .into_iter()
            .map(|(model, summary)| summary.breakdown(&model, model.to_string(), None))
            .collect();
        by_model.sort_by(compare_breakdowns);
        by_model.truncate(5);
        let top_model = by_model.first().map(|item| item.key.clone());
        ProjectSummary {
            id: record.id,
            name: record.name,
            root_path: record.root_path,
            remote: record.remote,
            paths: record.paths,
            hidden: record.hidden,
            by_harness,
            by_model,
            cost_usd: self.summary.totals.cost,
            estimated_cost_usd: (self.summary.totals.estimated_cost > 0.0)
                .then_some(self.summary.totals.estimated_cost),
            unpriced_requests: (self.summary.totals.unpriced != 0)
                .then_some(self.summary.totals.unpriced),
            tokens: self.summary.totals.tokens,
            requests: self.summary.totals.requests,
            sessions: self.summary.sessions(),
            last_active_ms: self.last_active_ms.unwrap_or(range.from_ms),
            harnesses,
            top_model,
            series,
            series_bucket,
            task_stats: None,
        }
    }
}

pub fn heatmap(ctx: &Ctx<'_>, year: i32) -> Result<Vec<HeatmapCell>> {
    heatmap_scoped(ctx, year, None)
}

pub fn heatmap_scoped(
    ctx: &Ctx<'_>,
    year: i32,
    scope: Option<&DeviceScope>,
) -> Result<Vec<HeatmapCell>> {
    ctx.store
        .read_snapshot(|| heatmap_snapshot(ctx, year, scope))
}

fn heatmap_snapshot(
    ctx: &Ctx<'_>,
    year: i32,
    scope: Option<&DeviceScope>,
) -> Result<Vec<HeatmapCell>> {
    if !(0..=9999).contains(&year) {
        return Ok(Vec::new());
    }
    let first = format!("{year:04}-01-01");
    let last = format!("{year:04}-12-31");
    let mut days = BTreeMap::<String, Totals>::new();
    let peers = Peers::load(ctx, scope)?;
    let cal = Calendar::for_settings(ctx.settings);
    if cal.zone.is_none() && peers.local && peers.attribution.is_none() {
        for row in ctx
            .store
            .rollups_by_local_date(&first, &last, peers.filter())?
        {
            let totals = Totals::from_rollup(&row);
            days.entry(row.local_date).or_default().add(totals);
        }
    }
    if let (Some(first), Some(last)) = (
        NaiveDate::from_ymd_opt(year, 1, 1),
        NaiveDate::from_ymd_opt(year, 12, 31),
    ) {
        let range = TimeRange {
            from_ms: cal.start_of_date(first),
            to_ms: cal.start_of_date(last.succ_opt().ok_or(StoreError::Timestamp(0))?),
        };
        if peers.local {
            if cal.zone.is_some() && peers.attribution.is_none() {
                for (key, bucket) in filtered_buckets(ctx.store, &cal, range, peers.filter())? {
                    days.entry(key.day).or_default().add(bucket.totals);
                }
            }
            if let Some(attribution) = peers.attribution.as_deref() {
                for (key, bucket) in
                    attributed_buckets(ctx.store, &cal, range, peers.filter(), attribution)?
                {
                    days.entry(key.day).or_default().add(bucket.totals);
                }
            }
        }
        for (id, peer) in peers.iter() {
            for (row, allocations, total) in
                peers.usage_days(peer, &cal, range, peers.attribution.as_deref())?
            {
                let usage = peers.usage(id, &allocations, total);
                if usage.requests != 0 {
                    days.entry(row.date.clone())
                        .or_default()
                        .add(Totals::from_peer(usage, 0.0));
                }
            }
        }
    }
    Ok(days
        .into_iter()
        .map(|(date, totals)| HeatmapCell {
            date,
            cost_usd: totals.cost,
            tokens: totals.tokens.total(),
            requests: totals.requests,
        })
        .collect())
}

#[cfg(test)]
pub(crate) mod heavy_read_tests {
    use super::*;
    use tokencup_model::{UsageEvent, UsageSink};

    pub(crate) fn fixture() -> (Store, i64) {
        let calendar = Calendar::current();
        let start = calendar.floor(1_767_225_600_000, DAY);
        let mut store = Store::open_in_memory().unwrap();
        let rows = (0..126)
            .map(|index| {
                let ts_ms = start + (index / 42) * DAY + (index % 42) * (HOUR / 2) + 17;
                UsageEvent {
                    id: format!("fixture-{index}"),
                    harness: Harness::Codex,
                    session_id: format!("session-{}", index % 4),
                    project_id: None,
                    cwd: Some(format!("/b55-fixture/project-{}", index % 2)),
                    git_branch: None,
                    model: format!("model-{}", index % 3),
                    ts_ms,
                    tokens: TokenCounts {
                        input: 200,
                        output: 75 + index as u64 % 4,
                        cache_read: 99,
                        ..Default::default()
                    },
                    cost_usd: Some(0.125),
                    latency_ms: Some(900 + index % 3),
                    ttft_ms: (index % 7 != 0).then_some(50 + index % 3),
                    timing_estimated: index % 2 != 0,
                    tool_calls: 1,
                    tool_names: vec!["fixture-tool".into()],
                    is_error: index % 5 == 0,
                    capture: Default::default(),
                    is_subagent: false,
                }
            })
            .collect();
        store.insert_events(rows).unwrap();
        (store, start)
    }

    #[test]
    fn project_batching_rejects_stored_days_that_span_two_chart_points() {
        let (store, start) = fixture();
        let calendar = Calendar::current();
        let range = TimeRange {
            from_ms: start,
            to_ms: start + 3 * DAY,
        };
        let mut axis = Axis::new(range, SeriesBucket::Day).unwrap();
        // Simulate a zone change crossing the middle of the first stored day.
        axis.starts[1] = start + 12 * HOUR;
        assert!(complete_project_groups(&store, &calendar, &axis, range)
            .unwrap()
            .is_none());
    }

    #[test]
    fn recap_matches_detail_for_full_and_partial_days() {
        let (mut store, start) = fixture();
        let calendar = Calendar::current();
        let range = TimeRange {
            from_ms: start + 1,
            to_ms: start + 3 * DAY - 1,
        };
        let compare = |store: &Store, range| {
            let RecapBuckets { groups, longest } = complete_recap_buckets(store, &calendar, range)
                .unwrap()
                .unwrap();
            let expected = heavy_buckets(store, &calendar, range, UsageFilter::default()).unwrap();
            assert_eq!(groups.len(), expected.len());
            for (key, old) in expected {
                let current = &groups[&key];
                assert_eq!(current.sessions, old.sessions);
                assert_eq!(current.last_active_ms, old.last_active_ms);
                assert_eq!(current.totals.tokens, old.totals.tokens);
                assert_eq!(current.totals.requests, old.totals.requests);
                assert_eq!(current.totals.cost, old.totals.cost);
            }
            assert_eq!(longest, store.longest_session(range).unwrap());
        };
        compare(&store, range);
        let hidden = store.project_records().unwrap().remove(0);
        store.set_project_hidden(&hidden.id, true).unwrap();
        compare(&store, range);
        let partial = TimeRange {
            from_ms: start + HOUR,
            ..range
        };
        assert!(
            complete_groups(&store, &calendar, partial, UsageFilter::default())
                .unwrap()
                .is_none()
        );
        compare(&store, partial);
        store.prune_events_before(start + DAY).unwrap();
        assert!(complete_recap_buckets(&store, &calendar, range)
            .unwrap()
            .is_none());
    }

    #[test]
    fn heavy_project_buckets_match_legacy_scans_before_and_after_pruning() {
        let (mut store, start) = fixture();
        let calendar = Calendar::current();
        let filter = UsageFilter::default();
        for prune in [false, true] {
            if prune {
                store.prune_events_before(start + DAY).unwrap();
            }
            for (from_ms, to_ms) in [
                (start + 3, start + 2 * DAY + HOUR + 30),
                (start, start + 3 * DAY),
                (start + HOUR, start + 2 * HOUR),
            ] {
                let range = TimeRange { from_ms, to_ms };
                let current = heavy_buckets(&store, &calendar, range, filter).unwrap();
                let previous = buckets(&store, &calendar, range, filter, true, |_| {}).unwrap();
                assert_eq!(current.len(), previous.len());
                for (key, expected) in previous {
                    let actual = &current[&key];
                    assert_eq!(actual.sessions, expected.sessions);
                    assert_eq!(actual.last_active_ms, expected.last_active_ms);
                    assert_eq!(actual.totals.requests, expected.totals.requests);
                    assert_eq!(actual.totals.errors, expected.totals.errors);
                    assert_eq!(actual.totals.tokens, expected.totals.tokens);
                    assert!((actual.totals.cost - expected.totals.cost).abs() <= 1e-6);
                }
            }
        }
    }
}
