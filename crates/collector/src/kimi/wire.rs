// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    CaptureBatch, CapturedTool, ErrorKind, SessionFactKind, TokenCounts, TurnOutcome, UsageEvent,
};

use crate::capture;
use crate::common::{estimated_latency, fnv1a64, normalize_project_path, truncate_title};

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Parser {
    pub started_ms: Option<i64>,
    pub last_active_ms: Option<i64>,
    pub project: Option<String>,
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_role: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub spawned_agents: BTreeMap<String, (Option<String>, Option<String>)>,
    #[serde(default)]
    capture: capture::Timeline,
    step: Option<Step>,
    model: Option<String>,
    // A projection and its step can be separated by an append or be replayed on a fork.
    // Keep only usage and request metadata for joining them across incremental reads.
    messages: BTreeMap<String, Message>,
    /// Requests of the open turn by `<turn>.<step>`, with their message key, until
    /// `turn.ended` names the model each step used.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    turn_steps: BTreeMap<String, Pending>,
    #[serde(skip)]
    completed_step: Option<String>,
}

/// A request of the open turn: its message key, or the event itself when it has no
/// native message id to rebuild it from.
#[derive(Serialize, Deserialize)]
enum Pending {
    Message(String),
    Event(Box<UsageEvent>),
}

#[derive(Default, Serialize, Deserialize)]
struct Step {
    uuid: Option<String>,
    turn_step: Option<String>,
    request_ms: Option<i64>,
    response_ms: Option<i64>,
    model: Option<String>,
    usage_models: Vec<(TokenCounts, String)>,
    #[serde(default)]
    effort: Option<String>,
    tools: Tools,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Tools {
    calls: u32,
    names: BTreeSet<String>,
    ids: BTreeSet<String>,
}

impl Tools {
    fn add(&mut self, id: Option<&str>, name: Option<&str>) {
        if id.is_some_and(|id| !self.ids.insert(id.to_owned())) {
            return;
        }
        self.calls = self.calls.saturating_add(1);
        if let Some(name) = name {
            self.names.insert(name.to_owned());
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct RequestInfo {
    model: Option<String>,
    tokens: Option<TokenCounts>,
    completed_ms: Option<i64>,
    latency_ms: Option<i64>,
    ttft_ms: Option<i64>,
    estimated: bool,
    tools: Tools,
    error: bool,
    #[serde(default)]
    error_kind: Option<ErrorKind>,
    #[serde(default)]
    effort: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Message {
    step: RequestInfo,
    projection: RequestInfo,
}

impl Message {
    fn event(
        &self,
        id: String,
        session: &str,
        agent: &str,
        project: Option<&str>,
        branch: Option<&str>,
    ) -> Option<UsageEvent> {
        let step = &self.step;
        let projection = &self.projection;
        let tools = if step.tools.calls >= projection.tools.calls {
            &step.tools
        } else {
            &projection.tools
        };
        Some(UsageEvent {
            id,
            harness: super::HARNESS,
            session_id: session.to_owned(),
            project_id: None,
            cwd: project.map(str::to_owned),
            git_branch: branch.map(str::to_owned),
            model: step
                .model
                .as_deref()
                .or(projection.model.as_deref())
                .unwrap_or("unknown")
                .to_owned(),
            ts_ms: step.completed_ms.or(projection.completed_ms)?,
            tokens: step.tokens.or(projection.tokens)?,
            cost_usd: None,
            latency_ms: step.latency_ms,
            ttft_ms: step.ttft_ms,
            timing_estimated: step.estimated,
            tool_calls: tools.calls,
            tool_names: tools.names.iter().cloned().collect(),
            is_error: step.error || projection.error,
            capture: tokencup_model::RequestCapture {
                observed: true,
                error_kind: step.error_kind.or(projection.error_kind),
                effort: step.effort.clone().or_else(|| projection.effort.clone()),
            },
            is_subagent: agent != "main",
        })
    }
}

impl RequestInfo {
    fn update_step(&mut self, mut next: Self) {
        self.tokens = next.tokens.or(self.tokens);
        self.model = next.model.take().or_else(|| self.model.take());
        if next.latency_ms.is_some()
            && (self.latency_ms.is_none() || self.estimated || !next.estimated)
        {
            self.latency_ms = next.latency_ms;
            self.ttft_ms = next.ttft_ms;
            self.estimated = next.estimated;
            self.completed_ms = next.completed_ms.or(self.completed_ms);
        } else if self.completed_ms.is_none() {
            self.completed_ms = next.completed_ms;
        }
        if self.ttft_ms.is_none() {
            self.ttft_ms = next
                .ttft_ms
                .filter(|&first| self.latency_ms.is_none_or(|latency| first <= latency));
        }
        if next.tools.calls > 0 {
            self.tools = next.tools;
        }
        self.error = next.error;
        self.error_kind = next.error_kind;
        self.effort = next.effort.or_else(|| self.effort.take());
    }
}

impl Parser {
    pub fn parse(
        &mut self,
        lines: &[String],
        session: &str,
        agent: &str,
        project: Option<&str>,
        branch: Option<&str>,
        capture: &mut CaptureBatch,
    ) -> Vec<UsageEvent> {
        let mut events = BTreeMap::new();
        for line in lines {
            let Ok(record) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if record["agentId"]
                .as_str()
                .is_some_and(|owner| owner != agent)
            {
                continue;
            }
            let time =
                timestamp_ms(&record["time"]).or_else(|| timestamp_ms(&record["created_at"]));
            if let Some(time) = time {
                self.capture_record(&record, time, capture);
                self.started_ms = Some(self.started_ms.map_or(time, |start| start.min(time)));
                self.last_active_ms = self.last_active_ms.max(Some(time));
            }
            let raw = match record["type"].as_str() {
                Some("profile.bind") => {
                    if let Some(role) = record["profileName"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        self.agent_role = Some(role.to_owned());
                    }
                    None
                }
                Some("agent.spawned" | "agent.created") => {
                    if let Some(child_id) = record["childAgentId"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != agent)
                    {
                        let parent_agent = (agent != "main").then(|| agent.to_owned());
                        let role = record["subagentType"]
                            .as_str()
                            .or_else(|| record["role"].as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        self.spawned_agents
                            .insert(child_id.to_owned(), (parent_agent, role));
                    }
                    None
                }
                Some("agent.switched" | "agent.turn.started" | "turn.step.interrupted") => {
                    self.step = None;
                    None
                }
                Some("config.update") => {
                    self.project = record["cwd"]
                        .as_str()
                        .and_then(normalize_project_path)
                        .or_else(|| self.project.take());
                    self.model = model_name(&record["model"])
                        .or_else(|| model_name(&record["modelAlias"]))
                        .or_else(|| self.model.take());
                    None
                }
                Some("turn.prompt") => {
                    self.set_title(&record["input"]);
                    self.turn_steps.clear();
                    None
                }
                Some("turn.ended") => {
                    let project = project.map(str::to_owned).or_else(|| self.project.clone());
                    let ids = (session, agent, project.as_deref(), branch);
                    self.turn_ended(&record, ids, &mut events);
                    None
                }
                Some("context.append_message") if record["message"]["role"] == "user" => {
                    self.set_title(&record["message"]["content"]);
                    None
                }
                Some("llm.request") => {
                    self.request(&record, time);
                    None
                }
                Some("usage.record") => {
                    if let Some(step) = &mut self.step {
                        if let (Some(tokens), Some(model)) =
                            (usage(&record["usage"]), model_name(&record["model"]))
                        {
                            step.usage_models.push((tokens, model));
                        }
                    }
                    None
                }
                Some("context.append_loop_event") => self.loop_event(&record["event"], time),
                Some("agent.message.appended" | "human.agent.message.appended")
                    if agent == "main" =>
                {
                    self.projection(&record["message"], time)
                }
                _ => None,
            };
            let Some((identity, from_step, info)) = raw else {
                continue;
            };
            if from_step {
                if let Some(ts) = time {
                    self.capture.record_model(ts, info.latency_ms);
                    if info.error {
                        self.capture.preview(ts, TurnOutcome::Error, capture);
                    } else if info.tools.calls == 0 {
                        self.capture.preview(ts, TurnOutcome::Completed, capture);
                    }
                }
            }
            let key = match identity {
                Identity::Message(message) => format!("message:{message}"),
                Identity::Step(step) => format!("step:{step}"),
                Identity::Record => format!("record:{:016x}", fnv1a64(line.as_bytes())),
            };
            let mut standalone = Message::default();
            let message = if matches!(identity, Identity::Message(_)) {
                self.messages.entry(key.clone()).or_default()
            } else {
                &mut standalone
            };
            if from_step {
                message.step.update_step(info);
            } else {
                message.projection = info;
            }
            let completed_step = if from_step {
                self.completed_step.take()
            } else {
                None
            };
            if let Some(event) = message.event(
                format!("kimi:{session}:{agent}:{key}"),
                session,
                agent,
                project.or(self.project.as_deref()),
                branch,
            ) {
                if let Some(step) = completed_step {
                    let pending = if matches!(identity, Identity::Message(_)) {
                        Pending::Message(key.clone())
                    } else {
                        Pending::Event(Box::new(event.clone()))
                    };
                    self.turn_steps.insert(step, pending);
                }
                events.insert(event.id.clone(), event);
            }
        }
        events.into_values().collect()
    }

    /// Kimi Code 2.x names the alias in `usage.record` (`__kimi_env_model__` for the
    /// environment provider, or a config alias) and the provider model only in
    /// `turn.ended.modelSteps`. Re-emit the turn's requests with that model.
    fn turn_ended(
        &mut self,
        record: &Value,
        (session, agent, project, branch): (&str, &str, Option<&str>, Option<&str>),
        events: &mut BTreeMap<String, UsageEvent>,
    ) {
        let turn = record["turnId"]
            .as_u64()
            .map(|turn| turn.to_string())
            .or_else(|| nonempty(&record["turnId"]).map(str::to_owned));
        let Some(turn) = turn else {
            return;
        };
        for step in record["modelSteps"].as_array().into_iter().flatten() {
            if step["role"].as_str().is_some_and(|role| role != "step") {
                continue;
            }
            let (Some(model), Some(number)) = (model_name(&step["model"]), step["step"].as_u64())
            else {
                continue;
            };
            let event = match self.turn_steps.remove(&format!("{turn}.{number}")) {
                Some(Pending::Message(key)) => {
                    let Some(message) = self.messages.get_mut(&key) else {
                        continue;
                    };
                    if message.step.model.as_deref() == Some(model.as_str()) {
                        continue;
                    }
                    message.step.model = Some(model);
                    message.event(
                        format!("kimi:{session}:{agent}:{key}"),
                        session,
                        agent,
                        project,
                        branch,
                    )
                }
                Some(Pending::Event(mut event)) if event.model != model => {
                    event.model = model;
                    Some(*event)
                }
                _ => None,
            };
            if let Some(event) = event {
                events.insert(event.id.clone(), event);
            }
        }
        let prefix = format!("{turn}.");
        self.turn_steps.retain(|step, _| !step.starts_with(&prefix));
    }

    fn set_title(&mut self, value: &Value) {
        if self.title.is_none() {
            self.title = prompt(value).map(|prompt| truncate_title(prompt, 120));
        }
    }

    fn capture_record(&mut self, record: &Value, time: i64, batch: &mut CaptureBatch) {
        match record["type"].as_str() {
            Some("turn.prompt") => {
                let fallback = time.to_string();
                let id = nonempty(&record["turnId"]).unwrap_or(&fallback);
                self.capture.start(id, time, batch);
                if let Some(text) = prompt(&record["input"]) {
                    self.capture.prompt(text.chars().count() as u64, time);
                }
            }
            Some("agent.turn.completed" | "agent.turn.finished" | "turn.completed") => {
                self.capture.finish(time, None, batch)
            }
            Some("turn.step.interrupted" | "agent.turn.interrupted") => {
                self.capture
                    .finish(time, Some(TurnOutcome::Interrupted), batch);
            }
            Some("llm.request") if record["kind"] == "compaction" => {
                let key =
                    nonempty(&record["turnStep"]).map_or_else(|| time.to_string(), str::to_owned);
                capture::fact(
                    batch,
                    format!("compact:{key}"),
                    time,
                    SessionFactKind::Compaction,
                    record["trigger"].as_str(),
                    None,
                );
            }
            Some("agent.spawned" | "agent.created") => {
                let key = nonempty(&record["childAgentId"])
                    .map_or_else(|| time.to_string(), str::to_owned);
                capture::fact(
                    batch,
                    format!("spawn:{key}"),
                    time,
                    SessionFactKind::SubagentSpawn,
                    None,
                    None,
                );
            }
            Some("context.append_loop_event") => {
                let event = &record["event"];
                let Some(id) = nonempty(&event["toolCallId"]) else {
                    return;
                };
                match event["type"].as_str() {
                    Some("tool.call") => {
                        let name =
                            capture::tool_name(nonempty(&event["name"]).unwrap_or("unknown"), None);
                        let input = event.get("arguments").unwrap_or(&event["input"]);
                        let decoded = input
                            .as_str()
                            .and_then(|text| serde_json::from_str::<Value>(text).ok());
                        let input = decoded.as_ref().unwrap_or(input);
                        let command = if name == "Bash" {
                            capture::command_head(&input["command"])
                        } else {
                            None
                        };
                        let edits = if matches!(name.as_str(), "Edit" | "Write") {
                            capture::claude_edits(input)
                        } else if name == "apply_patch" {
                            input.as_str().map(capture::patch_edits).unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        self.capture.begin_tool(
                            CapturedTool {
                                id: id.to_owned(),
                                turn_id: None,
                                name,
                                started_ms: time,
                                ended_ms: None,
                                success: None,
                                command,
                                edits,
                            },
                            batch,
                        );
                    }
                    Some("tool.result" | "tool.response") => {
                        let result = &event["result"];
                        let success = capture::exit_success(event)
                            .or_else(|| capture::exit_success(result))
                            .or_else(|| event["isError"].as_bool().map(|error| !error));
                        self.capture.end_tool(id, time, success, None, batch);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn request(&mut self, record: &Value, time: Option<i64>) {
        if record["kind"].as_str().is_some_and(|kind| kind != "loop") {
            return;
        }
        let Some(step) = &mut self.step else { return };
        if let (Some(expected), Some(actual)) =
            (step.turn_step.as_deref(), record["turnStep"].as_str())
        {
            if expected != actual {
                return;
            }
        }
        // Later attempts replace failed attempts within the same step.
        step.model = model_name(&record["model"]);
        step.effort = capture::effort(&record["reasoningEffort"])
            .or_else(|| capture::effort(&record["thinkingLevel"]));
        step.request_ms = time;
        step.response_ms = None;
        step.usage_models.clear();
        step.tools = Tools::default();
    }

    fn loop_event<'a>(
        &mut self,
        event: &'a Value,
        time: Option<i64>,
    ) -> Option<(Identity<'a>, bool, RequestInfo)> {
        match event["type"].as_str()? {
            "step.begin" => {
                self.step = Some(Step {
                    uuid: nonempty(&event["uuid"]).map(str::to_owned),
                    turn_step: turn_step(event),
                    ..Step::default()
                });
                None
            }
            "tool.call" | "content.part" => {
                let step = self.step.as_mut()?;
                if step.uuid.as_deref() != nonempty(&event["stepUuid"]) {
                    return None;
                }
                if event["type"] == "tool.call" {
                    step.tools
                        .add(nonempty(&event["toolCallId"]), nonempty(&event["name"]));
                }
                step.response_ms = step.response_ms.max(time);
                None
            }
            "step.end" => self.complete(event, time),
            _ => None,
        }
    }

    fn complete<'a>(
        &mut self,
        event: &'a Value,
        time: Option<i64>,
    ) -> Option<(Identity<'a>, bool, RequestInfo)> {
        let uuid = nonempty(&event["uuid"]);
        let step = if self
            .step
            .as_ref()
            .is_some_and(|step| step.uuid.as_deref() == uuid)
        {
            self.step.take().unwrap_or_default()
        } else {
            Step::default()
        };
        let tokens = usage(&event["usage"]);
        self.completed_step = step.turn_step.clone();
        let model = step
            .model
            .or_else(|| {
                step.usage_models
                    .into_iter()
                    .rev()
                    .find_map(|(counters, model)| (Some(counters) == tokens).then_some(model))
            })
            .or_else(|| model_name(&event["model"]))
            .or_else(|| self.model.clone());
        let first = duration_ms(&event["llmFirstTokenLatencyMs"]);
        let measured = first
            .zip(duration_ms(&event["llmStreamDurationMs"]))
            .map(|(first, stream)| first + stream)
            .filter(|&total| total > 0);
        let observed_end = step.response_ms;
        let latency_ms = measured.or_else(|| estimated_latency(step.request_ms?, observed_end?));
        let ttft_ms = first.filter(|&first| latency_ms.is_none_or(|latency| first <= latency));
        let completed_ms = match (step.request_ms, latency_ms) {
            (Some(start), Some(latency)) => start
                .checked_add(latency)
                .map(|end| time.map_or(end, |time| time.min(end))),
            _ => observed_end.or(time),
        };
        let identity = nonempty(&event["messageId"])
            .map(Identity::Message)
            .or_else(|| uuid.map(Identity::Step))
            .unwrap_or(Identity::Record);
        let error_kind = kimi_error(event);
        Some((
            identity,
            true,
            RequestInfo {
                model,
                tokens,
                completed_ms,
                latency_ms,
                ttft_ms,
                estimated: measured.is_none() && latency_ms.is_some(),
                tools: step.tools,
                error: error_kind.is_some(),
                error_kind,
                effort: capture::effort(&event["reasoningEffort"]).or(step.effort),
            },
        ))
    }

    fn projection<'a>(
        &mut self,
        wrapped: &'a Value,
        time: Option<i64>,
    ) -> Option<(Identity<'a>, bool, RequestInfo)> {
        let message = &wrapped["message"];
        match message["role"].as_str()? {
            "user" => {
                self.set_title(&message["content"]);
                None
            }
            "assistant" => {
                let meta = &wrapped["meta"];
                let tokens = usage(&meta["usage"])?;
                let mut tools = Tools::default();
                for call in message["toolCalls"].as_array().into_iter().flatten() {
                    let id = nonempty(&call["id"]).or_else(|| nonempty(&call["toolCallId"]));
                    let name =
                        nonempty(&call["function"]["name"]).or_else(|| nonempty(&call["name"]));
                    tools.add(id, name);
                }
                let identity = nonempty(&meta["messageId"])
                    .map(Identity::Message)
                    .unwrap_or(Identity::Record);
                Some((
                    identity,
                    false,
                    RequestInfo {
                        model: model_name(&meta["model"]["model"]),
                        tokens: Some(tokens),
                        completed_ms: time,
                        error: kimi_error(meta).is_some(),
                        error_kind: kimi_error(meta),
                        effort: capture::effort(&meta["reasoningEffort"]),
                        tools,
                        ..RequestInfo::default()
                    },
                ))
            }
            _ => None,
        }
    }
}

enum Identity<'a> {
    Message(&'a str),
    Step(&'a str),
    Record,
}

fn turn_step(event: &Value) -> Option<String> {
    Some(format!(
        "{}.{}",
        event["turnId"].as_str()?,
        event["step"].as_u64()?
    ))
}

pub(super) fn timestamp_ms(value: &Value) -> Option<i64> {
    if let Some(time) = value.as_str() {
        return chrono::DateTime::parse_from_rfc3339(time)
            .ok()
            .map(|time| time.timestamp_millis());
    }
    let time = value
        .as_f64()
        .filter(|&time| time.is_finite() && time > 0.0)?;
    let ms = if time < 1e12 { time * 1000.0 } else { time };
    (ms < i64::MAX as f64).then_some(ms as i64)
}

fn duration_ms(value: &Value) -> Option<i64> {
    let value = value.as_f64()?;
    (0.0..=3_600_000.0)
        .contains(&value)
        .then_some(value.round() as i64)
}

fn usage(value: &Value) -> Option<TokenCounts> {
    let count = |field: &str| value[field].as_u64().unwrap_or_default();
    let output = count("output");
    // inputOther already excludes both cache buckets. Reasoning is part of output.
    let tokens = TokenCounts {
        input: count("inputOther"),
        output,
        cache_read: count("inputCacheRead"),
        cache_write: count("inputCacheCreation"),
        reasoning: count("reasoning").min(output),
        ..TokenCounts::default()
    };
    (tokens != TokenCounts::default()).then_some(tokens)
}

fn nonempty(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn model_name(value: &Value) -> Option<String> {
    nonempty(value)
        .filter(|name| !matches!(*name, "agent-loop" | "unknown" | "<synthetic>"))
        .map(str::to_owned)
}

fn kimi_error(value: &Value) -> Option<ErrorKind> {
    let provider = capture::error_value(&value["providerFinishReason"]);
    let error = capture::error_value(&value["error"]);
    [error, provider]
        .into_iter()
        .find(|kind| *kind != ErrorKind::Other)
        .or_else(|| {
            (value["isError"] == true
                || !value["error"].is_null()
                || error_reason(&value["finishReason"])
                || error_reason(&value["providerFinishReason"]))
            .then_some(ErrorKind::Other)
        })
}

fn error_reason(value: &Value) -> bool {
    value.as_str().is_some_and(|reason| {
        matches!(
            reason.to_ascii_lowercase().as_str(),
            "error" | "abort" | "aborted" | "cancelled" | "canceled" | "interrupted"
        )
    })
}

pub(super) fn prompt(value: &Value) -> Option<&str> {
    nonempty(value)
        .or_else(|| nonempty(&value["text"]))
        .or_else(|| {
            value.as_array()?.iter().find_map(|part| {
                if part["type"].as_str().is_some_and(|kind| kind != "text") {
                    return None;
                }
                nonempty(part).or_else(|| nonempty(&part["text"]))
            })
        })
        .filter(|text| {
            !["<command-name>", "<system-reminder>", "<system>"]
                .iter()
                .any(|tag| text.starts_with(tag))
        })
}
