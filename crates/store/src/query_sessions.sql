-- Find the page by latest visible activity, then aggregate detail only for its rows.
WITH cand_edge(from_ms, to_ms) AS (
    VALUES (MAX(:candidate_from_ms, :from_ms), MIN(:full_start - 1, :to_ms)),
           (MAX(:candidate_from_ms, :full_start, :full_end), :to_ms)
), ids AS MATERIALIZED (
    SELECT harness, session_id FROM sessions INDEXED BY sessions_project_active
        WHERE :only_session IS NULL AND :seed_keys_json IS NULL AND :concrete_project_id IS NOT NULL
          AND project_id = :concrete_project_id
          AND last_active_ms BETWEEN :candidate_from_ms AND :to_ms
          AND (:harness IS NULL OR harness = :harness)
          AND (:target_id IS NULL OR session_id = :target_id)
    UNION
    SELECT harness, session_id FROM sessions
        WHERE :only_session IS NULL AND :seed_keys_json IS NULL AND :concrete_project_id IS NULL
          AND last_active_ms BETWEEN :candidate_from_ms AND :to_ms
          AND (:harness IS NULL OR harness = :harness)
          AND (:target_id IS NULL OR session_id = :target_id)
    UNION
    SELECT harness, session_id FROM read_session_hours
        WHERE :only_session IS NULL AND :seed_keys_json IS NULL AND :has_legacy_hours != 0
          AND hour_ms >= :cand_floor_hour AND hour_ms < :full_end
          AND last_ms >= :candidate_from_ms
          AND (:harness IS NULL OR harness = :harness)
          AND (:target_id IS NULL OR session_id = :target_id)
          AND (:concrete_project_id IS NULL OR project_key IN (:concrete_project_id, ''))
    UNION
    SELECT harness, session_id FROM read_session_hours_routes
        WHERE :only_session IS NULL AND :seed_keys_json IS NULL
          AND hour_ms >= :cand_floor_hour AND hour_ms < :full_end
          AND last_ms >= :candidate_from_ms
          AND (:harness IS NULL OR harness = :harness)
          AND (:target_id IS NULL OR session_id = :target_id)
          AND (:concrete_project_id IS NULL OR project_key IN (:concrete_project_id, ''))
    UNION
    SELECT e.harness, e.session_id
        FROM cand_edge b CROSS JOIN events e INDEXED BY events_ts
        WHERE :only_session IS NULL AND :seed_keys_json IS NULL AND :has_edge_hours != 0
          AND b.from_ms <= b.to_ms AND e.ts_ms BETWEEN b.from_ms AND b.to_ms
          AND (:harness IS NULL OR e.harness = :harness)
          AND (:target_id IS NULL OR e.session_id = :target_id)
          AND (:concrete_project_id IS NULL OR e.project_id IS NULL OR e.project_id = :concrete_project_id)
    UNION ALL
    SELECT :only_harness, :only_session WHERE :only_session IS NOT NULL
    UNION ALL
    SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]')
        FROM json_each(:seed_keys_json)
        WHERE :only_session IS NULL AND :seed_keys_json IS NOT NULL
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
    LEFT JOIN session_lineages sl ON (sl.harness, sl.session_id) = (a.harness, a.session_id)
    WHERE a.last_active_ms >= :min_last_active_ms
      AND (:project_id IS NULL OR COALESCE(CASE WHEN a.cwd IS NOT NULL THEN a.project_id ELSE e.project_id END, '__unknown__') = :project_id)
      AND (:search = '' OR instr(tokencup_lower(COALESCE(a.title, '')), :search) > 0
           OR instr(tokencup_lower(a.session_id), :search) > 0
           OR instr(tokencup_lower(COALESCE(sl.agent_role, '')), :search) > 0
           OR instr(tokencup_lower(COALESCE(sl.agent_path, '')), :search) > 0
           OR instr(tokencup_lower(COALESCE(sl.session_kind, '')), :search) > 0
           OR instr(tokencup_lower(COALESCE(a.cwd, e.cwd, '')), :search) > 0
           OR instr(tokencup_lower(COALESCE(a.git_branch, '')), :search) > 0
           OR (a.git_branch IS NULL AND EXISTS (
               SELECT 1 FROM events b INDEXED BY events_session
               WHERE (b.harness, b.session_id) = (a.harness, a.session_id)
                 AND b.ts_ms BETWEEN :from_ms AND :to_ms
                 AND b.git_branch IS NOT NULL
                 AND instr(tokencup_lower(b.git_branch), :search) > 0
           ))
           OR instr(tokencup_lower(COALESCE(p.name, '')), :search) > 0
           OR (:search_matches_any_model != 0 AND EXISTS (
               SELECT 1 FROM events x INDEXED BY events_session
               WHERE (x.harness, x.session_id) = (a.harness, a.session_id)
                 AND x.ts_ms BETWEEN :from_ms AND :to_ms
                 AND (x.project_id IS NULL OR x.project_id NOT IN (SELECT id FROM projects WHERE hidden))
                 AND instr(tokencup_lower(x.model), :search) > 0
           ))
           OR (:search_may_match_effort != 0 AND (
               EXISTS (
                   SELECT 1 FROM events x INDEXED BY events_session
                   WHERE (x.harness, x.session_id) = (a.harness, a.session_id)
                     AND x.ts_ms BETWEEN :from_ms AND :to_ms
                     AND x.effort IS NOT NULL AND x.effort != ''
                     AND instr(lower(x.effort), :search) > 0
               )
               OR (sl.effort IS NOT NULL AND sl.effort != ''
                   AND instr(lower(sl.effort), :search) > 0
                   AND a.event_last_ms IS NOT NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM events x INDEXED BY events_session
                       WHERE (x.harness, x.session_id) = (a.harness, a.session_id)
                         AND x.effort IS NOT NULL AND x.effort != ''
                   ))
           ))
           OR (:has_event_agents != 0 AND EXISTS (
               SELECT 1 FROM event_agents ea
               JOIN events x ON x.id = ea.event_id
               WHERE ea.harness = a.harness AND ea.session_id = a.session_id
                 AND x.ts_ms BETWEEN :from_ms AND :to_ms
                 AND (instr(tokencup_lower(ea.agent_id), :search) > 0
                      OR instr(tokencup_lower(COALESCE(ea.agent_role, '')), :search) > 0
                      OR instr(tokencup_lower(COALESCE(ea.agent_path, '')), :search) > 0)
           )))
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
           s.hour_ms, s.local_date, s.project_key, NULL AS route, s.efforts
    FROM page p CROSS JOIN read_session_hours s
    ON (s.harness, s.session_id) = (p.harness, p.session_id)
    WHERE :has_legacy_hours != 0
      AND s.hour_ms >= :full_start AND s.hour_ms < :full_end
      AND s.project_key NOT IN (SELECT id FROM projects WHERE hidden)
    UNION ALL
    SELECT s.harness, s.session_id, s.model, s.first_ms, s.first_event, s.cost_usd,
           s.input, s.output, s.cache_read, s.cache_write, s.cache_write_1h, s.reasoning,
           s.requests, s.tool_calls, s.estimated_cost_usd, s.unpriced_requests,
           s.hour_ms, s.local_date, s.project_key, s.route, s.efforts
    FROM page p CROSS JOIN read_session_hours_routes s
    ON (s.harness, s.session_id) = (p.harness, p.session_id)
    WHERE s.hour_ms >= :full_start AND s.hour_ms < :full_end
      AND s.project_key NOT IN (SELECT id FROM projects WHERE hidden)
), contributions AS (
    -- Pre-v24/v28 groups have NULL provenance/efforts columns. Use per-hour
    -- event fallback only for those legacy rows on the selected page.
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
           )) AS unpriced_requests,
           COALESCE(s.efforts, (
               SELECT COALESCE(group_concat(DISTINCT NULLIF(e.effort, '')), '')
               FROM events e INDEXED BY events_session
               WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                 AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                 AND e.local_date = s.local_date AND e.model = s.model
                 AND COALESCE(e.project_id, '') = s.project_key
           )) AS efforts
    FROM page_hours s
    UNION ALL
    SELECT e.harness, e.session_id, e.model, e.ts_ms, tokencup_event_order(e.ts_ms, e.rowid), e.cost_usd,
           e.input, e.output, e.cache_read, e.cache_write, e.cache_write_1h, e.reasoning, 1, e.tool_calls,
           CASE WHEN e.price_source = 2 THEN e.cost_usd ELSE 0.0 END,
           COALESCE(e.price_source, e.priced) = 0,
           COALESCE(NULLIF(e.effort, ''), '')
    FROM page p CROSS JOIN edge b CROSS JOIN events e INDEXED BY events_session
    ON (e.harness, e.session_id) = (p.harness, p.session_id)
    WHERE :has_edge_hours != 0 AND b.from_ms <= b.to_ms AND e.ts_ms BETWEEN b.from_ms AND b.to_ms
      AND (e.project_id IS NULL OR e.project_id NOT IN (SELECT id FROM projects WHERE hidden))
), per_model AS (
    SELECT harness, session_id, model, MIN(first_ms) AS started_ms, MIN(first_event) AS first_event,
           SUM(cost_usd) AS cost_usd, SUM(input) AS input, SUM(output) AS output, SUM(cache_read) AS cache_read,
           SUM(cache_write) AS cache_write, SUM(cache_write_1h) AS cache_write_1h,
           SUM(reasoning) AS reasoning, SUM(requests) AS requests, SUM(tool_calls) AS tool_calls,
           TOTAL(estimated_cost_usd) AS estimated_cost_usd, SUM(unpriced_requests) AS unpriced_requests,
           group_concat(NULLIF(efforts, '')) AS efforts_csv
    FROM contributions GROUP BY harness, session_id, model
), totals AS (
    SELECT harness, session_id, MIN(started_ms) AS started_ms, SUM(cost_usd) AS cost_usd,
           SUM(input) AS input, SUM(output) AS output, SUM(cache_read) AS cache_read,
           SUM(cache_write) AS cache_write, SUM(cache_write_1h) AS cache_write_1h,
           SUM(reasoning) AS reasoning, SUM(requests) AS requests, SUM(tool_calls) AS tool_calls,
           json_group_array(model ORDER BY first_event) AS models,
           TOTAL(estimated_cost_usd) AS estimated_cost_usd, SUM(unpriced_requests) AS unpriced_requests,
           group_concat(NULLIF(efforts_csv, '')) AS efforts_csv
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
       CASE WHEN :has_any_imported != 0 THEN (
           SELECT e.history_source FROM events e INDEXED BY events_imported_session
           WHERE e.harness = p.harness AND e.session_id = p.session_id AND e.imported = 1 LIMIT 1
       ) END,
       COALESCE(t.estimated_cost_usd, 0.0), COALESCE(t.unpriced_requests, 0),
       l.parent_session_id, l.agent_role, l.agent_path, l.session_kind,
       CASE
           WHEN COALESCE(t.requests, 0) > 0
            AND COALESCE(t.efforts_csv, '') = ''
            AND l.effort IS NOT NULL AND l.effort != ''
            AND NOT EXISTS (
                SELECT 1 FROM events e INDEXED BY events_session
                WHERE (e.harness, e.session_id) = (p.harness, p.session_id)
                  AND e.effort IS NOT NULL AND e.effort != ''
            ) THEN l.effort
       END,
       t.efforts_csv,
       l.parent_call_id
FROM page p
LEFT JOIN totals t USING (harness, session_id)
LEFT JOIN session_lineages l USING (harness, session_id)
ORDER BY p.last_active_ms DESC, p.harness, p.session_id;
