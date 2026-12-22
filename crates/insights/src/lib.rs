//! Read models over Tokencup's SQLite store.

mod analytics;
mod attribution;
pub mod git;
pub mod history;
pub mod live_sessions;
mod models;
mod peers;
mod quota;
pub mod quota_share;
pub mod recap;
pub mod settings;
mod subscription;
mod subscriptions;
mod usage;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use tokencup_model::{
    AppSettings, DeviceScope, Harness, LiveOutput, LiveStats, ProjectSuggestion, RhythmCell,
    SessionQuery, SessionSort, SessionSummary, SourceStatus, SyncStatus, TimeRange,
};
use tokencup_store::{Store, UsageFilter};

pub use analytics::{
    breakdown, breakdown_excluding, model_days, requests, requests_excluding, series,
    series_grouped, ModelDays,
};
use attribution::Attribution;
pub use models::{model_stats, model_stats_scoped};
pub use peers::{peer_today, PeerToday};
pub use quota::quotas;
pub use recap::{recap, recap_scoped};
pub use subscription::{
    detected_plans, subscription_history, subscription_history_scoped, subscription_roi,
    subscription_roi_scoped,
};
pub use subscriptions::{publish_provider_accounts, SubscriptionCache};
pub use tokencup_store::StoreResult as Result;
pub use usage::Calendar as ReportCalendar;
pub use usage::{
    heatmap, heatmap_scoped, overview, overview_peer_clock, overview_scoped,
    overview_uses_hourly_series, project, project_scoped, projects, projects_scoped,
    OverviewPeerClock,
};

pub struct Ctx<'a> {
    pub store: &'a Store,
    pub now_ms: i64,
    pub settings: &'a AppSettings,
}

pub fn sessions(ctx: &Ctx<'_>, query: &SessionQuery) -> Result<Vec<SessionSummary>> {
    sessions_scoped(ctx, query, None)
}

pub fn sessions_scoped(
    ctx: &Ctx<'_>,
    query: &SessionQuery,
    scope: Option<&DeviceScope>,
) -> Result<Vec<SessionSummary>> {
    ctx.store
        .read_snapshot(|| sessions_snapshot(ctx, query, scope))
}

fn sessions_snapshot(
    ctx: &Ctx<'_>,
    query: &SessionQuery,
    scope: Option<&DeviceScope>,
) -> Result<Vec<SessionSummary>> {
    let peers = peers::Peers::load(ctx, scope)?;
    let limit = query.limit;
    if query.limit == 0 {
        return Ok(Vec::new());
    }
    if peers.iter().next().is_none() && peers.local {
        return local_sessions(ctx, query, i64::MIN, &peers);
    }
    let sort = query.sort.unwrap_or_default();
    let wanted = limit.saturating_add(query.offset);
    let peer_cap = if sort == SessionSort::Time {
        wanted
    } else {
        u32::MAX
    };
    let mut rows = peer_sessions(ctx, query, &peers, peer_cap)?;
    if peers.local {
        // Local rows older than the last peer row that could make the page
        // cannot contribute when sorted by descending activity time.
        let floor = if sort == SessionSort::Time && rows.len() >= wanted as usize {
            rows.select_nth_unstable_by(wanted as usize - 1, |a, b| compare_sessions(a, b, sort))
                .1
                .last_active_ms
        } else {
            i64::MIN
        };
        rows.extend(local_sessions(
            ctx,
            &SessionQuery {
                limit: wanted,
                offset: 0,
                ..query.clone()
            },
            floor,
            &peers,
        )?);
    }
    rows.sort_unstable_by(|a, b| compare_sessions(a, b, sort));
    Ok(rows
        .into_iter()
        .skip(query.offset as usize)
        .take(limit as usize)
        .collect())
}

pub(crate) fn peer_sessions(
    ctx: &Ctx<'_>,
    query: &SessionQuery,
    peers: &peers::Peers,
    wanted: u32,
) -> Result<Vec<SessionSummary>> {
    let mut rows = Vec::new();
    let search = query.search.as_deref().unwrap_or_default().to_lowercase();
    let project = match query.project_id.as_deref() {
        Some(id) => Some(
            ctx.store
                .canonical_project_id(id)?
                .unwrap_or_else(|| id.to_owned()),
        ),
        None => None,
    };
    for (id, peer) in peers.iter() {
        if peers.attribution.is_some() || peers.filter() != UsageFilter::default() {
            rows.extend(attributed_peer_sessions(
                ctx,
                peers,
                id,
                peer,
                query,
                &search,
                project.as_deref(),
            )?);
            continue;
        }
        let mut matched = 0;
        for session in peers.sessions(peer) {
            let name = session
                .project_id
                .as_ref()
                .and_then(|project| peer.projects.get(project));
            if !peers.owns(id, &session.hash)
                || query
                    .session_id
                    .as_ref()
                    .is_some_and(|target| target != &session.hash)
                || query
                    .harness
                    .is_some_and(|harness| session.harness != harness)
                || project
                    .as_deref()
                    .is_some_and(|id| session.project_id.as_deref().unwrap_or(usage::UNKNOWN) != id)
                || query.range.is_some_and(|range| {
                    session.started_ms >= range.to_ms || session.last_active_ms < range.from_ms
                })
                || (!search.is_empty()
                    && !name.is_some_and(|name| name.to_lowercase().contains(&search))
                    && !session
                        .models
                        .iter()
                        .any(|model| model.to_lowercase().contains(&search)))
            {
                continue;
            }
            rows.push(SessionSummary {
                harness: session.harness,
                session_id: session.hash.clone(),
                cwd: None,
                project_id: session.project_id.clone(),
                project_name: name.cloned(),
                title: None,
                git_branch: None,
                started_ms: session.started_ms,
                last_active_ms: session.last_active_ms,
                cost_usd: session.usage.cost_usd,
                estimated_cost_usd: (session.usage.estimated_cost_usd > 0.0)
                    .then_some(session.usage.estimated_cost_usd),
                unpriced_requests: (session.usage.unpriced_requests != 0)
                    .then_some(session.usage.unpriced_requests),
                tokens: session.usage.token_counts(),
                requests: session.usage.requests,
                models: session
                    .models
                    .iter()
                    .map(|m| tokencup_model::ServiceTier::identity(m).into_owned())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                tool_calls: 0,
                rating: None,
                busy_ms: None,
                awaiting_user_ms: None,
                device_id: Some(id.to_owned()),
                imported_from: None,
                parent_session_id: None,
                agent_role: None,
                agent_path: None,
                session_kind: None,
                efforts: None,
                child_count: None,
                own: None,
                children: None,
                matched_child_ids: None,
                agent_breakdown: None,
                matched_agent_ids: None,
            });
            matched += 1;
            if matched == wanted {
                break;
            }
        }
    }
    Ok(rows)
}

fn compare_sessions(
    a: &SessionSummary,
    b: &SessionSummary,
    sort: SessionSort,
) -> std::cmp::Ordering {
    let span = |s: &SessionSummary| s.last_active_ms.saturating_sub(s.started_ms).max(0);
    match sort {
        SessionSort::Time => b
            .last_active_ms
            .cmp(&a.last_active_ms)
            .then_with(|| a.harness.as_str().cmp(b.harness.as_str()))
            .then_with(|| a.session_id.cmp(&b.session_id)),
        SessionSort::Cost => b
            .cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| b.last_active_ms.cmp(&a.last_active_ms))
            .then_with(|| a.harness.as_str().cmp(b.harness.as_str()))
            .then_with(|| a.session_id.cmp(&b.session_id)),
        SessionSort::Duration => span(b)
            .cmp(&span(a))
            .then_with(|| b.last_active_ms.cmp(&a.last_active_ms))
            .then_with(|| a.harness.as_str().cmp(b.harness.as_str()))
            .then_with(|| a.session_id.cmp(&b.session_id)),
    }
}

fn local_sessions(
    ctx: &Ctx<'_>,
    query: &SessionQuery,
    min_last_active_ms: i64,
    peers: &peers::Peers,
) -> Result<Vec<SessionSummary>> {
    let filter = peers.filter();
    let attribution = peers.attribution.as_deref();
    let rows = if attribution.is_some() || filter != UsageFilter::default() {
        ctx.store.sessions_filtered(
            query,
            attribution.map(Attribution::periods),
            attribution.map_or(&[], Attribution::prefixes),
            min_last_active_ms,
            filter,
        )?
    } else {
        ctx.store
            .sessions_with_activity_floor(query, min_last_active_ms)?
    };
    Ok(rows.into_iter().map(session_summary).collect())
}

fn session_summary(row: tokencup_store::SessionRow) -> SessionSummary {
    SessionSummary {
        harness: row.meta.harness,
        session_id: row.meta.session_id,
        cwd: row.meta.cwd,
        project_id: row.meta.project_id,
        project_name: row.project_name,
        title: row.meta.title,
        git_branch: row.meta.git_branch,
        started_ms: row.meta.started_ms,
        last_active_ms: row.meta.last_active_ms,
        cost_usd: row.cost_usd,
        estimated_cost_usd: (row.estimated_cost_usd > 0.0).then_some(row.estimated_cost_usd),
        unpriced_requests: (row.unpriced_requests != 0).then_some(row.unpriced_requests),
        tokens: row.tokens,
        requests: row.requests,
        models: row.models,
        tool_calls: count_u32(row.tool_calls),
        rating: row.rating,
        busy_ms: row.busy_ms,
        awaiting_user_ms: row.awaiting_user_ms,
        device_id: None,
        imported_from: row.imported_from,
        parent_session_id: row.parent_session_id,
        agent_role: row.agent_role,
        agent_path: row.agent_path,
        session_kind: row.session_kind,
        efforts: (!row.efforts.is_empty()).then_some(row.efforts),
        child_count: row.child_count,
        own: row.own.map(|o| Box::new(session_summary(*o))),
        children: row
            .children
            .map(|kids| kids.into_iter().map(session_summary).collect()),
        matched_child_ids: row.matched_child_ids,
        agent_breakdown: row.agent_breakdown,
        matched_agent_ids: row.matched_agent_ids,
    }
}

#[derive(Default)]
struct PeerSessionUsage {
    usage: tokencup_store::devices::Usage,
    models: BTreeSet<String>,
    project: Option<String>,
    first: Option<i64>,
    last: Option<i64>,
}

fn attributed_peer_sessions(
    ctx: &Ctx<'_>,
    peers: &peers::Peers,
    id: &str,
    peer: &tokencup_store::devices::Peer,
    query: &SessionQuery,
    search: &str,
    project: Option<&str>,
) -> Result<Vec<SessionSummary>> {
    let calendar = usage::Calendar::for_settings(ctx.settings);
    let range = query.range.unwrap_or(TimeRange {
        from_ms: ctx.now_ms.saturating_sub(371 * usage::DAY),
        to_ms: ctx.now_ms.saturating_add(1),
    });
    let mut sessions = BTreeMap::<_, PeerSessionUsage>::new();
    for (row, allocations, _) in
        peers.usage_days(peer, &calendar, range, peers.attribution.as_deref())?
    {
        if query.harness.is_some_and(|h| row.harness != h)
            || project.is_some_and(|id| row.project_id.as_deref().unwrap_or(usage::UNKNOWN) != id)
        {
            continue;
        }
        let Some(day) = row
            .date
            .parse()
            .ok()
            .map(|date| calendar.start_of_date(date))
        else {
            continue;
        };
        for tokencup_store::devices::Allocation(hash, totals) in allocations.as_ref() {
            if let Some(hash) = hash.as_deref().filter(|hash| {
                peers.owns(id, hash)
                    && query
                        .session_id
                        .as_deref()
                        .is_none_or(|target| target == *hash)
            }) {
                let session = sessions.entry((row.harness, hash.to_owned())).or_default();
                session.usage.add(*totals);
                session
                    .models
                    .insert(tokencup_model::ServiceTier::identity(&row.model).into_owned());
                session.first = Some(session.first.map_or(day, |first| first.min(day)));
                session.last = session.last.max(Some(day));
                session.project.clone_from(&row.project_id);
            }
        }
    }
    let metadata: BTreeMap<_, _> = peers
        .sessions(peer)
        .map(|session| (session.hash.as_str(), session))
        .collect();
    Ok(sessions
        .into_iter()
        .filter_map(|((harness, hash), session)| {
            let name = session
                .project
                .as_deref()
                .and_then(|id| peer.projects.get(id));
            if !search.is_empty()
                && !name.is_some_and(|name| name.to_lowercase().contains(search))
                && !session
                    .models
                    .iter()
                    .any(|model| model.to_lowercase().contains(search))
            {
                return None;
            }
            let first = session.first?.max(range.from_ms);
            let last = (session.last? + usage::DAY - 1).min(range.to_ms - 1);
            let meta = metadata.get(hash.as_str());
            Some(SessionSummary {
                harness,
                session_id: hash,
                cwd: None,
                project_id: session.project,
                project_name: name.cloned(),
                title: None,
                git_branch: None,
                started_ms: meta.map_or(first, |row| row.started_ms.max(first)),
                last_active_ms: meta.map_or(last, |row| row.last_active_ms.min(last)),
                cost_usd: session.usage.cost_usd,
                estimated_cost_usd: (session.usage.estimated_cost_usd > 0.0)
                    .then_some(session.usage.estimated_cost_usd),
                unpriced_requests: (session.usage.unpriced_requests != 0)
                    .then_some(session.usage.unpriced_requests),
                tokens: session.usage.token_counts(),
                requests: session.usage.requests,
                models: session.models.into_iter().collect(),
                tool_calls: 0,
                rating: None,
                busy_ms: None,
                awaiting_user_ms: None,
                device_id: Some(id.into()),
                imported_from: None,
                parent_session_id: None,
                agent_role: None,
                agent_path: None,
                session_kind: None,
                efforts: None,
                child_count: None,
                own: None,
                children: None,
                matched_child_ids: None,
                agent_breakdown: None,
                matched_agent_ids: None,
            })
        })
        .collect())
}

pub fn project_suggestions(ctx: &Ctx<'_>) -> Result<Vec<ProjectSuggestion>> {
    ctx.store.project_suggestions()
}

/// Widget sparkline: 20 buckets × 30 s = the last 10 minutes.
const SERIES_BUCKETS: usize = 20;
const SERIES_BUCKET_MS: i64 = 30_000;
const RECENT_BUCKETS: usize = 10;
const RECENT_WINDOW_MS: i64 = SERIES_BUCKET_MS * RECENT_BUCKETS as i64;

/// Recent completed requests, ordered by completion time. The desktop keeps
/// this window alongside its cached live statistics.
#[derive(Default)]
pub struct RecentRequestSpeeds {
    samples: std::collections::VecDeque<(i64, f64)>,
    rejected: u64,
}

impl RecentRequestSpeeds {
    pub fn sample_count(&self) -> usize {
        self.samples.len()
    }

    pub fn rejected(&self) -> u64 {
        self.rejected
    }

    pub fn median_at(&self, now_ms: i64) -> Option<f64> {
        let start = now_ms.saturating_sub(RECENT_WINDOW_MS);
        let first = self.samples.partition_point(|&(ts, _)| ts < start);
        let mut samples: Vec<_> = self
            .samples
            .range(first..)
            .take_while(|&&(ts, _)| ts <= now_ms)
            .map(|&(_, speed)| (speed, 1))
            .collect();
        models::median(&mut samples)
    }

    pub fn needs_aging(&self, measured_ms: i64, now_ms: i64) -> bool {
        let cutoff = |now: i64| now.saturating_sub(RECENT_WINDOW_MS);
        now_ms < measured_ms
            || self
                .samples
                .front()
                .is_some_and(|&(ts, _)| ts < cutoff(now_ms))
    }
}

pub fn live(ctx: &Ctx<'_>) -> Result<LiveStats> {
    live_with_usage(
        ctx,
        &subscriptions::UsageByRoute::load(ctx.store, ctx.now_ms)?,
        None,
        true,
    )
    .map(|(live, _)| live)
}

fn live_with_usage(
    ctx: &Ctx<'_>,
    subscription_usage: &subscriptions::UsageByRoute,
    codex_cache: Option<&quota::CodexCache>,
    include_peers: bool,
) -> Result<(LiveStats, RecentRequestSpeeds)> {
    let calendar = usage::Calendar::for_settings(ctx.settings);
    let midnight = calendar.day_start(ctx.now_ms)?;
    let today = TimeRange {
        from_ms: midnight,
        to_ms: ctx.now_ms.saturating_add(1),
    };
    let today = ctx.store.live_usage_totals(today)?;
    let peers = if include_peers
        && ctx
            .settings
            .sync
            .as_ref()
            .is_none_or(|sync| sync.widget_all_devices)
    {
        peer_today(ctx.store, ctx.now_ms)?.usage
    } else {
        tokencup_store::devices::Usage::default()
    };
    let estimated = today.estimated_cost_usd + peers.estimated_cost_usd;
    let unpriced = today
        .unpriced_requests
        .saturating_add(peers.unpriced_requests);
    let mut live = LiveStats {
        ts_ms: ctx.now_ms,
        output_tokens_per_sec: 0.0,
        output_by_harness: None,
        refresh_pending: None,
        tokens_per_sec_series: Vec::new(),
        recent_output_tokens_per_sec: None,
        session_output_tokens_per_sec: None,
        active_sessions: 0,
        today_cost_usd: today.cost_usd + peers.cost_usd,
        today_tokens: today.tokens.saturating_add(peers.token_counts().total()),
        estimated_cost_usd: (estimated > 0.0).then_some(estimated),
        unpriced_requests: (unpriced != 0).then_some(unpriced),
        last_event_ms: None,
        tightest_quota: None,
    };
    let speeds = refresh_recent_live(ctx.store, ctx.now_ms, &mut live)?;
    live.last_event_ms = ctx.store.last_collected_event_ms()?;
    live.tightest_quota = quota::tightest(ctx, subscription_usage, codex_cache)?;
    Ok((live, speeds))
}

/// Refresh the recent usage fields with one indexed scan, leaving day totals and quotas cached.
pub fn refresh_recent_live(
    store: &Store,
    now_ms: i64,
    live: &mut LiveStats,
) -> Result<RecentRequestSpeeds> {
    let last_five_minutes = now_ms.saturating_sub(RECENT_WINDOW_MS);
    let series_start = now_ms.saturating_sub(SERIES_BUCKET_MS * SERIES_BUCKETS as i64);
    let mut series = [0.0; SERIES_BUCKETS];
    // A five-minute session can contribute no output in the last minute.
    let mut active = HashMap::new();
    let mut by_harness = BTreeMap::new();
    let mut speeds = RecentRequestSpeeds::default();
    store.for_each_live_event(
        TimeRange {
            from_ms: series_start,
            to_ms: now_ms.saturating_add(1),
        },
        |event| {
            if event.imported {
                return;
            }
            let mut contribution = 0.0;
            if event.output != 0 {
                let tokens = event.output as f64;
                let offset = event.ts_ms - series_start;
                let last_bucket = (offset / SERIES_BUCKET_MS) as usize;
                if let Some(duration) = event.latency_ms.filter(|ms| *ms > 0) {
                    let start = event.ts_ms.saturating_sub(duration);
                    let per_ms = tokens / duration as f64;
                    let first =
                        ((start.max(series_start) - series_start) / SERIES_BUCKET_MS) as usize;
                    let end = last_bucket.min(SERIES_BUCKETS - 1);
                    for (index, bucket) in series.iter_mut().enumerate().take(end + 1).skip(first) {
                        let from = series_start + index as i64 * SERIES_BUCKET_MS;
                        let to = from + SERIES_BUCKET_MS;
                        let overlap = event.ts_ms.min(to) - start.max(from);
                        let amount = overlap as f64 * per_ms;
                        *bucket += amount;
                        if index >= SERIES_BUCKETS - 2 {
                            contribution += amount;
                        }
                    }
                } else {
                    series[last_bucket.min(SERIES_BUCKETS - 1)] += tokens;
                    if last_bucket >= SERIES_BUCKETS - 2 {
                        contribution = tokens;
                    }
                }
            }
            if event.ts_ms >= last_five_minutes {
                let sample = tokencup_store::TimingSample::new(
                    event.output,
                    event.ttft_ms,
                    event.latency_ms,
                    event.timing_estimated,
                );
                speeds.rejected += u64::from(sample.rejected_speed);
                if let Some(speed) = sample.speed {
                    speeds.samples.push_back((event.ts_ms, speed));
                }
                let counted = active
                    .entry((event.harness, event.session_id))
                    .or_insert(false);
                if contribution > 0.0 {
                    let part = by_harness.entry(event.harness).or_insert(LiveOutput {
                        harness: event.harness,
                        sessions: 0,
                        output_tokens: 0.0,
                        last_output_ms: event.ts_ms,
                    });
                    if !*counted {
                        part.sessions = part.sessions.saturating_add(1);
                        *counted = true;
                    }
                    part.output_tokens += contribution;
                    part.last_output_ms = part.last_output_ms.max(event.ts_ms);
                }
            }
        },
    )?;
    let recent_tokens: f64 = series[SERIES_BUCKETS - RECENT_BUCKETS..].iter().sum();
    live.output_tokens_per_sec = series[SERIES_BUCKETS - 2..].iter().sum::<f64>() / 60.0;
    live.tokens_per_sec_series.clear();
    live.tokens_per_sec_series
        .extend(series.map(|tokens| tokens / (SERIES_BUCKET_MS as f64 / 1000.0)));
    live.recent_output_tokens_per_sec =
        (recent_tokens > 0.0).then_some(recent_tokens / (RECENT_WINDOW_MS as f64 / 1000.0));
    live.session_output_tokens_per_sec = speeds.median_at(now_ms);
    live.active_sessions = count_u32(active.len() as u64);
    live.output_by_harness = Some(by_harness.into_values().collect());
    Ok(speeds)
}

pub fn rhythm(ctx: &Ctx<'_>, range: TimeRange) -> Result<Vec<RhythmCell>> {
    rhythm_scoped(ctx, range, None)
}

pub fn rhythm_scoped(
    ctx: &Ctx<'_>,
    range: TimeRange,
    scope: Option<&DeviceScope>,
) -> Result<Vec<RhythmCell>> {
    ctx.store
        .read_snapshot(|| rhythm_snapshot(ctx, range, scope))
}

fn rhythm_snapshot(
    ctx: &Ctx<'_>,
    range: TimeRange,
    scope: Option<&DeviceScope>,
) -> Result<Vec<RhythmCell>> {
    let peers = peers::Peers::load(ctx, scope)?;
    let mut cells: Vec<_> = (0..7)
        .flat_map(|weekday| {
            (0..24).map(move |hour| RhythmCell {
                weekday,
                hour,
                requests: 0,
                cost_usd: 0.0,
            })
        })
        .collect();

    let calendar = usage::Calendar::for_settings(ctx.settings);
    if peers.local {
        let filter = peers.filter();
        let local_ranges = peers
            .attribution
            .as_deref()
            .map(|a| a.local_ranges(range, filter));
        for (range, filter) in local_ranges
            .into_iter()
            .flatten()
            .chain(peers.attribution.is_none().then_some((range, filter)))
        {
            for hour in calendar.local_hours(ctx.store, range, filter)? {
                let cell =
                    &mut cells[usize::from(hour.weekday) * 24 + usize::from(hour.local_hour)];
                cell.requests += hour.requests;
                cell.cost_usd += hour.cost_usd;
            }
        }
    }
    for (id, peer) in peers.iter() {
        for (row, allocations, total) in
            peers.usage_hours(peers.hourly(peer, range), peer, &calendar)
        {
            if let Some((weekday, hour)) = calendar
                .zone
                .as_ref()
                .and_then(|_| calendar.weekday_hour(row.start_ms))
                .or_else(|| peers::peer_hour(peer, row.start_ms))
            {
                let cell = &mut cells[usize::from(weekday) * 24 + usize::from(hour)];
                let usage = peers.usage(id, &allocations, total);
                cell.requests += usage.requests;
                cell.cost_usd += usage.cost_usd;
            }
        }
    }
    Ok(cells)
}

/// Source state supplied by the caller that owns log discovery and scheduling.
#[derive(Clone)]
pub struct SyncSource {
    pub harness: Harness,
    pub detected: bool,
    pub last_sync_ms: Option<i64>,
    pub last_error: Option<String>,
}

pub fn sync_status(ctx: &Ctx<'_>, syncing: bool, sources: &[SyncSource]) -> Result<SyncStatus> {
    let counts = ctx.store.event_count_by_harness()?;
    let sources = Harness::ALL
        .into_iter()
        .map(|harness| {
            let state = sources.iter().find(|source| source.harness == harness);
            SourceStatus {
                harness,
                detected: state.is_some_and(|state| state.detected),
                last_sync_ms: state.and_then(|state| state.last_sync_ms),
                events_total: counts.get(&harness).copied().unwrap_or_default(),
                last_error: state.and_then(|state| state.last_error.clone()),
            }
        })
        .collect();
    Ok(SyncStatus { syncing, sources })
}

fn count_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}
