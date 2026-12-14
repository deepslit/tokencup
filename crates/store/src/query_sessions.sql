-- Find the page by latest visible activity, then aggregate detail only for its rows.
WITH ids AS MATERIALIZED (
    SELECT harness, session_id FROM sessions
        WHERE :only_session IS NULL AND last_active_ms BETWEEN :candidate_from_ms AND :to_ms
          AND (:harness IS NULL OR harness = :harness)
          AND (:target_id IS NULL OR session_id = :target_id)
    UNION
    SELECT harness, session_id FROM rollup_sessions
        WHERE :only_session IS NULL AND local_date BETWEEN :first_date AND :last_date
          AND (:harness IS NULL OR harness = :harness)
          AND (:target_id IS NULL OR session_id = :target_id)
    UNION ALL
    SELECT :only_harness, :only_session WHERE :only_session IS NOT NULL
), activity AS MATERIALIZED (
    SELECT i.harness, i.session_id, m.cwd, m.project_id, m.git_branch, m.title,
           m.started_ms, m.last_active_ms AS meta_last_ms, m.source_path, m.rating,
           m.busy_ms, m.awaiting_user_ms,
           (SELECT e.ts_ms FROM events e INDEXED BY events_session
            WHERE (e.harness, e.session_id) = (i.harness, i.session_id)
              AND e.ts_ms BETWEEN
                  (CASE WHEN m.last_active_ms BETWEEN :candidate_from_ms AND :to_ms
                        THEN m.last_active_ms ELSE :candidate_from_ms END) AND :to_ms
              AND (e.project_id IS NULL OR e.project_id NOT IN (SELECT id FROM projects WHERE hidden))
            ORDER BY e.ts_ms DESC LIMIT 1) AS event_last_ms
    FROM ids i LEFT JOIN sessions m USING (harness, session_id)
    WHERE m.cwd IS NULL OR m.project_id IS NULL OR m.project_id NOT IN (SELECT id FROM projects WHERE hidden)
), attributed AS MATERIALIZED (
    SELECT a.*, MAX(COALESCE(meta_last_ms, event_last_ms), COALESCE(event_last_ms, meta_last_ms)) AS last_active_ms,
           CASE WHEN a.cwd IS NULL THEN (
               SELECT e.rowid FROM events e INDEXED BY events_session
               WHERE (e.harness, e.session_id) = (a.harness, a.session_id)
                 AND e.ts_ms BETWEEN :from_ms AND :to_ms AND e.cwd IS NOT NULL
                 AND (e.project_id IS NULL OR e.project_id NOT IN (SELECT id FROM projects WHERE hidden))
               ORDER BY e.ts_ms DESC, e.rowid DESC LIMIT 1
           ) END AS cwd_event
    FROM activity a
    WHERE event_last_ms IS NOT NULL OR meta_last_ms BETWEEN :from_ms AND :to_ms
), page AS MATERIALIZED (
    SELECT a.harness, a.session_id, COALESCE(a.cwd, e.cwd) AS cwd,
           CASE WHEN a.cwd IS NOT NULL THEN a.project_id ELSE e.project_id END AS project_id,
           a.git_branch, a.title, a.started_ms, a.last_active_ms,
           a.source_path, a.rating, a.busy_ms, a.awaiting_user_ms, p.name
    FROM attributed a LEFT JOIN events e ON e.rowid = a.cwd_event
    LEFT JOIN projects p ON p.id = CASE WHEN a.cwd IS NOT NULL THEN a.project_id ELSE e.project_id END
    WHERE a.last_active_ms >= :min_last_active_ms
      AND (:project_id IS NULL OR COALESCE(CASE WHEN a.cwd IS NOT NULL THEN a.project_id ELSE e.project_id END, '__unknown__') = :project_id)
      AND (:search = '' OR instr(tokencup_lower(COALESCE(a.title, '')), :search) > 0
           OR instr(tokencup_lower(COALESCE(a.cwd, e.cwd, '')), :search) > 0
           OR instr(tokencup_lower(COALESCE(p.name, '')), :search) > 0
           OR EXISTS (
               SELECT 1 FROM events x INDEXED BY events_session
               WHERE (x.harness, x.session_id) = (a.harness, a.session_id)
                 AND x.ts_ms BETWEEN :from_ms AND :to_ms
                 AND (x.project_id IS NULL OR x.project_id NOT IN (SELECT id FROM projects WHERE hidden))
                 AND instr(tokencup_lower(x.model), :search) > 0
           ))
    ORDER BY a.last_active_ms DESC, a.harness, a.session_id
    LIMIT :limit OFFSET :offset
), edge(from_ms, to_ms) AS (
    VALUES (:from_ms, MIN(:full_start - 1, :to_ms)), (MAX(:full_start, :full_end), :to_ms)
), page_hours AS (
    -- Restrict both tables by their session primary keys first. Joining the
    -- combined read_sessions_hours view to the page can materialize every
    -- hour in the requested range, even when looking up a single session.
    SELECT s.harness, s.session_id, s.model, s.first_ms, s.first_event, s.cost_usd,
           s.input, s.output, s.cache_read, s.cache_write, s.cache_write_1h, s.reasoning,
           s.requests, s.tool_calls, s.estimated_cost_usd, s.unpriced_requests,
           s.hour_ms, s.local_date, s.project_key, NULL AS route
    FROM page p CROSS JOIN read_session_hours s
    ON (s.harness, s.session_id) = (p.harness, p.session_id)
    WHERE s.hour_ms >= :full_start AND s.hour_ms < :full_end
      AND s.project_key NOT IN (SELECT id FROM projects WHERE hidden)
    UNION ALL
    SELECT s.harness, s.session_id, s.model, s.first_ms, s.first_event, s.cost_usd,
           s.input, s.output, s.cache_read, s.cache_write, s.cache_write_1h, s.reasoning,
           s.requests, s.tool_calls, s.estimated_cost_usd, s.unpriced_requests,
           s.hour_ms, s.local_date, s.project_key, s.route
    FROM page p CROSS JOIN read_session_hours_routes s
    ON (s.harness, s.session_id) = (p.harness, p.session_id)
    WHERE s.hour_ms >= :full_start AND s.hour_ms < :full_end
      AND s.project_key NOT IN (SELECT id FROM projects WHERE hidden)
), contributions AS (
    -- Pre-v24 groups have no provenance columns. Use the same per-hour
    -- fallback as read_sessions_hours, only for these selected rows.
    SELECT s.harness, s.session_id, s.model, s.first_ms, s.first_event, s.cost_usd,
           s.input, s.output, s.cache_read, s.cache_write, s.cache_write_1h, s.reasoning, s.requests, s.tool_calls,
           COALESCE(s.estimated_cost_usd, (
               SELECT TOTAL(e.cost_usd) FROM routed_events e
               WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                 AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                 AND e.local_date = s.local_date AND e.model = s.model
                 AND COALESCE(e.project_id, '') = s.project_key
                 AND (s.route IS NULL OR e.route = s.route) AND e.price_source = 2
           )) AS estimated_cost_usd,
           COALESCE(s.unpriced_requests, (
               SELECT COUNT(*) FROM routed_events e
               WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                 AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                 AND e.local_date = s.local_date AND e.model = s.model
                 AND COALESCE(e.project_id, '') = s.project_key
                 AND (s.route IS NULL OR e.route = s.route) AND COALESCE(e.price_source, e.priced) = 0
           )) AS unpriced_requests
    FROM page_hours s
    UNION ALL
    SELECT e.harness, e.session_id, e.model, e.ts_ms, tokencup_event_order(e.ts_ms, e.rowid), e.cost_usd,
           e.input, e.output, e.cache_read, e.cache_write, e.cache_write_1h, e.reasoning, 1, e.tool_calls,
           CASE WHEN e.price_source = 2 THEN e.cost_usd ELSE 0.0 END,
           COALESCE(e.price_source, e.priced) = 0
    FROM page p CROSS JOIN edge b CROSS JOIN events e INDEXED BY events_session
    ON (e.harness, e.session_id) = (p.harness, p.session_id)
    WHERE e.ts_ms BETWEEN b.from_ms AND b.to_ms
      AND (e.project_id IS NULL OR e.project_id NOT IN (SELECT id FROM projects WHERE hidden))
), per_model AS (
    SELECT harness, session_id, model, MIN(first_ms) AS started_ms, MIN(first_event) AS first_event,
           SUM(cost_usd) AS cost_usd, SUM(input) AS input, SUM(output) AS output, SUM(cache_read) AS cache_read,
           SUM(cache_write) AS cache_write, SUM(cache_write_1h) AS cache_write_1h,
           SUM(reasoning) AS reasoning, SUM(requests) AS requests, SUM(tool_calls) AS tool_calls,
           TOTAL(estimated_cost_usd) AS estimated_cost_usd, SUM(unpriced_requests) AS unpriced_requests
    FROM contributions GROUP BY harness, session_id, model
), totals AS (
    SELECT harness, session_id, MIN(started_ms) AS started_ms, SUM(cost_usd) AS cost_usd,
           SUM(input) AS input, SUM(output) AS output, SUM(cache_read) AS cache_read,
           SUM(cache_write) AS cache_write, SUM(cache_write_1h) AS cache_write_1h,
           SUM(reasoning) AS reasoning, SUM(requests) AS requests, SUM(tool_calls) AS tool_calls,
           json_group_array(model ORDER BY first_event) AS models,
           TOTAL(estimated_cost_usd) AS estimated_cost_usd, SUM(unpriced_requests) AS unpriced_requests
    FROM per_model GROUP BY harness, session_id
)
SELECT p.harness, p.session_id, p.cwd,
       COALESCE(p.git_branch, CASE WHEN t.requests IS NOT NULL THEN (
           SELECT b.git_branch FROM events b INDEXED BY events_session
           WHERE (b.harness, b.session_id) = (p.harness, p.session_id)
             AND b.git_branch IS NOT NULL AND b.ts_ms BETWEEN :from_ms AND :to_ms
           ORDER BY b.ts_ms DESC, b.rowid DESC LIMIT 1
       ) END) AS git_branch, p.title,
       MIN(COALESCE(p.started_ms, t.started_ms), COALESCE(t.started_ms, p.started_ms)),
       p.last_active_ms, p.source_path, p.project_id, p.rating,
       COALESCE(t.cost_usd, 0.0), COALESCE(t.input, 0), COALESCE(t.output, 0),
       COALESCE(t.cache_read, 0), COALESCE(t.cache_write, 0), COALESCE(t.cache_write_1h, 0),
       COALESCE(t.reasoning, 0), COALESCE(t.requests, 0), COALESCE(t.tool_calls, 0),
       COALESCE(t.models, '[]'), p.name, p.busy_ms, p.awaiting_user_ms,
       (SELECT e.history_source FROM events e INDEXED BY events_imported_session
        WHERE e.harness = p.harness AND e.session_id = p.session_id AND e.imported = 1 LIMIT 1),
       COALESCE(t.estimated_cost_usd, 0.0), COALESCE(t.unpriced_requests, 0)
FROM page p LEFT JOIN totals t USING (harness, session_id)
ORDER BY p.last_active_ms DESC, p.harness, p.session_id;
