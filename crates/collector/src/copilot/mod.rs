//! GitHub Copilot CLI request usage.
//!
//! | Data | Default | Override |
//! |---|---|---|
//! | Events and workspace metadata | `~/.copilot/session-state/<id>/{events.jsonl,workspace.yaml}` | `COPILOT_HOME` or `new(config_root)` |
//!
//! Event IDs are `copilot:<session directory>:<event id>`, falling back to
//! the native accounting sequence when an event has no ID.

// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod parser;
pub use parser::remote_usage;

use std::path::{absolute, Path, PathBuf};

use tokencup_model::{
    CaptureBatch, Harness, ModelError, ModelResult, SyncStats, UsageSink, UsageSource,
};
use walkdir::WalkDir;

use crate::common::{cursor_key, dir_from_env_or_home, line_cursor, read_new_lines, read_sidecar};
use parser::{State, Workspace};

pub struct CopilotSource {
    sessions: PathBuf,
}

impl CopilotSource {
    /// Create a source rooted at Copilot's home, which contains `session-state/`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            sessions: absolute(&root).unwrap_or(root).join("session-state"),
        }
    }

    pub fn detect() -> Option<Self> {
        let source = Self::new(dir_from_env_or_home("COPILOT_HOME", ".copilot")?);
        source.sessions.is_dir().then_some(source)
    }

    fn sync_file(path: &Path, sink: &mut dyn UsageSink, stats: &mut SyncStats) -> ModelResult<()> {
        let Some(dir) = path.parent() else {
            return Ok(());
        };
        let Some(id) = dir.file_name().and_then(|name| name.to_str()) else {
            return Ok(());
        };
        let workspace_path = dir.join("workspace.yaml");
        let workspace = match workspace_path.symlink_metadata() {
            Ok(meta) if meta.is_file() => read_sidecar(
                Harness::Copilot,
                &workspace_path,
                &meta,
                sink,
                Workspace::read,
            )
            .unwrap_or_default(),
            _ => Workspace::default(),
        };
        let previous = sink.get_cursor(&cursor_key(Harness::Copilot, path))?;
        let backfill = crate::live::Timeline::needs_backfill(previous.as_ref());
        let saved = previous
            .as_ref()
            .and_then(|cursor| serde_json::from_str::<State>(cursor.parser_state.as_deref()?).ok());
        let reuse = saved
            .as_ref()
            .is_some_and(|state| workspace.same_attribution(&state.workspace));
        let mut read = read_new_lines(Harness::Copilot, path, previous.as_ref().filter(|_| reuse))
            .map_err(|error| ModelError::Io(error.to_string()))?;
        let mut state = saved.filter(|_| reuse && !read.reset).unwrap_or_default();
        if read.unchanged && workspace == state.workspace && !backfill {
            return Ok(());
        }
        stats.files_changed += 1;
        state.workspace = workspace;
        state
            .turns
            .update(Harness::Copilot, path, backfill && reuse, &read)
            .map_err(|error| ModelError::Io(error.to_string()))?;
        let mut capture = CaptureBatch {
            reset: read.reset || !reuse,
            ..CaptureBatch::default()
        };
        let drafts = state.parse(&read.lines, &mut capture);
        let mut capture_session = None;
        if let Some(session) = state.session(path, id) {
            let events = drafts
                .into_iter()
                .map(|record| record.event(id, &session))
                .collect::<Vec<_>>();
            capture_session = Some(session.session_id.clone());
            sink.upsert_session(session)?;
            sink.record_turns(Harness::Copilot, id, state.turns.totals())?;
            stats.sessions_upserted += 1;
            if !events.is_empty() {
                stats.events_inserted += sink.insert_events(events)?;
            }
        }
        read.cursor.parser_state = Some(
            serde_json::to_string(&state)
                .map_err(|_| ModelError::Parse("could not encode Copilot cursor state".into()))?,
        );
        let cursor = line_cursor(read.cursor, read.checkpoint);
        if let Some(session) = capture_session.filter(|_| !capture.is_empty()) {
            sink.commit_capture(cursor, Harness::Copilot, &session, "", capture)
        } else {
            sink.set_cursor(cursor)
        }
    }
}

impl UsageSource for CopilotSource {
    fn harness(&self) -> Harness {
        Harness::Copilot
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.sessions.clone()]
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        if !self.sessions.is_dir() {
            return stats;
        }
        for entry in WalkDir::new(&self.sessions)
            .follow_root_links(false)
            .max_depth(2)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|entry| entry.depth() != 1 || entry.file_type().is_dir())
        {
            if crate::common::cancelled() {
                break;
            }
            match entry {
                Ok(entry)
                    if entry.depth() == 2
                        && entry.file_type().is_file()
                        && entry.file_name() == "events.jsonl" =>
                {
                    stats.files_scanned += 1;
                    if let Err(error) = Self::sync_file(entry.path(), sink, &mut stats) {
                        stats
                            .errors
                            .push(format!("{}: {error}", entry.path().display()));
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
