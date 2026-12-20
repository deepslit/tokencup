//! Gemini CLI session logs.
//!
//! | Data | Default | Override |
//! |---|---|---|
//! | Sessions and project markers | `~/.gemini/tmp/<project>/{chats/session-*.json[l],.project_root}` | `GEMINI_CLI_HOME/.gemini` as the Gemini config root, or `new(config_root)` |
//!
//! Event IDs are `gemini:<sessionId>:<messageId>`. A migrated JSONL file
//! replaces its JSON sibling, and streaming revisions use the same ID.

// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

mod parser;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{absolute, Path, PathBuf};
use std::time::UNIX_EPOCH;

use tokencup_model::{
    FileCursor, Harness, ModelError, ModelResult, SessionMeta, SyncStats, UsageSink, UsageSource,
};
use walkdir::{DirEntry, WalkDir};

use crate::common::{
    cursor_key, dir_from_env_or_home, line_cursor, normalize_project_path, read_new_lines,
    read_sidecar,
};
use parser::{Changes, ParentEvidence, State};

pub struct GeminiSource {
    tmp: PathBuf,
}

impl GeminiSource {
    /// Create a source rooted at the Gemini config directory, which contains `tmp/`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            tmp: absolute(&root).unwrap_or(root).join("tmp"),
        }
    }

    pub fn detect() -> Option<Self> {
        let source = Self::new(dir_from_env_or_home("GEMINI_CLI_HOME", "")?.join(".gemini"));
        source.tmp.is_dir().then_some(source)
    }

    fn sync_file(
        path: &Path,
        project: Option<String>,
        dir_parent_id: Option<&str>,
        parents: &HashMap<String, ParentEvidence>,
        sink: &mut dyn UsageSink,
        stats: &mut SyncStats,
    ) -> ModelResult<Option<(String, ParentEvidence)>> {
        let key = cursor_key(Harness::Gemini, path);
        let previous = sink.get_cursor(&key)?;
        let saved = previous
            .as_ref()
            .and_then(|cursor| serde_json::from_str::<State>(cursor.parser_state.as_deref()?).ok());
        let keep_cursor = saved.as_ref().is_some_and(|state| state.marker == project);
        let backfill = keep_cursor
            && saved
                .as_ref()
                .is_some_and(|state| !state.turns || !state.lineage);
        let previous = previous.as_ref().filter(|_| keep_cursor);
        let mut history_only = false;

        let (mut cursor, mut state, mut changes, checkpoint, reset) =
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                let read = read_new_lines(Harness::Gemini, path, previous).map_err(io_error)?;
                let mut state = saved
                    .filter(|_| keep_cursor && !read.reset)
                    .unwrap_or_default();
                let mut changes = if read.unchanged {
                    Changes::default()
                } else {
                    state.replay(
                        read.lines
                            .iter()
                            .filter_map(|line| serde_json::from_str(line).ok()),
                    )
                };
                if dir_parent_id.is_some() {
                    state.marker.clone_from(&project);
                    let resolved = state.resolve_parent(dir_parent_id, parents);
                    if resolved != state.associated_parent {
                        state.associated_parent = resolved;
                        changes.all = true;
                    } else if read.unchanged && !backfill {
                        return Ok(None);
                    }
                } else if read.unchanged && !backfill {
                    return Ok(state.parent_evidence());
                }
                (
                    read.cursor,
                    state,
                    changes,
                    Some(read.checkpoint),
                    read.reset,
                )
            } else {
                let meta = fs::metadata(path).map_err(io_error)?;
                let modified = meta
                    .modified()
                    .map_err(io_error)?
                    .duration_since(UNIX_EPOCH)
                    .ok();
                let mtime_ns = modified.map_or(0, |time| time.as_nanos() as u64);
                if previous.is_some_and(|cursor| {
                    cursor.byte_offset == meta.len() && cursor.tail_fingerprint == mtime_ns
                }) {
                    if !backfill {
                        return Ok(saved.as_ref().and_then(State::parent_evidence));
                    }
                    history_only = true;
                }
                let revision = crate::common::Revision::from_metadata(&meta).map_err(io_error)?;
                if !crate::common::admit_document(path, revision, crate::common::BATCH_BYTES) {
                    return Ok(saved.as_ref().and_then(State::parent_evidence));
                }
                let parsed = crate::common::read_rewritten(path, revision, |bytes| {
                    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
                    let doc = serde_json::from_slice::<serde_json::Value>(bytes)
                        .ok()
                        .filter(|doc| doc.is_object())?;
                    let mut state = State::default();
                    let changes = state.replay([doc]);
                    Some((state, changes))
                })
                .map_err(io_error)?;
                let (state, changes) = parsed
                    .ok_or_else(|| ModelError::Parse("invalid Gemini session document".into()))?;
                let cursor = FileCursor {
                    key,
                    byte_offset: meta.len(),
                    mtime_ms: modified.map_or(0, |time| time.as_millis() as i64),
                    tail_fingerprint: mtime_ns,
                    ..Default::default()
                };
                (cursor, state, changes, None, previous.is_some())
            };

        stats.files_changed += 1;
        state.marker = project;
        if dir_parent_id.is_some() {
            let resolved = state.resolve_parent(dir_parent_id, parents);
            if resolved != state.associated_parent {
                state.associated_parent = resolved;
                changes.all = true;
            }
        }
        let parent_evidence = if dir_parent_id.is_none() {
            state.parent_evidence()
        } else {
            None
        };
        let mut capture = None;
        if let Some(session) = state.session(path) {
            let own_id = session.session_id.clone();
            let associated = dir_parent_id
                .and(state.associated_parent.as_deref())
                .map(str::to_owned);
            let events = if history_only {
                Vec::new()
            } else {
                state.events(&session, &changes, associated.as_deref())
            };
            if let Some(parent_id) = &associated {
                sink.upsert_session(SessionMeta {
                    harness: Harness::Gemini,
                    session_id: parent_id.clone(),
                    project_id: None,
                    cwd: None,
                    git_branch: None,
                    title: None,
                    started_ms: session.started_ms,
                    last_active_ms: session.last_active_ms,
                    source_path: None,
                })?;
            } else {
                sink.upsert_session(session)?;
            }
            if backfill && path.extension().is_some_and(|ext| ext == "jsonl") {
                let mut restored = State::default();
                // Preserve the usage cursor and replay only the bounded prefix
                // already consumed by the normal sync.
                let mut error = None;
                restored.replay(
                    crate::live::records_through(path, cursor.byte_offset)
                        .map_err(io_error)?
                        .map_while(|record| match record {
                            Ok(record) => Some(record),
                            Err(io) => {
                                error = Some(io);
                                None
                            }
                        }),
                );
                if let Some(error) = error {
                    return Err(io_error(error));
                }
                restored.marker = state.marker.take();
                restored.associated_parent = state.associated_parent.take();
                state = restored;
            }
            if associated.is_none() {
                if dir_parent_id.is_none() {
                    if let Some(lineage) = state.lineage() {
                        sink.record_session_lineage(Harness::Gemini, &own_id, lineage)?;
                    }
                    let claims = state.spawn_claims();
                    if !claims.is_empty() {
                        sink.record_spawn_claims(Harness::Gemini, &own_id, claims)?;
                    }
                }
                sink.record_turns(Harness::Gemini, &own_id, state.turn_totals())?;
            }
            let batch = state.capture(&changes, reset || changes.reset);
            if !batch.is_empty() {
                capture = Some(match &associated {
                    Some(parent_id) => (parent_id.clone(), own_id.clone(), batch),
                    None => (own_id.clone(), String::new(), batch),
                });
            }
            stats.sessions_upserted += 1;
            let emitted_ids: Vec<String> = events.iter().map(|event| event.id.clone()).collect();
            if !events.is_empty() {
                stats.events_inserted += sink.insert_events(events)?;
            }
            if let Some(parent_id) = &associated {
                let agent_event_ids = if !emitted_ids.is_empty() {
                    emitted_ids
                } else if backfill {
                    state.usage_event_ids(&own_id)
                } else {
                    Vec::new()
                };
                if !agent_event_ids.is_empty() {
                    let agent_role = state.agent_role();
                    let agent_path = dir_parent_id.and_then(|dir| {
                        let name = path.file_name()?.to_str()?;
                        Some(format!("{dir}/{name}"))
                    });
                    let attrs = agent_event_ids
                        .into_iter()
                        .map(|event_id| tokencup_model::EventAgentAttribution {
                            event_id,
                            agent_id: own_id.clone(),
                            parent_agent_id: None,
                            agent_role: agent_role.clone(),
                            agent_path: agent_path.clone(),
                        })
                        .collect();
                    sink.record_event_agents(Harness::Gemini, parent_id, attrs)?;
                }
            }
        }
        // Legacy documents are replayed in full after any change.
        if path.extension().is_some_and(|ext| ext == "json") {
            state.clear_messages();
        }
        state.turns = true;
        state.lineage = true;
        cursor.parser_state = Some(
            serde_json::to_string(&state)
                .map_err(|_| ModelError::Parse("could not encode Gemini cursor state".into()))?,
        );
        let cursor = match checkpoint {
            Some(checkpoint) => line_cursor(cursor, checkpoint),
            None => cursor,
        };
        if let Some((session_id, source_id, batch)) = capture {
            sink.commit_capture(cursor, Harness::Gemini, &session_id, &source_id, batch)?;
        } else {
            sink.set_cursor(cursor)?;
        }
        Ok(parent_evidence)
    }
}

#[derive(Default)]
struct ProjectChats {
    mains: Vec<PathBuf>,
    nested: Vec<(String, PathBuf)>,
}

impl UsageSource for GeminiSource {
    fn harness(&self) -> Harness {
        Harness::Gemini
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.tmp.clone()]
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        if !self.tmp.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            return stats;
        }
        let mut projects = BTreeMap::<PathBuf, ProjectChats>::new();
        for entry in WalkDir::new(&self.tmp)
            .follow_root_links(false)
            .max_depth(4)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(session_entry)
        {
            if crate::common::cancelled() {
                break;
            }
            match entry {
                Ok(entry) if is_main_session(&entry) => {
                    if let Some(project_dir) = project_root_dir(&self.tmp, entry.path()) {
                        projects
                            .entry(project_dir)
                            .or_default()
                            .mains
                            .push(entry.into_path());
                    }
                }
                Ok(entry) if is_nested_session(&entry) => {
                    let parent_id = entry
                        .path()
                        .parent()
                        .and_then(|dir| dir.file_name())
                        .and_then(|name| name.to_str())
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned);
                    if let (Some(project_dir), Some(parent_id)) =
                        (project_root_dir(&self.tmp, entry.path()), parent_id)
                    {
                        projects
                            .entry(project_dir)
                            .or_default()
                            .nested
                            .push((parent_id, entry.into_path()));
                    }
                }
                Ok(_) => {}
                Err(error) => stats.errors.push(error.to_string()),
            }
        }

        for (project_dir, chats) in projects {
            if crate::common::cancelled() {
                break;
            }
            let project = read_marker(&project_dir, sink);
            let mut parents = HashMap::<String, ParentEvidence>::new();
            for path in chats.mains {
                if crate::common::cancelled() {
                    break;
                }
                stats.files_scanned += 1;
                match Self::sync_file(&path, project.clone(), None, &parents, sink, &mut stats) {
                    Ok(Some((id, evidence))) => {
                        parents.insert(id, evidence);
                    }
                    Ok(None) => {}
                    Err(error) => stats.errors.push(format!("{}: {error}", path.display())),
                }
            }
            for (parent_id, path) in chats.nested {
                if crate::common::cancelled() {
                    break;
                }
                stats.files_scanned += 1;
                if let Err(error) = Self::sync_file(
                    &path,
                    project.clone(),
                    Some(&parent_id),
                    &parents,
                    sink,
                    &mut stats,
                ) {
                    stats.errors.push(format!("{}: {error}", path.display()));
                }
            }
        }
        stats
    }
}

fn project_root_dir(tmp: &Path, path: &Path) -> Option<PathBuf> {
    let relative = path.strip_prefix(tmp).ok()?;
    let project = match relative.components().next()? {
        std::path::Component::Normal(part) => part,
        _ => return None,
    };
    Some(tmp.join(project))
}

fn io_error(error: std::io::Error) -> ModelError {
    ModelError::Io(error.to_string())
}

fn read_marker(dir: &Path, sink: &mut dyn UsageSink) -> Option<String> {
    let marker = dir.join(".project_root");
    let metadata = marker.symlink_metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    read_sidecar(Harness::Gemini, &marker, &metadata, sink, |bytes| {
        let text = String::from_utf8(bytes)
            .map_err(|_| ModelError::Parse("invalid Gemini project marker".into()))?;
        Ok(normalize_project_path(&text))
    })
    .ok()
    .flatten()
}

fn session_entry(entry: &DirEntry) -> bool {
    match entry.depth() {
        0 => true,
        1 => entry.file_type().is_dir(),
        2 => entry.file_type().is_dir() && entry.file_name() == "chats",
        3 => entry.file_type().is_dir() || is_main_session(entry),
        4 => is_nested_session(entry),
        _ => false,
    }
}

fn is_main_session(entry: &DirEntry) -> bool {
    let path = entry.path();
    entry.depth() == 3
        && entry.file_type().is_file()
        && entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("session-"))
        && match path.extension().and_then(|ext| ext.to_str()) {
            Some("jsonl") => true,
            Some("json") => !path
                .with_extension("jsonl")
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_file()),
            _ => false,
        }
}

fn is_nested_session(entry: &DirEntry) -> bool {
    entry.depth() == 4
        && entry.file_type().is_file()
        && entry
            .path()
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext == "jsonl")
}

#[cfg(test)]
mod tests;
