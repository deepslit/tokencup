// Claude Code probe arguments, version gating, and quota parsing adapted from
// token-monitor (src/shared/providers/claude/{probe,limits}.js), MIT License.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Datelike, Days, NaiveDate, NaiveTime, Utc};
use tokencup_model::QuotaWindow;
use tokio::io::{AsyncRead, ReadBuf};

use crate::claude::claude_window;
use crate::net::{process, proxy::ProxySettings};

const MIN_VERSION: [u32; 3] = [2, 1, 178];
pub const INTERVAL: Duration = Duration::from_secs(300);
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const USAGE_TIMEOUT: Duration = Duration::from_secs(30);
const OUTPUT_LIMIT: usize = 256 * 1024;
const USAGE_ARGS: &[&str] = &[
    "--tools",
    "",
    "--setting-sources",
    "user",
    "--settings",
    r#"{"disableAllHooks":true,"disableDeepLinkRegistration":"disable"}"#,
    "--strict-mcp-config",
    "--no-session-persistence",
    "-p",
    "--",
    "/usage",
];

type Version = Result<(), String>;
type LastProbe = Arc<Mutex<Option<ProbeBudget>>>;

struct ProbeBudget {
    last: Instant,
    manual_retry_used: bool,
    generation: Option<[u8; 32]>,
}

#[derive(Default)]
pub(crate) struct CliProbe {
    versions: Mutex<HashMap<PathBuf, (SystemTime, Version)>>,
    accounts: Mutex<HashMap<String, LastProbe>>,
}

pub(crate) struct ProbeRequest<'a> {
    pub account: &'a str,
    pub still_allowed: &'a dyn Fn() -> bool,
    pub generation: Option<[u8; 32]>,
    pub manual: bool,
    pub proxy: ProxySettings,
    pub config_dir: &'a Path,
    pub data_dir: &'a Path,
    pub path: &'a OsStr,
    pub timeout: Duration,
}

impl CliProbe {
    pub(crate) fn usage(&self, request: ProbeRequest<'_>) -> Result<Vec<QuotaWindow>, String> {
        let last = self
            .accounts
            .lock()
            .map_err(|_| "CLI probe state unavailable")?
            .entry(request.account.into())
            .or_default()
            .clone();
        let mut last = last.try_lock().map_err(|_| "CLI probe already running")?;
        let recent = last
            .as_ref()
            .filter(|budget| budget.last.elapsed() < INTERVAL);
        if recent.is_some_and(|budget| !request.manual || budget.manual_retry_used) {
            return Err("CLI probe limited to once every 5 min".into());
        }
        // Never keep launching Claude Code for the same rejected login. This
        // fingerprint lives only in memory. A manual retry is still rate limited.
        if !request.manual
            && request.generation.is_some()
            && last
                .as_ref()
                .is_some_and(|old| old.generation == request.generation)
        {
            return Err(
                "CLI renewal already attempted. Open Claude Code or refresh manually.".into(),
            );
        }
        if request
            .proxy
            .https
            .as_ref()
            .is_some_and(|url| !matches!(url.scheme(), "https" | "http"))
        {
            return Err("Claude Code requires an HTTP or HTTPS proxy for renewal".into());
        }
        *last = Some(ProbeBudget {
            generation: request.generation,
            last: Instant::now(),
            manual_retry_used: recent.is_some(),
        });

        let binary = find_binary(request.path).ok_or("CLI not found")?;
        let modified = modified(&binary)?;
        let probe = ProbeDir::new(request.data_dir)?;
        // Run the version check in the exact same environment as /usage.
        let command = || -> Result<Command, String> {
            let mut command = probe.command(&binary);
            if dirs::home_dir().is_some_and(|home| home.join(".claude") == request.config_dir) {
                command.env_remove("CLAUDE_CONFIG_DIR");
            } else {
                command.env(
                    "CLAUDE_CONFIG_DIR",
                    std::path::absolute(request.config_dir)
                        .map_err(|_| "CLI config directory unavailable")?,
                );
            }
            request.proxy.apply_resolved_to(&mut command);
            Ok(command)
        };
        self.check_version(&binary, modified, command()?)?;
        if self::modified(&binary)? != modified {
            return Err("CLI changed after version check".into());
        }
        if !(request.still_allowed)() {
            return Err("Claude CLI renewal paused or proxy changed".into());
        }
        let mut command = command()?;
        command.args(USAGE_ARGS);
        let output = run(command, request.timeout)?;
        parse_usage(&output, crate::now_ms())
    }

    fn check_version(&self, binary: &Path, modified: SystemTime, mut command: Command) -> Version {
        let mut versions = self
            .versions
            .lock()
            .map_err(|_| "CLI version cache unavailable")?;
        if let Some((cached, result)) = versions.get(binary) {
            if *cached == modified {
                return result.clone();
            }
        }

        command.arg("--version");
        let result = version_gate(&run(command, VERSION_TIMEOUT)?);
        versions.insert(binary.to_owned(), (modified, result.clone()));
        result
    }
}

fn version_gate(output: &str) -> Version {
    let output = output.trim();
    let version = output.strip_suffix(" (Claude Code)").unwrap_or(output);
    let numbers = version
        .split('.')
        .map(str::parse::<u32>)
        .collect::<Result<Vec<_>, _>>();
    let Ok([major, minor, patch]) = numbers.as_deref() else {
        return Err("CLI version unrecognized".into());
    };
    // Reject signs, prereleases, and anything outside the known version format.
    if !version
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return Err("CLI version unrecognized".into());
    }
    if [*major, *minor, *patch] >= MIN_VERSION {
        Ok(())
    } else {
        Err(format!("CLI version too old ({major}.{minor}.{patch})"))
    }
}

fn modified(binary: &Path) -> Result<SystemTime, &'static str> {
    fs::metadata(binary)
        .and_then(|meta| meta.modified())
        .map_err(|_| "CLI modification time unavailable")
}

fn find_binary(path: &OsStr) -> Option<PathBuf> {
    #[cfg(windows)]
    let names = ["claude.exe", "claude.cmd"];
    #[cfg(not(windows))]
    let names = ["claude"];
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| names.map(|name| dir.join(name)))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    meta.is_file()
}

struct ProbeDir {
    cwd: PathBuf,
}

impl ProbeDir {
    fn new(data_dir: &Path) -> Result<Self, &'static str> {
        const UNAVAILABLE: &str = "CLI probe directory unavailable";
        let root = std::path::absolute(data_dir)
            .map_err(|_| UNAVAILABLE)?
            .join("probe");
        let cwd = root.join("claude");
        fs::create_dir_all(&root).map_err(|_| UNAVAILABLE)?;
        let root_meta = fs::symlink_metadata(&root).map_err(|_| UNAVAILABLE)?;
        if !plain_directory(&root_meta) {
            return Err(UNAVAILABLE);
        }
        let mut dir = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
        match dir.recursive(false).create(&cwd) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(UNAVAILABLE),
        }
        let meta = fs::symlink_metadata(&cwd).map_err(|_| UNAVAILABLE)?;
        if !plain_directory(&meta)
            || fs::read_dir(&cwd)
                .map_err(|_| UNAVAILABLE)?
                .next()
                .is_some()
        {
            return Err(UNAVAILABLE);
        }
        Ok(Self { cwd })
    }

    fn command(&self, binary: &Path) -> Command {
        // Claude needs the user's environment to locate its own login.
        let mut command = Command::new(binary);
        command
            .current_dir(&self.cwd)
            .env("DISABLE_AUTOUPDATER", "1")
            .env("DISABLE_TELEMETRY", "1")
            .env("DISABLE_ERROR_REPORTING", "1")
            .env("TERM", "dumb")
            .env("NO_COLOR", "1")
            // parse_reset interprets reset times without a time zone as UTC.
            .env("TZ", "UTC");
        // An npm install is a script that needs `node` from the same folders.
        #[cfg(unix)]
        if let Some(path) = process::search_path() {
            command.env("PATH", path);
        }
        command
    }
}

fn plain_directory(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            // FILE_ATTRIBUTE_REPARSE_POINT
            return false;
        }
    }
    meta.is_dir()
}

fn run(command: Command, timeout: Duration) -> Result<String, String> {
    run_with_timeout(command, || timeout)
}

fn run_with_timeout(
    mut command: Command,
    timeout: impl FnOnce() -> Duration,
) -> Result<String, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    process::configure(&mut command);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "CLI subprocess unavailable")?;
    runtime.block_on(async {
        let mut child = tokio::process::Command::from(command)
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "CLI could not start")?;
        let tree = process::Tree::attach(&mut child)?;
        let read = async {
            let mut stdout = child.stdout.take().ok_or("CLI output unavailable")?;
            let mut bytes = zeroize::Zeroizing::new(Vec::new());
            let mut buffer = [0; 8 * 1024];
            loop {
                let mut read = ReadBuf::new(&mut buffer);
                std::future::poll_fn(|cx| Pin::new(&mut stdout).poll_read(cx, &mut read))
                    .await
                    .map_err(|_| "CLI output unavailable")?;
                if read.filled().is_empty() {
                    break;
                }
                if bytes.len() + read.filled().len() > OUTPUT_LIMIT {
                    return Err("CLI output too large".into());
                }
                bytes.extend_from_slice(read.filled());
            }
            let status = child.wait().await.map_err(|_| "CLI exit unavailable")?;
            if !status.success() {
                return Err(status.code().map_or_else(
                    || "CLI exited unsuccessfully".into(),
                    |code| format!("CLI exited with status {code}"),
                ));
            }
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        };
        match tokio::time::timeout(timeout(), read).await {
            Ok(Ok(output)) => Ok(output),
            result => {
                tree.stop();
                let _ = child.kill().await;
                result.unwrap_or_else(|_| Err("CLI timed out".into()))
            }
        }
    })
}

fn strip_ansi(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            clean.push(ch);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                let mut escape = false;
                for next in chars.by_ref() {
                    if next == '\x07' || (escape && next == '\\') {
                        break;
                    }
                    escape = next == '\x1b';
                }
            }
            Some('(' | ')') => {
                chars.next();
            }
            _ => {}
        }
    }
    clean
}

fn section(line: &str) -> Option<Option<usize>> {
    if line.starts_with("current session") {
        return Some(Some(0));
    }
    if line.starts_with("extra usage") {
        return Some(None);
    }
    let rest = line.strip_prefix("current week")?.trim_start();
    let Some(scope) = rest.strip_prefix('(') else {
        return Some(Some(1));
    };
    Some(match scope.split_once(')').map(|(name, _)| name) {
        Some("all models") => Some(1),
        Some("opus" | "opus only") => Some(2),
        Some("sonnet" | "sonnet only") => Some(3),
        Some("fable" | "fable only") => Some(4),
        _ => None,
    })
}

fn used_percent(line: &str) -> Option<f64> {
    let (before, after) = line.split_once('%')?;
    let numeric = before
        .trim_end()
        .rsplit(|c: char| !c.is_ascii_digit() && c != '.')
        .next()?;
    let percent = numeric.parse::<f64>().ok()?.clamp(0.0, 100.0);
    match after
        .trim_start()
        .split(|ch: char| !ch.is_ascii_alphabetic())
        .next()?
    {
        "used" | "spent" | "consumed" => Some(percent),
        "left" | "remaining" | "available" => Some(100.0 - percent),
        _ => None,
    }
}

fn parse_usage(output: &str, now: i64) -> Result<Vec<QuotaWindow>, String> {
    let clean = strip_ansi(output).to_ascii_lowercase();
    let mut active = None;
    let mut sections = [(None, None); 5];
    for (number, line) in clean.lines().map(str::trim).enumerate() {
        if let Some(found) = section(line) {
            active = found.map(|index| (index, number));
        }
        let Some((index, start)) = active.filter(|(_, start)| number - start < 14) else {
            continue;
        };
        let (percent, reset) = &mut sections[index];
        if number - start < 12 {
            *percent = percent.or_else(|| used_percent(line));
        }
        *reset = reset.or_else(|| {
            let (_, label) = line.split_once("resets")?;
            parse_reset(label, now)
        });
    }
    if sections[..2].iter().all(|(percent, _)| percent.is_none()) {
        return Err("CLI output contained no session or weekly percentage".into());
    }
    Ok([
        "five_hour",
        "seven_day",
        "seven_day_opus",
        "seven_day_sonnet",
        "seven_day_fable",
    ]
    .into_iter()
    .zip(sections)
    .filter_map(|(key, (percent, reset))| claude_window(key, percent?, reset))
    .collect())
}

fn parse_reset(label: &str, now: i64) -> Option<i64> {
    let label = label.trim_start_matches([':', ' ']).trim();
    if let Ok(absolute) = DateTime::parse_from_rfc3339(label) {
        return Some(absolute.timestamp_millis());
    }
    // The probe sets TZ=UTC so an unlabeled clock or calendar date is UTC.
    let label = match label.split_once('(') {
        Some((label, zone)) if matches!(zone.trim(), "utc)" | "gmt)" | "etc/utc)") => label,
        Some(_) => return None,
        None => label,
    };
    let label = label.trim();
    let now = DateTime::<Utc>::from_timestamp_millis(now)?;
    let months = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let month = label
        .get(..3)
        .and_then(|prefix| months.iter().position(|name| *name == prefix));
    let result = if let Some(month) = month {
        let after_month = label
            .trim_start_matches(|ch: char| ch.is_ascii_alphabetic())
            .trim_start();
        let day_end = after_month
            .find(|ch: char| !ch.is_ascii_digit())
            .unwrap_or(after_month.len());
        let day = after_month[..day_end].parse().ok()?;
        let clock = after_month[day_end..].trim_start_matches([',', ' ']);
        let clock = clock.strip_prefix("at").unwrap_or(clock).trim();
        let time = if clock.is_empty() {
            NaiveTime::MIN
        } else {
            parse_clock(clock)?
        };
        let month = month as u32 + 1;
        let date = NaiveDate::from_ymd_opt(now.year(), month, day)
            .filter(|date| date.and_time(time).and_utc() > now)
            .or_else(|| NaiveDate::from_ymd_opt(now.year() + 1, month, day))?;
        date.and_time(time)
    } else {
        let time = parse_clock(label)?;
        let date = now.date_naive();
        let date = if date.and_time(time).and_utc() <= now {
            date.checked_add_days(Days::new(1))?
        } else {
            date
        };
        date.and_time(time)
    };
    Some(result.and_utc().timestamp_millis())
}

fn parse_clock(clock: &str) -> Option<NaiveTime> {
    let (clock, suffix) = match clock
        .strip_suffix("am")
        .or_else(|| clock.strip_suffix("pm"))
    {
        Some(digits) => (digits.trim_end(), clock.get(digits.len()..)),
        None => (clock, None),
    };
    let (hour, minute) = clock.split_once(':').unwrap_or((clock, "0"));
    let hour = hour.parse::<u32>().ok()?;
    let hour = match suffix {
        Some("am") if (1..=12).contains(&hour) => hour % 12,
        Some("pm") if (1..=12).contains(&hour) => hour % 12 + 12,
        None => hour,
        _ => return None,
    };
    NaiveTime::from_hms_opt(hour, minute.parse().ok()?, 0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokencup_model::QuotaWindowKind;

    #[test]
    fn parses_used_left_ansi_resets_and_model_windows() {
        let now = DateTime::parse_from_rfc3339("2026-12-31T20:00:00Z")
            .unwrap()
            .timestamp_millis();
        let output = "\x1b[1mCurrent session\x1b[0m:\r\n  ███ 12.5% used\r\n  Resets 6pm (UTC)\r\n\
           Current week (all models): 72% left · resetsJan2at6:30pm(UTC)\n\
           Current week (Opus)\n  35% used\nResets 2027-01-04T00:00:00Z\n\
           Current week (Sonnet only): 5% left\n\
           Current week (Fable): 6% used\n\
           Current week (unrecognized): 91% used";
        let windows = parse_usage(output, now).unwrap();
        assert_eq!(windows.len(), 5);
        assert_eq!(
            windows.iter().map(|w| w.used_percent).collect::<Vec<_>>(),
            [12.5, 28.0, 35.0, 95.0, 6.0]
        );
        assert_eq!(windows[0].kind, QuotaWindowKind::FiveHour);
        assert_eq!(windows[1].kind, QuotaWindowKind::Weekly);
        assert_eq!(windows[2].kind, QuotaWindowKind::WeeklyOpus);
        assert_eq!(windows[3].kind, QuotaWindowKind::WeeklySonnet);
        for (window, reset) in windows.iter().zip([
            "2027-01-01T18:00:00Z",
            "2027-01-02T18:30:00Z",
            "2027-01-04T00:00:00Z",
        ]) {
            assert_eq!(
                window.resets_at_ms,
                Some(
                    DateTime::parse_from_rfc3339(reset)
                        .unwrap()
                        .timestamp_millis()
                )
            );
        }
    }

    #[test]
    fn keeps_partial_quotas_and_rejects_missing_percentages() {
        let windows = parse_usage("Current session\n100% left", 0).unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].used_percent, 0.0);
        assert_eq!(windows[0].resets_at_ms, None);
        let windows = parse_usage("Current week\n81% used", 0).unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].kind, QuotaWindowKind::Weekly);
        assert_eq!(windows[0].used_percent, 81.0);
        for output in [
            "garbage 12% used",
            "Current week\nResets 6pm",
            "Current session\n50%",
            "Current week (Sonnet only)\n65% left",
            "Current session\nExtra usage\n17% used",
        ] {
            assert!(parse_usage(output, 0).is_err());
        }
    }

    pub(crate) struct FakeCli(tempfile::TempDir);

    impl FakeCli {
        pub(crate) fn new(version: &str) -> Self {
            let temp = tempfile::Builder::new()
                .prefix("fake claude ")
                .tempdir()
                .unwrap();
            #[cfg(windows)]
            let (name, script) = (
                "claude.cmd",
                format!(
                    "@echo off\r\nif \"%~1\"==\"--version\" goto version\r\n\
                     if \"%~1\"==\"--check-env\" goto check_env\r\n\
                     echo usage>>\"%~dp0usage\"\r\n\
                     if not \"%~1\"==\"--tools\" exit /b 11\r\n\
                     if not %2==\"\" exit /b 12\r\n\
                     if not \"%~3\"==\"--setting-sources\" exit /b 13\r\n\
                     if not \"%~4\"==\"user\" exit /b 14\r\n\
                     if not \"%~5\"==\"--settings\" exit /b 15\r\n\
                     setlocal EnableDelayedExpansion\r\n\
                     set \"settings=%~6\"\r\n\
                     set \"settings=!settings:\"\"=\"!\"\r\n\
                     if not \"!settings!\"==\"{{\"disableAllHooks\":true,\"disableDeepLinkRegistration\":\"disable\"}}\" exit /b 16\r\n\
                     endlocal\r\n\
                     if not \"%~7\"==\"--strict-mcp-config\" exit /b 17\r\n\
                     if not \"%~8\"==\"--no-session-persistence\" exit /b 18\r\n\
                     shift /1\r\nshift /1\r\n\
                     if not \"%~7\"==\"-p\" exit /b 19\r\n\
                     if not \"%~8\"==\"--\" exit /b 20\r\n\
                     if not \"%~9\"==\"/usage\" exit /b 21\r\n\
                     shift /1\r\nif not [%9]==[] exit /b 22\r\n\
                     if /i not \"%CLAUDE_CONFIG_DIR%\"==\"%~dp0test-login\" exit /b 33\r\n\
                     if not \"%TZ%\"==\"UTC\" exit /b 23\r\n\
                     if /i not \"%CD%\"==\"%~dp0probe\\claude\" exit /b 27\r\n\
                     if not \"%DISABLE_AUTOUPDATER%\"==\"1\" exit /b 29\r\n\
                     if not \"%TERM%\"==\"dumb\" exit /b 30\r\n\
                     if not \"%NO_COLOR%\"==\"1\" exit /b 31\r\n\
                     if exist \"%~dp0require-proxy\" (\r\n\
                     if not \"%HTTPS_PROXY%\"==\"http://127.0.0.1:9/\" exit /b 24\r\n\
                     if not \"%HTTP_PROXY%\"==\"http://127.0.0.1:9/\" exit /b 25\r\n\
                     if not \"%NO_PROXY%\"==\"fixture.invalid\" exit /b 26\r\n)\r\n\
                     echo Current session: 12%% used\r\necho Current week: 80%% left\r\nexit /b 0\r\n\
                     :version\r\necho version>>\"%~dp0version\"\r\necho {version}\r\nexit /b 0\r\n\
                     :check_env\r\nsetlocal EnableDelayedExpansion\r\n\
                     for %%V in (HOME USERPROFILE CLAUDE_CONFIG_DIR APPDATA LOCALAPPDATA) do (\r\n\
                     if not \"!%%V!\"==\"!TOKENCUP_EXPECTED_%%V!\" exit /b 32\r\n)\r\nexit /b 0\r\n"
                ),
            );
            #[cfg(unix)]
            let (name, script) = (
                "claude",
                format!(
                    "#!/bin/sh\nroot=${{0%/*}}\n\
                     if [ \"$1\" = --version ]; then\n\
                     echo version >> \"$root/version\"\nprintf '%s\\n' '{version}'\nexit 0\nfi\n\
                     if [ \"$1\" = --check-env ]; then\n\
                     [ \"${{HOME-}}\" = \"$TOKENCUP_EXPECTED_HOME\" ] && \
                     [ \"${{USERPROFILE-}}\" = \"$TOKENCUP_EXPECTED_USERPROFILE\" ] && \
                     [ \"${{CLAUDE_CONFIG_DIR-}}\" = \"$TOKENCUP_EXPECTED_CLAUDE_CONFIG_DIR\" ] && \
                     [ \"${{APPDATA-}}\" = \"$TOKENCUP_EXPECTED_APPDATA\" ] && \
                     [ \"${{LOCALAPPDATA-}}\" = \"$TOKENCUP_EXPECTED_LOCALAPPDATA\" ]\nexit $?\nfi\n\
                     echo usage >> \"$root/usage\"\n\
                     [ \"$#\" = 11 ] && [ \"$1\" = --tools ] && [ -z \"$2\" ] && \
                     [ \"$3\" = --setting-sources ] && [ \"$4\" = user ] && \
                     [ \"$5\" = --settings ] && [ \"$6\" = '{{\"disableAllHooks\":true,\"disableDeepLinkRegistration\":\"disable\"}}' ] && \
                     [ \"$7\" = --strict-mcp-config ] && \
                     [ \"$8\" = --no-session-persistence ] && [ \"$9\" = -p ] && \
                     [ \"${{10}}\" = -- ] && [ \"${{11}}\" = /usage ] && \
                     [ \"$CLAUDE_CONFIG_DIR\" = \"$root/test-login\" ] && [ \"$TZ\" = UTC ] && [ . -ef \"$root/probe/claude\" ] && \
                     [ \"$DISABLE_AUTOUPDATER\" = 1 ] && \
                     [ \"$TERM\" = dumb ] && [ \"$NO_COLOR\" = 1 ] || exit 20\n\
                     if [ -f \"$root/require-proxy\" ]; then\n\
                     [ \"$HTTPS_PROXY\" = http://127.0.0.1:9/ ] && \
                     [ \"$HTTP_PROXY\" = http://127.0.0.1:9/ ] && \
                     [ \"$NO_PROXY\" = fixture.invalid ] || exit 21\nfi\n\
                     printf 'Current session: 12%% used\\nCurrent week: 80%% left\\n'"
                ),
            );
            let binary = temp.path().join(name);
            fs::write(&binary, script).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
            }
            Self(temp)
        }

        pub(crate) fn run(
            &self,
            probe: &CliProbe,
            account: &str,
            manual: bool,
            timeout: Duration,
            proxy: ProxySettings,
        ) -> Result<Vec<QuotaWindow>, String> {
            probe.usage(ProbeRequest {
                still_allowed: &|| true,
                generation: None,
                account,
                manual,
                proxy: proxy.resolve_with(Default::default(), ProxySettings::default),
                config_dir: &self.0.path().join("test-login"),
                data_dir: self.0.path(),
                path: self.0.path().as_os_str(),
                timeout,
            })
        }

        pub(crate) fn count(&self, marker: &str) -> usize {
            fs::read_to_string(self.0.path().join(marker))
                .map_or(0, |contents| contents.lines().count())
        }

        pub(crate) fn require_proxy(&self) {
            fs::write(self.0.path().join("require-proxy"), []).unwrap();
        }
    }

    #[test]
    fn probe_child_inherits_the_login_environment() {
        let fake = FakeCli::new("2.1.178");
        let binary = find_binary(fake.0.path().as_os_str()).unwrap();
        let mut command = ProbeDir::new(fake.0.path()).unwrap().command(&binary);
        command.arg("--check-env");
        for key in [
            "HOME",
            "USERPROFILE",
            "CLAUDE_CONFIG_DIR",
            "APPDATA",
            "LOCALAPPDATA",
        ] {
            command.env(
                format!("TOKENCUP_EXPECTED_{key}"),
                std::env::var_os(key).unwrap_or_default(),
            );
        }
        assert!(run(command, VERSION_TIMEOUT).is_ok());
    }

    #[test]
    fn old_or_unrecognized_version_never_runs_usage() {
        for (version, message) in [
            ("2.1.177 (Claude Code)", "CLI version too old (2.1.177)"),
            ("2.1.178-preview (Claude Code)", "CLI version unrecognized"),
        ] {
            let fake = FakeCli::new(version);
            let probe = CliProbe::default();
            assert_eq!(
                fake.run(
                    &probe,
                    "first",
                    false,
                    USAGE_TIMEOUT,
                    ProxySettings::default()
                )
                .unwrap_err(),
                message
            );
            assert_eq!(fake.count("version"), 1);
            assert_eq!(fake.count("usage"), 0);
        }
    }

    #[test]
    fn automatic_probes_are_per_account_and_manual_can_retry() {
        let fake = FakeCli::new("2.1.178 (Claude Code)");
        let probe = CliProbe::default();
        let start = Instant::now();
        let run =
            |key, manual| fake.run(&probe, key, manual, USAGE_TIMEOUT, ProxySettings::default());
        let windows = run("first", false).unwrap();
        println!("probe_ms={:.3}", start.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].used_percent, 12.0);
        assert!(run("first", false).is_err());
        assert!(run("second", false).is_ok());
        assert!(run("first", true).is_ok());
        assert!(run("first", true).is_err());
        assert!(run("first", false).is_err());
        probe.accounts.lock().unwrap()["first"]
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .last = Instant::now() - INTERVAL;
        assert!(run("first", false).is_ok());
        assert_eq!(fake.count("version"), 1);
        assert_eq!(fake.count("usage"), 4);
        let binary = find_binary(fake.0.path().as_os_str()).unwrap();
        fs::File::options()
            .write(true)
            .open(binary)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(123))
            .unwrap();
        assert!(run("third", false).is_ok());
        assert_eq!(fake.count("version"), 2);
        let mut entries = fs::read_dir(fake.0.path().join("probe")).unwrap();
        assert_eq!(entries.by_ref().count(), 1);
        assert_eq!(
            fs::read_dir(fake.0.path().join("probe/claude"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn disabling_network_during_version_check_prevents_usage() {
        let fake = FakeCli::new("2.1.354 (Claude Code)");
        let result = CliProbe::default().usage(ProbeRequest {
            account: "fixture",
            generation: Some([0; 32]),
            still_allowed: &|| false,
            manual: true,
            proxy: Default::default(),
            config_dir: &fake.0.path().join("test-login"),
            data_dir: fake.0.path(),
            path: fake.0.path().as_os_str(),
            timeout: USAGE_TIMEOUT,
        });
        assert!(result.is_err());
        assert_eq!(fake.count("version"), 1);
        assert_eq!(fake.count("usage"), 0);
    }

    #[test]
    fn automatic_renewal_is_bounded_to_one_per_credential() {
        let fake = FakeCli::new("2.1.178 (Claude Code)");
        let probe = CliProbe::default();
        let run = |generation, manual| {
            probe.usage(ProbeRequest {
                still_allowed: &|| true,
                account: "a",
                generation: Some([generation; 32]),
                manual,
                proxy: Default::default(),
                config_dir: &fake.0.path().join("test-login"),
                data_dir: fake.0.path(),
                path: fake.0.path().as_os_str(),
                timeout: USAGE_TIMEOUT,
            })
        };
        let advance = || {
            probe.accounts.lock().unwrap()["a"]
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .last = Instant::now() - INTERVAL;
        };
        assert!(run(1, false).is_ok());
        advance();
        assert!(run(1, false).is_err());
        assert_eq!(fake.count("usage"), 1);
        assert!(run(1, true).is_ok());
        advance();
        assert!(run(2, false).is_ok());
        assert_eq!(fake.count("usage"), 3);
    }

    #[test]
    fn hanging_cli_is_killed_at_timeout() {
        use std::io::{ErrorKind, Read};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut command = timeout_fixture_command();
        command.env(
            "TOKENCUP_TIMEOUT_FIXTURE",
            listener.local_addr().unwrap().to_string(),
        );
        let mut connection = None;
        let mut started = Instant::now();
        let timeout = Duration::from_millis(100);
        let result = run_with_timeout(command, || {
            // Start the timeout only once the fixture is blocked on its connection.
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        connection = Some(stream);
                        break;
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "timeout fixture never connected");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("could not accept timeout fixture: {error}"),
                }
            }
            started = Instant::now();
            timeout
        });
        let elapsed = started.elapsed();
        println!("timeout_ms={:.3}", elapsed.as_secs_f64() * 1000.0);
        assert_eq!(result.unwrap_err(), "CLI timed out");
        assert!(elapsed >= timeout);
        let mut connection = connection.unwrap();
        connection.set_nonblocking(false).unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        match connection.read(&mut [0]) {
            Ok(0) => {}
            Err(error) if error.kind() == ErrorKind::ConnectionReset => {}
            result => panic!("fixture did not close its connection: {result:?}"),
        }
    }

    fn timeout_fixture_command() -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--ignored", "--exact", "claude_cli::tests::timeout_fixture"]);
        command
    }

    #[test]
    #[ignore = "subprocess for hanging_cli_is_killed_at_timeout"]
    fn timeout_fixture() {
        use std::io::Read;
        use std::net::TcpStream;

        // On Unix the descendant holds the connection, so EOF also proves the group was killed.
        #[cfg(unix)]
        if std::env::var_os("TOKENCUP_TIMEOUT_DESCENDANT").is_none() {
            assert!(timeout_fixture_command()
                .env("TOKENCUP_TIMEOUT_DESCENDANT", "1")
                .status()
                .unwrap()
                .success());
            return;
        }
        let mut connection =
            TcpStream::connect(std::env::var("TOKENCUP_TIMEOUT_FIXTURE").unwrap()).unwrap();
        // The parent checks EOF while leaving this end blocked. Bound the fixture's
        // lifetime if the test process exits before it can actually terminate it.
        connection
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let _ = connection.read(&mut [0]);
    }
}
