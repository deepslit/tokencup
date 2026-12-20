// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod lineage;
mod parser;
mod project_git;
mod timing;
mod titles;

use std::collections::BTreeSet;
use std::path::{absolute, Component, Path, PathBuf};

use tokencup_model::{
    CaptureBatch, Harness, ModelError, ModelResult, ServiceTier, SyncStats, UsageSink, UsageSource,
};
use walkdir::WalkDir;

use crate::common::{cursor_key, dir_from_env_or_home, line_cursor, read_new_lines};
use parser::State;
use titles::Titles;

pub use lineage::{
    inspect_rollout_lineage, inspect_rollout_lineage_verified, merge_effort_csv,
    VerifiedRolloutLineage,
};
pub use titles::{read_state_db_lineages, title_cursor_keys};

pub struct CodexSource {
    home: PathBuf,
    changed: Option<BTreeSet<PathBuf>>,
}

impl CodexSource {
    /// Create a source rooted at the Codex home directory.
    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn default_allowed_homes() -> Vec<PathBuf> {
        dir_from_env_or_home("CODEX_HOME", ".codex")
            .map(|p| vec![absolute(&p).unwrap_or(p)])
            .unwrap_or_default()
    }

    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            home: absolute(&root).unwrap_or(root),
            changed: None,
        }
    }

    pub fn changed_rollouts(home: &Path, changed: BTreeSet<PathBuf>) -> Self {
        let mut source = Self::new(home);
        source.changed = Some(changed);
        source
    }

    /// Match the relative paths and traversal depths of a full pass.
    pub fn is_rollout(relative: &Path) -> bool {
        let mut parts = relative.components();
        let depth = match parts.next() {
            Some(Component::Normal(root)) if root == "sessions" => 4,
            Some(Component::Normal(root)) if root == "archived_sessions" => 1,
            _ => return false,
        };
        let count = parts.clone().count();
        (1..=depth).contains(&count)
            && relative.extension().is_some_and(|ext| ext == "jsonl")
            && parts.all(|part| matches!(part, Component::Normal(_)))
    }

    pub fn detect() -> Option<Self> {
        let source = Self::new(dir_from_env_or_home("CODEX_HOME", ".codex")?);
        source
            .watch_roots()
            .iter()
            .any(|root| root.is_dir())
            .then_some(source)
    }

    fn other_rollout_path(&self, path: &Path) -> Option<PathBuf> {
        let name = path.file_name()?;
        let date = name.to_str()?.strip_prefix("rollout-")?.get(..10)?;
        let [year, month, day] = date.split('-').collect::<Vec<_>>().try_into().ok()?;
        if year.len() != 4
            || month.len() != 2
            || day.len() != 2
            || ![year, month, day]
                .into_iter()
                .all(|part| part.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        let archived = self.home.join("archived_sessions").join(name);
        if path == archived {
            Some(
                self.home
                    .join("sessions")
                    .join(year)
                    .join(month)
                    .join(day)
                    .join(name),
            )
        } else {
            Some(archived)
        }
    }

    fn sync_file(
        &self,
        path: &Path,
        titles: &Titles,
        sink: &mut dyn UsageSink,
        stats: &mut SyncStats,
    ) -> ModelResult<()> {
        let capture_only = crate::common::capture_only();
        let mut previous = sink.get_cursor(&cursor_key(Harness::Codex, path))?;
        let usage_only = crate::common::usage_only();
        if usage_only
            && !crate::common::tier_scan::needs_parse(Harness::Codex, path, &mut previous, sink)?
        {
            return Ok(());
        }
        let mut moved = false;
        if previous.is_none() && !capture_only && !crate::common::is_parser_replay() {
            if let Some(old_path) = self.other_rollout_path(path) {
                previous = sink.get_cursor(&cursor_key(Harness::Codex, &old_path))?;
                if let Some(cursor) = &mut previous {
                    // An archive move changes the key, not the logical session.
                    // Verify the boundary before using the old path's checkpoint.
                    cursor.mtime_ms = i64::MIN;
                    moved = true;
                }
            }
        }
        // Targeted passes are already paced by the watcher. Applying the
        // document quiet period again can leave a continuously growing log
        // invisible for 15–20 seconds. A title change may widen a targeted
        // pass to all files, so only fast-path the actual changed paths.
        let watched = !moved
            && !capture_only
            && !crate::common::is_parser_replay()
            && self.changed.as_ref().is_some_and(|changed| {
                path.strip_prefix(&self.home)
                    .is_ok_and(|relative| changed.contains(relative))
            });
        let mut read = if watched {
            crate::common::read_watched_lines(Harness::Codex, path, previous.as_ref())
        } else {
            read_new_lines(Harness::Codex, path, previous.as_ref())
        }
        .map_err(|error| ModelError::Io(error.to_string()))?;
        let title_only = !read.reset && read.lines.is_empty();
        if title_only && !titles.has_changes() && !moved {
            if !read.unchanged {
                stats.files_changed += 1;
                sink.set_cursor(line_cursor(read.cursor, read.checkpoint))?;
            }
            return Ok(());
        }
        let mut state = State::default();
        if !read.reset {
            if let Some(json) = &read.cursor.parser_state {
                state = serde_json::from_str(json)
                    .map_err(|_| ModelError::Parse("invalid Codex cursor state".into()))?;
            }
        }
        let fallback = path.file_stem().and_then(|name| name.to_str());
        if title_only {
            let mut changed = !read.unchanged;
            if let Some(mut session) = state.session(path, fallback) {
                let session_id = session.session_id.clone();
                if moved || titles.changed(&session_id) {
                    if let Some(title) = titles.get(&session_id) {
                        session.title = Some(title.to_owned());
                    }
                    sink.upsert_session(session)?;
                    let mut lin = state.lineage(fallback);
                    if let Some(db_lin) = titles.lineage(&session_id) {
                        lineage::merge_lineage(&mut lin, db_lin);
                    }
                    if !lin.is_empty() {
                        sink.record_session_lineage(Harness::Codex, &session_id, lin)?;
                    }
                    stats.sessions_upserted += 1;
                    changed = true;
                }
            }
            stats.files_changed += usize::from(changed);
            if !read.unchanged {
                sink.set_cursor(line_cursor(read.cursor, read.checkpoint))?;
            }
            return Ok(());
        }
        stats.files_changed += 1;
        if !capture_only
            && !usage_only
            && !read.reset
            && previous.is_some()
            && !state.lineage_extracted
        {
            if let Some(expected_id) = state.session_id(fallback).map(str::to_owned) {
                if let VerifiedRolloutLineage::Matched(head) = inspect_rollout_lineage_verified(
                    path,
                    std::slice::from_ref(&self.home),
                    &expected_id,
                ) {
                    state.apply_head_lineage(fallback, head);
                }
            }
        }
        if !capture_only {
            // Older timeline state is repaired by the versioned replay.
            state.turns.observe_lines(Harness::Codex, &read.lines);
        }
        let mut capture = CaptureBatch {
            reset: read.reset && previous.is_some(),
            ..CaptureBatch::default()
        };
        let mut events = state.parse(read.lines, fallback, &mut capture);
        if usage_only {
            // Usage replay 1 only adds missing markers. Other rows are current.
            events.retain(|event| ServiceTier::split(&event.model).1.is_some());
        }
        read.cursor.parser_state = Some(
            serde_json::to_string(&state)
                .map_err(|_| ModelError::Parse("could not encode Codex cursor state".into()))?,
        );
        if let Some(mut session) = (!capture_only)
            .then(|| state.session(path, fallback))
            .flatten()
        {
            let session_id = session.session_id.clone();
            if let Some(title) = titles.get(&session_id) {
                session.title = Some(title.to_owned());
            }
            sink.upsert_session(session)?;
            let mut lin = state.lineage(fallback);
            if let Some(db_lin) = titles.lineage(&session_id) {
                lineage::merge_lineage(&mut lin, db_lin);
            }
            if !lin.is_empty() {
                sink.record_session_lineage(Harness::Codex, &session_id, lin)?;
            }
            sink.record_turns(Harness::Codex, &session_id, state.turns.totals())?;
            stats.sessions_upserted += 1;
        }
        if !events.is_empty() {
            stats.events_inserted += sink.insert_events(events)?;
        }
        let cursor = line_cursor(read.cursor, read.checkpoint);
        if let Some(session_id) = state.session_id(fallback).filter(|_| !capture.is_empty()) {
            return sink.commit_capture(cursor, Harness::Codex, session_id, "", capture);
        }
        sink.set_cursor(cursor)
    }

    fn collect_file(
        &self,
        path: &Path,
        titles: &Titles,
        sink: &mut dyn UsageSink,
        stats: &mut SyncStats,
    ) {
        stats.files_scanned += 1;
        if let Err(error) = self.sync_file(path, titles, sink, stats) {
            stats.errors.push(format!("{}: {error}", path.display()));
        }
    }

    fn collect_changed(
        &self,
        changed: &BTreeSet<PathBuf>,
        titles: &Titles,
        sink: &mut dyn UsageSink,
        stats: &mut SyncStats,
    ) {
        for relative in changed {
            if crate::common::cancelled() {
                break;
            }
            // Match WalkDir's no-symlinks policy for the file and its ancestors.
            if !Self::is_rollout(relative)
                || !relative
                    .ancestors()
                    .skip(1)
                    .take_while(|path| !path.as_os_str().is_empty())
                    .all(|path| {
                        self.home
                            .join(path)
                            .symlink_metadata()
                            .is_ok_and(|m| m.is_dir())
                    })
            {
                continue;
            }
            let path = self.home.join(relative);
            if path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
                self.collect_file(&path, titles, sink, stats);
            }
        }
    }
}

impl UsageSource for CodexSource {
    fn harness(&self) -> Harness {
        Harness::Codex
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![
            self.home.join("sessions"),
            self.home.join("archived_sessions"),
        ]
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        if !self.home.is_dir() {
            return stats;
        }
        let titles = if crate::common::capture_only() || crate::common::usage_only() {
            Titles::default()
        } else {
            Titles::read(&self.home, sink, &mut stats)
        };
        let title_errors = stats.errors.len();
        if let Some(changed) = self.changed.as_ref().filter(|_| !titles.has_changes()) {
            self.collect_changed(changed, &titles, sink, &mut stats);
        } else {
            for (directory, depth) in [("archived_sessions", 1), ("sessions", 4)] {
                let root = self.home.join(directory);
                if !root.is_dir() {
                    continue;
                }
                for entry in WalkDir::new(root)
                    .follow_root_links(false)
                    .max_depth(depth)
                    .sort_by_file_name()
                {
                    if crate::common::cancelled() {
                        break;
                    }
                    match entry {
                        Ok(entry)
                            if entry.file_type().is_file()
                                && entry.path().extension().is_some_and(|ext| ext == "jsonl") =>
                        {
                            self.collect_file(entry.path(), &titles, sink, &mut stats);
                        }
                        Ok(_) => {}
                        Err(error) => stats.errors.push(error.to_string()),
                    }
                }
            }
        }
        // An unchanged rollout may still need a title after a partial pass.
        // Persist the metadata watermarks only after the rollout writes succeed.
        if stats.errors.len() == title_errors {
            if let Err(error) = titles.commit(sink) {
                stats.errors.push(error.to_string());
            }
        }
        stats
    }
}

#[cfg(test)]
mod tests;
