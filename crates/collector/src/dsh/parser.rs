// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{CaptureBatch, Harness, SessionMeta, TokenCounts, TurnOutcome, UsageEvent};

use crate::pi::parser::{array, git_branch, label, text_title, tool_calls};
use crate::{
    capture,
    common::{estimated_latency, fnv1a64, normalize_project_path},
};

#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct State {
    id: Option<String>,
    cwd: Option<String>,
    branch: Option<String>,
    subagent: bool,
    title: Option<String>,
    started_ms: Option<i64>,
    first_event_ms: Option<i64>,
    last_active_ms: Option<i64>,
    step_starts: BTreeMap<u64, BTreeMap<u64, i64>>,
    #[serde(default)]
    capture: capture::Timeline,
}

impl State {
    pub(super) fn line(
        &mut self,
        line: &[u8],
        fallback: Option<&str>,
        batch: &mut CaptureBatch,
    ) -> Option<UsageEvent> {
        let line = line.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(line);
        let record: Value = serde_json::from_slice(line).ok()?;
        if record["surfaceOp"]["op"] == "replace" {
            return None;
        }
        let kind = record["type"].as_str()?;
        if matches!(kind, "session" | "header") {
            self.id = label(&record["id"]).map(str::to_owned);
            self.cwd = record["cwd"].as_str().and_then(normalize_project_path);
            self.branch = git_branch(&record).map(str::to_owned);
            self.subagent = record["delegationDepth"].as_u64().unwrap_or(0) > 0;
            self.started_ms = record["createdAt"].as_i64();
            return None;
        }
        let ts_ms = record["time"].as_i64()?;
        self.first_event_ms.get_or_insert(ts_ms);
        self.last_active_ms = self.last_active_ms.max(Some(ts_ms));
        let data = &record["data"];
        let turn = data["turn"].as_u64().unwrap_or(u64::MAX);
        let step = data["step"].as_u64().unwrap_or(u64::MAX);
        match kind {
            "step/start" => {
                self.step_starts
                    .entry(turn)
                    .or_default()
                    .insert(step, ts_ms);
            }
            "user/message" => {
                if data["source"]["kind"]
                    .as_str()
                    .is_none_or(|kind| kind == "user")
                {
                    if self.title.is_none() {
                        self.title = text_title(&data["content"]);
                    }
                    if let Some(chars) =
                        capture::text_chars(&data["content"], "text").filter(|_| !self.subagent)
                    {
                        self.capture.start(&ts_ms.to_string(), ts_ms, batch);
                        self.capture.prompt(chars, ts_ms);
                    }
                }
            }
            "assistant/message" => {
                let start = self
                    .step_starts
                    .get_mut(&turn)
                    .and_then(|steps| steps.remove(&step));
                if self.step_starts.get(&turn).is_some_and(BTreeMap::is_empty) {
                    self.step_starts.remove(&turn);
                }
                let event = self.request(&record, ts_ms, start, fallback);
                self.capture_response(&data["message"], ts_ms, event.as_ref(), batch);
                return event;
            }
            _ => {}
        }
        None
    }

    fn capture_response(
        &mut self,
        message: &Value,
        ts: i64,
        event: Option<&UsageEvent>,
        batch: &mut CaptureBatch,
    ) {
        self.capture
            .record_model(ts, event.and_then(|event| event.latency_ms));
        let fallback = ts.to_string();
        let response_id = label(&message["id"]).unwrap_or(&fallback);
        for (index, block) in array(&message["content"])
            .enumerate()
            .filter(|(_, block)| block["type"] == "tool-call")
        {
            if let Some(name) = label(&block["name"]) {
                let fallback = format!("{response_id}:{index}");
                let id = label(&block["id"]).unwrap_or(&fallback);
                let args = block.get("arguments").unwrap_or(&block["input"]);
                self.capture
                    .snapshot_tool(capture::tool_from_arguments(id, name, ts, args), batch);
            }
        }
        let outcome = match message["stopReason"].as_str() {
            Some("aborted") => TurnOutcome::Interrupted,
            Some("error") => TurnOutcome::Error,
            _ if event.is_some_and(|event| event.is_error) => TurnOutcome::Error,
            _ => TurnOutcome::Completed,
        };
        self.capture.preview(ts, outcome, batch);
    }

    fn request(
        &self,
        record: &Value,
        ts_ms: i64,
        start: Option<i64>,
        fallback: Option<&str>,
    ) -> Option<UsageEvent> {
        let data = &record["data"];
        let message = &data["message"];
        let usage = &data["usage"];
        let count = |key| usage[key].as_u64().unwrap_or_default();
        let output = count("outputTokens");
        let tokens = TokenCounts {
            input: count("inputTokens"),
            output,
            cache_read: count("cacheReadTokens"),
            cache_write: count("cacheWriteTokens"),
            reasoning: count("reasoningTokens").min(output),
            ..TokenCounts::default()
        };
        let is_error = data["isError"] == true
            || message["isError"] == true
            || [data, message]
                .iter()
                .any(|value| matches!(value["stopReason"].as_str(), Some("error" | "aborted")));
        if tokens == TokenCounts::default() && !is_error {
            return None;
        }
        let id = label(&message["id"]).map_or_else(
            || format!("dsh:legacy:{:016x}", fnv1a64(record.to_string().as_bytes())),
            |id| format!("dsh:{id}"),
        );
        let latency_ms = start.and_then(|start| estimated_latency(start, ts_ms));
        let ttft_ms = start.zip(latency_ms).and_then(|(start, latency)| {
            let first_output = array(&data["stream"])
                .flat_map(|chunk| [&chunk["time"], &chunk["time0"]])
                .filter_map(Value::as_i64)
                .min()?;
            let delay = first_output.checked_sub(start)?;
            (1..=latency).contains(&delay).then_some(delay)
        });
        let (tool_calls, tool_names) = tool_calls(&message["content"], "tool-call");
        Some(UsageEvent {
            id,
            harness: Harness::Dsh,
            session_id: self.id.as_deref().or(fallback)?.to_owned(),
            cwd: self.cwd.clone(),
            project_id: None,
            git_branch: git_branch(data)
                .map(str::to_owned)
                .or_else(|| self.branch.clone()),
            model: label(&message["source"]["model"])
                .unwrap_or("unknown")
                .to_owned(),
            ts_ms,
            tokens,
            cost_usd: None,
            latency_ms,
            ttft_ms,
            timing_estimated: latency_ms.is_some(),
            tool_calls,
            tool_names,
            is_error,
            capture: tokencup_model::RequestCapture {
                observed: true,
                error_kind: is_error.then(|| {
                    crate::capture::error_value(
                        message.get("error").unwrap_or(&message["errorMessage"]),
                    )
                }),
                effort: crate::capture::effort(&message["reasoningEffort"])
                    .or_else(|| crate::capture::effort(&message["thinkingLevel"])),
            },
            is_subagent: self.subagent,
        })
    }

    pub(super) fn session(&self, path: &Path, fallback: Option<&str>) -> Option<SessionMeta> {
        let started_ms = self.started_ms.or(self.first_event_ms)?;
        Some(SessionMeta {
            harness: Harness::Dsh,
            session_id: self.id.as_deref().or(fallback)?.to_owned(),
            cwd: self.cwd.clone(),
            project_id: None,
            git_branch: self.branch.clone(),
            title: self.title.clone(),
            started_ms,
            last_active_ms: self.last_active_ms.unwrap_or(started_ms).max(started_ms),
            source_path: Some(path.to_string_lossy().into_owned()),
        })
    }
}
