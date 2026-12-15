// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    CaptureBatch, CapturedTool, Harness, ServiceTier, SessionFactKind, SessionMeta, TokenCounts,
    TurnOutcome, UsageEvent,
};

use crate::capture;
use crate::claude::prompt_title;
use crate::common::{estimated_latency, fnv1a64, normalize_project_path, NewLines};

#[derive(Default, Deserialize, Serialize)]
pub(super) struct State {
    #[serde(default)]
    pub(super) turns: crate::live::Timeline,
    pub(super) slot_revision: Option<u64>,
    id: Option<String>,
    cwd: Option<String>,
    branch: Option<String>,
    parent: Option<PathBuf>,
    started_ms: Option<i64>,
    last_active_ms: Option<i64>,
    first_prompt: Option<String>,
    #[serde(default)]
    capture: capture::Timeline,
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tiers: Option<TierSettings>,
    /// Recent assistant responses by response id and usage. Oh My Pi can append the
    /// same response twice under new entry ids (seen in 19.6 after a compaction).
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    recent_responses: VecDeque<String>,
}

const RECENT_RESPONSES: usize = 32;

/// Oh My Pi's speed setting for each vendor family. It shows what was asked
/// for, not what the server used.
#[derive(Clone, Copy, Default, Deserialize, Serialize)]
struct TierSettings {
    openai: Option<ServiceTier>,
    anthropic: Option<ServiceTier>,
    google: Option<ServiceTier>,
}

impl TierSettings {
    /// An older entry holds one value for the session instead of a map.
    fn read(value: &Value) -> Self {
        let family = |name: &str| {
            let value = if value.is_string() {
                value
            } else {
                &value[name]
            };
            value.as_str().and_then(ServiceTier::requested)
        };
        Self {
            openai: family("openai"),
            anthropic: family("anthropic"),
            google: family("google"),
        }
    }

    fn requested(self, model: &str) -> Option<ServiceTier> {
        let model = model.rsplit('/').next()?.to_ascii_lowercase();
        let is = |prefixes: &[&str]| prefixes.iter().any(|prefix| model.starts_with(prefix));
        if is(&["claude-"]) {
            self.anthropic
        } else if is(&["gpt-", "codex-", "o1", "o3", "o4"]) {
            self.openai
        } else if is(&["gemini-"]) {
            self.google
        } else {
            None
        }
    }
}

impl State {
    pub(super) fn parse(
        &mut self,
        harness: Harness,
        path: &Path,
        subagent: bool,
        paths: &HashSet<PathBuf>,
        read: &NewLines,
        batch: &mut CaptureBatch,
    ) -> Vec<UsageEvent> {
        let mut events = Vec::new();
        for line in &read.lines {
            let Ok(entry) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let kind = entry["type"].as_str().unwrap_or_default();
            if self.id.is_none() {
                match kind {
                    "title" if harness == Harness::Omp => {
                        self.name = label(&entry["title"]).and_then(prompt_title);
                    }
                    "session" if entry["version"].as_u64() != Some(0) => {
                        self.id = label(&entry["id"])
                            .filter(|id| id.len() <= 256)
                            .map(str::to_owned);
                        self.cwd = entry["cwd"].as_str().and_then(normalize_project_path);
                        self.branch = git_branch(&entry).map(str::to_owned);
                        self.started_ms = timestamp(&entry["timestamp"]);
                        if self.name.is_none() && harness == Harness::Omp {
                            self.name = label(&entry["title"]).and_then(prompt_title);
                        }
                        self.parent = entry["parentSession"]
                            .as_str()
                            .and_then(|reference| reference_path(path, reference));
                        if let Some(ts) = self
                            .started_ms
                            .filter(|_| self.parent.is_some() && !subagent)
                        {
                            capture::fact(batch, "fork", ts, SessionFactKind::Fork, None, None);
                        }
                    }
                    _ => {}
                }
                continue;
            }
            // A fork starts with its parent's entries, and keeps the setting.
            if kind == "service_tier_change" && harness == Harness::Omp {
                self.tiers = Some(TierSettings::read(&entry["serviceTier"]));
            }
            let message = &entry["message"];
            let ts = timestamp(&entry["timestamp"]).or_else(|| timestamp(&message["timestamp"]));
            let inherited = ts
                .zip(self.started_ms)
                .is_some_and(|(ts, start)| ts < start)
                && self
                    .parent
                    .as_ref()
                    .is_some_and(|parent| paths.contains(parent));
            if inherited {
                continue;
            }
            self.last_active_ms = self.last_active_ms.max(ts);
            if let Some(branch) = git_branch(&entry).or_else(|| git_branch(message)) {
                self.branch = Some(branch.to_owned());
            }
            match kind {
                "session_info" => self.name = label(&entry["name"]).and_then(prompt_title),
                "title" if harness == Harness::Omp => {
                    self.name = label(&entry["title"]).and_then(prompt_title);
                }
                "message" if message["role"] == "user" && self.first_prompt.is_none() => {
                    self.first_prompt = text_title(&message["content"]);
                }
                _ => {}
            }

            let repeated = kind == "message"
                && message["role"] == "assistant"
                && repeated_response(&mut self.recent_responses, message);
            // A repeated response is neither a request nor a model call of the turn.
            if let Some(ts) = ts.filter(|_| !repeated) {
                self.capture_entry(&entry, kind, ts, batch);
            }
            let Some(context) = self.context(harness, subagent) else {
                continue;
            };
            let ts_ms = ts.unwrap_or(self.started_ms.unwrap_or(read.cursor.mtime_ms));
            let event = match kind {
                "message" if repeated => None,
                "message" if message["role"] == "assistant" => context.event(
                    entry_key(&entry, "assistant"),
                    ts_ms,
                    &message["usage"],
                    Some(message),
                    timing(&entry, message),
                ),
                "compaction" | "branch_summary" => context.event(
                    entry_key(&entry, kind),
                    ts_ms,
                    &entry["usage"],
                    None,
                    Timing::default(),
                ),
                "model_usage" if harness == Harness::Omp => context.event(
                    entry_key(&entry, kind),
                    ts_ms,
                    &entry["usage"],
                    Some(&entry),
                    timing(&entry, &entry),
                ),
                "message" if message["role"] == "toolResult" => {
                    let links = session_links(&message["details"]);
                    if harness == Harness::Pi && message["usage"].is_null() && links.is_empty() {
                        official_subagent_events(&context, &entry, ts_ms, &mut events);
                    }
                    if harness == Harness::Pi
                        && !links.is_empty()
                        && links.iter().all(|link| {
                            reference_path(path, link).is_some_and(|p| paths.contains(&p))
                        })
                    {
                        continue;
                    }
                    Context {
                        subagent: subagent
                            || !links.is_empty()
                            || message["toolName"] == "subagent",
                        ..context
                    }
                    .event(
                        entry_key(&entry, "tool_result"),
                        ts_ms,
                        &message["usage"],
                        None,
                        Timing::default(),
                    )
                }
                _ => None,
            };
            events.extend(event);
        }
        events
    }

    fn capture_entry(&mut self, entry: &Value, kind: &str, ts: i64, batch: &mut CaptureBatch) {
        let message = &entry["message"];
        let message_kind = if kind == "message" {
            message["role"].as_str().unwrap_or_default()
        } else {
            kind
        };
        match message_kind {
            "user" => {
                let chars = capture::text_chars(&message["content"], "text");
                if let Some(chars) = chars {
                    let fallback = ts.to_string();
                    self.capture
                        .start(label(&entry["id"]).unwrap_or(&fallback), ts, batch);
                    self.capture.prompt(chars, ts);
                }
            }
            "assistant" => {
                let time = timing(entry, message).latency_ms;
                if time.is_some() {
                    self.capture.record_model(ts, time);
                    self.capture.input(ts);
                } else {
                    self.capture.output(ts);
                }
                for call in array(&message["content"]).filter(|part| part["type"] == "toolCall") {
                    let (Some(id), Some(name)) = (label(&call["id"]), label(&call["name"])) else {
                        continue;
                    };
                    let name = capture::tool_name(name, None);
                    let input = &call["arguments"];
                    let command = if name == "Bash" {
                        capture::command_head(&input["command"])
                    } else {
                        None
                    };
                    let edits = match name.as_str() {
                        "Edit" | "Write" => capture::claude_edits(input),
                        "apply_patch" => input["patch"]
                            .as_str()
                            .map(capture::patch_edits)
                            .unwrap_or_default(),
                        _ => Vec::new(),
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
                }
                let outcome = match label(&message["stopReason"]) {
                    Some("stop" | "length") => Some(TurnOutcome::Completed),
                    Some("error") => Some(TurnOutcome::Error),
                    Some("aborted") => Some(TurnOutcome::Interrupted),
                    _ => None,
                };
                if let Some(outcome) = outcome {
                    self.capture.finish(ts, Some(outcome), batch);
                }
            }
            "toolResult" => {
                if let Some(id) = label(&message["toolCallId"]) {
                    let success = message["isError"]
                        .as_bool()
                        .map(|error| !error)
                        .or_else(|| capture::exit_success(&message["details"]));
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
            "compaction" => capture::fact(
                batch,
                entry_key(entry, kind),
                ts,
                SessionFactKind::Compaction,
                entry["trigger"].as_str(),
                entry["durationMs"].as_u64(),
            ),
            _ => {}
        }
    }

    fn context(&self, harness: Harness, subagent: bool) -> Option<Context<'_>> {
        Some(Context {
            harness,
            session_id: self.id.as_deref()?,
            cwd: self.cwd.as_deref(),
            branch: self.branch.as_deref(),
            subagent,
            tiers: self.tiers.unwrap_or_default(),
        })
    }

    pub(super) fn session(
        &self,
        harness: Harness,
        path: &Path,
        fallback_ms: i64,
    ) -> Option<SessionMeta> {
        let started_ms = self
            .started_ms
            .or(self.last_active_ms)
            .unwrap_or(fallback_ms);
        Some(SessionMeta {
            harness,
            session_id: self.id.clone()?,
            cwd: self.cwd.clone(),
            project_id: None,
            git_branch: self.branch.clone(),
            title: self
                .name
                .clone()
                .or_else(|| self.first_prompt.clone())
                .or_else(|| self.cwd.as_deref()?.rsplit('/').find_map(prompt_title)),
            started_ms,
            last_active_ms: self.last_active_ms.unwrap_or(started_ms).max(started_ms),
            source_path: Some(path.to_string_lossy().into_owned()),
        })
    }
}

struct Context<'a> {
    harness: Harness,
    session_id: &'a str,
    cwd: Option<&'a str>,
    branch: Option<&'a str>,
    subagent: bool,
    tiers: TierSettings,
}

impl Context<'_> {
    fn tier(&self, carrier: &Value, model: &str) -> Option<ServiceTier> {
        // The message carries the tier the vendor served. A value that names
        // no known speed still rules out the setting.
        if let Some(served) = carrier["serviceTier"].as_str() {
            ServiceTier::from_name(served)
        } else if carrier["role"] == "assistant" {
            self.tiers.requested(model)
        } else {
            None
        }
    }

    fn event(
        &self,
        key: String,
        ts_ms: i64,
        usage: &Value,
        carrier: Option<&Value>,
        timing: Timing,
    ) -> Option<UsageEvent> {
        let count = |key| usage[key].as_u64().unwrap_or_default();
        let output = count("output");
        // Pi 1.x reports the 1-hour part of an Anthropic cache write inside `cacheWrite`.
        let cache_write = count("cacheWrite");
        let cache_write_1h = count("cacheWrite1h").min(cache_write);
        let tokens = TokenCounts {
            input: count("input"),
            output,
            cache_read: count("cacheRead"),
            cache_write: cache_write - cache_write_1h,
            cache_write_1h,
            reasoning: usage["reasoningTokens"]
                .as_u64()
                .unwrap_or_else(|| count("reasoning"))
                .min(output),
        };
        let carrier = carrier.unwrap_or(&Value::Null);
        let is_error = matches!(carrier["stopReason"].as_str(), Some("error" | "aborted"));
        let has_cost = usage["cost"].as_f64().is_some_and(|cost| cost > 0.0)
            || usage["cost"].as_object().is_some_and(|cost| {
                cost.values()
                    .any(|value| value.as_f64().is_some_and(|cost| cost > 0.0))
            });
        if tokens == TokenCounts::default() && !is_error && !has_cost {
            return None;
        }
        let model = label(&carrier["responseModel"])
            .or_else(|| label(&carrier["model"]))
            .unwrap_or("unknown");
        let mut key_model: String = model.chars().take(512).collect();
        if self.harness == Harness::Omp {
            key_model = ServiceTier::qualify(key_model, self.tier(carrier, model));
        }
        let (tool_calls, tool_names) = tool_calls(&carrier["content"], "toolCall");
        Some(UsageEvent {
            id: format!("{}:{key}", self.harness.as_str()),
            harness: self.harness,
            session_id: self.session_id.to_owned(),
            cwd: self.cwd.map(str::to_owned),
            project_id: None,
            git_branch: self.branch.map(str::to_owned),
            model: key_model,
            ts_ms,
            tokens,
            cost_usd: None,
            latency_ms: timing.latency_ms,
            ttft_ms: timing.ttft_ms,
            timing_estimated: timing.estimated,
            tool_calls,
            tool_names,
            is_error,
            capture: tokencup_model::RequestCapture {
                observed: true,
                error_kind: is_error.then(|| {
                    crate::capture::error_value(
                        carrier.get("error").unwrap_or(&carrier["errorMessage"]),
                    )
                }),
                effort: crate::capture::effort(&carrier["reasoningEffort"])
                    .or_else(|| crate::capture::effort(&carrier["thinkingLevel"])),
            },
            is_subagent: self.subagent,
        })
    }
}

fn official_subagent_events(
    context: &Context<'_>,
    entry: &Value,
    ts_ms: i64,
    events: &mut Vec<UsageEvent>,
) {
    let message = &entry["message"];
    let details = &message["details"];
    if message["toolName"] != "subagent"
        || !matches!(
            details["mode"].as_str(),
            Some("single" | "parallel" | "chain")
        )
    {
        return;
    }
    let context = Context {
        subagent: true,
        ..*context
    };
    let parent = entry_key(entry, "subagent");
    for (result_index, result) in array(&details["results"]).enumerate() {
        let mut requests = array(&result["messages"])
            .enumerate()
            .filter(|(_, child)| child["role"] == "assistant" && child["usage"].is_object())
            .peekable();
        if requests.peek().is_none() {
            events.extend(context.event(
                format!("{parent}:result:{result_index}:aggregate"),
                ts_ms,
                &result["usage"],
                Some(result),
                Timing::default(),
            ));
        }
        for (message_index, child) in requests {
            let child_ts = timestamp(&child["timestamp"]).unwrap_or(ts_ms);
            events.extend(context.event(
                format!("{parent}:result:{result_index}:message:{message_index}"),
                child_ts,
                &child["usage"],
                Some(child),
                timing(child, child),
            ));
        }
    }
}

/// True when this assistant message repeats a recent one: same response id and usage.
fn repeated_response(recent: &mut VecDeque<String>, message: &Value) -> bool {
    let Some(response) = label(&message["responseId"]).filter(|id| id.len() <= 256) else {
        return false;
    };
    let usage = &message["usage"];
    let key = format!(
        "{response}:{}:{}:{}:{}",
        usage["input"], usage["output"], usage["cacheRead"], usage["cacheWrite"]
    );
    if recent.contains(&key) {
        return true;
    }
    if recent.len() == RECENT_RESPONSES {
        recent.pop_front();
    }
    recent.push_back(key);
    false
}

fn entry_key(entry: &Value, kind: &str) -> String {
    if let Some(id) = label(&entry["id"]).filter(|id| id.len() <= 256) {
        let ts = timestamp(&entry["timestamp"])
            .or_else(|| timestamp(&entry["message"]["timestamp"]))
            .unwrap_or_default();
        format!("{kind}:{ts}:{id}")
    } else {
        // serde_json's object representation has deterministic key ordering in this workspace.
        format!(
            "{kind}:legacy:{:016x}",
            fnv1a64(entry.to_string().as_bytes())
        )
    }
}

fn reference_path(source: &Path, reference: &str) -> Option<PathBuf> {
    let path = Path::new(reference);
    Some(if path.is_absolute() {
        path.to_owned()
    } else {
        source.parent()?.join(path)
    })
}

fn session_links(details: &Value) -> Vec<&str> {
    let mut links = Vec::new();
    let mut pending = vec![details];
    while let Some(value) = pending.pop() {
        match value {
            Value::Object(fields) => {
                links.extend(fields.get("sessionFile").and_then(Value::as_str));
                pending.extend(fields.values());
            }
            Value::Array(items) => pending.extend(items),
            _ => {}
        }
    }
    links
}

fn timestamp(value: &Value) -> Option<i64> {
    let value = if let Some(ts) = value.as_i64() {
        if (-100_000_000_000..=100_000_000_000).contains(&ts) {
            ts * 1000
        } else {
            ts
        }
    } else {
        chrono::DateTime::parse_from_rfc3339(value.as_str()?)
            .ok()?
            .timestamp_millis()
    };
    (-62_167_219_200_000..=253_402_300_799_999)
        .contains(&value)
        .then_some(value)
}

#[derive(Default)]
struct Timing {
    latency_ms: Option<i64>,
    ttft_ms: Option<i64>,
    estimated: bool,
}

fn timing(entry: &Value, message: &Value) -> Timing {
    let measured = |name| {
        message[name]
            .as_f64()
            .map(|value| value.round() as i64)
            .filter(|value| (1..=3_600_000).contains(value))
    };
    let duration = measured("duration");
    let latency_ms = duration.or_else(|| {
        estimated_latency(
            timestamp(&message["timestamp"])?,
            timestamp(&entry["timestamp"])?,
        )
    });
    Timing {
        latency_ms,
        ttft_ms: measured("ttft").filter(|ttft| latency_ms.is_none_or(|latency| *ttft <= latency)),
        estimated: duration.is_none() && latency_ms.is_some(),
    }
}

pub(crate) fn label(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

pub(crate) fn git_branch(value: &Value) -> Option<&str> {
    label(&value["gitBranch"]).or_else(|| label(&value["git"]["branch"]))
}

pub(crate) fn array(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

pub(crate) fn text_title(content: &Value) -> Option<String> {
    content.as_str().and_then(prompt_title).or_else(|| {
        array(content)
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .find_map(prompt_title)
    })
}

pub(crate) fn tool_calls(content: &Value, kind: &str) -> (u32, Vec<String>) {
    let mut count = 0u32;
    let mut names = BTreeSet::new();
    for block in array(content).filter(|block| block["type"] == kind) {
        count = count.saturating_add(1);
        names.extend(label(&block["name"]));
    }
    (count, names.into_iter().map(str::to_owned).collect())
}
