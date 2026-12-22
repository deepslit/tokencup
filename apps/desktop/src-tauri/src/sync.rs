use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokencup_collector::claude::ClaudeSource;
use tokencup_insights::settings::{self, ObservedPlan};
use tokencup_model::{
    AppSettings, Harness, ProviderConfig, ProviderOrigin, SyncStats, SyncStatus, UsageSource,
    UsageUpdated,
};
use tokencup_quota::providers::{
    AccountMatch, FetchMode, ManualProviders, OsKeychain, ProviderCatalog, ProviderData,
    ProviderSources, MANUAL_KEY,
};
#[cfg(test)]
use tokencup_quota::NetworkQuotaProvider;
use tokencup_quota::{
    AntigravityCli, ClaudeApi, CodexApi, CodexRollout, CodingPlan, OfficialLogin, PlanScanStats,
};
use tokencup_store::plans::{PlanObservation, PlanSource};
use tokencup_store::{sync_live_source, Store, StoreResult, SyncStorage};
use tokio::sync::oneshot;

use crate::state::{now_ms, AppState, CommandResult, QUOTA_UPDATED, USAGE_UPDATED};
use crate::{live_sessions, providers, quota};

mod history;
#[cfg(test)]
mod lifecycle_test;
#[cfg(all(test, windows))]
mod real_cpu_bench;
#[cfg(test)]
mod replay_hidden_test;
mod route_discovery;
#[cfg(test)]
mod startup_test;
#[cfg(all(test, windows))]
mod steady_bench;
mod watchdog;
mod watcher;
mod worker;
mod writer;

use watchdog::Watchdog;
use watcher::Watcher;
use worker::Workers;
use writer::SyncWriter;

const FULL_INTERVAL: Duration = Duration::from_secs(300);
const EMIT_INTERVAL: Duration = Duration::from_secs(1);
// Test handshakes can wait for a scheduled thread without relaxing latency assertions.
#[cfg(test)]
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

pub enum Request {
    Full(Option<oneshot::Sender<CommandResult<SyncStatus>>>),
    Changed(BTreeSet<Harness>),
    WatchPending,
    VisibilityChanged,
    ClaudeProfileResolved,
    QuotaPlansChanged,
    QuotaSharesPending,
    ProviderConfigChanged,
    PlanHistoryBackfilled,
    AccountRoutesChanged(BTreeSet<Harness>),
    CheckHistory,
    PricesRepriced,
    HistoryUsageChanged(usize),
    StartupProjectsChanged,
    Finished(Harness, Box<worker::Finished>),
    Shutdown,
}

#[derive(Default, PartialEq, Eq)]
enum Login {
    #[default]
    Unknown,
    SignedOut,
    Account(String),
}

impl From<io::Result<Option<String>>> for Login {
    fn from(account: io::Result<Option<String>>) -> Self {
        match account {
            Ok(Some(key)) => Self::Account(key),
            Ok(None) => Self::SignedOut,
            Err(_) => Self::Unknown,
        }
    }
}

type FileStamps = Vec<(PathBuf, Option<(SystemTime, u64)>)>;

fn file_stamps(paths: impl IntoIterator<Item = PathBuf>) -> io::Result<FileStamps> {
    paths
        .into_iter()
        .map(|path| {
            let modified = match std::fs::metadata(&path) {
                Ok(metadata) => Some((metadata.modified()?, metadata.len())),
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            Ok((path, modified))
        })
        .collect()
}

#[derive(Default)]
struct LoginProbe {
    stamps: Option<FileStamps>,
    login: Login,
    official: Option<OfficialLogin>,
    observed_ms: i64,
    claude_boundary: Option<(String, i64)>,
    dirty: bool,
}

impl LoginProbe {
    fn update(&mut self, stamps: FileStamps, observe: impl FnOnce() -> Login) {
        if self.stamps.as_ref() != Some(&stamps) {
            self.set_login(observe());
            if self.login == Login::Unknown {
                self.stamps = None;
                return;
            }
            self.stamps = Some(stamps);
        }
    }

    fn set_login(&mut self, login: Login) {
        self.dirty |= self.login != login;
        self.login = login;
    }

    fn update_official(
        &mut self,
        stamps: FileStamps,
        observe: impl FnOnce() -> Option<OfficialLogin>,
    ) {
        if self.stamps.as_ref() != Some(&stamps) {
            self.official = observe();
            let now = now_ms();
            self.observed_ms = stamps
                .first()
                .and_then(|stamp| stamp.1)
                .map(|(modified, _)| chrono::DateTime::<chrono::Utc>::from(modified))
                .map_or(now, |time| time.timestamp_millis().min(now));
            self.login = self.official.as_ref().map_or(Login::SignedOut, |login| {
                Login::Account(login.account_key.clone())
            });
            self.stamps = Some(stamps);
            self.dirty = true;
        }
    }
}

fn is_account_hash(key: &str) -> bool {
    key.len() == 16 && key.bytes().all(|digit| digit.is_ascii_hexdigit())
}

#[cfg(test)]
fn official_login(provider: &dyn NetworkQuotaProvider) -> Login {
    let mut keys = BTreeSet::new();
    // The quota providers call this selector before any network request.
    provider.fetch_selected(&mut |key| {
        keys.insert(key.to_owned());
        false
    });
    match keys.pop_first() {
        Some(key) if keys.is_empty() && is_account_hash(&key) => Login::Account(key),
        Some(_) if keys.is_empty() => Login::SignedOut,
        _ => Login::Unknown,
    }
}

fn home_for(override_var: &str, default_dir: &str) -> Option<PathBuf> {
    std::env::var_os(override_var)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(default_dir)))
}

fn probe_codex(probe: &mut LoginProbe, home: &Path) {
    let Ok(stamps) = file_stamps([home.join("auth.json")]) else {
        return;
    };
    let present = stamps[0].1.is_some();
    probe.update_official(stamps, || {
        present.then(|| CodexApi::new(home).local_login()).flatten()
    });
}

fn probe_claude(
    probe: &mut LoginProbe,
    home: &Path,
    cached_keychain: impl FnOnce(&Path) -> Option<Option<OfficialLogin>>,
) {
    let identity_paths =
        std::iter::once(home.join(".credentials.json")).chain(ClaudeApi::profile_paths(home));
    let Ok(stamps) = file_stamps(identity_paths) else {
        return;
    };
    if probe.stamps.as_ref() != Some(&stamps) {
        probe.claude_boundary = ClaudeApi::new(home).credential_login_boundary();
    }
    if stamps[0].1.is_none() {
        let cached = cached_keychain(home);
        let login = cached.as_ref().and_then(Option::as_ref);
        let identity = |login: &OfficialLogin| (login.account_key.clone(), login.plan.clone());
        if login.map(identity) != probe.official.as_ref().map(identity) {
            probe.stamps = None;
        }
        let unknown = matches!(&cached, Some(None));
        probe.update_official(stamps, || {
            cached.flatten().map(|mut login| {
                login.billing_date = ClaudeApi::keychain_billing_date(home, &login.account_key);
                login
            })
        });
        if probe.official.is_none() {
            probe.set_login(if unknown {
                Login::Unknown
            } else {
                Login::SignedOut
            });
        }
    } else {
        let mut upgraded = false;
        probe.update_official(stamps, || {
            let (login, changed_plan) = ClaudeApi::new(home).local_login_observation()?;
            upgraded = changed_plan;
            Some(login)
        });
        // A profile-only upgrade must not overwrite the original Pro login.
        // The store coalesces later observations of the same plan.
        if upgraded {
            probe.observed_ms = now_ms();
        }
    }
}

fn probe_kimi(probe: &mut LoginProbe, home: &Path) -> io::Result<()> {
    let mut files = Vec::new();
    match std::fs::read_dir(home.join("credentials")) {
        Ok(entries) => {
            for entry in entries {
                let path = entry?.path();
                if path
                    .extension()
                    .is_some_and(|extension| extension == "json")
                {
                    files.push(path);
                }
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    files.sort_unstable();
    files.push(home.join("config.toml"));
    probe.update(file_stamps(files)?, || {
        CodingPlan::active_kimi_account(home).into()
    });
    Ok(())
}

fn active_plan_key(
    catalog: &ProviderCatalog<'_>,
    data: &mut ProviderData,
    config: &ProviderConfig,
) -> Option<String> {
    let mut hint = None;
    let mut resolved = None;
    catalog.fetch_scheduled(
        data,
        FetchMode::Sync(Some(std::slice::from_ref(&config.id))),
        None,
        |key, _, stage| {
            match stage {
                AccountMatch::Hint => {
                    hint = Some(key.to_owned());
                    true
                }
                AccountMatch::Resolved => {
                    // Without cached state, matching the hint can mean the secret was absent.
                    if hint.as_deref() != Some(key) && is_account_hash(key) {
                        resolved = Some(key.to_owned());
                    }
                    false
                }
            }
        },
    );
    resolved
}

#[derive(Default)]
struct KeyPlans {
    routes: Vec<(Harness, String)>,
    applied_routes: BTreeMap<Harness, String>,
    inputs: Option<(bool, ManualProviders)>,
    logins: BTreeMap<Harness, Login>,
    refresh_pending: bool,
}

struct LoginDiscovery {
    sources: ProviderSources,
    codex: Option<PathBuf>,
    antigravity: Option<PathBuf>,
    antigravity_quota_rekeyed: bool,
    claude_identity_revision: u64,
    official: BTreeMap<Harness, LoginProbe>,
    plans: KeyPlans,
    applied: Option<BTreeMap<Harness, String>>,
    plan_dates_dirty: bool,
}

const LEGACY_ANTIGRAVITY: &str = "antigravity:default";
const QUOTA_REKEYED: &str = "antigravity_quota_rekeyed";
const ACCOUNT_SETTINGS_REKEY: &str = "antigravity_account_settings_rekey";

#[derive(serde::Deserialize, serde::Serialize)]
enum AccountSettingsRekey {
    Pending(String),
    Done,
}

#[derive(Default)]
struct AccountChanges {
    quota: bool,
    routes: BTreeSet<Harness>,
    settings: Option<(AppSettings, u64)>,
}

fn move_legacy_account_entry(entries: &mut [String], target: &str) -> bool {
    if entries.iter().any(|entry| entry == target) {
        return false;
    }
    if let Some(entry) = entries
        .iter_mut()
        .find(|entry| *entry == LEGACY_ANTIGRAVITY)
    {
        *entry = target.to_owned();
        return true;
    }
    false
}

fn rekey_account_prefs(prefs: &mut AppSettings, key: &str) -> bool {
    let target = format!("antigravity:{key}");
    let mut changed = move_legacy_account_entry(&mut prefs.pinned_accounts, &target);
    changed |= move_legacy_account_entry(&mut prefs.hidden_accounts, &target);
    if let Some(dismissed) = &mut prefs.dismissed_plans {
        changed |= move_legacy_account_entry(dismissed, &target);
    }
    if !prefs.account_labels.contains_key(&target) {
        if let Some(label) = prefs.account_labels.remove(LEGACY_ANTIGRAVITY) {
            prefs.account_labels.insert(target.clone(), label);
            changed = true;
        }
    }
    if !prefs.subscriptions.iter().any(|sub| sub.id == target) {
        if let Some(sub) = prefs
            .subscriptions
            .iter_mut()
            .find(|sub| sub.id == LEGACY_ANTIGRAVITY)
        {
            sub.id = target;
            changed = true;
        }
    }
    changed
}

fn previous_antigravity_rekey_target(store: &Store) -> StoreResult<Option<String>> {
    let logins = store.account_logins()?;
    let mut logins = logins
        .iter()
        .filter(|login| login.harness == Harness::Antigravity);
    let Some(first) = logins.next() else {
        return Ok(None);
    };
    if !is_account_hash(&first.account_key) {
        return Ok(None);
    }
    // Earlier releases stored only a boolean when moving quota rows. Recover the
    // target from the first recorded login if it is the sole known account or
    // there is matching quota history from before that first login.
    let history = store.quota_first_seen()?;
    let mut prior = history
        .iter()
        .filter(|(harness, key, _)| *harness == Harness::Antigravity && is_account_hash(key));
    let sole_login = logins.all(|login| login.account_key == first.account_key);
    let sole_account = sole_login && prior.clone().all(|(_, key, _)| key == &first.account_key);
    let mut before_login = prior.by_ref().filter(|(_, _, ms)| *ms < first.from_ms);
    let confirmed = before_login
        .next()
        .is_some_and(|(_, key, _)| key == &first.account_key)
        && before_login.next().is_none();
    Ok((sole_account || confirmed).then(|| first.account_key.clone()))
}

fn rekey_antigravity_account(
    store: &mut Store,
    state: &AppState,
    account: &str,
) -> StoreResult<AccountChanges> {
    let already_rekeyed = store.kv_get::<bool>(QUOTA_REKEYED)?.unwrap_or(false);
    let target = match store.kv_get::<AccountSettingsRekey>(ACCOUNT_SETTINGS_REKEY)? {
        Some(AccountSettingsRekey::Done) => return Ok(AccountChanges::default()),
        Some(AccountSettingsRekey::Pending(key)) => Some(key),
        None if already_rekeyed => previous_antigravity_rekey_target(store)?,
        None if is_account_hash(account) => {
            // The store commits the quota move independently of settings. Keep
            // its destination if a restart or a failed save splits the two.
            let pending = AccountSettingsRekey::Pending(account.to_owned());
            store.kv_set(ACCOUNT_SETTINGS_REKEY, &pending)?;
            Some(account.to_owned())
        }
        None => return Err(io::Error::from(ErrorKind::InvalidInput).into()),
    };
    let Some(target) = target else {
        return Ok(AccountChanges::default());
    };
    let moved = if already_rekeyed {
        0
    } else {
        store.rekey_legacy_antigravity_quota(&target)?
    };
    let mut changes = AccountChanges {
        quota: moved != 0,
        ..Default::default()
    };
    if changes.quota {
        for history_key in ["default", target.as_str()] {
            state.subscription_usage.invalidate_quota_history(
                Harness::Antigravity,
                history_key.into(),
                i64::MIN,
            );
        }
        state.invalidate_usage();
    }
    let mut prefs = settings::load(store)?;
    if rekey_account_prefs(&mut prefs, &target) {
        settings::save(store, &prefs)?;
        changes.settings = Some((prefs, state.next_settings_revision()));
    }
    if store
        .kv_set(ACCOUNT_SETTINGS_REKEY, &AccountSettingsRekey::Done)
        .is_err()
    {
        log::warn!("Could not record Antigravity settings migration completion");
    }
    Ok(changes)
}

impl LoginDiscovery {
    fn local() -> Self {
        Self {
            sources: ProviderSources::local(),
            codex: home_for("CODEX_HOME", ".codex"),
            antigravity: AntigravityCli::account_home(),
            antigravity_quota_rekeyed: false,
            claude_identity_revision: 0,
            official: BTreeMap::new(),
            plans: KeyPlans::default(),
            applied: None,
            plan_dates_dirty: true,
        }
    }

    fn update_official(&mut self, check_system_identity: bool) {
        if let Some(home) = self
            .sources
            .claude_settings
            .first()
            .and_then(|path| path.parent())
        {
            probe_claude(
                self.official.entry(Harness::Claude).or_default(),
                home,
                ClaudeApi::observed_keychain_account,
            );
        }
        if let Some(home) = &self.codex {
            probe_codex(self.official.entry(Harness::Codex).or_default(), home);
        }
        if let Some(home) = self.sources.kimi_config.as_deref().and_then(Path::parent) {
            let _ = probe_kimi(self.official.entry(Harness::Kimi).or_default(), home);
        }
        if self.sources.gemini_settings.is_some() {
            if let Ok(stamps) = file_stamps(self.sources.gemini_account_paths()) {
                self.official
                    .entry(Harness::Gemini)
                    .or_default()
                    .update(stamps, || self.sources.gemini_account_key().into());
            }
        }
        if let Some(home) = &self.antigravity {
            if let Ok(stamps) = file_stamps(AntigravityCli::account_paths(home)) {
                let probe = self.official.entry(Harness::Antigravity).or_default();
                if cfg!(windows) && stamps.iter().all(|(_, stamp)| stamp.is_none()) {
                    // The OS record has no file stamp. Recheck at startup, on
                    // quota identity changes and on the periodic recovery scan.
                    if check_system_identity || probe.stamps.as_ref() != Some(&stamps) {
                        probe.set_login(AntigravityCli::account_key(home).into());
                        probe.stamps = Some(stamps);
                    }
                } else {
                    probe.update(stamps, || AntigravityCli::account_key(home).into());
                }
            }
        }
    }

    fn update_plans(
        &mut self,
        state: &AppState,
        store: &tokencup_store::Store,
    ) -> StoreResult<bool> {
        let prefs = tokencup_insights::settings::load(store)?;
        let manual = store
            .kv_get::<ManualProviders>(MANUAL_KEY)?
            .unwrap_or_default();
        let sources_changed = self.sources.refresh_discovery(prefs.read_cc_switch);
        let inputs = (prefs.read_cc_switch, manual);
        if !sources_changed && self.plans.inputs.as_ref() == Some(&inputs) {
            return Ok(false);
        }

        let mut data = ProviderData {
            manual: inputs.1.clone(),
            ..ProviderData::default()
        };
        let catalog =
            ProviderCatalog::new(&self.sources, &OsKeychain, prefs.read_cc_switch).cached();
        let mut configs = catalog.list(&data);
        self.plans.routes = route_discovery::active_routes(&self.sources, &configs);
        if !data.manual.is_empty() {
            configs.extend(
                providers::configs(state, &prefs, &data)
                    .into_iter()
                    .filter(|config| {
                        data.manual.contains_key(&config.id) && config.active_in_harness
                    }),
            );
        }
        // Prefer the harness's live config over the optional cc-switch catalog.
        configs.sort_by_key(|config| config.origin == ProviderOrigin::CcSwitch);
        let mut plans = BTreeMap::new();
        for config in configs.iter().filter(|config| {
            config.active_in_harness && config.kind.as_deref() != Some("official_login")
        }) {
            let Some(harness) = config.app else { continue };
            plans.entry(harness).or_insert_with(|| {
                if !config.has_key {
                    return Login::SignedOut;
                }
                let key = config
                    .account_key
                    .clone()
                    .filter(|key| is_account_hash(key))
                    .or_else(|| active_plan_key(&catalog, &mut data, config));
                key.map_or(Login::SignedOut, Login::Account)
            });
        }
        self.plans.logins = plans;
        self.plans.inputs = Some(inputs);
        Ok(true)
    }

    #[cfg(test)]
    fn record(&mut self, state: &AppState) -> StoreResult<AccountChanges> {
        self.update_official(true);
        let mut writer = SyncWriter::open(state)?;
        self.update_plans(state, writer.reader())?;
        self.apply_logins(state, &mut writer)
    }

    fn apply_logins(
        &mut self,
        state: &AppState,
        writer: &mut SyncWriter<'_>,
    ) -> StoreResult<AccountChanges> {
        let applied = match &mut self.applied {
            Some(applied) => applied,
            None => self.applied.insert(
                writer
                    .reader()
                    .account_logins()?
                    .into_iter()
                    .filter(|login| login.to_ms.is_none())
                    .map(|login| (login.harness, login.account_key))
                    .collect(),
            ),
        };
        let now = now_ms();
        let mut changed = false;
        let mut routes = BTreeSet::new();
        for (harness, route) in &self.plans.routes {
            if self.plans.applied_routes.get(harness) == Some(route) {
                continue;
            }
            if writer.write(|store| store.record_route(*harness, route, now))? {
                routes.insert(*harness);
            }
            self.plans.applied_routes.insert(*harness, route.clone());
        }
        if !routes.is_empty() {
            state.invalidate_usage();
        }
        for harness in Harness::ALL {
            let login = self
                .plans
                .logins
                .get(&harness)
                .or_else(|| self.official.get(&harness).map(|probe| &probe.login));
            let key = match login {
                Some(Login::Account(key)) => Some(key.as_str()),
                Some(Login::Unknown) => continue,
                Some(Login::SignedOut) | None => None,
            };
            if harness == Harness::Claude && !self.plans.logins.contains_key(&harness) {
                if let Some((key, (profile, boundary))) = key.zip(
                    self.official
                        .get(&harness)
                        .and_then(|probe| probe.claude_boundary.as_ref()),
                ) {
                    if applied.get(&harness).map(String::as_str) != Some(key) {
                        changed |= writer.write(|store| {
                            store.record_claude_credential_login(profile, key, *boundary)
                        })?;
                    }
                }
            }
            if applied.get(&harness).map(String::as_str) == key {
                continue;
            }
            match writer.write(|store| store.record_account_login(harness, key, now)) {
                Ok(written) => changed |= written,
                Err(error) => {
                    if changed {
                        state.invalidate_usage();
                    }
                    return Err(error);
                }
            }
            if let Some(key) = key {
                applied.insert(harness, key.to_owned());
            } else {
                applied.remove(&harness);
            }
        }
        if changed {
            state.invalidate_usage();
        }
        let (false, Some(Login::Account(key))) = (
            self.antigravity_quota_rekeyed,
            self.official
                .get(&Harness::Antigravity)
                .map(|probe| &probe.login),
        ) else {
            return Ok(AccountChanges {
                routes,
                ..Default::default()
            });
        };
        let mut changes = writer.write(|store| rekey_antigravity_account(store, state, key))?;
        self.antigravity_quota_rekeyed = true;
        changes.routes = routes;
        Ok(changes)
    }

    #[cfg(test)]
    fn record_current(&mut self, state: &AppState) -> StoreResult<AccountChanges> {
        self.refresh_current(state, true, true)
    }

    fn refresh_current(
        &mut self,
        state: &AppState,
        check_configs: bool,
        refresh_plans: bool,
    ) -> StoreResult<AccountChanges> {
        self.plans.refresh_pending |= check_configs || self.plans.inputs.is_none();
        self.plan_dates_dirty |= refresh_plans;
        let revision = state
            .claude_identity_revision
            .lock()
            .map_err(|_| tokencup_store::StoreError::WriterUnavailable)?;
        if self.claude_identity_revision != *revision {
            if let Some(probe) = self.official.get_mut(&Harness::Claude) {
                probe.stamps = None;
            }
            // The rekey can have moved the open interval behind our cached head.
            self.applied = None;
            self.claude_identity_revision = *revision;
        }
        self.update_official(check_configs || refresh_plans);
        let mut changes = AccountChanges::default();
        let dirty = self.applied.is_none() || self.official.values().any(|probe| probe.dirty);
        if dirty || self.plans.refresh_pending {
            let mut writer = SyncWriter::open(state)?;
            let configs_changed =
                self.plans.refresh_pending && self.update_plans(state, writer.reader())?;
            self.plans.refresh_pending = false;
            if dirty || configs_changed {
                let _cpu = crate::cpu::measure("account_discovery");
                // Keep the dirty state across a writer failure, including a
                // provider-only change that has already updated the catalog.
                self.plan_dates_dirty = true;
                changes = match self.apply_logins(state, &mut writer) {
                    Ok(changes) => changes,
                    Err(error) => {
                        self.applied = None;
                        return Err(error);
                    }
                };
                for probe in self.official.values_mut() {
                    probe.dirty = false;
                }
            }
        }
        if !self.plan_dates_dirty {
            return Ok(changes);
        }
        let _cpu = crate::cpu::measure("account_plans");
        match self.apply_plan_dates(state) {
            Ok(plans) => {
                self.plan_dates_dirty = false;
                if plans.settings.is_some() || plans.quota {
                    state.invalidate_usage();
                }
                if plans.quota {
                    state.subscription_usage.invalidate_codex_quotas();
                    changes.quota = true;
                    state.devices.notify_changed();
                }
                if let Some(settings) = plans.settings {
                    changes.settings = Some(settings);
                }
            }
            Err(_) => log::warn!("Could not apply subscription plans"),
        }
        Ok(changes)
    }

    fn apply_plan_dates(&self, state: &AppState) -> StoreResult<AccountChanges> {
        let observed: Vec<_> = self
            .official
            .iter()
            .filter_map(|(&harness, probe)| {
                let login = probe.official.as_ref()?;
                Some(ObservedPlan {
                    harness,
                    account_key: &login.account_key,
                    plan: login.plan.as_deref(),
                    billing_date: login.billing_date,
                    at_ms: probe.observed_ms,
                })
            })
            .collect();
        SyncWriter::open(state)?.write(|store| {
            let before = settings::cleanup_codex_default(store)?;
            let rekeyed = store.repair_codex_rollout_accounts()?;
            let dates = settings::apply_plan_dates(store, &observed)?;
            let cleaned = settings::cleanup_codex_default(store)?;
            Ok(AccountChanges {
                settings: cleaned
                    .or(dates)
                    .or(before)
                    .map(|prefs| (prefs, state.next_settings_revision())),
                quota: rekeyed,
                ..Default::default()
            })
        })
    }
}

fn backfill_plan_history(
    state: &AppState,
    rollout: &CodexRollout,
    quitting: &AtomicBool,
) -> StoreResult<Option<PlanScanStats>> {
    let cancelled = || quitting.load(Ordering::Relaxed);
    if cancelled() {
        return Ok(None);
    }
    let mut writer = SyncWriter::open(state)?;
    if writer.reader().plan_backfill_done()? {
        return Ok(None);
    }
    loop {
        if cancelled() {
            return Ok(None);
        }
        let started_ms = now_ms();
        let before = *state
            .claude_identity_revision
            .lock()
            .map_err(|_| tokencup_store::StoreError::WriterUnavailable)?;
        let input = Store::open_pooled_reader(&state.db)?;
        let epoch = input.quota_rate_revision()?.snapshot_edits;
        let scan = scan_plan_history(&input, &mut writer, epoch, rollout, cancelled);
        let revision = state
            .claude_identity_revision
            .lock()
            .map_err(|_| tokencup_store::StoreError::WriterUnavailable)?;
        if cancelled() {
            return Ok(None);
        }
        if *revision != before {
            // A page can still contain the old account. Scan again before publishing it.
            continue;
        }
        let result = writer.write(|store| -> StoreResult<_> {
            if store.quota_rate_revision()?.snapshot_edits != epoch {
                return Ok(None);
            }
            // Keep the attempt even if a database read or the import failed.
            store.record_plan_backfill_attempt(started_ms)?;
            let Some((observations, stats)) = scan? else {
                return Ok(Some(None));
            };
            Ok(Some(store.backfill_plans(&observations)?.then_some(stats)))
        })?;
        if let Some(result) = result {
            return Ok(result);
        }
    }
}

fn scan_plan_history(
    reader: &Store,
    writer: &mut SyncWriter<'_>,
    epoch: i64,
    rollout: &CodexRollout,
    cancelled: impl Fn() -> bool,
) -> StoreResult<Option<(Vec<PlanObservation>, PlanScanStats)>> {
    let mut after = reader.plan_backfill_position(epoch)?;
    while !cancelled() {
        let (last, page) = reader.quota_plan_page(after)?;
        if last == after {
            break;
        }
        writer.write(|store| store.stage_plan_quota_page(epoch, last, &page))?;
        after = last;
        thread::sleep(Duration::from_millis(5));
    }
    let stamp = |meta: &std::fs::Metadata| {
        let modified = meta
            .modified()?
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(io::Error::other)?;
        Ok::<_, io::Error>((
            meta.len(),
            modified.as_millis() as i64,
            u64::from(modified.subsec_nanos()),
        ))
    };
    let key = |path: &Path| tokencup_collector::common::cursor_key(Harness::Codex, path);
    let Some(stats) = rollout.resume_plan_history(
        &cancelled,
        |path, meta| {
            let (len, ms, nanos) = stamp(meta)?;
            Ok::<_, tokencup_store::StoreError>(!reader.plan_backfill_rollout_matches(
                &key(path),
                len,
                ms,
                nanos,
            )?)
        },
        |path, meta, points| {
            let (len, ms, nanos) = stamp(meta)?;
            let points: Vec<_> = points
                .into_iter()
                .map(|point| PlanObservation {
                    harness: Harness::Codex,
                    account_key: point.account_key,
                    vendor: "openai".into(),
                    plan: point.plan,
                    at_ms: point.at_ms,
                    source: PlanSource::Rollout,
                })
                .collect();
            writer.write(|store| store.stage_plan_rollout(&key(path), len, ms, nanos, &points))
        },
    )?
    else {
        return Ok(None);
    };
    let accounts = reader.codex_rollout_accounts()?;
    let mut observations = reader.staged_plan_inputs(epoch)?;
    for point in &mut observations {
        if point.harness == Harness::Codex
            && point.source == PlanSource::Rollout
            && point.account_key == "default"
        {
            if let Some(key) = accounts.key_at(point.at_ms) {
                point.account_key = key.into();
            }
        }
    }
    observations.sort_by(|a, b| {
        (a.harness, &a.account_key, a.at_ms, a.source).cmp(&(
            b.harness,
            &b.account_key,
            b.at_ms,
            b.source,
        ))
    });
    // Keep only the last authoritative reading at a given timestamp, then
    // collapse same-plan runs before taking the shared writer lock.
    observations.reverse();
    observations.dedup_by(|a, b| {
        (a.harness, &a.account_key, a.at_ms) == (b.harness, &b.account_key, b.at_ms)
    });
    observations.reverse();
    observations.dedup_by(|a, b| {
        (a.harness, &a.account_key, &a.vendor, &a.plan)
            == (b.harness, &b.account_key, &b.vendor, &b.plan)
    });
    Ok(Some((observations, stats)))
}

fn start_plan_backfill(app: AppHandle, quitting: Arc<AtomicBool>) {
    if app
        .state::<AppState>()
        .writer
        .try_lock()
        .is_ok_and(|store| store.plan_backfill_done().unwrap_or(false))
    {
        return;
    }
    if thread::Builder::new()
        .name("plan-backfill".into())
        .spawn(move || {
                        writer::priority::lower_worker_priority();
            let state = app.state::<AppState>();
            let started = Instant::now();
            match backfill_plan_history(&state, &CodexRollout::default(), &quitting) {
                Ok(Some(stats)) => {
                    log::info!(
                        "Subscription plan backfill took {:.3}s, scanned {} files, skipped {} files, {} traversal errors",
                        started.elapsed().as_secs_f64(),
                        stats.files_scanned,
                        stats.files_skipped,
                        stats.traversal_errors,
                    );
                    let _ = state.sync.send(Request::PlanHistoryBackfilled);
                }
                Ok(None) => {}
                Err(_) => log::warn!("Could not backfill subscription plans"),
            }
        })
        .is_err()
    {
        log::warn!("Could not start subscription plan backfill");
    }
}

fn publish_account_changes<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    result: StoreResult<AccountChanges>,
) -> BTreeSet<Harness> {
    match result {
        Ok(changes) => {
            if let Some((prefs, revision)) = changes.settings {
                crate::state::publish_settings(app, state, prefs, revision);
            }
            if changes.quota {
                let _ = app.emit(QUOTA_UPDATED, ());
            }
            changes.routes
        }
        Err(_) => {
            log::warn!("Could not record active accounts");
            BTreeSet::new()
        }
    }
}

fn start_account_discovery<R: Runtime>(
    app: AppHandle<R>,
    logins: Option<LoginDiscovery>,
    quitting: Arc<AtomicBool>,
    start_backfill: impl FnOnce(Arc<AtomicBool>) + Send + 'static,
) -> Option<Sender<(bool, bool)>> {
    let Some(mut logins) = logins else {
        start_backfill(quitting);
        return None;
    };
    let (send, requests) = std::sync::mpsc::channel::<(bool, bool)>();
    let spawned = thread::Builder::new()
        .name("account-discovery".into())
        .spawn(move || {
            writer::priority::lower_worker_priority();
            let state = app.state::<AppState>();
            let refresh = |logins: &mut LoginDiscovery, configs, plans| {
                let routes = publish_account_changes(
                    &app,
                    &state,
                    logins.refresh_current(&state, configs, plans),
                );
                if !routes.is_empty() {
                    let _ = state.sync.send(Request::AccountRoutesChanged(routes));
                }
            };
            refresh(&mut logins, true, true);
            if !quitting.load(Ordering::Relaxed) {
                start_backfill(quitting.clone());
            }
            while let Ok((mut configs, mut plans)) = requests.recv() {
                if quitting.load(Ordering::Relaxed) {
                    break;
                }
                for (next_configs, next_plans) in requests.try_iter() {
                    configs |= next_configs;
                    plans |= next_plans;
                }
                refresh(&mut logins, configs, plans);
            }
        });
    if spawned.is_err() {
        log::warn!("Could not start account discovery");
        return None;
    }
    Some(send)
}

#[derive(Default)]
struct UsageChanges {
    count: u32,
    harnesses: BTreeSet<Harness>,
    plan_history_changed: bool,
    projects_changed: bool,
    next_emit: Option<Instant>,
}

impl UsageChanges {
    fn add(&mut self, harness: Harness, stats: &SyncStats) {
        if stats.events_inserted > 0 || stats.files_changed > 0 || stats.sessions_upserted > 0 {
            self.count = self
                .count
                .saturating_add(u32::try_from(stats.events_inserted).unwrap_or(u32::MAX));
            self.harnesses.insert(harness);
        }
    }

    fn due_at(&self, now: Instant) -> Option<Instant> {
        (self.plan_history_changed || self.projects_changed || !self.harnesses.is_empty())
            .then(|| self.next_emit.unwrap_or(now))
    }

    fn take_due(&mut self, now: Instant, ts_ms: i64) -> Option<UsageUpdated> {
        if self.due_at(now)? > now {
            return None;
        }
        self.next_emit = Some(now + EMIT_INTERVAL);
        self.plan_history_changed = false;
        self.projects_changed = false;
        Some(UsageUpdated {
            ts_ms,
            new_events: std::mem::take(&mut self.count),
            harnesses: std::mem::take(&mut self.harnesses).into_iter().collect(),
        })
    }
}

fn publish_usage<R: Runtime>(app: &AppHandle<R>, state: &AppState, event: UsageUpdated) {
    let _cpu = crate::cpu::measure("event_emit");
    let _ = app.emit(USAGE_UPDATED, event);
    state.devices.notify_changed();
}

fn sync_source(
    source: &dyn UsageSource,
    writer: &mut SyncWriter<'_>,
) -> StoreResult<(SyncStats, Option<i64>)> {
    let harness = source.harness();
    let stats = sync_live_source(writer, source)?;
    finish_source_sync(writer, harness, stats)
}

fn finish_source_sync(
    writer: &mut SyncWriter<'_>,
    harness: Harness,
    mut stats: SyncStats,
) -> StoreResult<(SyncStats, Option<i64>)> {
    #[cfg(all(test, windows))]
    let _stage = real_cpu_bench::collection_stage(real_cpu_bench::CollectionStage::Finish);
    let deferred = tokencup_collector::common::has_deferred_reads();
    let antigravity = harness == Harness::Antigravity;
    let interrupted = || {
        if antigravity {
            tokencup_collector::common::external_interrupt_requested()
        } else {
            tokencup_collector::common::interrupt_requested()
        }
    };
    let finished = if !writer.unavailable
        && (stats.errors.is_empty() || (antigravity && deferred))
        && (!deferred || antigravity)
        && !interrupted()
    {
        // A metadata-only startup pass with a committed baseline can publish
        // immediately, even while a different worker owns the writer.
        if writer.startup_scan
            && matches!(harness, Harness::Claude | Harness::Codex)
            && stats.files_changed == 0
            && stats.events_inserted == 0
            && stats.sessions_upserted == 0
        {
            if let Some(time) = writer.reader().last_source_sync_ms(harness)? {
                return Ok((stats, Some(time)));
            }
        }
        match writer.write(|store| -> StoreResult<_> {
            if interrupted() {
                return Ok(None);
            }
            let time = now_ms();
            if antigravity && store.kv_get("sync.deferred.antigravity")? != Some(deferred) {
                store.kv_set("sync.deferred.antigravity", &deferred)?;
            }
            store.record_source_sync(harness, time)?;
            Ok(Some(time))
        }) {
            Ok(time) => time,
            Err(_) => {
                stats.errors.push("Could not save usage sync time".into());
                None
            }
        }
    } else {
        None
    };
    let last_sync_ms =
        finished.or_else(|| writer.reader().last_source_sync_ms(harness).ok().flatten());
    Ok((stats, last_sync_ms))
}

#[cfg(test)]
fn initialize_fixture_claude_parser(state: &AppState, empty_root: &Path) {
    // Set up parser state before the real fixture pass contends for a worker slot.
    // Store has no replay throttle, and this empty source leaves last_success unset.
    state
        .lock_writer()
        .unwrap()
        .sync_usage_source(
            &tokencup_collector::claude::ClaudeSource::new(empty_root),
            tokencup_collector::legacy_parser_version(Harness::Claude),
        )
        .unwrap();
}

#[cfg(test)]
fn run_pass(
    state: &AppState,
    sources: &[Arc<dyn UsageSource>],
    full: bool,
    affected: &BTreeSet<Harness>,
    changes: &mut UsageChanges,
    startup: bool,
    watchdog: &Watchdog,
) -> BTreeSet<Harness> {
    let started = Instant::now();
    watchdog.phase("updating source status");
    if let Ok(mut status) = state.status.lock() {
        status.syncing = true;
        for source in &mut status.sources {
            source.detected = sources.iter().any(|item| item.harness() == source.harness);
        }
    }
    let mut inserted = 0usize;
    let mut files_changed = false;
    let mut retry = BTreeSet::new();
    let mut source_writer = None;
    for source in sources {
        let harness = source.harness();
        if !full && !affected.contains(&harness) {
            continue;
        }
        let source_started = Instant::now();
        watchdog.phase("waiting for local storage");
        // Reuse the cursor reader and its SQLite page cache across harnesses.
        let storage = source_writer
            .take()
            .map_or_else(|| SyncWriter::open(state), Ok);
        let stats = match storage {
            Ok(mut writer) => {
                // This synchronous test helper has no coordinator to retry a deferred pass.
                writer.throttle_parser_replay = false;
                watchdog.phase(harness.display_name());
                let stats = sync_source(source.as_ref(), &mut writer);
                if writer.unavailable {
                    retry.insert(harness);
                } else {
                    source_writer = Some(writer);
                }
                stats.ok()
            }
            Err(_) => {
                retry.insert(harness);
                None
            }
        };
        watchdog.phase("updating source status");
        if let Some((stats, _)) = &stats {
            files_changed |= stats.files_changed != 0;
            changes.add(harness, stats);
            inserted = inserted.saturating_add(stats.events_inserted);
            let elapsed = source_started.elapsed();
            if startup && elapsed >= Duration::from_secs(1) {
                log::info!(
                    "Startup sync {} scanned {} files, changed {}, added {} events in {:.3}s",
                    harness.display_name(),
                    stats.files_scanned,
                    stats.files_changed,
                    stats.events_inserted,
                    elapsed.as_secs_f64(),
                );
            }
        }
        if let Ok(mut status) = state.status.lock() {
            if let Some(status) = status
                .sources
                .iter_mut()
                .find(|item| item.harness == harness)
            {
                status.last_error = match stats {
                    Some((stats, last_sync_ms)) => {
                        status.last_sync_ms = last_sync_ms.or(status.last_sync_ms);
                        (!stats.errors.is_empty())
                            .then(|| "Some usage data could not be imported".into())
                    }
                    None => Some("Local usage storage was unavailable".into()),
                };
            }
        }
    }
    if let Ok(mut status) = state.status.lock() {
        status.syncing = false;
    }
    if files_changed || inserted != 0 {
        state.invalidate_usage();
    }
    if files_changed || full {
        let _ = state
            .live_session_updates
            .send(live_sessions::Request::Refresh);
    }
    if full || affected.contains(&Harness::Codex) {
        let _ = state.quota.send(quota::Request::Offline);
    }
    if full {
        watchdog.phase("logging sync results");
        log::info!(
            "{} sync added {inserted} events in {:.3}s",
            if startup { "Startup" } else { "Full" },
            started.elapsed().as_secs_f64()
        );
    }
    retry
}

pub fn run(app: AppHandle, requests: Receiver<Request>) {
    let discover = || {
        let claude = ClaudeSource::detect().map(Arc::new);
        let sources = tokencup_collector::default_sources()
            .into_iter()
            .filter(|source| source.harness() != Harness::Claude)
            .map(Arc::from)
            .chain(
                claude
                    .iter()
                    .cloned()
                    .map(|source| source as Arc<dyn UsageSource>),
            )
            .collect();
        (sources, claude)
    };
    let logins = LoginDiscovery::local();
    let cc_switch = logins.sources.cc_switch_db.clone();
    let handle = app.clone();
    let backfill_handle = app.clone();
    run_coordinator(
        app,
        requests,
        discover,
        Some(logins),
        |quitting| history::start(handle.clone(), quitting, cc_switch),
        move |quitting| start_plan_backfill(backfill_handle, quitting),
    );
}

type DetectedSources = (Vec<Arc<dyn UsageSource>>, Option<Arc<ClaudeSource>>);

fn run_coordinator<R: Runtime>(
    app: AppHandle<R>,
    requests: Receiver<Request>,
    discover: impl Fn() -> DetectedSources,
    logins: Option<LoginDiscovery>,
    start_history: impl FnOnce(Arc<AtomicBool>) -> Option<Sender<history::RequestKind>>,
    start_backfill: impl FnOnce(Arc<AtomicBool>) + Send + 'static,
) {
    let mut cpu_reporter = crate::cpu::Reporter::new();
    let state = app.state::<AppState>();
    let watchdog = Watchdog::start();
    watchdog.begin();
    watchdog.phase("discovering usage sources");
    let (mut sources, claude) = discover();
    let mut workers = Workers::new(watchdog.clone());
    let mut changes = UsageChanges::default();
    let quitting = Arc::new(AtomicBool::new(false));
    let watcher = Watcher::start(&state);
    if let Some(watcher) = &watcher {
        watcher.update(&sources, true);
    }
    workers.update(&state, &sources, claude.as_ref());
    watchdog.complete();
    let history = start_history(quitting.clone());
    let mut next_full = Instant::now() + FULL_INTERVAL;
    let mut replies = Vec::new();
    let mut check_history = false;
    // Dispatch the startup workers before background scheduling can delay
    // the entire source queue. Subsequent coordination stays low. On Linux,
    // threads started from here later inherit its nice value; the workers
    // among them lower themselves anyway.
    workers.request(&app, None, None, true);
    writer::priority::lower_worker_priority();
    if let Some(history) = &history {
        let _ = history.send(history::RequestKind::Scan);
    }
    let accounts = start_account_discovery(app.clone(), logins, quitting.clone(), start_backfill);

    'running: loop {
        let now = Instant::now();
        cpu_reporter.report_if_due(now);
        workers.advance(&app, now);
        if check_history && !workers.syncing() {
            if let Some(history) = &history {
                let _ = history.send(history::RequestKind::Scan);
            }
            check_history = false;
        }
        let visible = state.is_usage_visible();
        if let Some(event) = visible.then(|| changes.take_due(now, now_ms())).flatten() {
            // All reported usage and project changes have been committed here.
            publish_usage(&app, &state, event);
        }
        if !workers.syncing() && !replies.is_empty() {
            let status = state.sync_status();
            for reply in std::mem::take(&mut replies) {
                let reply: oneshot::Sender<CommandResult<SyncStatus>> = reply;
                let _ = reply.send(status.clone());
            }
        }
        let deadline = [
            visible.then(|| changes.due_at(now)).flatten(),
            watcher
                .as_ref()
                .and_then(|watcher| watcher.deadline(visible)),
            workers.deadline(),
            Some(next_full),
            Some(cpu_reporter.deadline()),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(next_full);
        let request =
            match requests.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(request) => Some(request),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
        let mut full = Instant::now() >= next_full;
        let mut affected = BTreeSet::new();
        let mut refresh_plans = false;
        let mut check_configs = false;
        let mut wake_history = false;
        for request in request.into_iter().chain(requests.try_iter()).take(256) {
            match request {
                Request::Full(reply) => {
                    full = true;
                    replies.extend(reply);
                }
                Request::Changed(harnesses) => affected.extend(harnesses),
                Request::WatchPending => {}
                Request::VisibilityChanged => wake_history |= state.is_usage_visible(),
                Request::QuotaSharesPending => workers.quota_shares_pending(),
                Request::ClaudeProfileResolved | Request::QuotaPlansChanged => refresh_plans = true,
                Request::ProviderConfigChanged => check_configs = true,
                Request::AccountRoutesChanged(routes) => changes.harnesses.extend(routes),
                Request::PlanHistoryBackfilled => {
                    refresh_plans = true;
                    state.invalidate_usage();
                    changes.plan_history_changed = true;
                }
                Request::CheckHistory => {
                    if let Some(history) = &history {
                        let _ = history.send(history::RequestKind::Scan);
                    }
                }
                Request::PricesRepriced => {
                    workers.prices_repriced();
                    if let Some(history) = &history {
                        let _ = history.send(history::RequestKind::Refresh);
                    }
                }
                Request::StartupProjectsChanged => changes.projects_changed = true,
                Request::HistoryUsageChanged(inserted) => {
                    changes.count = changes
                        .count
                        .saturating_add(u32::try_from(inserted).unwrap_or(u32::MAX));
                    changes.harnesses.extend(
                        Harness::ALL
                            .into_iter()
                            .filter(|harness| *harness != Harness::Unknown),
                    );
                }
                Request::Shutdown => break 'running,
                Request::Finished(harness, result) => {
                    if result.history_changed {
                        if let Some(history) = &history {
                            let _ = history.send(history::RequestKind::Refresh);
                        }
                    }
                    workers.finished(&app, harness, *result, &mut changes);
                }
            }
        }
        if wake_history {
            if let Some(history) = &history {
                let _ = history.send(history::RequestKind::Scan);
            }
        }
        let batch = watcher
            .as_ref()
            .and_then(|watcher| watcher.take_due(state.is_usage_visible(), Instant::now()));
        let claude = batch.as_ref().and_then(|batch| {
            (!affected.contains(&Harness::Claude))
                .then_some(batch.claude.as_ref())
                .flatten()
        });
        let codex = batch.as_ref().and_then(|batch| {
            (!affected.contains(&Harness::Codex))
                .then_some(batch.codex.as_ref())
                .flatten()
        });
        if let Some(batch) = &batch {
            batch.publish_live(&state);
            full |= batch.full;
            affected.extend(&batch.affected);
        }
        let sync_requested = full || !affected.is_empty();
        if sync_requested {
            if full {
                watchdog.begin();
                watchdog.phase("discovering usage sources");
                check_history = true;
                let (detected, claude) = discover();
                sources = detected;
                if let Some(watcher) = &watcher {
                    watcher.update(&sources, false);
                }
                workers.update(&state, &sources, claude.as_ref());
                next_full = Instant::now() + FULL_INTERVAL;
                watchdog.complete();
            }
            workers.request_with_paths(
                &app,
                (!full).then_some(&affected),
                claude,
                (!full).then_some(codex).flatten(),
                batch.as_ref().map(|batch| &batch.antigravity),
                false,
            );
        }
        if sync_requested || refresh_plans || check_configs || wake_history {
            if let Some(accounts) = &accounts {
                let _ = accounts.send((check_configs || full || wake_history, refresh_plans));
            }
        }
    }
    quitting.store(true, Ordering::Relaxed);
    workers.interrupt();
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex};

    use tokencup_insights::settings;
    use tokencup_model::{QuotaSink, QuotaSnapshot, QuotaSource, UsageSink};
    use tokencup_peerdata::{apply_delta, build_delta, BuildOptions};
    use tokencup_store::Store;

    use super::*;

    #[test]
    fn pro_to_max_repairs_an_existing_split_once_without_network() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("claude");
        write_fixture(
            &home.join(".credentials.json"),
            r#"{"claudeAiOauth":{"subscriptionType":"pro"}}"#,
            10,
        );
        let profile = home.join(".claude.json");
        write_fixture(
            &profile,
            r#"{"oauthAccount":{"accountUuid":"fixture-upgrade","organizationType":"claude_max","organizationRateLimitTier":"default_claude_max_5x","subscriptionCreatedAt":"2023-11-01T12:00:00Z"}}"#,
            60,
        );
        let api = ClaudeApi::new(&home);
        let (key, plan, provisional, stamp) = api.legacy_plan_mismatch().unwrap();
        let db = dir.path().join("upgrade.db");
        let mut store = Store::open(&db).unwrap();
        settings::apply_plan_dates(
            &mut store,
            &[ObservedPlan {
                harness: Harness::Claude,
                account_key: &key,
                plan: Some("pro"),
                billing_date: Some(
                    chrono::DateTime::parse_from_rfc3339("2023-11-01T12:00:00Z").unwrap(),
                ),
                at_ms: stamp,
            }],
        )
        .unwrap();
        store
            .record_account_login(Harness::Claude, Some(&key), stamp)
            .unwrap();
        store
            .record_quota(QuotaSnapshot {
                harness: Harness::Claude,
                account_key: key.clone(),
                account_label: None,
                vendor: Some("anthropic".into()),
                provider_id: None,
                plan: Some("pro".into()),
                source: QuotaSource::Api,
                fetched_ms: stamp + 1000,
                windows: Vec::new(),
                credits_usd: None,
                error: None,
            })
            .unwrap();
        store
            .repair_legacy_claude_plan_identity(&key, plan, &provisional, stamp)
            .unwrap();
        settings::apply_plan_dates(&mut store, &[]).unwrap();
        assert_eq!(settings::load(&store).unwrap().subscriptions.len(), 2);
        drop(store);
        let mut first_edits = None;
        for _ in 0..2 {
            let (state, _workers, _) =
                AppState::open_workers(db.clone(), [ClaudeApi::new(&home)]).unwrap();
            let mut logins = isolated_logins();
            logins
                .sources
                .claude_settings
                .push(home.join("settings.json"));
            logins.record_current(&state).unwrap();
            let store = Store::open_read_only(&db).unwrap();
            let subs = settings::load(&store).unwrap().subscriptions;
            assert_eq!(subs.len(), 1);
            assert_eq!(subs[0].id, format!("claude:{key}"));
            assert_eq!(subs[0].monthly_usd, 100.);
            let history = store.plan_history().unwrap();
            let plans = history.for_account(Harness::Claude, &key);
            assert_eq!(plans.len(), 2);
            assert_eq!(plans[0].to_plan, "pro");
            assert_eq!(plans[1].to_plan, "max_5x");
            assert!(plans[1].at_ms > stamp);
            assert_eq!(
                store.quota_history(Harness::Claude, &key, 0).unwrap().len(),
                1
            );
            let edits = store.quota_rate_revision().unwrap().snapshot_edits;
            assert_eq!(*first_edits.get_or_insert(edits), edits);
        }
    }

    #[test]
    fn worker_startup_repairs_claude_history_before_publishing_plan_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("claude");
        write_fixture(
            &home.join(".credentials.json"),
            r#"{"claudeAiOauth":{"subscriptionType":"pro","rateLimitTier":"default_claude_ai"}}"#,
            10,
        );
        write_fixture(
            &home.join(".claude.json"),
            r#"{"oauthAccount":{"accountUuid":"fixture-max","organizationType":"claude_max","organizationRateLimitTier":"default_claude_max_5x"}}"#,
            0,
        );
        let api = ClaudeApi::new(&home);
        let (max, _, provisional, observed_ms) = api.legacy_plan_mismatch().unwrap();
        let db = dir.path().join("laptop.db");
        let mut laptop = Store::open(&db).unwrap();
        laptop
            .record_plans(&[PlanObservation {
                harness: Harness::Claude,
                account_key: max.clone(),
                vendor: "anthropic".into(),
                plan: "pro".into(),
                at_ms: observed_ms,
                source: PlanSource::Login,
            }])
            .unwrap();
        laptop
            .record_account_login(Harness::Claude, Some(&max), observed_ms)
            .unwrap();
        for offset in 1..=17 {
            laptop
                .record_quota(QuotaSnapshot {
                    harness: Harness::Claude,
                    account_key: max.clone(),
                    account_label: None,
                    vendor: Some("anthropic".into()),
                    provider_id: None,
                    plan: Some("pro".into()),
                    source: QuotaSource::Api,
                    fetched_ms: observed_ms + offset,
                    windows: Vec::new(),
                    credits_usd: None,
                    error: Some("login expired".into()),
                })
                .unwrap();
        }
        let mut peer = Store::open(dir.path().join("peer.db")).unwrap();
        let device = laptop.local_device_id().unwrap();
        let options = BuildOptions::default();
        let before = build_delta(&laptop, 0, options.clone()).unwrap();
        let revision = apply_delta(&mut peer, &device, &before).unwrap().revision;
        let shared_max = tokencup_store::devices::account_key_for_sync(&max);
        let has_max_pro = |store: &Store| {
            store.peer_summaries().unwrap()[&device]
                .plans
                .iter()
                .any(|(_, key, point)| key == shared_max.as_ref() && point.to_plan == "pro")
        };
        assert!(has_max_pro(&peer));
        drop(laptop);

        let (state, workers, _) = AppState::open_workers(db, [api]).unwrap();
        let mut logins = isolated_logins();
        logins
            .sources
            .claude_settings
            .push(home.join("settings.json"));
        logins.record_current(&state).unwrap();
        assert!(backfill_plan_history(
            &state,
            &CodexRollout::new(dir.path()),
            &AtomicBool::new(false),
        )
        .unwrap()
        .is_some());

        let laptop = state.lock_writer().unwrap();
        let history = laptop.plan_history().unwrap();
        assert!(history.for_account(Harness::Claude, &max).is_empty());
        let points = history.for_account(Harness::Claude, &provisional);
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].to_plan, "pro");
        assert!(laptop
            .quota_history(Harness::Claude, &max, 0)
            .unwrap()
            .is_empty());
        assert_eq!(
            laptop
                .quota_history(Harness::Claude, &provisional, 0)
                .unwrap()
                .len(),
            17
        );
        assert!(laptop.account_logins().unwrap().iter().any(|login| {
            login.harness == Harness::Claude
                && login.account_key == provisional
                && login.to_ms.is_none()
        }));
        let after = build_delta(&laptop, revision, options.clone()).unwrap();
        let repaired_revision = apply_delta(&mut peer, &device, &after).unwrap().revision;
        assert!(repaired_revision > revision);
        assert!(!has_max_pro(&peer));
        let shared_provisional = tokencup_store::devices::account_key_for_sync(&provisional);
        assert!(peer.peer_summaries().unwrap()[&device]
            .plans
            .iter()
            .any(|(_, key, point)| {
                key == shared_provisional.as_ref() && point.to_plan == "pro"
            }));
        drop(laptop);

        // Simulate a verified profile becoming available without a file stamp change.
        write_fixture(
            &home.join(".credentials.json"),
            r#"{"claudeAiOauth":{"accountUuid":"fixture-pro","subscriptionType":"pro"}}"#,
            10,
        );
        let real = ClaudeApi::new(&home).local_login().unwrap().account_key;
        {
            let mut identity_revision = state.claude_identity_revision.lock().unwrap();
            let mut laptop = state.lock_writer().unwrap();
            let mut rekeys = vec![(provisional.clone(), real.clone())];
            quota::apply_claude_rekeys(&state, &mut laptop, &mut identity_revision, &mut rekeys)
                .unwrap();
            assert!(rekeys.is_empty());
        }
        assert!(matches!(
            workers
                .sync
                .try_iter()
                .find(|request| !matches!(request, Request::QuotaSharesPending)),
            Some(Request::ClaudeProfileResolved)
        ));
        logins.record_current(&state).unwrap();
        assert!(
            matches!(&logins.official[&Harness::Claude].login, Login::Account(key) if key == &real)
        );
        let laptop = state.lock_writer().unwrap();
        assert!(laptop
            .quota_history(Harness::Claude, &provisional, 0)
            .unwrap()
            .is_empty());
        assert_eq!(
            laptop
                .quota_history(Harness::Claude, &real, 0)
                .unwrap()
                .len(),
            17
        );
        assert!(laptop.account_logins().unwrap().iter().any(|login| {
            login.harness == Harness::Claude && login.account_key == real && login.to_ms.is_none()
        }));
        let after = build_delta(&laptop, repaired_revision, options).unwrap();
        assert!(apply_delta(&mut peer, &device, &after).unwrap().revision > repaired_revision);
        assert!(!has_max_pro(&peer));
        assert!(peer.peer_summaries().unwrap()[&device]
            .plans
            .iter()
            .all(|(_, key, _)| { key != shared_provisional.as_ref() }));
    }

    #[cfg(windows)]
    #[test]
    fn plan_backfill_marks_partial_scan_done_and_never_rescans() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let (state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        let sessions = dir.path().join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        let locked_file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(sessions.join("rollout-locked.jsonl"))
            .unwrap();
        std::fs::write(sessions.join("rollout-readable.jsonl"), b"").unwrap();
        let rollout = CodexRollout::new(dir.path());
        let quitting = AtomicBool::new(true);
        assert!(backfill_plan_history(&state, &rollout, &quitting)
            .unwrap()
            .is_none());
        let reader = Store::open_read_only(&state.db).unwrap();
        assert!(!reader.plan_backfill_done().unwrap());

        quitting.store(false, Ordering::Relaxed);
        let stats = backfill_plan_history(&state, &rollout, &quitting)
            .unwrap()
            .unwrap();
        assert_eq!(stats.files_scanned, 1);
        assert_eq!(stats.files_skipped, 1);
        assert!(reader.plan_backfill_done().unwrap());
        let attempt = reader
            .kv_get::<i64>("subscription:plan-backfill-attempt-ms")
            .unwrap();
        assert!(attempt.is_some());
        drop(locked_file);
        assert!(backfill_plan_history(&state, &rollout, &quitting)
            .unwrap()
            .is_none());
        assert_eq!(
            reader
                .kv_get::<i64>("subscription:plan-backfill-attempt-ms")
                .unwrap(),
            attempt
        );
    }

    #[test]
    #[ignore = "headless unchanged-login pass timing"]
    fn unchanged_login_pass_timing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (state, _, _) = AppState::open(root.join("fixture.db")).unwrap();
        let mut sources = ProviderSources::default();
        sources
            .claude_settings
            .push(root.join("claude/settings.json"));
        sources.kimi_config = Some(root.join("kimi/config.toml"));
        sources.codex_config = Some(root.join("codex/config.toml"));
        sources.gemini_settings = Some(root.join("gemini/settings.json"));
        sources.qoder_settings = Some(root.join("qoder/settings.json"));
        sources.codebuddy_settings = Some(root.join("codebuddy/settings.json"));
        let mut logins = LoginDiscovery {
            sources,
            codex: Some(root.join("codex")),
            antigravity: Some(root.join("antigravity")),
            antigravity_quota_rekeyed: false,
            claude_identity_revision: 0,
            official: BTreeMap::new(),
            plans: KeyPlans::default(),
            applied: None,
            plan_dates_dirty: true,
        };
        logins.record(&state).unwrap();
        let mut samples = Vec::new();
        for _ in 0..500 {
            let start = Instant::now();
            logins.record(&state).unwrap();
            samples.push(start.elapsed().as_micros());
        }
        samples.sort_unstable();
        println!(
            "login passes {} median us {} p95 us {}",
            samples.len(),
            samples[250],
            samples[475]
        );
    }

    #[test]
    #[ignore = "read-only account discovery comparison"]
    fn local_login_counts() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        let mut logins = LoginDiscovery::local();
        let store = Store::open_read_only(&state.db).unwrap();
        logins.update_official(true);
        logins.update_plans(&state, &store).unwrap();
        for harness in [
            Harness::Claude,
            Harness::Codex,
            Harness::Antigravity,
            Harness::Gemini,
            Harness::Kimi,
            Harness::Qoder,
            Harness::Codebuddy,
        ] {
            let plan = logins.plans.logins.get(&harness);
            let official = logins.official.get(&harness).map(|probe| &probe.login);
            let old_kimi = || {
                let home = logins.sources.kimi_config.as_deref()?.parent()?;
                let count = std::fs::read_dir(home.join("credentials"))
                    .ok()?
                    .filter_map(Result::ok)
                    .filter(|entry| {
                        entry
                            .path()
                            .extension()
                            .is_some_and(|extension| extension == "json")
                    })
                    .count();
                (count == 1).then(|| official_login(&CodingPlan::from_kimi(home)))
            };
            let old_kimi = (harness == Harness::Kimi).then(old_kimi).flatten();
            let before = plan.or(match harness {
                Harness::Antigravity | Harness::Gemini => None,
                Harness::Kimi => old_kimi.as_ref(),
                Harness::Claude if cfg!(target_os = "macos") => official.filter(|_| {
                    logins
                        .sources
                        .claude_settings
                        .first()
                        .and_then(|path| path.parent())
                        .is_some_and(|home| home.join(".credentials.json").is_file())
                }),
                _ => official,
            });
            let after = plan.or(official);
            let count =
                |login: Option<&Login>| usize::from(matches!(login, Some(Login::Account(_))));
            println!(
                "{} {} {}",
                harness.display_name(),
                count(before),
                count(after)
            );
        }
    }

    fn write_fixture(path: &Path, body: impl AsRef<[u8]>, offset_seconds: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = std::fs::File::create(path).unwrap();
        file.write_all(body.as_ref()).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + offset_seconds),
        ))
        .unwrap();
    }

    fn check_rotation(state: &AppState, harness: Harness) {
        let rows: Vec<_> = Store::open_read_only(&state.db)
            .unwrap()
            .account_logins()
            .unwrap()
            .into_iter()
            .filter(|row| row.harness == harness)
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].account_key != rows[1].account_key);
        assert_eq!(rows[0].to_ms, Some(rows[1].from_ms));
        assert!(rows[1].to_ms.is_none());
    }

    pub(super) fn isolated_logins() -> LoginDiscovery {
        LoginDiscovery {
            sources: ProviderSources::default(),
            codex: None,
            antigravity: None,
            antigravity_quota_rekeyed: false,
            claude_identity_revision: 0,
            official: BTreeMap::new(),
            plans: KeyPlans::default(),
            applied: None,
            plan_dates_dirty: true,
        }
    }

    #[test]
    fn gemini_switch_opens_a_new_login_interval() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = dir.path().join("google_accounts.json");
        let mut logins = isolated_logins();
        logins.sources.gemini_settings = Some(dir.path().join("settings.json"));
        let (state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        write_fixture(
            &fixture,
            r#"{"active":"fixture-a@example.test","old":[]}"#,
            0,
        );
        logins.record(&state).unwrap();
        write_fixture(
            &fixture,
            r#"{"active":"fixture-b@example.test","old":[]}"#,
            2,
        );
        logins.record(&state).unwrap();
        check_rotation(&state, Harness::Gemini);
    }

    #[test]
    fn antigravity_rekey_persists_account_settings_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("settings.db");
        let (state, _, mut prefs) = AppState::open(db.clone()).unwrap();
        let key = "1111111111111111";
        let target = format!("antigravity:{key}");
        let unrelated = "codex:default".to_owned();
        let legacy = LEGACY_ANTIGRAVITY.to_owned();
        prefs.pinned_accounts = vec![unrelated.clone(), legacy.clone()];
        prefs.hidden_accounts = vec![legacy.clone()];
        prefs.dismissed_plans = Some(vec![legacy.clone()]);
        prefs
            .account_labels
            .insert(legacy.clone(), "previous label".into());
        prefs
            .account_labels
            .insert(target.clone(), "current label".into());
        prefs.subscriptions.push(tokencup_model::Subscription {
            id: legacy.clone(),
            harnesses: vec![Harness::Antigravity],
            model_prefixes: Vec::new(),
            label: "fixture".into(),
            monthly_usd: 12.0,
            billing_day: 5,
            since_ms: None,
            billing_source: None,
        });
        let (saved, revision) = {
            let mut writer = state.lock_writer().unwrap();
            settings::save(&mut writer, &prefs).unwrap();
            rekey_antigravity_account(&mut writer, &state, key)
                .unwrap()
                .settings
                .unwrap()
        };
        assert_eq!(revision, 1);
        assert_eq!(saved.pinned_accounts, [unrelated, target.clone()]);
        assert_eq!(saved.hidden_accounts, std::slice::from_ref(&target));
        assert_eq!(
            saved.dismissed_plans.as_deref(),
            Some(std::slice::from_ref(&target))
        );
        assert_eq!(saved.subscriptions[0].id, target);
        assert_eq!(saved.subscriptions[0].billing_day, 5);
        assert_eq!(saved.account_labels[&target], "current label");
        assert_eq!(saved.account_labels[&legacy], "previous label");
        drop(state);

        let (state, _, reopened) = AppState::open(db).unwrap();
        assert_eq!(reopened, saved);
        let mut writer = state.lock_writer().unwrap();
        let again = rekey_antigravity_account(&mut writer, &state, "2222222222222222").unwrap();
        assert!(again.settings.is_none());
        assert_eq!(settings::load(&writer).unwrap(), saved);
    }

    #[test]
    fn antigravity_recovers_settings_after_quota_moved_and_login_changed() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, mut prefs) = AppState::open(dir.path().join("settings.db")).unwrap();
        let mut writer = state.lock_writer().unwrap();
        let first = "1111111111111111";
        let second = "2222222222222222";
        prefs.pinned_accounts.push(LEGACY_ANTIGRAVITY.into());
        prefs
            .account_labels
            .insert(LEGACY_ANTIGRAVITY.into(), "retained".into());
        settings::save(&mut writer, &prefs).unwrap();
        writer
            .record_quota(tokencup_model::QuotaSnapshot {
                harness: Harness::Antigravity,
                account_key: "default".into(),
                account_label: None,
                vendor: None,
                provider_id: None,
                plan: None,
                source: tokencup_model::QuotaSource::Cli,
                fetched_ms: 1,
                windows: Vec::new(),
                credits_usd: None,
                error: None,
            })
            .unwrap();
        writer
            .record_account_login(Harness::Antigravity, Some(first), 2)
            .unwrap();
        assert_eq!(writer.rekey_legacy_antigravity_quota(first).unwrap(), 1);
        writer
            .record_account_login(Harness::Antigravity, Some(second), 3)
            .unwrap();
        let changes = rekey_antigravity_account(&mut writer, &state, second).unwrap();
        assert!(!changes.quota);
        let (saved, _) = changes.settings.unwrap();
        let target = format!("antigravity:{first}");
        assert_eq!(saved.pinned_accounts, std::slice::from_ref(&target));
        assert_eq!(saved.account_labels[&target], "retained");
    }

    #[test]
    fn antigravity_moves_quota_history_to_the_first_account_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = dir.path().join("google_accounts.json");
        let mut logins = isolated_logins();
        logins.antigravity = Some(dir.path().to_owned());
        let (state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        state
            .lock_writer()
            .unwrap()
            .record_quota(QuotaSnapshot {
                harness: Harness::Antigravity,
                account_key: "default".into(),
                account_label: None,
                vendor: None,
                provider_id: None,
                plan: None,
                source: QuotaSource::Cli,
                fetched_ms: 1,
                windows: Vec::new(),
                credits_usd: None,
                error: None,
            })
            .unwrap();
        write_fixture(&fixture, r#"{"active":{"accountId":"fixture-a"}}"#, 0);
        assert!(logins.record(&state).unwrap().quota);
        let store = Store::open_read_only(&state.db).unwrap();
        let first = store.account_logins().unwrap().remove(0).account_key;
        write_fixture(&fixture, r#"{"active":{"accountId":"fixture-b"}}"#, 2);
        assert!(!logins.record(&state).unwrap().quota);
        check_rotation(&state, Harness::Antigravity);
        let history = store
            .quota_history(Harness::Antigravity, &first, 0)
            .unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].fetched_ms, 1);
        assert!(history[0].account_key == first);
        assert!(store
            .quota_history(Harness::Antigravity, "default", 0)
            .unwrap()
            .is_empty());

        let mut later = history[0].clone();
        later.account_key = "default".into();
        later.fetched_ms = 2;
        state.lock_writer().unwrap().record_quota(later).unwrap();
        logins = isolated_logins();
        logins.antigravity = Some(dir.path().to_owned());
        assert!(!logins.record(&state).unwrap().quota);
        assert_eq!(
            store
                .quota_history(Harness::Antigravity, "default", 0)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn kimi_default_model_switch_selects_its_oauth_slot() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = dir.path().join("config.toml");
        let mut logins = isolated_logins();
        logins.sources.kimi_config = Some(fixture.clone());
        let (state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        write_fixture(
            &dir.path().join("credentials/first.json"),
            r#"{"account_id":"fixture-a"}"#,
            0,
        );
        write_fixture(
            &dir.path().join("credentials/second.json"),
            r#"{"account_id":"fixture-b"}"#,
            0,
        );
        let config = |model| {
            format!(
                r#"
default_model = "{model}"
[models.first]
provider = "first"
[models.second]
provider = "second"
[providers.first]
base_url = "https://api.kimi.com/coding/v1"
oauth = {{ storage = "file", key = "oauth/first" }}
[providers.second]
base_url = "https://api.kimi.com/coding/v1"
oauth = {{ storage = "file", key = "oauth/second" }}
"#
            )
        };
        write_fixture(&fixture, config("first"), 0);
        logins.record(&state).unwrap();
        write_fixture(&fixture, config("second"), 2);
        logins.record(&state).unwrap();
        check_rotation(&state, Harness::Kimi);
    }

    #[test]
    fn qoder_and_codebuddy_rotations_are_independent_sync_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let qoder = dir.path().join("qoder/settings.json");
        let codebuddy = dir.path().join("codebuddy/settings.json");
        let mut logins = isolated_logins();
        logins.sources.qoder_settings = Some(qoder.clone());
        logins.sources.codebuddy_settings = Some(codebuddy.clone());
        let (state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        let qoder_config =
            |key| format!(r#"{{"baseUrl":"https://api.kimi.com/coding","apiKey":"{key}"}}"#);
        let codebuddy_config = |key| {
            format!(
                r#"{{"env":{{"CODEBUDDY_BASE_URL":"https://api.kimi.com/coding","CODEBUDDY_API_KEY":"{key}"}}}}"#
            )
        };
        write_fixture(&qoder, qoder_config("fixture-a"), 0);
        write_fixture(&codebuddy, codebuddy_config("fixture-b"), 0);
        logins.record(&state).unwrap();
        write_fixture(&qoder, qoder_config("fixture-c"), 2);
        logins.record(&state).unwrap();
        check_rotation(&state, Harness::Qoder);
        let count = Store::open_read_only(&state.db)
            .unwrap()
            .account_logins()
            .unwrap()
            .iter()
            .filter(|row| row.harness == Harness::Codebuddy)
            .count();
        assert_eq!(count, 1);
        write_fixture(&codebuddy, codebuddy_config("fixture-d"), 2);
        logins.record(&state).unwrap();
        check_rotation(&state, Harness::Codebuddy);
    }

    #[test]
    fn login_probe_reuses_the_previous_observation_until_file_stamp_changes() {
        let mut probe = LoginProbe::default();
        let path = PathBuf::from("fixture");
        let time = SystemTime::UNIX_EPOCH;
        probe.update(vec![(path.clone(), Some((time, 1)))], || Login::SignedOut);
        probe.update(vec![(path.clone(), Some((time, 1)))], || {
            panic!("unchanged probe read its file")
        });
        probe.update(vec![(path, Some((time, 2)))], || {
            Login::Account("0000000000000001".into())
        });
        assert!(matches!(probe.login, Login::Account(_)));
    }

    #[test]
    fn claude_keychain_observations_can_change_without_a_credentials_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut probe = LoginProbe::default();
        probe_claude(&mut probe, dir.path(), |_| Some(None));
        assert!(matches!(probe.login, Login::Unknown));
        for key in ["0000000000000001", "0000000000000002"] {
            probe_claude(&mut probe, dir.path(), |_| {
                Some(Some(OfficialLogin {
                    account_key: key.into(),
                    plan: None,
                    billing_date: None,
                }))
            });
            assert!(matches!(&probe.login, Login::Account(current) if current == key));
        }
    }

    #[test]
    fn sync_applies_local_billing_dates_and_unchanged_observations_need_no_write() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        let home = dir.path().join("claude");
        let credentials = home.join(".credentials.json");
        let profile = home.join(".claude.json");
        write_fixture(
            &credentials,
            r#"{"claudeAiOauth":{"accountUuid":"fixture","subscriptionType":"pro"}}"#,
            0,
        );
        let mut logins = isolated_logins();
        logins
            .sources
            .claude_settings
            .push(home.join("settings.json"));
        write_fixture(
            &profile,
            r#"{"oauthAccount":{"accountUuid":"fixture","subscriptionCreatedAt":"unknown"}}"#,
            0,
        );
        logins.record(&state).unwrap();
        assert!(logins.apply_plan_dates(&state).unwrap().settings.is_none());
        write_fixture(
            &profile,
            r#"{"oauthAccount":{"accountUuid":"fixture","subscriptionCreatedAt":"2024-01-20T12:00:00Z"}}"#,
            2,
        );
        logins.record(&state).unwrap();
        let (prefs, _) = logins.apply_plan_dates(&state).unwrap().settings.unwrap();
        assert_eq!(prefs.subscriptions.len(), 1);
        assert_eq!(
            prefs.subscriptions[0].billing_source,
            Some(tokencup_model::BillingSource::Detected)
        );
        assert!(prefs.subscriptions[0].since_ms.is_some());

        let mut reader = Store::open_read_only(&state.db).unwrap();
        let login = logins.official[&Harness::Claude].official.as_ref().unwrap();
        assert!(settings::apply_plan_dates(
            &mut reader,
            &[ObservedPlan {
                harness: Harness::Claude,
                account_key: &login.account_key,
                plan: login.plan.as_deref(),
                billing_date: login.billing_date,
                at_ms: logins.official[&Harness::Claude].observed_ms,
            }]
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn codex_id_token_plan_changes_use_the_vendor_renewal_day() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        let path = dir.path().join("auth.json");
        let mut logins = isolated_logins();
        for (offset, fixture, plan, day, price) in [
            (
                1,
                include_str!("../../../../fixtures/quota/codex-plan-plus.json"),
                "plus",
                3,
                20.0,
            ),
            (
                2,
                include_str!("../../../../fixtures/quota/codex-plan-pro.json"),
                "pro",
                16,
                200.0,
            ),
        ] {
            write_fixture(&path, fixture, offset);
            probe_codex(
                logins.official.entry(Harness::Codex).or_default(),
                dir.path(),
            );
            let (prefs, _) = logins.apply_plan_dates(&state).unwrap().settings.unwrap();
            let sub = &prefs.subscriptions[0];
            assert_eq!(sub.billing_day, day);
            assert_eq!(sub.monthly_usd, price);
            assert_eq!(sub.since_ms, None);
            assert!(sub.label.ends_with(plan));
        }
        let reader = Store::open_read_only(&state.db).unwrap();
        let account = &logins.official[&Harness::Codex]
            .official
            .as_ref()
            .unwrap()
            .account_key;
        let history = reader.plan_history().unwrap();
        let point = &history.for_account(Harness::Codex, account)[1];
        assert_eq!(point.from_plan.as_deref(), Some("plus"));
        assert_eq!(point.to_plan, "pro");
        assert_eq!(point.source, PlanSource::Login);
    }

    #[test]
    fn sync_records_a_file_backed_login_and_closes_it_when_credentials_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = dir.path().join(".credentials.json");
        std::fs::write(
            &fixture,
            include_bytes!("../../../../fixtures/quota/claude-api-expired-credentials.json"),
        )
        .unwrap();
        let (state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        let mut sources = ProviderSources::default();
        sources
            .claude_settings
            .push(dir.path().join("settings.json"));
        let mut logins = LoginDiscovery {
            sources,
            codex: None,
            antigravity: None,
            antigravity_quota_rekeyed: false,
            claude_identity_revision: 0,
            official: BTreeMap::new(),
            plans: KeyPlans::default(),
            applied: None,
            plan_dates_dirty: true,
        };
        let before = now_ms();
        logins.record(&state).unwrap();
        let reader = Store::open_read_only(&state.db).unwrap();
        let initial = reader.account_logins().unwrap();
        assert_eq!(initial.len(), 1);
        assert!(initial[0].from_ms >= before && initial[0].to_ms.is_none());
        logins.record(&state).unwrap();
        assert_eq!(reader.account_logins().unwrap(), initial);
        std::fs::remove_file(fixture).unwrap();
        logins.record(&state).unwrap();
        let logged_out = reader.account_logins().unwrap();
        assert_eq!(logged_out.len(), 1);
        assert!(logged_out[0].to_ms.is_some());
    }

    #[test]
    fn active_key_plan_supersedes_the_official_login_and_tracks_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        std::fs::write(
            dir.path().join(".credentials.json"),
            include_bytes!("../../../../fixtures/quota/claude-api-expired-credentials.json"),
        )
        .unwrap();
        let save_config = |key, time| {
            let file = std::fs::File::create(&settings).unwrap();
            serde_json::to_writer(
                &file,
                &serde_json::json!({ "env": {
                    "ANTHROPIC_BASE_URL": "https://api.kimi.com/coding",
                    "ANTHROPIC_AUTH_TOKEN": key,
                }}),
            )
            .unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(time))
                .unwrap();
        };
        let (state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        let mut sources = ProviderSources::default();
        sources.claude_settings.push(settings.clone());
        let mut logins = LoginDiscovery {
            sources,
            codex: None,
            antigravity: None,
            antigravity_quota_rekeyed: false,
            claude_identity_revision: 0,
            official: BTreeMap::new(),
            plans: KeyPlans::default(),
            applied: None,
            plan_dates_dirty: true,
        };
        logins.record(&state).unwrap();
        let stamp = SystemTime::now();
        save_config("synthetic-a", stamp);
        logins.record(&state).unwrap();
        let active = ProviderCatalog::new(&logins.sources, &OsKeychain, false)
            .list(&ProviderData::default())
            .into_iter()
            .find(|config| {
                config.origin == ProviderOrigin::HarnessConfig && config.active_in_harness
            })
            .unwrap();
        save_config("synthetic-b", stamp + Duration::from_secs(2));
        logins.record(&state).unwrap();
        let rows = Store::open_read_only(&state.db)
            .unwrap()
            .account_logins()
            .unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            Some(rows[1].account_key.as_str()),
            active.account_key.as_deref()
        );
        assert!(
            rows[0].account_key != rows[1].account_key
                && rows[1].account_key != rows[2].account_key
        );
        assert_eq!(rows[0].to_ms, Some(rows[1].from_ms));
        assert_eq!(rows[1].to_ms, Some(rows[2].from_ms));
        assert!(rows[2].to_ms.is_none());
    }

    struct PausedReplay {
        source: tokencup_collector::claude::ClaudeSource,
        caught_up: AtomicBool,
        replay_started: mpsc::Sender<()>,
        resume: Mutex<Receiver<()>>,
    }

    impl UsageSource for PausedReplay {
        fn harness(&self) -> Harness {
            self.source.harness()
        }

        fn watch_roots(&self) -> Vec<PathBuf> {
            self.source.watch_roots()
        }

        fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
            if self.caught_up.swap(true, Ordering::Relaxed) {
                self.replay_started.send(()).unwrap();
                self.resume
                    .lock()
                    .unwrap()
                    .recv_timeout(HANDSHAKE_TIMEOUT)
                    .expect("settings write did not release the paused replay");
            }
            self.source.sync(sink)
        }
    }

    #[test]
    fn settings_write_completes_during_replay_without_duplicating_usage() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("projects/fixture");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("fixture.jsonl"),
            include_bytes!("../../../../fixtures/claude/request-timing.jsonl"),
        )
        .unwrap();
        let (state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        let (replay_started, started) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        let source = PausedReplay {
            source: tokencup_collector::claude::ClaudeSource::new(dir.path()),
            caught_up: AtomicBool::new(false),
            replay_started,
            resume: Mutex::new(paused),
        };
        let mut writer = SyncWriter::open(&state).unwrap();
        // Exercise writer access without competing for the process-wide replay slot.
        writer.throttle_parser_replay = false;
        let initial = tokencup_store::sync_usage_source(&mut writer, &source.source, 0).unwrap();
        assert!(initial.events_inserted > 0 && initial.errors.is_empty());
        let reader = Store::open_read_only(&state.db).unwrap();
        let before = reader.event_count_by_harness().unwrap();
        std::thread::scope(|scope| {
            let replay = scope.spawn(|| tokencup_store::sync_usage_source(&mut writer, &source, 1));
            started
                .recv_timeout(HANDSHAKE_TIMEOUT)
                .expect("parser replay did not start");
            let start = Instant::now();
            let saved = (|| {
                let mut store = state.lock_writer()?;
                let mut prefs = settings::load(&store).map_err(crate::state::store_error)?;
                prefs.theme = tokencup_model::ThemePref::Dark;
                settings::save(&mut store, &prefs).map_err(crate::state::store_error)
            })();
            let elapsed = start.elapsed();
            resume.send(()).unwrap();
            saved.unwrap();
            assert!(elapsed < Duration::from_secs(1));
            let result = replay.join().unwrap().unwrap();
            assert!(result.errors.is_empty());
            assert_eq!(result.files_changed, 1);
            assert_eq!(result.events_inserted, 0);
        });
        assert_eq!(reader.event_count_by_harness().unwrap(), before);
        assert_eq!(
            settings::load(&reader).unwrap().theme,
            tokencup_model::ThemePref::Dark
        );
    }

    #[test]
    fn usage_changes_emit_once_per_second_and_count_only_new_ids() {
        let mut changes = UsageChanges::default();
        let now = Instant::now();
        changes.add(Harness::Claude, &SyncStats::default());
        assert!(changes.take_due(now, 12).is_none());
        let stats = SyncStats {
            events_inserted: 3,
            ..Default::default()
        };
        changes.add(Harness::Codex, &stats);
        assert_eq!(changes.take_due(now, 12).unwrap().new_events, 3);

        changes.add(Harness::Codex, &stats);
        changes.add(Harness::Claude, &stats);
        changes.add(Harness::Codex, &stats);
        assert!(changes
            .take_due(now + Duration::from_millis(999), 13)
            .is_none());
        let combined = changes.take_due(now + EMIT_INTERVAL, 14).unwrap();
        assert_eq!(combined.new_events, 9);
        assert_eq!(combined.ts_ms, 14);
        assert_eq!(combined.harnesses, [Harness::Claude, Harness::Codex]);
        assert!(changes.take_due(now + 2 * EMIT_INTERVAL, 15).is_none());

        changes.add(
            Harness::Claude,
            &SyncStats {
                files_changed: 1,
                ..Default::default()
            },
        );
        let replay = changes.take_due(now + 2 * EMIT_INTERVAL, 16).unwrap();
        assert_eq!(replay.new_events, 0);
        assert_eq!(replay.harnesses, [Harness::Claude]);

        changes.plan_history_changed = true;
        let history = changes.take_due(now + 3 * EMIT_INTERVAL, 17).unwrap();
        assert_eq!(history.new_events, 0);
        assert!(history.harnesses.is_empty());
        assert!(changes.take_due(now + 4 * EMIT_INTERVAL, 18).is_none());
        changes.projects_changed = true;
        let project_only = changes.take_due(now + 4 * EMIT_INTERVAL, 19).unwrap();
        assert_eq!(project_only.new_events, 0);
        assert!(project_only.harnesses.is_empty());
        assert!(changes.take_due(now + 5 * EMIT_INTERVAL, 20).is_none());
    }

    #[test]
    fn last_success_is_available_before_startup_catch_up() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("fixture.db");
        let project = dir.path().join("projects/fixture");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("fixture.jsonl"),
            include_bytes!("../../../../fixtures/claude/request-timing.jsonl"),
        )
        .unwrap();
        let sources: Vec<Arc<dyn UsageSource>> = vec![Arc::new(
            tokencup_collector::claude::ClaudeSource::new(dir.path()),
        )];
        let saved = {
            let (state, _, _) = AppState::open(db.clone()).unwrap();
            run_pass(
                &state,
                &sources,
                true,
                &BTreeSet::new(),
                &mut UsageChanges::default(),
                true,
                &Watchdog::default(),
            );
            let status = state.sync_status().unwrap();
            status
                .sources
                .iter()
                .find(|s| s.harness == Harness::Claude)
                .unwrap()
                .last_sync_ms
                .unwrap()
        };
        let (state, _, _) = AppState::open(db).unwrap();
        let status = state.sync_status().unwrap();
        assert!(status.syncing);
        assert_eq!(
            status
                .sources
                .iter()
                .find(|s| s.harness == Harness::Claude)
                .unwrap()
                .last_sync_ms,
            Some(saved)
        );
    }

    #[test]
    fn watcher_routes_a_changed_path_to_live_and_the_harness_to_usage() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("projects/fixture");
        std::fs::create_dir_all(&project).unwrap();
        let (state, workers, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        state.usage_visible.store(true, Ordering::Release);
        let sources: Vec<Arc<dyn UsageSource>> = vec![Arc::new(
            tokencup_collector::claude::ClaudeSource::new(dir.path()),
        )];
        let watcher = Watcher::start(&state).unwrap();
        watcher.update_and_wait(&sources);
        let transcript = project.join("fixture.jsonl");
        std::fs::write(&transcript, b"{}\n").unwrap();
        let transcript = transcript.canonicalize().unwrap();
        let request = workers
            .sync
            .recv_timeout(HANDSHAKE_TIMEOUT)
            .expect("filesystem watcher did not report the change");
        assert!(matches!(request, Request::WatchPending));
        let due = watcher.deadline(true).unwrap();
        let batch = watcher.take_due(true, due).unwrap();
        batch.publish_live(&state);
        let update = workers
            .live_sessions
            .recv_timeout(HANDSHAKE_TIMEOUT)
            .expect("filesystem watcher did not publish the live change");
        let live_sessions::Request::Changed(paths) = update else {
            panic!("expected paths from the watcher");
        };
        assert!(paths.contains(&(Harness::Claude, transcript)));
        assert_eq!(batch.affected, BTreeSet::from([Harness::Claude]));
        assert!(batch
            .claude
            .is_some_and(|paths| paths.contains(Path::new("fixture/fixture.jsonl"))));
    }

    #[test]
    fn watcher_ingests_appends_to_active_logs_before_periodic_sync() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("fixture.db");
        let claude = dir.path().join("projects/fixture/fixture.jsonl");
        let codex = dir.path().join("sessions/2026/11/26/rollout-fixture.jsonl");
        let claude_data = include_str!("../../../../fixtures/claude/request-timing.jsonl");
        let codex_data = include_str!("../../../../fixtures/codex/request-timing.jsonl");
        let fixtures = [(&claude, claude_data, 1), (&codex, codex_data, 5)];
        for (path, data, prefix) in fixtures {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut file = std::fs::File::create(path).unwrap();
            for line in data.lines().take(prefix) {
                writeln!(file, "{line}").unwrap();
            }
        }
        let (state, workers, _) = AppState::open(db.clone()).unwrap();
        let sources: Vec<Arc<dyn UsageSource>> = vec![
            Arc::new(tokencup_collector::claude::ClaudeSource::new(dir.path())),
            Arc::new(tokencup_collector::codex::CodexSource::new(dir.path())),
        ];
        let mut changes = UsageChanges::default();
        let watchdog = Watchdog::default();
        let watcher = Watcher::start(&state).unwrap();
        watcher.update_and_wait(&sources);
        run_pass(
            &state,
            &sources,
            true,
            &BTreeSet::new(),
            &mut changes,
            true,
            &watchdog,
        );
        assert_eq!(changes.count, 0);
        let appends = fixtures.map(|(path, data, prefix)| {
            let file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            (file, data.lines().nth(prefix).unwrap())
        });
        let start = Instant::now();
        for (mut file, line) in appends {
            writeln!(file, "{line}").unwrap();
        }
        let ingestion_limit = Duration::from_secs(5);
        let deadline = start + ingestion_limit;
        while changes.count < 2 {
            let wake = watcher.deadline(true).unwrap_or(deadline).min(deadline);
            let now = Instant::now();
            assert!(now < deadline, "expected usage before the recovery scan");
            let _ = workers
                .sync
                .recv_timeout(wake.saturating_duration_since(now));
            let Some(batch) = watcher.take_due(true, Instant::now()) else {
                continue;
            };
            run_pass(
                &state,
                &sources,
                false,
                &batch.affected,
                &mut changes,
                false,
                &watchdog,
            );
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed < ingestion_limit,
            "expected usage before the recovery scan"
        );
        assert_eq!(changes.count, 2);
        assert_eq!(
            changes.harnesses,
            BTreeSet::from([Harness::Claude, Harness::Codex])
        );
        assert!(tokencup_store::Store::open_read_only(db)
            .unwrap()
            .last_event_ms()
            .unwrap()
            .is_some());
        println!("Watched append committed in {} ms", elapsed.as_millis());
    }
}
