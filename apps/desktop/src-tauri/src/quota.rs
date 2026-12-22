//! Quota polling defaults to automatic for official Claude, Codex, and Antigravity
//! logins and the domestic harnesses listed below.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::sync::{
    mpsc::{Receiver, RecvTimeoutError},
    TryLockError,
};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokencup_model::{
    AppSettings, Harness, ModelResult, ProviderConfig, QuotaProvider, QuotaSnapshot, QuotaSource,
    QuotaView, QuotaWindowKind,
};
use tokencup_quota::providers::{AccountMatch, FetchMode, ProviderData};
use tokencup_quota::{
    ClaudeApi, NetworkQuotaProvider, QuotaAttempt, CLAUDE_CLI_INTERVAL, MAX_RETRY_AFTER,
    STALE_RETRY_INTERVAL,
};
use tokencup_store::Store;
use tokio::sync::oneshot;

use crate::state::{now_ms, read_ctx, store_error, AppState, CommandResult, QUOTA_UPDATED};

mod hidden;
mod subprocess;

pub enum Request {
    Shutdown,
    Refresh(oneshot::Sender<CommandResult<Vec<QuotaView>>>),
    SyncProviders(
        Option<Vec<String>>,
        oneshot::Sender<CommandResult<Vec<ProviderConfig>>>,
    ),
    SettingsChanged,
    VisibilityChanged,
    Offline,
    UsageCollected(Harness, Instant),
    QuotasPageOpened,
}

/// Which providers a fetch pass may contact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pass {
    /// Startup and the regular poll: offline + providers whose network mode is automatic.
    Poll,
    /// The user clicked refresh: everything except providers that are switched off.
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NetworkMode {
    Auto,
    OnDemand,
    Off,
}

/// Domestic harnesses included in automatic polling by default.
const DOMESTIC: [Harness; 6] = [
    Harness::Kimi,
    Harness::Qoder,
    Harness::Zcode,
    Harness::Codebuddy,
    Harness::CodebuddyIde,
    Harness::Workbuddy,
];

/// `quotaNetworkAuto` enables the default set from docs/design/ACCOUNTS.md §2.
/// `quotaNetworkEnabled` makes a harness automatic explicitly, and
/// `quotaNetworkDisabled` overrides both settings.
fn network_mode(harness: Harness, settings: &AppSettings) -> NetworkMode {
    if settings.quota_network_disabled.contains(&harness) {
        NetworkMode::Off
    } else if settings.quota_network_enabled.contains(&harness)
        || (settings.quota_network_auto
            && (DOMESTIC.contains(&harness)
                || matches!(
                    harness,
                    Harness::Claude | Harness::Codex | Harness::Antigravity
                )))
    {
        NetworkMode::Auto
    } else {
        NetworkMode::OnDemand
    }
}

pub(crate) fn enabled(provider: &dyn QuotaProvider, settings: &AppSettings, pass: Pass) -> bool {
    if !provider.is_available() {
        return false;
    }
    if !provider.uses_network() {
        return true;
    }
    match (pass, network_mode(provider.harness(), settings)) {
        (_, NetworkMode::Off) => false,
        (Pass::Poll, mode) => mode == NetworkMode::Auto,
        (Pass::Manual, _) => true,
    }
}

const HEARTBEAT_MS: i64 = 10 * 60 * 1_000;

/// Call with the shared writer locked so concurrent refreshes cannot both insert a heartbeat.
fn record_snapshot(writer: &mut Store, snapshot: QuotaSnapshot) -> ModelResult<(bool, bool, bool)> {
    // CLI fetch times also drive the cadence after a restart and the card's result age.
    let cutoff = snapshot.fetched_ms.saturating_sub(HEARTBEAT_MS);
    let previous = writer
        .quota_history(snapshot.harness, &snapshot.account_key, cutoff)?
        .into_iter()
        .rev()
        .find(|entry| {
            entry.fetched_ms <= snapshot.fetched_ms
                && entry.source == snapshot.source
                && entry.provider_id.is_some() == snapshot.provider_id.is_some()
        });
    let same_identity = previous.as_ref().is_some_and(|entry| {
        entry.account_key == snapshot.account_key
            && entry.plan == snapshot.plan
            && entry.vendor == snapshot.vendor
            && entry.account_label == snapshot.account_label
            && entry.error.is_some() == snapshot.error.is_some()
    });
    let plan_changed =
        snapshot.provider_id.is_none() && snapshot.account_key != "default" && !same_identity;
    if let Some(mut previous) =
        previous.filter(|entry| snapshot.fetched_ms.saturating_sub(entry.fetched_ms) < HEARTBEAT_MS)
    {
        // Compare the whole observation, including balances and account metadata.
        previous.fetched_ms = snapshot.fetched_ms;
        if previous == snapshot && !is_antigravity_cli(&snapshot) {
            return Ok((false, writer.record_repeated_quota(&snapshot)?, false));
        }
    }
    Ok((
        true,
        writer.record_quota_with_merge(snapshot)?,
        plan_changed,
    ))
}

fn is_antigravity_cli(snapshot: &QuotaSnapshot) -> bool {
    snapshot.harness == Harness::Antigravity
        && snapshot.source == QuotaSource::Cli
        && snapshot.provider_id.is_none()
}

fn record_snapshots<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    snapshots: &mut Vec<QuotaSnapshot>,
    last_rollout: &mut Option<QuotaSnapshot>,
    claude_rekeys: &mut Vec<(String, String)>,
) -> CommandResult<()> {
    let mut recorded = Vec::new();
    let mut merge_changed = false;
    let mut plan_changed = false;
    let mut identity_changed = false;
    if !snapshots.is_empty() || !claude_rekeys.is_empty() {
        let mut identity_revision = if claude_rekeys.is_empty() {
            None
        } else {
            Some(match state.claude_identity_revision.try_lock() {
                Ok(revision) => revision,
                Err(TryLockError::WouldBlock) => return Err(WRITER_BUSY.into()),
                Err(TryLockError::Poisoned(_)) => return Err("Claude identity unavailable".into()),
            })
        };
        let mut writer = match state.writer.try_lock() {
            Ok(writer) => writer,
            Err(TryLockError::WouldBlock) => return Err(WRITER_BUSY.into()),
            Err(TryLockError::Poisoned(_)) => return Err("Local database unavailable".into()),
        };
        if let Some(revision) = &mut identity_revision {
            apply_claude_rekeys(state, &mut writer, revision, claude_rekeys)?;
            identity_changed = true;
        }
        for mut snapshot in snapshots.drain(..) {
            let api_key = snapshot.provider_id.is_some();
            let rollout = snapshot.source == QuotaSource::SessionLog;
            if rollout && snapshot.harness == Harness::Codex && snapshot.account_key == "default" {
                let accounts = writer
                    .codex_rollout_accounts()
                    .map_err(crate::state::store_error)?;
                if let Some(key) = accounts.key_at(snapshot.fetched_ms) {
                    snapshot.account_key = key.into();
                }
            }
            if rollout && last_rollout.as_ref() == Some(&snapshot) {
                continue;
            }
            // On restart we may already have recorded this observation under a newer account head.
            if rollout
                && last_rollout.is_none()
                && writer
                    .quota_history(snapshot.harness, &snapshot.account_key, snapshot.fetched_ms)
                    .is_ok_and(|history| history.contains(&snapshot))
            {
                *last_rollout = Some(snapshot);
                continue;
            }
            let harness = snapshot.harness;
            let history_key = snapshot.account_key.clone();
            let fetched_ms = snapshot.fetched_ms;
            let rollout_snapshot = rollout.then(|| snapshot.clone());
            match record_snapshot(&mut writer, snapshot) {
                Ok((stored, changed, identity_changed)) => {
                    merge_changed |= changed;
                    plan_changed |= identity_changed;
                    if rollout {
                        *last_rollout = rollout_snapshot;
                    }
                    if stored {
                        recorded.push((harness, history_key, fetched_ms, api_key));
                    }
                }
                Err(_) => log::warn!("Could not store a quota snapshot"),
            }
        }
    }
    let recorded_any = !recorded.is_empty();
    if merge_changed || plan_changed {
        let _ = state.sync.send(crate::sync::Request::QuotaPlansChanged);
    }
    if recorded_any || merge_changed {
        state.devices.notify_changed();
        state.subscription_usage.invalidate();
        for (harness, history_key, fetched_ms, api_key) in recorded {
            if harness == Harness::Codex && !api_key {
                state.subscription_usage.invalidate_codex_quotas();
            } else {
                state
                    .subscription_usage
                    .invalidate_quota_history(harness, history_key, fetched_ms);
            }
        }
        state.invalidate_live();
    }
    if recorded_any {
        let _ = state.sync.send(crate::sync::Request::QuotaSharesPending);
    }
    if identity_changed || recorded_any || merge_changed {
        let _cpu = crate::cpu::measure("event_emit");
        let _ = app.emit(QUOTA_UPDATED, ());
    }
    Ok(())
}

pub(super) fn apply_claude_rekeys(
    state: &AppState,
    writer: &mut Store,
    revision: &mut u64,
    pending: &mut Vec<(String, String)>,
) -> CommandResult<()> {
    while let Some((provisional, real)) = pending.last() {
        let moved = writer
            .rekey_claude_account(provisional, real)
            .map_err(store_error)?;
        if moved.quotas != 0 {
            for key in [provisional, real] {
                state.subscription_usage.invalidate_quota_history(
                    Harness::Claude,
                    key.clone(),
                    i64::MIN,
                );
            }
        }
        if moved.plans != 0 || moved.quotas != 0 || moved.logins != 0 {
            state.invalidate_usage();
        }
        // A verified identity can change the live login even with no rows to move.
        *revision = revision.wrapping_add(1);
        let _ = state.sync.send(crate::sync::Request::ClaudeProfileResolved);
        pending.pop();
    }
    Ok(())
}

// The provider-state write also reports this via AppState::lock_writer.
const WRITER_BUSY: &str = "Local database unavailable or busy";
const MIN_INTERVAL: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(300);

#[derive(Clone, PartialEq, Eq, Hash)]
enum Account {
    Official(Harness, String),
    ApiKey(String),
}

impl Account {
    fn of(snapshot: &QuotaSnapshot) -> Self {
        if snapshot.provider_id.is_some() {
            Self::ApiKey(snapshot.account_key.clone())
        } else {
            Self::Official(snapshot.harness, snapshot.account_key.clone())
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Window {
    kind: QuotaWindowKind,
    label: String,
    scope: Option<String>,
    reset: Option<i64>,
}

struct Burn {
    window: Window,
    remaining: f64,
    rate: f64,
}

impl Burn {
    fn from_view(view: &QuotaView, now: i64) -> Option<Self> {
        let (window, forecast) = view
            .snapshot
            .windows
            .iter()
            .zip(&view.forecasts)
            .filter(|(window, _)| window.resets_at_ms.is_none_or(|reset| reset >= now))
            .max_by(|(a, _), (b, _)| a.used_percent.total_cmp(&b.used_percent))?;
        let rate = forecast.rate_pct_per_hour;
        (rate.is_finite() && rate >= 0.0).then(|| Self {
            window: Window {
                kind: window.kind.clone(),
                label: window.label.clone(),
                scope: window.scope.clone(),
                reset: window.resets_at_ms,
            },
            remaining: (100.0 - window.used_percent).clamp(0.0, 100.0),
            rate,
        })
    }

    fn interval(&self, base: Duration) -> Duration {
        if self.rate <= 0.0 {
            return base;
        }
        let seconds = self.remaining / self.rate * 900.0;
        Duration::from_secs_f64(seconds.clamp(MIN_INTERVAL.as_secs_f64(), base.as_secs_f64()))
    }
}

enum Deadline {
    Success {
        at: Instant,
        burn: Option<Burn>,
    },
    Failure {
        until: Instant,
        failures: u32,
        retry_after: bool,
        burn: Option<Burn>,
    },
}

impl Deadline {
    fn due(&self, key: &Account, base: Duration) -> Instant {
        match self {
            Self::Success { at, .. } if matches!(key, Account::Official(Harness::Claude, _)) => {
                *at + base.max(CLAUDE_CLI_INTERVAL)
            }
            Self::Success { at, burn } => {
                *at + burn.as_ref().map_or(base, |burn| burn.interval(base))
            }
            Self::Failure { until, .. } => *until,
        }
    }

    fn cooldown(&self, now: Instant) -> Option<Duration> {
        match self {
            Self::Failure {
                until,
                retry_after: true,
                ..
            } if *until > now => Some(*until - now),
            _ => None,
        }
    }

    fn burn(&self) -> Option<&Burn> {
        match self {
            Self::Success { burn, .. } | Self::Failure { burn, .. } => burn.as_ref(),
        }
    }
}

struct Schedule {
    base: Duration,
    accounts: HashMap<Account, Deadline>,
    active: HashSet<Account>,
    stale_until: HashMap<Account, Instant>,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            base: MAX_BACKOFF,
            accounts: HashMap::new(),
            active: HashSet::new(),
            stale_until: HashMap::new(),
        }
    }
}

impl Schedule {
    fn next_due(&self) -> Option<Instant> {
        self.active
            .iter()
            .filter_map(|key| {
                self.accounts
                    .get(key)
                    .map(|deadline| deadline.due(key, self.base))
                    .into_iter()
                    .chain(self.stale_until.get(key).copied())
                    .max()
            })
            .min()
    }

    fn select(&mut self, key: Account, automatic: bool, manual: bool, now: Instant) -> bool {
        let ready = self.ready(&key, manual, now);
        if automatic {
            self.active.insert(key);
        }
        ready
    }

    fn ready(&self, key: &Account, manual: bool, now: Instant) -> bool {
        self.stale_until.get(key).is_none_or(|until| *until <= now)
            && self.accounts.get(key).is_none_or(|deadline| {
                deadline.cooldown(now).is_none() && (manual || deadline.due(key, self.base) <= now)
            })
    }

    fn ready_hidden(&self, key: &Account, now: Instant) -> bool {
        self.stale_until.get(key).is_none_or(|until| *until <= now)
            && !matches!(self.accounts.get(key), Some(Deadline::Failure { until, .. }) if *until > now)
    }

    fn success(&mut self, key: Account, now: Instant, mut burn: Option<Burn>) {
        self.stale_until.remove(&key);
        if let Some(old) = self.accounts.get(&key).and_then(Deadline::burn) {
            if let Some(new) = burn
                .as_mut()
                .filter(|new| new.window == old.window && new.rate < old.rate)
            {
                // Incorporate a quarter of the slowdown per observation. A faster rate takes effect immediately.
                new.rate += (old.rate - new.rate) * 0.75;
            }
        }
        let next = Deadline::Success { at: now, burn };
        log::debug!(
            "Quota success scheduled in {:.3}s",
            (next.due(&key, self.base) - now).as_secs_f64()
        );
        self.accounts.insert(key, next);
    }

    fn failure(&mut self, key: Account, now: Instant, retry_after: Option<Duration>, jitter: f64) {
        let (failures, burn) = match self.accounts.remove(&key) {
            Some(Deadline::Failure { failures, burn, .. }) => ((failures + 1).min(7), burn),
            Some(Deadline::Success { burn, .. }) => (1, burn),
            None => (1, None),
        };
        let delay = retry_after
            .map(|delay| {
                delay
                    .min(MAX_RETRY_AFTER)
                    .mul_f64(jitter)
                    .min(MAX_RETRY_AFTER)
            })
            .filter(|delay| !delay.is_zero())
            .unwrap_or_else(|| Duration::from_secs(5 << (failures - 1)).min(MAX_BACKOFF));
        let delay = if matches!(key, Account::Official(Harness::Claude, _)) {
            delay.max(CLAUDE_CLI_INTERVAL)
        } else {
            delay
        };
        log::debug!("Quota retry scheduled in {:.3}s", delay.as_secs_f64());
        self.accounts.insert(
            key,
            Deadline::Failure {
                until: now + delay,
                failures,
                retry_after: retry_after.is_some_and(|delay| !delay.is_zero()),
                burn,
            },
        );
    }

    fn notice(&self, key: &Account, now: Instant) -> Option<String> {
        let remaining = self.accounts.get(key)?.cooldown(now)?;
        let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0);
        Some(format!("rate limited, try in {seconds} s"))
    }
}

#[derive(Default)]
pub(super) struct Scheduler {
    official: Vec<Box<dyn NetworkQuotaProvider>>,
    claude: Vec<(ClaudeApi, Option<(String, String)>)>,
    antigravity: Option<Box<dyn NetworkQuotaProvider>>,
    subprocess: subprocess::Schedule,
    subprocess_automatic: bool,
    offline: tokencup_quota::CodexRollout,
    last_rollout: Option<QuotaSnapshot>,
    pending_snapshots: Vec<QuotaSnapshot>,
    pending_claude_rekeys: Vec<(String, String)>,
    pending_state: Option<(ProviderData, ProviderData)>,
    schedule: Schedule,
    response_accounts: HashMap<Account, Account>,
    hidden: hidden::Schedule,
}

impl Scheduler {
    #[cfg(all(test, windows))]
    pub(crate) fn offline_fixture(home: &std::path::Path) -> Self {
        Self {
            offline: tokencup_quota::CodexRollout::new(home),
            ..Self::default()
        }
    }

    #[cfg(all(test, windows))]
    pub(crate) fn poll_offline_fixture<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        state: &AppState,
    ) {
        self.offline(app, state);
    }

    fn refresh_stale(&mut self, state: &AppState) -> CommandResult<()> {
        let entries = read_ctx(&state.db, |ctx| {
            state.subscription_usage.stale_fetch_states(ctx)
        })?;
        let now = Instant::now();
        let wall = now_ms();
        let stale = &mut self.schedule.stale_until;
        stale.clear();
        for entry in entries {
            let age =
                Duration::from_millis(wall.saturating_sub(entry.last_attempt_ms).max(0) as u64);
            if age < STALE_RETRY_INTERVAL {
                let key = if entry.api_key {
                    Account::ApiKey(entry.account_key)
                } else {
                    Account::Official(entry.harness, entry.account_key)
                };
                stale.insert(key, now + (STALE_RETRY_INTERVAL - age));
            }
        }
        for (request, response) in &self.response_accounts {
            if let Some(until) = stale.get(response).copied() {
                stale.insert(request.clone(), until);
            }
        }
        self.subprocess.stale_until = self.subprocess.account.as_ref().and_then(|key| {
            stale
                .get(&Account::Official(Harness::Antigravity, key.clone()))
                .copied()
        });
        Ok(())
    }

    fn subprocess_enabled(&self, prefs: &AppSettings, pass: Pass) -> bool {
        self.antigravity
            .as_deref()
            .is_some_and(|provider| enabled(provider, prefs, pass))
    }

    fn load_subprocess_mode(&mut self, reader: &Store) {
        self.subprocess_automatic = self.antigravity.is_some()
            && tokencup_insights::settings::load(reader)
                .is_ok_and(|prefs| self.subprocess_enabled(&prefs, Pass::Poll));
    }

    fn run_subprocess(&mut self, visible: bool, manual: bool) -> bool {
        let Some(provider) = &self.antigravity else {
            return false;
        };
        if let Some(snapshot) = self.subprocess.run(Instant::now(), visible, manual, || {
            let attempt = provider
                .fetch_selected(&mut |key| {
                    self.schedule.ready(
                        &Account::Official(Harness::Antigravity, key.into()),
                        true,
                        Instant::now(),
                    )
                })
                .into_iter()
                .next()?;
            Some((attempt.completed_at, attempt.snapshot))
        }) {
            self.hidden.reading(&snapshot, Instant::now());
            self.pending_snapshots.push(snapshot);
            true
        } else {
            false
        }
    }

    fn offline<R: Runtime>(&mut self, app: &AppHandle<R>, state: &AppState) {
        let _cpu = crate::cpu::measure("offline_quota");
        if self.offline.is_available() {
            match self.offline.fetch() {
                Ok(snapshots) => {
                    for snapshot in snapshots {
                        if !self.pending_snapshots.contains(&snapshot) {
                            self.pending_snapshots.push(snapshot);
                        }
                    }
                }
                Err(_) => log::warn!("Could not read offline quotas"),
            }
        }
        if let Err(error) = self.flush_snapshots(app, state) {
            log_poll_failure(&error);
        }
    }

    fn flush_snapshots<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        state: &AppState,
    ) -> CommandResult<()> {
        record_snapshots(
            app,
            state,
            &mut self.pending_snapshots,
            &mut self.last_rollout,
            &mut self.pending_claude_rekeys,
        )
    }

    fn save_state<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        state: &AppState,
        reader: &Store,
        before: ProviderData,
        data: ProviderData,
        return_configs: bool,
    ) -> CommandResult<Vec<ProviderConfig>> {
        let changes = (before.states != data.states).then(|| ProviderData {
            states: data.states.clone(),
            ..ProviderData::default()
        });
        let result =
            crate::providers::save_refresh(app, state, reader, &before, data, return_configs);
        if result.as_ref().is_err_and(|error| error == WRITER_BUSY) {
            self.pending_state = changes.map(|data| (before, data));
        }
        result
    }

    fn flush_pending<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        state: &AppState,
        reader: &Store,
    ) -> CommandResult<()> {
        self.flush_snapshots(app, state)?;
        if let Some((before, data)) = self.pending_state.take() {
            self.save_state(app, state, reader, before, data, false)?;
        }
        Ok(())
    }

    fn has_pending(&self) -> bool {
        !self.pending_snapshots.is_empty()
            || !self.pending_claude_rekeys.is_empty()
            || self.pending_state.is_some()
    }

    pub(super) fn refresh<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        state: &AppState,
        reader: &Store,
        mode: FetchMode<'_>,
    ) -> CommandResult<Vec<ProviderConfig>> {
        self.flush_pending(app, state, reader)?;
        let (prefs, before) = crate::providers::load_for_poll(state, reader)?;
        self.refresh_stale(state)?;
        self.subprocess_automatic = self.subprocess_enabled(&prefs, Pass::Poll);
        let base = Duration::from_secs(u64::from(prefs.quota_poll_minutes.max(1)) * 60);
        if self.schedule.base != base {
            log::debug!("Quota base interval changed to {}s", base.as_secs());
            self.schedule.base = base;
        }
        let mut data = ProviderData {
            manual: before.manual.clone(),
            states: before.states.clone(),
            auto_domestic: before.auto_domestic,
        };
        let manual = !mode.automatic();
        let hidden = match mode {
            FetchMode::Hidden(harnesses) => Some(harnesses),
            _ => None,
        };
        let now = Instant::now();
        if let Some(harnesses) = hidden {
            for &harness in harnesses {
                self.hidden.attempted(harness, now);
            }
            if harnesses.contains(&Harness::Antigravity)
                && self.subprocess_automatic
                && self.subprocess.stale_until.is_none_or(|until| until <= now)
            {
                self.run_subprocess(true, true);
            }
        }
        if matches!(mode, FetchMode::Refresh) && self.subprocess_enabled(&prefs, Pass::Manual) {
            self.run_subprocess(state.is_usage_visible(), true);
        }
        if matches!(mode, FetchMode::Poll) {
            self.schedule.active.clear();
        }
        let api =
            crate::providers::fetch(state, &prefs, &mut data, mode, |key, automatic, matched| {
                let key = Account::ApiKey(key.into());
                if hidden.is_some() {
                    return self.schedule.ready_hidden(&key, now);
                }
                if matched == AccountMatch::Hint && self.schedule.ready(&key, manual, now) {
                    return true;
                }
                self.schedule.select(key, automatic, manual, now)
            });
        let official = match mode {
            FetchMode::Sync(ids) => crate::providers::configs(state, &prefs, &data)
                .into_iter()
                .filter(|config| {
                    config.quota_supported
                        && config.kind.as_deref() == Some("official_login")
                        && ids.is_none_or(|ids| ids.contains(&config.id))
                })
                .filter_map(|config| config.app)
                .collect(),
            FetchMode::Hidden(harnesses) => harnesses.iter().copied().collect(),
            _ => Harness::ALL.into_iter().collect::<HashSet<_>>(),
        };
        if matches!(mode, FetchMode::Sync(_))
            && official.contains(&Harness::Antigravity)
            && self.subprocess_enabled(&prefs, Pass::Manual)
        {
            self.run_subprocess(state.is_usage_visible(), true);
        }
        let mut attempted: Vec<_> = api
            .into_iter()
            .map(|attempt| (Account::of(&attempt.snapshot), attempt))
            .collect();
        let mut seen = HashSet::new();
        let providers = self
            .official
            .iter()
            .map(|provider| (provider.as_ref(), None))
            .chain(self.claude.iter_mut().map(|(provider, resolved)| {
                (
                    provider as &dyn NetworkQuotaProvider,
                    Some((&*provider, resolved)),
                )
            }));
        for (provider, claude) in providers {
            let harness = provider.harness();
            let pass = if manual { Pass::Manual } else { Pass::Poll };
            if !official.contains(&harness) || !enabled(provider, &prefs, pass) {
                continue;
            }
            let automatic = network_mode(harness, &prefs) == NetworkMode::Auto;
            let mut selected = Vec::new();
            let mut select = |id: &str| {
                let key = Account::Official(harness, id.into());
                let ready = seen.insert(key.clone())
                    && if hidden.is_some() {
                        self.schedule.ready_hidden(&key, now)
                    } else {
                        self.schedule.select(key.clone(), automatic, manual, now)
                    };
                if ready {
                    selected.push(key);
                    true
                } else {
                    false
                }
            };
            let results = if let Some((claude, previous)) = claude {
                // Visibility may have changed while another provider was waiting on I/O.
                if hidden.is_some() || !state.is_usage_visible() {
                    continue;
                }
                let results = claude.fetch_while_enabled(&mut select, manual, || {
                    state.is_usage_visible()
                        && state
                            .cached_settings(reader)
                            .is_ok_and(|current| enabled(claude, &current, pass))
                });
                let resolved = claude.resolved_keys();
                if *previous != resolved {
                    self.pending_claude_rekeys.extend(resolved.clone());
                    *previous = resolved;
                }
                results
            } else {
                provider.fetch_selected(&mut select)
            };
            attempted.extend(selected.into_iter().zip(results));
        }
        self.pending_snapshots.extend(
            attempted
                .iter()
                .map(|(_, attempt)| attempt.snapshot.clone()),
        );
        let snapshots = self.flush_snapshots(app, state);
        let configs = self.save_state(
            app,
            state,
            reader,
            before,
            data,
            matches!(mode, FetchMode::Sync(_)),
        );
        self.apply_attempts(state, attempted);
        snapshots?;
        let mut configs = configs?;
        if manual {
            let now = Instant::now();
            for config in &mut configs {
                if let Some(key) = &config.account_key {
                    if let Some(notice) = self.schedule.notice(&Account::ApiKey(key.clone()), now) {
                        config.last_error = Some(notice);
                    }
                } else if config.kind.as_deref() == Some("official_login") {
                    if let Some(notice) = self.schedule.accounts.keys().find_map(|key| match key {
                        Account::Official(harness, _) if Some(*harness) == config.app => {
                            self.schedule.notice(key, now)
                        }
                        _ => None,
                    }) {
                        config.last_error = Some(notice);
                    }
                }
            }
        }
        Ok(configs)
    }

    fn apply_attempts(&mut self, state: &AppState, attempts: Vec<(Account, QuotaAttempt)>) {
        let views = if attempts
            .iter()
            .any(|(_, attempt)| attempt.snapshot.error.is_none())
        {
            read_ctx(&state.db, |ctx| state.subscription_usage.quotas(ctx)).unwrap_or_default()
        } else {
            Vec::new()
        };
        let wall_clock = now_ms();
        let random = RandomState::new();
        for (key, attempt) in attempts {
            let now = attempt.completed_at;
            self.hidden.reading(&attempt.snapshot, now);
            if attempt.snapshot.error.is_some() {
                let jitter = 0.9 + 0.2 * (random.hash_one(&key) as f64 / u64::MAX as f64);
                self.schedule.failure(key, now, attempt.retry_after, jitter);
            } else {
                let account = Account::of(&attempt.snapshot);
                // Some official sources learn the account identity only after a successful response.
                if account != key {
                    self.response_accounts.insert(key.clone(), account.clone());
                }
                let burn = views
                    .iter()
                    .find(|view| Account::of(&view.snapshot) == account)
                    .and_then(|view| Burn::from_view(view, wall_clock));
                self.schedule.success(key, now, burn);
            }
        }
    }

    pub(super) fn views(&self, state: &AppState) -> CommandResult<Vec<QuotaView>> {
        let mut views = read_ctx(&state.db, |ctx| state.subscription_usage.quotas(ctx))?;
        let now = Instant::now();
        for view in &mut views {
            let account = Account::of(&view.snapshot);
            if let Some(notice) = self.schedule.notice(&account, now).or_else(|| {
                self.response_accounts
                    .iter()
                    .filter(|(_, response)| **response == account)
                    .find_map(|(request, _)| self.schedule.notice(request, now))
            }) {
                view.last_error = Some(notice);
            }
        }
        Ok(views)
    }
}

fn log_poll_failure(error: &str) {
    if error == WRITER_BUSY {
        log::debug!("Quota writer busy, retrying at the next slot");
    } else {
        log::warn!("Could not update quota polling state");
    }
}

pub fn run<R: Runtime>(app: AppHandle<R>, requests: Receiver<Request>) {
    let state = app.state::<AppState>();
    let Ok(reader) = Store::open_read_only(&state.db) else {
        log::warn!("Quota polling could not open the database");
        return;
    };
    let mut official = tokencup_quota::network_providers();
    let antigravity = official
        .iter()
        .position(|provider| provider.harness() == Harness::Antigravity)
        .map(|index| official.remove(index))
        .filter(|provider| provider.is_available());
    official.retain(|provider| provider.harness() != Harness::Claude);
    let mut scheduler = Scheduler {
        official,
        claude: ClaudeApi::configured().map(|api| (api, None)).collect(),
        antigravity,
        ..Scheduler::default()
    };
    if let Ok(snapshots) = reader.latest_quota_per_account() {
        let now = Instant::now();
        let wall = now_ms();
        if scheduler.antigravity.is_some() {
            if let Some(latest) = snapshots
                .iter()
                .filter(|snapshot| is_antigravity_cli(snapshot))
                .max_by_key(|snapshot| snapshot.fetched_ms)
            {
                scheduler.subprocess.restore(latest, now, wall);
            }
        }
        let mut harnesses = HashSet::new();
        for snapshot in snapshots
            .iter()
            .filter(|entry| entry.source != QuotaSource::SessionLog)
        {
            scheduler.hidden.restore(snapshot, now, wall);
            harnesses.insert(snapshot.harness);
        }
        for harness in harnesses {
            if let Ok(Some(last)) = reader.last_harness_event_ms(harness, wall) {
                scheduler.hidden.collected(harness, last);
            }
        }
    }
    scheduler.load_subprocess_mode(&reader);
    let mut visible = state.is_usage_visible();
    let mut discover = true;
    let mut first = true;
    let mut retry_discovery = None;
    loop {
        let http_due = retry_discovery.or_else(|| scheduler.schedule.next_due());
        let now = Instant::now();
        let cli_due = scheduler.subprocess_automatic.then(|| {
            scheduler
                .subprocess
                .due(now)
                .max(retry_discovery.unwrap_or(now))
        });
        let due = if visible {
            http_due.into_iter().chain(cli_due).min()
        } else {
            let poll = scheduler
                .hidden
                .deadlines(now, now_ms())
                .map(|(_, at)| at.max(retry_discovery.unwrap_or(now)))
                .min();
            let write = retry_discovery.filter(|_| scheduler.has_pending());
            poll.into_iter().chain(write).min()
        };
        let request = if first {
            first = false;
            Some(Request::Offline)
        } else if let Some(due) = due {
            match requests.recv_timeout(due.saturating_duration_since(Instant::now())) {
                Ok(request) => Some(request),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match requests.recv() {
                Ok(request) => Some(request),
                Err(_) => break,
            }
        };
        let _cpu = crate::cpu::measure("quota_scheduler");
        let mut offline = false;
        let mut page_opened = false;
        let mut replies = Vec::new();
        let mut syncs = Vec::new();
        let mut collected = HashSet::new();
        for request in request.into_iter().chain(requests.try_iter()).take(256) {
            match request {
                Request::Refresh(reply) if !reply.is_closed() => replies.push(reply),
                Request::SyncProviders(ids, reply) if !reply.is_closed() => {
                    syncs.push((ids, reply))
                }
                Request::Refresh(_) | Request::SyncProviders(_, _) => {}
                Request::SettingsChanged => {
                    discover = true;
                    retry_discovery = None;
                    scheduler.load_subprocess_mode(&reader);
                }
                Request::UsageCollected(harness, at) => {
                    scheduler.subprocess.collected(harness, at);
                    collected.insert(harness);
                }
                Request::QuotasPageOpened => page_opened = true,
                Request::Shutdown => return,
                Request::VisibilityChanged => {}
                Request::Offline => {
                    offline = true;
                    discover |= http_due.is_none();
                }
            }
        }
        if !collected.is_empty() {
            let wall = now_ms();
            for harness in collected {
                if let Ok(Some(last)) = reader.last_harness_event_ms(harness, wall) {
                    scheduler.hidden.collected(harness, last);
                }
            }
        }

        if offline || !replies.is_empty() {
            scheduler.offline(&app, &state);
        }
        if !replies.is_empty() {
            let result = scheduler
                .refresh(&app, &state, &reader, FetchMode::Refresh)
                .and_then(|_| scheduler.views(&state));
            for reply in replies {
                let _ = reply.send(result.clone());
            }
        }
        for (ids, reply) in syncs {
            if !reply.is_closed() {
                let result =
                    scheduler.refresh(&app, &state, &reader, FetchMode::Sync(ids.as_deref()));
                let _ = reply.send(result);
                discover = true;
            }
        }

        let now = Instant::now();
        if page_opened && scheduler.subprocess_automatic {
            scheduler.subprocess.page_opened(now);
        }
        let elapsed = http_due.is_some_and(|due| due <= now);
        let subprocess_due = scheduler.subprocess_automatic
            && retry_discovery.is_none_or(|retry| retry <= now)
            && scheduler.subprocess.due(now) <= now;
        let next_visible = state.is_usage_visible();
        discover |= next_visible && !visible;
        visible = next_visible;
        if visible && subprocess_due {
            match scheduler.refresh_stale(&state) {
                Ok(()) => {
                    if scheduler.run_subprocess(visible, false) {
                        if let Err(error) = scheduler.flush_snapshots(&app, &state) {
                            log_poll_failure(&error);
                        }
                    }
                }
                Err(error) => {
                    log_poll_failure(&error);
                    retry_discovery = Some(now + Duration::from_secs(5));
                }
            }
        }
        if visible && (discover || elapsed) {
            discover = false;
            retry_discovery = None;
            if let Err(error) = scheduler.refresh(&app, &state, &reader, FetchMode::Poll) {
                log_poll_failure(&error);
                retry_discovery = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        if !visible && retry_discovery.is_none_or(|retry| retry <= now) {
            let due: Vec<_> = scheduler
                .hidden
                .deadlines(now, now_ms())
                .filter_map(|(harness, at)| (at <= now).then_some(harness))
                .collect();
            retry_discovery = None;
            let result = if !due.is_empty() {
                scheduler
                    .refresh(&app, &state, &reader, FetchMode::Hidden(&due))
                    .map(|_| ())
            } else if scheduler.has_pending() {
                scheduler.flush_pending(&app, &state, &reader)
            } else {
                Ok(())
            };
            if let Err(error) = result {
                log_poll_failure(&error);
                retry_discovery = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        if retry_discovery.is_none() && scheduler.has_pending() {
            retry_discovery = Some(Instant::now() + Duration::from_secs(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use tokencup_model::{ModelResult, QuotaSnapshot, QuotaWindow, QuotaWindowKind};

    use super::*;

    struct Provider {
        harness: Harness,
        network: bool,
        available: bool,
    }

    impl QuotaProvider for Provider {
        fn harness(&self) -> Harness {
            self.harness
        }
        fn is_available(&self) -> bool {
            self.available
        }
        fn uses_network(&self) -> bool {
            self.network
        }
        fn fetch(&self) -> ModelResult<Vec<QuotaSnapshot>> {
            unreachable!()
        }
    }

    #[test]
    fn records_changes_and_heartbeats_independently_for_each_source() {
        let mut writer = Store::open_in_memory().unwrap();
        let mut snapshot = QuotaSnapshot {
            harness: Harness::Codex,
            account_key: "fixture".into(),
            account_label: None,
            vendor: None,
            provider_id: None,
            plan: None,
            source: QuotaSource::SessionLog,
            fetched_ms: 0,
            windows: vec![QuotaWindow {
                kind: QuotaWindowKind::Weekly,
                label: "Weekly".into(),
                used_percent: 26.0,
                resets_at_ms: None,
                window_minutes: Some(10080),
                scope: None,
            }],
            credits_usd: None,
            error: None,
        };
        assert!(record_snapshot(&mut writer, snapshot.clone()).unwrap().0);
        snapshot.fetched_ms = HEARTBEAT_MS - 1;
        assert!(!record_snapshot(&mut writer, snapshot.clone()).unwrap().0);
        snapshot.fetched_ms = HEARTBEAT_MS;
        assert!(record_snapshot(&mut writer, snapshot.clone()).unwrap().0);
        let same_heartbeat = snapshot.clone();
        snapshot.fetched_ms += 1;
        snapshot.windows[0].used_percent = 27.0;
        assert!(record_snapshot(&mut writer, snapshot.clone()).unwrap().0);
        assert!(!record_snapshot(&mut writer, same_heartbeat).unwrap().0);
        snapshot.source = QuotaSource::Api;
        assert!(record_snapshot(&mut writer, snapshot.clone()).unwrap().0);
        snapshot.fetched_ms += 1;
        snapshot.plan = Some("fixture plan".into());
        assert!(record_snapshot(&mut writer, snapshot.clone()).unwrap().0);
        snapshot.fetched_ms += 1;
        snapshot.error = Some("fixture error".into());
        assert!(record_snapshot(&mut writer, snapshot.clone()).unwrap().0);
        snapshot.fetched_ms += 1;
        assert!(!record_snapshot(&mut writer, snapshot.clone()).unwrap().0);
        snapshot.error = None;
        assert!(record_snapshot(&mut writer, snapshot.clone()).unwrap().0);
        snapshot.credits_usd = Some(5.0);
        assert!(record_snapshot(&mut writer, snapshot.clone()).unwrap().0);
        snapshot.harness = Harness::Antigravity;
        snapshot.source = QuotaSource::Cli;
        snapshot.credits_usd = None;
        assert!(record_snapshot(&mut writer, snapshot.clone()).unwrap().0);
        snapshot.fetched_ms += 5 * 60 * 1_000;
        assert!(record_snapshot(&mut writer, snapshot).unwrap().0);
    }

    fn burn(rate: f64) -> Burn {
        Burn {
            window: Window {
                kind: QuotaWindowKind::FiveHour,
                label: "5h".into(),
                scope: None,
                reset: None,
            },
            remaining: 10.0,
            rate,
        }
    }

    #[test]
    fn fake_eight_hour_day_polls_each_due_account_independently() {
        use std::time::Duration;
        let start = Instant::now();
        let end = start + Duration::from_secs(8 * 3600);
        let idle = Account::ApiKey("idle".into());
        let busy = Account::ApiKey("busy".into());
        let mut schedule = Schedule::default();
        let mut counts = [0; 2];
        let mut now = start;
        while now < end {
            for (index, key) in [&idle, &busy].into_iter().enumerate() {
                if schedule.select(key.clone(), true, false, now) {
                    schedule.success(key.clone(), now, Some(burn([0.0, 160.0][index])));
                    counts[index] += 1;
                }
            }
            now = schedule.next_due().unwrap();
        }
        let fixed = (end - start).as_secs() / MAX_BACKOFF.as_secs();
        assert_eq!(([fixed; 2], counts), ([96, 96], [96, 480]));
        println!("{} {} {} {}", fixed, counts[0], fixed, counts[1]);
    }

    #[test]
    fn faster_burn_applies_immediately_and_slower_burn_decays() {
        let now = Instant::now();
        let mut schedule = Schedule::default();
        let key = Account::ApiKey("fixture".into());
        assert!(schedule.select(key.clone(), true, false, now));
        schedule.success(key.clone(), now, None);
        assert_eq!(schedule.next_due(), Some(now + MAX_BACKOFF));
        schedule.success(key.clone(), now, Some(burn(90.0)));
        assert_eq!(schedule.next_due(), Some(now + Duration::from_secs(100)));
        schedule.success(key.clone(), now, Some(burn(180.0)));
        assert_eq!(schedule.next_due(), Some(now + MIN_INTERVAL));
        schedule.success(key.clone(), now, Some(burn(40.0)));
        let slowed = schedule.next_due().unwrap() - now;
        assert!(slowed > MIN_INTERVAL && slowed < Duration::from_secs(100));
        schedule.success(key, now, None);
        assert_eq!(schedule.next_due(), Some(now + MAX_BACKOFF));
    }

    #[test]
    fn retry_after_blocks_manual_and_automatic_until_the_jittered_deadline() {
        let start = Instant::now();
        let key = Account::ApiKey("fixture".into());
        for (jitter, seconds) in [(0.9, 108), (1.0, 120), (1.1, 132)] {
            let mut schedule = Schedule::default();
            assert!(schedule.select(key.clone(), true, false, start));
            schedule.failure(key.clone(), start, Some(Duration::from_secs(120)), jitter);
            let due = start + Duration::from_secs(seconds);
            let before = due - Duration::from_millis(1);
            assert_eq!(schedule.next_due(), Some(due));
            assert!(!schedule.select(key.clone(), true, false, before));
            assert!(!schedule.select(key.clone(), true, true, before));
            assert_eq!(
                schedule.notice(&key, before).as_deref(),
                Some("rate limited, try in 1 s")
            );
            assert!(schedule.select(key.clone(), true, true, due));
            assert!(schedule.select(key.clone(), true, false, due));
            assert!(schedule.notice(&key, due).is_none());
        }
        let mut schedule = Schedule::default();
        assert!(schedule.select(key.clone(), true, false, start));
        schedule.failure(key, start, Some(Duration::from_secs(7200)), 1.1);
        assert_eq!(schedule.next_due(), Some(start + MAX_RETRY_AFTER));
    }

    #[test]
    fn exponential_backoff_is_bounded_and_success_resets_it() {
        let mut now = Instant::now();
        let key = Account::ApiKey("fixture".into());
        let mut schedule = Schedule::default();
        assert!(schedule.select(key.clone(), true, false, now));
        for seconds in [5, 10, 20, 40, 80, 160, 300, 300] {
            schedule.failure(key.clone(), now, None, 1.0);
            let due = now + Duration::from_secs(seconds);
            assert_eq!(schedule.next_due(), Some(due));
            assert!(!schedule.select(key.clone(), true, false, now));
            assert!(schedule.select(key.clone(), true, true, now));
            now = due;
        }
        schedule.success(key.clone(), now, None);
        assert_eq!(schedule.next_due(), Some(now + MAX_BACKOFF));
        schedule.failure(key, now, None, 1.0);
        assert_eq!(schedule.next_due(), Some(now + Duration::from_secs(5)));
    }

    #[test]
    fn stale_retry_floor_applies_to_manual_and_automatic_fetches() {
        let start = Instant::now();
        let key = Account::ApiKey("fixture".into());
        let mut schedule = Schedule::default();
        schedule.select(key.clone(), true, false, start);
        schedule.failure(key.clone(), start, None, 1.0);
        let due = start + STALE_RETRY_INTERVAL;
        schedule.stale_until.insert(key.clone(), due);
        assert_eq!(schedule.next_due(), Some(due));
        let before = due - Duration::from_millis(1);
        assert!(!schedule.select(key.clone(), true, false, before));
        assert!(!schedule.select(key.clone(), true, true, before));
        assert!(schedule.select(key.clone(), true, false, due));
        schedule.success(key.clone(), due, None);
        assert!(!schedule.stale_until.contains_key(&key));
        assert_eq!(schedule.next_due(), Some(due + MAX_BACKOFF));
    }

    #[test]
    fn claude_automatic_polls_respect_cli_budget_even_after_failure() {
        let now = Instant::now();
        let mut schedule = Schedule {
            base: MIN_INTERVAL,
            ..Default::default()
        };
        let account = Account::Official(Harness::Claude, "fixture".into());
        schedule.select(account.clone(), true, false, now);
        schedule.success(account.clone(), now, None);
        assert_eq!(schedule.next_due(), Some(now + CLAUDE_CLI_INTERVAL));
        assert!(!schedule.ready(&account, false, now + MIN_INTERVAL));
        assert!(schedule.ready(&account, true, now + MIN_INTERVAL));
        schedule.failure(account.clone(), now, None, 1.0);
        assert_eq!(schedule.next_due(), Some(now + CLAUDE_CLI_INTERVAL));
        assert!(schedule.ready(&account, false, now + CLAUDE_CLI_INTERVAL));
    }

    #[test]
    fn hidden_fetches_respect_backoff_and_can_read_before_the_visible_deadline() {
        let now = Instant::now();
        let mut schedule = Schedule::default();
        let account = Account::Official(Harness::Codex, "fixture".into());
        schedule.success(account.clone(), now, None);
        assert!(!schedule.ready(&account, false, now));
        assert!(schedule.ready_hidden(&account, now));
        schedule.failure(account.clone(), now, None, 1.0);
        assert!(!schedule.ready_hidden(&account, now + Duration::from_secs(4)));
        assert!(schedule.ready_hidden(&account, now + Duration::from_secs(5)));
        schedule.failure(account.clone(), now, Some(Duration::from_secs(1_800)), 1.0);
        assert!(!schedule.ready_hidden(&account, now + Duration::from_secs(900)));
        assert!(schedule.ready_hidden(&account, now + Duration::from_secs(1_800)));
    }

    #[test]
    fn repeated_fetches_supply_merge_evidence_without_extra_chart_points() {
        let mut writer = Store::open_in_memory().unwrap();
        for fetched_ms in [0, 60_000, 120_000] {
            for key in ["fixture-a", "fixture-b"] {
                let snapshot = QuotaSnapshot {
                    harness: Harness::Kimi,
                    account_key: key.into(),
                    account_label: None,
                    vendor: None,
                    provider_id: None,
                    plan: None,
                    source: QuotaSource::Api,
                    fetched_ms,
                    windows: vec![QuotaWindow {
                        kind: QuotaWindowKind::Weekly,
                        label: "Fixture weekly".into(),
                        used_percent: 25.0,
                        resets_at_ms: Some(10 * HEARTBEAT_MS),
                        window_minutes: None,
                        scope: None,
                    }],
                    credits_usd: None,
                    error: None,
                };
                let (stored, changed, _) = record_snapshot(&mut writer, snapshot).unwrap();
                assert_eq!(stored, fetched_ms == 0);
                assert_eq!(changed, fetched_ms == 120_000 && key == "fixture-b");
            }
        }
        assert_eq!(writer.quota_merge_groups().unwrap().len(), 1);
        assert_eq!(
            writer
                .quota_history(Harness::Kimi, "fixture-a", 0)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn network_rule_official_and_domestic_automatic_by_default() {
        let mut settings = tokencup_insights::settings::defaults();
        let provider = |harness, network| Provider {
            harness,
            network,
            available: true,
        };
        let offline = provider(Harness::Codex, false);
        let codex = provider(Harness::Codex, true);
        let kimi = provider(Harness::Kimi, true);
        let claude = provider(Harness::Claude, true);
        let antigravity = provider(Harness::Antigravity, true);
        let other = provider(Harness::Opencode, true);
        for provider in [&offline, &codex, &kimi, &claude, &antigravity] {
            for pass in [Pass::Poll, Pass::Manual] {
                assert!(enabled(provider, &settings, pass));
            }
        }
        assert!(!enabled(&other, &settings, Pass::Poll));
        assert!(enabled(&other, &settings, Pass::Manual));

        settings.quota_network_enabled.push(Harness::Claude);
        settings
            .quota_network_disabled
            .extend([Harness::Claude, Harness::Codex]);
        for pass in [Pass::Poll, Pass::Manual] {
            assert!(!enabled(&claude, &settings, pass));
            assert!(!enabled(&codex, &settings, pass));
            assert!(enabled(&offline, &settings, pass));
        }

        settings.quota_network_auto = false;
        settings.quota_network_disabled.clear();
        assert!(enabled(&claude, &settings, Pass::Poll));
        for provider in [&codex, &kimi, &antigravity] {
            assert!(!enabled(provider, &settings, Pass::Poll));
            assert!(enabled(provider, &settings, Pass::Manual));
        }
        let missing = Provider {
            available: false,
            ..provider(Harness::Kimi, true)
        };
        assert!(!enabled(&missing, &settings, Pass::Manual));
    }
}
