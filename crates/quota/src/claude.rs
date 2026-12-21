// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use serde::Deserialize;
use tokencup_model::{
    Harness, ModelResult, QuotaProvider, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind,
};

use crate::claude_cli::{CliProbe, ProbeRequest, USAGE_TIMEOUT};
use crate::net::{fail, proxy};
use crate::{
    account_hash, harness_home, harness_homes, now_ms, snapshot, window, NetworkQuotaProvider,
    OfficialLogin, QuotaAttempt,
};

static CLI: OnceLock<CliProbe> = OnceLock::new();
static PROFILES: Mutex<BTreeMap<PathBuf, CachedProfile>> = Mutex::new(BTreeMap::new());
#[cfg(target_os = "macos")]
static KEYCHAIN_ACCOUNT: Mutex<Option<OfficialLogin>> = Mutex::new(None);

#[derive(Clone)]
struct CachedProfile {
    modified: SystemTime,
    len: u64,
    account_key: Option<String>,
    plan: Option<Plan>,
    billing_date: Option<chrono::DateTime<chrono::FixedOffset>>,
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
}

struct Mismatch {
    provisional: String,
    local_key: String,
    local_plan: Plan,
}

impl Identity {
    fn into_login(self) -> Option<OfficialLogin> {
        let unresolved = self.mismatch.is_some();
        Some(OfficialLogin {
            account_key: self.key?,
            plan: self.plan.map(|plan| plan.code.into()),
            billing_date: if unresolved { None } else { self.billing_date },
        })
    }
}

/// Reads local subscription metadata and asks Claude Code for /usage.
pub struct ClaudeCli {
    credentials: Option<PathBuf>,
    #[cfg(target_os = "macos")]
    use_keychain: bool,
}

impl ClaudeCli {
    /// Use the given config directory's .credentials.json file.
    pub fn new(config_dir: impl AsRef<Path>) -> Self {
        Self {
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
        let path = self.credentials.as_deref()?;
        let credentials = read_metadata(path)?;
        local_identity(&credentials, path.parent()).into_login()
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
        let credentials = read_metadata(path)?;
        let after = std::fs::metadata(path).ok()?;
        if before.len() != after.len() || after.modified().ok()? != modified {
            return None;
        }
        let mismatch = local_identity(&credentials, path.parent()).mismatch?;
        Some((
            mismatch.local_key,
            mismatch.local_plan.code,
            mismatch.provisional,
            chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis(),
        ))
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

impl Default for ClaudeCli {
    fn default() -> Self {
        Self {
            credentials: harness_home("CLAUDE_CONFIG_DIR", ".claude")
                .map(|home| home.join(".credentials.json")),
            #[cfg(target_os = "macos")]
            use_keychain: std::env::var_os("CLAUDE_CONFIG_DIR")
                .is_none_or(|value| value.is_empty()),
        }
    }
}

impl QuotaProvider for ClaudeCli {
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

impl NetworkQuotaProvider for ClaudeCli {
    fn fetch_selected(&self, select: &mut dyn FnMut(&str) -> bool) -> Vec<QuotaAttempt> {
        self.fetch_attempts(select, false)
    }

    fn fetch_manual(&self, select: &mut dyn FnMut(&str) -> bool) -> Vec<QuotaAttempt> {
        self.fetch_attempts(select, true)
    }
}

impl ClaudeCli {
    fn fetch_attempts(
        &self,
        select: &mut dyn FnMut(&str) -> bool,
        manual: bool,
    ) -> Vec<QuotaAttempt> {
        let Some(dir) = self.credentials.as_deref().and_then(Path::parent) else {
            return Vec::new();
        };
        let Some((metadata, _keychain)) = self.read_login() else {
            return Vec::new();
        };
        let identity = local_identity(&metadata, Some(dir));
        let result = fetch_usage(&identity, select, |account| {
            let data_dir =
                tokencup_paths::default_data_dir().ok_or("CLI probe directory unavailable")?;
            let path = crate::net::process::search_path().ok_or("CLI not found")?;
            CLI.get_or_init(CliProbe::default).usage(ProbeRequest {
                account,
                manual,
                config_dir: dir,
                proxy: proxy::settings(Some(Harness::Claude), Some(dir), None),
                data_dir: &data_dir,
                path: &path,
                timeout: USAGE_TIMEOUT,
            })
        });
        #[cfg(target_os = "macos")]
        if _keychain {
            if let Ok(mut observed) = KEYCHAIN_ACCOUNT.lock() {
                *observed = identity.into_login();
            }
        }
        result.into_iter().collect()
    }

    fn read_login(&self) -> Option<(LoginMetadata, bool)> {
        #[cfg(target_os = "macos")]
        if self.use_keychain {
            if let Some(credentials) = keychain_credentials() {
                return Some((credentials, true));
            }
            if let Ok(mut observed) = KEYCHAIN_ACCOUNT.lock() {
                *observed = None;
            }
        }
        Some((read_metadata(self.credentials.as_deref()?)?, false))
    }
}

// Only deserialize identity and plan fields. Serde skips the token fields entirely.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct LoginMetadata {
    account_uuid: Option<String>,
    account_id: Option<String>,
    #[serde(rename = "account_id")]
    legacy_id: Option<String>,
    #[serde(rename = "user_id")]
    user_id: Option<String>,
    email: Option<String>,
    email_address: Option<String>,
    organization_type: Option<String>,
    organization_rate_limit_tier: Option<String>,
    subscription_created_at: Option<String>,
    subscription_type: Option<String>,
    rate_limit_tier: Option<String>,
    #[serde(rename = "claudeAiOauth", alias = "claude.ai_oauth")]
    oauth: Option<Box<LoginMetadata>>,
    #[serde(rename = "oauthAccount")]
    profile: Option<Box<LoginMetadata>>,
}

impl LoginMetadata {
    fn id(&self) -> Option<&str> {
        [
            &self.account_uuid,
            &self.account_id,
            &self.legacy_id,
            &self.user_id,
        ]
        .into_iter()
        .find_map(|id| id.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    }

    fn email(&self) -> Option<&str> {
        [&self.email, &self.email_address]
            .into_iter()
            .find_map(|email| email.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    }
}

fn read_metadata(path: &Path) -> Option<LoginMetadata> {
    let bytes = zeroize::Zeroizing::new(std::fs::read(path).ok()?);
    serde_json::from_slice(&bytes).ok()
}

fn profiles(config_dir: &Path) -> impl Iterator<Item = CachedProfile> {
    ClaudeCli::profile_paths(config_dir).filter_map(|path| {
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
        let profile = read_metadata(&path)?;
        let oauth = profile.profile.as_deref().unwrap_or(&profile);
        let parsed = CachedProfile {
            modified,
            len,
            account_key: oauth
                .id()
                .or_else(|| profile.id())
                .map(|id| account_hash(&[id])),
            plan: claude_plan(
                oauth.organization_type.as_deref(),
                oauth.organization_rate_limit_tier.as_deref(),
            ),
            billing_date: oauth
                .subscription_created_at
                .as_deref()
                .and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok()),
        };
        cached.insert(path, parsed.clone());
        Some(parsed)
    })
}

fn local_identity(credentials: &LoginMetadata, config_dir: Option<&Path>) -> Identity {
    let oauth = credentials.oauth.as_deref().unwrap_or(credentials);
    let plan = claude_plan(
        oauth.subscription_type.as_deref(),
        oauth.rate_limit_tier.as_deref(),
    );
    let credential_key = oauth
        .id()
        .or_else(|| credentials.id())
        .or_else(|| credentials.profile.as_deref().and_then(LoginMetadata::id))
        .map(|id| account_hash(&[id]));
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
            oauth
                .email()
                .or_else(|| credentials.email())
                .map(|id| account_hash(&[id]))
        })
    };
    Identity {
        key,
        plan: plan.or_else(|| profile.and_then(|p| p.plan)),
        billing_date,
        mismatch,
    }
}

#[cfg(target_os = "macos")]
fn keychain_credentials() -> Option<LoginMetadata> {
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
        let bytes = zeroize::Zeroizing::new(output.stdout);
        if output.status.success() {
            if let Ok(value) = serde_json::from_slice::<LoginMetadata>(&bytes) {
                if value.oauth.is_some() {
                    return Some(value);
                }
            }
        }
    }
    None
}

fn fetch_usage(
    identity: &Identity,
    select: &mut dyn FnMut(&str) -> bool,
    cli: impl FnOnce(&str) -> Result<Vec<QuotaWindow>, String>,
) -> Option<QuotaAttempt> {
    let account = identity.key.as_deref().unwrap_or("default");
    if !select(account) {
        return None;
    }
    let result = cli(account);
    let mut quota = snapshot(Harness::Claude, QuotaSource::Cli, None, now_ms());
    quota.account_key = account.into();
    if let Some(plan) = identity.plan {
        quota.plan = Some(plan.code.into());
        quota.account_label = Some(if identity.mismatch.is_some() {
            format!("{} (未确认账号)", plan.label)
        } else {
            plan.label.into()
        });
    }
    match result {
        Ok(windows) => quota.windows = windows,
        Err(error) => quota = fail(quota, error),
    }
    Some(quota.into())
}

fn claude_plan(kind: Option<&str>, tier: Option<&str>) -> Option<Plan> {
    let kind = kind.map(|kind| kind.strip_prefix("claude_").unwrap_or(kind));
    let (code, label) = match (kind, tier) {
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

pub(crate) fn claude_window(key: &str, used: f64, reset: Option<i64>) -> Option<QuotaWindow> {
    use QuotaWindowKind::*;
    let (kind, label, duration) = match key {
        "five_hour" => (FiveHour, "5h", Some(300)),
        "seven_day" => (Weekly, "Weekly", Some(10080)),
        "seven_day_opus" => (WeeklyOpus, "Opus weekly", Some(10080)),
        "seven_day_sonnet" => (WeeklySonnet, "Sonnet weekly", Some(10080)),
        "seven_day_fable" => (Other, "Fable weekly", Some(10080)),
        _ => return None,
    };
    window(kind, label, used, reset, duration)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_cli::tests::FakeCli;

    #[test]
    fn cli_only_uses_local_account_and_plan_even_without_a_token() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".credentials.json"),
            r#"{"claude.ai_oauth":{"subscriptionType":"pro"}}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join(".claude.json"),
            r#"{"oauthAccount":{"accountUuid":"fixture","organizationType":"claude_pro","subscriptionCreatedAt":"2026-10-31T12:00:00Z"}}"#).unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"env":{"HTTPS_PROXY":"127.0.0.1:9","NO_PROXY":"fixture.invalid"}}"#,
        )
        .unwrap();
        let provider = ClaudeCli::new(dir.path());
        let login = provider.local_login().unwrap();
        assert_eq!(login.plan.as_deref(), Some("pro"));
        assert!(login.billing_date.is_some());
        let (metadata, _) = provider.read_login().unwrap();
        let identity = local_identity(&metadata, Some(dir.path()));
        assert!(fetch_usage(&identity, &mut |_| false, |_| panic!("skipped account")).is_none());
        let fake = FakeCli::new("2.1.178 (Claude Code)");
        fake.require_proxy();
        let quota = fetch_usage(&identity, &mut |key| key == login.account_key, |account| {
            fake.run(
                &CliProbe::default(),
                account,
                false,
                USAGE_TIMEOUT,
                proxy::settings(Some(Harness::Claude), Some(dir.path()), None),
            )
        })
        .unwrap()
        .snapshot;
        assert_eq!(quota.source, QuotaSource::Cli);
        assert_eq!(quota.account_key, login.account_key);
        assert_eq!(quota.account_label.as_deref(), Some("Claude Pro"));
        assert_eq!(quota.windows.len(), 2);
        assert_eq!(fake.count("usage"), 1);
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
        let provider = ClaudeCli::new(dir.path());
        let login = provider.local_login().unwrap();
        assert_eq!(login.plan.as_deref(), Some("max_20x"));
        assert_eq!(login.account_key, account_hash(&["fixture"]));
    }

    #[test]
    fn conflicting_local_plans_stay_provisional_on_cli_failure() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".credentials.json"),
            r#"{"claudeAiOauth":{"subscriptionType":"pro"}}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join(".claude.json"),
            r#"{"oauthAccount":{"accountUuid":"fixture-max","organizationType":"claude_max","organizationRateLimitTier":"default_claude_max_5x","subscriptionCreatedAt":"2026-10-31T12:00:00Z"}}"#).unwrap();
        let provider = ClaudeCli::new(dir.path());
        let login = provider.local_login().unwrap();
        let (old, _, provisional, _) = provider.legacy_plan_mismatch().unwrap();
        assert_ne!(old, login.account_key);
        assert_eq!(provisional, login.account_key);
        assert!(login.billing_date.is_none());
        let (metadata, _) = provider.read_login().unwrap();
        let identity = local_identity(&metadata, Some(dir.path()));
        let quota = fetch_usage(&identity, &mut |_| true, |_| Err("CLI not found".into()))
            .unwrap()
            .snapshot;
        assert_eq!(quota.source, QuotaSource::Cli);
        assert_eq!(quota.account_key, provisional);
        assert_eq!(quota.plan.as_deref(), Some("pro"));
        assert_eq!(quota.error.as_deref(), Some("CLI not found"));
        assert!(quota.windows.is_empty());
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
    let api = ClaudeCli::new(dir.path());
    for (account, date, has_date) in [
        ("fixture", serde_json::json!("2024-01-31T12:00:00Z"), true),
        (
            "fixture-other",
            serde_json::json!("2024-01-31T12:00:00Z"),
            false,
        ),
        ("fixture", serde_json::json!("unknown"), false),
        ("fixture", serde_json::Value::Null, false),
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
