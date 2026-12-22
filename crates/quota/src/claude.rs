// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use reqwest::blocking::Client;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokencup_model::{
    Harness, ModelResult, QuotaProvider, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind,
};

use crate::claude_cli::{CliProbe, ProbeRequest, USAGE_TIMEOUT};
use crate::net::{
    account_identity, authorize, expired, fail, json_response, proxy, read_json, require_quota,
    text,
};
use crate::{
    account_hash, harness_home, harness_homes, now_ms, number, reset_ms, snapshot, window,
    HttpError, NetworkQuotaProvider, OfficialLogin, QuotaAttempt,
};

const ENDPOINT: &str = "https://api.anthropic.com/api/oauth/usage";
const PROFILE_ENDPOINT: &str = "https://api.anthropic.com/api/oauth/profile";
const EXPIRY_SLACK_MS: i64 = 60_000;
const LOGIN_EXPIRED: &str = "login expired";
static CLI: OnceLock<CliProbe> = OnceLock::new();
static PROFILES: Mutex<BTreeMap<PathBuf, CachedProfile>> = Mutex::new(BTreeMap::new());
// Credential timestamp and account only. A different login invalidates this evidence.
static LOCAL_ACCOUNTS: Mutex<BTreeMap<PathBuf, (SystemTime, String)>> = Mutex::new(BTreeMap::new());
static TOKEN_PROFILES: OnceLock<TokenProfiles> = OnceLock::new();
static RESOLVED_KEYS: Mutex<BTreeMap<PathBuf, (String, String)>> = Mutex::new(BTreeMap::new());
#[cfg(target_os = "macos")]
static KEYCHAIN_ACCOUNT: Mutex<Option<OfficialLogin>> = Mutex::new(None);

#[derive(Clone)]
struct CachedProfile {
    modified: SystemTime,
    len: u64,
    usage_ms: Option<i64>,
    account_key: Option<String>,
    plan: Option<Plan>,
    billing_date: Option<chrono::DateTime<chrono::FixedOffset>>,
}

type Fingerprint = [u8; 32];
type ProfileResult = Arc<OnceLock<Option<TokenProfile>>>;

#[derive(Default)]
struct TokenProfiles(Mutex<HashMap<Fingerprint, ProfileResult>>);

impl TokenProfiles {
    fn get(&self, fingerprint: Fingerprint) -> Option<TokenProfile> {
        self.0.lock().ok()?.get(&fingerprint)?.get()?.clone()
    }

    fn resolve(
        &self,
        fingerprint: Fingerprint,
        request: impl FnOnce() -> Option<TokenProfile>,
    ) -> Option<TokenProfile> {
        let entry = Arc::clone(self.0.lock().ok()?.entry(fingerprint).or_default());
        entry.get_or_init(request).clone()
    }
}

#[derive(Clone)]
struct TokenProfile {
    account_key: String,
    plan: Option<Plan>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Plan {
    code: &'static str,
    label: &'static str,
}

impl Plan {
    fn agrees(self, other: Self) -> bool {
        self == other
            || (self.code == "max" && other.code.starts_with("max_"))
            || (other.code == "max" && self.code.starts_with("max_"))
    }
}

struct Identity {
    key: Option<String>,
    plan: Option<Plan>,
    billing_date: Option<chrono::DateTime<chrono::FixedOffset>>,
    mismatch: Option<Mismatch>,
    verified_locally: bool,
}

struct Mismatch {
    provisional: String,
    local_key: String,
    local_plan: Plan,
}

impl Identity {
    fn apply(&mut self, profile: TokenProfile) {
        if self
            .mismatch
            .as_ref()
            .is_some_and(|m| m.local_key != profile.account_key)
        {
            self.billing_date = None;
        }
        self.key = Some(profile.account_key);
        self.plan = profile.plan;
    }

    fn provisional(&self) -> bool {
        self.mismatch
            .as_ref()
            .is_some_and(|m| self.key.as_ref() == Some(&m.provisional))
    }

    fn into_login(self) -> Option<OfficialLogin> {
        let unresolved = self.provisional();
        Some(OfficialLogin {
            account_key: self.key?,
            plan: self.plan.map(|plan| plan.code.into()),
            billing_date: if unresolved { None } else { self.billing_date },
        })
    }
}

/// Queries Claude's OAuth usage with the login stored by Claude Code.
pub struct ClaudeApi {
    credentials: Option<PathBuf>,
    proxy_required: std::sync::atomic::AtomicBool,
    #[cfg(target_os = "macos")]
    use_keychain: bool,
}

impl ClaudeApi {
    /// Use the given config directory's .credentials.json file.
    pub fn new(config_dir: impl AsRef<Path>) -> Self {
        Self {
            proxy_required: Default::default(),
            credentials: Some(config_dir.as_ref().join(".credentials.json")),
            #[cfg(target_os = "macos")]
            use_keychain: false,
        }
    }

    /// The primary Claude login followed by the default profile when it differs.
    pub fn configured() -> impl Iterator<Item = Self> {
        std::iter::once(Self::default()).chain(
            harness_homes("CLAUDE_CONFIG_DIR", ".claude")
                .into_iter()
                .skip(1)
                .map(Self::new),
        )
    }

    /// A cached observation from the normal quota credential read. The outer
    /// option marks the primary profile where the macOS keychain can be used.
    pub fn observed_keychain_account(_config_dir: &Path) -> Option<Option<OfficialLogin>> {
        #[cfg(target_os = "macos")]
        {
            let provider = Self::default();
            if provider.use_keychain
                && provider.credentials.as_deref().and_then(Path::parent) == Some(_config_dir)
            {
                return Some(KEYCHAIN_ACCOUNT.lock().ok().and_then(|key| key.clone()));
            }
        }
        None
    }

    /// Read the file-backed account and plan metadata without fetching quotas.
    pub fn local_login(&self) -> Option<OfficialLogin> {
        self.local_login_observation().map(|(login, _)| login)
    }

    /// True when the Max plan was observed after this credential was created.
    pub fn local_login_observation(&self) -> Option<(OfficialLogin, bool)> {
        let path = self.credentials.as_deref()?;
        let credentials = read_json(path)?;
        let identity = local_identity(&credentials, path.parent(), TOKEN_PROFILES.get());
        let upgraded = identity
            .mismatch
            .as_ref()
            .is_some_and(|m| Some(&m.local_key) == identity.key.as_ref())
            && identity.plan.is_some_and(|p| p.code.starts_with("max"));
        Some((identity.into_login()?, upgraded))
    }

    /// If the credential represents a different account, return the local
    /// profile key and the credential modification time for login attribution.
    pub fn credential_login_boundary(&self) -> Option<(String, i64)> {
        let (profile, _, _, modified_ms) = self.legacy_plan_mismatch()?;
        Some((profile, modified_ms))
    }

    /// Local repair inputs in store API order: old account key, old account's
    /// plan, provisional key, and the observed credentials mtime.
    pub fn legacy_plan_mismatch(&self) -> Option<(String, &'static str, String, i64)> {
        let path = self.credentials.as_deref()?;
        let before = std::fs::metadata(path).ok()?;
        let modified = before.modified().ok()?;
        let credentials = read_json(path)?;
        let after = std::fs::metadata(path).ok()?;
        if before.len() != after.len() || after.modified().ok()? != modified {
            return None;
        }
        let identity = local_identity(&credentials, path.parent(), TOKEN_PROFILES.get());
        if !identity.provisional()
            && identity
                .mismatch
                .as_ref()
                .is_some_and(|m| Some(&m.local_key) == identity.key.as_ref())
        {
            return None;
        }
        let mismatch = identity.mismatch?;
        Some((
            mismatch.local_key,
            mismatch.local_plan.code,
            mismatch.provisional,
            chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis(),
        ))
    }

    /// Restore continuity across restarts only for the exact login and subscription
    /// that were observed together before the profile changed.
    pub fn confirm_local_upgrade(
        &self,
        known_login: impl FnOnce(&str, &str, i64, i64) -> bool,
    ) -> Option<(String, String, i64)> {
        let path = self.credentials.as_deref()?;
        let dir = path.parent()?;
        let modified = std::fs::metadata(path).ok()?.modified().ok()?;
        let credentials = read_json(path)?;
        let identity = local_identity(&credentials, Some(dir), None);
        let mismatch = identity.mismatch?;
        if text(&oauth(&credentials)["subscriptionType"]) != Some("pro")
            || !mismatch.local_plan.code.starts_with("max")
        {
            return None;
        }
        let stamp = chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis();
        let confirmed = identity.key.as_ref() == Some(&mismatch.local_key)
            || known_login(
                &mismatch.local_key,
                &mismatch.provisional,
                stamp,
                identity.billing_date?.timestamp_millis(),
            );
        if !confirmed || std::fs::metadata(path).ok()?.modified().ok()? != modified {
            return None;
        }
        LOCAL_ACCOUNTS
            .lock()
            .ok()?
            .insert(dir.to_owned(), (modified, mismatch.local_key.clone()));
        Some((mismatch.provisional, mismatch.local_key, stamp))
    }

    /// Provisional and real keys from a resolved quota credential observation.
    /// This is a cached lookup and does not read credentials or make a request.
    pub fn resolved_keys(&self) -> Option<(String, String)> {
        let dir = self.credentials.as_deref()?.parent()?;
        RESOLVED_KEYS.lock().ok()?.get(dir).cloned()
    }

    /// A keychain login's profile must belong to the observed keychain account.
    pub fn keychain_billing_date(
        config_dir: &Path,
        account_key: &str,
    ) -> Option<chrono::DateTime<chrono::FixedOffset>> {
        let profile = profiles(config_dir)
            .find(|profile| profile.account_key.as_deref() == Some(account_key))?;
        profile.billing_date
    }

    /// Profile records that can supply the account ID omitted from credentials.
    pub fn profile_paths(config_dir: &Path) -> impl Iterator<Item = PathBuf> {
        let standard = dirs::home_dir()
            .filter(|home| home.join(".claude") == config_dir)
            .map(|home| home.join(".claude.json"));
        std::iter::once(config_dir.join(".claude.json")).chain(standard)
    }
}

impl Default for ClaudeApi {
    fn default() -> Self {
        Self {
            proxy_required: Default::default(),
            credentials: harness_home("CLAUDE_CONFIG_DIR", ".claude")
                .map(|home| home.join(".credentials.json")),
            #[cfg(target_os = "macos")]
            use_keychain: std::env::var_os("CLAUDE_CONFIG_DIR")
                .is_none_or(|value| value.is_empty()),
        }
    }
}

impl QuotaProvider for ClaudeApi {
    fn harness(&self) -> Harness {
        Harness::Claude
    }

    fn is_available(&self) -> bool {
        #[cfg(target_os = "macos")]
        if self.use_keychain && Path::new("/usr/bin/security").is_file() {
            return true;
        }
        self.credentials.as_deref().is_some_and(Path::is_file)
    }

    fn uses_network(&self) -> bool {
        true
    }

    fn fetch(&self) -> ModelResult<Vec<QuotaSnapshot>> {
        Ok(self
            .fetch_selected(&mut |_| true)
            .into_iter()
            .map(|attempt| attempt.snapshot)
            .collect())
    }
}

impl NetworkQuotaProvider for ClaudeApi {
    fn fetch_selected(&self, select: &mut dyn FnMut(&str) -> bool) -> Vec<QuotaAttempt> {
        self.fetch_while_visible(select, false, || true)
    }

    fn fetch_manual(&self, select: &mut dyn FnMut(&str) -> bool) -> Vec<QuotaAttempt> {
        self.fetch_while_visible(select, true, || true)
    }
}

impl ClaudeApi {
    /// Recheck visibility before any follow-up after a slow API or CLI operation.
    pub fn fetch_while_visible(
        &self,
        select: &mut dyn FnMut(&str) -> bool,
        manual: bool,
        visible: impl Fn() -> bool,
    ) -> Vec<QuotaAttempt> {
        if !visible() || !self.is_available() {
            return Vec::new();
        }
        // The CLI may update its own login. Read credentials again on every attempt.
        let (credentials, _from_keychain) = self.read_credentials();
        let config_dir = self.credentials.as_deref().and_then(Path::parent);
        // Select the account before reading any proxy settings. Use one validated
        // route for both HTTPS requests and the optional authentication fallback.
        let resolve = || {
            proxy::claude_route(
                config_dir.ok_or(proxy::CLAUDE_PROXY_ERROR)?,
                &probe_data_dir().ok_or(proxy::CLAUDE_PROXY_ERROR)?,
                &self.proxy_required,
            )
        };
        let resolved = std::cell::OnceCell::new();
        let route = || {
            if !visible() {
                return Err("Claude quota check paused");
            }
            resolved
                .get_or_init(resolve)
                .as_ref()
                .map_err(|error| *error)
        };
        let client = std::cell::OnceCell::new();
        let http = |endpoint: &str, token: &str| {
            let proxy = route()?;
            let client =
                client.get_or_init(|| proxy.clone().build_client(crate::net::client_builder()));
            request_json(client.as_ref(), endpoint, token)
        };
        let profiles = TOKEN_PROFILES.get_or_init(TokenProfiles::default);
        fetch_usage(
            credentials.as_ref(),
            Poll {
                config_dir,
                now: now_ms(),
                allow_profile: true,
                allow_cli: true,
                #[cfg(target_os = "macos")]
                from_keychain: _from_keychain,
                profiles,
            },
            select,
            http,
            |account| {
                let dir = config_dir.ok_or(proxy::CLAUDE_PROXY_ERROR)?;
                let original = credentials.as_ref().ok_or(LOGIN_EXPIRED)?;
                let generation = fingerprint(oauth(original)).ok_or(LOGIN_EXPIRED)?;
                let proxy = route()?.clone();
                // A 401 may arrive well after the initial route was selected.
                if proxy != resolve()? {
                    return Err(proxy::CLAUDE_PROXY_ERROR.into());
                }
                proxy::validate_claude_cli(dir)?;
                let data_dir = probe_data_dir().ok_or("CLI probe directory unavailable")?;
                let path = crate::net::process::search_path().ok_or("CLI not found")?;
                let output = CLI.get_or_init(CliProbe::default).usage(ProbeRequest {
                    account,
                    generation: Some(generation),
                    manual,
                    config_dir: dir,
                    proxy: proxy.clone(),
                    data_dir: &data_dir,
                    path: &path,
                    timeout: USAGE_TIMEOUT,
                });
                if !visible() || proxy != resolve()? {
                    return Err("Claude quota check paused or proxy changed".into());
                }
                let (updated, from_keychain) = self.read_credentials();
                if from_keychain != _from_keychain {
                    return Err("Claude login source changed".into());
                }
                after_cli(account, generation, updated, dir, profiles, output)
            },
        )
        .into_iter()
        .collect()
    }

    fn read_credentials(&self) -> (Option<Value>, bool) {
        #[cfg(target_os = "macos")]
        if self.use_keychain {
            if let Some(credentials) = keychain_credentials() {
                return (Some(credentials), true);
            }
            if let Ok(mut observed) = KEYCHAIN_ACCOUNT.lock() {
                *observed = None;
            }
        }
        (self.credentials.as_deref().and_then(read_json), false)
    }
}

fn probe_data_dir() -> Option<PathBuf> {
    tokencup_paths::default_data_dir()
}

fn oauth(credentials: &Value) -> &Value {
    credentials
        .get("claudeAiOauth")
        .filter(|entry| entry.is_object())
        .unwrap_or(&credentials["claude.ai_oauth"])
}

fn account_id(account: &Value) -> Option<&str> {
    ["accountUuid", "accountId", "account_id", "user_id"]
        .into_iter()
        .find_map(|key| text(&account[key]))
}

fn profiles(config_dir: &Path) -> impl Iterator<Item = CachedProfile> {
    ClaudeApi::profile_paths(config_dir).filter_map(|path| {
        let metadata = std::fs::metadata(&path).ok()?;
        let modified = metadata.modified().ok()?;
        let len = metadata.len();
        // The login probe and quota identity fallback share one parse of each version.
        let mut cached = PROFILES.lock().ok()?;
        if let Some(profile) = cached
            .get(&path)
            .filter(|p| p.modified == modified && p.len == len)
        {
            return Some(profile.clone());
        }
        let profile = read_json(&path)?;
        let oauth = &profile["oauthAccount"];
        let usage = &profile["cachedUsageUtilization"];
        let parsed = CachedProfile {
            usage_ms: account_id(usage)
                .filter(|id| Some(*id) == account_id(oauth))
                .and_then(|_| usage["fetchedAtMs"].as_i64()),
            modified,
            len,
            account_key: account_id(oauth)
                .or_else(|| account_id(&profile))
                .map(|id| account_hash(&[id])),
            plan: claude_plan(
                &oauth["organizationType"],
                &oauth["organizationRateLimitTier"],
            ),
            billing_date: text(&oauth["subscriptionCreatedAt"])
                .and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok()),
        };
        cached.insert(path, parsed.clone());
        Some(parsed)
    })
}

fn credential_id(credentials: &Value) -> Option<&str> {
    account_id(oauth(credentials))
        .or_else(|| account_id(credentials))
        .or_else(|| account_id(&credentials["oauthAccount"]))
}

fn local_identity(
    credentials: &Value,
    config_dir: Option<&Path>,
    cache: Option<&TokenProfiles>,
) -> Identity {
    let oauth = oauth(credentials);
    let plan = claude_plan(&oauth["subscriptionType"], &oauth["rateLimitTier"]);
    let credential_key = credential_id(credentials).map(|id| account_hash(&[id]));
    let profile = config_dir.and_then(|dir| {
        profiles(dir).find(|profile| match credential_key.as_deref() {
            Some(key) => profile.account_key.as_deref().is_none_or(|p| p == key),
            None => profile.account_key.is_some(),
        })
    });
    let profile_key = profile.as_ref().and_then(|p| p.account_key.clone());
    let billing_date = profile.as_ref().and_then(|p| p.billing_date);
    let mismatch = plan
        .zip(profile.as_ref().and_then(|p| p.plan))
        .zip(profile_key.as_ref().zip(config_dir))
        .filter(|((credential, local), _)| !credential.agrees(*local))
        .map(|((credential, local_plan), (local_key, dir))| Mismatch {
            provisional: account_hash(&["unverified", &dir.to_string_lossy(), credential.code]),
            local_key: local_key.clone(),
            local_plan,
        });
    let key = if let Some(mismatch) = &mismatch {
        Some(mismatch.provisional.clone())
    } else {
        credential_key.or(profile_key).or_else(|| {
            account_identity(oauth)
                .or_else(|| account_identity(credentials))
                .map(|id| account_hash(&[id]))
        })
    };
    let mut identity = Identity {
        key,
        plan: plan.or_else(|| profile.as_ref()?.plan),
        billing_date,
        mismatch,
        verified_locally: false,
    };
    // Claude can update oauthAccount while the same credential still says Pro.
    // Profile mtime alone is insufficient because .claude.json changes on every session.
    if let Some((dir, profile)) = config_dir.zip(profile.as_ref()) {
        if let (Some(account), Ok(modified)) = (
            &profile.account_key,
            std::fs::metadata(dir.join(".credentials.json")).and_then(|file| file.modified()),
        ) {
            if let Ok(mut accounts) = LOCAL_ACCOUNTS.lock() {
                let same = credential_id(credentials).is_some()
                    || profile.usage_ms.is_some_and(|at| {
                        at >= chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis()
                            && at <= now_ms()
                    })
                    || accounts
                        .get(dir)
                        .is_some_and(|(stamp, key)| *stamp == modified && key == account);
                if same
                    && plan.is_some_and(|p| p.code == "pro")
                    && profile.plan.is_some_and(|p| p.code.starts_with("max"))
                {
                    identity.verified_locally = true;
                    identity.key = Some(account.clone());
                    identity.plan = profile.plan;
                }
                if !identity.provisional() && plan.is_some() {
                    accounts.insert(dir.to_owned(), (modified, account.clone()));
                } else {
                    accounts.remove(dir);
                }
            }
        }
    }
    if identity.provisional() {
        if let Some(profile) = cache.and_then(|cache| cache.get(fingerprint(oauth)?)) {
            identity.apply(profile);
        }
    }
    identity
}

fn fingerprint(oauth: &Value) -> Option<Fingerprint> {
    Some(Sha256::digest(text(&oauth["accessToken"])?.as_bytes()).into())
}

fn token_profile(body: &Value) -> Option<TokenProfile> {
    let uuid = text(&body["account"]["uuid"])?;
    let org = &body["organization"];
    Some(TokenProfile {
        account_key: account_hash(&[uuid]),
        plan: claude_plan(&org["organization_type"], &org["rate_limit_tier"]),
    })
}

#[cfg(target_os = "macos")]
fn keychain_credentials() -> Option<Value> {
    use std::{process::Command, time::Duration};

    let account = std::env::var("USER").ok().filter(|user| !user.is_empty());
    for account in account.as_deref().into_iter().map(Some).chain([None]) {
        let mut command = Command::new("/usr/bin/security");
        command.args(["find-generic-password", "-s", "Claude Code-credentials"]);
        if let Some(account) = account {
            command.args(["-a", account]);
        }
        command.arg("-w");
        let Ok(output) = crate::net::run_command(command, Duration::from_secs(5)) else {
            continue;
        };
        if output.status.success() {
            if let Ok(value) = serde_json::from_slice(&output.stdout) {
                if text(&oauth(&value)["accessToken"]).is_some() {
                    return Some(value);
                }
            }
        }
    }
    None
}

struct Poll<'a> {
    profiles: &'a TokenProfiles,
    config_dir: Option<&'a Path>,
    now: i64,
    allow_profile: bool,
    allow_cli: bool,
    #[cfg(target_os = "macos")]
    from_keychain: bool,
}

impl Poll<'_> {
    fn observe(&self, identity: Identity) {
        if let Some(dir) = self.config_dir {
            if let Ok(mut resolved) = RESOLVED_KEYS.lock() {
                if let Some((mismatch, real)) = identity
                    .mismatch
                    .as_ref()
                    .zip(identity.key.as_ref())
                    .filter(|(m, real)| m.provisional != **real && !identity.verified_locally)
                {
                    resolved.insert(
                        dir.to_path_buf(),
                        (mismatch.provisional.clone(), real.clone()),
                    );
                } else {
                    resolved.remove(dir);
                }
            }
        }
        #[cfg(target_os = "macos")]
        if self.from_keychain {
            if let Ok(mut observed) = KEYCHAIN_ACCOUNT.lock() {
                *observed = identity.into_login();
            }
        }
    }
}

fn request_json(client: Option<&Client>, endpoint: &str, token: &str) -> Result<Value, HttpError> {
    let client = client.ok_or("Could not initialize quota client")?;
    let request = client
        .get(endpoint)
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("Accept", "application/json");
    json_response(authorize(request, token, true), "Claude Code")
}

enum CliReading {
    Windows(Vec<QuotaWindow>),
    Renewed(zeroize::Zeroizing<String>),
}

// Claude Code owns the refresh operation. A successful subprocess exit (or a
// parse failure) says nothing about whether it actually refreshed this login.
fn after_cli(
    account: &str,
    previous: Fingerprint,
    updated: Option<Value>,
    dir: &Path,
    profiles: &TokenProfiles,
    output: Result<Vec<QuotaWindow>, String>,
) -> Result<CliReading, String> {
    let credentials = updated.ok_or(LOGIN_EXPIRED)?;
    let current = oauth(&credentials);
    let identity = local_identity(&credentials, Some(dir), Some(profiles));
    if identity.provisional() || identity.key.as_deref() != Some(account) {
        return Err("Claude login changed or could not be verified".into());
    }
    // Reuse usable /usage output without immediately querying the same quota.
    let error = match output {
        Ok(windows) => return Ok(CliReading::Windows(windows)),
        Err(error) => error,
    };
    if fingerprint(current).is_some_and(|key| key != previous)
        && reset_ms(&current["expiresAt"])
            .is_some_and(|expiry| expiry > now_ms().saturating_add(EXPIRY_SLACK_MS))
    {
        if let Some(token) = text(&current["accessToken"]) {
            return Ok(CliReading::Renewed(zeroize::Zeroizing::new(
                token.to_owned(),
            )));
        }
    }
    Err(error)
}

fn fetch_usage(
    credentials: Option<&Value>,
    poll: Poll<'_>,
    select: &mut dyn FnMut(&str) -> bool,
    http: impl Fn(&str, &str) -> Result<Value, HttpError>,
    cli: impl FnOnce(&str) -> Result<CliReading, String>,
) -> Option<QuotaAttempt> {
    let credentials = credentials.unwrap_or(&Value::Null);
    let oauth = oauth(credentials);
    let mut identity = local_identity(credentials, poll.config_dir, Some(poll.profiles));
    if !select(identity.key.as_deref().unwrap_or("default")) {
        poll.observe(identity);
        return None;
    }
    let expired_token = reset_ms(&oauth["expiresAt"])
        .is_some_and(|expiry| expiry <= poll.now.saturating_add(EXPIRY_SLACK_MS));
    let token = text(&oauth["accessToken"]);
    let mut profile_error = None;
    if identity.provisional() && !expired_token && poll.allow_profile {
        if let Some(token) = token {
            if let Some(profile) =
                poll.profiles
                    .resolve(Sha256::digest(token.as_bytes()).into(), || {
                        match http(PROFILE_ENDPOINT, token) {
                            Ok(body) => token_profile(&body),
                            Err(error) => {
                                profile_error = Some(error);
                                None
                            }
                        }
                    })
            {
                identity.apply(profile);
            }
        }
    }
    let mut quota = snapshot(Harness::Claude, QuotaSource::Api, None, poll.now);
    if let Some(key) = &identity.key {
        quota.account_key.clone_from(key);
    }
    if let Some(plan) = identity.plan {
        quota.plan = Some(plan.code.into());
        quota.account_label = Some(if identity.provisional() {
            format!("{} (未确认账号)", plan.label)
        } else {
            plan.label.into()
        });
    }
    poll.observe(identity);
    // Do not issue another request through a failed route or ignore Retry-After.
    let usage = if let Some(error) = profile_error {
        Err(error)
    } else if expired_token {
        Err(LOGIN_EXPIRED.into())
    } else {
        let Some(token) = token else {
            let message = if text(&oauth["refreshToken"]).is_some() {
                expired("Claude Code")
            } else {
                "Claude Code OAuth credentials are unavailable".into()
            };
            return Some(fail(quota, message).into());
        };
        http(ENDPOINT, token)
    };
    Some(match usage {
        Ok(body) => parse_usage(&body, quota).into(),
        Err(mut error) => {
            if poll.allow_cli
                && error.retry_after.is_none()
                && error.message.starts_with(LOGIN_EXPIRED)
            {
                match cli(&quota.account_key) {
                    Ok(CliReading::Windows(windows)) => {
                        quota.source = QuotaSource::Cli;
                        quota.fetched_ms = now_ms();
                        quota.windows = windows;
                        return Some(quota.into());
                    }
                    Ok(CliReading::Renewed(updated)) => {
                        // A print-mode CLI may refresh before emitting unparseable
                        // output. Retry usage once, never recurse through fallback.
                        quota.fetched_ms = now_ms();
                        return Some(match http(ENDPOINT, &updated) {
                            Ok(body) => parse_usage(&body, quota).into(),
                            Err(retry) => QuotaAttempt::failed(quota, retry),
                        });
                    }
                    Err(cli_error) => error.message = format!("{LOGIN_EXPIRED}; {cli_error}"),
                }
            }
            QuotaAttempt::failed(quota, error)
        }
    })
}

fn claude_plan(kind: &Value, tier: &Value) -> Option<Plan> {
    let kind = text(kind).map(|kind| kind.strip_prefix("claude_").unwrap_or(kind));
    let (code, label) = match (kind, text(tier)) {
        (Some("max_20x"), _) => ("max_20x", "Claude Max 20x"),
        (Some("max_5x"), _) => ("max_5x", "Claude Max 5x"),
        (Some("pro"), _) => ("pro", "Claude Pro"),
        (Some("team"), _) => ("team", "Claude Team"),
        (Some("enterprise"), _) => ("enterprise", "Claude Enterprise"),
        (Some("free"), _) => ("free", "Claude Free"),
        (_, Some("default_claude_max_20x")) => ("max_20x", "Claude Max 20x"),
        (_, Some("default_claude_max_5x")) => ("max_5x", "Claude Max 5x"),
        (Some("max"), _) => ("max", "Claude Max"),
        (_, Some("default_claude_ai")) => ("pro", "Claude Pro"),
        _ => return None,
    };
    Some(Plan { code, label })
}

fn parse_usage(body: &Value, mut quota: QuotaSnapshot) -> QuotaSnapshot {
    let mut windows = BTreeMap::new();
    if let Some(fields) = body.as_object() {
        for (key, entry) in fields {
            if key == "extra_usage" || key == "limits" {
                continue;
            }
            if let Some(used) = number(&entry["utilization"]) {
                windows.insert(
                    key.as_str(),
                    claude_window(key, used, reset_ms(&entry["resets_at"])),
                );
            }
        }
    }
    let mut seen = [false; 3];
    for scoped in body["limits"].as_array().into_iter().flatten() {
        if scoped["kind"] != "weekly_scoped"
            || scoped["group"] != "weekly"
            || !scoped["scope"]["surface"].is_null()
        {
            continue;
        }
        let (index, key) = match text(&scoped["scope"]["model"]["display_name"])
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("opus") => (0, "seven_day_opus"),
            Some("sonnet") => (1, "seven_day_sonnet"),
            Some("fable") => (2, "seven_day_fable"),
            _ => continue,
        };
        if let Some(used) = number(&scoped["percent"]).filter(|used| *used >= 0.0 && !seen[index]) {
            seen[index] = true;
            windows.insert(
                key,
                claude_window(key, used, reset_ms(&scoped["resets_at"])),
            );
        }
    }
    for key in [
        "five_hour",
        "seven_day",
        "seven_day_opus",
        "seven_day_sonnet",
        "seven_day_fable",
    ] {
        quota.windows.extend(windows.remove(key).flatten());
    }
    quota.windows.extend(windows.into_values().flatten());
    let extra = &body["extra_usage"];
    if extra["is_enabled"].as_bool() == Some(true) {
        let used = number(&extra["utilization"]).or_else(|| {
            let limit = number(&extra["monthly_limit"]).filter(|limit| *limit > 0.0)?;
            Some(number(&extra["used_credits"])? / limit * 100.0)
        });
        if let Some(used) = used {
            quota.windows.extend(window(
                QuotaWindowKind::Monthly,
                "Extra usage",
                used,
                reset_ms(&extra["resets_at"]),
                None,
            ));
        }
    }
    require_quota(quota)
}

pub(crate) fn claude_window(key: &str, used: f64, reset: Option<i64>) -> Option<QuotaWindow> {
    use QuotaWindowKind::*;
    let (kind, label, duration) = match key {
        "five_hour" => (FiveHour, "5h", Some(300)),
        "seven_day" => (Weekly, "Weekly", Some(10080)),
        "seven_day_opus" => (WeeklyOpus, "Opus weekly", Some(10080)),
        "seven_day_sonnet" => (WeeklySonnet, "Sonnet weekly", Some(10080)),
        "seven_day_fable" => (Other, "Fable weekly", Some(10080)),
        "seven_day_oauth_apps" => (Other, "OAuth apps weekly", Some(10080)),
        "seven_day_cowork" => (Other, "Cowork weekly", Some(10080)),
        "seven_day_design" => (Other, "Design weekly", Some(10080)),
        _ => (Other, "Additional Claude limit", None),
    };
    window(kind, label, used, reset, duration)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_cli::tests::FakeCli;

    fn poll<'a>(profiles: &'a TokenProfiles, dir: &'a Path, now: i64) -> Poll<'a> {
        Poll {
            profiles,
            config_dir: Some(dir),
            now,
            allow_profile: true,
            allow_cli: true,
            #[cfg(target_os = "macos")]
            from_keychain: false,
        }
    }

    #[test]
    fn parses_legacy_and_scoped_model_limits() {
        let data = include_str!("../../../fixtures/quota/claude-api.json");
        let body = serde_json::from_str(data).unwrap();
        let quota = parse_usage(&body, snapshot(Harness::Claude, QuotaSource::Api, None, 0));
        assert_eq!(quota.windows.len(), 7);
        assert_eq!(quota.windows[0].resets_at_ms, Some(1_893_456_000_000));
        assert_eq!(quota.windows[1].kind, QuotaWindowKind::Weekly);
        assert_eq!(quota.windows[2].kind, QuotaWindowKind::WeeklyOpus);
        assert_eq!(quota.windows[2].used_percent, 44.0);
        assert_eq!(quota.windows[3].kind, QuotaWindowKind::WeeklySonnet);
        assert_eq!(quota.windows[3].used_percent, 0.0);
        assert_eq!(quota.windows[4].label, "Fable weekly");
        assert_eq!(quota.windows[5].label, "Cowork weekly");
        assert_eq!(quota.windows[6].label, "Extra usage");
        assert_eq!(quota.windows[6].used_percent, 24.0);
    }

    #[test]
    fn local_profile_supplies_missing_plan_without_a_quota_request() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".credentials.json"),
            r#"{"claudeAiOauth":{}}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join(".claude.json"),
            r#"{"oauthAccount":{"accountUuid":"fixture","organizationType":"claude_max","organizationRateLimitTier":"default_claude_max_20x"}}"#).unwrap();
        let provider = ClaudeApi::new(dir.path());
        let login = provider.local_login().unwrap();
        assert_eq!(login.plan.as_deref(), Some("max_20x"));
        assert_eq!(login.account_key, account_hash(&["fixture"]));
    }

    #[test]
    fn max_needs_matching_identity_or_continuity_and_never_a_newer_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let api = ClaudeApi::new(dir.path());
        let path = dir.path().join(".credentials.json");
        let profile = dir.path().join(".claude.json");
        let pro = r#"{"claudeAiOauth":{"subscriptionType":"pro"}}"#;
        std::fs::write(&path, pro).unwrap();
        let observe = |kind: &str, uuid: &str, at: i64| {
            std::fs::write(
                &profile,
                serde_json::json!({
                    "oauthAccount":{"accountUuid":"fixture","organizationType":kind},
                    "cachedUsageUtilization":{"accountUuid":uuid,"fetchedAtMs":at}
                })
                .to_string(),
            )
            .unwrap();
            // Force a new file version on filesystems with a coarse clock.
            PROFILES.lock().unwrap().remove(&profile);
            api.local_login().unwrap()
        };
        let real = account_hash(&["fixture"]);
        assert_ne!(observe("max_5x", "other", now_ms()).account_key, real);
        assert_ne!(observe("max_5x", "fixture", 1).account_key, real);
        assert_eq!(observe("pro", "fixture", 1).account_key, real);
        let upgraded = observe("max_5x", "fixture", 1);
        assert_eq!(upgraded.account_key, real);
        assert_eq!(upgraded.plan.as_deref(), Some("max_5x"));
        assert!(api.credential_login_boundary().is_none());
        LOCAL_ACCOUNTS.lock().unwrap().remove(dir.path());
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
            .unwrap();
        assert_eq!(
            observe("max_20x", "fixture", now_ms()).plan.as_deref(),
            Some("max_20x")
        );
        std::fs::write(
            &path,
            r#"{"claudeAiOauth":{"subscriptionType":"pro","accountUuid":"foreign"}}"#,
        )
        .unwrap();
        let other = api.local_login().unwrap();
        assert_eq!(other.account_key, account_hash(&["foreign"]));
        assert_eq!(other.plan.as_deref(), Some("pro"));
        std::fs::write(
            &path,
            r#"{"claudeAiOauth":{"subscriptionType":"pro","accountUuid":"fixture"}}"#,
        )
        .unwrap();
        assert_eq!(
            observe("max_5x", "other", 1).plan.as_deref(),
            Some("max_5x")
        );
    }

    #[test]
    fn conflicting_file_plans_use_the_token_profile_or_a_provisional_account() {
        use std::cell::Cell;
        use std::time::Instant;

        let dir = tempfile::tempdir().unwrap();
        let local_key = account_hash(&["fixture-last-login"]);
        let provisional = account_hash(&["unverified", &dir.path().to_string_lossy(), "pro"]);
        std::fs::write(
            dir.path().join(".claude.json"),
            r#"{"oauthAccount":{
                "accountUuid":"fixture-last-login",
                "organizationType":"claude_max",
                "organizationRateLimitTier":"default_claude_max_5x",
                "subscriptionCreatedAt":"2026-10-31T12:00:00Z"
            }}"#,
        )
        .unwrap();
        let credentials = |token: &str, plan: &str, expires: i64| {
            serde_json::json!({"claudeAiOauth": {
                "subscriptionType": plan,
                "accessToken": token,
                "expiresAt": expires,
            }})
        };
        let now = 1_800_000_000_000;
        let valid = now + EXPIRY_SLACK_MS + 1;
        let profiles = TokenProfiles::default();
        let calls = Cell::new(0);
        let http = |endpoint: &str, token: &str| {
            if endpoint == ENDPOINT {
                return Ok(serde_json::json!({"five_hour": {"utilization": 12}}));
            }
            assert_eq!(endpoint, PROFILE_ENDPOINT);
            calls.set(calls.get() + 1);
            let (uuid, kind, tier) = match token {
                "fixture-second-token" => {
                    ("fixture-second-login", "claude_ai", "default_claude_ai")
                }
                "fixture-same-account-token" => {
                    ("fixture-last-login", "claude_max", "default_claude_max_20x")
                }
                "fixture-offline-token" => return Err("could not reach fixture".into()),
                _ => panic!("unexpected profile request"),
            };
            Ok(serde_json::json!({
                "account": {"uuid": uuid},
                "organization": {"organization_type": kind, "rate_limit_tier": tier}
            }))
        };
        let fetch = |data: &Value, select: &mut dyn FnMut(&str) -> bool| {
            fetch_usage(
                Some(data),
                poll(&profiles, dir.path(), now),
                select,
                http,
                |_| Err("fixture CLI unavailable".into()),
            )
        };
        let offline = credentials("fixture-offline-token", "pro", valid);
        let expired = credentials("fixture-expired-token", "pro", now);
        let same = credentials("fixture-same-account-token", "pro", valid);
        assert!(fetch(&same, &mut |_| false).is_none());
        assert_eq!(calls.get(), 0);
        for data in [&expired, &offline, &offline] {
            let quota = fetch(data, &mut |_| true).unwrap().snapshot;
            assert!(quota.account_key == provisional);
            assert!(quota.account_key != local_key);
            assert_eq!(
                quota.account_label.as_deref(),
                Some("Claude Pro (未确认账号)")
            );
            let login = local_identity(data, Some(dir.path()), Some(&profiles))
                .into_login()
                .unwrap();
            assert!(login.account_key == quota.account_key);
            assert_eq!(login.plan, quota.plan);
            assert!(login.billing_date.is_none());
        }
        assert_eq!(calls.get(), 1);

        let foreign = credentials("fixture-second-token", "pro", valid);
        for (data, key, expected_plan, has_date) in [
            (
                &foreign,
                account_hash(&["fixture-second-login"]),
                "pro",
                false,
            ),
            (&same, local_key.clone(), "max_20x", true),
        ] {
            for _ in 0..2 {
                let quota = fetch(data, &mut |_| true).unwrap().snapshot;
                assert!(quota.account_key == key);
                assert_eq!(quota.plan.as_deref(), Some(expected_plan));
                let login = local_identity(data, Some(dir.path()), Some(&profiles))
                    .into_login()
                    .unwrap();
                assert!(login.account_key == quota.account_key);
                assert_eq!(login.plan, quota.plan);
                assert_eq!(login.billing_date.is_some(), has_date);
            }
        }
        let api = ClaudeApi::new(dir.path());
        assert!(api.resolved_keys() == Some((provisional, local_key.clone())));
        for plan in ["max", "max_5x", ""] {
            let data = credentials("fixture-agree", plan, valid);
            assert!(fetch(&data, &mut |_| true).unwrap().snapshot.account_key == local_key);
        }
        assert_eq!(calls.get(), 3);

        let started = Instant::now();
        for _ in 0..1_000 {
            std::hint::black_box(fetch(&same, &mut |_| true));
        }
        eprintln!(
            "Cached Claude profile poll mean: {:?}",
            started.elapsed() / 1_000
        );
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn profile_backoff_stops_the_poll_before_usage_or_cli() {
        let config = tempfile::tempdir().unwrap();
        std::fs::write(
            config.path().join(".claude.json"),
            r#"{"oauthAccount":{"accountUuid":"fixture","organizationType":"claude_max"}}"#,
        )
        .unwrap();
        let credentials =
            serde_json::json!({"claudeAiOauth":{"subscriptionType":"pro","accessToken":"fixture"}});
        let profiles = TokenProfiles::default();
        let retry = Some(std::time::Duration::from_secs(601));
        let attempt = fetch_usage(
            Some(&credentials),
            poll(&profiles, config.path(), 0),
            &mut |_| true,
            |endpoint, _| {
                assert_eq!(endpoint, PROFILE_ENDPOINT);
                Err(HttpError {
                    message: "rate limited, try later".into(),
                    retry_after: retry,
                })
            },
            |_| panic!("unexpected CLI probe"),
        )
        .unwrap();
        assert_eq!(attempt.retry_after, retry);
        assert!(attempt.snapshot.error.is_some());
    }

    #[test]
    fn expired_login_retries_once_only_after_verified_cli_rotation() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let now = now_ms();
        let profiles = TokenProfiles::default();
        let credentials = |id: &str, token: &str, expires: i64| {
            serde_json::json!({
                "claudeAiOauth": {"accessToken":token, "expiresAt":expires, "accountUuid":id, "subscriptionType":"pro"}
            })
        };
        let old = credentials("first", "expired", now - 1);
        let key = fingerprint(oauth(&old)).unwrap();
        let valid = now + 3_600_000;
        let calls = Cell::new(0);
        let fetch = |updated, rejected| {
            fetch_usage(
                Some(&old),
                poll(&profiles, dir.path(), now),
                &mut |_| true,
                |endpoint, token| {
                    assert_eq!(endpoint, ENDPOINT);
                    assert!(token == "fresh");
                    calls.set(calls.get() + 1);
                    if rejected {
                        return Err(LOGIN_EXPIRED.into());
                    }
                    Ok(serde_json::json!({"five_hour": {"utilization": 23}}))
                },
                |account| {
                    after_cli(
                        account,
                        key,
                        updated,
                        dir.path(),
                        &profiles,
                        Err("unparsed".into()),
                    )
                },
            )
            .unwrap()
            .snapshot
        };
        for invalid in [
            None,
            Some(credentials("first", "expired", valid)),
            Some(credentials("first", "fresh", now)),
            Some(credentials("other", "fresh", valid)),
        ] {
            assert!(fetch(invalid, false).error.is_some());
        }
        assert_eq!(calls.get(), 0);
        let result = fetch(Some(credentials("first", "fresh", valid)), false);
        assert_eq!(result.source, QuotaSource::Api);
        assert!(result.error.is_none());
        assert_eq!(result.windows[0].used_percent, 23.);
        assert_eq!(calls.get(), 1);
        assert!(fetch(Some(credentials("first", "fresh", valid)), true)
            .error
            .is_some());
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn cli_windows_require_the_same_login_and_do_not_trigger_a_second_fetch() {
        let home = tempfile::tempdir().unwrap();
        let profiles = TokenProfiles::default();
        let now = now_ms();
        let old = serde_json::json!({"claudeAiOauth":{"accessToken":"old","expiresAt":now,"accountUuid":"first"}});
        let result = |id: &str| {
            fetch_usage(Some(&old),poll(&profiles,home.path(),now),&mut |_|true,
            |_,_|panic!("unexpected API call"), |account| {
                let fresh = serde_json::json!({"claudeAiOauth":{"accountUuid":id,"accessToken":"fresh","expiresAt":now+3600000}});
                after_cli(account,fingerprint(oauth(&old)).unwrap(),Some(fresh),home.path(),&profiles,
                    Ok(vec![claude_window("five_hour",2.,None).unwrap()]))
            }).unwrap().snapshot
        };
        assert!(result("other").error.is_some());
        let snapshot = result("first");
        assert_eq!(snapshot.source, QuotaSource::Cli);
        assert_eq!(snapshot.windows[0].used_percent, 2.);
    }

    #[test]
    fn expired_credentials_use_cli_without_an_api_request() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(".credentials.json");
        let data = include_bytes!("../../../fixtures/quota/claude-api-expired-credentials.json");
        std::fs::write(&path, data).unwrap();
        let (credentials, _) = ClaudeApi::new(home.path()).read_credentials();
        let mut credentials = credentials.unwrap();
        let now = now_ms();
        let profiles = TokenProfiles::default();
        let probe = CliProbe::default();
        let fake = FakeCli::new("2.1.178 (Claude Code)");
        let fetch = |credentials: &Value| {
            fetch_usage(
                Some(credentials),
                poll(&profiles, home.path(), now),
                &mut |_| true,
                |_, _| panic!("expired credentials must skip the HTTP request"),
                |account| {
                    fake.run(&probe, account, false, USAGE_TIMEOUT, Default::default())
                        .map(CliReading::Windows)
                },
            )
            .unwrap()
            .snapshot
        };

        let quota = fetch(&credentials);
        assert_eq!(quota.source, QuotaSource::Cli);
        assert!(quota.error.is_none());
        assert_eq!(quota.windows.len(), 2);
        assert_eq!(quota.account_label.as_deref(), Some("Claude Max 5x"));
        assert_eq!(quota.account_key.len(), 16);

        let mut oauth = credentials["claude.ai_oauth"].take();
        oauth["expiresAt"] = (now + EXPIRY_SLACK_MS).into();
        credentials["claudeAiOauth"] = oauth;
        let limited = fetch(&credentials);
        assert_eq!(limited.account_key, quota.account_key);
        assert_eq!(limited.source, QuotaSource::Api);
        assert_eq!(
            limited.error.as_deref(),
            Some("login expired; CLI probe limited to once every 5 min")
        );
        assert_eq!(fake.count("usage"), 1);
        assert!(std::fs::read(&path).unwrap() == data);
    }

    #[test]
    fn only_expired_logins_can_use_cli() {
        let config = tempfile::tempdir().unwrap();
        std::fs::write(
            config.path().join(".claude.json"),
            r#"{"oauthAccount":{"accountUuid":"synthetic-local"}}"#,
        )
        .unwrap();
        std::fs::write(
            config.path().join("settings.json"),
            r#"{"env":{"HTTPS_PROXY":"127.0.0.1:9","NO_PROXY":"fixture.invalid"}}"#,
        )
        .unwrap();
        let now = 1_800_000_000_000_i64;
        let credentials = serde_json::json!({"claudeAiOauth": {
            "accessToken": "fixture",
            "subscriptionType": "pro",
            "expiresAt": now + EXPIRY_SLACK_MS + 1,
        }});
        let profiles = TokenProfiles::default();
        let fake = FakeCli::new("2.1.178 (Claude Code)");
        fake.require_proxy();
        let fetch = |error: Option<&str>, probe: &CliProbe| {
            fetch_usage(
                Some(&credentials),
                poll(&profiles, config.path(), now),
                &mut |selected| selected == crate::account_hash(&["synthetic-local"]),
                |endpoint, token| {
                    assert!(token == "fixture");
                    assert_eq!(endpoint, ENDPOINT);
                    match error {
                        Some(error) => Err(error.into()),
                        None => Ok(serde_json::json!({"five_hour": {"utilization": 12}})),
                    }
                },
                |account| {
                    fake.run(
                        probe,
                        account,
                        false,
                        USAGE_TIMEOUT,
                        proxy::settings(Some(Harness::Claude), Some(config.path()), None),
                    )
                    .map(CliReading::Windows)
                },
            )
            .unwrap()
            .snapshot
        };
        for (error, source, count) in [
            (
                Some("request refused (HTTP 403): fixture"),
                QuotaSource::Api,
                0,
            ),
            (Some(LOGIN_EXPIRED), QuotaSource::Cli, 1),
            (
                Some("request refused (HTTP 500): fixture"),
                QuotaSource::Api,
                1,
            ),
            (None, QuotaSource::Api, 1),
        ] {
            let result = fetch(error, &CliProbe::default());
            assert_eq!(result.source, source);
            assert_eq!(result.account_label.as_deref(), Some("Claude Pro"));
            assert_eq!(fake.count("usage"), count);
            if source == QuotaSource::Cli {
                assert!(result.error.is_none());
                assert_eq!(result.windows.len(), 2);
            }
        }

        for message in [
            "could not reach fixture",
            proxy::CLAUDE_PROXY_ERROR,
            "HTTP 429",
        ] {
            let result = fetch(Some(message), &CliProbe::default());
            assert_eq!(result.source, QuotaSource::Api);
            assert_eq!(result.error.as_deref(), Some(message));
            assert_eq!(fake.count("usage"), 1);
        }
    }

    #[test]
    fn api_only_fetch_keeps_backoff_and_never_falls_back_to_cli() {
        let profiles = TokenProfiles::default();
        let mut poll = poll(&profiles, Path::new("fixture"), 0);
        poll.allow_cli = false;
        poll.allow_profile = false;
        let credentials = serde_json::json!({"claudeAiOauth": {"accessToken": "fixture"}});
        let attempt = fetch_usage(
            Some(&credentials),
            poll,
            &mut |_| true,
            |_, _| Err(LOGIN_EXPIRED.into()),
            |_| panic!("API-only polling reached the CLI"),
        )
        .unwrap();
        assert_eq!(attempt.snapshot.source, QuotaSource::Api);
        assert_eq!(attempt.snapshot.error.as_deref(), Some(LOGIN_EXPIRED));
    }
}
#[test]
fn local_login_reads_only_its_profiles_valid_billing_date() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
            dir.path().join(".credentials.json"),
            r#"{"claudeAiOauth":{"accountUuid":"fixture","subscriptionType":"max","rateLimitTier":"default_claude_max_5x"}}"#,
        ).unwrap();
    let profile_path = dir.path().join(".claude.json");
    let api = ClaudeApi::new(dir.path());
    for (account, date, has_date) in [
        ("fixture", serde_json::json!("2024-01-31T12:00:00Z"), true),
        (
            "fixture-other",
            serde_json::json!("2024-01-31T12:00:00Z"),
            false,
        ),
        ("fixture", serde_json::json!("unknown"), false),
        ("fixture", Value::Null, false),
    ] {
        let mut profile = serde_json::json!({"oauthAccount": {"accountUuid":account}});
        if !date.is_null() {
            profile["oauthAccount"]["subscriptionCreatedAt"] = date;
        }
        std::fs::write(&profile_path, profile.to_string()).unwrap();
        let login = api.local_login().unwrap();
        assert!(login.account_key == account_hash(&["fixture"]));
        assert_eq!(login.plan.as_deref(), Some("max_5x"));
        assert_eq!(login.billing_date.is_some(), has_date);
    }
}
