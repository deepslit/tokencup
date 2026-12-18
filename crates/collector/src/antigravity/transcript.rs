// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::Instant;

use tokencup_model::{CapturedEdit, CapturedTool, FileCursor, Harness, TokenCounts};

use crate::common::{self, line_cursor, RecordBuffer, Revision};
use chrono::{DateTime, NaiveDateTime};
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Deserialize)]
pub(super) struct Step {
    pub step_index: u64,
    #[serde(rename = "type")]
    pub kind: String,
    pub status: Option<String>,
    pub created_at: Option<Value>,
    pub content: Option<Value>,
    pub model: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_error")]
    #[serde(rename = "error")]
    pub error_kind: Option<tokencup_model::ErrorKind>,
    #[serde(
        default,
        alias = "reasoning_effort",
        alias = "thinking_level",
        deserialize_with = "deserialize_effort"
    )]
    pub effort: Option<String>,
    pub tool_calls: Option<Vec<ToolCall>>,
    pub trigger: Option<String>,
    pub duration_ms: Option<u64>,
    pub workspace_uris: Option<Vec<String>>,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(from = "RawToolCall")]
pub(super) struct ToolCall {
    id: Option<String>,
    name: Option<String>,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    success: Option<bool>,
    command: Option<String>,
    edits: Vec<CapturedEdit>,
}

#[derive(Deserialize)]
struct RawToolCall {
    id: Option<String>,
    name: Option<String>,
    function: Option<NamedFunction>,
    arguments: Option<Value>,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    success: Option<bool>,
}

#[derive(Deserialize)]
struct NamedFunction {
    name: Option<String>,
    arguments: Option<Value>,
}

impl From<RawToolCall> for ToolCall {
    fn from(raw: RawToolCall) -> Self {
        let function = raw.function;
        let name = raw.name.or_else(|| function.as_ref()?.name.clone());
        let args = raw.arguments.or_else(|| function?.arguments);
        let (command, edits) = match (name.as_deref(), args) {
            (Some(name), Some(args)) => {
                let tool = crate::capture::tool_from_arguments("", name, 0, &args);
                (tool.command, tool.edits)
            }
            _ => (None, Vec::new()),
        };
        Self {
            id: raw.id,
            name,
            start_ms: raw.start_ms,
            end_ms: raw.end_ms,
            success: raw.success,
            command,
            edits: if raw.success == Some(false) {
                Vec::new()
            } else {
                edits
            },
        }
    }
}

impl Step {
    pub fn timestamp_ms(&self) -> Option<i64> {
        let time = self.created_at.as_ref()?;
        time.as_str().and_then(timestamp).or_else(|| {
            if let Some(n) = time.as_i64() {
                return match n {
                    1..1_000_000_000_000 => n.checked_mul(1000),
                    1_000_000_000_000.. => Some(n),
                    _ => None,
                };
            }
            // Fractional epoch seconds (or milliseconds), with the same cut-over.
            let n = time.as_f64().filter(|n| n.is_finite() && *n >= 1.0)?;
            let ms = if n < 1e12 { n * 1000.0 } else { n };
            (ms < i64::MAX as f64).then(|| ms.round() as i64)
        })
    }

    pub fn tokens(&self) -> TokenCounts {
        // The native exporter reports fresh input and already bills thinking in output.
        let output = self.output_tokens.unwrap_or_default();
        TokenCounts {
            input: self.input_tokens.unwrap_or_default(),
            output,
            cache_read: self.cache_read_tokens.unwrap_or_default(),
            cache_write: self.cache_write_tokens.unwrap_or_default(),
            reasoning: self.reasoning_tokens.unwrap_or_default().min(output),
            ..TokenCounts::default()
        }
    }

    pub(super) fn captured_tools(&self, ts: i64) -> impl Iterator<Item = CapturedTool> + '_ {
        self.tool_calls
            .iter()
            .flatten()
            .enumerate()
            .filter_map(move |(index, call)| {
                let name = crate::capture::tool_name(call.name.as_deref()?, None);
                Some(CapturedTool {
                    id: call
                        .id
                        .clone()
                        .unwrap_or_else(|| format!("{}:{index}", self.step_index)),
                    turn_id: None,
                    name,
                    started_ms: call.start_ms.unwrap_or(ts),
                    ended_ms: call.end_ms,
                    success: call.success,
                    command: call.command.clone(),
                    edits: call.edits.clone(),
                })
            })
    }

    pub fn tools(&self) -> (u32, Vec<String>) {
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        let mut count = 0u32;
        for call in self.tool_calls.iter().flatten() {
            if let Some(id) = call.id.as_deref().filter(|id| !id.is_empty()) {
                if !ids.insert(id) {
                    continue;
                }
            }
            count = count.saturating_add(1);
            if let Some(name) = call.name.as_deref().filter(|name| !name.is_empty()) {
                names.insert(name.to_owned());
            }
        }
        (count, names.into_iter().collect())
    }
}

#[derive(Default)]
pub(super) struct Transcript {
    steps: BTreeMap<u64, Step>,
    flat: Option<FileCursor>,
    chunks: Vec<(PathBuf, Revision)>,
    chunk_progress: Option<(PathBuf, Revision, u64)>,
    tail: RecordBuffer,
    pub(super) needs_more: bool,
}

impl Transcript {
    pub(super) fn update(&mut self, paths: &[PathBuf]) -> io::Result<bool> {
        let result = self.read(paths);
        // A deferred or throttled read keeps the progress of a partly read transcript, so the
        // cache doesn't evict it and start the next read from the beginning again.
        if let Ok(complete) = result {
            self.needs_more = !complete;
        }
        result
    }

    fn read(&mut self, paths: &[PathBuf]) -> io::Result<bool> {
        if paths.is_empty() {
            *self = Self::default();
            return Ok(true);
        }
        if paths[0]
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.parse::<u64>().is_ok())
        {
            return self.update_chunks(paths);
        }
        let previous = self
            .flat
            .as_ref()
            .filter(|cursor| cursor.key == common::cursor_key(Harness::Antigravity, &paths[0]));
        let read = common::read_new_lines(Harness::Antigravity, &paths[0], previous)?;
        if !read.unchanged {
            if previous.is_none() || read.reset {
                self.steps.clear();
            }
            for line in read.lines {
                insert_step(&mut self.steps, line.as_bytes());
            }
            self.tail.clear();
            let revision = Revision::read(&paths[0])?;
            let backlog = read.checkpoint.observed_len < revision.len;
            if !backlog && read.checkpoint.observed_len > read.cursor.byte_offset {
                self.tail.push(
                    &read
                        .checkpoint
                        .read_tail(&paths[0], read.cursor.byte_offset)?,
                );
            }
            self.flat = Some(line_cursor(read.cursor, read.checkpoint));
            self.chunks.clear();
            return Ok(!backlog);
        }
        Ok(true)
    }

    fn update_chunks(&mut self, paths: &[PathBuf]) -> io::Result<bool> {
        let mut prefix = 0;
        for ((old_path, revision), path) in self.chunks.iter().zip(paths) {
            if path != old_path || Revision::read(path)? != *revision {
                break;
            }
            prefix += 1;
        }
        if prefix < self.chunks.len() || self.flat.is_some() {
            *self = Self::default();
            prefix = 0;
        }
        if let Some((old_path, revision, _)) = &self.chunk_progress {
            if paths.get(prefix) != Some(old_path) || Revision::read(old_path)? != *revision {
                *self = Self::default();
                prefix = 0;
            }
        }
        let deadline = Instant::now() + common::FILE_BUDGET;
        let mut remaining = common::BATCH_BYTES;
        let mut bytes = [0; 64 * 1024];
        for path in &paths[prefix..] {
            let revision = Revision::read(path)?;
            if !common::admit_document(path, revision, common::BATCH_BYTES) {
                if revision.len > common::MAX_DOCUMENT_BYTES {
                    self.tail.clear();
                    self.chunks.push((path.clone(), revision));
                    continue;
                }
                return Ok(false);
            }
            let mut offset = self
                .chunk_progress
                .as_ref()
                .map_or(0, |(_, _, offset)| *offset);
            let mut file = File::open(path)?;
            file.seek(SeekFrom::Start(offset))?;
            while offset < revision.len {
                if common::check(deadline).is_err() || remaining == 0 {
                    self.chunk_progress = Some((path.clone(), revision, offset));
                    if remaining == 0 {
                        common::retry_at(Instant::now());
                    }
                    return Ok(false);
                }
                let size = (revision.len - offset)
                    .min(remaining)
                    .min(bytes.len() as u64);
                let chunk = &mut bytes[..size as usize];
                if let Err(error) = file.read_exact(chunk) {
                    *self = Self::default();
                    return Err(error);
                }
                let mut lines = chunk.split(|&byte| byte == b'\n').peekable();
                while let Some(part) = lines.next() {
                    self.tail.push(part);
                    if lines.peek().is_some() {
                        let (line, oversized) = self.tail.finish();
                        if let Some(line) = line {
                            insert_step(&mut self.steps, line);
                        }
                        if oversized {
                            common::note_oversized_records(path, 1, usize::from(line.is_none()));
                        }
                        self.tail.clear();
                    }
                }
                offset += size;
                remaining -= size;
            }
            if Revision::read(path)? != revision {
                *self = Self::default();
                common::retry_at(Instant::now());
                return Ok(false);
            }
            self.chunk_progress = None;
            self.chunks.push((path.clone(), revision));
        }
        Ok(true)
    }

    pub(super) fn steps(&self) -> BTreeMap<u64, Step> {
        let mut steps = self.steps.clone();
        insert_step(
            &mut steps,
            self.tail
                .partial()
                .strip_prefix(b"\xEF\xBB\xBF")
                .unwrap_or(self.tail.partial()),
        );
        steps
    }
}

pub(super) fn read_steps(
    paths: &[PathBuf],
    stop: &mut impl FnMut() -> bool,
) -> io::Result<BTreeMap<u64, Step>> {
    let mut transcript = Transcript::default();
    // Wrapped needs the complete transcript, while the regular collector
    // intentionally processes one bounded batch per sync. Resume at the
    // checkpoint without rereading the prefix. Never spin on deferred I/O.
    let mut previous = (0, 0);
    loop {
        if stop() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if transcript.update(paths)? {
            break;
        }
        let progress = if let Some(flat) = &transcript.flat {
            (0, flat.byte_offset)
        } else {
            (
                transcript.chunks.len(),
                transcript.chunk_progress.as_ref().map_or(0, |p| p.2),
            )
        };
        if progress <= previous {
            return Err(io::Error::other("Antigravity transcript read deferred"));
        }
        previous = progress;
        std::thread::yield_now();
    }
    let partial = transcript.tail.partial();
    insert_step(
        &mut transcript.steps,
        partial.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(partial),
    );
    Ok(transcript.steps)
}

fn insert_step(steps: &mut BTreeMap<u64, Step>, line: &[u8]) {
    if let Ok(mut step) = serde_json::from_slice::<Step>(line) {
        if step.kind != "USER_INPUT" {
            step.content = None;
        }
        steps.insert(step.step_index, step);
    }
}

pub(super) fn timestamp(value: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(value)
        .map(|date| date.timestamp_millis())
        .or_else(|_| {
            NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f")
                .map(|date| date.and_utc().timestamp_millis())
        })
        .ok()
}

pub(super) fn user_request(content: &str) -> Option<&str> {
    let content = content.trim();
    let prompt = content
        .split_once("<USER_REQUEST>")
        .and_then(|(_, rest)| rest.split_once("</USER_REQUEST>"))
        .map(|(prompt, _)| prompt.trim())
        .unwrap_or(content);
    let prompt = if prompt.starts_with("<t3_code_instructions>") {
        let (_, rest) = prompt.split_once("</t3_code_instructions>")?;
        let (_, rest) = rest.split_once("<user_request>")?;
        rest.split_once("</user_request>")?.0.trim()
    } else {
        prompt
    };
    (!prompt.is_empty()
        && !prompt.starts_with("<USER_SETTINGS_CHANGE>")
        && !prompt.starts_with("<ADDITIONAL_METADATA>"))
    .then_some(prompt)
}

pub(super) fn selected_model(content: &str) -> Option<String> {
    let (_, change) = content.split_once("Model Selection")?;
    let (_, model) = change.split_once(" to ")?;
    let end = model
        .find(". ")
        .or_else(|| model.find(['\n', '`', '<']))
        .unwrap_or(model.len());
    model_id(model[..end].trim_matches(|c: char| c.is_whitespace() || c == '.'))
}

pub(super) fn model_id(model: &str) -> Option<String> {
    let model = model.trim();
    if model.is_empty()
        || matches!(
            model.to_ascii_lowercase().as_str(),
            "unknown" | "none" | "<synthetic>"
        )
    {
        return None;
    }
    if !model.contains(char::is_whitespace) {
        return Some(model.to_owned());
    }
    Some(
        model
            .to_ascii_lowercase()
            .replace(" (", "-")
            .replace(['(', ')'], "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-"),
    )
}

fn deserialize_error<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<tokencup_model::ErrorKind>, D::Error> {
    let value = Option::<Value>::deserialize(de)?;
    Ok(value.map(|value| crate::capture::error_value(&value)))
}

fn deserialize_effort<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    let value = Value::deserialize(de)?;
    Ok(crate::capture::effort(&value))
}
