//! ZCode SQLite request usage.
//!
//! | Data | Default | Override |
//! |---|---|---|
//! | Usage and session DB | `~/.zcode/cli/db/db.sqlite` | `ZCODE_HOME` or `new(config_root)` |
//!
//! Event IDs are `zcode:<model_usage.id>`. The request ID is independent of
//! provider, timing and row order, which can be identical for parallel calls.
//!
//! Requests of subagent sessions (`task_type` `subagent` / `workflow_child`, or a
//! `parent_id` on anything but a `fork` / `workflow_parent`) belong to the top-level
//! session above them, as ZCode's own session list shows them. They keep
//! `is_subagent`, and the child session gets no session row.
//!
//! The cursor keeps a fingerprint of the requests already read. A change elsewhere in
//! the database (sessions, messages, parts) costs one aggregate pass over
//! `model_usage`; only a change to a stored request rereads the table.

// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod parser;

use std::collections::HashMap;
use std::path::{absolute, PathBuf};

use serde::{Deserialize, Serialize};
use tokencup_model::{Harness, ModelError, ModelResult, SyncStats, UsageSink, UsageSource};

use crate::common::{admit, cursor_key, database, home_dir};
use crate::opencode::sqlite::{io_error, sql_error, Snapshot};

pub struct ZCodeSource {
    database: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct State {
    snapshot: Snapshot,
    usage: parser::Cursor,
}

impl ZCodeSource {
    /// Create a source rooted at the ZCode config directory, which contains `cli/db/db.sqlite`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            database: absolute(&root)
                .unwrap_or(root)
                .join("cli")
                .join("db")
                .join("db.sqlite"),
        }
    }

    pub fn detect() -> Option<Self> {
        Self::detect_with(|name| std::env::var_os(name))
    }

    pub(crate) fn detect_with(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<Self> {
        let root = env("ZCODE_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| home_dir().map(|home| home.join(".zcode")))?;
        let source = Self::new(root);
        source.database.is_file().then_some(source)
    }

    /// The top-level session of every subagent session, read from ZCode's own database
    /// (read-only, session table only). Empty when the database cannot be read.
    pub(crate) fn subagent_roots(&self) -> HashMap<String, String> {
        tokencup_sqlite_ro::open(&self.database)
            .ok()
            .and_then(|conn| parser::subagent_roots(&conn).ok())
            .unwrap_or_default()
    }

    fn sync_database(&self, sink: &mut dyn UsageSink, stats: &mut SyncStats) -> ModelResult<()> {
        let key = cursor_key(Harness::Zcode, &self.database);
        let snapshot = Snapshot::read(&self.database).map_err(io_error)?;
        let previous: Option<State> = sink
            .get_cursor(&key)?
            .and_then(|cursor| serde_json::from_str(cursor.parser_state.as_deref()?).ok());
        if previous
            .as_ref()
            .is_some_and(|state| state.snapshot == snapshot && state.usage.pending.is_empty())
        {
            return Ok(());
        }
        let previous = previous.filter(|state| !snapshot.replaced(&state.snapshot));
        if !admit(
            &self.database,
            database::revision(&self.database).map_err(io_error)?,
        ) {
            return Ok(());
        }
        let batch = {
            let mut connection =
                database::open(&self.database, None).map_err(database::model_error)?;
            let tx = connection.transaction().map_err(sql_error)?;
            let batch = parser::batch(
                &tx,
                previous.as_ref().map(|state| &state.usage),
                &self.database,
            )
            .map_err(sql_error)?;
            tx.commit().map_err(sql_error)?;
            connection
                .verify(&self.database)
                .map_err(database::model_error)?;
            batch
        };
        for session in batch.sessions.into_values() {
            sink.upsert_session(session)?;
            stats.sessions_upserted += 1;
        }
        if !batch.events.is_empty() {
            stats.events_inserted += sink.insert_events(batch.events)?;
        }
        if !batch.event_agents.is_empty() {
            let mut by_root: HashMap<String, Vec<tokencup_model::EventAgentAttribution>> =
                HashMap::new();
            for (root_id, attr) in batch.event_agents {
                by_root.entry(root_id).or_default().push(attr);
            }
            for (root_id, attrs) in by_root {
                sink.record_event_agents(Harness::Zcode, &root_id, attrs)?;
            }
        }
        let state = State {
            snapshot,
            usage: batch.cursor,
        };
        let json = serde_json::to_string(&state)
            .map_err(|_| ModelError::Parse("could not encode ZCode cursor state".into()))?;
        sink.set_cursor(state.snapshot.cursor(key, json))?;
        if !batch.unchanged {
            stats.files_changed += 1;
        }
        Ok(())
    }
}

impl UsageSource for ZCodeSource {
    fn harness(&self) -> Harness {
        Harness::Zcode
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        self.database
            .parent()
            .map(|dir| dir.to_path_buf())
            .into_iter()
            .collect()
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        if self.database.is_file() {
            stats.files_scanned = 1;
            if let Err(error) = self.sync_database(sink, &mut stats) {
                stats
                    .errors
                    .push(format!("{}: {error}", self.database.display()));
            }
        }
        stats
    }
}

#[cfg(test)]
pub(crate) mod tests;
