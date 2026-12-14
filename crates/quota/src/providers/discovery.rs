use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use tokencup_model::Harness;

use super::harness_config::ConfigFile;
use super::{CcSwitch, Entry, ProviderSources};
use crate::antigravity::gemini_identity;
use crate::net::{read_jsonc, text};

type ConfigKey = (Harness, bool, PathBuf);

#[derive(Default)]
pub(super) struct Discovery {
    harnesses: Mutex<BTreeMap<ConfigKey, CachedEntries>>,
    cc_switch: Mutex<CachedEntries>,
}

#[derive(Default)]
struct CachedEntries {
    stamps: Option<Vec<Option<FileStamp>>>,
    entries: Vec<Entry>,
}

#[derive(PartialEq, Eq)]
pub(super) struct FileStamp {
    modified: SystemTime,
    length: u64,
}

impl FileStamp {
    pub(super) fn read(path: &Path) -> Option<Self> {
        let metadata = path.metadata().ok()?;
        metadata.is_file().then_some(Self {
            modified: metadata.modified().ok()?,
            length: metadata.len(),
        })
    }
}

impl ProviderSources {
    /// Local Gemini CLI inputs for detecting the selected Google login.
    pub fn gemini_account_paths(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.gemini_settings.iter().flat_map(|settings| {
            settings.parent().into_iter().flat_map(move |home| {
                std::iter::once(settings.clone()).chain(gemini_identity::paths(home))
            })
        })
    }

    pub fn gemini_account_key(&self) -> io::Result<Option<String>> {
        let Some(settings) = &self.gemini_settings else {
            return Ok(None);
        };
        if read_jsonc(settings).is_some_and(|doc| {
            text(&doc["security"]["auth"]["selectedType"])
                .is_some_and(|auth| auth != "oauth-personal")
        }) {
            return Ok(None);
        }
        settings
            .parent()
            .map_or(Ok(None), gemini_identity::account_key)
    }

    pub fn discovery_paths(&self, read_cc_switch: bool) -> Vec<PathBuf> {
        let mut paths = config_paths(&self.config_files());
        if read_cc_switch {
            if let Some(db) = &self.cc_switch_db {
                paths.extend(cc_switch_paths(db));
            }
        }
        paths
    }

    /// Rebuild only when a source file is created, updated, or removed.
    pub fn refresh_discovery(&self, read_cc_switch: bool) -> bool {
        let harness_changed = self.refresh_harnesses(ConfigFile::entries);
        let cc_switch_changed = read_cc_switch
            && self.cc_switch_db.as_ref().is_some_and(|db| {
                let mut cache = self
                    .discovery
                    .cc_switch
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                refresh(&mut cache, &cc_switch_paths(db), || {
                    CcSwitch::new(db.clone()).entries()
                })
            });
        harness_changed || cc_switch_changed
    }

    fn refresh_harnesses(&self, mut read: impl FnMut(&ConfigFile) -> Vec<Entry>) -> bool {
        let mut caches = self
            .discovery
            .harnesses
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut previous = std::mem::take(&mut *caches);
        let mut changed = false;
        for file in self.config_files() {
            let key = (file.app, !file.primary, file.path.clone());
            let mut cache = previous.remove(&key).unwrap_or_default();
            let paths = config_paths(std::slice::from_ref(&file));
            changed |= refresh(&mut cache, &paths, || read(&file));
            caches.insert(key, cache);
        }
        changed || !previous.is_empty()
    }

    pub(super) fn discovered_entries(&self, read_cc_switch: bool) -> Vec<Entry> {
        let harnesses = self
            .discovery
            .harnesses
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut entries = if read_cc_switch {
            self.discovery
                .cc_switch
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entries
                .clone()
        } else {
            Vec::new()
        };
        let local_entries = || harnesses.values().flat_map(|cache| &cache.entries);
        // An effective user config is more authoritative than cc-switch's saved selection.
        for entry in &mut entries {
            if local_entries().any(|local| local.active && local.app == entry.app) {
                entry.active = false;
            }
        }
        entries.extend(local_entries().cloned());
        entries
    }

    fn config_files(&self) -> Vec<ConfigFile> {
        self.claude_settings
            .iter()
            .enumerate()
            .map(|(index, path)| (Harness::Claude, path, index == 0))
            .chain(
                [
                    (Harness::Codex, &self.codex_config),
                    (Harness::Gemini, &self.gemini_settings),
                    (Harness::Kimi, &self.kimi_config),
                    (Harness::Qoder, &self.qoder_settings),
                    (Harness::Codebuddy, &self.codebuddy_settings),
                ]
                .into_iter()
                .filter_map(|(app, path)| Some((app, path.as_ref()?, true))),
            )
            .map(|(app, path, primary)| ConfigFile {
                app,
                path: path.clone(),
                primary,
            })
            .collect()
    }
}

fn config_paths(files: &[ConfigFile]) -> Vec<PathBuf> {
    files
        .iter()
        .flat_map(|file| std::iter::once(file.path.clone()).chain(file.dotenv_path()))
        .collect()
}

pub(super) fn cc_switch_paths(db: &Path) -> [PathBuf; 2] {
    let mut wal = OsString::from(db);
    wal.push("-wal");
    [db.to_owned(), wal.into()]
}

fn refresh(
    cache: &mut CachedEntries,
    paths: &[PathBuf],
    read: impl FnOnce() -> Vec<Entry>,
) -> bool {
    let stamp = || {
        paths
            .iter()
            .map(|path| FileStamp::read(path))
            .collect::<Vec<_>>()
    };
    let before = stamp();
    if cache.stamps.as_ref() == Some(&before) {
        return false;
    }
    let entries = read();
    if stamp() != before {
        // A concurrent writer changed the source during this pass. Retain the prior
        // metadata until the next change notification or explicit refresh.
        return false;
    }
    cache.stamps = Some(before);
    cache.entries = entries;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn re_reads_only_the_configuration_source_whose_input_changed() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude.json");
        let other_claude = dir.path().join("secondary.json");
        let gemini = dir.path().join("gemini.json");
        let sources = ProviderSources {
            claude_settings: vec![claude, other_claude.clone()],
            gemini_settings: Some(gemini.clone()),
            ..ProviderSources::default()
        };
        let mut reads = Vec::new();
        let mut refresh = || {
            reads.clear();
            sources.refresh_harnesses(|file| {
                reads.push((file.app, file.primary));
                file.entries()
            });
            reads.clone()
        };
        assert_eq!(refresh().len(), 3);
        assert!(refresh().is_empty());

        std::fs::write(&other_claude, "{}").unwrap();
        assert_eq!(refresh(), [(Harness::Claude, false)]);
        std::fs::write(gemini.with_file_name(".env"), "# synthetic").unwrap();
        assert_eq!(refresh(), [(Harness::Gemini, true)]);
        std::fs::remove_file(&other_claude).unwrap();
        assert_eq!(refresh(), [(Harness::Claude, false)]);
        assert!(refresh().is_empty());
    }
}
