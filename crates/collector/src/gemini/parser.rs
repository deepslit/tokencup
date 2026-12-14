// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    CaptureBatch, CapturedTool, Harness, SessionFactKind, SessionMeta, TokenCounts, TurnOutcome,
    UsageEvent,
};

use crate::capture;
use crate::claude::prompt_title;
use crate::common::{estimated_latency, normalize_project_path};
use crate::live::{Marker, Timeline};

#[derive(Default, Deserialize, Serialize)]
pub(super) struct State {
    #[serde(default)]
    pub(super) turns: bool,
    session_id: Option<String>,
    cwd: Option<String>,
    git_branch: Option<String>,
    started: Option<i64>,
    updated: Option<i64>,
    pub(super) marker: Option<String>,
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
    all: bool,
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
        changes
    }

    fn metadata(&mut self, record: &Value, changes: &mut Changes) {
        if let Some(id) = record["sessionId"].as_str().filter(|id| !id.is_empty()) {
            changes.all |= self.session_id.as_deref() != Some(id);
            self.session_id = Some(id.to_owned());
        }
        if let Some(cwd) = record["cwd"].as_str().and_then(normalize_project_path) {
            changes.all |= self.cwd.as_ref() != Some(&cwd);
            self.cwd = Some(cwd);
        }
        if let Some(branch) = record["gitBranch"].as_str() {
            changes.all |= self.git_branch.as_deref() != Some(branch);
            self.git_branch = Some(branch.to_owned());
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

    pub(super) fn clear_messages(&mut self) {
        self.messages.clear();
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

    pub(super) fn events(&self, session: &SessionMeta, changes: &Changes) -> Vec<UsageEvent> {
        let mut previous = None;
        let mut events = Vec::new();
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
                session_id: session.session_id.clone(),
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
                is_subagent: usage.is_subagent,
            });
        }
        events
    }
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
