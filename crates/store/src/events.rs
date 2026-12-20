use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use chrono::{DateTime, Datelike, FixedOffset, Local, NaiveDateTime, Offset, Timelike, Utc};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, OptionalExtension, Row, TransactionBehavior};
use tokencup_model::{
    Harness, PriceSource, Pricer, RhythmCell, SubscriptionUsage, TimeRange, TokenCounts, UsageEvent,
};

use crate::projects;
use crate::rollups::{read_tokens, Bucket, Contribution, RollupWriter};
use crate::{
    decode_json, finite, read_harness, Store, StoreError, StoreResult, UsageFilter, UNKNOWN_PROJECT,
};

#[derive(Debug, Clone, PartialEq)]
pub struct EventRow {
    pub event: UsageEvent,
    pub imported: bool,
    pub local_date: String,
    pub local_hour: u8,
    /// Monday is 0, Sunday is 6.
    pub weekday: u8,
    pub cache_savings_usd: f64,
    pub priced: bool,
    pub price_source: PriceSource,
}

pub struct EventTiming {
    pub harness: Harness,
    pub model: String,
    pub output: u64,
    pub ttft_ms: Option<i64>,
    pub latency_ms: Option<i64>,
    pub estimated: bool,
}

pub struct SubscriptionUsageRow {
    pub harness: Harness,
    pub model: String,
    pub account_key: Option<String>,
    pub totals: SubscriptionUsage,
}

#[derive(PartialEq, Eq)]
pub struct SubscriptionCursor {
    pub rowid: i64,
    pub rowid_epoch: i64,
    pub routes: i64,
    pub schema: i64,
    pub quotas: (i64, i64),
}

fn append_subscription_cursor(
    sql: &mut String,
    values: &mut Vec<Value>,
    rowid: &str,
    after: Option<i64>,
    through: Option<i64>,
) {
    if let Some(after) = after {
        // Drive small append reads from the rowid index, even for late events.
        sql.push_str(&format!(
            " AND {rowid} IN (SELECT rowid FROM events NOT INDEXED WHERE rowid > ?)"
        ));
        values.push(after.into());
    }
    if let Some(through) = through {
        sql.push_str(&format!(" AND {rowid} <= ?"));
        values.push(through.into());
    }
}

pub struct ModelRangeUsage {
    pub harness: Harness,
    pub model: String,
    pub tokens: TokenCounts,
    pub cost_usd: f64,
    pub requests: u64,
    pub sessions: u64,
}

pub(crate) const PREVIOUS_COLUMNS: &str =
    "local_date, harness, COALESCE(cwd, '__unknown__'), model,
     session_id, input, output, cache_read, cache_write, cache_write_1h,
     reasoning, is_error, COALESCE(cost_usd, 0), cache_savings_usd,
     ts_ms, local_hour, weekday, price_source";

impl Store {
    pub fn for_each_event_timing(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        mut read: impl FnMut(EventTiming),
    ) -> StoreResult<()> {
        let mut sql = String::from(
            "SELECT harness, model, output, ttft_ms, latency_ms, timing_estimated
             FROM routed_events WHERE ts_ms >= ? AND ts_ms < ?
             AND (ttft_ms IS NOT NULL OR latency_ms IS NOT NULL)",
        );
        let mut values = vec![range.from_ms.into(), range.to_ms.into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            read(EventTiming {
                harness: read_harness(row, 0)?,
                model: row.get(1)?,
                output: row.get(2)?,
                ttft_ms: row.get(3)?,
                latency_ms: row.get(4)?,
                estimated: row.get(5)?,
            });
        }
        Ok(())
    }

    /// Visit each rated session/model pair that has matching event detail.
    pub fn for_each_model_rating(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        mut read: impl FnMut(Harness, String, String, i8),
    ) -> StoreResult<()> {
        let mut sql = String::from(
            "SELECT harness, model, session_id, rating
             FROM (
                 SELECT harness AS rated_harness, session_id AS rated_session, rating,
                        project_id AS rated_project, cwd AS rated_cwd
                 FROM sessions WHERE rating IN (-1, 1)
             ) s CROSS JOIN routed_events
             ON (harness, session_id) = (s.rated_harness, s.rated_session)
             WHERE ts_ms >= ? AND ts_ms < ?",
        );
        if !filter.include_hidden {
            sql.push_str(
                " AND (s.rated_cwd IS NULL OR s.rated_project IS NULL
                       OR s.rated_project NOT IN (SELECT id FROM projects WHERE hidden))",
            );
        }
        let mut values = vec![range.from_ms.into(), range.to_ms.into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(" GROUP BY harness, model, session_id");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            read(read_harness(row, 0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        }
        Ok(())
    }

    pub fn event_rhythm(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<RhythmCell>> {
        let mut sql = String::from(
            "SELECT weekday, local_hour, COUNT(*), COALESCE(SUM(cost_usd), 0.0)
             FROM routed_events WHERE ts_ms >= ? AND ts_ms < ?",
        );
        let mut values = vec![range.from_ms.into(), range.to_ms.into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(" GROUP BY weekday, local_hour");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), |row| {
            Ok(RhythmCell {
                weekday: row.get(0)?,
                hour: row.get(1)?,
                requests: row.get(2)?,
                cost_usd: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn event_count(&self, range: TimeRange) -> StoreResult<u64> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT COUNT(*) FROM routed_events WHERE ts_ms >= ? AND ts_ms < ?")?;
        Ok(stmt.query_row(params![range.from_ms, range.to_ms], |row| row.get(0))?)
    }

    /// Totals for an exact timestamp range without decoding per-event metadata.
    pub fn event_usage_totals(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
    ) -> StoreResult<(TokenCounts, f64, u64)> {
        let mut sql = String::from(
            "SELECT COALESCE(SUM(input), 0), COALESCE(SUM(output), 0),
                    COALESCE(SUM(cache_read), 0), COALESCE(SUM(cache_write), 0),
                    COALESCE(SUM(cache_write_1h), 0), COALESCE(SUM(reasoning), 0),
                    COALESCE(SUM(cost_usd), 0), COUNT(*)
             FROM routed_events WHERE ts_ms >= ? AND ts_ms < ?",
        );
        let mut values = vec![range.from_ms.into(), range.to_ms.into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        let mut stmt = self.conn.prepare_cached(&sql)?;
        Ok(stmt.query_row(params_from_iter(values), |row| {
            Ok((read_tokens(row, 0)?, row.get(6)?, row.get(7)?))
        })?)
    }

    /// Exact model totals with distinct sessions, including only visible projects.
    pub fn event_usage_by_model(&self, range: TimeRange) -> StoreResult<Vec<ModelRangeUsage>> {
        self.model_usage(range, UsageFilter::default())
    }

    pub fn subscription_usage_by_model(
        &self,
        range: TimeRange,
    ) -> StoreResult<Vec<ModelRangeUsage>> {
        self.model_usage(
            range,
            UsageFilter {
                include_hidden: true,
                ..UsageFilter::default()
            },
        )
    }

    pub fn subscription_usage_for_harness(
        &self,
        range: TimeRange,
        harness: Harness,
    ) -> StoreResult<Vec<ModelRangeUsage>> {
        let filter = UsageFilter {
            harness: Some(harness),
            include_hidden: true,
            ..UsageFilter::default()
        };
        self.model_usage(range, filter)
    }

    fn model_usage(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<ModelRangeUsage>> {
        self.read_snapshot(|| {
            if let Some(rows) = self.exact_model_rollups(range, filter)? {
                return Ok(rows);
            }
            self.exact_model_events(range, filter)
        })
    }

    fn exact_model_events(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<ModelRangeUsage>> {
        self.model_events_in_periods(&[range], filter)
    }

    /// Aggregate retained details in disjoint login periods, counting each session once.
    pub fn subscription_usage_in_periods(
        &self,
        harness: Harness,
        periods: &[TimeRange],
    ) -> StoreResult<Vec<ModelRangeUsage>> {
        if let [period] = periods {
            return self.subscription_usage_for_harness(*period, harness);
        }
        self.model_events_in_periods(
            periods,
            UsageFilter {
                harness: Some(harness),
                include_hidden: true,
                ..UsageFilter::default()
            },
        )
    }

    fn model_events_in_periods(
        &self,
        periods: &[TimeRange],
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<ModelRangeUsage>> {
        if periods.is_empty() {
            return Ok(Vec::new());
        }
        let mut sql = String::from(
            "SELECT harness, model, SUM(input), SUM(output), SUM(cache_read),
                    SUM(cache_write), SUM(cache_write_1h), SUM(reasoning),
                    COALESCE(SUM(cost_usd), 0), COUNT(*), COUNT(DISTINCT session_id)
             FROM routed_events
             WHERE (",
        );
        let mut values = Vec::with_capacity(2 * periods.len() + 1);
        for (i, range) in periods.iter().enumerate() {
            if i != 0 {
                sql.push_str(" OR ");
            }
            sql.push_str("(ts_ms >= ? AND ts_ms < ?)");
            values.extend([range.from_ms.into(), range.to_ms.into()]);
        }
        sql.push(')');
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(" GROUP BY harness, model");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), read_model_usage)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn exact_model_rollups(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Option<Vec<ModelRangeUsage>>> {
        if range.from_ms >= range.to_ms {
            return Ok(Some(Vec::new()));
        }
        let offset = current_offset();
        let (Ok(first), Ok(last)) = (
            local_time(range.from_ms, offset),
            local_time(range.to_ms - 1, offset),
        ) else {
            return Ok(None);
        };
        let (mut first, mut last) = (first.date(), last.date());
        let query_dates = [first.to_string(), last.to_string()];
        if self
            .complete_rollup_detail(&query_dates[0], &query_dates[1], range)?
            .is_none()
        {
            let (Some(next), Some(previous)) = (first.succ_opt(), last.pred_opt()) else {
                return Ok(None);
            };
            if next > previous {
                return Ok(None);
            }
            (first, last) = (next, previous);
            if self
                .complete_rollup_detail(&first.to_string(), &last.to_string(), range)?
                .is_none()
            {
                return Ok(None);
            }
        }
        let mut groups = BTreeMap::new();
        let mut sessions = BTreeMap::<_, BTreeSet<_>>::new();
        let (first_date, last_date) = (first.to_string(), last.to_string());
        for row in self.model_rollup_totals(&first_date, &last_date, filter)? {
            groups.insert((row.harness, row.model.clone()), row);
        }
        for (harness, model, session) in
            self.rollup_model_sessions(&first_date, &last_date, filter)?
        {
            sessions
                .entry((harness, model))
                .or_default()
                .insert(session);
        }
        // Stored offsets may differ from the current one by almost two days.
        // Bound the edge queries using UTC: all stored offsets are under 24h.
        let (Ok(utc_first), Ok(utc_last)) = (
            local_time(range.from_ms, Utc.fix()),
            local_time(range.to_ms - 1, Utc.fix()),
        ) else {
            return Ok(None);
        };
        let (Some(edge_first), Some(edge_last)) =
            (utc_first.date().pred_opt(), utc_last.date().succ_opt())
        else {
            return Ok(None);
        };
        let (Some(left_end), Some(right_start)) = (first.pred_opt(), last.succ_opt()) else {
            return Ok(None);
        };
        for (start, end) in [(edge_first, left_end), (right_start, edge_last)] {
            if start > end {
                continue;
            }
            for (row, session) in
                self.model_edge_usage(range, &start.to_string(), &end.to_string(), filter)?
            {
                sessions
                    .entry((row.harness, row.model.clone()))
                    .or_default()
                    .insert(session);
                groups
                    .entry((row.harness, row.model.clone()))
                    .and_modify(|group| {
                        group.tokens.add(&row.tokens);
                        group.cost_usd += row.cost_usd;
                        group.requests += row.requests;
                    })
                    .or_insert(row);
            }
        }
        for (key, group) in &mut groups {
            group.sessions = sessions
                .get(key)
                .map_or(0, |sessions| sessions.len() as u64);
        }
        Ok(Some(groups.into_values().collect()))
    }

    fn model_rollup_totals(
        &self,
        first: &str,
        last: &str,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<ModelRangeUsage>> {
        let mut sql = String::from(
            "SELECT harness, model, SUM(input), SUM(output), SUM(cache_read),
                    SUM(cache_write), SUM(cache_write_1h), SUM(reasoning),
                    SUM(cost_usd), SUM(requests), 0
             FROM daily_rollups WHERE local_date BETWEEN ? AND ?",
        );
        let mut values = vec![first.to_owned().into(), last.to_owned().into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(" GROUP BY harness, model");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), read_model_usage)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn model_edge_usage(
        &self,
        range: TimeRange,
        first: &str,
        last: &str,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<(ModelRangeUsage, String)>> {
        let mut sql = String::from(
            "SELECT harness, model, SUM(input), SUM(output), SUM(cache_read),
                    SUM(cache_write), SUM(cache_write_1h), SUM(reasoning),
                    COALESCE(SUM(cost_usd), 0), COUNT(*), 0, session_id
             FROM routed_events
             WHERE local_date BETWEEN ? AND ? AND ts_ms >= ? AND ts_ms < ?",
        );
        let mut values = vec![
            first.to_owned().into(),
            last.to_owned().into(),
            range.from_ms.into(),
            range.to_ms.into(),
        ];
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(" GROUP BY harness, model, session_id");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), |row| {
            Ok((read_model_usage(row)?, row.get(11)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Aggregate subscription usage by harness and model, including hidden projects.
    pub fn subscription_usage(
        &self,
        range: TimeRange,
        unrouted_only: bool,
    ) -> StoreResult<Vec<(Harness, String, SubscriptionUsage)>> {
        Ok(self
            .subscription_totals(range, unrouted_only, false, None, None)?
            .into_iter()
            .map(|r| (r.harness, r.model, r.totals))
            .collect())
    }

    /// Split totals at login boundaries. Rows with no account precede the first
    /// interval or belong to a harness without observations. Logout gaps are omitted.
    pub fn subscription_usage_by_login(
        &self,
        range: TimeRange,
        unrouted_only: bool,
    ) -> StoreResult<Vec<SubscriptionUsageRow>> {
        self.subscription_usage_by_login_rows(range, unrouted_only, None, None)
    }

    pub fn subscription_usage_by_login_rows(
        &self,
        range: TimeRange,
        unrouted_only: bool,
        after: Option<i64>,
        through: Option<i64>,
    ) -> StoreResult<Vec<SubscriptionUsageRow>> {
        self.subscription_totals(range, unrouted_only, true, after, through)
    }

    fn subscription_totals(
        &self,
        range: TimeRange,
        unrouted_only: bool,
        by_login: bool,
        after: Option<i64>,
        through: Option<i64>,
    ) -> StoreResult<Vec<SubscriptionUsageRow>> {
        self.read_snapshot(|| {
            let (mut sql, args) = self.subscription_samples(range, by_login, after, through)?;
            sql.push_str(" SELECT e.harness, e.model, ");
            sql.push_str(if by_login { "l.account_key" } else { "NULL" });
            sql.push_str(
                ", SUM(e.requests), SUM(e.tokens), COALESCE(SUM(e.cost_usd), 0),
                         MAX(e.ts_ms) FROM samples e",
            );
            if by_login {
                sql.push_str(
                    " LEFT JOIN account_logins l ON l.id = (
                SELECT id FROM account_logins WHERE harness = e.harness AND from_ms <= e.ts_ms
                ORDER BY from_ms DESC, id DESC LIMIT 1
            ) WHERE (l.to_ms IS NULL OR e.ts_ms < l.to_ms)",
                );
            }
            if unrouted_only {
                sql.push_str(if by_login {
                    " AND e.route = 'unknown'"
                } else {
                    " WHERE e.route = 'unknown'"
                });
            }
            sql.push_str(" GROUP BY 1, 2, 3");
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(params_from_iter(args), |row| {
                Ok(SubscriptionUsageRow {
                    harness: read_harness(row, 0)?,
                    model: row.get(1)?,
                    account_key: row.get(2)?,
                    totals: SubscriptionUsage {
                        requests_7d: row.get(3)?,
                        tokens_7d: row.get(4)?,
                        cost_usd_7d: row.get(5)?,
                        last_used_ms: row.get(6)?,
                    },
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Subscription totals cover retained usage including hidden projects.
    /// Keep the source identical for model, login and routed-plan queries.
    fn subscription_samples(
        &self,
        range: TimeRange,
        by_login: bool,
        after: Option<i64>,
        through: Option<i64>,
    ) -> StoreResult<(String, Vec<Value>)> {
        use crate::heavy_reads::{hour_ceiling, hour_floor, hours_current};
        let start = hour_ceiling(range.from_ms);
        let end = hour_floor(range.to_ms);
        let mut args = vec![range.from_ms.into(), range.to_ms.into()];
        // A rowid cursor can bisect any hour. Preserve exact detail for incremental
        // updates, unrefreshed rollups and queries shorter than a complete hour.
        let sql = if after.is_none()
            && through.is_none()
            && start < end
            && hours_current(&self.conn)?
        {
            args.extend([Value::Integer(start), Value::Integer(end)]);
            let cuts = if by_login {
                "SELECT from_ms FROM account_logins WHERE from_ms > ?3 AND from_ms < ?4
                 UNION ALL SELECT to_ms FROM account_logins WHERE to_ms > ?3 AND to_ms < ?4"
            } else {
                "SELECT NULL WHERE 0"
            };
            // A login or logout within an hour requires individual event timestamps.
            // Deduplicate cut hours across harnesses so each event contributes once.
            format!("WITH boundaries(ms) AS ({cuts}), cuts(h) AS MATERIALIZED (
                SELECT DISTINCT ms - ((ms % 3600000 + 3600000) % 3600000)
                FROM boundaries WHERE ms % 3600000 <> 0
            ), edges(lo, hi) AS (
                VALUES (?1, ?3), (?4, ?2) UNION ALL SELECT h, h + 3600000 FROM cuts
            ), samples AS (
                SELECT harness, model, last_ms AS ts_ms, requests,
                       input + output + cache_read + cache_write + cache_write_1h AS tokens, cost_usd, route, project_id
                FROM read_hours WHERE hour_ms >= ?3 AND hour_ms < ?4
                    AND hour_ms NOT IN (SELECT h FROM cuts)
                UNION ALL
                SELECT harness, model, ts_ms, 1,
                       input + output + cache_read + cache_write + cache_write_1h, cost_usd, route, project_id
                FROM edges CROSS JOIN routed_events
                WHERE ts_ms >= lo AND ts_ms < hi")
        } else {
            let mut raw = String::from("WITH samples AS (
                SELECT harness, model, ts_ms, 1 AS requests,
                       input + output + cache_read + cache_write + cache_write_1h AS tokens, cost_usd, route, project_id
                FROM routed_events e WHERE ts_ms >= ?1 AND ts_ms < ?2");
            append_subscription_cursor(&mut raw, &mut args, "e.rowid", after, through);
            raw
        };
        Ok((sql + ")", args))
    }

    pub fn subscription_routed_totals(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        after: Option<i64>,
        through: Option<i64>,
    ) -> StoreResult<SubscriptionUsage> {
        self.read_snapshot(|| {
            let (mut sql, mut values) = self.subscription_samples(range, false, after, through)?;
            sql.push_str(
                " SELECT COALESCE(SUM(requests), 0), COALESCE(SUM(tokens), 0),
                      COALESCE(SUM(cost_usd), 0.0), MAX(ts_ms) FROM samples WHERE 1",
            );
            filter.append(&mut sql, &mut values, &self.conn)?;
            Ok(self
                .conn
                .prepare_cached(&sql)?
                .query_row(params_from_iter(values), |row| {
                    Ok(SubscriptionUsage {
                        requests_7d: row.get(0)?,
                        tokens_7d: row.get(1)?,
                        cost_usd_7d: row.get(2)?,
                        last_used_ms: row.get(3)?,
                    })
                })?)
        })
    }

    /// Read within the same snapshot as the usage queries that consume this cursor.
    pub fn subscription_cursor(&self) -> StoreResult<SubscriptionCursor> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT COALESCE((SELECT MAX(rowid) FROM events), 0), rowid_epoch, routes, schema_version,
                        COALESCE((SELECT MAX(id) FROM quota_snapshots), 0), quota_edits
                 FROM subscription_usage_revision CROSS JOIN pragma_schema_version WHERE id = 1",
            )?
            .query_row([], |row| Ok(SubscriptionCursor {
                rowid: row.get(0)?,
                rowid_epoch: row.get(1)?,
                routes: row.get(2)?,
                schema: row.get(3)?,
                quotas: (row.get(4)?, row.get(5)?),
            }))?)
    }

    pub fn subscription_repaired_days(
        &self,
        first: i64,
        last: i64,
    ) -> StoreResult<BTreeMap<i64, i64>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT day, revision FROM subscription_usage_repairs WHERE day BETWEEN ? AND ?",
        )?;
        let rows = stmt.query_map(params![first, last], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn subscription_added_times(&self, after: i64) -> StoreResult<Option<TimeRange>> {
        let (first, last): (Option<i64>, Option<i64>) = self
            .conn
            .prepare_cached(
                "SELECT MIN(ts_ms), MAX(ts_ms) FROM events NOT INDEXED WHERE rowid > ?",
            )?
            .query_row([after], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(first.zip(last).map(|(from_ms, last)| TimeRange {
            from_ms,
            to_ms: last.saturating_add(1),
        }))
    }

    /// Stream retained events in ascending timestamp and insertion order.
    pub fn for_each_event_in_range(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        mut visit: impl FnMut(EventRow),
    ) -> StoreResult<()> {
        let mut sql = String::from(
            "SELECT id, harness, session_id, cwd, git_branch, model, ts_ms,
                    input, output, cache_read, cache_write, cache_write_1h, reasoning,
                    cost_usd, latency_ms, ttft_ms, timing_estimated, tool_calls, tool_names,
                    is_error, is_subagent, local_date, local_hour, weekday, cache_savings_usd, priced, project_id, imported, capture_observed, error_kind, effort, COALESCE(price_source, priced)
             FROM routed_events WHERE ts_ms >= ? AND ts_ms < ?",
        );
        let mut values = vec![range.from_ms.into(), range.to_ms.into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(" ORDER BY ts_ms, rowid");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            visit(read_event(row)?);
        }
        Ok(())
    }

    pub fn last_harness_event_ms(
        &self,
        harness: Harness,
        through_ms: i64,
    ) -> StoreResult<Option<i64>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT MAX(ts_ms) FROM read_request_index WHERE harness = ?1 AND ts_ms <= ?2",
            )?
            .query_row(params![harness.as_str(), through_ms], |row| row.get(0))?)
    }

    pub fn last_event_ms(&self) -> StoreResult<Option<i64>> {
        Ok(self
            .conn
            .query_row("SELECT MAX(ts_ms) FROM events WHERE project_id IS NULL OR project_id NOT IN (SELECT id FROM projects WHERE hidden)", [], |row| row.get(0))?)
    }

    pub fn event_count_by_harness(&self) -> StoreResult<BTreeMap<Harness, u64>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT harness, count FROM retained_event_counts WHERE count > 0")?;
        let rows = stmt.query_map([], |row| Ok((read_harness(row, 0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn overview_revision(&self) -> StoreResult<(i64, i64)> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT (SELECT COALESCE(SUM(revision), 0) FROM retained_event_counts),
                    revision + (SELECT revision FROM overview_meta_revision)
             FROM project_merge_revision",
            )?
            .query_row([], |row| Ok((row.get(0)?, row.get(1)?)))?)
    }

    pub(crate) fn write_events(&mut self, batch: Vec<UsageEvent>) -> StoreResult<usize> {
        self.write_events_at_offset(batch, current_offset())
    }

    pub(crate) fn write_events_at_offset(
        &mut self,
        batch: Vec<UsageEvent>,
        offset: FixedOffset,
    ) -> StoreResult<usize> {
        let len = batch.len();
        self.write_event_chunk(&mut batch.into_iter(), offset, len, None, None, true)
    }

    pub(crate) fn write_event_chunk(
        &mut self,
        events: &mut std::vec::IntoIter<UsageEvent>,
        offset: FixedOffset,
        limit: usize,
        deadline: Option<Instant>,
        mut seen_projects: Option<&mut std::collections::BTreeSet<String>>,
        capture: bool,
    ) -> StoreResult<usize> {
        let batch = &events.as_slice()[..limit.min(events.len())];
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let project_ids = projects::ensure_cwds(
            &tx,
            &mut self.resolver,
            batch.iter().filter_map(|event| event.cwd.as_deref()),
        )?;
        let mut inserted = 0;
        let mut replaced_import = false;
        let mut affected = crate::history::Affected::default();
        let has_history = crate::history::has_candidates(&tx)?;
        {
            let mut previous = tx.prepare_cached(&format!(
                "SELECT {PREVIOUS_COLUMNS}, imported FROM events WHERE id = ?"
            ))?;
            let mut upsert = tx.prepare_cached(include_str!("upsert_event.sql"))?;
            let mut rollups = RollupWriter::new(&tx)?;
            let mut samples = crate::capture::SessionModels::default();
            let mut session_efforts: BTreeMap<(Harness, String), String> = BTreeMap::new();
            for event in events.take(limit) {
                let previous = previous
                    .query_row([&event.id], |row| {
                        Ok((read_previous(row)?, row.get::<_, bool>(18)?))
                    })
                    .optional()?;
                let old = previous.map(|(event, imported)| {
                    replaced_import |= imported;
                    event
                });
                if has_history {
                    affected.collector_event(&event, old.as_ref().map(|(_, ts, ..)| *ts));
                }
                let (local_date, hour, weekday) = match &old {
                    Some((c, ts, hour, weekday)) if *ts == event.ts_ms => {
                        (c.bucket.local_date.clone(), *hour, *weekday)
                    }
                    _ => {
                        let time = local_time(event.ts_ms, offset)?;
                        (
                            time.date().to_string(),
                            time.hour(),
                            time.weekday().num_days_from_monday(),
                        )
                    }
                };
                let (computed_cost, savings, source, from) = price(
                    self.pricer.as_deref(),
                    event.harness,
                    &event.model,
                    &event.tokens,
                    event.cost_usd,
                )?;
                let t = &event.tokens;
                let tool_names = serde_json::to_string(&event.tool_names)?;
                let project_id = event
                    .cwd
                    .as_deref()
                    .and_then(|cwd| project_ids.get(cwd))
                    .and_then(Option::as_deref);
                upsert.execute(params![
                    event.id,
                    event.harness.as_str(),
                    event.session_id,
                    event.cwd,
                    event.git_branch,
                    event.model,
                    event.ts_ms,
                    t.input,
                    t.output,
                    t.cache_read,
                    t.cache_write,
                    t.cache_write_1h,
                    t.reasoning,
                    computed_cost,
                    event.latency_ms,
                    event.ttft_ms,
                    event.timing_estimated,
                    event.tool_calls,
                    tool_names,
                    event.is_error,
                    event.is_subagent,
                    local_date,
                    hour,
                    weekday,
                    savings,
                    computed_cost.is_some(),
                    project_id,
                    false,
                    (capture && event.capture.observed).then_some(true),
                    event
                        .capture
                        .error_kind
                        .filter(|_| capture && event.is_error)
                        .map(crate::capture::error_code),
                    event.capture.effort.as_ref().filter(|_| capture),
                    crate::prices::source_code(source),
                    from,
                ])?;
                if capture {
                    samples.observe(&event);
                    if let Some(eff) = event
                        .capture
                        .effort
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let key = (event.harness, event.session_id.clone());
                        let merged = tokencup_collector::codex::merge_effort_csv(
                            session_efforts.get(&key).map(String::as_str),
                            Some(eff),
                        );
                        if let Some(m) = merged {
                            session_efforts.insert(key, m);
                        }
                    }
                }
                if let (Some(seen), Some(id)) = (seen_projects.as_mut(), project_id) {
                    if !seen.contains(id) {
                        seen.insert(id.to_owned());
                    }
                }
                let contribution = Contribution {
                    bucket: Bucket {
                        local_date,
                        harness: event.harness,
                        model: event.model,
                        cwd: event.cwd.unwrap_or_else(|| UNKNOWN_PROJECT.to_owned()),
                    },
                    session_id: event.session_id,
                    tokens: event.tokens,
                    is_error: event.is_error,
                    cost: computed_cost.unwrap_or(0.0),
                    price_source: Some(source),
                    savings,
                };
                match old {
                    Some((old, ..)) if old != contribution => {
                        rollups.remove(&old)?;
                        rollups.add(&contribution)?;
                    }
                    None => {
                        inserted += 1;
                        rollups.add(&contribution)?;
                    }
                    _ => {}
                }
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    break;
                }
            }
            samples.write(&tx)?;
            for ((harness, sid), effort) in session_efforts {
                crate::task_groups::upsert_session_lineage_conn(
                    &tx,
                    harness,
                    &sid,
                    &tokencup_model::SessionLineage {
                        effort: Some(effort),
                        ..Default::default()
                    },
                )?;
            }
        }
        let history_changed = has_history
            && crate::history::reconcile(
                &tx,
                &mut self.resolver,
                self.pricer.as_deref(),
                affected,
            )?
            .changed();
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        if history_changed || replaced_import {
            self.collected_history_revision = self.collected_history_revision.wrapping_add(1);
        }
        Ok(inserted)
    }

    pub(crate) fn apply_sync_batch(
        &mut self,
        ops: Vec<PendingSyncOp>,
        offset: FixedOffset,
        mut seen_projects: Option<&mut BTreeSet<String>>,
    ) -> StoreResult<usize> {
        if ops.is_empty() {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let project_ids = {
            let cwds = ops.iter().flat_map(|op| match op {
                PendingSyncOp::UpsertSession(s) => {
                    let mut v = Vec::with_capacity(1);
                    if let Some(c) = s.cwd.as_deref() {
                        v.push(c);
                    }
                    v
                }
                PendingSyncOp::Events(ev) => ev.iter().filter_map(|e| e.cwd.as_deref()).collect(),
                _ => Vec::new(),
            });
            projects::ensure_cwds(&tx, &mut self.resolver, cwds)?
        };
        let mut inserted = 0usize;
        let mut replaced_import = false;
        let mut affected = crate::history::Affected::default();
        let has_history = crate::history::has_candidates(&tx)?;
        {
            let mut previous = tx.prepare_cached(&format!(
                "SELECT {PREVIOUS_COLUMNS}, imported FROM events WHERE id = ?"
            ))?;
            let mut upsert = tx.prepare_cached(include_str!("upsert_event.sql"))?;
            let mut rollups = RollupWriter::new(&tx)?;
            let mut samples = crate::capture::SessionModels::default();
            let mut session_efforts: BTreeMap<(Harness, String), String> = BTreeMap::new();
            let mut saw_events = false;

            for op in ops {
                match op {
                    PendingSyncOp::UpsertSession(session) => {
                        crate::sessions::write_session_conn(&tx, &project_ids, session)?;
                    }
                    PendingSyncOp::Lineage {
                        harness,
                        session_id,
                        lineage,
                    } => {
                        crate::task_groups::upsert_session_lineage_conn(
                            &tx,
                            harness,
                            &session_id,
                            &lineage,
                        )?;
                    }
                    PendingSyncOp::Turns {
                        harness,
                        session_id,
                        totals_ms,
                    } => {
                        crate::write_turns_conn(&tx, harness, &session_id, totals_ms)?;
                    }
                    PendingSyncOp::Events(batch) => {
                        for event in batch {
                            saw_events = true;
                            let prev = previous
                                .query_row([&event.id], |row| {
                                    Ok((read_previous(row)?, row.get::<_, bool>(18)?))
                                })
                                .optional()?;
                            let old = prev.map(|(event, imported)| {
                                replaced_import |= imported;
                                event
                            });
                            if has_history {
                                affected
                                    .collector_event(&event, old.as_ref().map(|(_, ts, ..)| *ts));
                            }
                            let (local_date, hour, weekday) = match &old {
                                Some((c, ts, hour, weekday)) if *ts == event.ts_ms => {
                                    (c.bucket.local_date.clone(), *hour, *weekday)
                                }
                                _ => {
                                    let time = local_time(event.ts_ms, offset)?;
                                    (
                                        time.date().to_string(),
                                        time.hour(),
                                        time.weekday().num_days_from_monday(),
                                    )
                                }
                            };
                            let (computed_cost, savings, source, from) = price(
                                self.pricer.as_deref(),
                                event.harness,
                                &event.model,
                                &event.tokens,
                                event.cost_usd,
                            )?;
                            let t = &event.tokens;
                            let tool_names = serde_json::to_string(&event.tool_names)?;
                            let project_id = event
                                .cwd
                                .as_deref()
                                .and_then(|cwd| project_ids.get(cwd))
                                .and_then(Option::as_deref);
                            upsert.execute(params![
                                event.id,
                                event.harness.as_str(),
                                event.session_id,
                                event.cwd,
                                event.git_branch,
                                event.model,
                                event.ts_ms,
                                t.input,
                                t.output,
                                t.cache_read,
                                t.cache_write,
                                t.cache_write_1h,
                                t.reasoning,
                                computed_cost,
                                event.latency_ms,
                                event.ttft_ms,
                                event.timing_estimated,
                                event.tool_calls,
                                tool_names,
                                event.is_error,
                                event.is_subagent,
                                local_date,
                                hour,
                                weekday,
                                savings,
                                computed_cost.is_some(),
                                project_id,
                                false,
                                event.capture.observed.then_some(true),
                                event
                                    .capture
                                    .error_kind
                                    .filter(|_| event.is_error)
                                    .map(crate::capture::error_code),
                                event.capture.effort.as_ref(),
                                crate::prices::source_code(source),
                                from,
                            ])?;
                            samples.observe(&event);
                            if let Some(eff) = event
                                .capture
                                .effort
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                let key = (event.harness, event.session_id.clone());
                                let merged = tokencup_collector::codex::merge_effort_csv(
                                    session_efforts.get(&key).map(String::as_str),
                                    Some(eff),
                                );
                                if let Some(m) = merged {
                                    session_efforts.insert(key, m);
                                }
                            }
                            if let (Some(seen), Some(id)) = (seen_projects.as_mut(), project_id) {
                                if !seen.contains(id) {
                                    seen.insert(id.to_owned());
                                }
                            }
                            let contribution = Contribution {
                                bucket: Bucket {
                                    local_date,
                                    harness: event.harness,
                                    model: event.model,
                                    cwd: event.cwd.unwrap_or_else(|| UNKNOWN_PROJECT.to_owned()),
                                },
                                session_id: event.session_id,
                                tokens: event.tokens,
                                is_error: event.is_error,
                                cost: computed_cost.unwrap_or(0.0),
                                price_source: Some(source),
                                savings,
                            };
                            match old {
                                Some((old, ..)) if old != contribution => {
                                    rollups.remove(&old)?;
                                    rollups.add(&contribution)?;
                                }
                                None => {
                                    inserted += 1;
                                    rollups.add(&contribution)?;
                                }
                                _ => {}
                            }
                        }
                    }
                    PendingSyncOp::EventAgents {
                        harness,
                        session_id,
                        entries,
                    } => {
                        crate::task_groups::write_event_agents_conn(
                            &tx,
                            harness,
                            &session_id,
                            &entries,
                        )?;
                    }
                    PendingSyncOp::SpawnClaims {
                        harness,
                        parent_session_id,
                        claims,
                    } => {
                        crate::task_groups::write_spawn_claims_conn(
                            &tx,
                            harness,
                            &parent_session_id,
                            &claims,
                        )?;
                    }
                    PendingSyncOp::Capture {
                        cursor,
                        harness,
                        session_id,
                        source_id,
                        batch,
                    } => {
                        crate::capture::write_capture_conn(
                            &tx,
                            harness,
                            &session_id,
                            &source_id,
                            batch,
                            false,
                        )?;
                        if let Some(cursor) = cursor {
                            crate::write_cursor(&tx, cursor)?;
                        }
                    }
                    PendingSyncOp::SetCursor(cursor) => {
                        crate::write_cursor(&tx, cursor)?;
                    }
                }
            }
            if saw_events {
                samples.write(&tx)?;
                for ((harness, sid), effort) in session_efforts {
                    crate::task_groups::upsert_session_lineage_conn(
                        &tx,
                        harness,
                        &sid,
                        &tokencup_model::SessionLineage {
                            effort: Some(effort),
                            ..Default::default()
                        },
                    )?;
                }
            }
        }
        let history_changed = has_history
            && crate::history::reconcile(
                &tx,
                &mut self.resolver,
                self.pricer.as_deref(),
                affected,
            )?
            .changed();
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        if history_changed || replaced_import {
            self.collected_history_revision = self.collected_history_revision.wrapping_add(1);
        }
        Ok(inserted)
    }
}

pub(crate) enum PendingSyncOp {
    UpsertSession(tokencup_model::SessionMeta),
    Lineage {
        harness: Harness,
        session_id: String,
        lineage: tokencup_model::SessionLineage,
    },
    Turns {
        harness: Harness,
        session_id: String,
        totals_ms: Option<(u64, u64)>,
    },
    Events(Vec<UsageEvent>),
    EventAgents {
        harness: Harness,
        session_id: String,
        entries: Vec<tokencup_model::EventAgentAttribution>,
    },
    SpawnClaims {
        harness: Harness,
        parent_session_id: String,
        claims: Vec<tokencup_model::SpawnClaim>,
    },
    Capture {
        cursor: Option<tokencup_model::FileCursor>,
        harness: Harness,
        session_id: String,
        source_id: String,
        batch: tokencup_model::CaptureBatch,
    },
    SetCursor(tokencup_model::FileCursor),
}

impl Store {
    /// Remove the collector rows of one session that a usage replay read again but did
    /// not produce again, such as a response counted twice by an older parser. The
    /// replay marks each row it produced in `kv` as `marks` + event id. Rows from
    /// `before_ms` on may come from live reads during the replay and are kept.
    /// Rollups, the request index and history claims follow. Returns rows removed.
    pub(crate) fn prune_unproduced_events(
        &mut self,
        harness: Harness,
        session_id: &str,
        marks: &str,
        before_ms: i64,
    ) -> StoreResult<usize> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows = tx
            .prepare_cached(&format!(
                "SELECT {PREVIOUS_COLUMNS}, rowid FROM events e INDEXED BY events_session
                 WHERE harness = ?1 AND session_id = ?2 AND ts_ms < ?3 AND imported = 0
                   AND NOT EXISTS (SELECT 1 FROM kv WHERE key = ?4 || e.id)"
            ))?
            .query_map(
                params![harness.as_str(), session_id, before_ms, marks],
                |row| Ok((read_previous(row)?, row.get::<_, i64>(18)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.is_empty() {
            return Ok(0);
        }
        let has_history = crate::history::has_candidates(&tx)?;
        let mut affected = crate::history::Affected::default();
        {
            let mut rollups = RollupWriter::new(&tx)?;
            let mut delete = tx.prepare_cached("DELETE FROM events WHERE rowid = ?")?;
            for ((contribution, ts, ..), rowid) in &rows {
                affected.collector_removed(harness.as_str(), session_id, *ts);
                rollups.remove(contribution)?;
                delete.execute([rowid])?;
            }
        }
        let history_changed = has_history
            && crate::history::reconcile(
                &tx,
                &mut self.resolver,
                self.pricer.as_deref(),
                affected,
            )?
            .changed();
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        if history_changed {
            self.collected_history_revision = self.collected_history_revision.wrapping_add(1);
        }
        Ok(rows.len())
    }

    /// Drop detail older than the given number of 24-hour days. Returns rows removed.
    pub fn prune_events_older_than(&mut self, days: u32) -> StoreResult<usize> {
        let cutoff = Utc::now().timestamp_millis() - i64::from(days) * 86_400_000;
        self.prune_events_before(cutoff)
    }

    /// Drop collector detail before an explicit epoch-millisecond cutoff.
    pub fn prune_events_before(&mut self, cutoff: i64) -> StoreResult<usize> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for sql in include_str!("history/prune_usage.sql")
            .split(';')
            .map(str::trim)
            .filter(|sql| !sql.is_empty())
        {
            tx.execute(sql, [cutoff])?;
        }
        crate::capture::archive_errors(&tx, cutoff)?;
        // Preserve legacy unpriced counts even if startup retention reaches
        // these rows before the paced provenance upgrade.
        if tx
            .prepare_cached("SELECT 1 FROM price_upgrade")?
            .exists([])?
        {
            tx.execute(
            "UPDATE daily_rollups AS d SET unpriced_requests = d.unpriced_requests + old.requests
             FROM (SELECT local_date, harness, COALESCE(cwd, '__unknown__') AS cwd, model, COUNT(*) AS requests
                   FROM events WHERE ts_ms < ? AND imported = 0 AND price_source IS NULL AND priced = 0
                   GROUP BY 1, 2, 3, 4) AS old
             WHERE (d.local_date, d.harness, d.cwd, d.model) = (old.local_date, old.harness, old.cwd, old.model)",
            [cutoff],
        )?;
        }
        // Keep attributed history reversible for every source. Disabling a
        // source or finding a higher claim must debit its permanent rollups.
        let removed = tx.execute(
            "DELETE FROM events WHERE ts_ms < ? AND imported = 0",
            [cutoff],
        )?;
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        Ok(removed)
    }
}

fn read_model_usage(row: &Row<'_>) -> rusqlite::Result<ModelRangeUsage> {
    Ok(ModelRangeUsage {
        harness: read_harness(row, 0)?,
        model: row.get(1)?,
        tokens: read_tokens(row, 2)?,
        cost_usd: row.get(8)?,
        requests: row.get(9)?,
        sessions: row.get(10)?,
    })
}

pub(crate) fn current_offset() -> FixedOffset {
    *Local::now().offset()
}

pub(crate) fn local_time(ts_ms: i64, offset: FixedOffset) -> StoreResult<NaiveDateTime> {
    DateTime::from_timestamp_millis(ts_ms)
        .and_then(|ts| ts.naive_utc().checked_add_offset(offset))
        .filter(|time| (0..=9999).contains(&time.year()))
        .ok_or(StoreError::Timestamp(ts_ms))
}

pub(crate) fn price(
    pricer: Option<&dyn Pricer>,
    harness: Harness,
    model: &str,
    tokens: &TokenCounts,
    supplied_cost: Option<f64>,
) -> StoreResult<(Option<f64>, f64, PriceSource, Option<String>)> {
    let resolved = pricer.and_then(|p| p.price_source(harness, model));
    // An explicit cost stays authoritative for non-manual prices.
    let manual = resolved
        .as_ref()
        .is_some_and(|(source, _)| *source == PriceSource::Manual);
    let cost = if manual { None } else { supplied_cost }
        .or_else(|| pricer.and_then(|p| p.cost_usd(harness, model, tokens)))
        .map(|cost| finite(cost, "cost_usd"))
        .transpose()?;
    let savings = pricer
        .and_then(|p| p.cache_savings_usd(harness, model, tokens))
        .unwrap_or(0.0);
    let (source, from) = if supplied_cost.is_some() && !manual {
        (PriceSource::Listed, None)
    } else {
        resolved.unwrap_or((
            if cost.is_some() {
                PriceSource::Listed
            } else {
                PriceSource::None
            },
            None,
        ))
    };
    Ok((cost, finite(savings, "cache_savings_usd")?, source, from))
}

fn read_bucket(row: &Row<'_>, first: usize) -> rusqlite::Result<Bucket> {
    Ok(Bucket {
        local_date: row.get(first)?,
        harness: read_harness(row, first + 1)?,
        cwd: row.get(first + 2)?,
        model: row.get(first + 3)?,
    })
}

pub(crate) fn read_previous(row: &Row<'_>) -> rusqlite::Result<(Contribution, i64, u32, u32)> {
    Ok((
        Contribution {
            bucket: read_bucket(row, 0)?,
            session_id: row.get(4)?,
            tokens: read_tokens(row, 5)?,
            is_error: row.get(11)?,
            cost: row.get(12)?,
            savings: row.get(13)?,
            price_source: row
                .get::<_, Option<u8>>(17)?
                .map(crate::prices::decode_source),
        },
        row.get(14)?,
        row.get(15)?,
        row.get(16)?,
    ))
}

fn read_event(row: &Row<'_>) -> rusqlite::Result<EventRow> {
    Ok(EventRow {
        imported: row.get(27)?,
        event: UsageEvent {
            id: row.get(0)?,
            harness: read_harness(row, 1)?,
            session_id: row.get(2)?,
            cwd: row.get(3)?,
            project_id: row.get(26)?,
            git_branch: row.get(4)?,
            model: row.get(5)?,
            ts_ms: row.get(6)?,
            tokens: read_tokens(row, 7)?,
            cost_usd: row.get(13)?,
            latency_ms: row.get(14)?,
            ttft_ms: row.get(15)?,
            timing_estimated: row.get(16)?,
            tool_calls: row.get(17)?,
            tool_names: decode_json(row, 18)?,
            is_error: row.get(19)?,
            capture: tokencup_model::RequestCapture {
                observed: row.get::<_, Option<bool>>(28)?.unwrap_or(false),
                error_kind: row
                    .get::<_, Option<u8>>(29)?
                    .and_then(crate::capture::error_kind),
                effort: row.get(30)?,
            },
            is_subagent: row.get(20)?,
        },
        local_date: row.get(21)?,
        local_hour: row.get(22)?,
        weekday: row.get(23)?,
        cache_savings_usd: row.get(24)?,
        priced: row.get(25)?,
        price_source: crate::prices::decode_source(row.get(31)?),
    })
}
