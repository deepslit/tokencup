-- Materialize the narrow request search fields as rows arrive. Existing
-- detail is copied in bounded background transactions after the migration.
CREATE TABLE read_request_index (
    event_id TEXT PRIMARY KEY NOT NULL,
    ts_ms INTEGER NOT NULL,
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    project_id TEXT,
    session_id TEXT NOT NULL,
    is_error INTEGER NOT NULL,
    cost_usd REAL NOT NULL,
    total_tokens INTEGER NOT NULL,
    latency_ms INTEGER
) STRICT;

CREATE INDEX read_request_time ON read_request_index (ts_ms, event_id);
CREATE INDEX read_request_model ON read_request_index (model, ts_ms);
CREATE INDEX read_request_session ON read_request_index (session_id, ts_ms);
CREATE INDEX read_request_project ON read_request_index (project_id, ts_ms);
CREATE INDEX read_request_harness ON read_request_index (harness, ts_ms);
CREATE INDEX read_request_status ON read_request_index (is_error, ts_ms, event_id);
CREATE INDEX read_request_cost ON read_request_index (cost_usd DESC, ts_ms DESC, event_id DESC, is_error);
CREATE INDEX read_request_tokens ON read_request_index (total_tokens DESC, ts_ms DESC, event_id DESC, is_error);
CREATE INDEX read_request_latency ON read_request_index (latency_ms DESC, ts_ms DESC, event_id DESC, is_error);

CREATE VIEW read_request_fields AS
SELECT id AS event_id, ts_ms, harness, model, project_id, session_id, is_error,
       COALESCE(cost_usd, 0.0) AS cost_usd,
       input + output + cache_read + cache_write + cache_write_1h AS total_tokens,
       latency_ms
FROM events;

CREATE TRIGGER read_request_insert AFTER INSERT ON events BEGIN
    INSERT INTO read_request_index SELECT * FROM read_request_fields WHERE event_id = new.id;
END;

CREATE TRIGGER read_request_update AFTER UPDATE OF ts_ms, harness, model, project_id, session_id,
    is_error, cost_usd, input, output, cache_read, cache_write, cache_write_1h, latency_ms ON events
WHEN (old.ts_ms, old.harness, old.model, old.project_id, old.session_id, old.is_error, old.cost_usd,
      old.input, old.output, old.cache_read, old.cache_write, old.cache_write_1h, old.latency_ms)
 IS NOT
     (new.ts_ms, new.harness, new.model, new.project_id, new.session_id, new.is_error, new.cost_usd,
      new.input, new.output, new.cache_read, new.cache_write, new.cache_write_1h, new.latency_ms)
BEGIN
    INSERT INTO read_request_index SELECT * FROM read_request_fields WHERE event_id = new.id
    ON CONFLICT(event_id) DO UPDATE SET ts_ms = excluded.ts_ms, harness = excluded.harness,
        model = excluded.model, project_id = excluded.project_id, session_id = excluded.session_id,
        is_error = excluded.is_error, cost_usd = excluded.cost_usd,
        total_tokens = excluded.total_tokens, latency_ms = excluded.latency_ms;
END;

CREATE TRIGGER read_request_delete AFTER DELETE ON events BEGIN
    DELETE FROM read_request_index WHERE event_id = old.id;
END;

INSERT INTO kv (key, value) SELECT 'read.request_index', 'null'
WHERE NOT EXISTS (SELECT 1 FROM events);


-- Provider routes are private to this device. Existing aggregates already
-- represent the unknown route and stay readable without a migration scan.
CREATE TABLE route_logins (
    harness TEXT NOT NULL, route TEXT NOT NULL, from_ms INTEGER NOT NULL, to_ms INTEGER,
    PRIMARY KEY (harness, from_ms),
    CHECK (to_ms IS NULL OR from_ms < to_ms)
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX route_logins_open ON route_logins (harness) WHERE to_ms IS NULL;

CREATE TABLE route_labels (
    harness TEXT NOT NULL, route TEXT NOT NULL, label TEXT NOT NULL,
    PRIMARY KEY (harness, route)
) STRICT, WITHOUT ROWID;

ALTER TABLE events ADD COLUMN imported_route TEXT;
ALTER TABLE history_candidates ADD COLUMN imported_route TEXT;

CREATE VIEW routed_events AS
SELECT e.rowid, e.*, COALESCE(e.imported_route, (
    SELECT r.route FROM route_logins r
    WHERE r.harness = e.harness AND r.from_ms <= e.ts_ms
      AND (r.to_ms IS NULL OR e.ts_ms < r.to_ms)
    ORDER BY r.from_ms DESC LIMIT 1
), 'unknown') AS route
FROM events e;

ALTER TABLE read_request_index ADD COLUMN route TEXT NOT NULL DEFAULT 'unknown';
CREATE INDEX read_request_route ON read_request_index (harness, route, ts_ms);

DROP VIEW read_request_fields;
CREATE VIEW read_request_fields AS
SELECT id AS event_id, ts_ms, harness, model, project_id, session_id, is_error,
       COALESCE(cost_usd, 0.0) AS cost_usd,
       input + output + cache_read + cache_write + cache_write_1h AS total_tokens,
       latency_ms, route
FROM routed_events;

DROP TRIGGER read_request_update;
CREATE TRIGGER read_request_update AFTER UPDATE OF ts_ms, harness, model, project_id, session_id,
    is_error, cost_usd, input, output, cache_read, cache_write, cache_write_1h, latency_ms, imported_route ON events
WHEN (old.ts_ms, old.harness, old.model, old.project_id, old.session_id, old.is_error, old.cost_usd,
      old.input, old.output, old.cache_read, old.cache_write, old.cache_write_1h, old.latency_ms, old.imported_route)
 IS NOT
     (new.ts_ms, new.harness, new.model, new.project_id, new.session_id, new.is_error, new.cost_usd,
      new.input, new.output, new.cache_read, new.cache_write, new.cache_write_1h, new.latency_ms, new.imported_route)
BEGIN
    INSERT INTO read_request_index SELECT * FROM read_request_fields WHERE event_id = new.id
    ON CONFLICT(event_id) DO UPDATE SET ts_ms = excluded.ts_ms, harness = excluded.harness,
        model = excluded.model, project_id = excluded.project_id, session_id = excluded.session_id,
        is_error = excluded.is_error, cost_usd = excluded.cost_usd,
        total_tokens = excluded.total_tokens, latency_ms = excluded.latency_ms, route = excluded.route;
END;

CREATE TRIGGER read_imported_route_update AFTER UPDATE OF imported_route ON events
WHEN old.imported_route IS NOT new.imported_route BEGIN
    INSERT INTO read_dirty_days VALUES (new.local_date) ON CONFLICT DO NOTHING;
END;

CREATE VIEW routed_changed_events AS
SELECT e.*, ts_ms - ((ts_ms % 3600000 + 3600000) % 3600000) AS hour_ms,
       COALESCE(project_id, '') AS project_key
FROM (
    SELECT e.* FROM read_pending p CROSS JOIN routed_events e ON e.rowid = p.event_row
    WHERE e.local_date NOT IN (SELECT local_date FROM read_dirty_days)
    UNION ALL
    SELECT e.* FROM read_dirty_days d CROSS JOIN routed_events e ON e.local_date = d.local_date
) e;

CREATE TABLE read_hour_usage_routes (
    hour_ms INTEGER NOT NULL, local_date TEXT NOT NULL,
    harness TEXT NOT NULL, project_key TEXT NOT NULL, model TEXT NOT NULL,
    weekday INTEGER NOT NULL, local_hour INTEGER NOT NULL,
    first_ms INTEGER NOT NULL, last_ms INTEGER NOT NULL,
    requests INTEGER NOT NULL, errors INTEGER NOT NULL,
    input INTEGER NOT NULL, output INTEGER NOT NULL, cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL, cache_write_1h INTEGER NOT NULL, reasoning INTEGER NOT NULL,
    cost_usd REAL NOT NULL, cache_savings_usd REAL NOT NULL, duration_ms INTEGER NOT NULL,
    route TEXT NOT NULL,
    PRIMARY KEY (hour_ms, local_date, harness, project_key, model, weekday, local_hour, route)
) STRICT, WITHOUT ROWID;
CREATE INDEX read_hour_usage_routes_date ON read_hour_usage_routes (local_date);
DROP VIEW read_hours;
CREATE VIEW read_hours AS
SELECT *, 'unknown' AS route, NULLIF(project_key, '') AS project_id FROM read_hour_usage
UNION ALL SELECT *, NULLIF(project_key, '') AS project_id FROM read_hour_usage_routes;

CREATE TABLE read_hour_tools_routes (
    hour_ms INTEGER NOT NULL, local_date TEXT NOT NULL,
    harness TEXT NOT NULL, project_key TEXT NOT NULL, model TEXT NOT NULL,
    name TEXT NOT NULL, requests INTEGER NOT NULL,
    route TEXT NOT NULL,
    PRIMARY KEY (hour_ms, local_date, harness, project_key, model, name, route)
) STRICT, WITHOUT ROWID;
CREATE INDEX read_hour_tools_routes_date ON read_hour_tools_routes (local_date);
DROP VIEW read_tools;
CREATE VIEW read_tools AS
SELECT *, 'unknown' AS route, NULLIF(project_key, '') AS project_id FROM read_hour_tools
UNION ALL SELECT *, NULLIF(project_key, '') AS project_id FROM read_hour_tools_routes;

CREATE TABLE read_timing_chunks_routes (
    hour_ms INTEGER NOT NULL, local_date TEXT NOT NULL,
    harness TEXT NOT NULL, project_id TEXT, model TEXT NOT NULL, samples BLOB NOT NULL, route TEXT NOT NULL
) STRICT;
CREATE INDEX read_timing_chunks_routes_date ON read_timing_chunks_routes (local_date);
CREATE INDEX read_timing_chunks_routes_hour ON read_timing_chunks_routes (hour_ms);
CREATE VIEW read_timings AS
SELECT *, 'unknown' AS route FROM read_timing_chunks
UNION ALL SELECT * FROM read_timing_chunks_routes;

CREATE TABLE read_session_hours_routes (
    harness TEXT NOT NULL, session_id TEXT NOT NULL, hour_ms INTEGER NOT NULL, local_date TEXT NOT NULL,
    project_key TEXT NOT NULL, model TEXT NOT NULL, first_ms INTEGER NOT NULL, last_ms INTEGER NOT NULL,
    first_event BLOB NOT NULL,
    requests INTEGER NOT NULL, tool_calls INTEGER NOT NULL, cost_usd REAL NOT NULL,
    input INTEGER NOT NULL, output INTEGER NOT NULL, cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL, cache_write_1h INTEGER NOT NULL, reasoning INTEGER NOT NULL,
    route TEXT NOT NULL,
    PRIMARY KEY (harness, session_id, hour_ms, local_date, project_key, model, route)
) STRICT, WITHOUT ROWID;
CREATE INDEX read_session_hours_routes_date ON read_session_hours_routes (local_date);
CREATE INDEX read_session_hours_routes_hour ON read_session_hours_routes (hour_ms);
CREATE VIEW read_sessions_hours AS
SELECT *, 'unknown' AS route, NULLIF(project_key, '') AS project_id FROM read_session_hours
UNION ALL SELECT *, NULLIF(project_key, '') AS project_id FROM read_session_hours_routes;
