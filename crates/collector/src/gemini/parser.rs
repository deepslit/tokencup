// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    CaptureBatch, CapturedTool, Harness, SessionFactKind, SessionKind, SessionLineage, SessionMeta,
    SpawnClaim, TokenCounts, TurnOutcome, UsageEvent,
};

use crate::capture;
use crate::claude::prompt_title;
use crate::common::{estimated_latency, normalize_project_path};
use crate::live::{Marker, Timeline};

#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct SubagentMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) parent_call_id: Option<String>,
}

#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct ParentToolCall {
    pub(super) name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) arg_agent_name: Option<String>,
}

#[derive(Clone, Default)]
pub(super) struct ParentEvidence {
    pub(super) cwd: Option<String>,
    pub(super) tool_calls: BTreeMap<String, ParentToolCall>,
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct State {
    #[serde(default)]
    pub(super) turns: bool,
    #[serde(default)]
    pub(super) lineage: bool,
    session_id: Option<String>,
    cwd: Option<String>,
    git_branch: Option<String>,
    started: Option<i64>,
    updated: Option<i64>,
    pub(super) marker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) subagent_metadata: Option<SubagentMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) associated_parent: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) parent_calls: BTreeMap<String, ParentToolCall>,
    messages: Vec<Message>,
}

#[derive(Deserialize, Serialize)]
struct Message {
    id: String,
    timestamp: Option<i64>,
    title: Option<String>,
    #[serde(default)]
    prompt_chars: Option<u64>,
    #[serde(default)]
    captured_tools: Vec<CapturedTool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tool_call_refs: Vec<(String, ParentToolCall)>,
    #[serde(default)]
    compaction: bool,
    #[serde(default)]
    assistant: bool,
    #[serde(default)]
    tool_calls: bool,
    usage: Option<Usage>,
}

#[derive(Deserialize, Serialize)]
struct Usage {
    tokens: TokenCounts,
    model: String,
    tool_calls: u32,
    tool_names: Vec<String>,
    is_error: bool,
    #[serde(default)]
    capture: tokencup_model::RequestCapture,
    is_subagent: bool,
}

#[derive(Default)]
pub(super) struct Changes {
    pub(super) reset: bool,
    ids: HashSet<String>,
    pub(super) all: bool,
}

impl State {
    pub(super) fn replay(&mut self, records: impl IntoIterator<Item = Value>) -> Changes {
        let mut changes = Changes::default();
        let mut index: HashMap<_, _> = self
            .messages
            .iter()
            .enumerate()
            .map(|(position, message)| (message.id.clone(), position))
            .collect();
        for record in records {
            if let Some(id) = record["$rewindTo"].as_str() {
                let len = index.get(id).copied().unwrap_or(0);
                changes.reset = true;
                self.messages.truncate(len);
                index.retain(|_, position| *position < len);
                changes.all = true;
            } else if let Some(patch) = record.get("$patch").filter(|patch| patch.is_object()) {
                self.apply_patch(patch, &mut index, &mut changes);
            } else if record["id"].is_string() {
                self.upsert(&record, &mut index, &mut changes);
            } else if let Some(set) = record.get("$set").filter(|set| set.is_object()) {
                self.metadata(set, &mut changes);
                if let Some(messages) = set["messages"].as_array() {
                    changes.reset = true;
                    self.messages.clear();
                    index.clear();
                    changes.all = true;
                    for message in messages {
                        self.upsert(message, &mut index, &mut changes);
                    }
                }
            } else if record["sessionId"].is_string() {
                self.metadata(&record, &mut changes);
                if let Some(messages) = record["messages"].as_array() {
                    for message in messages {
                        self.upsert(message, &mut index, &mut changes);
                    }
                }
            }
        }
        self.refresh_parent_calls();
        changes
    }

    fn apply_patch(
        &mut self,
        patch: &Value,
        index: &mut HashMap<String, usize>,
        changes: &mut Changes,
    ) {
        if let Some(remove_ids) = patch["removeIds"].as_array() {
            let removed: HashSet<&str> = remove_ids.iter().filter_map(Value::as_str).collect();
            if !removed.is_empty() {
                let before = self.messages.len();
                self.messages
                    .retain(|message| !removed.contains(message.id.as_str()));
                if self.messages.len() != before {
                    index.clear();
                    for (position, message) in self.messages.iter().enumerate() {
                        index.insert(message.id.clone(), position);
                    }
                    changes.reset = true;
                    changes.all = true;
                }
            }
        }
        let apply_tool_patches = |message: &mut Message, tool_patches: &[Value]| {
            for tool_patch in tool_patches {
                let Some(call_id) = tool_patch["id"].as_str().filter(|id| !id.is_empty()) else {
                    continue;
                };
                if let Some(agent_id) = tool_patch["agentId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                {
                    if let Some((_, existing)) = message
                        .tool_call_refs
                        .iter_mut()
                        .find(|(id, _)| id == call_id)
                    {
                        existing.agent_id = Some(agent_id.to_owned());
                    }
                }
            }
        };
        if let (Some(id), Some(tool_patches)) = (
            patch["id"].as_str().filter(|id| !id.is_empty()),
            patch["toolCalls"].as_array(),
        ) {
            if let Some(&position) = index.get(id) {
                apply_tool_patches(&mut self.messages[position], tool_patches);
            }
        }
        if let Some(updates) = patch["updates"].as_array() {
            for update in updates {
                if let (Some(id), Some(tool_patches)) = (
                    update["id"].as_str().filter(|id| !id.is_empty()),
                    update["toolCalls"].as_array(),
                ) {
                    if let Some(&position) = index.get(id) {
                        apply_tool_patches(&mut self.messages[position], tool_patches);
                    }
                }
            }
        }
    }

    fn refresh_parent_calls(&mut self) {
        self.parent_calls.clear();
        for message in &self.messages {
            for (id, call) in &message.tool_call_refs {
                self.parent_calls.insert(id.clone(), call.clone());
            }
        }
    }

    fn metadata(&mut self, record: &Value, changes: &mut Changes) {
        if let Some(id) = record["sessionId"].as_str().filter(|id| !id.is_empty()) {
            changes.all |= self.session_id.as_deref() != Some(id);
            self.session_id = Some(id.to_owned());
        }
        if let Some(cwd) = record["cwd"].as_str().and_then(normalize_project_path) {
            changes.all |= self.cwd.as_ref() != Some(&cwd);
            self.cwd = Some(cwd);
        } else if self.cwd.is_none() {
            if let Some(cwd) = record["directories"]
                .as_array()
                .and_then(|dirs| dirs.first())
                .and_then(Value::as_str)
                .and_then(normalize_project_path)
            {
                changes.all = true;
                self.cwd = Some(cwd);
            }
        }
        if let Some(branch) = record["gitBranch"].as_str() {
            changes.all |= self.git_branch.as_deref() != Some(branch);
            self.git_branch = Some(branch.to_owned());
        }
        if let Some(kind) = record["kind"]
            .as_str()
            .map(str::trim)
            .filter(|kind| !kind.is_empty())
        {
            changes.all |= self.kind.as_deref() != Some(kind);
            self.kind = Some(kind.to_owned());
        }
        if let Some(meta_obj) = record.get("subagentMetadata").and_then(Value::as_object) {
            let mut next = self.subagent_metadata.clone().unwrap_or_default();
            if let Some(agent_name) = meta_obj
                .get("agentName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                next.agent_name = Some(agent_name.to_owned());
            }
            if let Some(parent_session_id) = meta_obj
                .get("parentSessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                next.parent_session_id = Some(parent_session_id.to_owned());
            }
            if let Some(parent_call_id) = meta_obj
                .get("parentCallId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                next.parent_call_id = Some(parent_call_id.to_owned());
            }
            if self.subagent_metadata.as_ref() != Some(&next) {
                changes.all = true;
                self.subagent_metadata = Some(next);
            }
        }
        if let Some(start) = timestamp(&record["startTime"]) {
            self.started = Some(start);
        }
        if let Some(updated) = timestamp(&record["lastUpdated"]) {
            self.updated = Some(updated);
        }
    }

    fn upsert(&mut self, value: &Value, index: &mut HashMap<String, usize>, changes: &mut Changes) {
        let Some(id) = value["id"].as_str().filter(|id| !id.is_empty()) else {
            return;
        };
        changes.ids.insert(id.to_owned());
        let tool_call_refs = value["toolCalls"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(parent_tool_call)
            .collect();
        let message = Message {
            id: id.to_owned(),
            timestamp: timestamp(&value["timestamp"]),
            title: title(value),
            prompt_chars: prompt_chars(value),
            captured_tools: value["toolCalls"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .filter_map(|(index, tool)| {
                    tool_record(tool, id, index, timestamp(&value["timestamp"])?)
                })
                .collect(),
            tool_call_refs,
            assistant: value["type"] == "gemini",
            compaction: matches!(
                value["type"].as_str(),
                Some("compaction" | "context_compacted")
            ),
            tool_calls: value["toolCalls"]
                .as_array()
                .is_some_and(|tools| !tools.is_empty()),
            usage: usage(value),
        };
        if let Some(position) = index.get(id).copied() {
            let previous = &self.messages[position];
            changes.all |=
                previous.title != message.title || previous.assistant != message.assistant;
            changes.all |= previous.prompt_chars != message.prompt_chars;
            if message.timestamp != previous.timestamp
                && (message.title.is_some() || message.assistant)
            {
                if let Some(next) = self.messages[position + 1..]
                    .iter()
                    .find(|next| next.assistant || next.title.is_some())
                {
                    changes.ids.insert(next.id.clone());
                }
            }
            self.messages[position] = message;
        } else {
            index.insert(id.to_owned(), self.messages.len());
            self.messages.push(message);
        }
    }

    pub(super) fn agent_role(&self) -> Option<String> {
        self.subagent_metadata
            .as_ref()
            .and_then(|meta| meta.agent_name.clone())
    }

    pub(super) fn usage_event_ids(&self, own_session_id: &str) -> Vec<String> {
        self.messages
            .iter()
            .filter(|message| message.usage.is_some() && message.timestamp.is_some())
            .map(|message| format!("gemini:{own_session_id}:{}", message.id))
            .collect()
    }

    pub(super) fn lineage(&self) -> Option<SessionLineage> {
        if self
            .kind
            .as_deref()
            .is_some_and(|k| k.eq_ignore_ascii_case("main"))
        {
            return Some(SessionLineage {
                session_kind: Some(SessionKind::Main),
                ..Default::default()
            });
        }
        let meta = self.subagent_metadata.as_ref()?;
        let parent = meta
            .parent_session_id
            .as_deref()
            .filter(|p| !p.is_empty() && Some(*p) != self.session_id.as_deref())?;
        Some(SessionLineage {
            parent_session_id: Some(parent.to_owned()),
            parent_call_id: meta.parent_call_id.clone(),
            agent_role: meta.agent_name.clone(),
            agent_path: None,
            session_kind: Some(SessionKind::Subagent),
            effort: None,
        })
    }

    pub(super) fn spawn_claims(&self) -> Vec<SpawnClaim> {
        self.parent_calls
            .iter()
            .filter_map(|(call_id, call)| {
                let child_session_id = call.agent_id.as_deref()?.to_owned();
                Some(SpawnClaim {
                    call_id: call_id.clone(),
                    child_session_id,
                })
            })
            .collect()
    }

    pub(super) fn clear_messages(&mut self) {
        self.messages.clear();
    }

    pub(super) fn parent_evidence(&self) -> Option<(String, ParentEvidence)> {
        if self.kind.as_deref() == Some("subagent") {
            return None;
        }
        let session_id = self
            .session_id
            .as_deref()
            .filter(|id| !id.is_empty())?
            .to_owned();
        Some((
            session_id,
            ParentEvidence {
                cwd: self.marker.clone().or_else(|| self.cwd.clone()),
                tool_calls: self.parent_calls.clone(),
            },
        ))
    }

    /// Associate a nested session with its parent ONLY on explicit, nonconflicting evidence.
    pub(super) fn resolve_parent(
        &self,
        dir_parent_id: Option<&str>,
        parents: &HashMap<String, ParentEvidence>,
    ) -> Option<String> {
        let dir_parent_id = dir_parent_id.filter(|id| !id.is_empty())?;
        if self.kind.as_deref() != Some("subagent") {
            return None;
        }
        let meta = self.subagent_metadata.as_ref()?;
        let own_session_id = self.session_id.as_deref().filter(|id| !id.is_empty())?;
        let meta_parent = meta
            .parent_session_id
            .as_deref()
            .filter(|id| !id.is_empty())?;
        if meta_parent != dir_parent_id || meta_parent == own_session_id {
            return None;
        }
        let parent = parents.get(meta_parent)?;
        let child_cwd = self.marker.as_deref().or(self.cwd.as_deref());
        if let (Some(c_cwd), Some(p_cwd)) = (child_cwd, parent.cwd.as_deref()) {
            if c_cwd != p_cwd {
                return None;
            }
        }
        let child_agent_name = meta.agent_name.as_deref().filter(|name| !name.is_empty());
        if let Some(call_id) = meta.parent_call_id.as_deref().filter(|id| !id.is_empty()) {
            let call = parent.tool_calls.get(call_id)?;
            if let Some(expected_agent_id) = call.agent_id.as_deref() {
                if expected_agent_id != own_session_id {
                    return None;
                }
            }
            let call_named_agent = call.arg_agent_name.as_deref().unwrap_or(call.name.as_str());
            let name_matches = match child_agent_name {
                Some(agent_name) => {
                    if call_named_agent != agent_name {
                        return None;
                    }
                    true
                }
                None => false,
            };
            let id_matches = call.agent_id.as_deref() == Some(own_session_id);
            if !name_matches && !id_matches {
                return None;
            }
            return Some(meta_parent.to_owned());
        }
        for call in parent.tool_calls.values() {
            if call.agent_id.as_deref() == Some(own_session_id) {
                if let Some(agent_name) = child_agent_name {
                    let call_named_agent =
                        call.arg_agent_name.as_deref().unwrap_or(call.name.as_str());
                    if call_named_agent != agent_name {
                        return None;
                    }
                }
            }
        }
        Some(meta_parent.to_owned())
    }

    pub(super) fn turn_totals(&self) -> Option<(u64, u64)> {
        let mut turns = Timeline::default();
        for message in &self.messages {
            let Some(time) = message.timestamp else {
                continue;
            };
            if message.title.is_some() {
                turns.apply(time, Marker::Prompt);
            } else if message.assistant {
                turns.apply(
                    time,
                    Marker::Assistant {
                        response: Some(&message.id),
                        tokens: None,
                        tools: Vec::new(),
                        final_message: false,
                        inference: !message.tool_calls,
                    },
                );
            }
        }
        turns.totals()
    }

    pub(super) fn session(&self, path: &Path) -> Option<SessionMeta> {
        let times = || self.messages.iter().filter_map(|message| message.timestamp);
        let started_ms = self
            .started
            .or_else(|| times().min())
            .or(self.updated)
            .unwrap_or(0);
        let last_active_ms = self
            .updated
            .into_iter()
            .chain(times())
            .max()
            .unwrap_or(started_ms);
        Some(SessionMeta {
            harness: Harness::Gemini,
            session_id: self.session_id.clone()?,
            title: self
                .messages
                .iter()
                .find_map(|message| message.title.clone()),
            cwd: self.marker.clone().or_else(|| self.cwd.clone()),
            project_id: None,
            git_branch: self.git_branch.clone(),
            started_ms,
            last_active_ms,
            source_path: Some(path.to_string_lossy().into_owned()),
        })
    }

    pub(super) fn capture(&self, changes: &Changes, reset: bool) -> CaptureBatch {
        let mut timeline = capture::Timeline::default();
        let mut result = CaptureBatch {
            reset,
            ..CaptureBatch::default()
        };
        let mut turn = CaptureBatch::default();
        let mut dirty = false;
        let mut end = None;
        let mut previous = None;
        for message in &self.messages {
            let Some(ts) = message.timestamp else {
                continue;
            };
            let changed = reset || changes.all || changes.ids.contains(&message.id);
            if changed && message.compaction {
                capture::fact(
                    &mut result,
                    &message.id,
                    ts,
                    SessionFactKind::Compaction,
                    None,
                    None,
                );
            }
            if let Some(chars) = message.prompt_chars {
                if let Some((end, outcome)) = end.take() {
                    timeline.finish(end, Some(outcome), &mut turn);
                }
                timeline.start(&message.id, ts, &mut turn);
                if dirty {
                    result.turns.append(&mut turn.turns);
                    result.tools.append(&mut turn.tools);
                } else {
                    turn.turns.clear();
                    turn.tools.clear();
                }
                timeline.prompt(chars, ts);
                previous = Some(ts);
                dirty = changed;
                continue;
            }
            if !message.assistant {
                continue;
            }
            dirty |= changed;
            if let Some(usage) = message.usage.as_ref() {
                timeline.record_model(ts, previous.and_then(|start| estimated_latency(start, ts)));
                end = Some((
                    ts,
                    if usage.is_error {
                        TurnOutcome::Error
                    } else {
                        TurnOutcome::Completed
                    },
                ));
            }
            previous = Some(ts);
            for tool in &message.captured_tools {
                timeline.snapshot_tool(tool.clone(), &mut turn);
                if changed && tool.name == "spawn_agent" && tool.success == Some(true) {
                    capture::fact(
                        &mut result,
                        format!("spawn:{}", tool.id),
                        tool.ended_ms.unwrap_or(tool.started_ms),
                        SessionFactKind::SubagentSpawn,
                        None,
                        None,
                    );
                }
                if let Some(ended) = tool.ended_ms {
                    previous = previous.max(Some(ended));
                    if let Some((last, _)) = end.as_mut() {
                        *last = (*last).max(ended);
                    }
                }
            }
        }
        if dirty {
            if let Some((ts, outcome)) = end {
                timeline.finish(ts, Some(outcome), &mut turn);
            }
            result.turns.append(&mut turn.turns);
            result.tools.append(&mut turn.tools);
        }
        result
    }

    pub(super) fn events(
        &self,
        session: &SessionMeta,
        changes: &Changes,
        associated_parent: Option<&str>,
    ) -> Vec<UsageEvent> {
        let mut previous = None;
        let mut events = Vec::new();
        let target_session = associated_parent.unwrap_or(&session.session_id);
        let declared_subagent =
            associated_parent.is_some() || self.kind.as_deref() == Some("subagent");
        for message in &self.messages {
            let start = previous;
            if message.title.is_some() || message.assistant {
                previous = message.timestamp;
            }
            let Some(usage) = &message.usage else {
                continue;
            };
            let Some(ts_ms) = message.timestamp else {
                continue;
            };
            if !changes.all && !changes.ids.contains(&message.id) {
                continue;
            }
            let latency_ms = start.and_then(|start| estimated_latency(start, ts_ms));
            events.push(UsageEvent {
                id: format!("gemini:{}:{}", session.session_id, message.id),
                harness: session.harness,
                session_id: target_session.to_owned(),
                cwd: session.cwd.clone(),
                project_id: None,
                git_branch: session.git_branch.clone(),
                model: usage.model.clone(),
                ts_ms,
                tokens: usage.tokens,
                cost_usd: None,
                latency_ms,
                ttft_ms: None,
                timing_estimated: latency_ms.is_some(),
                tool_calls: usage.tool_calls,
                tool_names: usage.tool_names.clone(),
                is_error: usage.is_error,
                capture: usage.capture.clone(),
                is_subagent: usage.is_subagent || declared_subagent,
            });
        }
        events
    }
}

fn parent_tool_call(call: &Value) -> Option<(String, ParentToolCall)> {
    let id = call["id"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())?
        .to_owned();
    let name = call["name"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())?
        .to_owned();
    let agent_id = call["agentId"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    let input = call.get("args").unwrap_or(&call["arguments"]);
    let arg_agent_name = [
        "agent_name",
        "agentName",
        "subagent_type",
        "subagentType",
        "agent",
    ]
    .into_iter()
    .find_map(|key| {
        input[key]
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    });
    Some((
        id,
        ParentToolCall {
            name,
            agent_id,
            arg_agent_name,
        },
    ))
}

fn timestamp(value: &Value) -> Option<i64> {
    DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|time| time.timestamp_millis())
}

fn title(value: &Value) -> Option<String> {
    if value["type"] != "user" {
        return None;
    }
    let content = &value["content"];
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let text = text.trim();
    if text.starts_with(['/', '?', '\\'])
        || text.starts_with("<session_context>")
        || text.starts_with("<hook_context>")
    {
        return None;
    }
    prompt_title(text)
}

fn prompt_chars(value: &Value) -> Option<u64> {
    if value["type"] != "user" {
        return None;
    }
    let content = &value["content"];
    if let Some(text) = content.as_str() {
        return (!text.trim().is_empty()).then(|| text.chars().count() as u64);
    }
    let mut texts = content
        .as_array()?
        .iter()
        .filter_map(|part| part["text"].as_str());
    Some(
        texts.next()?.chars().count() as u64
            + texts.map(|text| text.chars().count() as u64).sum::<u64>(),
    )
}

fn tool_record(
    tool: &Value,
    message_id: &str,
    index: usize,
    message_time: i64,
) -> Option<CapturedTool> {
    let name = capture::tool_name(tool["name"].as_str()?, None);
    let status = tool["status"].as_str();
    let input = tool.get("args").unwrap_or(&tool["arguments"]);
    let success = match status {
        Some("success" | "completed") => Some(true),
        Some("error" | "failed" | "cancelled") => Some(false),
        _ => capture::exit_success(&tool["result"]),
    };
    let end = timestamp(&tool["endTime"]).or_else(|| timestamp(&tool["completedAt"]));
    let start = timestamp(&tool["startTime"])
        .or_else(|| timestamp(&tool["startedAt"]))
        .or_else(|| end?.checked_sub(tool["durationMs"].as_i64()?))
        .unwrap_or(message_time);
    let end = end.or_else(|| start.checked_add(tool["durationMs"].as_i64()?.max(0)));
    let command = if name == "Bash" {
        capture::command_head(&input["command"])
    } else {
        None
    };
    let edits = if matches!(name.as_str(), "Edit" | "Write") && success != Some(false) {
        capture::claude_edits(input)
    } else {
        Vec::new()
    };
    Some(CapturedTool {
        id: tool["id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{message_id}:{index}")),
        turn_id: None,
        name,
        started_ms: start,
        ended_ms: end,
        success,
        command,
        edits,
    })
}

fn usage(message: &Value) -> Option<Usage> {
    if message["type"] != "gemini" {
        return None;
    }
    let count = |key: &str| message["tokens"][key].as_u64().unwrap_or(0);
    let cache_read = count("cached");
    let reasoning = count("thoughts");
    let tokens = TokenCounts {
        input: count("input").saturating_sub(cache_read),
        output: count("output").saturating_add(reasoning),
        cache_read,
        reasoning,
        ..TokenCounts::default()
    };
    let is_error = !message["error"].is_null() && message["error"] != false
        || matches!(
            message["status"].as_str(),
            Some("error" | "failed" | "cancelled" | "canceled" | "aborted")
        );
    if tokens == TokenCounts::default() && !is_error {
        return None;
    }
    let names: Vec<_> = message["toolCalls"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|call| call["name"].as_str().filter(|name| !name.is_empty()))
        .collect();
    Some(Usage {
        tokens,
        model: message["model"].as_str().unwrap_or("unknown").to_owned(),
        tool_calls: names.len().try_into().unwrap_or(u32::MAX),
        tool_names: names
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        is_error,
        capture: tokencup_model::RequestCapture {
            observed: true,
            error_kind: is_error.then(|| {
                crate::capture::error_value(message.get("error").unwrap_or(&message["status"]))
            }),
            effort: crate::capture::effort(&message["thinkingLevel"])
                .or_else(|| crate::capture::effort(&message["thinkingConfig"]["thinkingBudget"])),
        },
        is_subagent: message["isSubagent"].as_bool().unwrap_or(false),
    })
}
