//! Finds the sessions a usage replay has to parse again.
//!
//! Codex: only a tier setting or receipt changes a stored request, and most
//! sessions have none. Pi: only a 1-hour cache write (`cacheWrite1h`) does.
//! Kimi Code: only the model steps of a finished turn (`modelSteps`) do.
//! Searching the raw bytes costs far less than parsing.

use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::path::Path;
use std::time::UNIX_EPOCH;

use memchr::memmem::Finder;
use serde::{Deserialize, Serialize};
use tokencup_model::{FileCursor, Harness, ModelError, ModelResult, ServiceTier, UsageSink};

use super::{cancelled, cursor_key, fnv1a64, open_transcript, read_transcript_bytes};

const CHUNK: usize = 256 * 1024;
/// Work between two checkpoints, where the replay saves and sleeps.
const STEP: u64 = 16 * 1024 * 1024;
/// Longest match carried across a chunk boundary.
const OVERLAP: usize = 128;

/// Saved at byte offset 0, so a later parse of the same file starts clean.
#[derive(Deserialize, Serialize)]
struct Progress {
    tier_scan: u64,
    len: u64,
    /// Hash of the bytes before `tier_scan`, to notice a rewritten file.
    tail: u64,
}

fn io(error: std::io::Error) -> ModelError {
    ModelError::Io(error.to_string())
}

/// Whether the replay must parse this file. `cursor` is the replay's own
/// checkpoint. Scan progress is cleared from it before parsing starts.
pub(crate) fn needs_parse(
    harness: Harness,
    path: &Path,
    cursor: &mut Option<FileCursor>,
    sink: &mut dyn UsageSink,
) -> ModelResult<bool> {
    let mut progress = match cursor.as_ref() {
        // Parsing has started, and only for a file that needs it.
        Some(saved) if saved.byte_offset > 0 => return Ok(true),
        Some(saved) => match saved
            .parser_state
            .as_deref()
            .map(serde_json::from_str::<Progress>)
        {
            Some(Ok(progress)) => Some(progress),
            // An oversized first record is being read in parts.
            Some(Err(_)) => return Ok(true),
            None => None,
        },
        None => None,
    };
    let meta = std::fs::metadata(path).map_err(io)?;
    let len = meta.len();
    let mtime_ms = meta
        .modified()
        .map_err(io)?
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as i64);
    let same_time = cursor.take().is_some_and(|old| old.mtime_ms == mtime_ms);
    if progress
        .as_ref()
        .is_some_and(|p| same_time && p.len == len && p.tier_scan == len)
    {
        return Ok(false);
    }
    let mut file = open_transcript(|| File::open(path)).map_err(io)?;
    if let Some(saved) = &progress {
        if saved.tier_scan > len || tail_hash(&mut file, saved.tier_scan).map_err(io)? != saved.tail
        {
            progress = None;
        }
    }
    let mut at = progress.map_or(0, |progress| progress.tier_scan);
    let needles: &[&str] = match harness {
        Harness::Pi => &["cacheWrite1h\""],
        Harness::Kimi => &["modelSteps\""],
        _ => &["service_tier\"", "serviceTier\""],
    };
    let finders: Vec<Finder<'_>> = needles.iter().map(Finder::new).collect();
    let mut buffer = vec![0; CHUNK + OVERLAP];
    loop {
        let stop = len.min(at + STEP);
        while at < stop {
            // Read the end of the previous chunk again, for a split match.
            let start = at.saturating_sub(OVERLAP as u64);
            let end = stop.min(at + CHUNK as u64);
            let bytes = &mut buffer[..(end - start) as usize];
            file.seek(SeekFrom::Start(start)).map_err(io)?;
            read_transcript_bytes(&mut file, bytes).map_err(io)?;
            if finders.iter().any(|finder| matches(harness, bytes, finder)) {
                return Ok(true);
            }
            at = end;
        }
        let progress = Progress {
            tier_scan: at,
            len,
            tail: tail_hash(&mut file, at).map_err(io)?,
        };
        sink.set_cursor(FileCursor {
            key: cursor_key(harness, path),
            byte_offset: 0,
            mtime_ms,
            // Never equal to a live cursor, so this state is not promoted.
            tail_fingerprint: 1,
            parser_state: Some(
                serde_json::to_string(&progress)
                    .map_err(|_| ModelError::Parse("could not encode tier scan".into()))?,
            ),
        })?;
        if at == len {
            return Ok(false);
        }
        if cancelled() {
            return Err(ModelError::Io("parser replay paused".into()));
        }
    }
}

fn tail_hash(file: &mut File, end: u64) -> std::io::Result<u64> {
    let start = end.saturating_sub(OVERLAP as u64);
    let mut bytes = [0; OVERLAP];
    let bytes = &mut bytes[..(end - start) as usize];
    file.seek(SeekFrom::Start(start))?;
    read_transcript_bytes(file, bytes)?;
    Ok(fnv1a64(bytes))
}

fn matches(harness: Harness, bytes: &[u8], finder: &Finder<'_>) -> bool {
    if matches!(harness, Harness::Pi | Harness::Kimi) {
        // A key, not text: followed by a colon.
        return finder.find_iter(bytes).any(|at| {
            bytes[at + finder.needle().len()..]
                .trim_ascii_start()
                .starts_with(b":")
        });
    }
    names_tier(harness, bytes, finder)
}

/// JSON quoted inside a prompt or tool output has escaped quotes, so it does
/// not match. A false match only costs one extra parse.
fn names_tier(harness: Harness, bytes: &[u8], finder: &Finder<'_>) -> bool {
    finder.find_iter(bytes).any(|at| {
        let rest = bytes[at + finder.needle().len()..].trim_ascii_start();
        let Some(value) = rest.strip_prefix(b":").map(<[u8]>::trim_ascii_start) else {
            return false;
        };
        // Oh My Pi also writes one setting per vendor, and served tiers.
        let omp = harness == Harness::Omp;
        let Some(value) = value.strip_prefix(b"\"") else {
            return omp && value.starts_with(b"{");
        };
        let end = value.iter().position(|byte| *byte == b'"');
        end.and_then(|end| std::str::from_utf8(&value[..end]).ok())
            .is_some_and(|name| {
                ServiceTier::requested(name).is_some()
                    || omp && ServiceTier::from_name(name) == Some(ServiceTier::Flex)
            })
    })
}
