//! API-key providers. Listing and editing metadata never runs a quota request.

mod balance;
mod cc_switch;
mod discovery;
mod harness_config;
mod keychain;
mod plans;
mod volcengine;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::PathBuf;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use tokencup_model::{
    Harness, ProviderConfig, ProviderInput, ProviderOrigin, QuotaSnapshot, QuotaSource,
};

use crate::net::{fail, proxy};
use crate::{account_hash, harness_home, now_ms, snapshot, QuotaAttempt};

use self::cc_switch::CcSwitch;
use self::discovery::Discovery;
use self::harness_config::ConfigFile;
pub use self::keychain::{OsKeychain, Secret, SecretResult, SecretStore};
use self::plans::Kind;
pub use self::plans::{QuotaClient, QuotaHttp};

pub const MANUAL_KEY: &str = "providers:manual";
pub const STATE_KEY: &str = "providers:state";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualProvider {
    id: String,
    name: String,
    base_url: String,
    created_ms: i64,
    #[serde(default)]
    has_key: bool,
    #[serde(default)]
    app: Option<Harness>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    fast_model: Option<String>,
}

#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProviderState {
    quota_enabled: bool,
    last_sync_ms: Option<i64>,
    last_error: Option<String>,
    account_key: Option<String>,
    authorized_scope: Option<String>,
    /// The user's explicit quota switch; `None` means the default for the platform.
    user_choice: Option<bool>,
}

pub type ManualProviders = BTreeMap<String, ManualProvider>;
pub type ProviderStates = BTreeMap<String, ProviderState>;

#[derive(Default)]
pub struct ProviderData {
    pub manual: ManualProviders,
    pub states: ProviderStates,
    /// Poll domestic platforms without a Sync (`AppSettings.quotaNetworkAuto`). Not persisted.
    pub auto_domestic: bool,
}

/// Paths used to discover read-only configuration sources.
#[derive(Default)]
pub struct ProviderSources {
    pub cc_switch_db: Option<PathBuf>,
    pub claude_settings: Vec<PathBuf>,
    pub kimi_config: Option<PathBuf>,
    pub codex_config: Option<PathBuf>,
    pub gemini_settings: Option<PathBuf>,
    pub qoder_settings: Option<PathBuf>,
    pub codebuddy_settings: Option<PathBuf>,
    discovery: Discovery,
}

impl ProviderSources {
    pub fn local() -> Self {
        Self {
            cc_switch_db: std::env::var_os("TOKENCUP_CC_SWITCH_DB")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|home| home.join(".cc-switch/cc-switch.db"))),
            claude_settings: crate::harness_homes("CLAUDE_CONFIG_DIR", ".claude")
                .into_iter()
                .map(|home| home.join("settings.json"))
                .collect(),
            kimi_config: harness_home("KIMI_CODE_HOME", ".kimi-code")
                .map(|home| home.join("config.toml")),
            codex_config: harness_home("CODEX_HOME", ".codex").map(|home| home.join("config.toml")),
            gemini_settings: harness_home("GEMINI_CLI_HOME", "")
                .map(|home| home.join(".gemini/settings.json")),
            qoder_settings: harness_home("QODER_CONFIG_DIR", ".qoder")
                .map(|home| home.join("settings.json")),
            codebuddy_settings: harness_home("CODEBUDDY_CONFIG_DIR", ".codebuddy")
                .map(|home| home.join("settings.json")),
            ..Self::default()
        }
    }
}

pub struct ProviderCatalog<'a> {
    cc_switch: Option<CcSwitch>,
    sources: &'a ProviderSources,
    secrets: &'a dyn SecretStore,
    check_changes: bool,
}

#[derive(Clone, Copy)]
pub enum FetchMode<'a> {
    Poll,
    Hidden(&'a [Harness]),
    Refresh,
    Sync(Option<&'a [String]>),
}

impl FetchMode<'_> {
    pub fn automatic(self) -> bool {
        matches!(self, Self::Poll | Self::Hidden(_))
    }
}

/// A hint can become stale when an upstream provider rotates its credentials.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AccountMatch {
    Hint,
    Resolved,
}

/// A validated credential change. Persist the matching metadata before applying it.
pub struct SecretChange {
    id: String,
    change: Change,
}

enum Change {
    Keep,
    Set(Secret),
    Delete,
}

impl SecretChange {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn apply(self, secrets: &dyn SecretStore) -> SecretResult<()> {
        match self.change {
            Change::Keep => Ok(()),
            Change::Set(key) => secrets.set(&self.id, key.trim()),
            Change::Delete => secrets.delete(&self.id),
        }
    }
}

impl<'a> ProviderCatalog<'a> {
    pub fn new(
        sources: &'a ProviderSources,
        secrets: &'a dyn SecretStore,
        read_cc_switch: bool,
    ) -> Self {
        Self {
            cc_switch: sources
                .cc_switch_db
                .clone()
                .filter(|_| read_cc_switch)
                .map(CcSwitch::new),
            sources,
            secrets,
            check_changes: true,
        }
    }

    pub fn list(&self, data: &ProviderData) -> Vec<ProviderConfig> {
        self.entries(data)
            .iter()
            .map(|entry| entry.config(data))
            .collect()
    }

    /// Use discovery metadata already refreshed by the desktop's file watcher.
    pub fn cached(mut self) -> Self {
        self.check_changes = false;
        self
    }

    pub fn save(
        &self,
        data: &mut ProviderData,
        mut input: ProviderInput,
    ) -> SecretResult<SecretChange> {
        let key = input.api_key.take().map(Secret::new);
        let name = input.name.trim();
        if name.is_empty() {
            return Err("Provider name is required");
        }
        let Some(url) = clean_url(&input.base_url) else {
            return Err("Enter an HTTP or HTTPS base URL without credentials, query parameters or a fragment");
        };
        let model = input
            .model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let fast_model = input
            .fast_model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let id = match input.id {
            Some(id) if data.manual.contains_key(&id) => id,
            Some(_) => return Err("Only existing manual providers can be edited"),
            None => format!("manual:{}", uuid::Uuid::new_v4()),
        };
        let previous = data.manual.get(&id);
        // Keeping a key is only valid on the original origin. Changing
        // providers must never forward a stored key to another vendor.
        if key.is_none()
            && previous.is_some_and(|provider| {
                provider.has_key
                    && !clean_url(&provider.base_url)
                        .is_some_and(|old| old.origin() == url.origin())
            })
        {
            return Err("Enter a key for the new provider address");
        }
        let old_key = if previous.is_some_and(|provider| provider.has_key) {
            self.secrets.get(&id)?
        } else {
            None
        };
        if [key.as_ref(), old_key.as_ref()]
            .into_iter()
            .flatten()
            .any(|key| {
                let key = key.trim();
                !key.is_empty()
                    && [Some(name), Some(url.as_str()), model, fast_model]
                        .into_iter()
                        .flatten()
                        .any(|field| field.contains(key))
            })
        {
            return Err("Credentials must be entered in the API key field");
        }
        // A supplied identifier must be an existing manual entry.
        let created_ms = previous.map_or_else(now_ms, |provider| provider.created_ms);
        let has_key = key.as_ref().map_or_else(
            || previous.is_some_and(|provider| provider.has_key),
            |key| !key.trim().is_empty(),
        );
        if key.is_some() || previous.is_some_and(|provider| provider.base_url != url.as_str()) {
            data.states.remove(&id);
        }
        if let Some((key, kind)) = key
            .as_ref()
            .filter(|key| has_key && !key.trim().is_empty())
            .zip(Kind::detect(&url))
        {
            data.states.insert(
                id.clone(),
                ProviderState {
                    account_key: Some(api_key_account(kind, key)),
                    authorized_scope: Some(account_hash(&[url.as_str()])),
                    ..ProviderState::default()
                },
            );
        }
        data.manual.insert(
            id.clone(),
            ManualProvider {
                id: id.clone(),
                name: name.to_owned(),
                base_url: url.into(),
                created_ms,
                has_key,
                app: input.app,
                model: model.map(str::to_owned),
                fast_model: fast_model.map(str::to_owned),
            },
        );
        let change = match key {
            Some(key) if has_key => Change::Set(key),
            Some(_) => Change::Delete,
            None => Change::Keep,
        };
        Ok(SecretChange { id, change })
    }

    pub fn delete(&self, data: &mut ProviderData, id: String) -> SecretResult<SecretChange> {
        if data.manual.remove(&id).is_none() {
            return Err("Only existing manual providers can be deleted");
        }
        data.states.remove(&id);
        Ok(SecretChange {
            id,
            change: Change::Delete,
        })
    }

    pub fn set_quota(
        &self,
        data: &mut ProviderData,
        id: &str,
        enabled: bool,
    ) -> SecretResult<ProviderConfig> {
        let entry = self
            .entries(data)
            .into_iter()
            .find(|entry| entry.id == id)
            .ok_or("Provider not found")?;
        if entry.key_quota_kind().is_none() {
            return Err("This provider has no API-key quota endpoint");
        }
        let scope = entry.scope();
        let state = data.states.entry(id.to_owned()).or_default();
        if state.authorized_scope != scope {
            *state = ProviderState::default();
            state.authorized_scope = scope;
        }
        state.quota_enabled = enabled;
        state.user_choice = Some(enabled);
        Ok(entry.config(data))
    }

    /// Fetch using the proxy configured for each selected harness.
    pub fn fetch_with_harness_proxies(
        &self,
        data: &mut ProviderData,
        mode: FetchMode<'_>,
    ) -> Vec<QuotaSnapshot> {
        self.fetch_scheduled(data, mode, None, |_, _, _| true)
            .into_iter()
            .map(|attempt| attempt.snapshot)
            .collect()
    }

    /// Fetch using a caller-supplied transport.
    pub fn fetch(
        &self,
        data: &mut ProviderData,
        mode: FetchMode<'_>,
        http: &dyn QuotaHttp,
    ) -> Vec<QuotaSnapshot> {
        self.fetch_scheduled(data, mode, Some(http), |_, _, _| true)
            .into_iter()
            .map(|attempt| attempt.snapshot)
            .collect()
    }

    /// Check the cached account hint before reading credentials, then check the resolved account
    /// before requesting quota. Entries which defer leave their stored state intact.
    pub fn fetch_scheduled(
        &self,
        data: &mut ProviderData,
        mode: FetchMode<'_>,
        http: Option<&dyn QuotaHttp>,
        mut select: impl FnMut(&str, bool, AccountMatch) -> bool,
    ) -> Vec<QuotaAttempt> {
        let entries = self.entries(data);
        let mut groups: BTreeMap<String, Account<'_>> = BTreeMap::new();
        let mut snapshots = Vec::new();
        let now = now_ms();
        for entry in &entries {
            let Some(kind) = entry.key_quota_kind() else {
                continue;
            };
            let automatic = entry.polls(data);
            let selected = match mode {
                FetchMode::Poll => automatic,
                FetchMode::Hidden(harnesses) => {
                    automatic && harnesses.contains(&entry.harness(kind))
                }
                FetchMode::Refresh | FetchMode::Sync(None) => {
                    entry.state(data).and_then(|state| state.user_choice) != Some(false)
                }
                FetchMode::Sync(Some(ids)) => ids.contains(&entry.id),
            };
            if !selected {
                continue;
            }
            let fallback = || account_hash(&["provider:", &entry.id]);
            let hint = entry.account_key(data).unwrap_or_else(fallback);
            if !select(&hint, automatic, AccountMatch::Hint) {
                continue;
            }

            let key = self.secret(entry).and_then(|key| {
                key.filter(|key| !key.trim().is_empty())
                    .ok_or("Provider credentials are unavailable")
            });
            match key {
                Ok(key) => {
                    let hash = api_key_account(kind, &key);
                    let account = groups.entry(hash).or_insert_with(|| Account {
                        entries: Vec::new(),
                        key,
                    });
                    account.entries.push(entry);
                }
                Err(error) => {
                    if !select(&hint, automatic, AccountMatch::Resolved) {
                        continue;
                    }
                    entry.record_attempt(data, mode, &hint, now, Some(error));
                    snapshots.push(fail(entry.snapshot(kind, hint, now), error).into());
                }
            }
        }
        groups.retain(|key, account| {
            select(
                key,
                account.entries.iter().any(|entry| entry.polls(data)),
                AccountMatch::Resolved,
            )
        });
        let mut jobs: Vec<_> = groups.into_iter().collect();
        for batch in jobs.chunks_mut(8) {
            std::thread::scope(|scope| {
                let pending: Vec<_> = batch
                    .iter_mut()
                    .map(|(key, account)| {
                        account
                            .entries
                            .sort_by(|a, b| preference(a).cmp(&preference(b)));
                        let chosen = account.entries[0];
                        scope.spawn(move || {
                            let kind = chosen.kind()?;
                            let endpoint = chosen.endpoint()?;
                            let secret = std::mem::take(&mut account.key);
                            let client;
                            let http = match http {
                                Some(http) => http,
                                None => {
                                    client = QuotaClient::new(chosen.proxy_settings(self.sources));
                                    &client
                                }
                            };
                            let mut attempt = kind.fetch(
                                http,
                                endpoint,
                                secret.trim(),
                                chosen.snapshot(kind, key.clone(), now),
                            );
                            let quota = &mut attempt.snapshot;
                            // Plan names are optional response metadata and may be untrusted.
                            if quota
                                .plan
                                .as_ref()
                                .is_some_and(|plan| plan.contains(secret.trim()))
                            {
                                quota.plan = None;
                                quota.account_label = Some(chosen.name.clone());
                            }
                            Some((account.entries.as_slice(), attempt))
                        })
                    })
                    .collect();
                for task in pending {
                    if let Ok(Some((entries, attempt))) = task.join() {
                        let snapshot = &attempt.snapshot;
                        for entry in entries {
                            entry.record_attempt(
                                data,
                                mode,
                                &snapshot.account_key,
                                now,
                                snapshot.error.as_deref(),
                            );
                        }
                        snapshots.push(attempt);
                    }
                }
            });
        }
        snapshots
    }

    fn entries(&self, data: &ProviderData) -> Vec<Entry> {
        let read_cc_switch = self.cc_switch.is_some();
        if self.check_changes {
            self.sources.refresh_discovery(read_cc_switch);
        }
        let mut entries = self.sources.discovered_entries(read_cc_switch);
        entries.extend(data.manual.values().map(|provider| Entry {
            id: provider.id.clone(),
            name: provider.name.clone(),
            source: Source::Manual,
            app: provider.app,
            url: clean_url(&provider.base_url),
            endpoint_override: None,
            active: false,
            has_key: provider.has_key,
            official: false,
            model: provider.model.clone(),
            fast_model: provider.fast_model.clone(),
        }));
        entries
    }

    fn secret(&self, entry: &Entry) -> SecretResult<Option<Secret>> {
        let key = match &entry.source {
            Source::Manual => return self.secrets.get(&entry.id),
            Source::CcSwitch { app, id } => self
                .cc_switch
                .as_ref()
                .and_then(|cc| cc.secret(entry, app, id)),
            Source::Harness { file, profile, .. } => {
                file.secret(profile.as_deref(), entry.endpoint())
            }
        };
        Ok(key)
    }
}

fn api_key_account(kind: Kind, key: &str) -> String {
    entry_account(kind.id(), key)
}

fn entry_account(scope: &str, key: &str) -> String {
    account_hash(&[scope, ":", key.trim()])
}

pub(super) fn clean_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

#[derive(Clone)]
enum Source {
    Manual,
    CcSwitch {
        app: String,
        id: String,
    },
    Harness {
        file: ConfigFile,
        profile: Option<String>,
        fingerprint: Option<String>,
    },
}

#[derive(Clone)]
struct Entry {
    id: String,
    name: String,
    source: Source,
    app: Option<Harness>,
    url: Option<Url>,
    endpoint_override: Option<Url>,
    active: bool,
    has_key: bool,
    official: bool,
    model: Option<String>,
    fast_model: Option<String>,
}

impl Entry {
    fn proxy_settings(&self, sources: &ProviderSources) -> proxy::ProxySettings {
        let (config, profile) = match &self.source {
            Source::Harness { file, profile, .. } => (file.path.parent(), profile.as_deref()),
            _ => {
                let primary = match self.app {
                    Some(Harness::Claude) => sources.claude_settings.first(),
                    Some(Harness::Kimi) => sources.kimi_config.as_ref(),
                    _ => None,
                };
                (primary.and_then(|path| path.parent()), None)
            }
        };
        proxy::settings(self.app, config, profile)
    }

    #[allow(clippy::too_many_arguments)]
    fn external(
        source: Source,
        id: String,
        name: String,
        app: Option<Harness>,
        url: Option<Url>,
        endpoint_override: Option<Url>,
        active: bool,
        has_key: bool,
        official: bool,
    ) -> Self {
        Self {
            source,
            id,
            name,
            app,
            url,
            endpoint_override,
            active,
            has_key,
            official,
            model: None,
            fast_model: None,
        }
    }

    fn endpoint(&self) -> Option<&Url> {
        self.endpoint_override.as_ref().or(self.url.as_ref())
    }

    fn kind(&self) -> Option<Kind> {
        (!self.official)
            .then(|| self.endpoint().and_then(Kind::detect))
            .flatten()
    }

    fn key_quota_kind(&self) -> Option<Kind> {
        self.kind()
            .filter(|_| !matches!(self.source, Source::Harness { .. }) || self.has_key)
    }

    // If a read-only entry is edited upstream, require Sync again before using
    // a different endpoint. The scope is a fingerprint of the non-secret URL.
    fn scope(&self) -> Option<String> {
        self.endpoint().map(|url| account_hash(&[url.as_str()]))
    }

    /// Polled on the regular quota pass: the user's switch if set, else after a Sync, else domestic platforms.
    fn polls(&self, data: &ProviderData) -> bool {
        let Some(kind) = self.key_quota_kind() else {
            return false;
        };
        match self.state(data) {
            Some(ProviderState {
                user_choice: Some(choice),
                ..
            }) => *choice,
            Some(state) if state.quota_enabled => true,
            _ => data.auto_domestic && kind.domestic(),
        }
    }

    fn state<'a>(&self, data: &'a ProviderData) -> Option<&'a ProviderState> {
        data.states
            .get(&self.id)
            .filter(|state| state.authorized_scope == self.scope())
    }

    fn account_key(&self, data: &ProviderData) -> Option<String> {
        match &self.source {
            Source::Harness { fingerprint, .. } => fingerprint.clone(),
            _ => self.state(data).and_then(|state| state.account_key.clone()),
        }
    }

    fn record_attempt(
        &self,
        data: &mut ProviderData,
        mode: FetchMode<'_>,
        key: &str,
        now: i64,
        error: Option<&str>,
    ) {
        let automatic = self.polls(data);
        let scope = self.scope();
        let state = data.states.entry(self.id.clone()).or_default();
        if state.authorized_scope != scope {
            *state = ProviderState::default();
        }
        state.authorized_scope = scope;
        state.quota_enabled = automatic || matches!(mode, FetchMode::Sync(Some(_)));
        if matches!(mode, FetchMode::Sync(Some(_))) {
            state.user_choice = Some(true);
        }
        state.account_key = Some(key.into());
        state.last_sync_ms = Some(now);
        state.last_error = error.map(str::to_owned);
    }

    fn config(&self, data: &ProviderData) -> ProviderConfig {
        let state = self.state(data);
        let kind = self.kind();
        ProviderConfig {
            id: self.id.clone(),
            name: self.name.clone(),
            origin: match self.source {
                Source::CcSwitch { .. } => ProviderOrigin::CcSwitch,
                Source::Harness { .. } => ProviderOrigin::HarnessConfig,
                Source::Manual => ProviderOrigin::Manual,
            },
            app: self.app,
            base_url: self.url.as_ref().map(ToString::to_string),
            kind: if self.official {
                Some("official_login".into())
            } else {
                kind.map(|kind| kind.id().into())
            },
            quota_supported: self.key_quota_kind().is_some()
                || (self.official
                    && matches!(
                        self.app,
                        Some(
                            Harness::Claude | Harness::Codex | Harness::Antigravity | Harness::Kimi
                        )
                    )),
            has_key: self.has_key,
            account_key: self.account_key(data),
            quota_enabled: self.polls(data),
            active_in_harness: self.active,
            last_sync_ms: state.and_then(|state| state.last_sync_ms),
            last_error: state.and_then(|state| state.last_error.clone()),
            model: self.model.clone(),
            fast_model: self.fast_model.clone(),
            switchable: false,
            switch_blocked: None,
        }
    }

    fn snapshot(&self, kind: Kind, key: String, now: i64) -> QuotaSnapshot {
        let mut quota = snapshot(self.harness(kind), QuotaSource::Api, None, now);
        quota.account_key = key;
        quota.provider_id = Some(self.id.clone());
        quota.vendor = Some(kind.vendor().into());
        quota.account_label = Some(self.name.clone());
        quota
    }

    fn harness(&self, kind: Kind) -> Harness {
        self.app.unwrap_or_else(|| kind.manual_harness())
    }
}

fn preference(entry: &Entry) -> (bool, bool, usize, &str) {
    (
        !entry.active,
        !matches!(entry.source, Source::Harness { .. }),
        entry
            .app
            .and_then(|app| Harness::ALL.iter().position(|value| *value == app))
            .unwrap_or(Harness::ALL.len()),
        &entry.id,
    )
}

struct Account<'a> {
    entries: Vec<&'a Entry>,
    key: Secret,
}
