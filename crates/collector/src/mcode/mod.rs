//! | Default data directory | Native overrides, in precedence order |
//! |---|---|
//! | `~/.minimax` | `MINIMAX_DATA_DIR`, `MAVIS_DATA_DIR` |
//!
//! Reads `v2/sqlite/runtime-state.sqlite` through SQLite's read-only URI mode.
//! IDs use the projection's session ID and row ID. The cursor records the
//! committed usage high-water mark and recent rows awaiting a message match.
//!
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod parser;

use std::fs;
use std::path::{absolute, Path, PathBuf};
use std::time::UNIX_EPOCH;

use tokencup_model::{
    FileCursor, Harness, ModelError, ModelResult, SyncStats, UsageSink, UsageSource,
};

use crate::common::{admit, cursor_key, database, fnv1a64, home_dir};

pub struct McodeSource {
    root: PathBuf,
}

impl McodeSource {
    /// Read MCode's data directory (the parent of `v2/`).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            root: absolute(&root).unwrap_or(root),
        }
    }

    pub fn detect() -> Option<Self> {
        let root = ["MINIMAX_DATA_DIR", "MAVIS_DATA_DIR"]
            .into_iter()
            .filter_map(|var| std::env::var(var).ok())
            .map(|path| path.trim().to_owned())
            .find(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(home_dir()?.join(".minimax")))?;
        let source = Self::new(root);
        source.database().is_file().then_some(source)
    }

    fn database(&self) -> PathBuf {
        self.root.join("v2/sqlite/runtime-state.sqlite")
    }

    fn sync_database(
        &self,
        path: &Path,
        sink: &mut dyn UsageSink,
        stats: &mut SyncStats,
    ) -> ModelResult<()> {
        let metadata =
            fs::symlink_metadata(path).map_err(|error| ModelError::Io(error.to_string()))?;
        if !metadata.is_file() {
            return Ok(());
        }
        let birth = metadata
            .created()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|time| time.as_nanos().to_string());
        let key = cursor_key(Harness::Mcode, path);
        let mut cursor = sink.get_cursor(&key)?.unwrap_or(FileCursor {
            key,
            ..FileCursor::default()
        });
        let mut state: parser::State = cursor
            .parser_state
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| ModelError::Parse("invalid MCode usage cursor".into()))?
            .unwrap_or_default();
        let change = database::revision(path).map_err(|error| ModelError::Io(error.to_string()))?;
        let snapshot = fnv1a64(format!("{change:?}").as_bytes());
        if state.snapshot == Some(snapshot) || !admit(path, change) {
            return Ok(());
        }
        let mut database = database::open(path, None).map_err(database::model_error)?;
        let now = chrono::Utc::now().timestamp_millis();
        let (upper, reset, pending) = {
            let transaction = database.transaction().map_err(db_error)?;
            let usage = parser::Projection::new(&transaction).map_err(db_error)?;
            let upper = usage.high_water().map_err(db_error)?;
            let reset = state.birth != birth || usage.was_reset(&state, upper).map_err(db_error)?;
            let pending = if reset {
                state = parser::State::default();
                state.birth = birth;
                None
            } else {
                Some(usage.revisit(&mut state, now).map_err(db_error)?)
            };
            (upper, reset, pending)
        };
        database.verify(path).map_err(database::model_error)?;
        // A partial batch must revisit this same revision on resume.
        state.snapshot = None;
        let previously_saved = cursor.parser_state.clone();
        if let Some(batch) = pending {
            batch.write(path, sink, stats)?;
        }
        while state.mark < upper {
            let batch = {
                let transaction = database.transaction().map_err(db_error)?;
                let usage = parser::Projection::new(&transaction).map_err(db_error)?;
                usage.next_batch(&mut state, upper, now).map_err(db_error)?
            };
            database.verify(path).map_err(database::model_error)?;
            batch.write(path, sink, stats)?;
            save_cursor(&mut cursor, &state, sink)?;
        }
        state.snapshot = Some(snapshot);
        if reset || state.encode()? != previously_saved {
            save_cursor(&mut cursor, &state, sink)?;
            stats.files_changed += 1;
        }
        Ok(())
    }
}

impl UsageSource for McodeSource {
    fn harness(&self) -> Harness {
        Harness::Mcode
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.root.join("v2/sqlite")]
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        let path = self.database();
        if path.is_file() {
            stats.files_scanned = 1;
            if let Err(error) = self.sync_database(&path, sink, &mut stats) {
                stats.errors.push(format!("{}: {error}", path.display()));
            }
        }
        stats
    }
}

fn save_cursor(
    cursor: &mut FileCursor,
    state: &parser::State,
    sink: &mut dyn UsageSink,
) -> ModelResult<()> {
    cursor.parser_state = state.encode()?;
    sink.set_cursor(cursor.clone())
}

fn db_error(error: rusqlite::Error) -> ModelError {
    database::note_sql_error(&error);
    ModelError::Io(format!("MCode SQLite ({:?})", error.sqlite_error_code()))
}

#[cfg(test)]
use crate::common::database::sidecar as with_suffix;
#[cfg(test)]
mod tests;
