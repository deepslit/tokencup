use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;
use tokencup_model::{Harness, UsageSource};
use walkdir::WalkDir;

use crate::common::{fnv1a64, normalize_project_path, Revision};

use super::{detail::Detail, tail, Probe, Timeline};

/// Scan watch roots at startup or on watcher recovery. The mtime filters
/// discovery and anchors quiet-time deadlines. Event timestamps come from the records.
pub fn recent_files(sources: &[Box<dyn UsageSource>], since_ms: i64) -> Vec<(Harness, PathBuf)> {
    let mut files = Vec::new();
    for source in sources {
        let harness = source.harness();
        let depth = match harness {
            Harness::Claude | Harness::Qoder | Harness::Codex | Harness::Kimi => 5,
            Harness::Antigravity => 10,
            Harness::Gemini | Harness::Copilot => 3,
            Harness::Pi | Harness::Omp => 2,
            _ => continue,
        };
        for root in source.watch_roots() {
            let root = if harness == Harness::Antigravity {
                root.join("brain")
            } else {
                root
            };
            let Ok(root) = root.canonicalize() else {
                continue;
            };
            for entry in WalkDir::new(root).max_depth(depth).into_iter().flatten() {
                let path = entry.path();
                if entry.file_type().is_file() && identify(harness, path).is_some() {
                    let modified = entry.metadata().ok().and_then(|metadata| {
                        metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()
                    });
                    if modified.is_some_and(|time| time.as_millis() as i64 >= since_ms) {
                        files.push((harness, entry.into_path()));
                    }
                }
            }
        }
    }
    files
}

/// Read just this file's tail. Callers select paths from the corresponding
/// source's watch roots. Unrecognized or non-text files are handled by sync.
pub fn probe_file(harness: Harness, path: &Path) -> Option<Probe> {
    FileProbe::default().read(harness, path)
}

#[derive(Default)]
pub struct FileProbe {
    revision: Option<Revision>,
    timeline: Timeline,
    offset: u64,
    fingerprint: u64,
    id: Option<String>,
    cwd: Option<String>,
    title: Option<String>,
    model: Option<String>,
    detail: Detail,
}

impl FileProbe {
    /// Keep the prior observations when the watched file appended across the
    /// tail window. Rewrites and revision-based formats replay the bounded tail.
    pub fn read(&mut self, harness: Harness, path: &Path) -> Option<Probe> {
        let (fallback, child) = identify(harness, path)?;
        let metadata = fs::symlink_metadata(path).ok()?;
        if !metadata.is_file() {
            return None;
        }
        let revision = Revision::from_metadata(&metadata).ok();
        if revision.is_some() && revision == self.revision {
            return None;
        }
        let last_write_ms = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .and_then(|age| i64::try_from(age.as_millis()).ok());
        let append = !matches!(harness, Harness::Gemini | Harness::Antigravity);
        let (start, bytes, previous) =
            tail(path, append.then_some((self.offset, self.fingerprint))).ok()?;
        let extended_session = (previous.is_none() && self.detail.claude_extended_context)
            .then(|| self.id.as_deref().unwrap_or(fallback).to_owned());
        let begin = previous.unwrap_or_else(|| {
            *self = Self::default();
            if start == 0 {
                return if bytes.starts_with(b"\xef\xbb\xbf") {
                    3
                } else {
                    0
                };
            }
            let first = bytes.split(|b| *b == b'\n').next().unwrap_or_default();
            if serde_json::from_slice::<Value>(first).is_ok_and(|value| value.is_object()) {
                0
            } else {
                (first.len() + 1).min(bytes.len())
            }
        });
        let mut consumed = begin;
        let mut records = Vec::new();
        for line in bytes[begin..].split_inclusive(|byte| *byte == b'\n') {
            let parsed = serde_json::from_slice::<Value>(line);
            if parsed.is_ok() || line.ends_with(b"\n") {
                consumed += line.len();
            }
            if let Ok(value) = parsed {
                self.metadata(harness, &value);
                records.push(value);
            }
        }
        self.offset = start + consumed as u64;
        let anchor = self.offset.min(256) as usize;
        self.fingerprint = consumed
            .checked_sub(anchor)
            .map_or(0, |from| fnv1a64(&bytes[from..consumed]));

        if extended_session.as_deref() == Some(self.id.as_deref().unwrap_or(fallback)) {
            self.detail.claude_extended_context = true;
        }
        for record in replay_records(harness, &records) {
            if child {
                self.observe_child(record);
            } else {
                self.timeline.observe(harness, record);
                self.detail.observe(harness, record);
            }
        }
        self.revision = revision;

        let mut probe = Probe::new(
            harness,
            if child {
                fallback.to_owned()
            } else {
                self.id.clone().unwrap_or_else(|| fallback.to_owned())
            },
            self.timeline.started?,
            self.timeline.last?,
        );
        probe.child = child;
        probe.last_write_ms = last_write_ms;
        if !child {
            probe.cwd.clone_from(&self.cwd);
            probe.title.clone_from(&self.title);
            probe.model.clone_from(&self.model);
            self.timeline.fill(&mut probe);
            self.detail.fill(&mut probe);
        }
        Some(probe)
    }

    fn observe_child(&mut self, record: &Value) {
        if matches!(
            record["type"].as_str(),
            Some("summary" | "system" | "context.compacted")
        ) || record["isMeta"] == true
            || record["isCompactSummary"] == true
        {
            return;
        }
        if let Some(time) = super::markers::record_time(record) {
            self.timeline.apply(time, super::Marker::Activity);
        }
    }

    fn metadata(&mut self, harness: Harness, value: &Value) {
        let identity = match harness {
            Harness::Codex if value["type"] == "session_meta" => value["payload"]["id"].as_str(),
            Harness::Copilot if value["type"] == "session.start" => {
                value["data"]["sessionId"].as_str()
            }
            Harness::Pi | Harness::Omp if value["type"] == "session" => value["id"].as_str(),
            Harness::Claude | Harness::Qoder => value["sessionId"].as_str(),
            Harness::Gemini => value["sessionId"]
                .as_str()
                .or_else(|| value["$set"]["sessionId"].as_str()),
            _ => None,
        };
        if let Some(identity) = identity.filter(|id| !id.is_empty()) {
            self.id = Some(identity.to_owned());
        }
        if let Some(path) = value["cwd"]
            .as_str()
            .or_else(|| value["payload"]["cwd"].as_str())
            .or_else(|| value["data"]["context"]["cwd"].as_str())
            .and_then(normalize_project_path)
        {
            self.cwd = Some(path);
        }
        let title = match value["type"].as_str() {
            Some("custom-title") => value["customTitle"].as_str(),
            Some("session_meta") => value["payload"]["title"].as_str(),
            _ => None,
        };
        if let Some(title) = title.and_then(crate::claude::prompt_title) {
            self.title = Some(title);
        }
        if let Some(name) = value["model"]
            .as_str()
            .or_else(|| value["message"]["model"].as_str())
            .or_else(|| value["payload"]["model"].as_str())
            .or_else(|| value["data"]["usage"]["model"].as_str())
            .filter(|model| *model != "<synthetic>")
        {
            self.model = Some(name.to_owned());
        }
    }
}

fn replay_records(harness: Harness, records: &[Value]) -> Vec<&Value> {
    match harness {
        Harness::Antigravity => records
            .iter()
            .filter_map(|record| Some((record["step_index"].as_u64()?, record)))
            .collect::<std::collections::BTreeMap<_, _>>()
            .into_values()
            .collect(),
        Harness::Gemini => {
            let mut messages = Vec::<&Value>::new();
            for record in records {
                if let Some(rewind) = record["$rewindTo"].as_str() {
                    let length = messages
                        .iter()
                        .position(|message| message["id"] == rewind)
                        .unwrap_or(0);
                    messages.truncate(length);
                } else if let Some(replaced) = record["$set"]["messages"].as_array() {
                    messages.clear();
                    messages.extend(replaced);
                } else if let Some(initial) = record["messages"].as_array() {
                    messages.extend(initial);
                } else if let Some(id) = record["id"].as_str() {
                    if let Some(prior) = messages.iter_mut().find(|message| message["id"] == id) {
                        *prior = record;
                    } else {
                        messages.push(record);
                    }
                }
            }
            messages
        }
        _ => records.iter().collect(),
    }
}

fn identify(harness: Harness, path: &Path) -> Option<(&str, bool)> {
    let parent = path.parent()?;
    let file = path.file_name()?.to_str()?;
    let stem = path.file_stem()?.to_str()?;
    let jsonl = path
        .extension()
        .is_some_and(|extension| extension == "jsonl");
    match harness {
        Harness::Claude | Harness::Qoder if jsonl => {
            if let Some(subagents) = parent
                .ancestors()
                .find(|path| path.file_name().is_some_and(|name| name == "subagents"))
            {
                Some((subagents.parent()?.file_name()?.to_str()?, true))
            } else {
                Some((stem, false))
            }
        }
        Harness::Codex if jsonl && file.starts_with("rollout-") => {
            // The tail often excludes session_meta. The standard rollout
            // filename ends in the same UUID as the session metadata.
            let id = stem
                .get(stem.len().saturating_sub(36)..)
                .filter(|id| id.len() == 36 && id.matches('-').count() == 4)
                .unwrap_or(stem);
            Some((id, false))
        }
        Harness::Kimi if file == "wire.jsonl" => {
            if parent.parent()?.file_name()? == "agents" {
                Some((parent.parent()?.parent()?.file_name()?.to_str()?, true))
            } else {
                Some((parent.file_name()?.to_str()?, false))
            }
        }
        Harness::Gemini
            if jsonl && file.starts_with("session-") && parent.file_name()? == "chats" =>
        {
            Some((stem, false))
        }
        Harness::Antigravity
            if file.starts_with("transcript_full") || (jsonl && stem.parse::<u64>().is_ok()) =>
        {
            if !path
                .ancestors()
                .any(|ancestor| ancestor.file_name().is_some_and(|name| name == "brain"))
            {
                return None;
            }
            let logs = path
                .ancestors()
                .take(5)
                .find(|path| path.file_name().is_some_and(|name| name == "logs"))?;
            let folder = logs.parent()?;
            let session = if folder.file_name()? == ".system_generated" {
                folder.parent()?
            } else {
                folder
            };
            Some((session.file_name()?.to_str()?, false))
        }
        Harness::Copilot if file == "events.jsonl" => Some((parent.file_name()?.to_str()?, false)),
        Harness::Pi | Harness::Omp if jsonl => Some((stem, false)),
        _ => None,
    }
}
