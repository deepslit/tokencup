// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::BTreeSet;
use std::io;
use std::path::{absolute, Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    FileCursor, Harness, ModelError, ModelResult, SessionMeta, SyncStats, TokenCounts, UsageEvent,
    UsageSink,
};
use walkdir::WalkDir;

use crate::claude::prompt_title;
use crate::common::{cursor_key, home_dir, normalize_project_path, read_new_lines, NewLines};

pub(crate) fn data_home(var: &str, default: &str) -> Option<PathBuf> {
    std::env::var(var)
        .ok()
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|home| home.join(default)))
}

pub(crate) fn absolute_root(root: impl Into<PathBuf>) -> PathBuf {
    let root = root.into();
    absolute(&root).unwrap_or(root)
}

pub(crate) fn directory(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
}

pub(crate) fn file_stamp(path: &Path) -> io::Result<Option<Stamp>> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let elapsed = metadata
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Ok(Some(Stamp {
        len: metadata.len(),
        seconds: elapsed.as_secs(),
        nanos: elapsed.subsec_nanos(),
    }))
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Stamp {
    pub len: u64,
    seconds: u64,
    nanos: u32,
}

impl Stamp {
    pub(crate) fn mtime_ms(self) -> i64 {
        (self.seconds as i64) * 1000 + i64::from(self.nanos / 1_000_000)
    }
}

pub(crate) fn files(
    root: &Path,
    depth: usize,
    keep: impl Fn(&Path, usize) -> bool,
    stats: &mut SyncStats,
) -> Vec<PathBuf> {
    if !directory(root) {
        return Vec::new();
    }
    let mut files = Vec::new();
    for entry in WalkDir::new(root)
        .follow_root_links(false)
        .max_depth(depth)
        .sort_by_file_name()
    {
        match entry {
            Ok(entry) if entry.file_type().is_file() && keep(entry.path(), entry.depth()) => {
                files.push(entry.into_path());
            }
            Ok(_) => {}
            Err(error) => stats.errors.push(error.to_string()),
        }
    }
    files
}

pub(crate) fn jsonl(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "jsonl")
}

pub(crate) fn parent_session(path: &Path) -> Option<&str> {
    let dir = path.parent()?;
    (dir.file_name()? == "subagents")
        .then(|| dir.parent()?.file_name()?.to_str())
        .flatten()
}

pub(crate) fn transcript_files(root: &Path, stats: &mut SyncStats) -> Vec<PathBuf> {
    let mut paths = files(
        root,
        4,
        |path, depth| jsonl(path) && (depth == 2 || (depth == 4 && parent_session(path).is_some())),
        stats,
    );
    paths.sort_by_key(|path| parent_session(path).is_some());
    paths
}

pub(crate) fn read_log(
    harness: Harness,
    path: &Path,
    sink: &dyn UsageSink,
) -> ModelResult<NewLines> {
    let previous = sink.get_cursor(&cursor_key(harness, path))?;
    read_new_lines(harness, path, previous.as_ref()).map_err(io_error)
}

pub(crate) fn io_error(error: io::Error) -> ModelError {
    ModelError::Io(error.to_string())
}

pub(crate) fn decode<T: DeserializeOwned + Default>(cursor: &FileCursor) -> ModelResult<T> {
    cursor
        .parser_state
        .as_deref()
        .map_or(Ok(T::default()), |json| {
            serde_json::from_str(json)
                .map_err(|_| ModelError::Parse("invalid collector cursor state".into()))
        })
}

pub(crate) fn encode(cursor: &mut FileCursor, state: &impl Serialize) -> ModelResult<()> {
    cursor.parser_state = Some(
        serde_json::to_string(state)
            .map_err(|_| ModelError::Parse("could not encode collector cursor state".into()))?,
    );
    Ok(())
}

pub(crate) fn write_batch(
    sink: &mut dyn UsageSink,
    stats: &mut SyncStats,
    session: Option<SessionMeta>,
    events: Vec<UsageEvent>,
) -> ModelResult<()> {
    if let Some(session) = session {
        sink.upsert_session(session)?;
        stats.sessions_upserted += 1;
    }
    if !events.is_empty() {
        stats.events_inserted += sink.insert_events(events)?;
    }
    Ok(())
}

pub(crate) fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

pub(crate) fn count(value: &Value, pointer: &str) -> u64 {
    value.pointer(pointer).and_then(Value::as_u64).unwrap_or(0)
}

pub(crate) fn millis(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .filter(|ms| chrono::DateTime::from_timestamp_millis(*ms).is_some())
        .or_else(|| {
            chrono::DateTime::parse_from_rfc3339(value.as_str()?)
                .ok()
                .map(|ts| ts.timestamp_millis())
        })
}

pub(crate) fn timing(value: &Value) -> Option<i64> {
    value.as_i64().filter(|ms| *ms > 0)
}

pub(crate) fn inclusive_tokens(
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    reasoning: u64,
) -> TokenCounts {
    TokenCounts {
        input: input.saturating_sub(cache_read).saturating_sub(cache_write),
        output,
        cache_read,
        cache_write,
        reasoning: reasoning.min(output),
        ..TokenCounts::default()
    }
}

pub(crate) fn sdk_tokens(provider: &Value) -> Option<TokenCounts> {
    if let Some(raw) = provider.get("rawUsage").filter(|raw| raw.is_object()) {
        let cache_read = [
            "/prompt_cache_hit_tokens",
            "/cache_read_input_tokens",
            "/cached_tokens",
            "/prompt_tokens_details/cached_tokens",
        ]
        .into_iter()
        .map(|key| count(raw, key))
        .max()
        .unwrap_or(0);
        return Some(inclusive_tokens(
            count(raw, "/prompt_tokens"),
            count(raw, "/completion_tokens"),
            cache_read,
            count(raw, "/prompt_cache_write_tokens")
                .max(count(raw, "/cache_creation_input_tokens")),
            count(raw, "/completion_thinking_tokens")
                .max(count(raw, "/completion_tokens_details/reasoning_tokens")),
        ));
    }
    let usage = provider.get("usage").filter(|usage| usage.is_object())?;
    let detail = |key: &str, field: &str| {
        usage[key]
            .as_array()
            .into_iter()
            .flatten()
            .map(|value| count(value, field))
            .fold(0u64, u64::saturating_add)
    };
    Some(inclusive_tokens(
        count(usage, "/inputTokens"),
        count(usage, "/outputTokens"),
        detail("inputTokensDetails", "/cached_tokens"),
        0,
        detail("outputTokensDetails", "/reasoning_tokens"),
    ))
}

pub(crate) fn model_id(raw: &Value) -> Option<&str> {
    let id = text(raw)?;
    match id.split_once(':') {
        Some((prefix, model)) if prefix.starts_with("custom-") && !model.trim().is_empty() => {
            Some(model.trim())
        }
        _ => Some(id),
    }
}

pub(crate) fn content_text(value: &Value) -> Option<String> {
    if let Some(value) = text(value) {
        return Some(value.to_owned());
    }
    let value = value
        .as_array()?
        .iter()
        .filter(|part| {
            matches!(
                part.get("type").and_then(Value::as_str),
                None | Some("text" | "input_text" | "output_text")
            )
        })
        .filter_map(|part| text(&part["text"]))
        .collect::<Vec<_>>()
        .join("\n");
    (!value.is_empty()).then_some(value)
}

pub(crate) fn user_title(value: &Value) -> Option<String> {
    let value = user_prompt(value)?;
    prompt_title(&value)
}

pub(crate) fn user_prompt(value: &Value) -> Option<String> {
    let value = content_text(value)?;
    match value.rsplit_once("<user_query>") {
        Some((_, query)) => Some(
            query
                .split_once("</user_query>")
                .map_or(query, |(query, _)| query)
                .trim()
                .to_owned(),
        ),
        None => Some(value),
    }
}

/// A message id is a filename stem, never an arbitrary relative or absolute path.
pub(crate) fn safe_stem(id: &str) -> bool {
    !id.contains(['/', '\\', ':'])
        && matches!(
            Path::new(id).components().next(),
            Some(Component::Normal(_))
        )
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Session {
    pub id: Option<String>,
    pub cwd: Option<String>,
    pub branch: Option<String>,
    pub title: Option<String>,
    pub started_ms: Option<i64>,
    pub last_active_ms: Option<i64>,
}

impl Session {
    pub(crate) fn context(&mut self, record: &Value) {
        if let Some(cwd) = text(&record["cwd"]).and_then(normalize_project_path) {
            self.cwd = Some(cwd);
        }
        if let Some(branch) = text(&record["gitBranch"]).or_else(|| text(&record["git"]["branch"]))
        {
            self.branch = Some(branch.into());
        }
    }

    pub(crate) fn observe(&mut self, ts: i64) {
        self.started_ms = Some(self.started_ms.map_or(ts, |start| start.min(ts)));
        self.last_active_ms = self.last_active_ms.max(Some(ts));
    }

    pub(crate) fn meta(&self, harness: Harness, id: &str, path: &Path) -> Option<SessionMeta> {
        Some(SessionMeta {
            harness,
            session_id: id.into(),
            cwd: self.cwd.clone(),
            project_id: None,
            git_branch: self.branch.clone(),
            title: self.title.clone(),
            started_ms: self.started_ms?,
            last_active_ms: self.last_active_ms?,
            source_path: Some(path.to_string_lossy().into_owned()),
        })
    }

    pub(crate) fn event(
        &self,
        harness: Harness,
        session_id: &str,
        id: String,
        model: &str,
        ts_ms: i64,
        tokens: TokenCounts,
    ) -> UsageEvent {
        UsageEvent {
            id,
            harness,
            session_id: session_id.into(),
            cwd: self.cwd.clone(),
            project_id: None,
            git_branch: self.branch.clone(),
            model: model.into(),
            ts_ms,
            tokens,
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: Vec::new(),
            is_error: false,
            capture: tokencup_model::RequestCapture::observed(),
            is_subagent: false,
        }
    }
}

pub(crate) fn tool_names<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    names
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect()
}
