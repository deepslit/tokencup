use serde_json::Value;
use tokencup_model::Harness;

use super::Marker;

pub(super) fn classify(harness: Harness, record: &Value) -> Option<(i64, Marker<'_>)> {
    let time = record_time(record)?;
    let kind = record["type"].as_str().unwrap_or_default();
    let marker = match harness {
        Harness::Claude | Harness::Qoder => claude(kind, record)?,
        Harness::Codex => codex(kind, &record["payload"])?,
        Harness::Kimi => kimi(kind, record)?,
        Harness::Antigravity => antigravity(kind, record)?,
        Harness::Gemini => gemini(kind, record)?,
        Harness::Copilot => copilot(kind, &record["data"])?,
        Harness::Pi | Harness::Omp => pi(kind, &record["message"])?,
        _ => return None,
    };
    Some((time, marker))
}

pub(super) fn record_time(record: &Value) -> Option<i64> {
    ["timestamp", "time", "created_at", "startTime"]
        .into_iter()
        .find_map(|key| timestamp(&record[key]))
        .or_else(|| timestamp(&record["message"]["timestamp"]))
}

pub(super) fn timestamp(value: &Value) -> Option<i64> {
    if let Some(value) = value.as_str() {
        return chrono::DateTime::parse_from_rfc3339(value)
            .ok()
            .map(|time| time.timestamp_millis())
            .or_else(|| {
                chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f")
                    .ok()
                    .map(|time| time.and_utc().timestamp_millis())
            });
    }
    let number = value.as_f64()?;
    (number > 0.0).then_some({
        if number < 10_000_000_000.0 {
            (number * 1000.0) as i64
        } else {
            number as i64
        }
    })
}

fn blocks(content: &Value) -> impl Iterator<Item = &Value> {
    content.as_array().into_iter().flatten()
}

fn prompt(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && ![
            "<system-reminder",
            "<environment_context",
            "<user_instructions",
            "<permissions instructions",
            "<collaboration_mode",
            "<session_context",
            "<hook_context",
            "<command-",
            "<local-command",
            "<task-notification",
            "<user-prompt-submit-hook",
            "<hook-output",
            "Caveat:",
            "# AGENTS.md instructions",
        ]
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

fn content_prompt(value: &Value) -> bool {
    value.as_str().is_some_and(prompt)
        || blocks(value).any(|block| {
            matches!(block["type"].as_str(), None | Some("text" | "input_text"))
                && block["text"].as_str().is_some_and(prompt)
        })
}

fn claude<'a>(kind: &str, record: &'a Value) -> Option<Marker<'a>> {
    if record["isSidechain"] == true {
        return None;
    }
    let message = &record["message"];
    let content = &message["content"];
    match kind {
        "user" => {
            let results: Vec<_> = blocks(content)
                .filter(|block| block["type"] == "tool_result")
                .filter_map(|block| block["tool_use_id"].as_str())
                .collect();
            if blocks(content).any(|block| block["type"] == "tool_result") {
                return Some(Marker::Results(results));
            }
            if record["isMeta"] == true || record["isCompactSummary"] == true {
                return None;
            }
            if content
                .as_str()
                .is_some_and(|text| text.starts_with("[Request interrupted"))
                || blocks(content).any(|block| {
                    block["text"]
                        .as_str()
                        .is_some_and(|text| text.starts_with("[Request interrupted"))
                })
            {
                return Some(Marker::End(None));
            }
            content_prompt(content).then_some(Marker::Prompt)
        }
        "assistant" if record["isApiErrorMessage"] == true || message["stop_reason"] == "error" => {
            Some(Marker::End(None))
        }
        "assistant" if record["isMeta"] != true && message["model"] != "<synthetic>" => {
            let tools: Vec<_> = blocks(content)
                .filter(|block| block["type"] == "tool_use")
                .filter_map(|block| block["id"].as_str())
                .collect();
            let final_message = matches!(
                message["stop_reason"].as_str(),
                Some("end_turn" | "stop_sequence" | "max_tokens" | "refusal")
            );
            Some(Marker::Assistant {
                response: message["id"].as_str(),
                tokens: message["usage"]["output_tokens"].as_u64(),
                tools,
                final_message,
                inference: message["stop_reason"].is_null()
                    && (content.is_string()
                        || blocks(content).any(|block| block["type"] == "text")),
            })
        }
        "system" if record["subtype"] == "session_end" => Some(Marker::SessionEnd),
        "system" if record["subtype"] == "turn_duration" => Some(Marker::End(None)),
        "progress" => Some(Marker::Activity),
        _ => None,
    }
}

fn codex<'a>(kind: &str, payload: &'a Value) -> Option<Marker<'a>> {
    let turn = payload["turn_id"].as_str();
    match kind {
        "session_meta" | "turn_context" => Some(Marker::Metadata),
        "event_msg" => match payload["type"].as_str()? {
            "task_started" | "turn_started" => Some(Marker::Start(turn)),
            "task_complete" | "task_aborted" | "turn_complete" | "turn_ended" | "turn_aborted" => {
                Some(Marker::End(turn))
            }
            "user_message" => payload["message"]
                .as_str()
                .is_some_and(prompt)
                .then_some(Marker::Prompt),
            "approval_request"
            | "exec_approval_request"
            | "apply_patch_approval_request"
            | "request_permissions"
            | "request_user_input" => Some(Marker::Approval),
            "approval_response" | "exec_command_begin" | "patch_apply_begin" => {
                Some(Marker::ApprovalResolved)
            }
            "token_count" => {
                let info = &payload["info"];
                let total = info["total_token_usage"]["output_tokens"].as_u64();
                let last = info["last_token_usage"]["output_tokens"].as_u64();
                (total.is_some() || last.is_some()).then_some(Marker::Tokens { total, last })
            }
            "agent_message" | "agent_reasoning" | "exec_command_end" | "patch_apply_end" => {
                Some(Marker::Activity)
            }
            "session_end" | "shutdown_complete" => Some(Marker::SessionEnd),
            _ => None,
        },
        "response_item" => match payload["type"].as_str()? {
            "function_call_output" | "custom_tool_call_output" => Some(Marker::Results(
                payload["call_id"].as_str().into_iter().collect(),
            )),
            "function_call" | "custom_tool_call" | "reasoning" => Some(Marker::Activity),
            "message" if payload["role"] == "assistant" => {
                Some(assistant(payload["phase"] == "final_answer"))
            }
            "message" if payload["role"] == "user" => {
                content_prompt(&payload["content"]).then_some(Marker::Prompt)
            }
            _ => None,
        },
        _ => None,
    }
}

fn kimi<'a>(kind: &str, record: &'a Value) -> Option<Marker<'a>> {
    let message = &record["message"];
    let event = &record["event"];
    let agent = record["agentId"].as_str();
    if agent.is_some_and(|agent| agent != "main") {
        return None;
    }
    match kind {
        "metadata" | "config.update" => Some(Marker::Metadata),
        "turn.prompt" => Some(Marker::Prompt),
        "agent.turn.started" | "turn.started" => Some(Marker::Start(record["turnId"].as_str())),
        "agent.turn.completed"
        | "agent.turn.finished"
        | "agent.turn.ended"
        | "agent.turn.aborted"
        | "turn.completed"
        | "turn.aborted" => Some(Marker::End(record["turnId"].as_str())),
        "llm.request" if record["kind"] != "compaction" => Some(Marker::Activity),
        "agent.message.appended" | "context.append_message"
            if message["role"] == "assistant" || message["message"]["role"] == "assistant" =>
        {
            Some(Marker::Assistant {
                response: message["meta"]["messageId"]
                    .as_str()
                    .or_else(|| message["id"].as_str()),
                tokens: message["meta"]["usage"]["output"]
                    .as_u64()
                    .or_else(|| message["usage"]["output_tokens"].as_u64()),
                tools: Vec::new(),
                final_message: false,
                inference: true,
            })
        }
        "context.append_loop_event" => match event["type"].as_str()? {
            "turn.begin" => Some(Marker::Start(event["turnId"].as_str())),
            "turn.end" | "turn.interrupted" => Some(Marker::End(event["turnId"].as_str())),
            "approval.request" => Some(Marker::Approval),
            "approval.response" => Some(Marker::ApprovalResolved),
            "tool.call" => event["toolCallId"].as_str().map(Marker::Tool),
            "tool.result" => Some(Marker::Results(
                event["toolCallId"].as_str().into_iter().collect(),
            )),
            "step.begin" | "content.part" => Some(Marker::Activity),
            "step.end" => Some(Marker::Assistant {
                response: event["messageId"]
                    .as_str()
                    .or_else(|| event["uuid"].as_str()),
                tokens: event["usage"]["output"].as_u64(),
                tools: Vec::new(),
                final_message: matches!(
                    event["finishReason"].as_str(),
                    Some("stop" | "end_turn" | "error" | "aborted")
                ),
                inference: event["finishReason"]
                    .as_str()
                    .is_none_or(|reason| reason != "tool_calls"),
            }),
            _ => None,
        },
        "session.end" => Some(Marker::SessionEnd),
        _ => None,
    }
}

fn antigravity<'a>(kind: &str, record: &'a Value) -> Option<Marker<'a>> {
    match kind {
        "USER_INPUT" => record["content"]
            .as_str()
            .is_some_and(|text| {
                text.contains("<USER_REQUEST>") || (!text.starts_with('<') && prompt(text))
            })
            .then_some(Marker::Prompt),
        "PLANNER_RESPONSE" => Some(Marker::Assistant {
            response: record["id"].as_str(),
            tokens: record["output_tokens"].as_u64(),
            tools: Vec::new(),
            final_message: false,
            inference: record["tool_calls"].as_array().is_none_or(Vec::is_empty),
        }),
        "CONVERSATION_END" | "SESSION_END" => Some(Marker::SessionEnd),
        "CONTEXT_COMPACTION" => None,
        _ if record["step_index"].is_u64() => Some(Marker::Activity),
        _ => None,
    }
}

fn gemini<'a>(kind: &str, record: &'a Value) -> Option<Marker<'a>> {
    match kind {
        "user" => {
            let content = &record["content"];
            let command = content
                .as_str()
                .is_some_and(|text| text.trim().starts_with(['/', '?', '\\']));
            (!command && content_prompt(content)).then_some(Marker::Prompt)
        }
        "gemini" => Some(Marker::Assistant {
            response: record["id"].as_str(),
            tokens: record["tokens"]["output"]
                .as_u64()
                .or_else(|| record["tokens"]["thoughts"].as_u64()),
            tools: Vec::new(),
            final_message: false,
            inference: record["toolCalls"].as_array().is_none_or(Vec::is_empty),
        }),
        "session_end" => Some(Marker::SessionEnd),
        _ if record["sessionId"].is_string() => Some(Marker::Metadata),
        _ => None,
    }
}

fn copilot<'a>(kind: &str, data: &'a Value) -> Option<Marker<'a>> {
    if data["parentToolCallId"].is_string() {
        return None;
    }
    match kind {
        "session.start" | "session.resume" => Some(Marker::Metadata),
        "user.message" => data["content"]
            .as_str()
            .is_some_and(prompt)
            .then_some(Marker::Prompt),
        "assistant.turn_start" => Some(Marker::Start(data["turnId"].as_str())),
        "assistant.turn_end" | "assistant.turn_abort" => Some(Marker::End(data["turnId"].as_str())),
        "assistant.message" => Some(Marker::Assistant {
            response: data["messageId"].as_str(),
            tokens: None,
            tools: blocks(&data["toolRequests"])
                .filter_map(|tool| tool["toolCallId"].as_str())
                .collect(),
            final_message: false,
            inference: true,
        }),
        "tool.execution_start" => data["toolCallId"].as_str().map(Marker::Tool),
        "tool.execution_complete" => Some(Marker::Results(
            data["toolCallId"].as_str().into_iter().collect(),
        )),
        "session.usage_record" => Some(Marker::Tokens {
            total: None,
            last: data["usage"]["outputTokens"].as_u64(),
        }),
        "session.shutdown" => Some(Marker::SessionEnd),
        _ => None,
    }
}

fn pi<'a>(kind: &str, message: &'a Value) -> Option<Marker<'a>> {
    if kind == "session" {
        return Some(Marker::Metadata);
    }
    if kind != "message" {
        return None;
    }
    match message["role"].as_str()? {
        "user" => content_prompt(&message["content"]).then_some(Marker::Prompt),
        "assistant" => Some(Marker::Assistant {
            response: None,
            tokens: message["usage"]["output"].as_u64(),
            tools: blocks(&message["content"])
                .filter(|block| block["type"] == "toolCall")
                .filter_map(|block| block["id"].as_str())
                .collect(),
            final_message: matches!(
                message["stopReason"].as_str(),
                Some("stop" | "length" | "aborted" | "error")
            ),
            inference: true,
        }),
        "toolResult" => Some(Marker::Results(
            message["toolCallId"].as_str().into_iter().collect(),
        )),
        _ => None,
    }
}

fn assistant(inference: bool) -> Marker<'static> {
    Marker::Assistant {
        response: None,
        tokens: None,
        tools: Vec::new(),
        final_message: false,
        inference,
    }
}
