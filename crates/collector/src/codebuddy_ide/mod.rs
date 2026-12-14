//! CodeBuddy IDE and editor plugins share a per-conversation JSON index.
//!
//! | OS | Default data directory | Override |
//! | --- | --- | --- |
//! | Windows | ~/AppData/Local/CodeBuddyExtension/Data | None |
//! | macOS | ~/Library/Application Support/CodeBuddyExtension/Data | None |
//! | Other | ~/.local/share/CodeBuddyExtension/Data | None |
//!
//! Event IDs use the plugin's request ID (shared across mirrored stores).
//! Each completed turn contributes its aggregate counters once.
//!
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod parser;

use std::path::{Path, PathBuf};

use tokencup_model::{Harness, SyncStats, UsageSink, UsageSource};

use crate::codebuddy::shared::{absolute_root, directory};
use crate::common::home_dir;

pub struct CodeBuddyIdeSource {
    root: PathBuf,
}

impl CodeBuddyIdeSource {
    /// Create a source rooted at the CodeBuddyExtension Data directory.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: absolute_root(root),
        }
    }

    pub fn detect() -> Option<Self> {
        let root = data_root_for(&home_dir()?, std::env::consts::OS);
        directory(&root).then(|| Self::new(root))
    }
}

fn data_root_for(home: &Path, os: &str) -> PathBuf {
    let base = match os {
        "windows" => "AppData/Local",
        "macos" => "Library/Application Support",
        _ => ".local/share",
    };
    home.join(base).join("CodeBuddyExtension/Data")
}

impl UsageSource for CodeBuddyIdeSource {
    fn harness(&self) -> Harness {
        Harness::CodebuddyIde
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.root.clone()]
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        parser::sync_root(&self.root, sink)
    }
}

#[cfg(test)]
mod tests;
