//! Tokencup shared data model — the single source of truth for the
//! backend <-> frontend contract.
//!
//! * Rust crates depend on these types directly.
//! * TypeScript types are generated with `ts-rs` into
//!   `packages/contract/src/generated/` by running `pnpm contract`
//!   (= `cargo test -p tokencup-model export_bindings`).
//!
//! Conventions (keep them, the frontend relies on them):
//! * Timestamps are **unix epoch milliseconds** (`i64`, exported as `number`).
//! * Money is **USD** as `f64`.
//! * Token counts are `u64`, exported as `number`.
//! * Enums serialize as `snake_case` strings.
//! * Struct fields serialize as `camelCase`.
//!
//! Changing anything in this crate is a contract change: update
//! `docs/API-CONTRACT.md` and regenerate the bindings in the same commit.

pub mod analytics;
pub mod devices;
pub mod dto;
pub mod event;
pub mod git;
pub mod updates;
pub use updates::*;
pub mod prices;
pub mod quota;
pub mod service_tier;
pub mod sink;

pub use analytics::*;
pub use devices::*;
pub use dto::*;
pub use event::*;
pub use git::*;
pub use prices::*;
pub use quota::*;
pub use service_tier::ServiceTier;
pub use sink::*;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Which coding harness (agent CLI / IDE) produced the usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Harness {
    /// Claude Code (`~/.claude/projects/**.jsonl`)
    Claude,
    /// OpenAI Codex CLI / app (`~/.codex/sessions/**/rollout-*.jsonl`)
    Codex,
    /// Google Antigravity (`~/.gemini/antigravity*/brain/**`)
    Antigravity,
    /// Kimi Code (`~/.kimi-code/sessions/**/wire.jsonl`)
    Kimi,
    /// Gemini CLI (`~/.gemini/tmp/<hash>/chats/session-*.json[l]`)
    Gemini,
    /// OpenCode (`~/.local/share/opencode/opencode.db`)
    Opencode,
    /// GitHub Copilot CLI (`session.usage_record` events)
    Copilot,
    /// Qoder (Anthropic-shaped transcripts)
    Qoder,
    /// ZCode (`~/.zcode/cli/db/db.sqlite`, `model_usage`)
    Zcode,
    /// CodeBuddy Code CLI transcripts
    Codebuddy,
    /// CodeBuddy IDE and its JetBrains / VS Code plugins
    CodebuddyIde,
    /// WorkBuddy (`<data dir>/projects/<cwd>/<session>.jsonl`)
    Workbuddy,
    /// Grok Build / Grok CLI (`~/.grok/{sessions,archived_sessions}/**/updates.jsonl`)
    Grokbuild,
    /// MCode (token-usage projection, read-only)
    Mcode,
    /// Pi coding agent (pi.dev, Pi session JSONL)
    Pi,
    /// Oh My Pi (omp.sh, Pi-format session JSONL)
    Omp,
    /// DeepSeek Harness (`$DSH_HOME/sessions/**/session.v4.jsonl.zstd`)
    Dsh,
    /// Anything we cannot attribute yet.
    Unknown,
}

impl Harness {
    pub const ALL: [Harness; 18] = [
        Harness::Claude,
        Harness::Codex,
        Harness::Antigravity,
        Harness::Kimi,
        Harness::Gemini,
        Harness::Opencode,
        Harness::Copilot,
        Harness::Qoder,
        Harness::Zcode,
        Harness::Codebuddy,
        Harness::CodebuddyIde,
        Harness::Workbuddy,
        Harness::Grokbuild,
        Harness::Mcode,
        Harness::Pi,
        Harness::Omp,
        Harness::Dsh,
        Harness::Unknown,
    ];

    /// Stable id (same as the serde value).
    pub fn as_str(self) -> &'static str {
        match self {
            Harness::Claude => "claude",
            Harness::Codex => "codex",
            Harness::Antigravity => "antigravity",
            Harness::Kimi => "kimi",
            Harness::Gemini => "gemini",
            Harness::Opencode => "opencode",
            Harness::Copilot => "copilot",
            Harness::Qoder => "qoder",
            Harness::Zcode => "zcode",
            Harness::Codebuddy => "codebuddy",
            Harness::CodebuddyIde => "codebuddy_ide",
            Harness::Workbuddy => "workbuddy",
            Harness::Grokbuild => "grokbuild",
            Harness::Mcode => "mcode",
            Harness::Pi => "pi",
            Harness::Omp => "omp",
            Harness::Dsh => "dsh",
            Harness::Unknown => "unknown",
        }
    }

    /// Product name for UI labels.
    pub fn display_name(self) -> &'static str {
        match self {
            Harness::Claude => "Claude Code",
            Harness::Codex => "Codex",
            Harness::Antigravity => "Antigravity",
            Harness::Kimi => "Kimi Code",
            Harness::Gemini => "Gemini CLI",
            Harness::Opencode => "OpenCode",
            Harness::Copilot => "Copilot CLI",
            Harness::Qoder => "Qoder",
            Harness::Zcode => "ZCode",
            Harness::Codebuddy => "CodeBuddy Code",
            Harness::CodebuddyIde => "CodeBuddy IDE",
            Harness::Workbuddy => "WorkBuddy",
            Harness::Grokbuild => "Grok Build",
            Harness::Mcode => "MCode",
            Harness::Pi => "Pi",
            Harness::Omp => "Oh My Pi",
            Harness::Dsh => "DeepSeek Harness",
            Harness::Unknown => "Unknown",
        }
    }

    pub fn parse(s: &str) -> Harness {
        match s {
            "claude" => Harness::Claude,
            "codex" => Harness::Codex,
            "antigravity" | "agy" => Harness::Antigravity,
            "kimi" => Harness::Kimi,
            "gemini" => Harness::Gemini,
            "opencode" => Harness::Opencode,
            "copilot" => Harness::Copilot,
            "qoder" => Harness::Qoder,
            "zcode" => Harness::Zcode,
            "codebuddy" => Harness::Codebuddy,
            "codebuddy_ide" => Harness::CodebuddyIde,
            "workbuddy" => Harness::Workbuddy,
            "grokbuild" | "grok" => Harness::Grokbuild,
            "mcode" => Harness::Mcode,
            "pi" => Harness::Pi,
            "omp" => Harness::Omp,
            "dsh" => Harness::Dsh,
            _ => Harness::Unknown,
        }
    }
}

/// Inclusive-exclusive time range `[fromMs, toMs)` in epoch ms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TimeRange {
    #[ts(type = "number")]
    pub from_ms: i64,
    #[ts(type = "number")]
    pub to_ms: i64,
}

/// Common error type crossing crate boundaries. Crates may keep their own
/// richer errors internally and convert at the edge.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("io: {0}")]
    Io(String),
    #[error("parse: {0}")]
    Parse(String),
    #[error("storage: {0}")]
    Storage(String),
    #[error("network: {0}")]
    Network(String),
    #[error("not configured: {0}")]
    NotConfigured(String),
}

pub type ModelResult<T> = Result<T, ModelError>;

#[cfg(test)]
mod export_bindings {
    //! `cargo test -p tokencup-model export_bindings` regenerates every TS file.
    //! ts-rs already emits one test per `#[ts(export)]` type; this module only
    //! gives the command a stable name filter.
    #[test]
    fn export_bindings_marker() {}

    #[test]
    fn harness_ids_round_trip() {
        for h in super::Harness::ALL {
            assert_eq!(super::Harness::parse(h.as_str()), h);
            let json = serde_json::to_string(&h).unwrap();
            assert_eq!(json, format!("\"{}\"", h.as_str()));
        }
    }
}
