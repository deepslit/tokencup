use super::Source;
use base64::{prelude::BASE64_URL_SAFE_NO_PAD, Engine};
use serde::Deserialize;
use serde_json::{value::RawValue, Value};
use sha2::{Digest, Sha256};
use tokencup_model::{Harness, ServiceTier, TokenCounts, UsageEvent};
use uuid::Uuid;

// Skip resource attributes, log bodies and unrelated events. A Codex export
// can contain hundreds of stream events for a single billable response.
#[derive(Deserialize)]
struct Export<'a> {
    #[serde(rename = "resourceLogs", borrow)]
    resources: Vec<Resource<'a>>,
}
#[derive(Deserialize)]
struct Resource<'a> {
    #[serde(rename = "scopeLogs", borrow)]
    scopes: Vec<Scope<'a>>,
}
#[derive(Deserialize)]
struct Scope<'a> {
    #[serde(rename = "logRecords", borrow)]
    records: Vec<&'a RawValue>,
}

pub(super) fn decode(source: Source, bytes: &[u8], now: i64) -> Option<Vec<UsageEvent>> {
    let payload: Export<'_> = serde_json::from_slice(bytes).ok()?;
    let marker = match source {
        Source::Claude => "api_request",
        Source::Codex => "response.completed",
    };
    let mut events = Vec::new();
    for resource in payload.resources {
        for scope in resource.scopes {
            for record in scope.records {
                if !record.get().contains(marker) {
                    continue;
                }
                let record: Value = serde_json::from_str(record.get()).ok()?;
                if let Some(event) = parse(source, &record, now) {
                    if events.len() == 128 {
                        return None;
                    }
                    events.push(event);
                }
            }
        }
    }
    Some(events)
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn parse(source: Source, record: &Value, now: i64) -> Option<UsageEvent> {
    let attrs = record.get("attributes")?.as_array()?;
    if attrs.len() > 160 {
        return None;
    }
    let get = |key: &str| attrs.iter().find(|a| a["key"] == key).map(|a| &a["value"]);
    let text = |k| get(k)?.get("stringValue")?.as_str();
    let model = text("model")?;
    if model.is_empty()
        || model.len() > 128
        || !model
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/_.:-[]".contains(&c))
    {
        return None;
    }
    let count = |key| match get(key) {
        None => Some(0),
        Some(v) => {
            number(v.get("intValue").or_else(|| v.get("stringValue"))?).filter(|&n| n <= 10_000_000)
        }
    };
    let (id, harness, session_id, ts_ms, tokens, tier, is_subagent) = match source {
        Source::Codex => {
            // Both SSE and WebSocket transports report completed responses here.
            // Per-request counters only. Ignore warmup frames and tool_token_count.
            if text("event.name")? != "codex.sse_event"
                || text("event.kind")? != "response.completed"
            {
                return None;
            }
            let session = Uuid::parse_str(text("conversation.id")?).ok()?.to_string();
            // Codex 0.177 sets timeUnixNano to zero and omits the request ID.
            // Preserve the original observation timestamp across exporter retries.
            let stamp = ["timeUnixNano", "observedTimeUnixNano"]
                .iter()
                .find_map(|key| number(record.get(*key)?).filter(|n| *n > 0))
                .or_else(|| {
                    chrono::DateTime::parse_from_rfc3339(text("event.timestamp")?)
                        .ok()?
                        .timestamp_nanos_opt()?
                        .try_into()
                        .ok()
                })?;
            let ts_ms = i64::try_from(stamp / 1_000_000).ok()?;
            get("input_token_count")?;
            get("output_token_count")?;
            let input = count("input_token_count")?;
            let cache_read = count("cached_token_count")?.min(input);
            let cache_write = count("cache_write_token_count")?.min(input - cache_read);
            let output = count("output_token_count")?;
            let tokens = TokenCounts {
                input: input - cache_read - cache_write,
                output,
                cache_read,
                cache_write,
                cache_write_1h: 0,
                reasoning: count("reasoning_token_count")?.min(output),
            };
            let key =
                format!("{session}/{stamp}/{model}/{input}/{output}/{cache_read}/{cache_write}");
            let id = format!(
                "codex-otel:{}",
                BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(key.as_bytes()))
            );
            (id, Harness::Codex, session, ts_ms, tokens, None, false)
        }
        Source::Claude => {
            if text("event.name")? != "api_request" || get("request_status").is_some() {
                return None;
            }
            // Exclude quota probes, validation requests and interactive background work.
            let source = text("query_source")?;
            if source != "sdk" && !source.starts_with("agent:") {
                return None;
            }
            let session_id = Uuid::parse_str(text("session.id")?).ok()?.to_string();
            let request = text("request_id")
                .filter(|id| !id.is_empty())
                .or_else(|| text("client_request_id"))?;
            if request.is_empty()
                || request.len() > 128
                || !request
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
            {
                return None;
            }
            let ts_ms = i64::try_from(number(record.get("timeUnixNano")?)? / 1_000_000).ok()?;
            let cache_write_1h = count("cache_creation_1h_tokens")?;
            let tokens = TokenCounts {
                input: count("input_tokens")?,
                output: count("output_tokens")?,
                cache_read: count("cache_read_tokens")?,
                cache_write: count("cache_creation_tokens")?.checked_sub(cache_write_1h)?,
                cache_write_1h,
                reasoning: 0,
            };
            let speed = match text("speed") {
                Some("normal") => Some(ServiceTier::Standard),
                Some(speed) => ServiceTier::claude_speed(speed),
                None => None,
            };
            let id = format!(
                "claude-otel:{}",
                BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(request.as_bytes()))
            );
            (
                id,
                Harness::Claude,
                session_id,
                ts_ms,
                tokens,
                speed,
                source.starts_with("agent:"),
            )
        }
    };
    if tokens.total() == 0 || ts_ms.abs_diff(now) > 3_600_000 {
        return None;
    }
    Some(UsageEvent {
        id,
        harness,
        session_id,
        model: ServiceTier::qualify(model.to_owned(), tier),
        ts_ms,
        tokens,
        cwd: None,
        project_id: None,
        git_branch: None,
        cost_usd: None,
        latency_ms: None,
        ttft_ms: None,
        timing_estimated: true,
        tool_calls: 0,
        tool_names: Vec::new(),
        is_error: false,
        capture: Default::default(),
        is_subagent,
    })
}
