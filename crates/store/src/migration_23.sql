-- Null provenance on old detail maps directly from priced, without blocking
-- startup on a rewrite. A paced worker folds legacy unpriced rows into rollups.
ALTER TABLE events ADD COLUMN price_source INTEGER;
ALTER TABLE events ADD COLUMN price_from TEXT;
ALTER TABLE events ADD COLUMN price_patch INTEGER NOT NULL DEFAULT 0;

ALTER TABLE daily_rollups ADD COLUMN estimated_cost_usd REAL NOT NULL DEFAULT 0;
ALTER TABLE daily_rollups ADD COLUMN unpriced_requests INTEGER NOT NULL DEFAULT 0;
ALTER TABLE daily_rollups ADD COLUMN estimated_requests INTEGER NOT NULL DEFAULT 0;
ALTER TABLE read_hour_usage ADD COLUMN estimated_cost_usd REAL NOT NULL DEFAULT 0;
ALTER TABLE read_hour_usage ADD COLUMN unpriced_requests INTEGER NOT NULL DEFAULT 0;
ALTER TABLE read_hour_usage ADD COLUMN estimated_requests INTEGER NOT NULL DEFAULT 0;
ALTER TABLE read_hour_usage_routes ADD COLUMN estimated_cost_usd REAL NOT NULL DEFAULT 0;
ALTER TABLE read_hour_usage_routes ADD COLUMN unpriced_requests INTEGER NOT NULL DEFAULT 0;
ALTER TABLE read_hour_usage_routes ADD COLUMN estimated_requests INTEGER NOT NULL DEFAULT 0;

DROP VIEW read_hours;
CREATE VIEW read_hours AS
SELECT hour_ms, local_date, harness, project_key, model, weekday, local_hour, first_ms, last_ms,
       requests, errors, input, output, cache_read, cache_write, cache_write_1h, reasoning,
       cost_usd, cache_savings_usd, duration_ms, 'unknown' AS route, estimated_cost_usd,
       unpriced_requests, estimated_requests, NULLIF(project_key, '') AS project_id FROM read_hour_usage
UNION ALL SELECT *, NULLIF(project_key, '') AS project_id FROM read_hour_usage_routes;

CREATE TABLE price_reprice_queue (
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    after_ms INTEGER NOT NULL DEFAULT -9223372036854775808,
    after_row INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (harness, model)
) STRICT, WITHOUT ROWID;

DROP TRIGGER read_event_update;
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
 AND old.price_patch = new.price_patch
 AND NOT EXISTS (SELECT 1 FROM read_pending WHERE event_row = old.rowid)
BEGIN
    INSERT INTO read_dirty_hours VALUES
        (old.ts_ms - ((old.ts_ms % 3600000 + 3600000) % 3600000), old.local_date, old.harness),
        (new.ts_ms - ((new.ts_ms % 3600000 + 3600000) % 3600000), new.local_date, new.harness)
    ON CONFLICT DO NOTHING;
END;


-- Provenance can change with identical dollar costs.
CREATE TRIGGER price_overview_revision AFTER UPDATE OF price_source, price_from ON events
WHEN old.price_patch = new.price_patch AND (
     (COALESCE(old.price_source, old.priced), old.price_from)
     IS NOT (COALESCE(new.price_source, new.priced), new.price_from)
  OR (old.price_source IS NULL AND new.price_source = 0))
BEGIN
    UPDATE retained_event_counts SET revision = revision + 1 WHERE harness = new.harness;
END;

CREATE TABLE price_upgrade (
    after_row INTEGER NOT NULL,
    through_row INTEGER NOT NULL
) STRICT;
INSERT INTO price_upgrade SELECT -9223372036854775808, MAX(rowid) FROM events HAVING MAX(rowid) IS NOT NULL;

-- Track newly materialized model buckets. Catalog diffs scan old rollups
-- on a reader and use these keys to catch new buckets before publication.
CREATE TABLE price_arrivals (
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    PRIMARY KEY (harness, model)
) STRICT, WITHOUT ROWID;

CREATE TRIGGER price_arrival AFTER INSERT ON daily_rollups BEGIN
    INSERT OR IGNORE INTO price_arrivals VALUES (new.harness, new.model);
END;

CREATE TABLE price_seen (
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    first_ms INTEGER NOT NULL,
    last_ms INTEGER NOT NULL,
    requests INTEGER NOT NULL,
    PRIMARY KEY (harness, model)
) STRICT, WITHOUT ROWID;

CREATE TRIGGER price_seen_insert AFTER INSERT ON events WHEN new.price_source IN (0, 2) BEGIN
    INSERT INTO price_seen VALUES (new.harness, new.model, new.ts_ms, new.ts_ms, 1)
    ON CONFLICT DO UPDATE SET first_ms = min(first_ms, excluded.first_ms),
        last_ms = max(last_ms, excluded.last_ms), requests = requests + 1;
END;

CREATE TRIGGER price_seen_delete AFTER DELETE ON events WHEN old.price_source IN (0, 2) BEGIN
    UPDATE price_seen SET requests = requests - 1 WHERE (harness, model) = (old.harness, old.model);
END;

CREATE TRIGGER price_seen_edit AFTER UPDATE OF price_source, ts_ms, harness, model ON events
WHEN (old.harness, old.model, old.ts_ms, old.price_source IN (0, 2))
 IS NOT (new.harness, new.model, new.ts_ms, new.price_source IN (0, 2)) BEGIN
    UPDATE price_seen SET requests = requests - 1
    WHERE old.price_source IN (0, 2) AND (harness, model) = (old.harness, old.model);
    INSERT INTO price_seen
    SELECT new.harness, new.model, new.ts_ms, new.ts_ms, 1 WHERE new.price_source IN (0, 2)
    ON CONFLICT DO UPDATE SET first_ms = min(first_ms, excluded.first_ms),
        last_ms = max(last_ms, excluded.last_ms), requests = requests + 1;
END;

-- A price pass applies these derived changes once per key in its transaction.
DROP TRIGGER sync_event_update;
CREATE TRIGGER sync_event_update AFTER UPDATE OF local_date, harness, model, project_id, cwd, session_id, ts_ms, input, output, cache_read, cache_write, cache_write_1h, reasoning, cost_usd ON events
WHEN old.price_patch = new.price_patch AND (
new.local_date IS NOT old.local_date
  OR new.harness IS NOT old.harness
  OR new.model IS NOT old.model
  OR new.project_id IS NOT old.project_id
  OR new.cwd IS NOT old.cwd
  OR new.session_id IS NOT old.session_id
  OR new.ts_ms IS NOT old.ts_ms
  OR new.input IS NOT old.input
  OR new.output IS NOT old.output
  OR new.cache_read IS NOT old.cache_read
  OR new.cache_write IS NOT old.cache_write
  OR new.cache_write_1h IS NOT old.cache_write_1h
  OR new.reasoning IS NOT old.reasoning
  OR new.cost_usd IS NOT old.cost_usd
) BEGIN
    INSERT INTO sync_dirty VALUES ('day', old.local_date, old.harness, old.model) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('hour', printf('%018d', old.ts_ms - ((old.ts_ms % 3600000 + 3600000) % 3600000)), old.harness, old.model) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('session', old.harness, old.session_id, '') ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('day', new.local_date, new.harness, new.model) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('hour', printf('%018d', new.ts_ms - ((new.ts_ms % 3600000 + 3600000) % 3600000)), new.harness, new.model) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('session', new.harness, new.session_id, '') ON CONFLICT DO NOTHING;
END;

DROP TRIGGER read_request_update;
CREATE TRIGGER read_request_update AFTER UPDATE OF ts_ms, harness, model, project_id, session_id,
    is_error, cost_usd, input, output, cache_read, cache_write, cache_write_1h, latency_ms ON events
WHEN old.price_patch = new.price_patch AND (
(old.ts_ms, old.harness, old.model, old.project_id, old.session_id, old.is_error, old.cost_usd,
      old.input, old.output, old.cache_read, old.cache_write, old.cache_write_1h, old.latency_ms)
 IS NOT
     (new.ts_ms, new.harness, new.model, new.project_id, new.session_id, new.is_error, new.cost_usd,
      new.input, new.output, new.cache_read, new.cache_write, new.cache_write_1h, new.latency_ms)
) BEGIN
    INSERT INTO read_request_index SELECT * FROM read_request_fields WHERE event_id = new.id
    ON CONFLICT(event_id) DO UPDATE SET ts_ms = excluded.ts_ms, harness = excluded.harness,
        model = excluded.model, project_id = excluded.project_id, session_id = excluded.session_id,
        is_error = excluded.is_error, cost_usd = excluded.cost_usd,
        total_tokens = excluded.total_tokens, latency_ms = excluded.latency_ms;
END;

DROP TRIGGER subscription_usage_edit;
CREATE TRIGGER subscription_usage_edit AFTER UPDATE OF ts_ms, harness, model, input,
    output, cache_read, cache_write, cache_write_1h, cost_usd, imported_route ON events
WHEN old.price_patch = new.price_patch AND (
old.ts_ms IS NOT new.ts_ms OR old.harness IS NOT new.harness OR old.model IS NOT new.model
  OR old.input IS NOT new.input OR old.output IS NOT new.output OR old.cache_read IS NOT new.cache_read
  OR old.cache_write IS NOT new.cache_write OR old.cache_write_1h IS NOT new.cache_write_1h
  OR old.cost_usd IS NOT new.cost_usd OR old.imported_route IS NOT new.imported_route
) BEGIN
    INSERT INTO subscription_usage_repairs VALUES (old.ts_ms / 86400000 - (old.ts_ms % 86400000 < 0), 1)
    ON CONFLICT (day) DO UPDATE SET revision = revision + 1;
    INSERT INTO subscription_usage_repairs SELECT new.ts_ms / 86400000 - (new.ts_ms % 86400000 < 0), 1
    WHERE new.ts_ms / 86400000 - (new.ts_ms % 86400000 < 0) <> old.ts_ms / 86400000 - (old.ts_ms % 86400000 < 0)
    ON CONFLICT (day) DO UPDATE SET revision = revision + 1;
END;

DROP TRIGGER quota_rate_usage_edit;
CREATE TRIGGER quota_rate_usage_edit
AFTER UPDATE OF ts_ms, local_date, harness, model, project_id, session_id, imported_route, cost_usd ON events
WHEN old.price_patch = new.price_patch AND (
(old.cost_usd > 0 OR new.cost_usd > 0) AND
    (old.ts_ms, old.local_date, old.harness, old.model, old.project_id, old.session_id, old.imported_route, old.cost_usd)
    IS NOT
    (new.ts_ms, new.local_date, new.harness, new.model, new.project_id, new.session_id, new.imported_route, new.cost_usd)
) BEGIN
    UPDATE quota_rate_revision SET usage = usage + 1 WHERE id = 1;
    INSERT INTO quota_rate_usage_changes
    SELECT old.ts_ms - ((old.ts_ms % 3600000 + 3600000) % 3600000), old.harness, old.model,
           COALESCE(old.imported_route, (
               SELECT route FROM route_logins
               WHERE harness = old.harness AND from_ms <= old.ts_ms
                 AND (to_ms IS NULL OR old.ts_ms < to_ms)
               ORDER BY from_ms DESC LIMIT 1
           ), 'unknown'), usage FROM quota_rate_revision
    WHERE id = 1 AND old.cost_usd > 0
    ON CONFLICT (hour_ms, harness, model, route) DO UPDATE SET revision = excluded.revision;
    INSERT INTO quota_rate_usage_changes
    SELECT new.ts_ms - ((new.ts_ms % 3600000 + 3600000) % 3600000), new.harness, new.model,
           COALESCE(new.imported_route, (
               SELECT route FROM route_logins
               WHERE harness = new.harness AND from_ms <= new.ts_ms
                 AND (to_ms IS NULL OR new.ts_ms < to_ms)
               ORDER BY from_ms DESC LIMIT 1
           ), 'unknown'), usage FROM quota_rate_revision
    WHERE id = 1 AND new.cost_usd > 0
    ON CONFLICT (hour_ms, harness, model, route) DO UPDATE SET revision = excluded.revision;
END;

DROP TRIGGER retained_event_count_edit;
CREATE TRIGGER retained_event_count_edit AFTER UPDATE ON events
WHEN old.price_patch = new.price_patch AND (
(old.harness, old.ts_ms, old.local_date, old.project_id, old.model, old.session_id,
      old.input, old.output, old.cache_read, old.cache_write, old.cache_write_1h, old.reasoning,
      old.cost_usd, old.cache_savings_usd, old.is_error)
 IS NOT
     (new.harness, new.ts_ms, new.local_date, new.project_id, new.model, new.session_id,
      new.input, new.output, new.cache_read, new.cache_write, new.cache_write_1h, new.reasoning,
      new.cost_usd, new.cache_savings_usd, new.is_error)
) BEGIN
    UPDATE retained_event_counts SET count = count - 1, revision = revision + 1
    WHERE harness = old.harness;
    INSERT INTO retained_event_counts VALUES (new.harness, 1, 1)
    ON CONFLICT (harness) DO UPDATE SET count = count + 1, revision = revision + 1;
END;
