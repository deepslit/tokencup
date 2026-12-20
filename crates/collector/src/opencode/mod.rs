//! OpenCode V1 and V2 SQLite usage.
//!
//! | Data | Default | Override |
//! |---|---|---|
//! | Usage DB | `~/.local/share/opencode/opencode.db` | `$XDG_DATA_HOME/opencode`, `OPENCODE_DB` (absolute or relative to the data dir), or `new(data_root)` |
//!
//! Event IDs are `opencode:<session id>:<message id>`. OpenCode preserves
//! both IDs when migrating between layouts. Read both layouts and prefer
//! the latest copy of each message, with V2 winning ties.

// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod parser;
pub(crate) mod sqlite;

use std::collections::BTreeMap;
use std::path::{absolute, PathBuf};

use serde::{Deserialize, Serialize};
use tokencup_model::{Harness, ModelError, ModelResult, SyncStats, UsageSink, UsageSource};

use crate::common::{admit, cursor_key, database, dir_from_env_or_home};
use parser::{Layout, Marker};
use sqlite::{io_error, sql_error, Snapshot};

pub struct OpenCodeSource {
    database: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct State {
    #[serde(default)]
    turns: bool,
    #[serde(default)]
    lineage: bool,
    snapshot: Snapshot,
    sessions: BTreeMap<String, Marker>,
    deferred: bool,
}

impl OpenCodeSource {
    /// Path of the detected source database.
    pub fn database_path(&self) -> &std::path::Path {
        &self.database
    }

    /// Create a source rooted at the OpenCode data directory, which contains `opencode.db`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self::from_database(root.into().join("opencode.db"))
    }

    fn from_database(path: PathBuf) -> Self {
        Self {
            database: absolute(&path).unwrap_or(path),
        }
    }

    pub fn detect() -> Option<Self> {
        let custom = std::env::var_os("OPENCODE_DB")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let source = if let Some(path) = custom.as_ref().filter(|path| path.is_absolute()) {
            Self::from_database(path.clone())
        } else {
            let data = dir_from_env_or_home("XDG_DATA_HOME", ".local/share")?.join("opencode");
            Self::from_database(data.join(custom.unwrap_or_else(|| PathBuf::from("opencode.db"))))
        };
        source.database.is_file().then_some(source)
    }

    fn sync_database(&self, sink: &mut dyn UsageSink, stats: &mut SyncStats) -> ModelResult<()> {
        let key = cursor_key(Harness::Opencode, &self.database);
        let snapshot = Snapshot::read(&self.database).map_err(io_error)?;
        let previous: Option<State> = sink
            .get_cursor(&key)?
            .and_then(|cursor| serde_json::from_str(cursor.parser_state.as_deref()?).ok());
        if previous.as_ref().is_some_and(|state| {
            state.turns && state.lineage && state.snapshot == snapshot && !state.deferred
        }) {
            return Ok(());
        }
        let previous = previous.filter(|state| !snapshot.replaced(&state.snapshot));
        if !admit(
            &self.database,
            database::revision(&self.database).map_err(io_error)?,
        ) {
            return Ok(());
        }
        let mut connection = database::open(&self.database, None).map_err(database::model_error)?;
        let (layouts, sessions) = {
            let tx = connection.transaction().map_err(sql_error)?;
            let layouts = Layout::detect(&tx).map_err(sql_error)?;
            let sessions = parser::sessions(&tx, &layouts).map_err(sql_error)?;
            tx.commit().map_err(sql_error)?;
            (layouts, sessions)
        };
        // A rewrite can change message contents without updating timestamps.
        // If the database changed but the per-session marks offer no lead,
        // replay the snapshot rather than advancing past it.
        let previous = previous.filter(|state| {
            state.snapshot == snapshot
                || state.sessions.len() != sessions.len()
                || sessions.iter().any(|(id, entry)| {
                    !state
                        .sessions
                        .get(id)
                        .is_some_and(|old| old.same_as(&entry.marker))
                })
        });
        let mut marks = BTreeMap::new();
        let mut deferred = false;
        for (id, mut entry) in sessions {
            let unchanged = previous
                .as_ref()
                .and_then(|state| state.sessions.get(&id))
                .is_some_and(|old| old.same_as(&entry.marker));
            if unchanged
                && previous
                    .as_ref()
                    .is_some_and(|state| state.turns && state.lineage)
            {
                marks.insert(id, entry.marker);
                continue;
            }
            entry.meta.source_path = Some(self.database.to_string_lossy().into_owned());
            let parsed = {
                let tx = connection.transaction().map_err(sql_error)?;
                let result = parser::events(&tx, &layouts, &mut entry.meta, &entry.marker)
                    .map_err(sql_error)?;
                tx.commit().map_err(sql_error)?;
                result
            };
            connection
                .verify(&self.database)
                .map_err(database::model_error)?;
            if !unchanged && !parsed.events.is_empty() {
                stats.events_inserted += sink.insert_events(parsed.events)?;
            }
            sink.upsert_session(entry.meta)?;
            let parent_session_id = entry.parent_id.filter(|p| p != &id);
            let session_kind = if parent_session_id.is_some() {
                tokencup_model::SessionKind::Subagent
            } else {
                tokencup_model::SessionKind::Main
            };
            let agent_role = entry.agent_role.or(parsed.agent_role);
            let lineage = tokencup_model::SessionLineage {
                parent_session_id,
                parent_call_id: None,
                agent_role,
                agent_path: None,
                session_kind: Some(session_kind),
                effort: None,
            };
            if !lineage.is_empty() {
                sink.record_session_lineage(Harness::Opencode, &id, lineage)?;
            }
            sink.record_turns(Harness::Opencode, &id, parsed.turn_totals)?;
            sink.record_capture(Harness::Opencode, &id, "", parsed.capture)?;
            if crate::common::interrupt_requested() {
                return Err(ModelError::Io("OpenCode snapshot paused".into()));
            }
            stats.sessions_upserted += 1;
            entry.marker.incomplete = parsed.incomplete;
            deferred |= parsed.incomplete;
            marks.insert(id, entry.marker);
        }
        connection
            .verify(&self.database)
            .map_err(database::model_error)?;
        let state = State {
            turns: true,
            lineage: true,
            snapshot,
            sessions: marks,
            deferred,
        };
        let json = serde_json::to_string(&state)
            .map_err(|_| ModelError::Parse("could not encode OpenCode cursor state".into()))?;
        sink.set_cursor(state.snapshot.cursor(key, json))?;
        stats.files_changed += 1;
        Ok(())
    }
}

/// Read an OpenCode snapshot without creating or updating SQLite sidecars.
pub fn read_snapshot<T>(
    path: &std::path::Path,
    query: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>,
) -> ModelResult<T> {
    let connection = database::open(path, None).map_err(database::model_error)?;
    let transaction = connection.unchecked_transaction().map_err(sql_error)?;
    let result = query(&transaction).map_err(sql_error)?;
    transaction.commit().map_err(sql_error)?;
    connection.verify(path).map_err(database::model_error)?;
    Ok(result)
}

impl UsageSource for OpenCodeSource {
    fn harness(&self) -> Harness {
        Harness::Opencode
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
mod tests;
