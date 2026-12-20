use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{absolute, Component, Path, PathBuf};

use serde::Deserialize;
use serde_json::{value::RawValue, Value};
use tokencup_model::{SessionKind, SessionLineage};

use crate::capture;

const HEAD_SCAN_LINES: usize = 32;
const HEAD_SCAN_MAX_BYTES: u64 = 256 * 1024;

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedLineage {
    pub is_subagent: bool,
    pub lineage: SessionLineage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifiedRolloutLineage {
    Matched(SessionLineage),
    SkippedOutsideAllowedDir,
    SkippedMissingFile,
    SkippedMissingSessionId,
    SkippedSessionIdMismatch { found: String },
}

fn clean_opt(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn merge_effort_csv(existing: Option<&str>, incoming: Option<&str>) -> Option<String> {
    let mut set = BTreeSet::new();
    for raw in [existing, incoming].into_iter().flatten() {
        for item in raw.split(',') {
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                set.insert(trimmed.to_owned());
            }
        }
    }
    (!set.is_empty()).then(|| set.into_iter().collect::<Vec<_>>().join(","))
}

#[derive(Default)]
struct SourceFields {
    is_subagent: bool,
    kind: Option<SessionKind>,
    parent_session_id: Option<String>,
    agent_role: Option<String>,
    agent_path: Option<String>,
}

fn parse_display_thread_spawn(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix("subagent_thread_spawn_")?;
    let (parent, depth) = rest.rsplit_once("_d")?;
    let depth = depth.strip_prefix('-').unwrap_or(depth);
    if parent.trim().is_empty() || depth.is_empty() || !depth.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(parent.trim().to_owned())
}

fn parse_source_value(source: &Value) -> SourceFields {
    match source {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.starts_with('{') {
                if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                    return parse_source_value(&parsed);
                }
            }
            if let Some(parent) = parse_display_thread_spawn(trimmed) {
                return SourceFields {
                    is_subagent: true,
                    kind: Some(SessionKind::Subagent),
                    parent_session_id: Some(parent),
                    ..SourceFields::default()
                };
            }
            match trimmed {
                "cli" | "vscode" | "exec" | "mcp" | "appserver" | "app-server" | "app_server" => {
                    SourceFields {
                        kind: Some(SessionKind::Main),
                        ..SourceFields::default()
                    }
                }
                "internal_guardian" | "subagent_guardian" => SourceFields {
                    is_subagent: true,
                    kind: Some(SessionKind::Guardian),
                    ..SourceFields::default()
                },
                "subagent"
                | "subagent_review"
                | "subagent_compact"
                | "subagent_memory_consolidation"
                | "internal_memory_consolidation" => SourceFields {
                    is_subagent: true,
                    kind: Some(SessionKind::Subagent),
                    ..SourceFields::default()
                },
                other if other.starts_with("subagent_") || other.starts_with("internal_") => {
                    SourceFields {
                        is_subagent: true,
                        kind: Some(SessionKind::Subagent),
                        ..SourceFields::default()
                    }
                }
                _ => SourceFields::default(),
            }
        }
        Value::Object(map) => {
            if let Some(internal) = map.get("internal") {
                let kind = if internal.as_str() == Some("guardian") {
                    SessionKind::Guardian
                } else {
                    SessionKind::Subagent
                };
                return SourceFields {
                    is_subagent: true,
                    kind: Some(kind),
                    ..SourceFields::default()
                };
            }
            if let Some(sub) = map.get("subagent") {
                if let Some(sub_str) = sub.as_str() {
                    let kind = if sub_str == "guardian" {
                        SessionKind::Guardian
                    } else {
                        SessionKind::Subagent
                    };
                    return SourceFields {
                        is_subagent: true,
                        kind: Some(kind),
                        ..SourceFields::default()
                    };
                }
                if let Some(sub_obj) = sub.as_object() {
                    if let Some(other) = sub_obj.get("other").and_then(Value::as_str) {
                        let kind = if other == "guardian" {
                            SessionKind::Guardian
                        } else {
                            SessionKind::Subagent
                        };
                        return SourceFields {
                            is_subagent: true,
                            kind: Some(kind),
                            ..SourceFields::default()
                        };
                    }
                    if let Some(spawn) = sub_obj.get("thread_spawn").and_then(Value::as_object) {
                        let parent = clean_opt(
                            spawn
                                .get("parent_thread_id")
                                .or_else(|| spawn.get("parentThreadId"))
                                .and_then(Value::as_str),
                        );
                        let role = clean_opt(
                            spawn
                                .get("agent_role")
                                .or_else(|| spawn.get("agent_type"))
                                .or_else(|| spawn.get("agentRole"))
                                .or_else(|| spawn.get("agentType"))
                                .and_then(Value::as_str),
                        );
                        let path = clean_opt(
                            spawn
                                .get("agent_path")
                                .or_else(|| spawn.get("agentPath"))
                                .and_then(Value::as_str),
                        );
                        return SourceFields {
                            is_subagent: true,
                            kind: Some(SessionKind::Subagent),
                            parent_session_id: parent,
                            agent_role: role,
                            agent_path: path,
                        };
                    }
                }
                return SourceFields {
                    is_subagent: true,
                    kind: Some(SessionKind::Subagent),
                    ..SourceFields::default()
                };
            }
            if map.contains_key("custom") {
                return SourceFields {
                    kind: Some(SessionKind::Main),
                    ..SourceFields::default()
                };
            }
            SourceFields::default()
        }
        _ => SourceFields::default(),
    }
}

pub(super) fn extract_lineage(
    self_id: Option<&str>,
    source: Option<&Value>,
    thread_source: Option<&str>,
    top_parent_thread_id: Option<&str>,
    top_agent_role: Option<&str>,
    top_agent_path: Option<&str>,
    effort: Option<String>,
) -> ParsedLineage {
    let parsed = source.map(parse_source_value).unwrap_or_default();
    let parent_session_id = parsed
        .parent_session_id
        .or_else(|| clean_opt(top_parent_thread_id))
        .filter(|parent| self_id != Some(parent.as_str()));
    let agent_role = parsed.agent_role.or_else(|| clean_opt(top_agent_role));
    let agent_path = parsed.agent_path.or_else(|| clean_opt(top_agent_path));
    let thread_src = thread_source.map(str::trim).filter(|s| !s.is_empty());

    let session_kind = if thread_src == Some("guardian_review")
        || parsed.kind == Some(SessionKind::Guardian)
    {
        Some(SessionKind::Guardian)
    } else if thread_src == Some("subagent") || parsed.is_subagent || parent_session_id.is_some() {
        Some(SessionKind::Subagent)
    } else if thread_src == Some("user") || parsed.kind == Some(SessionKind::Main) {
        Some(SessionKind::Main)
    } else {
        None
    };

    let is_subagent = parsed.is_subagent
        || matches!(
            session_kind,
            Some(SessionKind::Subagent | SessionKind::Guardian)
        );

    ParsedLineage {
        is_subagent,
        lineage: SessionLineage {
            parent_session_id,
            parent_call_id: None,
            agent_role,
            agent_path,
            session_kind,
            effort,
        },
    }
}

pub(super) fn merge_lineage(primary: &mut SessionLineage, fallback: &SessionLineage) {
    if primary.parent_session_id.is_none() {
        primary
            .parent_session_id
            .clone_from(&fallback.parent_session_id);
    }
    if primary.agent_role.is_none() {
        primary.agent_role.clone_from(&fallback.agent_role);
    }
    if primary.agent_path.is_none() {
        primary.agent_path.clone_from(&fallback.agent_path);
    }
    if fallback.session_kind.is_some()
        && (primary.session_kind.is_none()
            || (primary.session_kind == Some(SessionKind::Main)
                && matches!(
                    fallback.session_kind,
                    Some(SessionKind::Subagent | SessionKind::Guardian)
                )))
    {
        primary.session_kind = fallback.session_kind;
    }
    primary.effort = merge_effort_csv(primary.effort.as_deref(), fallback.effort.as_deref());
}

#[derive(Deserialize)]
struct HeadLine<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct HeadMeta {
    #[serde(alias = "thread_id", alias = "threadId")]
    id: Option<String>,
    source: Option<Value>,
    #[serde(alias = "threadSource")]
    thread_source: Option<String>,
    #[serde(alias = "parentThreadId")]
    parent_thread_id: Option<String>,
    #[serde(alias = "agent_type", alias = "agentRole", alias = "agentType")]
    agent_role: Option<String>,
    #[serde(alias = "agentPath")]
    agent_path: Option<String>,
    effort: Option<Value>,
    reasoning_effort: Option<Value>,
    collaboration_mode: Option<Value>,
    #[serde(alias = "threadSettings")]
    thread_settings: Option<HeadSettings>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct HeadSettings {
    effort: Option<Value>,
    reasoning_effort: Option<Value>,
}

fn head_effort(meta: &HeadMeta) -> Option<String> {
    let mode = meta.collaboration_mode.as_ref().unwrap_or(&Value::Null);
    meta.effort
        .as_ref()
        .and_then(capture::effort)
        .or_else(|| meta.reasoning_effort.as_ref().and_then(capture::effort))
        .or_else(|| capture::effort(&mode["settings"]["reasoning_effort"]))
        .or_else(|| {
            let settings = meta.thread_settings.as_ref()?;
            settings
                .effort
                .as_ref()
                .and_then(capture::effort)
                .or_else(|| settings.reasoning_effort.as_ref().and_then(capture::effort))
        })
}

fn alternate_rollout_in_home(home: &Path, path: &Path) -> Option<PathBuf> {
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
    let archived = home.join("archived_sessions").join(name);
    if path == archived {
        Some(
            home.join("sessions")
                .join(year)
                .join(month)
                .join(day)
                .join(name),
        )
    } else {
        Some(archived)
    }
}

fn scan_rollout_head(path: &Path) -> Option<(Option<String>, SessionLineage)> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file.take(HEAD_SCAN_MAX_BYTES));
    let mut explicit_id: Option<String> = None;
    let mut lineage: Option<SessionLineage> = None;
    let mut efforts = BTreeSet::new();

    for raw in reader.lines().take(HEAD_SCAN_LINES) {
        let Ok(raw) = raw else {
            break;
        };
        let Ok(line) = serde_json::from_str::<HeadLine<'_>>(&raw) else {
            continue;
        };
        match line.kind {
            "session_meta" if lineage.is_none() => {
                let Some(meta) = line
                    .payload
                    .and_then(|p| serde_json::from_str::<HeadMeta>(p.get()).ok())
                else {
                    continue;
                };
                let id_opt = meta
                    .id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if let Some(eff) = head_effort(&meta) {
                    efforts.insert(eff);
                }
                let parsed = extract_lineage(
                    id_opt.as_deref(),
                    meta.source.as_ref(),
                    meta.thread_source.as_deref(),
                    meta.parent_thread_id.as_deref(),
                    meta.agent_role.as_deref(),
                    meta.agent_path.as_deref(),
                    None,
                );
                explicit_id = id_opt;
                lineage = Some(parsed.lineage);
            }
            "turn_context" | "event_msg" => {
                if let Some(meta) = line
                    .payload
                    .and_then(|p| serde_json::from_str::<HeadMeta>(p.get()).ok())
                {
                    if let Some(eff) = head_effort(&meta) {
                        efforts.insert(eff);
                    }
                }
            }
            _ => {}
        }
    }

    let mut out = lineage.unwrap_or_default();
    if !efforts.is_empty() {
        out.effort = Some(efforts.into_iter().collect::<Vec<_>>().join(","));
    }
    if let Some(id) = explicit_id.as_deref() {
        if out.parent_session_id.as_deref() == Some(id) {
            out.parent_session_id = None;
        }
    }
    Some((explicit_id, out))
}

/// Inspect only the leading metadata lines of a Codex rollout JSONL file to
/// recover verifiable parent-child attribution, role, session kind, and initial
/// reasoning effort without re-parsing usage events.
pub fn inspect_rollout_lineage(path: &Path) -> Option<(String, SessionLineage)> {
    let fallback = path.file_stem().and_then(|s| s.to_str());
    let (explicit_id, mut out) = scan_rollout_head(path)?;
    let id = explicit_id.or_else(|| fallback.map(str::to_owned))?;
    if out.parent_session_id.as_deref() == Some(id.as_str()) {
        out.parent_session_id = None;
    }
    Some((id, out))
}

/// Strict background-backfill reader:
/// 1. Refuses any path outside `<allowed_codex_home>/{sessions,archived_sessions}`
///    (both lexically before stat and canonically after resolving symlinks).
/// 2. Refuses non-regular files or non-rollout relative paths.
/// 3. Requires an explicit `session_meta.payload.id` matching `expected_session_id`
///    (missing or mismatched IDs are skipped so the session remains independent).
fn lexical_normalize(path: &Path) -> Option<PathBuf> {
    let abs = absolute(path).ok()?;
    let mut out = PathBuf::new();
    let mut depth = 0_usize;
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::Normal(part) => {
                out.push(part);
                depth += 1;
            }
            Component::ParentDir => {
                if depth == 0 {
                    return None;
                }
                out.pop();
                depth -= 1;
            }
        }
    }
    Some(out)
}

pub fn inspect_rollout_lineage_verified(
    path: &Path,
    allowed_homes: &[PathBuf],
    expected_session_id: &str,
) -> VerifiedRolloutLineage {
    let expected = expected_session_id.trim();
    if expected.is_empty() || allowed_homes.is_empty() || path.as_os_str().is_empty() {
        return VerifiedRolloutLineage::SkippedOutsideAllowedDir;
    }
    let Some(abs_path) = lexical_normalize(path) else {
        return VerifiedRolloutLineage::SkippedOutsideAllowedDir;
    };

    let mut matched_home: Option<PathBuf> = None;
    for home in allowed_homes {
        let Some(abs_home) = lexical_normalize(home) else {
            continue;
        };
        if let Ok(rel) = abs_path.strip_prefix(&abs_home) {
            if super::CodexSource::is_rollout(rel) {
                matched_home = Some(abs_home);
                break;
            }
        }
    }
    let Some(abs_home) = matched_home else {
        return VerifiedRolloutLineage::SkippedOutsideAllowedDir;
    };

    let candidate = if abs_path.exists() {
        abs_path
    } else if let Some(alt) = alternate_rollout_in_home(&abs_home, &abs_path).filter(|p| p.exists())
    {
        alt
    } else {
        return VerifiedRolloutLineage::SkippedMissingFile;
    };

    let (Ok(canon_home), Ok(canon_file)) =
        (fs::canonicalize(&abs_home), fs::canonicalize(&candidate))
    else {
        return VerifiedRolloutLineage::SkippedMissingFile;
    };
    let Ok(rel_canon) = canon_file.strip_prefix(&canon_home) else {
        return VerifiedRolloutLineage::SkippedOutsideAllowedDir;
    };
    if !super::CodexSource::is_rollout(rel_canon) {
        return VerifiedRolloutLineage::SkippedOutsideAllowedDir;
    }
    if !fs::metadata(&canon_file).is_ok_and(|m| m.file_type().is_file()) {
        return VerifiedRolloutLineage::SkippedOutsideAllowedDir;
    }

    let Some((explicit_id, lineage)) = scan_rollout_head(&canon_file) else {
        return VerifiedRolloutLineage::SkippedMissingFile;
    };
    let Some(found_id) = explicit_id else {
        return VerifiedRolloutLineage::SkippedMissingSessionId;
    };
    if found_id != expected {
        return VerifiedRolloutLineage::SkippedSessionIdMismatch { found: found_id };
    }
    VerifiedRolloutLineage::Matched(lineage)
}
