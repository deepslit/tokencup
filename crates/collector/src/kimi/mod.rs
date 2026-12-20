//! Usage from Kimi Code's main and subagent wires.
//!
//! IDs are `kimi:<session>:<agent>:message:<messageId>` for records that
//! share a native message ID. This joins older assistant projections with
//! newer step receipts. Unprojected steps use `step:<step UUID>`; records
//! without either ID use `record:<fingerprint>` of the original JSON line.

// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod wire;

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    Harness, ModelError, ModelResult, SessionMeta, SyncStats, UsageSink, UsageSource,
};

use crate::claude::prompt_title;
use crate::common::{
    cursor_key, dir_from_env_or_home, line_cursor, normalize_project_path, read_new_lines,
    read_sidecar,
};

const HARNESS: Harness = Harness::Kimi;

pub struct KimiSource {
    sessions: PathBuf,
}

impl KimiSource {
    /// Accepts the Kimi Code home, which contains a `sessions` directory.
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self {
            sessions: home.into().join("sessions"),
        }
    }

    pub fn detect() -> Option<Self> {
        dir_from_env_or_home("KIMI_CODE_HOME", ".kimi-code").map(Self::new)
    }
}

impl UsageSource for KimiSource {
    fn harness(&self) -> Harness {
        HARNESS
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.sessions.clone()]
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        let canonical = match self.sessions.canonicalize() {
            Ok(canonical) => canonical,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return stats,
            Err(error) => {
                stats.errors.push(format!("Kimi sessions: {error}"));
                return stats;
            }
        };
        for workspace in subdirs(&self.sessions, &canonical, &mut stats) {
            for dir in subdirs(&workspace, &canonical, &mut stats) {
                if crate::common::cancelled() {
                    break;
                }
                let Some(id) = dir.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                let state_path = ["state.json", "session-meta/state.json"]
                    .into_iter()
                    .map(|file| dir.join(file))
                    .find_map(|path| {
                        contained_metadata(&path, &canonical).map(|meta| (path, meta))
                    });
                let state = match state_path
                    .map(|(path, meta)| {
                        read_sidecar(HARNESS, &path, &meta, sink, SessionState::read)
                    })
                    .transpose()
                {
                    Ok(state) => state.unwrap_or_default(),
                    Err(error) => {
                        stats.errors.push(format!("Kimi {id}: {error}"));
                        continue;
                    }
                };
                let modern = dir.join("agents/main/wire.jsonl");
                let main = if contained_file(&modern, &canonical) {
                    modern
                } else {
                    dir.join("wire.jsonl")
                };
                let mut session_spawns: std::collections::HashMap<
                    String,
                    (Option<String>, Option<String>),
                > = std::collections::HashMap::new();
                let mut pending_agents: Vec<(String, Option<String>, Vec<String>)> = Vec::new();
                for (agent, path) in std::iter::once(("main".to_owned(), main)).chain(
                    subdirs(&dir.join("agents"), &canonical, &mut stats)
                        .into_iter()
                        .filter_map(|dir| {
                            let agent = dir.file_name()?.to_str()?;
                            (agent != "main").then(|| (agent.to_owned(), dir.join("wire.jsonl")))
                        }),
                ) {
                    if !contained_file(&path, &canonical) {
                        continue;
                    }
                    stats.files_scanned += 1;
                    match sync_wire(
                        id,
                        &agent,
                        &path,
                        &state,
                        &mut session_spawns,
                        sink,
                        &mut stats,
                    ) {
                        Ok(Some((role, event_ids))) => {
                            pending_agents.push((agent, role, event_ids));
                        }
                        Ok(None) => {}
                        Err(error) => {
                            stats.errors.push(format!("Kimi {id}/{agent}: {error}"));
                        }
                    }
                }
                if !pending_agents.is_empty() {
                    let mut attrs = Vec::new();
                    for (agent, parser_role, event_ids) in pending_agents {
                        let (parent_agent_id, spawned_role) =
                            session_spawns.get(&agent).cloned().unwrap_or((None, None));
                        let agent_role = parser_role.or(spawned_role);
                        let agent_path = Some(format!("agents/{agent}/wire.jsonl"));
                        for event_id in event_ids {
                            attrs.push(tokencup_model::EventAgentAttribution {
                                event_id,
                                agent_id: agent.clone(),
                                parent_agent_id: parent_agent_id.clone(),
                                agent_role: agent_role.clone(),
                                agent_path: agent_path.clone(),
                            });
                        }
                    }
                    if let Err(error) = sink.record_event_agents(HARNESS, id, attrs) {
                        stats
                            .errors
                            .push(format!("Kimi {id} agent breakdown: {error}"));
                    }
                }
            }
        }
        stats
    }
}

fn subdirs(root: &Path, canonical: &Path, stats: &mut SyncStats) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    match root.canonicalize() {
        Ok(path) if path.starts_with(canonical) => {}
        Ok(_) => return directories,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return directories,
        Err(error) => {
            stats.errors.push(format!("Kimi directory: {error}"));
            return directories;
        }
    }
    match fs::read_dir(root) {
        Ok(entries) => {
            for entry in entries {
                if crate::common::cancelled() {
                    break;
                }
                match entry {
                    Ok(entry) if entry.file_type().is_ok_and(|kind| kind.is_dir()) => {
                        directories.push(entry.path());
                    }
                    Ok(_) => {}
                    Err(error) => stats.errors.push(format!("Kimi directory entry: {error}")),
                }
            }
        }
        Err(error) => stats.errors.push(format!("Kimi directory: {error}")),
    }
    directories.sort();
    directories
}

fn contained_file(path: &Path, canonical: &Path) -> bool {
    contained_metadata(path, canonical).is_some()
}

fn contained_metadata(path: &Path, canonical: &Path) -> Option<fs::Metadata> {
    let metadata = path.metadata().ok()?;
    (metadata.is_file()
        && path
            .canonicalize()
            .is_ok_and(|path| path.starts_with(canonical)))
    .then_some(metadata)
}

#[derive(Default, Serialize, Deserialize)]
struct SessionState {
    title: Option<String>,
    // Older cache entries combined the title and last prompt. Reload them from disk.
    #[serde(deserialize_with = "Option::deserialize")]
    last_prompt: Option<String>,
    project: Option<String>,
    branch: Option<String>,
    started_ms: Option<i64>,
    updated_ms: Option<i64>,
}

impl SessionState {
    fn read(bytes: Vec<u8>) -> ModelResult<Self> {
        // state.json can be replaced while a session is running. Let the next sync
        // retry an incomplete state rather than overwriting events without their cwd.
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| ModelError::Parse("could not parse session state".into()))?;
        let title = wire::prompt(&value["title"]).and_then(prompt_title);
        let last_prompt = wire::prompt(&value["lastPrompt"]).and_then(prompt_title);
        let project = ["/cwd", "/workDir", "/custom/cwd"]
            .into_iter()
            .filter_map(|field| value.pointer(field).and_then(Value::as_str))
            .find_map(normalize_project_path);
        let branch = ["/gitBranch", "/git/branch", "/custom/gitBranch"]
            .into_iter()
            .find_map(|field| {
                value
                    .pointer(field)
                    .and_then(Value::as_str)
                    .filter(|branch| !branch.trim().is_empty())
            })
            .map(str::to_owned);
        Ok(Self {
            title,
            last_prompt,
            project,
            branch,
            started_ms: wire::timestamp_ms(&value["createdAt"]),
            updated_ms: wire::timestamp_ms(&value["updatedAt"]),
        })
    }
}

#[derive(Default, Serialize, Deserialize)]
struct CursorState {
    #[serde(default)]
    turns: crate::live::Timeline,
    state_project: Option<String>,
    branch: Option<String>,
    state_title: Option<String>,
    state_last_prompt: Option<String>,
    state_started_ms: Option<i64>,
    state_updated_ms: Option<i64>,
    #[serde(default)]
    agent_attribution: bool,
    parser: wire::Parser,
}

#[allow(clippy::type_complexity)]
fn sync_wire(
    session_id: &str,
    agent: &str,
    path: &Path,
    state: &SessionState,
    session_spawns: &mut std::collections::HashMap<String, (Option<String>, Option<String>)>,
    sink: &mut dyn UsageSink,
    stats: &mut SyncStats,
) -> Result<Option<(Option<String>, Vec<String>)>, String> {
    let key = cursor_key(HARNESS, path);
    let mut previous = sink.get_cursor(&key).map_err(|error| error.to_string())?;
    // Usage replay 1 changes only wires with model steps.
    if crate::common::usage_only()
        && !crate::common::tier_scan::needs_parse(HARNESS, path, &mut previous, sink)
            .map_err(|error| error.to_string())?
    {
        return Ok(None);
    }
    let backfill = agent == "main" && crate::live::Timeline::needs_backfill(previous.as_ref());
    let mut context: Option<CursorState> = previous
        .as_ref()
        .and_then(|cursor| cursor.parser_state.as_deref())
        .and_then(|state| serde_json::from_str(state).ok());
    let dimensions_match = context.as_ref().is_some_and(|context| {
        context.agent_attribution
            && context.state_project == state.project
            && context.branch == state.branch
    });
    // If cwd/branch arrived after the wire, replay to fill those dimensions on old events.
    let mut read = read_new_lines(
        HARNESS,
        path,
        previous.as_ref().filter(|_| dimensions_match),
    )
    .map_err(|error| format!("could not read wire: {error}"))?;
    if read.reset || !dimensions_match {
        context = None;
    }
    let mut context = context.unwrap_or_default();
    for (child, info) in &context.parser.spawned_agents {
        session_spawns.insert(child.clone(), info.clone());
    }
    let meta_changed = context.state_title != state.title
        || context.state_last_prompt != state.last_prompt
        || context.state_started_ms != state.started_ms
        || context.state_updated_ms != state.updated_ms;
    if read.unchanged && !meta_changed && !backfill {
        return Ok(None);
    }
    if !read.unchanged
        && read.lines.is_empty()
        && !read.reset
        && dimensions_match
        && !meta_changed
        && !backfill
    {
        sink.set_cursor(line_cursor(read.cursor, read.checkpoint))
            .map_err(|error| error.to_string())?;
        return Ok(None);
    }
    context.state_project.clone_from(&state.project);
    context.branch.clone_from(&state.branch);
    context.state_title.clone_from(&state.title);
    context.state_last_prompt.clone_from(&state.last_prompt);
    context.state_started_ms = state.started_ms;
    context.state_updated_ms = state.updated_ms;
    context.agent_attribution = true;
    if agent == "main" {
        context
            .turns
            .update(HARNESS, path, backfill && dimensions_match, &read)
            .map_err(|error| error.to_string())?;
    }
    let mut capture = tokencup_model::CaptureBatch {
        reset: previous.is_some() && (read.reset || !dimensions_match),
        ..Default::default()
    };
    let events = context.parser.parse(
        &read.lines,
        session_id,
        agent,
        state.project.as_deref(),
        state.branch.as_deref(),
        &mut capture,
    );
    for (child, info) in &context.parser.spawned_agents {
        session_spawns.insert(child.clone(), info.clone());
    }
    let subagent_event_ids = if agent != "main" && !events.is_empty() {
        Some((
            context.parser.agent_role.clone(),
            events.iter().map(|event| event.id.clone()).collect(),
        ))
    } else {
        None
    };
    stats.files_changed += 1;
    if !events.is_empty() {
        stats.events_inserted += sink
            .insert_events(events)
            .map_err(|error| error.to_string())?;
    }
    let session_start = match (context.parser.started_ms, state.started_ms) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    if let Some(started_ms) = session_start.or(state.updated_ms) {
        let subagent = agent != "main";
        // A subagent contributes activity to its parent session. Only the main wire
        // can supply the first prompt and the preferred source path.
        let prompt = if subagent {
            None
        } else {
            context
                .parser
                .title
                .clone()
                .or_else(|| state.last_prompt.clone())
        };
        let session = SessionMeta {
            harness: HARNESS,
            session_id: session_id.to_owned(),
            project_id: None,
            cwd: state
                .project
                .clone()
                .or_else(|| context.parser.project.clone()),
            git_branch: state.branch.clone(),
            title: state.title.clone().or(prompt),
            started_ms,
            last_active_ms: state
                .updated_ms
                .max(context.parser.last_active_ms)
                .unwrap_or(started_ms)
                .max(started_ms),
            source_path: (!subagent).then(|| path.to_string_lossy().into_owned()),
        };
        sink.upsert_session(session)
            .map_err(|error| error.to_string())?;
        if !subagent {
            sink.record_turns(HARNESS, session_id, context.turns.totals())
                .map_err(|error| error.to_string())?;
        }
        stats.sessions_upserted += 1;
    }
    read.cursor.parser_state =
        Some(serde_json::to_string(&context).map_err(|error| error.to_string())?);
    let cursor = line_cursor(read.cursor, read.checkpoint);
    if capture.is_empty() {
        sink.set_cursor(cursor)
    } else {
        sink.commit_capture(cursor, HARNESS, session_id, agent, capture)
    }
    .map_err(|error| error.to_string())?;
    Ok(subagent_event_ids)
}

#[cfg(test)]
mod tests;
