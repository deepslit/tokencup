// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{Harness, SessionMeta, TokenCounts, UsageEvent};

use crate::claude::prompt_title;
use crate::common::{estimated_latency, normalize_project_path};
use crate::opencode::sqlite::columns;

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Cursor {
    frontier: Option<(i64, String)>,
    row_count: i64,
    pub(super) pending: Vec<i64>,
}

#[derive(Default)]
pub(super) struct Batch {
    pub(super) cursor: Cursor,
    pub(super) sessions: BTreeMap<String, SessionMeta>,
    pub(super) events: Vec<UsageEvent>,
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
    let frontier = conn
        .query_row(
            "SELECT rowid, id FROM model_usage ORDER BY rowid DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let row_count: i64 =
        conn.query_row("SELECT COUNT(*) FROM model_usage", [], |row| row.get(0))?;
    let (after, pending) = incremental_start(conn, previous, frontier.as_ref(), row_count)?;
    let mut batch = Batch {
        cursor: Cursor {
            frontier,
            row_count,
            pending: Vec::new(),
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
        "SELECT m.rowid, m.id, m.model_id, m.input_tokens, m.output_tokens, m.reasoning_tokens,
                m.cache_read_input_tokens, m.cache_creation_input_tokens, m.duration_ms,
                m.time_to_first_token_ms, COALESCE(m.status, 'completed'), m.started_at, m.session_id,
                {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}
         FROM model_usage m {join} WHERE {filter} ORDER BY m.rowid",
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
        batch.events.push(request.event(tools));
        batch
            .sessions
            .entry(request.session.session_id.clone())
            .and_modify(|session| {
                session.started_ms = session.started_ms.min(request.session.started_ms);
                session.last_active_ms = session.last_active_ms.max(request.session.last_active_ms);
            })
            .or_insert(request.session);
    }
    Ok(batch)
}

fn incremental_start<'a>(
    conn: &Connection,
    previous: Option<&'a Cursor>,
    frontier: Option<&(i64, String)>,
    count: i64,
) -> rusqlite::Result<(Option<i64>, &'a [i64])> {
    let (Some(previous), Some((latest, _))) = (previous, frontier) else {
        return Ok((None, &[]));
    };
    let Some((old, old_id)) = previous.frontier.as_ref() else {
        return Ok((None, &[]));
    };
    let expected_appends = latest.checked_sub(*old);
    if expected_appends != count.checked_sub(previous.row_count)
        || latest < old
        || (latest == old && previous.pending.is_empty())
    {
        // A delete, table rewrite, or change without an append can invalidate old rows.
        return Ok((None, &[]));
    }
    let anchor = conn
        .query_row(
            "SELECT id FROM model_usage WHERE rowid = ?1",
            [old],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if anchor.as_ref() == Some(old_id) {
        Ok((Some(*old), &previous.pending))
    } else {
        Ok((None, &[]))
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
        let is_subagent = matches!(task.as_deref(), Some("subagent" | "workflow_child"))
            || (parent.is_some_and(|id| !id.is_empty())
                && !matches!(task.as_deref(), Some("fork" | "workflow_parent")));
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
