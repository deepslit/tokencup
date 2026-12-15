//! Grok Build completed-turn usage and session summaries.
//!
//! | Default data directory | Override |
//! | --- | --- |
//! | ~/.grok/{sessions,archived_sessions} (Grok Build 1) | GrokBuildSource::new (cc-switch uses its own grokConfigDir setting) |
//! | ~/.grok/agent-host/sessions/<id>/usage.json (Grok Build 2, see `host`) | GrokBuildSource::new |
//!
//! Event IDs use the session directory ID, prompt ID and model, so archived
//! copies and rewinds converge on the same rows. Legacy turns without a prompt
//! ID use the timestamp and the occurrence among unkeyed turns at that time.
//!
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod host;
mod parser;

use std::path::{Path, PathBuf};

use tokencup_model::{CaptureBatch, Harness, ModelResult, SyncStats, UsageSink, UsageSource};

use crate::codebuddy::shared::{
    absolute_root, decode, directory, encode, file_stamp, files, io_error, write_batch,
};
use crate::common::{cursor_key, home_dir, line_cursor, read_new_lines};

pub struct GrokBuildSource {
    root: PathBuf,
}

impl GrokBuildSource {
    /// Create a source rooted at the Grok Build configuration directory.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: absolute_root(root),
        }
    }

    pub fn detect() -> Option<Self> {
        let source = Self::new(home_dir()?.join(".grok"));
        source
            .watch_roots()
            .iter()
            .any(|path| directory(path))
            .then_some(source)
    }

    fn sync_file(path: &Path, sink: &mut dyn UsageSink, stats: &mut SyncStats) -> ModelResult<()> {
        let Some(dir) = path.parent() else {
            return Ok(());
        };
        let Some(id) = dir.file_name().and_then(|name| name.to_str()) else {
            return Ok(());
        };
        let previous = sink.get_cursor(&cursor_key(Harness::Grokbuild, path))?;
        let mut state: parser::State = previous
            .as_ref()
            .map(decode)
            .transpose()?
            .unwrap_or_default();
        let summary_path = dir.join("summary.json");
        let stamp = file_stamp(&summary_path).map_err(io_error)?;
        let mut summary_changed = stamp != state.summary_stamp;
        let mut replay = false;
        if summary_changed {
            let summary = if stamp.is_some() {
                let revision = crate::common::Revision::read(&summary_path).map_err(io_error)?;
                if crate::common::admit_document(
                    &summary_path,
                    revision,
                    crate::common::SMALL_FILE_BYTES,
                ) {
                    crate::common::read_rewritten(&summary_path, revision, parser::Summary::parse)
                        .map_err(io_error)?
                } else if revision.len > crate::common::MAX_DOCUMENT_BYTES {
                    Some(parser::Summary::default())
                } else {
                    return Ok(());
                }
            } else {
                None
            };
            // Keep the last valid summary when the writer is in the middle of a rewrite.
            summary_changed = stamp.is_none() || summary.is_some();
            if summary_changed {
                replay = previous.is_some() && state.summary_context_changed(summary.as_ref());
                state.summary = summary;
                state.summary_stamp = stamp;
            }
        }
        let cursor = previous.filter(|_| !replay);
        let mut read =
            read_new_lines(Harness::Grokbuild, path, cursor.as_ref()).map_err(io_error)?;
        if read.unchanged && !summary_changed {
            return Ok(());
        }
        if read.reset || replay {
            state.reset_updates();
        }
        let mut capture = CaptureBatch {
            reset: read.reset || replay,
            ..CaptureBatch::default()
        };
        let events = state.parse(id, read.lines, &mut capture);
        let session = state.session(id, path);
        let capture_session = session.as_ref().map(|session| session.session_id.clone());
        encode(&mut read.cursor, &state)?;
        write_batch(sink, stats, session, events)?;
        let cursor = line_cursor(read.cursor, read.checkpoint);
        if let Some(session) = capture_session.filter(|_| !capture.is_empty()) {
            sink.commit_capture(cursor, Harness::Grokbuild, &session, "", capture)?;
        } else {
            sink.set_cursor(cursor)?;
        }
        stats.files_changed += 1;
        Ok(())
    }
}

impl UsageSource for GrokBuildSource {
    fn harness(&self) -> Harness {
        Harness::Grokbuild
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![
            self.root.join("sessions"),
            self.root.join("archived_sessions"),
            self.root.join("agent-host").join("sessions"),
        ]
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        for path in files(
            &self.root.join("agent-host").join("sessions"),
            2,
            |path, depth| depth == 2 && path.file_name().is_some_and(|name| name == "usage.json"),
            &mut stats,
        ) {
            stats.files_scanned += 1;
            if let Err(error) = host::sync_session(&path, sink, &mut stats) {
                stats.errors.push(format!("{}: {error}", path.display()));
            }
        }
        for root in self.watch_roots().into_iter().take(2).rev() {
            for path in files(
                &root,
                17,
                |path, _| path.file_name().is_some_and(|name| name == "updates.jsonl"),
                &mut stats,
            ) {
                stats.files_scanned += 1;
                if let Err(error) = Self::sync_file(&path, sink, &mut stats) {
                    stats.errors.push(format!("{}: {error}", path.display()));
                }
            }
        }
        stats
    }
}

#[cfg(test)]
mod tests;
