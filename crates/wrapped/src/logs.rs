use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, OnceLock};
use std::time::UNIX_EPOCH;

use chrono::{DateTime, NaiveDateTime};
use memchr::memmem;
use serde::Deserialize;
use serde_json::{value::RawValue, Value};
use tokencup_collector::{
    antigravity::{self, AntigravitySource},
    claude::ClaudeSource,
    codebuddy::CodeBuddySource,
    codex::CodexSource,
    copilot::CopilotSource,
    gemini::GeminiSource,
    kimi::KimiSource,
    opencode::OpenCodeSource,
    pi,
    qoder::QoderSource,
    workbuddy::WorkBuddySource,
};
use tokencup_model::{Harness, TimeRange, UsageSource};
use walkdir::WalkDir;

use crate::text::human_text;
use crate::Deadline;

#[derive(Debug)]
pub(crate) struct Input {
    pub harness: Harness,
    pub paths: Vec<PathBuf>,
    pub stamps: Vec<Option<(u64, u128)>>,
    pub fallback: String,
    edition: Option<&'static str>,
    offsets: OnceLock<Vec<u64>>,
    pub(super) position: AtomicU64,
    #[cfg(test)]
    pub reads: AtomicUsize,
}

impl Input {
    pub fn new(harness: Harness, path: PathBuf, fallback: String) -> Self {
        let stamp = fs::metadata(&path).ok().and_then(file_stamp);
        Self::from_file(harness, path, fallback, stamp)
    }

    fn from_file(
        harness: Harness,
        path: PathBuf,
        fallback: String,
        stamp: Option<(u64, u128)>,
    ) -> Self {
        Self {
            harness,
            paths: vec![path],
            stamps: vec![stamp],
            fallback,
            edition: None,
            offsets: OnceLock::new(),
            position: AtomicU64::default(),
            #[cfg(test)]
            reads: AtomicUsize::new(0),
        }
    }

    // Only the two readers that already discard irrelevant JSONL records
    // can replay sparse offsets. An append, replacement or new parser version
    // must rebuild the index, including the two tail records.
    fn index_key(&self) -> Option<u64> {
        if !matches!(self.harness, Harness::Claude | Harness::Codex) {
            return None;
        }
        let stamp = self.stamps.first().copied().flatten()?;
        if stamp.0 < 512 * 1024 {
            return None;
        }
        let mut hash = DefaultHasher::new();
        ("jsonl-v1", self.source_key(), stamp).hash(&mut hash);
        Some(hash.finish())
    }

    pub(super) fn checkpoint_offsets(&self) -> Option<&Vec<u64>> {
        self.offsets.get()
    }

    pub(super) fn restore_offsets(&self, offsets: Vec<u64>) {
        if offsets.len() <= MAX_PER_FILE
            && offsets.first() == Some(&0)
            && offsets.windows(2).all(|pair| pair[0] < pair[1])
            && offsets.last().copied() < self.stamps[0].map(|(len, _)| len)
        {
            let _ = self.offsets.set(offsets);
        }
    }
    pub fn source_key(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        (self.harness, &self.paths).hash(&mut hash);
        hash.finish()
    }
}

// Store only hashed file identities and numeric byte offsets. Never persist
// a line, path, or extra phrase. Bound the auxiliary index independently of
// the number of years, requests and files in a single report.
pub(crate) type LineIndex = BTreeMap<u64, Vec<u64>>;
const MAX_OFFSETS: usize = 128 * 1024;
const MAX_PER_FILE: usize = 8192;

pub(crate) fn restore_index(inputs: &[Input], mut saved: LineIndex) {
    for input in inputs {
        let Some(offsets) = input.index_key().and_then(|k| saved.remove(&k)) else {
            continue;
        };
        input.restore_offsets(offsets);
    }
}

pub(crate) fn take_index(inputs: Vec<Input>) -> LineIndex {
    let mut remaining = MAX_OFFSETS;
    let mut index = LineIndex::new();
    for input in inputs {
        if let (Some(key), Some(offsets)) = (input.index_key(), input.offsets.into_inner()) {
            if offsets.len() <= remaining {
                remaining -= offsets.len();
                index.insert(key, offsets);
            }
        }
    }
    index
}

pub(crate) fn discover(deadline: Deadline<'_>) -> Vec<Input> {
    let mut inputs = Vec::new();
    for source in [
        ClaudeSource::detect().map(boxed),
        CodexSource::detect().map(boxed),
        KimiSource::detect().map(boxed),
        GeminiSource::detect().map(boxed),
        CopilotSource::detect().map(boxed),
        CodeBuddySource::detect().map(boxed),
        WorkBuddySource::detect().map(boxed),
    ]
    .into_iter()
    .flatten()
    {
        for root in source.watch_roots() {
            discover_root(&mut inputs, source.harness(), &root, None, deadline);
        }
    }
    if deadline.expired() {
        return inputs;
    }
    if let Some(source) = QoderSource::detect() {
        for (edition, root) in source.edition_roots() {
            discover_root(&mut inputs, Harness::Qoder, &root, Some(edition), deadline);
        }
    }
    if deadline.expired() {
        return inputs;
    }
    if let Some(source) = AntigravitySource::detect() {
        inputs.extend(source.transcripts().into_iter().map(|(fallback, paths)| {
            Input {
                harness: Harness::Antigravity,
                stamps: paths
                    .iter()
                    .map(|path| fs::metadata(path).ok().and_then(file_stamp))
                    .collect(),
                paths,
                fallback,
                edition: None,
                offsets: OnceLock::new(),
                position: AtomicU64::default(),
                #[cfg(test)]
                reads: AtomicUsize::new(0),
            }
        }));
    }
    if deadline.expired() {
        return inputs;
    }
    if let Some(source) = OpenCodeSource::detect() {
        inputs.push(Input::new(
            Harness::Opencode,
            source.database_path().into(),
            String::new(),
        ));
    }
    inputs.extend(
        pi::primary_transcripts()
            .into_iter()
            .filter_map(|(harness, path)| {
                let fallback = path.file_stem()?.to_str()?.to_owned();
                Some(Input::new(harness, path, fallback))
            }),
    );
    inputs
}

fn boxed(source: impl UsageSource + 'static) -> Box<dyn UsageSource> {
    Box::new(source)
}

fn discover_root(
    inputs: &mut Vec<Input>,
    harness: Harness,
    root: &Path,
    edition: Option<&'static str>,
    deadline: Deadline<'_>,
) {
    let depth = match harness {
        Harness::Codex => 4,
        Harness::Kimi => 5,
        Harness::Gemini => 3,
        _ => 2,
    };
    for entry in WalkDir::new(root)
        .follow_root_links(false)
        .max_depth(depth)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| match (harness, entry.depth()) {
            (Harness::Gemini, 2) => entry.file_name() == "chats",
            (Harness::Kimi, 3) if entry.file_type().is_dir() => entry.file_name() == "agents",
            (Harness::Kimi, 4) => entry.file_name() == "main",
            _ => true,
        })
        .take_while(|_| !deadline.expired())
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
    {
        let path = entry.path();
        let Some(name) = entry.file_name().to_str() else {
            continue;
        };
        let Some(stem) = path.file_stem().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(parent) = path.parent() else {
            continue;
        };
        let fallback = match harness {
            Harness::Kimi
                if name == "wire.jsonl"
                    && entry.depth() == 5
                    && parent.ends_with("agents/main") =>
            {
                parent
                    .parent()
                    .and_then(Path::parent)
                    .and_then(Path::file_name)
                    .and_then(|id| id.to_str())
            }
            Harness::Kimi
                if name == "wire.jsonl"
                    && entry.depth() == 3
                    && !parent
                        .join("agents/main/wire.jsonl")
                        .symlink_metadata()
                        .is_ok_and(|meta| meta.is_file()) =>
            {
                parent.file_name().and_then(|id| id.to_str())
            }
            Harness::Copilot if name == "events.jsonl" && entry.depth() == 2 => {
                parent.file_name().and_then(|id| id.to_str())
            }
            Harness::Gemini
                if entry.depth() == 3
                    && name.starts_with("session-")
                    && (name.ends_with(".jsonl")
                        || name.ends_with(".json")
                            && !path
                                .with_extension("jsonl")
                                .symlink_metadata()
                                .is_ok_and(|meta| meta.is_file())) =>
            {
                Some(stem)
            }
            Harness::Codex if name.ends_with(".jsonl") => Some(stem),
            Harness::Claude | Harness::Qoder | Harness::Codebuddy | Harness::Workbuddy
                if entry.depth() == 2 && name.ends_with(".jsonl") =>
            {
                Some(stem)
            }
            _ => None,
        };
        if let Some(fallback) = fallback {
            // On Windows the directory entry already contains these fields.
            let stamp = entry.metadata().ok().and_then(file_stamp);
            let mut input = Input::from_file(harness, path.to_owned(), fallback.to_owned(), stamp);
            input.edition = edition;
            inputs.push(input);
        }
    }
}

pub(super) fn file_stamp(meta: fs::Metadata) -> Option<(u64, u128)> {
    let time = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((meta.len(), time.as_nanos()))
}

#[derive(Default, serde::Serialize, Deserialize)]
pub(crate) struct Session {
    pub id: String,
    pub first: Option<i64>,
    pub last: Option<i64>,
    pub in_year: bool,
    #[serde(skip)]
    pub prompts: Vec<(i64, String)>,
    pub(super) stats: Option<Box<crate::SessionStats>>,
    pub compactions: u32,
    /// Sum of gaps between consecutive records that are at most [`ACTIVE_GAP_MS`]: the time someone was
    /// actually working in the session. Resumed sessions span days of wall clock; this does not.
    pub active_ms: i64,
    #[serde(skip)]
    previous: Option<i64>,
}

/// A pause longer than this is a break, not work.
pub(crate) const ACTIVE_GAP_MS: i64 = 30 * 60 * 1000;

impl Session {
    pub(super) fn turn_count(&self) -> usize {
        self.stats
            .as_ref()
            .map_or(self.prompts.len(), |stats| stats.prompts as usize)
    }
    fn observe(&mut self, ms: i64, range: TimeRange) {
        self.first = Some(self.first.map_or(ms, |first| first.min(ms)));
        self.last = self.last.max(Some(ms));
        if in_range(range, ms) {
            if let Some(previous) = self.previous {
                let gap = ms - previous;
                if (0..=ACTIVE_GAP_MS).contains(&gap) {
                    self.active_ms += gap;
                }
            }
            self.previous = Some(self.previous.map_or(ms, |previous| previous.max(ms)));
        }
        self.in_year |= in_range(range, ms);
    }

    fn prompt(&mut self, ms: i64, text: &str, range: TimeRange) {
        if in_range(range, ms) {
            if let Some(text) = human_text(text) {
                self.prompts.push((ms, text.to_owned()));
            }
        }
    }
}

fn in_range(range: TimeRange, ms: i64) -> bool {
    (range.from_ms..range.to_ms).contains(&ms)
}

pub(crate) fn visit(
    inputs: &[Input],
    range: TimeRange,
    deadline: Deadline<'_>,
    resume: &mut crate::checkpoint::Resume,
    mut visit: impl FnMut(usize, Harness, Session),
) {
    let workers = std::thread::available_parallelism()
        .map_or(1, |count| count.get().saturating_sub(1).clamp(1, 3))
        .min(inputs.len());
    // Cold Claude and Codex rollouts can each span gigabytes on a single
    // volume. Stream them in discovery order, one reader per source. This
    // avoids bouncing a disk head between six different files. Small and
    // indexed inputs still use the shared queue, as do all readers once
    // their sequential work is done.
    let cached = resume.take_cached();
    let mut streams = vec![Vec::new(); workers];
    let mut indexes = Vec::new();
    for (i, input) in inputs.iter().enumerate() {
        if cached.contains_key(&i) {
            continue;
        }
        if workers >= 3 && input.offsets.get().is_none() && input.index_key().is_some() {
            streams[usize::from(input.harness == Harness::Claude)].push(i);
        } else {
            indexes.push(i);
        }
    }
    indexes.sort_by_cached_key(|&i| {
        std::cmp::Reverse(
            inputs[i]
                .stamps
                .iter()
                .flatten()
                .map(|(len, _)| len)
                .sum::<u64>(),
        )
    });
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let (send, receive) = mpsc::sync_channel(workers);
        for stream in streams {
            let (send, next, indexes) = (send.clone(), &next, &indexes);
            scope.spawn(move || {
                deadline.lower_priority();
                let shared = std::iter::from_fn(|| {
                    indexes.get(next.fetch_add(1, Ordering::Relaxed)).copied()
                });
                for index in stream.into_iter().chain(shared) {
                    if deadline.expired() {
                        break;
                    }
                    deadline.yield_now();
                    // Logs can disappear, be truncated mid-write, or be unreadable.
                    let mut sessions = read(&inputs[index], range, deadline).ok();
                    // Reuse the same capped, low-priority readers for text
                    // aggregation. Don't queue raw Codex conversations while
                    // waiting for active/archive duplicate resolution.
                    if deadline.background.is_some_and(|c| c.observer.is_some()) {
                        if let Some(batch) = &mut sessions {
                            for session in batch {
                                let mut stats = Box::<crate::SessionStats>::default();
                                stats.collect(&mut session.prompts, deadline);
                                session.stats = Some(stats);
                            }
                        }
                    }
                    if send.send((index, sessions)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(send);
        // A rollout may exist in both sessions and archived_sessions.
        let mut rollouts = BTreeMap::new();
        let restored = cached
            .into_iter()
            .map(|(i, sessions)| Some((i, Some(sessions), true)));
        // During a large single file there may be no completion for minutes.
        // Wait on the worker channel, waking only during active scans.
        let fresh = std::iter::from_fn(move || {
            match receive.recv_timeout(std::time::Duration::from_millis(500)) {
                Ok((i, sessions)) => Some(Some((i, sessions, false))),
                Err(mpsc::RecvTimeoutError::Timeout) => Some(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
            }
        });
        for item in restored.chain(fresh) {
            if deadline.expired() {
                break;
            }
            let Some((index, sessions, reused)) = item else {
                resume.tick(inputs, deadline);
                continue;
            };
            if !reused {
                inputs[index].position.store(0, Ordering::Relaxed);
                resume.completed(&inputs[index], sessions.as_deref(), deadline);
            }
            let Some(sessions) = sessions else {
                continue;
            };
            let harness = inputs[index].harness;
            if harness == Harness::Codex {
                for session in sessions {
                    let rank = (session.last, session.turn_count(), std::cmp::Reverse(index));
                    let entry = rollouts
                        .entry(session.id.clone())
                        .or_insert_with(|| (rank, Session::default()));
                    if entry.1.id.is_empty() || rank > entry.0 {
                        *entry = (rank, session);
                    }
                }
            } else {
                sessions
                    .into_iter()
                    .for_each(|session| visit(index, harness, session));
            }
        }
        resume.finish(deadline);
        for ((_, _, std::cmp::Reverse(index)), session) in rollouts.into_values() {
            if deadline.expired() {
                break;
            }
            visit(index, Harness::Codex, session);
        }
    });
}

pub(crate) fn read(
    input: &Input,
    range: TimeRange,
    deadline: Deadline<'_>,
) -> io::Result<Vec<Session>> {
    #[cfg(test)]
    input.reads.fetch_add(1, Ordering::Relaxed);
    if input.harness == Harness::Opencode {
        return read_opencode(&input.paths[0], range, deadline);
    }
    let mut session = Session {
        id: input.fallback.clone(),
        ..Session::default()
    };
    match input.harness {
        Harness::Antigravity => {
            antigravity::visit_transcript_until(
                &input.paths,
                || deadline.expired(),
                |ms, kind, prompt| {
                    if deadline.expired() {
                        return;
                    }
                    if let Some(ms) = ms {
                        session.observe(ms, range);
                        if let Some(prompt) = prompt {
                            session.prompt(ms, prompt, range);
                        }
                        if matches!(kind, "CONTEXT_COMPACTION" | "CONTEXT_COMPACTED")
                            && in_range(range, ms)
                        {
                            session.compactions += 1;
                        }
                    }
                },
            )?;
        }
        Harness::Gemini => read_gemini(&input.paths[0], range, &mut session, deadline)?,
        _ => read_lines(input, range, &mut session, deadline)?,
    }
    if let Some(edition) = input.edition {
        session.id = format!("{edition}:{}", session.id);
    }
    Ok(vec![session])
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header<'a> {
    #[serde(rename = "type", default)]
    kind: &'a str,
    #[serde(default)]
    subtype: &'a str,
    #[serde(borrow)]
    timestamp: Option<&'a RawValue>,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
    session_id: Option<&'a str>,
    uuid: Option<&'a str>,
    #[serde(default)]
    is_sidechain: bool,
}

// Most bytes in rollouts are tool output. Filter ordinary records directly
// in the read buffer, and stream oversized outputs without growing a Vec.
// If a relevant marker appears later, replay this one record for the
// regular JSON parser. Keep a seam for markers split across buffer fills.
fn skip_output(
    reader: &mut BufReader<File>,
    harness: Harness,
    deadline: Deadline<'_>,
    progress: Option<(&AtomicU64, u64)>,
) -> io::Result<u64> {
    let buf = reader.fill_buf()?;
    let body = buf.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(buf);
    if let Some(end) = memchr::memchr(b'\n', buf) {
        let line = &buf[..=end];
        if !candidate(harness, line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(line)) {
            reader.consume(end + 1);
            return Ok((end + 1) as u64);
        }
        return Ok(0);
    }
    // A short prefix at a buffer boundary may not even include "type".
    if body.len() < 512 || candidate(harness, body) {
        return Ok(0);
    }
    let Some(kind) = early_type(body) else {
        return Ok(0);
    };
    let marker: fn(&[u8]) -> bool = match (harness, kind) {
        (Harness::Codex, b"response_item") => |s| memmem::find(s, br#""user""#).is_some(),
        (Harness::Codex, b"event_msg") => codex_event_candidate,
        (Harness::Claude, b"system") => |s| memmem::find(s, b"compact_boundary").is_some(),
        // Other rejected types cannot become candidates by appending bytes.
        _ => |_| false,
    };
    const OVERLAP: usize = 24;
    let mut bridge = [0_u8; OVERLAP * 2];
    let mut read = 0_i64;
    loop {
        if deadline.expired() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            break;
        }
        let newline = memchr::memchr(b'\n', bytes);
        let part = &bytes[..newline.map_or(bytes.len(), |n| n + 1)];
        let edge = OVERLAP.min(part.len());
        bridge[OVERLAP..OVERLAP + edge].copy_from_slice(&part[..edge]);
        if read > 0 && (marker(&bridge[..OVERLAP + edge]) || marker(part)) {
            reader.seek_relative(-read)?;
            return Ok(0);
        }
        if edge < OVERLAP {
            bridge.copy_within(edge..OVERLAP, 0);
        }
        bridge[OVERLAP - edge..OVERLAP].copy_from_slice(&part[part.len() - edge..]);
        let size = part.len();
        read += size as i64;
        if let Some((cursor, start)) = progress {
            cursor.store(start + read as u64, Ordering::Relaxed);
        }
        reader.consume(size);
        if newline.is_some() {
            break;
        }
    }
    Ok(read as u64)
}

fn read_lines(
    input: &Input,
    range: TimeRange,
    session: &mut Session,
    deadline: Deadline<'_>,
) -> io::Result<()> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
        if input.offsets.get().is_none() {
            options.custom_flags(FILE_FLAG_SEQUENTIAL_SCAN);
        }
    }
    let file = options.open(&input.paths[0])?;
    let indexable =
        input.index_key().is_some() && file.metadata().ok().and_then(file_stamp) == input.stamps[0];
    let mut saved = input
        .offsets
        .get()
        .filter(|_| indexable)
        .map(|offsets| offsets.iter().copied());
    let capacity = if saved.is_some() {
        16 * 1024
    } else {
        // Avoid repeatedly allocating half a MiB for tiny transcripts.
        input
            .stamps
            .first()
            .copied()
            .flatten()
            .map_or(512 * 1024, |(len, _)| len.clamp(8192, 512 * 1024) as usize)
    };
    let mut reader = BufReader::with_capacity(capacity, file);
    let mut offsets = (indexable && saved.is_none()).then(Vec::new);
    let mut position = 0_u64;
    let mut tail = [0; 2];
    let mut line = Vec::new();
    let mut seen = HashSet::new();
    let mut codex = Codex::default();
    let mut kimi = Kimi::default();
    let mut previous = Vec::new();
    let sparse_source = matches!(input.harness, Harness::Claude | Harness::Codex);
    let mut skipped = [false; 2];
    let mut pi_fork_start = None;
    loop {
        if deadline.expired() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if let Some(iter) = &mut saved {
            let Some(next) = iter.next() else { break };
            let distance = next
                .checked_sub(position)
                .and_then(|n| i64::try_from(n).ok())
                .ok_or(io::ErrorKind::InvalidData)?;
            reader.seek_relative(distance)?;
            position = next;
        }
        if reader.fill_buf()?.is_empty() {
            break;
        }
        std::mem::swap(&mut line, &mut previous);
        line.clear();
        input.position.store(position, Ordering::Relaxed);
        let start = position;
        tail = [tail[1], start];
        skipped = [skipped[1], false];
        if sparse_source && session.first.is_some() {
            let ignored = skip_output(
                &mut reader,
                input.harness,
                deadline,
                Some((&input.position, position)),
            )?;
            if ignored > 0 {
                skipped[1] = true;
                position += ignored;
                continue;
            }
        }
        position += reader.read_until(b'\n', &mut line)? as u64;
        let body = line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&line);
        if session.first.is_some() && !candidate(input.harness, body) {
            continue;
        }
        if let Some(rows) = &mut offsets {
            rows.push(start);
            if rows.len() > MAX_PER_FILE - 2 {
                offsets = None;
            }
        }
        if let Ok(header) = serde_json::from_slice::<Header<'_>>(body) {
            let ts = header.timestamp.and_then(raw_timestamp);
            if let Some(ms) = ts.filter(|_| !matches!(input.harness, Harness::Pi | Harness::Omp)) {
                session.observe(ms, range);
            }
            if let Some(id) = header
                .session_id
                .filter(|_| !header.is_sidechain && session.id == input.fallback)
            {
                session.id = id.to_owned();
            }
            if input.harness == Harness::Codex {
                codex.record(header, ts, range, session);
            } else if matches!(input.harness, Harness::Claude | Harness::Qoder) {
                if !header.is_sidechain {
                    if let Some(ms) = ts.filter(|&ms| in_range(range, ms)) {
                        if header.kind == "system" && header.subtype == "compact_boundary" {
                            if header.uuid.is_none_or(|id| seen.insert(id.to_owned())) {
                                session.compactions += 1;
                            }
                        } else if header.kind == "user" {
                            if let Ok(record) = serde_json::from_slice::<Value>(body) {
                                if is_human(&record)
                                    && record["toolUseResult"].is_null()
                                    && header.uuid.is_none_or(|id| seen.insert(id.to_owned()))
                                {
                                    add_content(session, ms, &record["message"]["content"], range);
                                }
                            }
                        }
                    }
                }
            } else if let Ok(record) = serde_json::from_slice::<Value>(body) {
                if input.harness == Harness::Kimi {
                    kimi.record(&record, range, session);
                } else if matches!(input.harness, Harness::Pi | Harness::Omp) {
                    if header.kind == "session" {
                        if let Some(id) = record["id"].as_str() {
                            session.id = id.into();
                        }
                        pi_fork_start = ts.filter(|_| record["parentSession"].is_string());
                    }
                    if let Some(ms) = ts
                        .or_else(|| timestamp(&record["message"]["timestamp"]))
                        .filter(|ms| pi_fork_start.is_none_or(|start| *ms >= start))
                    {
                        session.observe(ms, range);
                        if header.kind == "message"
                            && record["message"]["role"] == "user"
                            && is_human(&record["message"])
                        {
                            add_content(session, ms, &record["message"]["content"], range);
                        } else if header.kind == "compaction" && in_range(range, ms) {
                            session.compactions += 1;
                        }
                    }
                } else {
                    other_record(input.harness, &record, ts, range, session);
                }
            }
        }
    }
    if let Some(mut rows) = offsets {
        rows.extend(tail);
        rows.sort_unstable();
        rows.dedup();
        // Dense files are cheaper to stream than to seek through.
        if rows.len() as u64 * 32_768 < position
            && reader.get_ref().metadata().ok().and_then(file_stamp) == input.stamps[0]
        {
            let _ = input.offsets.set(rows);
        }
    }
    // Include the last append-only record, even when it was a tool response.
    // An active writer may have left the final line incomplete.
    if sparse_source {
        // Only the last two offsets can affect the final timestamp. Usually
        // the skipped tail is still in the buffer, so no disk seek is needed.
        for (i, bytes) in [(1, &mut line), (0, &mut previous)] {
            if skipped[i] {
                reader.seek_relative(-(position.saturating_sub(tail[i]) as i64))?;
                bytes.clear();
                let end = if i == 0 { tail[1] } else { position };
                if end - tail[i] > 512 * 1024 {
                    #[derive(Deserialize)]
                    struct TailTime {
                        timestamp: Option<Value>,
                    }
                    let mut record = reader.by_ref().take(end - tail[i]);
                    let parsed = serde_json::from_reader::<_, TailTime>(&mut record);
                    position = end - record.limit();
                    if let Some(ms) = parsed
                        .ok()
                        .and_then(|h| h.timestamp)
                        .as_ref()
                        .and_then(timestamp)
                    {
                        session.observe(ms, range);
                        break;
                    }
                    continue;
                }
                position = tail[i] + reader.read_until(b'\n', bytes)? as u64;
            }
            let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
            if let Some(ms) = serde_json::from_slice::<Header<'_>>(body)
                .ok()
                .and_then(|h| h.timestamp.and_then(raw_timestamp))
            {
                session.observe(ms, range);
                break;
            }
        }
    }
    if input.harness == Harness::Codex {
        codex.finish(range, session);
    }
    if input.harness == Harness::Kimi {
        kimi.finish(range, session);
    }
    Ok(())
}

fn candidate(harness: Harness, line: &[u8]) -> bool {
    let has = |needle: &[u8]| memmem::find(line, needle).is_some();
    match harness {
        Harness::Claude => match early_type(line) {
            Some(b"user") => !has(br#""type":"tool_result""#),
            Some(b"system") => has(b"compact_boundary"),
            Some(_) => false,
            None => {
                has(b"compact_boundary") || has(br#""user""#) && !has(br#""type":"tool_result""#)
            }
        },
        Harness::Codex => match early_type(line) {
            Some(b"event_msg") => {
                let payload_head = line.get(..256).unwrap_or(line);
                // The common rollout writes event type before event content.
                // Fall back to the full envelope when the type is elsewhere.
                codex_event_candidate(payload_head)
                    || payload_head.len() < line.len() && codex_event_candidate(line)
            }
            Some(b"response_item") => has(br#""user""#),
            Some(b"session_meta" | b"compacted" | b"context_compacted" | b"context_compaction") => {
                true
            }
            Some(_) => false,
            None => has(b"session_meta") || has(br#""user""#) || codex_event_candidate(line),
        },
        _ => true,
    }
}

fn codex_event_candidate(line: &[u8]) -> bool {
    [
        b"compacted".as_slice(),
        b"context_compaction",
        b"user_message",
        b"task_started",
        b"turn_started",
    ]
    .into_iter()
    .any(|kind| memmem::find(line, kind).is_some())
}

/// These loggers usually put the top-level type before the first nested value.
/// Only trust this fast path for unescaped scalar fields in the record prefix.
fn early_type(line: &[u8]) -> Option<&[u8]> {
    let mut rest = line
        .get(..512)
        .unwrap_or(line)
        .trim_ascii_start()
        .strip_prefix(b"{")?;
    loop {
        let key = rest.trim_ascii_start().strip_prefix(b"\"")?;
        let end = memchr::memchr2(b'"', b'\\', key)?;
        if key[end] != b'"' {
            return None;
        }
        let value = key[end + 1..]
            .trim_ascii_start()
            .strip_prefix(b":")?
            .trim_ascii_start();
        if let Some(string) = value.strip_prefix(b"\"") {
            let quote = memchr::memchr2(b'"', b'\\', string)?;
            if string[quote] != b'"' {
                return None;
            }
            if &key[..end] == b"type" {
                return Some(&string[..quote]);
            }
            rest = string[quote + 1..].trim_ascii_start().strip_prefix(b",")?;
        } else {
            if !matches!(value.first()?, b'-' | b'0'..=b'9' | b't' | b'f' | b'n') {
                return None;
            }
            rest = &value[memchr::memchr(b',', value)? + 1..];
        }
    }
}

fn raw_timestamp(raw: &RawValue) -> Option<i64> {
    raw.get()
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .and_then(timestamp_str)
        .or_else(|| raw.get().parse().ok().and_then(epoch_ms))
}

fn timestamp_str(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|ts| ts.timestamp_millis())
        .or_else(|| {
            NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f")
                .ok()
                .map(|ts| ts.and_utc().timestamp_millis())
        })
}

fn epoch_ms(time: f64) -> Option<i64> {
    if !time.is_finite() || time <= 0.0 {
        return None;
    }
    let ms = if time < 1e12 { time * 1000.0 } else { time };
    (ms < i64::MAX as f64).then_some(ms as i64)
}

fn timestamp(value: &Value) -> Option<i64> {
    value
        .as_str()
        .and_then(timestamp_str)
        .or_else(|| value.as_f64().and_then(epoch_ms))
}

fn is_human(record: &Value) -> bool {
    [
        "isMeta",
        "isCompactSummary",
        "isSidechain",
        "synthetic",
        "isSynthetic",
    ]
    .iter()
    .all(|key| record[*key] != true)
        && record["providerData"]["isMeta"] != true
        && !matches!(
            record["origin"].as_str(),
            Some("hook" | "system" | "subagent")
        )
}

fn content_parts(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str().or_else(|| value["text"].as_str()) {
        return human_text(text).map(str::to_owned);
    }
    let mut texts = Vec::new();
    for part in value.as_array()? {
        match part["type"].as_str() {
            Some("tool_result" | "tool_use" | "function_call_output") => return None,
            Some("text" | "input_text") | None => {
                if let Some(text) = part
                    .as_str()
                    .or_else(|| part["text"].as_str())
                    .and_then(human_text)
                {
                    texts.push(text);
                }
            }
            _ => {}
        }
    }
    (!texts.is_empty()).then(|| texts.join("\n"))
}

fn add_content(session: &mut Session, ms: i64, value: &Value, range: TimeRange) {
    if in_range(range, ms) {
        if let Some(text) = content_parts(value) {
            session.prompt(ms, &text, range);
        }
    }
}

#[derive(Default)]
struct Codex {
    subagent: bool,
    forked: bool,
    inherited: bool,
    events: Vec<(i64, String)>,
    messages: Vec<(i64, String)>,
    compact_records: Vec<i64>,
    compact_events: Vec<i64>,
}

impl Codex {
    fn record(
        &mut self,
        header: Header<'_>,
        ts: Option<i64>,
        range: TimeRange,
        session: &mut Session,
    ) {
        let payload = header
            .payload
            .and_then(|raw| serde_json::from_str::<Value>(raw.get()).ok());
        if header.kind == "session_meta" {
            if let Some(payload) = payload {
                if let Some(id) = payload["id"].as_str() {
                    session.id = id.to_owned();
                }
                if let Some(ms) = ts.or_else(|| timestamp(&payload["timestamp"])) {
                    session.observe(ms, range);
                }
                self.subagent = payload["source"].get("subagent").is_some()
                    || payload["source"].as_str() == Some("subagent");
                self.forked = payload["forked_from_id"].is_string();
                self.inherited = self.forked;
            }
            return;
        }
        let Some(ms) = ts.filter(|&ms| in_range(range, ms)) else {
            return;
        };
        let kind = payload
            .as_ref()
            .and_then(|p| p["type"].as_str())
            .unwrap_or_default();
        if header.kind == "event_msg" && matches!(kind, "task_started" | "turn_started") {
            self.inherited = false;
        }
        if self.subagent || self.inherited {
            return;
        }
        if header.kind == "compacted" {
            self.compact_records.push(ms);
        } else if matches!(header.kind, "context_compacted" | "context_compaction")
            || header.kind == "event_msg"
                && matches!(
                    kind,
                    "context_compacted" | "context_compaction" | "compacted"
                )
        {
            self.compact_events.push(ms);
        } else if let Some(payload) = payload.as_ref().filter(|payload| is_human(payload)) {
            if header.kind == "event_msg" && kind == "user_message" {
                if let Some(text) = payload["message"].as_str().and_then(human_text) {
                    self.events.push((ms, text.to_owned()));
                }
            } else if header.kind == "response_item"
                && kind == "message"
                && payload["role"] == "user"
            {
                if let Some(text) = content_parts(&payload["content"]) {
                    self.messages.push((ms, text));
                }
            }
        }
    }

    fn finish(self, range: TimeRange, session: &mut Session) {
        let mut events = self.compact_events.into_iter().peekable();
        for time in self.compact_records {
            // Codex can log both a compacted history record and the matching
            // context_compacted notification. Pair each notification at most once.
            while events.peek().is_some_and(|ms| *ms < time - 2_000) {
                events.next();
                session.compactions += 1;
            }
            if events.peek().is_some_and(|ms| *ms <= time + 2_000) {
                events.next();
            }
            session.compactions += 1;
        }
        session.compactions += u32::try_from(events.count()).unwrap_or(u32::MAX);
        let prompts = if self.events.is_empty() {
            self.messages
        } else {
            self.events
        };
        for (ms, text) in prompts {
            session.prompt(ms, &text, range);
        }
        if self.forked || self.subagent {
            // Store metadata may be available for these sessions, but inherited
            // transcript timestamps must not rank them as years-long sessions.
            session.first = session.prompts.first().map(|(ms, _)| *ms);
            session.in_year = session.first.is_some() || session.compactions > 0;
        }
    }
}

#[derive(Default)]
struct Kimi {
    primary: Vec<(i64, String)>,
    projection: Vec<(i64, String)>,
    context: Vec<(i64, String)>,
    explicit_compactions: u32,
    message_ids: HashSet<String>,
}

impl Kimi {
    fn record(&mut self, record: &Value, range: TimeRange, session: &mut Session) {
        if record["agentId"]
            .as_str()
            .is_some_and(|agent| agent != "main")
        {
            return;
        }
        let Some(ms) = timestamp(&record["time"]).or_else(|| timestamp(&record["created_at"]))
        else {
            return;
        };
        session.observe(ms, range);
        if !in_range(range, ms) || !is_human(record) {
            return;
        }
        match record["type"].as_str() {
            Some("turn.prompt") => {
                if let Some(text) = content_parts(&record["input"]) {
                    self.primary.push((ms, text));
                }
            }
            Some("agent.message.appended" | "human.agent.message.appended") => {
                let wrapped = &record["message"];
                let message = &wrapped["message"];
                if message["role"] == "user"
                    && is_human(message)
                    && wrapped["meta"]["messageId"]
                        .as_str()
                        .is_none_or(|id| self.message_ids.insert(id.to_owned()))
                {
                    if let Some(text) = content_parts(&message["content"]) {
                        self.projection.push((ms, text));
                    }
                }
            }
            Some("context.append_message")
                if record["message"]["role"] == "user" && is_human(&record["message"]) =>
            {
                if let Some(text) = content_parts(&record["message"]["content"]) {
                    self.context.push((ms, text));
                }
            }
            Some(
                "context.compacted"
                | "compaction.completed"
                | "full_compaction.end"
                | "full_compaction.completed"
                | "full_compaction.success",
            ) => self.explicit_compactions += 1,
            Some("context.append_loop_event")
                if matches!(
                    record["event"]["type"].as_str(),
                    Some("context.compacted" | "compaction.completed" | "context_compacted")
                ) =>
            {
                self.explicit_compactions += 1
            }
            _ => {}
        }
    }

    fn finish(self, range: TimeRange, session: &mut Session) {
        session.compactions = self.explicit_compactions;
        let prompts = [self.primary, self.projection, self.context]
            .into_iter()
            .find(|items| !items.is_empty());
        for (ms, text) in prompts.into_iter().flatten() {
            session.prompt(ms, &text, range);
        }
    }
}

fn other_record(
    harness: Harness,
    record: &Value,
    ts: Option<i64>,
    range: TimeRange,
    session: &mut Session,
) {
    let Some(ms) = ts else { return };
    let kind = record["type"].as_str().unwrap_or_default();
    match harness {
        Harness::Copilot => {
            let data = &record["data"];
            if kind == "session.start" {
                if let Some(id) = data["sessionId"].as_str() {
                    session.id = id.to_owned();
                }
                if let Some(start) = timestamp(&data["startTime"]) {
                    session.observe(start, range);
                }
            } else if kind == "user.message"
                && is_human(data)
                && [data, record]
                    .into_iter()
                    .all(|v| v["parentToolCallId"].as_str().is_none_or(str::is_empty))
            {
                add_content(session, ms, &data["content"], range);
            } else if matches!(
                kind,
                "session.compaction_complete" | "session.compaction.completed"
            ) && in_range(range, ms)
                && data["success"] != false
            {
                session.compactions += 1;
            }
        }
        Harness::Codebuddy | Harness::Workbuddy => {
            if kind == "message" && record["role"] == "user" && is_human(record) {
                if let Some(text) = content_parts(&record["content"]) {
                    session.prompt(ms, crate::text::user_query(&text).unwrap_or(&text), range);
                }
            } else if matches!(
                kind,
                "compaction" | "context.compacted" | "compact_boundary"
            ) && in_range(range, ms)
            {
                session.compactions += 1;
            }
        }
        _ => {}
    }
}

fn read_gemini(
    path: &Path,
    range: TimeRange,
    session: &mut Session,
    deadline: Deadline<'_>,
) -> io::Result<()> {
    let file = BufReader::new(File::open(path)?);
    let mut messages = Vec::<Value>::new();
    let mut positions = HashMap::<String, usize>::new();
    let mut apply = |record: Value| {
        if let Some(id) = record["$rewindTo"].as_str() {
            let keep = positions.get(id).copied().unwrap_or_default();
            messages.truncate(keep);
            positions.retain(|_, position| *position < keep);
            return;
        }
        let set = record.get("$set");
        let meta = set.unwrap_or(&record);
        if let Some(id) = meta["sessionId"].as_str() {
            session.id = id.to_owned();
        }
        for key in ["startTime", "lastUpdated"] {
            if let Some(ms) = timestamp(&meta[key]) {
                session.observe(ms, range);
            }
        }
        let list = meta["messages"].as_array();
        if set.is_some() && list.is_some() {
            positions.clear();
            messages.clear();
        }
        for message in list
            .into_iter()
            .flatten()
            .chain(Some(&record).filter(|r| r["id"].is_string()))
        {
            if let Some(id) = message["id"].as_str() {
                let position = positions.entry(id.to_owned()).or_insert(messages.len());
                if *position == messages.len() {
                    messages.push(message.clone());
                } else {
                    messages[*position] = message.clone();
                }
            }
        }
    };
    if path.extension().is_some_and(|ext| ext == "json") {
        if let Ok(record) = serde_json::from_reader(file) {
            apply(record);
        }
    } else {
        for line in file.split(b'\n') {
            if deadline.expired() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let line = line?;
            if let Ok(record) =
                serde_json::from_slice(line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&line))
            {
                apply(record);
            }
        }
    }
    for message in messages {
        if deadline.expired() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if let Some(ms) = timestamp(&message["timestamp"]) {
            session.observe(ms, range);
            if message["type"] == "user" && is_human(&message) {
                add_content(session, ms, &message["content"], range);
            } else if matches!(
                message["type"].as_str(),
                Some("compaction" | "context_compacted")
            ) && in_range(range, ms)
            {
                session.compactions += 1;
            }
        }
    }
    Ok(())
}

fn read_opencode(
    path: &Path,
    range: TimeRange,
    deadline: Deadline<'_>,
) -> io::Result<Vec<Session>> {
    tokencup_collector::opencode::read_snapshot(path, |connection| {
        let mut messages = BTreeMap::new();
        for (message, part, kind, part_kind, order) in [
            (
                "message",
                "part",
                "json_extract(m.data, '$.role')",
                "json_extract(p.data, '$.type')",
                "p.id",
            ),
            (
                "session_message",
                "session_part",
                "m.type",
                "p.type",
                "p.ordinal",
            ),
        ] {
            let exists = |name| {
                connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                    [name],
                    |row| row.get::<_, bool>(0),
                )
            };
            if !exists(message)? {
                continue;
            }
            let text = if exists(part)? {
                format!(
                    "(SELECT json_group_array(text) FROM
                    (SELECT json_extract(p.data, '$.text') AS text FROM {part} p
                     WHERE p.message_id=m.id AND json_valid(p.data) AND {part_kind}='text'
                       AND COALESCE(json_extract(p.data, '$.synthetic'), 0)=0
                       AND COALESCE(json_extract(p.data, '$.ignored'), 0)=0
                     ORDER BY {order}))"
                )
            } else {
                "'[]'".into()
            };
            let mut statement = connection.prepare(&format!(
                "SELECT m.session_id, m.id, m.time_created, m.time_updated, {kind},
                        CASE WHEN {kind}='user' THEN {text} ELSE '[]' END
                 FROM {message} m WHERE json_valid(m.data)"
            ))?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                if deadline.expired() {
                    return Ok(Vec::new());
                }
                let id: String = row.get(1)?;
                let updated: i64 = row.get(3)?;
                let key = (row.get::<_, String>(0)?, id);
                if messages
                    .get(&key)
                    .is_some_and(|(prior, _, _, _)| *prior > updated)
                {
                    continue;
                }
                messages.insert(
                    key,
                    (
                        updated,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, String>(5)?,
                    ),
                );
            }
        }
        let mut sessions = BTreeMap::new();
        for ((id, _), (updated, created, kind, text)) in messages {
            if deadline.expired() {
                return Ok(Vec::new());
            }
            let session = sessions.entry(id.clone()).or_insert_with(|| Session {
                id,
                ..Session::default()
            });
            session.observe(created, range);
            session.observe(updated, range);
            if kind.as_deref() == Some("user") {
                if let Ok(text) = serde_json::from_str::<Vec<Option<String>>>(&text) {
                    let text = text
                        .into_iter()
                        .flatten()
                        .filter_map(|text| human_text(&text).map(str::to_owned))
                        .collect::<Vec<_>>();
                    session.prompt(created, &text.join("\n"), range);
                }
            } else if kind.as_deref() == Some("compaction") && in_range(range, created) {
                session.compactions += 1;
            }
        }
        Ok(sessions.into_values().collect())
    })
    .map_err(io::Error::other)
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn split_marker_replays_only_the_relevant_record() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        let mut prefix = r#"{"type":"response_item","padding":""#.to_string();
        prefix.push_str(&".".repeat(1024 - prefix.len() - 3));
        writeln!(tmp, r#"{prefix}"user"}}"#).unwrap();
        let mut reader = BufReader::with_capacity(1024, File::open(tmp.path()).unwrap());
        assert_eq!(
            skip_output(&mut reader, Harness::Codex, Deadline::default(), None).unwrap(),
            0
        );
        assert_eq!(reader.fill_buf().unwrap().first(), Some(&b'{'));
    }

    #[test]
    fn multi_buffer_output_and_partial_tail_preserve_time() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        writeln!(
            tmp,
            r#"{{"type":"session_meta","timestamp":1000000000000}}"#
        )
        .unwrap();
        writeln!(
            tmp,
            r#"{{"type":"response_item","timestamp":1000000001000,"payload":{{"output":"{}"}}}}"#,
            "x".repeat(3 * 1024 * 1024)
        )
        .unwrap();
        write!(tmp, "{{").unwrap();
        let input = Input::new(Harness::Codex, tmp.path().to_owned(), "large".into());
        let range = TimeRange {
            from_ms: 0,
            to_ms: 2000000000000,
        };
        // First read records offsets. Replaying the index must also stream
        // the large penultimate record, preserving its timestamp.
        for _ in 0..2 {
            let sessions = read(&input, range, Deadline::default()).unwrap();
            assert_eq!(sessions[0].last, Some(1000000001000));
            assert_eq!(sessions[0].active_ms, 1000);
        }
        assert_eq!(input.offsets.get().unwrap().len(), 3);
    }
}
