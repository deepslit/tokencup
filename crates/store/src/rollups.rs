use rusqlite::{params, params_from_iter, CachedStatement, Connection, Row};
use tokencup_model::{Harness, PriceSource, TimeRange, TokenCounts};

use crate::{events, read_harness, Store, StoreResult, UsageFilter};

#[derive(Debug, Clone, PartialEq)]
pub struct DailyRollup {
    pub local_date: String,
    pub harness: Harness,
    pub project_id: String,
    pub model: String,
    pub requests: u64,
    pub errors: u64,
    pub tokens: TokenCounts,
    pub cost_usd: f64,
    pub cache_savings_usd: f64,
    pub estimated_cost_usd: f64,
    pub unpriced_requests: u64,
    /// Distinct sessions within this date, harness, project, and model.
    pub sessions: u64,
}

pub struct DailySession {
    pub local_date: String,
    pub harness: Harness,
    pub project_id: String,
    pub model: String,
    pub session_id: String,
    pub retained: bool,
}

pub struct RollupActivity {
    pub local_date: String,
    pub harness: Harness,
    pub project_id: String,
    pub model: String,
    pub last_ms: i64,
}

impl Store {
    pub(crate) fn rollup_model_sessions(
        &self,
        first: &str,
        last: &str,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<(Harness, String, String)>> {
        let mut sql = String::from(
            "SELECT DISTINCT s.harness, s.model, s.session_id
             FROM (SELECT * FROM daily_rollups WHERE local_date BETWEEN ? AND ?",
        );
        let mut values = vec![first.to_owned().into(), last.to_owned().into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(") b JOIN rollup_sessions s USING (local_date, harness, cwd, model)");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), |row| {
            Ok((read_harness(row, 0)?, row.get(1)?, row.get(2)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Distinct rollup identities with a flag for retained detail in the range.
    pub fn rollup_sessions(
        &self,
        first: &str,
        last: &str,
        range: TimeRange,
        filter: UsageFilter<'_>,
        detail_complete: bool,
    ) -> StoreResult<Vec<DailySession>> {
        let mut sql = String::from(
            "SELECT DISTINCT b.local_date, b.harness, COALESCE(b.project_id, '__unknown__'),
                    b.model, s.session_id, ",
        );
        let mut values = Vec::new();
        if detail_complete {
            sql.push('1');
        } else {
            sql.push_str(
                "EXISTS (
                    SELECT 1 FROM events e INDEXED BY events_session
                    WHERE e.harness = s.harness AND e.session_id = s.session_id
                      AND e.ts_ms >= ? AND e.ts_ms < ?
                      AND e.local_date = b.local_date AND e.model = b.model
                      AND e.project_id IS b.project_id
                )",
            );
            values.extend([range.from_ms.into(), range.to_ms.into()]);
        }
        sql.push_str(" FROM (SELECT * FROM daily_rollups WHERE local_date BETWEEN ? AND ?");
        values.extend([first.to_owned().into(), last.to_owned().into()]);
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(") b JOIN rollup_sessions s USING (local_date, harness, cwd, model)");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), |row| {
            Ok(DailySession {
                local_date: row.get(0)?,
                harness: read_harness(row, 1)?,
                project_id: row.get(2)?,
                model: row.get(3)?,
                session_id: row.get(4)?,
                retained: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Group rollup totals for readers that fetch session identities separately.
    pub fn rollup_groups(
        &self,
        first: &str,
        last: &str,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<DailyRollup>> {
        let mut sql = String::from(
            "SELECT local_date, harness, COALESCE(project_id, '__unknown__'), model,
                    SUM(requests), SUM(errors), SUM(input), SUM(output), SUM(cache_read),
                    SUM(cache_write), SUM(cache_write_1h), SUM(reasoning), SUM(cost_usd),
                    SUM(cache_savings_usd), SUM(estimated_cost_usd), SUM(unpriced_requests), 0
             FROM daily_rollups WHERE local_date BETWEEN ? AND ?",
        );
        let mut values = vec![first.to_owned().into(), last.to_owned().into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(" GROUP BY 1, 2, 3, 4");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), read_daily_rollup)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Count retained events for these stored dates when the range includes
    /// all of them and no detail has been pruned.
    pub fn complete_rollup_detail(
        &self,
        first: &str,
        last: &str,
        range: TimeRange,
    ) -> StoreResult<Option<u64>> {
        let mut stmt = self.conn.prepare_cached(
            "WITH detail AS (
                SELECT COALESCE(SUM(event_count), 0) AS count,
                       MIN(first_ms) AS first_ms, MAX(last_ms) AS last_ms
                FROM retained_day_bounds WHERE local_date BETWEEN ?1 AND ?2
             )
             SELECT CASE WHEN count = (
                SELECT COALESCE(SUM(requests), 0) FROM daily_rollups
                WHERE local_date BETWEEN ?1 AND ?2
             ) AND (count = 0 OR (first_ms >= ?3 AND last_ms < ?4))
             THEN count END FROM detail",
        )?;
        Ok(
            stmt.query_row(params![first, last, range.from_ms, range.to_ms], |row| {
                row.get(0)
            })?,
        )
    }

    /// Check for retained detail that could contribute from outside the
    /// covered dates, without scanning the events inside the range.
    pub fn may_have_detail_outside_days(
        &self,
        first: &str,
        last: &str,
        range: TimeRange,
    ) -> StoreResult<bool> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT 1 FROM retained_day_bounds
             WHERE (local_date < ?1 OR local_date > ?2)
               AND first_ms < ?4 AND last_ms >= ?3 LIMIT 1",
        )?;
        Ok(stmt.exists(params![first, last, range.from_ms, range.to_ms])?)
    }

    /// Find the outermost stored date whose detail crosses a timestamp edge.
    pub fn rollup_spill_date(
        &self,
        first: &str,
        last: &str,
        edge: i64,
        before: bool,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Option<String>> {
        let (aggregate, comparison) = if before { ("MAX", "<") } else { ("MIN", ">=") };
        let mut sql = format!(
            "SELECT {aggregate}(local_date) FROM routed_events
             WHERE local_date BETWEEN ? AND ? AND ts_ms {comparison} ?",
        );
        let mut values = vec![first.to_owned().into(), last.to_owned().into(), edge.into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        let mut stmt = self.conn.prepare_cached(&sql)?;
        Ok(stmt.query_row(params_from_iter(values), |row| row.get(0))?)
    }

    /// Aggregate usage across recorded dates without joining session identities.
    pub fn rollup_usage_totals(
        &self,
        first: &str,
        last: &str,
        filter: UsageFilter<'_>,
    ) -> StoreResult<(TokenCounts, f64, u64)> {
        let mut sql = String::from(
            "SELECT COALESCE(SUM(input), 0), COALESCE(SUM(output), 0),
                    COALESCE(SUM(cache_read), 0), COALESCE(SUM(cache_write), 0),
                    COALESCE(SUM(cache_write_1h), 0), COALESCE(SUM(reasoning), 0),
                    COALESCE(SUM(cost_usd), 0), COALESCE(SUM(requests), 0)
             FROM daily_rollups WHERE local_date BETWEEN ? AND ?",
        );
        let mut values = vec![first.to_owned().into(), last.to_owned().into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        let mut stmt = self.conn.prepare_cached(&sql)?;
        Ok(stmt.query_row(params_from_iter(values), |row| {
            Ok((read_tokens(row, 0)?, row.get(6)?, row.get(7)?))
        })?)
    }

    /// Sum detail for dates outside the full-day rollups. Keep the stored
    /// local date when it falls in the query calendar, as the event scan does.
    pub fn daily_edge_usage(
        &self,
        range: TimeRange,
        dates: Option<[&str; 2]>,
        query_dates: [&str; 2],
        offset_secs: i64,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<(DailyRollup, String, i64)>> {
        let mut sql = String::from(
            "SELECT CASE WHEN local_date BETWEEN ? AND ? THEN local_date
                           ELSE date(ts_ms / 1000 - (ts_ms % 1000 < 0) + ?, 'unixepoch') END,
                    harness, COALESCE(project_id, '__unknown__'), model, session_id,
                    COUNT(*), SUM(is_error), SUM(input), SUM(output), SUM(cache_read),
                    SUM(cache_write), SUM(cache_write_1h), SUM(reasoning),
                    COALESCE(SUM(cost_usd), 0), SUM(cache_savings_usd), MAX(ts_ms),
                    TOTAL(CASE WHEN price_source = 2 THEN cost_usd END),
                    SUM(COALESCE(price_source, priced) = 0)
             FROM routed_events",
        );
        let mut values = vec![
            query_dates[0].to_owned().into(),
            query_dates[1].to_owned().into(),
            offset_secs.into(),
        ];
        if let Some([first, last]) = dates {
            sql.push_str(" WHERE local_date BETWEEN ? AND ? AND");
            values.extend([first.to_owned().into(), last.to_owned().into()]);
        } else {
            sql.push_str(" WHERE");
        }
        sql.push_str(" ts_ms >= ? AND ts_ms < ?");
        values.extend([range.from_ms.into(), range.to_ms.into()]);
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(" GROUP BY 1, 2, 3, 4, 5");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), |row| {
            Ok((
                DailyRollup {
                    local_date: row.get(0)?,
                    harness: read_harness(row, 1)?,
                    project_id: row.get(2)?,
                    model: row.get(3)?,
                    requests: row.get(5)?,
                    errors: row.get(6)?,
                    tokens: read_tokens(row, 7)?,
                    cost_usd: row.get(13)?,
                    cache_savings_usd: row.get(14)?,
                    sessions: 1,
                    estimated_cost_usd: row.get(16)?,
                    unpriced_requests: row.get(17)?,
                },
                row.get(4)?,
                row.get(15)?,
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn rollup_last_activity(
        &self,
        first: &str,
        last: &str,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<RollupActivity>> {
        let mut sql = String::from(
            "SELECT local_date, harness, COALESCE(project_id, '__unknown__'), model, MAX(last_ms)
             FROM read_hours WHERE local_date BETWEEN ? AND ?",
        );
        let mut values = vec![first.to_owned().into(), last.to_owned().into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(" GROUP BY 1, 2, 3, 4");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), |row| {
            Ok(RollupActivity {
                local_date: row.get(0)?,
                harness: read_harness(row, 1)?,
                project_id: row.get(2)?,
                model: row.get(3)?,
                last_ms: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// First and last retained timestamp for each stored day overlapping
    /// the range. Compact even when it covers several years of usage.
    pub fn retained_day_spans(&self, range: TimeRange) -> StoreResult<Vec<(i64, i64)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT first_ms, last_ms FROM retained_day_bounds WHERE first_ms < ? AND last_ms >= ?",
        )?;
        let rows = stmt.query_map(params![range.to_ms, range.from_ms], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn rollup_activity_spills(
        &self,
        first: &str,
        last: &str,
        range: TimeRange,
    ) -> StoreResult<bool> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT 1 FROM retained_day_bounds
             WHERE local_date BETWEEN ? AND ?
               AND (first_ms < ? OR last_ms >= ?) LIMIT 1",
            )?
            .exists(params![first, last, range.from_ms, range.to_ms])?)
    }

    /// Return whole local-day buckets touched by the half-open epoch range.
    pub fn rollups_in_range(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<DailyRollup>> {
        if range.from_ms >= range.to_ms {
            return Ok(Vec::new());
        }
        let offset = events::current_offset();
        let first = events::local_time(range.from_ms, offset)?.date();
        let last = events::local_time(range.to_ms - 1, offset)?.date();
        self.rollups_by_local_date(&first.to_string(), &last.to_string(), filter)
    }

    /// Query recorded local dates directly. Both YYYY-MM-DD bounds are inclusive.
    pub fn rollups_by_local_date(
        &self,
        first: &str,
        last: &str,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<DailyRollup>> {
        let mut sql = String::from(
            "WITH buckets AS MATERIALIZED (
                 SELECT * FROM daily_rollups WHERE local_date BETWEEN ? AND ?",
        );
        let mut values = vec![first.to_owned().into(), last.to_owned().into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(
            "), totals AS (
                 SELECT local_date, harness, COALESCE(project_id, '__unknown__') AS project_id,
                        model, SUM(requests), SUM(errors), SUM(input), SUM(output),
                        SUM(cache_read), SUM(cache_write), SUM(cache_write_1h), SUM(reasoning),
                        SUM(cost_usd), SUM(cache_savings_usd),
                        SUM(estimated_cost_usd) AS estimated, SUM(unpriced_requests) AS unpriced
                 FROM buckets GROUP BY local_date, harness, project_id, model
             ), session_counts AS (
                 SELECT b.local_date, b.harness, COALESCE(b.project_id, '__unknown__') AS project_id,
                        b.model, COUNT(DISTINCT s.session_id) AS sessions
                 FROM buckets b JOIN rollup_sessions s USING (local_date, harness, cwd, model)
                 GROUP BY b.local_date, b.harness, b.project_id, b.model
             )
             SELECT totals.*, sessions FROM totals
             JOIN session_counts USING (local_date, harness, project_id, model)
             ORDER BY local_date, harness, project_id, model",
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), read_daily_rollup)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn read_daily_rollup(row: &Row<'_>) -> rusqlite::Result<DailyRollup> {
    Ok(DailyRollup {
        local_date: row.get(0)?,
        harness: read_harness(row, 1)?,
        project_id: row.get(2)?,
        model: row.get(3)?,
        requests: row.get(4)?,
        errors: row.get(5)?,
        tokens: read_tokens(row, 6)?,
        cost_usd: row.get(12)?,
        cache_savings_usd: row.get(13)?,
        estimated_cost_usd: row.get(14)?,
        unpriced_requests: row.get(15)?,
        sessions: row.get(16)?,
    })
}

pub(crate) fn read_tokens(row: &Row<'_>, first: usize) -> rusqlite::Result<TokenCounts> {
    Ok(TokenCounts {
        input: row.get(first)?,
        output: row.get(first + 1)?,
        cache_read: row.get(first + 2)?,
        cache_write: row.get(first + 3)?,
        cache_write_1h: row.get(first + 4)?,
        reasoning: row.get(first + 5)?,
    })
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Bucket {
    pub local_date: String,
    pub harness: Harness,
    pub cwd: String,
    pub model: String,
}

#[derive(PartialEq)]
pub(crate) struct Contribution {
    pub bucket: Bucket,
    pub session_id: String,
    pub tokens: TokenCounts,
    pub is_error: bool,
    pub cost: f64,
    pub savings: f64,
    pub price_source: Option<PriceSource>,
}

#[derive(Default)]
pub(crate) struct RollupAddition {
    requests: u64,
    errors: u64,
    tokens: TokenCounts,
    cost: f64,
    savings: f64,
    estimated_cost: f64,
    estimated_requests: u64,
    unpriced: u64,
}

impl RollupAddition {
    pub fn add(&mut self, event: &Contribution) {
        self.requests += 1;
        self.errors += u64::from(event.is_error);
        self.tokens.add(&event.tokens);
        self.cost += event.cost;
        self.savings += event.savings;
        if event.price_source == Some(PriceSource::Estimated) {
            self.estimated_cost += event.cost;
            self.estimated_requests += 1;
        }
        self.unpriced += u64::from(event.price_source == Some(PriceSource::None));
    }
}

pub(crate) struct RollupWriter<'conn> {
    add_request: CachedStatement<'conn>,
    remove_request: CachedStatement<'conn>,
    drop_session: CachedStatement<'conn>,
    credit: CachedStatement<'conn>,
    debit: CachedStatement<'conn>,
    drop_bucket: CachedStatement<'conn>,
}

impl<'conn> RollupWriter<'conn> {
    pub fn new(conn: &'conn Connection) -> rusqlite::Result<Self> {
        Ok(Self {
            add_request: conn.prepare_cached(
                "INSERT INTO rollup_sessions VALUES (?, ?, ?, ?, ?, ?)
                 ON CONFLICT DO UPDATE SET requests = requests + excluded.requests RETURNING requests",
            )?,
            remove_request: conn.prepare_cached(
                "UPDATE rollup_sessions SET requests = requests - ?6
                 WHERE (local_date, harness, cwd, model, session_id) = (?1, ?2, ?3, ?4, ?5)
                 RETURNING requests",
            )?,
            drop_session: conn.prepare_cached(
                "DELETE FROM rollup_sessions
                 WHERE (local_date, harness, cwd, model, session_id) = (?, ?, ?, ?, ?)",
            )?,
            credit: conn.prepare_cached(
                "INSERT INTO daily_rollups VALUES (?1, ?2, ?3, ?4, ?15, ?5, ?6, ?7,
                                                  ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                                                  (SELECT project_id FROM cwd_map WHERE cwd = ?3), ?16, ?17, ?18)
                 ON CONFLICT DO UPDATE SET requests = requests + excluded.requests,
                   errors = errors + excluded.errors, input = input + excluded.input,
                   output = output + excluded.output, cache_read = cache_read + excluded.cache_read,
                   cache_write = cache_write + excluded.cache_write,
                   cache_write_1h = cache_write_1h + excluded.cache_write_1h,
                   reasoning = reasoning + excluded.reasoning, cost_usd = cost_usd + excluded.cost_usd,
                   cache_savings_usd = cache_savings_usd + excluded.cache_savings_usd,
                   sessions = sessions + excluded.sessions,
                   estimated_cost_usd = estimated_cost_usd + excluded.estimated_cost_usd,
                   unpriced_requests = unpriced_requests + excluded.unpriced_requests,
                   estimated_requests = estimated_requests + excluded.estimated_requests",
            )?,
            debit: conn.prepare_cached(
                "UPDATE daily_rollups SET requests = requests - ?18, errors = errors - ?5,
                   input = input - ?6, output = output - ?7, cache_read = cache_read - ?8,
                   cache_write = cache_write - ?9, cache_write_1h = cache_write_1h - ?10,
                   reasoning = reasoning - ?11, cost_usd = cost_usd - ?12,
                   cache_savings_usd = cache_savings_usd - ?13, sessions = sessions - ?14,
                   estimated_cost_usd = CASE WHEN estimated_requests = ?17 THEN 0.0 ELSE estimated_cost_usd - ?15 END,
                   unpriced_requests = unpriced_requests - ?16, estimated_requests = estimated_requests - ?17
                 WHERE (local_date, harness, cwd, model) = (?1, ?2, ?3, ?4)
                 RETURNING requests",
            )?,
            drop_bucket: conn.prepare_cached(
                "DELETE FROM daily_rollups
                 WHERE (local_date, harness, cwd, model) = (?, ?, ?, ?)",
            )?,
        })
    }

    pub fn add(&mut self, c: &Contribution) -> rusqlite::Result<()> {
        let mut total = RollupAddition::default();
        total.add(c);
        self.add_group(&c.bucket, &c.session_id, &total)
    }

    pub fn add_group(
        &mut self,
        b: &Bucket,
        session: &str,
        total: &RollupAddition,
    ) -> rusqlite::Result<()> {
        let count: u64 = self.add_request.query_row(
            params![
                b.local_date,
                b.harness.as_str(),
                b.cwd,
                b.model,
                session,
                total.requests,
            ],
            |row| row.get(0),
        )?;
        let t = &total.tokens;
        self.credit.execute(params![
            b.local_date,
            b.harness.as_str(),
            b.cwd,
            b.model,
            total.errors,
            t.input,
            t.output,
            t.cache_read,
            t.cache_write,
            t.cache_write_1h,
            t.reasoning,
            total.cost,
            total.savings,
            count == total.requests,
            total.requests,
            total.estimated_cost,
            total.unpriced,
            total.estimated_requests,
        ])?;
        Ok(())
    }

    pub fn remove(&mut self, c: &Contribution) -> rusqlite::Result<()> {
        let mut total = RollupAddition::default();
        total.add(c);
        self.remove_group(&c.bucket, &c.session_id, &total)
    }

    pub fn remove_group(
        &mut self,
        b: &Bucket,
        session: &str,
        total: &RollupAddition,
    ) -> rusqlite::Result<()> {
        if total.requests == 0 {
            return Ok(());
        }
        let count: u64 = self.remove_request.query_row(
            params![
                b.local_date,
                b.harness.as_str(),
                b.cwd,
                b.model,
                session,
                total.requests,
            ],
            |row| row.get(0),
        )?;
        if count == 0 {
            self.drop_session.execute(params![
                b.local_date,
                b.harness.as_str(),
                b.cwd,
                b.model,
                session,
            ])?;
        }
        let t = &total.tokens;
        let requests: u64 = self.debit.query_row(
            params![
                b.local_date,
                b.harness.as_str(),
                b.cwd,
                b.model,
                total.errors,
                t.input,
                t.output,
                t.cache_read,
                t.cache_write,
                t.cache_write_1h,
                t.reasoning,
                total.cost,
                total.savings,
                count == 0,
                total.estimated_cost,
                total.unpriced,
                total.estimated_requests,
                total.requests,
            ],
            |row| row.get(0),
        )?;
        if requests == 0 {
            self.drop_bucket
                .execute(params![b.local_date, b.harness.as_str(), b.cwd, b.model])?;
        }
        Ok(())
    }
}
