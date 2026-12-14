mod claude;
mod detail;
mod markers;
mod paths;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{FileCursor, Harness};

pub use claude::{claude_sessions_dir, claude_settings_use_1m, ClaudeSessionFile};
pub use paths::{probe_file, recent_files, FileProbe};

const TAIL_BYTES: u64 = 64 * 1024;
const MAX_WAIT_MS: i64 = 2 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    pub harness: Harness,
    pub session_id: String,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub started_ms: i64,
    pub last_event_ms: i64,
    pub last_write_ms: Option<i64>,
    pub last_user_ms: Option<i64>,
    pub last_turn_end_ms: Option<i64>,
    pub pending_tool_since_ms: Option<i64>,
    pub approval_since_ms: Option<i64>,
    pub assistant_ms: Option<i64>,
    pub turn_started_ms: Option<i64>,
    pub running_since_ms: Option<i64>,
    pub turn_output_tokens: u64,
    pub ended_ms: Option<i64>,
    pub context_tokens: Option<u64>,
    pub context_window: Option<u64>,
    pub cache_expires_ms: Option<i64>,
    pub reasoning_effort: Option<String>,
    /// Subagent activity belongs to the parent, whose turn markers take precedence.
    pub child: bool,
}

impl Probe {
    pub fn new(harness: Harness, session_id: String, started_ms: i64, last_event_ms: i64) -> Self {
        Self {
            harness,
            session_id,
            cwd: None,
            title: None,
            model: None,
            started_ms,
            last_event_ms,
            last_write_ms: None,
            last_user_ms: None,
            last_turn_end_ms: None,
            pending_tool_since_ms: None,
            approval_since_ms: None,
            assistant_ms: None,
            turn_started_ms: None,
            running_since_ms: None,
            turn_output_tokens: 0,
            ended_ms: None,
            context_tokens: None,
            context_window: None,
            cache_expires_ms: None,
            reasoning_effort: None,
            child: false,
        }
    }

    pub fn clamp_to(&mut self, now: i64) {
        self.started_ms = self.started_ms.min(now);
        self.last_event_ms = self.last_event_ms.min(now);
        for timestamp in [
            &mut self.last_write_ms,
            &mut self.last_user_ms,
            &mut self.last_turn_end_ms,
            &mut self.pending_tool_since_ms,
            &mut self.approval_since_ms,
            &mut self.assistant_ms,
            &mut self.turn_started_ms,
            &mut self.running_since_ms,
            &mut self.ended_ms,
        ] {
            *timestamp = timestamp.map(|ts| ts.min(now));
        }
    }
}

/// Replay state for one main transcript. Despite its use in live probes, only
/// the numeric/structural state below is serialized into history cursors.
#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct Timeline {
    started: Option<i64>,
    last: Option<i64>,
    user: Option<i64>,
    turn: Option<i64>,
    turn_id: Option<String>,
    running_since: Option<i64>,
    end: Option<i64>,
    await_from: Option<i64>,
    ended: Option<i64>,
    assistant: Option<i64>,
    tools: BTreeMap<String, i64>,
    approval: Option<i64>,
    // The live tail owns an in-memory Timeline. Only it displays per-turn
    // output. History checkpoints use totals() and must not rewrite every
    // response ID in a long turn on each incremental sync.
    #[serde(skip)]
    responses: BTreeMap<String, u64>,
    #[serde(skip)]
    token_total: Option<u64>,
    #[serde(skip)]
    output: u64,
    busy: u64,
    awaiting: u64,
    has_boundaries: bool,
    inference: bool,
}

impl Timeline {
    /// The cursor structs serialize their turn state first. Checking this
    /// prefix keeps unchanged pre- and post-B16 files cheap to distinguish.
    pub(crate) fn needs_backfill(cursor: Option<&FileCursor>) -> bool {
        cursor
            .and_then(|cursor| cursor.parser_state.as_deref())
            .is_some_and(|state| {
                !state.starts_with("{\"turns\":")
                    && !(state.starts_with("{\"responses\":") && state.contains(",\"turns\":{"))
                    && crate::common::has_parser_state(state)
            })
    }

    pub(crate) fn update(
        &mut self,
        harness: Harness,
        path: &Path,
        backfill: bool,
        read: &crate::common::NewLines,
    ) -> std::io::Result<()> {
        if backfill && !read.reset {
            for record in records_through(path, read.cursor.byte_offset)? {
                self.observe(harness, &record?);
            }
        } else {
            self.observe_lines(harness, &read.lines);
        }
        Ok(())
    }

    pub(crate) fn observe_lines(&mut self, harness: Harness, lines: &[String]) {
        for line in lines {
            if let Ok(record) = serde_json::from_str::<Value>(line) {
                self.observe(harness, &record);
            }
        }
    }

    pub(crate) fn observe(&mut self, harness: Harness, record: &Value) {
        let Some((time, marker)) = markers::classify(harness, record) else {
            return;
        };
        self.apply(time, marker);
    }

    pub(crate) fn apply(&mut self, time: i64, marker: Marker<'_>) {
        self.started = Some(self.started.map_or(time, |started| started.min(time)));
        let previous = self.last.unwrap_or(time);
        // A late projection can revise tokens and tool state but cannot move
        // the activity clock backwards.
        let time = time.max(previous);
        if (!self.tools.is_empty() && time.saturating_sub(previous) >= 15_000)
            || (matches!(&marker, Marker::ApprovalResolved | Marker::Results(_))
                && self.approval.is_some())
            || (self.inference && time.saturating_sub(previous) >= 120_000)
        {
            self.running_since = Some(time);
        }
        self.last = Some(time);
        match marker {
            Marker::Metadata | Marker::Activity => {}
            Marker::Prompt => {
                self.has_boundaries = true;
                self.close_previous_assistant(time);
                if let Some(wait) = self.await_from.take().and_then(|end| time.checked_sub(end)) {
                    if wait <= MAX_WAIT_MS {
                        self.awaiting = self.awaiting.saturating_add(wait as u64);
                    }
                }
                // Codex and Copilot can log the explicit start before the prompt.
                if self.turn_id.is_none() {
                    self.start(time, None, false);
                }
                self.user = Some(time);
            }
            Marker::Start(id) => {
                self.has_boundaries = true;
                self.start(time, id, true);
            }
            Marker::End(id) => {
                if id.is_none() || self.turn_id.is_none() || id == self.turn_id.as_deref() {
                    self.close(time);
                }
            }
            Marker::Assistant {
                response,
                tokens,
                tools,
                final_message,
                inference,
            } => {
                self.assistant = Some(time);
                self.inference = inference;
                self.add_tools(tools, time);
                if let Some(tokens) = tokens {
                    self.add_output(response, tokens);
                }
                if final_message {
                    self.close(time);
                }
            }
            Marker::Tool(id) => {
                self.assistant = None;
                self.inference = false;
                self.tools.entry(id.to_owned()).or_insert(time);
            }
            Marker::Results(ids) => {
                self.assistant = None;
                self.approval = None;
                self.inference = false;
                for id in ids {
                    self.tools.remove(id);
                }
                // A result can be the first record in a bounded tail.
                if self.turn.is_none() && self.end.is_none() {
                    self.turn = Some(time);
                }
            }
            Marker::Approval => self.approval = Some(time),
            Marker::ApprovalResolved => self.approval = None,
            Marker::Tokens { total, last } => {
                let delta = total
                    .zip(self.token_total)
                    .filter(|(new, old)| new >= old)
                    .map_or(last.unwrap_or_default(), |(new, old)| new - old);
                self.output = self.output.saturating_add(delta);
                if total.is_some() {
                    self.token_total = total;
                }
            }
            Marker::SessionEnd => {
                self.close(time);
                self.ended = Some(time);
            }
        }
    }

    fn start(&mut self, time: i64, id: Option<&str>, explicit: bool) {
        if id.is_some() && id == self.turn_id.as_deref() {
            return;
        }
        self.close_previous_assistant(time);
        if explicit && self.turn.is_some() && self.turn_id.is_none() && self.user == self.turn {
            self.turn_id = id.map(str::to_owned);
            return;
        }
        self.clear_turn();
        self.turn = Some(time);
        self.running_since = Some(time);
        self.turn_id = id.map(str::to_owned);
        self.ended = None;
    }

    fn close_previous_assistant(&mut self, next: i64) {
        if let Some(assistant) = self.assistant.filter(|&ts| {
            self.inference && self.turn.is_some() && self.tools.is_empty() && next > ts
        }) {
            self.close(assistant);
        }
    }

    fn close(&mut self, time: i64) {
        if let Some(start) = self.turn {
            self.has_boundaries = true;
            self.busy = self
                .busy
                .saturating_add(time.saturating_sub(start).max(0) as u64);
        }
        // An end can be the only visible marker in a tail; duplicate ends
        // should leave when the wait began unchanged.
        if self.turn.is_some() || self.end.is_none() {
            self.end = Some(time);
            self.await_from = Some(time);
        }
        self.clear_turn();
    }

    fn clear_turn(&mut self) {
        self.turn = None;
        self.running_since = None;
        self.turn_id = None;
        self.tools.clear();
        self.approval = None;
        self.assistant = None;
        self.inference = false;
        self.responses.clear();
        self.output = 0;
    }

    fn add_tools(&mut self, ids: Vec<&str>, time: i64) {
        for id in ids {
            self.tools.entry(id.to_owned()).or_insert(time);
        }
    }

    fn add_output(&mut self, id: Option<&str>, tokens: u64) {
        let previous = id.map_or(0, |id| {
            self.responses.insert(id.to_owned(), tokens).unwrap_or(0)
        });
        self.output = self.output.saturating_sub(previous).saturating_add(tokens);
    }

    pub(crate) fn totals(&self) -> Option<(u64, u64)> {
        let inferred = if self.inference && self.tools.is_empty() {
            self.assistant
                .zip(self.turn)
                .map_or(0, |(end, start)| end.saturating_sub(start).max(0) as u64)
        } else {
            0
        };
        self.has_boundaries
            .then_some((self.busy.saturating_add(inferred), self.awaiting))
    }

    fn fill(&self, probe: &mut Probe) {
        probe.last_user_ms = self.user;
        probe.last_turn_end_ms = self.end;
        probe.pending_tool_since_ms = self.tools.values().copied().min();
        probe.approval_since_ms = self.approval;
        probe.assistant_ms = self.assistant.filter(|_| self.inference);
        probe.turn_started_ms = self.turn;
        probe.running_since_ms = self.running_since;
        probe.turn_output_tokens = self.output;
        probe.ended_ms = self.ended;
    }
}

pub(crate) enum Marker<'a> {
    Metadata,
    Activity,
    Prompt,
    Start(Option<&'a str>),
    End(Option<&'a str>),
    Assistant {
        response: Option<&'a str>,
        tokens: Option<u64>,
        tools: Vec<&'a str>,
        final_message: bool,
        inference: bool,
    },
    Tool(&'a str),
    Results(Vec<&'a str>),
    Approval,
    ApprovalResolved,
    Tokens {
        total: Option<u64>,
        last: Option<u64>,
    },
    SessionEnd,
}

/// Read complete JSONL records within the byte budget. A partial last record
/// is tried as JSON too, for exporters that omit their final newline.
fn tail(
    path: &Path,
    checkpoint: Option<(u64, u64)>,
) -> std::io::Result<(u64, Vec<u8>, Option<usize>)> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    if let Some((offset, fingerprint)) =
        checkpoint.filter(|(offset, _)| *offset > 0 && *offset <= len)
    {
        let anchor = offset.min(256);
        let resume = offset - anchor;
        if resume >= start {
            file.seek(SeekFrom::Start(resume))?;
            let mut bytes = Vec::with_capacity((len - resume) as usize);
            (&mut file).take(len - resume).read_to_end(&mut bytes)?;
            if bytes
                .get(..anchor as usize)
                .is_some_and(|bytes| crate::common::fnv1a64(bytes) == fingerprint)
            {
                return Ok((resume, bytes, Some(anchor as usize)));
            }
            if resume == start {
                return Ok((start, bytes, None));
            }
        }
    }
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity((len - start) as usize);
    file.take(TAIL_BYTES).read_to_end(&mut bytes)?;
    Ok((start, bytes, None))
}

pub(crate) fn records_through(
    path: &Path,
    offset: u64,
) -> std::io::Result<impl Iterator<Item = std::io::Result<Value>>> {
    let deadline = Instant::now() + crate::common::FILE_BUDGET;
    let file = crate::common::open_transcript(|| std::fs::File::open(path))?;
    let mut remaining = offset;
    let mut reader = BufReader::new(file.take(offset));
    let mut line = crate::common::RecordBuffer::default();
    let mut done = false;
    Ok(std::iter::from_fn(move || {
        if done {
            return None;
        }
        loop {
            if let Err(error) = crate::common::check(deadline) {
                done = true;
                return Some(Err(error));
            }
            let refill = reader.buffer().is_empty().then(Instant::now);
            let bytes = match reader.fill_buf() {
                Ok([]) if remaining == 0 => return None,
                Ok([]) => {
                    done = true;
                    return Some(Err(std::io::ErrorKind::UnexpectedEof.into()));
                }
                Ok(bytes) => bytes,
                Err(error) => {
                    done = true;
                    return Some(Err(error));
                }
            };
            if let Some(start) = refill {
                crate::common::record(|t| {
                    t.read += start.elapsed();
                    t.bytes += bytes.len() as u64;
                });
            }
            let end = bytes.iter().position(|&byte| byte == b'\n');
            line.push(&bytes[..end.unwrap_or(bytes.len())]);
            let consumed = end.map_or(bytes.len(), |end| end + 1);
            reader.consume(consumed);
            remaining -= consumed as u64;
            if end.is_some() || remaining == 0 {
                let (record, _) = line.finish();
                let value = record.and_then(|line| serde_json::from_slice(line).ok());
                line.clear();
                if let Some(value) = value {
                    return Some(Ok(value));
                }
            }
        }
    }))
}
