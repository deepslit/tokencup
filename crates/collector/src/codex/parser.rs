// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};
use tokencup_model::{
    CaptureBatch, CapturedTool, ErrorKind, Harness, ServiceTier, SessionFactKind, SessionKind,
    SessionLineage, SessionMeta, TokenCounts, TurnOutcome, UsageEvent,
};

use crate::capture;
use crate::claude::{prompt_title, title_from_content};
use crate::common::normalize_project_path;

use super::timing::RequestTiming;

#[derive(Deserialize)]
struct Line<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    timestamp: Option<&'a str>,
    ordinal: Option<u64>,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Context {
    #[serde(alias = "thread_id", alias = "threadId")]
    id: Option<String>,
    cwd: Option<String>,
    git: Option<Git>,
    model: Option<String>,
    info: Option<Model>,
    source: Option<Value>,
    forked_from_id: Option<String>,
    turn_id: Option<String>,
    timestamp: Option<String>,
    effort: Option<Value>,
    reasoning_effort: Option<Value>,
    collaboration_mode: Option<Value>,
    #[serde(default, alias = "serviceTier", deserialize_with = "tier_override")]
    service_tier: Option<Value>,
    resumed_from_id: Option<String>,
    #[serde(alias = "threadSource")]
    thread_source: Option<String>,
    #[serde(alias = "parentThreadId")]
    parent_thread_id: Option<String>,
    #[serde(alias = "agent_type", alias = "agentRole", alias = "agentType")]
    agent_role: Option<String>,
    #[serde(alias = "agentPath")]
    agent_path: Option<String>,
}

#[derive(Deserialize)]
struct Git {
    branch: Option<String>,
}

#[derive(Deserialize)]
struct Model {
    model: Option<String>,
    #[serde(default, alias = "serviceTier", deserialize_with = "tier_override")]
    service_tier: Option<Value>,
    effort: Option<Value>,
    reasoning_effort: Option<Value>,
}

#[derive(Deserialize)]
struct Payload<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    role: Option<&'a str>,
    name: Option<String>,
    message: Option<&'a RawValue>,
    content: Option<&'a RawValue>,
    info: Option<UsageInfo>,
    model: Option<String>,
    rate_limits: Option<RateLimits>,
    #[serde(alias = "threadSettings")]
    thread_settings: Option<Model>,
    #[serde(alias = "serviceTier")]
    service_tier: Option<Value>,
    call_id: Option<&'a str>,
    id: Option<&'a str>,
    namespace: Option<&'a str>,
    turn_id: Option<&'a str>,
    arguments: Option<&'a RawValue>,
    input: Option<&'a RawValue>,
    output: Option<&'a RawValue>,
    action: Option<&'a RawValue>,
    status: Option<&'a RawValue>,
    trigger: Option<&'a str>,
    reason: Option<&'a str>,
    phase: Option<&'a str>,
    #[serde(default)]
    is_error: bool,
}

#[derive(Deserialize)]
struct RateLimits {
    limit_id: Option<String>,
}

#[derive(Deserialize)]
struct UsageInfo {
    #[serde(alias = "serviceTier")]
    service_tier: Option<Value>,
    total_token_usage: Option<Counters>,
    last_token_usage: Option<Counters>,
    model: Option<String>,
    model_name: Option<String>,
    effort: Option<Value>,
    reasoning_effort: Option<Value>,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
struct Counters {
    // Never include service metadata in the lane's dedup identity. Older
    // snapshots have counters only, and repeating a snapshot cannot bill twice.
    #[serde(
        default,
        alias = "serviceTier",
        deserialize_with = "parse_tier",
        skip_serializing
    )]
    service_tier: Option<ServiceTier>,
    input_tokens: u64,
    #[serde(alias = "cache_read_input_tokens")]
    cached_input_tokens: u64,
    cache_write_input_tokens: u64,
    output_tokens: u64,
    reasoning_output_tokens: u64,
    total_tokens: Option<u64>,
}

// An omitted preference inherits the thread hint. Explicit null cancels it
// for this turn, even on an incremental read in the middle of the turn.
fn tier_override<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(input).map(Some)
}

fn parse_tier<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<ServiceTier>, D::Error> {
    let value = Value::deserialize(input)?;
    Ok(value.as_str().and_then(ServiceTier::from_name))
}

impl Counters {
    fn delta(self, previous: Self) -> Self {
        Self {
            service_tier: None,
            input_tokens: self.input_tokens.saturating_sub(previous.input_tokens),
            cached_input_tokens: self
                .cached_input_tokens
                .saturating_sub(previous.cached_input_tokens),
            cache_write_input_tokens: self
                .cache_write_input_tokens
                .saturating_sub(previous.cache_write_input_tokens),
            output_tokens: self.output_tokens.saturating_sub(previous.output_tokens),
            reasoning_output_tokens: self
                .reasoning_output_tokens
                .saturating_sub(previous.reasoning_output_tokens),
            total_tokens: None,
        }
    }

    fn observe(&mut self, snapshot: Self) {
        self.input_tokens = self.input_tokens.max(snapshot.input_tokens);
        self.cached_input_tokens = self.cached_input_tokens.max(snapshot.cached_input_tokens);
        self.cache_write_input_tokens = self
            .cache_write_input_tokens
            .max(snapshot.cache_write_input_tokens);
        self.output_tokens = self.output_tokens.max(snapshot.output_tokens);
        self.reasoning_output_tokens = self
            .reasoning_output_tokens
            .max(snapshot.reasoning_output_tokens);
    }

    fn normalized(self) -> TokenCounts {
        let cache_read = self.cached_input_tokens.min(self.input_tokens);
        let cache_write = self
            .cache_write_input_tokens
            .min(self.input_tokens - cache_read);
        TokenCounts {
            input: self.input_tokens - cache_read - cache_write,
            cache_read,
            cache_write,
            output: self.output_tokens,
            reasoning: self.reasoning_output_tokens.min(self.output_tokens),
            ..TokenCounts::default()
        }
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
struct Snapshot {
    total: Counters,
    last: Option<Counters>,
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct State {
    #[serde(default)]
    pub(super) turns: crate::live::Timeline,
    id: Option<String>,
    seen_meta: bool,
    model: Option<String>,
    cwd: Option<String>,
    branch: Option<String>,
    is_subagent: bool,
    fork_started_ms: Option<i64>,
    title: Option<String>,
    started_ms: Option<i64>,
    last_active_ms: Option<i64>,
    high_water: Counters,
    snapshots: HashMap<String, Snapshot>,
    previous_snapshot: Option<Snapshot>,
    event_indices: HashMap<String, u32>,
    pending_tool_calls: u32,
    pending_tool_names: BTreeSet<String>,
    pending_error: bool,
    current_turn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_tier: Option<ServiceTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    requested_tier: Option<ServiceTier>,
    last_event_in_turn: Option<UsageEvent>,
    #[serde(default)]
    timing: RequestTiming,
    #[serde(default)]
    capture: capture::Timeline,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    pending_error_kind: Option<ErrorKind>,
    #[serde(default)]
    pending_error_event: Option<UsageEvent>,
    #[serde(default)]
    prompt_source: Option<bool>,
    #[serde(default)]
    recent_compaction: Option<(i64, bool)>,
    #[serde(default)]
    pub(super) lineage_extracted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_kind: Option<SessionKind>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    seen_efforts: std::collections::BTreeSet<String>,
}

impl State {
    pub(super) fn parse(
        &mut self,
        lines: Vec<String>,
        fallback: Option<&str>,
        batch: &mut CaptureBatch,
    ) -> Vec<UsageEvent> {
        let mut events = Vec::new();
        let capture_only = crate::common::capture_only();
        let usage_only = crate::common::usage_only();
        if !capture_only {
            self.lineage_extracted = true;
        }
        for raw in lines {
            let Ok(line) = serde_json::from_str::<Line<'_>>(&raw) else {
                continue;
            };
            let mut ts_ms = line.timestamp.and_then(parse_timestamp);
            if line.kind == "session_meta" && !self.seen_meta {
                if let Some(mut context) = line
                    .payload
                    .and_then(|raw| serde_json::from_str::<Context>(raw.get()).ok())
                {
                    self.seen_meta = true;
                    self.id = context.id.take().filter(|id| !id.is_empty());
                    ts_ms =
                        ts_ms.or_else(|| context.timestamp.as_deref().and_then(parse_timestamp));
                    let parsed = super::lineage::extract_lineage(
                        self.id.as_deref().or(fallback),
                        context.source.as_ref(),
                        context.thread_source.as_deref(),
                        context.parent_thread_id.as_deref(),
                        context.agent_role.as_deref(),
                        context.agent_path.as_deref(),
                        None,
                    );
                    self.is_subagent = parsed.is_subagent;
                    if !capture_only {
                        self.parent_session_id = parsed.lineage.parent_session_id;
                        self.agent_role = parsed.lineage.agent_role;
                        self.agent_path = parsed.lineage.agent_path;
                        self.session_kind = parsed.lineage.session_kind;
                    }
                    if context.forked_from_id.is_some() {
                        self.fork_started_ms = ts_ms;
                        if let Some(ts) = ts_ms.filter(|_| !usage_only) {
                            capture::fact(batch, "fork", ts, SessionFactKind::Fork, None, None);
                        }
                    }
                    if let Some(ts) =
                        ts_ms.filter(|_| !usage_only && context.resumed_from_id.is_some())
                    {
                        capture::fact(batch, "resume", ts, SessionFactKind::Resume, None, None);
                    }
                    if capture_only {
                        self.current_turn = context.turn_id;
                    } else {
                        self.context(context);
                    }
                }
            }
            let inherited = ts_ms
                .zip(self.fork_started_ms)
                .is_some_and(|(ts, started)| ts < started);
            if let Some(ts) = ts_ms.filter(|_| !inherited) {
                self.started_ms = Some(self.started_ms.map_or(ts, |current| current.min(ts)));
                self.last_active_ms = self.last_active_ms.max(Some(ts));
            }
            match line.kind {
                "compacted" if !inherited => {
                    if !capture_only {
                        self.timing.boundary();
                    }
                    if let Some(ts) = ts_ms.filter(|_| !usage_only) {
                        self.capture_compaction(ts, true, &value(line.payload), batch);
                    }
                }
                // The accounting record can sit between output and token_count.
                // The latter is the billable snapshot and owns the stable event ID.
                "token_usage_record" => {}
                "turn_context" if !inherited => {
                    if let Some(context) = line
                        .payload
                        .and_then(|raw| serde_json::from_str::<Context>(raw.get()).ok())
                    {
                        if capture_only {
                            if let Some(turn) = context.turn_id {
                                self.current_turn = Some(turn);
                            }
                        } else {
                            self.context(context);
                        }
                    }
                }
                "response_item" | "event_msg" => {
                    if let Some(payload) = line
                        .payload
                        .and_then(|raw| serde_json::from_str::<Payload<'_>>(raw.get()).ok())
                    {
                        if capture_only {
                            if let Some(ts) =
                                ts_ms.filter(|_| !inherited && payload.kind != "token_count")
                            {
                                self.capture_item(
                                    line.kind,
                                    &payload,
                                    ts,
                                    value_for_error(&payload, line.payload),
                                    batch,
                                );
                            }
                        } else if payload.kind == "token_count" {
                            if let Some((timestamp, ts_ms)) = line.timestamp.zip(ts_ms) {
                                if let Some(event) = self.token_count(
                                    payload,
                                    timestamp,
                                    ts_ms,
                                    line.ordinal,
                                    fallback,
                                ) {
                                    self.last_event_in_turn = Some(event.clone());
                                    events.push(event);
                                }
                            }
                        } else if !inherited {
                            if let Some(event) = self.observe_timing(line.kind, &payload, ts_ms) {
                                if self
                                    .last_event_in_turn
                                    .as_ref()
                                    .is_some_and(|last| last.id == event.id)
                                {
                                    self.last_event_in_turn = Some(event.clone());
                                }
                                events.push(event);
                            }
                            if let Some(ts) = ts_ms {
                                if !usage_only {
                                    self.capture_item(
                                        line.kind,
                                        &payload,
                                        ts,
                                        value_for_error(&payload, line.payload),
                                        batch,
                                    );
                                } else if matches!(payload.kind, "error" | "api_error") {
                                    self.pending_error_kind = Some(capture::error_value(
                                        &value_for_error(&payload, line.payload),
                                    ));
                                }
                                if matches!(payload.kind, "error" | "api_error") {
                                    self.note_error(
                                        &payload,
                                        ts,
                                        line.ordinal,
                                        fallback,
                                        &mut events,
                                    );
                                }
                            }
                            self.observe(payload, &mut events);
                        }
                    }
                }
                _ => {}
            }
        }
        events
    }

    pub(super) fn session_id<'a>(&'a self, fallback: Option<&'a str>) -> Option<&'a str> {
        self.id.as_deref().or(fallback)
    }

    fn capture_item(
        &mut self,
        kind: &str,
        payload: &Payload<'_>,
        ts: i64,
        raw: Value,
        batch: &mut CaptureBatch,
    ) {
        let turn_id = payload.turn_id.or(self.current_turn.as_deref());
        match (kind, payload.kind) {
            ("event_msg", "task_started" | "turn_started") => {
                let fallback = ts.to_string();
                self.capture.start(turn_id.unwrap_or(&fallback), ts, batch);
                self.prompt_source = None;
            }
            ("event_msg", "task_complete" | "turn_complete") => {
                self.capture.finish(ts, None, batch);
                self.prompt_source = None;
            }
            ("event_msg", "turn_aborted") => {
                let outcome = if payload.reason.or(payload.trigger) == Some("error") {
                    TurnOutcome::Error
                } else {
                    TurnOutcome::Interrupted
                };
                self.capture.finish(ts, Some(outcome), batch);
                self.prompt_source = None;
            }
            ("event_msg", "user_message") | ("response_item", "message")
                if kind == "event_msg" || payload.role == Some("user") =>
            {
                let native = kind == "event_msg";
                // A single user prompt is normally written in both event_msg and response_item.
                let content = value(if native {
                    payload.message
                } else {
                    payload.content
                });
                let wrapped_environment = content.as_array().is_some_and(|blocks| {
                    blocks.iter().all(|block| {
                        block["text"].as_str().is_some_and(|text| {
                            text.trim_start().starts_with("<environment_context>")
                                || text.trim_start().starts_with("<permissions instructions>")
                                || text.trim_start().starts_with("# AGENTS.md instructions")
                        })
                    })
                });
                if wrapped_environment {
                    return;
                }
                if self.prompt_source == Some(!native) && self.capture.has_prompt() {
                    self.prompt_source = None;
                    return;
                }
                let chars = capture::text_chars(&content, "input_text");
                if let Some(chars) = chars {
                    if !self.capture.has_turn() {
                        let fallback = ts.to_string();
                        self.capture.start(turn_id.unwrap_or(&fallback), ts, batch);
                    }
                    self.capture.prompt(chars, ts);
                    self.prompt_source = Some(native);
                }
            }
            ("event_msg", "error" | "api_error") => {
                self.pending_error_kind = Some(capture::error_value(&raw));
                self.capture.error(ts);
            }
            ("event_msg", "session_resumed" | "thread_resumed") => {
                capture::fact(
                    batch,
                    format!("resume:{ts}"),
                    ts,
                    SessionFactKind::Resume,
                    None,
                    None,
                );
            }
            ("response_item", item) if item.ends_with("_call_output") => {
                let success = payload.output.and_then(codex_tool_success);
                if let Some(id) = payload.call_id.or(payload.id) {
                    if self
                        .capture
                        .end_tool(id, ts, success, None, batch)
                        .as_deref()
                        == Some("spawn_agent")
                        && success == Some(true)
                    {
                        capture::fact(
                            batch,
                            format!("spawn:{id}"),
                            ts,
                            SessionFactKind::SubagentSpawn,
                            None,
                            None,
                        );
                    }
                }
                self.capture.input(ts);
            }
            ("event_msg", "exec_command_end" | "patch_apply_end" | "mcp_tool_call_end") => {
                if let Some(id) = payload.call_id {
                    let edits = if payload.kind == "patch_apply_end" {
                        capture::applied_edits(&raw["changes"])
                    } else {
                        None
                    };
                    self.capture
                        .end_tool(id, ts, capture::exit_success(&raw), edits, batch);
                }
                // The response item, when present, remains the model's input boundary.
            }
            ("event_msg", "context_compacted") => self.capture_compaction(ts, false, &raw, batch),
            ("response_item", item) if item.ends_with("_call") => {
                self.capture.output(ts);
                self.prompt_source = None;
                let Some(id) = payload.call_id.or(payload.id) else {
                    return;
                };
                let name =
                    capture::tool_name(payload.name.as_deref().unwrap_or(item), payload.namespace);
                let args = if matches!(name.as_str(), "Bash" | "apply_patch") {
                    let value = value(payload.arguments.or(payload.input).or(payload.action));
                    if let Some(text) = value.as_str().filter(|value| value.starts_with('{')) {
                        serde_json::from_str(text).unwrap_or(value)
                    } else {
                        value
                    }
                } else {
                    Value::Null
                };
                let command = if name == "Bash" {
                    capture::command_head(&args["command"])
                        .or_else(|| capture::command_head(&args["cmd"]))
                } else {
                    None
                };
                let edits = if name == "apply_patch" {
                    args.as_str()
                        .or_else(|| args["patch"].as_str())
                        .or_else(|| args["input"].as_str())
                        .map(capture::patch_edits)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                self.capture.begin_tool(
                    CapturedTool {
                        id: id.to_owned(),
                        turn_id: None,
                        name,
                        started_ms: ts,
                        ended_ms: None,
                        success: None,
                        command,
                        edits,
                    },
                    batch,
                );
                if let Some(success) = value(payload.status).as_str().and_then(|s| match s {
                    "completed" if item == "web_search_call" => Some(true),
                    "failed" | "incomplete" => Some(false),
                    _ => None,
                }) {
                    self.capture.end_tool(id, ts, Some(success), None, batch);
                }
            }
            ("response_item", "reasoning" | "message") => {
                self.capture.output(ts);
                self.prompt_source = None;
                if payload.phase == Some("final_answer") {
                    self.capture.recover();
                    self.capture.preview(ts, TurnOutcome::Completed, batch);
                }
            }
            _ => {}
        }
    }

    fn capture_compaction(
        &mut self,
        ts: i64,
        transcript_record: bool,
        raw: &Value,
        batch: &mut CaptureBatch,
    ) {
        self.capture.input(ts);
        let paired = self.recent_compaction.filter(|(previous, kind)| {
            *kind != transcript_record && ts.abs_diff(*previous) <= 3_000
        });
        let key = paired.map_or(ts, |(previous, _)| previous);
        if paired.is_some() && !transcript_record {
            self.recent_compaction = None;
            return;
        }
        self.recent_compaction = paired.is_none().then_some((ts, transcript_record));
        capture::fact(
            batch,
            format!("compact:{key}"),
            ts,
            SessionFactKind::Compaction,
            raw["trigger"].as_str().or_else(|| raw["reason"].as_str()),
            raw["duration_ms"].as_u64(),
        );
    }

    fn note_error(
        &mut self,
        payload: &Payload<'_>,
        ts: i64,
        ordinal: Option<u64>,
        fallback: Option<&str>,
        events: &mut Vec<UsageEvent>,
    ) {
        let Some(session_id) = self.session_id(fallback) else {
            return;
        };
        let event = UsageEvent {
            id: format!(
                "codex:{session_id}:error:{ts}:{}",
                ordinal.unwrap_or_default()
            ),
            harness: Harness::Codex,
            session_id: session_id.to_owned(),
            cwd: self.cwd.clone(),
            project_id: None,
            git_branch: self.branch.clone(),
            model: ServiceTier::qualify(
                self.model.clone().unwrap_or_else(|| "unknown".into()),
                self.requested_tier,
            ),
            ts_ms: ts,
            tokens: TokenCounts::default(),
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: Vec::new(),
            is_error: true,
            is_subagent: self.is_subagent,
            capture: tokencup_model::RequestCapture {
                observed: true,
                error_kind: self.pending_error_kind.or(Some(ErrorKind::Other)),
                effort: self.effort.clone(),
            },
        };
        if let Some(previous) = self.pending_error_event.replace(event) {
            if payload.trigger != Some("retry")
                || previous.capture.error_kind != self.pending_error_kind
            {
                events.push(previous);
            }
        }
    }

    fn set_turn(&mut self, turn_id: Option<String>) {
        if turn_id.is_some() && self.current_turn != turn_id {
            self.current_turn = turn_id;
            self.requested_tier = self.thread_tier;
            self.pending_error = false;
            self.pending_error_kind = None;
            self.last_event_in_turn = None;
        }
    }

    fn observe_timing(
        &mut self,
        kind: &str,
        payload: &Payload<'_>,
        ts_ms: Option<i64>,
    ) -> Option<UsageEvent> {
        match (kind, payload.kind) {
            ("event_msg", "task_complete" | "turn_complete" | "turn_aborted") => {
                self.timing.boundary();
            }
            ("event_msg", "task_started" | "turn_started" | "user_message")
            | ("response_item", "message")
                if kind == "event_msg" || payload.role == Some("user") =>
            {
                self.timing.input(ts_ms);
            }
            ("response_item", item) if item.ends_with("_call_output") => {
                self.timing.input(ts_ms);
            }
            ("response_item", item)
                if item == "reasoning"
                    || item.ends_with("_call")
                    || (item == "message" && payload.role == Some("assistant")) =>
            {
                return self.timing.output(ts_ms?);
            }
            _ => {}
        }
        None
    }

    fn context(&mut self, context: Context) {
        let mode = context.collaboration_mode.as_ref().unwrap_or(&Value::Null);
        let found = context
            .effort
            .as_ref()
            .and_then(capture::effort)
            .or_else(|| context.reasoning_effort.as_ref().and_then(capture::effort))
            .or_else(|| capture::effort(&mode["settings"]["reasoning_effort"]));
        if let Some(effort) = found {
            self.seen_efforts.insert(effort.clone());
            self.effort = Some(effort);
        }
        self.set_turn(context.turn_id);
        if let Some(value) = context
            .service_tier
            .as_ref()
            .or_else(|| context.info.as_ref()?.service_tier.as_ref())
        {
            self.requested_tier = value.as_str().and_then(ServiceTier::requested);
        }
        if let Some(model) = context.model.or_else(|| context.info?.model) {
            self.set_model(model);
        }
        if let Some(cwd) = context.cwd.as_deref().and_then(normalize_project_path) {
            self.cwd = Some(cwd);
        }
        if let Some(branch) = context
            .git
            .and_then(|git| git.branch)
            .filter(|branch| !branch.is_empty())
        {
            self.branch = Some(branch);
        }
    }

    fn set_model(&mut self, model: String) {
        if !model.is_empty() {
            self.model = Some(model);
        }
    }

    fn observe(&mut self, payload: Payload<'_>, events: &mut Vec<UsageEvent>) {
        match payload.kind {
            "thread_settings_applied" => {
                // This is the configured tier, not a receipt. A new snapshot
                // with a missing/null tier explicitly clears an older hint.
                self.thread_tier = payload
                    .thread_settings
                    .as_ref()
                    .and_then(|settings| settings.service_tier.as_ref())
                    .or(payload.service_tier.as_ref())
                    .and_then(Value::as_str)
                    .and_then(ServiceTier::requested);
                self.requested_tier = self.thread_tier;
                if let Some(settings) = payload.thread_settings {
                    if let Some(effort) = settings
                        .effort
                        .as_ref()
                        .and_then(capture::effort)
                        .or_else(|| settings.reasoning_effort.as_ref().and_then(capture::effort))
                    {
                        self.seen_efforts.insert(effort.clone());
                        self.effort = Some(effort);
                    }
                    if let Some(model) = settings.model {
                        self.set_model(model);
                    }
                }
            }
            "task_started" | "turn_started" => {
                if payload.turn_id.is_none() || payload.turn_id != self.current_turn.as_deref() {
                    self.requested_tier = self.thread_tier;
                }
            }
            "function_call" | "custom_tool_call" | "local_shell_call" => {
                self.pending_tool_calls = self.pending_tool_calls.saturating_add(1);
                let name = payload.name.unwrap_or_else(|| payload.kind.to_owned());
                if !name.is_empty() {
                    self.pending_tool_names.insert(name);
                }
            }
            "user_message" | "message" if self.title.is_none() => {
                let content = if payload.kind == "user_message" {
                    payload.message
                } else {
                    payload.content.filter(|_| payload.role == Some("user"))
                };
                self.title = content.and_then(|raw| {
                    if raw.get().starts_with('"') {
                        prompt_title(&serde_json::from_str::<String>(raw.get()).ok()?)
                    } else {
                        title_from_content(raw, "input_text")
                    }
                });
            }
            "error" | "api_error" => self.pending_error = true,
            "turn_aborted" => {
                self.requested_tier = self.thread_tier;
                events.extend(self.pending_error_event.take());
                if let Some(mut event) = self.last_event_in_turn.take() {
                    event.is_error = true;
                    event.capture.error_kind = event.capture.error_kind.or(Some(ErrorKind::Other));
                    events.push(event);
                }
                self.pending_error = false;
                self.pending_error_kind = None;
            }
            "task_complete" | "turn_complete" => {
                self.requested_tier = self.thread_tier;
                events.extend(self.pending_error_event.take());
                self.pending_error_kind = None;
                self.pending_error = false;
                self.last_event_in_turn = None;
            }
            _ => {}
        }
    }

    fn token_count(
        &mut self,
        payload: Payload<'_>,
        timestamp: &str,
        ts_ms: i64,
        ordinal: Option<u64>,
        fallback: Option<&str>,
    ) -> Option<UsageEvent> {
        let mut info = payload.info?;
        // Only explicit usage metadata can confirm delivery, including a
        // downgrade to default. Thread/turn preferences remain unconfirmed.
        let reported = info
            .last_token_usage
            .as_mut()
            .and_then(|c| c.service_tier.take())
            .or_else(|| {
                info.service_tier
                    .as_ref()?
                    .as_str()
                    .and_then(ServiceTier::from_name)
            })
            .or_else(|| {
                payload
                    .service_tier
                    .as_ref()?
                    .as_str()
                    .and_then(ServiceTier::from_name)
            });
        if let Some(total) = &mut info.total_token_usage {
            total.service_tier = None;
        }
        let same_turn = payload
            .turn_id
            .zip(self.current_turn.as_deref())
            .is_none_or(|(a, b)| a == b);
        let tier = reported.or(if same_turn { self.requested_tier } else { None });
        let tokens = self
            .request_counters(
                info.total_token_usage,
                info.last_token_usage,
                payload.rate_limits.and_then(|limit| limit.limit_id),
            )?
            .normalized();
        if self.fork_started_ms.is_some_and(|started| ts_ms < started) {
            return None;
        }
        if let Some(model) = info.model.or(info.model_name).or(payload.model) {
            self.set_model(model);
        }
        let model = self.model.as_deref().unwrap_or("unknown");
        if tokens == TokenCounts::default() || model == "<synthetic>" {
            return None;
        }
        let session_id = self.id.as_deref().or(fallback)?.to_owned();
        // Counters can repeat across limit lanes and some snapshots only carry last usage.
        // Keep the full timestamp plus its ordinal or its position among billable snapshots
        // at that timestamp. This also survives moving a rollout to archived_sessions.
        let key = match ordinal {
            Some(ordinal) => format!("ordinal:{ordinal}"),
            None => {
                let next = self.event_indices.entry(timestamp.to_owned()).or_default();
                let index = *next;
                *next += 1;
                index.to_string()
            }
        };
        let is_error = std::mem::take(&mut self.pending_error) || payload.is_error;
        let error_kind = self
            .pending_error_kind
            .take()
            .or(is_error.then_some(ErrorKind::Other));
        let effort = info
            .effort
            .as_ref()
            .and_then(capture::effort)
            .or_else(|| info.reasoning_effort.as_ref().and_then(capture::effort))
            .or_else(|| self.effort.clone());
        if let Some(eff) = &effort {
            self.seen_efforts.insert(eff.clone());
        }
        self.pending_error_event = None;
        let mut event = UsageEvent {
            id: format!("codex:{session_id}:{timestamp}:{key}"),
            harness: Harness::Codex,
            session_id,
            project_id: None,
            cwd: self.cwd.clone(),
            git_branch: self.branch.clone(),
            model: ServiceTier::qualify(model.to_owned(), tier),
            ts_ms,
            tokens,
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: std::mem::take(&mut self.pending_tool_calls),
            tool_names: std::mem::take(&mut self.pending_tool_names)
                .into_iter()
                .collect(),
            is_error,
            capture: tokencup_model::RequestCapture {
                observed: true,
                error_kind,
                effort,
            },
            is_subagent: self.is_subagent,
        };
        self.timing.attach(&mut event);
        Some(event)
    }

    fn request_counters(
        &mut self,
        total: Option<Counters>,
        last: Option<Counters>,
        lane: Option<String>,
    ) -> Option<Counters> {
        let Some(total) = total else {
            return last;
        };
        let snapshot = Snapshot { total, last };
        let lane = lane.unwrap_or_default();
        let duplicate = self.previous_snapshot == Some(snapshot)
            || self.snapshots.get(&lane) == Some(&snapshot);
        self.snapshots.insert(lane, snapshot);
        self.previous_snapshot = Some(snapshot);
        let delta = last.unwrap_or_else(|| total.delta(self.high_water));
        self.high_water.observe(total);
        (!duplicate).then_some(delta)
    }

    pub(super) fn session(&self, path: &Path, fallback: Option<&str>) -> Option<SessionMeta> {
        Some(SessionMeta {
            harness: Harness::Codex,
            session_id: self.id.as_deref().or(fallback)?.to_owned(),
            project_id: None,
            cwd: self.cwd.clone(),
            git_branch: self.branch.clone(),
            title: self.title.clone(),
            started_ms: self.started_ms?,
            last_active_ms: self.last_active_ms?,
            source_path: Some(path.to_string_lossy().into_owned()),
        })
    }

    pub(super) fn lineage(&self, fallback: Option<&str>) -> SessionLineage {
        let self_id = self.id.as_deref().or(fallback);
        let effort = if !self.seen_efforts.is_empty() {
            let mut all = self.seen_efforts.clone();
            if let Some(cur) = &self.effort {
                all.insert(cur.clone());
            }
            Some(all.into_iter().collect::<Vec<_>>().join(","))
        } else {
            self.effort.clone()
        };
        SessionLineage {
            parent_session_id: self
                .parent_session_id
                .clone()
                .filter(|p| self_id != Some(p.as_str())),
            parent_call_id: None,
            agent_role: self.agent_role.clone(),
            agent_path: self.agent_path.clone(),
            session_kind: self
                .session_kind
                .or(self.is_subagent.then_some(SessionKind::Subagent)),
            effort,
        }
    }

    pub(super) fn apply_head_lineage(&mut self, fallback: Option<&str>, head: SessionLineage) {
        let self_id = self.id.as_deref().or(fallback);
        if self.parent_session_id.is_none() {
            self.parent_session_id = head
                .parent_session_id
                .filter(|p| self_id != Some(p.as_str()));
        }
        if self.agent_role.is_none() {
            self.agent_role = head.agent_role;
        }
        if self.agent_path.is_none() {
            self.agent_path = head.agent_path;
        }
        if self.session_kind.is_none() {
            self.session_kind = head.session_kind;
        }
        if let Some(eff_csv) = &head.effort {
            for item in eff_csv.split(',') {
                let t = item.trim();
                if !t.is_empty() {
                    self.seen_efforts.insert(t.to_owned());
                }
            }
        }
        if self.effort.is_none() {
            self.effort = head
                .effort
                .and_then(|s| s.split(',').next().map(str::to_owned));
        }
        if matches!(
            self.session_kind,
            Some(SessionKind::Subagent | SessionKind::Guardian)
        ) {
            self.is_subagent = true;
        }
    }
}

fn parse_timestamp(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|parsed| parsed.timestamp_millis())
}

fn value(raw: Option<&RawValue>) -> Value {
    raw.and_then(|raw| serde_json::from_str(raw.get()).ok())
        .unwrap_or_default()
}

fn value_for_error(payload: &Payload<'_>, raw: Option<&RawValue>) -> Value {
    if matches!(
        payload.kind,
        "error"
            | "api_error"
            | "exec_command_end"
            | "patch_apply_end"
            | "mcp_tool_call_end"
            | "context_compacted"
    ) {
        value(raw)
    } else {
        Value::Null
    }
}

fn codex_tool_success(output: &RawValue) -> Option<bool> {
    let raw = output.get();
    if let Some(text) = raw.strip_prefix('"') {
        if ["Error:", "Failed to ", "apply_patch verification failed"]
            .iter()
            .any(|prefix| text.starts_with(prefix))
        {
            return Some(false);
        }
        for line in text.split(r"\n").take(5) {
            if line == "Output:" {
                break;
            }
            if let Some(code) = line
                .strip_prefix("Process exited with code ")
                .and_then(|s| s.trim().parse::<i64>().ok())
            {
                return Some(code == 0);
            }
        }
        return Some(true);
    }
    let data = value(Some(output));
    capture::exit_success(&data)
        .or_else(|| data["metadata"]["exit_code"].as_i64().map(|code| code == 0))
        .or_else(|| (!data.is_null()).then_some(true))
}
