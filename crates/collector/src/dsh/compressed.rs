// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokencup_model::{CaptureBatch, FileCursor, UsageEvent};
use zstd::stream::raw::{DParameter, Decoder, Operation};

use super::parser;
use crate::common::{
    admit, check, fnv1a64, note_oversized_records, read_range, retry_at, Change, RecordBuffer,
    Revision, BATCH_BYTES, FILE_BUDGET, FINGERPRINT_WINDOW,
};

const PENDING_LIMIT: usize = 2;

#[derive(Default)]
pub(super) struct Replay(Mutex<BTreeMap<PathBuf, Pending>>);

struct Pending {
    revision: Revision,
    decoder: Decoder<'static>,
    offset: u64,
    fingerprint: u64,
    committed: u64,
    needs_more: bool,
    tail: RecordBuffer,
    state: parser::State,
    events: Vec<UsageEvent>,
    capture: CaptureBatch,
    counts: (usize, usize),
}

impl Pending {
    fn new(revision: Revision, start: u64, state: &parser::State) -> io::Result<Self> {
        let mut decoder = Decoder::new()?;
        decoder.set_parameter(DParameter::WindowLogMax(27))?;
        Ok(Self {
            revision,
            decoder,
            offset: start,
            fingerprint: 0,
            committed: start,
            needs_more: false,
            tail: RecordBuffer::default(),
            state: state.clone(),
            events: Vec::new(),
            capture: CaptureBatch::default(),
            counts: (0, 0),
        })
    }

    fn records(&mut self, bytes: &[u8], fallback: Option<&str>) {
        let mut lines = bytes.split(|&byte| byte == b'\n').peekable();
        while let Some(part) = lines.next() {
            self.tail.push(part);
            if lines.peek().is_some() {
                let (record, oversized) = self.tail.finish();
                if let Some(record) = record {
                    self.events
                        .extend(self.state.line(record, fallback, &mut self.capture));
                }
                self.counts.0 += usize::from(oversized);
                self.counts.1 += usize::from(oversized && record.is_none());
                self.tail.clear();
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
struct CompressedCursor<T> {
    modified_ns: u128,
    observed_len: u64,
    state: T,
}

type Batch = (FileCursor, parser::State, Vec<UsageEvent>, CaptureBatch);

impl Replay {
    pub(super) fn prune(&self) {
        if let Ok(mut cache) = self.0.lock() {
            cache.retain(|path, _| path.is_file());
        }
    }

    pub(super) fn batch(
        &self,
        path: &Path,
        key: String,
        previous: Option<&FileCursor>,
        fallback: Option<&str>,
    ) -> io::Result<Option<Batch>> {
        let deadline = Instant::now() + FILE_BUDGET;
        let revision = Revision::read(path)?;
        let modified = revision
            .modified
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let saved = previous.and_then(|cursor| {
            serde_json::from_str::<CompressedCursor<parser::State>>(cursor.parser_state.as_deref()?)
                .ok()
                .map(|data| (cursor, data))
        });
        if saved.as_ref().is_some_and(|(_, saved)| {
            saved.modified_ns == modified.as_nanos() && saved.observed_len == revision.len
        }) || !admit(path, Change(revision, None))
        {
            return Ok(None);
        }
        let mut cache = self
            .0
            .lock()
            .map_err(|_| io::Error::other("compressed replay unavailable"))?;
        let saved = if let Some((cursor, saved)) =
            saved.filter(|(cursor, _)| cursor.byte_offset <= revision.len)
        {
            let offset = cursor.byte_offset;
            if offset == 0 || compressed_fingerprint(path, offset)? == cursor.tail_fingerprint {
                Some((offset, saved.state))
            } else {
                None
            }
        } else {
            None
        };
        let (start, mut state) = saved.unwrap_or_default();
        let cached = cache
            .remove(path)
            .filter(|cached| cached.committed == start && cached.revision.accepts_append(revision));
        if cache.len() == PENDING_LIMIT {
            if let Some(path) = cache
                .iter()
                .find_map(|(path, entry)| (!entry.needs_more).then(|| path.clone()))
            {
                cache.remove(&path);
            } else {
                return Ok(None);
            }
        }
        let mut pending = match cached {
            Some(cached) if compressed_fingerprint(path, cached.offset)? == cached.fingerprint => {
                cached
            }
            _ => Pending::new(revision, start, &state)?,
        };
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(pending.offset))?;
        let pass_start = pending.offset;
        let mut input =
            BufReader::with_capacity(64 * 1024, file.take(revision.len - pending.offset));
        let mut output = [0; 64 * 1024];
        let mut events = Vec::new();
        let mut capture = CaptureBatch {
            reset: start == 0,
            ..CaptureBatch::default()
        };
        let mut counts = (0, 0);
        let mut bytes = 0;
        let mut more = false;
        loop {
            if check(deadline).is_err() {
                more = true;
                break;
            }
            let chunk = pending
                .decoder
                .run_on_buffers(input.fill_buf()?, &mut output)?;
            if chunk.bytes_read == 0 && chunk.bytes_written == 0 {
                break;
            }
            input.consume(chunk.bytes_read);
            pending.offset += chunk.bytes_read as u64;
            bytes += chunk.bytes_written as u64;
            pending.records(&output[..chunk.bytes_written], fallback);
            let at_checkpoint = chunk.remaining == 0 && pending.tail.is_empty();
            if at_checkpoint {
                pending.committed = pending.offset;
                state.clone_from(&pending.state);
                events.append(&mut pending.events);
                capture.turns.append(&mut pending.capture.turns);
                capture.tools.append(&mut pending.capture.tools);
                capture.facts.append(&mut pending.capture.facts);
                counts.0 += pending.counts.0;
                counts.1 += pending.counts.1;
                pending.counts = (0, 0);
            }
            if bytes >= BATCH_BYTES || pending.offset - pass_start >= BATCH_BYTES {
                more = !at_checkpoint || pending.offset < revision.len;
                if more {
                    retry_at(Instant::now());
                }
                break;
            }
        }
        let end = pending.committed;
        let fingerprint = compressed_fingerprint(path, end)?;
        let keep = pending.offset > end;
        if keep {
            pending.fingerprint = compressed_fingerprint(path, pending.offset)?;
        }
        let current = Revision::read(path)?;
        if !revision.accepts_append(current) {
            retry_at(Instant::now());
            return Err(io::Error::other("compressed usage changed during read"));
        }
        if current != revision {
            retry_at(Instant::now());
        }
        if keep {
            pending.revision = revision;
            pending.needs_more = more;
            cache.insert(path.to_owned(), pending);
        }
        note_oversized_records(path, counts.0, counts.1);
        let cursor = FileCursor {
            key,
            byte_offset: end,
            mtime_ms: modified.as_millis() as i64,
            tail_fingerprint: fingerprint,
            parser_state: Some(
                serde_json::to_string(&CompressedCursor {
                    modified_ns: modified.as_nanos(),
                    observed_len: if more { end } else { revision.len },
                    state: &state,
                })
                .map_err(io::Error::other)?,
            ),
        };
        Ok(Some((cursor, state, events, capture)))
    }
}

fn compressed_fingerprint(path: &Path, offset: u64) -> io::Result<u64> {
    let start = offset.saturating_sub(FINGERPRINT_WINDOW);
    Ok(fnv1a64(&read_range(path, start, offset - start)?))
}
