// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use percent_encoding::percent_decode_str;
use prost::Message;
use rusqlite::{types::ValueRef, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use tokencup_model::TokenCounts;
use url::Url;

use super::database::{self, AntigravityReads, ReadError, ReadLimit};
use super::transcript::{model_id, timestamp, user_request};
use super::AntigravityInterrupt;
use crate::common::{estimated_latency, normalize_project_path, truncate_title};

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Summary {
    pub project: Option<String>,
    pub title: Option<String>,
    pub last_active_ms: Option<i64>,
    pub subagent: bool,
}

pub(super) fn summaries(
    path: &Path,
    interrupt: &AntigravityInterrupt,
    reads: &mut AntigravityReads,
) -> Result<BTreeMap<String, Summary>, ReadError> {
    database::read(path, interrupt, reads, read_summaries)
}

fn read_summaries(
    db: &mut Connection,
    limit: &ReadLimit,
) -> Result<BTreeMap<String, Summary>, ReadError> {
    let fields = "SELECT conversation_id, title, workspace_uris, preview, last_modified_time";
    let mut query = match db.prepare(&format!(
        "{fields}, nesting_depth, agent_name FROM conversation_summaries"
    )) {
        Err(error) if schema_gap(&error) => {
            db.prepare(&format!("{fields}, 0, '' FROM conversation_summaries"))?
        }
        result => result?,
    };
    let rows = query.query_map([], |row| {
        let title: Option<String> = row.get(1)?;
        let uris: Option<String> = row.get(2)?;
        let preview: Option<String> = row.get(3)?;
        let modified: Option<String> = row.get(4)?;
        let depth: Option<i64> = row.get(5)?;
        let agent: Option<String> = row.get(6)?;
        Ok((
            row.get(0)?,
            Summary {
                title: title
                    .as_deref()
                    .filter(|title| !title.trim().is_empty())
                    .or_else(|| preview.as_deref().and_then(user_request))
                    .map(|title| truncate_title(title, 120)),
                project: uris
                    .as_deref()
                    .and_then(|uris| serde_json::from_str::<Vec<String>>(uris).ok())
                    .and_then(|uris| uris.iter().find_map(|uri| workspace_path(uri))),
                last_active_ms: modified.as_deref().and_then(timestamp),
                subagent: depth.unwrap_or(0) > 0 || agent.is_some_and(|agent| !agent.is_empty()),
            },
        ))
    })?;
    let mut summaries = BTreeMap::new();
    for row in rows {
        limit.check()?;
        let (id, summary) = row?;
        summaries.insert(id, summary);
    }
    Ok(summaries)
}

pub(super) fn workspace_path(uri: &str) -> Option<String> {
    let url = Url::parse(uri).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    let path = percent_decode_str(url.path()).decode_utf8().ok()?;
    if let Some(host) = url.host_str().filter(|host| *host != "localhost") {
        return normalize_project_path(&format!("//{host}{path}"));
    }
    let path = match path.as_bytes() {
        [b'/', drive, b':', b'/', ..] if drive.is_ascii_alphabetic() => &path[1..],
        _ => path.as_ref(),
    };
    normalize_project_path(path)
}

// Decode only fields used for attribution. These are protobuf payloads in SQLite, not JSON.
#[derive(Clone, PartialEq, Message)]
struct StepMetadata {
    #[prost(message, optional, tag = "1")]
    created: Option<ProtoTime>,
    #[prost(message, optional, tag = "6")]
    first_output: Option<ProtoTime>,
    #[prost(message, optional, tag = "7")]
    completed: Option<ProtoTime>,
    #[prost(message, optional, tag = "9")]
    usage: Option<StepUsage>,
    #[prost(message, optional, tag = "20")]
    generation: Option<GenerationReference>,
}

#[derive(Clone, PartialEq, Message)]
struct GenerationReference {
    #[prost(uint64, tag = "3")]
    index: u64,
    #[prost(string, tag = "4")]
    source_session: String,
}

#[derive(Clone, PartialEq, Message)]
struct StepUsage {
    #[prost(uint32, tag = "2")]
    input: u32,
    #[prost(uint32, tag = "3")]
    billed_output: u32,
    #[prost(uint32, tag = "4")]
    cache_write: u32,
    #[prost(uint32, tag = "5")]
    cache_read: u32,
    #[prost(uint32, tag = "9")]
    thinking: u32,
    #[prost(uint32, optional, tag = "10")]
    response_output: Option<u32>,
}

#[derive(Clone, PartialEq, Message)]
struct ProtoTime {
    #[prost(int64, tag = "1")]
    seconds: i64,
    #[prost(int32, tag = "2")]
    nanos: i32,
}

impl ProtoTime {
    fn millis(&self) -> Option<i64> {
        if self.seconds < 0 || !(0..1_000_000_000).contains(&self.nanos) {
            return None;
        }
        self.seconds
            .checked_mul(1000)?
            .checked_add(i64::from(self.nanos) / 1_000_000)
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Generation {
    pub model: Option<String>,
    pub latency_ms: Option<i64>,
    pub ttft_ms: Option<i64>,
    pub timing_estimated: bool,
}

pub(super) fn orchestrator_target(model: &str) -> Option<&'static str> {
    match model {
        "gemini-pro-orchestrator" => Some("gemini-4-carbon"),
        "gemini-pro-orchestrator-argon" | "gemini-pro-orchestrator-g1-pro" => {
            Some("gemini-4-argon")
        }
        "gemini-pro-orchestrator-neon" => Some("gemini-4-neon"),
        "gemini-flash-worker-agy" => Some("gemini-4-hydrogen"),
        _ => None,
    }
}

pub(super) fn is_mode(model: &str) -> bool {
    orchestrator_target(model).is_some()
        || matches!(
            model,
            "orchestrator-carbon" | "orchestrator-argon" | "orchestrator-neon"
        )
}

fn generation(
    reader: &mut (impl Read + Seek),
    length: u64,
    limit: &ReadLimit,
) -> Result<Generation, ReadError> {
    while let Some((tag, end)) = next_delimited_field(reader, length, limit)? {
        if tag == 1 {
            return generation_response(reader, end, limit);
        }
        reader.seek(SeekFrom::Start(end))?;
    }
    Ok(Generation::default())
}

fn generation_response(
    reader: &mut (impl Read + Seek),
    end: u64,
    limit: &ReadLimit,
) -> Result<Generation, ReadError> {
    let mut base = None;
    let mut tier = None;
    let mut ttft_ms = None;
    let mut streaming_ms = None;
    let mut buffer = [0u8; 4096];
    while let Some((tag, field_end)) = next_delimited_field(reader, end, limit)? {
        let size = (field_end - reader.stream_position()?) as usize;
        if matches!(tag, 11 | 12 | 19 | 21) && size <= buffer.len() {
            let bytes = &mut buffer[..size];
            reader.read_exact(bytes)?;
            match tag {
                11 => {
                    ttft_ms = ProtoTime::decode(&*bytes)
                        .ok()
                        .and_then(|time| time.millis())
                }
                12 => {
                    streaming_ms = ProtoTime::decode(&*bytes)
                        .ok()
                        .and_then(|time| time.millis())
                }
                19 => base = std::str::from_utf8(bytes).ok().and_then(model_id),
                21 => tier = std::str::from_utf8(bytes).ok().and_then(model_id),
                _ => {}
            }
        } else {
            reader.seek(SeekFrom::Start(field_end))?;
        }
    }
    let target = base.as_deref().and_then(orchestrator_target);
    let model = tier
        .filter(|tier| target.is_none() || (!is_mode(tier) && tier != "gemini-flash"))
        .or_else(|| target.map(str::to_owned))
        .or(base);
    let latency_ms = ttft_ms
        .zip(streaming_ms)
        .and_then(|(first, stream)| first.checked_add(stream))
        .filter(|ms| *ms > 0);
    Ok(Generation {
        model,
        latency_ms,
        ttft_ms,
        timing_estimated: false,
    })
}

// Skip unrelated protobuf fields in place. A generation can contain hundreds of
// megabytes of request/response content, even though its timing and model are small.
fn next_delimited_field(
    reader: &mut (impl Read + Seek),
    message_end: u64,
    limit: &ReadLimit,
) -> Result<Option<(u64, u64)>, ReadError> {
    while reader.stream_position()? < message_end {
        limit.check()?;
        let key = varint(reader)?;
        if key < 8 {
            return Err(io::Error::from(io::ErrorKind::InvalidData).into());
        }
        let len = match key & 7 {
            0 => {
                varint(reader)?;
                0
            }
            1 => 8,
            2 => varint(reader)?,
            5 => 4,
            _ => return Err(io::Error::from(io::ErrorKind::InvalidData).into()),
        };
        let end = reader
            .stream_position()?
            .checked_add(len)
            .filter(|&end| end <= message_end)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
        if key & 7 == 2 {
            return Ok(Some((key >> 3, end)));
        }
        if len > 0 {
            reader.seek(SeekFrom::Start(end))?;
        }
    }
    Ok(None)
}

fn varint(reader: &mut impl Read) -> io::Result<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let mut byte = [0];
        reader.read_exact(&mut byte)?;
        if shift == 63 && byte[0] > 1 {
            break;
        }
        value |= u64::from(byte[0] & 0x7f) << shift;
        if byte[0] < 0x80 {
            return Ok(value);
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct NativeStep {
    pub created_ms: Option<i64>,
    pub completed_ms: Option<i64>,
    pub tokens: Option<TokenCounts>,
    pub generation: Generation,
    /// Copied from another conversation when this one was forked. Its usage
    /// belongs to the conversation it came from.
    #[serde(default)]
    pub foreign: bool,
}

const RECENT_STEPS: usize = 8;
/// Native reads that look again for a finished step's missing generation record.
const GENERATION_ATTEMPTS: u8 = 8;
/// Finished steps still waiting for their generation record, at most.
const GENERATION_PENDING: usize = 64;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Cursor {
    recent: VecDeque<i64>,
    unfinished: BTreeSet<i64>,
    exported: BTreeSet<i64>,
    /// Finished steps whose generation record (model, timing) was missing, with the
    /// number of reads that looked for it.
    #[serde(default)]
    generation_pending: BTreeMap<i64, u8>,
    pub steps: BTreeMap<u64, NativeStep>,
    pub started_ms: Option<i64>,
    pub more: bool,
}

impl Cursor {
    pub(super) fn has_new_exports(&self, exported: &BTreeSet<i64>) -> bool {
        !exported.is_subset(&self.exported)
    }

    /// The last native step read, if any.
    pub(super) fn frontier(&self) -> Option<u64> {
        self.recent.back().and_then(|&idx| u64::try_from(idx).ok())
    }
}

/// A step from another conversation: its source session is a UUID other than this
/// conversation's. Anything that is not a UUID counts as local.
pub(super) fn is_foreign(session: &str, source: &str) -> bool {
    uuid(source).is_some_and(|origin| uuid(session) != Some(origin))
}

/// Parses a UUID in the forms Antigravity and the `uuid` crate accept: hyphenated,
/// simple, braced or `urn:uuid:`.
fn uuid(text: &str) -> Option<u128> {
    let text = text.trim();
    let text = text
        .strip_prefix("urn:uuid:")
        .or_else(|| text.strip_prefix('{')?.strip_suffix('}'))
        .unwrap_or(text);
    let hex: Vec<u8> = match text.len() {
        32 => text.bytes().collect(),
        36 => {
            let bytes = text.as_bytes();
            if [8, 13, 18, 23].iter().any(|&at| bytes[at] != b'-') {
                return None;
            }
            bytes.iter().copied().filter(|&byte| byte != b'-').collect()
        }
        _ => return None,
    };
    if hex.len() != 32 || !hex.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    u128::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()
}

/// Read the conversation's planner steps from `cursor` on. With `forks`, first check
/// which exported steps a fork copied; the full read runs only once that check is
/// done and time is left, and `None` says it did not run. The check keeps its progress
/// in `forks` even when the read fails.
pub(super) fn planner_steps(
    path: &Path,
    interrupt: &AntigravityInterrupt,
    reads: &mut AntigravityReads,
    session: &str,
    cursor: &mut Cursor,
    exported: BTreeSet<i64>,
    forks: Option<&mut ForkCheck>,
) -> Result<Option<BTreeSet<u64>>, ReadError> {
    database::read(path, interrupt, reads, |db, limit| {
        let transaction = db.transaction()?;
        if let Some(forks) = forks {
            forks.scan(&transaction, limit, session)?;
            if !forks.done() || limit.nearing_deadline() {
                return Ok(None);
            }
        }
        let planner = Planner {
            db: &transaction,
            limit,
            session,
            exported: &exported,
        };
        let changed = planner.read(cursor)?;
        cursor.exported = exported;
        Ok(Some(changed))
    })
}

/// A light check of which planner steps a fork copied from another conversation. It
/// reads only the small step metadata, never generation records, so it covers a long
/// conversation in one or a few slices while the full read takes many.
#[derive(Debug)]
pub(super) struct ForkCheck {
    /// Planner steps up to this index have been checked.
    pub through: i64,
    /// The last planner step to check.
    pub target: i64,
    /// Copied steps found.
    pub foreign: BTreeSet<u64>,
}

impl ForkCheck {
    pub(super) fn new(through: i64, target: i64) -> Self {
        Self {
            through,
            target,
            foreign: BTreeSet::new(),
        }
    }

    pub(super) fn done(&self) -> bool {
        self.through >= self.target
    }

    fn scan(&mut self, db: &Connection, limit: &ReadLimit, session: &str) -> Result<(), ReadError> {
        if self.done() {
            return Ok(());
        }
        let mut query = match db.prepare(
            "SELECT idx, metadata FROM steps WHERE step_type=15 AND idx>?1 AND idx<=?2 ORDER BY idx",
        ) {
            Err(error) if schema_gap(&error) => {
                self.through = self.target;
                return Ok(());
            }
            result => result?,
        };
        let mut rows = query.query([self.through, self.target])?;
        let mut read = 0;
        while let Some(row) = rows.next()? {
            read += 1;
            limit.check()?;
            let idx: i64 = row.get(0)?;
            let foreign = match row.get_ref(1)? {
                ValueRef::Blob(data) => StepMetadata::decode(data)
                    .ok()
                    .and_then(|metadata| metadata.generation)
                    .is_some_and(|reference| is_foreign(session, &reference.source_session)),
                _ => false,
            };
            if foreign {
                if let Ok(index) = u64::try_from(idx) {
                    self.foreign.insert(index);
                }
            }
            self.through = idx;
            if limit.nearing_deadline() || slice_ends(read, true) {
                return Ok(());
            }
        }
        self.through = self.target;
        Ok(())
    }
}

#[cfg(test)]
thread_local! {
    /// Rows per slice of the full read and of the fork check, so tests can make a
    /// small database take as many slices as a long conversation does.
    pub(super) static SLICE_ROWS: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((usize::MAX, usize::MAX)) };
}

#[cfg(test)]
fn slice_ends(read: usize, fork_check: bool) -> bool {
    let (full, check) = SLICE_ROWS.with(std::cell::Cell::get);
    read >= if fork_check { check } else { full }
}

#[cfg(not(test))]
fn slice_ends(_: usize, _: bool) -> bool {
    false
}

struct Planner<'a> {
    db: &'a Connection,
    limit: &'a ReadLimit,
    session: &'a str,
    exported: &'a BTreeSet<i64>,
}

impl Planner<'_> {
    fn read(&self, cursor: &mut Cursor) -> Result<BTreeSet<u64>, ReadError> {
        let mut changed = BTreeSet::new();
        let mut new_steps = match self.db.prepare(
            "SELECT idx, status, metadata FROM steps WHERE step_type=15 AND idx>?1 ORDER BY idx",
        ) {
            Err(error) if schema_gap(&error) => {
                cursor.more = false;
                return Ok(changed);
            }
            result => result?,
        };
        let last: i64 = self.db.query_row(
            "SELECT coalesce(max(idx), -1) FROM steps WHERE step_type=15",
            [],
            |row| row.get(0),
        )?;
        let mut frontier = cursor.recent.back().copied().unwrap_or(-1);
        if last < frontier {
            changed.extend(cursor.steps.keys().copied());
            *cursor = Cursor::default();
            frontier = -1;
        }

        // Native steps have no revision time. Revisit unfinished steps, the recent
        // tail and finished steps without a generation record for in-place
        // completion and late generation metadata.
        let mut revisit = cursor.unfinished.clone();
        revisit.extend(cursor.recent.iter().copied());
        revisit.extend(cursor.generation_pending.keys().copied());
        revisit.extend(
            self.exported
                .difference(&cursor.exported)
                .copied()
                .filter(|&idx| idx <= frontier),
        );
        if !revisit.is_empty() {
            let mut by_index = self
                .db
                .prepare("SELECT idx, status, metadata FROM steps WHERE step_type=15 AND idx=?1")?;
            for idx in revisit {
                self.limit.check()?;
                let mut rows = by_index.query([idx])?;
                match rows.next()? {
                    Some(row) => self.capture(row, idx, cursor, &mut changed)?,
                    None => {
                        cursor.unfinished.remove(&idx);
                        cursor.generation_pending.remove(&idx);
                        if cursor.steps.remove(&(idx as u64)).is_some() {
                            changed.insert(idx as u64);
                        }
                    }
                }
            }
        }

        let mut rows = new_steps.query([frontier])?;
        let mut read = 0;
        while let Some(row) = rows.next()? {
            read += 1;
            let idx = row.get(0)?;
            self.capture(row, idx, cursor, &mut changed)?;
            cursor.recent.push_back(idx);
            if cursor.recent.len() > RECENT_STEPS {
                cursor.recent.pop_front();
            }
            frontier = idx;
            // A successful slice can advance the cursor before the hard deadline.
            // An interrupted slice is discarded by the caller as a unit.
            if self.limit.nearing_deadline() || slice_ends(read, false) {
                break;
            }
        }
        cursor.more = frontier < last;
        Ok(changed)
    }

    fn capture(
        &self,
        row: &Row<'_>,
        idx: i64,
        cursor: &mut Cursor,
        changed: &mut BTreeSet<u64>,
    ) -> Result<(), ReadError> {
        self.limit.check()?;
        let status: i64 = row.get(1)?;
        // Finished and terminal failure statuses do not need indefinite revisits.
        if matches!(status, 3 | 5 | 6 | 7) {
            cursor.unfinished.remove(&idx);
        } else {
            cursor.unfinished.insert(idx);
        }
        let index = idx as u64;
        let exported = self.exported.contains(&idx);
        let metadata = match row.get_ref(2)? {
            ValueRef::Blob(data) => StepMetadata::decode(data).ok(),
            _ => None,
        };
        if let Some(start) = metadata
            .as_ref()
            .and_then(|metadata| metadata.created.as_ref())
            .and_then(ProtoTime::millis)
            .filter(|&ms| ms > 0)
        {
            cursor.started_ms = Some(cursor.started_ms.map_or(start, |old| old.min(start)));
        }
        let mut awaiting_generation = false;
        let data = if let Some(metadata) =
            metadata.filter(|meta| exported || (status == 3 && meta.usage.is_some()))
        {
            let (step, missing) = self.decode(metadata, status)?;
            awaiting_generation = missing && status == 3;
            (step.tokens.is_some() || exported).then_some(step)
        } else {
            None
        };
        // A generation record can be written after its step finished. Look again on
        // later reads, a bounded number of times.
        if awaiting_generation && data.is_some() {
            let attempts = cursor.generation_pending.entry(idx).or_default();
            *attempts += 1;
            if *attempts >= GENERATION_ATTEMPTS {
                cursor.generation_pending.remove(&idx);
            }
            while cursor.generation_pending.len() > GENERATION_PENDING {
                cursor.generation_pending.pop_first();
            }
        } else {
            cursor.generation_pending.remove(&idx);
        }
        if data.as_ref() != cursor.steps.get(&index) {
            changed.insert(index);
            if let Some(data) = data {
                cursor.steps.insert(index, data);
            } else {
                cursor.steps.remove(&index);
            }
        }
        Ok(())
    }

    /// The step, and whether its generation record was expected but not found.
    fn decode(&self, metadata: StepMetadata, status: i64) -> Result<(NativeStep, bool), ReadError> {
        let reference = metadata.generation;
        let foreign = reference
            .as_ref()
            .is_some_and(|reference| is_foreign(self.session, &reference.source_session));
        let local = !foreign;
        let (mut generation, missing) = match reference.filter(|_| local) {
            Some(reference) => {
                let generation = generation_at(self.db, reference.index, self.limit)?;
                let missing = generation.model.is_none();
                (generation, missing)
            }
            None => (Generation::default(), false),
        };
        let created_ms = metadata
            .created
            .and_then(|time| time.millis())
            .filter(|ms| *ms > 0);
        let completed_ms = metadata
            .completed
            .and_then(|time| time.millis())
            .filter(|&time| created_ms.is_some_and(|start| time >= start));
        let first_output_ms = metadata.first_output.and_then(|time| time.millis());
        if generation.latency_ms.is_none() {
            generation.latency_ms = created_ms
                .zip(completed_ms)
                .and_then(|(start, end)| estimated_latency(start, end));
            generation.timing_estimated = generation.latency_ms.is_some();
        }
        generation.ttft_ms = generation.ttft_ms.or_else(|| {
            let first = first_output_ms?.checked_sub(created_ms?)?;
            (first >= 0 && generation.latency_ms.is_none_or(|latency| first <= latency))
                .then_some(first)
        });
        let tokens = metadata
            .usage
            .filter(|_| status == 3 && local)
            .map(|usage| {
                let reasoning = u64::from(usage.thinking);
                let output = usage
                    .response_output
                    .map_or(u64::from(usage.billed_output), |visible| {
                        u64::from(visible) + reasoning
                    });
                TokenCounts {
                    input: u64::from(usage.input),
                    output,
                    cache_read: u64::from(usage.cache_read),
                    cache_write: u64::from(usage.cache_write),
                    reasoning: reasoning.min(output),
                    ..TokenCounts::default()
                }
            });
        Ok((
            NativeStep {
                created_ms,
                completed_ms,
                tokens,
                generation,
                foreign,
            },
            missing,
        ))
    }
}

fn generation_at(db: &Connection, index: u64, limit: &ReadLimit) -> Result<Generation, ReadError> {
    let Ok(index) = i64::try_from(index) else {
        return Ok(Generation::default());
    };
    let mut query = match db
        .prepare_cached("SELECT rowid FROM gen_metadata WHERE idx=?1 AND typeof(data)='blob'")
    {
        Err(error) if schema_gap(&error) => return Ok(Generation::default()),
        query => query?,
    };
    let Some(rowid) = query.query_row([index], |row| row.get(0)).optional()? else {
        return Ok(Generation::default());
    };
    let blob = db.blob_open("main", "gen_metadata", "data", rowid, true)?;
    let length = blob.len() as u64;
    let mut reader = BufReader::new(blob);
    match generation(&mut reader, length, limit) {
        Err(ReadError::File(error))
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
            ) =>
        {
            Ok(Generation::default())
        }
        result => result,
    }
}

fn schema_gap(error: &rusqlite::Error) -> bool {
    let error = error.to_string();
    error.contains("no such table") || error.contains("no such column")
}

#[cfg(test)]
pub(super) mod tests;
