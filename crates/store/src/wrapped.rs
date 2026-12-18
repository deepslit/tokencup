//! Narrow local-only inputs for Year Wrapped. No prompt or title columns.

use rusqlite::{params, Connection, OptionalExtension};
use tokencup_model::{Harness, NamedCount, TimeRange};

use crate::{read_harness, Store, StoreResult};

pub type SessionKey = (Harness, String);

pub struct Turn {
    pub session: SessionKey,
    pub started_ms: i64,
    pub ended_ms: i64,
    pub prompts: u32,
    pub prompt_chars: u64,
    pub model_calls: u32,
    pub tool_calls: u32,
    pub interrupted: bool,
}

pub struct Tool {
    pub session: SessionKey,
    pub name: String,
    pub command: Option<String>,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    pub success: Option<bool>,
}

pub struct Edit {
    pub ts_ms: i64,
    pub project: Option<String>,
    pub path: String,
    pub extension: Option<String>,
    pub added: u64,
    pub removed: u64,
}

// SQLite evaluates the uncorrelated test once. The common case with no
// hidden projects avoids two point lookups for every captured tool.
const VISIBLE_SESSION: &str = "(NOT EXISTS (SELECT 1 FROM projects WHERE hidden) OR NOT EXISTS (
    SELECT 1 FROM sessions s JOIN projects p ON p.id = s.project_id
    WHERE s.harness = c.harness AND s.session_id = c.session_id AND p.hidden
))";

const CAPTURE_REVISION: &str = "wrapped.capture_revision";

pub(crate) fn advance_capture_revision(conn: &Connection) -> StoreResult<()> {
    conn.prepare_cached(
        "INSERT INTO kv (key, value) VALUES (?, '1')
         ON CONFLICT (key) DO UPDATE SET value = CAST(value AS INTEGER) + 1",
    )?
    .execute([CAPTURE_REVISION])?;
    Ok(())
}

const USAGE_REPLAY_REVISION: &str = "wrapped.usage_replay_revision";

/// A finished usage replay can rename models or remove requests of past days
/// without a newer request or a cursor change.
pub(crate) fn advance_usage_replay_revision(conn: &Connection) -> StoreResult<()> {
    conn.prepare_cached(
        "INSERT INTO kv (key, value) VALUES (?, '1')
         ON CONFLICT (key) DO UPDATE SET value = CAST(value AS INTEGER) + 1",
    )?
    .execute([USAGE_REPLAY_REVISION])?;
    Ok(())
}

impl Store {
    pub fn wrapped_capture_revision(&self) -> StoreResult<u64> {
        Ok(self.kv_get(CAPTURE_REVISION)?.unwrap_or_default())
    }

    pub fn wrapped_usage_replay_revision(&self) -> StoreResult<u64> {
        Ok(self.kv_get(USAGE_REPLAY_REVISION)?.unwrap_or_default())
    }

    /// Detect committed file changes, including cursors that produced no requests.
    pub fn wrapped_cursor_stamp(&self) -> StoreResult<(u64, Option<i64>, i64)> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT COUNT(*), MAX(mtime_ms), COALESCE(SUM(byte_offset), 0)
                 FROM cursors WHERE key NOT LIKE 'sync.replay.%'",
            )?
            .query_row([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?)
    }

    pub fn wrapped_session_project(&self, session: &SessionKey) -> StoreResult<Option<String>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT p.name FROM sessions s JOIN projects p ON p.id = s.project_id
                 WHERE s.harness = ? AND s.session_id = ? AND NOT p.hidden",
            )?
            .query_row(params![session.0.as_str(), session.1], |row| row.get(0))
            .optional()?)
    }

    pub fn wrapped_turns(&self, range: TimeRange, earliest_end: i64) -> StoreResult<Vec<Turn>> {
        let sql = format!(
            "SELECT harness, session_id, started_ms, ended_ms, prompts, prompt_chars,
                    model_calls, tool_calls, outcome = 'interrupted'
             FROM captured_turns c WHERE started_ms < ?2
               AND (started_ms >= ?1 OR ended_ms >= ?3) AND {VISIBLE_SESSION}
             ORDER BY harness, session_id, started_ms, ended_ms, source_id, id"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![range.from_ms, range.to_ms, earliest_end], |row| {
            Ok(Turn {
                session: (read_harness(row, 0)?, row.get(1)?),
                started_ms: row.get(2)?,
                ended_ms: row.get(3)?,
                prompts: row.get(4)?,
                prompt_chars: row.get(5)?,
                model_calls: row.get(6)?,
                tool_calls: row.get(7)?,
                interrupted: row.get(8)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn wrapped_tools(&self, range: TimeRange, mut visit: impl FnMut(Tool)) -> StoreResult<()> {
        let sql = format!(
            "SELECT harness, session_id, name, command, started_ms, ended_ms, success
             FROM captured_tools c WHERE started_ms < ?2
               AND (started_ms >= ?1 OR ended_ms >= ?1) AND {VISIBLE_SESSION}
             ORDER BY harness, session_id, started_ms, source_id, id"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params![range.from_ms, range.to_ms])?;
        while let Some(row) = rows.next()? {
            visit(Tool {
                session: (read_harness(row, 0)?, row.get(1)?),
                name: row.get(2)?,
                command: row.get(3)?,
                started_ms: row.get(4)?,
                ended_ms: row.get(5)?,
                success: row.get(6)?,
            });
        }
        Ok(())
    }

    // Drive the join from the much smaller edits table. Non-editing tools
    // (including every shell invocation) need no lookup in captured_edits.
    pub fn wrapped_edits(&self, range: TimeRange, mut visit: impl FnMut(Edit)) -> StoreResult<()> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT t.started_ms, p.name, e.path, e.extension, e.lines_added, e.lines_removed
             FROM captured_edits e CROSS JOIN captured_tools t
               ON (e.harness, e.session_id, e.source_id, e.tool_id) =
                  (t.harness, t.session_id, t.source_id, t.id)
             LEFT JOIN sessions s ON s.harness = t.harness AND s.session_id = t.session_id
             LEFT JOIN projects p ON p.id = s.project_id
             WHERE t.started_ms >= ? AND t.started_ms < ? AND p.hidden IS NOT TRUE",
        )?;
        let mut rows = stmt.query(params![range.from_ms, range.to_ms])?;
        while let Some(row) = rows.next()? {
            visit(Edit {
                ts_ms: row.get(0)?,
                project: row.get(1)?,
                path: row.get(2)?,
                extension: row.get(3)?,
                added: row.get(4)?,
                removed: row.get(5)?,
            });
        }
        Ok(())
    }

    pub fn wrapped_session_facts(&self, range: TimeRange) -> StoreResult<Vec<NamedCount>> {
        let sql = format!(
            "SELECT kind, COUNT(*) FROM captured_session_facts c
             WHERE ts_ms >= ? AND ts_ms < ? AND {VISIBLE_SESSION}
             GROUP BY kind ORDER BY COUNT(*) DESC, kind"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![range.from_ms, range.to_ms], |row| {
            Ok(NamedCount {
                name: row.get(0)?,
                count: row.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Check whether an all-device model day has complete local timestamp detail.
    /// Requests of a model in every mode.
    pub fn wrapped_model_requests(&self, model: &str, day: TimeRange) -> StoreResult<u64> {
        let mut sql = String::from("SELECT COUNT(*) FROM events
             WHERE ts_ms >= ? AND ts_ms < ? AND NOT imported
               AND (project_id IS NULL OR project_id NOT IN (SELECT id FROM projects WHERE hidden))");
        let mut values = vec![day.from_ms.into(), day.to_ms.into()];
        crate::append_models(
            &mut sql,
            &mut values,
            tokencup_model::ServiceTier::all_modes(model),
        );
        Ok(self
            .conn
            .prepare_cached(&sql)?
            .query_row(rusqlite::params_from_iter(values), |row| row.get(0))?)
    }

    pub fn wrapped_requests(
        &self,
        range: TimeRange,
        mut visit: impl FnMut(SessionKey, i64, String, bool),
    ) -> StoreResult<()> {
        // The timestamp index doesn't cover these columns. For a broad year
        // interleaved by session it can revisit each data page dozens of times.
        // Count via the narrow index first. A sequential read plus SQLite's
        // bounded sorter wins for dense ranges. Keep the index for sparse years.
        let bounds = params![range.from_ms, range.to_ms];
        let dense: bool = self
            .conn
            .prepare_cached(
                "SELECT CASE
                 WHEN NOT EXISTS (SELECT 1 FROM events WHERE ts_ms < ?1)
                  AND NOT EXISTS (SELECT 1 FROM events WHERE ts_ms >= ?2) THEN 1
                 WHEN NOT EXISTS (SELECT 1 FROM events WHERE ts_ms >= ?1 AND ts_ms < ?2) THEN 0
                 ELSE (SELECT count(*) FROM events WHERE ts_ms >= ?1 AND ts_ms < ?2) * 2
                      > (SELECT count(*) FROM events) END",
            )?
            .query_row(bounds, |row| row.get(0))?;
        let plan = if dense { "NOT INDEXED" } else { "" };
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT harness, session_id, ts_ms, model, imported FROM events {plan}
             WHERE ts_ms >= ? AND ts_ms < ?
               AND (project_id IS NULL OR project_id NOT IN (SELECT id FROM projects WHERE hidden))
             ORDER BY ts_ms",
        ))?;
        let mut rows = stmt.query(params![range.from_ms, range.to_ms])?;
        while let Some(row) = rows.next()? {
            visit(
                (read_harness(row, 0)?, row.get(1)?),
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            );
        }
        Ok(())
    }
}
