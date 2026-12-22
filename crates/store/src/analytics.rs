use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Row, TransactionBehavior};
use tokencup_model::{
    BreakdownBy, ErrorKind, Harness, PeriodTotals, RequestPage, RequestQuery, RequestRow,
    RequestSort, RequestStatus, TimeRange,
};

use crate::heavy_reads::{hour_ranges, TimingSample};
use crate::rollups::read_tokens;
use crate::{
    append_subscription_periods, read_harness, Store, StoreResult, SubscriptionRoute, UsageFilter,
    UsagePeriod,
};

const REQUEST_INDEX_PROGRESS: &str = "read.request_index";
const BACKFILL_BATCH: u32 = 2_000;
const USAGE_SUMS: &str = "COALESCE(SUM(input), 0), COALESCE(SUM(output), 0),
    COALESCE(SUM(cache_read), 0), COALESCE(SUM(cache_write), 0), COALESCE(SUM(cache_write_1h), 0),
    COALESCE(SUM(reasoning), 0), TOTAL(cost_usd)";
const EVENT_PRICE_SUMS: &str = "TOTAL(CASE WHEN price_source = 2 THEN cost_usd END),
    COALESCE(SUM(COALESCE(price_source, priced) = 0), 0)";
const ROLLUP_PRICE_SUMS: &str = "TOTAL(estimated_cost_usd), COALESCE(SUM(unpriced_requests), 0)";

impl Store {
    pub fn request_index_ready(&self) -> StoreResult<bool> {
        Ok(matches!(
            self.kv_get::<Option<String>>(REQUEST_INDEX_PROGRESS)?,
            Some(None)
        ))
    }

    /// Copy one batch of legacy requests. Inserts, updates and deletes are
    /// reflected in the index by triggers even before it is fully populated.
    pub fn backfill_request_index(&mut self) -> StoreResult<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cursor = crate::read_kv::<Option<String>>(&tx, REQUEST_INDEX_PROGRESS)?;
        if matches!(cursor, Some(None)) {
            return Ok(true);
        }
        let cursor = cursor.flatten();
        let (find, copy) =
            if cursor.is_some() {
                ("SELECT MAX(id) FROM (SELECT id FROM events WHERE id > ?1 ORDER BY id LIMIT ?2)",
             "INSERT INTO read_request_index SELECT * FROM read_request_fields
              WHERE event_id > ?1 AND event_id <= ?2 ON CONFLICT DO NOTHING")
            } else {
                (
                    "SELECT MAX(id) FROM (SELECT id FROM events ORDER BY id LIMIT ?2)",
                    "INSERT INTO read_request_index SELECT * FROM read_request_fields
              WHERE event_id <= ?2 ON CONFLICT DO NOTHING",
                )
            };
        let next: Option<String> =
            tx.query_row(find, params![cursor, BACKFILL_BATCH], |row| row.get(0))?;
        if let Some(next) = &next {
            tx.execute(copy, params![cursor, next])?;
        }
        crate::write_kv(&tx, REQUEST_INDEX_PROGRESS, &next)?;
        tx.commit()?;
        Ok(next.is_none())
    }

    /// Page by event identity before reading display fields or joining the project table.
    /// `periods` is a union of non-overlapping login windows per harness.
    pub fn request_page(
        &self,
        query: &RequestQuery,
        periods: Option<&[UsagePeriod]>,
        prefixes: &[String],
    ) -> StoreResult<RequestPage> {
        self.request_page_scoped(query, periods, prefixes, UsageFilter::default())
    }

    pub fn request_page_scoped(
        &self,
        query: &RequestQuery,
        periods: Option<&[UsagePeriod]>,
        prefixes: &[String],
        scope: UsageFilter<'_>,
    ) -> StoreResult<RequestPage> {
        self.request_page_excluding(query, periods, prefixes, scope, &[])
    }

    /// Apply the same exclusions to COUNT and cursor reads, before LIMIT.
    pub fn request_page_excluding(
        &self,
        query: &RequestQuery,
        periods: Option<&[UsagePeriod]>,
        prefixes: &[String],
        scope: UsageFilter<'_>,
        excluded: &[Harness],
    ) -> StoreResult<RequestPage> {
        let empty = || RequestPage {
            rows: Vec::new(),
            total: 0,
            next_cursor: None,
        };
        if query.range.from_ms >= query.range.to_ms || periods.is_some_and(<[_]>::is_empty) {
            return Ok(empty());
        }
        let ready = self.request_index_ready()?;
        let source = if ready {
            "read_request_index"
        } else {
            "read_request_fields"
        };
        let mut predicate = String::new();
        let mut values = vec![query.range.from_ms.into(), query.range.to_ms.into()];
        let filter = UsageFilter {
            harness: query.harness,
            model: query.model.as_deref(),
            project_id: query.project_id.as_deref(),
            include_hidden: true,
            ..UsageFilter::default()
        };
        filter.append(&mut predicate, &mut values, &self.conn)?;
        UsageFilter {
            include_hidden: true,
            ..scope
        }
        .append(&mut predicate, &mut values, &self.conn)?;
        for harness in excluded {
            predicate.push_str(" AND harness <> ?");
            values.push(harness.as_str().to_owned().into());
        }
        // Up to this point the predicates refer only to columns shared by the
        // request index and hourly usage. Session IDs and login periods need detail.
        let dimensions = predicate;
        let mut predicate = format!("WHERE ts_ms >= ? AND ts_ms < ?{dimensions}");
        let dimension_end = values.len();
        if let Some(session) = &query.session_id {
            predicate.push_str(" AND session_id = ?");
            values.push(session.clone().into());
        }
        if let Some(status) = query.status {
            predicate.push_str(if status == RequestStatus::Error {
                " AND is_error = 1"
            } else {
                " AND is_error = 0"
            });
        }
        if let Some(periods) = periods {
            append_subscription_periods(
                &mut predicate,
                &mut values,
                &self.conn,
                periods,
                prefixes,
                query.range,
            )?;
        }
        let total: u64 = self.read_snapshot(|| {
            let use_hours = ready
                && query.status != Some(RequestStatus::Error)
                && periods.is_none()
                && query.session_id.is_none()
                && crate::heavy_reads::hour_ceiling(query.range.from_ms)
                    < crate::heavy_reads::hour_floor(query.range.to_ms)
                && crate::heavy_reads::hours_current(&self.conn)?;
            let count = |range: TimeRange, full: bool| -> StoreResult<u64> {
                let (sql, end) = if full {
                    let amount = if query.status == Some(RequestStatus::Ok) {
                        "requests - errors"
                    } else {
                        "requests"
                    };
                    let sql = format!(
                        "SELECT COALESCE(SUM({amount}), 0) FROM read_hours
                         WHERE hour_ms >= ? AND hour_ms < ?{dimensions}"
                    );
                    (sql, dimension_end)
                } else {
                    (
                        format!("SELECT COUNT(*) FROM {source} {predicate}"),
                        values.len(),
                    )
                };
                let bounds = [Value::Integer(range.from_ms), Value::Integer(range.to_ms)];
                let params = bounds.iter().chain(&values[2..end]);
                Ok(self
                    .conn
                    .prepare_cached(&sql)?
                    .query_row(params_from_iter(params), |row| row.get(0))?)
            };
            if use_hours {
                hour_ranges(query.range)
                    .map(|(range, full)| count(range, full))
                    .sum()
            } else {
                count(query.range, false)
            }
        })?;
        let limit = query.limit.min(500);
        let offset = if query.cursor.is_some() {
            0
        } else {
            query.offset
        };
        if u64::from(offset) >= total || limit == 0 {
            return Ok(RequestPage {
                total,
                rows: Vec::new(),
                next_cursor: None,
            });
        }
        let sort = query.sort.unwrap_or_default();
        let (order, column, ranking_index) = match sort {
            RequestSort::Newest => ("request_ts DESC, event_id DESC", "", ""),
            RequestSort::Oldest => ("request_ts, event_id", "", ""),
            RequestSort::CostDesc => (
                "rank DESC, request_ts DESC, event_id DESC",
                "cost_usd",
                " INDEXED BY read_request_cost",
            ),
            RequestSort::TokensDesc => (
                "rank DESC, request_ts DESC, event_id DESC",
                "total_tokens",
                " INDEXED BY read_request_tokens",
            ),
            RequestSort::LatencyDesc => (
                "rank DESC, request_ts DESC, event_id DESC",
                "latency_ms",
                " INDEXED BY read_request_latency",
            ),
        };
        // Broad ranking pages stop in a covering index after the requested
        // rows. More selective predicates can use their dimension indexes.
        let merge_aliases = ready
            && query.model.is_some()
            && values.len() == 4
            && column.is_empty()
            && query.status.is_none()
            && query.cursor.is_none()
            && query.harness.is_none()
            && query.session_id.is_none()
            && query.project_id.is_none()
            && scope == UsageFilter::default()
            && periods.is_none()
            && excluded.is_empty();
        let hint = if ready
            && excluded.is_empty()
            && query.harness.is_none()
            && query.model.is_none()
            && query.project_id.is_none()
            && query.session_id.is_none()
            && query.status != Some(RequestStatus::Error)
            && scope == UsageFilter::default()
            && periods.is_none()
            && total >= 2_000
        {
            ranking_index
        } else {
            ""
        };
        if let Some(encoded) = &query.cursor {
            let cursor = RequestCursor::decode(encoded, sort)?;
            cursor.append(&mut predicate, &mut values, column);
        }
        let rank = if column.is_empty() { "NULL" } else { column };
        let page = if merge_aliases {
            // One ordered seek per service-tier alias lets SQLite merge the two
            // streams and stop at LIMIT, including when both aliases are sparse.
            "SELECT event_id, ts_ms AS request_ts, NULL AS rank FROM read_request_index
             WHERE ts_ms >= ?1 AND ts_ms < ?2 AND model = ?3
             UNION ALL SELECT event_id, ts_ms AS request_ts, NULL AS rank FROM read_request_index
             WHERE ts_ms >= ?1 AND ts_ms < ?2 AND model = ?4"
                .to_owned()
        } else {
            format!("SELECT event_id, ts_ms AS request_ts, {rank} AS rank FROM {source}{hint} {predicate}")
        };
        let sql = format!(
            "SELECT e.id, e.ts_ms, e.harness, e.model, e.project_id, COALESCE(p.name, p.base_name), e.session_id,
                    e.input, e.output, e.cache_read, e.cache_write, e.cache_write_1h, e.reasoning,
                    COALESCE(e.cost_usd, 0.0), e.latency_ms, e.ttft_ms, e.timing_estimated,
                    e.is_error, e.tool_calls, page.rank, e.capture_observed, e.error_kind, e.effort, COALESCE(e.price_source, e.priced), e.price_from
             FROM ({page} ORDER BY {order} LIMIT ? OFFSET ?) page
             CROSS JOIN events e ON e.id = page.event_id LEFT JOIN projects p ON p.id = e.project_id
             ORDER BY {order}"
        );
        values.extend([i64::from(limit + 1).into(), i64::from(offset).into()]);
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut page = stmt.query(params_from_iter(values))?;
        let mut rows = Vec::with_capacity(limit as usize);
        let mut last = None;
        let mut more = false;
        while let Some(row) = page.next()? {
            if rows.len() == limit as usize {
                more = true;
                break;
            }
            let request = request_row(row)?;
            last = Some(RequestCursor {
                sort,
                ts: request.ts_ms,
                id: request.id.clone(),
                rank: match row.get::<_, Value>(19)? {
                    Value::Integer(value) => Some(CursorRank::Integer(value)),
                    Value::Real(value) => Some(CursorRank::Real(value.to_bits())),
                    _ => None,
                },
            });
            rows.push(request);
        }
        let next_cursor = if more {
            last.map(|cursor| cursor.encode()).transpose()?
        } else {
            None
        };
        Ok(RequestPage {
            rows,
            total,
            next_cursor,
        })
    }

    pub fn analytics_usage(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        by: Option<BreakdownBy>,
        mut visit: impl FnMut(Harness, &str, Option<&str>, PeriodTotals),
    ) -> StoreResult<()> {
        let dimensions = match by {
            Some(BreakdownBy::Model) => "harness, model, NULL",
            Some(BreakdownBy::Project) => "harness, '', project_id",
            Some(BreakdownBy::Harness) => "harness, '', NULL",
            None => "'unknown', '', NULL",
        };
        for (range, full) in hour_ranges(range) {
            let (counts, source) = if full {
                (
                    "SUM(requests), SUM(errors)",
                    "read_hours WHERE hour_ms >= ? AND hour_ms < ?",
                )
            } else {
                (
                    "COUNT(*), SUM(is_error)",
                    "routed_events WHERE ts_ms >= ? AND ts_ms < ?",
                )
            };
            let prices = if full {
                ROLLUP_PRICE_SUMS
            } else {
                EVENT_PRICE_SUMS
            };
            let mut sql =
                format!("SELECT {dimensions}, {USAGE_SUMS}, {counts}, {prices} FROM {source}");
            let mut values = vec![range.from_ms.into(), range.to_ms.into()];
            filter.append(&mut sql, &mut values, &self.conn)?;
            if by.is_some() {
                sql.push_str(" GROUP BY 1, 2, 3");
            } else {
                sql.push_str(" HAVING COUNT(*) > 0");
            }
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let mut rows = stmt.query(params_from_iter(values))?;
            while let Some(row) = rows.next()? {
                visit(
                    read_harness(row, 0)?,
                    row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?,
                    row.get_ref(2)?
                        .as_str_or_null()
                        .map_err(rusqlite::Error::from)?,
                    read_usage(row, 3)?,
                );
            }
        }
        Ok(())
    }

    /// Daily usage assembled from the hourly read model and at most two
    /// partial-hour SQL aggregates.
    pub fn filtered_daily_usage(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<(crate::DailyRollup, i64)>> {
        self.filtered_daily_usage_with_offset(range, filter, None)
    }

    /// The caller splits at offset transitions and any non-hour midnight.
    /// This projects retained timestamps without rewriting the ingestion calendar.
    pub fn filtered_daily_usage_with_offset(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        offset_seconds: Option<i32>,
    ) -> StoreResult<Vec<(crate::DailyRollup, i64)>> {
        let mut result = Vec::new();
        for (range, full) in hour_ranges(range) {
            let mut sql = if full {
                format!(
                    "SELECT local_date, harness, COALESCE(project_id, '__unknown__'), model,
                    SUM(requests), SUM(errors), SUM(input), SUM(output), SUM(cache_read),
                    SUM(cache_write), SUM(cache_write_1h), SUM(reasoning), TOTAL(cost_usd),
                    TOTAL(cache_savings_usd), MAX(last_ms), {ROLLUP_PRICE_SUMS}
                    FROM read_hours WHERE hour_ms >= ? AND hour_ms < ?",
                )
            } else {
                format!(
                    "SELECT local_date, harness, COALESCE(project_id, '__unknown__'), model,
                    COUNT(*), SUM(is_error), SUM(input), SUM(output), SUM(cache_read),
                    SUM(cache_write), SUM(cache_write_1h), SUM(reasoning), TOTAL(cost_usd),
                    TOTAL(cache_savings_usd), MAX(ts_ms), {EVENT_PRICE_SUMS}
                    FROM routed_events WHERE ts_ms >= ? AND ts_ms < ?",
                )
            };
            if let Some(offset) = offset_seconds {
                let stamp = if full { "hour_ms" } else { "ts_ms" };
                sql = sql.replacen(
                    "local_date",
                    &format!("date({stamp} * 0.001 + ({offset}), 'unixepoch')"),
                    1,
                );
            }
            let mut values = vec![range.from_ms.into(), range.to_ms.into()];
            filter.append(&mut sql, &mut values, &self.conn)?;
            sql.push_str(" GROUP BY 1, 2, 3, 4");
            let mut stmt = self.conn.prepare_cached(&sql)?;
            for row in stmt.query_map(params_from_iter(values), |row| {
                Ok((
                    crate::DailyRollup {
                        local_date: row.get(0)?,
                        harness: read_harness(row, 1)?,
                        project_id: row.get(2)?,
                        model: row.get(3)?,
                        requests: row.get(4)?,
                        errors: row.get(5)?,
                        tokens: read_tokens(row, 6)?,
                        cost_usd: row.get(12)?,
                        cache_savings_usd: row.get(13)?,
                        sessions: 0,
                        estimated_cost_usd: row.get(15)?,
                        unpriced_requests: row.get(16)?,
                    },
                    row.get(14)?,
                ))
            })? {
                result.push(row?);
            }
        }
        Ok(result)
    }

    pub fn filtered_daily_sessions(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<crate::DailySession>> {
        self.filtered_daily_sessions_with_offset(range, filter, None)
    }

    /// The caller splits at offset transitions and any non-hour midnight.
    /// This projects retained timestamps without rewriting the ingestion calendar.
    pub fn filtered_daily_sessions_with_offset(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        offset_seconds: Option<i32>,
    ) -> StoreResult<Vec<crate::DailySession>> {
        let mut result = Vec::new();
        for (range, full) in hour_ranges(range) {
            let source = if full {
                "read_sessions_hours WHERE hour_ms >= ? AND hour_ms < ?"
            } else {
                "routed_events WHERE ts_ms >= ? AND ts_ms < ?"
            };
            let mut sql = format!("SELECT DISTINCT local_date, harness, COALESCE(project_id, '__unknown__'), model, session_id FROM {source}");
            if let Some(offset) = offset_seconds {
                let stamp = if full { "hour_ms" } else { "ts_ms" };
                sql = sql.replacen(
                    "local_date",
                    &format!("date({stamp} * 0.001 + ({offset}), 'unixepoch')"),
                    1,
                );
            }
            let mut values = vec![range.from_ms.into(), range.to_ms.into()];
            filter.append(&mut sql, &mut values, &self.conn)?;
            let mut stmt = self.conn.prepare_cached(&sql)?;
            for row in stmt.query_map(params_from_iter(values), |row| {
                Ok(crate::DailySession {
                    local_date: row.get(0)?,
                    harness: read_harness(row, 1)?,
                    project_id: row.get(2)?,
                    model: row.get(3)?,
                    session_id: row.get(4)?,
                    retained: true,
                })
            })? {
                result.push(row?);
            }
        }
        Ok(result)
    }

    pub fn analytics_sessions(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        mut visit: impl FnMut(Harness, &str),
    ) -> StoreResult<()> {
        for (range, full) in hour_ranges(range) {
            let mut sql = String::from(if full {
                "SELECT DISTINCT harness, session_id FROM (
                    SELECT harness, session_id, hour_ms, model, NULLIF(project_key, '') AS project_id,
                           'unknown' AS route FROM read_session_hours
                    UNION ALL
                    SELECT harness, session_id, hour_ms, model, NULLIF(project_key, ''), route
                    FROM read_session_hours_routes
                 ) WHERE hour_ms >= ? AND hour_ms < ?"
            } else {
                "SELECT DISTINCT harness, session_id FROM routed_events WHERE ts_ms >= ? AND ts_ms < ?"
            });
            let mut values: Vec<Value> = vec![range.from_ms.into(), range.to_ms.into()];
            filter.append(&mut sql, &mut values, &self.conn)?;
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let mut rows = stmt.query(params_from_iter(values))?;
            while let Some(row) = rows.next()? {
                visit(
                    read_harness(row, 0)?,
                    row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?,
                );
            }
        }
        Ok(())
    }

    /// Does a complete stored day have more requests than its surviving
    /// detail? Use the same test as the partial-day subtraction below.
    pub fn has_archived_usage(&self, first: &str, last: &str) -> StoreResult<bool> {
        let sql = format!("{ARCHIVED_DATES} SELECT 1 FROM archived_dates LIMIT 1");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        Ok(stmt.exists(params![first, last])?)
    }

    /// Permanent rollups include retained events. Select only dates with
    /// pruned detail and subtract retained contributions on those dates.
    pub fn analytics_archived_usage(
        &self,
        first: &str,
        last: &str,
        filter: UsageFilter<'_>,
        mut visit: impl FnMut(&str, Harness, &str, Option<&str>, PeriodTotals) -> StoreResult<()>,
    ) -> StoreResult<()> {
        if matches!(
            filter.subscription_route,
            Some(SubscriptionRoute::Official | SubscriptionRoute::Provider(_))
        ) {
            return Ok(());
        }
        let sql = format!(
            "{ARCHIVED_DATES}, contributions AS (
                SELECT local_date, harness, model, project_id, 'unknown' AS route, requests, errors,
                       input, output, cache_read, cache_write, cache_write_1h, reasoning, cost_usd,
                       estimated_cost_usd, unpriced_requests
                FROM archived_dates JOIN daily_rollups USING (local_date)
                UNION ALL
                SELECT local_date, harness, model, project_id, 'unknown', -requests, -errors,
                       -input, -output, -cache_read, -cache_write, -cache_write_1h, -reasoning, -cost_usd,
                       -estimated_cost_usd, -unpriced_requests
                FROM archived_dates JOIN read_hours USING (local_date)
            )
            SELECT local_date, harness, model, project_id, {USAGE_SUMS}, SUM(requests), SUM(errors), {ROLLUP_PRICE_SUMS}
            FROM contributions c WHERE 1"
        );
        let mut sql = sql;
        let mut values = vec![first.to_owned().into(), last.to_owned().into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        if filter.subscription_route.is_some() {
            sql.push_str(ARCHIVED_UNROUTED);
        }
        sql.push_str(" GROUP BY 1, 2, 3, 4 HAVING SUM(requests) > 0");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            visit(
                row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?,
                read_harness(row, 1)?,
                row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?,
                row.get_ref(3)?
                    .as_str_or_null()
                    .map_err(rusqlite::Error::from)?,
                read_usage(row, 4)?,
            )?;
        }
        Ok(())
    }

    /// Complete UTC hours come from the sparse read model; only boundary hours touch events.
    pub fn analytics_error_kinds(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        by: Option<BreakdownBy>,
        mut visit: impl FnMut(i64, Harness, &str, Option<&str>, ErrorKind, u64),
    ) -> StoreResult<()> {
        let dimensions = error_dimensions(by);
        for (range, full) in hour_ranges(range) {
            let (time, count, source) = if full {
                (
                    "hour_ms",
                    "SUM(requests)",
                    "read_error_hours WHERE hour_ms >= ? AND hour_ms < ?",
                )
            } else {
                (
                    "MIN(ts_ms)",
                    "COUNT(*)",
                    "routed_events WHERE ts_ms >= ? AND ts_ms < ? AND error_kind IS NOT NULL",
                )
            };
            let mut sql = format!("SELECT {time}, {dimensions}, error_kind, {count} FROM {source}");
            let mut values = vec![range.from_ms.into(), range.to_ms.into()];
            filter.append(&mut sql, &mut values, &self.conn)?;
            sql.push_str(if full {
                " GROUP BY 1, 2, 3, 4, 5"
            } else {
                " GROUP BY 2, 3, 4, 5"
            });
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let mut rows = stmt.query(params_from_iter(values))?;
            while let Some(row) = rows.next()? {
                if let Some(kind) = crate::capture::error_kind(row.get(4)?) {
                    visit(
                        row.get(0)?,
                        read_harness(row, 1)?,
                        row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?,
                        row.get_ref(3)?
                            .as_str_or_null()
                            .map_err(rusqlite::Error::from)?,
                        kind,
                        row.get(5)?,
                    );
                }
            }
        }
        Ok(())
    }

    pub fn analytics_archived_error_kinds(
        &self,
        dates: (&str, &str),
        filter: UsageFilter<'_>,
        by: Option<BreakdownBy>,
        mut visit: impl FnMut(&str, Harness, &str, Option<&str>, ErrorKind, u64) -> StoreResult<()>,
    ) -> StoreResult<()> {
        if matches!(
            filter.subscription_route,
            Some(SubscriptionRoute::Official | SubscriptionRoute::Provider(_))
        ) {
            return Ok(());
        }
        let dimensions = error_dimensions(by);
        let mut sql = format!(
            "SELECT local_date, {dimensions}, error_kind, SUM(requests)
             FROM (SELECT a.*, m.project_id FROM archived_daily_error_kinds a
                   LEFT JOIN cwd_map m ON m.cwd = a.cwd)
             WHERE local_date >= ? AND local_date <= ?"
        );
        let mut values = vec![dates.0.to_owned().into(), dates.1.to_owned().into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(" GROUP BY 1, 2, 3, 4, 5");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            if let Some(kind) = crate::capture::error_kind(row.get(4)?) {
                visit(
                    row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?,
                    read_harness(row, 1)?,
                    row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?,
                    row.get_ref(3)?
                        .as_str_or_null()
                        .map_err(rusqlite::Error::from)?,
                    kind,
                    row.get(5)?,
                )?;
            }
        }
        Ok(())
    }

    pub fn analytics_archived_sessions(
        &self,
        first: &str,
        last: &str,
        filter: UsageFilter<'_>,
        mut visit: impl FnMut(Harness, &str),
    ) -> StoreResult<()> {
        if matches!(
            filter.subscription_route,
            Some(SubscriptionRoute::Official | SubscriptionRoute::Provider(_))
        ) {
            return Ok(());
        }
        let mut sql = format!(
            "{ARCHIVED_DATES}
             SELECT DISTINCT harness, session_id FROM (
                 SELECT local_date, harness, cwd, model, 'unknown' AS route FROM archived_dates JOIN daily_rollups c USING (local_date)
                 WHERE 1"
        );
        let mut values = vec![first.to_owned().into(), last.to_owned().into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        if filter.subscription_route.is_some() {
            sql.push_str(ARCHIVED_UNROUTED);
        }
        sql.push_str(") JOIN rollup_sessions USING (local_date, harness, cwd, model)");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            visit(
                read_harness(row, 0)?,
                row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?,
            );
        }
        Ok(())
    }
}

fn error_dimensions(by: Option<BreakdownBy>) -> &'static str {
    match by {
        Some(BreakdownBy::Model) => "'unknown', model, NULL",
        Some(BreakdownBy::Project) => "'unknown', '', project_id",
        Some(BreakdownBy::Harness) => "harness, '', NULL",
        None => "'unknown', '', NULL",
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct RequestCursor {
    sort: RequestSort,
    ts: i64,
    id: String,
    rank: Option<CursorRank>,
}

#[derive(serde::Serialize, serde::Deserialize)]
enum CursorRank {
    Integer(i64),
    Real(u64),
}

impl RequestCursor {
    fn encode(&self) -> StoreResult<String> {
        use std::fmt::Write;
        let bytes = serde_json::to_vec(self)?;
        let mut encoded = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            let _ = write!(encoded, "{byte:02x}");
        }
        Ok(encoded)
    }

    fn decode(encoded: &str, sort: RequestSort) -> StoreResult<Self> {
        let invalid = || {
            crate::StoreError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid request cursor",
            ))
        };
        if !encoded.len().is_multiple_of(2) || !encoded.is_ascii() {
            return Err(invalid());
        }
        let bytes = (0..encoded.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&encoded[i..i + 2], 16).map_err(|_| invalid()))
            .collect::<StoreResult<Vec<_>>>()?;
        let cursor: Self = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if cursor.sort != sort {
            return Err(invalid());
        }
        Ok(cursor)
    }

    fn append(&self, sql: &mut String, values: &mut Vec<Value>, column: &str) {
        let boundary = if self.sort == RequestSort::Oldest {
            ">"
        } else {
            "<"
        };
        if column.is_empty() {
            sql.push_str(&format!(" AND (ts_ms, event_id) {boundary} (?, ?)"));
        } else if let Some(rank) = &self.rank {
            sql.push_str(&format!(" AND (({column}, ts_ms, event_id) < (?, ?, ?)"));
            values.push(match rank {
                CursorRank::Integer(value) => (*value).into(),
                CursorRank::Real(value) => f64::from_bits(*value).into(),
            });
            if self.sort == RequestSort::LatencyDesc {
                sql.push_str(" OR latency_ms IS NULL");
            }
            sql.push(')');
        } else {
            sql.push_str(&format!(
                " AND {column} IS NULL AND (ts_ms, event_id) < (?, ?)"
            ));
        }
        values.extend([self.ts.into(), self.id.clone().into()]);
    }
}

// Permanent daily totals lack route detail. A pruned 15-minute bucket
// intersecting a known route cannot safely be assigned to a subscription.
const ARCHIVED_UNROUTED: &str = " AND NOT EXISTS (
    SELECT 1 FROM history_pruned_usage p JOIN route_logins r
      ON r.harness = p.harness AND r.route <> 'unknown'
      AND r.from_ms < p.from_ms + 900000 AND (r.to_ms IS NULL OR r.to_ms > p.from_ms)
    WHERE p.harness = c.harness AND p.local_date = c.local_date AND p.model = c.model
)";

const ARCHIVED_DATES: &str = "WITH archived_dates AS MATERIALIZED (
    SELECT local_date FROM daily_rollups LEFT JOIN retained_day_bounds USING (local_date)
    WHERE local_date BETWEEN ? AND ?
    GROUP BY local_date HAVING SUM(requests) > COALESCE(MAX(event_count), 0)
)";

fn read_usage(row: &Row<'_>, start: usize) -> rusqlite::Result<PeriodTotals> {
    Ok(PeriodTotals {
        tokens: read_tokens(row, start)?,
        cost_usd: row.get(start + 6)?,
        requests: row.get(start + 7)?,
        errors: row.get(start + 8)?,
        estimated_cost_usd: row.get(start + 9)?,
        unpriced_requests: row.get(start + 10)?,
        ..PeriodTotals::default()
    })
}

fn request_row(row: &Row<'_>) -> rusqlite::Result<RequestRow> {
    let harness = read_harness(row, 2)?;
    let model: String = row.get(3)?;
    let tokens = read_tokens(row, 7)?;
    let latency_ms = row.get(14)?;
    let ttft_ms = row.get(15)?;
    let timing_estimated = row.get(16)?;
    let sample = TimingSample::new(tokens.output, ttft_ms, latency_ms, timing_estimated);
    Ok(RequestRow {
        id: row.get(0)?,
        ts_ms: row.get(1)?,
        harness,
        model,
        project_id: row.get(4)?,
        project_name: row.get(5)?,
        session_id: row.get(6)?,
        tokens,
        cost_usd: row.get(13)?,
        price_source: Some(crate::prices::decode_source(row.get(23)?)),
        price_from: row.get(24)?,
        latency_ms,
        ttft_ms,
        speed: sample.speed,
        timing_estimated,
        status: if row.get(17)? {
            RequestStatus::Error
        } else {
            RequestStatus::Ok
        },
        error_kind: row
            .get::<_, Option<u8>>(21)?
            .and_then(crate::capture::error_kind),
        context_tokens: row
            .get::<_, Option<bool>>(20)?
            .unwrap_or(false)
            .then(|| tokens.context()),
        effort: row.get(22)?,
        tool_calls: row.get(18)?,
        device_id: None,
    })
}

#[cfg(test)]
mod tests {
    use tokencup_model::{TokenCounts, UsageEvent, UsageSink};

    use super::*;

    #[test]
    fn legacy_index_backfill_resumes_across_updates_and_deletes() -> StoreResult<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("request-index.db");
        let mut old = Store::open(&path)?;
        old.conn
            .execute_batch(crate::quota_share::DROP_SHARE_SCHEMA)?;
        let downgrade = "DROP TABLE git_pr_members;
             DROP TABLE git_language_lines;
             DROP TABLE git_branch_tips;
             DROP TABLE git_commits;
             DROP TABLE git_projects;
             DROP TABLE git_repos;
             DROP TRIGGER read_request_insert;
             DROP TRIGGER read_request_update;
             DROP TRIGGER read_request_delete;
             DROP VIEW read_request_fields;
             DROP TABLE read_request_index;
             DELETE FROM kv WHERE key = 'read.request_index';
             PRAGMA user_version = 10;";
        let ts = 1_750_000_000_000;
        let event = |id: &str, ms| UsageEvent {
            id: id.into(),
            harness: Harness::Claude,
            model: "claude-sonnet".into(),
            session_id: "fixture".into(),
            ts_ms: ms,
            tokens: TokenCounts {
                output: 100,
                ..Default::default()
            },
            cost_usd: Some(1.0),
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: Vec::new(),
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
            cwd: None,
            git_branch: None,
            project_id: None,
        };
        old.write_events(vec![event("pruned", ts - 1), event("existing", ts)])?;
        crate::tests::undo_price_schema(&old.conn)?;
        old.conn
            .execute_batch(crate::tests::UNDO_CLAUDE_CURSOR_SCHEMA)?;
        old.conn.execute_batch(crate::tests::UNDO_CAPTURE_SCHEMA)?;
        old.conn
            .execute_batch(crate::tests::UNDO_SUBSCRIPTION_USAGE_SCHEMA)?;
        old.conn.execute_batch(crate::tests::UNDO_ROUTE_SCHEMA)?;
        old.conn.execute_batch(downgrade)?;
        drop(old);
        let mut store = Store::open(&path)?;
        assert!(!store.request_index_ready()?);
        let mut query: RequestQuery = serde_json::from_value(serde_json::json!({
            "range": {"fromMs": ts - 1, "toMs": ts + 2}, "limit": 1, "offset": 0,
        }))?;
        assert_eq!(store.request_page(&query, None, &[])?.total, 2);
        assert!(!store.backfill_request_index()?);
        let mut changed = event("existing", ts);
        changed.is_error = true;
        changed.cost_usd = Some(3.0);
        store
            .insert_events(vec![changed, event("added", ts)])
            .unwrap();
        assert_eq!(store.prune_events_before(ts)?, 1);
        query.sort = Some(RequestSort::CostDesc);
        let during = store.request_page(&query, None, &[])?;
        assert_eq!(during.total, 2);
        assert_eq!(during.rows[0].id, "existing");
        assert_eq!(during.rows[0].status, RequestStatus::Error);
        drop(store);

        let mut store = Store::open(&path)?;
        assert!(store.backfill_request_index()?);
        assert!(store.request_index_ready()?);
        assert!(store.backfill_request_index()?);
        store.vacuum()?;
        assert_eq!(store.request_page(&query, None, &[])?, during);
        query.offset = 1;
        assert_eq!(store.request_page(&query, None, &[])?.rows[0].id, "added");
        Ok(())
    }
}
