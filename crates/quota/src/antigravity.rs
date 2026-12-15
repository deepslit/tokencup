// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use crate::net::{auth_error, expired, fail, proxy, require_quota, run_command, set_plan};
use crate::{
    harness_home, now_ms, number, reset_ms, snapshot, window, NetworkQuotaProvider, QuotaAttempt,
};
use serde_json::Value;
use tokencup_model::{
    Harness, ModelResult, QuotaProvider, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind,
};

#[path = "gemini_identity.rs"]
pub(crate) mod gemini_identity;

type AccountStamps = [Option<(SystemTime, u64)>; 2];

struct CachedAccount {
    home: PathBuf,
    stamps: AccountStamps,
    key: Option<String>,
}

// Usage sync and quota selection share the same read-only account observation.
static ACCOUNT: Mutex<Option<CachedAccount>> = Mutex::new(None);
const TIMEOUT: Duration = Duration::from_secs(20);

/// Queries the Antigravity CLI's active subscription.
pub struct AntigravityCli {
    binary: Option<PathBuf>,
    home: Option<PathBuf>,
    /// Passed as `--gemini_dir` when `TOKENCUP_AGY_HOME` moves Antigravity's data.
    gemini_dir: Option<PathBuf>,
    /// `<Gemini directory>/config/config.json`, read only for its Enterprise Gateway flag.
    config: Option<PathBuf>,
}

/// Who `agy` would run as, from the local identity record only.
#[derive(Debug, PartialEq, Eq)]
enum Login {
    Account(String),
    /// The record exists and says nobody is signed in. `agy` could ask to sign in.
    SignedOut,
    /// No record Tokencup can read, such as a keychain entry on macOS or Linux.
    Unknown,
}

impl AntigravityCli {
    /// Use the specified Antigravity CLI executable.
    pub fn new(executable: impl Into<PathBuf>) -> Self {
        Self::with_binary(Some(executable.into()))
    }

    fn with_binary(binary: Option<PathBuf>) -> Self {
        let gemini_dir = gemini_dir_override();
        let config = gemini_dir
            .clone()
            .or_else(|| dirs::home_dir().map(|home| home.join(".gemini")))
            .map(|dir| dir.join("config").join("config.json"));
        Self {
            binary,
            home: Self::account_home(),
            gemini_dir,
            config,
        }
    }

    pub fn account_home() -> Option<PathBuf> {
        let home = harness_home("TOKENCUP_AGY_HOME", ".gemini/antigravity-cli")?;
        let cli = home.join("antigravity-cli");
        Some(
            if home.file_name().is_some_and(|name| name == ".gemini") || cli.is_dir() {
                cli
            } else {
                home
            },
        )
    }

    pub fn account_paths(home: &Path) -> [PathBuf; 2] {
        gemini_identity::paths(home)
    }

    /// Reads the CLI's own local account records without running the CLI.
    pub fn account_key(home: &Path) -> io::Result<Option<String>> {
        let [accounts, credentials] = Self::account_paths(home);
        let stamps =
            || Ok::<_, io::Error>([account_stamp(&accounts)?, account_stamp(&credentials)?]);
        let before = stamps()?;
        #[cfg(windows)]
        if before == [None, None] {
            return credential_manager::account_key();
        }
        // TODO: support a macOS or Linux credential entry if Antigravity documents one.
        let mut cache = ACCOUNT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = cache
            .as_ref()
            .filter(|cached| cached.home == home && cached.stamps == before)
        {
            return Ok(cached.key.clone());
        }
        let key = gemini_identity::account_key(home)?;
        if stamps()? != before {
            return Err(ErrorKind::Interrupted.into());
        }
        *cache = Some(CachedAccount {
            home: home.to_owned(),
            stamps: before,
            key: key.clone(),
        });
        Ok(key)
    }

    fn login(&self) -> Login {
        let Some(home) = self.home.as_deref() else {
            return Login::Unknown;
        };
        match Self::account_key(home) {
            Ok(Some(key)) => Login::Account(key),
            // Application Default Credentials need no sign-in record.
            Ok(None)
                if !std::env::var("AGY_ADC_AUTH")
                    .is_ok_and(|value| value.eq_ignore_ascii_case("true"))
                    // Only an account file that says nobody is signed in counts. A
                    // missing Windows credential entry alone could also mean agy moved
                    // its login, and a false "signed out" would hide a working quota.
                    && Self::account_paths(home).iter().any(|path| path.is_file()) =>
            {
                Login::SignedOut
            }
            Ok(None) | Err(_) => Login::Unknown,
        }
    }
}

/// The Gemini directory `TOKENCUP_AGY_HOME` points at: the directory itself, or its
/// parent when it names one of Antigravity's homes inside it.
fn gemini_dir_override() -> Option<PathBuf> {
    std::env::var_os("TOKENCUP_AGY_HOME")
        .filter(|value| !value.is_empty())
        .map(|dir| gemini_dir(PathBuf::from(dir)))
}

fn gemini_dir(dir: PathBuf) -> PathBuf {
    let home = dir.file_name().is_some_and(|name| {
        matches!(
            name.to_str(),
            Some(
                "antigravity-cli"
                    | "antigravity"
                    | "antigravity-ide"
                    | "antigravity-acp"
                    | "config"
            )
        )
    });
    match dir
        .parent()
        .filter(|parent| home && !parent.as_os_str().is_empty())
    {
        Some(parent) => parent.to_owned(),
        None => dir,
    }
}

/// Whether Antigravity is set to use an Enterprise Gateway. `agy` then runs through
/// the gateway and has no Google quota to report. Only the flag is read; serde skips
/// every other field of the file.
fn gateway_enabled(path: &Path) -> bool {
    #[derive(serde::Deserialize)]
    struct Config {
        gateway: Option<Gateway>,
    }
    #[derive(serde::Deserialize)]
    struct Gateway {
        enabled: Option<bool>,
    }
    const MAX_BYTES: u64 = 1 << 20;
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    if file.metadata().map_or(true, |meta| meta.len() > MAX_BYTES) {
        return false;
    }
    let mut raw = Vec::new();
    if io::Read::read_to_end(&mut io::Read::take(file, MAX_BYTES), &mut raw).is_err() {
        return false;
    }
    serde_json::from_slice::<Config>(&raw)
        .ok()
        .and_then(|config| config.gateway?.enabled)
        .unwrap_or(false)
}

fn account_stamp(path: &Path) -> io::Result<Option<(SystemTime, u64)>> {
    match path.metadata() {
        Ok(meta) => Ok(Some((meta.modified()?, meta.len()))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

impl Default for AntigravityCli {
    fn default() -> Self {
        let name = if cfg!(windows) { "agy.exe" } else { "agy" };
        let binary = crate::net::process::search_path().and_then(|path| {
            std::env::split_paths(&path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(name))
                .find(|path| path.is_file())
        });
        Self::with_binary(binary)
    }
}

impl QuotaProvider for AntigravityCli {
    fn harness(&self) -> Harness {
        Harness::Antigravity
    }

    fn is_available(&self) -> bool {
        self.binary.as_deref().is_some_and(Path::is_file)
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

impl NetworkQuotaProvider for AntigravityCli {
    /// The plan, when supplied by the CLI, is part of the quota snapshot.
    fn fetch_selected(&self, select: &mut dyn FnMut(&str) -> bool) -> Vec<QuotaAttempt> {
        let Some(binary) = self
            .binary
            .as_deref()
            .and_then(|path| std::path::absolute(path).ok())
        else {
            return Vec::new();
        };
        let login = self.login();
        let key = match &login {
            Login::Account(key) => key.clone(),
            Login::SignedOut | Login::Unknown => "default".to_owned(),
        };
        if !select(&key) {
            return Vec::new();
        }
        let unavailable = if self.config.as_deref().is_some_and(gateway_enabled) {
            Some("quota unavailable while Antigravity's Enterprise Gateway is on")
        } else if login == Login::SignedOut {
            // Running `agy` without a login could start an interactive sign-in.
            Some("not signed in — open Antigravity CLI to sign in")
        } else {
            None
        };
        if let Some(message) = unavailable {
            let mut quota = fail(antigravity_snapshot(now_ms()), message);
            quota.account_key = key;
            return vec![quota.into()];
        }
        let mut command = Command::new(binary);
        if let Some(dir) = &self.gemini_dir {
            let mut arg = std::ffi::OsString::from("--gemini_dir=");
            arg.push(dir);
            command.arg(arg);
        }
        command
            .args(["usage", "--json"])
            .current_dir(std::env::temp_dir())
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
            .env_remove("GEMINI_API_KEY")
            .env_remove("GOOGLE_GEMINI_BASE_URL");
        let proxy = proxy::settings(Some(Harness::Antigravity), None, None).resolved();
        proxy.apply_resolved_to(&mut command);
        #[cfg(windows)]
        command
            .env("NoDefaultCurrentDirectoryInExePath", "1")
            .env("PATH", "");
        let output = run_command(command, TIMEOUT);
        let now = now_ms();
        let current = match self.login() {
            Login::Account(key) => key,
            Login::SignedOut | Login::Unknown => "default".to_owned(),
        };
        let mut quota = match output {
            Ok(output) if current == key => {
                parse_usage(&output.stdout, output.status.success(), now)
            }
            Ok(_) => fail(
                antigravity_snapshot(now),
                "Antigravity login changed during quota fetch",
            ),
            Err(message) => fail(antigravity_snapshot(now), message),
        };
        quota.account_key.clone_from(&key);
        vec![quota.into()]
    }
}

fn antigravity_snapshot(now: i64) -> QuotaSnapshot {
    let mut quota = snapshot(Harness::Antigravity, QuotaSource::Cli, None, now);
    quota.account_label = Some(Harness::Antigravity.display_name().into());
    quota
}

fn parse_usage(stdout: &[u8], success: bool, now: i64) -> QuotaSnapshot {
    let mut quota = antigravity_snapshot(now);
    let Ok(body) = serde_json::from_slice::<Value>(stdout) else {
        return fail(quota, "Invalid Antigravity quota response");
    };
    if auth_error(&body) {
        return fail(quota, expired("Antigravity CLI"));
    }
    if !success || body.get("status").is_some_and(|status| status != "SUCCESS") {
        let login_error = [&body["error"]["message"], &body["response"]]
            .into_iter()
            .filter_map(Value::as_str)
            .any(|message| {
                let message = message.to_ascii_lowercase();
                [
                    "login expired",
                    "not logged in",
                    "please sign in",
                    "please log in",
                ]
                .iter()
                .any(|phrase| message.contains(phrase))
            });
        if login_error {
            return fail(quota, expired("Antigravity CLI"));
        }
        return fail(quota, "Antigravity CLI did not return quota");
    }
    let data = &body["command"]["data"];
    set_plan(&mut quota, &data["plan"]);
    let groups = data["groups"].as_array().into_iter().flatten();
    let mut buckets: [Option<_>; 5] = Default::default();
    for bucket in groups.flat_map(|group| group["buckets"].as_array().into_iter().flatten()) {
        const GEMINI: &str = "Gemini";
        const THIRD_PARTY: &str = "Claude and GPT";
        let (index, kind, label, minutes, scope) = match bucket["id"].as_str() {
            Some("gemini-5h") => (0, QuotaWindowKind::FiveHour, "Gemini 5h", 300, GEMINI),
            Some("gemini-weekly") => (1, QuotaWindowKind::Weekly, "Gemini weekly", 10080, GEMINI),
            Some("gemini-argon-wtu-weekly") => (
                2,
                QuotaWindowKind::Other,
                "Gemini Argon weekly",
                10080,
                GEMINI,
            ),
            Some("3p-5h") => (
                3,
                QuotaWindowKind::FiveHour,
                "Claude and GPT 5h",
                300,
                THIRD_PARTY,
            ),
            Some("3p-weekly") => (
                4,
                QuotaWindowKind::Weekly,
                "Claude and GPT weekly",
                10080,
                THIRD_PARTY,
            ),
            _ => continue,
        };
        if let Some(remaining) = number(&bucket["remaining_fraction"]) {
            let used = (1.0 - remaining.clamp(0.0, 1.0)) * 100.0;
            buckets[index] = window(
                kind,
                label,
                used,
                reset_ms(&bucket["reset_time"]),
                Some(minutes),
            )
            .map(|window| QuotaWindow {
                scope: Some(scope.into()),
                ..window
            });
        }
    }
    quota.windows.extend(buckets.into_iter().flatten());
    require_quota(quota)
}

#[cfg(windows)]
mod credential_manager {
    use std::ffi::c_void;
    use std::ptr::NonNull;
    use std::slice;

    use serde::Deserialize;
    use zeroize::{Zeroize, Zeroizing};

    use super::*;
    use gemini_identity::identity_claims;

    const CRED_TYPE_GENERIC: u32 = 1;
    const ERROR_NOT_FOUND: i32 = 1168;

    #[repr(C)]
    struct CredentialW {
        flags: u32,
        credential_type: u32,
        target_name: *mut u16,
        comment: *mut u16,
        last_written: [u32; 2],
        blob_size: u32,
        blob: *mut u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut c_void,
        target_alias: *mut u16,
        user_name: *mut u16,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn CredReadW(target: *const u16, kind: u32, flags: u32, out: *mut *mut CredentialW) -> i32;
        fn CredFree(buffer: *mut c_void);
    }

    struct Credential(NonNull<CredentialW>);

    impl Credential {
        fn read() -> io::Result<Option<Self>> {
            let target: Vec<u16> = "gemini:antigravity\0".encode_utf16().collect();
            let mut out = std::ptr::null_mut();
            // The target is NUL-terminated and CredReadW owns the allocation on success.
            if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut out) } == 0 {
                let error = io::Error::last_os_error();
                return if error.raw_os_error() == Some(ERROR_NOT_FOUND) {
                    Ok(None)
                } else {
                    Err(error)
                };
            }
            NonNull::new(out)
                .map(|ptr| Some(Self(ptr)))
                .ok_or_else(|| ErrorKind::InvalidData.into())
        }

        fn last_written(&self) -> [u32; 2] {
            // The credential remains allocated until Drop.
            unsafe { self.0.as_ref().last_written }
        }

        fn blob(&mut self) -> &mut [u8] {
            // Windows allocates the credential and its blob as one owned block.
            let credential = unsafe { self.0.as_mut() };
            if credential.blob.is_null() || credential.blob_size == 0 {
                return &mut [];
            }
            unsafe { slice::from_raw_parts_mut(credential.blob, credential.blob_size as usize) }
        }
    }

    impl Drop for Credential {
        fn drop(&mut self) {
            self.blob().zeroize();
            // Only the returned buffer is cleared. The credential entry is read-only.
            unsafe { CredFree(self.0.as_ptr().cast()) };
        }
    }

    struct CachedCredential {
        last_written: [u32; 2],
        key: Option<String>,
    }

    static CREDENTIAL_ACCOUNT: Mutex<Option<CachedCredential>> = Mutex::new(None);

    pub(super) fn account_key() -> io::Result<Option<String>> {
        let mut cached = CREDENTIAL_ACCOUNT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(mut credential) = Credential::read()? else {
            *cached = None;
            return Ok(None);
        };
        let last_written = credential.last_written();
        let entry = match cached.as_ref() {
            Some(entry) if entry.last_written == last_written => entry,
            _ => cached.insert(CachedCredential {
                last_written,
                key: identity_key(credential.blob()),
            }),
        };
        entry
            .key
            .clone()
            .map(Some)
            .ok_or_else(|| ErrorKind::InvalidData.into())
    }

    #[derive(Deserialize)]
    struct TokenIdentity {
        id_token: Option<String>,
    }

    #[derive(Deserialize)]
    struct Identity {
        id_token: Option<String>,
        id_token_email: Option<String>,
        token: Option<TokenIdentity>,
    }

    fn identity_key(blob: &[u8]) -> Option<String> {
        let record: Identity = serde_json::from_slice(blob).ok()?;
        let id_token = record.id_token.or_else(|| record.token?.id_token);
        let claims = id_token
            .map(Zeroizing::new)
            .and_then(|token| identity_claims(&token));
        let identity = claims
            .as_ref()
            .and_then(|claims| claims.subject().or_else(|| claims.email()))
            .or_else(|| record.id_token_email.as_deref().map(str::trim))
            .filter(|identity| !identity.is_empty())?;
        Some(crate::account_hash(&[identity]))
    }

    #[cfg(test)]
    mod tests {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

        use super::*;

        #[test]
        fn hashes_email_in_the_credential_and_prefers_the_google_subject_when_present() {
            let raw = br#"{"token":{"access_token":"fixture","refresh_token":"fixture"},
                "id_token_email":"fixture@example.test","writer_id":"fixture-writer"}"#;
            let key = crate::account_hash(&["fixture@example.test"]);
            assert!(identity_key(raw).as_deref() == Some(&key));
            let payload = URL_SAFE_NO_PAD
                .encode(br#"{"sub":"fixture-subject","email":"fixture@example.test"}"#);
            let raw = format!(
                r#"{{"token":{{"id_token":"fixture.{payload}.unused"}},"id_token_email":"fixture@example.test"}}"#
            );
            assert!(
                identity_key(raw.as_bytes()) == Some(crate::account_hash(&["fixture-subject"]))
            );
            assert!(identity_key(br#"{"writer_id":"fixture-writer"}"#).is_none());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_selection_uses_the_local_account_before_running_a_command() {
        let dir = tempfile::tempdir().unwrap();
        let [account, _] = AntigravityCli::account_paths(dir.path());
        std::fs::write(&account, r#"{"active":null}"#).unwrap();
        let provider = AntigravityCli {
            binary: Some(dir.path().join("unused")),
            home: Some(dir.path().to_owned()),
            gemini_dir: None,
            config: None,
        };
        let select = || {
            let mut key = None;
            let attempts = provider.fetch_selected(&mut |selected| {
                key = Some(selected.to_owned());
                false
            });
            assert!(attempts.is_empty());
            key.unwrap()
        };
        assert!(select() == "default");
        for id in ["fixture-a", "fixture-second"] {
            std::fs::write(&account, format!(r#"{{"active":{{"accountId":"{id}"}}}}"#)).unwrap();
            assert!(select() == crate::account_hash(&[id]));
        }
    }

    fn fetch_error(provider: &AntigravityCli) -> (String, Option<String>) {
        let mut attempts = provider.fetch_selected(&mut |_| true);
        assert_eq!(attempts.len(), 1);
        let quota = attempts.remove(0).snapshot;
        (quota.account_key, quota.error)
    }

    #[test]
    fn agy_does_not_run_without_a_login_or_with_the_enterprise_gateway_on() {
        let dir = tempfile::tempdir().unwrap();
        let [account, _] = AntigravityCli::account_paths(dir.path());
        std::fs::write(&account, r#"{"active":null}"#).unwrap();
        let config = dir.path().join("config.json");
        // A missing binary: running it would fail with a different error.
        let mut provider = AntigravityCli {
            binary: Some(dir.path().join("missing-agy")),
            home: Some(dir.path().to_owned()),
            gemini_dir: None,
            config: Some(config.clone()),
        };
        assert_eq!(
            fetch_error(&provider),
            (
                "default".into(),
                Some("not signed in — open Antigravity CLI to sign in".into())
            )
        );

        std::fs::write(&account, r#"{"active":{"accountId":"fixture-a"}}"#).unwrap();
        let gateway = "quota unavailable while Antigravity's Enterprise Gateway is on";
        for (raw, on) in [
            (
                r#"{"gateway":{"enabled":true,"apiKey":"fixture-secret"},"models":[]}"#,
                true,
            ),
            (r#"{"gateway":{"enabled":false}}"#, false),
            (r#"{"gateway":{"enabled":"yes"}}"#, false),
            ("not json", false),
        ] {
            std::fs::write(&config, raw).unwrap();
            assert_eq!(gateway_enabled(&config), on, "{raw}");
        }
        std::fs::write(&config, r#"{"gateway":{"enabled":true}}"#).unwrap();
        assert_eq!(
            fetch_error(&provider),
            (crate::account_hash(&["fixture-a"]), Some(gateway.into()))
        );
        provider.config = None;
        let (_, error) = fetch_error(&provider);
        assert_ne!(error.as_deref(), Some(gateway));
    }

    #[test]
    fn the_home_override_names_the_gemini_directory_for_agy() {
        let root = PathBuf::from("fixture-root");
        for home in [
            "antigravity-cli",
            "antigravity",
            "antigravity-ide",
            "config",
        ] {
            assert_eq!(
                gemini_dir(root.join(".gemini").join(home)),
                root.join(".gemini")
            );
        }
        assert_eq!(gemini_dir(root.join(".gemini")), root.join(".gemini"));
        assert_eq!(gemini_dir(root.join("custom")), root.join("custom"));
        assert_eq!(
            gemini_dir(PathBuf::from("antigravity-cli")),
            PathBuf::from("antigravity-cli")
        );
    }

    #[test]
    fn legacy_usage_keeps_each_known_bucket_and_inverts_remaining_fraction() {
        let raw = include_bytes!("../../../fixtures/quota/antigravity-usage.json");
        let quota = parse_usage(raw, true, 0);
        assert_eq!(quota.source, QuotaSource::Cli);
        assert_eq!(quota.account_label.as_deref(), Some("Antigravity"));
        assert!(quota.plan.is_none());
        assert_eq!(quota.windows.len(), 5);
        assert_eq!(quota.windows[0].label, "Gemini 5h");
        assert_eq!(quota.windows[0].scope.as_deref(), Some("Gemini"));
        assert!(quota
            .windows
            .iter()
            .any(|window| window.scope.as_deref() == Some("Claude and GPT")));
        assert_eq!(quota.windows[1].used_percent, 25.0);
        assert_eq!(quota.windows[1].resets_at_ms, Some(1_893_456_000_000));
        assert_eq!(quota.windows[2].kind, QuotaWindowKind::Other);
        assert_eq!(quota.windows[3].used_percent, 100.0);
        assert_eq!(quota.windows[4].used_percent, 50.0);
    }

    #[test]
    fn usage_subcommand_keeps_the_cli_plan_and_windows() {
        let raw = include_bytes!("../../../fixtures/quota/antigravity-usage-subcommand.json");
        let quota = parse_usage(raw, true, 1);
        assert!(quota.error.is_none());
        assert_eq!(quota.source, QuotaSource::Cli);
        assert_eq!(quota.account_label.as_deref(), Some("g1-pro-tier"));
        assert_eq!(quota.plan.as_deref(), Some("g1-pro-tier"));
        assert_eq!(quota.windows.len(), 1);
        assert_eq!(quota.windows[0].used_percent, 25.0);
    }

    #[test]
    fn expires_structured_login_errors_and_redacts_invalid_output() {
        let raw = include_bytes!("../../../fixtures/quota/antigravity-expired.json");
        assert_eq!(
            parse_usage(raw, false, 0).error,
            Some(expired("Antigravity CLI"))
        );
        let quota = parse_usage(b"fixture-secret", false, 0);
        assert_eq!(
            quota.error.as_deref(),
            Some("Invalid Antigravity quota response")
        );
    }

    #[test]
    fn hung_fake_subprocess_is_killed_at_the_usage_deadline() {
        #[cfg(windows)]
        let mut command = Command::new("powershell.exe");
        #[cfg(windows)]
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 60",
        ]);
        #[cfg(not(windows))]
        let mut command = Command::new("sleep");
        #[cfg(not(windows))]
        command.arg("60");
        let start = std::time::Instant::now();
        let error = run_command(command, TIMEOUT).unwrap_err();
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_secs(20) && elapsed < Duration::from_secs(25));
        println!("fake CLI elapsed {:.3}s", elapsed.as_secs_f64());
        assert_eq!(error, "Quota subprocess timed out");
    }
}
