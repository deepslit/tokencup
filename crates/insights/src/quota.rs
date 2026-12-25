use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use tokencup_model::{
    BurnForecast, Harness, QuotaPoint, QuotaSnapshot, QuotaView, QuotaWindow, QuotaWindowKind,
    TightestQuota, TimeRange,
};
use tokencup_store::quota_display::display_order;
use tokencup_store::quota_merges::Account as AccountKey;

use crate::subscriptions::{add_usage, frequent, vendor, Attribution, UsageByRoute, WEEK_MS};
use crate::{Ctx, Result};

mod codex;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const MAX_HISTORY: usize = 96;

fn account_id(snapshot: &QuotaSnapshot) -> String {
    format!("{}:{}", snapshot.harness.as_str(), snapshot.account_key)
}

#[derive(Clone)]
struct Observation {
    snapshot: QuotaSnapshot,
    last_error: Option<String>,
    last_attempt_ms: i64,
}

impl Observation {
    fn new(head: &QuotaSnapshot, previous: Option<QuotaSnapshot>) -> Self {
        Self {
            snapshot: previous.unwrap_or_else(|| head.clone()),
            last_error: head.error.clone(),
            last_attempt_ms: head.fetched_ms,
        }
    }
}

#[derive(Default)]
pub(crate) struct QuotaCache {
    codex: codex::Cache,
    accounts: Mutex<HashMap<(Harness, String), AccountHistory>>,
}

pub(crate) type CodexCache = QuotaCache;

#[derive(Default)]
struct AccountHistory {
    generation: u64,
    failed: Option<Arc<FailedHead>>,
    recent: Option<Arc<RecentHistory>>,
}

struct FailedHead {
    head: QuotaSnapshot,
    last_good: Option<QuotaSnapshot>,
}

struct RecentHistory {
    snapshot: QuotaSnapshot,
    since: i64,
    entries: Arc<Vec<QuotaSnapshot>>,
}

impl QuotaCache {
    pub(crate) fn invalidate_codex(&self) {
        self.codex.invalidate();
    }

    pub(crate) fn invalidate_history(&self, harness: Harness, key: String, fetched_ms: i64) {
        let mut accounts = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(account) = accounts.get_mut(&(harness, key)) {
            account.generation = account.generation.wrapping_add(1);
            // New heads are detected on read. Older inserts can change cached history
            // even when the head stays the same.
            if account
                .failed
                .as_ref()
                .is_some_and(|entry| fetched_ms <= entry.head.fetched_ms)
            {
                account.failed = None;
            }
            if account
                .recent
                .as_ref()
                .is_some_and(|entry| fetched_ms <= entry.snapshot.fetched_ms)
            {
                account.recent = None;
            }
        }
    }

    fn last_good(&self, ctx: &Ctx<'_>, head: &QuotaSnapshot) -> Result<Option<QuotaSnapshot>> {
        let key = (head.harness, head.account_key.clone());
        let generation = {
            let mut accounts = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
            let account = accounts.entry(key.clone()).or_default();
            if let Some(entry) = account.failed.as_ref().filter(|entry| entry.head == *head) {
                return Ok(entry.last_good.clone());
            }
            account.generation
        };
        let last_good = ctx.store.last_successful_quota(head)?;
        let mut accounts = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
        let account = accounts.entry(key).or_default();
        if account.generation == generation {
            account.failed = Some(Arc::new(FailedHead {
                head: head.clone(),
                last_good: last_good.clone(),
            }));
        }
        Ok(last_good)
    }

    fn history(
        &self,
        ctx: &Ctx<'_>,
        snapshot: &QuotaSnapshot,
        since: i64,
    ) -> Result<Arc<Vec<QuotaSnapshot>>> {
        let key = (snapshot.harness, snapshot.account_key.clone());
        let (generation, previous) = {
            let mut accounts = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
            let account = accounts.entry(key.clone()).or_default();
            if let Some(entry) = account
                .recent
                .as_ref()
                .filter(|entry| entry.snapshot == *snapshot && entry.since <= since)
            {
                return Ok(Arc::clone(&entry.entries));
            }
            (account.generation, account.recent.clone())
        };
        let mut entries = Vec::new();
        let mut read_since = since;
        if let Some(previous) = previous.filter(|entry| {
            entry.since <= since
                && entry.snapshot.fetched_ms < snapshot.fetched_ms
                && entry.snapshot.provider_id.is_some() == snapshot.provider_id.is_some()
        }) {
            read_since = since.max(previous.snapshot.fetched_ms);
            let start = previous
                .entries
                .partition_point(|entry| entry.fetched_ms < since);
            let end = previous
                .entries
                .partition_point(|entry| entry.fetched_ms < read_since);
            entries.extend_from_slice(&previous.entries[start..end]);
        }
        entries.extend(successful_history(ctx, snapshot, read_since)?);
        let entries = Arc::new(entries);
        let mut accounts = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
        let account = accounts.entry(key).or_default();
        if account.generation == generation {
            account.recent = Some(Arc::new(RecentHistory {
                snapshot: snapshot.clone(),
                since,
                entries: Arc::clone(&entries),
            }));
        }
        Ok(entries)
    }
}

fn observations(
    ctx: &Ctx<'_>,
    cache: Option<&QuotaCache>,
) -> Result<(Vec<Observation>, Arc<codex::Accounts>)> {
    let heads = ctx.store.latest_quota_per_account()?;
    let since = ctx.now_ms.saturating_sub(codex::HISTORY_MS);
    let codex = match cache {
        Some(cache) => cache.codex.load(ctx.store, &heads, since)?,
        None => Arc::new(codex::Accounts::load(ctx.store, &heads, since)?),
    };
    let mut observations = Vec::new();
    for head in heads.into_iter().filter(|s| !codex::official(s)) {
        let previous = match (head.error.is_some(), cache) {
            (true, Some(cache)) => cache.last_good(ctx, &head)?,
            (true, None) => ctx.store.last_successful_quota(&head)?,
            (false, _) => None,
        };
        let mut observation = Observation::new(&head, previous);
        let snapshot = &mut observation.snapshot;
        if snapshot.harness == Harness::Antigravity
            && snapshot.provider_id.is_none()
            && snapshot.account_label.is_none()
        {
            snapshot.account_label = Some(
                snapshot
                    .plan
                    .as_deref()
                    .unwrap_or_else(|| snapshot.harness.display_name())
                    .to_owned(),
            );
        }
        observations.push(observation);
    }
    observations.extend(codex.observations.iter().cloned());
    let mut providers = HashMap::new();
    for observation in &observations {
        if let Some(id) = &observation.snapshot.provider_id {
            providers
                .entry(id.clone())
                .and_modify(|latest: &mut i64| *latest = (*latest).max(observation.last_attempt_ms))
                .or_insert(observation.last_attempt_ms);
        }
    }
    let mut shared = HashMap::<String, usize>::new();
    let mut accounts: Vec<Observation> = Vec::new();
    // A shared API key can move to a different harness between attempts.
    observations.sort_by_key(|entry| Reverse(entry.last_attempt_ms));
    for observation in observations {
        let snapshot = &observation.snapshot;
        if snapshot.provider_id.is_some() {
            if let Some(&index) = shared.get(&snapshot.account_key) {
                let selected = &mut accounts[index].snapshot;
                if snapshot.error.is_none()
                    && (selected.error.is_some() || snapshot.fetched_ms > selected.fetched_ms)
                {
                    *selected = observation.snapshot;
                }
                continue;
            }
            shared.insert(snapshot.account_key.clone(), accounts.len());
        }
        accounts.push(observation);
    }
    accounts.retain(|entry| {
        let snapshot = &entry.snapshot;
        !(snapshot.error.is_some()
            && snapshot.windows.is_empty()
            && snapshot.credits_usd.is_none()
            && snapshot
                .provider_id
                .as_ref()
                .and_then(|id| providers.get(id))
                .is_some_and(|latest| *latest > entry.last_attempt_ms))
    });
    for mut snapshot in tokencup_store::devices::peer_quotas(ctx.store)? {
        let same = |entry: &Observation| {
            tokencup_store::devices::account_key_for_sync(&entry.snapshot.account_key)
                == snapshot.account_key
                && (entry.snapshot.harness == snapshot.harness
                    || (entry.snapshot.account_key != "default"
                        && vendor(&entry.snapshot) == vendor(&snapshot)))
        };
        if let Some(entry) = accounts.iter_mut().find(|entry| same(entry)) {
            if snapshot.fetched_ms > entry.last_attempt_ms {
                snapshot.account_key.clone_from(&entry.snapshot.account_key);
                let old = snapshot.error.is_some().then(|| entry.snapshot.clone());
                *entry = Observation::new(&snapshot, old);
            }
        } else {
            accounts.push(Observation::new(&snapshot, None));
        }
    }
    Ok((accounts, codex))
}

pub fn quotas(ctx: &Ctx<'_>) -> Result<Vec<QuotaView>> {
    quotas_with_usage(ctx, &UsageByRoute::load(ctx.store, ctx.now_ms)?, None)
}

pub(crate) fn latest_snapshots(ctx: &Ctx<'_>) -> Result<Vec<QuotaSnapshot>> {
    Ok(observations(ctx, None)?
        .0
        .into_iter()
        .map(|observation| observation.snapshot)
        .collect())
}

struct Account {
    snapshot: QuotaSnapshot,
    last_error: Option<String>,
    last_attempt_ms: i64,
    last_success_ms: Option<i64>,
    attribution: Attribution,
    frequent: bool,
    pinned: bool,
    hidden: bool,
    stale: bool,
    aliases: Option<Vec<String>>,
    attempts: Vec<QuotaFetchState>,
}

/// Individual fetch identity and its last attempt, even when its view is merged.
pub struct QuotaFetchState {
    pub harness: Harness,
    pub account_key: String,
    pub api_key: bool,
    pub last_attempt_ms: i64,
}

fn stale(
    now_ms: i64,
    last_success: Option<i64>,
    last_attempt: i64,
    last_used: Option<i64>,
    pinned: bool,
) -> bool {
    !pinned
        && last_success.is_none_or(|success| {
            last_attempt > success && success < now_ms.saturating_sub(24 * HOUR)
        })
        && last_used.is_none_or(|used| used < now_ms.saturating_sub(2 * WEEK_MS))
}

fn accounts(
    ctx: &Ctx<'_>,
    usage: &UsageByRoute,
    cache: Option<&QuotaCache>,
) -> Result<(Vec<Account>, Arc<codex::Accounts>)> {
    let (observations, codex) = observations(ctx, cache)?;
    let snapshots: Vec<_> = observations.iter().map(|entry| &entry.snapshot).collect();
    let mut attribution = usage.attribute(&snapshots, ctx.now_ms);
    let peers = crate::peers::Peers::load(ctx, None)?;
    let calendar = crate::usage::Calendar::for_settings(ctx.settings);
    let cutoff = ctx.now_ms.saturating_sub(WEEK_MS);
    let previous = TimeRange {
        from_ms: ctx.now_ms.saturating_sub(2 * WEEK_MS),
        to_ms: cutoff,
    };
    let recent = TimeRange {
        from_ms: cutoff,
        to_ms: ctx.now_ms.saturating_add(1),
    };
    for (id, peer) in peers.iter() {
        let rows = peers.daily(peer, &calendar, recent)?;
        let older = peers.daily(peer, &calendar, previous)?;
        let older = older
            .iter()
            .filter(|row| rows.first().is_none_or(|first| row.date < first.date));
        for (row, recent) in rows
            .iter()
            .map(|row| (row, true))
            .chain(older.map(|row| (row, false)))
        {
            let Some(account) = row.account_key.as_deref() else {
                continue;
            };
            if let Some(index) = snapshots.iter().position(|snapshot| {
                snapshot.harness == row.harness
                    && tokencup_store::devices::account_key_for_sync(&snapshot.account_key)
                        == account
            }) {
                let amount = peers.usage(id, &row.usage, row.total);
                let usage = &mut attribution[index].usage;
                if recent {
                    usage.requests_7d += amount.requests;
                    usage.tokens_7d += amount.token_counts().total();
                    usage.cost_usd_7d += amount.cost_usd;
                }
                if amount.requests > 0 {
                    if let Ok(date) = row.date.parse::<chrono::NaiveDate>() {
                        let end = date.succ_opt().map_or(ctx.now_ms, |tomorrow| {
                            calendar.start_of_date(tomorrow).saturating_sub(1)
                        });
                        usage.last_used_ms = usage.last_used_ms.max(Some(end.min(ctx.now_ms)));
                    }
                }
            }
        }
    }
    let total_requests = attribution
        .iter()
        .map(|entry| entry.usage.requests_7d)
        .sum();
    let groups = ctx.store.quota_merge_groups()?;
    let repeats = ctx.store.quota_repeat_times()?;
    let mut buckets = BTreeMap::<AccountKey, Vec<Account>>::new();
    for (observation, attribution) in observations.into_iter().zip(attribution) {
        let Observation {
            snapshot,
            last_error,
            last_attempt_ms,
        } = observation;
        let key = (snapshot.harness, snapshot.account_key.clone());
        let repeat = repeats.get(&key);
        let last_success_ms = snapshot
            .error
            .is_none()
            .then_some(snapshot.fetched_ms)
            .max(repeat.and_then(|times| times.success_ms));
        let group = groups
            .iter()
            .find_map(|(group, members)| {
                (members.contains(&key)
                    || (snapshot.provider_id.is_some()
                        && members.iter().any(|(_, key)| *key == snapshot.account_key)))
                .then(|| group.clone())
            })
            .unwrap_or_else(|| key.clone());
        let attempt = QuotaFetchState {
            harness: key.0,
            account_key: key.1,
            api_key: snapshot.provider_id.is_some(),
            last_attempt_ms: repeat.map_or(last_attempt_ms, |times| {
                times.attempt_ms.max(last_attempt_ms)
            }),
        };
        buckets.entry(group).or_default().push(Account {
            snapshot,
            last_error,
            last_attempt_ms,
            last_success_ms,
            frequent: frequent(&attribution.usage, total_requests),
            attribution,
            pinned: false,
            hidden: false,
            stale: false,
            aliases: None,
            attempts: vec![attempt],
        });
    }
    let mut accounts = Vec::with_capacity(buckets.len());
    for (group, mut members) in buckets {
        let mut ranked = Vec::with_capacity(members.len());
        if members.len() > 1 {
            for member in &members {
                let snap = &member.snapshot;
                ranked.push((
                    Reverse(crate::subscription::official_quota_account(snap)),
                    Reverse(member.last_success_ms),
                    ctx.store
                        .quota_key_first_seen(snap.harness, &snap.account_key)?
                        .unwrap_or(snap.fetched_ms),
                    account_id(snap),
                ));
            }
        }
        let primary = ranked
            .iter()
            .enumerate()
            .min_by_key(|(_, rank)| *rank)
            .map_or(0, |(i, _)| i);
        let mut account = members.swap_remove(primary);
        let primary = account_id(&account.snapshot);
        let mut keys = BTreeSet::from([primary.clone()]);
        if let Some(aliases) = groups.get(&group) {
            keys.extend(
                aliases
                    .iter()
                    .map(|(h, key)| format!("{}:{key}", h.as_str())),
            );
        }
        let mut last_success = account.last_success_ms;
        let mut last_attempt = account.attempts[0].last_attempt_ms;
        for mut alias in members {
            keys.insert(account_id(&alias.snapshot));
            last_success = last_success.max(alias.last_success_ms);
            last_attempt = last_attempt.max(alias.attempts[0].last_attempt_ms);
            add_usage(&mut account.attribution.usage, &alias.attribution.usage);
            account.attribution.logged_in = account
                .attribution
                .logged_in
                .max(alias.attribution.logged_in);
            account.attribution.last_login_ms = account
                .attribution
                .last_login_ms
                .max(alias.attribution.last_login_ms);
            account.attribution.estimated |= alias.attribution.estimated;
            account.attempts.append(&mut alias.attempts);
        }
        account.pinned = keys
            .iter()
            .any(|key| ctx.settings.pinned_accounts.contains(key));
        account.hidden = keys
            .iter()
            .all(|key| ctx.settings.hidden_accounts.contains(key));
        if let Some(label) = ctx.settings.account_labels.get(&primary).or_else(|| {
            keys.iter()
                .find_map(|key| ctx.settings.account_labels.get(key))
        }) {
            account.snapshot.account_label = Some(label.clone());
        }
        account.stale = stale(
            ctx.now_ms,
            last_success,
            last_attempt,
            account.attribution.usage.last_used_ms,
            account.pinned,
        );
        keys.remove(&primary);
        account.aliases = (!keys.is_empty()).then(|| keys.into_iter().collect());
        accounts.push(account);
    }
    Ok((accounts, codex))
}

pub(crate) fn stale_fetch_states(
    ctx: &Ctx<'_>,
    usage: &UsageByRoute,
    cache: &QuotaCache,
) -> Result<Vec<QuotaFetchState>> {
    Ok(accounts(ctx, usage, Some(cache))?
        .0
        .into_iter()
        .filter(|account| account.stale)
        .flat_map(|account| account.attempts)
        .collect())
}

pub(crate) fn quotas_with_usage(
    ctx: &Ctx<'_>,
    usage: &UsageByRoute,
    cache: Option<&QuotaCache>,
) -> Result<Vec<QuotaView>> {
    let (accounts, codex) = accounts(ctx, usage, cache)?;
    let mut views: Vec<QuotaView> = accounts
        .into_iter()
        .map(
            |Account {
                 snapshot,
                 last_error,
                 last_attempt_ms,
                 attribution,
                 frequent,
                 pinned,
                 stale,
                 aliases,
                 ..
             }| {
                let since = ctx.now_ms.saturating_sub(codex::HISTORY_MS);
                let own_history;
                let history = if snapshot.error.is_some() {
                    &[][..]
                } else if codex::official(&snapshot) {
                    codex
                        .history
                        .get(&snapshot.account_key)
                        .map_or(&[][..], Vec::as_slice)
                } else {
                    own_history = match cache {
                        Some(cache) => cache.history(ctx, &snapshot, since)?,
                        None => Arc::new(successful_history(ctx, &snapshot, since)?),
                    };
                    own_history.as_slice()
                };
                let through = ctx.now_ms.min(snapshot.fetched_ms);
                let start = history.partition_point(|entry| entry.fetched_ms < since);
                let end = history.partition_point(|entry| entry.fetched_ms <= through);
                let history = &history[start.min(end)..end];
                let forecasts = snapshot
                    .windows
                    .iter()
                    .filter(|_| snapshot.error.is_none() && attribution.logged_in != Some(false))
                    .map(|window| forecast(window, history, ctx.now_ms))
                    .collect();
                let history = tightest_window(&snapshot).map_or_else(Vec::new, |window| {
                    let points = history
                        .chunk_by(same_codex_observation)
                        .filter_map(|entries| {
                            observed_window(entries, window).map(|(ts_ms, matched)| QuotaPoint {
                                ts_ms,
                                used_percent: matched.used_percent,
                            })
                        })
                        .collect();
                    downsample(points)
                });

                Ok(QuotaView {
                    vendor: vendor(&snapshot).to_owned(),
                    snapshot,
                    forecasts,
                    history,
                    usage: attribution.usage,
                    frequent,
                    pinned,
                    last_error,
                    last_attempt_ms: Some(last_attempt_ms),
                    logged_in: attribution.logged_in,
                    last_login_ms: attribution.last_login_ms,
                    usage_estimated: Some(attribution.estimated),
                    stale: Some(stale),
                    aliases,
                })
            },
        )
        .collect::<Result<_>>()?;
    let rank = |view: &QuotaView| match (view.pinned, view.frequent) {
        (true, _) => (0, Reverse(0)),
        (false, true) => (1, Reverse(view.usage.requests_7d)),
        (false, false) => (2, Reverse(0)),
    };
    views.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.vendor.cmp(&b.vendor))
            .then_with(|| a.snapshot.account_label.cmp(&b.snapshot.account_label))
            .then_with(|| a.snapshot.account_key.cmp(&b.snapshot.account_key))
    });
    Ok(views)
}

fn successful_history(
    ctx: &Ctx<'_>,
    snapshot: &QuotaSnapshot,
    since: i64,
) -> Result<Vec<QuotaSnapshot>> {
    let mut history = ctx
        .store
        .quota_history(snapshot.harness, &snapshot.account_key, since)?;
    history.retain(|entry| {
        entry.error.is_none()
            && entry.fetched_ms <= snapshot.fetched_ms
            && entry.provider_id.is_some() == snapshot.provider_id.is_some()
    });
    Ok(history)
}

fn matching_window<'a>(
    snapshot: &'a QuotaSnapshot,
    target: &QuotaWindow,
) -> Option<&'a QuotaWindow> {
    snapshot.windows.iter().find(|window| {
        if codex::official(snapshot) {
            codex::same_window(window, target)
        } else {
            window.kind == target.kind && window.label == target.label
        }
    })
}

fn observed_window<'a>(
    entries: &'a [QuotaSnapshot],
    target: &QuotaWindow,
) -> Option<(i64, &'a QuotaWindow)> {
    entries
        .iter()
        .rev()
        .find_map(|entry| matching_window(entry, target).map(|window| (entry.fetched_ms, window)))
}

fn same_codex_observation(a: &QuotaSnapshot, b: &QuotaSnapshot) -> bool {
    a.fetched_ms == b.fetched_ms && codex::official(a) && codex::official(b)
}

fn tightest_window(snapshot: &QuotaSnapshot) -> Option<&QuotaWindow> {
    if snapshot.error.is_some() {
        return None;
    }
    snapshot
        .windows
        .iter()
        .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
}

pub(crate) fn tightest(
    ctx: &Ctx<'_>,
    usage: &UsageByRoute,
    cache: Option<&CodexCache>,
) -> Result<Option<TightestQuota>> {
    let (accounts, _) = accounts(ctx, usage, cache)?;
    let visible = accounts
        .iter()
        .filter(|account| !account.hidden && !account.stale && account.snapshot.error.is_none());
    let preferred = visible
        .clone()
        .any(|account| account.pinned || account.frequent);
    Ok(visible
        .filter(|account| !preferred || account.pinned || account.frequent)
        .flat_map(|Account { snapshot, .. }| {
            snapshot.windows.iter().filter_map(move |window| {
                if window.resets_at_ms.is_some_and(|reset| reset < ctx.now_ms) {
                    return None;
                }
                display_order(window).map(|order| (snapshot, window, order))
            })
        })
        .min_by_key(|(snapshot, _, order)| (*order, Reverse(snapshot.fetched_ms)))
        .map(|(snapshot, window, _)| {
            to_tightest(
                snapshot,
                window,
                ctx.settings.account_labels.get(&account_id(snapshot)),
            )
        }))
}

fn to_tightest(
    snapshot: &QuotaSnapshot,
    window: &QuotaWindow,
    label: Option<&String>,
) -> TightestQuota {
    let vendor = vendor(snapshot);
    TightestQuota {
        harness: snapshot.harness,
        label: label.unwrap_or(&window.label).clone(),
        used_percent: window.used_percent,
        resets_at_ms: window.resets_at_ms,
        vendor: Some(vendor.to_owned()),
        account_label: Some(
            snapshot
                .account_label
                .as_deref()
                .unwrap_or(vendor)
                .to_owned(),
        ),
        scope: window.scope.clone(),
    }
}

fn downsample(points: Vec<QuotaPoint>) -> Vec<QuotaPoint> {
    if points.len() <= MAX_HISTORY {
        return points;
    }
    let last = points.len() - 1;
    (0..MAX_HISTORY)
        .map(|i| points[i * last / (MAX_HISTORY - 1)].clone())
        .collect()
}

fn forecast(window: &QuotaWindow, history: &[QuotaSnapshot], now: i64) -> BurnForecast {
    let minutes = window.window_minutes.filter(|&minutes| minutes > 0);
    let long_window = match minutes {
        Some(minutes) => minutes > 1440,
        None => {
            matches!(
                window.kind,
                QuotaWindowKind::Weekly
                    | QuotaWindowKind::WeeklyOpus
                    | QuotaWindowKind::WeeklySonnet
                    | QuotaWindowKind::Monthly
            )
        }
    };
    let rate = if long_window {
        average_window_rate(window, history, now, minutes)
    } else {
        let points: Vec<_> =
            forecast_points(window, history, now.saturating_sub(90 * MINUTE)).collect();
        match (points.last(), points.first()) {
            (Some(first), Some(last)) if last.0 - first.0 >= 10 * MINUTE => {
                fit_rate(&points, first.0)
            }
            _ => 0.0,
        }
    };
    let mut forecast = BurnForecast {
        kind: window.kind.clone(),
        rate_pct_per_hour: rate,
        hits_limit_at_ms: None,
        resets_first: false,
    };
    if rate > 0.0 {
        let until_limit = ((100.0 - window.used_percent).max(0.0) / rate * HOUR as f64).ceil();
        let hit = now.saturating_add(until_limit as i64);
        forecast.resets_first = window.resets_at_ms.is_some_and(|reset| reset < hit);
        forecast.hits_limit_at_ms = (!forecast.resets_first).then_some(hit);
    }
    forecast
}

fn average_window_rate(
    window: &QuotaWindow,
    history: &[QuotaSnapshot],
    now: i64,
    minutes: Option<u32>,
) -> f64 {
    if let Some((reset, minutes)) = window.resets_at_ms.zip(minutes) {
        let start = reset.saturating_sub(i64::from(minutes) * MINUTE);
        if start < now && now < reset {
            return window.used_percent * HOUR as f64 / now.saturating_sub(start) as f64;
        }
    }
    // Count the observed increase across the full day, including idle time.
    forecast_points(window, history, now.saturating_sub(24 * HOUR))
        .last()
        .map_or(0.0, |(_, used)| (window.used_percent - used) / 24.0)
}

fn forecast_points<'a>(
    window: &'a QuotaWindow,
    history: &'a [QuotaSnapshot],
    cutoff: i64,
) -> impl Iterator<Item = (i64, f64)> + 'a {
    let mut next = window;
    history
        .chunk_by(same_codex_observation)
        .rev()
        .take_while(move |entries| entries[0].fetched_ms >= cutoff)
        .filter_map(|entries| observed_window(entries, window))
        .map_while(move |(timestamp, current)| {
            let same_period = current.resets_at_ms == next.resets_at_ms
                && current.used_percent <= next.used_percent;
            next = current;
            same_period.then_some((timestamp, current.used_percent))
        })
}

fn fit_rate(points: &[(i64, f64)], origin: i64) -> f64 {
    let n = points.len() as f64;
    let xs = points
        .iter()
        .map(|(ts, _)| (ts - origin) as f64 / HOUR as f64);
    let x_mean = xs.clone().sum::<f64>() / n;
    let y_mean = points.iter().map(|(_, used)| used).sum::<f64>() / n;
    let (covariance, variance) = xs.zip(points).fold((0.0, 0.0), |(cov, var), (x, (_, y))| {
        let dx = x - x_mean;
        (cov + dx * (y - y_mean), var + dx * dx)
    });
    let slope = covariance / variance;
    if slope > 1e-9 {
        slope
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use tokencup_model::{QuotaSink, QuotaSource, QuotaWindowKind};
    use tokencup_store::Store;

    use super::*;

    fn codex(
        account_key: &str,
        source: QuotaSource,
        fetched_ms: i64,
        percent: f64,
    ) -> QuotaSnapshot {
        QuotaSnapshot {
            harness: Harness::Codex,
            account_key: account_key.into(),
            account_label: None,
            vendor: Some("openai".into()),
            provider_id: None,
            plan: None,
            source,
            fetched_ms,
            windows: vec![QuotaWindow {
                kind: QuotaWindowKind::FiveHour,
                label: "5h".into(),
                used_percent: percent,
                resets_at_ms: None,
                window_minutes: Some(300),
                scope: None,
            }],
            credits_usd: None,
            error: None,
        }
    }

    #[test]
    fn views_recover_same_account_api_and_apply_labels_and_widget_visibility() {
        let mut store = Store::open_in_memory().unwrap();
        let now = 1_893_456_000_000;
        for snapshot in [
            codex("first", QuotaSource::Api, now - MINUTE, 40.0),
            codex("first", QuotaSource::SessionLog, now, 99.0),
            codex("second", QuotaSource::SessionLog, now, 90.0),
        ] {
            store.record_quota(snapshot).unwrap();
        }
        let mut settings = crate::settings::defaults();
        settings
            .account_labels
            .insert("codex:first".into(), "Work".into());
        settings.hidden_accounts.push("codex:second".into());
        let ctx = Ctx {
            store: &store,
            now_ms: now,
            settings: &settings,
        };
        let quotas = quotas(&ctx).unwrap();
        assert_eq!(quotas.len(), 2);
        assert_eq!(quotas[0].snapshot.account_key, "second");
        assert_eq!(quotas[1].snapshot.source, QuotaSource::Api);
        assert_eq!(quotas[1].snapshot.account_label.as_deref(), Some("Work"));
        let widget = crate::live(&ctx).unwrap().tightest_quota.unwrap();
        assert_eq!(widget.label, "Work");
        assert_eq!(widget.used_percent, 99.0);
    }

    #[test]
    fn changing_shared_provider_harness_keeps_one_card_and_distinct_keys_stay_visible() {
        let mut store = Store::open_in_memory().unwrap();
        let now = 1_893_456_000_000;
        for (harness, key, fetched, used) in [
            (Harness::Claude, "shared", now - MINUTE, 80.0),
            (Harness::Codex, "shared", now, 30.0),
            (Harness::Kimi, "separate", now, 50.0),
        ] {
            let mut snapshot = codex(key, QuotaSource::Api, fetched, used);
            snapshot.harness = harness;
            snapshot.vendor = Some("kimi".into());
            snapshot.provider_id = Some(harness.as_str().into());
            store.record_quota(snapshot).unwrap();
        }
        let settings = crate::settings::defaults();
        let ctx = Ctx {
            store: &store,
            now_ms: now,
            settings: &settings,
        };
        let quotas = quotas(&ctx).unwrap();
        assert_eq!(quotas.len(), 2);
        assert_eq!(quotas[0].snapshot.account_key, "separate");
        assert_eq!(quotas[1].snapshot.harness, Harness::Codex);
    }

    #[test]
    fn codex_merge_reports_a_failed_attempt_and_keeps_only_successful_observations() {
        let mut store = Store::open_in_memory().unwrap();
        let now = 1_893_456_000_000;
        store
            .record_quota(codex("first", QuotaSource::SessionLog, now - MINUTE, 75.0))
            .unwrap();
        let mut failed = codex("first", QuotaSource::Api, now, 100.0);
        failed.plan = Some("stale".into());
        failed.error = Some("Login expired".into());
        store.record_quota(failed).unwrap();
        let settings = crate::settings::defaults();
        let ctx = Ctx {
            store: &store,
            now_ms: now,
            settings: &settings,
        };
        let views = quotas(&ctx).unwrap();
        assert_eq!(views[0].snapshot.source, QuotaSource::SessionLog);
        assert_eq!(views[0].snapshot.windows[0].used_percent, 75.0);
        assert_eq!(views[0].snapshot.fetched_ms, now - MINUTE);
        assert_eq!(views[0].snapshot.error, None);
        assert_eq!(views[0].snapshot.plan, None);
        assert_eq!(views[0].last_error.as_deref(), Some("Login expired"));
        assert_eq!(views[0].last_attempt_ms, Some(now));
        assert_eq!(views[0].history.len(), 1);
        assert_eq!(
            crate::live(&ctx)
                .unwrap()
                .tightest_quota
                .unwrap()
                .used_percent,
            75.0
        );
    }

    #[test]
    fn failed_refresh_keeps_an_older_success_and_excludes_failed_history_points() {
        let mut store = Store::open_in_memory().unwrap();
        let now = 1_893_456_000_000;
        let snapshot = |ms, percent| QuotaSnapshot {
            harness: Harness::Claude,
            vendor: None,
            ..codex("official", QuotaSource::Api, ms, percent)
        };
        let good = snapshot(now - 45 * MINUTE, 30.0);
        let failed = |ms| QuotaSnapshot {
            error: Some("Synthetic failure".into()),
            ..snapshot(ms, 100.0)
        };
        for entry in [
            snapshot(now - 60 * MINUTE, 15.0),
            failed(now - 50 * MINUTE),
            good.clone(),
            failed(now),
        ] {
            store.record_quota(entry).unwrap();
        }
        let settings = crate::settings::defaults();
        let ctx = Ctx {
            store: &store,
            now_ms: now,
            settings: &settings,
        };
        let views = quotas(&ctx).unwrap();
        let view = &views[0];
        assert_eq!(view.snapshot, good);
        assert_eq!(view.last_error.as_deref(), Some("Synthetic failure"));
        assert_eq!(view.last_attempt_ms, Some(now));
        assert_eq!(
            view.history
                .iter()
                .map(|point| point.used_percent)
                .collect::<Vec<_>>(),
            [15.0, 30.0]
        );
        assert_eq!(view.forecasts[0].rate_pct_per_hour, 60.0);
    }

    #[test]
    fn shared_key_keeps_good_quota_when_another_harness_attempt_fails() {
        let mut store = Store::open_in_memory().unwrap();
        let now = 1_893_456_000_000;
        let good = QuotaSnapshot {
            harness: Harness::Claude,
            provider_id: Some("first".into()),
            credits_usd: Some(10.0),
            ..codex("shared", QuotaSource::Api, now - MINUTE, 25.0)
        };
        let failed = QuotaSnapshot {
            harness: Harness::Kimi,
            provider_id: Some("second".into()),
            error: Some("Synthetic failure".into()),
            ..codex("shared", QuotaSource::Api, now, 100.0)
        };
        store.record_quota(good.clone()).unwrap();
        store.record_quota(failed).unwrap();
        let settings = crate::settings::defaults();
        let ctx = Ctx {
            store: &store,
            now_ms: now,
            settings: &settings,
        };
        let views = quotas(&ctx).unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].snapshot, good);
        assert_eq!(views[0].last_error.as_deref(), Some("Synthetic failure"));
        assert_eq!(views[0].last_attempt_ms, Some(now));
    }

    #[test]
    fn failure_only_stays_visible_without_history_forecasts_or_widget_quota() {
        let mut store = Store::open_in_memory().unwrap();
        let now = 1_893_456_000_000;
        let failed = QuotaSnapshot {
            error: Some("Synthetic failure".into()),
            ..codex("failed", QuotaSource::Api, now, 100.0)
        };
        store.record_quota(failed.clone()).unwrap();
        let settings = crate::settings::defaults();
        let ctx = Ctx {
            store: &store,
            now_ms: now,
            settings: &settings,
        };
        let views = quotas(&ctx).unwrap();
        assert_eq!(views[0].snapshot, failed);
        assert_eq!(views[0].last_error, failed.error);
        assert_eq!(views[0].last_attempt_ms, Some(now));
        assert!(views[0].history.is_empty());
        assert!(views[0].forecasts.is_empty());
        assert!(crate::live(&ctx).unwrap().tightest_quota.is_none());
    }
}
