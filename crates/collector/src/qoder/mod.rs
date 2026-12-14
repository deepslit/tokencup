//! Qoder usage from native transcripts for both editions.
//!
//! | Edition | Default data directory | Override (parent of projects) |
//! | --- | --- | --- |
//! | Global | ~/.qoder/projects | QODER_CONFIG_DIR |
//! | China | ~/.qoder-cn/projects | QODERCN_CONFIG_DIR |
//!
//! Event IDs are qoder:<edition>:<message ID, request ID or transcript UUID>.
//! The edition namespace separates independent installs. The request ID is shared
//! across copies retained in forks and subagent transcripts.
//!
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod parser;

use std::path::PathBuf;

use tokencup_model::{Harness, SyncStats, UsageSink, UsageSource};

use crate::codebuddy::shared::{absolute_root, directory};
use crate::common::dir_from_env_or_home;

pub struct QoderSource {
    global: Option<PathBuf>,
    china: Option<PathBuf>,
}

impl QoderSource {
    /// Create a source from the global configuration directory containing projects.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            global: Some(absolute_root(root)),
            china: None,
        }
    }

    pub fn detect() -> Option<Self> {
        let source = Self {
            global: dir_from_env_or_home("QODER_CONFIG_DIR", ".qoder").map(absolute_root),
            china: dir_from_env_or_home("QODERCN_CONFIG_DIR", ".qoder-cn").map(absolute_root),
        };
        source
            .watch_roots()
            .iter()
            .any(|path| directory(path))
            .then_some(source)
    }

    /// Transcript roots with the edition prefixes used in stored session IDs.
    pub fn edition_roots(&self) -> impl Iterator<Item = (&'static str, PathBuf)> + '_ {
        [("global", &self.global), ("cn", &self.china)]
            .into_iter()
            .filter_map(|(edition, root)| Some((edition, root.as_ref()?.join("projects"))))
    }
}

impl UsageSource for QoderSource {
    fn harness(&self) -> Harness {
        Harness::Qoder
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        self.global
            .iter()
            .chain(self.china.iter())
            .map(|root| root.join("projects"))
            .collect()
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        for (edition, root) in [("global", &self.global), ("cn", &self.china)] {
            if let Some(root) = root {
                parser::sync_root(edition, root, sink, &mut stats);
            }
        }
        stats
    }
}

#[cfg(test)]
mod tests;
