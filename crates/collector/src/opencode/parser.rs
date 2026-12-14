// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    CaptureBatch, CapturedTool, Harness, SessionFactKind, SessionMeta, TokenCounts, TurnOutcome,
    UsageEvent,
};

use crate::common::{estimated_latency, fnv1a64, normalize_project_path};
use crate::live::{Marker as TurnMarker, Timeline};
use crate::{capture, claude::prompt_title};

use super::sqlite::{column_or_null, columns};

pub(super) struct Layout {
    index: usize,
    session: &'static str,
    message: &'static str,
    message_kind: &'static str,
    part: Option<&'static str>,
    part_kind: &'static str,
    part_updated: &'static str,
    part_identity: &'static str,
    part_created: &'static str,
    parent: &'static str,
    branch: &'static str,
}

impl Layout {
    pub(super) fn detect(conn: &Connection) -> rusqlite::Result<Vec<Self>> {
        let mut layouts = Vec::new();
        for (index, (session, message, part, kind)) in [
            ("session", "message", "part", "NULL"),
            ("session_v2", "session_message", "session_part", "type"),
        ]
        .into_iter()
        .enumerate()
        {
            let session_columns = columns(conn, session)?;
            if session_columns.is_empty() || columns(conn, message)?.is_empty() {
                continue;
            }
            let part_columns = columns(conn, part)?;
            layouts.push(Self {
                index,
                session,
                message,
                message_kind: kind,
                part: (!part_columns.is_empty()).then_some(part),
                part_kind: column_or_null(&part_columns, "type"),
                part_updated: column_or_null(&part_columns, "time_updated"),
                part_identity: if part_columns.contains("id") {
                    "id"
                } else if part_columns.contains("ordinal") {
                    "message_id || ':' || ordinal"
                } else {
                    "message_id || ':' || rowid"
                },
                part_created: if part_columns.contains("time_created") {
                    "time_created"
                } else {
                    column_or_null(&part_columns, "time_updated")
                },
                parent: column_or_null(&session_columns, "parent_id"),
                branch: column_or_null(&session_columns, "git_branch"),
            });
        }
        Ok(layouts)
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Marker {
    layouts: [Option<LayoutMark>; 2],
    pub(super) incomplete: bool,
}

impl Marker {
    pub(super) fn same_as(&self, other: &Self) -> bool {
        !self.incomplete && self.layouts == other.layouts
    }

    fn subagent(&self) -> bool {
        self.layouts.iter().flatten().any(|mark| mark.subagent)
    }
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct LayoutMark {
    metadata: u64,
    message_count: i64,
    message_updated: Option<i64>,
    part_count: i64,
    part_updated: Option<i64>,
    subagent: bool,
}

pub(super) fn sessions(
    conn: &Connection,
    layouts: &[Layout],
) -> rusqlite::Result<BTreeMap<String, (Marker, SessionMeta)>> {
    let mut sessions = BTreeMap::<String, (Marker, SessionMeta)>::new();
    for layout in layouts {
        let (parts_join, part_fields) = match layout.part {
            Some(part) => (
                format!(
                    "LEFT JOIN (SELECT session_id, COUNT(*) AS n, MAX({}) AS updated
                         FROM {part} GROUP BY session_id) p ON p.session_id = s.id",
                    layout.part_updated
                ),
                "COALESCE(p.n, 0), p.updated",
            ),
            None => (String::new(), "0, NULL"),
        };
        let sql = format!(
            "SELECT s.id, s.title, s.directory, s.time_created, s.time_updated, {parent}, {branch},
                    COALESCE(m.n, 0), m.updated, {part_fields}
             FROM {session} s
             LEFT JOIN (SELECT session_id, COUNT(*) AS n, MAX(time_updated) AS updated
                        FROM {message} GROUP BY session_id) m ON s.id = m.session_id
             {parts_join}",
            session = layout.session,
            message = layout.message,
            parent = layout.parent,
            branch = layout.branch,
        );
        let mut query = conn.prepare(&sql)?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let title: Option<String> = row.get(1)?;
            let cwd: Option<String> = row.get(2)?;
            let created: i64 = row.get(3)?;
            let updated: i64 = row.get(4)?;
            let parent: Option<String> = row.get(5)?;
            let branch: Option<String> = row.get(6)?;
            let message_updated: Option<i64> = row.get(8)?;
            let part_updated: Option<i64> = row.get(10)?;
            let project_path = cwd.as_deref().and_then(normalize_project_path);
            let title = title.as_deref().and_then(prompt_title);
            let last_active_ms = message_updated
                .into_iter()
                .chain(part_updated)
                .fold(updated.max(created), i64::max);
            let meta = SessionMeta {
                harness: Harness::Opencode,
                session_id: id.clone(),
                title,
                cwd: project_path,
                project_id: None,
                git_branch: branch,
                started_ms: created,
                last_active_ms,
                source_path: None,
            };
            let metadata = fnv1a64(
                format!(
                    "{created:?} {updated:?} {:?} {:?} {:?}",
                    meta.cwd, meta.title, meta.git_branch
                )
                .as_bytes(),
            );
            let mark = LayoutMark {
                metadata,
                message_count: row.get(7)?,
                message_updated,
                part_count: row.get(9)?,
                part_updated,
                subagent: parent.is_some_and(|parent| !parent.is_empty()),
            };
            let (marker, best) = sessions
                .entry(id)
                .or_insert_with(|| (Marker::default(), meta.clone()));
            marker.layouts[layout.index] = Some(mark);
            if meta.last_active_ms >= best.last_active_ms {
                merge_meta(best, meta);
            } else {
                best.started_ms = best.started_ms.min(meta.started_ms);
                best.title = best.title.take().or(meta.title);
                best.cwd = best.cwd.take().or(meta.cwd);
                best.git_branch = best.git_branch.take().or(meta.git_branch);
            }
        }
    }
    Ok(sessions)
}

fn merge_meta(best: &mut SessionMeta, newer: SessionMeta) {
    best.started_ms = best.started_ms.min(newer.started_ms);
    best.last_active_ms = newer.last_active_ms;
    best.title = newer.title.or(best.title.take());
    best.cwd = newer.cwd.or(best.cwd.take());
    best.git_branch = newer.git_branch.or(best.git_branch.take());
}

struct Message {
    data: String,
    kind: Option<String>,
    created: i64,
    updated: i64,
    layout: usize,
}

pub(super) struct SessionEvents {
    pub events: Vec<UsageEvent>,
    pub incomplete: bool,
    pub turn_totals: Option<(u64, u64)>,
    pub capture: CaptureBatch,
}

pub(super) fn events(
    conn: &Connection,
    layouts: &[Layout],
    session: &mut SessionMeta,
    marker: &Marker,
) -> rusqlite::Result<SessionEvents> {
    let mut messages = BTreeMap::<String, Message>::new();
    for layout in layouts {
        let sql = format!(
            "SELECT id, data, {}, time_created, time_updated FROM {}
             WHERE session_id = ?1",
            layout.message_kind, layout.message
        );
        let mut query = conn.prepare(&sql)?;
        let mut rows = query.query([&session.session_id])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let updated = row.get(4)?;
            if messages
                .get(&id)
                .is_some_and(|message| message.updated > updated)
            {
                continue;
            }
            messages.insert(
                id,
                Message {
                    data: row.get(1)?,
                    kind: row.get(2)?,
                    created: row.get(3)?,
                    updated,
                    layout: layout.index,
                },
            );
        }
    }

    let mut parts = [HashMap::new(), HashMap::new()];
    for layout in layouts {
        if let Some(table) = layout.part {
            parts[layout.index] = read_tools(conn, table, layout, &session.session_id)?;
        }
    }
    let mut events = Vec::new();
    let mut incomplete = false;
    let mut boundaries = Vec::new();
    let mut capture = CaptureBatch {
        reset: true,
        ..CaptureBatch::default()
    };
    let mut capture_rows = Vec::new();
    let subagent = marker.subagent();
    for (id, row) in messages {
        let Ok(data) = serde_json::from_str::<Value>(&row.data) else {
            continue;
        };
        let kind = row.kind.as_deref().or(data["role"].as_str());
        if kind == Some("user") {
            if !subagent {
                boundaries.push((row.created, TurnMarker::Prompt));
            }
            let parts = parts[row.layout].remove(&id).unwrap_or_default();
            if parts.compaction.is_some() {
                capture::fact(
                    &mut capture,
                    id,
                    row.created,
                    SessionFactKind::Compaction,
                    parts.compaction.as_deref(),
                    None,
                );
            } else {
                let chars = parts.prompt_chars.or_else(|| {
                    data["content"]
                        .as_str()
                        .map(|text| text.chars().count() as u64)
                });
                if let Some(chars) = chars {
                    capture_rows.push((row.created, CaptureRow::Prompt { id, chars }));
                }
            }
            continue;
        }
        if kind == Some("compaction") {
            capture::fact(
                &mut capture,
                id.clone(),
                row.created,
                SessionFactKind::Compaction,
                data["trigger"].as_str(),
                None,
            );
        }
        if !matches!(kind, Some("assistant" | "compaction")) {
            continue;
        }
        let parsed = Parsed::from_data(&data, kind == Some("compaction"), &row);
        match parsed {
            Parsed::Pending => incomplete = true,
            Parsed::Ready(fields) => {
                let mut tools = parts[row.layout].remove(&id).unwrap_or_default();
                session.last_active_ms = session.last_active_ms.max(fields.timestamp);
                if !subagent && kind == Some("assistant") {
                    let finish = data["finish"].as_str();
                    boundaries.push((
                        fields.timestamp,
                        TurnMarker::Assistant {
                            response: None,
                            tokens: None,
                            tools: Vec::new(),
                            final_message: matches!(finish, Some("stop" | "length" | "error")),
                            inference: finish != Some("tool-calls") && tools.count == 0,
                        },
                    ));
                }
                for tool in &mut tools.capture {
                    if tool.started_ms == 0 {
                        tool.started_ms = fields.timestamp;
                    }
                }
                if kind == Some("assistant") {
                    capture_rows.push((
                        row.created,
                        CaptureRow::Response {
                            end: fields.timestamp,
                            latency: fields.latency,
                            tools: std::mem::take(&mut tools.capture),
                            outcome: if fields.is_error {
                                if matches!(
                                    data["error"]["name"].as_str(),
                                    Some("MessageAbortedError" | "AbortError")
                                ) {
                                    TurnOutcome::Interrupted
                                } else {
                                    TurnOutcome::Error
                                }
                            } else {
                                TurnOutcome::Completed
                            },
                        },
                    ));
                }
                events.push(fields.event(id, session, tools, subagent));
            }
            Parsed::Ignore => {}
        }
    }
    if session.cwd.is_none() {
        session.cwd = events.iter().find_map(|event| event.cwd.clone());
        for event in &mut events {
            if event.cwd.is_none() {
                event.cwd.clone_from(&session.cwd);
            }
        }
    }
    if session.title.is_none() {
        session.title = session
            .cwd
            .as_deref()
            .and_then(|path| path.rsplit('/').find(|part| !part.is_empty()))
            .and_then(prompt_title);
    }
    boundaries.sort_by_key(|(time, _)| *time);
    let mut turns = Timeline::default();
    for (time, marker) in boundaries {
        turns.apply(time, marker);
    }
    Ok(SessionEvents {
        events,
        incomplete,
        turn_totals: turns.totals(),
        capture: build_capture(capture, capture_rows),
    })
}

#[derive(Default)]
struct Tools {
    count: u32,
    names: BTreeSet<String>,
    prompt_chars: Option<u64>,
    compaction: Option<String>,
    capture: Vec<CapturedTool>,
}

fn read_tools(
    conn: &Connection,
    table: &str,
    layout: &Layout,
    session: &str,
) -> rusqlite::Result<HashMap<String, Tools>> {
    let mut query = conn.prepare(&format!(
        "SELECT message_id, {}, data, {}, {} FROM {table} WHERE session_id = ?1",
        layout.part_kind, layout.part_identity, layout.part_created,
    ))?;
    let mut rows = query.query([session])?;
    let mut tools = HashMap::<String, Tools>::new();
    while let Some(row) = rows.next()? {
        let kind: Option<String> = row.get(1)?;
        if kind
            .as_deref()
            .is_some_and(|kind| !matches!(kind, "tool" | "text" | "compaction"))
        {
            continue;
        }
        let raw: String = row.get(2)?;
        let Ok(data) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let kind = kind.as_deref().or(data["type"].as_str());
        match kind {
            Some("tool") => {
                let Some(name) = data["tool"].as_str().filter(|name| !name.is_empty()) else {
                    continue;
                };
                let entry = tools.entry(row.get(0)?).or_default();
                entry.count = entry.count.saturating_add(1);
                entry.names.insert(name.to_owned());
                let state = &data["state"];
                let name = capture::tool_name(name, None);
                let input = &state["input"];
                let success = match state["status"].as_str() {
                    Some("completed") => Some(true),
                    Some("error") => Some(false),
                    _ => None,
                };
                let edits = if success == Some(false) {
                    Vec::new()
                } else if matches!(name.as_str(), "Edit" | "Write") {
                    capture::claude_edits(input)
                } else if name == "apply_patch" {
                    input["patchText"]
                        .as_str()
                        .map(capture::patch_edits)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                entry.capture.push(CapturedTool {
                    id: row.get(3)?,
                    turn_id: None,
                    command: (name == "Bash")
                        .then(|| capture::command_head(&input["command"]))
                        .flatten(),
                    name,
                    started_ms: state["time"]["start"]
                        .as_i64()
                        .or(row.get::<_, Option<i64>>(4)?)
                        .unwrap_or_default(),
                    ended_ms: state["time"]["end"].as_i64(),
                    success,
                    edits,
                });
            }
            Some("text") if data["synthetic"] != true && data["ignored"] != true => {
                if let Some(text) = data["text"].as_str() {
                    let entry = tools.entry(row.get(0)?).or_default();
                    *entry.prompt_chars.get_or_insert(0) += text.chars().count() as u64;
                }
            }
            Some("compaction") => {
                let entry = tools.entry(row.get(0)?).or_default();
                entry.compaction = Some(
                    if data["auto"] == true {
                        "auto"
                    } else {
                        "manual"
                    }
                    .into(),
                );
            }
            _ => {}
        }
    }
    Ok(tools)
}

enum CaptureRow {
    Prompt {
        id: String,
        chars: u64,
    },
    Response {
        end: i64,
        latency: Option<i64>,
        tools: Vec<CapturedTool>,
        outcome: TurnOutcome,
    },
}

fn build_capture(mut batch: CaptureBatch, mut rows: Vec<(i64, CaptureRow)>) -> CaptureBatch {
    rows.sort_by_key(|(time, _)| *time);
    let mut capture = capture::Timeline::default();
    let mut last = None;
    for (time, row) in rows {
        match row {
            CaptureRow::Prompt { id, chars } => {
                if let Some((end, outcome)) = last.take() {
                    capture.finish(end, Some(outcome), &mut batch);
                }
                capture.start(&id, time, &mut batch);
                capture.prompt(chars, time);
            }
            CaptureRow::Response {
                end,
                latency,
                mut tools,
                outcome,
            } => {
                capture.record_model(end, latency);
                let mut last_end = end;
                tools.sort_by_key(|tool| tool.started_ms);
                for tool in tools {
                    last_end = last_end.max(tool.ended_ms.unwrap_or(tool.started_ms));
                    capture.snapshot_tool(tool, &mut batch);
                }
                last = Some((last_end, outcome));
            }
        }
    }
    if let Some((end, outcome)) = last {
        capture.finish(end, Some(outcome), &mut batch);
    }
    batch
}

enum Parsed {
    Pending,
    Ready(Response),
    Ignore,
}

struct Response {
    model: String,
    tokens: TokenCounts,
    timestamp: i64,
    latency: Option<i64>,
    is_error: bool,
    capture: tokencup_model::RequestCapture,
    cwd: Option<String>,
}

impl Parsed {
    fn from_data(data: &Value, compaction: bool, row: &Message) -> Self {
        let time = &data["time"];
        let status = data["status"].as_str();
        let completed = time["completed"].as_i64();
        let is_error = matches!(
            status,
            Some("failed" | "error" | "aborted" | "cancelled" | "canceled")
        ) || !data["error"].is_null();
        if data["tokens"].is_null() && !is_error {
            return Self::Ignore;
        }
        let terminal = if compaction {
            status == Some("completed") || is_error
        } else {
            completed.is_some()
        };
        if !terminal {
            return Self::Pending;
        }
        let counts = &data["tokens"];
        let count = |value: &Value| value.as_u64().unwrap_or(0);
        let reasoning = count(&counts["reasoning"]);
        let tokens = TokenCounts {
            input: count(&counts["input"]),
            output: count(&counts["output"]).saturating_add(reasoning),
            cache_read: count(&counts["cache"]["read"]),
            cache_write: count(&counts["cache"]["write"]),
            reasoning,
            ..TokenCounts::default()
        };
        if tokens == TokenCounts::default() && !is_error {
            return Self::Ignore;
        }
        let created = time["created"].as_i64().unwrap_or(row.created);
        let streamed = time["streamed"].as_i64().filter(|end| *end > created);
        let end = streamed.or(completed);
        let latency = end
            .filter(|_| created > 0)
            .and_then(|end| estimated_latency(created, end));
        let timestamp = end.unwrap_or(row.updated).max(created);
        Self::Ready(Response {
            model: data["modelID"]
                .as_str()
                .or(data["model"].as_str())
                .or(data["model"]["id"].as_str())
                .unwrap_or("unknown")
                .to_owned(),
            tokens,
            timestamp,
            latency,
            is_error,
            capture: tokencup_model::RequestCapture {
                observed: true,
                error_kind: is_error.then(|| crate::capture::error_value(&data["error"])),
                effort: crate::capture::effort(&data["variant"])
                    .or_else(|| crate::capture::effort(&data["reasoningEffort"])),
            },
            cwd: data["path"]["cwd"]
                .as_str()
                .and_then(normalize_project_path),
        })
    }
}

impl Response {
    fn event(
        self,
        id: String,
        session: &SessionMeta,
        tools: Tools,
        is_subagent: bool,
    ) -> UsageEvent {
        UsageEvent {
            id: format!("opencode:{}:{id}", session.session_id),
            harness: session.harness,
            session_id: session.session_id.clone(),
            cwd: session.cwd.clone().or(self.cwd),
            project_id: None,
            git_branch: session.git_branch.clone(),
            model: self.model,
            ts_ms: self.timestamp,
            tokens: self.tokens,
            cost_usd: None,
            latency_ms: self.latency,
            ttft_ms: None,
            timing_estimated: self.latency.is_some(),
            tool_calls: tools.count,
            tool_names: tools.names.into_iter().collect(),
            is_error: self.is_error,
            capture: self.capture,
            is_subagent,
        }
    }
}
