use std::collections::{BTreeMap, BTreeSet, HashSet};

use jiff::{civil::Date, tz::TimeZone, SignedDuration, Timestamp, ToSpan};
use tokencup_model::{
    BreakdownBy, BreakdownRow, DeviceScope, ErrorKind, Harness, PeriodTotals, RequestPage,
    RequestQuery, SeriesBucket, SeriesGroup, ServiceTier, TimeRange, TokenCounts, UsagePoint,
    UsageSeries,
};
use tokencup_store::devices::{Allocation, Daily, Usage};
use tokencup_store::{StoreError, TimingSample, UsageFilter};

use crate::models::median_and_p90;
use crate::peers::Peers;
use crate::usage::{Calendar, DAY, HOUR, UNKNOWN};
use crate::{Ctx, Result};

pub fn requests(
    ctx: &Ctx<'_>,
    query: &RequestQuery,
    scope: Option<&DeviceScope>,
) -> Result<RequestPage> {
    requests_excluding(ctx, query, scope, &[])
}

pub fn requests_excluding(
    ctx: &Ctx<'_>,
    query: &RequestQuery,
    scope: Option<&DeviceScope>,
    excluded: &[Harness],
) -> Result<RequestPage> {
    ctx.store.read_snapshot(|| {
        if let Some(scope) = scope.filter(|scope| !scope.devices.is_empty()) {
            if !scope.devices.contains(&ctx.store.local_device_id()?) {
                return Ok(RequestPage {
                    rows: Vec::new(),
                    total: 0,
                    next_cursor: None,
                });
            }
        }
        let attribution = scope
            .and_then(|scope| scope.subscription.as_deref())
            .map(|id| {
                let peers = Peers::load_devices(ctx, scope)?;
                crate::subscription::scope_filter(ctx, &peers, id)
            })
            .transpose()?;
        ctx.store.request_page_excluding(
            query,
            attribution.as_ref().map(|filter| filter.periods()),
            attribution.as_ref().map_or(&[], |filter| filter.prefixes()),
            scope.map_or_else(UsageFilter::default, |scope| UsageFilter {
                model: scope.model.as_deref(),
                project_id: scope.project_id.as_deref(),
                ..UsageFilter::default()
            }),
            excluded,
        )
    })
}

pub(crate) fn local_ranges<'a>(
    peers: &'a Peers,
    range: TimeRange,
    filter: UsageFilter<'a>,
) -> impl Iterator<Item = (TimeRange, UsageFilter<'a>)> {
    let attribution = peers.attribution.as_deref();
    peers.local.then_some(()).into_iter().flat_map(move |_| {
        attribution
            .is_none()
            .then_some((range, filter))
            .into_iter()
            .chain(
                attribution
                    .into_iter()
                    .flat_map(move |filtering| filtering.local_ranges(range, filter)),
            )
    })
}

fn add_usage(total: &mut PeriodTotals, usage: &PeriodTotals) {
    total.tokens.add(&usage.tokens);
    total.cost_usd += usage.cost_usd;
    total.requests += usage.requests;
    total.errors += usage.errors;
    total.estimated_cost_usd += usage.estimated_cost_usd;
    total.unpriced_requests += usage.unpriced_requests;
}

fn cache_hit_rate(tokens: TokenCounts) -> Option<f64> {
    (tokens.input != 0
        || tokens.cache_read != 0
        || tokens.cache_write != 0
        || tokens.cache_write_1h != 0)
        .then(|| tokens.cache_hit_rate())
}

#[derive(Default)]
struct Group {
    harnesses: BTreeSet<Harness>,
    totals: PeriodTotals,
    local_requests: u64,
    ttfts: Vec<(f64, u64)>,
    speeds: Vec<(f64, u64)>,
    timed: u64,
    estimated: u64,
    trend: Vec<TrendPoint>,
}

#[derive(Clone, Default)]
struct TrendPoint {
    totals: PeriodTotals,
    errors: BTreeMap<ErrorKind, u64>,
}

impl TrendPoint {
    fn add_error(&mut self, kind: ErrorKind, requests: u64) {
        *self.errors.entry(kind).or_default() += requests;
    }
}

impl Group {
    fn add_timings(&mut self, samples: &[TimingSample]) {
        for sample in samples {
            if let Some(ttft) = sample.ttft_ms {
                self.ttfts.push((ttft as f64, sample.count));
            }
            if let Some(speed) = sample.speed {
                self.speeds.push((speed, sample.count));
            }
            if sample.ttft_ms.is_some() || sample.speed.is_some() {
                self.timed += sample.count;
                self.estimated += sample.count * u64::from(sample.estimated);
            }
        }
    }

    fn row(mut self, key: String, label: String) -> BreakdownRow {
        let totals = self.totals;
        let (speed, speed_p90) = median_and_p90(&mut self.speeds);
        let (ttft_ms, ttft_p90_ms) = median_and_p90(&mut self.ttfts);
        BreakdownRow {
            key,
            label,
            harnesses: self.harnesses.into_iter().collect(),
            requests: totals.requests,
            errors: totals.errors,
            tokens: totals.tokens,
            cost_usd: totals.cost_usd,
            estimated_cost_usd: (totals.estimated_cost_usd > 0.0)
                .then_some(totals.estimated_cost_usd),
            unpriced_requests: (totals.unpriced_requests != 0).then_some(totals.unpriced_requests),
            success_rate: (self.local_requests != 0)
                .then(|| (self.local_requests - totals.errors) as f64 / self.local_requests as f64),
            speed,
            speed_p90,
            ttft_ms,
            ttft_p90_ms,
            trend_tokens: self
                .trend
                .iter()
                .map(|point| point.totals.tokens.total())
                .collect(),
            trend_cost: self
                .trend
                .into_iter()
                .map(|point| point.totals.cost_usd)
                .collect(),
            timing_estimated: self.estimated > self.timed / 2,
            cache_hit_rate: cache_hit_rate(totals.tokens),
            cost_per_m_output: if totals.tokens.output != 0 {
                Some(totals.cost_usd * 1_000_000.0 / totals.tokens.output as f64)
            } else {
                None
            },
        }
    }
}

/// How usage is keyed inside one read.
#[derive(Clone, Copy, PartialEq)]
enum Grouping {
    Total,
    By(BreakdownBy),
    /// One group per model, with all its modes.
    BaseModel,
}

impl Grouping {
    fn column(self) -> Option<BreakdownBy> {
        match self {
            Self::Total => None,
            Self::By(by) => Some(by),
            Self::BaseModel => Some(BreakdownBy::Model),
        }
    }
}

fn key_for(by: Grouping, harness: Harness, model: &str, project: Option<&str>) -> String {
    match by {
        Grouping::By(BreakdownBy::Model) => ServiceTier::identity(model).into_owned(),
        Grouping::By(BreakdownBy::Harness) => harness.as_str().to_owned(),
        Grouping::By(BreakdownBy::Project) => project.unwrap_or(UNKNOWN).to_owned(),
        Grouping::BaseModel => ServiceTier::base_key(model),
        Grouping::Total => String::new(),
    }
}

fn labels(
    ctx: &Ctx<'_>,
    peers: &Peers,
    by: Option<BreakdownBy>,
) -> Result<BTreeMap<String, String>> {
    if by != Some(BreakdownBy::Project) {
        return Ok(BTreeMap::new());
    }
    let mut labels = peers
        .projects()
        .into_iter()
        .map(|(id, record)| (id, record.name))
        .collect::<BTreeMap<_, _>>();
    if peers.local {
        labels.extend(
            ctx.store
                .project_records()?
                .into_iter()
                .map(|record| (record.id, record.name)),
        );
    }
    labels.insert(UNKNOWN.into(), "Unknown project".into());
    Ok(labels)
}

fn label_for(labels: &BTreeMap<String, String>, by: BreakdownBy, key: &str) -> String {
    let label = match by {
        BreakdownBy::Harness => Harness::parse(key).display_name(),
        BreakdownBy::Project => labels.get(key).map_or(key, String::as_str),
        BreakdownBy::Model => key,
    };
    label.to_owned()
}

pub fn breakdown(
    ctx: &Ctx<'_>,
    range: TimeRange,
    by: BreakdownBy,
    scope: Option<&DeviceScope>,
) -> Result<Vec<BreakdownRow>> {
    breakdown_excluding(ctx, range, by, scope, &[])
}

/// Exclude before grouping, including time histograms and synced summaries.
/// A project or model can receive usage from more than one harness.
pub fn breakdown_excluding(
    ctx: &Ctx<'_>,
    range: TimeRange,
    by: BreakdownBy,
    scope: Option<&DeviceScope>,
    excluded: &[Harness],
) -> Result<Vec<BreakdownRow>> {
    ctx.store.read_snapshot(|| {
        let peers = Peers::load(ctx, scope)?;
        let axis = Axis::in_zone(
            range,
            SeriesBucket::Auto,
            Calendar::for_settings(ctx.settings).time_zone(),
        )?;
        let usage = timed_usage(ctx, &peers, &axis, Grouping::By(by), excluded)?;
        let labels = labels(ctx, &peers, Some(by))?;
        let mut rows = usage
            .groups
            .into_iter()
            .map(|(key, group)| {
                let label = label_for(&labels, by, &key);
                group.row(key, label)
            })
            .collect::<Vec<_>>();
        rows.sort_unstable_by(|a, b| {
            b.cost_usd
                .total_cmp(&a.cost_usd)
                .then_with(|| a.key.cmp(&b.key))
        });
        Ok(rows)
    })
}

/// A model in every mode, with its daily usage.
pub struct ModelDays {
    pub row: BreakdownRow,
    pub days: Vec<UsagePoint>,
}

/// Models of a period by cost, for answers about which model was used.
pub fn model_days(ctx: &Ctx<'_>, range: TimeRange) -> Result<Vec<ModelDays>> {
    ctx.store.read_snapshot(|| {
        let peers = Peers::load(ctx, None)?;
        let axis = Axis::in_zone(
            range,
            SeriesBucket::Day,
            Calendar::for_settings(ctx.settings).time_zone(),
        )?;
        let mut models: Vec<_> = timed_usage(ctx, &peers, &axis, Grouping::BaseModel, &[])?
            .groups
            .into_iter()
            .map(|(key, group)| ModelDays {
                days: axis.points(group.trend.clone()),
                row: group.row(key.clone(), key),
            })
            .collect();
        models.sort_unstable_by(|a, b| {
            b.row
                .cost_usd
                .total_cmp(&a.row.cost_usd)
                .then_with(|| a.row.key.cmp(&b.row.key))
        });
        Ok(models)
    })
}

fn timed_usage(
    ctx: &Ctx<'_>,
    peers: &Peers,
    axis: &Axis,
    by: Grouping,
    excluded: &[Harness],
) -> Result<GroupedUsage> {
    let mut usage = grouped_usage(ctx, peers, axis, by, excluded, false)?;
    for (period, filter) in local_ranges(peers, axis.range, peers.filter()) {
        ctx.store.timing_histograms_by_project(
            period,
            filter,
            |harness, model, project, samples| {
                if excluded.contains(&harness) {
                    return;
                }
                if let Some(group) = usage.groups.get_mut(&key_for(by, harness, model, project)) {
                    group.add_timings(samples);
                }
            },
        )?;
    }
    Ok(usage)
}

fn visit_peer_days(
    peers: &Peers,
    calendar: &Calendar,
    range: TimeRange,
    mut visit: impl FnMut(&Daily, &str, &[Allocation], PeriodTotals, chrono::TimeDelta) -> Result<()>,
) -> Result<()> {
    for (id, peer) in peers.iter() {
        let shift = peers
            .chart_shift(peer, calendar, range)?
            .unwrap_or_default();
        for (row, allocations, total) in
            peers.usage_days(peer, calendar, range, peers.attribution.as_deref())?
        {
            let usage = peers.usage(id, &allocations, total);
            if usage.requests > 0 {
                visit(row, id, &allocations, peer_totals(usage), shift)?;
            }
        }
    }
    Ok(())
}

fn peer_totals(usage: Usage) -> PeriodTotals {
    PeriodTotals {
        tokens: usage.token_counts(),
        cost_usd: usage.cost_usd,
        requests: usage.requests,
        estimated_cost_usd: usage.estimated_cost_usd,
        unpriced_requests: usage.unpriced_requests,
        ..PeriodTotals::default()
    }
}

pub(crate) struct Axis {
    range: TimeRange,
    pub(crate) bucket: SeriesBucket,
    zone: TimeZone,
    pub(crate) starts: Vec<i64>,
}

impl Axis {
    #[cfg(test)]
    pub(crate) fn new(range: TimeRange, bucket: SeriesBucket) -> Result<Self> {
        Self::in_zone(range, bucket, TimeZone::system())
    }
    pub(crate) fn in_zone(range: TimeRange, bucket: SeriesBucket, zone: TimeZone) -> Result<Self> {
        let width = range.to_ms.saturating_sub(range.from_ms).max(0);
        let bucket = match bucket {
            SeriesBucket::Auto if width <= 2 * DAY => SeriesBucket::Hour,
            SeriesBucket::Auto if width <= 90 * DAY => SeriesBucket::Day,
            SeriesBucket::Auto => SeriesBucket::Week,
            bucket => bucket,
        };
        let starts = bucket_starts(range, bucket, &zone)?;
        Ok(Self {
            range,
            bucket,
            zone,
            starts,
        })
    }

    fn previous(&self) -> Self {
        let width = self.range.to_ms.saturating_sub(self.range.from_ms).max(0);
        Self {
            range: TimeRange {
                from_ms: self.range.from_ms.saturating_sub(width),
                to_ms: self.range.from_ms,
            },
            bucket: self.bucket,
            zone: self.zone.clone(),
            starts: self
                .starts
                .iter()
                .map(|start| start.saturating_sub(width))
                .collect(),
        }
    }

    pub(crate) fn index(&self, ts: i64) -> Option<usize> {
        if ts >= self.range.to_ms {
            return None;
        }
        self.starts
            .partition_point(|&start| start <= ts.max(self.range.from_ms))
            .checked_sub(1)
    }

    pub(crate) fn date_index(&self, date: &str) -> Result<Option<usize>> {
        Ok(self.index(date_start(date, &self.zone, self.range.from_ms)?))
    }

    pub(crate) fn full_dates(&self, range: TimeRange) -> Result<Option<(String, String)>> {
        full_dates(range, &self.zone)
    }

    pub(crate) fn spans(&self, period: TimeRange) -> impl Iterator<Item = (usize, TimeRange)> + '_ {
        self.starts.iter().enumerate().map(move |(index, &start)| {
            let end = self
                .starts
                .get(index + 1)
                .copied()
                .unwrap_or(self.range.to_ms);
            (
                index,
                TimeRange {
                    from_ms: start.max(period.from_ms),
                    to_ms: end.min(period.to_ms),
                },
            )
        })
    }

    fn points(&self, values: Vec<TrendPoint>) -> Vec<UsagePoint> {
        self.starts
            .iter()
            .copied()
            .zip(values)
            .map(|(start_ms, point)| UsagePoint {
                start_ms,
                tokens: point.totals.tokens,
                cost_usd: point.totals.cost_usd,
                requests: point.totals.requests,
                errors: point.totals.errors,
                errors_by_kind: (!point.errors.is_empty()).then_some(point.errors),
            })
            .collect()
    }
}

#[derive(Default)]
struct GroupedUsage {
    groups: BTreeMap<String, Group>,
    peer_sessions: u64,
}

struct UsageSlice<'a> {
    harness: Harness,
    model: &'a str,
    project: Option<&'a str>,
    usage: PeriodTotals,
}

impl GroupedUsage {
    fn add(
        &mut self,
        axis: &Axis,
        by: Grouping,
        index: Option<usize>,
        row: UsageSlice<'_>,
        local: bool,
        count_totals: bool,
    ) {
        let key = key_for(by, row.harness, row.model, row.project);
        let group = self.groups.entry(key).or_insert_with(|| Group {
            trend: vec![TrendPoint::default(); axis.starts.len()],
            ..Group::default()
        });
        group.harnesses.insert(row.harness);
        if count_totals {
            if local {
                group.local_requests += row.usage.requests;
            }
            add_usage(&mut group.totals, &row.usage);
        }
        if let Some(index) = index {
            add_usage(&mut group.trend[index].totals, &row.usage);
        }
    }
}

fn grouped_usage(
    ctx: &Ctx<'_>,
    peers: &Peers,
    axis: &Axis,
    by: Grouping,
    excluded: &[Harness],
    // Only the time series needs per-kind error trends and distinct sessions.
    series: bool,
) -> Result<GroupedUsage> {
    let mut result = GroupedUsage::default();
    let aligned_hours = axis.starts.iter().all(|start| start.rem_euclid(HOUR) == 0);
    for (period, filter) in local_ranges(peers, axis.range, peers.filter()) {
        for (index, span) in axis.spans(period) {
            ctx.store.analytics_usage(
                span,
                filter,
                by.column(),
                |harness, model, project, usage| {
                    if excluded.contains(&harness) {
                        return;
                    }
                    result.add(
                        axis,
                        by,
                        Some(index),
                        UsageSlice {
                            harness,
                            model,
                            project,
                            usage,
                        },
                        true,
                        true,
                    );
                },
            )?;
            if series && !aligned_hours {
                add_error_kinds(ctx, &mut result, axis, by, span, filter)?;
            }
        }
        if series && aligned_hours {
            add_error_kinds(ctx, &mut result, axis, by, period, filter)?;
        }
        if let Some((first, last)) = axis.full_dates(period)? {
            ctx.store.analytics_archived_usage(
                &first,
                &last,
                filter,
                |date, harness, model, project, usage| {
                    if excluded.contains(&harness) {
                        return Ok(());
                    }
                    let index = if axis.bucket == SeriesBucket::Hour {
                        None
                    } else {
                        axis.date_index(date)?
                    };
                    result.add(
                        axis,
                        by,
                        index,
                        UsageSlice {
                            harness,
                            model,
                            project,
                            usage,
                        },
                        true,
                        true,
                    );
                    Ok(())
                },
            )?;
            if series && axis.bucket != SeriesBucket::Hour {
                ctx.store.analytics_archived_error_kinds(
                    (&first, &last),
                    filter,
                    by.column(),
                    |date, harness, model, project, kind, requests| {
                        let index = axis.date_index(date)?;
                        if let Some((index, group)) =
                            index.zip(result.groups.get_mut(&key_for(by, harness, model, project)))
                        {
                            group.trend[index].add_error(kind, requests);
                        }
                        Ok(())
                    },
                )?;
            }
        }
    }

    let calendar = Calendar::for_settings(ctx.settings);
    let mut sessions = HashSet::new();
    visit_peer_days(
        peers,
        &calendar,
        axis.range,
        |row, id, allocations, usage, shift| {
            if excluded.contains(&row.harness) {
                return Ok(());
            }
            if series {
                sessions.extend(allocations.iter().filter_map(|allocation| {
                    let hash = allocation.0.as_deref()?;
                    (allocation.1.requests > 0 && peers.owns(id, hash))
                        .then(|| (row.harness, hash.to_owned()))
                }));
            }
            let index = if axis.bucket == SeriesBucket::Hour {
                None
            } else {
                let date = row
                    .date
                    .parse::<Date>()
                    .map_err(|_| StoreError::Timestamp(axis.range.from_ms))?
                    .checked_add(shift.num_days().days())
                    .map_err(|_| StoreError::Timestamp(axis.range.from_ms))?;
                axis.index(start_of_date(date, &axis.zone, axis.range.from_ms)?)
            };
            result.add(
                axis,
                by,
                index,
                UsageSlice {
                    harness: row.harness,
                    model: &row.model,
                    project: row.project_id.as_deref(),
                    usage,
                },
                false,
                true,
            );
            Ok(())
        },
    )?;
    result.peer_sessions = sessions.len() as u64;
    if axis.bucket == SeriesBucket::Hour {
        for (id, peer) in peers.iter() {
            let (hours, shift) = peers.chart_hours(peer, &calendar, axis.range)?;
            for (row, allocations, total) in peers.usage_hours(hours, peer, &calendar) {
                if excluded.contains(&row.harness) {
                    continue;
                }
                let Some(index) = axis.index(row.start_ms.saturating_add(shift)) else {
                    continue;
                };
                let usage = peers.usage(id, &allocations, total);
                if usage.requests != 0 {
                    result.add(
                        axis,
                        by,
                        Some(index),
                        UsageSlice {
                            harness: row.harness,
                            model: &row.model,
                            project: peers.filter().project_id,
                            usage: peer_totals(usage),
                        },
                        false,
                        false,
                    );
                }
            }
        }
    }
    Ok(result)
}

fn add_error_kinds(
    ctx: &Ctx<'_>,
    result: &mut GroupedUsage,
    axis: &Axis,
    by: Grouping,
    range: TimeRange,
    filter: UsageFilter<'_>,
) -> Result<()> {
    ctx.store.analytics_error_kinds(
        range,
        filter,
        by.column(),
        |ts, harness, model, project, kind, requests| {
            if let Some((index, group)) = axis
                .index(ts)
                .zip(result.groups.get_mut(&key_for(by, harness, model, project)))
            {
                group.trend[index].add_error(kind, requests);
            }
        },
    )
}

fn sum_trends(total: &mut [TrendPoint], group: &[TrendPoint]) {
    for (total, point) in total.iter_mut().zip(group) {
        add_usage(&mut total.totals, &point.totals);
        for (&kind, &requests) in &point.errors {
            total.add_error(kind, requests);
        }
    }
}

fn series_period(
    ctx: &Ctx<'_>,
    peers: &Peers,
    axis: &Axis,
    group_by: Option<BreakdownBy>,
) -> Result<(PeriodTotals, Vec<UsagePoint>, Option<Vec<SeriesGroup>>)> {
    let usage = grouped_usage(
        ctx,
        peers,
        axis,
        group_by.map_or(Grouping::Total, Grouping::By),
        &[],
        true,
    )?;
    let mut totals = PeriodTotals::default();
    for group in usage.groups.values() {
        add_usage(&mut totals, &group.totals);
    }
    totals.sessions =
        local_session_count(ctx, peers, axis.range, &axis.zone)? + usage.peer_sessions;
    totals.cache_hit_rate = cache_hit_rate(totals.tokens);
    let mut points = vec![TrendPoint::default(); axis.starts.len()];
    let groups = if let Some(by) = group_by {
        let labels = labels(ctx, peers, group_by)?;
        let mut ranked: Vec<_> = usage.groups.into_iter().collect();
        ranked.sort_unstable_by(|(a, ga), (b, gb)| {
            gb.totals
                .cost_usd
                .total_cmp(&ga.totals.cost_usd)
                .then_with(|| a.cmp(b))
        });
        let has_other = ranked.len() > 8;
        let mut groups = Vec::new();
        let mut other = vec![TrendPoint::default(); axis.starts.len()];
        for (key, group) in ranked {
            if groups.len() == 8 || has_other && key == "other" {
                sum_trends(&mut other, &group.trend);
            } else {
                let label = label_for(&labels, by, &key);
                sum_trends(&mut points, &group.trend);
                groups.push(SeriesGroup {
                    key,
                    label,
                    points: axis.points(group.trend),
                });
            }
        }
        if has_other {
            sum_trends(&mut points, &other);
            groups.push(SeriesGroup {
                key: "other".into(),
                label: "??".into(),
                points: axis.points(other),
            });
        }
        Some(groups)
    } else {
        for group in usage.groups.into_values() {
            sum_trends(&mut points, &group.trend);
        }
        None
    };
    Ok((totals, axis.points(points), groups))
}

pub fn series(
    ctx: &Ctx<'_>,
    range: TimeRange,
    bucket: SeriesBucket,
    scope: Option<&DeviceScope>,
) -> Result<UsageSeries> {
    series_grouped(ctx, range, bucket, None, scope)
}

pub fn series_grouped(
    ctx: &Ctx<'_>,
    range: TimeRange,
    bucket: SeriesBucket,
    group_by: Option<BreakdownBy>,
    scope: Option<&DeviceScope>,
) -> Result<UsageSeries> {
    ctx.store.read_snapshot(|| {
        let peers = Peers::load(ctx, scope)?;
        let axis = Axis::in_zone(
            range,
            bucket,
            Calendar::for_settings(ctx.settings).time_zone(),
        )?;
        let (totals, points, groups) = series_period(ctx, &peers, &axis, group_by)?;
        let (previous, previous_points, _) = series_period(ctx, &peers, &axis.previous(), None)?;
        Ok(UsageSeries {
            bucket: axis.bucket,
            points,
            totals,
            previous,
            previous_points,
            groups,
        })
    })
}

fn local_session_count(
    ctx: &Ctx<'_>,
    peers: &Peers,
    range: TimeRange,
    zone: &TimeZone,
) -> Result<u64> {
    let mut sessions = HashSet::new();
    for (period, filter) in local_ranges(peers, range, peers.filter()) {
        let mut add = |harness, session: &str| {
            sessions.insert((harness, session.to_owned()));
        };
        ctx.store.analytics_sessions(period, filter, &mut add)?;
        if let Some((first, last)) = full_dates(period, zone)? {
            ctx.store
                .analytics_archived_sessions(&first, &last, filter, &mut add)?;
        }
    }
    Ok(sessions.len() as u64)
}

pub(crate) fn bucket_starts(
    range: TimeRange,
    bucket: SeriesBucket,
    zone: &TimeZone,
) -> Result<Vec<i64>> {
    if range.from_ms >= range.to_ms {
        return Ok(Vec::new());
    }
    let stamp = timestamp(range.from_ms)?;
    timestamp(range.to_ms - 1)?;
    let mut starts = Vec::new();
    if bucket == SeriesBucket::Hour {
        // Each constant-offset interval has its own wall-clock hour boundaries.
        // Treat offset changes as boundaries so repeated hours have distinct timestamps.
        let offset = i64::from(zone.to_offset(stamp).seconds()) * 1_000;
        let mut start = range.from_ms - (range.from_ms + offset).rem_euclid(HOUR);
        if let Ok(after) = stamp.checked_add(SignedDuration::from_millis(1)) {
            if let Some(transition) = zone.preceding(after).next() {
                start = start.max(transition.timestamp().as_millisecond());
            }
        }
        let mut transitions = zone.following(stamp).peekable();
        while start < range.to_ms {
            starts.push(start);
            let offset = i64::from(zone.to_offset(timestamp(start)?).seconds()) * 1_000;
            start += HOUR - (start + offset).rem_euclid(HOUR);
            if transitions
                .peek()
                .is_some_and(|t| t.timestamp().as_millisecond() <= start)
            {
                start = transitions
                    .next()
                    .map_or(start, |t| t.timestamp().as_millisecond());
            }
        }
    } else {
        let mut date = stamp.to_zoned(zone.clone()).date();
        let step = if bucket == SeriesBucket::Week {
            date = date
                .checked_sub(date.weekday().to_monday_zero_offset().days())
                .map_err(|_| StoreError::Timestamp(range.from_ms))?;
            7
        } else {
            1
        };
        let last = timestamp(range.to_ms - 1)?.to_zoned(zone.clone()).date();
        while date <= last {
            let start = start_of_date(date, zone, range.from_ms)?;
            if start < range.to_ms && starts.last().is_none_or(|&last| last < start) {
                starts.push(start);
            }
            let Ok(next) = date.checked_add(step.days()) else {
                break;
            };
            date = next;
        }
    }
    Ok(starts)
}

fn timestamp(ms: i64) -> Result<Timestamp> {
    Timestamp::from_millisecond(ms).map_err(|_| StoreError::Timestamp(ms))
}

fn start_of_date(date: Date, zone: &TimeZone, ms: i64) -> Result<i64> {
    date.to_zoned(zone.clone())
        .map(|time| time.timestamp().as_millisecond())
        .map_err(|_| StoreError::Timestamp(ms))
}

fn date_start(date: &str, zone: &TimeZone, ms: i64) -> Result<i64> {
    start_of_date(
        date.parse().map_err(|_| StoreError::Timestamp(ms))?,
        zone,
        ms,
    )
}

fn full_dates(range: TimeRange, zone: &TimeZone) -> Result<Option<(String, String)>> {
    if range.from_ms >= range.to_ms {
        return Ok(None);
    }
    let mut first = timestamp(range.from_ms)?.to_zoned(zone.clone()).date();
    let mut last = timestamp(range.to_ms)?.to_zoned(zone.clone()).date();
    if start_of_date(first, zone, range.from_ms)? < range.from_ms {
        first = first
            .tomorrow()
            .map_err(|_| StoreError::Timestamp(range.from_ms))?;
    }
    // `to_ms` belongs to an excluded or partially covered day.
    if let Ok(yesterday) = last.yesterday() {
        last = yesterday;
    } else {
        return Ok(None);
    }
    Ok((first <= last).then(|| (first.to_string(), last.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_calendar_uses_distinct_repeated_hours_and_actual_day_lengths() {
        let zone = TimeZone::get("America/New_York").unwrap();
        for (day, next, count, expected) in [
            ("2026-03-08", "2026-03-09", 23, vec![0, 1, 3, 4]),
            ("2026-11-01", "2026-11-02", 25, vec![0, 1, 1, 2]),
        ] {
            let midnight = date_start(day, &zone, 0).unwrap();
            let next = date_start(next, &zone, 0).unwrap();
            let range = TimeRange {
                from_ms: midnight,
                to_ms: next + 1,
            };
            let days = bucket_starts(range, SeriesBucket::Day, &zone).unwrap();
            assert_eq!(days, [midnight, next]);
            assert_eq!(next - midnight, count * HOUR);
            let hours = bucket_starts(
                TimeRange {
                    to_ms: next,
                    ..range
                },
                SeriesBucket::Hour,
                &zone,
            )
            .unwrap();
            assert_eq!(hours.len(), count as usize);
            assert!(hours.windows(2).all(|pair| pair[1] - pair[0] == HOUR));
            assert_eq!(
                hours
                    .iter()
                    .take(4)
                    .map(|&ms| timestamp(ms).unwrap().to_zoned(zone.clone()).hour())
                    .collect::<Vec<_>>(),
                expected
            );
            let weeks = bucket_starts(range, SeriesBucket::Week, &zone).unwrap();
            assert_eq!(weeks.len(), 2);
            assert_eq!(weeks[1], next);
            assert_eq!(weeks[1] - weeks[0], (6 * 24 + count) * HOUR);
        }
    }

    #[test]
    fn local_hours_follow_fractional_offsets_and_half_hour_transitions() {
        let zone = TimeZone::get("Australia/Lord_Howe").unwrap();
        let start = date_start("2026-10-04", &zone, 0).unwrap();
        let range = TimeRange {
            from_ms: start + 2 * HOUR + 1,
            to_ms: start + 4 * HOUR,
        };
        let starts = bucket_starts(range, SeriesBucket::Hour, &zone).unwrap();
        assert_eq!(
            starts,
            [start + 2 * HOUR, start + 5 * HOUR / 2, start + 7 * HOUR / 2]
        );
        let labels: Vec<_> = starts
            .into_iter()
            .map(|ms| {
                let local = timestamp(ms).unwrap().to_zoned(zone.clone());
                (local.hour(), local.minute())
            })
            .collect();
        assert_eq!(labels, [(2, 30), (3, 0), (4, 0)]);
    }
}
