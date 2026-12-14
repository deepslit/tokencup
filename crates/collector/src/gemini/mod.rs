//! Gemini CLI session logs.
//!
//! | Data | Default | Override |
//! |---|---|---|
//! | Sessions and project markers | `~/.gemini/tmp/<project>/{chats/session-*.json[l],.project_root}` | `GEMINI_CLI_HOME/.gemini` as the Gemini config root, or `new(config_root)` |
//!
//! Event IDs are `gemini:<sessionId>:<messageId>`. A migrated JSONL file
//! replaces its JSON sibling, and streaming revisions use the same ID.

// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod parser;

use std::fs;
use std::path::{absolute, Path, PathBuf};
use std::time::UNIX_EPOCH;

use tokencup_model::{
    FileCursor, Harness, ModelError, ModelResult, SyncStats, UsageSink, UsageSource,
};
use walkdir::{DirEntry, WalkDir};

use crate::common::{
    cursor_key, dir_from_env_or_home, line_cursor, normalize_project_path, read_new_lines,
    read_sidecar,
};
use parser::State;

pub struct GeminiSource {
    tmp: PathBuf,
}

impl GeminiSource {
    /// Create a source rooted at the Gemini config directory, which contains `tmp/`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            tmp: absolute(&root).unwrap_or(root).join("tmp"),
        }
    }

    pub fn detect() -> Option<Self> {
        let source = Self::new(dir_from_env_or_home("GEMINI_CLI_HOME", "")?.join(".gemini"));
        source.tmp.is_dir().then_some(source)
    }

    fn sync_file(
        path: &Path,
        project: Option<String>,
        sink: &mut dyn UsageSink,
        stats: &mut SyncStats,
    ) -> ModelResult<()> {
        let key = cursor_key(Harness::Gemini, path);
        let previous = sink.get_cursor(&key)?;
        let saved = previous
            .as_ref()
            .and_then(|cursor| serde_json::from_str::<State>(cursor.parser_state.as_deref()?).ok());
        let keep_cursor = saved.as_ref().is_some_and(|state| state.marker == project);
        let backfill = keep_cursor && saved.as_ref().is_some_and(|state| !state.turns);
        let previous = previous.as_ref().filter(|_| keep_cursor);
        let mut history_only = false;

        let (mut cursor, mut state, changes, checkpoint, reset) =
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                let read = read_new_lines(Harness::Gemini, path, previous).map_err(io_error)?;
                if read.unchanged && !backfill {
                    return Ok(());
                }
                let mut state = saved
                    .filter(|_| keep_cursor && !read.reset)
                    .unwrap_or_default();
                let changes = state.replay(
                    read.lines
                        .iter()
                        .filter_map(|line| serde_json::from_str(line).ok()),
                );
                (
                    read.cursor,
                    state,
                    changes,
                    Some(read.checkpoint),
                    read.reset,
                )
            } else {
                let meta = fs::metadata(path).map_err(io_error)?;
                let modified = meta
                    .modified()
                    .map_err(io_error)?
                    .duration_since(UNIX_EPOCH)
                    .ok();
                let mtime_ns = modified.map_or(0, |time| time.as_nanos() as u64);
                if previous.is_some_and(|cursor| {
                    cursor.byte_offset == meta.len() && cursor.tail_fingerprint == mtime_ns
                }) {
                    if !backfill {
                        return Ok(());
                    }
                    history_only = true;
                }
                let revision = crate::common::Revision::from_metadata(&meta).map_err(io_error)?;
                if !crate::common::admit_document(path, revision, crate::common::BATCH_BYTES) {
                    return Ok(());
                }
                let parsed = crate::common::read_rewritten(path, revision, |bytes| {
                    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
                    let doc = serde_json::from_slice::<serde_json::Value>(bytes)
                        .ok()
                        .filter(|doc| doc.is_object())?;
                    let mut state = State::default();
                    let changes = state.replay([doc]);
                    Some((state, changes))
                })
                .map_err(io_error)?;
                let (state, changes) = parsed
                    .ok_or_else(|| ModelError::Parse("invalid Gemini session document".into()))?;
                let cursor = FileCursor {
                    key,
                    byte_offset: meta.len(),
                    mtime_ms: modified.map_or(0, |time| time.as_millis() as i64),
                    tail_fingerprint: mtime_ns,
                    ..Default::default()
                };
                (cursor, state, changes, None, previous.is_some())
            };

        stats.files_changed += 1;
        state.marker = project;
        let mut capture = None;
        if let Some(session) = state.session(path) {
            let events = if history_only {
                Vec::new()
            } else {
                state.events(&session, &changes)
            };
            let id = session.session_id.clone();
            sink.upsert_session(session)?;
            if backfill && path.extension().is_some_and(|ext| ext == "jsonl") {
                let mut restored = State::default();
                // Preserve the usage cursor and replay only the bounded prefix
                // already consumed by the normal sync.
                let mut error = None;
                restored.replay(
                    crate::live::records_through(path, cursor.byte_offset)
                        .map_err(io_error)?
                        .map_while(|record| match record {
                            Ok(record) => Some(record),
                            Err(io) => {
                                error = Some(io);
                                None
                            }
                        }),
                );
                if let Some(error) = error {
                    return Err(io_error(error));
                }
                restored.marker = state.marker.take();
                state = restored;
            }
            sink.record_turns(Harness::Gemini, &id, state.turn_totals())?;
            let batch = state.capture(&changes, reset || changes.reset);
            if !batch.is_empty() {
                capture = Some((id, batch));
            }
            stats.sessions_upserted += 1;
            if !events.is_empty() {
                stats.events_inserted += sink.insert_events(events)?;
            }
        }
        // Legacy documents are replayed in full after any change.
        if path.extension().is_some_and(|ext| ext == "json") {
            state.clear_messages();
        }
        state.turns = true;
        cursor.parser_state = Some(
            serde_json::to_string(&state)
                .map_err(|_| ModelError::Parse("could not encode Gemini cursor state".into()))?,
        );
        let cursor = match checkpoint {
            Some(checkpoint) => line_cursor(cursor, checkpoint),
            None => cursor,
        };
        if let Some((id, batch)) = capture {
            sink.commit_capture(cursor, Harness::Gemini, &id, "", batch)
        } else {
            sink.set_cursor(cursor)
        }
    }
}

impl UsageSource for GeminiSource {
    fn harness(&self) -> Harness {
        Harness::Gemini
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.tmp.clone()]
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        if !self.tmp.is_dir() {
            return stats;
        }
        let mut project_dir = None;
        let mut project = None;
        for entry in WalkDir::new(&self.tmp)
            .follow_root_links(false)
            .max_depth(3)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(session_entry)
        {
            if crate::common::cancelled() {
                break;
            }
            match entry {
                Ok(entry) if is_session(&entry) => {
                    let path = entry.path();
                    let dir = path.parent().and_then(Path::parent);
                    if dir != project_dir.as_deref() {
                        project_dir = dir.map(Path::to_path_buf);
                        project = dir.and_then(|dir| read_marker(dir, sink));
                    }
                    stats.files_scanned += 1;
                    if let Err(error) = Self::sync_file(path, project.clone(), sink, &mut stats) {
                        stats.errors.push(format!("{}: {error}", path.display()));
                    }
                }
                Ok(_) => {}
                Err(error) => stats.errors.push(error.to_string()),
            }
        }
        stats
    }
}

fn io_error(error: std::io::Error) -> ModelError {
    ModelError::Io(error.to_string())
}

fn read_marker(dir: &Path, sink: &mut dyn UsageSink) -> Option<String> {
    let marker = dir.join(".project_root");
    let metadata = marker.symlink_metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    read_sidecar(Harness::Gemini, &marker, &metadata, sink, |bytes| {
        let text = String::from_utf8(bytes)
            .map_err(|_| ModelError::Parse("invalid Gemini project marker".into()))?;
        Ok(normalize_project_path(&text))
    })
    .ok()
    .flatten()
}

fn session_entry(entry: &DirEntry) -> bool {
    match entry.depth() {
        1 => entry.file_type().is_dir(),
        2 => entry.file_type().is_dir() && entry.file_name() == "chats",
        _ => true,
    }
}

fn is_session(entry: &DirEntry) -> bool {
    let path = entry.path();
    entry.depth() == 3
        && entry.file_type().is_file()
        && entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("session-"))
        && match path.extension().and_then(|ext| ext.to_str()) {
            Some("jsonl") => true,
            Some("json") => !path
                .with_extension("jsonl")
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_file()),
            _ => false,
        }
}

#[cfg(test)]
mod tests;
