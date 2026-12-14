// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    CaptureBatch, FileCursor, Harness, ModelError, ModelResult, SessionFactKind, SyncStats,
    TokenCounts, TurnOutcome, UsageEvent, UsageSink,
};

use crate::codebuddy::shared::{
    count, decode, encode, file_stamp, files, io_error, jsonl, millis, parent_session, text,
    timing, tool_names, user_prompt, user_title, write_batch, Session,
};
use crate::common::{estimated_latency, line_cursor, read_new_lines};
use crate::{capture, claude::prompt_title};

#[derive(Default, Deserialize)]
struct Settings {
    #[serde(default)]
    providers: BTreeMap<String, Provider>,
}

#[derive(Deserialize)]
struct Provider {
    protocol: Option<String>,
}

fn fresh_providers(path: &Path) -> ModelResult<BTreeSet<String>> {
    if file_stamp(path).map_err(io_error)?.is_none() {
        return Ok(BTreeSet::new());
    }
    let revision = crate::common::Revision::read(path).map_err(io_error)?;
    if !crate::common::admit_document(path, revision, crate::common::SMALL_FILE_BYTES) {
        return if revision.len > crate::common::MAX_DOCUMENT_BYTES {
            Ok(BTreeSet::new())
        } else {
            Err(ModelError::Io("collector read deferred".into()))
        };
    }
    let settings = crate::common::read_rewritten(path, revision, |bytes| {
        let settings = std::str::from_utf8(&bytes).ok()?;
        let clean = strip_json_comments(settings.trim_start_matches('\u{feff}'))?;
        serde_json::from_slice::<Settings>(&clean).ok()
    })
    .map_err(io_error)?
    .ok_or_else(|| ModelError::Parse("invalid Qoder provider settings".into()))?;
    Ok(settings
        .providers
        .into_iter()
        .filter_map(|(id, provider)| {
            (provider.protocol.as_deref() == Some("anthropic")).then_some(id)
        })
        .collect())
}

// Retain JSON strings verbatim while removing JSONC comments and trailing commas.
// Only provider protocols are deserialized. Settings and credentials are never persisted.
fn strip_json_comments(json: &str) -> Option<Vec<u8>> {
    let mut pending = json.as_bytes().iter().copied().peekable();
    let mut clean = Vec::with_capacity(json.len());
    let mut quoted = false;
    while let Some(byte) = pending.next() {
        match (quoted, byte, pending.peek()) {
            (true, b'\\', _) => clean.extend([byte, pending.next()?]),
            (_, b'"', _) => {
                quoted = !quoted;
                clean.push(byte);
            }
            (false, b'/', Some(b'/')) => {
                for byte in pending.by_ref() {
                    if byte == b'\n' || byte == b'\r' {
                        break;
                    }
                }
                clean.push(b' ');
            }
            (false, b'/', Some(b'*')) => {
                pending.next();
                loop {
                    if pending.next()? == b'*' && pending.peek() == Some(&b'/') {
                        pending.next();
                        break;
                    }
                }
                clean.push(b' ');
            }
            (false, b'}' | b']', _) => {
                if let Some(index) = clean.iter().rposition(|byte| !byte.is_ascii_whitespace()) {
                    if clean[index] == b',' {
                        clean[index] = b' ';
                    }
                }
                clean.push(byte);
            }
            _ => clean.push(byte),
        }
    }
    Some(clean)
}

pub(super) fn sync_root(
    edition: &str,
    root: &Path,
    sink: &mut dyn UsageSink,
    stats: &mut SyncStats,
) {
    let mut paths = files(&root.join("projects"), 5, |path, _| jsonl(path), stats);
    paths.sort_by_key(|path| parent_session(path).is_some());
    let mut providers = None;
    for path in paths {
        if crate::common::cancelled() {
            break;
        }
        stats.files_scanned += 1;
        if let Err(error) = sync_file(edition, root, &path, &mut providers, sink, stats) {
            stats.errors.push(format!("{}: {error}", path.display()));
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Transcript {
    #[serde(flatten)]
    session: Session,
    anchor_ms: Option<i64>,
    response: Option<(String, Option<i64>)>,
    #[serde(default)]
    capture: capture::Timeline,
}

impl Transcript {
    fn record_response(&mut self, event: &mut UsageEvent) {
        let response = self
            .response
            .get_or_insert_with(|| (event.id.clone(), self.anchor_ms));
        if response.0 != event.id {
            *response = (event.id.clone(), self.anchor_ms);
        }
        self.anchor_ms = Some(event.ts_ms);
        if event.latency_ms.is_none() {
            event.latency_ms = response
                .1
                .and_then(|start| estimated_latency(start, event.ts_ms));
            event.timing_estimated = event.latency_ms.is_some();
        }
    }
    fn capture_record(&mut self, record: &Value, ts: i64, batch: &mut CaptureBatch) {
        let content = &record["message"]["content"];
        let blocks = content.as_array().into_iter().flatten();
        let fallback = ts.to_string();
        let id = text(&record["uuid"]).unwrap_or(&fallback);
        match record["type"].as_str() {
            Some("user") => {
                if blocks.clone().any(|block| block["type"] == "tool_result") {
                    for block in blocks.filter(|block| block["type"] == "tool_result") {
                        if let Some(tool) = text(&block["tool_use_id"]) {
                            let success = block["is_error"]
                                .as_bool()
                                .map(|error| !error)
                                .or_else(|| capture::exit_success(&record["toolUseResult"]));
                            if self
                                .capture
                                .end_tool(tool, ts, success, None, batch)
                                .as_deref()
                                == Some("spawn_agent")
                                && success == Some(true)
                            {
                                capture::fact(
                                    batch,
                                    format!("spawn:{tool}"),
                                    ts,
                                    SessionFactKind::SubagentSpawn,
                                    None,
                                    None,
                                );
                            }
                        }
                    }
                    self.capture.input(ts);
                } else if record["isMeta"] != true && record["isSidechain"] != true {
                    if let Some(prompt) =
                        user_prompt(content).filter(|text| prompt_title(text).is_some())
                    {
                        self.capture.start(id, ts, batch);
                        self.capture.prompt(prompt.chars().count() as u64, ts);
                    }
                }
            }
            Some("assistant") => {
                for block in blocks.filter(|block| block["type"] == "tool_use") {
                    if let (Some(tool), Some(name)) = (text(&block["id"]), text(&block["name"])) {
                        self.capture.begin_tool(
                            capture::tool_from_arguments(tool, name, ts, &block["input"]),
                            batch,
                        );
                    }
                }
            }
            Some("system") if record["subtype"] == "compact_boundary" => {
                capture::fact(batch, id, ts, SessionFactKind::Compaction, None, None);
            }
            _ => {}
        }
    }
}

fn sync_file(
    edition: &str,
    root: &Path,
    path: &Path,
    providers: &mut Option<BTreeSet<String>>,
    sink: &mut dyn UsageSink,
    stats: &mut SyncStats,
) -> ModelResult<()> {
    let key = transcript_key(edition, path);
    let previous = sink.get_cursor(&key)?;
    let mut read = read_new_lines(Harness::Qoder, path, previous.as_ref()).map_err(io_error)?;
    if read.unchanged {
        return Ok(());
    }
    read.cursor.key = key;
    stats.files_changed += 1;
    if read.lines.is_empty() {
        return sink.set_cursor(line_cursor(read.cursor, read.checkpoint));
    }
    let providers = match providers {
        Some(providers) => providers,
        None => providers.insert(fresh_providers(&root.join("settings.json"))?),
    };
    let mut transcript: Transcript = decode(&read.cursor)?;
    let fallback = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("unknown");
    let parent = parent_session(path);
    let main_path = parent
        .zip(path.ancestors().nth(3))
        .map(|(parent, project)| project.join(format!("{parent}.jsonl")));
    let main_state: Option<Session> = main_path
        .as_ref()
        .map(|path| sink.get_cursor(&transcript_key(edition, path)))
        .transpose()?
        .flatten()
        .as_ref()
        .map(decode)
        .transpose()?;
    let mut pending = BTreeMap::<String, Snapshot>::new();
    let mut capture = CaptureBatch {
        reset: read.reset,
        ..CaptureBatch::default()
    };
    for raw in read.lines {
        let Ok(record) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let ts = millis(&record["timestamp"]);
        observe(&mut transcript.session, &record, ts);
        if let Some(ts) = ts.filter(|_| {
            parent.is_none() || record["type"] != "user" || !record["toolUseResult"].is_null()
        }) {
            transcript.capture_record(&record, ts, &mut capture);
        }
        if record["type"] == "user" && record["isMeta"] != true {
            transcript.anchor_ms = ts;
            transcript.response = None;
        }
        let id = session_id(
            edition,
            &transcript.session,
            main_state.as_ref(),
            parent,
            fallback,
        );
        let Some(mut next) = snapshot(
            &record,
            ts,
            edition,
            &id,
            &transcript.session,
            main_state.as_ref(),
            parent.is_some(),
            providers,
        ) else {
            continue;
        };
        let new_model_call = transcript
            .response
            .as_ref()
            .is_none_or(|(id, _)| *id != next.event.id);
        transcript.record_response(&mut next.event);
        if new_model_call {
            transcript
                .capture
                .record_model(next.event.ts_ms, next.event.latency_ms);
        }
        let outcome = if next.event.is_error {
            TurnOutcome::Error
        } else {
            TurnOutcome::Completed
        };
        transcript
            .capture
            .preview(next.event.ts_ms, outcome, &mut capture);
        match pending.entry(next.event.id.clone()) {
            std::collections::btree_map::Entry::Occupied(mut prior) => prior.get_mut().merge(next),
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(next);
            }
        }
    }

    // Files can contain inherited copies of the same response. Keep the fullest
    // normalized counters across files and syncs, even if a shorter copy is
    // discovered later. A main response takes precedence for attribution.
    let mut cursors = Vec::new();
    let mut events = Vec::new();
    for (id, next) in pending {
        let key = format!("qoder:request:{id}");
        let previous = sink.get_cursor(&key)?;
        let mut merged = next;
        if let Some(cursor) = &previous {
            if let Some(mut stored) = decode::<Option<Snapshot>>(cursor)? {
                stored.merge(merged);
                merged = stored;
            }
        }
        let mut cursor = FileCursor {
            key,
            ..FileCursor::default()
        };
        encode(&mut cursor, &merged)?;
        if previous
            .as_ref()
            .is_none_or(|old| old.parser_state != cursor.parser_state)
        {
            if merged.event.tokens != TokenCounts::default() || merged.event.is_error {
                events.push(merged.event);
            }
            cursors.push(cursor);
        }
    }
    let session = &transcript.session;
    let id = session_id(edition, session, main_state.as_ref(), parent, fallback);
    let meta = main_state
        .as_ref()
        .zip(main_path.as_deref())
        .and_then(|(main, path)| {
            let mut meta = main.meta(Harness::Qoder, &id, path)?;
            if let Some(last) = session.last_active_ms {
                meta.last_active_ms = meta.last_active_ms.max(last);
            }
            Some(meta)
        })
        .or_else(|| session.meta(Harness::Qoder, &id, path));
    encode(&mut read.cursor, &transcript)?;
    write_batch(sink, stats, meta, events)?;
    for cursor in cursors {
        sink.set_cursor(cursor)?;
    }
    let cursor = line_cursor(read.cursor, read.checkpoint);
    if !capture.is_empty() {
        sink.commit_capture(
            cursor,
            Harness::Qoder,
            &id,
            parent.map_or("", |_| fallback),
            capture,
        )
    } else {
        sink.set_cursor(cursor)
    }
}

fn transcript_key(edition: &str, path: &Path) -> String {
    format!("qoder:{edition}:{}", path.display())
}

fn session_id(
    edition: &str,
    session: &Session,
    main: Option<&Session>,
    parent: Option<&str>,
    fallback: &str,
) -> String {
    let native = main
        .and_then(|main| main.id.as_deref())
        .or(parent)
        .or(session.id.as_deref())
        .unwrap_or(fallback);
    format!("{edition}:{native}")
}

fn observe(session: &mut Session, record: &Value, ts: Option<i64>) {
    if session.id.is_none() {
        session.id = text(&record["sessionId"]).map(str::to_owned);
    }
    session.context(record);
    if let Some(ts) = ts {
        session.observe(ts);
    }
    if record["type"] == "summary" {
        if let Some(title) = text(&record["summary"]).and_then(prompt_title) {
            session.title = Some(title);
        }
    } else if session.title.is_none()
        && record["type"] == "user"
        && record["isMeta"] != true
        && record["isSidechain"] != true
    {
        session.title = user_title(&record["message"]["content"]);
    }
}

#[derive(Deserialize, Serialize)]
struct Snapshot {
    event: UsageEvent,
    tools: BTreeMap<String, Option<String>>,
    inclusive_input: Option<u64>,
}

impl Snapshot {
    fn merge(&mut self, next: Self) {
        let old = &self.event;
        let new = &next.event;
        let a = old.tokens;
        let b = new.tokens;
        let cache_read = a.cache_read.max(b.cache_read);
        let cache_write = a
            .cache_write
            .saturating_add(a.cache_write_1h)
            .max(b.cache_write.saturating_add(b.cache_write_1h));
        let cache_write_1h = a.cache_write_1h.max(b.cache_write_1h);
        self.inclusive_input = self
            .inclusive_input
            .zip(next.inclusive_input)
            .map(|(current, later)| current.max(later));
        let tokens = TokenCounts {
            input: self.inclusive_input.map_or_else(
                || a.input.max(b.input),
                |total| total.saturating_sub(cache_read).saturating_sub(cache_write),
            ),
            output: a.output.max(b.output),
            cache_read,
            cache_write: cache_write - cache_write_1h,
            cache_write_1h,
            reasoning: a.reasoning.max(b.reasoning),
        };
        let is_error = old.is_error || new.is_error;
        let error_kind = new.capture.error_kind.or(old.capture.error_kind);
        let effort = new
            .capture
            .effort
            .clone()
            .or_else(|| old.capture.effort.clone());
        // Preserve the original request context across forks. A main response
        // can replace attribution gathered from a sidechain copy.
        if (old.is_subagent && !new.is_subagent)
            || (old.is_subagent == new.is_subagent && old.session_id == new.session_id)
        {
            let mut new = next.event;
            let ts_ms = new.ts_ms.min(old.ts_ms);
            new.cwd = new.cwd.or_else(|| old.cwd.clone());
            new.git_branch = new.git_branch.or_else(|| old.git_branch.clone());
            if new.timing_estimated && new.ts_ms != ts_ms {
                new.latency_ms = None;
                new.timing_estimated = false;
            }
            if (new.latency_ms.is_none() || new.timing_estimated)
                && (!old.timing_estimated || old.ts_ms == ts_ms)
                && old.latency_ms.is_some()
            {
                new.latency_ms = old.latency_ms;
                new.timing_estimated = old.timing_estimated;
            }
            new.ts_ms = ts_ms;
            new.ttft_ms = new.ttft_ms.or(old.ttft_ms);
            if new.model == "unknown" {
                new.model.clone_from(&old.model);
            }
            self.event = new;
        }
        for (id, name) in next.tools {
            let known = self.tools.entry(id).or_default();
            if name.is_some() {
                *known = name;
            }
        }
        self.event.tokens = tokens;
        self.event.is_error = is_error;
        self.event.capture.observed = true;
        self.event.capture.error_kind = error_kind;
        self.event.capture.effort = effort;
        self.set_tools();
    }

    fn set_tools(&mut self) {
        self.event.tool_calls = u32::try_from(self.tools.len()).unwrap_or(u32::MAX);
        self.event.tool_names = tool_names(self.tools.values().filter_map(Option::as_deref));
    }
}

#[allow(clippy::too_many_arguments)]
fn snapshot(
    record: &Value,
    ts: Option<i64>,
    edition: &str,
    session_id: &str,
    session: &Session,
    main: Option<&Session>,
    subagent: bool,
    fresh_providers: &BTreeSet<String>,
) -> Option<Snapshot> {
    if record["type"] != "assistant" {
        return None;
    }
    let api_error = record["isApiErrorMessage"] == true;
    let message = &record["message"];
    let identity = text(&message["id"])
        .or_else(|| text(&record["requestId"]))
        .or_else(|| text(&record["uuid"]))?;
    let raw_model = match text(&message["model"]) {
        Some("<synthetic>") if !api_error => return None,
        Some("<synthetic>") | None => "unknown",
        Some(model) => model,
    };
    let provider = text(&record["customProviderId"]);
    let model = provider
        .and_then(|provider| raw_model.strip_prefix(provider)?.strip_prefix('/'))
        .unwrap_or(raw_model);
    let usage = if api_error {
        &Value::Null
    } else {
        &message["usage"]
    };
    let read = count(usage, "/cache_read_input_tokens");
    let short = count(usage, "/cache_creation/ephemeral_5m_input_tokens");
    let long = count(usage, "/cache_creation/ephemeral_1h_input_tokens");
    let write = count(usage, "/cache_creation_input_tokens").max(short.saturating_add(long));
    let input = count(usage, "/input_tokens");
    let output = count(usage, "/output_tokens");
    let fresh = provider.is_some_and(|provider| fresh_providers.contains(provider));
    let inclusive_input = (!fresh).then_some(input);
    let tokens = TokenCounts {
        input: inclusive_input.map_or(input, |total| {
            total.saturating_sub(read).saturating_sub(write)
        }),
        output,
        cache_read: read,
        cache_write: write - long,
        cache_write_1h: long,
        reasoning: count(usage, "/reasoning_tokens").min(output),
    };
    let tools = message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, block)| block["type"] == "tool_use" || block["type"] == "server_tool_use")
        .map(|(index, block)| {
            let id = text(&block["id"]).map_or_else(|| format!("block:{index}"), str::to_owned);
            (id, text(&block["name"]).map(str::to_owned))
        })
        .collect();
    let mut event = session.event(
        Harness::Qoder,
        session_id,
        format!("qoder:{edition}:{identity}"),
        model,
        ts?,
        tokens,
    );
    if let Some(main) = main {
        event.cwd = event.cwd.or_else(|| main.cwd.clone());
        event.git_branch = event.git_branch.or_else(|| main.branch.clone());
    }
    event.is_subagent = subagent || record["isSidechain"] == true;
    event.is_error = api_error
        || matches!(
            message["stop_reason"].as_str(),
            Some("error" | "aborted" | "cancelled" | "canceled")
        );
    event.capture.error_kind = event.is_error.then(|| {
        let error = record
            .get("error")
            .or_else(|| message.get("error"))
            .unwrap_or(&message["content"]);
        crate::capture::error_value(error)
    });
    event.capture.effort = crate::capture::effort(&record["effort"])
        .or_else(|| crate::capture::effort(&record["thinking"]["budget_tokens"]));
    event.latency_ms = timing(&record["latencyMs"]).or_else(|| timing(&record["durationMs"]));
    event.ttft_ms = timing(&record["ttftMs"]);
    let mut snapshot = Snapshot {
        event,
        tools,
        inclusive_input,
    };
    snapshot.set_tools();
    // Keep tool-only blocks in a batch; they can accompany a usage snapshot.
    if tokens == TokenCounts::default() && snapshot.tools.is_empty() && !snapshot.event.is_error {
        return None;
    }
    Some(snapshot)
}
