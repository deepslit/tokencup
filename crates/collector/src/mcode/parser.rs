// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    Harness, ModelError, ModelResult, SessionMeta, SyncStats, TokenCounts, UsageEvent, UsageSink,
};

use crate::claude::prompt_title;
use crate::common::{fnv1a64, normalize_project_path};
use crate::pi::parser::{git_branch, tool_calls};

const SETTLE_MS: i64 = 10 * 60 * 1000;
const BATCH_SIZE: i64 = 512;

#[derive(Default, Deserialize, Serialize)]
pub(super) struct State {
    pub(super) mark: i64,
    pub(super) birth: Option<String>,
    pub(super) snapshot: Option<u64>,
    anchor: Option<u64>,
    pending: BTreeMap<i64, u64>,
}

impl State {
    pub(super) fn encode(&self) -> ModelResult<Option<String>> {
        serde_json::to_string(self)
            .map(Some)
            .map_err(|_| ModelError::Parse("could not save MCode usage cursor".into()))
    }
}

pub(super) struct Projection<'a> {
    db: &'a Connection,
    select_usage: String,
    select_session: String,
    has_session_rows: bool,
    has_messages: bool,
    has_history: bool,
    has_legacy_history: bool,
}

struct Usage {
    id: i64,
    session: String,
    model: Option<String>,
    ts: i64,
    input: u64,
    output: u64,
    reasoning: u64,
    cache_read: u64,
    cache_write: u64,
    turn: Option<String>,
}

#[derive(Default)]
struct Session {
    title: Option<String>,
    cwd: Option<String>,
    branch: Option<String>,
    parent: Option<String>,
    started: Option<i64>,
    updated: Option<i64>,
}

#[derive(Default)]
pub(super) struct Batch {
    sessions: HashMap<String, SessionMeta>,
    events: Vec<UsageEvent>,
}

impl Batch {
    pub(super) fn write(
        self,
        path: &Path,
        sink: &mut dyn UsageSink,
        stats: &mut SyncStats,
    ) -> ModelResult<()> {
        for mut session in self.sessions.into_values() {
            session.source_path = Some(path.to_string_lossy().into_owned());
            sink.upsert_session(session)?;
            stats.sessions_upserted += 1;
        }
        if !self.events.is_empty() {
            stats.events_inserted += sink.insert_events(self.events)?;
        }
        Ok(())
    }
}

impl<'a> Projection<'a> {
    pub(super) fn new(db: &'a Connection) -> rusqlite::Result<Self> {
        let columns = |table| -> rusqlite::Result<BTreeSet<String>> {
            let mut query = db.prepare("SELECT name FROM pragma_table_info(?1)")?;
            let rows = query.query_map([table], |row| row.get(0))?;
            rows.collect()
        };
        let usage = columns("local_runtime_token_usage")?;
        let sessions = columns("local_runtime_sessions")?;
        let messages = columns("local_runtime_message_rows")?;
        let history = columns("local_runtime_pi_history_rows")?;
        let legacy = columns("local_runtime_messages")?;
        let has_turn = usage.contains("turn_id");
        let turn = if has_turn { "turn_id" } else { "NULL" };
        let session_column = |name: &'static str| {
            if sessions.contains(name) {
                name
            } else {
                "NULL"
            }
        };
        Ok(Self {
            db,
            select_usage: format!(
                "SELECT id, session_id, model, ts, input_tokens, output_tokens, reasoning_tokens,
                        cache_read_tokens, cache_write_tokens, {turn}
                 FROM local_runtime_token_usage",
            ),
            select_session: format!(
                "SELECT {}, {}, {}, {}, {}, {} FROM local_runtime_sessions WHERE session_id = ?1",
                session_column("title"),
                session_column("workspace_dir"),
                session_column("git_branch"),
                session_column("parent_session_id"),
                session_column("created_at_ms"),
                session_column("updated_at_ms"),
            ),
            has_session_rows: sessions.contains("session_id"),
            has_messages: has_turn
                && [
                    "session_id",
                    "role",
                    "turn_id",
                    "created_at_ms",
                    "data_json",
                ]
                .iter()
                .all(|name| messages.contains(*name)),
            has_history: ["session_id", "role", "created_at_ms", "data_json"]
                .iter()
                .all(|name| history.contains(*name)),
            has_legacy_history: legacy.contains("session_id") && legacy.contains("pi_history_json"),
        })
    }

    pub(super) fn high_water(&self) -> rusqlite::Result<i64> {
        self.db.query_row(
            "SELECT COALESCE(MAX(id), 0) FROM local_runtime_token_usage",
            [],
            |row| row.get(0),
        )
    }

    pub(super) fn was_reset(&self, state: &State, high_water: i64) -> rusqlite::Result<bool> {
        if high_water < state.mark {
            return Ok(true);
        }
        if let Some(anchor) = state.anchor {
            return Ok(self
                .by_id(state.mark)?
                .is_some_and(|usage| usage.anchor() != anchor));
        }
        Ok(false)
    }

    pub(super) fn next_batch(
        &self,
        state: &mut State,
        upper: i64,
        now: i64,
    ) -> rusqlite::Result<Batch> {
        let mut statement = self.db.prepare(&format!(
            "{} WHERE id > ?1 AND id <= ?2 ORDER BY id LIMIT ?3",
            self.select_usage
        ))?;
        let rows = statement.query_map(params![state.mark, upper, BATCH_SIZE], Usage::from_row)?;
        let mut batch = Batch::default();
        let mut sessions = HashMap::new();
        let mut legacy_models = HashMap::new();
        let mut found = false;
        for usage in rows {
            let usage = usage?;
            found = true;
            let (event, metadata, needs_retry) =
                self.event(&usage, &mut sessions, &mut legacy_models)?;
            if needs_retry && usage.ts >= now - SETTLE_MS {
                state.pending.insert(usage.id, revision(&event, &metadata));
            }
            add_event(&mut batch, event, metadata);
            state.mark = usage.id;
            state.anchor = Some(usage.anchor());
        }
        if !found {
            state.mark = upper;
            state.anchor = None;
        }
        Ok(batch)
    }

    pub(super) fn revisit(&self, state: &mut State, now: i64) -> rusqlite::Result<Batch> {
        let mut batch = Batch::default();
        let mut sessions = HashMap::new();
        let mut legacy_models = HashMap::new();
        for (id, previous) in std::mem::take(&mut state.pending) {
            let Some(usage) = self.by_id(id)? else {
                continue;
            };
            let (event, metadata, needs_retry) =
                self.event(&usage, &mut sessions, &mut legacy_models)?;
            let current = revision(&event, &metadata);
            if current != previous {
                add_event(&mut batch, event, metadata);
            }
            if needs_retry && usage.ts >= now - SETTLE_MS {
                state.pending.insert(id, current);
            }
        }
        Ok(batch)
    }

    fn by_id(&self, id: i64) -> rusqlite::Result<Option<Usage>> {
        self.db
            .prepare_cached(&format!("{} WHERE id = ?1", self.select_usage))?
            .query_row([id], Usage::from_row)
            .optional()
    }

    fn event(
        &self,
        usage: &Usage,
        sessions: &mut HashMap<String, Session>,
        legacy_models: &mut HashMap<String, HashMap<i64, String>>,
    ) -> rusqlite::Result<(UsageEvent, SessionMeta, bool)> {
        if !sessions.contains_key(&usage.session) {
            sessions.insert(usage.session.clone(), self.session(&usage.session)?);
        }
        let session = &sessions[&usage.session];
        let message = self.message(usage)?;
        let model = match usage.model.as_deref().filter(|m| !m.trim().is_empty()) {
            Some(native) => Some(
                native
                    .split_once('/')
                    .map_or(native, |(_, model)| model)
                    .to_owned(),
            ),
            None => self.history_model(usage, legacy_models)?,
        };
        let (latency_ms, ttft_ms) = message.as_ref().map(timing).unwrap_or_default();
        let (tool_calls, tool_names) = message.as_ref().map_or_else(
            || (0, Vec::new()),
            |message| tool_calls(&message["content"], "toolCall"),
        );
        let branch = message
            .as_ref()
            .and_then(git_branch)
            .map(str::to_owned)
            .or_else(|| session.branch.clone());
        let is_error = message.as_ref().is_some_and(|m| {
            matches!(m["stopReason"].as_str(), Some("error" | "aborted")) || m["isError"] == true
        });
        let retry = (self.has_messages && latency_ms.is_none())
            || (model.is_none() && (self.has_history || self.has_legacy_history));
        Ok((
            UsageEvent {
                id: format!("mcode:{}:{}", usage.session, usage.id),
                harness: Harness::Mcode,
                session_id: usage.session.clone(),
                cwd: session.cwd.clone(),
                project_id: None,
                git_branch: branch.clone(),
                model: model.unwrap_or_else(|| "unknown".to_owned()),
                ts_ms: usage.ts,
                tokens: TokenCounts {
                    input: usage.input,
                    output: usage.output + usage.reasoning,
                    reasoning: usage.reasoning,
                    cache_read: usage.cache_read,
                    cache_write: usage.cache_write,
                    ..TokenCounts::default()
                },
                cost_usd: None,
                latency_ms,
                ttft_ms,
                timing_estimated: false,
                tool_calls,
                tool_names,
                is_error,
                capture: tokencup_model::RequestCapture {
                    observed: true,
                    error_kind: message.as_ref().filter(|_| is_error).map(|m| {
                        crate::capture::error_value(m.get("error").unwrap_or(&m["errorMessage"]))
                    }),
                    effort: message
                        .as_ref()
                        .and_then(|m| crate::capture::effort(&m["thinkingLevel"])),
                },
                is_subagent: session.parent.is_some(),
            },
            SessionMeta {
                harness: Harness::Mcode,
                session_id: usage.session.clone(),
                cwd: session.cwd.clone(),
                project_id: None,
                git_branch: branch,
                title: session.title.clone(),
                started_ms: session.started.unwrap_or(usage.ts),
                last_active_ms: session.updated.unwrap_or(usage.ts).max(usage.ts),
                source_path: None,
            },
            retry,
        ))
    }

    fn session(&self, id: &str) -> rusqlite::Result<Session> {
        if !self.has_session_rows {
            return Ok(Session::default());
        }
        Ok(self
            .db
            .prepare_cached(&self.select_session)?
            .query_row([id], |row| {
                Ok(Session {
                    title: row
                        .get::<_, Option<String>>(0)?
                        .as_deref()
                        .and_then(prompt_title),
                    cwd: row
                        .get::<_, Option<String>>(1)?
                        .as_deref()
                        .and_then(normalize_project_path),
                    branch: row.get(2)?,
                    parent: row.get::<_, Option<String>>(3)?.filter(|id| !id.is_empty()),
                    started: row.get(4)?,
                    updated: row.get(5)?,
                })
            })
            .optional()?
            .unwrap_or_default())
    }

    fn message(&self, usage: &Usage) -> rusqlite::Result<Option<Value>> {
        if !self.has_messages {
            return Ok(None);
        }
        let json = self
            .db
            .prepare_cached(
                "SELECT data_json FROM local_runtime_message_rows
             WHERE session_id = ?1 AND role = 'assistant' AND (?2 IS NULL OR turn_id = ?2)
               AND created_at_ms >= ?3
               AND CASE WHEN json_valid(data_json) THEN
                   json_extract(data_json, '$.usage.input_tokens') = ?4
                   AND json_extract(data_json, '$.usage.output_tokens') = ?5
               END
             ORDER BY created_at_ms LIMIT 1",
            )?
            .query_row(
                params![
                    usage.session,
                    usage.turn,
                    usage.ts,
                    usage.input as i64,
                    usage.output as i64
                ],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(json.and_then(|json| serde_json::from_str(&json).ok()))
    }

    fn history_model(
        &self,
        usage: &Usage,
        legacy_models: &mut HashMap<String, HashMap<i64, String>>,
    ) -> rusqlite::Result<Option<String>> {
        if self.has_history {
            let model = self
                .db
                .prepare_cached(
                    "SELECT json_extract(data_json, '$.model') FROM local_runtime_pi_history_rows
                 WHERE session_id = ?1 AND created_at_ms = ?2 AND role = 'assistant'
                   AND CASE WHEN json_valid(data_json) THEN
                       NULLIF(TRIM(json_extract(data_json, '$.model')), '') IS NOT NULL
                   END LIMIT 1",
                )?
                .query_row(params![usage.session, usage.ts], |row| {
                    row.get::<_, String>(0)
                })
                .optional()?;
            if model.is_some() {
                return Ok(model);
            }
        }
        if !self.has_legacy_history {
            return Ok(None);
        }
        if !legacy_models.contains_key(&usage.session) {
            let mut query = self.db.prepare_cached(
                "SELECT json_extract(message.value, '$.timestamp'), json_extract(message.value, '$.model')
                 FROM local_runtime_messages,
                   json_each(CASE WHEN json_valid(pi_history_json) THEN pi_history_json END) AS message
                 WHERE session_id = ?1 AND CASE WHEN message.type = 'object' THEN
                   json_extract(message.value, '$.role') = 'assistant' END",
            )?;
            let rows = query.query_map([&usage.session], |row| {
                Ok((
                    row.get::<_, Option<f64>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            })?;
            let mut models = HashMap::new();
            for (timestamp, model) in rows.flatten() {
                if let Some((ts, model)) = timestamp
                    .filter(|ts| ts.is_finite())
                    .zip(model.filter(|model| !model.trim().is_empty()))
                {
                    models.entry(ts as i64).or_insert(model);
                }
            }
            legacy_models.insert(usage.session.clone(), models);
        }
        Ok(legacy_models[&usage.session].get(&usage.ts).cloned())
    }
}

impl Usage {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let count = |index| Ok::<_, rusqlite::Error>(row.get::<_, i64>(index)?.max(0) as u64);
        Ok(Self {
            id: row.get(0)?,
            session: row.get(1)?,
            model: row.get(2)?,
            ts: row.get(3)?,
            input: count(4)?,
            output: count(5)?,
            reasoning: count(6)?,
            cache_read: count(7)?,
            cache_write: count(8)?,
            turn: row.get(9)?,
        })
    }

    fn anchor(&self) -> u64 {
        fnv1a64(
            format!(
                "{:?}",
                (
                    &self.session,
                    &self.model,
                    self.ts,
                    self.input,
                    self.output,
                    self.reasoning,
                    self.cache_read,
                    self.cache_write,
                    &self.turn,
                )
            )
            .as_bytes(),
        )
    }
}

fn add_event(batch: &mut Batch, event: UsageEvent, meta: SessionMeta) {
    batch
        .sessions
        .entry(meta.session_id.clone())
        .and_modify(|session| {
            session.started_ms = session.started_ms.min(meta.started_ms);
            session.last_active_ms = session.last_active_ms.max(meta.last_active_ms);
            if meta.git_branch.is_some() {
                session.git_branch.clone_from(&meta.git_branch);
            }
        })
        .or_insert(meta);
    batch.events.push(event);
}

fn revision(event: &UsageEvent, metadata: &SessionMeta) -> u64 {
    fnv1a64(format!("{event:?}{metadata:?}").as_bytes())
}

fn timing(message: &Value) -> (Option<i64>, Option<i64>) {
    let usage = &message["usage"];
    let Some(request) = usage["request_duration_ms"]
        .as_f64()
        .filter(|ms| ms.round() > 0.0 && *ms < i64::MAX as f64)
    else {
        return (None, None);
    };
    let ttft = usage["decode_duration_ms"]
        .as_f64()
        .filter(|decode| (0.0..=request).contains(decode))
        .map(|decode| (request - decode).round() as i64);
    (Some(request.round() as i64), ttft)
}
