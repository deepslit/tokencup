-- Local usage is one partition. Peer devices already supply hourly and
-- daily summaries. Account ownership is joined by timestamp at read time
-- because the login timeline can be repaired retroactively.
CREATE TABLE read_hour_usage (
    hour_ms INTEGER NOT NULL, local_date TEXT NOT NULL,
    harness TEXT NOT NULL, project_key TEXT NOT NULL, model TEXT NOT NULL,
    weekday INTEGER NOT NULL, local_hour INTEGER NOT NULL,
    first_ms INTEGER NOT NULL, last_ms INTEGER NOT NULL,
    requests INTEGER NOT NULL, errors INTEGER NOT NULL,
    input INTEGER NOT NULL, output INTEGER NOT NULL, cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL, cache_write_1h INTEGER NOT NULL, reasoning INTEGER NOT NULL,
    cost_usd REAL NOT NULL, cache_savings_usd REAL NOT NULL, duration_ms INTEGER NOT NULL,
    PRIMARY KEY (hour_ms, local_date, harness, project_key, model, weekday, local_hour)
) STRICT, WITHOUT ROWID;
CREATE INDEX read_hour_date ON read_hour_usage (local_date);
CREATE VIEW read_hours AS SELECT *, NULLIF(project_key, '') AS project_id FROM read_hour_usage;

CREATE TABLE read_hour_tools (
    hour_ms INTEGER NOT NULL, local_date TEXT NOT NULL,
    harness TEXT NOT NULL, project_key TEXT NOT NULL, model TEXT NOT NULL,
    name TEXT NOT NULL, requests INTEGER NOT NULL,
    PRIMARY KEY (hour_ms, local_date, harness, project_key, model, name)
) STRICT, WITHOUT ROWID;
CREATE INDEX read_tool_date ON read_hour_tools (local_date);
CREATE VIEW read_tools AS SELECT *, NULLIF(project_key, '') AS project_id FROM read_hour_tools;

-- Exact timing histograms are packed into chunks. Appending a chunk leaves
-- prior samples untouched, and combining chunks preserves arbitrary-range medians.
CREATE TABLE read_timing_chunks (
    hour_ms INTEGER NOT NULL, local_date TEXT NOT NULL,
    harness TEXT NOT NULL, project_id TEXT, model TEXT NOT NULL, samples BLOB NOT NULL
) STRICT;
CREATE INDEX read_timing_hour ON read_timing_chunks (hour_ms);
CREATE INDEX read_timing_date ON read_timing_chunks (local_date);
CREATE INDEX sessions_rated ON sessions (harness, session_id) WHERE rating IN (-1, 1);

CREATE TABLE read_session_hours (
    harness TEXT NOT NULL, session_id TEXT NOT NULL, hour_ms INTEGER NOT NULL, local_date TEXT NOT NULL,
    project_key TEXT NOT NULL, model TEXT NOT NULL, first_ms INTEGER NOT NULL, last_ms INTEGER NOT NULL,
    first_event BLOB NOT NULL,
    requests INTEGER NOT NULL, tool_calls INTEGER NOT NULL, cost_usd REAL NOT NULL,
    input INTEGER NOT NULL, output INTEGER NOT NULL, cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL, cache_write_1h INTEGER NOT NULL, reasoning INTEGER NOT NULL,
    PRIMARY KEY (harness, session_id, hour_ms, local_date, project_key, model)
) STRICT, WITHOUT ROWID;
CREATE INDEX read_session_date ON read_session_hours (local_date);
CREATE INDEX read_session_hour ON read_session_hours (hour_ms, first_ms, last_ms);

-- All queues are drained in the transaction that changed event detail.
-- Inserts contribute once. Replacements and deletions rebuild their dates
-- so removals of extrema or the last occurrence of a sample remain exact.
CREATE TABLE read_pending (event_row INTEGER PRIMARY KEY) STRICT;
CREATE TABLE read_dirty_days (local_date TEXT PRIMARY KEY) STRICT, WITHOUT ROWID;
CREATE TRIGGER read_event_insert AFTER INSERT ON events BEGIN
    INSERT INTO read_pending VALUES (new.rowid) ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER read_event_update AFTER UPDATE ON events
WHEN (old.local_date, old.local_hour, old.weekday, old.ts_ms, old.harness, old.project_id,
      old.model, old.input, old.output, old.cache_read, old.cache_write, old.cache_write_1h,
      old.reasoning, old.is_error, old.cost_usd, old.cache_savings_usd,
      old.ttft_ms, old.latency_ms, old.timing_estimated, old.tool_names, old.session_id, old.tool_calls)
 IS NOT
     (new.local_date, new.local_hour, new.weekday, new.ts_ms, new.harness, new.project_id,
      new.model, new.input, new.output, new.cache_read, new.cache_write, new.cache_write_1h,
      new.reasoning, new.is_error, new.cost_usd, new.cache_savings_usd,
      new.ttft_ms, new.latency_ms, new.timing_estimated, new.tool_names, new.session_id, new.tool_calls)
BEGIN
    INSERT INTO read_dirty_days VALUES (old.local_date), (new.local_date) ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER read_event_delete AFTER DELETE ON events BEGIN
    DELETE FROM read_pending WHERE event_row = old.rowid;
    INSERT INTO read_dirty_days VALUES (old.local_date) ON CONFLICT DO NOTHING;
END;

CREATE VIEW read_changed_events AS
SELECT e.*, ts_ms - ((ts_ms % 3600000 + 3600000) % 3600000) AS hour_ms,
       COALESCE(project_id, '') AS project_key
FROM (
    SELECT e.rowid AS event_row, e.* FROM read_pending p CROSS JOIN events e ON e.rowid = p.event_row
    WHERE e.local_date NOT IN (SELECT local_date FROM read_dirty_days)
    UNION ALL
    SELECT e.rowid, e.* FROM read_dirty_days d CROSS JOIN events e INDEXED BY events_local_date
    ON e.local_date = d.local_date
) e;

INSERT INTO read_dirty_days SELECT DISTINCT local_date FROM events;

-- Replaying hide rules in order means the latest rule for a project wins.
DELETE FROM project_rules
WHERE json_extract(action, '$.kind') = 'hide'
  AND seq NOT IN (
      SELECT MAX(seq) FROM project_rules WHERE json_extract(action, '$.kind') = 'hide'
      GROUP BY json_extract(action, '$.projectId')
  );
