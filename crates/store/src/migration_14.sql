-- A streamed replacement can change an extremum or remove a timing sample.
-- Rebuild just the affected harness/hour, including both sides of a move.
CREATE TABLE read_dirty_hours (
    hour_ms INTEGER NOT NULL, local_date TEXT NOT NULL, harness TEXT NOT NULL,
    PRIMARY KEY (hour_ms, local_date, harness)
) STRICT, WITHOUT ROWID;

DROP TRIGGER read_event_update;
DROP TRIGGER read_event_delete;
DROP TRIGGER read_error_kind_update;
DROP TRIGGER read_imported_route_update;

CREATE TRIGGER read_event_update AFTER UPDATE ON events
WHEN (old.local_date, old.local_hour, old.weekday, old.ts_ms, old.harness, old.project_id,
      old.model, old.input, old.output, old.cache_read, old.cache_write, old.cache_write_1h,
      old.reasoning, old.is_error, old.cost_usd, old.cache_savings_usd, old.ttft_ms,
      old.latency_ms, old.timing_estimated, old.tool_names, old.session_id, old.tool_calls,
      old.error_kind, old.imported_route)
 IS NOT
     (new.local_date, new.local_hour, new.weekday, new.ts_ms, new.harness, new.project_id,
      new.model, new.input, new.output, new.cache_read, new.cache_write, new.cache_write_1h,
      new.reasoning, new.is_error, new.cost_usd, new.cache_savings_usd, new.ttft_ms,
      new.latency_ms, new.timing_estimated, new.tool_names, new.session_id, new.tool_calls,
      new.error_kind, new.imported_route)
 AND NOT EXISTS (SELECT 1 FROM read_pending WHERE event_row = old.rowid)
BEGIN
    INSERT INTO read_dirty_hours VALUES
        (old.ts_ms - ((old.ts_ms % 3600000 + 3600000) % 3600000), old.local_date, old.harness),
        (new.ts_ms - ((new.ts_ms % 3600000 + 3600000) % 3600000), new.local_date, new.harness)
    ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER read_event_delete AFTER DELETE ON events BEGIN
    INSERT INTO read_dirty_hours
    SELECT old.ts_ms - ((old.ts_ms % 3600000 + 3600000) % 3600000), old.local_date, old.harness
    WHERE NOT EXISTS (SELECT 1 FROM read_pending WHERE event_row = old.rowid)
    ON CONFLICT DO NOTHING;
    DELETE FROM read_pending WHERE event_row = old.rowid;
END;

DROP VIEW routed_changed_events;
CREATE VIEW routed_changed_events AS
SELECT e.*, ts_ms - ((ts_ms % 3600000 + 3600000) % 3600000) AS hour_ms,
       COALESCE(project_id, '') AS project_key
FROM (
    SELECT e.* FROM read_pending p CROSS JOIN routed_events e ON e.rowid = p.event_row
    WHERE e.local_date NOT IN (SELECT local_date FROM read_dirty_days)
      AND NOT EXISTS (
          SELECT 1 FROM read_dirty_hours h
          WHERE h.hour_ms = e.ts_ms - ((e.ts_ms % 3600000 + 3600000) % 3600000)
            AND h.local_date = e.local_date AND h.harness = e.harness
      )
    UNION ALL
    SELECT e.* FROM read_dirty_days d CROSS JOIN routed_events e ON e.local_date = d.local_date
    UNION ALL
    SELECT e.* FROM read_dirty_hours h CROSS JOIN routed_events e
    ON e.harness = h.harness AND e.ts_ms >= h.hour_ms AND e.ts_ms < h.hour_ms + 3600000
       AND e.local_date = h.local_date
    WHERE h.local_date NOT IN (SELECT local_date FROM read_dirty_days)
) e;
