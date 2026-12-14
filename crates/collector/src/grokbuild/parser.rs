// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{CaptureBatch, Harness, SessionMeta, TokenCounts, UsageEvent};

use crate::codebuddy::shared::{
    count, inclusive_tokens, millis, text, timing, tool_names, Session, Stamp,
};
use crate::common::normalize_project_path;
use crate::{capture, claude::prompt_title};

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Summary {
    id: Option<String>,
    cwd: Option<String>,
    branch: Option<String>,
    title: Option<String>,
    started: Option<i64>,
    last_active: Option<i64>,
}

impl Summary {
    pub(super) fn parse(content: Vec<u8>) -> Option<Self> {
        let summary = serde_json::from_slice::<Value>(&content).ok()?;
        let info = &summary["info"];
        Some(Self {
            id: text(&info["id"]).map(str::to_owned),
            cwd: text(&info["cwd"]).and_then(normalize_project_path),
            branch: text(&info["git_branch"])
                .or_else(|| text(&info["git"]["branch"]))
                .map(str::to_owned),
            title: text(&summary["generated_title"])
                .and_then(prompt_title)
                .or_else(|| text(&summary["session_summary"]).and_then(prompt_title)),
            started: timestamp(&summary["created_at"]),
            last_active: timestamp(&summary["last_active_at"])
                .or_else(|| timestamp(&summary["updated_at"])),
        })
    }
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct State {
    pub summary_stamp: Option<Stamp>,
    pub summary: Option<Summary>,
    session: Session,
    unkeyed_turns: BTreeMap<i64, u64>,
    tools: BTreeMap<String, BTreeMap<String, Option<String>>>,
    #[serde(default)]
    capture: capture::Timeline,
}

impl State {
    pub(super) fn summary_context_changed(&self, next: Option<&Summary>) -> bool {
        let previous = self.summary.as_ref();
        previous.and_then(|summary| summary.cwd.as_ref())
            != next.and_then(|summary| summary.cwd.as_ref())
            || previous.and_then(|summary| summary.branch.as_ref())
                != next.and_then(|summary| summary.branch.as_ref())
            || previous.and_then(|summary| summary.id.as_ref())
                != next.and_then(|summary| summary.id.as_ref())
    }

    pub(super) fn reset_updates(&mut self) {
        self.session = Session::default();
        self.unkeyed_turns.clear();
        self.tools.clear();
        self.capture = capture::Timeline::default();
    }

    pub(super) fn parse(
        &mut self,
        session_key: &str,
        lines: Vec<String>,
        batch: &mut CaptureBatch,
    ) -> Vec<UsageEvent> {
        let mut events = Vec::new();
        for raw in lines {
            let Ok(record) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if record["method"] != "_x.ai/session/update" && record["method"] != "session/update" {
                continue;
            }
            let update = &record["params"]["update"];
            let kind = update["sessionUpdate"].as_str();
            let prompt = text(&update["prompt_id"]).or_else(|| text(&update["promptId"]));
            let ts = timestamp(&record["timestamp"]);
            if kind == Some("tool_call") {
                if let Some(id) = text(&update["toolCallId"]) {
                    let name = text(&update["toolName"]).or_else(|| text(&update["name"]));
                    if let Some(ts) = ts {
                        let args = update.get("rawInput").unwrap_or(&update["arguments"]);
                        let tool =
                            capture::tool_from_arguments(id, name.unwrap_or("unknown"), ts, args);
                        self.capture.begin_tool(tool, batch);
                    }
                    self.tools
                        .entry(prompt.unwrap_or_default().into())
                        .or_default()
                        .insert(id.into(), name.map(str::to_owned));
                }
                continue;
            }
            let Some(ts) = ts else {
                continue;
            };
            if kind == Some("tool_call_update") {
                let success = match update["status"].as_str() {
                    Some("completed") => Some(true),
                    Some("failed" | "cancelled" | "canceled") => Some(false),
                    _ => None,
                };
                if let Some(id) = text(&update["toolCallId"]).filter(|_| success.is_some()) {
                    self.capture.end_tool(id, ts, success, None, batch);
                }
                continue;
            }
            if record["method"] != "_x.ai/session/update"
                || kind.is_some_and(|kind| kind != "turn_completed")
            {
                continue;
            }
            let usage = &update["usage"];
            if !usage.is_object() {
                continue;
            }
            self.session.observe(ts);
            let turn = if let Some(prompt) = prompt {
                prompt.to_owned()
            } else {
                let offset = self.unkeyed_turns.entry(ts).or_default();
                let key = format!("timestamp:{ts}:{offset}");
                *offset = offset.saturating_add(1);
                key
            };
            let unscoped = self.tools.remove("");
            let tools = prompt.and_then(|id| self.tools.remove(id)).or(unscoped);
            let mut models: Vec<(&str, &Value)> = usage["modelUsage"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(model, counts)| (model.as_str(), counts))
                .collect();
            if models.is_empty() {
                models.push(("unknown", usage));
            }
            let single_model = models.len() == 1;
            let context = self.context(session_key);
            for (model, counts) in models {
                let tokens = inclusive_tokens(
                    count(counts, "/inputTokens"),
                    count(counts, "/outputTokens"),
                    count(counts, "/cachedReadTokens"),
                    count(counts, "/cachedWriteTokens"),
                    count(counts, "/reasoningTokens"),
                );
                if tokens == TokenCounts::default() {
                    continue;
                }
                let id = format!("grokbuild:{session_key}:{turn}:{model}");
                let mut event = context.event(
                    Harness::Grokbuild,
                    context.id.as_deref().unwrap_or(session_key),
                    id,
                    model,
                    ts,
                    tokens,
                );
                if count(counts, "/modelCalls") <= 1 {
                    event.latency_ms = timing(&counts["apiDurationMs"]);
                    event.ttft_ms = timing(&counts["firstTokenMs"]);
                }
                if let Some(tools) = tools.as_ref().filter(|_| single_model) {
                    event.tool_calls = u32::try_from(tools.len()).unwrap_or(u32::MAX);
                    event.tool_names = tool_names(tools.values().filter_map(Option::as_deref));
                }
                event.is_error = matches!(
                    update["stop_reason"].as_str(),
                    Some("error" | "aborted" | "cancelled" | "canceled")
                );
                event.capture.error_kind = event.is_error.then(|| {
                    crate::capture::error_value(
                        update.get("error").unwrap_or(&update["stop_reason"]),
                    )
                });
                event.capture.effort = crate::capture::effort(&update["reasoning_effort"]);
                event.is_subagent = update["is_subagent"] == true;
                events.push(event);
            }
        }
        events
    }

    fn context(&self, fallback: &str) -> Session {
        let Some(summary) = &self.summary else {
            return Session {
                id: Some(fallback.into()),
                started_ms: self.session.started_ms,
                last_active_ms: self.session.last_active_ms,
                ..Session::default()
            };
        };
        let started_ms = match (summary.started, self.session.started_ms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        Session {
            id: summary.id.clone().or_else(|| Some(fallback.into())),
            cwd: summary.cwd.clone(),
            branch: summary.branch.clone(),
            title: summary.title.clone(),
            started_ms,
            last_active_ms: self
                .session
                .last_active_ms
                .max(summary.last_active)
                .max(started_ms),
        }
    }

    pub(super) fn session(&self, fallback: &str, path: &Path) -> Option<SessionMeta> {
        let context = self.context(fallback);
        context.meta(
            Harness::Grokbuild,
            context.id.as_deref().unwrap_or(fallback),
            path,
        )
    }
}

fn timestamp(value: &Value) -> Option<i64> {
    if let Some(raw) = value
        .as_i64()
        .filter(|raw| raw.unsigned_abs() < 100_000_000_000)
    {
        return raw
            .checked_mul(1000)
            .filter(|ms| chrono::DateTime::from_timestamp_millis(*ms).is_some());
    }
    millis(value)
}
