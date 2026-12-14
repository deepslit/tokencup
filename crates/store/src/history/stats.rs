use tokencup_model::Harness;

use crate::{Store, StoreResult};

#[derive(Default)]
pub struct SourceUsage {
    pub harnesses: Vec<Harness>,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub units: u64,
    pub imported_units: u64,
    pub events: u64,
    pub cost: f64,
    pub bucket_only: bool,
}

impl Store {
    /// Connection-local revision of imported totals changed by native collection.
    pub fn collected_history_revision(&self) -> u64 {
        self.collected_history_revision
    }

    pub fn history_source_usage(&self, id: &str) -> StoreResult<SourceUsage> {
        let mut source = SourceUsage::default();
        let mut query = self.conn.prepare_cached(
            "SELECT DISTINCT harness FROM history_candidates WHERE source = ? ORDER BY 1",
        )?;
        let rows = query.query_map([id], |row| crate::read_harness(row, 0))?;
        source.harnesses = rows.collect::<rusqlite::Result<_>>()?;
        self.conn.prepare_cached(
            "SELECT MIN(from_ms), MAX(MAX(from_ms, to_ms)), COALESCE(MIN(rank), 5) FROM history_candidates WHERE source = ?"
        )?.query_row([id], |row| {
            source.from_ms = row.get(0)?;
            source.to_ms = row.get(1)?;
            source.bucket_only = row.get::<_, u8>(2)? == 5;
            Ok(())
        })?;
        // The contract has one unit per source. Hybrid sources show session
        // units when present and still include aggregate contributions in events/cost.
        source.units = self
            .conn
            .prepare_cached(
                "SELECT COUNT(*) FROM (
                SELECT 1 FROM history_candidates WHERE source = ?1 AND (?2 OR rank < 5)
                GROUP BY harness, session_id, CASE WHEN rank = 5 THEN from_ms END,
                         CASE WHEN rank = 5 THEN to_ms END, CASE WHEN rank = 5 THEN model END
            )",
            )?
            .query_row(rusqlite::params![id, source.bucket_only], |row| row.get(0))?;
        source.imported_units = self.conn.prepare_cached(
            "SELECT COUNT(*) FROM (
                SELECT 1 FROM events WHERE imported = 1 AND history_source = ?1 AND (?2 OR history_rank < 5)
                GROUP BY harness, session_id
            )"
        )?.query_row(rusqlite::params![id, source.bucket_only], |row| row.get(0))?;
        self.conn.prepare_cached(
            "SELECT COUNT(*), COALESCE(SUM(cost_usd),0) FROM events WHERE imported = 1 AND history_source = ?"
        )?.query_row([id], |row| {
            source.events = row.get(0)?;
            source.cost = row.get(1)?;
            Ok(())
        })?;
        Ok(source)
    }
}
