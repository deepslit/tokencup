use rusqlite::Row;
use tokencup_model::{Harness, SessionMeta, TimeRange};

use crate::{sessions::read_meta, Store, StoreResult};

/// Metadata and latest retained model response from normal usage ingestion.
pub struct LiveMetadata {
    pub session: SessionMeta,
    pub project_name: Option<String>,
    pub hidden: bool,
    pub model: Option<String>,
    pub response_ms: Option<i64>,
}

pub struct LiveEvent {
    pub harness: Harness,
    pub session_id: String,
    pub ts_ms: i64,
    pub output: u64,
    pub latency_ms: Option<i64>,
    pub ttft_ms: Option<i64>,
    pub timing_estimated: bool,
    pub imported: bool,
}

#[derive(Default)]
pub struct LiveUsageTotals {
    pub cost_usd: f64,
    pub tokens: u64,
    pub estimated_cost_usd: f64,
    pub unpriced_requests: u64,
    estimated_requests: u64,
}

impl LiveUsageTotals {
    fn add(&mut self, part: Self) {
        self.cost_usd += part.cost_usd;
        self.tokens = self.tokens.saturating_add(part.tokens);
        self.estimated_cost_usd += part.estimated_cost_usd;
        self.estimated_requests = self
            .estimated_requests
            .saturating_add(part.estimated_requests);
        self.unpriced_requests = self
            .unpriced_requests
            .saturating_add(part.unpriced_requests);
    }

    fn remove(&mut self, part: Self) {
        self.cost_usd -= part.cost_usd;
        self.tokens = self.tokens.saturating_sub(part.tokens);
        self.estimated_requests = self
            .estimated_requests
            .saturating_sub(part.estimated_requests);
        self.estimated_cost_usd = if self.estimated_requests == 0 {
            0.0
        } else {
            (self.estimated_cost_usd - part.estimated_cost_usd).max(0.0)
        };
        self.unpriced_requests = self
            .unpriced_requests
            .saturating_sub(part.unpriced_requests);
    }
}

impl Store {
    pub fn for_each_live_event(
        &self,
        range: TimeRange,
        mut visit: impl FnMut(LiveEvent),
    ) -> StoreResult<()> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT harness, session_id, ts_ms, output, latency_ms, ttft_ms, timing_estimated, imported
             FROM events WHERE ts_ms >= ? AND ts_ms < ?
               AND (project_id IS NULL OR project_id NOT IN (SELECT id FROM projects WHERE hidden))
             ORDER BY ts_ms, rowid",
        )?;
        let mut rows = stmt.query([range.from_ms, range.to_ms])?;
        while let Some(row) = rows.next()? {
            visit(LiveEvent {
                harness: crate::read_harness(row, 0)?,
                session_id: row.get(1)?,
                ts_ms: row.get(2)?,
                output: row.get(3)?,
                latency_ms: row.get(4)?,
                ttft_ms: row.get(5)?,
                timing_estimated: row.get(6)?,
                imported: row.get(7)?,
            });
        }
        Ok(())
    }

    /// Cost and total tokens for visible, retained events in the given day-to-date range.
    pub fn live_usage_totals(&self, range: TimeRange) -> StoreResult<LiveUsageTotals> {
        const TOTALS: &str = "SELECT TOTAL(cost_usd),
            COALESCE(SUM(input + output + cache_read + cache_write + cache_write_1h), 0)";
        const VISIBLE: &str =
            " AND (project_id IS NULL OR project_id NOT IN (SELECT id FROM projects WHERE hidden))";
        const DETAIL_PRICE: &str =
            "TOTAL(CASE WHEN price_source = 2 THEN cost_usd END), COALESCE(SUM(price_source IS 0), 0), COALESCE(SUM(price_source IS 2), 0)";
        self.read_snapshot(|| {
            let sum = |part: TimeRange, prices: &str, from: &str| -> StoreResult<LiveUsageTotals> {
                let mut query = self.conn.prepare_cached(&format!("{TOTALS}, {prices} {from} {VISIBLE}"))?;
                Ok(query.query_row([part.from_ms, part.to_ms], |row| {
                    Ok(LiveUsageTotals {
                        cost_usd: row.get(0)?,
                        tokens: row.get(1)?,
                        estimated_cost_usd: row.get(2)?,
                        unpriced_requests: row.get(3)?,
                        estimated_requests: row.get(4)?,
                    })
                })?)
            };
            let mut today = LiveUsageTotals::default();
            for (part, complete_hour) in crate::heavy_reads::hour_ranges(range) {
                if complete_hour {
                    let mut totals = sum(
                        part, "TOTAL(estimated_cost_usd), COALESCE(SUM(unpriced_requests), 0), COALESCE(SUM(estimated_requests), 0)",
                        "FROM read_hours WHERE hour_ms >= ? AND hour_ms < ?",
                    )?;
                    totals.remove(sum(
                        part, DETAIL_PRICE,
                        "FROM events WHERE ts_ms >= ? AND ts_ms < ? AND imported = 1",
                    )?);
                    today.add(totals);
                } else {
                    today.add(sum(
                        part,
                        "TOTAL(CASE WHEN price_source = 2 THEN cost_usd END), COALESCE(SUM(COALESCE(price_source, priced) = 0), 0), COALESCE(SUM(price_source IS 2), 0)",
                        "FROM events WHERE ts_ms >= ? AND ts_ms < ? AND imported = 0",
                    )?);
                }
            }
            Ok(today)
        })
    }

    pub fn last_collected_event_ms(&self) -> StoreResult<Option<i64>> {
        let mut query = self.conn.prepare_cached(
            "SELECT MAX(ts_ms) FROM events WHERE imported = 0
             AND (project_id IS NULL OR project_id NOT IN (SELECT id FROM projects WHERE hidden))",
        )?;
        Ok(query.query_row([], |row| row.get(0))?)
    }

    pub fn recent_live_metadata(&self, since_ms: i64) -> StoreResult<Vec<LiveMetadata>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.harness, s.session_id, s.cwd, s.git_branch, s.title,
                    s.started_ms, s.last_active_ms, s.source_path, s.project_id,
                    p.name, COALESCE(p.hidden, 0), e.model, e.ts_ms
             FROM sessions s
             LEFT JOIN projects p ON p.id = s.project_id
             LEFT JOIN events e ON e.rowid = (
                 SELECT recent.rowid FROM events recent
                 WHERE recent.harness = s.harness AND recent.session_id = s.session_id
                   AND NOT recent.is_subagent
                 ORDER BY recent.ts_ms DESC, recent.rowid DESC LIMIT 1
             )
             WHERE s.last_active_ms >= ? AND s.history_collected = 1",
        )?;
        let rows = stmt.query_map([since_ms], read_live)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn read_live(row: &Row<'_>) -> rusqlite::Result<LiveMetadata> {
    Ok(LiveMetadata {
        session: read_meta(row)?,
        project_name: row.get(9)?,
        hidden: row.get(10)?,
        model: row.get(11)?,
        response_ms: row.get(12)?,
    })
}
