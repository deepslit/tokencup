// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};
use tokencup_model::{
    CaptureBatch, CapturedTool, ErrorKind, Harness, ServiceTier, SessionFactKind, SessionMeta,
    TokenCounts, TurnOutcome, UsageEvent,
};

use crate::capture;

use crate::common::{estimated_latency, normalize_project_path};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    timestamp: Option<&'a str>,
    session_id: Option<String>,
    agent_id: Option<&'a str>,
    cwd: Option<String>,
    git_branch: Option<String>,
    uuid: Option<&'a str>,
    parent_uuid: Option<&'a str>,
    id: Option<&'a str>,
    request_ref: Option<&'a str>,
    api_block_index: Option<u32>,
    thinking_duration_ms: Option<i64>,
    #[serde(default)]
    is_api_error_message: bool,
    #[serde(default)]
    is_meta: bool,
    #[serde(default)]
    is_sidechain: bool,
    message: Option<&'a RawValue>,
    subtype: Option<&'a str>,
    prompt_id: Option<&'a str>,
    requested_model: Option<&'a str>,
    effort: Option<&'a RawValue>,
    per_turn_effort: Option<&'a RawValue>,
    thinking: Option<&'a RawValue>,
    compact_metadata: Option<&'a RawValue>,
    error: Option<&'a RawValue>,
    tool_use_result: Option<&'a RawValue>,
    #[serde(default)]
    is_compact_summary: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NameLine {
    #[serde(rename = "type")]
    kind: String,
    session_id: Option<String>,
    custom_title: Option<String>,
    ai_title: Option<String>,
    summary: Option<String>,
    agent_name: Option<String>,
    #[serde(default)]
    is_sidechain: bool,
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Names {
    user: Option<String>,
    generated: Option<String>,
    agent: Option<String>,
}

impl Names {
    fn observe(&mut self, raw: &[u8], session_id: Option<&str>, newest_first: bool) {
        let Ok(line) = serde_json::from_slice::<NameLine>(raw) else {
            return;
        };
        if line.is_sidechain
            || line
                .session_id
                .as_deref()
                .is_some_and(|id| Some(id) != session_id)
        {
            return;
        }
        let (slot, text) = match line.kind.as_str() {
            "custom-title" => (&mut self.user, line.custom_title),
            "ai-title" => (&mut self.generated, line.ai_title),
            "summary" => (&mut self.generated, line.summary),
            "agent-name" => (&mut self.agent, line.agent_name),
            _ => return,
        };
        if newest_first && slot.is_some() {
            return;
        }
        if let Some(title) = text.as_deref().and_then(super::prompt_title) {
            *slot = Some(title);
        }
    }

    pub(super) fn backfill(
        path: &Path,
        mut through: u64,
        session_id: Option<&str>,
    ) -> io::Result<Self> {
        let mut names = Self::default();
        // Old cursors have already consumed these records. Walk backward to
        // stop as soon as the winning user rename is found.
        let mut file = crate::common::open_transcript(|| File::open(path))?;
        let mut chunk = vec![0; 64 * 1024];
        let deadline = std::time::Instant::now() + crate::common::FILE_BUDGET;
        let mut suffix = Vec::new();
        let mut oversized = false;
        while through != 0 {
            crate::common::check(deadline)?;
            let len = through.min(chunk.len() as u64) as usize;
            through -= len as u64;
            file.seek(SeekFrom::Start(through))?;
            crate::common::read_transcript_bytes(&mut file, &mut chunk[..len])?;
            let mut parts = chunk[..len].rsplit(|&byte| byte == b'\n').peekable();
            while let Some(part) = parts.next() {
                let incomplete = through != 0 && parts.peek().is_none();
                if oversized || (suffix.len() + part.len()) as u64 > crate::common::BATCH_BYTES {
                    suffix.clear();
                    oversized = incomplete;
                    continue;
                }
                if incomplete || !suffix.is_empty() {
                    suffix.extend(part.iter().rev());
                    if incomplete {
                        continue;
                    }
                    suffix.reverse();
                    names.observe_backfill(&suffix, session_id);
                    suffix.clear();
                } else {
                    names.observe_backfill(part, session_id);
                }
                if names.user.is_some() {
                    return Ok(names);
                }
            }
        }
        Ok(names)
    }

    fn observe_backfill(&mut self, raw: &[u8], session_id: Option<&str>) {
        let text = String::from_utf8_lossy(raw);
        if ["custom-title", "ai-title", "summary", "agent-name"]
            .iter()
            .any(|kind| text.contains(kind))
        {
            self.observe(
                text.trim_start_matches('\u{feff}').as_bytes(),
                session_id,
                true,
            );
        }
    }
}

#[derive(Deserialize)]
struct Message<'a> {
    id: Option<&'a str>,
    model: Option<String>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    stop_reason: Option<&'a str>,
    usage: Option<Usage>,
    error: Option<&'a RawValue>,
    effort: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    id: Option<&'a str>,
    name: Option<String>,
    text: Option<&'a RawValue>,
    input: Option<&'a RawValue>,
    tool_use_id: Option<&'a str>,
    is_error: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ToolResult<'a> {
    #[serde(alias = "file_path")]
    file_path: Option<&'a str>,
    structured_patch: Option<&'a RawValue>,
    interrupted: bool,
    success: Option<bool>,
    #[serde(alias = "exit_code")]
    exit_code: Option<i64>,
    #[serde(alias = "returncode")]
    return_code: Option<i64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Usage {
    speed: Option<Value>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_input_tokens: u64,
    cache_creation_input_tokens: u64,
    cache_creation: Option<CacheCreation>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CacheCreation {
    ephemeral_5m_input_tokens: u64,
    ephemeral_1h_input_tokens: u64,
}

impl From<Usage> for TokenCounts {
    fn from(usage: Usage) -> Self {
        let split = usage.cache_creation.unwrap_or_default();
        Self {
            input: usage.input_tokens,
            output: usage.output_tokens,
            cache_read: usage.cache_read_input_tokens,
            cache_write: split.ephemeral_5m_input_tokens.max(
                usage
                    .cache_creation_input_tokens
                    .saturating_sub(split.ephemeral_1h_input_tokens),
            ),
            cache_write_1h: split.ephemeral_1h_input_tokens,
            ..Self::default()
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Anchor {
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ts_ms: Option<i64>,
    // Legacy cursors grouped users and assistants together.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    is_input: bool,
}

#[derive(Default, Deserialize, Serialize)]
struct Timing {
    start_ms: Option<i64>,
    first_output_ms: Option<i64>,
}

impl Timing {
    fn estimate(&self, end_ms: i64) -> (Option<i64>, Option<i64>) {
        let latency = self
            .start_ms
            .and_then(|start| estimated_latency(start, end_ms));
        let ttft = self
            .first_output_ms
            .zip(self.start_ms)
            .and_then(|(first, start)| first.checked_sub(start))
            .zip(latency)
            .and_then(|(first, elapsed)| (first > 0 && first <= elapsed).then_some(first));
        (latency, ttft)
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Response {
    // The event in the cursor retains its raw model. Qualify once on emission,
    // including when usage.speed is present on a different stream fragment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    speed: Option<ServiceTier>,
    timing: Option<Timing>,
    finished: bool,
    event: Option<UsageEvent>,
    tools: BTreeMap<String, String>,
    unkeyed_tools: BTreeMap<String, usize>,
}

impl Response {
    fn record_tools(&mut self, blocks: &[Block<'_>]) -> bool {
        let mut changed = false;
        let mut unkeyed = BTreeMap::<_, usize>::new();
        for block in blocks.iter().filter(|block| block.kind == "tool_use") {
            let name = block.name.as_deref().unwrap_or_default();
            if let Some(id) = block.id {
                if !self.tools.contains_key(id) {
                    self.tools.insert(id.to_owned(), name.to_owned());
                    changed = true;
                }
            } else {
                *unkeyed.entry(name).or_default() += 1;
            }
        }
        for (name, count) in unkeyed {
            let prior = self.unkeyed_tools.get(name).copied().unwrap_or(0);
            if count > prior {
                self.unkeyed_tools.insert(name.to_owned(), count);
                changed = true;
            }
        }
        changed
    }

    fn event(&self) -> Option<UsageEvent> {
        let mut event = self.event.clone()?;
        event.model = ServiceTier::qualify(event.model, self.speed);
        event.tool_calls = (self.tools.len() + self.unkeyed_tools.values().sum::<usize>())
            .try_into()
            .unwrap_or(u32::MAX);
        event.tool_names = self
            .tools
            .values()
            .chain(self.unkeyed_tools.keys())
            .filter(|name| !name.is_empty())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if let Some(timing) = &self.timing {
            (event.latency_ms, event.ttft_ms) = timing.estimate(event.ts_ms);
        }
        event.timing_estimated = event.latency_ms.is_some();
        Some(event)
    }
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct State {
    #[serde(default)]
    pub(super) turns: crate::live::Timeline,
    id: Option<String>,
    cwd: Option<String>,
    branch: Option<String>,
    title: Option<String>,
    pub(super) names: Option<Names>,
    started_ms: Option<i64>,
    last_active_ms: Option<i64>,
    // Request fragments can refer back to any previous response. Preserve that
    // state, decoding only the responses touched by the new lines.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    responses: HashMap<String, Box<RawValue>>,
    #[serde(skip)]
    changed_responses: HashMap<String, Response>,
    chain: HashMap<String, Anchor>,
    recent_nodes: VecDeque<String>,
    sent: HashMap<String, i64>,
    recent_requests: VecDeque<String>,
    #[serde(flatten)]
    captured: CaptureState,
    #[serde(default)]
    last_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_id: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct CaptureState {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "capture_id")]
    pub(super) id: Option<String>,
    capture: capture::Timeline,
    effort: Option<String>,
    last_prompt_id: Option<String>,
    last_answer: Option<(String, i64)>,
}

impl State {
    pub(super) fn agent_id(&self) -> Option<&str> {
        self.agent_id.as_deref()
    }

    pub(super) fn take_responses(&mut self) -> HashMap<String, Box<RawValue>> {
        std::mem::take(&mut self.responses)
    }

    pub(super) fn parse(
        &mut self,
        lines: Vec<String>,
        fallback: Option<&str>,
        subagent: bool,
        batch: &mut CaptureBatch,
        response: impl Fn(&str) -> serde_json::Result<Option<Box<RawValue>>>,
    ) -> serde_json::Result<Vec<UsageEvent>> {
        let mut changed = HashSet::new();
        for raw in lines {
            let Ok(line) = serde_json::from_str::<Line<'_>>(&raw) else {
                continue;
            };
            if matches!(
                line.kind,
                "custom-title" | "ai-title" | "summary" | "agent-name"
            ) {
                let id = self.id.as_deref().or(fallback);
                self.names
                    .get_or_insert_with(Names::default)
                    .observe(raw.as_bytes(), id, false);
                continue;
            }
            let ts_ms = line
                .timestamp
                .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                .map(|ts| ts.timestamp_millis());
            self.observe(&line, ts_ms, subagent);
            if line.kind == "user" && !line.is_meta && !line.is_compact_summary {
                if let Some(ts) = ts_ms {
                    self.captured.capture_user(&line, ts, batch);
                }
            }
            if matches!(line.kind, "assistant" | "api_error" | "error")
                || (line.kind == "system" && line.subtype == Some("api_error"))
            {
                self.assistant(
                    &line,
                    ts_ms,
                    fallback,
                    subagent,
                    (&mut changed, batch),
                    &response,
                )?;
            } else if let Some(ts) = ts_ms.filter(|_| !crate::common::usage_only()) {
                self.captured.capture_marker(&line, ts, batch);
            }
            self.record_anchor(&line, ts_ms);
        }
        let events = changed
            .iter()
            .filter_map(|id| self.changed_responses.get(id)?.event())
            .collect();
        for (id, response) in self.changed_responses.drain() {
            self.responses
                .insert(id, serde_json::value::to_raw_value(&response)?);
        }
        Ok(events)
    }

    fn observe(&mut self, line: &Line<'_>, ts_ms: Option<i64>, subagent: bool) {
        if self.id.is_none() {
            self.id = line
                .session_id
                .as_ref()
                .filter(|id| !id.is_empty())
                .cloned();
        }
        if self.agent_id.is_none() {
            self.agent_id = line
                .agent_id
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
        }
        if let Some(cwd) = line.cwd.as_deref().and_then(normalize_project_path) {
            self.cwd = Some(cwd);
        }
        if let Some(branch) = line.git_branch.as_ref().filter(|branch| !branch.is_empty()) {
            self.branch = Some(branch.clone());
        }
        if let Some(ts) = ts_ms {
            self.started_ms = Some(self.started_ms.map_or(ts, |current| current.min(ts)));
            self.last_active_ms = self.last_active_ms.max(Some(ts));
        }
        if line.kind == "user"
            && !line.is_meta
            && (!line.is_sidechain || subagent)
            && self.title.is_none()
        {
            self.title = line
                .message
                .and_then(|raw| serde_json::from_str::<Message<'_>>(raw.get()).ok())
                .and_then(|message| title_from_content(message.content?, "text"));
        }
    }

    fn record_anchor(&mut self, line: &Line<'_>, ts_ms: Option<i64>) {
        if let Some(id) = line.uuid {
            // Only an input timestamp can terminate resolve_chain_start.
            // An orphaned non-input never points to one. Retain a tombstone
            // only if it replaces a previously useful UUID.
            let is_input = line.kind == "user" && !line.is_meta;
            if is_input || line.parent_uuid.is_some() || self.chain.contains_key(id) {
                let anchor = Anchor {
                    parent: if is_input {
                        None
                    } else {
                        line.parent_uuid.map(str::to_owned)
                    },
                    ts_ms: if is_input { ts_ms } else { None },
                    is_input,
                };
                remember(&mut self.chain, &mut self.recent_nodes, id, anchor);
            }
        }
        if line.kind == "api-request" {
            if let (Some(id), Some(ts)) = (line.id, ts_ms) {
                remember(&mut self.sent, &mut self.recent_requests, id, ts);
            }
        }
    }

    fn assistant(
        &mut self,
        line: &Line<'_>,
        ts_ms: Option<i64>,
        fallback: Option<&str>,
        subagent: bool,
        (changed, batch): (&mut HashSet<String>, &mut CaptureBatch),
        load_response: &impl Fn(&str) -> serde_json::Result<Option<Box<RawValue>>>,
    ) -> serde_json::Result<()> {
        let message = line
            .message
            .and_then(|raw| serde_json::from_str::<Message<'_>>(raw.get()).ok());
        let is_error = line.is_api_error_message
            || line.kind != "assistant"
            || message.as_ref().and_then(|m| m.stop_reason) == Some("error");
        let Some(ts_ms) = ts_ms else { return Ok(()) };
        let native_id = message
            .as_ref()
            .and_then(|m| m.id)
            .filter(|id| !id.is_empty());
        let blocks = message
            .as_ref()
            .and_then(|m| m.content)
            .and_then(|content| serde_json::from_str::<Vec<Block<'_>>>(content.get()).ok())
            .unwrap_or_default();
        let error_kind = is_error.then(|| {
            let error = capture::error_value(&raw_value(
                line.error.or(message.as_ref().and_then(|m| m.error)),
            ));
            if error != ErrorKind::Other {
                return error;
            }
            blocks
                .iter()
                .filter_map(|block| block.text)
                .map(|raw| capture::error_value(&raw_value(Some(raw))))
                .find(|kind| *kind != ErrorKind::Other)
                .unwrap_or(ErrorKind::Other)
        });
        let effort = [
            line.per_turn_effort,
            line.effort,
            message.as_ref().and_then(|m| m.effort),
        ]
        .into_iter()
        .flatten()
        .find_map(|raw| capture::effort(&raw_value(Some(raw))))
        .or_else(|| {
            let thinking = raw_value(line.thinking);
            capture::effort(&thinking["budget_tokens"])
                .or_else(|| capture::effort(&thinking["type"]))
        })
        .or_else(|| self.captured.effort.clone());
        let stop = message.as_ref().and_then(|m| m.stop_reason);
        if !crate::common::usage_only() {
            self.captured
                .assistant(message.as_ref(), &blocks, native_id, is_error, ts_ms, batch);
        }
        let message_model = message
            .as_ref()
            .and_then(|m| m.model.as_ref())
            .filter(|model| !matches!(model.as_str(), "" | "<synthetic>"));
        if let Some(model) = message_model {
            self.last_model = Some(model.clone());
        }
        let fallback_id = format!(
            "error:{}:{ts_ms}",
            self.id.as_deref().or(fallback).unwrap_or("")
        );
        let id = match (native_id, is_error) {
            (Some(id), _) => id,
            (None, true) => line.uuid.unwrap_or(&fallback_id),
            _ => return Ok(()),
        };
        let Some(session_id) = self.id.as_deref().or(fallback) else {
            return Ok(());
        };
        let speed = message
            .as_ref()
            .and_then(|m| m.usage.as_ref())
            .and_then(|usage| usage.speed.as_ref())
            .and_then(Value::as_str)
            .and_then(ServiceTier::claude_speed);
        if message_model.is_none() && !is_error && speed.is_none() {
            return Ok(());
        }

        let response = match self.changed_responses.entry(id.to_owned()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let previous = match self.responses.remove(id) {
                    Some(raw) => Some(raw),
                    None => load_response(id)?,
                }
                .map(|raw| serde_json::from_str(raw.get()))
                .transpose()?
                .unwrap_or_default();
                entry.insert(previous)
            }
        };
        if response.speed.is_none() && speed.is_some() {
            response.speed = speed;
            if response.event.is_some() {
                changed.insert(id.to_owned());
            }
        }
        let model = match (message_model, is_error) {
            (Some(model), _) => model.clone(),
            (None, true) => line
                .requested_model
                .map(str::to_owned)
                .or_else(|| self.last_model.clone())
                .unwrap_or_else(|| "unknown".to_owned()),
            _ => match response.event.as_ref() {
                Some(event) => event.model.clone(),
                None => return Ok(()),
            },
        };
        if response.timing.is_none() {
            let start_ms = resolve_chain_start(&self.chain, line.parent_uuid)
                .or_else(|| line.request_ref.and_then(|id| self.sent.get(id).copied()));
            response.timing = Some(Timing {
                start_ms,
                first_output_ms: blocks
                    .first()
                    .filter(|block| {
                        line.api_block_index.unwrap_or(0) == 0 && block.kind == "thinking"
                    })
                    .and(line.thinking_duration_ms)
                    .filter(|duration| *duration > 0)
                    .and_then(|duration| ts_ms.checked_sub(duration)),
            });
        }
        let tools_changed = response.record_tools(&blocks);
        if let Some(event) = response.event.as_mut() {
            if tools_changed
                || (is_error && !event.is_error)
                || (event.capture.effort.is_none() && effort.is_some())
            {
                changed.insert(id.to_owned());
                event.is_error |= is_error;
                event.capture.error_kind = error_kind.or(event.capture.error_kind);
                event.capture.effort = event.capture.effort.take().or_else(|| effort.clone());
            }
        }
        let tokens = TokenCounts::from(message.and_then(|m| m.usage).unwrap_or_default());
        if tokens == TokenCounts::default() && !is_error {
            return Ok(());
        }
        let finished = is_error || stop.is_some_and(|reason| !reason.is_empty());
        let wins = response.event.as_ref().is_none_or(|event| {
            (finished, tokens.output, ts_ms)
                >= (response.finished, event.tokens.output, event.ts_ms)
        });
        if wins {
            response.speed = speed.or(response.speed);
            response.finished = finished;
            response.event = Some(UsageEvent {
                id: format!("claude:{id}"),
                harness: Harness::Claude,
                session_id: session_id.to_owned(),
                project_id: None,
                cwd: self.cwd.clone(),
                git_branch: self.branch.clone(),
                model,
                ts_ms,
                tokens,
                cost_usd: None,
                latency_ms: None,
                ttft_ms: None,
                timing_estimated: false,
                tool_calls: 0,
                tool_names: Vec::new(),
                is_error: is_error || response.event.as_ref().is_some_and(|event| event.is_error),
                capture: tokencup_model::RequestCapture {
                    observed: true,
                    error_kind: error_kind.or_else(|| response.event.as_ref()?.capture.error_kind),
                    effort: effort.or_else(|| response.event.as_ref()?.capture.effort.clone()),
                },
                is_subagent: subagent || line.is_sidechain,
            });
            changed.insert(id.to_owned());
        }
        Ok(())
    }

    pub(super) fn session(
        &self,
        path: &Path,
        fallback: Option<&str>,
        parent_with_main: Option<&str>,
    ) -> Option<SessionMeta> {
        let id = self.session_id(fallback)?;
        let shared = parent_with_main == Some(id);
        Some(SessionMeta {
            harness: Harness::Claude,
            session_id: id.to_owned(),
            project_id: None,
            cwd: self.cwd.clone().filter(|_| !shared),
            git_branch: self.branch.clone().filter(|_| !shared),
            title: (!shared)
                .then(|| self.display_title().map(str::to_owned))
                .flatten(),
            started_ms: self.started_ms?,
            last_active_ms: self.last_active_ms?,
            source_path: (!shared).then(|| path.to_string_lossy().into_owned()),
        })
    }

    pub(super) fn session_id<'a>(&'a self, fallback: Option<&'a str>) -> Option<&'a str> {
        self.id.as_deref().or(fallback)
    }

    pub(super) fn display_title(&self) -> Option<&str> {
        self.names
            .as_ref()
            .and_then(|names| {
                names
                    .user
                    .as_deref()
                    .or(names.generated.as_deref())
                    .or(names.agent.as_deref())
            })
            .or(self.title.as_deref())
    }
}

fn remember<T>(
    entries: &mut HashMap<String, T>,
    recent: &mut VecDeque<String>,
    key: &str,
    value: T,
) {
    // Bound the timestamp lookback saved with each file cursor.
    if entries.insert(key.to_owned(), value).is_none() {
        recent.push_back(key.to_owned());
        if recent.len() > 2048 {
            if let Some(old) = recent.pop_front() {
                entries.remove(&old);
            }
        }
    }
}

fn resolve_chain_start(chain: &HashMap<String, Anchor>, parent: Option<&str>) -> Option<i64> {
    let mut id = parent?;
    for _ in 0..32 {
        let anchor = chain.get(id)?;
        if anchor.is_input {
            return anchor.ts_ms;
        }
        id = anchor.parent.as_deref()?;
    }
    None
}

pub(crate) fn title_from_content(raw: &RawValue, block_kind: &str) -> Option<String> {
    if raw.get().starts_with('"') {
        return super::prompt_title(&serde_json::from_str::<String>(raw.get()).ok()?);
    }
    serde_json::from_str::<Vec<Block<'_>>>(raw.get())
        .ok()?
        .into_iter()
        .filter(|block| block.kind == block_kind)
        .filter_map(|block| serde_json::from_str::<String>(block.text?.get()).ok())
        .find_map(|text| super::prompt_title(&text))
}

fn raw_value(raw: Option<&RawValue>) -> Value {
    raw.and_then(|raw| serde_json::from_str(raw.get()).ok())
        .unwrap_or_default()
}

impl CaptureState {
    pub(super) fn parse(&mut self, lines: &[String], batch: &mut CaptureBatch) {
        for raw in lines {
            let Ok(line) = serde_json::from_str::<Line<'_>>(raw) else {
                continue;
            };
            if self.id.is_none() {
                self.id = line
                    .session_id
                    .as_ref()
                    .filter(|id| !id.is_empty())
                    .cloned();
            }
            let Some(ts) = line
                .timestamp
                .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                .map(|ts| ts.timestamp_millis())
            else {
                continue;
            };
            match line.kind {
                "user" if !line.is_meta && !line.is_compact_summary => {
                    self.capture_user(&line, ts, batch);
                }
                "assistant" | "api_error" | "error" => self.assistant_line(&line, ts, batch),
                "system" if line.subtype == Some("api_error") => {
                    self.assistant_line(&line, ts, batch)
                }
                _ => self.capture_marker(&line, ts, batch),
            }
        }
    }

    fn assistant_line(&mut self, line: &Line<'_>, ts: i64, batch: &mut CaptureBatch) {
        let message = line
            .message
            .and_then(|raw| serde_json::from_str::<Message<'_>>(raw.get()).ok());
        let is_error = line.is_api_error_message
            || line.kind != "assistant"
            || message.as_ref().and_then(|m| m.stop_reason) == Some("error");
        let native_id = message
            .as_ref()
            .and_then(|m| m.id)
            .filter(|id| !id.is_empty());
        let blocks = message
            .as_ref()
            .and_then(|m| m.content)
            .and_then(|raw| serde_json::from_str::<Vec<Block<'_>>>(raw.get()).ok())
            .unwrap_or_default();
        self.assistant(message.as_ref(), &blocks, native_id, is_error, ts, batch);
    }

    fn assistant(
        &mut self,
        message: Option<&Message<'_>>,
        blocks: &[Block<'_>],
        native_id: Option<&str>,
        is_error: bool,
        ts_ms: i64,
        batch: &mut CaptureBatch,
    ) {
        let stop = message.and_then(|m| m.stop_reason);
        if is_error {
            self.capture.error(ts_ms);
            self.last_answer = None;
            self.capture.preview(ts_ms, TurnOutcome::Error, batch);
        } else if !blocks.is_empty() || stop.is_some() || message.is_some_and(|m| m.usage.is_some())
        {
            self.capture.output(ts_ms);
            for block in blocks {
                let (Some(id), Some(name)) = (
                    block.id,
                    block.name.as_deref().filter(|_| block.kind == "tool_use"),
                ) else {
                    continue;
                };
                let name = capture::tool_name(name, None);
                let input = if matches!(name.as_str(), "Bash" | "Edit" | "Write") {
                    raw_value(block.input)
                } else {
                    Value::Null
                };
                let command = (name == "Bash")
                    .then(|| capture::command_head(&input["command"]))
                    .flatten();
                let edits = if matches!(name.as_str(), "Edit" | "Write") {
                    capture::claude_edits(&input)
                } else {
                    Vec::new()
                };
                self.capture.begin_tool(
                    CapturedTool {
                        id: id.to_owned(),
                        turn_id: None,
                        name,
                        started_ms: ts_ms,
                        ended_ms: None,
                        success: None,
                        command,
                        edits,
                    },
                    batch,
                );
            }
            if matches!(
                stop,
                Some("end_turn" | "stop_sequence" | "max_tokens" | "refusal")
            ) {
                self.capture.recover();
                self.last_answer = Some((native_id.unwrap_or("").to_owned(), ts_ms));
                // Publish a completed turn now; a later streamed block can extend it.
                self.capture.preview(ts_ms, TurnOutcome::Completed, batch);
            }
        }
    }

    fn capture_user(&mut self, line: &Line<'_>, ts: i64, batch: &mut CaptureBatch) {
        let Some(content) = line
            .message
            .and_then(|raw| serde_json::from_str::<Message<'_>>(raw.get()).ok())
            .and_then(|message| message.content)
        else {
            return;
        };
        let mut had_result = false;
        let mut texts = Vec::new();
        if content.get().starts_with('"') {
            texts.extend(serde_json::from_str::<String>(content.get()).ok());
        } else if let Ok(blocks) = serde_json::from_str::<Vec<Block<'_>>>(content.get()) {
            for block in blocks {
                match block.kind {
                    "tool_result" if !crate::common::usage_only() => {
                        had_result = true;
                        let Some(id) = block.tool_use_id else {
                            continue;
                        };
                        let metadata = line
                            .tool_use_result
                            .and_then(|raw| serde_json::from_str::<ToolResult<'_>>(raw.get()).ok())
                            .unwrap_or_default();
                        let success = Some(
                            block.is_error != Some(true)
                                && !metadata.interrupted
                                && metadata.success.unwrap_or(true)
                                && metadata
                                    .exit_code
                                    .or(metadata.return_code)
                                    .is_none_or(|code| code == 0),
                        );
                        let edits = metadata.structured_patch.and_then(|patch| {
                            capture::structured_edits(metadata.file_path?, &raw_value(Some(patch)))
                        });
                        if self
                            .capture
                            .end_tool(id, ts, success, edits, batch)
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
                    "text" => texts.extend(
                        block
                            .text
                            .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok()),
                    ),
                    _ => {}
                }
            }
        }
        if had_result {
            self.capture.input(ts);
            return;
        }
        let Some(text) = texts.first().map(String::as_str) else {
            return;
        };
        if text.starts_with("[Request interrupted by user") {
            self.last_answer = None;
            self.capture
                .finish(ts, Some(TurnOutcome::Interrupted), batch);
            return;
        }
        let effort_command = text.trim().strip_prefix("/effort ").or_else(|| {
            text.split_once("<command-name>/effort</command-name>")?
                .1
                .split_once("<command-args>")?
                .1
                .split_once("</command-args>")
                .map(|(args, _)| args)
        });
        if let Some(command) = effort_command {
            self.effort =
                capture::effort(&Value::String(command.trim().to_owned())).or(self.effort.take());
            return;
        }
        if crate::common::usage_only()
            || (text.starts_with('<') && super::prompt_title(text).is_none())
        {
            return;
        }
        // Claude may split one prompt into several user rows with the same promptId.
        let id = line.prompt_id.or(line.uuid);
        let same = id.is_some() && self.last_prompt_id.as_deref() == id && self.capture.has_turn();
        if !same {
            if let Some((_, end)) = self.last_answer.take() {
                self.capture
                    .finish(end, Some(TurnOutcome::Completed), batch);
            }
            let fallback = ts.to_string();
            self.capture.start(id.unwrap_or(&fallback), ts, batch);
            self.last_prompt_id = id.map(str::to_owned);
        }
        let chars = texts.iter().map(|text| text.chars().count() as u64).sum();
        if same {
            self.capture.extra_prompt_chars(chars);
        } else {
            self.capture.prompt(chars, ts);
        }
    }

    fn capture_marker(&mut self, line: &Line<'_>, ts: i64, batch: &mut CaptureBatch) {
        let kind = match (line.kind, line.subtype) {
            ("system", Some("compact_boundary")) => {
                self.capture.input(ts);
                SessionFactKind::Compaction
            }
            ("system", Some("session_resume" | "session_resumed")) => SessionFactKind::Resume,
            ("system", Some("session_fork" | "session_forked")) => SessionFactKind::Fork,
            _ => return,
        };
        let metadata = raw_value(line.compact_metadata);
        capture::fact(
            batch,
            line.uuid
                .map(str::to_owned)
                .unwrap_or_else(|| ts.to_string()),
            ts,
            kind,
            metadata["trigger"].as_str(),
            metadata["durationMs"].as_u64(),
        );
    }
}
