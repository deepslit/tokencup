-- Nullable columns let prior session hours stay readable without a startup
-- rebuild. Only reads requesting provenance consult detail for an older group.
ALTER TABLE read_session_hours ADD COLUMN estimated_cost_usd REAL;
ALTER TABLE read_session_hours ADD COLUMN unpriced_requests INTEGER;
ALTER TABLE read_session_hours ADD COLUMN estimated_requests INTEGER;
ALTER TABLE read_session_hours_routes ADD COLUMN estimated_cost_usd REAL;
ALTER TABLE read_session_hours_routes ADD COLUMN unpriced_requests INTEGER;
ALTER TABLE read_session_hours_routes ADD COLUMN estimated_requests INTEGER;

DROP VIEW read_sessions_hours;
CREATE VIEW read_sessions_hours AS
WITH hours AS (
    SELECT harness, session_id, hour_ms, local_date, project_key, model, first_ms, last_ms,
           first_event, requests, tool_calls, cost_usd, input, output, cache_read, cache_write,
           cache_write_1h, reasoning, 'unknown' AS route, estimated_cost_usd, unpriced_requests,
           estimated_requests, 0 AS routed FROM read_session_hours
    UNION ALL SELECT *, 1 AS routed FROM read_session_hours_routes
)
SELECT harness, session_id, hour_ms, local_date, project_key, model, first_ms, last_ms,
       first_event, requests, tool_calls, cost_usd, input, output, cache_read, cache_write,
       cache_write_1h, reasoning, route, NULLIF(project_key, '') AS project_id,
       COALESCE(s.estimated_cost_usd, (
           SELECT TOTAL(e.cost_usd) FROM routed_events e
           WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
             AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
             AND e.local_date = s.local_date AND e.model = s.model
             AND COALESCE(e.project_id, '') = s.project_key
             AND (NOT s.routed OR e.route = s.route) AND e.price_source = 2
       )) AS estimated_cost_usd,
       COALESCE(s.unpriced_requests, (
           SELECT COUNT(*) FROM routed_events e
           WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
             AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
             AND e.local_date = s.local_date AND e.model = s.model
             AND COALESCE(e.project_id, '') = s.project_key
             AND (NOT s.routed OR e.route = s.route) AND COALESCE(e.price_source, e.priced) = 0
       )) AS unpriced_requests
FROM hours s;

-- Event replacement can change provenance at identical dollar cost.
CREATE TRIGGER price_summary_edit AFTER UPDATE OF price_source ON events
WHEN old.price_patch = new.price_patch
 AND (old.price_source IS 0, old.price_source IS 2)
     IS NOT (new.price_source IS 0, new.price_source IS 2)
BEGIN
    INSERT INTO read_dirty_hours
    SELECT new.ts_ms - ((new.ts_ms % 3600000 + 3600000) % 3600000), new.local_date, new.harness
    WHERE NOT EXISTS (SELECT 1 FROM read_pending WHERE event_row = old.rowid)
    ON CONFLICT DO NOTHING;
    INSERT OR IGNORE INTO sync_dirty VALUES
        ('day', new.local_date, new.harness, new.model),
        ('hour', printf('%018d', new.ts_ms - ((new.ts_ms % 3600000 + 3600000) % 3600000)), new.harness, new.model),
        ('session', new.harness, new.session_id, '');
END;

ALTER TABLE sync_clock ADD COLUMN price_provenance INTEGER NOT NULL DEFAULT 0;
