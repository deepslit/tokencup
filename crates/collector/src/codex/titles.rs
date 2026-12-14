use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokencup_model::{FileCursor, Harness, ModelError, ModelResult, SyncStats, UsageSink};

use crate::claude::prompt_title;
use crate::common::{
    admit, cursor_key, database, line_cursor, read_new_lines, strip_line_metadata, Change,
};

const HARNESS: Harness = Harness::Codex;

/// Codex title metadata has its own cursors, independent of the rollout parser.
pub fn title_cursor_keys(home: &Path) -> [String; 2] {
    [
        cursor_key(HARNESS, &home.join("session_index.jsonl")),
        format!("{}#thread-titles", cursor_key(HARNESS, home)),
    ]
}

#[derive(Default)]
pub(super) struct Titles {
    index: BTreeMap<String, IndexName>,
    threads: Threads,
    pending: Vec<FileCursor>,
    changed: HashSet<String>,
}

impl Titles {
    pub(super) fn read(root: &Path, sink: &dyn UsageSink, stats: &mut SyncStats) -> Self {
        let mut titles = Self::default();
        let [index, threads] = title_cursor_keys(root);
        if let Err(error) = titles.read_index(&root.join("session_index.jsonl"), &index, sink) {
            stats.errors.push(error.to_string());
        }
        if let Err(error) = titles.read_threads(root, threads, sink) {
            stats.errors.push(error.to_string());
        }
        titles
    }

    pub(super) fn get(&self, id: &str) -> Option<&str> {
        let thread = self.threads.names.get(id);
        self.index
            .get(id)
            .and_then(|entry| entry.name.as_deref())
            .or_else(|| thread.and_then(|entry| entry.name.as_deref().or(entry.title.as_deref())))
    }

    pub(super) fn changed(&self, id: &str) -> bool {
        self.changed.contains(id)
    }

    pub(super) fn has_changes(&self) -> bool {
        !self.changed.is_empty()
    }

    pub(super) fn commit(self, sink: &mut dyn UsageSink) -> ModelResult<()> {
        for cursor in self.pending {
            sink.set_cursor(cursor)?;
        }
        Ok(())
    }

    fn read_index(&mut self, path: &Path, key: &str, sink: &dyn UsageSink) -> ModelResult<()> {
        let mut previous = sink.get_cursor(key)?;
        let read = match fs::symlink_metadata(path) {
            Ok(metadata) if !metadata.is_file() => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            _ => match read_new_lines(HARNESS, path, previous.as_ref()) {
                Ok(read) if read.unchanged => Ok(None),
                Ok(read) => Ok(Some(read)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(_) => Err(ModelError::Io("could not read Codex title index".into())),
            },
        };
        if let Some(cursor) = &mut previous {
            strip_line_metadata(&mut cursor.parser_state);
        }
        self.index = decode(previous.as_ref())?;
        let Some(mut read) = read? else {
            return Ok(());
        };
        let old = read.reset.then(|| std::mem::take(&mut self.index));
        for line in read.lines {
            let Ok(row) = serde_json::from_str::<IndexRow>(&line) else {
                continue;
            };
            if row.id.trim().is_empty() {
                continue;
            }
            let candidate = IndexName {
                at_ms: row
                    .updated_at
                    .as_deref()
                    .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
                    .map(|time| time.timestamp_millis()),
                name: row.thread_name.as_deref().and_then(prompt_title),
            };
            let name = self.index.entry(row.id.clone()).or_default();
            if candidate.at_ms >= name.at_ms {
                if old.is_none() && name.name != candidate.name {
                    self.changed.insert(row.id);
                }
                *name = candidate;
            }
        }
        if let Some(old) = old {
            for id in old.keys().chain(self.index.keys()) {
                if old.get(id).and_then(|entry| entry.name.as_ref())
                    != self.index.get(id).and_then(|entry| entry.name.as_ref())
                {
                    self.changed.insert(id.clone());
                }
            }
        }
        read.cursor.parser_state = Some(encode(&self.index)?);
        self.pending.push(line_cursor(read.cursor, read.checkpoint));
        Ok(())
    }

    fn read_threads(&mut self, root: &Path, key: String, sink: &dyn UsageSink) -> ModelResult<()> {
        let previous = sink.get_cursor(&key)?;
        self.threads = decode(previous.as_ref())?;
        let Some((version, path)) = database_path(root)
            .map_err(|_| ModelError::Io("could not locate Codex title database".into()))?
        else {
            return Ok(());
        };
        let revision = database::revision(&path)
            .map_err(|_| ModelError::Io("could not inspect Codex title database".into()))?;
        let stamp = crate::common::fnv1a64(format!("{revision:?}").as_bytes());
        if self.threads.version == Some(version) && self.threads.stamp == Some(stamp) {
            return Ok(());
        }
        if !admit(&path, revision) {
            return Ok(());
        }
        let same_database = self.threads.version == Some(version)
            && self
                .threads
                .file_id
                .is_none_or(|id| id == file_id(revision));
        self.threads.file_id = Some(file_id(revision));
        let after_ms = same_database.then_some(self.threads.after_ms).flatten();
        let rows = read_threads(&path, after_ms.unwrap_or(i64::MIN))?;
        self.threads.stamp = Some(stamp);
        let old = (!same_database).then(|| std::mem::take(&mut self.threads.names));
        self.threads.version = Some(version);
        self.threads.after_ms = rows.last().map(|row| row.2).or(after_ms);
        for (id, name, _) in rows {
            let prior = self.threads.names.get(&id);
            if old.is_none() && prior != Some(&name) {
                self.changed.insert(id.clone());
            }
            self.threads.names.insert(id, name);
        }
        if let Some(old) = old {
            for id in old.keys().chain(self.threads.names.keys()) {
                if old.get(id) != self.threads.names.get(id) {
                    self.changed.insert(id.clone());
                }
            }
        }
        self.pending.push(FileCursor {
            key,
            parser_state: Some(encode(&self.threads)?),
            ..FileCursor::default()
        });
        Ok(())
    }
}

#[derive(Deserialize)]
struct IndexRow {
    id: String,
    thread_name: Option<String>,
    updated_at: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct IndexName {
    at_ms: Option<i64>,
    name: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct Threads {
    version: Option<u64>,
    stamp: Option<u64>,
    file_id: Option<u64>,
    after_ms: Option<i64>,
    names: BTreeMap<String, ThreadName>,
}

#[derive(Deserialize, PartialEq, Eq, Serialize)]
struct ThreadName {
    name: Option<String>,
    title: Option<String>,
}

fn decode<T: Default + DeserializeOwned>(cursor: Option<&FileCursor>) -> ModelResult<T> {
    cursor
        .and_then(|cursor| cursor.parser_state.as_deref())
        .map(serde_json::from_str)
        .transpose()
        .map(Option::unwrap_or_default)
        .map_err(|_| ModelError::Parse("invalid Codex title cursor state".into()))
}

fn encode(value: &impl Serialize) -> ModelResult<String> {
    serde_json::to_string(value)
        .map_err(|_| ModelError::Parse("could not encode Codex title cursor state".into()))
}

fn database_path(root: &Path) -> io::Result<Option<(u64, PathBuf)>> {
    let mut best = None;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if let Some(version) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix("state_")?.strip_suffix(".sqlite"))
            .and_then(|version| version.parse::<u64>().ok())
            .filter(|version| best.as_ref().is_none_or(|(current, _)| version > current))
        {
            if entry.file_type()?.is_file() {
                best = Some((version, entry.path()));
            }
        }
    }
    Ok(best)
}

fn file_id(revision: Change) -> u64 {
    crate::common::fnv1a64(format!("{:?}", revision.0.created).as_bytes())
}

fn read_threads(path: &Path, after_ms: i64) -> ModelResult<Vec<(String, ThreadName, i64)>> {
    fn db_error(error: rusqlite::Error) -> ModelError {
        database::note_sql_error(&error);
        ModelError::Storage(format!(
            "Codex title database ({:?})",
            error.sqlite_error_code()
        ))
    }

    let conn = database::open(path, None).map_err(database::model_error)?;
    let sql = |name| {
        format!(
            "SELECT id, {name}, title, updated_at_ms FROM threads
         WHERE updated_at_ms >= ?1 ORDER BY updated_at_ms"
        )
    };
    let mut query = match conn.prepare(&sql("name")) {
        Ok(query) => query,
        // Older thread schemas expose the generated title but no user name.
        Err(rusqlite::Error::SqlInputError { msg, .. }) if msg == "no such column: name" => {
            conn.prepare(&sql("NULL")).map_err(db_error)?
        }
        Err(error) => return Err(db_error(error)),
    };
    let rows = query
        .query_map([after_ms], |row| {
            let name: Option<String> = row.get(1)?;
            let title: Option<String> = row.get(2)?;
            Ok((
                row.get(0)?,
                ThreadName {
                    name: name.as_deref().and_then(prompt_title),
                    title: title.as_deref().and_then(prompt_title),
                },
                row.get(3)?,
            ))
        })
        .map_err(db_error)?;
    let rows = rows.collect::<rusqlite::Result<_>>().map_err(db_error)?;
    conn.verify(path).map_err(database::model_error)?;
    Ok(rows)
}
