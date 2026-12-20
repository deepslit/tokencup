//! Local, opt-in receipts from remote runners. No prompts or responses on disk.
use crate::common::{cursor_key, read_new_lines};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tokencup_model::{
    Harness, ModelResult, SessionMeta, SyncStats, TokenCounts, UsageEvent, UsageSink, UsageSource,
};

pub const DIRECTORY: &str = "remote-usage";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub session: String,
    pub request: String,
    pub model: String,
    pub at_ms: i64,
    pub tokens: TokenCounts,
    pub caller: Option<String>,
    pub failed: bool,
}

pub fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b))
}

impl Receipt {
    fn valid(&self) -> bool {
        let t = self.tokens;
        [
            t.input,
            t.output,
            t.cache_read,
            t.cache_write,
            t.cache_write_1h,
        ]
        .iter()
        .all(|n| *n <= i64::MAX as u64 / 5)
            && t.total() > 0
            && t.reasoning <= t.output
            && (1..253402300800000).contains(&self.at_ms)
            && identifier(&self.session)
            && identifier(&self.request)
            && self.caller.as_deref().is_none_or(identifier)
            && !self.model.is_empty()
            && self.model.len() <= 160
            && self.model.split('/').all(identifier)
    }
}

#[derive(Clone)]
pub struct RemoteSource {
    harness: Harness,
    path: PathBuf,
}

impl RemoteSource {
    pub fn new(db: &Path, harness: Harness) -> Self {
        Self {
            harness,
            path: db
                .with_file_name(DIRECTORY)
                .join(format!("{}.jsonl", harness.as_str())),
        }
    }

    pub fn present(&self) -> bool {
        self.path.is_file()
    }

    pub fn append(&self, receipt: &Receipt) -> io::Result<()> {
        if !receipt.valid() || self.harness == Harness::Unknown {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let dir = self.path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(dir)?;
        let mut line = serde_json::to_vec(receipt)?;
        line.push(b'\n');
        let mut file = fs::OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&self.path)?;
        file.lock()?;
        // Separate a tail interrupted by a crashed writer from the next good record.
        if file.metadata()?.len() > 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut tail = [0];
            file.read_exact(&mut tail)?;
            if tail[0] != b'\n' {
                file.write_all(b"\n")?;
            }
        }
        file.write_all(&line)
    }

    fn ingest(&self, sink: &mut dyn UsageSink, stats: &mut SyncStats) -> ModelResult<()> {
        let harness = self.harness;
        let cursor = sink.get_cursor(&cursor_key(harness, &self.path))?;
        let lines = read_new_lines(harness, &self.path, cursor.as_ref())
            .map_err(|_| tokencup_model::ModelError::Io("remote receipt read".into()))?;
        stats.files_scanned += 1;
        if lines.unchanged {
            return Ok(());
        }
        stats.files_changed += 1;
        let mut events = Vec::new();
        for line in &lines.lines {
            let Some(r) = serde_json::from_str::<Receipt>(line)
                .ok()
                .filter(Receipt::valid)
            else {
                if stats.errors.is_empty() {
                    stats.errors.push("Invalid remote receipt".into());
                }
                continue;
            };
            let session_id = format!("remote:{}", r.session);
            let mut title = format!("Remote · {} · {}", harness.display_name(), r.session);
            if let Some(parent) = r.caller {
                title.push_str(&format!(" · via {parent}"));
            }
            sink.upsert_session(SessionMeta {
                harness,
                session_id: session_id.clone(),
                cwd: None,
                project_id: None,
                git_branch: None,
                title: Some(crate::common::truncate_title(&title, 120)),
                started_ms: r.at_ms,
                last_active_ms: r.at_ms,
                source_path: None,
            })?;
            stats.sessions_upserted += 1;
            events.push(UsageEvent {
                id: format!("remote/{}/{}/{}", harness.as_str(), r.session, r.request),
                session_id,
                harness,
                model: r.model,
                ts_ms: r.at_ms,
                tokens: r.tokens,
                cwd: None,
                project_id: None,
                git_branch: None,
                cost_usd: None,
                latency_ms: None,
                ttft_ms: None,
                timing_estimated: false,
                tool_calls: 0,
                tool_names: vec![],
                is_error: r.failed,
                capture: Default::default(),
                is_subagent: false,
            });
        }
        if !events.is_empty() {
            stats.events_inserted = sink.insert_events(events)?;
        }
        sink.set_cursor(lines.into_cursor())
    }
}

impl UsageSource for RemoteSource {
    fn harness(&self) -> Harness {
        self.harness
    }
    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.path.clone()]
    }
    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        if self.ingest(sink, &mut stats).is_err() {
            stats.errors.push("Could not ingest remote usage".into());
        }
        stats
    }
}
