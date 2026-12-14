//! CodeBuddy usage from append-only session transcripts.
//!
//! | Default data directory | Override |
//! | --- | --- |
//! | ~/.codebuddy/projects | CODEBUDDY_CONFIG_DIR (parent of projects) |
//!
//! Event keys use the native session, message and step. Records without a step
//! use the native session and record ID.
//!
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

pub(crate) mod parser;
pub(crate) mod shared;

use std::path::PathBuf;

use tokencup_model::{Harness, SyncStats, UsageSink, UsageSource};

use parser::sync_transcripts;
use shared::{absolute_root, data_home, directory};

pub struct CodeBuddySource {
    projects: PathBuf,
}

impl CodeBuddySource {
    /// Create a source rooted at the configuration directory containing projects.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            projects: absolute_root(root).join("projects"),
        }
    }

    pub fn detect() -> Option<Self> {
        let source = Self::new(data_home("CODEBUDDY_CONFIG_DIR", ".codebuddy")?);
        directory(&source.projects).then_some(source)
    }
}

impl UsageSource for CodeBuddySource {
    fn harness(&self) -> Harness {
        Harness::Codebuddy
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
