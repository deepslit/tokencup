//! WorkBuddy usage from append-only session transcripts.
//!
//! | Default data directory | Override |
//! | --- | --- |
//! | ~/.workbuddy/projects | WORKBUDDY_CONFIG_DIR (parent of projects) |
//!
//! Event keys use the record ID and its session ID. Subagent records use the
//! parent session ID.
//!
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

pub(crate) mod parser;

use crate::codebuddy::parser::sync_transcripts;
use crate::codebuddy::shared::{absolute_root, data_home, directory};

use std::path::PathBuf;

use tokencup_model::{Harness, SyncStats, UsageSink, UsageSource};

pub struct WorkBuddySource {
    projects: PathBuf,
}

impl WorkBuddySource {
    /// Create a source rooted at the configuration directory containing projects.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            projects: absolute_root(root).join("projects"),
        }
    }

    pub fn detect() -> Option<Self> {
        let source = Self::new(data_home("WORKBUDDY_CONFIG_DIR", ".workbuddy")?);
        directory(&source.projects).then_some(source)
    }
}

impl UsageSource for WorkBuddySource {
    fn harness(&self) -> Harness {
        Harness::Workbuddy
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.projects.clone()]
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        sync_transcripts(self.harness(), &self.projects, parser::request, sink)
    }
}

#[cfg(test)]
mod tests;
