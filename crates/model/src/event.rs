//! Raw facts produced by collectors: one [`UsageEvent`] per model response,
//! one [`SessionMeta`] per harness session.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{ErrorKind, Harness};

/// Token counts for one request (or an aggregate of requests).
///
/// Semantics are normalized by the collector so that the four buckets are
/// **disjoint**: `input` never includes cache reads/writes (Codex/Gemini report
/// input *including* cache reads — collectors must subtract them).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TokenCounts {
    /// Fresh (non-cached) input tokens.
    #[ts(type = "number")]
    pub input: u64,
    /// Output tokens, including reasoning tokens.
    #[ts(type = "number")]
    pub output: u64,
    /// Input tokens served from prompt cache.
    #[ts(type = "number")]
    pub cache_read: u64,
    /// Tokens written to prompt cache (5-minute TTL or unspecified).
    #[ts(type = "number")]
    pub cache_write: u64,
    /// Tokens written to prompt cache with 1-hour TTL (priced 1.6x of 5m write).
    #[ts(type = "number")]
    pub cache_write_1h: u64,
    /// Reasoning tokens, informational subset of `output` when reported.
    #[ts(type = "number")]
    pub reasoning: u64,
}

impl TokenCounts {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write + self.cache_write_1h
    }

    pub fn add(&mut self, o: &TokenCounts) {
        self.input += o.input;
        self.output += o.output;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
        self.cache_write_1h += o.cache_write_1h;
        self.reasoning += o.reasoning;
    }

    /// cache_read / (input + cache_read + cache writes); 0 when no input.
    pub fn cache_hit_rate(&self) -> f64 {
        let denom = self.input + self.cache_read + self.cache_write + self.cache_write_1h;
        if denom == 0 {
            0.0
        } else {
            self.cache_read as f64 / denom as f64
        }
    }
}

/// One model response observed in a harness log (or via a future proxy).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UsageEvent {
    /// Globally unique, **stable across re-parses** dedup key,
    /// e.g. `claude:msg_01ABC`, `codex:<thread>:<turn>:<n>`.
    pub id: String,
    pub harness: Harness,
    /// Harness-native session / thread / conversation id.
    pub session_id: String,
    /// Absolute working directory of the session, if known (normalized,
    /// forward slashes, no trailing slash). Preserved during project resolution.
    pub cwd: Option<String>,
    /// Stable project identity assigned by the store.
    pub project_id: Option<String>,
    pub git_branch: Option<String>,
    /// Exact billing key. The vendor model id can carry a terminal service tier marker (see API-CONTRACT.md).
    pub model: String,
    /// When the response completed (epoch ms).
    #[ts(type = "number")]
    pub ts_ms: i64,
    pub tokens: TokenCounts,
    /// Cost in USD. Collectors leave this `None`; the pricing step fills it.
    pub cost_usd: Option<f64>,
    /// Request start -> last byte, if derivable.
    #[ts(type = "number | null")]
    pub latency_ms: Option<i64>,
    /// Request start -> first output token, if derivable.
    #[ts(type = "number | null")]
    pub ttft_ms: Option<i64>,
    /// True when timings come from timestamp estimation rather than measurement.
    pub timing_estimated: bool,
    /// Number of tool calls requested in this response.
    pub tool_calls: u32,
    /// Names of tools called in this response (deduped), for "most used tool" stats.
    pub tool_names: Vec<String>,
    /// True when the response was an API error / aborted turn.
    pub is_error: bool,
    /// Local analytics metadata. The frontend receives it through RequestRow.
    #[ts(skip)]
    #[serde(default, skip_serializing_if = "RequestCapture::is_empty")]
    pub capture: RequestCapture,
    /// True when produced by a sub-agent / workflow worker rather than the main thread.
    pub is_subagent: bool,
}

/// Details added by the capture parser. Older and imported requests may lack them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestCapture {
    pub observed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<ErrorKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl RequestCapture {
    pub fn observed() -> Self {
        Self {
            observed: true,
            ..Self::default()
        }
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl TokenCounts {
    pub fn context(&self) -> u64 {
        self.input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
            .saturating_add(self.cache_write_1h)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Completed,
    Interrupted,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedTurn {
    pub id: String,
    pub started_ms: i64,
    pub ended_ms: i64,
    pub prompts: u32,
    pub prompt_chars: u64,
    pub generation_ms: u64,
    pub tool_ms: u64,
    pub other_ms: u64,
    pub model_calls: u32,
    pub tool_calls: u32,
    pub outcome: TurnOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedTool {
    pub id: String,
    pub turn_id: Option<String>,
    pub name: String,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    pub success: Option<bool>,
    pub command: Option<String>,
    pub edits: Vec<CapturedEdit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedEdit {
    pub path: String,
    pub extension: Option<String>,
    pub added: u64,
    pub removed: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionFactKind {
    Compaction,
    SubagentSpawn,
    Resume,
    Fork,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedSessionFact {
    pub id: String,
    pub ts_ms: i64,
    pub kind: SessionFactKind,
    pub duration_ms: Option<u64>,
    pub trigger: Option<String>,
}

#[derive(Debug, Default)]
pub struct CaptureBatch {
    pub turns: Vec<CapturedTurn>,
    pub tools: Vec<CapturedTool>,
    pub facts: Vec<CapturedSessionFact>,
    /// Tool/turn/fact keys that disappeared from the next replayed prefix.
    pub reset: bool,
}

impl CaptureBatch {
    pub fn is_empty(&self) -> bool {
        !self.reset && self.turns.is_empty() && self.tools.is_empty() && self.facts.is_empty()
    }
}

/// One harness session (Claude session, Codex thread, Antigravity conversation…).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SessionMeta {
    pub harness: Harness,
    pub session_id: String,
    pub cwd: Option<String>,
    /// Stable project identity assigned by the store.
    pub project_id: Option<String>,
    pub git_branch: Option<String>,
    /// Human-readable title (first user prompt / summary), truncated to 120 chars.
    pub title: Option<String>,
    #[ts(type = "number")]
    pub started_ms: i64,
    #[ts(type = "number")]
    pub last_active_ms: i64,
    /// Log file this session was read from (for debugging / "open in folder").
    pub source_path: Option<String>,
}

/// Incremental-read cursor for one log file. Owned by the store, handed to
/// collectors through [`crate::UsageSink`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileCursor {
    /// Key: `<harness>:<absolute path>`.
    pub key: String,
    /// Byte offset up to which the file has been fully consumed.
    pub byte_offset: u64,
    /// File mtime at last read (epoch ms).
    pub mtime_ms: i64,
    /// Hash of the 4 KiB before `byte_offset`, to detect rewrites/truncation.
    pub tail_fingerprint: u64,
    /// Opaque parser state (JSON) for formats that need context across reads
    /// (e.g. Codex cumulative token totals, current model, cwd).
    pub parser_state: Option<String>,
}

/// Classification of a session within a multi-agent harness such as Codex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SessionKind {
    /// Top-level user-initiated conversation.
    Main,
    /// Spawned subagent / worker thread.
    Subagent,
    /// System Guardian / approval review thread.
    Guardian,
}

impl SessionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Subagent => "subagent",
            Self::Guardian => "guardian",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "main" => Some(Self::Main),
            "subagent" => Some(Self::Subagent),
            "guardian" => Some(Self::Guardian),
            _ => None,
        }
    }
}

/// Verifiable parent-child attribution, role, kind, and effort metadata for one session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLineage {
    pub parent_session_id: Option<String>,
    /// Optional parent tool-call id (e.g. Gemini `subagentMetadata.parentCallId`)
    /// verified against parent spawn claims to reject conflicting attributions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_call_id: Option<String>,
    pub agent_role: Option<String>,
    pub agent_path: Option<String>,
    pub session_kind: Option<SessionKind>,
    pub effort: Option<String>,
}

impl SessionLineage {
    pub fn is_empty(&self) -> bool {
        self.parent_session_id.is_none()
            && self.parent_call_id.is_none()
            && self.agent_role.is_none()
            && self.agent_path.is_none()
            && self.session_kind.is_none()
            && self.effort.is_none()
    }
}

/// Same-session sub-agent attribution for one already-recorded [`UsageEvent`].
/// Never duplicates events or charges: links an existing `event_id` to its verified
/// sub-agent identity within the parent `session_id` (e.g. Claude `subagents/`,
/// Kimi `agents/<id>/wire.jsonl`, ZCode rolled-in subagent sessions).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventAgentAttribution {
    pub event_id: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_path: Option<String>,
}

/// Verifiable parent tool-call claim (`call_id -> child_session_id`), e.g. Gemini CLI
/// `toolCalls[].{id, agentId}`, used to reject conflicting child attributions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnClaim {
    pub call_id: String,
    pub child_session_id: String,
}
