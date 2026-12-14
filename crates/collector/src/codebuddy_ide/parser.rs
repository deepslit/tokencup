// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{FileCursor, Harness, ModelResult, SyncStats, TokenCounts, UsageSink};

use crate::claude::prompt_title;
use crate::codebuddy::shared::{
    count, decode, directory, encode, file_stamp, inclusive_tokens, io_error, millis, model_id,
    safe_stem, text, timing, tool_names, user_title, write_batch, Session, Stamp,
};
use crate::common::{cursor_key, estimated_latency, fnv1a64, normalize_project_path};

fn subdirs(root: &Path, stats: &mut SyncStats) -> Vec<PathBuf> {
    if !directory(root) {
        return Vec::new();
    }
    let mut dirs = Vec::new();
    match fs::read_dir(root) {
        Ok(entries) => {
            for entry in entries {
                match entry.and_then(|entry| Ok((entry.path(), entry.file_type()?))) {
                    Ok((path, kind)) if kind.is_dir() => dirs.push(path),
                    Ok(_) => {}
                    Err(error) => stats
                        .errors
                        .push(format!("CodeBuddy IDE directory: {error}")),
                }
            }
        }
        Err(error) => stats
            .errors
            .push(format!("CodeBuddy IDE directory: {error}")),
    }
    dirs.sort_unstable();
    dirs
}

pub(super) fn sync_root(root: &Path, sink: &mut dyn UsageSink) -> SyncStats {
    let mut stats = SyncStats::default();
    for account in subdirs(root, &mut stats) {
        for ide in subdirs(&account, &mut stats) {
            for scope in subdirs(&ide, &mut stats) {
                for workspace in subdirs(&scope.join("history"), &mut stats) {
                    sync_workspace(&workspace, sink, &mut stats);
                }
            }
        }
    }
    stats
}

fn sync_workspace(workspace: &Path, sink: &mut dyn UsageSink, stats: &mut SyncStats) {
    let workspace_index = workspace.join("index.json");
    let workspace_stamp = match file_stamp(&workspace_index) {
        Ok(stamp) => stamp,
        Err(error) => {
            stats
                .errors
                .push(format!("CodeBuddy IDE workspace index: {error}"));
            return;
        }
    };
    let mut index = None;
    for conversation in subdirs(workspace, stats) {
        let path = conversation.join("index.json");
        if let Err(error) = sync_conversation(
            &path,
            &workspace_index,
            workspace_stamp,
            &mut index,
            sink,
            stats,
        ) {
            // Directory names in this store can contain account identifiers.
            stats
                .errors
                .push(format!("CodeBuddy IDE conversation index: {error}"));
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
struct State {
    stamp: Option<Stamp>,
    workspace_stamp: Option<Stamp>,
    requests: BTreeMap<String, u64>,
    session: Session,
}

fn sync_conversation(
    path: &Path,
    workspace_index: &Path,
    workspace_stamp: Option<Stamp>,
    shared_index: &mut Option<Value>,
    sink: &mut dyn UsageSink,
    stats: &mut SyncStats,
) -> ModelResult<()> {
    let Some(stamp) = file_stamp(path).map_err(io_error)? else {
        return Ok(());
    };
    stats.files_scanned += 1;
    let key = cursor_key(Harness::CodebuddyIde, path);
    let previous = sink.get_cursor(&key)?;
    let mut state: State = previous
        .as_ref()
        .map(decode)
        .transpose()?
        .unwrap_or_default();
    if state.stamp == Some(stamp) && state.workspace_stamp == workspace_stamp {
        return Ok(());
    }
    let revision = crate::common::Revision::read(path).map_err(io_error)?;
    if !crate::common::admit_document(path, revision, crate::common::BATCH_BYTES) {
        return Ok(());
    }
    let Ok(index) = crate::common::read_rewritten(path, revision, |bytes| {
        serde_json::from_slice::<Value>(&bytes)
    })
    .map_err(io_error)?
    else {
        return Ok(());
    };
    let Some(requests) = index["requests"].as_array() else {
        return Ok(());
    };
    let Some(conversation) = path.parent() else {
        return Ok(());
    };
    let Some(conversation_id) = conversation.file_name().and_then(|id| id.to_str()) else {
        return Ok(());
    };
    if shared_index.is_none() {
        *shared_index = if workspace_stamp.is_some() {
            let revision = crate::common::Revision::read(workspace_index).map_err(io_error)?;
            if revision.len > crate::common::MAX_DOCUMENT_BYTES {
                crate::common::admit_document(
                    workspace_index,
                    revision,
                    crate::common::BATCH_BYTES,
                );
                Some(Value::Null)
            } else if !crate::common::admit_document(
                workspace_index,
                revision,
                crate::common::BATCH_BYTES,
            ) {
                return Ok(());
            } else {
                match crate::common::read_rewritten(workspace_index, revision, |bytes| {
                    serde_json::from_slice(&bytes)
                })
                .map_err(io_error)?
                {
                    Ok(index) => Some(index),
                    // The workspace index is also rewritten in place.
                    Err(_) => return Ok(()),
                }
            }
        } else {
            Some(Value::Null)
        };
    }
    let workspace = shared_index.as_ref().unwrap_or(&Value::Null);
    let summary = workspace["conversations"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|summary| text(&summary["id"]) == Some(conversation_id))
        .unwrap_or(&Value::Null);
    stats.files_changed += 1;
    let prior_context = (state.session.cwd.clone(), state.session.branch.clone());
    state.session.context(workspace);
    state.session.context(summary);
    state.session.context(&index);
    if state.session.cwd.is_none() {
        state.session.cwd = [&index, summary, workspace]
            .into_iter()
            .find_map(|value| text(&value["workspacePath"]).and_then(normalize_project_path));
    }
    if let Some(title) = text(&index["title"])
        .or_else(|| text(&summary["title"]))
        .and_then(prompt_title)
    {
        state.session.title = Some(title);
    }
    for field in ["createdAt", "updatedAt"] {
        if let Some(ts) = millis(&index[field]).or_else(|| millis(&summary[field])) {
            state.session.observe(ts);
        }
    }
    let context_changed =
        prior_context != (state.session.cwd.clone(), state.session.branch.clone());
    let mut events = Vec::new();
    let mut receipts = BTreeMap::new();
    let mut signatures = BTreeMap::new();
    for request in requests {
        let (Some(id), Some(start)) = (text(&request["id"]), millis(&request["startedAt"])) else {
            continue;
        };
        let completed = millis(&request["completedAt"]);
        let ts = completed.unwrap_or(start);
        state.session.observe(start);
        state.session.observe(ts);
        if request["state"] != "complete" {
            continue;
        }
        let signature = fnv1a64(request.to_string().as_bytes());
        signatures.insert(id.to_owned(), signature);
        if !context_changed && state.requests.get(id) == Some(&signature) {
            continue;
        }
        let Some(tokens) = request_tokens(request) else {
            continue;
        };
        let receipt_key = format!("codebuddy_ide:request:{id}");
        let receipt = sink.get_cursor(&receipt_key)?;
        if receipt
            .as_ref()
            .is_some_and(|receipt| receipt.parser_state.as_deref() != Some(&key))
        {
            // Mirrored editor stores can expose the same stable request ID.
            // Keep the original owner so a mirror cannot replace its model or project.
            continue;
        }
        let messages = messages(conversation, request).map_err(io_error)?;
        if state.session.title.is_none() {
            state.session.title = messages
                .iter()
                .filter_map(Option::as_ref)
                .filter(|msg| msg["role"] == "user" && msg["providerData"]["isMeta"] != true)
                .find_map(|msg| user_title(&msg["content"]));
        }
        let model = messages
            .iter()
            .rev()
            .take(3)
            .filter_map(Option::as_ref)
            .find_map(|message| {
                model_id(&message["extra"]["modelId"])
                    .or_else(|| model_id(&message["providerData"]["requestModelId"]))
            })
            .or_else(|| model_id(&summary["selectedModelId"]))
            .or_else(|| model_id(&summary["modelMap"][request["type"].as_str().unwrap_or("")]))
            .unwrap_or("unknown");
        let harness = Harness::CodebuddyIde;
        let mut event = state.session.event(
            harness,
            conversation_id,
            format!("{}:{id}", harness.as_str()),
            model,
            ts,
            tokens,
        );
        event.latency_ms = timing(&request["latencyMs"]);
        event.ttft_ms = timing(&request["ttftMs"]);
        if event.latency_ms.is_none() {
            event.latency_ms = completed.and_then(|end| estimated_latency(start, end));
            event.timing_estimated = event.latency_ms.is_some();
        }
        event.is_error = request["isError"] == true;
        event.is_subagent = request["isSubagent"] == true;
        let tools = tools(&messages);
        event.tool_calls = u32::try_from(tools.len()).unwrap_or(u32::MAX);
        event.tool_names = tool_names(tools.into_values().flatten());
        events.push(event);
        if receipt.is_none() {
            receipts.entry(receipt_key.clone()).or_insert(FileCursor {
                key: receipt_key,
                parser_state: Some(key.clone()),
                ..FileCursor::default()
            });
        }
    }
    state.requests = signatures;
    state.stamp = Some(stamp);
    state.workspace_stamp = workspace_stamp;
    let mut cursor = FileCursor {
        key,
        byte_offset: stamp.len,
        mtime_ms: stamp.mtime_ms(),
        ..FileCursor::default()
    };
    encode(&mut cursor, &state)?;
    let session = state
        .session
        .meta(Harness::CodebuddyIde, conversation_id, path);
    write_batch(sink, stats, session, events)?;
    for receipt in receipts.into_values() {
        sink.set_cursor(receipt)?;
    }
    sink.set_cursor(cursor)
}

fn request_tokens(request: &Value) -> Option<TokenCounts> {
    let usage = &request["usage"];
    let tokens = if usage.is_object() {
        inclusive_tokens(
            count(usage, "/inputTokens"),
            count(usage, "/outputTokens"),
            count(usage, "/cacheTokens"),
            count(usage, "/cachedWriteTokens"),
            count(usage, "/reasoningTokens"),
        )
    } else {
        crate::codebuddy::shared::sdk_tokens(&request["providerData"])?
    };
    (tokens != TokenCounts::default()).then_some(tokens)
}

fn messages(conversation: &Path, request: &Value) -> std::io::Result<Vec<Option<Value>>> {
    let directory_path = conversation.join("messages");
    if !directory(&directory_path) {
        return Ok(Vec::new());
    }
    request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(text)
        .map(|id| {
            if !safe_stem(id) {
                return Ok(None);
            }
            let path = directory_path.join(format!("{id}.json"));
            let Ok(revision) = crate::common::Revision::read(&path) else {
                return Ok(None);
            };
            if !crate::common::admit_document(&path, revision, crate::common::BATCH_BYTES) {
                return if revision.len > crate::common::MAX_DOCUMENT_BYTES {
                    Ok(None)
                } else {
                    Err(std::io::Error::other("collector message read deferred"))
                };
            }
            crate::common::read_rewritten(&path, revision, |bytes| {
                serde_json::from_slice(&bytes).ok()
            })
        })
        .collect()
}

fn tools(messages: &[Option<Value>]) -> BTreeMap<String, Option<&str>> {
    let mut tools = BTreeMap::new();
    for (line, message) in messages.iter().filter_map(Option::as_ref).enumerate() {
        if message["type"] == "function_call" {
            let id = text(&message["callId"]).map_or_else(|| format!("{line}:call"), str::to_owned);
            tools.insert(id, text(&message["name"]));
        }
        for (block, tool) in message["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let id = text(&tool["id"]).map_or_else(|| format!("{line}:{block}"), str::to_owned);
            tools.insert(id, text(&tool["function"]["name"]));
        }
    }
    tools
}
