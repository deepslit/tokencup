//! Rank on the columns needed for a page. Only read titles, paths, model
//! lists, token counts and pricing provenance for the selected subtrees.
use super::{build_task_forest, sort_session_rows, task_edges, TaskLink};
use crate::{heavy_reads, read_harness, SessionRow, Store, StoreResult};
use rusqlite::params;
use std::collections::HashMap;
use tokencup_model::{Harness, SessionQuery, SessionSort, TimeRange};

#[derive(Clone, Copy)]
struct Span {
    first: i64,
    last: i64,
    cost: f64,
}

struct Rank {
    harness: Harness,
    id: String,
    span: Span,
    project: Option<String>,
    parent: Option<String>,
    call: Option<String>,
}

impl Store {
    pub(crate) fn try_ranked_page(
        &self,
        query: &SessionQuery,
        floor: i64,
    ) -> StoreResult<Option<Vec<SessionRow>>> {
        let sort = query.sort.unwrap_or_default();
        if sort == SessionSort::Time
            || query.limit > 500
            || query.project_id.is_some()
            || query.session_id.is_some()
            || query
                .search
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
        {
            return Ok(None);
        }
        let range = query.range.unwrap_or(TimeRange {
            from_ms: i64::MIN,
            to_ms: i64::MAX,
        });
        let grouped = query.group_by_task == Some(true);
        self.read_snapshot(|| {
            // Hidden projects and pre-route databases have additional attribution
            // rules. Let the general query handle those, including mixed hours.
            if self.has_legacy_session_hours()?
                || self
                    .conn
                    .prepare_cached("SELECT 1 FROM projects WHERE hidden LIMIT 1")?
                    .exists([])?
            {
                return Ok(None);
            }
            let start = heavy_reads::hour_ceiling(range.from_ms);
            let end = heavy_reads::hour_floor(range.to_ms);
            if start >= end {
                return Ok(None);
            }
            // Avoid a metadata scan for sparse windows on long histories.
            if query.range.is_some() && !self.broad_session_range(range)? {
                return Ok(None);
            }
            let mut ranks = self.session_ranks(query, range, start, end, grouped)?;
            let claims = if grouped && ranks.iter().any(|r| r.call.is_some()) {
                self.load_spawn_claims()?
            } else {
                HashMap::new()
            };
            let (mut roots, children) = if grouped {
                let links: Vec<_> = ranks
                    .iter()
                    .map(|r| TaskLink {
                        harness: r.harness,
                        session_id: &r.id,
                        project_id: r.project.as_deref(),
                        started_ms: r.span.first,
                        parent_session_id: r.parent.as_deref(),
                        parent_call_id: r.call.as_deref(),
                    })
                    .collect();
                // Missing parents may be inactive ancestors outside the range.
                // Only the complete loader resolves their project and ancestry.
                let (roots, children) = task_edges(&links, &claims);
                if roots.iter().any(|&i| ranks[i].parent.is_some()) {
                    return Ok(None);
                }
                (roots, children)
            } else {
                ((0..ranks.len()).collect(), Vec::new())
            };

            let mut totals: Vec<_> = ranks.iter().map(|r| r.span).collect();
            if grouped {
                // Aggregate bottom-up, summing siblings in display order.
                let mut order = roots.clone();
                let mut at = 0;
                while at < order.len() {
                    order.extend_from_slice(&children[order[at]]);
                    at += 1;
                }
                for i in order.into_iter().rev() {
                    for &child in &children[i] {
                        let child = totals[child];
                        let parent = &mut totals[i];
                        parent.first = parent.first.min(child.first);
                        parent.last = parent.last.max(child.last);
                        parent.cost += child.cost;
                    }
                }
            }
            roots.retain(|&i| totals[i].last >= floor);
            let offset = query.offset as usize;
            if offset >= roots.len() {
                return Ok(Some(Vec::new()));
            }
            let cmp = |&a: &usize, &b: &usize| {
                let span = |s: Span| s.last.saturating_sub(s.first).max(0);
                let primary = if sort == SessionSort::Cost {
                    totals[b].cost.total_cmp(&totals[a].cost)
                } else {
                    span(totals[b]).cmp(&span(totals[a]))
                };
                primary
                    .then_with(|| totals[b].last.cmp(&totals[a].last))
                    .then_with(|| ranks[a].harness.as_str().cmp(ranks[b].harness.as_str()))
                    .then_with(|| ranks[a].id.cmp(&ranks[b].id))
            };
            let wanted = offset.saturating_add(query.limit as usize);
            if roots.len() > wanted {
                roots.select_nth_unstable_by(wanted, cmp);
                roots.truncate(wanted);
            }
            if offset > 0 {
                roots.select_nth_unstable_by(offset, cmp);
            }
            let mut page = roots.split_off(offset);
            if grouped {
                let mut at = 0;
                while at < page.len() {
                    page.extend_from_slice(&children[page[at]]);
                    at += 1;
                }
            }
            let keys: Vec<_> = page
                .iter()
                .map(|&i| (ranks[i].harness, std::mem::take(&mut ranks[i].id)))
                .collect();
            let bounds = (range.from_ms, range.to_ms - 1);
            let mut nodes = self.load_candidates_for_keys(
                &keys,
                None,
                bounds,
                (start, end),
                query.range.is_some(),
                false,
            )?;
            if nodes.len() != keys.len() || nodes.iter().any(|node| !node.active_in_range) {
                return Ok(None);
            }
            // Use exactly the SQL sums used for ranking, even if the page
            // reader streamed several models in a different order.
            let costs: HashMap<_, _> = keys
                .iter()
                .zip(&page)
                .map(|((h, id), &i)| ((*h, id.as_str()), ranks[i].span.cost))
                .collect();
            for node in &mut nodes {
                let Some(cost) =
                    costs.get(&(node.row.meta.harness, node.row.meta.session_id.as_str()))
                else {
                    return Ok(None);
                };
                node.row.cost_usd = *cost;
            }
            let mut rows = if grouped {
                build_task_forest(nodes, &claims)
            } else {
                nodes.into_iter().map(|n| n.row).collect()
            };
            sort_session_rows(&mut rows, sort);
            self.populate_models_and_hydrate(
                &mut rows, bounds.0, bounds.1, start, end, "", None, false,
            )?;
            Ok(Some(rows))
        })
    }

    fn session_ranks(
        &self,
        query: &SessionQuery,
        range: TimeRange,
        start: i64,
        end: i64,
        grouped: bool,
    ) -> StoreResult<Vec<Rank>> {
        // Both streams use the same primary-key order. Merge rather than
        // materializing a union and joining all of its keys back to usage.
        let h = query.harness.map(Harness::as_str);
        let all_hours = !self
            .conn
            .prepare_cached(
                "SELECT 1 FROM retained_day_bounds WHERE first_ms < ? OR last_ms >= ? LIMIT 1",
            )?
            .exists(params![start, end])?;
        let (sql, args) = if all_hours {
            // A primary-key scan streams GROUP BY without a temporary sort.
            // Keep the timestamp check even when the day bounds cover all data.
            ("SELECT harness, session_id, MIN(first_ms), MAX(last_ms), SUM(cost_usd), MAX(NULLIF(project_key, ''))
             FROM read_session_hours_routes WHERE first_ms >= ?1 AND last_ms < ?2
             AND (?3 IS NULL OR harness = ?3) GROUP BY harness, session_id ORDER BY harness, session_id",
             params![start,end,h])
        } else {
            // Partial hours are disjoint from the hourly rows and each other.
            ("WITH activity AS (
                 SELECT harness, session_id, first_ms, last_ms, cost_usd, NULLIF(project_key, '') AS project_id
                 FROM read_session_hours_routes WHERE hour_ms >= ?1 AND hour_ms < ?2
                 UNION ALL
                 SELECT harness, session_id, ts_ms, ts_ms, COALESCE(cost_usd, 0.0), project_id
                 FROM events WHERE ts_ms >= ?4 AND ts_ms < ?1
                 UNION ALL
                 SELECT harness, session_id, ts_ms, ts_ms, COALESCE(cost_usd, 0.0), project_id
                 FROM events WHERE ts_ms >= ?2 AND ts_ms < ?5
             ) SELECT harness, session_id, MIN(first_ms), MAX(last_ms), SUM(cost_usd), MAX(project_id)
               FROM activity WHERE ?3 IS NULL OR harness = ?3
               GROUP BY harness, session_id ORDER BY harness, session_id",
             params![start,end,h,range.from_ms,range.to_ms])
        };
        let mut usage = self.conn.prepare_cached(sql)?;
        let mut meta = self.conn.prepare_cached(
            "SELECT harness, session_id, started_ms, last_active_ms, cwd IS NOT NULL, project_id
             FROM sessions WHERE ?1 IS NULL OR harness = ?1 ORDER BY harness, session_id",
        )?;
        let mut u = usage.query(args)?;
        let mut m = meta.query([h])?;
        let mut out = Vec::new();
        let mut event = u.next()?;
        let mut session = m.next()?;
        while event.is_some() || session.is_some() {
            fn key<'a>(row: &'a rusqlite::Row<'_>) -> rusqlite::Result<(&'a str, &'a str)> {
                Ok((row.get_ref(0)?.as_str()?, row.get_ref(1)?.as_str()?))
            }
            let (use_event, use_meta) = match (event, session) {
                (Some(e), Some(s)) => {
                    let cmp = key(e)?.cmp(&key(s)?);
                    (!cmp.is_gt(), !cmp.is_lt())
                }
                _ => (event.is_some(), session.is_some()),
            };
            let e = event.filter(|_| use_event);
            let s = session.filter(|_| use_meta);
            if let Some(row) = e.or(s) {
                let mut span = Span {
                    first: row.get(2)?,
                    last: row.get(3)?,
                    cost: 0.0,
                };
                if let Some(usage) = e {
                    span.cost = usage.get(4)?;
                    if let Some(meta) = s.filter(|_| query.range.is_none()) {
                        span.first = span.first.min(meta.get(2)?);
                        span.last = span.last.max(meta.get(3)?);
                    }
                }
                if e.is_some() || (span.last >= range.from_ms && span.last < range.to_ms) {
                    let project = if grouped {
                        match s {
                            Some(meta) if meta.get::<_, bool>(4)? => meta.get(5)?,
                            _ => e.map(|r| r.get(5)).transpose()?.flatten(),
                        }
                    } else {
                        None
                    };
                    out.push(Rank {
                        harness: read_harness(row, 0)?,
                        id: row.get(1)?,
                        span,
                        project,
                        parent: None,
                        call: None,
                    });
                }
            }
            if use_event {
                event = u.next()?;
            }
            if use_meta {
                session = m.next()?;
            }
        }
        if grouped {
            let mut stmt = self.conn.prepare_cached(
                "SELECT harness, session_id, parent_session_id, parent_call_id FROM session_lineages
                 WHERE parent_session_id IS NOT NULL ORDER BY harness, session_id")?;
            let mut rows = stmt.query([])?;
            let mut pos = 0;
            while let Some(row) = rows.next()? {
                let h = read_harness(row, 0)?;
                let id = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
                let key = (h.as_str(), id);
                while pos < out.len() && (out[pos].harness.as_str(), out[pos].id.as_str()) < key {
                    pos += 1;
                }
                if let Some(r) = out.get_mut(pos).filter(|r| r.harness == h && r.id == id) {
                    r.parent = row
                        .get::<_, Option<String>>(2)?
                        .filter(|p| !p.is_empty() && p != id);
                    r.call = row
                        .get::<_, Option<String>>(3)?
                        .filter(|c| !c.trim().is_empty());
                }
            }
        }
        Ok(out)
    }
}
