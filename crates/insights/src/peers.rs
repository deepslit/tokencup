use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use chrono::{Datelike, NaiveDate};
use jiff::{tz::TimeZone, Timestamp};
use tokencup_model::{Breakdown, DeviceScope, Harness, TimeRange};
use tokencup_store::devices::{Allocation, Daily, Hourly, Peer, Usage};
use tokencup_store::{ProjectRecord, Store};

use crate::attribution::Attribution;
use crate::usage::{Bucket, BucketKey, Calendar, Summary, Totals, DAY, HOUR, UNKNOWN};
use crate::{Ctx, Result};

#[derive(Clone, Copy, Default)]
pub struct PeerToday {
    pub usage: Usage,
    pub next_midnight_ms: Option<i64>,
}

/// Peer-local totals with the same session deduplication as the other read models.
pub fn peer_today(store: &Store, now_ms: i64) -> Result<PeerToday> {
    store.read_snapshot(|| {
        let cal = Calendar::for_settings(&crate::settings::load(store)?);
        let range = TimeRange {
            from_ms: cal.day_start(now_ms)?,
            to_ms: now_ms.saturating_add(1),
        };
        let peers = Peers::for_store(store, now_ms, None)?;
        let mut today = PeerToday::default();
        for (id, peer) in peers.iter() {
            for row in peers.daily(peer, &cal, range)? {
                today.usage.add(peers.usage(id, &row.usage, row.total));
            }
            let midnight = if cal.zone.is_some() {
                cal.local_time(now_ms)
                    .and_then(|time| time.date().succ_opt())
                    .map(|date| cal.start_of_date(date))
            } else {
                next_midnight(peer, now_ms)
            };
            if let Some(midnight) = midnight {
                today.next_midnight_ms = Some(
                    today
                        .next_midnight_ms
                        .map_or(midnight, |next| next.min(midnight)),
                );
            }
        }
        Ok(today)
    })
}

fn next_midnight(peer: &Peer, ms: i64) -> Option<i64> {
    let zone = TimeZone::get(&peer.meta.as_ref()?.time_zone).ok()?;
    let date = Timestamp::from_millisecond(ms)
        .ok()?
        .to_zoned(zone.clone())
        .date();
    Some(
        date.tomorrow()
            .ok()?
            .to_zoned(zone)
            .ok()?
            .timestamp()
            .as_millisecond(),
    )
}

pub(crate) struct Peers {
    scope: DeviceScope,
    data: Arc<BTreeMap<String, Peer>>,
    included: Option<HashSet<String>>,
    pub(crate) local: bool,
    local_matches: Arc<HashSet<String>>,
    owners: HashMap<String, String>,
    now_ms: i64,
    pub(crate) attribution: Option<Arc<Attribution>>,
}

impl Peers {
    pub(crate) fn load(ctx: &Ctx<'_>, scope: Option<&DeviceScope>) -> Result<Self> {
        let mut peers = Self::load_devices(ctx, scope)?;
        if let Some(id) = peers.scope.project_id.as_mut() {
            if let Some(canonical) = ctx.store.canonical_project_id(id)? {
                *id = canonical;
            }
        }
        if let Some(id) = scope.and_then(|scope| scope.subscription.as_deref()) {
            peers.attribution = Some(crate::subscription::scope_filter(ctx, &peers, id)?);
        }
        Ok(peers)
    }

    pub(crate) fn load_devices(ctx: &Ctx<'_>, scope: Option<&DeviceScope>) -> Result<Self> {
        Self::for_store(ctx.store, ctx.now_ms, scope)
    }

    fn for_store(store: &Store, now_ms: i64, scope: Option<&DeviceScope>) -> Result<Self> {
        let included: Option<HashSet<String>> = scope
            .filter(|s| !s.devices.is_empty())
            .map(|s| s.devices.iter().cloned().collect());
        let local = match &included {
            Some(ids) => ids.contains(&store.local_device_id()?),
            None => true,
        };
        let data = store.peer_summaries()?;
        // Ownership is independent of the filter so device slices partition
        // the same totals and sessions shown in the all-devices view.
        let any_peer_selected = included
            .as_ref()
            .is_none_or(|ids| ids.iter().any(|id| data.contains_key(id)));
        let local_matches = if any_peer_selected {
            store.local_peer_overlaps(&data)?
        } else {
            Arc::default()
        };
        let mut result = Self {
            scope: scope.cloned().unwrap_or_default(),
            data,
            included,
            local,
            local_matches,
            owners: HashMap::new(),
            now_ms,
            attribution: None,
        };
        if !any_peer_selected || result.data.len() < 2 {
            return Ok(result);
        }
        let mut hashes = HashMap::<&str, &str>::new();
        let mut owners = HashMap::new();
        for (id, peer) in result.all() {
            for hash in peer.summary_hashes() {
                match hashes.entry(hash) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(id);
                    }
                    std::collections::hash_map::Entry::Occupied(entry) if *entry.get() != id => {
                        owners
                            .entry(hash.to_owned())
                            .or_insert_with(|| (*entry.get()).to_owned());
                    }
                    _ => {}
                }
            }
        }
        result.owners = owners;
        Ok(result)
    }

    pub(crate) fn filter(&self) -> tokencup_store::UsageFilter<'_> {
        tokencup_store::UsageFilter {
            model: self.scope.model.as_deref(),
            project_id: self.scope.project_id.as_deref(),
            ..Default::default()
        }
    }

    fn matches(&self, model: &str, project: Option<&str>) -> bool {
        self.scope.model.as_deref().is_none_or(|value| {
            tokencup_model::ServiceTier::identity(value)
                == tokencup_model::ServiceTier::identity(model)
        }) && self
            .scope
            .project_id
            .as_deref()
            .is_none_or(|value| value == project.unwrap_or(UNKNOWN))
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &Peer)> {
        self.all()
            .filter(|(id, _)| self.included.as_ref().is_none_or(|set| set.contains(*id)))
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = (&str, &Peer)> {
        self.data.iter().map(|(id, peer)| (id.as_str(), peer))
    }

    pub(crate) fn sessions<'a>(
        &self,
        peer: &'a Peer,
    ) -> impl Iterator<Item = &'a tokencup_store::devices::Session> {
        let cutoff = self.now_ms.saturating_sub(30 * DAY);
        peer.sessions
            .iter()
            .take_while(move |s| s.last_active_ms >= cutoff)
    }

    pub(crate) fn owns(&self, id: &str, hash: &str) -> bool {
        !self.local_matches.contains(hash) && self.owners.get(hash).is_none_or(|owner| owner == id)
    }

    pub(crate) fn usage(&self, id: &str, allocations: &[Allocation], total: Usage) -> Usage {
        if self.local_matches.is_empty() && self.owners.is_empty() {
            return total;
        }
        let mut usage = Usage::default();
        for Allocation(hash, totals) in allocations {
            if hash.as_deref().is_none_or(|hash| self.owns(id, hash)) {
                usage.add(*totals);
            }
        }
        usage
    }

    pub(crate) fn projects(&self) -> BTreeMap<String, ProjectRecord> {
        let mut records = BTreeMap::new();
        for (_, peer) in self.iter() {
            for (id, label) in &peer.projects {
                records
                    .entry(id.clone())
                    .or_insert_with(|| project_record(id, label.clone()));
            }
        }
        records
    }

    pub(crate) fn daily<'a>(
        &self,
        peer: &'a Peer,
        cal: &Calendar,
        range: TimeRange,
    ) -> Result<&'a [Daily]> {
        if range.from_ms >= range.to_ms {
            return Ok(&[]);
        }
        let (first, last) = self.dates(peer, cal, range)?;
        let cutoff = peer_date(peer, self.now_ms)
            .and_then(|date| date.checked_sub_days(chrono::Days::new(369)))
            .map(|d| d.to_string());
        let first = cutoff
            .as_deref()
            .map_or(first.as_str(), |cutoff| cutoff.max(&first));
        let start = peer.days.partition_point(|row| row.date.as_str() < first);
        let end = peer.days.partition_point(|row| row.date <= last);
        Ok(peer.days.get(start..end).unwrap_or_default())
    }

    pub(crate) fn usage_days<'a>(
        &'a self,
        peer: &'a Peer,
        cal: &'a Calendar,
        range: TimeRange,
        filter: Option<&'a Attribution>,
    ) -> Result<impl Iterator<Item = (&'a Daily, Cow<'a, [Allocation]>, Usage)>> {
        let since = filter.and_then(Attribution::since_ms);
        let rows = if since.is_some_and(|since| since >= range.to_ms) {
            &[]
        } else {
            self.daily(peer, cal, range)?
        };
        let start_date = since.and_then(|since| {
            peer_date(peer, since)
                .map(|date| date.to_string())
                .or_else(|| cal.date(since).ok())
        });
        let cutoff = since.zip(start_date.as_deref()).and_then(|(since, date)| {
            let first = rows.first()?.date.as_str();
            let last = rows.last()?.date.as_str();
            if (first..=last).contains(&date) {
                PeerCutoff::new(self, peer, cal, since)
            } else {
                None
            }
        });
        let coverage = filter.map(|filter| filter.peer(peer));
        Ok(rows.iter().filter_map(move |row| {
            if !self.matches(&row.model, row.project_id.as_deref())
                || start_date.as_ref().is_some_and(|start| row.date < *start)
                || coverage.as_ref().is_some_and(|coverage| {
                    !coverage.matches(
                        row.harness,
                        &row.model,
                        row.account_key.as_deref(),
                        &row.date,
                    )
                })
            {
                return None;
            }
            let (allocations, total) = match cutoff.as_ref() {
                Some(cutoff) if row.date == cutoff.date => cutoff.daily(row),
                _ => (Cow::Borrowed(row.usage.as_slice()), row.total),
            };
            (total.requests != 0).then_some((row, allocations, total))
        }))
    }

    pub(crate) fn usage_hours<'a>(
        &'a self,
        rows: &'a [Hourly],
        peer: &'a Peer,
        cal: &'a Calendar,
    ) -> impl Iterator<Item = (&'a Hourly, Cow<'a, [Allocation]>, Usage)> {
        let since = self.attribution.as_deref().and_then(Attribution::since_ms);
        let coverage = self.attribution.as_deref().map(|filter| filter.peer(peer));
        let starts = since
            .filter(|since| {
                rows.iter()
                    .any(|row| row.start_ms < *since && row.start_ms.saturating_add(HOUR) > *since)
            })
            .map(|_| session_starts(peer));
        let project_sessions = self.scope.project_id.as_deref().map(|project| {
            self.sessions(peer)
                .filter(|session| session.project_id.as_deref().unwrap_or(UNKNOWN) == project)
                .map(|session| session.hash.as_str())
                .collect::<HashSet<_>>()
        });
        rows.iter().filter_map(move |row| {
            if !self.matches(&row.model, self.scope.project_id.as_deref())
                || since.is_some_and(|since| row.start_ms.saturating_add(HOUR) <= since)
            {
                return None;
            }
            let matched = coverage.as_ref().is_none_or(|coverage| {
                let date = peer_date(peer, row.start_ms)
                    .map(|date| date.to_string())
                    .or_else(|| cal.date(row.start_ms).ok());
                date.is_some_and(|day| {
                    coverage.matches(row.harness, &row.model, row.account_key.as_deref(), &day)
                })
            });
            if !matched {
                return None;
            }
            let (allocations, total) = match (since, &starts) {
                (Some(since), Some(starts)) if row.start_ms < since => {
                    let allocations: Vec<_> = row
                        .usage
                        .iter()
                        .filter(|Allocation(hash, _)| starts_after(starts, hash.as_deref(), since))
                        .cloned()
                        .collect();
                    let total = allocation_total(&allocations);
                    (Cow::Owned(allocations), total)
                }
                _ => (Cow::Borrowed(row.usage.as_slice()), row.total),
            };
            let (allocations, total) = if let Some(sessions) = &project_sessions {
                let allocations: Vec<_> = allocations
                    .iter()
                    .filter(|Allocation(hash, _)| {
                        hash.as_deref().is_some_and(|hash| sessions.contains(hash))
                    })
                    .cloned()
                    .collect();
                let total = allocation_total(&allocations);
                (Cow::Owned(allocations), total)
            } else {
                (allocations, total)
            };
            (total.requests != 0).then_some((row, allocations, total))
        })
    }

    pub(crate) fn hourly<'a>(&self, peer: &'a Peer, range: TimeRange) -> &'a [Hourly] {
        let from = range
            .from_ms
            .max(self.now_ms.saturating_sub(48 * HOUR))
            .div_euclid(HOUR)
            * HOUR;
        let start = peer.hours.partition_point(|row| row.start_ms < from);
        let end = peer.hours.partition_point(|row| row.start_ms < range.to_ms);
        peer.hours.get(start..end).unwrap_or_default()
    }

    fn dates(&self, peer: &Peer, cal: &Calendar, range: TimeRange) -> Result<(String, String)> {
        let first = cal.date(range.from_ms)?;
        let last = cal.date(range.to_ms - 1)?;
        // Explicit reporting zones compare the same calendar labels across devices.
        // Daily summaries contain no instants to shift into another calendar.
        if cal.zone.is_some() || range.from_ms > self.now_ms || range.to_ms <= self.now_ms {
            return Ok((first, last));
        }
        let today = cal.date(self.now_ms)?;
        if last != today || !cal.is_day_start(range.from_ms)? {
            return Ok((first, last));
        }
        let Some(peer_today) = peer_date(peer, self.now_ms) else {
            return Ok((first, last));
        };
        if first == today {
            let day = peer_today.to_string();
            return Ok((day.clone(), day));
        }
        if first.ends_with("-01") && first[..7] == today[..7] {
            let start = peer_today.with_day(1).unwrap_or(peer_today);
            return Ok((start.to_string(), peer_today.to_string()));
        }
        Ok((first, last))
    }

    /// Put relative calendar dates on the caller's chart while preserving their peer-local membership.
    pub(crate) fn chart_shift(
        &self,
        peer: &Peer,
        cal: &Calendar,
        range: TimeRange,
    ) -> Result<Option<chrono::TimeDelta>> {
        if range.from_ms >= range.to_ms {
            return Ok(None);
        }
        let (first, _) = self.dates(peer, cal, range)?;
        let local_first = cal.date(range.from_ms)?;
        if first == local_first {
            return Ok(None);
        }
        let parse = |value: &str| value.parse::<NaiveDate>().ok();
        Ok(parse(&local_first)
            .zip(parse(&first))
            .map(|(local, peer)| local - peer))
    }

    pub(crate) fn chart_hours<'a>(
        &self,
        peer: &'a Peer,
        cal: &Calendar,
        range: TimeRange,
    ) -> Result<(&'a [Hourly], i64)> {
        if range.from_ms >= range.to_ms {
            return Ok((&[], 0));
        }
        let (first, last) = self.dates(peer, cal, range)?;
        let local_first = cal.date(range.from_ms)?;
        let today = cal.date(self.now_ms)?;
        if cal.zone.is_some()
            || !cal.is_day_start(range.from_ms)?
            || local_first != today
            || range.to_ms <= self.now_ms
        {
            return Ok((self.hourly(peer, range), 0));
        }
        let tz = peer
            .meta
            .as_ref()
            .and_then(|meta| TimeZone::get(&meta.time_zone).ok());
        let bounds = tz.and_then(|zone| {
            let first = first
                .parse::<jiff::civil::Date>()
                .ok()?
                .to_zoned(zone.clone())
                .ok()?;
            let last = last
                .parse::<NaiveDate>()
                .ok()?
                .succ_opt()?
                .to_string()
                .parse::<jiff::civil::Date>()
                .ok()?
                .to_zoned(zone)
                .ok()?;
            Some((
                first.timestamp().as_millisecond(),
                last.timestamp().as_millisecond(),
            ))
        });
        let Some((from_ms, to_ms)) = bounds else {
            return Ok((self.hourly(peer, range), 0));
        };
        let peer_range = TimeRange {
            from_ms,
            to_ms: to_ms.min(self.now_ms.saturating_add(1)),
        };
        Ok((self.hourly(peer, peer_range), range.from_ms - from_ms))
    }

    pub(crate) fn add_buckets(
        &self,
        ctx: &Ctx<'_>,
        cal: &Calendar,
        range: TimeRange,
        filter: Option<&str>,
        buckets: &mut BTreeMap<BucketKey, Bucket>,
        split_by_device: bool,
    ) -> Result<Vec<Breakdown>> {
        let mut by_device = Vec::new();
        for (id, peer) in self.iter() {
            let mut device = Summary::default();
            let shift = self.chart_shift(peer, cal, range)?;
            for (row, allocations, total) in
                self.usage_days(peer, cal, range, self.attribution.as_deref())?
            {
                let project = row.project_id.as_deref().unwrap_or(UNKNOWN);
                if filter.is_some_and(|filter| filter != project) {
                    continue;
                }
                let usage = self.usage(id, &allocations, total);
                if usage.requests == 0 {
                    continue;
                }
                let key = BucketKey {
                    day: shift
                        .and_then(|shift| {
                            row.date
                                .parse::<NaiveDate>()
                                .ok()?
                                .checked_add_signed(shift)
                        })
                        .map_or_else(|| row.date.clone(), |date| date.to_string()),
                    harness: row.harness,
                    project_id: project.to_owned(),
                    model: row.model.clone(),
                };
                let tokens = usage.token_counts();
                let savings = if tokens.cache_read == 0 {
                    0.0
                } else {
                    ctx.store
                        .peer_cache_savings(row.harness, &row.model, &tokens)
                        .unwrap_or_default()
                };
                let totals = Totals::from_peer(usage, savings);
                let matched_hashes = matches!(allocations, Cow::Owned(_)).then(|| {
                    allocations
                        .iter()
                        .filter_map(|a| a.0.as_deref())
                        .collect::<HashSet<_>>()
                });
                let hashes = row
                    .usage
                    .iter()
                    .filter_map(|a| a.0.as_deref())
                    .filter(|hash| {
                        matched_hashes
                            .as_ref()
                            .is_none_or(|matched| matched.contains(hash))
                    })
                    .filter(|hash| self.owns(id, hash));
                if split_by_device {
                    device.add_peer(row.harness, totals, hashes.clone());
                }
                buckets.entry(key).or_default().add_peer(totals, hashes);
            }
            if device.totals.requests != 0 {
                let label = peer
                    .meta
                    .as_ref()
                    .map_or_else(|| id.to_owned(), |meta| meta.name.clone());
                by_device.push(device.breakdown(id, label, None));
            }
        }
        Ok(by_device)
    }
}

type PeerAllocationKey<'a> = (Harness, &'a str, Option<&'a str>, Option<&'a str>);

struct PeerCutoff<'a> {
    date: String,
    since: i64,
    starts: HashMap<&'a str, i64>,
    hours: HashMap<PeerAllocationKey<'a>, (Usage, Usage)>,
}

impl<'a> PeerCutoff<'a> {
    fn new(peers: &Peers, peer: &'a Peer, cal: &Calendar, since: i64) -> Option<Self> {
        let (date, start, end) = if let Some(zone) = peer_zone(peer) {
            let date = Timestamp::from_millisecond(since)
                .ok()?
                .to_zoned(zone.clone())
                .date();
            let start = date
                .to_zoned(zone.clone())
                .ok()?
                .timestamp()
                .as_millisecond();
            let end = date
                .tomorrow()
                .ok()?
                .to_zoned(zone)
                .ok()?
                .timestamp()
                .as_millisecond();
            (date.to_string(), start, end)
        } else {
            let start = cal.day_start(since).ok()?;
            (cal.date(start).ok()?, start, start + DAY)
        };
        if since == start {
            return None;
        }
        let starts = session_starts(peer);
        let mut hours = HashMap::<_, (Usage, Usage)>::new();
        for row in peers.hourly(
            peer,
            TimeRange {
                from_ms: start,
                to_ms: end,
            },
        ) {
            for Allocation(hash, usage) in &row.usage {
                let hash = hash.as_deref();
                let (total, after) = hours
                    .entry((
                        row.harness,
                        row.model.as_str(),
                        row.account_key.as_deref(),
                        hash,
                    ))
                    .or_default();
                total.add(*usage);
                if row.start_ms >= since
                    || (row.start_ms.saturating_add(HOUR) > since
                        && starts_after(&starts, hash, since))
                {
                    after.add(*usage);
                }
            }
        }
        Some(Self {
            date,
            since,
            starts,
            hours,
        })
    }

    fn daily(&self, row: &'a Daily) -> (Cow<'a, [Allocation]>, Usage) {
        let allocations: Vec<_> = row
            .usage
            .iter()
            .filter_map(|Allocation(hash, usage)| {
                let key = hash.as_deref();
                let after = if starts_after(&self.starts, key, self.since) {
                    *usage
                } else {
                    let (total, after) = self.hours.get(&(
                        row.harness,
                        &row.model,
                        row.account_key.as_deref(),
                        key,
                    ))?;
                    // Hours do not carry a project. Use them only when they cover
                    // precisely this daily allocation, including after overlap removal.
                    if total.requests != usage.requests
                        || total.tokens != usage.tokens
                        || key.is_none()
                    {
                        return None;
                    }
                    *after
                };
                (after.requests != 0).then(|| Allocation(hash.clone(), after))
            })
            .collect();
        let total = allocation_total(&allocations);
        (Cow::Owned(allocations), total)
    }
}

fn session_starts(peer: &Peer) -> HashMap<&str, i64> {
    peer.sessions
        .iter()
        .map(|row| (row.hash.as_str(), row.started_ms))
        .collect()
}

fn starts_after(starts: &HashMap<&str, i64>, hash: Option<&str>, cutoff: i64) -> bool {
    hash.and_then(|hash| starts.get(hash))
        .is_some_and(|start| *start >= cutoff)
}

fn allocation_total(allocations: &[Allocation]) -> Usage {
    let mut usage = Usage::default();
    for Allocation(_, totals) in allocations {
        usage.add(*totals);
    }
    usage
}

fn peer_zone(peer: &Peer) -> Option<TimeZone> {
    TimeZone::get(&peer.meta.as_ref()?.time_zone).ok()
}

pub(crate) fn peer_date(peer: &Peer, ms: i64) -> Option<NaiveDate> {
    let zone = peer_zone(peer)?;
    Timestamp::from_millisecond(ms)
        .ok()?
        .to_zoned(zone)
        .date()
        .to_string()
        .parse()
        .ok()
}

pub(crate) fn peer_hour(peer: &Peer, ms: i64) -> Option<(u8, u8)> {
    let zone = peer_zone(peer)?;
    let local = Timestamp::from_millisecond(ms).ok()?.to_zoned(zone);
    Some((
        local.weekday().to_monday_zero_offset() as u8,
        local.hour() as u8,
    ))
}

pub(crate) fn project_record(id: &str, name: String) -> ProjectRecord {
    ProjectRecord {
        id: id.to_owned(),
        name,
        root_path: String::new(),
        remote: None,
        paths: Vec::new(),
        hidden: false,
    }
}

pub(crate) fn local_name(ctx: &Ctx<'_>) -> String {
    ctx.settings
        .sync
        .as_ref()
        .and_then(|sync| sync.device_name.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| tokencup_store::devices::host_name())
        .to_owned()
}
