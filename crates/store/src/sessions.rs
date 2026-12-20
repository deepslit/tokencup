use std::collections::HashMap;

use rusqlite::{
    named_params, params, params_from_iter, OptionalExtension, Row, TransactionBehavior,
};
use tokencup_model::{
    Harness, SessionAgentBreakdown, SessionKind, SessionMeta, SessionQuery, TimeRange, TokenCounts,
};

use crate::{
    decode_json, heavy_reads, projects, read_harness, rollups::read_tokens, Store, StoreResult,
    UsagePeriod,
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
    pub efforts: Vec<String>,
    pub tool_calls: u64,
    pub busy_ms: Option<u64>,
    pub awaiting_user_ms: Option<u64>,
    pub parent_session_id: Option<String>,
    pub parent_call_id: Option<String>,
    pub agent_role: Option<String>,
    pub agent_path: Option<String>,
    pub session_kind: Option<SessionKind>,
    pub child_count: Option<u32>,
    pub own: Option<Box<SessionRow>>,
    pub children: Option<Vec<SessionRow>>,
    pub matched_child_ids: Option<Vec<String>>,
    pub agent_breakdown: Option<Vec<SessionAgentBreakdown>>,
    pub matched_agent_ids: Option<Vec<String>>,
}

/// Pre-aggregated per-project session counts and latest activity produced by
/// `Store::project_activity_fast` in a single primary-key-order streaming pass.
pub struct ProjectActivityFast {
    pub last_active_by_project: HashMap<String, i64>,
    pub harness_sessions: HashMap<(String, Harness), u64>,
    pub model_sessions: HashMap<(String, String), u64>,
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
        let grouping = query.group_by_task == Some(true) && !longest_first;
        let mut parts = Vec::new();
        let mut values = Vec::new();
        let mut add = |range, filter: crate::UsageFilter<'_>| -> StoreResult<()> {
            for (range, full) in heavy_reads::hour_ranges(range) {
                let mut sql = String::from(if full {
                    "SELECT harness, session_id, model, project_id, first_ms, last_ms, requests,
                            tool_calls, cost_usd, input, output, cache_read, cache_write, cache_write_1h, reasoning,
                            estimated_cost_usd, unpriced_requests,
                            CASE WHEN efforts IS NOT NULL THEN efforts ELSE NULL END
                     FROM read_sessions_hours WHERE hour_ms >= ? AND hour_ms < ?"
                } else {
                    "SELECT harness, session_id, model, project_id, ts_ms, ts_ms, 1,
                            tool_calls, cost_usd, input, output, cache_read, cache_write, cache_write_1h, reasoning,
                            CASE WHEN price_source = 2 THEN cost_usd ELSE 0.0 END,
                            COALESCE(price_source, priced) = 0,
                            COALESCE(NULLIF(effort, ''), '')
                     FROM routed_events WHERE ts_ms >= ? AND ts_ms < ?"
                });
                values.extend([range.from_ms.into(), range.to_ms.into()]);
                filter.append(&mut sql, &mut values, &self.conn)?;
                if let Some(id) = query.session_id.as_ref().filter(|_| !grouping) {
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
        let search = query
            .search
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let order = if longest_first {
            "tokencup_session_duration(u.active, u.started) DESC, u.active DESC,
             tokencup_harness_rank(u.harness), u.session_id"
        } else {
            match query.sort.unwrap_or_default() {
                tokencup_model::SessionSort::Time => "u.active DESC, u.harness, u.session_id",
                tokencup_model::SessionSort::Cost => {
                    "COALESCE(u.cost, 0.0) DESC, u.active DESC, u.harness, u.session_id"
                }
                tokencup_model::SessionSort::Duration => {
                    "tokencup_session_duration(u.active, u.started) DESC, u.active DESC, u.harness, u.session_id"
                }
            }
        };
        let eff_search = if grouping {
            String::new()
        } else {
            search.clone()
        };
        let eff_may_match_effort =
            !eff_search.is_empty() && crate::task_groups::is_possible_effort_query(&eff_search);
        let eff_has_agents = !eff_search.is_empty() && self.has_any_event_agents()?;
        let effort_select = if grouping {
            "NULL, NULL"
        } else {
            "CASE
                WHEN COALESCE(pg.requests, 0) > 0
                 AND COALESCE(pg.efforts_csv, '') = ''
                 AND pg.has_null_efforts = 0
                 AND pg.lineage_effort IS NOT NULL AND pg.lineage_effort != ''
                 AND NOT EXISTS (
                    SELECT 1 FROM events x INDEXED BY events_session
                    WHERE (x.harness, x.session_id) = (pg.harness, pg.session_id)
                      AND x.effort IS NOT NULL AND x.effort != ''
                ) THEN pg.lineage_effort
                WHEN COALESCE(pg.requests, 0) > 0
                 AND pg.has_null_efforts != 0
                 AND pg.lineage_effort IS NOT NULL AND pg.lineage_effort != ''
                 AND NOT EXISTS (
                    SELECT 1 FROM events x INDEXED BY events_session
                    WHERE (x.harness, x.session_id) = (pg.harness, pg.session_id)
                      AND x.effort IS NOT NULL AND x.effort != ''
                ) THEN pg.lineage_effort
             END,
             CASE
                WHEN pg.has_null_efforts = 0 THEN pg.efforts_csv
                ELSE (SELECT group_concat(DISTINCT NULLIF(x.effort, '')) FROM events x INDEXED BY events_session
                      WHERE (x.harness, x.session_id) = (pg.harness, pg.session_id)
                        AND x.ts_ms >= ? AND x.ts_ms < ?
                        AND x.effort IS NOT NULL AND x.effort != '')
             END"
        };
        let sql = format!(
            "WITH contributions(harness, session_id, model, project_id, first_ms, last_ms,
                requests, tool_calls, cost_usd, input, output, cache_read, cache_write, cache_write_1h, reasoning,
                estimated_cost_usd, unpriced_requests, efforts) AS ({}),
             matched AS (
                SELECT harness, session_id, MIN(first_ms) AS started, MAX(last_ms) AS active,
                    MAX(project_id) AS project_id, SUM(cost_usd) AS cost,
                    SUM(input) AS input, SUM(output) AS output, SUM(cache_read) AS cache_read,
                    SUM(cache_write) AS cache_write, SUM(cache_write_1h) AS cache_write_1h,
                    SUM(reasoning) AS reasoning, SUM(requests) AS requests, SUM(tool_calls) AS tools,
                    json_group_array(DISTINCT model) AS models,
                    TOTAL(estimated_cost_usd) AS estimated_cost_usd, SUM(unpriced_requests) AS unpriced_requests,
                    MAX(instr(tokencup_lower(model), ?) > 0) AS model_match,
                    group_concat(NULLIF(efforts, '')) AS efforts_csv,
                    MAX(efforts IS NULL) AS has_null_efforts
                FROM contributions GROUP BY harness, session_id HAVING MAX(last_ms) >= ?
             ),
             page AS MATERIALIZED (
                SELECT u.harness, u.session_id, COALESCE(m.cwd, e.cwd) AS cwd,
                       COALESCE(m.git_branch, e.git_branch) AS git_branch,
                       m.title, u.started, u.active, m.source_path, u.project_id, m.rating,
                       COALESCE(u.cost, 0.0) AS cost_usd, u.input, u.output, u.cache_read, u.cache_write,
                       u.cache_write_1h, u.reasoning, u.requests, u.tools, u.models, p.name AS project_name,
                       m.busy_ms, m.awaiting_user_ms, e.history_source, u.estimated_cost_usd, u.unpriced_requests,
                       l.parent_session_id, l.agent_role, l.agent_path, l.session_kind,
                       l.effort AS lineage_effort, l.parent_call_id,
                       u.efforts_csv, u.has_null_efforts
                FROM matched u
                LEFT JOIN sessions m USING (harness, session_id)
                LEFT JOIN session_lineages l USING (harness, session_id)
                LEFT JOIN projects p ON p.id = u.project_id
                LEFT JOIN events e ON e.rowid = (
                    SELECT a.rowid FROM events a INDEXED BY events_session
                    WHERE a.harness = u.harness AND a.session_id = u.session_id AND a.ts_ms = u.active
                    ORDER BY a.rowid DESC LIMIT 1
                )
                WHERE (? = '' OR u.model_match
                  OR instr(tokencup_lower(u.session_id), ?) > 0
                  OR instr(tokencup_lower(COALESCE(l.agent_role, '')), ?) > 0
                  OR instr(tokencup_lower(COALESCE(l.agent_path, '')), ?) > 0
                  OR instr(tokencup_lower(COALESCE(l.session_kind, '')), ?) > 0
                  OR instr(tokencup_lower(COALESCE(m.title, '')), ?) > 0
                  OR instr(tokencup_lower(COALESCE(m.cwd, e.cwd, '')), ?) > 0
                  OR instr(tokencup_lower(COALESCE(m.git_branch, e.git_branch, '')), ?) > 0
                  OR instr(tokencup_lower(COALESCE(p.name, '')), ?) > 0
                  OR (? != 0 AND (
                      (u.has_null_efforts = 0 AND u.efforts_csv IS NOT NULL
                       AND instr(lower(u.efforts_csv), ?) > 0)
                      OR (u.has_null_efforts != 0 AND EXISTS (
                          SELECT 1 FROM events x INDEXED BY events_session
                          WHERE (x.harness, x.session_id) = (u.harness, u.session_id)
                            AND x.ts_ms >= ? AND x.ts_ms < ?
                            AND x.effort IS NOT NULL AND x.effort != ''
                            AND instr(lower(x.effort), ?) > 0
                      ))
                      OR (l.effort IS NOT NULL AND l.effort != ''
                          AND instr(lower(l.effort), ?) > 0
                          AND NOT EXISTS (
                              SELECT 1 FROM events x INDEXED BY events_session
                              WHERE (x.harness, x.session_id) = (u.harness, u.session_id)
                                AND x.effort IS NOT NULL AND x.effort != ''
                          ))
                  ))
                  OR (? != 0 AND EXISTS (
                      SELECT 1 FROM event_agents ea
                      JOIN events x ON x.id = ea.event_id
                      WHERE ea.harness = u.harness AND ea.session_id = u.session_id
                        AND x.ts_ms >= ? AND x.ts_ms < ?
                        AND (instr(tokencup_lower(ea.agent_id), ?) > 0
                             OR instr(tokencup_lower(COALESCE(ea.agent_role, '')), ?) > 0
                             OR instr(tokencup_lower(COALESCE(ea.agent_path, '')), ?) > 0)
                  )))
                ORDER BY {order} LIMIT ? OFFSET ?
             )
             SELECT pg.harness, pg.session_id, pg.cwd, pg.git_branch,
                    pg.title, pg.started, pg.active, pg.source_path, pg.project_id, pg.rating,
                    pg.cost_usd, pg.input, pg.output, pg.cache_read, pg.cache_write,
                    pg.cache_write_1h, pg.reasoning, pg.requests, pg.tools, pg.models, pg.project_name,
                    pg.busy_ms, pg.awaiting_user_ms, pg.history_source, pg.estimated_cost_usd, pg.unpriced_requests,
                    pg.parent_session_id, pg.agent_role, pg.agent_path, pg.session_kind,
                    {effort_select},
                    pg.parent_call_id
             FROM page pg",
            parts.join(" UNION ALL "),
        );
        let eff_min = if grouping {
            i64::MIN
        } else {
            min_last_active_ms
        };
        let eff_limit = if grouping {
            i64::MAX
        } else {
            i64::from(query.limit)
        };
        let eff_offset = if grouping { 0 } else { i64::from(query.offset) };
        values.extend([
            eff_search.clone().into(),
            eff_min.into(),
            eff_search.clone().into(),
            eff_search.clone().into(),
            eff_search.clone().into(),
            eff_search.clone().into(),
            eff_search.clone().into(),
            eff_search.clone().into(),
            eff_search.clone().into(),
            eff_search.clone().into(),
            eff_search.clone().into(),
            i32::from(eff_may_match_effort).into(),
            eff_search.clone().into(),
            range.from_ms.into(),
            range.to_ms.into(),
            eff_search.clone().into(),
            eff_search.clone().into(),
            i32::from(eff_has_agents).into(),
            range.from_ms.into(),
            range.to_ms.into(),
            eff_search.clone().into(),
            eff_search.clone().into(),
            eff_search.into(),
            eff_limit.into(),
            eff_offset.into(),
        ]);
        if !grouping {
            values.extend([range.from_ms.into(), range.to_ms.into()]);
        }
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows: Vec<SessionRow> = stmt
            .query_map(params_from_iter(values), read_session)?
            .collect::<rusqlite::Result<_>>()?;
        if grouping {
            let canonical_proj = match query.project_id.as_deref() {
                Some(id) => {
                    Some(projects::canonical_id(&self.conn, id)?.unwrap_or_else(|| id.to_owned()))
                }
                None => None,
            };
            let candidates = rows
                .into_iter()
                .map(|row| crate::task_groups::CandidateNode {
                    row,
                    active_in_range: true,
                    extra_search_match: false,
                })
                .collect();
            return self.finish_grouped_sessions(
                candidates,
                query,
                canonical_proj.as_deref(),
                &search,
                (range.from_ms, range.to_ms.saturating_sub(1)),
                min_last_active_ms,
                Some((periods, prefixes, scope)),
            );
        }
        if !longest_first {
            self.hydrate_agent_breakdowns_for_rows(
                &mut rows,
                range.from_ms,
                range.to_ms.saturating_sub(1),
                &search,
                Some((periods, prefixes, scope)),
            )?;
        }
        Ok(rows)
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
        if let Some(page) = self.try_ranked_page(query, min_last_active_ms)? {
            return Ok(page);
        }
        if query.group_by_task == Some(true) {
            return self.sessions_grouped(query, min_last_active_ms);
        }
        if matches!(
            query.sort,
            Some(tokencup_model::SessionSort::Cost | tokencup_model::SessionSort::Duration)
        ) {
            return self.sessions_raw_sorted(query, min_last_active_ms);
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
                None,
            );
        }
        let search_trimmed = query.search.as_deref().unwrap_or_default().trim();
        if !search_trimmed.is_empty() {
            if let Some(rows) =
                self.try_sessions_raw_search_fast(query, min_last_active_ms, search_trimmed)?
            {
                return Ok(rows);
            }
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
                // days. Seek to the Nth session via sessions_last_active or
                // sessions_project_active. This is only a candidate floor:
                // include ties and event-only sessions, and fall back if
                // filtering leaves a short page.
                let recent = latest.min(to_ms).saturating_sub(2 * 86_400_000);
                let base_floor = from_ms.max(min_last_active_ms);
                let floor = if search_trimmed.is_empty()
                    && latest <= to_ms
                    && query.harness.is_none()
                {
                    if let Some(raw_pid) = query.project_id.as_deref() {
                        let pid = projects::canonical_id(&self.conn, raw_pid)?
                            .unwrap_or_else(|| raw_pid.to_owned());
                        if pid != crate::UNKNOWN_PROJECT {
                            self.conn
                                .prepare_cached(
                                    "SELECT last_active_ms FROM sessions INDEXED BY sessions_project_active
                                     WHERE project_id = ?1 AND last_active_ms BETWEEN ?2 AND ?3
                                     ORDER BY last_active_ms DESC LIMIT 1 OFFSET ?4",
                                )?
                                .query_row(
                                    params![pid, base_floor, to_ms, query.limit + query.offset - 1],
                                    |row| row.get::<_, i64>(0),
                                )
                                .optional()?
                                .unwrap_or(recent)
                        } else {
                            recent
                        }
                    } else {
                        self.activity_at_offset(base_floor, to_ms, query.limit + query.offset - 1)?
                            .unwrap_or(recent)
                    }
                } else {
                    recent
                };
                if floor > base_floor {
                    let page = self.session_rows(query, floor, floor, None, None)?;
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
            None,
        )
    }

    fn activity_at_offset(&self, from: i64, to: i64, offset: u32) -> StoreResult<Option<i64>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT last_active_ms FROM sessions
             WHERE last_active_ms BETWEEN ? AND ?
             ORDER BY last_active_ms DESC LIMIT 1 OFFSET ?",
            )?
            .query_row(params![from, to, offset], |row| row.get(0))
            .optional()?)
    }

    /// Model substrings often cover almost every session. Try an indexed slice before
    /// building a database-wide set of matching IDs. The activity cutoff only limits
    /// *candidates*: all predicates and amounts still use the requested range.
    pub(crate) fn try_recent_raw_page(
        &self,
        query: &SessionQuery,
        min_last_active_ms: i64,
        (from_ms, to_ms): (i64, i64),
    ) -> StoreResult<Option<Vec<SessionRow>>> {
        let wanted = query.offset.saturating_add(query.limit);
        if !(1..=500).contains(&wanted) || query.harness.is_some() || query.project_id.is_some() {
            return Ok(None);
        }
        let base = from_ms.max(min_last_active_ms);
        let cutoff = self.activity_at_offset(base, to_ms, 2 * wanted - 1)?;
        let Some(floor) = cutoff.filter(|v| *v > base) else {
            return Ok(None);
        };
        // Include ties, events without session metadata, and sessions with a newer
        // timestamp outside the range. A short page proves nothing about older hits.
        let page = self.session_rows(query, floor, floor, None, None)?;
        Ok((page.len() == query.limit as usize).then_some(page))
    }

    /// Streaming primary-key-order session count & last-activity aggregation for
    /// `projects()` and `project()` when rollups have complete retained detail.
    /// Avoids allocating `HashSet<String>` of all session IDs across all buckets and
    /// avoids scanning unrelated projects when `project_id` is specified.
    pub fn project_activity_fast(
        &self,
        range: TimeRange,
        first_date: &str,
        last_date: &str,
        project_id: Option<&str>,
        include_hidden: bool,
    ) -> StoreResult<Option<ProjectActivityFast>> {
        if range.from_ms >= range.to_ms || self.has_legacy_session_hours()? {
            return Ok(None);
        }
        if project_id == Some(crate::UNKNOWN_PROJECT) {
            return Ok(None);
        }
        let all_hours: bool = self
            .conn
            .prepare_cached(
                "SELECT NOT EXISTS(SELECT 1 FROM retained_day_bounds WHERE first_ms < ? OR last_ms >= ?)",
            )?
            .query_row(params![range.from_ms, range.to_ms], |row| row.get(0))?;
        if project_id.is_none() && !all_hours {
            return Ok(None);
        }

        let mut hidden_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        if !include_hidden {
            let mut h_stmt = self
                .conn
                .prepare_cached("SELECT id FROM projects WHERE hidden")?;
            for id in h_stmt.query_map([], |r| r.get::<_, String>(0))? {
                hidden_ids.insert(id?);
            }
        }

        let canonical_pid = match project_id {
            Some(id) => {
                Some(projects::canonical_id(&self.conn, id)?.unwrap_or_else(|| id.to_owned()))
            }
            None => None,
        };

        let mut proj_ids: Vec<String> = Vec::new();
        let mut proj_map: HashMap<String, usize> = HashMap::new();
        let mut model_ids: Vec<String> = Vec::new();
        let mut model_map: HashMap<String, usize> = HashMap::new();

        let mut proj_last_active: Vec<i64> = Vec::new();
        let mut proj_harness_sessions: HashMap<(usize, Harness), u64> = HashMap::new();
        let mut proj_model_sessions: HashMap<(usize, usize), u64> = HashMap::new();

        let mut prev_harness: Option<Harness> = None;
        let mut prev_sid = String::new();
        let mut seen_projs: Vec<usize> = Vec::new();
        let mut seen_models: Vec<(usize, usize)> = Vec::new();

        let flush_session =
            |harness: Option<Harness>,
             seen_projs: &mut Vec<usize>,
             seen_models: &mut Vec<(usize, usize)>,
             proj_harness_sessions: &mut HashMap<(usize, Harness), u64>,
             proj_model_sessions: &mut HashMap<(usize, usize), u64>| {
                if let Some(h) = harness {
                    for &pi in seen_projs.iter() {
                        *proj_harness_sessions.entry((pi, h)).or_default() += 1;
                    }
                    for &(pi, mi) in seen_models.iter() {
                        *proj_model_sessions.entry((pi, mi)).or_default() += 1;
                    }
                }
                seen_projs.clear();
                seen_models.clear();
            };

        let mut process_row = |row: &Row<'_>| -> rusqlite::Result<()> {
            let proj_key = row.get_ref(2)?.as_str()?;
            if proj_key.is_empty() || (!hidden_ids.is_empty() && hidden_ids.contains(proj_key)) {
                return Ok(());
            }
            let harness = read_harness(row, 0)?;
            let sid = row.get_ref(1)?.as_str()?;
            let raw_model = row.get_ref(3)?.as_str()?;
            let last_ms: i64 = row.get(4)?;

            if prev_harness != Some(harness) || prev_sid != sid {
                flush_session(
                    prev_harness,
                    &mut seen_projs,
                    &mut seen_models,
                    &mut proj_harness_sessions,
                    &mut proj_model_sessions,
                );
                prev_harness = Some(harness);
                prev_sid.clear();
                prev_sid.push_str(sid);
            }

            let pi = if let Some(&idx) = proj_map.get(proj_key) {
                idx
            } else {
                let idx = proj_ids.len();
                proj_ids.push(proj_key.to_owned());
                proj_map.insert(proj_key.to_owned(), idx);
                proj_last_active.push(last_ms);
                idx
            };
            if last_ms > proj_last_active[pi] {
                proj_last_active[pi] = last_ms;
            }
            if !seen_projs.contains(&pi) {
                seen_projs.push(pi);
            }

            let base_model = if raw_model.ends_with(']') {
                tokencup_model::ServiceTier::identity(raw_model)
            } else {
                std::borrow::Cow::Borrowed(raw_model)
            };
            let mi = if let Some(&idx) = model_map.get(base_model.as_ref()) {
                idx
            } else {
                let idx = model_ids.len();
                let owned = base_model.into_owned();
                model_ids.push(owned.clone());
                model_map.insert(owned, idx);
                idx
            };
            let pm = (pi, mi);
            if !seen_models.contains(&pm) {
                seen_models.push(pm);
            }
            Ok(())
        };

        if let Some(pid) = canonical_pid.as_deref() {
            let mut stmt = self.conn.prepare_cached(
                "WITH proj_sids(harness, session_id) AS (
                     SELECT harness, session_id FROM sessions INDEXED BY sessions_project_active
                     WHERE project_id = :project_id
                     UNION
                     SELECT s.harness, s.session_id
                     FROM daily_rollups b
                     JOIN rollup_sessions s USING (local_date, harness, cwd, model)
                     WHERE b.local_date BETWEEN :first_date AND :last_date
                       AND b.project_id = :project_id
                 )
                 SELECT s.harness, s.session_id, s.project_key, s.model, s.last_ms
                 FROM proj_sids t
                 CROSS JOIN read_session_hours_routes s
                   ON s.harness = t.harness AND s.session_id = t.session_id
                 WHERE s.project_key = :project_id
                   AND s.first_ms >= :from_ms AND s.last_ms < :to_ms",
            )?;
            let mut rows = stmt.query(named_params! {
                ":project_id": pid,
                ":first_date": first_date,
                ":last_date": last_date,
                ":from_ms": range.from_ms,
                ":to_ms": range.to_ms,
            })?;
            while let Some(row) = rows.next()? {
                process_row(row)?;
            }
        } else {
            let mut stmt = self.conn.prepare_cached(
                "SELECT harness, session_id, project_key, model, last_ms
                 FROM read_session_hours_routes NOT INDEXED
                 WHERE first_ms >= ?1 AND last_ms < ?2",
            )?;
            let mut rows = stmt.query(params![range.from_ms, range.to_ms])?;
            while let Some(row) = rows.next()? {
                process_row(row)?;
            }
        }

        flush_session(
            prev_harness,
            &mut seen_projs,
            &mut seen_models,
            &mut proj_harness_sessions,
            &mut proj_model_sessions,
        );

        let mut last_active_by_project = HashMap::with_capacity(proj_ids.len());
        for (idx, pid) in proj_ids.iter().enumerate() {
            last_active_by_project.insert(pid.clone(), proj_last_active[idx]);
        }
        let mut harness_sessions = HashMap::with_capacity(proj_harness_sessions.len());
        for ((pi, h), count) in proj_harness_sessions {
            harness_sessions.insert((proj_ids[pi].clone(), h), count);
        }
        let mut model_sessions = HashMap::with_capacity(proj_model_sessions.len());
        for ((pi, mi), count) in proj_model_sessions {
            model_sessions.insert((proj_ids[pi].clone(), model_ids[mi].clone()), count);
        }

        Ok(Some(ProjectActivityFast {
            last_active_by_project,
            harness_sessions,
            model_sessions,
        }))
    }

    /// Return `(local_date, first_ms, last_ms)` for every stored day overlapping `range`.
    pub fn retained_day_bounds_in_range(
        &self,
        range: TimeRange,
    ) -> StoreResult<Vec<(String, i64, i64)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT local_date, first_ms, last_ms FROM retained_day_bounds
             WHERE first_ms < ? AND last_ms >= ?",
        )?;
        let rows = stmt.query_map(params![range.to_ms, range.from_ms], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // For broad reads a single primary-key walk beats per-session probes.
    // Keep indexed lookups for windows touching under 1/8 of retained dates.
    pub(crate) fn broad_session_range(&self, range: TimeRange) -> StoreResult<bool> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT COUNT(*) <= 8 * COUNT(*) FILTER (WHERE first_ms < ?2 AND last_ms >= ?1)
             FROM retained_day_bounds",
            )?
            .query_row(params![range.from_ms, range.to_ms], |r| r.get(0))?)
    }

    fn merge_session_metadata(
        &self,
        range: TimeRange,
        spans: &mut HashMap<Harness, HashMap<String, (i64, i64)>>,
    ) -> StoreResult<()> {
        // Sessions with in-range usage may have metadata outside the range.
        // A hidden cwd disqualifies a span even when its events were visible.
        let mut stmt = self.conn.prepare_cached(
            "SELECT harness, session_id, started_ms, last_active_ms,
                    cwd IS NOT NULL AND project_id IS NOT NULL AND project_id IN
                        (SELECT id FROM projects WHERE hidden)
             FROM sessions",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let group = spans.entry(read_harness(row, 0)?).or_default();
            let id = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
            if row.get::<_, bool>(4)? {
                group.remove(id);
                continue;
            }
            let first: i64 = row.get(2)?;
            let last: i64 = row.get(3)?;
            if let Some(span) = group.get_mut(id) {
                span.0 = span.0.min(first);
                span.1 = span.1.max(last);
            } else if (range.from_ms..range.to_ms).contains(&last) {
                group.insert(id.to_owned(), (first, last));
            }
        }
        Ok(())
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
            // A partial report benefits from indexed metadata probes. Only a
            // complete report should visit the entire sessions table.
            let batch_meta = rank_longest && all_hours;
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
                let (metadata, join) = if rank_longest && !batch_meta {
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
                    if rank_longest && (batch_meta || row.get::<_, bool>(9)?) {
                        let first = row.get::<_, i64>(5)?;
                        let (first, last) = if batch_meta { (first, last) } else {
                            (first.min(row.get::<_, Option<i64>>(7)?.unwrap_or(first)),
                             last.max(row.get::<_, Option<i64>>(8)?.unwrap_or(last)))
                        };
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
            let meta = if batch_meta {
                self.merge_session_metadata(range, &mut spans)?;
                None
            } else {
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
                stmt.query_row(params![range.from_ms, range.to_ms], |row| {
                    Ok((read_harness(row, 0)?, row.get::<_, String>(1)?, (row.get(2)?, row.get(3)?)))
                }).optional()?
            };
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
                None,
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
            .session_rows(&query, i64::MIN, range.from_ms, Some((&harness, &id)), None)?
            .pop())
    }

    pub(crate) fn has_legacy_session_hours(&self) -> StoreResult<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM read_session_hours)")?
            .query_row([], |r| r.get(0))?)
    }

    pub(crate) fn has_any_imported_events(&self) -> StoreResult<bool> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM events INDEXED BY events_imported_session WHERE imported = 1)",
            )?
            .query_row([], |r| r.get(0))?)
    }

    pub(crate) fn session_rows(
        &self,
        query: &SessionQuery,
        min_last_active_ms: i64,
        candidate_from_ms: i64,
        only: Option<(&str, &str)>,
        seed_keys_json: Option<&str>,
    ) -> StoreResult<Vec<SessionRow>> {
        let (from_ms, to_ms) = query.range.map_or((i64::MIN, i64::MAX), |range| {
            (range.from_ms, range.to_ms - 1)
        });
        let full_start = if query.range.is_some() {
            heavy_reads::hour_ceiling(from_ms)
        } else {
            i64::MIN
        };
        let full_end = query
            .range
            .map_or(i64::MAX, |range| heavy_reads::hour_floor(range.to_ms));
        let cand_floor_hour = if candidate_from_ms == i64::MIN {
            i64::MIN
        } else {
            heavy_reads::hour_floor(candidate_from_ms).max(full_start)
        };
        let has_edge_hours = query
            .range
            .is_some_and(|range| range.from_ms < full_start || range.to_ms > full_end);
        let has_legacy_hours = self.has_legacy_session_hours()?;
        let has_any_imported = self.has_any_imported_events()?;
        let mut stmt = self
            .conn
            .prepare_cached(include_str!("query_sessions.sql"))?;
        let project_id = match query.project_id.as_deref() {
            Some(id) => {
                Some(projects::canonical_id(&self.conn, id)?.unwrap_or_else(|| id.to_owned()))
            }
            None => None,
        };
        let concrete_project_id = project_id
            .as_deref()
            .filter(|p| *p != crate::UNKNOWN_PROJECT);
        let search_lc = query
            .search
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let search_matches_any_model =
            !search_lc.is_empty() && self.search_matches_any_model(&search_lc)?;
        let search_may_match_effort =
            !search_lc.is_empty() && crate::task_groups::is_possible_effort_query(&search_lc);
        let has_event_agents = !search_lc.is_empty() && self.has_any_event_agents()?;
        let rows = stmt.query_map(
            named_params! {
                ":min_last_active_ms": min_last_active_ms,
                ":candidate_from_ms": candidate_from_ms,
                ":cand_floor_hour": cand_floor_hour,
                ":from_ms": from_ms,
                ":to_ms": to_ms,
                ":harness": query.harness.map(|h| h.as_str()),
                ":project_id": project_id,
                ":concrete_project_id": concrete_project_id,
                ":search": search_lc,
                ":search_matches_any_model": i32::from(search_matches_any_model),
                ":search_may_match_effort": i32::from(search_may_match_effort),
                ":has_event_agents": i32::from(has_event_agents),
                ":has_legacy_hours": i32::from(has_legacy_hours),
                ":has_any_imported": i32::from(has_any_imported),
                ":has_edge_hours": i32::from(has_edge_hours),
                ":limit": query.limit,
                ":offset": query.offset,
                ":only_harness": only.map(|(harness, _)| harness),
                ":only_session": only.map(|(_, id)| id),
                ":seed_keys_json": seed_keys_json,
                ":target_id": query.session_id.as_deref(),
                ":full_start": full_start,
                ":full_end": full_end,
            },
            read_session,
        )?;
        let mut out: Vec<SessionRow> = rows.collect::<rusqlite::Result<_>>()?;
        if only.is_none() {
            self.hydrate_agent_breakdowns_for_rows(&mut out, from_ms, to_ms, &search_lc, None)?;
        }
        Ok(out)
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
        write_session_conn(&tx, &project_ids, session)?;
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        Ok(())
    }
}

pub(crate) fn write_session_conn(
    tx: &rusqlite::Connection,
    project_ids: &HashMap<String, Option<String>>,
    session: SessionMeta,
) -> StoreResult<()> {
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
    Ok(())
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
    let meta = read_meta(row)?;
    let parent_session_id = row
        .get::<_, Option<String>>(26)?
        .filter(|p| !p.is_empty() && p != &meta.session_id);
    let session_kind = row
        .get::<_, Option<String>>(29)?
        .as_deref()
        .and_then(SessionKind::parse);
    let legacy_lineage_effort = row
        .get::<_, Option<String>>(30)?
        .filter(|s| !s.trim().is_empty());
    let mut efforts: Vec<String> = match row.get::<_, Option<String>>(31)? {
        Some(raw) if raw.starts_with('[') => serde_json::from_str::<Vec<String>>(&raw)
            .unwrap_or_default()
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .collect(),
        Some(raw) => raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        None => Vec::new(),
    };
    if efforts.is_empty() {
        if let Some(eff_csv) = legacy_lineage_effort {
            for part in eff_csv.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                efforts.push(part.to_owned());
            }
        }
    }
    efforts.sort_unstable();
    efforts.dedup();
    let parent_call_id = row
        .get::<_, Option<String>>(32)?
        .filter(|s| !s.trim().is_empty());
    Ok(SessionRow {
        meta,
        rating: row.get(9)?,
        cost_usd: row.get(10)?,
        tokens: read_tokens(row, 11)?,
        requests: row.get(17)?,
        tool_calls: row.get(18)?,
        models,
        efforts,
        project_name: row.get(20)?,
        busy_ms: row.get(21)?,
        awaiting_user_ms: row.get(22)?,
        imported_from: row.get(23)?,
        estimated_cost_usd: row.get(24)?,
        unpriced_requests: row.get(25)?,
        parent_session_id,
        parent_call_id,
        agent_role: row.get(27)?,
        agent_path: row.get(28)?,
        session_kind,
        child_count: None,
        own: None,
        children: None,
        matched_child_ids: None,
        agent_breakdown: None,
        matched_agent_ids: None,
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
