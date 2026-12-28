use std::collections::{BTreeSet, HashMap};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use tokencup_collector::history::{Cursor, Page, Row, Unit, SOURCES};
use tokencup_collector::project::ProjectResolver;
use tokencup_model::{Harness, Pricer, UsageEvent};

use crate::events::{current_offset, local_time, read_previous, PREVIOUS_COLUMNS};
use crate::rollups::RollupWriter;
use crate::{Store, StoreResult};

mod buckets;
mod routes;
pub use routes::CcSwitchRoutes;
mod insert;
mod stats;
pub use stats::SourceUsage;

pub(super) const DAY: i64 = 86_400_000;
const LEGACY_KEY: &str = "cc-switch:history";
const CLAUDE_OTEL: &str = "claude-otel";
const CODEX_OTEL: &str = "codex-otel";

fn cursor_key(id: &str) -> String {
    format!("history:cursor:{id}")
}

#[derive(Default)]
pub struct Changes {
    pub inserted: usize,
    pub removed: usize,
}

impl Changes {
    pub fn changed(&self) -> bool {
        self.inserted > 0 || self.removed > 0
    }
}

pub(super) struct Active {
    source: String,
    provider_id: Option<String>,
    rank: u8,
    message: Option<String>,
    local_date: Option<chrono::NaiveDate>,
    event: UsageEvent,
}

#[derive(Default)]
pub(crate) struct Affected {
    sessions: BTreeSet<(String, String)>,
    messages: BTreeSet<String>,
    times: BTreeSet<(String, i64)>,
}

impl Affected {
    pub(crate) fn collector_event(&mut self, event: &UsageEvent, previous: Option<i64>) {
        self.sessions
            .insert((event.harness.as_str().into(), event.session_id.clone()));
        if event.harness == Harness::Claude {
            if let Some(message) = event.id.strip_prefix("claude:") {
                self.messages.insert(message.into());
            }
        }
        self.time(event.harness.as_str(), event.ts_ms);
        if let Some(ts) = previous {
            self.time(event.harness.as_str(), ts);
        }
    }

    /// A collector row that was removed, so history claims on it are resolved again.
    pub(crate) fn collector_removed(&mut self, harness: &str, session: &str, ts: i64) {
        self.sessions.insert((harness.into(), session.into()));
        self.time(harness, ts);
    }

    fn time(&mut self, harness: &str, ts: i64) {
        self.times
            .insert((harness.into(), ts.div_euclid(DAY) * DAY));
    }

    fn candidate(&mut self, key: &Claim) {
        if key.rank <= 3 {
            self.sessions
                .insert((key.harness.clone(), key.session.clone()));
        }
        if let Some(message) = &key.message {
            self.messages.insert(message.clone());
        }
        self.time(&key.harness, key.from_ms);
        if key.to_ms > key.from_ms {
            self.time(&key.harness, key.to_ms - 1);
        }
    }
}

struct Claim {
    harness: String,
    rank: u8,
    session: String,
    message: Option<String>,
    from_ms: i64,
    to_ms: i64,
}

fn claim(row: &rusqlite::Row<'_>, from: usize) -> rusqlite::Result<Claim> {
    Ok(Claim {
        harness: row.get(from)?,
        rank: row.get(from + 1)?,
        session: row.get(from + 2)?,
        message: row.get(from + 3)?,
        from_ms: row.get(from + 4)?,
        to_ms: row.get(from + 5)?,
    })
}

impl Store {
    /// Native logs and OTLP have different event IDs. Prefer the entire native
    /// session even when its first usage arrives long after a telemetry batch.
    pub fn record_otel(&mut self, events: &[UsageEvent]) -> StoreResult<Changes> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut affected = Affected::default();
        {
            let mut add = tx.prepare_cached(
                "INSERT OR IGNORE INTO history_candidates
                    (id,source,priority,part,harness,rank,session_id,message_id,from_ms,to_ms,model,payload)
                 SELECT ?1, ?2, ?3, 'live', ?8, 3, ?4, NULL, ?5, ?5, ?6, ?7
                 WHERE NOT EXISTS (SELECT 1 FROM events
                     WHERE harness=?8 AND session_id=?4 AND imported=0)"
            )?;
            for event in events {
                let source = match event.harness {
                    Harness::Claude if event.id.starts_with("claude-otel:") => CLAUDE_OTEL,
                    Harness::Codex if event.id.starts_with("codex-otel:") => CODEX_OTEL,
                    _ => continue,
                };
                let harness = event.harness.as_str();
                if add.execute(params![
                    event.id,
                    source,
                    SOURCES.len(),
                    event.session_id,
                    event.ts_ms,
                    event.model,
                    serde_json::to_string(event)?,
                    harness
                ])? > 0
                {
                    affected
                        .sessions
                        .insert((harness.into(), event.session_id.clone()));
                    affected.time(harness, event.ts_ms);
                }
            }
        }
        if affected.sessions.is_empty() {
            return Ok(Changes::default());
        }
        let changes = reconcile(&tx, &mut self.resolver, self.pricer.as_deref(), affected)?;
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        Ok(changes)
    }

    pub fn history_cursor(&self, id: &str) -> StoreResult<Cursor> {
        if let Some(cursor) = self.kv_get(&cursor_key(id))? {
            return Ok(cursor);
        }
        if id == "cc-switch" {
            let legacy: Option<serde_json::Value> = self.kv_get(LEGACY_KEY)?;
            if let Some(position) = legacy
                .as_ref()
                .and_then(|value| value.get("position"))
                .filter(|v| !v.is_null())
            {
                return Ok(Cursor {
                    position: Some(position.clone()),
                    ..Cursor::default()
                });
            }
        }
        Ok(Cursor::default())
    }

    pub fn record_history_cursor(&mut self, id: &str, cursor: &Cursor) -> StoreResult<()> {
        self.kv_set(&cursor_key(id), cursor)
    }

    /// Each page commits its candidate rows, winners, rollups and cursor together.
    pub fn apply_history_page(
        &mut self,
        id: &str,
        page: Page,
        cursor: &Cursor,
    ) -> StoreResult<Changes> {
        self.apply_history_page_with_routes(id, page, cursor, &HashMap::new())
    }

    pub fn apply_history_page_with_routes(
        &mut self,
        id: &str,
        page: Page,
        cursor: &Cursor,
        routes: &HashMap<String, String>,
    ) -> StoreResult<Changes> {
        // Each page is independently durable. Defer WAL checkpoints during a
        // burst so backfill does not repeatedly sync the same database pages.
        let checkpoint: u32 = self
            .conn
            .pragma_query_value(None, "wal_autocheckpoint", |row| row.get(0))?;
        self.conn
            .pragma_update(None, "wal_autocheckpoint", checkpoint.max(32_768))?;
        let result = self.apply_history_page_inner(id, page, cursor, routes);
        self.conn
            .pragma_update(None, "wal_autocheckpoint", checkpoint)?;
        result
    }

    fn apply_history_page_inner(
        &mut self,
        id: &str,
        page: Page,
        cursor: &Cursor,
        routes: &HashMap<String, String>,
    ) -> StoreResult<Changes> {
        let Some(priority) = SOURCES.iter().position(|source| source.id == id) else {
            return Ok(Changes::default());
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut affected = Affected::default();
        let mut removed = 0;
        if page.reset {
            removed += clear_candidates(&tx, id, Some(page.part), &mut affected)?;
        }
        {
            let mut lookup = tx.prepare_cached(
                "SELECT payload, harness, rank, session_id, message_id, from_ms, to_ms, imported_route FROM history_candidates WHERE id = ?"
            )?;
            let mut upsert = tx.prepare_cached(
                "INSERT INTO history_candidates VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(id) DO UPDATE SET harness=excluded.harness, rank=excluded.rank, session_id=excluded.session_id,
                 message_id=excluded.message_id, from_ms=excluded.from_ms, to_ms=excluded.to_ms,
                 model=excluded.model, payload=excluded.payload, imported_route=excluded.imported_route"
            )?;
            for Row {
                event,
                unit,
                message_id,
            } in page.rows
            {
                let provider_id = routes.get(&event.id);
                let (rank, end, model) = match unit {
                    Unit::Session { rank } => (rank, event.ts_ms, event.model.as_str()),
                    Unit::Message => (4, event.ts_ms, event.model.as_str()),
                    Unit::Bucket {
                        end_ms, unmodelled, ..
                    } => (
                        5,
                        end_ms,
                        if unmodelled { "" } else { event.model.as_str() },
                    ),
                };
                let payload = serde_json::to_string(&event)?;
                let existing = lookup
                    .query_row([&event.id], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            claim(row, 1)?,
                            row.get::<_, Option<String>>(7)?,
                        ))
                    })
                    .optional()?;
                if let Some((old_payload, old_key, old_provider)) = existing {
                    if old_payload == payload
                        && old_key.rank == rank
                        && old_key.to_ms == end
                        && old_key.message == message_id
                        && old_provider.as_ref() == provider_id
                    {
                        continue;
                    }
                    affected.candidate(&old_key);
                    removed += delete_active(&tx, "id = ?1", [&event.id], &mut affected)?;
                }
                let key = Claim {
                    harness: event.harness.as_str().into(),
                    rank,
                    session: event.session_id,
                    message: message_id,
                    from_ms: event.ts_ms,
                    to_ms: end,
                };
                upsert.execute(params![
                    event.id,
                    id,
                    priority,
                    page.part,
                    key.harness,
                    key.rank,
                    key.session,
                    key.message,
                    key.from_ms,
                    key.to_ms,
                    model,
                    payload,
                    provider_id
                ])?;
                affected.candidate(&key);
            }
        }
        let mut changes = reconcile(&tx, &mut self.resolver, self.pricer.as_deref(), affected)?;
        changes.removed += removed;
        crate::write_kv(&tx, &cursor_key(id), cursor)?;
        if id == "cc-switch" {
            tx.execute("DELETE FROM kv WHERE key = ?", [LEGACY_KEY])?;
        }
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        Ok(changes)
    }

    pub fn clear_history_source(&mut self, id: &str) -> StoreResult<Changes> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changes = remove_source(&tx, id, &mut self.resolver, self.pricer.as_deref())?;
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        Ok(changes)
    }

    pub fn has_history_source(&self, id: &str) -> StoreResult<bool> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM history_candidates WHERE source = ?1)
              OR EXISTS(SELECT 1 FROM kv WHERE key = ?2 OR (?1 = 'cc-switch' AND key = ?3))",
            )?
            .query_row(params![id, cursor_key(id), LEGACY_KEY], |row| row.get(0))?)
    }

    /// Persist a switch change together with any required rollup correction.
    pub fn save_history_settings(
        &mut self,
        id: &str,
        enabled: bool,
        settings: &serde_json::Value,
    ) -> StoreResult<Changes> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::write_kv(&tx, "settings", settings)?;
        let changes = if enabled {
            Changes::default()
        } else {
            remove_source(&tx, id, &mut self.resolver, self.pricer.as_deref())?
        };
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        Ok(changes)
    }
}

fn remove_source(
    conn: &Connection,
    id: &str,
    resolver: &mut Option<ProjectResolver>,
    pricer: Option<&dyn Pricer>,
) -> StoreResult<Changes> {
    let mut affected = Affected::default();
    let removed = clear_candidates(conn, id, None, &mut affected)?;
    let mut changes = reconcile(conn, resolver, pricer, affected)?;
    changes.removed += removed;
    conn.execute("DELETE FROM kv WHERE key = ?", [cursor_key(id)])?;
    if id == "cc-switch" {
        conn.execute("DELETE FROM kv WHERE key = ?", [LEGACY_KEY])?;
    }
    Ok(changes)
}

fn clear_candidates(
    conn: &Connection,
    source: &str,
    part: Option<&str>,
    affected: &mut Affected,
) -> StoreResult<usize> {
    let filter = "source = ?1 AND (part = ?2 OR ?2 IS NULL)";
    let mut query = conn.prepare_cached(&format!(
        "SELECT harness, rank, session_id, message_id, from_ms, to_ms FROM history_candidates WHERE {filter}"
    ))?;
    let keys = query.query_map(params![source, part], |row| claim(row, 0))?;
    for key in keys {
        affected.candidate(&key?);
    }
    let removed = delete_active(
        conn,
        &format!("history_rank < 5 AND id IN (SELECT id FROM history_candidates WHERE {filter})"),
        params![source, part],
        affected,
    )?;
    conn.prepare_cached(&format!("DELETE FROM history_candidates WHERE {filter}"))?
        .execute(params![source, part])?;
    Ok(removed)
}

fn delete_active(
    conn: &Connection,
    filter: &str,
    args: impl rusqlite::Params,
    affected: &mut Affected,
) -> StoreResult<usize> {
    let mut query = conn.prepare_cached(&format!(
        "SELECT {PREVIOUS_COLUMNS}, rowid, history_message FROM events WHERE {filter} AND imported = 1"
    ))?;
    let rows = query
        .query_map(args, |row| {
            let (contribution, ts, _, _) = read_previous(row)?;
            Ok((
                contribution,
                ts,
                row.get::<_, i64>(18)?,
                row.get::<_, Option<String>>(19)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.is_empty() {
        return Ok(0);
    }
    let mut rollups = RollupWriter::new(conn)?;
    let mut delete = conn.prepare_cached("DELETE FROM events WHERE rowid = ?")?;
    for (contribution, ts, id, message) in &rows {
        affected.time(contribution.bucket.harness.as_str(), *ts);
        if let Some(message) = message {
            affected.messages.insert(message.clone());
        }
        rollups.remove(contribution)?;
        delete.execute([id])?;
    }
    Ok(rows.len())
}

pub(crate) fn has_candidates(conn: &Connection) -> StoreResult<bool> {
    Ok(conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM history_candidates)")?
        .query_row([], |row| row.get(0))?)
}

struct LegacyDays {
    offset: chrono::FixedOffset,
    covered: HashMap<(Harness, chrono::NaiveDate, String), bool>,
}

impl LegacyDays {
    fn covers(&mut self, conn: &Connection, event: &UsageEvent) -> StoreResult<bool> {
        let date = local_time(event.ts_ms, self.offset)?.date();
        let key = (event.harness, date, event.model.clone());
        if let Some(covered) = self.covered.get(&key) {
            return Ok(*covered);
        }
        let covered = conn.prepare_cached(
            "SELECT EXISTS (
                SELECT 1 FROM daily_rollups d WHERE d.local_date = ?1 AND d.harness = ?2 AND tokencup_base_model(d.model) = ?3
                  AND d.requests > COALESCE((SELECT SUM(s.requests) FROM rollup_sessions s
                    WHERE (s.local_date, s.harness, s.cwd, s.model) = (d.local_date, d.harness, d.cwd, d.model)), 0)
             )",
        )?.query_row(params![date.to_string(), event.harness.as_str(), event.model], |row| row.get(0))?;
        self.covered.insert(key, covered);
        Ok(covered)
    }
}

/// Resolve session claims before message claims, then recalculate the buckets
/// that intersect changed usage. All writes share the collector/import transaction.
pub(crate) fn reconcile(
    conn: &Connection,
    resolver: &mut Option<ProjectResolver>,
    pricer: Option<&dyn Pricer>,
    mut affected: Affected,
) -> StoreResult<Changes> {
    let mut changes = Changes::default();
    let mut active = Vec::new();
    let mut legacy = LegacyDays {
        offset: current_offset(),
        covered: HashMap::new(),
    };
    for (harness, session) in std::mem::take(&mut affected.sessions) {
        let mut winner = conn.prepare_cached(
            "SELECT source FROM history_candidates INDEXED BY history_session_claim WHERE harness = ?1 AND session_id = ?2 AND rank IN (2, 3)
             GROUP BY source, rank, priority ORDER BY rank, COUNT(*) DESC, priority LIMIT 1"
        )?;
        let Some(source): Option<String> = winner
            .query_row(params![harness, session], |row| row.get(0))
            .optional()?
        else {
            continue;
        };
        // Session metadata can arrive before usage or survive a scan without
        // events. Only recorded usage claims the session.
        let own: bool = conn.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM events WHERE harness = ?1 AND session_id = ?2 AND imported = 0)
                OR (EXISTS(SELECT 1 FROM rollup_sessions WHERE harness = ?1 AND session_id = ?2)
                AND NOT EXISTS(SELECT 1 FROM events WHERE harness = ?1 AND session_id = ?2 AND imported = 1))"
        )?.query_row(params![harness, session], |row| row.get(0))?;
        changes.removed += delete_active(conn,
            "harness = ?1 AND session_id = ?2 AND history_rank IN (2, 3) AND (history_source != ?3 OR ?4)",
            params![harness, session, source, own], &mut affected)?;
        if own && matches!(harness.as_str(), "claude" | "codex") {
            conn.prepare_cached(
                "DELETE FROM history_candidates INDEXED BY history_session_claim
                WHERE harness = ?1 AND session_id = ?2 AND rank IN (2, 3) AND source = ?3",
            )?
            .execute(params![
                harness,
                session,
                if harness == "codex" {
                    CODEX_OTEL
                } else {
                    CLAUDE_OTEL
                }
            ])?;
        }
        if !own {
            pending(
                conn,
                "history_candidates INDEXED BY history_session_claim",
                "harness = ?1 AND session_id = ?2 AND source = ?3 AND rank IN (2, 3)",
                params![harness, session, source],
                &mut active,
                &mut affected,
                Some(&mut legacy),
            )?;
        }
    }
    changes.inserted += insert::insert(conn, resolver, pricer, std::mem::take(&mut active))?;
    for message in std::mem::take(&mut affected.messages) {
        let Some(id): Option<String> = conn.prepare_cached(
            "SELECT id FROM history_candidates WHERE message_id = ? AND rank = 4 ORDER BY priority, id LIMIT 1"
        )?.query_row([&message], |row| row.get(0)).optional()? else { continue };
        let covered: bool = conn.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM events WHERE id = ?1 AND imported = 0)
                 OR EXISTS(SELECT 1 FROM history_pruned_messages WHERE event_id = ?1)
                 OR EXISTS(SELECT 1 FROM events WHERE history_message = ?2 AND history_rank IN (2, 3))"
        )?.query_row(params![format!("claude:{message}"), message], |row| row.get(0))?;
        changes.removed += delete_active(
            conn,
            "history_message = ?1 AND history_rank = 4 AND (id != ?2 OR ?3)",
            params![message, id, covered],
            &mut affected,
        )?;
        if !covered {
            pending(
                conn,
                "history_candidates",
                "id = ?",
                [&id],
                &mut active,
                &mut affected,
                None,
            )?;
        }
    }
    changes.inserted += insert::insert(conn, resolver, pricer, active)?;
    buckets::reconcile(conn, resolver, pricer, affected, &mut changes)?;
    Ok(changes)
}

fn pending(
    conn: &Connection,
    table: &str,
    filter: &str,
    args: impl rusqlite::Params,
    active: &mut Vec<Active>,
    affected: &mut Affected,
    mut legacy: Option<&mut LegacyDays>,
) -> StoreResult<()> {
    let mut query = conn.prepare_cached(&format!(
        "SELECT source, rank, message_id, payload, imported_route FROM {table}
         WHERE {filter} AND NOT EXISTS(SELECT 1 FROM events WHERE id = history_candidates.id)"
    ))?;
    let rows = query.query_map(args, |row| {
        Ok((
            row.get(0)?,
            row.get(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(4)?,
        ))
    })?;
    for row in rows {
        let (source, rank, message, payload, provider_id) = row?;
        let event: UsageEvent = serde_json::from_str(&payload)?;
        // Exact session claims win when we have identities. For legacy rollups
        // with anonymous requests, treat the matching harness/model/local day
        // as covered. We cannot safely assign those totals to a foreign session.
        if let Some(legacy) = legacy.as_deref_mut() {
            if legacy.covers(conn, &event)? {
                continue;
            }
        }
        affected.time(event.harness.as_str(), event.ts_ms);
        if let Some(message) = &message {
            affected.messages.insert(message.clone());
        }
        active.push(Active {
            source,
            provider_id,
            rank,
            message,
            local_date: None,
            event,
        });
    }
    Ok(())
}
#[cfg(test)]
mod tests;
