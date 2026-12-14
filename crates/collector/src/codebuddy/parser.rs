// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    CaptureBatch, Harness, ModelResult, SyncStats, TokenCounts, TurnOutcome, UsageEvent, UsageSink,
};

use crate::common::{cursor_key, estimated_latency};
use crate::{capture, claude::prompt_title};

use super::shared::{
    decode, encode, millis, model_id, parent_session, read_log, sdk_tokens, text, timing,
    tool_names, transcript_files, user_prompt, user_title, write_batch, Session,
};

pub(crate) struct Request<'a> {
    pub key: String,
    pub model: &'a str,
    pub tokens: TokenCounts,
}

pub(super) fn request<'a>(
    record: &'a Value,
    native_session: &str,
    _session: &str,
) -> Option<Request<'a>> {
    if !assistant_message(record) && record["type"] != "function_call" {
        return None;
    }
    let data = &record["providerData"];
    let key = step_key(record).map_or_else(
        || text(&record["id"]).map(|id| format!("record:{id}")),
        Some,
    )?;
    Some(Request {
        key: format!("{native_session}:{key}"),
        model: model_id(&data["requestModelId"])
            .or_else(|| model_id(&data["model"]))
            .unwrap_or("unknown"),
        tokens: sdk_tokens(data)?,
    })
}

type ReadRequest = for<'a> fn(&'a Value, &str, &str) -> Option<Request<'a>>;

pub(crate) fn assistant_message(record: &Value) -> bool {
    record["type"] == "message" && record["role"] == "assistant"
}

fn step_key(record: &Value) -> Option<String> {
    let data = &record["providerData"];
    Some(format!(
        "{}:{}",
        text(&data["messageId"])?,
        data["stepSeq"].as_i64()?
    ))
}

#[derive(Default, Deserialize, Serialize)]
struct State {
    session: Session,
    #[serde(default)]
    capture: capture::Timeline,
    explicit_title: bool,
    user_title: bool,
    step: Option<String>,
    tools: BTreeMap<String, Option<String>>,
    last_event: Option<UsageEvent>,
    request_start_ms: Option<i64>,
    tool_result_ms: Option<i64>,
}

impl State {
    fn start_step(&mut self, step: Option<String>) {
        self.step = step;
        self.tools.clear();
        self.last_event = None;
    }

    fn observe_title(&mut self, record: &Value, harness: Harness) {
        if record["type"] == "ai-title" {
            if let Some(title) = text(&record["aiTitle"]).and_then(prompt_title) {
                self.session.title = Some(title);
                self.explicit_title = true;
            }
        } else if !self.explicit_title && !self.user_title && is_user(record) {
            if let Some(title) = user_title(&record["content"]) {
                self.session.title = Some(title);
                self.user_title = true;
            }
        } else if harness == Harness::Codebuddy
            && self.session.title.is_none()
            && assistant_message(record)
        {
            self.session.title = user_title(&record["content"]);
        }
    }

    fn parse(
        &mut self,
        lines: Vec<String>,
        harness: Harness,
        fallback: &str,
        parent: Option<&str>,
        parent_state: Option<&State>,
        (request, batch): (ReadRequest, &mut CaptureBatch),
    ) -> Vec<UsageEvent> {
        let mut changed = BTreeMap::new();
        for raw in lines {
            let Ok(record) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if self.session.id.is_none() {
                self.session.id = text(&record["sessionId"]).map(str::to_owned);
            }
            self.session.context(&record);
            let ts = millis(&record["timestamp"]);
            if let Some(ts) = ts {
                self.session.observe(ts);
            }
            self.observe_title(&record, harness);
            if let Some(ts) = ts.filter(|_| parent.is_none() || !is_user(&record)) {
                self.capture_record(&record, ts, batch);
            }
            if is_user(&record) {
                self.start_step(None);
                self.request_start_ms = ts;
                self.tool_result_ms = None;
                continue;
            }
            if matches!(
                record["type"].as_str(),
                Some("function_call_output" | "tool_result")
            ) {
                self.tool_result_ms = ts;
            }
            let native = self.session.id.as_deref().unwrap_or(fallback);
            let session_id = parent_state
                .and_then(|state| state.session.id.as_deref())
                .or(parent)
                .unwrap_or(native);
            let candidate = request(&record, native, session_id)
                .filter(|request| request.tokens != TokenCounts::default())
                .map(|request| (format!("{}:{}", harness.as_str(), request.key), request));
            let explicit_step = step_key(&record);
            let call = record["type"] == "function_call";
            let is_response = call || assistant_message(&record) || candidate.is_some();
            if is_response {
                let same_event = candidate
                    .as_ref()
                    .zip(self.last_event.as_ref())
                    .is_some_and(|((id, _), event)| id == &event.id);
                let same_step = explicit_step.is_some() && explicit_step == self.step;
                if !same_event && !same_step {
                    self.request_start_ms = self
                        .tool_result_ms
                        .take()
                        .or_else(|| self.last_event.as_ref().map(|event| event.ts_ms))
                        .or(self.request_start_ms);
                }
                if !same_event
                    && !same_step
                    && (self.last_event.is_some()
                        || (explicit_step.is_some() && self.step.is_some()))
                {
                    self.start_step(explicit_step.clone());
                }
                if explicit_step.is_some() {
                    self.step = explicit_step;
                }
            }
            if call {
                let id = text(&record["callId"])
                    .or_else(|| text(&record["id"]))
                    .map_or_else(|| format!("anonymous:{}", self.tools.len()), str::to_owned);
                self.tools
                    .insert(id, text(&record["name"]).map(str::to_owned));
            }
            let is_error = response_error(&record);
            if let Some(((id, request), ts)) = candidate.zip(ts) {
                let new_model_call = self.last_event.as_ref().is_none_or(|event| event.id != id);
                let session_id = parent_state
                    .and_then(|state| state.session.id.as_deref())
                    .or(parent)
                    .or(self.session.id.as_deref())
                    .unwrap_or(fallback);
                let mut event =
                    self.session
                        .event(harness, session_id, id, request.model, ts, request.tokens);
                event.is_subagent = parent.is_some() || record["isSubagent"] == true;
                if let Some(parent) = parent_state {
                    event.cwd = event.cwd.or_else(|| parent.session.cwd.clone());
                    event.git_branch = event.git_branch.or_else(|| parent.session.branch.clone());
                }
                event.latency_ms = timing(&record["latencyMs"])
                    .or_else(|| timing(&record["providerData"]["latencyMs"]));
                if event.latency_ms.is_none() {
                    event.latency_ms = self
                        .request_start_ms
                        .and_then(|start| estimated_latency(start, ts));
                    event.timing_estimated = event.latency_ms.is_some();
                }
                event.ttft_ms =
                    timing(&record["ttftMs"]).or_else(|| timing(&record["providerData"]["ttftMs"]));
                event.is_error = is_error
                    || self
                        .last_event
                        .as_ref()
                        .is_some_and(|prior| prior.id == event.id && prior.is_error);
                if new_model_call {
                    self.capture.record_model(ts, event.latency_ms);
                }
                if assistant_message(&record) && record["status"] != "streaming" {
                    let outcome = if event.is_error {
                        TurnOutcome::Error
                    } else {
                        TurnOutcome::Completed
                    };
                    self.capture.preview(ts, outcome, batch);
                }
                self.last_event = Some(event);
            } else if !call && !is_error {
                continue;
            }
            if let Some(event) = self.last_event.as_mut() {
                event.is_error |= is_error;
                event.tool_calls = u32::try_from(self.tools.len()).unwrap_or(u32::MAX);
                event.tool_names = tool_names(self.tools.values().filter_map(Option::as_deref));
                changed.insert(event.id.clone(), event.clone());
            }
        }
        changed.into_values().collect()
    }

    fn capture_record(&mut self, record: &Value, ts: i64, batch: &mut CaptureBatch) {
        let id = text(&record["callId"]).or_else(|| text(&record["id"]));
        match record["type"].as_str() {
            Some("message") if is_user(record) => {
                if let Some(prompt) =
                    user_prompt(&record["content"]).filter(|text| prompt_title(text).is_some())
                {
                    self.capture.start(id.unwrap_or(&ts.to_string()), ts, batch);
                    self.capture.prompt(prompt.chars().count() as u64, ts);
                }
            }
            Some("function_call") => {
                if let (Some(name), Some(id)) = (text(&record["name"]), id) {
                    self.capture.begin_tool(
                        capture::tool_from_arguments(id, name, ts, &record["arguments"]),
                        batch,
                    );
                }
            }
            Some("function_call_output" | "tool_result") => {
                if let Some(id) = id {
                    let success = record["isError"]
                        .as_bool()
                        .map(|error| !error)
                        .or_else(|| capture::exit_success(&record["output"]));
                    self.capture.end_tool(id, ts, success, None, batch);
                }
                self.capture.input(ts);
            }
            Some("turn_aborted") => self
                .capture
                .finish(ts, Some(TurnOutcome::Interrupted), batch),
            Some("compaction" | "context.compacted" | "compact_boundary") => capture::fact(
                batch,
                id.map_or_else(|| ts.to_string(), str::to_owned),
                ts,
                tokencup_model::SessionFactKind::Compaction,
                None,
                None,
            ),
            _ => {}
        }
    }
}

fn is_user(record: &Value) -> bool {
    record["type"] == "message"
        && record["role"] == "user"
        && record["providerData"]["isMeta"] != true
}

fn response_error(record: &Value) -> bool {
    matches!(
        record["type"].as_str(),
        Some("error" | "api_error" | "turn_aborted")
    ) || (assistant_message(record) || record["type"] == "function_call")
        && (record["isError"] == true
            || matches!(
                record["status"].as_str(),
                Some("error" | "failed" | "aborted" | "cancelled" | "canceled")
            ))
}

pub(crate) fn sync_transcripts(
    harness: Harness,
    projects: &Path,
    request: ReadRequest,
    sink: &mut dyn UsageSink,
) -> SyncStats {
    let mut stats = SyncStats::default();
    for path in transcript_files(projects, &mut stats) {
        stats.files_scanned += 1;
        if let Err(error) = sync_file(harness, &path, request, sink, &mut stats) {
            stats.errors.push(format!("{}: {error}", path.display()));
        }
    }
    stats
}

fn sync_file(
    harness: Harness,
    path: &Path,
    request: ReadRequest,
    sink: &mut dyn UsageSink,
    stats: &mut SyncStats,
) -> ModelResult<()> {
    let mut read = read_log(harness, path, sink)?;
    if read.unchanged {
        return Ok(());
    }
    stats.files_changed += 1;
    let mut state: State = decode(&read.cursor)?;
    let fallback = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("unknown");
    let parent = parent_session(path);
    let main_path = parent
        .zip(path.ancestors().nth(3))
        .map(|(parent, project)| project.join(format!("{parent}.jsonl")));
    let parent_state: Option<State> = main_path
        .as_ref()
        .map(|main| sink.get_cursor(&cursor_key(harness, main)))
        .transpose()?
        .flatten()
        .as_ref()
        .map(decode)
        .transpose()?;
    let mut capture = CaptureBatch {
        reset: read.reset,
        ..CaptureBatch::default()
    };
    let events = state.parse(
        read.lines,
        harness,
        fallback,
        parent,
        parent_state.as_ref(),
        (request, &mut capture),
    );
    let id = parent_state
        .as_ref()
        .and_then(|state| state.session.id.as_deref())
        .or(parent)
        .or(state.session.id.as_deref())
        .unwrap_or(fallback);
    let session = parent_state
        .as_ref()
        .zip(main_path.as_deref())
        .and_then(|(main, path)| {
            let mut meta = main.session.meta(harness, id, path)?;
            if let Some(last) = state.session.last_active_ms {
                meta.last_active_ms = meta.last_active_ms.max(last);
            }
            Some(meta)
        })
        .or_else(|| state.session.meta(harness, id, path));
    encode(&mut read.cursor, &state)?;
    write_batch(sink, stats, session, events)?;
    let cursor = crate::common::line_cursor(read.cursor, read.checkpoint);
    if !capture.is_empty() {
        sink.commit_capture(
            cursor,
            harness,
            id,
            parent.map_or("", |_| fallback),
            capture,
        )
    } else {
        sink.set_cursor(cursor)
    }
}
