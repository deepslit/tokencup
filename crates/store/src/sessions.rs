use std::collections::HashMap;

use chrono::{Offset, Utc};
use rusqlite::{
    named_params, params, params_from_iter, OptionalExtension, Row, TransactionBehavior,
};
use tokencup_model::{Harness, SessionMeta, SessionQuery, TimeRange, TokenCounts};

use crate::{
    decode_json, events, heavy_reads, projects, read_harness, rollups::read_tokens, Store,
    StoreResult, UsagePeriod,
};

#[derive(Debug, Clone, PartialEq)]
pub struct SessionRow {
    pub meta: SessionMeta,
    pub rating: Option<i8>,
    pub imported_from: Option<String>,
    pub project_name: Option<String>,
    pub cost_usd: f64,
    pub estimated_cost_usd: f64,
    pub unpriced_requests: u64,
    pub tokens: TokenCounts,
    pub requests: u64,
    pub models: Vec<String>,
    pub tool_calls: u64,
    pub busy_ms: Option<u64>,
    pub awaiting_user_ms: Option<u64>,
}

impl Store {
    /// Summarize only the usage covered by the drill-down and login periods.
    pub fn sessions_filtered(
        &self,
        query: &SessionQuery,
        periods: Option<&[UsagePeriod]>,
        prefixes: &[String],
        min_last_active_ms: i64,
        scope: crate::UsageFilter<'_>,
    ) -> StoreResult<Vec<SessionRow>> {
        self.filtered_sessions(query, periods, prefixes, min_last_active_ms, scope, false)
    }

    pub fn longest_filtered_session(
        &self,
        range: TimeRange,
        periods: Option<&[UsagePeriod]>,
        prefixes: &[String],
        scope: crate::UsageFilter<'_>,
    ) -> StoreResult<Option<SessionRow>> {
        let query = SessionQuery {
            range: Some(range),
            limit: 1,
            ..SessionQuery::default()
        };
        Ok(self
            .filtered_sessions(&query, periods, prefixes, i64::MIN, scope, true)?
            .pop())
    }

    fn filtered_sessions(
        &self,
        query: &SessionQuery,
        periods: Option<&[UsagePeriod]>,
        prefixes: &[String],
        min_last_active_ms: i64,
        scope: crate::UsageFilter<'_>,
        longest_first: bool,
    ) -> StoreResult<Vec<SessionRow>> {
        let range = query.range.unwrap_or(TimeRange {
            from_ms: i64::MIN,
            to_ms: i64::MAX,
        });
        if range.from_ms >= range.to_ms || query.limit == 0 {
            return Ok(Vec::new());
        }
        let mut parts = Vec::new();
        let mut values = Vec::new();
        let mut add = |range, filter: crate::UsageFilter<'_>| -> StoreResult<()> {
            for (range, full) in heavy_reads::hour_ranges(range) {
                let mut sql = String::from(if full {
                    "SELECT harness, session_id, model, project_id, first_ms, last_ms, requests,
                            tool_calls, cost_usd, input, output, cache_read, cache_write, cache_write_1h, reasoning,
                            estimated_cost_usd, unpriced_requests
                     FROM read_sessions_hours WHERE hour_ms >= ? AND hour_ms < ?"
                } else {
                    "SELECT harness, session_id, model, project_id, ts_ms, ts_ms, 1,
                            tool_calls, cost_usd, input, output, cache_read, cache_write, cache_write_1h, reasoning,
                            CASE WHEN price_source = 2 THEN cost_usd ELSE 0.0 END,
                            COALESCE(price_source, priced) = 0
                     FROM routed_events WHERE ts_ms >= ? AND ts_ms < ?"
                });
                values.extend([range.from_ms.into(), range.to_ms.into()]);
                filter.append(&mut sql, &mut values, &self.conn)?;
                if let Some(id) = query.session_id.as_ref() {
                    sql.push_str(" AND session_id = ?");
                    values.push(id.clone().into());
                }
                if let Some(project_id) = query.project_id.as_deref() {
                    crate::UsageFilter {
                        project_id: Some(project_id),
                        include_hidden: true,
                        ..Default::default()
                    }
                    .append(&mut sql, &mut values, &self.conn)?;
                }
                parts.push(sql);
            }
            Ok(())
        };
        if let Some(periods) = periods {
            for period in periods.iter().filter(|period| {
                query
                    .harness
                    .zip(period.harness)
                    .is_none_or(|(a, b)| a == b)
            }) {
                add(
                    TimeRange {
                        from_ms: range.from_ms.max(period.range.from_ms),
                        to_ms: range.to_ms.min(period.range.to_ms),
                    },
                    period.filter(
                        prefixes,
                        crate::UsageFilter {
                            harness: query.harness,
                            ..scope
                        },
                    ),
                )?;
            }
        } else {
            add(
                range,
                crate::UsageFilter {
                    harness: query.harness,
                    ..scope
                },
            )?;
        }
        if parts.is_empty() {
            return Ok(Vec::new());
        }
        let search = query.search.as_deref().unwrap_or_default().to_lowercase();
        let order = if longest_first {
            "tokencup_session_duration(u.active, u.started) DESC, u.active DESC,
             tokencup_harness_rank(u.harness), u.session_id"
        } else {
            "u.active DESC, u.harness, u.session_id"
        };
        let sql = format!(
            "WITH contributions(harness, session_id, model, project_id, first_ms, last_ms,
                requests, tool_calls, cost_usd, input, output, cache_read, cache_write, cache_write_1h, reasoning,
                estimated_cost_usd, unpriced_requests) AS ({}),
             matched AS (
                SELECT harness, session_id, MIN(first_ms) AS started, MAX(last_ms) AS active,
                    MAX(project_id) AS project_id, SUM(cost_usd) AS cost,
                    SUM(input) AS input, SUM(output) AS output, SUM(cache_read) AS cache_read,
                    SUM(cache_write) AS cache_write, SUM(cache_write_1h) AS cache_write_1h,
                    SUM(reasoning) AS reasoning, SUM(requests) AS requests, SUM(tool_calls) AS tools,
                    json_group_array(DISTINCT model) AS models,
                    TOTAL(estimated_cost_usd) AS estimated_cost_usd, SUM(unpriced_requests) AS unpriced_requests,
                    MAX(instr(tokencup_lower(model), ?) > 0) AS model_match
                FROM contributions GROUP BY harness, session_id HAVING MAX(last_ms) >= ?
             )
             SELECT u.harness, u.session_id, COALESCE(m.cwd, e.cwd), COALESCE(m.git_branch, e.git_branch),
                    m.title, u.started, u.active, m.source_path, u.project_id, m.rating,
                    COALESCE(u.cost, 0.0), u.input, u.output, u.cache_read, u.cache_write,
                    u.cache_write_1h, u.reasoning, u.requests, u.tools, u.models, p.name,
                    NULL, NULL, e.history_source, u.estimated_cost_usd, u.unpriced_requests
             FROM matched u
             LEFT JOIN sessions m USING (harness, session_id)
             LEFT JOIN projects p ON p.id = u.project_id
             LEFT JOIN events e ON e.rowid = (
                 SELECT a.rowid FROM events a INDEXED BY events_session
                 WHERE a.harness = u.harness AND a.session_id = u.session_id AND a.ts_ms = u.active
                 ORDER BY a.rowid DESC LIMIT 1
             )
             WHERE (? = '' OR u.model_match
               OR instr(tokencup_lower(COALESCE(m.title, '')), ?) > 0
               OR instr(tokencup_lower(COALESCE(m.cwd, e.cwd, '')), ?) > 0
               OR instr(tokencup_lower(COALESCE(p.name, '')), ?) > 0)
             ORDER BY {order} LIMIT ? OFFSET ?",
            parts.join(" UNION ALL "),
        );
        values.extend([
            search.clone().into(),
            min_last_active_ms.into(),
            search.clone().into(),
            search.clone().into(),
            search.clone().into(),
            search.into(),
            i64::from(query.limit).into(),
            i64::from(query.offset).into(),
        ]);
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), read_session)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Change a session's rating. Returns whether metadata or retained events exist.
    pub fn set_session_rating(
        &mut self,
        harness: Harness,
        session_id: &str,
        rating: Option<i8>,
    ) -> StoreResult<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut updated = tx.execute(
            "UPDATE sessions SET rating = ?1 WHERE harness = ?2 AND session_id = ?3",
            params![rating, harness.as_str(), session_id],
        )?;
        if updated == 0 {
            updated = tx.execute(
                "INSERT INTO sessions (rating, harness, session_id, started_ms, last_active_ms, history_collected)
                 SELECT ?1, ?2, ?3, MIN(ts_ms), MAX(ts_ms), MAX(imported = 0) FROM events
                 WHERE harness = ?2 AND session_id = ?3 HAVING COUNT(*) > 0",
                params![rating, harness.as_str(), session_id],
            )?;
        }
        tx.commit()?;
        Ok(updated != 0)
    }

    /// List sessions by descending last activity. When a range is given, event
    /// totals cover only that range. Metadata alone can match by last activity.
    pub fn sessions(&self, query: &SessionQuery) -> StoreResult<Vec<SessionRow>> {
        self.sessions_with_activity_floor(query, i64::MIN)
    }

    /// Apply the paging floor to displayed activity, while keeping usage
    /// totals for the caller's original time range.
    pub fn sessions_with_activity_floor(
        &self,
        query: &SessionQuery,
        min_last_active_ms: i64,
    ) -> StoreResult<Vec<SessionRow>> {
        if query.limit == 0
            || query
                .range
                .is_some_and(|range| range.from_ms >= range.to_ms)
        {
            return Ok(Vec::new());
        }
        let from_ms = query.range.map_or(i64::MIN, |range| range.from_ms);
        let to_ms = query.range.map_or(i64::MAX, |range| range.to_ms - 1);
        if let Some(id) = query.session_id.as_deref() {
            // A known (harness, id) uses the indexed single-session path. Older links may omit the
            // harness, in which case the IDs CTE keeps all matching harnesses, still inside scope.
            return self.session_rows(
                query,
                min_last_active_ms,
                from_ms.max(min_last_active_ms),
                query.harness.map(|h| (h.as_str(), id)),
            );
        }
        // A populated recent slice can fill a page without enumerating old
        // identities. Keep its summaries over the original requested range.
        if query.limit.saturating_add(query.offset) <= 500 {
            let latest: Option<i64> = self
                .conn
                .prepare_cached(
                    "SELECT MAX(ts) FROM (
                    SELECT MAX(ts_ms) AS ts FROM events
                    UNION ALL SELECT MAX(last_active_ms) FROM sessions
                )",
                )?
                .query_row([], |row| row.get(0))?;
            if let Some(latest) = latest {
                // Sparse histories often have far fewer than a page in two
                // days. Seek to the Nth session via sessions_last_active.
                // This is only a candidate floor: include ties and event-only
                // sessions, and fall back if filtering leaves a short page.
                let recent = latest.min(to_ms).saturating_sub(2 * 86_400_000);
                let floor = if latest <= to_ms
                    && query.harness.is_none()
                    && query.project_id.is_none()
                    && query.search.as_deref().unwrap_or_default().is_empty()
                {
                    self.conn
                        .prepare_cached(
                            "SELECT last_active_ms FROM sessions
                         WHERE last_active_ms BETWEEN ? AND ?
                         ORDER BY last_active_ms DESC LIMIT 1 OFFSET ?",
                        )?
                        .query_row(
                            params![
                                from_ms.max(min_last_active_ms),
                                to_ms,
                                query.limit + query.offset - 1
                            ],
                            |row| row.get::<_, i64>(0),
                        )
                        .optional()?
                        .unwrap_or(recent)
                } else {
                    recent
                };
                if floor > from_ms.max(min_last_active_ms) {
                    let page = self.session_rows(query, floor, floor, None)?;
                    if page.len() == query.limit as usize {
                        return Ok(page);
                    }
                }
            }
        }
        self.session_rows(
            query,
            min_last_active_ms,
            query.range.map_or(min_last_active_ms, |_| from_ms),
            None,
        )
    }

    /// Visit visible session groups, optionally ranking the longest
    /// session in the same pass. Like longest_session, metadata can extend an
    /// event span across the date boundary. A hidden cwd hides the candidate
    /// but does not remove other visible projects' usage from the report.
    pub fn session_activity(
        &self,
        range: TimeRange,
        rank_longest: bool,
        mut visit: impl FnMut(&str, Harness, &str, &str, &str, i64),
    ) -> StoreResult<Option<SessionRow>> {
        if range.from_ms >= range.to_ms {
            return Ok(None);
        }
        self.read_snapshot(|| {
            // For a range covering all retained hours, walking each table
            // in primary-key order avoids a secondary lookup per group.
            let all_hours: bool = self.conn.prepare_cached(
                "SELECT NOT EXISTS(SELECT 1 FROM retained_day_bounds WHERE first_ms < ? OR last_ms >= ?)"
            )?.query_row(params![range.from_ms, range.to_ms], |row| row.get(0))?;
            let mut spans = HashMap::<Harness, HashMap<String, (i64, i64)>>::new();
            let mut scan = |source: &str, part: TimeRange, full: bool| -> rusqlite::Result<()> {
                let (start, end, project, bounds) = if full {
                    let bounds = if all_hours {
                        "s.first_ms >= ? AND s.last_ms < ?"
                    } else {
                        "s.hour_ms >= ? AND s.hour_ms < ?"
                    };
                    ("s.first_ms", "s.last_ms", "s.project_key", bounds)
                } else {
                    ("s.ts_ms", "s.ts_ms", "COALESCE(s.project_id, '')", "s.ts_ms >= ? AND s.ts_ms < ?")
                };
                let (metadata, join) = if rank_longest {
                    (", m.started_ms, m.last_active_ms,
                        m.cwd IS NULL OR m.project_id IS NULL OR m.project_id NOT IN
                            (SELECT id FROM projects WHERE hidden)",
                     "LEFT JOIN sessions m USING (harness, session_id)")
                } else {
                    ("", "")
                };
                let sql = format!(
                    "SELECT s.local_date, s.harness, {project}, s.model, s.session_id, {start}, {end}{metadata}
                     FROM {source} s {join}
                     WHERE {bounds}
                       AND {project} NOT IN (SELECT id FROM projects WHERE hidden)"
                );
                let mut stmt = self.conn.prepare_cached(&sql)?;
                let mut rows = stmt.query(params![part.from_ms, part.to_ms])?;
                while let Some(row) = rows.next()? {
                    let harness = read_harness(row, 1)?;
                    let id = row.get_ref(4)?.as_str()?;
                    let last = row.get::<_, i64>(6)?;
                    visit(
                        row.get_ref(0)?.as_str()?, harness, row.get_ref(2)?.as_str()?,
                        row.get_ref(3)?.as_str()?, id, last,
                    );
                    if rank_longest && row.get::<_, bool>(9)? {
                        let first = row.get::<_, i64>(5)?;
                        let first = first.min(row.get::<_, Option<i64>>(7)?.unwrap_or(first));
                        let last = last.max(row.get::<_, Option<i64>>(8)?.unwrap_or(last));
                        let group = spans.entry(harness).or_default();
                        if let Some(span) = group.get_mut(id) {
                            span.0 = span.0.min(first);
                            span.1 = span.1.max(last);
                        } else {
                            group.insert(id.to_owned(), (first, last));
                        }
                    }
                }
                Ok(())
            };
            if all_hours {
                scan("read_session_hours", range, true)?;
                scan("read_session_hours_routes", range, true)?;
            } else {
                for (part, full) in heavy_reads::hour_ranges(range) {
                    if full {
                        scan("read_session_hours", part, true)?;
                        scan("read_session_hours_routes", part, true)?;
                    } else {
                        scan("events", part, false)?;
                    }
                }
            }

            if !rank_longest {
                return Ok(None);
            }
            // Include metadata-only sessions. A duplicate cannot outrank its
            // combined span because it starts no earlier and ends no later.
            let mut stmt = self.conn.prepare_cached(
                "SELECT harness, session_id, started_ms, last_active_ms FROM sessions
                 WHERE last_active_ms >= ? AND last_active_ms < ?
                   AND (cwd IS NULL OR project_id IS NULL OR project_id NOT IN
                         (SELECT id FROM projects WHERE hidden))
                 ORDER BY tokencup_session_duration(last_active_ms, started_ms) DESC,
                          last_active_ms DESC, tokencup_harness_rank(harness), session_id
                 LIMIT 1"
            )?;
            let meta = stmt.query_row(params![range.from_ms, range.to_ms], |row| {
                Ok((read_harness(row, 0)?, row.get::<_, String>(1)?, (row.get(2)?, row.get(3)?)))
            }).optional()?;
            let best = spans.into_iter().flat_map(|(h, group)| {
                group.into_iter().map(move |(id, span)| (h, id, span))
            }).chain(meta).max_by(|(ha, ia, (sa, ea)), (hb, ib, (sb, eb))| {
                ea.saturating_sub(*sa).cmp(&eb.saturating_sub(*sb))
                    .then_with(|| ea.cmp(eb))
                    .then_with(|| hb.cmp(ha))
                    .then_with(|| ib.cmp(ia))
            });
            match best {
                Some((h, id, _)) => self.wrapped_session_usage(range, h, &id),
                None => Ok(None),
            }
        })
    }

    pub fn longest_session(&self, range: TimeRange) -> StoreResult<Option<SessionRow>> {
        if range.from_ms >= range.to_ms {
            return Ok(None);
        }
        self.read_snapshot(|| self.longest_session_snapshot(range))
    }

    pub fn wrapped_session_usage(
        &self,
        range: TimeRange,
        harness: Harness,
        id: &str,
    ) -> StoreResult<Option<SessionRow>> {
        let query = SessionQuery {
            range: Some(range),
            limit: 1,
            ..SessionQuery::default()
        };
        Ok(self
            .session_rows(
                &query,
                i64::MIN,
                range.from_ms,
                Some((harness.as_str(), id)),
            )?
            .pop())
    }

    fn longest_session_snapshot(&self, range: TimeRange) -> StoreResult<Option<SessionRow>> {
        let mut stmt = self
            .conn
            .prepare_cached(include_str!("query_longest_session.sql"))?;
        let best: Option<(String, String)> = stmt
            .query_row(
                named_params! {
                    ":from_ms": range.from_ms,
                    ":to_ms": range.to_ms,
                    ":full_start": heavy_reads::hour_ceiling(range.from_ms),
                    ":full_end": heavy_reads::hour_floor(range.to_ms),
                },
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((harness, id)) = best else {
            return Ok(None);
        };
        let query = SessionQuery {
            range: Some(range),
            limit: 1,
            ..SessionQuery::default()
        };
        Ok(self
            .session_rows(&query, i64::MIN, range.from_ms, Some((&harness, &id)))?
            .pop())
    }

    fn session_rows(
        &self,
        query: &SessionQuery,
        min_last_active_ms: i64,
        candidate_from_ms: i64,
        only: Option<(&str, &str)>,
    ) -> StoreResult<Vec<SessionRow>> {
        // A stored local date differs from UTC by less than a day. Query
        // these candidate dates broadly, then use exact timestamps below.
        const DAY: i64 = 86_400_000;
        let (from_ms, to_ms) = query.range.map_or((i64::MIN, i64::MAX), |range| {
            (range.from_ms, range.to_ms - 1)
        });
        let utc_date = |ts| {
            events::local_time(ts, Utc.fix())
                .ok()
                .map(|t| t.date().to_string())
        };
        let first_date = utc_date(candidate_from_ms.saturating_sub(DAY)).unwrap_or_default();
        let last_date = utc_date(to_ms.saturating_add(DAY)).unwrap_or_else(|| "z".into());
        let mut stmt = self
            .conn
            .prepare_cached(include_str!("query_sessions.sql"))?;
        let project_id = match query.project_id.as_deref() {
            Some(id) => {
                Some(projects::canonical_id(&self.conn, id)?.unwrap_or_else(|| id.to_owned()))
            }
            None => None,
        };
        let rows = stmt.query_map(
            named_params! {
                ":min_last_active_ms": min_last_active_ms,
                ":first_date": first_date,
                ":last_date": last_date,
                ":candidate_from_ms": candidate_from_ms,
                ":from_ms": from_ms,
                ":to_ms": to_ms,
                ":harness": query.harness.map(|h| h.as_str()),
                ":project_id": project_id,
                ":search": query.search.as_deref().unwrap_or_default().to_lowercase(),
                ":limit": query.limit,
                ":offset": query.offset,
                ":only_harness": only.map(|(harness, _)| harness),
                ":only_session": only.map(|(_, id)| id),
                ":target_id": query.session_id.as_deref(),
                ":full_start": heavy_reads::hour_ceiling(from_ms),
                ":full_end": heavy_reads::hour_floor(query.range.map_or(i64::MAX, |range| range.to_ms)),
            },
            read_session,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Remove this tool's session rows that no stored request refers to, in detail or
    /// in a daily rollup, and that the user did not rate. Returns rows removed.
    pub(crate) fn drop_empty_sessions(&mut self, harness: Harness) -> StoreResult<usize> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = tx
            .prepare_cached(
                "DELETE FROM sessions
                 WHERE harness = ?1 AND rating IS NULL
                   AND NOT EXISTS (SELECT 1 FROM events e INDEXED BY events_session
                                   WHERE e.harness = ?1 AND e.session_id = sessions.session_id)
                   AND NOT EXISTS (SELECT 1 FROM rollup_sessions r
                                   WHERE r.harness = ?1 AND r.session_id = sessions.session_id)",
            )?
            .execute([harness.as_str()])?;
        if removed > 0 {
            crate::heavy_reads::refresh(&tx)?;
        }
        tx.commit()?;
        Ok(removed)
    }

    pub(crate) fn write_session(&mut self, session: SessionMeta) -> StoreResult<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let project_ids = projects::ensure_cwds(&tx, &mut self.resolver, session.cwd.as_deref())?;
        let project_id = session
            .cwd
            .as_deref()
            .and_then(|cwd| project_ids.get(cwd))
            .and_then(Option::as_deref);
        tx.prepare_cached(
                "INSERT INTO sessions (harness, session_id, cwd, git_branch, title,
                                       started_ms, last_active_ms, source_path, project_id)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (harness, session_id) DO UPDATE SET
                   history_collected = 1,
                   project_id = CASE WHEN excluded.cwd IS NULL THEN sessions.project_id ELSE excluded.project_id END,
                   cwd = COALESCE(excluded.cwd, sessions.cwd),
                   git_branch = COALESCE(excluded.git_branch, sessions.git_branch),
                   title = COALESCE(excluded.title, sessions.title),
                   started_ms = MIN(sessions.started_ms, excluded.started_ms),
                   last_active_ms = MAX(sessions.last_active_ms, excluded.last_active_ms),
                   source_path = COALESCE(excluded.source_path, sessions.source_path)",
            )?
            .execute(params![
                session.harness.as_str(),
                session.session_id,
                session.cwd,
                session.git_branch,
                session.title,
                session.started_ms,
                session.last_active_ms,
                session.source_path,
                project_id,
            ])?;
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        Ok(())
    }
}

fn read_session(row: &Row<'_>) -> rusqlite::Result<SessionRow> {
    let mut models: Vec<String> = decode_json(row, 19)?;
    for model in &mut models {
        if model.ends_with(']') {
            *model = tokencup_model::ServiceTier::identity(model).into_owned();
        }
    }
    models.sort_unstable();
    models.dedup();
    Ok(SessionRow {
        meta: read_meta(row)?,
        rating: row.get(9)?,
        cost_usd: row.get(10)?,
        tokens: read_tokens(row, 11)?,
        requests: row.get(17)?,
        tool_calls: row.get(18)?,
        models,
        project_name: row.get(20)?,
        busy_ms: row.get(21)?,
        awaiting_user_ms: row.get(22)?,
        imported_from: row.get(23)?,
        estimated_cost_usd: row.get(24)?,
        unpriced_requests: row.get(25)?,
    })
}

pub(crate) fn read_meta(row: &Row<'_>) -> rusqlite::Result<SessionMeta> {
    Ok(SessionMeta {
        harness: read_harness(row, 0)?,
        session_id: row.get(1)?,
        cwd: row.get(2)?,
        git_branch: row.get(3)?,
        title: row.get(4)?,
        started_ms: row.get(5)?,
        last_active_ms: row.get(6)?,
        source_path: row.get(7)?,
        project_id: row.get(8)?,
    })
}
