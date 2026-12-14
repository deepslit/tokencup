use std::collections::{BTreeMap, HashSet};

use rusqlite::{params, Connection, TransactionBehavior};
use tokencup_model::{
    CaptureBatch, ErrorKind, FileCursor, Harness, SessionFactKind, TurnOutcome, UsageEvent,
};

use crate::{Store, StoreResult};

pub(crate) fn error_code(kind: ErrorKind) -> u8 {
    match kind {
        ErrorKind::RateLimit => 1,
        ErrorKind::Overloaded => 2,
        ErrorKind::ContextOverflow => 3,
        ErrorKind::Auth => 4,
        ErrorKind::Network => 5,
        ErrorKind::Timeout => 6,
        ErrorKind::Other => 7,
    }
}

pub(crate) fn error_kind(code: u8) -> Option<ErrorKind> {
    match code {
        1 => Some(ErrorKind::RateLimit),
        2 => Some(ErrorKind::Overloaded),
        3 => Some(ErrorKind::ContextOverflow),
        4 => Some(ErrorKind::Auth),
        5 => Some(ErrorKind::Network),
        6 => Some(ErrorKind::Timeout),
        7 => Some(ErrorKind::Other),
        _ => None,
    }
}

/// Collapse a write batch to one upsert per session and model.
#[derive(Default)]
pub(crate) struct SessionModels(BTreeMap<(Harness, String, String), u64>);

impl SessionModels {
    pub(crate) fn observe(&mut self, event: &UsageEvent) {
        if !event.capture.observed || matches!(event.model.as_str(), "unknown" | "" | "<synthetic>")
        {
            return;
        }
        let key = (event.harness, event.session_id.clone(), event.model.clone());
        let peak = self.0.entry(key).or_default();
        *peak = (*peak).max(event.tokens.context());
    }

    pub(crate) fn write(self, conn: &Connection) -> StoreResult<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        let mut stmt = conn.prepare_cached(
            "INSERT INTO captured_session_models VALUES (?, ?, ?, ?)
             ON CONFLICT DO UPDATE SET peak_context = excluded.peak_context
             WHERE excluded.peak_context > peak_context",
        )?;
        for ((harness, session, model), peak) in self.0 {
            stmt.execute(params![harness.as_str(), session, model, peak])?;
        }
        Ok(())
    }
}

pub(crate) fn archive_errors(conn: &Connection, cutoff: i64) -> StoreResult<()> {
    conn.prepare_cached(
        "INSERT INTO archived_daily_error_kinds
         SELECT local_date, harness, COALESCE(cwd, '__unknown__'), model, route, error_kind, COUNT(*)
         FROM routed_events WHERE ts_ms < ? AND imported = 0 AND error_kind IS NOT NULL
         GROUP BY 1, 2, 3, 4, 5, 6
         ON CONFLICT DO UPDATE SET requests = requests + excluded.requests",
    )?.execute([cutoff])?;
    // Match request retention for the detailed capture tables.
    let mut removed = 0;
    for sql in [
        "DELETE FROM captured_turns WHERE started_ms < ? AND ended_ms < ?1",
        "DELETE FROM captured_tools WHERE started_ms < ? AND COALESCE(ended_ms, started_ms) < ?1",
    ] {
        removed += conn.prepare_cached(sql)?.execute([cutoff])?;
    }
    if removed != 0 {
        crate::wrapped::advance_capture_revision(conn)?;
    }
    Ok(())
}

impl Store {
    pub(crate) fn write_capture(
        &mut self,
        cursor: Option<FileCursor>,
        harness: Harness,
        session: &str,
        source: &str,
        batch: CaptureBatch,
        retained: bool,
    ) -> StoreResult<()> {
        self.write_capture_checkpoint(harness, session, source, batch, retained, |conn| {
            if let Some(cursor) = cursor {
                crate::write_cursor(conn, cursor)?;
            }
            Ok(())
        })
    }

    pub(crate) fn write_capture_checkpoint(
        &mut self,
        harness: Harness,
        session: &str,
        source: &str,
        batch: CaptureBatch,
        retained: bool,
        checkpoint: impl FnOnce(&rusqlite::Connection) -> StoreResult<()>,
    ) -> StoreResult<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if batch.reset
            || !batch.turns.is_empty()
            || !batch.tools.is_empty()
            || !batch.facts.is_empty()
        {
            crate::wrapped::advance_capture_revision(&tx)?;
        }
        let harness = harness.as_str();
        if batch.reset {
            for sql in [
                "DELETE FROM captured_turns WHERE harness = ? AND session_id = ? AND source_id = ?",
                "DELETE FROM captured_tools WHERE harness = ? AND session_id = ? AND source_id = ?",
                "DELETE FROM captured_session_facts WHERE harness = ? AND session_id = ? AND source_id = ?",
            ] {
                tx.prepare_cached(sql)?.execute(params![harness, session, source])?;
            }
        }
        // An upgrade replay must not resurrect turn/tool detail from pruned sessions.
        let first: Option<i64> = if retained && (!batch.turns.is_empty() || !batch.tools.is_empty())
        {
            tx.prepare_cached(
                "SELECT MIN(first_ms) FROM read_sessions_hours WHERE harness = ? AND session_id = ?",
            )?.query_row(params![harness, session], |row| row.get(0))?
        } else {
            Some(i64::MIN)
        };
        if let Some(first) = first {
            let mut turns = tx.prepare_cached(
                "INSERT INTO captured_turns VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT DO UPDATE SET started_ms = excluded.started_ms, ended_ms = excluded.ended_ms,
                 prompts = excluded.prompts, prompt_chars = excluded.prompt_chars,
                 generation_ms = excluded.generation_ms, tool_ms = excluded.tool_ms, other_ms = excluded.other_ms,
                 model_calls = excluded.model_calls, tool_calls = excluded.tool_calls, outcome = excluded.outcome\n                 WHERE excluded.ended_ms >= captured_turns.ended_ms"
            )?;
            let mut seen_turns = HashSet::new();
            for turn in batch
                .turns
                .into_iter()
                .rev()
                .filter(|turn| turn.ended_ms >= first)
            {
                if !seen_turns.insert(turn.id.clone()) {
                    continue;
                }
                let outcome = match turn.outcome {
                    TurnOutcome::Completed => "completed",
                    TurnOutcome::Interrupted => "interrupted",
                    TurnOutcome::Error => "error",
                };
                turns.execute(params![
                    harness,
                    session,
                    source,
                    turn.id,
                    turn.started_ms,
                    turn.ended_ms,
                    turn.prompts,
                    turn.prompt_chars,
                    turn.generation_ms,
                    turn.tool_ms,
                    turn.other_ms,
                    turn.model_calls,
                    turn.tool_calls,
                    outcome
                ])?;
            }
            if !batch.tools.is_empty() {
                let mut tools = tx.prepare_cached(
                    "INSERT INTO captured_tools VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                     ON CONFLICT DO UPDATE SET turn_id = excluded.turn_id, name = excluded.name,
                     started_ms = excluded.started_ms, ended_ms = excluded.ended_ms,
                     success = excluded.success, command = excluded.command
                     WHERE captured_tools.ended_ms IS NULL OR excluded.ended_ms >= captured_tools.ended_ms",
                )?;
                let mut clear = tx.prepare_cached(
                    "DELETE FROM captured_edits WHERE harness = ? AND session_id = ? AND source_id = ? AND tool_id = ?",
                )?;
                let mut edits = tx.prepare_cached(
                    "INSERT INTO captured_edits VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                     ON CONFLICT DO UPDATE SET extension = excluded.extension,
                       lines_added = lines_added + excluded.lines_added,
                       lines_removed = lines_removed + excluded.lines_removed",
                )?;
                let mut seen_tools = HashSet::new();
                for tool in batch
                    .tools
                    .into_iter()
                    .rev()
                    .filter(|tool| tool.ended_ms.unwrap_or(tool.started_ms) >= first)
                {
                    if !seen_tools.insert(tool.id.clone()) {
                        continue;
                    }
                    tools.execute(params![
                        harness,
                        session,
                        source,
                        tool.id,
                        tool.turn_id,
                        tool.name,
                        tool.started_ms,
                        tool.ended_ms,
                        tool.success,
                        tool.command
                    ])?;
                    if !tool.edits.is_empty()
                        || matches!(tool.name.as_str(), "Edit" | "Write" | "apply_patch")
                    {
                        clear.execute(params![harness, session, source, tool.id])?;
                    }
                    for edit in tool.edits {
                        edits.execute(params![
                            harness,
                            session,
                            source,
                            tool.id,
                            edit.path,
                            edit.extension,
                            edit.added,
                            edit.removed
                        ])?;
                    }
                }
            }
        }
        if !batch.facts.is_empty() {
            let mut facts = tx.prepare_cached(
                "INSERT INTO captured_session_facts VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT DO UPDATE SET ts_ms = excluded.ts_ms, kind = excluded.kind, trigger = excluded.trigger,
                     duration_ms = excluded.duration_ms",
            )?;
            for fact in batch.facts {
                let kind = match fact.kind {
                    SessionFactKind::Compaction => "compaction",
                    SessionFactKind::SubagentSpawn => "subagent_spawn",
                    SessionFactKind::Resume => "resume",
                    SessionFactKind::Fork => "fork",
                };
                facts.execute(params![
                    harness,
                    session,
                    source,
                    fact.id,
                    fact.ts_ms,
                    kind,
                    fact.trigger,
                    fact.duration_ms
                ])?;
            }
        }
        checkpoint(&tx)?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use tokencup_collector::{claude::ClaudeSource, codex::CodexSource};
    use tokencup_model::{BreakdownBy, ErrorKind, RequestQuery, TimeRange, UsageSource};

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn captures_private_details_and_replays_by_identity() -> TestResult {
        for harness in [Harness::Claude, Harness::Codex] {
            let root = tempfile::tempdir()?;
            let (directory, fixture, source): (&str, &str, Box<dyn UsageSource>) = match harness {
                Harness::Claude => (
                    "projects/test",
                    include_str!("../../../fixtures/claude/capture.jsonl"),
                    Box::new(ClaudeSource::new(root.path())),
                ),
                Harness::Codex => (
                    "sessions",
                    include_str!("../../../fixtures/codex/capture.jsonl"),
                    Box::new(CodexSource::new(root.path())),
                ),
                _ => unreachable!(),
            };
            std::fs::create_dir_all(root.path().join(directory))?;
            let path = root.path().join(directory).join("capture.jsonl");
            let split = fixture.match_indices('\n').nth(5).unwrap().0 + 1;
            std::fs::write(&path, &fixture[..split])?;
            let mut store = Store::open_in_memory()?;
            let first = store.sync_usage_source(source.as_ref(), 1)?;
            assert!(first.errors.is_empty());
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)?
                .write_all(&fixture.as_bytes()[split..])?;
            let second = store.sync_usage_source(source.as_ref(), 1)?;
            assert!(second.errors.is_empty());
            let snapshots = |s: &Store| -> StoreResult<(u64, u64, u64)> {
                let count = |table| {
                    s.conn
                        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                            row.get(0)
                        })
                };
                Ok((
                    count("captured_turns")?,
                    count("captured_tools")?,
                    count("captured_edits")?,
                ))
            };
            if harness == Harness::Claude {
                // Simulate the old Claude parser, which skipped errors without token usage.
                let tx = store.conn.transaction()?;
                let (contribution, ..) = tx.query_row(
                    &format!(
                        "SELECT {} FROM events WHERE id = 'claude:api-error'",
                        crate::events::PREVIOUS_COLUMNS
                    ),
                    [],
                    crate::events::read_previous,
                )?;
                crate::rollups::RollupWriter::new(&tx)?.remove(&contribution)?;
                tx.execute("DELETE FROM events WHERE id = 'claude:api-error'", [])?;
                crate::heavy_reads::refresh(&tx)?;
                tx.commit()?;
            }
            let before = snapshots(&store)?;
            let replayed = store.sync_usage_source(source.as_ref(), 2)?;
            assert!(replayed.errors.is_empty());
            assert_eq!(
                replayed.events_inserted,
                usize::from(harness == Harness::Claude)
            );
            assert_eq!(snapshots(&store)?, before);
            assert_eq!((before.1, before.2), (2, 1));
            assert_eq!(
                store.sync_usage_source(source.as_ref(), 2)?.files_changed,
                0
            );
            let edit = store.conn.query_row(
                "SELECT path, extension, lines_added, lines_removed FROM captured_edits",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, u64>(2)?,
                        row.get::<_, u64>(3)?,
                    ))
                },
            )?;
            assert_eq!(edit, ("src/example.rs".into(), "rs".into(), 2, 1));
            let shell = store.conn.query_row("SELECT command, success, ended_ms - started_ms FROM captured_tools WHERE name = 'Bash'", [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?, row.get::<_, i64>(2)?)))?;
            assert_eq!(shell, ("cargo".into(), false, 2000));
            let turn = store.conn.query_row("SELECT prompts, prompt_chars, model_calls, tool_calls,
                generation_ms, tool_ms, other_ms, ended_ms - started_ms FROM captured_turns WHERE outcome = 'interrupted'", [],
                |row| Ok((row.get::<_, u64>(0)?, row.get::<_, u64>(1)?, row.get::<_, u64>(2)?,
                    row.get::<_, u64>(3)?, row.get::<_, u64>(4)?, row.get::<_, u64>(5)?,
                    row.get::<_, u64>(6)?, row.get::<_, u64>(7)?)))?;
            assert_eq!(turn.0, 1);
            assert_eq!(turn.1, "capture-private-prompt 界".chars().count() as u64);
            assert_eq!(turn.3, 2);
            let expected = if harness == Harness::Claude {
                (2, 4000, 3000, 1000, 8000)
            } else {
                (3, 7000, 4000, 2000, 13000)
            };
            assert_eq!((turn.2, turn.4, turn.5, turn.6, turn.7), expected);
            let compaction = store.conn.query_row(
                "SELECT trigger, duration_ms FROM captured_session_facts WHERE kind = 'compaction'",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?)),
            )?;
            assert_eq!(
                compaction,
                if harness == Harness::Claude {
                    ("auto".into(), 210)
                } else {
                    ("manual".into(), 360)
                }
            );
            let peak: u64 = store.conn.query_row(
                "SELECT peak_context FROM captured_session_models",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(peak, if harness == Harness::Claude { 60 } else { 80 });

            let range = TimeRange {
                from_ms: 1_000_000_000_000,
                to_ms: 2_000_000_000_000,
            };
            let query: RequestQuery =
                serde_json::from_value(serde_json::json!({"range":range, "limit":20}))?;
            let page = store.request_page(&query, None, &[])?;
            let error = page.rows.iter().find_map(|row| row.error_kind).unwrap();
            assert_eq!(
                error,
                if harness == Harness::Claude {
                    ErrorKind::RateLimit
                } else {
                    ErrorKind::Network
                }
            );
            assert_eq!(
                page.rows.iter().filter_map(|row| row.context_tokens).max(),
                Some(peak)
            );
            assert!(page.rows.iter().any(|r| r.effort.as_deref()
                == Some(if harness == Harness::Claude {
                    "high"
                } else {
                    "xhigh"
                })));
            let mut errors = Vec::new();
            store.analytics_error_kinds(
                range,
                Default::default(),
                Some(BreakdownBy::Harness),
                |_, h, _, _, k, n| errors.push((h, k, n)),
            )?;
            assert_eq!(errors, vec![(harness, error, 1)]);
            for query in [
                "SELECT * FROM captured_turns",
                "SELECT * FROM captured_tools",
                "SELECT * FROM captured_edits",
                "SELECT * FROM captured_session_facts",
                "SELECT * FROM captured_session_models",
                "SELECT capture_observed, error_kind, effort FROM events",
            ] {
                let mut stmt = store.conn.prepare(query)?;
                let columns = stmt.column_count();
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    for column in 0..columns {
                        use rusqlite::types::ValueRef;
                        if let ValueRef::Text(bytes) | ValueRef::Blob(bytes) =
                            row.get_ref(column)?
                        {
                            assert!(
                                !bytes
                                    .windows(b"capture-private-".len())
                                    .any(|window| window == b"capture-private-"),
                                "private fixture payload found in {query}"
                            );
                        }
                    }
                }
            }
            store.prune_events_before(range.to_ms)?;
            assert!(store.request_page(&query, None, &[])?.rows.is_empty());
            let mut archived = Vec::new();
            store.analytics_archived_error_kinds(
                ("2026-12-04", "2026-12-06"),
                Default::default(),
                Some(BreakdownBy::Harness),
                |_, h, _, _, k, n| {
                    archived.push((h, k, n));
                    Ok(())
                },
            )?;
            assert_eq!(archived, vec![(harness, error, 1)]);
            assert_eq!(snapshots(&store)?, (0, 0, 0));
        }
        Ok(())
    }
}
