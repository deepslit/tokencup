//! Grok Build 2 ("unified" CLI) agent-host sessions.
//!
//! `<grok home>/agent-host/sessions/<session id>/` holds `meta.json` (id, times, title,
//! workspace paths) and `usage.json`, which the CLI rewrites after every turn with the
//! usage of each completed turn per model. The branch comes from
//! `<grok home>/agent-host/last-heads/<session id>.json`.
//!
//! Event IDs are `grokbuild:<session id>:<turn id>:<model>`, like the legacy layout's
//! `<session>:<prompt id>:<model>`, so a rewritten `usage.json` converges on the same rows.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{FileCursor, Harness, ModelResult, SyncStats, UsageEvent, UsageSink};

use crate::claude::prompt_title;
use crate::codebuddy::shared::{
    count, decode, encode, file_stamp, inclusive_tokens, io_error, millis, text, timing,
    write_batch, Session, Stamp,
};
use crate::common::{cursor_key, normalize_project_path};

#[derive(Default, Deserialize, Serialize)]
struct State {
    usage: Option<Stamp>,
    meta: Option<Stamp>,
    head: Option<Stamp>,
}

/// Reads a small rewritten JSON document, or `None` while it is missing, oversized,
/// not yet admitted or being rewritten.
fn document(path: &Path) -> ModelResult<Option<Value>> {
    if file_stamp(path).map_err(io_error)?.is_none() {
        return Ok(None);
    }
    let revision = crate::common::Revision::read(path).map_err(io_error)?;
    if !crate::common::admit_document(path, revision, crate::common::SMALL_FILE_BYTES) {
        return Ok(None);
    }
    crate::common::read_rewritten(path, revision, |bytes| {
        serde_json::from_slice::<Value>(&bytes).ok()
    })
    .map_err(io_error)
}

pub(super) fn sync_session(
    usage_path: &Path,
    sink: &mut dyn UsageSink,
    stats: &mut SyncStats,
) -> ModelResult<()> {
    let Some(dir) = usage_path.parent() else {
        return Ok(());
    };
    let Some(dir_id) = dir.file_name().and_then(|name| name.to_str()) else {
        return Ok(());
    };
    let meta_path = dir.join("meta.json");
    let head_path = dir
        .parent()
        .and_then(Path::parent)
        .map(|host| host.join("last-heads").join(format!("{dir_id}.json")));
    let key = cursor_key(Harness::Grokbuild, usage_path);
    let previous = sink.get_cursor(&key)?;
    let state: State = previous
        .as_ref()
        .map(decode)
        .transpose()?
        .unwrap_or_default();
    let next = State {
        usage: file_stamp(usage_path).map_err(io_error)?,
        meta: file_stamp(&meta_path).map_err(io_error)?,
        head: match &head_path {
            Some(path) => file_stamp(path).map_err(io_error)?,
            None => None,
        },
    };
    let Some(usage_stamp) = next.usage else {
        return Ok(());
    };
    if previous.is_some()
        && state.usage == next.usage
        && state.meta == next.meta
        && state.head == next.head
    {
        return Ok(());
    }
    let Some(usage) = document(usage_path)? else {
        return Ok(());
    };
    let meta = document(&meta_path)?.unwrap_or(Value::Null);
    let head = match &head_path {
        Some(path) if next.head.is_some() => document(path)?.unwrap_or(Value::Null),
        _ => Value::Null,
    };

    let session_id = text(&meta["sessionId"])
        .or_else(|| text(&usage["sessionId"]))
        .unwrap_or(dir_id)
        .to_owned();
    let mut session = Session {
        id: Some(session_id.clone()),
        cwd: meta["workspacePaths"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|path| text(path).and_then(normalize_project_path)),
        branch: text(&head["branch"]).map(str::to_owned),
        title: text(&meta["title"]).and_then(prompt_title),
        started_ms: millis(&meta["createdAtMs"]),
        last_active_ms: millis(&meta["updatedAtMs"]),
    };
    let events = turn_events(&session, &session_id, &usage);
    for event in &events {
        session.observe(event.ts_ms);
    }
    if session.last_active_ms.is_none() {
        session.observe(usage_stamp.mtime_ms());
    }
    let meta_row = session.meta(Harness::Grokbuild, &session_id, usage_path);
    write_batch(sink, stats, meta_row, events)?;
    let mut cursor = FileCursor {
        key,
        byte_offset: usage_stamp.len,
        mtime_ms: usage_stamp.mtime_ms(),
        ..FileCursor::default()
    };
    encode(&mut cursor, &next)?;
    sink.set_cursor(cursor)?;
    stats.files_changed += 1;
    Ok(())
}

fn turn_events(session: &Session, session_id: &str, usage: &Value) -> Vec<UsageEvent> {
    let mut events = Vec::new();
    for (index, turn) in usage["turns"].as_array().into_iter().flatten().enumerate() {
        let Some(ts) = millis(&turn["endedAt"]) else {
            continue;
        };
        let turn_key = text(&turn["turnId"]).map_or_else(
            || {
                let number = turn["turnNumber"].as_u64().unwrap_or(index as u64 + 1);
                format!("turn:{number}")
            },
            str::to_owned,
        );
        let mut models: Vec<(&str, &Value)> = turn["modelUsage"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(model, counts)| (model.as_str(), counts))
            .collect();
        if models.is_empty() {
            models.push((text(&turn["primaryModelId"]).unwrap_or("unknown"), turn));
        }
        for (model, counts) in models {
            let cache_write =
                count(counts, "/cacheCreationTokens").max(count(counts, "/cachedWriteTokens"));
            let tokens = inclusive_tokens(
                count(counts, "/inputTokens"),
                count(counts, "/outputTokens"),
                count(counts, "/cachedReadTokens"),
                cache_write,
                count(counts, "/reasoningTokens"),
            );
            if tokens == tokencup_model::TokenCounts::default() {
                continue;
            }
            let mut event = session.event(
                Harness::Grokbuild,
                session_id,
                format!("grokbuild:{session_id}:{turn_key}:{model}"),
                model,
                ts,
                tokens,
            );
            if count(counts, "/modelCalls") <= 1 {
                event.latency_ms = timing(&counts["apiDurationMs"]);
                event.ttft_ms = timing(&counts["firstTokenMs"]);
            }
            events.push(event);
        }
    }
    events
}
