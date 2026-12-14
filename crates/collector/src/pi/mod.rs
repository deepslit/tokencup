//! | Default session directory | Native overrides, in precedence order |
//! |---|---|
//! | `~/.pi/agent/sessions` | `PI_CODING_AGENT_SESSION_DIR`, `sessionDir` in the agent's `settings.json`, `PI_CODING_AGENT_DIR/sessions` |
//!
//! IDs combine the entry kind, timestamp and native entry ID. Pi copies those
//! fields into forks. Legacy entries use a canonical JSON fingerprint instead.
//!
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

pub(crate) mod parser;

use std::collections::HashSet;
use std::fs;
use std::path::{absolute, Path, PathBuf};

use serde::Deserialize;
use tokencup_model::{
    Harness, ModelError, ModelResult, ServiceTier, SyncStats, UsageSink, UsageSource,
};
use walkdir::{DirEntry, WalkDir};

use crate::common::{cursor_key, fnv1a64, home_dir, line_cursor, read_new_lines};
use parser::State;

pub struct PiSource(SessionSource);

impl PiSource {
    /// Read a session directory with flat or project-directory layout.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self(SessionSource::new(root.into(), Harness::Pi, Layout::Both))
    }

    pub fn detect() -> Option<Self> {
        let source = native_source()?;
        source.root.is_dir().then_some(Self(source))
    }
}

impl UsageSource for PiSource {
    fn harness(&self) -> Harness {
        Harness::Pi
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.0.root.clone()]
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        self.0.sync(sink)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Layout {
    Flat,
    Projects,
    Both,
}

pub(crate) fn session_override() -> Option<PathBuf> {
    std::env::var_os("PI_CODING_AGENT_SESSION_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

fn global_path(path: &Path) -> Option<PathBuf> {
    let path = if let Ok(suffix) = path.strip_prefix("~") {
        home_dir()?.join(suffix)
    } else {
        path.to_path_buf()
    };
    path.is_absolute().then_some(path)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    session_dir: Option<String>,
}

pub(crate) fn native_source() -> Option<SessionSource> {
    let (root, layout) = if let Some(path) = session_override() {
        (global_path(&path)?, Layout::Flat)
    } else {
        let agent = match std::env::var_os("PI_CODING_AGENT_DIR").filter(|dir| !dir.is_empty()) {
            Some(path) => global_path(Path::new(&path))?,
            None => home_dir()?.join(".pi/agent"),
        };
        let settings = agent.join("settings.json");
        let read_settings = || -> Option<Settings> {
            let text = crate::common::read_small_text(&settings).ok()?;
            json5::from_str(&text).ok()
        };
        match read_settings().and_then(|s| s.session_dir.filter(|dir| !dir.is_empty())) {
            Some(dir) => (global_path(Path::new(&dir))?, Layout::Flat),
            None => (agent.join("sessions"), Layout::Projects),
        }
    };
    Some(SessionSource::new(root, Harness::Pi, layout))
}

/// Primary Pi and Oh My Pi transcripts for local prompt analysis.
pub fn primary_transcripts() -> Vec<(Harness, PathBuf)> {
    let pi = native_source().filter(|source| source.root.is_dir());
    let omp = crate::omp::native_source().filter(|source| source.root.is_dir());
    let shared = pi.as_ref().zip(omp.as_ref()).is_some_and(|(pi, omp)| {
        fs::canonicalize(&pi.root)
            .ok()
            .zip(fs::canonicalize(&omp.root).ok())
            .is_some_and(|(pi, omp)| pi == omp)
    });
    [pi, omp]
        .into_iter()
        .flatten()
        .flat_map(|source| {
            let harness = source.harness;
            source
                .primary_entries(shared)
                .filter_map(move |entry| Some((harness, entry.ok()?.into_path())))
        })
        .collect()
}

pub(crate) struct SessionSource {
    pub(crate) root: PathBuf,
    harness: Harness,
    layout: Layout,
}

impl SessionSource {
    pub(crate) fn new(root: PathBuf, harness: Harness, layout: Layout) -> Self {
        Self {
            root: absolute(&root).unwrap_or(root),
            harness,
            layout,
        }
    }

    pub(crate) fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        if !self.root.is_dir() {
            return stats;
        }
        let other = match self.harness {
            Harness::Pi => crate::omp::native_source(),
            _ => native_source(),
        };
        let shared = other.is_some_and(|other| {
            let root = fs::canonicalize(&self.root).ok();
            let other = fs::canonicalize(other.root).ok();
            root.is_some() && root == other
        });
        self.sync_root(sink, &mut stats, shared);
        stats
    }

    fn primary_entries(&self, shared: bool) -> impl Iterator<Item = walkdir::Result<DirEntry>> {
        let layout = self.layout;
        let harness = self.harness;
        WalkDir::new(&self.root)
            .follow_root_links(false)
            .min_depth(1)
            .max_depth(match layout {
                Layout::Flat => 1,
                _ => 2,
            })
            .sort_by_file_name()
            .into_iter()
            .filter_entry(is_session_entry)
            .filter(move |entry| {
                entry.as_ref().map_or(true, |entry| {
                    is_jsonl(entry)
                        && (!matches!(layout, Layout::Projects) || entry.depth() == 2)
                        && (!shared
                            || crate::omp::title_slot(entry.path()).is_some()
                                == (harness == Harness::Omp))
                })
            })
    }

    fn sync_root(&self, sink: &mut dyn UsageSink, stats: &mut SyncStats, shared: bool) {
        let mut files = Vec::new();
        for entry in self.primary_entries(shared) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    stats.errors.push(error.to_string());
                    continue;
                }
            };
            let path = entry.into_path();
            let children = path.with_extension("");
            files.push((path, false));
            if children.is_dir() {
                for child in WalkDir::new(&children)
                    .follow_root_links(false)
                    .min_depth(1)
                    .sort_by_file_name()
                    .into_iter()
                    .filter_entry(is_session_entry)
                {
                    match child {
                        Ok(child) if is_jsonl(&child) => {
                            let is_subagent = !child
                                .path()
                                .ancestors()
                                .take_while(|p| *p != children)
                                .any(|p| p.file_name().is_some_and(|n| n == "forks"));
                            files.push((child.into_path(), is_subagent));
                        }
                        Ok(_) => {}
                        Err(error) => stats.errors.push(error.to_string()),
                    }
                }
            }
        }
        let paths: HashSet<_> = files.iter().map(|(path, _)| path.clone()).collect();
        for (path, subagent) in files {
            if crate::common::cancelled() {
                break;
            }
            stats.files_scanned += 1;
            if let Err(error) = self.sync_file(&path, subagent, &paths, sink, stats) {
                stats.errors.push(format!("{}: {error}", path.display()));
            }
        }
    }

    fn sync_file(
        &self,
        path: &Path,
        subagent: bool,
        paths: &HashSet<PathBuf>,
        sink: &mut dyn UsageSink,
        stats: &mut SyncStats,
    ) -> ModelResult<()> {
        let mut previous = sink.get_cursor(&cursor_key(self.harness, path))?;
        let usage_only = crate::common::usage_only();
        if usage_only
            && !crate::common::tier_scan::needs_parse(self.harness, path, &mut previous, sink)?
        {
            return Ok(());
        }
        let backfill =
            !subagent && !usage_only && crate::live::Timeline::needs_backfill(previous.as_ref());
        let mut read = read_new_lines(self.harness, path, previous.as_ref())
            .map_err(|error| ModelError::Io(error.to_string()))?;
        // Same-size rewrites can change data before the shared reader's tail window.
        if let Some(previous) = previous.as_ref().filter(|cursor| {
            !read.unchanged
                && read.cursor.byte_offset == cursor.byte_offset
                && read.cursor.mtime_ms != cursor.mtime_ms
        }) {
            if read.checkpoint.observed_len == previous.byte_offset {
                read = read_new_lines(self.harness, path, None)
                    .map_err(|error| ModelError::Io(error.to_string()))?;
            }
        }
        if read.unchanged && !backfill {
            return Ok(());
        }
        stats.files_changed += 1;
        let mut state: State = read
            .cursor
            .parser_state
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| ModelError::Parse("invalid Pi session cursor".into()))?
            .unwrap_or_default();
        if self.harness == Harness::Omp {
            let slot_revision = crate::omp::title_slot(path).map(|line| fnv1a64(line.as_bytes()));
            if read.cursor.parser_state.is_some() && slot_revision != state.slot_revision {
                read = read_new_lines(self.harness, path, None)
                    .map_err(|error| ModelError::Io(error.to_string()))?;
                state = State::default();
            }
            state.slot_revision = slot_revision;
        }
        let mut capture = tokencup_model::CaptureBatch {
            reset: read.reset && previous.is_some(),
            ..Default::default()
        };
        let mut events = state.parse(self.harness, path, subagent, paths, &read, &mut capture);
        if usage_only {
            // Usage replay 1 only adds missing tiers. Other rows are current.
            events.retain(|event| ServiceTier::split(&event.model).1.is_some());
        }
        if !subagent && !usage_only {
            state
                .turns
                .update(self.harness, path, backfill, &read)
                .map_err(|error| ModelError::Io(error.to_string()))?;
        }
        let session = state.session(self.harness, path, read.cursor.mtime_ms);
        let session_id = session.as_ref().map(|session| session.session_id.clone());
        if let Some(session) = session {
            let id = session.session_id.clone();
            sink.upsert_session(session)?;
            if !subagent {
                sink.record_turns(self.harness, &id, state.turns.totals())?;
            }
            stats.sessions_upserted += 1;
        }
        if !events.is_empty() {
            stats.events_inserted += sink.insert_events(events)?;
        }
        read.cursor.parser_state = Some(
            serde_json::to_string(&state)
                .map_err(|_| ModelError::Parse("could not save Pi session cursor".into()))?,
        );
        let cursor = line_cursor(read.cursor, read.checkpoint);
        if let Some(session) = session_id.as_deref().filter(|_| !capture.is_empty()) {
            sink.commit_capture(cursor, self.harness, session, "", capture)
        } else {
            sink.set_cursor(cursor)
        }
    }
}

fn is_session_entry(entry: &DirEntry) -> bool {
    entry.file_name() != "subagent-artifacts"
}

fn is_jsonl(entry: &DirEntry) -> bool {
    entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext == "jsonl")
}

#[cfg(test)]
mod tests;
