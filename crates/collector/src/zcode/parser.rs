// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{Harness, SessionMeta, TokenCounts, UsageEvent};

use crate::claude::prompt_title;
use crate::common::{estimated_latency, normalize_project_path};
use crate::opencode::sqlite::{column_or_null, columns};

/// Unknown fields of older cursors (`row_count`) are ignored. A cursor without `settled`
/// predates the fingerprint and triggers one full read.
#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Cursor {
    frontier: Option<(i64, String)>,
    pub(super) pending: Vec<i64>,
    /// Fingerprint of the rows up to `frontier` that were not pending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settled: Option<Vec<i64>>,
}

#[derive(Default)]
pub(super) struct Batch {
    pub(super) cursor: Cursor,
    pub(super) sessions: BTreeMap<String, SessionMeta>,
    pub(super) events: Vec<UsageEvent>,
    /// The database changed, but no stored request did.
    pub(super) unchanged: bool,
}

enum Start<'a> {
    Full,
    Unchanged,
    After(i64, &'a [i64]),
}

pub(super) fn batch(
    conn: &Connection,
    previous: Option<&Cursor>,
    path: &Path,
) -> rusqlite::Result<Batch> {
    let usage = columns(conn, "model_usage")?;
    if usage.is_empty() {
        return Ok(Batch::default());
    }
    let frontier: Option<(i64, String)> = conn
        .query_row(
            "SELECT rowid, id FROM model_usage ORDER BY rowid DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (after, pending) = match incremental_start(conn, &usage, previous, frontier.as_ref())? {
        Start::Unchanged => {
            return Ok(Batch {
                cursor: previous.cloned().unwrap_or_default(),
                unchanged: true,
                ..Batch::default()
            })
        }
        Start::Full => (None, &[][..]),
        Start::After(after, pending) => (Some(after), pending),
    };
    let mut batch = Batch {
        cursor: Cursor {
            frontier,
            ..Cursor::default()
        },
        ..Batch::default()
    };

    let sessions = columns(conn, "session")?;
    let join = if sessions.contains("id") {
        "LEFT JOIN session s ON m.session_id = s.id"
    } else {
        ""
    };
    let sql = format!(
        "SELECT m.rowid, m.id, m.model_id, m.input_tokens, m.output_tokens, {},
                m.cache_read_input_tokens, m.cache_creation_input_tokens, {},
                {}, COALESCE(m.status, 'completed'), m.started_at, m.session_id,
                {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}
         FROM model_usage m {join} WHERE {filter} ORDER BY m.rowid",
        field(&usage, "m", "reasoning_tokens"),
        field(&usage, "m", "duration_ms"),
        field(&usage, "m", "time_to_first_token_ms"),
        field(&sessions, "s", "title"),
        field(&sessions, "s", "directory"),
        field(&sessions, "s", "time_created"),
        field(&sessions, "s", "time_updated"),
        field(&sessions, "s", "parent_id"),
        field(&sessions, "s", "task_type"),
        field(&sessions, "s", "git_branch"),
        field(&usage, "m", "message_id"),
        field(&usage, "m", "finished_at"),
        field(&usage, "m", "error_message"),
        field(&usage, "m", "reasoning_effort"),
        filter = if after.is_some() {
            "m.rowid IN (SELECT rowid FROM model_usage WHERE rowid > ?1 UNION SELECT value FROM json_each(?2))"
        } else {
            "1"
        },
    );
    let mut query = conn.prepare(&sql)?;
    let mut rows = if let Some(after) = after {
        let pending = Value::from(pending).to_string();
        query.query(params![after, pending])?
    } else {
        query.query([])?
    };
    let parts = columns(conn, "part")?;
    let has_parts = ["session_id", "message_id", "data"]
        .into_iter()
        .all(|column| parts.contains(column));
    let mut tree = Tree::new(conn, &sessions);
    while let Some(row) = rows.next()? {
        let status: String = row.get(10)?;
        if status == "running" {
            batch.cursor.pending.push(row.get(0)?);
            continue;
        }
        let Some(request) = Request::read(row, &status, path)? else {
            continue;
        };
        let tools = match request.message_id.as_deref().filter(|_| has_parts) {
            Some(message) => read_tools(conn, &request.session.session_id, message)?,
            None => (0, Vec::new()),
        };
        let mut event = request.event(tools);
        let mut session = request.session;
        if let Some(root) = request
            .parent
            .as_deref()
            .filter(|_| request.is_subagent)
            .map(|parent| tree.root(&session.session_id, parent))
            .transpose()?
            .flatten()
        {
            // Subagent usage belongs to the session that started it, like the
            // transcript readers do with their subagent files.
            let meta = tree.meta(&root, path)?;
            event.session_id.clone_from(&root);
            event.cwd = event.cwd.or_else(|| meta.as_ref()?.cwd.clone());
            event.git_branch = event
                .git_branch
                .or_else(|| meta.as_ref()?.git_branch.clone());
            let child = (session.started_ms, session.last_active_ms);
            session = meta.unwrap_or(SessionMeta {
                session_id: root,
                title: None,
                ..session
            });
            session.started_ms = session.started_ms.min(child.0).min(event.ts_ms);
            session.last_active_ms = session.last_active_ms.max(child.1).max(event.ts_ms);
        }
        batch.events.push(event);
        batch
            .sessions
            .entry(session.session_id.clone())
            .and_modify(|stored| {
                stored.started_ms = stored.started_ms.min(session.started_ms);
                stored.last_active_ms = stored.last_active_ms.max(session.last_active_ms);
            })
            .or_insert(session);
    }
    if let Some((latest, _)) = &batch.cursor.frontier {
        batch.cursor.settled = Some(fingerprint(conn, &usage, *latest, &batch.cursor.pending)?);
    }
    Ok(batch)
}

/// Where to resume. A full read is needed after a delete, a table rewrite, a change to
/// a request already read, or with a cursor from before the fingerprint.
fn incremental_start<'a>(
    conn: &Connection,
    usage: &HashSet<String>,
    previous: Option<&'a Cursor>,
    frontier: Option<&(i64, String)>,
) -> rusqlite::Result<Start<'a>> {
    let (Some(previous), Some((latest, _))) = (previous, frontier) else {
        return Ok(Start::Full);
    };
    let (Some((old, old_id)), Some(settled)) =
        (previous.frontier.as_ref(), previous.settled.as_ref())
    else {
        return Ok(Start::Full);
    };
    if latest < old {
        return Ok(Start::Full);
    }
    let anchor = conn
        .query_row(
            "SELECT id FROM model_usage WHERE rowid = ?1",
            [old],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if anchor.as_ref() != Some(old_id)
        || fingerprint(conn, usage, *old, &previous.pending)? != *settled
    {
        return Ok(Start::Full);
    }
    if latest == old && previous.pending.is_empty() {
        // Sessions, messages and parts change during a chat; stored requests did not.
        return Ok(Start::Unchanged);
    }
    Ok(Start::After(*old, &previous.pending))
}

/// Counts and column totals of the rows up to `through` that are not pending. One pass
/// over `model_usage`, no rows returned. Totals are cast to integers so the stored
/// cursor compares exactly.
fn fingerprint(
    conn: &Connection,
    usage: &HashSet<String>,
    through: i64,
    pending: &[i64],
) -> rusqlite::Result<Vec<i64>> {
    const TOTALS: [&str; 10] = [
        "input_tokens",
        "output_tokens",
        "reasoning_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
        "duration_ms",
        "time_to_first_token_ms",
        "started_at",
        "finished_at",
        "length(model_id)",
    ];
    let totals = TOTALS
        .iter()
        .map(|column| {
            let name = column
                .strip_prefix("length(")
                .and_then(|rest| rest.strip_suffix(')'))
                .unwrap_or(column);
            let expression = column_or_null(usage, name);
            if expression == "NULL" {
                "0".to_owned()
            } else {
                format!("CAST(TOTAL({column}) AS INTEGER)")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let status = column_or_null(usage, "status");
    let sql = format!(
        "SELECT COUNT(*), {totals},
                TOTAL(CASE WHEN COALESCE({status}, 'completed') = 'completed' THEN 0 ELSE 1 END),
                TOTAL(length({status}))
         FROM model_usage
         WHERE rowid <= ?1 AND rowid NOT IN (SELECT value FROM json_each(?2))"
    );
    let pending = Value::from(pending).to_string();
    conn.query_row(&sql, params![through, pending], |row| {
        (0..TOTALS.len() + 3)
            .map(|index| match row.get_ref(index)? {
                rusqlite::types::ValueRef::Integer(value) => Ok(value),
                rusqlite::types::ValueRef::Real(value) => Ok(value as i64),
                _ => Ok(0),
            })
            .collect()
    })
}

fn is_child(task: Option<&str>, parent: Option<&str>) -> bool {
    matches!(task, Some("subagent" | "workflow_child"))
        || (parent.is_some_and(|id| !id.is_empty())
            && !matches!(task, Some("fork" | "workflow_parent")))
}

/// Child session -> (parent session, task type of the child).
type Parents = HashMap<String, (String, Option<String>)>;

fn parents(conn: &Connection, sessions: &HashSet<String>) -> rusqlite::Result<Parents> {
    let mut parents = HashMap::new();
    if !(sessions.contains("id") && sessions.contains("parent_id")) {
        return Ok(parents);
    }
    let mut query = conn.prepare(&format!(
        "SELECT id, parent_id, {} FROM session WHERE parent_id IS NOT NULL AND parent_id != ''",
        column_or_null(sessions, "task_type")
    ))?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        if let (Some(id), Some(parent)) = (
            row.get::<_, Option<String>>(0)?,
            row.get::<_, Option<String>>(1)?,
        ) {
            parents.insert(id, (parent, row.get(2)?));
        }
    }
    Ok(parents)
}

/// Walk up from a subagent session to the first session that is not a subagent.
/// `None` for a parent loop: the session then stays on its own.
fn walk(parents: &Parents, session: &str, parent: &str) -> Option<String> {
    if parent.is_empty() || parent == session {
        return None;
    }
    let mut seen = HashSet::from([session]);
    let mut current = parent;
    while let Some((next, task)) = parents.get(current) {
        if !is_child(task.as_deref(), Some(next)) {
            break;
        }
        if !seen.insert(current) || seen.contains(next.as_str()) {
            return None;
        }
        current = next;
    }
    Some(current.to_owned())
}

/// The top-level session of every subagent session.
pub(super) fn subagent_roots(conn: &Connection) -> rusqlite::Result<HashMap<String, String>> {
    let parents = parents(conn, &columns(conn, "session")?)?;
    Ok(parents
        .iter()
        .filter(|(_, (parent, task))| is_child(task.as_deref(), Some(parent)))
        .filter_map(|(id, (parent, _))| Some((id.clone(), walk(&parents, id, parent)?)))
        .collect())
}

/// Session parents, read once per batch and only when a subagent request is found.
struct Tree<'a> {
    conn: &'a Connection,
    sessions: &'a HashSet<String>,
    parents: Option<Parents>,
    metas: HashMap<String, Option<SessionMeta>>,
}

impl<'a> Tree<'a> {
    fn new(conn: &'a Connection, sessions: &'a HashSet<String>) -> Self {
        Self {
            conn,
            sessions,
            parents: None,
            metas: HashMap::new(),
        }
    }

    /// The top-level session above a subagent session, or `None` for a parent loop.
    fn root(&mut self, session: &str, parent: &str) -> rusqlite::Result<Option<String>> {
        if self.parents.is_none() {
            self.parents = Some(parents(self.conn, self.sessions)?);
        }
        Ok(self
            .parents
            .as_ref()
            .and_then(|parents| walk(parents, session, parent)))
    }

    fn meta(&mut self, id: &str, path: &Path) -> rusqlite::Result<Option<SessionMeta>> {
        if let Some(meta) = self.metas.get(id) {
            return Ok(meta.clone());
        }
        let meta = if self.sessions.contains("id") {
            let column = |name| column_or_null(self.sessions, name);
            self.conn
                .query_row(
                    &format!(
                        "SELECT {}, {}, {}, {}, {} FROM session WHERE id = ?1",
                        column("title"),
                        column("directory"),
                        column("time_created"),
                        column("time_updated"),
                        column("git_branch"),
                    ),
                    [id],
                    |row| {
                        let created: Option<i64> = row.get(2)?;
                        let updated: Option<i64> = row.get(3)?;
                        Ok(SessionMeta {
                            harness: Harness::Zcode,
                            session_id: id.to_owned(),
                            cwd: row
                                .get::<_, Option<String>>(1)?
                                .as_deref()
                                .and_then(normalize_project_path),
                            project_id: None,
                            git_branch: row.get(4)?,
                            title: row
                                .get::<_, Option<String>>(0)?
                                .as_deref()
                                .and_then(prompt_title),
                            started_ms: created.or(updated).unwrap_or(i64::MAX),
                            last_active_ms: updated.or(created).unwrap_or(i64::MIN),
                            source_path: Some(path.to_string_lossy().into_owned()),
                        })
                    },
                )
                .optional()?
        } else {
            None
        };
        self.metas.insert(id.to_owned(), meta.clone());
        Ok(meta)
    }
}

fn field(columns: &HashSet<String>, alias: &str, name: &str) -> String {
    if columns.contains(name) {
        format!("{alias}.{name}")
    } else {
        "NULL".into()
    }
}

struct Request {
    id: String,
    model: String,
    tokens: TokenCounts,
    timestamp: i64,
    duration: Option<i64>,
    timing_estimated: bool,
    ttft: Option<i64>,
    is_error: bool,
    capture: tokencup_model::RequestCapture,
    is_subagent: bool,
    /// The session that started this one, for a subagent session.
    parent: Option<String>,
    message_id: Option<String>,
    session: SessionMeta,
}

impl Request {
    fn read(row: &Row<'_>, status: &str, path: &Path) -> rusqlite::Result<Option<Self>> {
        let count = |index| {
            row.get::<_, Option<i64>>(index)
                .map(|n| n.unwrap_or(0).max(0) as u64)
        };
        let cache_read = count(6)?;
        let cache_write = count(7)?;
        let output = count(4)?;
        let tokens = TokenCounts {
            input: count(3)?
                .saturating_sub(cache_read)
                .saturating_sub(cache_write),
            output,
            cache_read,
            cache_write,
            reasoning: count(5)?.min(output),
            ..TokenCounts::default()
        };
        let is_error = matches!(
            status,
            "error" | "failed" | "cancelled" | "canceled" | "aborted"
        );
        if tokens == TokenCounts::default() && !is_error {
            return Ok(None);
        }
        let id: String = row.get(1)?;
        let start = row.get::<_, Option<i64>>(11)?.filter(|time| *time > 0);
        let reported_duration = row.get::<_, Option<i64>>(8)?.filter(|ms| *ms >= 0);
        let finished = row.get::<_, Option<i64>>(21)?.filter(|time| *time > 0);
        let duration = reported_duration.or_else(|| estimated_latency(start?, finished?));
        let created: Option<i64> = row.get(15)?;
        let updated: Option<i64> = row.get(16)?;
        let timestamp = finished
            .or_else(|| start.map(|time| time.saturating_add(duration.unwrap_or(0))))
            .or(updated)
            .or(created)
            .unwrap_or(0);
        let task: Option<String> = row.get(18)?;
        let parent: Option<String> = row.get(17)?;
        let is_subagent = is_child(task.as_deref(), parent.as_deref());
        let session_id = row
            .get::<_, Option<String>>(12)?
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| format!("request:{id}"));
        let session = SessionMeta {
            harness: Harness::Zcode,
            session_id,
            cwd: row
                .get::<_, Option<String>>(14)?
                .as_deref()
                .and_then(normalize_project_path),
            project_id: None,
            git_branch: row.get(19)?,
            title: row
                .get::<_, Option<String>>(13)?
                .as_deref()
                .and_then(prompt_title),
            started_ms: created.or(start).unwrap_or(timestamp),
            last_active_ms: updated.unwrap_or(timestamp).max(timestamp),
            source_path: Some(path.to_string_lossy().into_owned()),
        };
        Ok(Some(Self {
            id,
            model: row
                .get::<_, Option<String>>(2)?
                .filter(|model| !model.is_empty())
                .unwrap_or_else(|| "unknown".into()),
            tokens,
            timestamp,
            duration,
            timing_estimated: reported_duration.is_none() && duration.is_some(),
            ttft: row.get::<_, Option<i64>>(9)?.filter(|ms| *ms > 0),
            is_error,
            capture: tokencup_model::RequestCapture {
                observed: true,
                error_kind: if is_error {
                    Some(crate::capture::classify(
                        None,
                        &row.get::<_, Option<String>>(22)?.unwrap_or_default(),
                    ))
                } else {
                    None
                },
                effort: row
                    .get::<_, Option<String>>(23)?
                    .and_then(|value| crate::capture::effort(&Value::String(value))),
            },
            is_subagent,
            parent: parent.filter(|id| !id.is_empty()),
            message_id: row.get(20)?,
            session,
        }))
    }

    fn event(&self, (tool_calls, tool_names): (u32, Vec<String>)) -> UsageEvent {
        UsageEvent {
            id: format!("zcode:{}", self.id),
            harness: self.session.harness,
            session_id: self.session.session_id.clone(),
            cwd: self.session.cwd.clone(),
            project_id: None,
            git_branch: self.session.git_branch.clone(),
            model: self.model.clone(),
            ts_ms: self.timestamp,
            tokens: self.tokens,
            cost_usd: None,
            latency_ms: self.duration,
            ttft_ms: self.ttft,
            timing_estimated: self.timing_estimated,
            tool_calls,
            tool_names,
            is_error: self.is_error,
            capture: self.capture.clone(),
            is_subagent: self.is_subagent,
        }
    }
}

fn read_tools(
    conn: &Connection,
    session: &str,
    message: &str,
) -> rusqlite::Result<(u32, Vec<String>)> {
    let mut query =
        conn.prepare("SELECT data FROM part WHERE session_id = ?1 AND message_id = ?2")?;
    let mut rows = query.query([session, message])?;
    let mut count = 0u32;
    let mut names = BTreeSet::new();
    while let Some(row) = rows.next()? {
        let data: String = row.get(0)?;
        let Ok(part) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        if part["type"] == "tool" {
            if let Some(name) = part["tool"].as_str().filter(|name| !name.is_empty()) {
                count = count.saturating_add(1);
                names.insert(name.to_owned());
            }
        }
    }
    Ok((count, names.into_iter().collect()))
}
