WITH edge(from_ms, to_ms) AS (
    VALUES (:from_ms, MIN(:full_start, :to_ms)), (MAX(:full_start, :full_end), :to_ms)
), activity AS (
    SELECT s.harness, s.session_id, s.first_ms, s.last_ms
    FROM read_session_hours s
    WHERE s.hour_ms >= :full_start AND s.hour_ms < :full_end
      AND s.project_key NOT IN (SELECT id FROM projects WHERE hidden)
    UNION ALL
    SELECT s.harness, s.session_id, s.first_ms, s.last_ms
    FROM read_session_hours_routes s
    WHERE s.hour_ms >= :full_start AND s.hour_ms < :full_end
      AND s.project_key NOT IN (SELECT id FROM projects WHERE hidden)
    UNION ALL
    SELECT e.harness, e.session_id, e.ts_ms, e.ts_ms
    FROM edge b CROSS JOIN events e INDEXED BY events_ts
    WHERE e.ts_ms >= b.from_ms AND e.ts_ms < b.to_ms
      AND (e.project_id IS NULL OR e.project_id NOT IN (SELECT id FROM projects WHERE hidden))
), spans AS MATERIALIZED (
    SELECT harness, session_id, MIN(first_ms) AS first_ms, MAX(last_ms) AS last_ms
    FROM activity GROUP BY harness, session_id
), candidates AS (
    SELECT s.harness, s.session_id,
           MIN(s.first_ms, COALESCE(m.started_ms, s.first_ms)) AS started_ms,
           MAX(s.last_ms, COALESCE(m.last_active_ms, s.last_ms)) AS last_active_ms
    FROM spans s LEFT JOIN sessions m USING (harness, session_id)
    WHERE m.cwd IS NULL OR m.project_id IS NULL OR m.project_id NOT IN (SELECT id FROM projects WHERE hidden)
    UNION ALL
    SELECT m.harness, m.session_id, m.started_ms, m.last_active_ms
    FROM sessions m
    WHERE m.last_active_ms >= :from_ms AND m.last_active_ms < :to_ms
      AND (m.cwd IS NULL OR m.project_id IS NULL OR m.project_id NOT IN (SELECT id FROM projects WHERE hidden))
      AND NOT EXISTS (SELECT 1 FROM spans s WHERE (s.harness, s.session_id) = (m.harness, m.session_id))
)
SELECT harness, session_id FROM candidates
ORDER BY tokencup_session_duration(last_active_ms, started_ms) DESC,
         last_active_ms DESC, tokencup_harness_rank(harness), session_id
LIMIT 1;
