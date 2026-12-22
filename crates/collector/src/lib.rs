//! tokencup-collector — incremental, idempotent parsers for harness session
//! logs. One [`tokencup_model::UsageSource`] implementation per harness.
//!
//! Module ownership (so tasks can run in parallel):
//! * `common`, `project`   — maintainer (shared reader, path helpers, project-root grouping)
//! * `claude`, `codex`     — task B3
//! * `antigravity`, `kimi` — task B4
//! * `copilot`, `gemini`, `opencode`, `zcode` — task B10
//! * `codebuddy`, `codebuddy_ide`, `grokbuild`, `qoder`, `workbuddy` — task B11
//! * `dsh`, `mcode`, `omp`, `pi` — task B12

pub mod antigravity;
mod capture;
pub mod claude;
pub mod codebuddy;
pub mod codebuddy_ide;
pub mod codex;
pub mod common;
pub mod copilot;
pub mod dsh;
pub mod gemini;
pub mod grokbuild;
pub mod history;
pub mod kimi;
pub mod live;
pub mod mcode;
pub mod omp;
pub mod opencode;
pub mod pi;
pub mod project;
pub mod qoder;
pub mod remote;
pub mod workbuddy;
pub mod zcode;

use tokencup_model::{Harness, UsageSource};

/// Versions shipped before scoped replay. Keep these fixed for migration.
pub fn legacy_parser_version(harness: Harness) -> u32 {
    match harness {
        Harness::Codex => 4,
        Harness::Claude | Harness::Copilot | Harness::Gemini | Harness::Kimi => 3,
        Harness::Antigravity
        | Harness::Codebuddy
        | Harness::Dsh
        | Harness::Grokbuild
        | Harness::Opencode
        | Harness::Pi
        | Harness::Qoder
        | Harness::Workbuddy => 2,
        Harness::Unknown => 0,
        _ => 1,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplayScope {
    Usage,
    Capture,
}

impl ReplayScope {
    pub const ALL: [Self; 2] = [Self::Usage, Self::Capture];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::Capture => "capture",
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct ReplayVersions {
    pub usage: u32,
    pub capture: u32,
}

impl ReplayVersions {
    pub const fn version(self, scope: ReplayScope) -> u32 {
        match scope {
            ReplayScope::Usage => self.usage,
            ReplayScope::Capture => self.capture,
        }
    }
}

/// Bump only the changed scope, at most once per release. Describe the scope
/// and the measured replay cost in that release's notes.
pub fn replay_versions(harness: Harness) -> ReplayVersions {
    match harness {
        // Usage 1: mark requests made under a Fast or Ultrafast setting. Only
        // rollouts that contain such a setting are parsed again.
        Harness::Codex => ReplayVersions {
            usage: 1,
            capture: 0,
        },
        // Usage 1 (0.1.3): take the provider model from turn.ended model steps
        // instead of the alias in usage.record (Kimi Code 2.x). Only wires with
        // model steps are parsed again.
        Harness::Kimi => ReplayVersions {
            usage: 1,
            capture: 0,
        },
        // Usage 1 (0.1.3): split the 1-hour cache write out of cacheWrite. Only
        // sessions that contain one are parsed again.
        Harness::Pi => ReplayVersions {
            usage: 1,
            capture: 0,
        },
        // Usage 1 (0.1.4): leave out the steps a forked conversation copied from
        // its parent, and remove the rows already stored for them. Every
        // conversation is read again.
        Harness::Antigravity => ReplayVersions {
            usage: 1,
            capture: 0,
        },
        // Usage 1: mark requests by their served tier or the tier setting. Only
        // sessions that name a tier are parsed again.
        // Usage 2 (0.1.3): split the 1-hour cache write and count a repeated
        // response once. Every session is parsed again.
        Harness::Omp => ReplayVersions {
            usage: 2,
            capture: 0,
        },
        // Usage 1 (0.1.4): requests of subagent sessions belong to the top-level
        // session. The one database is read again; child session rows left without
        // usage are removed when the replay ends.
        Harness::Zcode => ReplayVersions {
            usage: 1,
            capture: 0,
        },
        _ => ReplayVersions::default(),
    }
}

/// Whether a usage replay also removes stored requests of the sessions it read that
/// the parser no longer produces, such as a repeated response counted twice before.
/// Only for harnesses whose replay reads a session completely before it publishes it:
/// one log file per session, or Antigravity, which waits for a conversation's native
/// database read to finish.
pub fn replay_prunes_usage(harness: Harness) -> bool {
    matches!(harness, Harness::Omp | Harness::Antigravity)
}

/// Whether a finished usage replay removes this tool's session rows that no stored
/// request (detail or daily rollup) refers to any more, such as subagent sessions whose
/// requests moved to their parent.
pub fn replay_drops_empty_sessions(harness: Harness) -> bool {
    harness == Harness::Zcode
}

fn add<S: UsageSource + 'static>(sources: &mut Vec<Box<dyn UsageSource>>, source: Option<S>) {
    if let Some(source) = source {
        sources.push(Box::new(source));
    }
}

/// Whether the tool left any files on this machine. Some sources are registered before
/// their folder exists, so that a tool installed later is noticed.
pub fn is_present(source: &dyn UsageSource) -> bool {
    source.watch_roots().iter().any(|root| root.exists())
}

/// All sources detected on this machine, for the app shell to register.
/// One line per source; keep this list sorted by module name.
pub fn default_sources() -> Vec<Box<dyn UsageSource>> {
    let mut sources: Vec<Box<dyn UsageSource>> = Vec::new();
    add(&mut sources, antigravity::AntigravitySource::detect());
    add(&mut sources, claude::ClaudeSource::detect());
    add(&mut sources, codebuddy::CodeBuddySource::detect());
    add(&mut sources, codebuddy_ide::CodeBuddyIdeSource::detect());
    add(&mut sources, codex::CodexSource::detect());
    add(&mut sources, copilot::CopilotSource::detect());
    add(&mut sources, dsh::DshSource::detect());
    add(&mut sources, gemini::GeminiSource::detect());
    add(&mut sources, grokbuild::GrokBuildSource::detect());
    add(&mut sources, kimi::KimiSource::detect());
    add(&mut sources, mcode::McodeSource::detect());
    add(&mut sources, omp::OmpSource::detect());
    add(&mut sources, opencode::OpenCodeSource::detect());
    add(&mut sources, pi::PiSource::detect());
    add(&mut sources, qoder::QoderSource::detect());
    add(&mut sources, workbuddy::WorkBuddySource::detect());
    add(&mut sources, zcode::ZCodeSource::detect());
    sources
}
