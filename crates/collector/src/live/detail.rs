use serde_json::Value;
use tokencup_model::Harness;

use super::{claude::model_uses_1m, markers::record_time, Probe};

const CLAUDE_CONTEXT_STANDARD: u64 = 200_000;
const CLAUDE_CONTEXT_EXTENDED: u64 = 1_000_000;

#[derive(Default)]
pub(super) struct Detail {
    context_tokens: Option<u64>,
    context_window: Option<u64>,
    pub(super) claude_extended_context: bool,
    cache_expires_ms: Option<i64>,
    effort: Option<String>,
}

impl Detail {
    pub(super) fn observe(&mut self, harness: Harness, record: &Value) {
        match harness {
            Harness::Claude => self.claude(record),
            Harness::Codex => self.codex(record),
            _ => {}
        }
    }

    fn clear_context(&mut self) {
        self.context_tokens = None;
        self.context_window = None;
    }

    fn claude(&mut self, record: &Value) {
        if record["isSidechain"] == true {
            return;
        }
        let kind = record["type"].as_str();
        let message = &record["message"];
        let usage = &message["usage"];
        self.claude_extended_context = self.claude_extended_context
            || [record, message, usage].into_iter().any(|value| {
                has_context_beta(value)
                    || has_context_beta(&value["metadata"])
                    || has_context_beta(&value["headers"])
            });
        if kind == Some("system") && record["subtype"] == "compact_boundary" {
            self.clear_context();
            self.cache_expires_ms = None;
            return;
        }

        if kind == Some("user") && record["isMeta"] != true && record["isCompactSummary"] != true {
            if let Some(value) = effort(&record["effort"]) {
                self.effort = Some(value);
            }
        }
        if kind != Some("assistant")
            || record["isMeta"] == true
            || record["isApiErrorMessage"] == true
            || message["model"] == "<synthetic>"
        {
            return;
        }

        if let Some(value) = effort(&record["effort"]).or_else(|| effort(&message["effort"])) {
            self.effort = Some(value);
        }
        let read = usage["cache_read_input_tokens"].as_u64();
        let write_total = usage["cache_creation_input_tokens"].as_u64();
        let split = &usage["cache_creation"];
        let write_1h = split["ephemeral_1h_input_tokens"].as_u64();
        let write_5m = split["ephemeral_5m_input_tokens"].as_u64();
        let input = usage["input_tokens"].as_u64();
        // A streaming projection can lack input usage entirely.
        if [input, read, write_total, write_1h, write_5m]
            .iter()
            .all(Option::is_none)
        {
            return;
        }
        let written = write_total.unwrap_or_default().max(
            write_5m
                .unwrap_or_default()
                .saturating_add(write_1h.unwrap_or_default()),
        );
        let tokens = input
            .unwrap_or_default()
            .saturating_add(read.unwrap_or_default())
            .saturating_add(written);
        self.context_tokens = Some(tokens);
        self.claude_extended_context |= tokens > CLAUDE_CONTEXT_STANDARD;
        self.context_window = [message, record, usage]
            .into_iter()
            .find_map(|value| {
                positive(&value["contextWindow"]).or_else(|| positive(&value["context_window"]))
            })
            .or(Some(CLAUDE_CONTEXT_STANDARD));
        self.cache_expires_ms = record_time(record).filter(|_| written > 0).map(|time| {
            time.saturating_add(if write_1h.unwrap_or_default() > 0 {
                3_600_000
            } else {
                300_000
            })
        });
    }

    fn codex(&mut self, record: &Value) {
        let payload = &record["payload"];
        match record["type"].as_str() {
            Some("turn_context") => self.effort = effort(&payload["effort"]),
            Some("compacted") => self.clear_context(),
            Some("event_msg") => match payload["type"].as_str() {
                Some("context_compacted") => self.clear_context(),
                Some("token_count") => {
                    let info = &payload["info"];
                    if let Some(input) = info["last_token_usage"]["input_tokens"].as_u64() {
                        // Codex input already includes the cached portion.
                        self.context_tokens = Some(input);
                        self.context_window = positive(&info["model_context_window"]);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    pub(super) fn fill(&self, probe: &mut Probe) {
        probe.context_tokens = self.context_tokens;
        probe.context_window = self.context_window.map(|window| {
            if probe.harness == Harness::Claude
                && (self.claude_extended_context
                    || probe.model.as_deref().is_some_and(model_uses_1m))
            {
                CLAUDE_CONTEXT_EXTENDED
            } else {
                window
            }
        });
        probe.cache_expires_ms = self.cache_expires_ms;
        probe.reasoning_effort.clone_from(&self.effort);
    }
}

fn has_context_beta(value: &Value) -> bool {
    let Some(fields) = value.as_object() else {
        return false;
    };
    fields.iter().any(|(key, beta)| {
        [
            "beta",
            "betas",
            "anthropic-beta",
            "anthropic_beta",
            "anthropicBeta",
        ]
        .iter()
        .any(|name| key.eq_ignore_ascii_case(name))
            && (context_beta(beta) || beta.as_array().into_iter().flatten().any(context_beta))
    })
}

fn context_beta(value: &Value) -> bool {
    value.as_str().is_some_and(|value| {
        value
            .split(',')
            .map(str::trim)
            .any(|beta| beta == "context-1m" || beta.starts_with("context-1m-"))
    })
}

fn positive(value: &Value) -> Option<u64> {
    value.as_u64().filter(|&number| number > 0)
}

fn effort(value: &Value) -> Option<String> {
    let value = value.as_str()?;
    matches!(
        value,
        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
    )
    .then(|| value.to_owned())
}
