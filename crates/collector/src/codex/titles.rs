use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    FileCursor, Harness, ModelError, ModelResult, SessionLineage, SyncStats, UsageSink,
};

use crate::capture;
use crate::claude::prompt_title;
use crate::common::{
    admit, cursor_key, database, line_cursor, read_new_lines, strip_line_metadata, Change,
};

use super::lineage::{extract_lineage, merge_lineage};

const HARNESS: Harness = Harness::Codex;
const LINEAGE_SCHEMA: u8 = 1;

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

    pub(super) fn lineage(&self, id: &str) -> Option<&SessionLineage> {
        self.threads.lineages.get(id).filter(|l| !l.is_empty())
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
        let schema_upgraded = self.threads.lineage_schema != LINEAGE_SCHEMA;
        if !admit(&path, revision) {
            return Ok(());
        }
        let same_database = self.threads.version == Some(version)
            && self
                .threads
                .file_id
                .is_none_or(|id| id == file_id(revision));
        self.threads.file_id = Some(file_id(revision));
        let after_ms = (!schema_upgraded && same_database)
            .then_some(self.threads.after_ms)
            .flatten();
        let (rows, edges) = read_threads(&path, after_ms.unwrap_or(i64::MIN))?;
        self.threads.stamp = Some(stamp);
        self.threads.lineage_schema = LINEAGE_SCHEMA;
        let old = (!same_database).then(|| std::mem::take(&mut self.threads.names));
        let old_lineages = (!same_database).then(|| std::mem::take(&mut self.threads.lineages));
        self.threads.version = Some(version);
        self.threads.after_ms = rows.last().map(|row| row.3).or(after_ms);
        for (id, name, mut lin, _) in rows {
            if lin.parent_session_id.is_none() {
                if let Some(parent) = edges.get(&id).filter(|p| p.as_str() != id) {
                    lin.parent_session_id = Some(parent.clone());
                }
            }
            let prior = self.threads.names.get(&id);
            if old.is_none() && prior != Some(&name) {
                self.changed.insert(id.clone());
            }
            self.threads.names.insert(id.clone(), name);

            if !lin.is_empty() {
                let mut merged = self.threads.lineages.get(&id).cloned().unwrap_or_default();
                let before = merged.clone();
                merge_lineage(&mut lin, &before);
                merged = lin;
                if old_lineages.is_none() && merged != before {
                    self.changed.insert(id.clone());
                }
                self.threads.lineages.insert(id, merged);
            }
        }
        for (child, parent) in edges {
            if child == parent {
                continue;
            }
            let entry = self.threads.lineages.entry(child.clone()).or_default();
            if entry.parent_session_id.is_none() {
                entry.parent_session_id = Some(parent);
                if entry.session_kind.is_none() {
                    entry.session_kind = Some(tokencup_model::SessionKind::Subagent);
                }
                if old_lineages.is_none() {
                    self.changed.insert(child);
                }
            }
        }
        if let Some(old) = old {
            for id in old.keys().chain(self.threads.names.keys()) {
                if old.get(id) != self.threads.names.get(id) {
                    self.changed.insert(id.clone());
                }
            }
        }
        if let Some(old_lineages) = old_lineages {
            for id in old_lineages.keys().chain(self.threads.lineages.keys()) {
                if old_lineages.get(id) != self.threads.lineages.get(id) {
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
    #[serde(default)]
    lineage_schema: u8,
    version: Option<u64>,
    stamp: Option<u64>,
    file_id: Option<u64>,
    after_ms: Option<i64>,
    names: BTreeMap<String, ThreadName>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    lineages: BTreeMap<String, SessionLineage>,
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

type ThreadRow = (String, ThreadName, SessionLineage, i64);

fn read_threads(
    path: &Path,
    after_ms: i64,
) -> ModelResult<(Vec<ThreadRow>, HashMap<String, String>)> {
    fn db_error(error: rusqlite::Error) -> ModelError {
        database::note_sql_error(&error);
        ModelError::Storage(format!(
            "Codex title database ({:?})",
            error.sqlite_error_code()
        ))
    }

    let conn = database::open(path, None).map_err(database::model_error)?;
    let mut cols = HashSet::new();
    {
        let mut info = conn
            .prepare("PRAGMA table_info(threads)")
            .map_err(db_error)?;
        let names = info
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(db_error)?;
        for col in names {
            cols.insert(col.map_err(db_error)?);
        }
    }

    let rows: Vec<ThreadRow> = if cols.is_empty() {
        Vec::new()
    } else {
        let col_or_null = |c: &'static str| -> &'static str {
            if cols.contains(c) {
                c
            } else {
                "NULL"
            }
        };
        let updated_col = if cols.contains("updated_at_ms") {
            "updated_at_ms"
        } else if cols.contains("updated_at") {
            "updated_at"
        } else {
            "0"
        };
        let where_clause = if updated_col == "0" {
            String::new()
        } else {
            format!("WHERE {updated_col} >= ?1 ORDER BY {updated_col}")
        };
        let sql = format!(
            "SELECT id, {}, {}, {updated_col}, {}, {}, {}, {}, {} FROM threads {where_clause}",
            col_or_null("name"),
            col_or_null("title"),
            col_or_null("source"),
            col_or_null("agent_role"),
            col_or_null("agent_path"),
            col_or_null("thread_source"),
            col_or_null("reasoning_effort"),
        );
        let mut query = conn.prepare(&sql).map_err(db_error)?;
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ThreadRow> {
            let id: String = row.get(0)?;
            let name: Option<String> = row.get(1)?;
            let title: Option<String> = row.get(2)?;
            let updated: i64 = row.get(3)?;
            let source_raw: Option<String> = row.get(4)?;
            let agent_role: Option<String> = row.get(5)?;
            let agent_path: Option<String> = row.get(6)?;
            let thread_source: Option<String> = row.get(7)?;
            let reasoning_effort: Option<String> = row.get(8)?;

            let source_val = source_raw.map(Value::String);
            let effort = reasoning_effort
                .map(Value::String)
                .and_then(|v| capture::effort(&v));
            let parsed = extract_lineage(
                Some(&id),
                source_val.as_ref(),
                thread_source.as_deref(),
                None,
                agent_role.as_deref(),
                agent_path.as_deref(),
                effort,
            );
            Ok((
                id,
                ThreadName {
                    name: name.as_deref().and_then(prompt_title),
                    title: title.as_deref().and_then(prompt_title),
                },
                parsed.lineage,
                updated,
            ))
        };
        if updated_col == "0" {
            query
                .query_map([], map_row)
                .map_err(db_error)?
                .collect::<rusqlite::Result<_>>()
                .map_err(db_error)?
        } else {
            query
                .query_map([after_ms], map_row)
                .map_err(db_error)?
                .collect::<rusqlite::Result<_>>()
                .map_err(db_error)?
        }
    };

    let mut edges = HashMap::new();
    let has_edges: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'thread_spawn_edges')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if has_edges {
        if let Ok(mut stmt) =
            conn.prepare("SELECT child_thread_id, parent_thread_id FROM thread_spawn_edges")
        {
            if let Ok(iter) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            {
                for pair in iter.flatten() {
                    let child = pair.0.trim().to_owned();
                    let parent = pair.1.trim().to_owned();
                    if !child.is_empty() && !parent.is_empty() && child != parent {
                        edges.insert(child, parent);
                    }
                }
            }
        }
    }

    conn.verify(path).map_err(database::model_error)?;
    Ok((rows, edges))
}

/// Read verifiable `threads` + `thread_spawn_edges` lineage records from the latest
/// closed/open `state_*.sqlite` inside `codex_home` in read-only mode (`tokencup_sqlite_ro`).
/// Used by the paced background lineage backfill so startup live sync stays O(changed).
pub fn read_state_db_lineages(root: &Path) -> ModelResult<HashMap<String, SessionLineage>> {
    let Some((_, path)) = database_path(root)
        .map_err(|_| ModelError::Io("could not locate Codex state database".into()))?
    else {
        return Ok(HashMap::new());
    };
    let revision = database::revision(&path)
        .map_err(|_| ModelError::Io("could not inspect Codex state database".into()))?;
    if !admit(&path, revision) {
        return Ok(HashMap::new());
    }
    let (rows, edges) = read_threads(&path, i64::MIN)?;
    let mut out: HashMap<String, SessionLineage> = HashMap::with_capacity(rows.len() + edges.len());
    for (id, _, mut lin, _) in rows {
        if lin.parent_session_id.is_none() {
            if let Some(parent) = edges.get(&id).filter(|p| p.as_str() != id) {
                lin.parent_session_id = Some(parent.clone());
            }
        }
        if !lin.is_empty() {
            out.insert(id, lin);
        }
    }
    for (child, parent) in edges {
        if child == parent {
            continue;
        }
        let entry = out.entry(child).or_default();
        if entry.parent_session_id.is_none() {
            entry.parent_session_id = Some(parent);
            if entry.session_kind.is_none() {
                entry.session_kind = Some(tokencup_model::SessionKind::Subagent);
            }
        }
    }
    Ok(out)
}
