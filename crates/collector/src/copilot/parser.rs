// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    CaptureBatch, Harness, ModelError, ModelResult, SessionFactKind, SessionMeta, TokenCounts,
    TurnOutcome, UsageEvent,
};
use yaml_rust2::YamlLoader;

use crate::capture;
use crate::claude::prompt_title;
use crate::common::{estimated_latency, normalize_project_path};

#[derive(Default, Deserialize, Serialize, PartialEq)]
pub(super) struct Workspace {
    id: Option<String>,
    cwd: Option<String>,
    git_branch: Option<String>,
    title: Option<String>,
    created: Option<i64>,
    updated: Option<i64>,
}

impl Workspace {
    pub(super) fn read(bytes: Vec<u8>) -> ModelResult<Self> {
        let text = String::from_utf8(bytes)
            .map_err(|_| ModelError::Parse("invalid Copilot workspace metadata".into()))?;
        let docs = YamlLoader::load_from_str(&text)
            .map_err(|_| ModelError::Parse("invalid Copilot workspace metadata".into()))?;
        let Some(doc) = docs.first() else {
            return Ok(Self::default());
        };
        Ok(Self {
            id: doc["id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned),
            cwd: doc["cwd"].as_str().and_then(normalize_project_path),
            git_branch: doc["branch"].as_str().map(str::to_owned),
            title: doc["name"]
                .as_str()
                .and_then(prompt_title)
                .or_else(|| doc["summary"].as_str().and_then(prompt_title)),
            created: doc["created_at"].as_str().and_then(timestamp),
            updated: doc["updated_at"].as_str().and_then(timestamp),
        })
    }

    pub(super) fn same_attribution(&self, other: &Self) -> bool {
        self.id == other.id && self.cwd == other.cwd && self.git_branch == other.git_branch
    }
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct State {
    #[serde(default)]
    pub(super) turns: crate::live::Timeline,
    #[serde(default)]
    capture: capture::Timeline,
    pub(super) workspace: Workspace,
    id: Option<String>,
    cwd: Option<String>,
    git_branch: Option<String>,
    title: Option<String>,
    started: Option<i64>,
    last_event: Option<i64>,
    pending: BTreeMap<String, Record>,
    #[serde(default)]
    request_starts: BTreeMap<String, i64>,
    #[serde(default)]
    completed: BTreeMap<String, (Option<i64>, i64)>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Record {
    identity: String,
    model: String,
    tokens: TokenCounts,
    ts_ms: i64,
    latency_ms: Option<i64>,
    ttft_ms: Option<i64>,
    #[serde(default)]
    timing_estimated: bool,
    #[serde(default)]
    request_start_ms: Option<i64>,
    tool_calls: u32,
    tool_names: Vec<String>,
    is_error: bool,
    #[serde(default)]
    capture: tokencup_model::RequestCapture,
    is_subagent: bool,
}

impl State {
    pub(super) fn parse(&mut self, lines: &[String], batch: &mut CaptureBatch) -> Vec<Record> {
        let mut events = BTreeMap::new();
        for event in lines
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        {
            let data = &event["data"];
            let ts = event["timestamp"].as_str().and_then(timestamp);
            self.started = self.started.or(ts);
            self.last_event = self.last_event.max(ts);
            let parent = data["parentToolCallId"]
                .as_str()
                .or(event["parentToolCallId"].as_str())
                .filter(|id| !id.is_empty());
            let stream = parent.unwrap_or_default();
            if let Some(ts) = ts.filter(|_| parent.is_none() || event["type"] == "subagent.started")
            {
                self.capture_event(&event, data, ts, batch);
            }
            match event["type"].as_str() {
                Some("session.start") => {
                    self.request_starts.clear();
                    self.completed.clear();
                    self.id = data["sessionId"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned);
                    self.cwd = data["context"]["cwd"]
                        .as_str()
                        .and_then(normalize_project_path);
                    self.git_branch = data["context"]["branch"].as_str().map(str::to_owned);
                    self.started = data["startTime"]
                        .as_str()
                        .and_then(timestamp)
                        .or(self.started);
                }
                Some("user.message") => {
                    self.pending.remove(stream);
                    self.completed.remove(stream);
                    self.set_request_start(stream, ts);
                    if parent.is_none() && self.title.is_none() {
                        self.title = data["content"].as_str().and_then(prompt_title);
                    }
                }
                Some("session.usage_record") => {
                    if let Some(mut record) = Record::from_event(&event, ts, parent.is_some()) {
                        let completed = self.completed.remove(stream);
                        if let Some((start, end)) = completed {
                            record.request_start_ms = start;
                            record.finish_timing(end);
                        } else {
                            record.request_start_ms = self.request_starts.remove(stream);
                        }
                        if completed.is_none() && !record.is_error {
                            self.pending.insert(stream.to_owned(), record.clone());
                        } else {
                            self.pending.remove(stream);
                        }
                        events.insert(record.identity.clone(), record);
                    }
                }
                Some("assistant.message") => {
                    if let Some(pending) = self.pending.get(stream) {
                        if let Some(mut record) = pending.with_response(data) {
                            self.pending.remove(stream);
                            if let Some(ts) = ts {
                                record.finish_timing(ts);
                            }
                            events.insert(record.identity.clone(), record);
                        }
                    } else if let Some(end) = ts {
                        let previous = self.completed.get(stream).and_then(|(start, _)| *start);
                        let start = self.request_starts.remove(stream).or(previous);
                        self.completed.insert(stream.to_owned(), (start, end));
                    }
                }
                Some("tool.execution_complete") => {
                    if let Some(child) = data["toolCallId"].as_str() {
                        self.request_starts.remove(child);
                    }
                    self.set_request_start(stream, ts);
                }
                Some("assistant.turn_end" | "assistant.turn_abort") => {
                    self.request_starts.remove(stream);
                }
                Some("session.resume") => {
                    self.request_starts.clear();
                    self.completed.clear();
                    self.pending.clear();
                }
                _ => {}
            }
        }
        events.into_values().collect()
    }

    fn capture_event(&mut self, event: &Value, data: &Value, ts: i64, batch: &mut CaptureBatch) {
        match event["type"].as_str() {
            Some("user.message") => {
                let content = &data["content"];
                let generated = content
                    .as_str()
                    .is_some_and(|text| prompt_title(text).is_none())
                    || ["isSynthetic", "isMeta", "injected"]
                        .into_iter()
                        .any(|key| data[key] == true);
                if let Some(chars) =
                    capture::text_chars(content, "text").filter(|&n| n > 0 && !generated)
                {
                    let fallback = ts.to_string();
                    self.capture
                        .start(event["id"].as_str().unwrap_or(&fallback), ts, batch);
                    self.capture.prompt(chars, ts);
                }
            }
            Some("assistant.message") => {
                self.capture.output(ts);
                for (index, tool) in data["toolRequests"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let fallback = format!("{ts}:{index}");
                    self.capture_tool(tool, tool["name"].as_str(), &fallback, ts, batch);
                }
                if data["toolRequests"].as_array().is_none_or(Vec::is_empty)
                    && data["content"]
                        .as_str()
                        .is_some_and(|text| !text.trim().is_empty())
                {
                    let outcome = if failed(data) {
                        TurnOutcome::Error
                    } else {
                        TurnOutcome::Completed
                    };
                    self.capture.preview(ts, outcome, batch);
                }
            }
            Some("tool.execution_start") => {
                if let Some(id) = data["toolCallId"].as_str() {
                    self.capture_tool(data, data["toolName"].as_str(), id, ts, batch);
                }
            }
            Some("tool.execution_complete") => {
                if let Some(id) = data["toolCallId"].as_str() {
                    let success = data["success"]
                        .as_bool()
                        .or_else(|| capture::exit_success(&data["result"]))
                        .or_else(|| failed(data).then_some(false));
                    self.capture.end_tool(id, ts, success, None, batch);
                }
                self.capture.input(ts);
            }
            Some("assistant.turn_end" | "session.shutdown" | "session.resume") => {
                self.capture.finish(ts, None, batch);
            }
            Some("assistant.turn_abort") => {
                self.capture
                    .finish(ts, Some(TurnOutcome::Interrupted), batch);
            }
            Some(
                "session.compaction_complete" | "session.compaction.completed" | "subagent.started",
            ) if !failed(data) => {
                let kind = if event["type"] == "subagent.started" {
                    SessionFactKind::SubagentSpawn
                } else {
                    SessionFactKind::Compaction
                };
                let fallback = ts.to_string();
                capture::fact(
                    batch,
                    event["id"].as_str().unwrap_or(&fallback),
                    ts,
                    kind,
                    None,
                    None,
                );
            }
            _ => {}
        }
    }

    fn capture_tool(
        &mut self,
        tool: &Value,
        name: Option<&str>,
        fallback: &str,
        ts: i64,
        batch: &mut CaptureBatch,
    ) {
        let Some(name) = name.filter(|name| !name.is_empty() && *name != "report_intent") else {
            return;
        };
        let id = tool["toolCallId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .unwrap_or(fallback);
        self.capture.begin_tool(
            capture::tool_from_arguments(id, name, ts, &tool["arguments"]),
            batch,
        );
    }

    fn set_request_start(&mut self, stream: &str, timestamp: Option<i64>) {
        if let Some(timestamp) = timestamp {
            self.request_starts.insert(stream.to_owned(), timestamp);
        } else {
            self.request_starts.remove(stream);
        }
    }

    pub(super) fn session(&self, path: &Path, directory_id: &str) -> Option<SessionMeta> {
        let started_ms = self
            .workspace
            .created
            .or(self.started)
            .or(self.workspace.updated)?;
        Some(SessionMeta {
            harness: Harness::Copilot,
            session_id: self
                .workspace
                .id
                .as_deref()
                .or(self.id.as_deref())
                .unwrap_or(directory_id)
                .to_owned(),
            cwd: self.workspace.cwd.clone().or_else(|| self.cwd.clone()),
            project_id: None,
            git_branch: self
                .workspace
                .git_branch
                .clone()
                .or_else(|| self.git_branch.clone()),
            title: self.workspace.title.clone().or_else(|| self.title.clone()),
            started_ms,
            last_active_ms: self
                .last_event
                .max(self.workspace.updated)
                .unwrap_or(started_ms)
                .max(started_ms),
            source_path: Some(path.to_string_lossy().into_owned()),
        })
    }
}

/// Reuse the native token-detail precedence for an exported cloud event.
pub fn remote_usage(event: &Value) -> Option<(String, String, TokenCounts, bool)> {
    if event["type"] != "session.usage_record" {
        return None;
    }
    let record = Record::from_event(event, Some(0), false)?;
    Some((
        record.identity,
        record.model,
        record.tokens,
        record.is_error,
    ))
}

impl Record {
    fn from_event(event: &Value, timestamp: Option<i64>, is_subagent: bool) -> Option<Self> {
        let usage = &event["data"]["usage"];
        let count = |key: &str| usage[key].as_u64().unwrap_or(0);
        let detail = |kind: &str| {
            usage
                .pointer("/copilotUsage/tokenDetails")?
                .as_array()?
                .iter()
                .find_map(|item| {
                    (item["tokenType"] == kind)
                        .then(|| item["tokenCount"].as_u64())
                        .flatten()
                })
        };
        let cache_read = detail("cache_read").unwrap_or_else(|| count("cacheReadTokens"));
        let cache_write = detail("cache_write").unwrap_or_else(|| count("cacheWriteTokens"));
        let output = detail("output").unwrap_or_else(|| count("outputTokens"));
        let tokens = TokenCounts {
            input: detail("input").unwrap_or_else(|| {
                count("inputTokens")
                    .saturating_sub(cache_read)
                    .saturating_sub(cache_write)
            }),
            output,
            cache_read,
            cache_write,
            reasoning: detail("reasoning")
                .unwrap_or_else(|| count("reasoningTokens"))
                .min(output),
            ..TokenCounts::default()
        };
        let is_error = failed(usage) || failed(&event["data"]);
        if tokens == TokenCounts::default() && !is_error {
            return None;
        }
        let identity = event["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                usage
                    .pointer("/accounting/sequence")?
                    .as_u64()
                    .map(|seq| format!("seq{seq}"))
            })?;
        Some(Self {
            identity,
            model: usage["model"]
                .as_str()
                .filter(|model| !model.trim().is_empty())
                .unwrap_or("unknown")
                .to_owned(),
            tokens,
            ts_ms: timestamp?,
            latency_ms: usage["duration"].as_i64().filter(|ms| *ms >= 0),
            ttft_ms: usage["timeToFirstTokenMs"]
                .as_f64()
                .filter(|ms| *ms > 0.0)
                .map(|ms| ms.round() as i64),
            timing_estimated: false,
            request_start_ms: None,
            tool_calls: 0,
            tool_names: Vec::new(),
            is_error,
            capture: tokencup_model::RequestCapture {
                observed: true,
                error_kind: is_error.then(|| {
                    crate::capture::error_value(
                        usage.get("error").unwrap_or(&event["data"]["error"]),
                    )
                }),
                effort: crate::capture::effort(&usage["reasoningEffort"])
                    .or_else(|| crate::capture::effort(&event["data"]["reasoningEffort"])),
            },
            is_subagent,
        })
    }

    fn finish_timing(&mut self, end: i64) {
        if self.latency_ms.is_none() {
            self.latency_ms = self
                .request_start_ms
                .take()
                .and_then(|start| estimated_latency(start, end));
            self.timing_estimated = self.latency_ms.is_some();
        }
        self.ts_ms = end;
    }

    fn with_response(&self, data: &Value) -> Option<Self> {
        let names: Vec<_> = data["toolRequests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|call| call["name"].as_str())
            .filter(|name| *name != "report_intent" && !name.is_empty())
            .collect();
        let is_error = failed(data);
        let has_content = ["content", "reasoningText"].into_iter().any(|key| {
            data[key]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty())
        });
        if names.is_empty() && !is_error && !has_content {
            return None;
        }
        Some(Self {
            tool_calls: names.len().try_into().unwrap_or(u32::MAX),
            tool_names: names
                .into_iter()
                .map(str::to_owned)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            capture: tokencup_model::RequestCapture {
                observed: true,
                error_kind: is_error
                    .then(|| crate::capture::error_value(&data["error"]))
                    .or(self.capture.error_kind),
                effort: crate::capture::effort(&data["reasoningEffort"])
                    .or_else(|| self.capture.effort.clone()),
            },
            is_error: self.is_error || is_error,
            ..self.clone()
        })
    }

    pub(super) fn event(self, directory_id: &str, session: &SessionMeta) -> UsageEvent {
        UsageEvent {
            id: format!("copilot:{directory_id}:{}", self.identity),
            harness: Harness::Copilot,
            session_id: session.session_id.clone(),
            cwd: session.cwd.clone(),
            project_id: None,
            git_branch: session.git_branch.clone(),
            model: self.model,
            ts_ms: self.ts_ms,
            tokens: self.tokens,
            cost_usd: None,
            latency_ms: self.latency_ms,
            ttft_ms: self.ttft_ms,
            timing_estimated: self.timing_estimated,
            tool_calls: self.tool_calls,
            tool_names: self.tool_names,
            is_error: self.is_error,
            capture: self.capture,
            is_subagent: self.is_subagent,
        }
    }
}

fn failed(data: &Value) -> bool {
    data["error"].is_object()
        || data["success"] == false
        || matches!(
            data["status"].as_str(),
            Some("failed" | "error" | "aborted" | "cancelled" | "canceled")
        )
}

fn timestamp(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|time| time.timestamp_millis())
}
