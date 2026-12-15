//! WorkBuddy usage from append-only session transcripts, for both editions.
//!
//! | Edition | Default data directory | Override (parent of projects) |
//! | --- | --- | --- |
//! | China | ~/.workbuddy/projects | WORKBUDDY_CONFIG_DIR, unless its last segment is `.workbuddy-ai` |
//! | Global ("WorkBuddy AI") | ~/.workbuddy-ai/projects | WORKBUDDY_AI_CONFIG_DIR, else WORKBUDDY_CONFIG_DIR ending in `.workbuddy-ai` |
//!
//! The two editions install side by side with the same layout. Override rules follow
//! cc-switch, so both tools read the same folders.
//!
//! Event keys use the record ID and its session ID, the same in both editions (as in
//! cc-switch, whose history Tokencup imports). Session IDs are generated per install,
//! so two editions only share one when a transcript was copied across, and then it is
//! the same usage. Subagent records use the parent session ID. Cursors are per file,
//! so per edition.
//!
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

pub(crate) mod parser;

use crate::codebuddy::parser::sync_transcripts;
use crate::codebuddy::shared::{absolute_root, directory};
use crate::common::home_dir;

use std::path::{Path, PathBuf};

use tokencup_model::{Harness, SyncStats, UsageSink, UsageSource};

const CN_DIR: &str = ".workbuddy";
const GLOBAL_DIR: &str = ".workbuddy-ai";

pub struct WorkBuddySource {
    /// `projects` folders: China edition first, then Global.
    roots: Vec<PathBuf>,
}

impl WorkBuddySource {
    /// Create a source rooted at one configuration directory containing projects.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self::editions(Some(root.into()), None)
    }

    /// Create a source from the China and Global configuration directories.
    pub fn editions(china: Option<PathBuf>, global: Option<PathBuf>) -> Self {
        let mut roots: Vec<PathBuf> = Vec::new();
        for root in [china, global].into_iter().flatten() {
            let projects = absolute_root(root).join("projects");
            if !roots.contains(&projects) {
                roots.push(projects);
            }
        }
        Self { roots }
    }

    pub fn detect() -> Option<Self> {
        let var = |name| std::env::var(name).ok();
        let (china, global) = data_dirs(
            home_dir().as_deref(),
            var("WORKBUDDY_CONFIG_DIR").as_deref(),
            var("WORKBUDDY_AI_CONFIG_DIR").as_deref(),
        );
        let source = Self::editions(china, global);
        source
            .roots
            .iter()
            .any(|path| directory(path))
            .then_some(source)
    }
}

/// China and Global data directories. `WORKBUDDY_AI_CONFIG_DIR` applies to Global only;
/// `WORKBUDDY_CONFIG_DIR` applies to the edition its last segment names (`.workbuddy-ai`
/// is Global, anything else China).
fn data_dirs(
    home: Option<&Path>,
    config: Option<&str>,
    ai: Option<&str>,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let explicit = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    };
    let config = explicit(config);
    let config_is_global = config.as_deref().is_some_and(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(GLOBAL_DIR))
    });
    let (config_china, config_global) = if config_is_global {
        (None, config)
    } else {
        (config, None)
    };
    let china = config_china.or_else(|| home.map(|home| home.join(CN_DIR)));
    let global = explicit(ai)
        .or(config_global)
        .or_else(|| home.map(|home| home.join(GLOBAL_DIR)));
    (china, global)
}

impl UsageSource for WorkBuddySource {
    fn harness(&self) -> Harness {
        Harness::Workbuddy
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        self.roots.clone()
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        for root in &self.roots {
            let edition = sync_transcripts(self.harness(), root, parser::request, sink);
            stats.files_scanned += edition.files_scanned;
            stats.files_changed += edition.files_changed;
            stats.events_inserted += edition.events_inserted;
            stats.sessions_upserted += edition.sessions_upserted;
            stats.errors.extend(edition.errors);
        }
        stats
    }
}

#[cfg(test)]
mod tests;
