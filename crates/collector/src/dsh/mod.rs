//! | Default session directory | Native override |
//! |---|---|
//! | `~/.dsh/sessions` | `DSH_HOME/sessions` |
//!
//! A request is keyed by its native message ID across sessions, since seeded
//! forks copy IDs. ID-less records use a canonical JSON fingerprint.
//!
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod compressed;
mod parser;

use std::path::{absolute, Path, PathBuf};

use tokencup_model::{
    CaptureBatch, Harness, ModelError, ModelResult, SyncStats, UsageSink, UsageSource,
};
use walkdir::WalkDir;

use crate::common::{cursor_key, dir_from_env_or_home, line_cursor, read_new_lines};

pub struct DshSource {
    root: PathBuf,
    compressed: compressed::Replay,
}

impl DshSource {
    /// Read a session directory laid out as `<project>/<session>/session.v4.jsonl[.zstd]`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            root: absolute(&root).unwrap_or(root),
            compressed: compressed::Replay::default(),
        }
    }

    pub fn detect() -> Option<Self> {
        let source = Self::new(dir_from_env_or_home("DSH_HOME", ".dsh")?.join("sessions"));
        source.root.is_dir().then_some(source)
    }

    fn sync_file(
        &self,
        path: &Path,
        sink: &mut dyn UsageSink,
        stats: &mut SyncStats,
    ) -> ModelResult<()> {
        let key = cursor_key(Harness::Dsh, path);
        let previous = sink.get_cursor(&key)?;
        let fallback = path
            .parent()
            .and_then(Path::file_name)
            .and_then(|id| id.to_str());
        let (cursor, state, events, capture) = if path.extension().is_some_and(|ext| ext == "zstd")
        {
            let Some(batch) = self
                .compressed
                .batch(path, key, previous.as_ref(), fallback)
                .map_err(|error| ModelError::Io(error.to_string()))?
            else {
                return Ok(());
            };
            batch
        } else {
            let read = read_new_lines(Harness::Dsh, path, previous.as_ref())
                .map_err(|error| ModelError::Io(error.to_string()))?;
            if read.unchanged {
                return Ok(());
            }
            let mut cursor = read.cursor;
            let mut state: parser::State = cursor
                .parser_state
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|_| ModelError::Parse("invalid DeepSeek Harness session cursor".into()))?
                .unwrap_or_default();
            let mut capture = CaptureBatch {
                reset: read.reset,
                ..CaptureBatch::default()
            };
            let events = read
                .lines
                .iter()
                .filter_map(|line| state.line(line.as_bytes(), fallback, &mut capture))
                .collect();
            cursor.parser_state = Some(serde_json::to_string(&state).map_err(|_| {
                ModelError::Parse("could not save DeepSeek Harness session cursor".into())
            })?);
            (line_cursor(cursor, read.checkpoint), state, events, capture)
        };
        stats.files_changed += 1;
        let mut id = None;
        if let Some(session) = state.session(path, fallback) {
            id = Some(session.session_id.clone());
            sink.upsert_session(session)?;
            stats.sessions_upserted += 1;
        }
        if !events.is_empty() {
            stats.events_inserted += sink.insert_events(events)?;
        }
        if let Some(id) = id.filter(|_| !capture.is_empty()) {
            sink.commit_capture(cursor, Harness::Dsh, &id, "", capture)
        } else {
            sink.set_cursor(cursor)
        }
    }
}

impl UsageSource for DshSource {
    fn harness(&self) -> Harness {
        Harness::Dsh
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.root.clone()]
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        if !self.root.is_dir() {
            return stats;
        }
        self.compressed.prune();
        for entry in WalkDir::new(&self.root)
            .follow_root_links(false)
            .min_depth(3)
            .max_depth(3)
            .sort_by_file_name()
        {
            if crate::common::cancelled() {
                break;
            }
            match entry {
                Ok(entry)
                    if entry.file_type().is_file()
                        && matches!(
                            entry.file_name().to_str(),
                            Some("session.v4.jsonl" | "session.v4.jsonl.zstd")
                        ) =>
                {
                    let path = entry.path();
                    stats.files_scanned += 1;
                    if let Err(error) = self.sync_file(path, sink, &mut stats) {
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

#[cfg(test)]
mod tests;
