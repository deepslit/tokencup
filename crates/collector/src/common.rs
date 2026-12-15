//! Shared helpers for all log sources: incremental line reading with
//! rewrite detection, path normalization, home-dir resolution.
//!
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.
// (cursor = byte offset + tail fingerprint design)

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

mod control;
mod oversized;
pub(crate) mod tier_scan;

thread_local! {
    static REPLAY_SCOPE: std::cell::Cell<Option<crate::ReplayScope>> = const { std::cell::Cell::new(None) };
}

pub fn with_replay_scope<T>(scope: crate::ReplayScope, operation: impl FnOnce() -> T) -> T {
    struct Restore(Option<crate::ReplayScope>);
    impl Drop for Restore {
        fn drop(&mut self) {
            REPLAY_SCOPE.set(self.0);
        }
    }
    let _restore = Restore(REPLAY_SCOPE.replace(Some(scope)));
    operation()
}

pub(crate) fn capture_only() -> bool {
    REPLAY_SCOPE.get() == Some(crate::ReplayScope::Capture)
}

/// A scoped replay pass (usage or capture), which re-reads retained history.
pub(crate) fn scoped_replay() -> bool {
    REPLAY_SCOPE.get().is_some()
}

pub(crate) fn usage_only() -> bool {
    REPLAY_SCOPE.get() == Some(crate::ReplayScope::Usage)
}

pub(crate) use control::oversized_records as note_oversized_records;
pub(crate) use control::record;
use control::Registration;
pub(crate) use control::{
    admit, antigravity_retry, budget_exceeded, cancelled, check, claude_checkpoint_matches,
    is_parser_replay, remember_claude_checkpoint, retry_at, Change, Revision, FILE_BUDGET,
    READ_INTERVAL,
};
pub use control::{
    cancelled as interrupt_requested, clear_parser_replay_checkpoints, defer_read_pass,
    external_interrupt_requested, has_deferred_reads, pause_current_read_pass, with_parser_replay,
    ReadControl, ReadOutcome, TranscriptTiming,
};
use oversized::Projection;
pub(crate) use oversized::RecordBuffer;
pub(crate) mod database;

pub(crate) const SMALL_FILE_BYTES: u64 = 1024 * 1024 - 1;
pub(crate) const BATCH_BYTES: u64 = 8 * 1024 * 1024;
pub(crate) const LINE_BATCH_BYTES: u64 = 2 * 1024 * 1024;
pub(crate) const MAX_DOCUMENT_BYTES: u64 = 256 * 1024 * 1024;

/// Admit a rewritten input at the appropriate rate for its size.
pub(crate) fn admit_document(path: &Path, revision: Revision, soft_cap: u64) -> bool {
    if revision.len > MAX_DOCUMENT_BYTES {
        control::oversized_document(path);
        false
    } else if revision.len > soft_cap {
        control::admit_large_document(path, revision)
    } else {
        admit(path, Change(revision, None))
    }
}

/// A rewritten document is published only from a complete, stable revision.
pub(crate) fn read_rewritten<T>(
    path: &Path,
    revision: Revision,
    parse: impl FnOnce(Vec<u8>) -> T,
) -> std::io::Result<T> {
    let deadline = Instant::now() + FILE_BUDGET;
    let mut file = File::open(path)?;
    let bytes = read_bytes(&mut file, revision.len, deadline)?;
    let parsed = parse(bytes);
    check(deadline)?;
    if Revision::read(path)? != revision {
        retry_at(Instant::now());
        return Err(std::io::Error::other(
            "collector document changed during read",
        ));
    }
    Ok(parsed)
}

pub(crate) fn read_document(path: &Path, cap: u64) -> std::io::Result<Vec<u8>> {
    let revision = Revision::read(path)?;
    if revision.len > cap {
        return Err(std::io::Error::other(
            "collector document exceeds byte budget",
        ));
    }
    read_rewritten(path, revision, |bytes| bytes)
}

pub(crate) fn read_range(path: &Path, start: u64, size: u64) -> std::io::Result<Vec<u8>> {
    if size > BATCH_BYTES {
        return Err(std::io::Error::other("collector range exceeds byte budget"));
    }
    let deadline = Instant::now() + FILE_BUDGET;
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    read_bytes(&mut file, size, deadline)
}

pub(crate) fn read_small_text(path: &Path) -> std::io::Result<String> {
    String::from_utf8(read_document(path, SMALL_FILE_BYTES)?)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

pub(crate) fn open_transcript(
    open: impl FnOnce() -> std::io::Result<File>,
) -> std::io::Result<File> {
    let started = Instant::now();
    let file = open();
    record(|t| t.open += started.elapsed());
    if file.is_ok() {
        control::transcript_opened();
    }
    file
}

pub(crate) fn read_transcript_bytes(file: &mut File, bytes: &mut [u8]) -> std::io::Result<()> {
    let started = Instant::now();
    let result = file.read_exact(bytes);
    record(|t| {
        t.read += started.elapsed();
        if result.is_ok() {
            t.bytes += bytes.len() as u64;
        }
    });
    result
}

fn read_bytes(file: &mut File, len: u64, deadline: Instant) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(len as usize);
    let mut chunk = [0; 64 * 1024];
    while bytes.len() < len as usize {
        check(deadline)?;
        let size = chunk.len().min(len as usize - bytes.len());
        read_transcript_bytes(file, &mut chunk[..size])?;
        bytes.extend_from_slice(&chunk[..size]);
    }
    check(deadline)?;
    Ok(bytes)
}

use serde::{de::DeserializeOwned, Serialize};
use tokencup_model::{FileCursor, Harness, ModelError, ModelResult, UsageSink};

/// Log gaps longer than ten minutes are too ambiguous to count as generation.
pub(crate) fn estimated_latency(start_ms: i64, end_ms: i64) -> Option<i64> {
    let elapsed = end_ms.checked_sub(start_ms)?;
    (1..=600_000).contains(&elapsed).then_some(elapsed)
}

/// Bytes hashed before the cursor offset to detect rewritten files.
pub const FINGERPRINT_WINDOW: u64 = 4096;

/// Stable 64-bit FNV-1a (std's hasher is not stable across Rust releases,
/// and fingerprints are persisted).
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    fingerprint(bytes.iter())
}

fn fingerprint<'a>(bytes: impl Iterator<Item = &'a u8>) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Cursor key for a file: `<harness>:<absolute path>`.
pub fn cursor_key(harness: Harness, path: &Path) -> String {
    format!("{}:{}", harness.as_str(), path.to_string_lossy())
}

/// Cache the parsed contents of a small metadata sidecar across syncs and restarts.
pub(crate) fn read_sidecar<T: Default + DeserializeOwned + Serialize>(
    harness: Harness,
    path: &Path,
    metadata: &std::fs::Metadata,
    sink: &mut dyn UsageSink,
    parse: impl FnOnce(Vec<u8>) -> ModelResult<T>,
) -> ModelResult<T> {
    let key = cursor_key(harness, path);
    let modified = metadata
        .modified()
        .map_err(|error| ModelError::Io(error.to_string()))?
        .duration_since(UNIX_EPOCH)
        .ok();
    let nanos = modified.map_or(0, |time| time.as_nanos() as u64);
    let cached = sink
        .get_cursor(&key)?
        .filter(|c| c.byte_offset == metadata.len() && c.tail_fingerprint == nanos)
        .and_then(|c| serde_json::from_str(c.parser_state.as_deref()?).ok());
    if let Some(value) = cached {
        return Ok(value);
    }
    let revision = Revision::from_metadata(metadata).map_err(|e| ModelError::Io(e.to_string()))?;
    let value = if admit_document(path, revision, SMALL_FILE_BYTES) {
        read_rewritten(path, revision, parse)
            .map_err(|error| ModelError::Io(error.to_string()))??
    } else if revision.len > MAX_DOCUMENT_BYTES {
        T::default()
    } else {
        return Err(ModelError::Io("collector read deferred".into()));
    };
    sink.set_cursor(FileCursor {
        key,
        byte_offset: metadata.len(),
        mtime_ms: modified.map_or(0, |time| time.as_millis() as i64),
        tail_fingerprint: nanos,
        parser_state: Some(
            serde_json::to_string(&value)
                .map_err(|_| ModelError::Parse("could not encode usage metadata".into()))?,
        ),
    })?;
    Ok(value)
}

/// Outcome of [`read_new_lines`].
#[derive(Debug, Default)]
pub struct NewLines {
    /// Complete lines (without the trailing `\n`/`\r\n`) appended since the cursor.
    pub lines: Vec<String>,
    /// Candidate cursor. Seal it with `into_cursor` after processing the lines.
    pub cursor: FileCursor,
    /// True when the file was rewritten/truncated and reading restarted at 0;
    /// callers must discard `parser_state` from the old cursor.
    pub reset: bool,
    /// True when nothing changed since the cursor (cheap early exit).
    pub unchanged: bool,
    pub(crate) checkpoint: LineCheckpoint,
}

impl NewLines {
    /// Seal the checkpoint after processing any returned lines.
    pub fn into_cursor(self) -> FileCursor {
        line_cursor(self.cursor, self.checkpoint)
    }
}

#[derive(Debug, Default)]
pub(crate) struct LineCheckpoint {
    pub observed_len: u64,
    progress: Option<Projection>,
    head: Option<u64>,
}

impl LineCheckpoint {
    pub(crate) fn read_tail(&self, path: &Path, start: u64) -> std::io::Result<Vec<u8>> {
        if let Some(progress) = &self.progress {
            let deadline = Instant::now() + FILE_BUDGET;
            let mut file = File::open(path)?;
            return Ok(progress
                .recover(&mut file, start, deadline)?
                .map_or_else(Vec::new, String::into_bytes));
        }
        read_range(path, start, self.observed_len - start)
    }
}

// JSONL cursors advance only through complete records. An optional last field
// records the observed length when there is a partial line after the cursor.
const OBSERVED_LEN: &str = "\"_observed_len\":";
const LINE_PROGRESS: &str = "\"_line_progress\":";
const ENCODED_LEN: usize = OBSERVED_LEN.len() + 19; // quotes, 16 hex digits, closing brace

pub(crate) fn has_parser_state(state: &str) -> bool {
    !state.strip_prefix('{').is_some_and(|json| {
        json.starts_with(OBSERVED_LEN)
            || json.starts_with(LINE_PROGRESS)
            || json.starts_with(HEAD_HASH)
    })
}

pub(crate) fn observed_len(cursor: &FileCursor) -> u64 {
    cursor
        .parser_state
        .as_deref()
        .and_then(|state| state.get(state.len().checked_sub(ENCODED_LEN)?..))
        .and_then(|tail| tail.strip_prefix(OBSERVED_LEN))
        .and_then(|value| value.strip_prefix('"')?.strip_suffix("\"}"))
        .and_then(|value| u64::from_str_radix(value, 16).ok())
        .unwrap_or(cursor.byte_offset)
}

fn observed_len_start(raw: &str) -> Option<usize> {
    let start = raw.len().checked_sub(ENCODED_LEN)?;
    raw.get(start..)?.starts_with(OBSERVED_LEN).then_some(start)
}

fn remove_observed_len(state: &mut Option<String>) {
    if let Some(raw) = state {
        if let Some(start) = observed_len_start(raw) {
            if start == 1 {
                *state = None;
            } else {
                raw.truncate(start - 1); // Remove the preceding comma.
                raw.push('}');
            }
        }
    }
}

fn take_line_progress(state: &mut Option<String>) -> Option<Projection> {
    let raw = state.as_mut()?;
    let start = raw.rfind(LINE_PROGRESS)?;
    let progress =
        serde_json::from_str(raw.get(start + LINE_PROGRESS.len()..raw.len() - 1)?).ok()?;
    if start == 1 {
        *state = None;
    } else {
        raw.truncate(start - 1);
        raw.push('}');
    }
    Some(progress)
}

const HEAD_HASH: &str = "\"_head_hash\":";

fn head_hash(raw: &str) -> Option<(usize, u64)> {
    // The last field ends in a brace, or in a comma before the observed length.
    let end = observed_len_start(raw)
        .unwrap_or(raw.len())
        .checked_sub(1)?;
    let start = end.checked_sub(HEAD_HASH.len() + 18)?;
    let hex = raw
        .get(start..end)?
        .strip_prefix(HEAD_HASH)?
        .strip_prefix('"')?
        .strip_suffix('"')?;
    Some((start, u64::from_str_radix(hex, 16).ok()?))
}

fn take_head_hash(state: &mut Option<String>) -> Option<u64> {
    let raw = state.as_mut()?;
    let (start, hash) = head_hash(raw)?;
    if start == 1 {
        *state = None;
    } else {
        raw.truncate(start - 1);
        raw.push('}');
    }
    Some(hash)
}

pub(crate) fn strip_line_metadata(state: &mut Option<String>) {
    remove_observed_len(state);
    take_head_hash(state);
    take_line_progress(state);
}

pub(crate) fn line_cursor(mut cursor: FileCursor, checkpoint: LineCheckpoint) -> FileCursor {
    remove_observed_len(&mut cursor.parser_state);
    take_head_hash(&mut cursor.parser_state);
    take_line_progress(&mut cursor.parser_state);
    if let Some(progress) = checkpoint.progress {
        if let Ok(encoded) = serde_json::to_string(&progress) {
            let state = cursor.parser_state.get_or_insert_with(|| "{}".to_owned());
            state.pop();
            if state.len() > 1 {
                state.push(',');
            }
            use std::fmt::Write as _;
            let _ = write!(state, "{LINE_PROGRESS}{encoded}}}");
        }
    }
    if let Some(head) = checkpoint.head {
        let state = cursor.parser_state.get_or_insert_with(|| "{}".to_owned());
        state.pop();
        if state.len() > 1 {
            state.push(',');
        }
        use std::fmt::Write as _;
        let _ = write!(state, "{HEAD_HASH}\"{head:016x}\"}}");
    }
    let len = checkpoint.observed_len;
    if len > cursor.byte_offset {
        let state = cursor.parser_state.get_or_insert_with(|| "{}".to_owned());
        state.pop();
        if state.len() > 1 {
            state.push(',');
        }
        use std::fmt::Write as _;
        let _ = write!(state, "{OBSERVED_LEN}\"{len:016x}\"}}");
    }
    cursor
}

/// Read complete lines appended to `path` since `prev`.
///
/// * Same size and mtime as the cursor → `unchanged`.
/// * File shorter than the cursor, or the 4 KiB before the cursor no longer
///   hashes to the stored fingerprint → restart from 0 with `reset = true`.
/// * A trailing partial line (no `\n` yet) is left for the next read.
/// * Invalid UTF-8 is replaced lossily; a UTF-8 BOM at offset 0 is skipped.
pub fn read_new_lines(
    harness: Harness,
    path: &Path,
    prev: Option<&FileCursor>,
) -> std::io::Result<NewLines> {
    read_lines(harness, path, prev, false, |path| File::open(path))
}

/// For changed paths already coalesced by the watcher. `read_lines`
/// still enforces the normal budget for cold files, rewrites and big tails.
pub(crate) fn read_watched_lines(
    harness: Harness,
    path: &Path,
    prev: Option<&FileCursor>,
) -> std::io::Result<NewLines> {
    read_lines(harness, path, prev, true, |path| File::open(path))
}

fn read_lines(
    harness: Harness,
    path: &Path,
    prev: Option<&FileCursor>,
    watched: bool,
    open: impl FnOnce(&Path) -> std::io::Result<File>,
) -> std::io::Result<NewLines> {
    let deadline = Instant::now() + FILE_BUDGET;
    let stat = Instant::now();
    let meta = std::fs::metadata(path);
    record(|t| t.metadata += stat.elapsed());
    let meta = meta?;
    let revision = Revision::from_metadata(&meta)?;
    let mtime = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let len = meta.len();
    if let Some(cursor) = prev.filter(|c| c.mtime_ms == mtime && observed_len(c) == len) {
        let mut cursor = cursor.clone();
        remove_observed_len(&mut cursor.parser_state);
        let head = take_head_hash(&mut cursor.parser_state);
        let progress = take_line_progress(&mut cursor.parser_state);
        return Ok(NewLines {
            cursor,
            unchanged: true,
            checkpoint: LineCheckpoint {
                observed_len: len,
                progress,
                head,
            },
            ..NewLines::default()
        });
    }

    // Watch batches already rate-limit small tails. Keep the normal read
    // budget for cold files, rewrites, and large changes.
    let small_tail = watched
        && prev.is_some_and(|cursor| {
            cursor.byte_offset > 0
                && len > observed_len(cursor)
                && len.saturating_sub(cursor.byte_offset) <= LINE_BATCH_BYTES
        });
    if !small_tail && !admit(path, Change(revision, None)) {
        return Err(std::io::Error::other("collector read deferred"));
    }
    let mut file = open_transcript(|| open(path))?;
    let mut tail = [0; FINGERPRINT_WINDOW as usize];
    let mut prefix: &[u8] = &[];
    let mut reset = false;
    let mut start = 0u64;
    let mut parser_state = None;
    if let Some(c) = prev {
        let mut matches = c.byte_offset == 0;
        // A writer can discard an incomplete line without changing any
        // recorded bytes. Compare the consumed boundary, not the prior size.
        if c.byte_offset > 0 && c.byte_offset <= len {
            let tail_start = c.byte_offset.saturating_sub(FINGERPRINT_WINDOW);
            let tail = &mut tail[..(c.byte_offset - tail_start) as usize];
            file.seek(SeekFrom::Start(tail_start))?;
            read_transcript_bytes(&mut file, tail)?;
            matches = fnv1a64(tail) == c.tail_fingerprint;
            if matches {
                // Keep the head sample independent of the append boundary.
                if let Some((_, head)) = c.parser_state.as_deref().and_then(head_hash) {
                    matches =
                        file_fingerprint(&mut file, FINGERPRINT_WINDOW.min(c.byte_offset))? == head;
                }
            }
            if matches {
                prefix = tail;
            }
        }
        if matches {
            start = c.byte_offset;
            parser_state = c.parser_state.clone();
            remove_observed_len(&mut parser_state);
            take_head_hash(&mut parser_state);
        } else {
            reset = c.byte_offset > 0;
        }
    }
    if small_tail && reset && !admit(path, Change(revision, None)) {
        return Err(std::io::Error::other("collector rewrite deferred"));
    }

    let head = |file: &mut File, offset| {
        if offset == 0 {
            Ok(None)
        } else {
            file_fingerprint(file, FINGERPRINT_WINDOW.min(offset)).map(Some)
        }
    };
    let progress = take_line_progress(&mut parser_state);
    let cursor = FileCursor {
        key: cursor_key(harness, path),
        byte_offset: start,
        mtime_ms: mtime,
        tail_fingerprint: if start == 0 { 0 } else { fnv1a64(prefix) },
        parser_state,
    };
    if let Some(progress) = progress {
        let resume = start.saturating_add(progress.scanned);
        let same_snapshot = prev.is_some_and(|cursor| cursor.mtime_ms == mtime);
        if resume <= len
            && (len > progress.snapshot_len || (len == progress.snapshot_len && same_snapshot))
            && file_fingerprint(&mut file, start + FINGERPRINT_WINDOW)? == progress.head_fingerprint
            && file_fingerprint(&mut file, resume)? == progress.fingerprint
        {
            return finish_oversized(path, &mut file, revision, deadline, cursor, reset, progress);
        }
    }
    file.seek(SeekFrom::Start(start))?;
    let mut size = (len - start).min(LINE_BATCH_BYTES);
    let mut buf = read_bytes(&mut file, size, deadline)?;
    if size < len - start && !buf.contains(&b'\n') {
        let end = (len - start).min(BATCH_BYTES + 1);
        buf.extend(read_bytes(&mut file, end - size, deadline)?);
        size = end;
    }
    let stat = Instant::now();
    let current = Revision::read(path);
    record(|t| t.metadata += stat.elapsed());
    let current = current?;
    // An append may extend the snapshot, but a truncation, replacement, or
    // same-size edit must not advance the previous cursor.
    if !revision.accepts_append(current)
        || (current != revision && !unchanged_read_boundary(&mut file, start, prefix, &buf)?)
    {
        retry_at(Instant::now());
        return Err(std::io::Error::other("collector log changed during read"));
    }

    // Only consume up to the last newline. Leave excess for the next pass.
    let consumed = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let more = size < len - start;
    if consumed == 0 && size > BATCH_BYTES {
        let mut progress = Projection::default();
        progress.head_fingerprint = fnv1a64(&buf[..FINGERPRINT_WINDOW as usize]);
        progress.snapshot_len = len;
        for chunk in buf.chunks(64 * 1024) {
            if check(deadline).is_err() {
                break;
            }
            progress.scan(chunk);
        }
        let need_more = progress.scanned < len - start;
        progress.fingerprint = file_fingerprint(&mut file, start + progress.scanned)?;
        if (need_more || current != revision) && Instant::now() < deadline {
            retry_at(Instant::now());
        }
        return Ok(NewLines {
            cursor,
            reset,
            checkpoint: LineCheckpoint {
                observed_len: if need_more { start } else { len },
                progress: Some(progress),
                head: head(&mut file, start)?,
            },
            ..NewLines::default()
        });
    }
    if more || current != revision {
        retry_at(Instant::now());
    }
    let mut body = &buf[..consumed];
    if start == 0 && body.starts_with(&[0xEF, 0xBB, 0xBF]) {
        body = &body[3..];
    }
    let lines = body
        .split(|b| *b == b'\n')
        .filter_map(|l| {
            let l = l.strip_suffix(b"\r").unwrap_or(l);
            if l.iter().all(|b| b.is_ascii_whitespace()) {
                None
            } else {
                Some(String::from_utf8_lossy(l).into_owned())
            }
        })
        .collect();

    let new_offset = start + consumed as u64;
    let fp = if new_offset == 0 {
        0
    } else {
        let suffix = &buf[consumed.saturating_sub(FINGERPRINT_WINDOW as usize)..consumed];
        let prefix = &prefix[prefix
            .len()
            .saturating_sub(FINGERPRINT_WINDOW as usize - suffix.len())..];
        fingerprint(prefix.iter().chain(suffix))
    };
    Ok(NewLines {
        lines,
        cursor: FileCursor {
            byte_offset: new_offset,
            tail_fingerprint: fp,
            ..cursor
        },
        reset,
        unchanged: false,
        checkpoint: LineCheckpoint {
            observed_len: if more { new_offset } else { len },
            progress: None,
            head: head(&mut file, new_offset)?,
        },
    })
}

fn finish_oversized(
    path: &Path,
    file: &mut File,
    revision: Revision,
    deadline: Instant,
    mut cursor: FileCursor,
    reset: bool,
    mut progress: Projection,
) -> std::io::Result<NewLines> {
    let start = cursor.byte_offset;
    let resume = start + progress.scanned;
    let prior_fingerprint = progress.fingerprint;
    let limit = revision.len.min(resume + BATCH_BYTES);
    let mut position = resume;
    let mut chunk = [0; 64 * 1024];
    file.seek(SeekFrom::Start(position))?;
    let mut complete = false;
    while position < limit {
        if check(deadline).is_err() {
            break;
        }
        let size = (limit - position).min(chunk.len() as u64) as usize;
        read_transcript_bytes(file, &mut chunk[..size])?;
        let end = chunk[..size].iter().position(|&byte| byte == b'\n');
        progress.scan(&chunk[..end.unwrap_or(size)]);
        position += end.map_or(size, |end| end + 1) as u64;
        if end.is_some() {
            complete = true;
            break;
        }
    }
    let mut lines = Vec::new();
    if complete {
        match progress.recover(file, start, deadline) {
            Ok(line) => lines.extend(line),
            Err(_) if control::cancelled() || Instant::now() >= deadline => {
                complete = false;
                position -= 1; // Retry the projection at the same newline.
            }
            Err(error) => return Err(error),
        }
    }
    let current = Revision::read(path)?;
    if !revision.accepts_append(current)
        || (current != revision && file_fingerprint(file, resume)? != prior_fingerprint)
    {
        retry_at(Instant::now());
        return Err(std::io::Error::other(
            "collector log changed during oversized read",
        ));
    }
    let fingerprint = file_fingerprint(file, position)?;
    let progress = if complete {
        cursor.byte_offset = position;
        cursor.tail_fingerprint = fingerprint;
        control::oversized_records(path, 1, usize::from(lines.is_empty()));
        None
    } else {
        progress.fingerprint = fingerprint;
        progress.snapshot_len = revision.len;
        Some(progress)
    };
    let more = position < revision.len;
    if (more || current != revision) && !control::cancelled() && Instant::now() < deadline {
        retry_at(Instant::now());
    }
    let head = if cursor.byte_offset == 0 {
        None
    } else {
        Some(file_fingerprint(
            file,
            FINGERPRINT_WINDOW.min(cursor.byte_offset),
        )?)
    };
    Ok(NewLines {
        lines,
        cursor,
        reset,
        unchanged: false,
        checkpoint: LineCheckpoint {
            observed_len: if more { start } else { revision.len },
            progress,
            head,
        },
    })
}

fn file_fingerprint(file: &mut File, offset: u64) -> std::io::Result<u64> {
    let start = offset.saturating_sub(FINGERPRINT_WINDOW);
    let mut tail = [0; FINGERPRINT_WINDOW as usize];
    let bytes = &mut tail[..(offset - start) as usize];
    file.seek(SeekFrom::Start(start))?;
    read_transcript_bytes(file, bytes)?;
    Ok(fnv1a64(bytes))
}

fn unchanged_read_boundary(
    file: &mut File,
    start: u64,
    prefix: &[u8],
    read: &[u8],
) -> std::io::Result<bool> {
    let mut window = [0; FINGERPRINT_WINDOW as usize];
    let head = &read[..read.len().min(window.len())];
    let tail = &read[read.len().saturating_sub(window.len())..];
    for (offset, expected) in [
        (start - prefix.len() as u64, prefix),
        (start, head),
        (start + (read.len() - tail.len()) as u64, tail),
    ] {
        if !expected.is_empty() {
            file.seek(SeekFrom::Start(offset))?;
            let bytes = &mut window[..expected.len()];
            read_transcript_bytes(file, bytes)?;
            if bytes != expected {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Normalize a working directory into a project key: forward slashes, no
/// trailing slash, lower-case Windows drive letter, `\\?\` prefix stripped.
pub fn normalize_project_path(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let s = s.strip_prefix(r"\\?\").unwrap_or(s);
    let mut p = s.replace('\\', "/");
    while p.len() > 1 && p.ends_with('/') && !p.ends_with(":/") {
        p.pop();
    }
    let bytes = p.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        p.replace_range(0..1, &(bytes[0] as char).to_ascii_lowercase().to_string());
    }
    Some(p)
}

/// User home directory (`USERPROFILE` on Windows, `HOME` elsewhere).
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let v = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let v = std::env::var_os("HOME");
    v.map(PathBuf::from)
}

/// `env_var` if set, otherwise `~/<default_rel>`.
pub fn dir_from_env_or_home(env_var: &str, default_rel: &str) -> Option<PathBuf> {
    if let Some(v) = std::env::var_os(env_var) {
        if !v.is_empty() {
            return Some(PathBuf::from(v));
        }
    }
    home_dir().map(|h| h.join(default_rel))
}

/// Truncate to at most `max` chars on a char boundary, adding `…` if cut.
pub fn truncate_title(s: &str, max: usize) -> String {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= max {
        t
    } else {
        let mut out: String = t.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tokencup-common-{}-{}", name, std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir.join("log.jsonl")
    }

    #[test]
    fn incremental_partial_and_rewrite() {
        let p = tmp("inc");
        std::fs::write(&p, b"{\"a\":1}\n{\"a\":2}\n{\"a\":").unwrap();
        let r1 = read_new_lines(Harness::Claude, &p, None).unwrap();
        assert_eq!(r1.lines, vec!["{\"a\":1}", "{\"a\":2}"]);
        assert!(!r1.reset);

        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"3}\r\n").unwrap();
        drop(f);
        let r2 = read_new_lines(Harness::Claude, &p, Some(&r1.cursor)).unwrap();
        assert_eq!(r2.lines, vec!["{\"a\":3}"]);

        let r3 = read_new_lines(Harness::Claude, &p, Some(&r2.cursor)).unwrap();
        assert!(r3.unchanged);

        // Rewrite with different content of greater length -> fingerprint mismatch -> reset.
        std::fs::write(&p, b"{\"b\":1}\n{\"b\":2}\n{\"b\":3}\n{\"b\":4}\n").unwrap();
        let r4 = read_new_lines(Harness::Claude, &p, Some(&r2.cursor)).unwrap();
        assert!(r4.reset);
        assert_eq!(r4.lines.len(), 4);

        // Truncation -> reset.
        std::fs::write(&p, b"{\"c\":1}\n").unwrap();
        let r5 = read_new_lines(Harness::Claude, &p, Some(&r4.cursor)).unwrap();
        assert!(r5.reset);
        assert_eq!(r5.lines, vec!["{\"c\":1}"]);
    }

    #[test]
    fn appended_tail_uses_cursor_and_changed_head_with_same_tail_resets() {
        let path = tmp("head");
        let old = format!("old head\n{}\n", "x".repeat(8192));
        std::fs::write(&path, &old).unwrap();
        let original = read_new_lines(Harness::Codex, &path, None)
            .unwrap()
            .into_cursor();
        let grown = format!("{old}new tail\n");
        std::fs::write(&path, &grown).unwrap();
        let appended = read_new_lines(Harness::Codex, &path, Some(&original)).unwrap();
        assert!(!appended.reset);
        assert_eq!(appended.lines, ["new tail"]);
        let appended = appended.into_cursor();

        std::fs::write(&path, format!("{}extra\n", grown.replacen("old", "new", 1))).unwrap();
        let rewritten = read_new_lines(Harness::Codex, &path, Some(&appended)).unwrap();
        assert!(rewritten.reset);
        assert_eq!(rewritten.lines[0], "new head");
        assert_eq!(rewritten.lines.last().unwrap(), "extra");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn unchanged_restart_skips_open_even_with_a_partial_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.jsonl");
        for bytes in [b"complete\npartial".as_slice(), b"complete\n"] {
            std::fs::write(&path, bytes).unwrap();
            let first = read_new_lines(Harness::Claude, &path, None).unwrap();
            let cursor = line_cursor(first.cursor, first.checkpoint);
            let reopened = read_lines(Harness::Claude, &path, Some(&cursor), false, |_| {
                panic!("unchanged log was opened");
            })
            .unwrap();
            assert!(reopened.unchanged);
            assert!(reopened.lines.is_empty());
            assert_eq!(reopened.cursor.byte_offset, 9);
        }
    }

    #[test]
    fn oversized_partial_resumes_from_persisted_progress_after_append() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.jsonl");
        let mut file = File::create(&path).unwrap();
        file.write_all(b"before\n").unwrap();
        file.set_len(20 * 1024 * 1024 + 7).unwrap();
        let mut previous = None;
        for pass in 0..5 {
            let read = read_new_lines(Harness::Claude, &path, previous.as_ref()).unwrap();
            assert_eq!(read.cursor.byte_offset, 7);
            match pass {
                0 => assert_eq!(read.lines, ["before"]),
                4 => assert!(read.unchanged),
                _ => assert!(read.checkpoint.progress.is_some()),
            }
            previous = Some(read.into_cursor());
        }
        drop(file);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\nafter\n")
            .unwrap();
        let control = ReadControl::default();
        let (read, outcome) =
            control.run(|| read_new_lines(Harness::Claude, &path, previous.as_ref()));
        let read = read.unwrap();
        assert_eq!(read.cursor.byte_offset, 20 * 1024 * 1024 + 8);
        assert_eq!(outcome.oversized_records, 1);
        assert_eq!(outcome.skipped_records, 1);
        assert_eq!(outcome.oversized_record_files, 1);
        let read = read_new_lines(Harness::Claude, &path, Some(&read.into_cursor())).unwrap();
        assert_eq!(read.lines, ["after"]);
    }

    #[test]
    fn truncation_during_read_keeps_checkpoint_and_allows_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.jsonl");
        std::fs::write(&path, b"one\n").unwrap();
        let first = read_new_lines(Harness::Claude, &path, None).unwrap();
        std::fs::write(&path, b"one\ntwo\n").unwrap();
        let result = read_lines(Harness::Claude, &path, Some(&first.cursor), false, |path| {
            let held = File::open(path)?;
            std::fs::write(path, b"")?;
            Ok(held)
        });
        assert!(result.is_err());
        assert_eq!(first.cursor.byte_offset, 4);
        std::fs::write(&path, b"one\ntwo\n").unwrap();
        let next = read_new_lines(Harness::Claude, &path, Some(&first.cursor)).unwrap();
        assert_eq!(next.lines, ["two"]);
        assert!(
            read_new_lines(Harness::Claude, &path, Some(&next.cursor))
                .unwrap()
                .unchanged
        );
    }

    #[test]
    fn physical_changes_get_one_read_and_one_trailing_read() {
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.jsonl");
        let mut cursor = None;
        let control = ReadControl::default();
        let start = Instant::now();
        let mut reads = 0;
        let mut lines = Vec::new();
        let mut trailing = None;
        for index in 0..100 {
            std::thread::sleep(
                (start + Duration::from_millis(index * 100))
                    .saturating_duration_since(Instant::now()),
            );
            let mut writer = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap();
            writeln!(writer, "{index}").unwrap();
            drop(writer);
            let (result, outcome) =
                control.run(|| read_new_lines(Harness::Claude, &path, cursor.as_ref()));
            if let Ok(read) = result {
                cursor = Some(read.cursor);
                lines.extend(read.lines);
                reads += 1;
                trailing = None;
            } else {
                trailing = outcome.retry_at;
                assert!(trailing.is_some());
            }
        }
        assert!((1..=2).contains(&reads));
        if let Some(due) = trailing {
            std::thread::sleep(
                due.saturating_duration_since(Instant::now()) + Duration::from_millis(10),
            );
            let (result, _) =
                control.run(|| read_new_lines(Harness::Claude, &path, cursor.as_ref()));
            lines.extend(result.unwrap().lines);
        }
        assert_eq!(
            lines,
            (0..100).map(|index| index.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn normalizes_paths() {
        assert_eq!(
            normalize_project_path(r"G:\harness\app\").as_deref(),
            Some("g:/harness/app")
        );
        assert_eq!(normalize_project_path(r"\\?\D:\x").as_deref(), Some("d:/x"));
        assert_eq!(
            normalize_project_path("/home/u/p/").as_deref(),
            Some("/home/u/p")
        );
        assert_eq!(normalize_project_path("C:\\").as_deref(), Some("c:/"));
        assert_eq!(normalize_project_path("  ").as_deref(), None);
    }

    #[test]
    fn truncates_titles() {
        assert_eq!(truncate_title("a  b\nc", 10), "a b c");
        assert_eq!(truncate_title("abcdef", 4), "abc…");
    }
}
