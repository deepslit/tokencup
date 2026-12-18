//! Usage from Antigravity's desktop and CLI conversations.
//!
//! IDs are `antigravity:<conversation id>:<step index>`. Flat exports,
//! chunked exports and native-only recovery all use the same native step
//! index, so rewrites and newly exported steps update the existing event.

// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use crate::common::{database, READ_INTERVAL};
mod discovery;
mod native;
mod transcript;

use std::cell::OnceCell;
use std::collections::{btree_map::Entry, BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokencup_model::{Harness, SessionMeta, SyncStats, UsageEvent, UsageSink, UsageSource};
use walkdir::WalkDir;

use crate::common::{cursor_key, dir_from_env_or_home, normalize_project_path, truncate_title};
use crate::live::{Marker, Timeline};
pub use database::AntigravityInterrupt;
pub use discovery::{watch_path, with_watch_paths};
use native::{Generation, NativeStep, Summary};
use transcript::Step;

const HARNESS: Harness = Harness::Antigravity;

/// Google's Antigravity homes under the Gemini directory: CLI, desktop app,
/// standalone IDE and standalone ACP runs. A conversation id found in more than one
/// is read from the first.
const LAYOUTS: [&str; 4] = [
    "antigravity-cli",
    "antigravity",
    "antigravity-ide",
    "antigravity-acp",
];

/// Remove private snapshots left by an interrupted desktop worker.
pub fn cleanup_snapshots(directory: &Path) {
    database::cleanup_snapshots(directory);
}

/// Look up retained native timing without opening the native database again.
pub fn capture_context_key(key: &str) -> String {
    format!("{key}#capture-context")
}

pub struct AntigravitySource {
    roots: Vec<PathBuf>,
    runtime: Mutex<Runtime>,
    interrupt: AntigravityInterrupt,
}

impl AntigravitySource {
    /// Accepts one Antigravity home or the Gemini directory containing the homes.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let layouts: Vec<_> = LAYOUTS.iter().map(|layout| root.join(layout)).collect();
        let roots = if layouts.iter().any(|path| path.is_dir()) {
            layouts
        } else {
            vec![root]
        };
        Self::with_roots(roots)
    }

    fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            runtime: Mutex::default(),
            interrupt: AntigravityInterrupt::default(),
        }
    }

    /// Capture this before moving the source to a sync worker.
    pub fn read_interrupt(&self) -> AntigravityInterrupt {
        self.interrupt.clone()
    }

    pub fn detect() -> Option<Self> {
        // Always keep every default watch root, including ones created after startup.
        let roots = dir_from_env_or_home("TOKENCUP_AGY_HOME", ".gemini")?;
        if std::env::var_os("TOKENCUP_AGY_HOME").is_some_and(|value| !value.is_empty()) {
            return Some(Self::new(roots));
        }
        Some(Self::with_roots(
            LAYOUTS.iter().map(|layout| roots.join(layout)).collect(),
        ))
    }

    /// Exported transcript files, grouped and ordered by conversation.
    pub fn transcripts(&self) -> BTreeMap<String, Vec<PathBuf>> {
        let mut stats = SyncStats::default();
        let mut transcripts = BTreeMap::new();
        for path in &self.roots {
            let brain = path.join("brain");
            if !brain
                .canonicalize()
                .ok()
                .zip(path.canonicalize().ok())
                .is_some_and(|(brain, root)| brain == root.join("brain"))
            {
                continue;
            }
            for (id, conversation) in Root::new(path).conversations(&mut stats) {
                if !conversation.logs.is_empty() {
                    transcripts.entry(id).or_insert(conversation.logs);
                }
            }
        }
        transcripts
    }
}

/// Visit the latest exported revision of each step, in native step order.
pub fn visit_transcript(
    paths: &[PathBuf],
    mut visit: impl FnMut(Option<i64>, &str, Option<&str>),
) -> std::io::Result<()> {
    visit_transcript_until(paths, || false, &mut visit)
}

/// Yield to the Wrapped window's pause and cancellation gate between batches.
pub fn visit_transcript_until(
    paths: &[PathBuf],
    mut stop: impl FnMut() -> bool,
    mut visit: impl FnMut(Option<i64>, &str, Option<&str>),
) -> std::io::Result<()> {
    for step in transcript::read_steps(paths, &mut stop)?.values() {
        if stop() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let prompt = step
            .content
            .as_ref()
            .and_then(serde_json::Value::as_str)
            .and_then(transcript::user_request);
        visit(step.timestamp_ms(), &step.kind, prompt);
    }
    Ok(())
}

impl UsageSource for AntigravitySource {
    fn harness(&self) -> Harness {
        HARNESS
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        self.roots.clone()
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        let Ok(mut runtime) = self.runtime.try_lock() else {
            return stats;
        };
        runtime.prune_attempts();
        let roots: Vec<_> = self.roots.iter().map(|root| Root::new(root)).collect();
        if let Some(paths) = discovery::take_watch_paths()
            .filter(|_| !crate::common::capture_only() && !crate::common::usage_only())
        {
            self.sync_indexed(&roots, paths, sink, &mut stats, &mut runtime);
            return stats;
        }
        let mut sessions: BTreeMap<String, (usize, Conversation)> = BTreeMap::new();
        for (index, root) in roots.iter().enumerate() {
            for (id, conversation) in root.conversations(&mut stats) {
                match sessions.entry(id) {
                    Entry::Vacant(entry) => {
                        entry.insert((index, conversation));
                    }
                    Entry::Occupied(mut entry)
                        if entry.get().1.logs.is_empty() && !conversation.logs.is_empty() =>
                    {
                        entry.insert((index, conversation));
                    }
                    Entry::Occupied(_) => {}
                }
            }
        }
        if runtime.replay_transcript.as_ref().is_some_and(|(path, _)| {
            !sessions
                .values()
                .any(|(_, conversation)| conversation.logs.first() == Some(path))
        }) {
            runtime.replay_transcript = None;
        }
        for (id, (index, conversation)) in sessions {
            if crate::common::cancelled() {
                break;
            }
            if crate::common::capture_only() && conversation.logs.is_empty() {
                continue;
            }
            stats.files_scanned += 1;
            let result = if crate::common::capture_only() {
                replay_capture(&id, &conversation, sink, &mut stats, &mut runtime)
            } else {
                sync_conversation(
                    &roots[index],
                    &id,
                    &conversation,
                    sink,
                    &mut stats,
                    &mut runtime,
                    &self.interrupt,
                )
            };
            if let Err(error) = result {
                stats.errors.push(error);
            }
        }
        stats
    }
}

#[derive(Default, Deserialize, Serialize)]
struct CaptureCheckpoint {
    logs: Vec<FileStamp>,
}

fn replay_capture(
    session: &str,
    conversation: &Conversation,
    sink: &mut dyn UsageSink,
    stats: &mut SyncStats,
    runtime: &mut Runtime,
) -> Result<(), String> {
    let Some(path) = conversation.logs.first() else {
        return Ok(());
    };
    let key = cursor_key(HARNESS, conversation.db.as_deref().unwrap_or(path));
    let mut cursor = sink
        .get_cursor(&key)
        .map_err(|_| "Could not read Antigravity capture checkpoint")?
        .unwrap_or_default();
    let logs = conversation
        .logs
        .iter()
        .map(|path| FileStamp::new(path))
        .collect::<Option<Vec<_>>>()
        .ok_or("Could not inspect Antigravity capture input")?;
    let previous = cursor
        .parser_state
        .as_deref()
        .and_then(|state| serde_json::from_str::<CaptureCheckpoint>(state).ok());
    if previous.is_some_and(|state| state.logs == logs) {
        return Ok(());
    }
    if runtime
        .replay_transcript
        .as_ref()
        .is_some_and(|(current, _)| current != path)
    {
        crate::common::defer_read_pass(Duration::from_millis(500));
        return Ok(());
    }
    let (_, transcript) = runtime
        .replay_transcript
        .get_or_insert_with(|| (path.clone(), transcript::Transcript::default()));
    match transcript.update(&conversation.logs) {
        Ok(true) => {}
        Ok(false) => {
            crate::common::defer_read_pass(Duration::from_millis(500));
            return Ok(());
        }
        Err(_) => {
            runtime.replay_transcript = None;
            return Err("Could not read Antigravity capture input".into());
        }
    }
    let native = sink
        .get_cursor(&capture_context_key(&key))
        .map_err(|_| "Could not read Antigravity capture context")?
        .and_then(|cursor| serde_json::from_str::<State>(cursor.parser_state.as_deref()?).ok())
        .and_then(|state| state.native);
    let mut batch = capture_transcript(&transcript.steps(), native.as_ref());
    if !conversation
        .logs
        .iter()
        .zip(&logs)
        .all(|(path, stamp)| FileStamp::new(path).as_ref() == Some(stamp))
    {
        crate::common::defer_read_pass(Duration::from_millis(500));
        return Ok(());
    }
    batch.reset = true;
    runtime.replay_transcript = None;
    cursor.key = key;
    cursor.parser_state = Some(
        serde_json::to_string(&CaptureCheckpoint { logs })
            .map_err(|_| "Could not encode Antigravity capture checkpoint")?,
    );
    stats.files_changed += 1;
    sink.commit_capture(cursor, HARNESS, session, "", batch)
        .map_err(|_| "Could not save Antigravity capture".into())
}

impl AntigravitySource {
    fn sync_indexed(
        &self,
        roots: &[Root<'_>],
        paths: BTreeSet<PathBuf>,
        sink: &mut dyn UsageSink,
        stats: &mut SyncStats,
        runtime: &mut Runtime,
    ) {
        let mut index = std::mem::take(&mut runtime.index);
        let replay = crate::common::is_parser_replay();
        let deadline = discovery::Index::pass_deadline();
        if !replay {
            let now = Instant::now();
            let due = index.next_reconciliation(now);
            runtime.live.database_reads.set_next_reconciliation(due);
            runtime.replay.database_reads.set_next_reconciliation(due);
            index.observe(roots, paths, runtime, &self.interrupt, stats);
            index.discover(roots, now);
        }
        let mut ready = index.take(replay);
        while Instant::now() < deadline && !crate::common::cancelled() {
            let Some(id) = ready.pop_front() else { break };
            let Some((root, conversation)) = index.conversation(roots, &id) else {
                if !replay {
                    index.acknowledge(roots.len(), &id);
                }
                continue;
            };
            stats.files_scanned += 1;
            let (result, due, _) = crate::common::antigravity_retry(|| {
                sync_conversation(
                    &roots[root],
                    &id,
                    &conversation,
                    sink,
                    stats,
                    runtime,
                    &self.interrupt,
                )
            });
            let due = match result {
                Ok(()) => due,
                Err(error) => {
                    stats.errors.push(error);
                    if replay && index.replay_failed(&id) {
                        if let Some(path) = conversation.logs.first() {
                            runtime.replay.transcripts.remove(path);
                        }
                        None
                    } else {
                        Some(due.unwrap_or_else(|| Instant::now() + READ_INTERVAL))
                    }
                }
            };
            if let Some(due) = due {
                index.retry(replay, id, due);
            } else if !replay {
                index.acknowledge(roots.len(), &id);
            }
        }
        index.finish(replay, ready);
        runtime.index = index;
    }
}

type Summaries = Arc<BTreeMap<String, Summary>>;

#[derive(Default)]
struct Runtime {
    index: discovery::Index,
    /// Read state of new usage. A parser replay keeps its own, so its cooldowns, slow
    /// reads and partly read transcripts never hold back a live conversation.
    live: Lane,
    replay: Lane,
    next_prune: Option<Instant>,
    summaries: HashMap<PathBuf, (DatabaseStamp, Summaries)>,
    replay_transcript: Option<(PathBuf, transcript::Transcript)>,
}

#[derive(Default)]
struct Lane {
    database_reads: database::AntigravityReads,
    attempts: HashMap<PathBuf, Attempt>,
    transcripts: HashMap<PathBuf, (Instant, transcript::Transcript)>,
}

impl Lane {
    /// Decoded transcripts kept for appends. A replay visits each conversation once, so it
    /// keeps only the few it is still reading.
    fn transcript_limit() -> usize {
        if crate::common::is_parser_replay() {
            4
        } else {
            16
        }
    }
}

struct Attempt {
    due: Instant,
    failures: u32,
}

impl Runtime {
    fn lane(&self) -> &Lane {
        if crate::common::is_parser_replay() {
            &self.replay
        } else {
            &self.live
        }
    }

    fn lane_mut(&mut self) -> &mut Lane {
        if crate::common::is_parser_replay() {
            &mut self.replay
        } else {
            &mut self.live
        }
    }

    fn prune_attempts(&mut self) {
        let now = Instant::now();
        let interval = Duration::from_secs(30 * 60);
        if self.next_prune.is_none_or(|due| now >= due) {
            for lane in [&mut self.live, &mut self.replay] {
                lane.attempts.retain(|_, attempt| {
                    attempt.due > now || (attempt.failures != 0 && attempt.due + interval > now)
                });
            }
            self.next_prune = Some(now + interval);
        }
    }

    fn cooling_down(&self, path: &Path) -> bool {
        self.lane().attempts.get(path).is_some_and(|attempt| {
            if attempt.due > Instant::now() {
                crate::common::retry_at(attempt.due);
                true
            } else {
                false
            }
        })
    }

    /// When a database that failed or is cooling down may be read again.
    fn retry_due(&self, path: &Path) -> Option<Instant> {
        self.lane().attempts.get(path).map(|attempt| attempt.due)
    }

    fn record_read(&mut self, path: &Path, failed: bool, cooldown: bool, retry: Option<Instant>) {
        let attempts = &mut self.lane_mut().attempts;
        if !failed && !cooldown {
            attempts.remove(path);
            return;
        }
        let failures = if failed {
            attempts
                .get(path)
                .map_or(1, |last| (last.failures + 1).min(7))
        } else {
            0
        };
        let delay = READ_INTERVAL * (1 << failures.saturating_sub(1));
        let due = (Instant::now() + delay).max(retry.unwrap_or_else(Instant::now));
        attempts.insert(path.to_owned(), Attempt { due, failures });
        if failed {
            crate::common::retry_at(due);
        }
    }
}

#[derive(Default)]
struct Conversation {
    logs: Vec<PathBuf>,
    db: Option<PathBuf>,
    dirty: bool,
}

struct Root<'a> {
    path: &'a Path,
    summary: PathBuf,
    summary_stamp: DatabaseStamp,
    summaries: OnceCell<Option<Summaries>>,
}

impl<'a> Root<'a> {
    fn new(path: &'a Path) -> Self {
        let summary = path.join("conversation_summaries.db");
        let summary_stamp = DatabaseStamp::new(Some(&summary));
        Self {
            path,
            summary,
            summary_stamp,
            summaries: OnceCell::new(),
        }
    }

    fn conversations(&self, stats: &mut SyncStats) -> BTreeMap<String, Conversation> {
        let mut sessions = BTreeMap::<String, Conversation>::new();
        let brain = self.path.join("brain");
        let mut dirs = WalkDir::new(&brain)
            .min_depth(1)
            .sort_by_file_name()
            .into_iter();
        while let Some(entry) = dirs.next() {
            if crate::common::cancelled() {
                break;
            }
            let dir = match entry {
                Ok(entry) if entry.file_type().is_dir() => entry,
                Err(error) if error.depth() != 0 || brain.is_dir() => {
                    stats
                        .errors
                        .push("Could not enumerate Antigravity brain directory".into());
                    continue;
                }
                _ => continue,
            };
            if dir.depth() == 1 {
                let logs = transcript_paths(&dir.path().join(".system_generated/logs"), &brain);
                if !logs.is_empty() {
                    if let Some(id) = dir.file_name().to_str() {
                        sessions.entry(id.to_owned()).or_default().logs = logs;
                    }
                    dirs.skip_current_dir();
                    continue;
                }
            }
            if dir.file_name() != "logs" {
                continue;
            }
            dirs.skip_current_dir();
            let Some(session) = dir.path().parent().and_then(|parent| {
                if parent.file_name()? == ".system_generated" {
                    parent.parent()
                } else {
                    Some(parent)
                }
            }) else {
                continue;
            };
            let Some(id) = session.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let logs = transcript_paths(dir.path(), &brain);
            if !logs.is_empty() {
                let entry = sessions.entry(id.to_owned()).or_default();
                if entry.logs.is_empty() {
                    entry.logs = logs;
                }
            }
        }

        let conversations = self.path.join("conversations");
        if let Ok(entries) = fs::read_dir(&conversations) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|extension| extension == "db")
                    && contained_file(&path, self.path)
                {
                    if let Some(id) = path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .map(str::to_owned)
                    {
                        sessions.entry(id).or_default().db = Some(path);
                    }
                }
            }
        }
        sessions
    }

    fn summary(
        &self,
        id: &str,
        runtime: &mut Runtime,
        interrupt: &AntigravityInterrupt,
        stats: &mut SyncStats,
    ) -> Option<Summary> {
        self.summaries(runtime, interrupt, stats)
            .map(|summaries| summaries.get(id).cloned().unwrap_or_default())
    }

    fn summaries(
        &self,
        runtime: &mut Runtime,
        interrupt: &AntigravityInterrupt,
        stats: &mut SyncStats,
    ) -> Option<&Summaries> {
        let result = self.summaries.get_or_init(|| {
            if self.summary_stamp.db.is_none() || !contained_file(&self.summary, self.path) {
                runtime.summaries.remove(&self.summary);
                return Some(Arc::default());
            }
            if let Some((stamp, summaries)) = runtime.summaries.get(&self.summary) {
                if *stamp == self.summary_stamp {
                    return Some(summaries.clone());
                }
            }
            if runtime.cooling_down(&self.summary) {
                return None;
            }
            let (result, retry, _) = crate::common::antigravity_retry(|| {
                native::summaries(
                    &self.summary,
                    interrupt,
                    &mut runtime.lane_mut().database_reads,
                )
            });
            runtime.record_read(&self.summary, result.is_err(), true, retry);
            match result {
                Ok(summaries) => {
                    let summaries = Arc::new(summaries);
                    runtime.summaries.insert(
                        self.summary.clone(),
                        (self.summary_stamp.clone(), summaries.clone()),
                    );
                    Some(summaries)
                }
                Err(database::ReadError::Deferred | database::ReadError::Interrupted) => None,
                Err(error) => {
                    stats
                        .errors
                        .push(format!("Antigravity summary database: {error}"));
                    None
                }
            }
        });
        result.as_ref()
    }
}

fn contained_file(file: &Path, root: &Path) -> bool {
    file.is_file()
        && file
            .canonicalize()
            .ok()
            .zip(root.canonicalize().ok())
            .is_some_and(|(file, root)| file.starts_with(root))
}

fn transcript_paths(logs: &Path, brain: &Path) -> Vec<PathBuf> {
    for filename in ["transcript_full.jsonl", "transcript_full"] {
        let flat = logs.join(filename);
        if contained_file(&flat, brain) {
            return vec![flat];
        }
    }
    for directory in [
        logs.join("chunks/transcript_full"),
        logs.join("transcript_full"),
        logs.to_path_buf(),
    ] {
        let mut chunks: Vec<_> = fs::read_dir(directory)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "jsonl")
                    && path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .and_then(|stem| stem.parse::<u64>().ok())
                        .is_some()
                    && contained_file(path, brain)
            })
            .collect();
        if !chunks.is_empty() {
            chunks.sort_by_key(|path| {
                path.file_stem()
                    .and_then(|stem| stem.to_str())
                    .and_then(|stem| stem.parse::<u64>().ok())
            });
            return chunks;
        }
    }
    Vec::new()
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DatabaseStamp {
    db: Option<FileStamp>,
    wal: Option<FileStamp>,
}

impl DatabaseStamp {
    fn new(path: Option<&Path>) -> Self {
        Self {
            db: path.and_then(FileStamp::new),
            wal: path.and_then(|path| FileStamp::new(&database::sidecar(path, "-wal"))),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Serialize, Deserialize)]
struct FileStamp {
    len: u64,
    // Finer than the common line cursor to notice multiple rewrites in the same ms.
    modified: (u64, u32),
}

impl FileStamp {
    fn new(path: &Path) -> Option<Self> {
        let meta = path.metadata().ok()?;
        let time = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some(Self {
            len: meta.len(),
            modified: (time.as_secs(), time.subsec_nanos()),
        })
    }
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    turns: bool,
    logs: Vec<(PathBuf, FileStamp)>,
    native_db: DatabaseStamp,
    summary_db: DatabaseStamp,
    summary: Summary,
    #[serde(default)]
    native_source: Option<PathBuf>,
    #[serde(default)]
    native: Option<native::Cursor>,
    /// Planner steps a fork copied from its parent. Kept when the native database
    /// goes away, so their exported tokens are never counted again.
    #[serde(default)]
    foreign: BTreeSet<u64>,
    /// The first planner step published before the native database confirmed it
    /// belongs to this conversation. A later fork finding at or after it is retracted.
    #[serde(default)]
    unconfirmed: Option<u64>,
    /// The last publish held back steps the fork check had not reached yet.
    #[serde(default)]
    held: bool,
    /// Planner steps up to this index were checked for fork copies (step metadata only).
    #[serde(default)]
    forks_checked: Option<i64>,
    /// The fork check covered the steps exported when the database was first seen.
    /// Later steps are the conversation's own, and the full native read marks any copy.
    #[serde(default)]
    forks_ready: bool,
}

fn sync_conversation(
    root: &Root<'_>,
    session_id: &str,
    conversation: &Conversation,
    sink: &mut dyn UsageSink,
    stats: &mut SyncStats,
    runtime: &mut Runtime,
    interrupt: &AntigravityInterrupt,
) -> Result<(), String> {
    let source_path = conversation
        .logs
        .first()
        .or(conversation.db.as_ref())
        .ok_or("missing conversation files")?;
    // A native cursor follows the database when a transcript appears or changes layout.
    let mut key = cursor_key(HARNESS, conversation.db.as_deref().unwrap_or(source_path));
    let mut old = None;
    if conversation.db.is_none() {
        // The state stays under the database's key after the database goes away, so
        // steps found to be copied by a fork stay excluded.
        let gone = cursor_key(
            HARNESS,
            &root
                .path
                .join("conversations")
                .join(format!("{session_id}.db")),
        );
        old = sink
            .get_cursor(&gone)
            .map_err(|_| "Could not save Antigravity usage")?;
        if old.is_some() {
            key = gone;
        }
    }
    if old.is_none() {
        old = sink
            .get_cursor(&key)
            .map_err(|_| "Could not save Antigravity usage")?;
    }
    if old.is_none()
        && conversation
            .db
            .as_deref()
            .is_some_and(|db| db != source_path)
    {
        old = sink
            .get_cursor(&cursor_key(HARNESS, source_path))
            .map_err(|_| "Could not save Antigravity usage")?;
    }
    let previous: Option<State> = old
        .as_ref()
        .and_then(|cursor| cursor.parser_state.as_deref())
        .and_then(|state| serde_json::from_str(state).ok());
    let logs = conversation
        .logs
        .iter()
        .map(|path| {
            Ok((
                path.clone(),
                FileStamp::new(path).ok_or("could not stat transcript")?,
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let first = previous.is_none();
    let mut state = previous.unwrap_or_default();
    let native_db = DatabaseStamp::new(conversation.db.as_deref());
    let source_changed = state.native_source != conversation.db;
    let needs_native_read = conversation.db.is_some()
        && (source_changed
            || conversation.dirty
            || state.native_db != native_db
            || state.native.as_ref().is_none_or(|cursor| cursor.more));
    let logs_changed = state.logs != logs;
    let cached_summary_changed = runtime
        .summaries
        .get(&root.summary)
        .filter(|(stamp, _)| *stamp == root.summary_stamp)
        .is_some_and(|(_, summaries)| {
            summaries.get(session_id).map_or_else(
                || state.summary != Summary::default(),
                |summary| summary != &state.summary,
            )
        });
    let summary_stamp_changed = state.summary_db != root.summary_stamp;
    let replaying = crate::common::is_parser_replay();
    let summary = if !(summary_stamp_changed || cached_summary_changed) {
        None
    } else if replaying {
        // Titles don't affect a replay. An unavailable summary never requeues it, so a
        // summary database that changes all the time can't keep a replay going.
        crate::common::antigravity_retry(|| root.summary(session_id, runtime, interrupt, stats)).0
    } else {
        root.summary(session_id, runtime, interrupt, stats)
    };
    let replay = first
        || source_changed
        || logs_changed
        || summary
            .as_ref()
            .is_some_and(|summary| *summary != state.summary);
    if let Some(summary) = summary {
        state.summary = summary;
        state.summary_db = root.summary_stamp.clone();
    }
    let mut cursor = old.unwrap_or_default();
    cursor.key = key;
    if !replay && !needs_native_read && state.turns {
        if summary_stamp_changed && state.summary_db == root.summary_stamp {
            return save_conversation(sink, cursor, &state, session_id, Default::default());
        }
        return Ok(());
    }
    // A DB still inside its cooldown keeps the last committed native cursor. A later
    // pass sees the dirty stamp even if the writer has since gone quiet. The exported
    // transcript carries the tokens, so new usage doesn't wait for the native read.
    // A fork's transcript starts with the parent's steps, and only the native database
    // tells them apart. Before a conversation is first published, a light check of the
    // step metadata finds the copies; the full read then goes on at its own pace.
    // A replay reads the database fully before it publishes, so it needs no check.
    if source_changed {
        state.forks_checked = None;
        state.forks_ready = false;
    }
    let fork_gate = !replaying && conversation.db.is_some() && !conversation.logs.is_empty();
    let forks_pending = fork_gate && !state.forks_ready;
    let native_waits = replaying || conversation.logs.is_empty() || forks_pending;
    let mut scanned = BTreeSet::new();
    let mut native_deferred = false;
    if needs_native_read
        && conversation
            .db
            .as_ref()
            .is_some_and(|path| runtime.cooling_down(path))
    {
        if native_waits {
            return Ok(());
        }
        native_deferred = true;
    }
    // Revisions to a transcript can change the selected model of later steps.
    let steps = if let Some(path) = conversation.logs.first() {
        if runtime.cooling_down(path) {
            return Ok(());
        }
        // Keep recent decoded steps in memory so an append never rereads a long transcript.
        // Bound the cache independently of how many historic conversations are discovered.
        let limit = Lane::transcript_limit();
        let transcripts = &mut runtime.lane_mut().transcripts;
        if transcripts.len() >= limit && !transcripts.contains_key(path) {
            if let Some(oldest) = transcripts
                .iter()
                .filter(|(path, (_, transcript))| !transcript.needs_more || !path.is_file())
                .min_by_key(|(_, (last, _))| *last)
                .map(|(path, _)| path.clone())
            {
                transcripts.remove(&oldest);
            } else {
                crate::common::defer_read_pass(Duration::from_secs(1));
                return Ok(());
            }
        }
        let (last, transcript) = transcripts
            .entry(path.clone())
            .or_insert_with(|| (Instant::now(), transcript::Transcript::default()));
        *last = Instant::now();
        // A replay reads a long transcript to its end in one visit, within the file budget,
        // rather than one batch per pass while other conversations wait for the cache.
        let deadline = Instant::now() + crate::common::FILE_BUDGET;
        let (result, due, over_budget) = loop {
            let read = crate::common::antigravity_retry(|| transcript.update(&conversation.logs));
            let now = Instant::now();
            let more_now = matches!(read, (Ok(false), Some(due), false) if due <= now);
            if !(replaying && more_now && now < deadline && !crate::common::cancelled()) {
                break read;
            }
        };
        let steps = matches!(result, Ok(true)).then(|| transcript.steps());
        runtime.record_read(
            path,
            over_budget || (result.is_err() && due.is_none()),
            false,
            None,
        );
        if let (Err(error), None) = (result, due) {
            return Err(format!(
                "Could not read Antigravity transcript ({:?})",
                error.kind()
            ));
        }
        let Some(steps) = steps else {
            if !over_budget {
                if let Some(due) = due {
                    crate::common::retry_at(due);
                } else {
                    crate::common::defer_read_pass(Duration::from_secs(1));
                }
            }
            return Ok(());
        };
        steps
    } else {
        BTreeMap::new()
    };
    let mut changed = BTreeSet::new();
    if source_changed {
        state.native = None;
    }
    let mut native_skipped = false;
    if let Some(path) = conversation.db.as_ref().filter(|_| !native_deferred) {
        let exported: BTreeSet<i64> = steps
            .iter()
            .filter(|(_, step)| step.kind == "PLANNER_RESPONSE")
            .filter_map(|(&index, _)| i64::try_from(index).ok())
            .collect();
        let checked = state.forks_checked.unwrap_or(-1);
        let mut forks = forks_pending
            .then(|| native::ForkCheck::new(checked, exported.last().copied().unwrap_or(-1)));
        let native = state.native.get_or_insert_with(native::Cursor::default);
        let read = needs_native_read || native.has_new_exports(&exported) || forks.is_some();
        if read && runtime.cooling_down(path) {
            if native_waits {
                return Ok(());
            }
            native_deferred = true;
        } else if read {
            let (result, retry, _) = crate::common::antigravity_retry(|| {
                native::planner_steps(
                    path,
                    interrupt,
                    &mut runtime.lane_mut().database_reads,
                    session_id,
                    native,
                    exported,
                    forks.as_mut(),
                )
            });
            let forks_done = forks.as_ref().is_none_or(native::ForkCheck::done);
            // An unfinished fork check resumes in a second, not after the read cooldown.
            runtime.record_read(path, result.is_err(), forks_done, retry);
            let mut checked_now = false;
            if let Some(forks) = &forks {
                if forks.through > checked {
                    checked_now = true;
                    state.forks_checked = Some(forks.through);
                    scanned.clone_from(&forks.foreign);
                    // Steps the check confirmed can be published now.
                    changed.extend(
                        steps
                            .range(u64::try_from(checked + 1).unwrap_or(0)..)
                            .take_while(|(&index, _)| {
                                i64::try_from(index).is_ok_and(|index| index <= forks.through)
                            })
                            .filter(|(_, step)| step.kind == "PLANNER_RESPONSE")
                            .map(|(&index, _)| index),
                    );
                }
                // A transcript with no planner step yet is checked once it has one.
                state.forks_ready = forks.done() && forks.target >= 0;
                if !forks.done() && result.is_ok() {
                    crate::common::defer_read_pass(Duration::from_secs(1));
                }
            }
            match result {
                Ok(Some(read)) => {
                    changed.extend(read);
                    if native.more {
                        crate::common::defer_read_pass(READ_INTERVAL);
                    }
                }
                Ok(None) => native_skipped = true,
                Err(database::ReadError::Deferred | database::ReadError::Interrupted)
                    if checked_now && !crate::common::cancelled() =>
                {
                    // Keep what the fork check found. The full read starts over.
                    native_skipped = true;
                    state.native = committed_native(&cursor, source_changed);
                }
                Err(database::ReadError::Deferred | database::ReadError::Interrupted)
                    if forks.is_some()
                        && !crate::common::cancelled()
                        && runtime
                            .retry_due(path)
                            .is_some_and(|due| due > Instant::now() + READ_INTERVAL) =>
                {
                    // The database can't be read for a while (it waits for a copy or
                    // after repeated failures). Publish rather than wait: the full read
                    // retracts any copied step it finds later.
                    state.forks_ready = true;
                    native_skipped = true;
                    state.native = committed_native(&cursor, source_changed);
                }
                Err(database::ReadError::Deferred | database::ReadError::Interrupted) => {
                    if native_waits || crate::common::cancelled() {
                        return Ok(());
                    }
                    native_deferred = true;
                }
                Err(error) => {
                    return Err(format!(
                        "Could not read Antigravity conversation database: {error}"
                    ))
                }
            }
        }
    }
    if native_deferred {
        if !replay {
            return Ok(());
        }
        // Publish the exported steps with the committed native data. The stale native
        // stamp makes the next pass read the database from the committed cursor.
        state.native = committed_native(&cursor, source_changed);
    }
    let native = state.native.as_ref();
    // Steps a fork copied belong to its parent. Retract the ones already published.
    let mut retract = BTreeSet::new();
    let found = changed
        .iter()
        .copied()
        .filter(|index| {
            native
                .and_then(|native| native.steps.get(index))
                .is_some_and(|step| step.foreign)
        })
        .chain(scanned.iter().copied())
        .collect::<Vec<_>>();
    for index in found {
        if state.foreign.insert(index) && state.unconfirmed.is_some_and(|from| index >= from) {
            retract.insert(index);
        }
    }
    changed.extend(&retract);
    // Steps whose origin is known: up to the full native read, which marks copies as it
    // goes, and up to the fork check. Before the check is done, only up to the check.
    let checked = state
        .forks_checked
        .and_then(|index| u64::try_from(index).ok());
    let frontier = native.and_then(native::Cursor::frontier);
    let fork_hold = fork_gate && !state.forks_ready;
    let covered = if replaying {
        frontier
    } else if fork_hold {
        checked
    } else {
        checked.max(frontier)
    };
    if let (Some(from), Some(covered)) = (state.unconfirmed, covered) {
        if from <= covered {
            state.unconfirmed = steps
                .range(covered + 1..)
                .find(|(_, step)| step.kind == "PLANNER_RESPONSE")
                .map(|(&index, _)| index);
        }
    }
    let holding = if replaying {
        conversation.db.is_some() && native.is_some_and(|native| native.more)
    } else {
        fork_hold
    };
    if replaying && holding {
        // A replay publishes a conversation once, after its native read completes, so
        // that the rows it does not produce again can be removed. The transcript
        // stamps stay old, so the pass that completes the read publishes everything.
        state.native_db = native_db;
        state.native_source.clone_from(&conversation.db);
        return save_conversation(sink, cursor, &state, session_id, Default::default());
    }
    // Steps held back by an unfinished read that the database turned out not to have.
    let replay = replay || (state.held && !holding);
    if replay || !changed.is_empty() {
        let empty = BTreeMap::new();
        let coverage = Coverage {
            foreign: &state.foreign,
            retract: &retract,
            covered,
            holding,
        };
        let (session, events, uncovered) = build_usage(
            session_id,
            source_path,
            &state.summary,
            &steps,
            native.map_or(&empty, |native| &native.steps),
            native.and_then(|native| native.started_ms),
            (!replay).then_some(&changed),
            &coverage,
        );
        state.unconfirmed = match (state.unconfirmed, uncovered) {
            (Some(old), Some(new)) => Some(old.min(new)),
            (old, new) => old.or(new),
        };
        state.held = holding;
        stats.files_changed += 1;
        stats.events_inserted += sink
            .insert_events(events)
            .map_err(|_| "Could not save Antigravity usage")?;
        if let Some(session) = session {
            sink.upsert_session(session)
                .map_err(|_| "Could not save Antigravity usage")?;
            stats.sessions_upserted += 1;
        }
    }
    let mut capture = tokencup_model::CaptureBatch::default();
    if !state.turns || logs_changed {
        let mut turns = Timeline::default();
        for step in steps.values() {
            let Some(time) = step.timestamp_ms() else {
                continue;
            };
            let marker = match step.kind.as_str() {
                "USER_INPUT"
                    if step
                        .content
                        .as_ref()
                        .and_then(serde_json::Value::as_str)
                        .and_then(transcript::user_request)
                        .is_some() =>
                {
                    Marker::Prompt
                }
                "PLANNER_RESPONSE" => Marker::Assistant {
                    response: None,
                    tokens: None,
                    tools: Vec::new(),
                    final_message: false,
                    inference: step.tool_calls.as_ref().is_none_or(Vec::is_empty),
                },
                "CONVERSATION_END" | "SESSION_END" => Marker::SessionEnd,
                "CONTEXT_COMPACTION" | "CONTEXT_COMPACTED" => continue,
                _ => Marker::Activity,
            };
            turns.apply(time, marker);
        }
        if !crate::common::usage_only() {
            capture = capture_transcript(&steps, state.native.as_ref());
        }
        sink.record_turns(HARNESS, session_id, turns.totals())
            .map_err(|_| "Could not save Antigravity usage")?;
    }
    state.turns = true;
    state.logs = logs;
    if !native_deferred {
        if !native_skipped {
            state.native_db = native_db;
        }
        state.native_source.clone_from(&conversation.db);
    }
    save_conversation(sink, cursor, &state, session_id, capture)?;
    if replaying {
        // A replay visits each conversation once. Free its decoded transcript.
        if let Some(path) = conversation.logs.first() {
            runtime.replay.transcripts.remove(path);
        }
    }
    Ok(())
}

fn save_conversation(
    sink: &mut dyn UsageSink,
    mut cursor: tokencup_model::FileCursor,
    state: &State,
    session_id: &str,
    capture: tokencup_model::CaptureBatch,
) -> Result<(), String> {
    cursor.parser_state =
        Some(serde_json::to_string(state).map_err(|_| "Could not save Antigravity usage")?);
    if capture.is_empty() {
        sink.set_cursor(cursor)
    } else {
        sink.commit_capture(cursor, HARNESS, session_id, "", capture)
    }
    .map_err(|_| "Could not save Antigravity cursor".into())
}

fn capture_transcript(
    steps: &BTreeMap<u64, Step>,
    native: Option<&native::Cursor>,
) -> tokencup_model::CaptureBatch {
    use crate::capture;
    use tokencup_model::{CaptureBatch, SessionFactKind, TurnOutcome};
    let mut batch = CaptureBatch::default();
    let mut capture = capture::Timeline::default();
    let mut last = None;
    let mut previous_input = None;
    for (&index, step) in steps {
        let Some(ts) = step.timestamp_ms() else {
            continue;
        };
        match step.kind.as_str() {
            "USER_INPUT" => {
                if let Some(prompt) = step
                    .content
                    .as_ref()
                    .and_then(serde_json::Value::as_str)
                    .and_then(transcript::user_request)
                {
                    if let Some((at, outcome)) = last.take() {
                        capture.finish(at, Some(outcome), &mut batch);
                    }
                    capture.start(&index.to_string(), ts, &mut batch);
                    capture.prompt(prompt.chars().count() as u64, ts);
                    previous_input = Some(ts);
                }
            }
            "PLANNER_RESPONSE"
                if matches!(
                    step.status.as_deref(),
                    Some("DONE" | "ERROR" | "INVALID" | "CANCELLED" | "CANCELED" | "INTERRUPTED")
                ) =>
            {
                let native = native.and_then(|native| native.steps.get(&index));
                let ended = native.and_then(|step| step.completed_ms).unwrap_or(ts);
                let duration = native
                    .and_then(|step| step.generation.latency_ms)
                    .or_else(|| crate::common::estimated_latency(previous_input?, ts));
                capture.record_model(ended, duration);
                let outcome = match step.status.as_deref() {
                    Some("ERROR" | "INVALID") => TurnOutcome::Error,
                    Some("CANCELLED" | "CANCELED" | "INTERRUPTED") => TurnOutcome::Interrupted,
                    _ => TurnOutcome::Completed,
                };
                last = Some((ended, outcome));
                previous_input = Some(ended);
                for tool in step.captured_tools(ended) {
                    capture.snapshot_tool(tool, &mut batch);
                }
            }
            "CONVERSATION_END" | "SESSION_END" => {
                capture.finish(ts, last.take().map(|(_, outcome)| outcome), &mut batch);
            }
            "CONTEXT_COMPACTION" | "CONTEXT_COMPACTED" => capture::fact(
                &mut batch,
                index.to_string(),
                ts,
                SessionFactKind::Compaction,
                step.trigger.as_deref(),
                step.duration_ms,
            ),
            _ => {}
        }
    }
    if let Some((ts, outcome)) = last {
        capture.finish(ts, Some(outcome), &mut batch);
    }
    batch
}

/// What the native database says about the exported steps.
struct Coverage<'a> {
    /// Planner steps copied from another conversation.
    foreign: &'a BTreeSet<u64>,
    /// Copied steps published earlier, rewritten with zero usage.
    retract: &'a BTreeSet<u64>,
    /// The last native step read, if the database was read.
    covered: Option<u64>,
    /// The native read is unfinished. Steps after `covered` wait for it.
    holding: bool,
}

/// The native cursor as last committed, for a pass whose read did not complete.
fn committed_native(
    cursor: &tokencup_model::FileCursor,
    source_changed: bool,
) -> Option<native::Cursor> {
    if source_changed {
        return None;
    }
    cursor
        .parser_state
        .as_deref()
        .and_then(|state| serde_json::from_str::<State>(state).ok())
        .and_then(|state| state.native)
}

/// The session, its requests, and the first planner step published without the
/// native database confirming it.
#[allow(clippy::too_many_arguments)]
fn build_usage(
    session_id: &str,
    source_path: &Path,
    summary: &Summary,
    steps: &BTreeMap<u64, Step>,
    native: &BTreeMap<u64, NativeStep>,
    native_start: Option<i64>,
    changed: Option<&BTreeSet<u64>>,
    coverage: &Coverage<'_>,
) -> (Option<SessionMeta>, Vec<UsageEvent>, Option<u64>) {
    let project = summary.project.clone().or_else(|| {
        steps.values().find_map(|step| {
            step.workspace_uris
                .iter()
                .flatten()
                .find_map(|uri| native::workspace_path(uri))
                .or_else(|| step.cwd.as_deref().and_then(normalize_project_path))
        })
    });
    let branch = steps
        .values()
        .rev()
        .find_map(|step| {
            step.git_branch
                .as_deref()
                .filter(|branch| !branch.is_empty())
        })
        .map(str::to_owned);
    let mut title = summary.title.clone();
    let mut selected = None;
    let mut events = Vec::new();
    let mut uncovered = None;
    let empty = NativeStep::default();
    for (&index, step) in steps {
        if step.kind == "USER_INPUT" {
            if let Some(content) = step.content.as_ref().and_then(serde_json::Value::as_str) {
                selected = transcript::selected_model(content).or(selected);
                if title.is_none() {
                    title =
                        transcript::user_request(content).map(|prompt| truncate_title(prompt, 120));
                }
            }
            continue;
        }
        if step.kind != "PLANNER_RESPONSE" || changed.is_some_and(|set| !set.contains(&index)) {
            continue;
        }
        let data = native.get(&index).unwrap_or(&empty);
        let is_error = matches!(
            step.status.as_deref(),
            Some("ERROR" | "INVALID" | "CANCELLED" | "CANCELED" | "INTERRUPTED")
        );
        let recorded = step.model.as_deref().and_then(transcript::model_id);
        if data.foreign || coverage.foreign.contains(&index) {
            // Only a finished step with exported tokens was published without the database.
            let published = is_error
                || (step.status.as_deref() == Some("DONE") && step.tokens() != Default::default());
            if published && coverage.retract.contains(&index) {
                if let Some(ts_ms) = step.timestamp_ms().or(data.completed_ms) {
                    events.push(UsageEvent {
                        id: format!("antigravity:{session_id}:{index}"),
                        harness: HARNESS,
                        session_id: session_id.to_owned(),
                        project_id: None,
                        cwd: project.clone(),
                        git_branch: branch.clone(),
                        model: resolve_model(
                            recorded.as_deref().or(selected.as_deref()),
                            &data.generation,
                        ),
                        ts_ms,
                        tokens: Default::default(),
                        cost_usd: None,
                        latency_ms: None,
                        ttft_ms: None,
                        timing_estimated: false,
                        tool_calls: 0,
                        tool_names: Vec::new(),
                        is_error: false,
                        capture: tokencup_model::RequestCapture::observed(),
                        is_subagent: summary.subagent,
                    });
                }
            }
            continue;
        }
        let confirmed = coverage.covered.is_some_and(|covered| index <= covered);
        if !confirmed && coverage.holding {
            continue;
        }
        let (tokens, tools) = if step.status.as_deref() == Some("DONE") || is_error {
            let mut tokens = step.tokens();
            if let Some(native) = data.tokens {
                if tokens == Default::default() {
                    tokens = native;
                } else if step.reasoning_tokens.is_none() {
                    tokens.reasoning = native.reasoning.min(tokens.output);
                }
            }
            (tokens, step.tools())
        } else {
            // A completed native step can be newer than its exported streaming snapshot.
            let Some(tokens) = data.tokens else { continue };
            (tokens, step.tools())
        };
        // Transcript exports give the creation time. The native completion
        // metadata supplies the endpoint for inferred generation durations.
        let Some(ts_ms) = data
            .completed_ms
            .or_else(|| step.timestamp_ms())
            .or(data.created_ms)
        else {
            continue;
        };
        if tokens == Default::default() && !is_error {
            continue;
        }
        let model = resolve_model(
            recorded.as_deref().or(selected.as_deref()),
            &data.generation,
        );
        if !confirmed {
            uncovered = Some(uncovered.map_or(index, |first: u64| first.min(index)));
        }
        events.push(UsageEvent {
            id: format!("antigravity:{session_id}:{index}"),
            harness: HARNESS,
            session_id: session_id.to_owned(),
            project_id: None,
            cwd: project.clone(),
            git_branch: branch.clone(),
            model,
            ts_ms,
            tokens,
            cost_usd: None,
            latency_ms: data.generation.latency_ms,
            ttft_ms: data.generation.ttft_ms,
            timing_estimated: data.generation.timing_estimated,
            tool_calls: tools.0,
            tool_names: tools.1,
            is_error,
            capture: tokencup_model::RequestCapture {
                observed: true,
                error_kind: is_error
                    .then_some(step.error_kind.unwrap_or(tokencup_model::ErrorKind::Other)),
                effort: step.effort.clone(),
            },
            is_subagent: summary.subagent,
        });
    }
    for (index, data) in native {
        if steps
            .get(index)
            .is_some_and(|step| step.kind == "PLANNER_RESPONSE")
            || changed.is_some_and(|set| !set.contains(index))
            || data.foreign
            || coverage.foreign.contains(index)
        {
            continue;
        }
        let (Some(tokens), Some(ts_ms)) = (data.tokens, data.completed_ms.or(data.created_ms))
        else {
            continue;
        };
        if tokens == Default::default() {
            continue;
        }
        events.push(UsageEvent {
            id: format!("antigravity:{session_id}:{index}"),
            harness: HARNESS,
            session_id: session_id.to_owned(),
            project_id: None,
            cwd: project.clone(),
            git_branch: branch.clone(),
            model: resolve_model(None, &data.generation),
            ts_ms,
            tokens,
            cost_usd: None,
            latency_ms: data.generation.latency_ms,
            ttft_ms: data.generation.ttft_ms,
            timing_estimated: data.generation.timing_estimated,
            tool_calls: 0,
            tool_names: Vec::new(),
            is_error: false,
            capture: tokencup_model::RequestCapture::observed(),
            is_subagent: summary.subagent,
        });
    }
    let time = steps
        .values()
        .filter_map(Step::timestamp_ms)
        .chain(events.iter().map(|event| event.ts_ms))
        .chain(native_start)
        .filter(|&time| time > 0);
    let started = time.clone().min().or(summary.last_active_ms);
    let session = started.map(|started_ms| SessionMeta {
        harness: HARNESS,
        session_id: session_id.to_owned(),
        project_id: None,
        cwd: project,
        git_branch: branch,
        title,
        started_ms,
        last_active_ms: time
            .chain(summary.last_active_ms)
            .max()
            .unwrap_or(started_ms),
        source_path: Some(source_path.to_string_lossy().into_owned()),
    });
    (session, events, uncovered)
}

fn resolve_model(reported: Option<&str>, generation: &Generation) -> String {
    let chosen = match reported {
        Some(model) if !native::is_mode(model) => Some(model),
        _ => generation
            .model
            .as_deref()
            .or_else(|| reported.and_then(native::orchestrator_target))
            .or(reported),
    };
    chosen.unwrap_or("unknown").to_owned()
}

#[cfg(test)]
mod tests;
