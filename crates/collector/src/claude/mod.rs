// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod parser;

use std::collections::{BTreeSet, HashMap};
use std::path::{absolute, Path, PathBuf};
use std::time::Instant;

use serde_json::value::RawValue;
use tokencup_model::{
    CaptureBatch, FileCursor, Harness, ModelError, ModelResult, SyncStats, UsageSink, UsageSource,
};

use crate::common::{
    claude_checkpoint_matches, cursor_key, dir_from_env_or_home, line_cursor, read_new_lines,
    read_watched_lines, record, remember_claude_checkpoint, truncate_title, Revision,
};
use parser::{Names, State};

pub(crate) use parser::title_from_content;

/// Whether a saved transcript parser state predates collection of native names.
pub fn cursor_needs_names_backfill(cursor: &FileCursor) -> bool {
    cursor.byte_offset > 0
        && cursor
            .parser_state
            .as_deref()
            .is_some_and(|json| !json.contains("\"names\":{"))
}

pub struct ClaudeSource {
    projects: PathBuf,
    changed: Option<BTreeSet<PathBuf>>,
}

/// Storage used by watched tails. The regular sink remains compatible with
/// complete JSON cursors, including parser replay and standalone collectors.
pub trait IndexedSink: UsageSink {
    fn compact_cursor(&self, key: &str) -> ModelResult<Option<FileCursor>>;
    fn response(&self, key: &str, id: &str) -> ModelResult<Option<Box<RawValue>>>;
    fn commit_indexed(&mut self, checkpoint: IndexedCheckpoint) -> ModelResult<()>;
}

pub struct IndexedCheckpoint {
    pub cursor: FileCursor,
    pub responses: HashMap<String, Box<RawValue>>,
    pub reset: bool,
    pub capture: Option<TranscriptCapture>,
}

pub struct TranscriptCapture {
    pub session_id: String,
    pub source_id: String,
    pub batch: CaptureBatch,
}

enum Sink<'a> {
    Plain(&'a mut dyn UsageSink),
    Indexed(&'a mut dyn IndexedSink),
}

impl Sink<'_> {
    fn usage(&mut self) -> &mut dyn UsageSink {
        match self {
            Self::Plain(sink) => *sink,
            Self::Indexed(sink) => *sink,
        }
    }

    fn cursor(&self, key: &str) -> ModelResult<Option<FileCursor>> {
        match self {
            Self::Plain(sink) => sink.get_cursor(key),
            Self::Indexed(sink) => sink.compact_cursor(key),
        }
    }

    fn commit(&mut self, update: IndexedCheckpoint) -> ModelResult<()> {
        match self {
            Self::Indexed(sink) => sink.commit_indexed(update),
            Self::Plain(sink) => match update.capture {
                Some(capture) => sink.commit_capture(
                    update.cursor,
                    Harness::Claude,
                    &capture.session_id,
                    &capture.source_id,
                    capture.batch,
                ),
                None => sink.set_cursor(update.cursor),
            },
        }
    }
}

impl ClaudeSource {
    /// Create a source rooted at the Claude config directory, which contains `projects/`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            projects: absolute(&root).unwrap_or(root).join("projects"),
            changed: None,
        }
    }

    /// A watch pass over paths relative to the registered projects root.
    /// Keep cursor keys in the same spelling as a full traversal.
    pub fn changed_transcripts(projects: PathBuf, changed: BTreeSet<PathBuf>) -> Self {
        Self {
            projects: absolute(&projects).unwrap_or(projects),
            changed: Some(changed),
        }
    }

    pub fn is_transcript(relative: &Path) -> bool {
        Self::transcript_parts(relative).is_some()
    }

    fn transcript_parts(relative: &Path) -> Option<(Vec<&std::ffi::OsStr>, Option<&str>)> {
        if relative.extension().is_none_or(|ext| ext != "jsonl") {
            return None;
        }
        let mut parts = Vec::new();
        for component in relative.components() {
            match component {
                std::path::Component::Normal(part) => parts.push(part),
                _ => return None,
            }
        }
        let parent = match parts.as_slice() {
            [_, _] => None,
            [_, parent, subagents, .., _] if *subagents == "subagents" => parent.to_str(),
            _ => return None,
        };
        Some((parts, parent))
    }

    pub fn detect() -> Option<Self> {
        let source = Self::new(dir_from_env_or_home("CLAUDE_CONFIG_DIR", ".claude")?);
        source.projects.is_dir().then_some(source)
    }

    pub fn sync_indexed(&self, sink: &mut dyn IndexedSink) -> SyncStats {
        self.sync_files(Sink::Indexed(sink))
    }

    fn sync_file(
        &self,
        path: &Path,
        parent: Option<&str>,
        sink: &mut Sink<'_>,
        stats: &mut SyncStats,
    ) -> ModelResult<()> {
        if crate::common::capture_only() {
            return self.replay_capture_file(path, parent, sink.usage(), stats);
        }
        // Windows directory entries can retain the old length while a
        // running session holds its log open. Stat the path before skipping.
        let started = Instant::now();
        let revision = Revision::read(path).ok();
        record(|t| t.metadata += started.elapsed());
        if revision.is_some_and(|revision| claude_checkpoint_matches(path, revision)) {
            return Ok(());
        }
        let key = cursor_key(Harness::Claude, path);
        let started = Instant::now();
        let previous = sink.cursor(&key)?;
        record(|t| t.cursors += started.elapsed());
        let backfill = parent.is_none() && crate::live::Timeline::needs_backfill(previous.as_ref());
        let names_backfill = previous.as_ref().is_some_and(cursor_needs_names_backfill);
        if !backfill && !names_backfill {
            if let Some(revision) = revision.filter(|_| {
                previous.as_ref().is_some_and(|cursor| {
                    checkpoint_revision(revision, crate::common::observed_len(cursor), cursor)
                        .is_some()
                })
            }) {
                remember_claude_checkpoint(path, revision);
                return Ok(());
            }
        }
        let mut read = if self.changed.is_some() {
            read_watched_lines(Harness::Claude, path, previous.as_ref())
        } else {
            read_new_lines(Harness::Claude, path, previous.as_ref())
        }
        .map_err(|error| ModelError::Io(error.to_string()))?;
        let complete = checkpoint_revision(revision, read.checkpoint.observed_len, &read.cursor);
        if read.unchanged && !backfill && !names_backfill {
            if let Some(revision) = complete {
                remember_claude_checkpoint(path, revision);
            }
            return Ok(());
        }
        stats.files_changed += usize::from(
            read.reset || read.cursor.byte_offset > previous.as_ref().map_or(0, |c| c.byte_offset),
        );
        if read.lines.is_empty() && !read.reset && !backfill && !names_backfill {
            sink.commit(IndexedCheckpoint {
                cursor: line_cursor(read.cursor, read.checkpoint),
                responses: HashMap::new(),
                reset: false,
                capture: None,
            })?;
            if let Some(revision) = complete {
                remember_claude_checkpoint(path, revision);
            }
            return Ok(());
        }
        let parsing = Instant::now();
        let mut state = State::default();
        if !read.reset {
            if let Some(json) = &read.cursor.parser_state {
                state = serde_json::from_str(json)
                    .map_err(|_| ModelError::Parse("invalid Claude cursor state".into()))?;
            }
        }
        let fallback = parent.or_else(|| path.file_stem().and_then(|name| name.to_str()));
        let parent_with_main = parent.filter(|parent| {
            path.strip_prefix(&self.projects)
                .ok()
                .and_then(|relative| relative.components().next())
                .is_some_and(|project| {
                    self.projects
                        .join(project)
                        .join(format!("{parent}.jsonl"))
                        .symlink_metadata()
                        .is_ok_and(|meta| meta.is_file())
                })
        });
        let id = state.session_id(fallback);
        let shared = parent_with_main.is_some() && parent_with_main == id;
        let previous_title = (read.unchanged && !backfill)
            .then(|| state.display_title().filter(|_| !shared).map(str::to_owned));
        if state.names.is_none() {
            // Fresh replay cursors get their names from the same lines as the timing parser.
            state.names = Some(
                match previous
                    .as_ref()
                    .filter(|cursor| cursor.byte_offset > 0 && !read.reset && !shared)
                {
                    Some(cursor) => Names::backfill(path, cursor.byte_offset, id)
                        .map_err(|error| ModelError::Io(error.to_string()))?,
                    None => Names::default(),
                },
            );
        }
        let previous_totals = state.turns.totals();
        if parent.is_none() {
            state
                .turns
                .update(Harness::Claude, path, backfill, &read)
                .map_err(|error| ModelError::Io(error.to_string()))?;
        }
        let mut capture = CaptureBatch {
            reset: read.reset && previous.is_some(),
            ..CaptureBatch::default()
        };
        let events = state
            .parse(
                read.lines,
                fallback,
                parent.is_some(),
                &mut capture,
                |id| match &*sink {
                    Sink::Indexed(sink) if !read.reset => sink.response(&key, id).map_err(|_| {
                        serde_json::Error::io(std::io::Error::other(
                            "Claude response lookup failed",
                        ))
                    }),
                    _ => Ok(None),
                },
            )
            .map_err(|_| ModelError::Parse("invalid Claude response state".into()))?;
        let responses = if matches!(sink, Sink::Indexed(_)) {
            state.take_responses()
        } else {
            HashMap::new()
        };
        read.cursor.parser_state = Some(
            serde_json::to_string(&state)
                .map_err(|_| ModelError::Parse("could not encode Claude cursor state".into()))?,
        );
        record(|t| t.parse += parsing.elapsed());
        if let Some(session) = state
            .session(path, fallback, parent_with_main)
            .filter(|session| {
                previous_title
                    .as_ref()
                    .is_none_or(|title| title != &session.title)
            })
        {
            let session_id = session.session_id.clone();
            sink.usage().upsert_session(session)?;
            if parent.is_none()
                && (backfill || read.reset || state.turns.totals() != previous_totals)
            {
                sink.usage()
                    .record_turns(Harness::Claude, &session_id, state.turns.totals())?;
            }
            stats.sessions_upserted += 1;
        }
        if !events.is_empty() {
            let attributions = if parent.is_some() {
                let agent_id = state.agent_id().map(str::to_owned).or_else(|| {
                    path.file_stem()
                        .and_then(|name| name.to_str())
                        .map(str::to_owned)
                });
                let agent_role = read_subagent_meta_role(path);
                let agent_path = relative_subagent_path(path);
                agent_id.map(|aid| {
                    let mut by_session: HashMap<
                        String,
                        Vec<tokencup_model::EventAgentAttribution>,
                    > = HashMap::new();
                    for ev in &events {
                        by_session.entry(ev.session_id.clone()).or_default().push(
                            tokencup_model::EventAgentAttribution {
                                event_id: ev.id.clone(),
                                agent_id: aid.clone(),
                                parent_agent_id: None,
                                agent_role: agent_role.clone(),
                                agent_path: agent_path.clone(),
                            },
                        );
                    }
                    by_session
                })
            } else {
                None
            };
            stats.events_inserted += sink.usage().insert_events(events)?;
            if let Some(by_session) = attributions {
                for (sid, attrs) in by_session {
                    sink.usage()
                        .record_event_agents(Harness::Claude, &sid, attrs)?;
                }
            }
        }
        let cursor = line_cursor(read.cursor, read.checkpoint);
        let capture = state
            .session_id(fallback)
            .filter(|_| !capture.is_empty())
            .map(|session_id| {
                let source_id = parent
                    .and_then(|_| path.file_stem()?.to_str())
                    .unwrap_or("");
                TranscriptCapture {
                    session_id: session_id.to_owned(),
                    source_id: source_id.to_owned(),
                    batch: capture,
                }
            });
        sink.commit(IndexedCheckpoint {
            cursor,
            responses,
            reset: read.reset,
            capture,
        })?;
        if let Some(revision) = complete {
            remember_claude_checkpoint(path, revision);
        }
        Ok(())
    }

    fn replay_capture_file(
        &self,
        path: &Path,
        parent: Option<&str>,
        sink: &mut dyn UsageSink,
        stats: &mut SyncStats,
    ) -> ModelResult<()> {
        let key = cursor_key(Harness::Claude, path);
        let previous = sink.get_cursor(&key)?;
        let mut read = read_new_lines(Harness::Claude, path, previous.as_ref())
            .map_err(|error| ModelError::Io(error.to_string()))?;
        if read.unchanged {
            return Ok(());
        }
        let mut state = read
            .cursor
            .parser_state
            .as_deref()
            .map(serde_json::from_str::<parser::CaptureState>)
            .transpose()
            .map_err(|_| ModelError::Parse("invalid Claude capture cursor state".into()))?
            .unwrap_or_default();
        let source = path.file_stem().and_then(|name| name.to_str());
        let mut batch = CaptureBatch {
            reset: read.reset,
            ..CaptureBatch::default()
        };
        state.parse(&read.lines, &mut batch);
        let session = state.id.clone();
        read.cursor.parser_state = Some(
            serde_json::to_string(&state)
                .map_err(|_| ModelError::Parse("could not encode Claude capture state".into()))?,
        );
        let cursor = read.into_cursor();
        stats.files_changed += 1;
        match session
            .as_deref()
            .or(parent)
            .or(source)
            .filter(|_| !batch.is_empty())
        {
            Some(session) => sink.commit_capture(
                cursor,
                Harness::Claude,
                session,
                source.filter(|_| parent.is_some()).unwrap_or(""),
                batch,
            ),
            None => sink.set_cursor(cursor),
        }
    }
}

const MAX_SUBAGENT_META_BYTES: u64 = 64 * 1024;

/// Read explicit `agentType` from a sibling `<stem>.meta.json` sidecar if present.
/// Rejects symlinks and oversized files; never guesses a role from prompt or filename.
fn read_subagent_meta_role(transcript: &Path) -> Option<String> {
    let stem = transcript.file_stem()?.to_str()?;
    let meta_path = transcript.with_file_name(format!("{stem}.meta.json"));
    let meta = meta_path.symlink_metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_SUBAGENT_META_BYTES {
        return None;
    }
    let bytes = std::fs::read(&meta_path).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value["agentType"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn relative_subagent_path(path: &Path) -> Option<String> {
    let mut after_subagents = false;
    let mut parts = Vec::new();
    for comp in path.components() {
        let std::path::Component::Normal(seg) = comp else {
            continue;
        };
        if after_subagents {
            parts.push(seg.to_string_lossy());
        } else if seg == "subagents" {
            after_subagents = true;
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn checkpoint_revision(
    revision: Option<Revision>,
    observed_len: u64,
    cursor: &FileCursor,
) -> Option<Revision> {
    revision.filter(|revision| {
        observed_len == revision.len
            && revision
                .modified
                .duration_since(std::time::UNIX_EPOCH)
                .is_ok_and(|mtime| mtime.as_millis() == cursor.mtime_ms as u128)
    })
}

impl UsageSource for ClaudeSource {
    fn harness(&self) -> Harness {
        Harness::Claude
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.projects.clone()]
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        self.sync_files(Sink::Plain(sink))
    }
}

impl ClaudeSource {
    fn discover(&self, files: &mut Vec<(Option<String>, PathBuf)>, stats: &mut SyncStats) {
        // Time each directory once, including empty session directories
        // searched for a subagents child. Keep nested workflow transcripts.
        let mut pending = vec![(self.projects.clone(), 0, None::<String>)];
        while let Some((dir, depth, parent)) = pending.pop() {
            if crate::common::cancelled() {
                break;
            }
            let started = Instant::now();
            let entries = std::fs::read_dir(&dir).map_err(|error| {
                stats.errors.push(format!("{}: {error}", dir.display()));
            });
            for entry in entries.into_iter().flatten() {
                if crate::common::cancelled() {
                    break;
                }
                let (kind, entry) = match entry.and_then(|entry| Ok((entry.file_type()?, entry))) {
                    Ok(pair) => pair,
                    Err(error) => {
                        stats.errors.push(format!("{}: {error}", dir.display()));
                        continue;
                    }
                };
                if kind.is_dir() {
                    if depth == 2 && entry.file_name() != "subagents" {
                        continue;
                    }
                    let session = if depth == 1 {
                        entry.file_name().to_str().map(str::to_owned)
                    } else {
                        parent.clone()
                    };
                    pending.push((entry.path(), depth + 1, session));
                } else if depth >= 1
                    && depth != 2
                    && kind.is_file()
                    && entry.path().extension().is_some_and(|ext| ext == "jsonl")
                {
                    files.push((parent.clone(), entry.path()));
                }
            }
            record(|t| {
                let elapsed = started.elapsed();
                if depth >= 2 {
                    t.subagents += elapsed;
                } else {
                    t.listing += elapsed;
                }
            });
        }
    }

    fn sync_files(&self, mut sink: Sink<'_>) -> SyncStats {
        let mut stats = SyncStats::default();
        if !self
            .projects
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_dir())
        {
            return stats;
        }
        // Import subagents before the main transcript so shared session metadata prefers the latter.
        let mut files = Vec::new();
        if let Some(changed) = &self.changed {
            let Ok(canonical_projects) = self.projects.canonicalize() else {
                return stats;
            };
            files.extend(changed.iter().filter_map(|relative| {
                let (parts, parent) = Self::transcript_parts(relative)?;
                let (file, dirs) = parts.split_last()?;
                // Join validated normal components one at a time so watched paths use native
                // separators matching `discover()` while rejecting symlinks at every level.
                let mut path = self.projects.clone();
                for dir in dirs {
                    path.push(dir);
                    if !path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
                        return None;
                    }
                }
                path.push(file);
                if !path.symlink_metadata().is_ok_and(|meta| meta.is_file())
                    || !path
                        .canonicalize()
                        .is_ok_and(|canonical| canonical.starts_with(&canonical_projects))
                {
                    return None;
                }
                Some((parent.map(str::to_owned), path))
            }));
        } else {
            self.discover(&mut files, &mut stats);
        }
        files.sort_unstable_by(|(parent_a, path_a), (parent_b, path_b)| {
            parent_b
                .is_some()
                .cmp(&parent_a.is_some())
                .then_with(|| path_a.cmp(path_b))
        });
        files.dedup_by(|a, b| a.1 == b.1);
        for (parent, path) in files {
            if crate::common::cancelled() {
                break;
            }
            stats.files_scanned += 1;
            if let Err(error) = self.sync_file(&path, parent.as_deref(), &mut sink, &mut stats) {
                stats.errors.push(format!("{}: {error}", path.display()));
            }
        }
        stats
    }
}

pub(crate) fn prompt_title(mut text: &str) -> Option<String> {
    text = text.trim();
    if text.starts_with("# Context from my IDE setup:") {
        text = text.split_once("## My request for Codex:")?.1.trim();
    }
    while let Some(wrapper) = [
        "system-reminder",
        "environment_context",
        "user_instructions",
        "permissions instructions",
        "collaboration_mode",
    ]
    .into_iter()
    .find(|tag| {
        text.strip_prefix('<')
            .and_then(|s| s.strip_prefix(tag))
            .is_some_and(|s| s.starts_with('>') || s.starts_with(' '))
    }) {
        text = text.split_once(&format!("</{wrapper}>"))?.1.trim();
    }
    if text.is_empty()
        || [
            "<command-name",
            "<command-message",
            "<local-command",
            "<task-notification",
            "<user-prompt-submit-hook",
            "# AGENTS.md instructions",
        ]
        .iter()
        .any(|prefix| text.starts_with(prefix))
    {
        return None;
    }
    // A title can come from a prompt that mentions a credential.
    let mut hide_next = false;
    let words: Vec<_> = text
        .split_whitespace()
        .map(|word| {
            let lower = word.to_ascii_lowercase();
            let label =
                lower.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
            let sensitive = std::mem::replace(
                &mut hide_next,
                matches!(label, "bearer" | "password" | "api_key" | "api-key"),
            );
            if sensitive
                || [
                    "sk-",
                    "ghp_",
                    "github_pat_",
                    "akia",
                    "xoxb-",
                    "eyj",
                    "password=",
                    "api_key=",
                ]
                .iter()
                .any(|prefix| label.starts_with(prefix) && label.len() > prefix.len() + 5)
            {
                "[redacted]"
            } else {
                word
            }
        })
        .collect();
    Some(truncate_title(&words.join(" "), 120))
}

#[cfg(test)]
mod tests;
