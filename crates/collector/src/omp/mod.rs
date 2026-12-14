//! | Default session directory | Native overrides |
//! |---|---|
//! | `~/.omp/agent/sessions` | `PI_CODING_AGENT_SESSION_DIR` (flat), `PI_CONFIG_DIR`, `OMP_PROFILE` / `PI_PROFILE`, `PI_CODING_AGENT_DIR` |
//! | `$XDG_DATA_HOME/omp[/profiles/<profile>]/sessions` | Linux/macOS when that data directory exists and the agent directory is the default |
//!
//! Uses the shared Pi parser with a separate `omp:` ID and cursor namespace.
//!
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod parser;

use std::path::PathBuf;

use tokencup_model::{Harness, SyncStats, UsageSink, UsageSource};

use crate::common::home_dir;
use crate::pi::{session_override, Layout, SessionSource};
pub(crate) use parser::title_slot;

pub struct OmpSource(SessionSource);

impl OmpSource {
    /// Read a session directory with flat or project-directory layout.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self(SessionSource::new(root.into(), Harness::Omp, Layout::Both))
    }

    pub fn detect() -> Option<Self> {
        let source = native_source()?;
        source.root.is_dir().then_some(Self(source))
    }
}

impl UsageSource for OmpSource {
    fn harness(&self) -> Harness {
        Harness::Omp
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.0.root.clone()]
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        self.0.sync(sink)
    }
}

pub(crate) fn native_source() -> Option<SessionSource> {
    let (root, layout) = if let Some(path) = session_override() {
        if !path.is_absolute() {
            return None;
        }
        (path, Layout::Flat)
    } else {
        (native_agent_data_dir()?.join("sessions"), Layout::Projects)
    };
    Some(SessionSource::new(root, Harness::Omp, layout))
}

fn native_agent_data_dir() -> Option<PathBuf> {
    let inherited = std::env::var_os("PI_PROFILE");
    let selected = std::env::var_os("OMP_PROFILE").or_else(|| inherited.clone());
    let profile = parser::profile(selected.as_deref().and_then(|name| name.to_str()))?;
    let config_dir = std::env::var("PI_CONFIG_DIR")
        .ok()
        .filter(|dir| !dir.is_empty());
    let config_dir = config_dir
        .as_deref()
        .unwrap_or(".omp")
        .trim_start_matches(std::path::MAIN_SEPARATOR);
    let root = home_dir()?.join(config_dir);
    let profile_dir = |root: PathBuf, profile: Option<&str>| -> PathBuf {
        profile.map_or_else(|| root.clone(), |name| root.join("profiles").join(name))
    };
    let default_agent = profile_dir(root.clone(), profile).join("agent");
    let inherited_agent = parser::profile(inherited.as_deref().and_then(|name| name.to_str()))
        .flatten()
        .map(|name| root.join("profiles").join(name).join("agent"));
    let agent = if profile.is_none() {
        std::env::var_os("PI_CODING_AGENT_DIR")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .filter(|path| Some(path) != inherited_agent.as_ref())
            .unwrap_or_else(|| default_agent.clone())
    } else {
        default_agent.clone()
    };
    if cfg!(any(target_os = "linux", target_os = "macos")) && agent == default_agent {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|dir| !dir.is_empty()) {
            let data = profile_dir(PathBuf::from(xdg).join("omp"), profile);
            if data.is_dir() {
                return Some(data);
            }
        }
    }
    Some(agent)
}

#[cfg(test)]
mod tests;
