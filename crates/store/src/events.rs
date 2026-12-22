use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Instant;

use chrono::{DateTime, Datelike, FixedOffset, Local, NaiveDateTime, Offset, Timelike, Utc};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, OptionalExtension, Row, TransactionBehavior};
use tokencup_model::{
    Harness, PriceSource, Pricer, RhythmCell, SubscriptionUsage, TimeRange, TokenCounts, UsageEvent,
};

use crate::projects;
use crate::rollups::{read_tokens, Bucket, Contribution, RollupAddition, RollupWriter};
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
        let cur_dv: i64 = tx
            .prepare_cached("PRAGMA data_version")?
            .query_row([], |r| r.get(0))?;
        let masks = if cur_dv != self.peer_mask_dv {
            PeerMasks::default()
        } else {
            PeerMasks {
                known_remote_mask: self.known_remote_mask,
                remote_harness_mask: self.remote_harness_mask,
                known_native_mask: self.known_native_mask,
                native_harness_mask: self.native_harness_mask,
            }
        };
        let pricer = self.pricer.as_deref();
        let outcome = {
            let mut engine =
                EventIngestEngine::new(&tx, pricer, offset, &project_ids, capture, masks)?;
            for event in events.take(limit) {
                engine.ingest_event(event, seen_projects.as_deref_mut())?;
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    break;
                }
            }
            engine.finish(events.as_slice())?
        };
        let history_changed = outcome.has_history
            && crate::history::reconcile(
                &tx,
                &mut self.resolver,
                self.pricer.as_deref(),
                outcome.affected,
            )?
            .changed();
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        self.commit_peer_masks(cur_dv, outcome.masks);
        if history_changed || outcome.replaced_import {
            self.collected_history_revision = self.collected_history_revision.wrapping_add(1);
        }
        Ok(outcome.inserted)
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
        let has_event_ops = ops
            .iter()
            .any(|op| matches!(op, PendingSyncOp::Events(b) if !b.is_empty()));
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
        if !has_event_ops {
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
                    PendingSyncOp::Events(_) => {}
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
            crate::heavy_reads::refresh(&tx)?;
            tx.commit()?;
            return Ok(0);
        }

        let cur_dv: i64 = tx
            .prepare_cached("PRAGMA data_version")?
            .query_row([], |r| r.get(0))?;
        let masks = if cur_dv != self.peer_mask_dv {
            PeerMasks::default()
        } else {
            PeerMasks {
                known_remote_mask: self.known_remote_mask,
                remote_harness_mask: self.remote_harness_mask,
                known_native_mask: self.known_native_mask,
                native_harness_mask: self.native_harness_mask,
            }
        };
        let pricer = self.pricer.as_deref();
        let outcome = {
            let mut engine =
                EventIngestEngine::new(&tx, pricer, offset, &project_ids, true, masks)?;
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
                            engine.ingest_event(event, seen_projects.as_deref_mut())?;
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
            engine.finish(&[])?
        };
        let history_changed = outcome.has_history
            && crate::history::reconcile(
                &tx,
                &mut self.resolver,
                self.pricer.as_deref(),
                outcome.affected,
            )?
            .changed();
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        self.commit_peer_masks(cur_dv, outcome.masks);
        if history_changed || outcome.replaced_import {
            self.collected_history_revision = self.collected_history_revision.wrapping_add(1);
        }
        Ok(outcome.inserted)
    }

    fn commit_peer_masks(&mut self, cur_dv: i64, masks: PeerMasks) {
        self.peer_mask_dv = cur_dv;
        self.known_remote_mask = masks.known_remote_mask;
        self.remote_harness_mask = masks.remote_harness_mask;
        self.known_native_mask = masks.known_native_mask;
        self.native_harness_mask = masks.native_harness_mask;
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

/// Co-execution timestamp window (2.5s) permitted ONLY when at least one source uses positional
/// step/rollout sequence numbers rather than explicit request/turn UUIDs. Covers RFC3339 1s
/// truncation plus local pipe flush jitter without conflating distinct turns seconds/hours apart.
const POSITIONAL_COEXEC_WINDOW_MS: i64 = 2_500;
type TokenKey = [u64; 6];

#[derive(Clone, Copy, Default)]
struct PeerMasks {
    known_remote_mask: u32,
    remote_harness_mask: u32,
    known_native_mask: u32,
    native_harness_mask: u32,
}

struct IngestOutcome {
    inserted: usize,
    replaced_import: bool,
    has_history: bool,
    affected: crate::history::Affected,
    masks: PeerMasks,
}

struct EventIngestEngine<'a> {
    tx: &'a rusqlite::Connection,
    pricer: Option<&'a dyn Pricer>,
    offset: FixedOffset,
    project_ids: &'a HashMap<String, Option<String>>,
    capture: bool,
    previous: rusqlite::CachedStatement<'a>,
    upsert: rusqlite::CachedStatement<'a>,
    rollups: RollupWriter<'a>,
    pending_adds: HashMap<(Bucket, String), RollupAddition>,
    pending_order: Vec<(Bucket, String)>,
    samples: crate::capture::SessionModels,
    session_efforts: BTreeMap<(Harness, String), String>,
    inserted: usize,
    replaced_import: bool,
    has_history: bool,
    affected: crate::history::Affected,
    masks: PeerMasks,
    remote_sids_by_harness: [Option<HashSet<String>>; 32],
    pre_matchers: HashMap<(Harness, String), Option<DualSessionMatcher>>,
    dual_candidates: BTreeSet<(Harness, String, String)>,
    newly_inserted_remote_ids: HashSet<String>,
    auto_seq_cache: HashMap<(Harness, String), (bool, HashSet<String>)>,
    cleanup_targets: BTreeMap<(Harness, String), Option<(String, i64)>>,
    saw_events: bool,
}

impl<'a> EventIngestEngine<'a> {
    #[inline(never)]
    fn new(
        tx: &'a rusqlite::Connection,
        pricer: Option<&'a dyn Pricer>,
        offset: FixedOffset,
        project_ids: &'a HashMap<String, Option<String>>,
        capture: bool,
        masks: PeerMasks,
    ) -> StoreResult<Self> {
        let has_history = crate::history::has_candidates(tx)?;
        let previous = tx.prepare_cached(&format!(
            "SELECT {PREVIOUS_COLUMNS}, imported FROM events WHERE id = ?"
        ))?;
        let upsert = tx.prepare_cached(include_str!("upsert_event.sql"))?;
        let rollups = RollupWriter::new(tx)?;
        Ok(Self {
            tx,
            pricer,
            offset,
            project_ids,
            capture,
            previous,
            upsert,
            rollups,
            pending_adds: HashMap::new(),
            pending_order: Vec::new(),
            samples: crate::capture::SessionModels::default(),
            session_efforts: BTreeMap::new(),
            inserted: 0,
            replaced_import: false,
            has_history,
            affected: crate::history::Affected::default(),
            masks,
            remote_sids_by_harness: std::array::from_fn(|_| None),
            pre_matchers: HashMap::new(),
            dual_candidates: BTreeSet::new(),
            newly_inserted_remote_ids: HashSet::new(),
            auto_seq_cache: HashMap::new(),
            cleanup_targets: BTreeMap::new(),
            saw_events: false,
        })
    }

    fn flush_pending_adds(&mut self) -> StoreResult<()> {
        for key in self.pending_order.drain(..) {
            if let Some(total) = self.pending_adds.remove(&key) {
                self.rollups.add_group(&key.0, &key.1, &total)?;
            }
        }
        Ok(())
    }

    fn queue_cleanup(
        &mut self,
        harness: Harness,
        remote_sid: String,
        native: Option<(String, i64)>,
    ) {
        let entry = self
            .cleanup_targets
            .entry((harness, remote_sid))
            .or_insert(None);
        if entry.is_none() && native.is_some() {
            *entry = native;
        }
    }

    fn evict_pre_matcher(&mut self, harness: Harness, enc_sid: &str) -> StoreResult<()> {
        if let Some(Some(old_matcher)) = self.pre_matchers.remove(&(harness, enc_sid.to_owned())) {
            old_matcher.persist_claims(self.tx)?;
            if old_matcher.needs_cleanup {
                self.queue_cleanup(
                    harness,
                    format!("remote:{enc_sid}"),
                    Some((old_matcher.native_sid, old_matcher.first_ts_ms)),
                );
            }
        }
        Ok(())
    }

    fn resolve_auto_seq(
        &mut self,
        harness: Harness,
        remote_sid: &str,
        event_id: &str,
    ) -> StoreResult<bool> {
        let staged = tokencup_collector::remote::consume_auto_seq_event(event_id);
        let key = (harness, remote_sid.to_owned());
        if !self.auto_seq_cache.contains_key(&key) {
            let loaded = load_remote_auto_seq(self.tx, harness, remote_sid)?;
            self.auto_seq_cache.insert(key.clone(), (false, loaded));
        }
        let slot = self.auto_seq_cache.get_mut(&key).unwrap();
        Ok(staged || slot.1.contains(event_id))
    }

    fn is_persisted_auto_seq(
        &mut self,
        harness: Harness,
        remote_sid: &str,
        event_id: &str,
    ) -> StoreResult<bool> {
        let key = (harness, remote_sid.to_owned());
        if !self.auto_seq_cache.contains_key(&key) {
            let loaded = load_remote_auto_seq(self.tx, harness, remote_sid)?;
            self.auto_seq_cache.insert(key.clone(), (false, loaded));
        }
        let slot = self.auto_seq_cache.get(&key).unwrap();
        Ok(slot.1.contains(event_id))
    }

    fn record_auto_seq_for_persist(
        &mut self,
        harness: Harness,
        remote_sid: &str,
        event_id: &str,
    ) -> StoreResult<()> {
        let key = (harness, remote_sid.to_owned());
        if !self.auto_seq_cache.contains_key(&key) {
            let loaded = load_remote_auto_seq(self.tx, harness, remote_sid)?;
            self.auto_seq_cache.insert(key.clone(), (false, loaded));
        }
        let slot = self.auto_seq_cache.get_mut(&key).unwrap();
        if slot.1.insert(event_id.to_owned()) {
            slot.0 = true;
        }
        Ok(())
    }

    fn remove_auto_seq_id(
        &mut self,
        harness: Harness,
        remote_sid: &str,
        event_id: &str,
    ) -> StoreResult<()> {
        let key = (harness, remote_sid.to_owned());
        if !self.auto_seq_cache.contains_key(&key) {
            let loaded = load_remote_auto_seq(self.tx, harness, remote_sid)?;
            self.auto_seq_cache.insert(key.clone(), (false, loaded));
        }
        let slot = self.auto_seq_cache.get_mut(&key).unwrap();
        if slot.1.remove(event_id) {
            slot.0 = true;
        }
        Ok(())
    }

    #[inline(never)]
    fn ingest_event(
        &mut self,
        event: UsageEvent,
        mut seen_projects: Option<&mut BTreeSet<String>>,
    ) -> StoreResult<()> {
        if event.tokens == TokenCounts::default() && event.id.starts_with("remote/") {
            let _ = tokencup_collector::remote::consume_auto_seq_event(&event.id);
            self.flush_pending_adds()?;
            if let Some(((old_contrib, old_ts, ..), false)) = self
                .previous
                .query_row([&event.id], |row| {
                    Ok((read_previous(row)?, row.get::<_, bool>(18)?))
                })
                .optional()?
            {
                self.rollups.remove(&old_contrib)?;
                self.tx
                    .prepare_cached("DELETE FROM events WHERE id = ?")?
                    .execute([&event.id])?;
                if self.newly_inserted_remote_ids.remove(&event.id) {
                    self.inserted = self.inserted.saturating_sub(1);
                }
                self.remove_auto_seq_id(event.harness, &event.session_id, &event.id)?;
                if self.has_history {
                    self.affected.collector_removed(
                        event.harness.as_str(),
                        &event.session_id,
                        old_ts,
                    );
                }
            }
            self.queue_cleanup(event.harness, event.session_id, None);
            return Ok(());
        }

        self.saw_events = true;
        let h_slot = (event.harness as usize) & 31;
        let h_bit = 1u32 << h_slot;
        let mut event_id_for_track: Option<String> = None;
        let mut remote_is_auto_seq = false;

        if let Some(enc_sid) = event.session_id.strip_prefix("remote:") {
            remote_is_auto_seq =
                self.resolve_auto_seq(event.harness, &event.session_id, &event.id)?;
            // Migration Direction 1: old pre-v2 7-field unencoded explicit receipt in DB
            // (e.g., `room:1`, not in `remote_auto_seq`) replayed as encoded v2 explicit ID
            // (`_e_room_3a1`) with identical tokens and model -> rename in place for idempotency.
            if !remote_is_auto_seq {
                if let Some(legacy_id) = legacy_unencoded_colon_event_id(&event.id) {
                    if !self.is_persisted_auto_seq(event.harness, &event.session_id, &legacy_id)? {
                        let new_exists = self
                            .previous
                            .query_row([&event.id], |row| row.get::<_, bool>(18))
                            .optional()?
                            .is_some();
                        if !new_exists {
                            if let Some(((old_contrib, ..), false)) = self
                                .previous
                                .query_row([&legacy_id], |row| {
                                    Ok((read_previous(row)?, row.get::<_, bool>(18)?))
                                })
                                .optional()?
                            {
                                if old_contrib.tokens == event.tokens
                                    && old_contrib.bucket.model == event.model
                                {
                                    self.tx
                                        .prepare_cached("UPDATE events SET id = ?1 WHERE id = ?2")?
                                        .execute(params![&event.id, &legacy_id])?;
                                    self.tx
                                        .prepare_cached(
                                            "UPDATE read_request_index SET event_id = ?1 WHERE event_id = ?2",
                                        )?
                                        .execute(params![&event.id, &legacy_id])?;
                                    if self.newly_inserted_remote_ids.remove(&legacy_id) {
                                        self.newly_inserted_remote_ids.insert(event.id.clone());
                                    }
                                }
                            }
                        }
                    }
                }
            } else if !self.is_persisted_auto_seq(event.harness, &event.session_id, &event.id)? {
                // Migration Direction 2: old pre-v2 7-field unencoded explicit receipt at `room:1`
                // (not in `remote_auto_seq`) collided with a new `auto_seq = true` receipt at
                // `room:1` with different tokens/model -> relocate the legacy explicit row to its
                // canonical `_e_` ID before inserting the new auto row.
                let mut parts = event.id.splitn(4, '/');
                if let (Some("remote"), Some(h), Some(s), Some(req)) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                {
                    let canon_req = tokencup_collector::remote::canonicalize_explicit_request(req);
                    if canon_req != req {
                        let canon_id = format!("remote/{h}/{s}/{canon_req}");
                        let canon_exists = self
                            .previous
                            .query_row([&canon_id], |row| row.get::<_, bool>(18))
                            .optional()?
                            .is_some();
                        if !canon_exists {
                            if let Some(((old_contrib, ..), false)) = self
                                .previous
                                .query_row([&event.id], |row| {
                                    Ok((read_previous(row)?, row.get::<_, bool>(18)?))
                                })
                                .optional()?
                            {
                                if old_contrib.tokens != event.tokens
                                    || old_contrib.bucket.model != event.model
                                {
                                    self.tx
                                        .prepare_cached("UPDATE events SET id = ?1 WHERE id = ?2")?
                                        .execute(params![&canon_id, &event.id])?;
                                    self.tx
                                        .prepare_cached(
                                            "UPDATE read_request_index SET event_id = ?1 WHERE event_id = ?2",
                                        )?
                                        .execute(params![&canon_id, &event.id])?;
                                    if self.newly_inserted_remote_ids.remove(&event.id) {
                                        self.newly_inserted_remote_ids.insert(canon_id);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if (self.masks.known_native_mask & h_bit) == 0 {
                let has_nat: bool = self
                    .tx
                    .prepare_cached(
                        "SELECT EXISTS(
                            SELECT 1 FROM events INDEXED BY events_session
                            WHERE harness = ?1 AND session_id < 'remote:'
                        ) OR EXISTS(
                            SELECT 1 FROM events INDEXED BY events_session
                            WHERE harness = ?1 AND session_id >= 'remote;'
                        )",
                    )?
                    .query_row([event.harness.as_str()], |r| r.get(0))?;
                self.masks.known_native_mask |= h_bit;
                if has_nat {
                    self.masks.native_harness_mask |= h_bit;
                } else {
                    self.masks.native_harness_mask &= !h_bit;
                }
            }
            if (self.masks.native_harness_mask & h_bit) != 0 {
                let m_key = (event.harness, enc_sid.to_owned());
                if !self.pre_matchers.contains_key(&m_key) {
                    let loaded = DualSessionMatcher::load_for_encoded_remote(
                        self.tx,
                        event.harness,
                        enc_sid,
                    )?;
                    self.pre_matchers.insert(m_key.clone(), loaded);
                }
                let suppressed = if let Some(Some(matcher)) = self.pre_matchers.get_mut(&m_key) {
                    let rem_base = normalized_base_model(&event.model);
                    let rem_req =
                        classify_remote_request_id(&event.id, &rem_base, remote_is_auto_seq);
                    if matcher.try_claim(
                        &event.id,
                        &rem_base,
                        event.ts_ms,
                        event.tokens,
                        rem_req.as_ref(),
                    ) {
                        matcher.needs_cleanup = true;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if suppressed {
                    if let Some(((old_contrib, old_ts, ..), false)) = self
                        .previous
                        .query_row([&event.id], |row| {
                            Ok((read_previous(row)?, row.get::<_, bool>(18)?))
                        })
                        .optional()?
                    {
                        self.flush_pending_adds()?;
                        self.rollups.remove(&old_contrib)?;
                        self.tx
                            .prepare_cached("DELETE FROM events WHERE id = ?")?
                            .execute([&event.id])?;
                        if self.newly_inserted_remote_ids.remove(&event.id) {
                            self.inserted = self.inserted.saturating_sub(1);
                        }
                        self.remove_auto_seq_id(event.harness, &event.session_id, &event.id)?;
                        if self.has_history {
                            self.affected.collector_removed(
                                event.harness.as_str(),
                                &event.session_id,
                                old_ts,
                            );
                        }
                    }
                    return Ok(());
                }
                event_id_for_track = Some(event.id.clone());
            }
            self.masks.known_remote_mask |= h_bit;
            self.masks.remote_harness_mask |= h_bit;
            if let Some(ref mut set) = self.remote_sids_by_harness[h_slot] {
                set.insert(enc_sid.to_owned());
            }
        } else {
            if !self.pre_matchers.is_empty() {
                if let Some(enc_for_pre) = tokencup_collector::remote::encode_id(&event.session_id)
                {
                    self.evict_pre_matcher(event.harness, &enc_for_pre)?;
                }
                self.evict_pre_matcher(event.harness, &event.session_id)?;
            }
            self.masks.known_native_mask |= h_bit;
            self.masks.native_harness_mask |= h_bit;
            if (self.masks.known_remote_mask & h_bit) == 0 {
                let exists_rem: bool = self
                    .tx
                    .prepare_cached(
                        "SELECT EXISTS(
                            SELECT 1 FROM events INDEXED BY events_session
                            WHERE harness = ?1
                              AND session_id >= 'remote:'
                              AND session_id < 'remote;'
                        )",
                    )?
                    .query_row([event.harness.as_str()], |r| r.get(0))?;
                self.masks.known_remote_mask |= h_bit;
                if exists_rem {
                    self.masks.remote_harness_mask |= h_bit;
                } else {
                    self.masks.remote_harness_mask &= !h_bit;
                }
            }
            let has_rem = if (self.masks.remote_harness_mask & h_bit) == 0 {
                false
            } else {
                let rem_set = match self.remote_sids_by_harness[h_slot] {
                    Some(ref s) => s,
                    None => {
                        let mut stmt = self.tx.prepare_cached(
                            "SELECT session_id FROM events INDEXED BY events_session
                             WHERE harness = ?1
                               AND session_id >= 'remote:'
                               AND session_id < 'remote;'
                             GROUP BY session_id",
                        )?;
                        let mut rows = stmt.query([event.harness.as_str()])?;
                        let mut s = HashSet::new();
                        while let Some(row) = rows.next()? {
                            let full: String = row.get(0)?;
                            if let Some(suf) = full.strip_prefix("remote:") {
                                s.insert(suf.to_owned());
                            }
                        }
                        if s.is_empty() {
                            self.masks.remote_harness_mask &= !h_bit;
                        } else {
                            self.masks.remote_harness_mask |= h_bit;
                        }
                        self.remote_sids_by_harness[h_slot] = Some(s);
                        self.remote_sids_by_harness[h_slot].as_ref().unwrap()
                    }
                };
                !rem_set.is_empty()
            };
            if has_rem {
                let rem_set = self.remote_sids_by_harness[h_slot].as_ref().unwrap();
                if rem_set.contains(event.session_id.as_str()) {
                    self.dual_candidates.insert((
                        event.harness,
                        event.session_id.clone(),
                        format!("remote:{}", event.session_id),
                    ));
                }
                if let Some(enc) = tokencup_collector::remote::encode_id(&event.session_id) {
                    if enc != event.session_id && rem_set.contains(enc.as_str()) {
                        self.dual_candidates.insert((
                            event.harness,
                            event.session_id.clone(),
                            format!("remote:{enc}"),
                        ));
                    }
                }
            }
        }

        let previous = self
            .previous
            .query_row([&event.id], |row| {
                Ok((read_previous(row)?, row.get::<_, bool>(18)?))
            })
            .optional()?;
        let old = previous.map(|(ev_old, imported)| {
            self.replaced_import |= imported;
            ev_old
        });
        if self.has_history {
            self.affected
                .collector_event(&event, old.as_ref().map(|(_, ts, ..)| *ts));
        }
        let (local_date, hour, weekday) = match &old {
            Some((c, ts, hour, weekday)) if *ts == event.ts_ms => {
                (c.bucket.local_date.clone(), *hour, *weekday)
            }
            _ => {
                let time = local_time(event.ts_ms, self.offset)?;
                (
                    time.date().to_string(),
                    time.hour(),
                    time.weekday().num_days_from_monday(),
                )
            }
        };
        let (computed_cost, savings, source, from) = price(
            self.pricer,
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
            .and_then(|cwd| self.project_ids.get(cwd))
            .and_then(Option::as_deref);
        self.upsert.execute(params![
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
            (self.capture && event.capture.observed).then_some(true),
            event
                .capture
                .error_kind
                .filter(|_| self.capture && event.is_error)
                .map(crate::capture::error_code),
            event.capture.effort.as_ref().filter(|_| self.capture),
            crate::prices::source_code(source),
            from,
        ])?;
        if remote_is_auto_seq && event.session_id.starts_with("remote:") {
            self.record_auto_seq_for_persist(event.harness, &event.session_id, &event.id)?;
        }
        if self.capture {
            self.samples.observe(&event);
            if let Some(eff) = event
                .capture
                .effort
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let key = (event.harness, event.session_id.clone());
                let merged = tokencup_collector::codex::merge_effort_csv(
                    self.session_efforts.get(&key).map(String::as_str),
                    Some(eff),
                );
                if let Some(m) = merged {
                    self.session_efforts.insert(key, m);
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
                self.flush_pending_adds()?;
                self.rollups.remove(&old)?;
                self.rollups.add(&contribution)?;
            }
            None => {
                self.inserted += 1;
                if let Some(rem_id) = event_id_for_track {
                    self.newly_inserted_remote_ids.insert(rem_id);
                }
                let key = (contribution.bucket.clone(), contribution.session_id.clone());
                match self.pending_adds.get_mut(&key) {
                    Some(group) => group.add(&contribution),
                    None => {
                        let mut group = RollupAddition::default();
                        group.add(&contribution);
                        self.pending_order.push(key.clone());
                        self.pending_adds.insert(key, group);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    #[inline(never)]
    fn finish(mut self, remaining_events: &[UsageEvent]) -> StoreResult<IngestOutcome> {
        self.flush_pending_adds()?;
        if self.saw_events {
            std::mem::take(&mut self.samples).write(self.tx)?;
            for ((harness, sid), effort) in std::mem::take(&mut self.session_efforts) {
                crate::task_groups::upsert_session_lineage_conn(
                    self.tx,
                    harness,
                    &sid,
                    &tokencup_model::SessionLineage {
                        effort: Some(effort),
                        ..Default::default()
                    },
                )?;
            }
        }
        for ((harness, remote_sid), (dirty, ids)) in std::mem::take(&mut self.auto_seq_cache) {
            if dirty {
                save_remote_auto_seq(self.tx, harness, &remote_sid, &ids)?;
            }
        }
        for ((harness, enc_sid), matcher_opt) in std::mem::take(&mut self.pre_matchers) {
            if let Some(matcher) = matcher_opt {
                matcher.persist_claims(self.tx)?;
                if matcher.needs_cleanup {
                    self.queue_cleanup(
                        harness,
                        format!("remote:{enc_sid}"),
                        Some((matcher.native_sid, matcher.first_ts_ms)),
                    );
                }
            }
        }
        for (harness, native_sid, remote_sid) in std::mem::take(&mut self.dual_candidates) {
            reconcile_dual_session(
                self.tx,
                &mut self.rollups,
                &mut self.affected,
                self.has_history,
                &self.newly_inserted_remote_ids,
                &mut self.inserted,
                harness,
                &native_sid,
                &remote_sid,
            )?;
        }
        for ((harness, remote_sid), native_target) in std::mem::take(&mut self.cleanup_targets) {
            if !remaining_events.is_empty()
                && remaining_events
                    .iter()
                    .any(|e| e.harness == harness && e.session_id == remote_sid)
            {
                continue;
            }
            cleanup_empty_remote_session(
                self.tx,
                harness,
                native_target.as_ref().map(|(s, ts)| (s.as_str(), *ts)),
                &remote_sid,
            )?;
        }
        Ok(IngestOutcome {
            inserted: self.inserted,
            replaced_import: self.replaced_import,
            has_history: self.has_history,
            affected: self.affected,
            masks: self.masks,
        })
    }
}

fn token_key(t: TokenCounts) -> TokenKey {
    [
        t.input,
        t.output,
        t.cache_read,
        t.cache_write,
        t.cache_write_1h,
        t.reasoning,
    ]
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ReqId {
    Explicit(String),
    Positional,
    /// Step ordinal from harnesses whose native storage uses integer step indices (Antigravity).
    /// Matches positional/non-digit remote keys or identical step digits, while vetoing unequal
    /// pure-digit explicit keys (`123 != 456`).
    PositionalStep(String),
}

struct NativePeerRow {
    id: String,
    req_id: ReqId,
    base_model: String,
    ts_ms: i64,
    tokens: TokenCounts,
}

struct RemotePeerRow {
    contribution: Contribution,
    ts_ms: i64,
    rowid: i64,
    id: String,
    req_id: Option<ReqId>,
    base_model: String,
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_rfc3339_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 20 {
        return false;
    }
    let digits_at = |start: usize, len: usize| b[start..start + len].iter().all(u8::is_ascii_digit);
    if !(digits_at(0, 4)
        && b[4] == b'-'
        && digits_at(5, 2)
        && b[7] == b'-'
        && digits_at(8, 2)
        && matches!(b[10], b'T' | b't' | b' ')
        && digits_at(11, 2)
        && b[13] == b':'
        && digits_at(14, 2)
        && b[16] == b':'
        && digits_at(17, 2))
    {
        return false;
    }
    let mut rest = &b[19..];
    if let Some(after_dot) = rest.strip_prefix(b".") {
        let frac_len = after_dot.iter().take_while(|c| c.is_ascii_digit()).count();
        if frac_len == 0 {
            return false;
        }
        rest = &after_dot[frac_len..];
    }
    if matches!(rest, b"Z" | b"z") {
        return true;
    }
    rest.len() == 6
        && matches!(rest[0], b'+' | b'-')
        && rest[1..3].iter().all(u8::is_ascii_digit)
        && rest[3] == b':'
        && rest[4..6].iter().all(u8::is_ascii_digit)
}

fn normalized_base_model(model: &str) -> String {
    let stripped = tokencup_model::ServiceTier::identity(model);
    tokencup_collector::remote::encode_model(&stripped)
        .unwrap_or_else(|| stripped.into_owned())
        .to_ascii_lowercase()
}

/// If `event_id` is an `_e_`-encoded explicit remote request ID whose decoded form contains `:`
/// and was valid as an unencoded `identifier()` under pre-v2 `encode_id`, return that legacy ID.
#[cold]
#[inline(never)]
fn legacy_unencoded_colon_event_id(event_id: &str) -> Option<String> {
    let mut parts = event_id.splitn(4, '/');
    if parts.next()? != "remote" {
        return None;
    }
    let h = parts.next()?;
    let s = parts.next()?;
    let enc_req = parts.next()?;
    let raw_req = if let Some((left, right)) = enc_req.split_once("._") {
        let dl = tokencup_collector::remote::decode_id(left)?;
        let dr = tokencup_collector::remote::decode_id(right)?;
        format!("{dl}._{dr}")
    } else {
        tokencup_collector::remote::decode_id(enc_req)?
    };
    if raw_req != enc_req
        && raw_req.contains(':')
        && tokencup_collector::remote::identifier(&raw_req)
    {
        Some(format!("remote/{h}/{s}/{raw_req}"))
    } else {
        None
    }
}

/// Authoritative remote request classification:
/// - `ReqId::Positional` ONLY when `is_auto_seq` was recorded by the parser (`WireReceipt.auto_seq`).
/// - Otherwise `ReqId::Explicit`, decomposing `<base>._<model>` model-composite keys when the suffix
///   equals `rem_base_model`, and NEVER guessing `Positional` from `:digits` or pure-digit shapes.
fn classify_remote_request_id(
    remote_event_id: &str,
    rem_base_model: &str,
    is_auto_seq: bool,
) -> Option<ReqId> {
    let mut parts = remote_event_id.splitn(4, '/');
    if parts.next()? != "remote" {
        return None;
    }
    let _harness = parts.next()?;
    let _sess = parts.next()?;
    let enc_req = parts.next()?;
    if enc_req.is_empty() {
        return None;
    }
    if is_auto_seq {
        return Some(ReqId::Positional);
    }
    if let Some((left, right)) = enc_req.split_once("._") {
        if !left.is_empty() && !right.is_empty() {
            let right_dec =
                tokencup_collector::remote::decode_id(right).unwrap_or_else(|| right.to_owned());
            if rem_base_model != "unknown" && normalized_base_model(&right_dec) == rem_base_model {
                let left_dec =
                    tokencup_collector::remote::decode_id(left).unwrap_or_else(|| left.to_owned());
                return Some(ReqId::Explicit(left_dec));
            }
            let left_dec =
                tokencup_collector::remote::decode_id(left).unwrap_or_else(|| left.to_owned());
            return Some(ReqId::Explicit(format!("{left_dec}._{right_dec}")));
        }
    }
    let full_dec =
        tokencup_collector::remote::decode_id(enc_req).unwrap_or_else(|| enc_req.to_owned());
    Some(ReqId::Explicit(full_dec))
}

fn classify_native_request_id(
    harness: Harness,
    native_sid: &str,
    native_id: &str,
    native_base_model: &str,
) -> ReqId {
    let stripped = native_id
        .split_once([':', '/'])
        .map_or(native_id, |(_, rest)| rest);
    let stripped = if let Some(after_nat) = stripped.strip_prefix("native/") {
        after_nat
    } else if let Some(after_nat) = stripped.strip_prefix("nat/") {
        after_nat
    } else {
        stripped
    };
    let tail = stripped
        .strip_prefix(native_sid)
        .and_then(|r| r.strip_prefix([':', '/']))
        .unwrap_or(stripped);
    match harness {
        Harness::Antigravity => {
            if is_ascii_digits(tail) {
                ReqId::PositionalStep(tail.to_owned())
            } else {
                ReqId::Explicit(tail.to_owned())
            }
        }
        Harness::Codex => {
            if tail
                .rsplit_once(":ordinal:")
                .is_some_and(|(ts, d)| is_rfc3339_timestamp(ts) && is_ascii_digits(d))
                || tail.rsplit_once(':').is_some_and(|(pfx, d)| {
                    is_ascii_digits(d)
                        && (is_rfc3339_timestamp(pfx)
                            || pfx.strip_prefix("error:").is_some_and(is_ascii_digits))
                })
            {
                ReqId::Positional
            } else {
                ReqId::Explicit(tail.to_owned())
            }
        }
        Harness::Dsh if tail.starts_with("legacy:") => ReqId::Positional,
        Harness::Kimi => {
            let scoped = match tail.split_once(':') {
                Some((_, r))
                    if r.starts_with("message:")
                        || r.starts_with("step:")
                        || r.starts_with("record:") =>
                {
                    r
                }
                _ => tail,
            };
            if let Some(mid) = scoped.strip_prefix("message:") {
                ReqId::Explicit(mid.to_owned())
            } else if scoped.starts_with("step:") || scoped.starts_with("record:") {
                ReqId::Positional
            } else {
                ReqId::Explicit(tail.to_owned())
            }
        }
        Harness::Grokbuild => {
            let turn = match tail.rsplit_once(':') {
                Some((l, r))
                    if !l.is_empty()
                        && native_base_model != "unknown"
                        && normalized_base_model(r) == native_base_model =>
                {
                    l
                }
                _ => tail,
            };
            if turn.strip_prefix("turn:").is_some_and(is_ascii_digits)
                || turn
                    .strip_prefix("timestamp:")
                    .and_then(|s| s.split_once(':'))
                    .is_some_and(|(a, b)| is_ascii_digits(a) && is_ascii_digits(b))
            {
                ReqId::Positional
            } else {
                ReqId::Explicit(turn.to_owned())
            }
        }
        _ => ReqId::Explicit(tail.to_owned()),
    }
}

fn find_free_slot(jump: &mut [usize], mut idx: usize) -> usize {
    let mut root = idx;
    while root < jump.len() && jump[root] != root {
        root = jump[root];
    }
    while idx != root {
        let nxt = jump[idx];
        jump[idx] = root;
        idx = nxt;
    }
    root
}

/// O(log K + alpha(K)) closest-timestamp neighbor index over sorted native rows sharing `(model, tokens)`
/// with zero O(N*M) scans and zero candidate vectors.
struct SortedTsBucket {
    n_indices: Vec<usize>,
    next_right: Vec<usize>,
    next_left: Vec<usize>,
}

impl SortedTsBucket {
    fn new(mut n_indices: Vec<usize>, native_rows: &[NativePeerRow]) -> Self {
        n_indices.sort_unstable_by(|&a, &b| {
            native_rows[a]
                .ts_ms
                .cmp(&native_rows[b].ts_ms)
                .then_with(|| native_rows[a].id.cmp(&native_rows[b].id))
        });
        let k = n_indices.len();
        let next_right = (0..k).collect();
        let next_left = (0..=k).collect();
        Self {
            n_indices,
            next_right,
            next_left,
        }
    }

    fn mark_used_slot(&mut self, slot: usize) {
        self.next_right[slot] = slot + 1;
        self.next_left[slot + 1] = slot;
    }

    fn claim_closest(
        &mut self,
        target_ts: i64,
        native_rows: &[NativePeerRow],
        n_used: &mut [bool],
        veto_pure_digit_step: Option<&str>,
    ) -> Option<usize> {
        let k = self.n_indices.len();
        if k == 0 {
            return None;
        }
        let is_vetoed = |ni: usize| -> bool {
            match (veto_pure_digit_step, &native_rows[ni].req_id) {
                (Some(rem_digits), ReqId::PositionalStep(nat_digits)) => rem_digits != nat_digits,
                _ => false,
            }
        };
        let split = self
            .n_indices
            .partition_point(|&ni| native_rows[ni].ts_ms < target_ts);

        let mut right_cand = None;
        let mut r_cursor = split;
        while r_cursor < k {
            let slot = find_free_slot(&mut self.next_right, r_cursor);
            if slot >= k {
                break;
            }
            let ni = self.n_indices[slot];
            if n_used[ni] {
                self.mark_used_slot(slot);
                r_cursor = slot + 1;
                continue;
            }
            let diff = native_rows[ni].ts_ms.abs_diff(target_ts);
            if diff > POSITIONAL_COEXEC_WINDOW_MS as u64 {
                break;
            }
            if is_vetoed(ni) {
                r_cursor = slot + 1;
                continue;
            }
            right_cand = Some((diff, slot, ni));
            break;
        }

        let mut left_cand = None;
        let mut l_cursor = split;
        while l_cursor > 0 {
            let l_one = find_free_slot(&mut self.next_left, l_cursor);
            if l_one == 0 {
                break;
            }
            let slot = l_one - 1;
            let ni = self.n_indices[slot];
            if n_used[ni] {
                self.mark_used_slot(slot);
                l_cursor = slot;
                continue;
            }
            let diff = native_rows[ni].ts_ms.abs_diff(target_ts);
            if diff > POSITIONAL_COEXEC_WINDOW_MS as u64 {
                break;
            }
            if is_vetoed(ni) {
                l_cursor = slot;
                continue;
            }
            left_cand = Some((diff, slot, ni));
            break;
        }

        let chosen = match (left_cand, right_cand) {
            (Some(l), Some(r)) => {
                if l.0 <= r.0 {
                    Some(l)
                } else {
                    Some(r)
                }
            }
            (Some(l), None) => Some(l),
            (None, Some(r)) => Some(r),
            (None, None) => None,
        }?;

        self.mark_used_slot(chosen.1);
        n_used[chosen.2] = true;
        Some(chosen.2)
    }
}

fn dual_claim_kv_key(harness: Harness, native_sid: &str) -> String {
    format!("dual_claims:{}:{native_sid}", harness.as_str())
}

fn remote_auto_seq_kv_key(harness: Harness, remote_sid: &str) -> String {
    format!("remote_auto_seq:{}:{remote_sid}", harness.as_str())
}

#[cold]
#[inline(never)]
fn load_remote_auto_seq(
    tx: &rusqlite::Connection,
    harness: Harness,
    remote_sid: &str,
) -> StoreResult<HashSet<String>> {
    let key = remote_auto_seq_kv_key(harness, remote_sid);
    let raw: Option<String> = tx
        .prepare_cached("SELECT value FROM kv WHERE key = ?1")?
        .query_row([&key], |r| r.get(0))
        .optional()?;
    let mut set = HashSet::new();
    if let Some(text) = raw {
        for line in text.lines() {
            if !line.is_empty() {
                set.insert(line.to_owned());
            }
        }
    }
    Ok(set)
}

#[cold]
#[inline(never)]
fn save_remote_auto_seq(
    tx: &rusqlite::Connection,
    harness: Harness,
    remote_sid: &str,
    ids: &HashSet<String>,
) -> StoreResult<()> {
    let key = remote_auto_seq_kv_key(harness, remote_sid);
    if ids.is_empty() {
        tx.prepare_cached("DELETE FROM kv WHERE key = ?1")?
            .execute([&key])?;
        return Ok(());
    }
    let mut sorted: Vec<&str> = ids.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    let mut encoded = String::with_capacity(sorted.len() * 40);
    for id in sorted {
        encoded.push_str(id);
        encoded.push('\n');
    }
    tx.prepare_cached("INSERT OR REPLACE INTO kv (key, value) VALUES (?1, ?2)")?
        .execute(params![key, encoded])?;
    Ok(())
}

fn load_dual_claims(
    tx: &rusqlite::Connection,
    harness: Harness,
    native_sid: &str,
) -> StoreResult<HashMap<String, String>> {
    let key = dual_claim_kv_key(harness, native_sid);
    let raw: Option<String> = tx
        .prepare_cached("SELECT value FROM kv WHERE key = ?1")?
        .query_row([&key], |r| r.get(0))
        .optional()?;
    let mut map = HashMap::new();
    if let Some(text) = raw {
        for line in text.lines() {
            if let Some((nat_id, rem_id)) = line.split_once('\t') {
                if !nat_id.is_empty() && !rem_id.is_empty() {
                    map.insert(nat_id.to_owned(), rem_id.to_owned());
                }
            }
        }
    }
    Ok(map)
}

fn save_dual_claims(
    tx: &rusqlite::Connection,
    harness: Harness,
    native_sid: &str,
    claims: &HashMap<String, String>,
) -> StoreResult<()> {
    if claims.is_empty() {
        return Ok(());
    }
    let key = dual_claim_kv_key(harness, native_sid);
    let mut pairs: Vec<(&str, &str)> = claims
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    pairs.sort_unstable();
    let mut encoded = String::with_capacity(pairs.len() * 64);
    for (nat_id, rem_id) in pairs {
        encoded.push_str(nat_id);
        encoded.push('\t');
        encoded.push_str(rem_id);
        encoded.push('\n');
    }
    tx.prepare_cached("INSERT OR REPLACE INTO kv (key, value) VALUES (?1, ?2)")?
        .execute(params![key, encoded])?;
    Ok(())
}

/// Strictly O((N + M) log N) cross-source session matcher enforcing:
/// 1. Persistent 1-to-1 native->remote claim (a native row is NEVER reused for a second distinct remote ID).
/// 2. Explicit request ID exact match & hard inequality veto (`room:123 != room:456`, `123 != 456` never match).
/// 3. Positional co-execution match within `<= 2,500 ms` ONLY when at least one side is proven positional.
struct DualSessionMatcher {
    harness: Harness,
    native_sid: String,
    first_ts_ms: i64,
    native_rows: Vec<NativePeerRow>,
    n_used: Vec<bool>,
    claims: HashMap<String, String>,
    claims_dirty: bool,
    needs_cleanup: bool,
    claimed_by_remote: HashMap<String, usize>,
    explicit_by_key: HashMap<(String, TokenKey), Vec<usize>>,
    pos_by_model_tok: HashMap<(String, TokenKey), SortedTsBucket>,
    pos_by_tok_only: HashMap<TokenKey, SortedTsBucket>,
    exp_ts_by_model_tok: HashMap<(String, TokenKey), SortedTsBucket>,
    exp_ts_by_tok_only: HashMap<TokenKey, SortedTsBucket>,
}

impl DualSessionMatcher {
    #[cold]
    #[inline(never)]
    fn load_for_encoded_remote(
        tx: &rusqlite::Connection,
        harness: Harness,
        enc_sid: &str,
    ) -> StoreResult<Option<Self>> {
        if let Some(decoded) = tokencup_collector::remote::decode_id(enc_sid) {
            if decoded != enc_sid {
                if let Some(m) = Self::load_for_native_sid(tx, harness, &decoded)? {
                    return Ok(Some(m));
                }
            }
        }
        Self::load_for_native_sid(tx, harness, enc_sid)
    }

    fn load_for_native_sid(
        tx: &rusqlite::Connection,
        harness: Harness,
        native_sid: &str,
    ) -> StoreResult<Option<Self>> {
        let native_rows = tx
            .prepare_cached(
                "SELECT id, model, ts_ms, input, output, cache_read, cache_write, cache_write_1h, reasoning
                 FROM events e INDEXED BY events_session
                 WHERE harness = ?1 AND session_id = ?2 AND imported = 0",
            )?
            .query_map(params![harness.as_str(), native_sid], |row| {
                let id: String = row.get(0)?;
                let model: String = row.get(1)?;
                let ts_ms: i64 = row.get(2)?;
                let tokens = read_tokens(row, 3)?;
                let base_model = normalized_base_model(&model);
                let req_id = classify_native_request_id(harness, native_sid, &id, &base_model);
                Ok(NativePeerRow {
                    id,
                    req_id,
                    base_model,
                    ts_ms,
                    tokens,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if native_rows.is_empty() {
            return Ok(None);
        }

        let mut raw_claims = load_dual_claims(tx, harness, native_sid)?;
        let first_ts_ms = native_rows[0].ts_ms;
        let mut n_used = vec![false; native_rows.len()];
        let mut claimed_by_remote = HashMap::new();
        let mut valid_nat_ids = HashSet::with_capacity(native_rows.len());

        for (ni, n) in native_rows.iter().enumerate() {
            valid_nat_ids.insert(n.id.as_str());
            if let Some(rem_id) = raw_claims.get(&n.id) {
                n_used[ni] = true;
                claimed_by_remote.insert(rem_id.clone(), ni);
            }
        }
        let prev_len = raw_claims.len();
        raw_claims.retain(|nat_id, _| valid_nat_ids.contains(nat_id.as_str()));
        let claims_dirty = raw_claims.len() != prev_len;

        let mut explicit_by_key: HashMap<(String, TokenKey), Vec<usize>> = HashMap::new();
        let mut pos_mt_groups: HashMap<(String, TokenKey), Vec<usize>> = HashMap::new();
        let mut pos_tok_groups: HashMap<TokenKey, Vec<usize>> = HashMap::new();
        let mut exp_mt_groups: HashMap<(String, TokenKey), Vec<usize>> = HashMap::new();
        let mut exp_tok_groups: HashMap<TokenKey, Vec<usize>> = HashMap::new();

        for (ni, n) in native_rows.iter().enumerate() {
            if n_used[ni] {
                continue;
            }
            match &n.req_id {
                ReqId::Explicit(k) => {
                    explicit_by_key
                        .entry((k.clone(), token_key(n.tokens)))
                        .or_default()
                        .push(ni);
                    exp_mt_groups
                        .entry((n.base_model.clone(), token_key(n.tokens)))
                        .or_default()
                        .push(ni);
                    exp_tok_groups
                        .entry(token_key(n.tokens))
                        .or_default()
                        .push(ni);
                }
                ReqId::Positional | ReqId::PositionalStep(_) => {
                    if let ReqId::PositionalStep(step_d) = &n.req_id {
                        explicit_by_key
                            .entry((step_d.clone(), token_key(n.tokens)))
                            .or_default()
                            .push(ni);
                    }
                    pos_mt_groups
                        .entry((n.base_model.clone(), token_key(n.tokens)))
                        .or_default()
                        .push(ni);
                    pos_tok_groups
                        .entry(token_key(n.tokens))
                        .or_default()
                        .push(ni);
                }
            }
        }

        let pos_by_model_tok = pos_mt_groups
            .into_iter()
            .map(|(k, v)| (k, SortedTsBucket::new(v, &native_rows)))
            .collect();
        let pos_by_tok_only = pos_tok_groups
            .into_iter()
            .map(|(k, v)| (k, SortedTsBucket::new(v, &native_rows)))
            .collect();
        let exp_ts_by_model_tok = exp_mt_groups
            .into_iter()
            .map(|(k, v)| (k, SortedTsBucket::new(v, &native_rows)))
            .collect();
        let exp_ts_by_tok_only = exp_tok_groups
            .into_iter()
            .map(|(k, v)| (k, SortedTsBucket::new(v, &native_rows)))
            .collect();

        Ok(Some(Self {
            harness,
            native_sid: native_sid.to_owned(),
            first_ts_ms,
            native_rows,
            n_used,
            claims: raw_claims,
            claims_dirty,
            needs_cleanup: false,
            claimed_by_remote,
            explicit_by_key,
            pos_by_model_tok,
            pos_by_tok_only,
            exp_ts_by_model_tok,
            exp_ts_by_tok_only,
        }))
    }

    fn record_claim(&mut self, ni: usize, remote_id: &str) {
        self.n_used[ni] = true;
        self.claims
            .insert(self.native_rows[ni].id.clone(), remote_id.to_owned());
        self.claimed_by_remote.insert(remote_id.to_owned(), ni);
        self.claims_dirty = true;
    }

    fn try_claim_existing(&self, remote_id: &str, rem_base: &str, tokens: TokenCounts) -> bool {
        let Some(&ni) = self.claimed_by_remote.get(remote_id) else {
            return false;
        };
        let n = &self.native_rows[ni];
        (rem_base == "unknown" || n.base_model == rem_base) && n.tokens == tokens
    }

    fn try_claim_explicit(
        &mut self,
        remote_id: &str,
        rem_base: &str,
        tokens: TokenCounts,
        rem_key: &str,
    ) -> bool {
        if self.try_claim_existing(remote_id, rem_base, tokens) {
            return true;
        }
        let Some(cands) = self
            .explicit_by_key
            .get_mut(&(rem_key.to_owned(), token_key(tokens)))
        else {
            return false;
        };
        for &ni in cands.iter() {
            if self.n_used[ni] {
                continue;
            }
            let n = &self.native_rows[ni];
            if rem_base == "unknown" || n.base_model == rem_base {
                self.record_claim(ni, remote_id);
                return true;
            }
        }
        false
    }

    fn try_claim_positional(
        &mut self,
        remote_id: &str,
        rem_base: &str,
        ts_ms: i64,
        tokens: TokenCounts,
        remote_is_positional: bool,
        veto_pure_digit_step: Option<&str>,
    ) -> bool {
        if self.try_claim_existing(remote_id, rem_base, tokens) {
            return true;
        }
        // 1. Positional native rows (e.g. Codex RFC3339+ordinal, Antigravity step index)
        let pos_hit = if rem_base == "unknown" {
            self.pos_by_tok_only
                .get_mut(&token_key(tokens))
                .and_then(|b| {
                    b.claim_closest(
                        ts_ms,
                        &self.native_rows,
                        &mut self.n_used,
                        veto_pure_digit_step,
                    )
                })
        } else {
            self.pos_by_model_tok
                .get_mut(&(rem_base.to_owned(), token_key(tokens)))
                .and_then(|b| {
                    b.claim_closest(
                        ts_ms,
                        &self.native_rows,
                        &mut self.n_used,
                        veto_pure_digit_step,
                    )
                })
        };
        if let Some(ni) = pos_hit {
            self.record_claim(ni, remote_id);
            return true;
        }
        // 2. ONLY when the remote row itself was authoritatively tagged `auto_seq` by the parser
        //    may it match an Explicit native row within the 2.5s co-execution window.
        //    Explicit or legacy/unproven remote vs Explicit native with different IDs is HARD-VETOED!
        if !remote_is_positional {
            return false;
        }
        let exp_hit = if rem_base == "unknown" {
            self.exp_ts_by_tok_only
                .get_mut(&token_key(tokens))
                .and_then(|b| b.claim_closest(ts_ms, &self.native_rows, &mut self.n_used, None))
        } else {
            self.exp_ts_by_model_tok
                .get_mut(&(rem_base.to_owned(), token_key(tokens)))
                .and_then(|b| b.claim_closest(ts_ms, &self.native_rows, &mut self.n_used, None))
        };
        if let Some(ni) = exp_hit {
            self.record_claim(ni, remote_id);
            return true;
        }
        false
    }

    #[cold]
    #[inline(never)]
    fn try_claim(
        &mut self,
        remote_id: &str,
        rem_base: &str,
        ts_ms: i64,
        tokens: TokenCounts,
        rem_req: Option<&ReqId>,
    ) -> bool {
        if self.try_claim_existing(remote_id, rem_base, tokens) {
            return true;
        }
        match rem_req {
            Some(ReqId::Explicit(k)) => {
                if self.try_claim_explicit(remote_id, rem_base, tokens, k) {
                    return true;
                }
                let digit_veto = is_ascii_digits(k).then_some(k.as_str());
                self.try_claim_positional(remote_id, rem_base, ts_ms, tokens, false, digit_veto)
            }
            Some(ReqId::Positional | ReqId::PositionalStep(_)) => {
                self.try_claim_positional(remote_id, rem_base, ts_ms, tokens, true, None)
            }
            None => false,
        }
    }

    #[cold]
    #[inline(never)]
    fn persist_claims(&self, tx: &rusqlite::Connection) -> StoreResult<()> {
        if self.claims_dirty {
            save_dual_claims(tx, self.harness, &self.native_sid, &self.claims)?;
        }
        Ok(())
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reconcile_dual_session(
    tx: &rusqlite::Connection,
    rollups: &mut RollupWriter<'_>,
    affected: &mut crate::history::Affected,
    has_history: bool,
    newly_inserted_remote_ids: &HashSet<String>,
    inserted: &mut usize,
    harness: Harness,
    native_sid: &str,
    remote_sid: &str,
) -> StoreResult<()> {
    let Some(mut matcher) = DualSessionMatcher::load_for_native_sid(tx, harness, native_sid)?
    else {
        return Ok(());
    };

    let mut persisted_auto = load_remote_auto_seq(tx, harness, remote_sid)?;
    let mut remote_rows = tx
        .prepare_cached(&format!(
            "SELECT {PREVIOUS_COLUMNS}, rowid, id FROM events e INDEXED BY events_session
             WHERE harness = ?1 AND session_id = ?2 AND imported = 0"
        ))?
        .query_map(params![harness.as_str(), remote_sid], |row| {
            let (contribution, ts_ms, ..) = read_previous(row)?;
            let rowid: i64 = row.get(18)?;
            let id: String = row.get(19)?;
            let base_model = normalized_base_model(&contribution.bucket.model);
            let is_auto = persisted_auto.contains(&id);
            let req_id = classify_remote_request_id(&id, &base_model, is_auto);
            Ok(RemotePeerRow {
                contribution,
                ts_ms,
                rowid,
                id,
                req_id,
                base_model,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if remote_rows.is_empty() {
        return Ok(());
    }

    remote_rows.sort_unstable_by(|a, b| a.ts_ms.cmp(&b.ts_ms).then_with(|| a.id.cmp(&b.id)));
    let mut r_used = vec![false; remote_rows.len()];

    // Pass 1: Already-claimed exact remote_id replay + Explicit request ID exact hash match (O(N + M))
    for (ri, r) in remote_rows.iter().enumerate() {
        if matcher.try_claim_existing(&r.id, &r.base_model, r.contribution.tokens) {
            r_used[ri] = true;
            continue;
        }
        if let Some(ReqId::Explicit(ref k)) = r.req_id {
            if matcher.try_claim_explicit(&r.id, &r.base_model, r.contribution.tokens, k) {
                r_used[ri] = true;
            }
        }
    }

    // Pass 2: Modeled positional co-execution match (<= 2.5s, O(M log N), hard-vetoes unequal Explicit IDs)
    for (ri, r) in remote_rows.iter().enumerate() {
        if r_used[ri] || r.base_model == "unknown" {
            continue;
        }
        let is_pos = matches!(r.req_id, Some(ReqId::Positional | ReqId::PositionalStep(_)));
        let digit_veto = match &r.req_id {
            Some(ReqId::Explicit(k)) if is_ascii_digits(k) => Some(k.as_str()),
            _ => None,
        };
        if r.req_id.is_some()
            && matcher.try_claim_positional(
                &r.id,
                &r.base_model,
                r.ts_ms,
                r.contribution.tokens,
                is_pos,
                digit_veto,
            )
        {
            r_used[ri] = true;
        }
    }

    // Pass 3: Unmodeled ("unknown") positional co-execution match (<= 2.5s, O(M log N), hard-vetoes unequal Explicit IDs)
    for (ri, r) in remote_rows.iter().enumerate() {
        if r_used[ri] || r.base_model != "unknown" {
            continue;
        }
        let is_pos = matches!(r.req_id, Some(ReqId::Positional | ReqId::PositionalStep(_)));
        let digit_veto = match &r.req_id {
            Some(ReqId::Explicit(k)) if is_ascii_digits(k) => Some(k.as_str()),
            _ => None,
        };
        if r.req_id.is_some()
            && matcher.try_claim_positional(
                &r.id,
                &r.base_model,
                r.ts_ms,
                r.contribution.tokens,
                is_pos,
                digit_veto,
            )
        {
            r_used[ri] = true;
        }
    }

    matcher.persist_claims(tx)?;

    let mut matched_count = 0usize;
    let mut auto_dirty = false;
    let mut removed_groups: HashMap<(Bucket, String), RollupAddition> = HashMap::new();
    let mut removed_order: Vec<(Bucket, String)> = Vec::new();
    let mut delete_stmt = tx.prepare_cached("DELETE FROM events WHERE rowid = ?")?;
    for (ri, r) in remote_rows.iter().enumerate() {
        if !r_used[ri] {
            continue;
        }
        matched_count += 1;
        if persisted_auto.remove(&r.id) {
            auto_dirty = true;
        }
        let key = (
            r.contribution.bucket.clone(),
            r.contribution.session_id.clone(),
        );
        match removed_groups.get_mut(&key) {
            Some(group) => group.add(&r.contribution),
            None => {
                let mut group = RollupAddition::default();
                group.add(&r.contribution);
                removed_order.push(key.clone());
                removed_groups.insert(key, group);
            }
        }
        delete_stmt.execute([r.rowid])?;
        if newly_inserted_remote_ids.contains(&r.id) {
            *inserted = inserted.saturating_sub(1);
        }
        if has_history {
            affected.collector_removed(harness.as_str(), remote_sid, r.ts_ms);
        }
    }
    for key in removed_order {
        if let Some(total) = removed_groups.remove(&key) {
            rollups.remove_group(&key.0, &key.1, &total)?;
        }
    }
    if auto_dirty {
        save_remote_auto_seq(tx, harness, remote_sid, &persisted_auto)?;
    }

    if matched_count == remote_rows.len() {
        cleanup_empty_remote_session(
            tx,
            harness,
            Some((native_sid, matcher.first_ts_ms)),
            remote_sid,
        )?;
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn cleanup_empty_remote_session(
    tx: &rusqlite::Connection,
    harness: Harness,
    native_target: Option<(&str, i64)>,
    remote_sid: &str,
) -> StoreResult<()> {
    let still_referenced: bool = tx
        .prepare_cached(
            "SELECT EXISTS(
                SELECT 1 FROM events INDEXED BY events_session
                WHERE harness = ?1 AND session_id = ?2
             ) OR EXISTS(
                SELECT 1 FROM rollup_sessions
                WHERE harness = ?1 AND session_id = ?2
             )",
        )?
        .query_row(params![harness.as_str(), remote_sid], |row| row.get(0))?;
    if still_referenced {
        return Ok(());
    }
    let auto_key = remote_auto_seq_kv_key(harness, remote_sid);
    tx.prepare_cached("DELETE FROM kv WHERE key = ?1")?
        .execute([&auto_key])?;
    if let Some((native_sid, ts_ms)) = native_target {
        let remote_rating: Option<i8> = tx
            .prepare_cached("SELECT rating FROM sessions WHERE harness = ?1 AND session_id = ?2")?
            .query_row(params![harness.as_str(), remote_sid], |row| row.get(0))
            .optional()?
            .flatten();
        if let Some(rating) = remote_rating {
            tx.prepare_cached(
                "INSERT INTO sessions (rating, harness, session_id, started_ms, last_active_ms, history_collected)
                 VALUES (?1, ?2, ?3, ?4, ?4, 1)
                 ON CONFLICT(harness, session_id) DO UPDATE SET
                   rating = COALESCE(sessions.rating, excluded.rating)",
            )?
            .execute(params![rating, harness.as_str(), native_sid, ts_ms])?;
        }
    }
    tx.prepare_cached("DELETE FROM sessions WHERE harness = ?1 AND session_id = ?2")?
        .execute(params![harness.as_str(), remote_sid])?;
    Ok(())
}
