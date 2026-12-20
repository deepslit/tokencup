use std::collections::BTreeMap;

use jiff::{civil::Date, tz::TimeZone, Timestamp};
use tokencup_model::{Harness, TimeRange};
use tokencup_store::devices::{Allocation, Peer};

use super::HOUR;
use crate::attribution::Attribution;
use crate::peers::Peers;

pub(super) struct PeerCost<'a> {
    pub range: TimeRange,
    pub harness: Harness,
    pub model: &'a str,
    pub day: &'a str,
    pub project: Option<&'a str>,
    pub session: Option<&'a str>,
    /// Dollars per millisecond within this summary slice.
    pub pace: f64,
    pub tokens_per_ms: [f64; 3],
}

fn token_pace(usage: &tokencup_store::devices::Usage, width: i64) -> [f64; 3] {
    let t = usage.token_counts();
    [t.input, t.cache_read, t.output].map(|n| n as f64 / width as f64)
}

fn bounds(date: Date, zone: &TimeZone) -> Option<TimeRange> {
    Some(TimeRange {
        from_ms: date
            .to_zoned(zone.clone())
            .ok()?
            .timestamp()
            .as_millisecond(),
        to_ms: date
            .tomorrow()
            .ok()?
            .to_zoned(zone.clone())
            .ok()?
            .timestamp()
            .as_millisecond(),
    })
}

pub(super) fn visit(
    peers: &Peers,
    device: &str,
    peer: &Peer,
    attribution: &Attribution,
    range: TimeRange,
    mut emit: impl FnMut(PeerCost<'_>),
) {
    if range.from_ms >= range.to_ms {
        return;
    }
    let zone = peer
        .meta
        .as_ref()
        .and_then(|meta| TimeZone::get(&meta.time_zone).ok())
        .unwrap_or_else(TimeZone::system);
    let date = |at| {
        Timestamp::from_millisecond(at)
            .ok()
            .map(|ts| ts.to_zoned(zone.clone()).date())
    };
    let hourly_from = if peer.hours.is_empty() {
        i64::MAX
    } else {
        peer.meta
            .as_ref()
            .and_then(|meta| date(meta.generated_ms.saturating_sub(48 * HOUR)))
            .and_then(|date| bounds(date, &zone))
            .map_or(i64::MAX, |part| part.to_ms)
    };
    let since = attribution.since_ms().unwrap_or(i64::MIN);
    let sessions: BTreeMap<_, _> = peers
        .sessions(peer)
        .map(|session| (session.hash.as_str(), session))
        .collect();

    if let Some((first, last)) = date(range.from_ms).zip(date(range.to_ms.saturating_sub(1))) {
        let first = first.to_string();
        let last = last.to_string();
        let start = peer.days.partition_point(|row| row.date < first);
        for row in peer.days[start..].iter().take_while(|row| row.date <= last) {
            let Some(part) = row
                .date
                .parse::<Date>()
                .ok()
                .and_then(|day| bounds(day, &zone))
            else {
                continue;
            };
            if part.from_ms >= hourly_from
                || !attribution.matches_peer_account(
                    row.harness,
                    &row.model,
                    row.account_key.as_deref(),
                )
            {
                continue;
            }
            for Allocation(hash, usage) in &row.usage {
                let Some(hash) = hash.as_deref() else {
                    continue;
                };
                if !peers.owns(device, hash)
                    || !(usage.cost_usd > 0.0 && usage.cost_usd.is_finite())
                {
                    continue;
                }
                let mut active = part;
                if let Some(session) = sessions.get(hash) {
                    active.from_ms = active.from_ms.max(session.started_ms);
                    active.to_ms = active.to_ms.min(session.last_active_ms.saturating_add(1));
                }
                let width = active.to_ms.saturating_sub(active.from_ms);
                let overlap = TimeRange {
                    from_ms: active.from_ms.max(range.from_ms).max(since),
                    to_ms: active.to_ms.min(range.to_ms),
                };
                if width > 0 && overlap.from_ms < overlap.to_ms {
                    emit(PeerCost {
                        range: overlap,
                        harness: row.harness,
                        model: &row.model,
                        day: &row.date,
                        project: row.project_id.as_deref(),
                        session: Some(hash),
                        pace: usage.cost_usd / width as f64,
                        tokens_per_ms: token_pace(usage, width),
                    });
                }
            }
        }
    }

    let from = range
        .from_ms
        .max(hourly_from)
        .div_euclid(HOUR)
        .saturating_mul(HOUR);
    let start = peer.hours.partition_point(|row| row.start_ms < from);
    for row in peer.hours[start..]
        .iter()
        .take_while(|row| row.start_ms < range.to_ms)
    {
        if !attribution.matches_peer_account(row.harness, &row.model, row.account_key.as_deref()) {
            continue;
        }
        for Allocation(hash, usage) in &row.usage {
            let Some(hash) = hash.as_deref() else {
                continue;
            };
            if !peers.owns(device, hash) || !(usage.cost_usd > 0.0 && usage.cost_usd.is_finite()) {
                continue;
            }
            let session = sessions.get(hash);
            let start = row.start_ms;
            let end = start.saturating_add(HOUR);
            let active = session.map_or(
                TimeRange {
                    from_ms: start,
                    to_ms: end,
                },
                |session| TimeRange {
                    from_ms: start.max(session.started_ms),
                    to_ms: end.min(session.last_active_ms.saturating_add(1)),
                },
            );
            let width = active.to_ms.saturating_sub(active.from_ms);
            let overlap = TimeRange {
                from_ms: active
                    .from_ms
                    .max(range.from_ms)
                    .max(since)
                    .max(hourly_from),
                to_ms: active.to_ms.min(range.to_ms),
            };
            if width > 0 && overlap.from_ms < overlap.to_ms {
                let Some(day) = date(overlap.from_ms) else {
                    continue;
                };
                emit(PeerCost {
                    range: overlap,
                    harness: row.harness,
                    model: &row.model,
                    day: &day.to_string(),
                    project: session.and_then(|session| session.project_id.as_deref()),
                    session: Some(hash),
                    pace: usage.cost_usd / width as f64,
                    tokens_per_ms: token_pace(usage, width),
                });
            }
        }
    }
}
