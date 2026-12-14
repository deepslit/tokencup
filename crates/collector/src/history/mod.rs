use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{Harness, TokenCounts, UsageEvent};

mod cc_switch;
mod codeburn;
mod magpie;
mod monitor;
mod token_monitor;
mod tokentracker;

pub const PAGE_SIZE: usize = 1024;
pub const HOUR: i64 = 3_600_000;

#[derive(Clone, Copy)]
pub struct Source {
    pub id: &'static str,
    pub name: &'static str,
    pub rank: u8,
    pub env: &'static str,
    kind: Kind,
    kinds: &'static [(&'static str, Harness)],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    CcSwitch,
    Magpie,
    TokenMonitor,
    Tracker,
    Codeburn,
    Monitor,
    Ccusage,
    Tokscale,
    Codexbar,
}

const CC_SWITCH_KINDS: &[(&str, Harness)] = &[
    ("session_log", Harness::Claude),
    ("codex_session", Harness::Codex),
    ("agy_session", Harness::Antigravity),
    ("kimi_session", Harness::Kimi),
    ("gemini_session", Harness::Gemini),
    ("opencode_session", Harness::Opencode),
    ("copilot_session", Harness::Copilot),
    ("qoder_session", Harness::Qoder),
    ("qoder_cn_session", Harness::Qoder),
    ("zcode_session", Harness::Zcode),
    ("codebuddy_session", Harness::Codebuddy),
    ("codebuddy_ide_session", Harness::CodebuddyIde),
    ("workbuddy_session", Harness::Workbuddy),
    ("grok_session", Harness::Grokbuild),
    ("mcode_session", Harness::Mcode),
    ("pi_session", Harness::Pi),
    ("omp_session", Harness::Omp),
    ("dsh_session", Harness::Dsh),
    ("dsh_account_session", Harness::Dsh),
];
const COMMON_KINDS: &[(&str, Harness)] = &[
    ("claude-code", Harness::Claude),
    ("claude_code", Harness::Claude),
    ("Claude Code", Harness::Claude),
    ("codex-cli", Harness::Codex),
    ("Codex", Harness::Codex),
    ("agy", Harness::Antigravity),
    ("kimi-code", Harness::Kimi),
    ("gemini-cli", Harness::Gemini),
    ("github-copilot", Harness::Copilot),
    ("open-code", Harness::Opencode),
    ("grok", Harness::Grokbuild),
];

macro_rules! source {
    ($id:literal, $name:literal, $rank:literal, $kind:ident, $env:literal, $map:expr) => {
        Source {
            id: $id,
            name: $name,
            rank: $rank,
            env: concat!("TOKENCUP_SRC_", $env),
            kind: Kind::$kind,
            kinds: $map,
        }
    };
}

// Order breaks same-rank ties. Keep it stable across releases.
pub const SOURCES: &[Source] = &[
    source!(
        "cc-switch",
        "cc-switch",
        2,
        CcSwitch,
        "CC_SWITCH",
        CC_SWITCH_KINDS
    ),
    source!("magpie", "magpie", 2, Magpie, "MAGPIE", COMMON_KINDS),
    source!(
        "token-monitor",
        "Token Monitor",
        3,
        TokenMonitor,
        "TOKEN_MONITOR",
        COMMON_KINDS
    ),
    source!(
        "claude-monitor",
        "Claude-Code-Usage-Monitor",
        4,
        Monitor,
        "CLAUDE_MONITOR",
        COMMON_KINDS
    ),
    source!(
        "tokentracker",
        "TokenTracker",
        5,
        Tracker,
        "TOKENTRACKER",
        COMMON_KINDS
    ),
    source!(
        "codeburn",
        "codeburn",
        5,
        Codeburn,
        "CODEBURN",
        COMMON_KINDS
    ),
    source!("ccusage", "ccusage", 1, Ccusage, "CCUSAGE", &[]),
    source!("tokscale", "tokscale", 1, Tokscale, "TOKSCALE", &[]),
    source!("codexbar", "CodexBar", 1, Codexbar, "CODEXBAR", &[]),
];

impl Source {
    fn harness(self, name: &str) -> Option<Harness> {
        self.kinds
            .iter()
            .find(|(kind, _)| *kind == name)
            .map(|(_, h)| *h)
            .or_else(|| {
                let harness = Harness::parse(name);
                (harness != Harness::Unknown).then_some(harness)
            })
    }

    /// Bind an adapter to an explicit store path, without consulting defaults.
    pub fn adapter_at(self, path: &Path) -> Box<dyn HistoryAdapter> {
        Box::new(Adapter {
            source: self,
            root: Some(path.to_owned()),
            overridden: true,
        })
    }

    pub fn adapter(self, home: Option<&Path>, cc_switch: Option<&Path>) -> Box<dyn HistoryAdapter> {
        let override_path = env_path(self.env);
        let config = env_path("XDG_CONFIG_HOME").or_else(|| home.map(|home| home.join(".config")));
        let root = match self.kind {
            Kind::CcSwitch => cc_switch
                .map(Path::to_path_buf)
                .or_else(|| home.map(|p| p.join(".cc-switch/cc-switch.db"))),
            Kind::Magpie => config
                .as_ref()
                .map(|p| p.join("magpie/usage.jsonl"))
                .filter(|p| p.is_file())
                .or_else(|| {
                    find_on_path("magpie").and_then(|p| Some(p.parent()?.join("data/usage.jsonl")))
                }),
            Kind::TokenMonitor => env_path("TOKEN_MONITOR_SHARED_DIR").or_else(|| {
                let data = if cfg!(windows) {
                    env_path("APPDATA")
                } else if cfg!(target_os = "macos") {
                    home.map(|p| p.join("Library/Application Support"))
                } else {
                    config.clone()
                };
                data.map(|p| p.join("Token Monitor"))
            }),
            Kind::Tracker => home.map(|p| p.join(".tokentracker/tracker")),
            Kind::Codeburn => {
                env_path("CODEBURN_CACHE_DIR").or_else(|| home.map(|p| p.join(".cache/codeburn")))
            }
            Kind::Monitor => home.map(|p| p.join(".claude-monitor/warehouse/usage.json")),
            Kind::Ccusage => home.map(|p| p.join(".claude")),
            Kind::Tokscale => config.map(|p| p.join("tokscale/cache")),
            Kind::Codexbar => home
                .filter(|_| cfg!(target_os = "macos"))
                .map(|p| p.join("Library/Caches/CodexBar")),
        };
        Box::new(Adapter {
            source: self,
            root: override_path.clone().or(root),
            overridden: override_path.is_some(),
        })
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path).find_map(|dir| {
        [
            name.to_owned(),
            format!("{name}.exe"),
            format!("{name}.cmd"),
        ]
        .into_iter()
        .map(|name| dir.join(name))
        .find(|p| p.is_file())
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    parts: Vec<FileStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileStamp {
    part: String,
    format: String,
    file: (SystemTime, u64),
    wal: Option<(SystemTime, u64)>,
}

#[derive(Clone, Debug)]
pub struct Detection {
    pub detected: bool,
    pub stamp: Option<Stamp>,
    files: Vec<(Part, PathBuf)>,
}

#[derive(Clone, Copy, Debug)]
enum Part {
    CcSwitch,
    Magpie,
    Tracker,
    Monitor,
    Codeburn(u32),
    SessionsSql,
    SessionsJson,
    Daily,
}

impl Part {
    fn key(self) -> &'static str {
        match self {
            Self::SessionsSql | Self::SessionsJson => "sessions",
            Self::Daily => "daily",
            _ => "main",
        }
    }

    fn format(self) -> String {
        match self {
            Self::CcSwitch => "sqlite+daily".into(),
            Self::Codeburn(version) => format!("json-{version}"),
            part if part.sqlite() => "sqlite".into(),
            _ => "json".into(),
        }
    }

    fn sqlite(self) -> bool {
        matches!(self, Self::CcSwitch | Self::SessionsSql)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub stamp: Option<Stamp>,
    pub position: Option<Value>,
    pub last_read_ms: Option<i64>,
    pub skipped: u64,
    pub unsupported: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unit {
    Session {
        rank: u8,
    },
    Message,
    Bucket {
        end_ms: i64,
        unmodelled: bool,
        replace: bool,
    },
}

#[derive(Clone, Debug)]
pub struct Row {
    pub event: UsageEvent,
    pub unit: Unit,
    pub message_id: Option<String>,
}

pub struct Page {
    pub part: &'static str,
    pub rows: Vec<Row>,
    pub position: Option<Value>,
    pub skipped: u64,
    pub reset: bool,
    pub complete: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unsupported history format")]
    Unsupported,
    #[error("history file could not be read")]
    Read,
}

impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Read
    }
}
impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Read
    }
}

pub trait HistoryAdapter {
    fn detect(&self) -> Result<Detection, Error>;
    fn schema_ok(&self, found: &Detection) -> Result<bool, Error>;
    fn read_since(
        &self,
        found: &Detection,
        cursor: &Cursor,
    ) -> Result<Box<dyn Iterator<Item = Result<Page, Error>>>, Error>;
}

type Pages = Box<dyn Iterator<Item = Result<Page, Error>>>;

struct Adapter {
    source: Source,
    root: Option<PathBuf>,
    overridden: bool,
}

impl HistoryAdapter for Adapter {
    fn detect(&self) -> Result<Detection, Error> {
        let mut detection = Detection {
            detected: false,
            stamp: None,
            files: Vec::new(),
        };
        let Some(root) = self.root.as_ref() else {
            return Ok(detection);
        };
        let root_file = file_stamp(root)?.is_some();
        let files = match self.source.kind {
            Kind::Ccusage => {
                detection.detected = if self.overridden {
                    root.exists()
                } else {
                    children(root)?.any(|path| {
                        path.file_name()
                            .is_some_and(|name| name.to_string_lossy().starts_with("ccusage"))
                    }) || find_on_path("ccusage").is_some()
                };
                return Ok(detection);
            }
            Kind::Tokscale | Kind::Codexbar => {
                detection.detected = root.exists();
                return Ok(detection);
            }
            Kind::CcSwitch => vec![(Part::CcSwitch, at(root, root_file, "cc-switch.db"))],
            Kind::Magpie => vec![(Part::Magpie, at(root, root_file, "usage.jsonl"))],
            Kind::Tracker => {
                let global = at(root, root_file, "queue.jsonl");
                let path = if root_file || global.is_file() {
                    global
                } else {
                    root.join("project.queue.jsonl")
                };
                vec![(Part::Tracker, path)]
            }
            Kind::Monitor => {
                detection.detected = root
                    .parent()
                    .and_then(Path::parent)
                    .is_some_and(Path::is_dir);
                vec![(Part::Monitor, at(root, root_file, "usage.json"))]
            }
            Kind::TokenMonitor => {
                let sqlite = at(root, root_file, "session-usage-archive.sqlite");
                let sessions = if sqlite.is_file()
                    && (!root_file || root.extension().is_some_and(|ext| ext == "sqlite"))
                {
                    (Part::SessionsSql, sqlite)
                } else {
                    (
                        Part::SessionsJson,
                        at(root, root_file, "session-usage-archive.json"),
                    )
                };
                if root_file {
                    if root
                        .file_name()
                        .is_some_and(|n| n == "daily-history-archive.json")
                    {
                        vec![(Part::Daily, root.clone())]
                    } else {
                        vec![sessions]
                    }
                } else {
                    vec![
                        sessions,
                        (Part::Daily, root.join("daily-history-archive.json")),
                    ]
                }
            }
            Kind::Codeburn => {
                let files = if root_file {
                    vec![root.clone()]
                } else {
                    children(root)?.collect()
                };
                files
                    .into_iter()
                    .filter_map(|p| {
                        let version = p
                            .file_name()?
                            .to_str()?
                            .strip_prefix("daily-cache.v")?
                            .strip_suffix(".json")?
                            .parse()
                            .ok()?;
                        Some((Part::Codeburn(version), p))
                    })
                    .max_by_key(|(part, _)| match part {
                        Part::Codeburn(v) => *v,
                        _ => 0,
                    })
                    .into_iter()
                    .collect()
            }
        };
        let mut stamps = Vec::new();
        for (part, path) in files {
            if let Some(file) = file_stamp(&path)? {
                let wal = if part.sqlite() {
                    let mut wal = path.as_os_str().to_owned();
                    wal.push("-wal");
                    file_stamp(Path::new(&wal))?
                } else {
                    None
                };
                stamps.push(FileStamp {
                    part: part.key().into(),
                    format: part.format(),
                    file,
                    wal,
                });
                detection.files.push((part, path));
            }
        }
        if !detection.files.is_empty() {
            detection.detected = true;
            detection.stamp = Some(Stamp { parts: stamps });
        }
        Ok(detection)
    }

    fn schema_ok(&self, found: &Detection) -> Result<bool, Error> {
        for (part, path) in &found.files {
            let ok = match part {
                Part::CcSwitch => cc_switch::schema_ok(path)?,
                Part::SessionsSql => token_monitor::schema_ok(path)?,
                // JSON schemas are validated during decoding, before publishing a page.
                Part::Codeburn(version) => *version == 1,
                _ => true,
            };
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn read_since(&self, found: &Detection, cursor: &Cursor) -> Result<Pages, Error> {
        let source = self.source;
        let position = cursor.position.clone();
        let mut files = found.files.clone();
        if source.kind == Kind::TokenMonitor {
            if let (Some(current), Some(previous)) = (&found.stamp, &cursor.stamp) {
                files.retain(|(part, _)| {
                    current
                        .parts
                        .iter()
                        .filter(|stamp| stamp.part == part.key())
                        .any(|stamp| !previous.parts.contains(stamp))
                });
            }
        }
        if files.is_empty() {
            return Ok(Box::new(std::iter::once(Ok(Page {
                part: Part::Daily.key(),
                rows: Vec::new(),
                position: None,
                skipped: 0,
                reset: false,
                complete: true,
            }))));
        }
        let mut files = files.into_iter().peekable();
        let mut active: Option<Pages> = None;
        Ok(Box::new(std::iter::from_fn(move || loop {
            if let Some(pages) = active.as_mut() {
                if let Some(page) = pages.next() {
                    return Some(page.map(|mut page| {
                        page.complete &= files.peek().is_none();
                        page
                    }));
                }
            }
            let (part, path) = files.next()?;
            let opened = match part {
                Part::CcSwitch => cc_switch::pages(source, &path, position.as_ref()),
                Part::Magpie => jsonl(part, &path, position.as_ref(), move |v| {
                    magpie::row(source, v)
                }),
                Part::Tracker => jsonl(part, &path, position.as_ref(), move |v| {
                    tokentracker::row(source, v)
                }),
                Part::Monitor => monitor::pages(&path),
                Part::Codeburn(version) => codeburn::pages(source, &path, version),
                Part::SessionsSql => token_monitor::sql_pages(source, &path),
                Part::SessionsJson => token_monitor::json_pages(source, &path),
                Part::Daily => token_monitor::daily_pages(source, &path),
            };
            match opened {
                Ok(pages) => active = Some(pages),
                Err(error) => {
                    active = None;
                    return Some(Err(error));
                }
            }
        })))
    }
}

fn at(root: &Path, is_file: bool, name: &str) -> PathBuf {
    if is_file || root.file_name().is_some_and(|n| n == name) {
        root.to_owned()
    } else {
        root.join(name)
    }
}

fn children(root: &Path) -> io::Result<Box<dyn Iterator<Item = PathBuf>>> {
    match fs::read_dir(root) {
        Ok(entries) => Ok(Box::new(
            entries.filter_map(|entry| entry.ok().map(|entry| entry.path())),
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Box::new(std::iter::empty())),
        Err(err) => Err(err),
    }
}

fn file_stamp(path: &Path) -> io::Result<Option<(SystemTime, u64)>> {
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some((meta.modified()?, meta.len()))),
        Ok(_) => Ok(None),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

#[derive(Serialize, Deserialize, Default)]
struct BytePosition {
    offset: u64,
    fingerprint: u64,
}

fn fingerprint(file: &mut File, offset: u64) -> io::Result<u64> {
    let len = offset.min(4096);
    let mut bytes = vec![0; len as usize];
    file.seek(SeekFrom::Start(offset - len))?;
    file.read_exact(&mut bytes)?;
    Ok(crate::common::fnv1a64(&bytes))
}

fn jsonl(
    part: Part,
    path: &Path,
    cursor: Option<&Value>,
    decode: impl Fn(&Value) -> Result<Option<Row>, Error> + 'static,
) -> Result<Pages, Error> {
    let mut file = File::open(path)?;
    let end = file.metadata()?.len();
    let mut position: BytePosition = cursor
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let reset = position.offset > 0
        && (position.offset > end
            || fingerprint(&mut file, position.offset)? != position.fingerprint);
    if reset {
        position = BytePosition::default();
    }
    file.seek(SeekFrom::Start(position.offset))?;
    let mut reader = BufReader::new(file);
    let mut first = true;
    let mut done = false;
    Ok(Box::new(std::iter::from_fn(move || {
        if done {
            return None;
        }
        let mut page = Page {
            part: part.key(),
            rows: Vec::new(),
            position: None,
            skipped: 0,
            reset: first && reset,
            complete: false,
        };
        first = false;
        let mut line = Vec::new();
        for _ in 0..PAGE_SIZE {
            line.clear();
            if position.offset >= end {
                break;
            }
            let limit = end - position.offset;
            let count = match reader.by_ref().take(limit).read_until(b'\n', &mut line) {
                Ok(count) => count,
                Err(error) => {
                    done = true;
                    return Some(Err(error.into()));
                }
            };
            if count == 0 || !line.ends_with(b"\n") {
                // Consume a complete final JSON object too. Leave a partial write for the next stamp.
                let complete = count != 0 && serde_json::from_slice::<Value>(&line).is_ok();
                if !complete {
                    done = true;
                    break;
                }
            }
            position.offset += count as u64;
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match serde_json::from_slice(&line).ok().as_ref().map(&decode) {
                Some(Ok(Some(row))) => page.rows.push(row),
                Some(Ok(None)) => page.skipped += 1,
                _ => {
                    done = true;
                    return Some(Err(Error::Unsupported));
                }
            }
        }
        match fingerprint(reader.get_mut(), position.offset).and_then(|hash| {
            reader.seek(SeekFrom::Start(position.offset))?;
            Ok(hash)
        }) {
            Ok(hash) => position.fingerprint = hash,
            Err(error) => {
                done = true;
                return Some(Err(error.into()));
            }
        }
        done |= position.offset >= end;
        page.complete = done;
        page.position = serde_json::to_value(&position).ok();
        Some(Ok(page))
    })))
}

fn snapshot(part: Part, rows: Vec<Row>, skipped: u64) -> Pages {
    let mut rows = rows.into_iter().peekable();
    let mut first = true;
    Box::new(std::iter::from_fn(move || {
        if !first && rows.peek().is_none() {
            return None;
        }
        let batch = rows.by_ref().take(PAGE_SIZE).collect();
        let reset = std::mem::replace(&mut first, false);
        Some(Ok(Page {
            part: part.key(),
            rows: batch,
            position: None,
            skipped: if reset { skipped } else { 0 },
            reset,
            complete: rows.peek().is_none(),
        }))
    }))
}

fn json(path: &Path) -> Result<Value, Error> {
    serde_json::from_reader(BufReader::new(File::open(path)?)).map_err(|err| {
        if err.is_io() {
            Error::Read
        } else {
            Error::Unsupported
        }
    })
}

fn field<'a>(value: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names
        .iter()
        .find_map(|name| value.get(name).filter(|v| !v.is_null()))
}

fn string<'a>(value: &'a Value, names: &[&str]) -> Option<&'a str> {
    field(value, names)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn number(value: &Value, names: &[&str]) -> u64 {
    field(value, names)
        .and_then(Value::as_u64)
        .unwrap_or_default()
        .min(i64::MAX as u64 / 16)
}

fn time(value: &Value, names: &[&str]) -> Option<i64> {
    let value = field(value, names)?;
    let millis = value.as_i64().or_else(|| {
        Some(
            chrono::DateTime::parse_from_rfc3339(value.as_str()?)
                .ok()?
                .timestamp_millis(),
        )
    })?;
    let date = chrono::DateTime::from_timestamp_millis(millis)?;
    use chrono::Datelike;
    (1..9999).contains(&date.year()).then_some(millis)
}

fn bucket_start(ms: i64, width: i64) -> i64 {
    ms.div_euclid(width) * width
}

fn local_day(date: &str) -> Option<(i64, i64)> {
    use chrono::{Local, NaiveDate, TimeZone};
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    let start = |day: NaiveDate| {
        (0..24).find_map(|hour| {
            Some(
                Local
                    .from_local_datetime(&day.and_hms_opt(hour, 0, 0)?)
                    .earliest()?
                    .timestamp_millis(),
            )
        })
    };
    Some((start(day)?, start(day.succ_opt()?)?))
}

fn event(
    id: String,
    harness: Harness,
    session_id: String,
    model: &str,
    ts_ms: i64,
    tokens: TokenCounts,
) -> UsageEvent {
    UsageEvent {
        id,
        harness,
        session_id,
        model: model.to_owned(),
        ts_ms,
        tokens,
        cost_usd: None,
        cwd: None,
        project_id: None,
        git_branch: None,
        latency_ms: None,
        ttft_ms: None,
        timing_estimated: true,
        tool_calls: 0,
        tool_names: Vec::new(),
        is_error: false,
        capture: Default::default(),
        is_subagent: false,
    }
}

fn bucket(
    source: Source,
    harness: Harness,
    model: Option<&str>,
    range: (i64, i64),
    native_id: &str,
    tokens: TokenCounts,
    replace: bool,
) -> Row {
    let (start, end_ms) = range;
    let model_key = model.unwrap_or("");
    let id = format!(
        "{}:{}:bucket:{start}:{end_ms}:{}:{model_key}:{native_id}",
        source.id,
        harness.as_str(),
        model_key.len()
    );
    Row {
        event: event(id, harness, String::new(), model_key, start, tokens),
        unit: Unit::Bucket {
            end_ms,
            unmodelled: model.is_none(),
            replace,
        },
        message_id: None,
    }
}

fn open_read_only(path: &Path) -> Result<rusqlite::Connection, Error> {
    let absolute = std::path::absolute(path)?;
    let mut uri = url::Url::from_file_path(absolute).map_err(|_| Error::Read)?;
    uri.set_query(Some("mode=ro"));
    let connection = rusqlite::Connection::open_with_flags(
        uri.as_str(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )?;
    connection.busy_timeout(std::time::Duration::from_millis(250))?;
    Ok(connection)
}

fn has_columns(conn: &rusqlite::Connection, table: &str, names: &[&str]) -> Result<bool, Error> {
    let mut statement = conn.prepare("SELECT name FROM pragma_table_info(?1)")?;
    let names_found = statement
        .query_map([table], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(names
        .iter()
        .all(|name| names_found.iter().any(|found| found == name)))
}
fn check_version(value: &Value) -> Result<(), Error> {
    if value
        .get("version")
        .is_some_and(|version| version.as_u64() != Some(1))
    {
        Err(Error::Unsupported)
    } else {
        Ok(())
    }
}

fn list<'a>(value: &'a Value, key: &str) -> Result<&'a [Value], Error> {
    value
        .as_array()
        .or_else(|| value.get(key).and_then(Value::as_array))
        .map(Vec::as_slice)
        .ok_or(Error::Unsupported)
}

fn require_tokens(value: &Value, names: &[&str]) -> Result<(), Error> {
    if names
        .iter()
        .all(|name| value.get(name).and_then(Value::as_u64).is_some())
    {
        Ok(())
    } else {
        Err(Error::Unsupported)
    }
}

fn check_usage(value: &Value) -> Result<(), Error> {
    if field(value, INPUT).and_then(Value::as_u64).is_some()
        && field(value, OUTPUT).and_then(Value::as_u64).is_some()
    {
        Ok(())
    } else {
        Err(Error::Unsupported)
    }
}

const INPUT: &[&str] = &["input_tokens", "inputTokens", "input"];
const OUTPUT: &[&str] = &["output_tokens", "outputTokens", "output"];

fn usage(value: &Value) -> TokenCounts {
    TokenCounts {
        input: number(value, INPUT),
        output: number(value, OUTPUT),
        cache_read: number(
            value,
            &[
                "cached_input_tokens",
                "cache_read_input_tokens",
                "cacheReadTokens",
                "cacheReadInputTokens",
                "cacheRead",
                "cachedInputTokens",
            ],
        ),
        cache_write: number(
            value,
            &[
                "cache_creation_input_tokens",
                "cacheWriteTokens",
                "cacheCreationInputTokens",
                "cacheWrite",
            ],
        ),
        cache_write_1h: number(
            value,
            &[
                "cache_creation_input_tokens_1h",
                "cacheWrite1h",
                "cacheWrite1hTokens",
            ],
        ),
        reasoning: number(
            value,
            &[
                "reasoning_output_tokens",
                "reasoning_tokens",
                "reasoningTokens",
                "reasoning",
            ],
        ),
    }
}

fn message_row(source: Source, model: &str, ts: i64, message: &str, tokens: TokenCounts) -> Row {
    Row {
        event: event(
            format!("{}:message:{message}", source.id),
            Harness::Claude,
            format!("history:message:{message}"),
            model,
            ts,
            tokens,
        ),
        unit: Unit::Message,
        message_id: Some(message.to_owned()),
    }
}
