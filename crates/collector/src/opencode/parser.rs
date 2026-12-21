// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension};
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
    message_seq: &'static str,
    part: Option<&'static str>,
    part_kind: &'static str,
    part_updated: &'static str,
    part_identity: &'static str,
    part_created: &'static str,
    parent: &'static str,
    branch: &'static str,
    project_id: &'static str,
    agent: &'static str,
    fork_session: &'static str,
    fork_boundary: &'static str,
    fork_message: &'static str,
    fork_seq: &'static str,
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
            let message_columns = columns(conn, message)?;
            if session_columns.is_empty() || message_columns.is_empty() {
                continue;
            }
            let part_columns = columns(conn, part)?;
            layouts.push(Self {
                index,
                session,
                message,
                message_kind: kind,
                message_seq: column_or_null(&message_columns, "seq"),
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
                project_id: column_or_null(&session_columns, "project_id"),
                agent: column_or_null(&session_columns, "agent"),
                fork_session: column_or_null(&session_columns, "fork_session_id"),
                fork_boundary: column_or_null(&session_columns, "fork_boundary"),
                fork_message: column_or_null(&session_columns, "fork_message_id"),
                fork_seq: column_or_null(&session_columns, "fork_seq"),
            });
        }
        Ok(layouts)
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ForkInfo {
    session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    boundary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seq: Option<i64>,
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

    fn fork(&self) -> Option<(usize, &ForkInfo)> {
        self.layouts
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, mark)| Some((index, mark.as_ref()?.fork.as_ref()?)))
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fork: Option<ForkInfo>,
}

pub(super) struct SessionEntry {
    pub marker: Marker,
    pub meta: SessionMeta,
    pub parent_id: Option<String>,
    pub project_id: Option<String>,
    pub agent_role: Option<String>,
    pub is_fork: bool,
}

pub(super) fn sessions(
    conn: &Connection,
    layouts: &[Layout],
) -> rusqlite::Result<BTreeMap<String, SessionEntry>> {
    let mut sessions = BTreeMap::<String, SessionEntry>::new();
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
                    COALESCE(m.n, 0), m.updated, {part_fields}, {project_id}, {agent},
                    {fork_session}, {fork_boundary}, {fork_message}, {fork_seq}
             FROM {session} s
             LEFT JOIN (SELECT session_id, COUNT(*) AS n, MAX(time_updated) AS updated
                        FROM {message} GROUP BY session_id) m ON s.id = m.session_id
             {parts_join}",
            session = layout.session,
            message = layout.message,
            parent = layout.parent,
            branch = layout.branch,
            project_id = layout.project_id,
            agent = layout.agent,
            fork_session = layout.fork_session,
            fork_boundary = layout.fork_boundary,
            fork_message = layout.fork_message,
            fork_seq = layout.fork_seq,
        );
        let mut query = conn.prepare(&sql)?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let title: Option<String> = row.get(1)?;
            let cwd: Option<String> = row.get(2)?;
            let created: i64 = row.get(3)?;
            let updated: i64 = row.get(4)?;
            let parent: Option<String> = row
                .get::<_, Option<String>>(5)?
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty() && s != &id);
            let branch: Option<String> = row.get(6)?;
            let message_updated: Option<i64> = row.get(8)?;
            let part_updated: Option<i64> = row.get(10)?;
            let oc_project_id: Option<String> = row
                .get::<_, Option<String>>(11)?
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let agent_role: Option<String> = row
                .get::<_, Option<String>>(12)?
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let fork_session: Option<String> = row
                .get::<_, Option<String>>(13)?
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty() && s != &id);
            let fork_boundary: Option<String> = row.get(14)?;
            let fork_message: Option<String> = row.get(15)?;
            let fork_seq: Option<i64> = row.get(16)?;
            let fork = fork_session.map(|session_id| ForkInfo {
                session_id,
                boundary: fork_boundary.filter(|value| !value.is_empty()),
                message_id: fork_message.filter(|value| !value.is_empty()),
                seq: fork_seq,
            });
            let is_fork = parent.is_none() && fork.is_some();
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
                    "{created:?} {updated:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
                    meta.cwd,
                    meta.title,
                    meta.git_branch,
                    parent,
                    oc_project_id,
                    agent_role,
                    fork.as_ref().map(|f| &f.session_id),
                    fork.as_ref().and_then(|f| f.boundary.as_deref()),
                    fork.as_ref().and_then(|f| f.message_id.as_deref()),
                    fork.as_ref().and_then(|f| f.seq),
                )
                .as_bytes(),
            );
            let mark = LayoutMark {
                metadata,
                message_count: row.get(7)?,
                message_updated,
                part_count: row.get(9)?,
                part_updated,
                subagent: parent.is_some(),
                fork,
            };
            let entry = sessions.entry(id).or_insert_with(|| SessionEntry {
                marker: Marker::default(),
                meta: meta.clone(),
                parent_id: None,
                project_id: None,
                agent_role: None,
                is_fork: false,
            });
            entry.marker.layouts[layout.index] = Some(mark);
            if meta.last_active_ms >= entry.meta.last_active_ms {
                merge_meta(&mut entry.meta, meta);
                if parent.is_some() {
                    entry.parent_id = parent;
                }
                if oc_project_id.is_some() {
                    entry.project_id = oc_project_id;
                }
                if agent_role.is_some() {
                    entry.agent_role = agent_role;
                }
                entry.is_fork = entry.parent_id.is_none() && (is_fork || entry.is_fork);
            } else {
                entry.meta.started_ms = entry.meta.started_ms.min(meta.started_ms);
                entry.meta.title = entry.meta.title.take().or(meta.title);
                entry.meta.cwd = entry.meta.cwd.take().or(meta.cwd);
                entry.meta.git_branch = entry.meta.git_branch.take().or(meta.git_branch);
                if entry.parent_id.is_none() {
                    entry.parent_id = parent;
                }
                if entry.project_id.is_none() {
                    entry.project_id = oc_project_id;
                }
                if entry.agent_role.is_none() {
                    entry.agent_role = agent_role;
                }
                entry.is_fork = entry.parent_id.is_none() && (entry.is_fork || is_fork);
            }
        }
    }

    // Inherit ancestor `directory` ONLY when a child subagent has `directory == NULL` AND
    // shares the exact same OpenCode `project_id` with its ancestor chain. Never overwrite an
    // explicit cross-project `directory`.
    let inherited_cwds: Vec<(String, String)> = sessions
        .iter()
        .filter_map(|(id, entry)| {
            if entry.meta.cwd.is_some() {
                return None;
            }
            let expected_project = entry.project_id.as_deref()?;
            let mut visited = BTreeSet::new();
            visited.insert(id.as_str());
            let mut cur = entry.parent_id.as_deref();
            while let Some(pid) = cur {
                if !visited.insert(pid) {
                    break;
                }
                let anc = sessions.get(pid)?;
                if anc.project_id.as_deref() != Some(expected_project) {
                    break;
                }
                if let Some(dir) = anc.meta.cwd.as_ref() {
                    return Some((id.clone(), dir.clone()));
                }
                cur = anc.parent_id.as_deref();
            }
            None
        })
        .collect();
    for (id, dir) in inherited_cwds {
        if let Some(entry) = sessions.get_mut(&id) {
            entry.meta.cwd = Some(dir);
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
    seq: Option<i64>,
    layout: usize,
}

#[derive(Hash, PartialEq, Eq)]
struct ResponseFingerprint {
    kind: String,
    created: i64,
    timestamp: i64,
    model: String,
    tokens: (u64, u64, u64, u64, u64, u64),
    is_error: bool,
}

impl ResponseFingerprint {
    fn from_ready(kind: &str, data: &Value, row: &Message, fields: &Response) -> Self {
        let t = fields.tokens;
        Self {
            kind: kind.to_owned(),
            created: data["time"]["created"].as_i64().unwrap_or(row.created),
            timestamp: fields.timestamp,
            model: fields.model.clone(),
            tokens: (
                t.input,
                t.output,
                t.cache_read,
                t.cache_write,
                t.cache_write_1h,
                t.reasoning,
            ),
            is_error: fields.is_error,
        }
    }
}

#[derive(Default)]
struct Inherited {
    fork_layout: Option<usize>,
    /// Inclusive upper `seq` bound of rows copied from the fork parent, when both
    /// `seq` and a verified fork boundary (`fork_boundary`, `fork_message_id`, or `fork_seq`) exist.
    seq_cutoff: Option<i64>,
    message_ids: HashSet<String>,
    responses: HashSet<ResponseFingerprint>,
    users: HashSet<(i64, u64)>,
}

impl Inherited {
    fn load(
        conn: &Connection,
        layouts: &[Layout],
        session_id: &str,
        marker: &Marker,
    ) -> rusqlite::Result<Self> {
        let Some((fork_layout, fork)) = marker.fork() else {
            return Ok(Self::default());
        };
        let ancestors = fork_ancestors(conn, layouts, session_id, &fork.session_id)?;
        if ancestors.is_empty() {
            return Ok(Self::default());
        }
        let seq_cutoff = layouts
            .iter()
            .find(|layout| layout.index == fork_layout)
            .map(|layout| resolve_fork_cutoff(conn, layout, fork))
            .transpose()?
            .flatten();
        let mut inherited = Self {
            fork_layout: Some(fork_layout),
            seq_cutoff,
            ..Self::default()
        };
        if seq_cutoff.is_some() {
            return Ok(inherited);
        }
        for ancestor in ancestors {
            for (id, row) in read_session_messages(conn, layouts, &ancestor)? {
                inherited.message_ids.insert(id);
                let Ok(data) = serde_json::from_str::<Value>(&row.data) else {
                    continue;
                };
                let kind = row.kind.as_deref().or(data["role"].as_str());
                if kind == Some("user") {
                    inherited
                        .users
                        .insert((row.created, fnv1a64(row.data.as_bytes())));
                } else if let Some(kind) =
                    kind.filter(|kind| matches!(*kind, "assistant" | "compaction"))
                {
                    if let Parsed::Ready(fields) =
                        Parsed::from_data(&data, kind == "compaction", &row)
                    {
                        inherited
                            .responses
                            .insert(ResponseFingerprint::from_ready(kind, &data, &row, &fields));
                    }
                }
            }
        }
        Ok(inherited)
    }

    fn is_inherited_user(&self, id: &str, row: &Message) -> bool {
        if self.fork_layout != Some(row.layout) {
            return false;
        }
        if let (Some(cutoff), Some(seq)) = (self.seq_cutoff, row.seq) {
            return seq <= cutoff;
        }
        self.message_ids.contains(id)
            || self
                .users
                .contains(&(row.created, fnv1a64(row.data.as_bytes())))
    }

    fn is_inherited_response(
        &self,
        id: &str,
        kind: &str,
        data: &Value,
        row: &Message,
        fields: &Response,
    ) -> bool {
        if self.fork_layout != Some(row.layout) {
            return false;
        }
        if let (Some(cutoff), Some(seq)) = (self.seq_cutoff, row.seq) {
            return seq <= cutoff;
        }
        self.message_ids.contains(id)
            || self
                .responses
                .contains(&ResponseFingerprint::from_ready(kind, data, row, fields))
    }
}

fn fork_ancestors(
    conn: &Connection,
    layouts: &[Layout],
    session_id: &str,
    initial_parent: &str,
) -> rusqlite::Result<Vec<String>> {
    let mut ancestors = Vec::new();
    let mut seen = HashSet::from([session_id.to_owned()]);
    let mut current = initial_parent.to_owned();
    for _ in 0..32 {
        if current.is_empty() || !seen.insert(current.clone()) {
            break;
        }
        let mut exists = false;
        let mut next_parent: Option<String> = None;
        for layout in layouts {
            let sql = format!(
                "SELECT {} FROM {} WHERE id = ?1",
                layout.fork_session, layout.session
            );
            let found: Option<Option<String>> = conn
                .query_row(&sql, [&current], |row| row.get(0))
                .optional()?;
            if let Some(parent) = found {
                exists = true;
                if let Some(parent) = parent.filter(|id| !id.is_empty()) {
                    next_parent = Some(parent);
                }
            }
        }
        if !exists {
            break;
        }
        ancestors.push(current);
        match next_parent {
            Some(next) => current = next,
            None => break,
        }
    }
    Ok(ancestors)
}

fn resolve_fork_cutoff(
    conn: &Connection,
    layout: &Layout,
    fork: &ForkInfo,
) -> rusqlite::Result<Option<i64>> {
    if layout.message_seq == "NULL" {
        return Ok(None);
    }
    if let Some(raw) = &fork.boundary {
        if let Ok(boundary) = serde_json::from_str::<Value>(raw) {
            let kind = boundary["type"].as_str();
            let message_id = boundary["messageID"]
                .as_str()
                .or(boundary["messageId"].as_str())
                .filter(|id| !id.is_empty());
            if let (Some(kind), Some(message_id)) = (kind, message_id) {
                let seq: Option<i64> = conn
                    .query_row(
                        &format!(
                            "SELECT {} FROM {} WHERE session_id = ?1 AND id = ?2",
                            layout.message_seq, layout.message
                        ),
                        [&fork.session_id, message_id],
                        |row| row.get(0),
                    )
                    .optional()?
                    .flatten();
                if let Some(seq) = seq {
                    return Ok(match kind {
                        "before" => Some(seq.saturating_sub(1)),
                        "through" | "after" | "at" => Some(seq),
                        _ => None,
                    });
                }
            }
        }
    }
    if let Some(message_id) = &fork.message_id {
        let seq: Option<i64> = conn
            .query_row(
                &format!(
                    "SELECT {} FROM {} WHERE session_id = ?1 AND id = ?2",
                    layout.message_seq, layout.message
                ),
                [&fork.session_id, message_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if let Some(seq) = seq {
            return Ok(Some(seq));
        }
    }
    Ok(fork.seq)
}

fn read_session_messages(
    conn: &Connection,
    layouts: &[Layout],
    session_id: &str,
) -> rusqlite::Result<BTreeMap<String, Message>> {
    let mut messages = BTreeMap::<String, Message>::new();
    for layout in layouts {
        let sql = format!(
            "SELECT id, data, {}, time_created, time_updated, {} FROM {}
             WHERE session_id = ?1",
            layout.message_kind, layout.message_seq, layout.message
        );
        let mut query = conn.prepare(&sql)?;
        let mut rows = query.query([session_id])?;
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
                    seq: row.get(5)?,
                    layout: layout.index,
                },
            );
        }
    }
    Ok(messages)
}

pub(super) struct SessionEvents {
    pub events: Vec<UsageEvent>,
    pub incomplete: bool,
    pub turn_totals: Option<(u64, u64)>,
    pub capture: CaptureBatch,
    pub agent_role: Option<String>,
}

pub(super) fn events(
    conn: &Connection,
    layouts: &[Layout],
    session: &mut SessionMeta,
    marker: &Marker,
) -> rusqlite::Result<SessionEvents> {
    let messages = read_session_messages(conn, layouts, &session.session_id)?;
    let inherited = Inherited::load(conn, layouts, &session.session_id, marker)?;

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
    let mut agent_role: Option<String> = None;
    let subagent = marker.subagent();
    for (id, row) in messages {
        let Ok(data) = serde_json::from_str::<Value>(&row.data) else {
            continue;
        };
        let kind = row.kind.as_deref().or(data["role"].as_str());
        if kind == Some("user") {
            if inherited.is_inherited_user(&id, &row) {
                continue;
            }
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
        let Some(kind_str) = kind.filter(|kind| matches!(*kind, "assistant" | "compaction")) else {
            continue;
        };
        let parsed = Parsed::from_data(&data, kind_str == "compaction", &row);
        match parsed {
            Parsed::Pending => {
                if !inherited.is_inherited_user(&id, &row) {
                    incomplete = true;
                }
            }
            Parsed::Ready(fields) => {
                if inherited.is_inherited_response(&id, kind_str, &data, &row, &fields) {
                    continue;
                }
                if agent_role.is_none() && kind_str == "assistant" {
                    agent_role = data["agent"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
                if kind_str == "compaction" {
                    capture::fact(
                        &mut capture,
                        id.clone(),
                        row.created,
                        SessionFactKind::Compaction,
                        data["trigger"].as_str(),
                        None,
                    );
                }
                let mut tools = parts[row.layout].remove(&id).unwrap_or_default();
                session.last_active_ms = session.last_active_ms.max(fields.timestamp);
                if !subagent && kind_str == "assistant" {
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
                if kind_str == "assistant" {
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
            Parsed::Ignore => {
                if kind_str == "compaction" && !inherited.is_inherited_user(&id, &row) {
                    capture::fact(
                        &mut capture,
                        id,
                        row.created,
                        SessionFactKind::Compaction,
                        data["trigger"].as_str(),
                        None,
                    );
                }
            }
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
        agent_role,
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
