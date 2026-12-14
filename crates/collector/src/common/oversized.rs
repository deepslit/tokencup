use std::io::{self, Read, Seek, SeekFrom};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use super::{check, BATCH_BYTES};

const INLINE_BYTES: u64 = 64 * 1024;
const MAX_OMISSIONS: usize = 1024;

/// A resumable projection of an oversized JSON record. Checkpoints contain
/// only byte ranges and lexer state, so no transcript text reaches the store.
#[derive(Debug, Default, Deserialize, Serialize)]
pub(super) struct Projection {
    pub(super) scanned: u64,
    pub(super) fingerprint: u64,
    pub(super) head_fingerprint: u64,
    pub(super) snapshot_len: u64,
    state: Token,
    omitted: Vec<(u64, u64)>,
    missing: u64,
    overflow: bool,
}

#[derive(Debug, Default, Deserialize, Serialize)]
enum Token {
    #[default]
    Other,
    String(u64, bool),
    Space(u64),
}

impl Projection {
    pub(super) fn scan(&mut self, bytes: &[u8]) {
        if !self.overflow {
            for (index, &byte) in bytes.iter().enumerate() {
                let offset = self.scanned + index as u64;
                match self.state {
                    Token::String(start, false) if byte == b'"' => {
                        self.omit(start, offset);
                        self.state = Token::Other;
                        continue;
                    }
                    Token::String(start, escaped) => {
                        self.state = Token::String(start, !escaped && byte == b'\\');
                        continue;
                    }
                    Token::Space(start) if !byte.is_ascii_whitespace() => {
                        self.omit(start + 1, offset);
                        self.state = Token::Other;
                    }
                    _ => {}
                }
                if matches!(self.state, Token::Other) {
                    if byte == b'"' {
                        self.state = Token::String(offset + 1, false);
                    } else if byte.is_ascii_whitespace() {
                        self.state = Token::Space(offset);
                    }
                }
            }
        }
        self.scanned += bytes.len() as u64;
    }

    fn omit(&mut self, start: u64, end: u64) {
        if end - start > INLINE_BYTES {
            if self.omitted.len() == MAX_OMISSIONS {
                self.overflow = true;
            } else {
                self.omitted.push((start, end));
                self.missing += end - start;
            }
        }
    }

    pub(super) fn recover(
        &self,
        source: &mut (impl Read + Seek),
        start: u64,
        deadline: Instant,
    ) -> io::Result<Option<String>> {
        let visible_end = match self.state {
            Token::Space(start) if self.scanned - start > INLINE_BYTES => start + 1,
            _ => self.scanned,
        };
        let visible = visible_end.saturating_sub(self.missing);
        if self.overflow || visible > BATCH_BYTES {
            return Ok(None);
        }
        let mut compact = Vec::with_capacity(visible as usize);
        let mut from = 0;
        let mut chunk = [0; 64 * 1024];
        for (hole, end) in self
            .omitted
            .iter()
            .copied()
            .chain([(visible_end, visible_end)])
        {
            if hole < from || end < hole || end > visible_end {
                return Ok(None);
            }
            source.seek(SeekFrom::Start(start + from))?;
            let mut remaining = hole - from;
            while remaining > 0 {
                check(deadline)?;
                let size = remaining.min(chunk.len() as u64) as usize;
                source.read_exact(&mut chunk[..size])?;
                compact.extend_from_slice(&chunk[..size]);
                remaining -= size as u64;
            }
            from = end;
        }
        let bytes = compact.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&compact);
        let line = String::from_utf8_lossy(bytes);
        if serde_json::from_str::<&serde_json::value::RawValue>(&line).is_ok() {
            Ok(Some(line.into_owned()))
        } else {
            Ok(None)
        }
    }
}

/// Split streams without seeking, including zstd frames and numbered chunks.
/// Normal records retain their original bytes. Oversized records retain short
/// JSON strings and structural bytes, the same metadata used by Projection.
#[derive(Default)]
pub(crate) struct RecordBuffer {
    bytes: Vec<u8>,
    compact: Option<Compact>,
}

#[derive(Default)]
struct Compact {
    string: Option<usize>,
    escaped: bool,
    overflow: bool,
}

impl RecordBuffer {
    pub(crate) fn is_empty(&self) -> bool {
        self.bytes.is_empty() && self.compact.is_none()
    }

    pub(crate) fn partial(&self) -> &[u8] {
        if self.compact.as_ref().is_some_and(|state| state.overflow) {
            &[]
        } else {
            &self.bytes
        }
    }

    pub(crate) fn push(&mut self, input: &[u8]) {
        if self.compact.is_none() {
            if (self.bytes.len() + input.len()) as u64 <= BATCH_BYTES {
                self.bytes.extend_from_slice(input);
                return;
            }
            self.compact = Some(Compact::default());
            let original = std::mem::take(&mut self.bytes);
            self.compact_bytes(&original);
        }
        self.compact_bytes(input);
    }

    fn compact_bytes(&mut self, input: &[u8]) {
        let Some(state) = self.compact.as_mut() else {
            return;
        };
        if state.overflow {
            return;
        }
        for &byte in input {
            match state.string {
                Some(start) if !state.escaped && byte == b'"' => {
                    if self.bytes.len() - start >= INLINE_BYTES as usize {
                        self.bytes.truncate(start);
                    }
                    state.string = None;
                }
                Some(start) => {
                    if self.bytes.len() - start < INLINE_BYTES as usize {
                        self.bytes.push(byte);
                    }
                    state.escaped = !state.escaped && byte == b'\\';
                    continue;
                }
                None if byte.is_ascii_whitespace() => {
                    if self.bytes.last() != Some(&b' ') {
                        self.bytes.push(b' ');
                    }
                    continue;
                }
                None if byte == b'"' => state.string = Some(self.bytes.len() + 1),
                None => {}
            }
            if self.bytes.len() as u64 >= BATCH_BYTES {
                state.overflow = true;
                self.bytes.clear();
                return;
            }
            self.bytes.push(byte);
        }
    }

    /// Return the record and whether its original form exceeded 8 MiB.
    pub(crate) fn finish(&mut self) -> (Option<&[u8]>, bool) {
        let oversized = self.compact.take();
        let bytes = self
            .bytes
            .strip_prefix(b"\xef\xbb\xbf")
            .unwrap_or(&self.bytes);
        let valid = oversized.as_ref().is_none_or(|state| {
            !state.overflow && serde_json::from_slice::<&serde_json::value::RawValue>(bytes).is_ok()
        });
        (valid.then_some(bytes), oversized.is_some())
    }

    pub(crate) fn clear(&mut self) {
        self.bytes.clear();
        self.compact = None;
    }
}
