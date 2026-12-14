-- Revisioned projections live beside, and never replace, the local tables.
CREATE TABLE sync_clock (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    rev INTEGER NOT NULL DEFAULT 0,
    full_rev INTEGER NOT NULL DEFAULT 0,
    seeded INTEGER NOT NULL DEFAULT 0,
    policy TEXT NOT NULL DEFAULT '[1,null]',
    pruned_on TEXT
) STRICT;
INSERT INTO sync_clock (singleton) VALUES (1);

CREATE TABLE sync_dirty (
    kind TEXT NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL, c TEXT NOT NULL,
    PRIMARY KEY (kind, a, b, c)
) STRICT, WITHOUT ROWID;

CREATE TABLE sync_login_dirty (
    harness TEXT PRIMARY KEY, since_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE sync_rows (
    kind TEXT NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL, c TEXT NOT NULL,
    row_key TEXT NOT NULL, payload TEXT, rev INTEGER NOT NULL DEFAULT 0,
    created_rev INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (kind, a, b, c, row_key)
) STRICT, WITHOUT ROWID;
CREATE INDEX sync_rows_revision ON sync_rows (rev);

CREATE TRIGGER sync_row_insert AFTER INSERT ON sync_rows BEGIN
    UPDATE sync_clock SET rev = rev + 1;
    UPDATE sync_rows SET rev = (SELECT rev FROM sync_clock), created_rev = (SELECT rev FROM sync_clock)
    WHERE (kind, a, b, c, row_key) = (new.kind, new.a, new.b, new.c, new.row_key);
END;
CREATE TRIGGER sync_row_update AFTER UPDATE OF payload ON sync_rows
WHEN new.payload IS NOT old.payload BEGIN
    UPDATE sync_clock SET rev = rev + 1;
    UPDATE sync_rows SET rev = (SELECT rev FROM sync_clock)
    WHERE (kind, a, b, c, row_key) = (new.kind, new.a, new.b, new.c, new.row_key);
END;

CREATE TABLE sync_peer_version (version TEXT PRIMARY KEY) STRICT, WITHOUT ROWID;
INSERT INTO sync_peer_version VALUES (lower(hex(randomblob(16))));
CREATE TABLE sync_peers (
    device_id TEXT PRIMARY KEY, rev INTEGER NOT NULL, meta TEXT NOT NULL
) STRICT, WITHOUT ROWID;
CREATE TABLE sync_peer_rows (
    device_id TEXT NOT NULL REFERENCES sync_peers ON DELETE CASCADE,
    row_key TEXT NOT NULL, payload TEXT NOT NULL,
    PRIMARY KEY (device_id, row_key)
) STRICT, WITHOUT ROWID;

-- Exact retained event bounds let range reads verify daily rollup coverage
-- without counting retained events again on every read.
DROP INDEX events_local_date;
CREATE INDEX events_local_date ON events (local_date, ts_ms);
CREATE TABLE retained_day_bounds (
    local_date TEXT PRIMARY KEY, event_count INTEGER NOT NULL,
    first_ms INTEGER NOT NULL, last_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
INSERT INTO retained_day_bounds
SELECT local_date, COUNT(*), MIN(ts_ms), MAX(ts_ms) FROM events GROUP BY local_date;

CREATE TRIGGER retained_day_add AFTER INSERT ON events BEGIN
    INSERT INTO retained_day_bounds VALUES (new.local_date, 1, new.ts_ms, new.ts_ms)
    ON CONFLICT (local_date) DO UPDATE SET
        event_count = event_count + 1,
        first_ms = MIN(first_ms, new.ts_ms),
        last_ms = MAX(last_ms, new.ts_ms);
END;
CREATE TRIGGER retained_day_remove AFTER DELETE ON events BEGIN
    UPDATE retained_day_bounds
    SET event_count = event_count - 1,
        first_ms = CASE WHEN first_ms = old.ts_ms THEN COALESCE((
            SELECT ts_ms FROM events WHERE local_date = old.local_date ORDER BY ts_ms LIMIT 1
        ), 0) ELSE first_ms END,
        last_ms = CASE WHEN last_ms = old.ts_ms THEN COALESCE((
            SELECT ts_ms FROM events WHERE local_date = old.local_date ORDER BY ts_ms DESC LIMIT 1
        ), 0) ELSE last_ms END
    WHERE local_date = old.local_date;
    DELETE FROM retained_day_bounds WHERE local_date = old.local_date AND event_count = 0;
END;
CREATE TRIGGER retained_day_move AFTER UPDATE OF local_date, ts_ms ON events
WHEN old.local_date IS NOT new.local_date OR old.ts_ms IS NOT new.ts_ms
BEGIN
    UPDATE retained_day_bounds
    SET event_count = event_count - 1,
        first_ms = CASE WHEN first_ms = old.ts_ms THEN COALESCE((
            SELECT ts_ms FROM events WHERE local_date = old.local_date ORDER BY ts_ms LIMIT 1
        ), 0) ELSE first_ms END,
        last_ms = CASE WHEN last_ms = old.ts_ms THEN COALESCE((
            SELECT ts_ms FROM events WHERE local_date = old.local_date ORDER BY ts_ms DESC LIMIT 1
        ), 0) ELSE last_ms END
    WHERE local_date = old.local_date;
    DELETE FROM retained_day_bounds WHERE local_date = old.local_date AND event_count = 0;
    INSERT INTO retained_day_bounds VALUES (new.local_date, 1, new.ts_ms, new.ts_ms)
    ON CONFLICT (local_date) DO UPDATE SET
        event_count = event_count + 1,
        first_ms = MIN(first_ms, new.ts_ms),
        last_ms = MAX(last_ms, new.ts_ms);
END;

-- The row builders only revisit indexed partitions touched by the transaction.
CREATE TRIGGER sync_event_insert AFTER INSERT ON events BEGIN
    INSERT INTO sync_dirty VALUES ('day', new.local_date, new.harness, new.model) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('hour', printf('%018d', new.ts_ms - ((new.ts_ms % 3600000 + 3600000) % 3600000)), new.harness, new.model) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('session', new.harness, new.session_id, '') ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER sync_event_update AFTER UPDATE OF local_date, harness, model, project_id, cwd, session_id, ts_ms, input, output, cache_read, cache_write, cache_write_1h, reasoning, cost_usd ON events
WHEN new.local_date IS NOT old.local_date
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
  OR new.cost_usd IS NOT old.cost_usd BEGIN
    INSERT INTO sync_dirty VALUES ('day', old.local_date, old.harness, old.model) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('hour', printf('%018d', old.ts_ms - ((old.ts_ms % 3600000 + 3600000) % 3600000)), old.harness, old.model) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('session', old.harness, old.session_id, '') ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('day', new.local_date, new.harness, new.model) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('hour', printf('%018d', new.ts_ms - ((new.ts_ms % 3600000 + 3600000) % 3600000)), new.harness, new.model) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('session', new.harness, new.session_id, '') ON CONFLICT DO NOTHING;
END;

-- Prune retained session detail without removing its historical daily usage.
CREATE TRIGGER sync_event_delete AFTER DELETE ON events
BEGIN
    INSERT INTO sync_dirty VALUES ('session', old.harness, old.session_id, '') ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER sync_session_insert AFTER INSERT ON sessions BEGIN
    INSERT INTO sync_dirty VALUES ('session', new.harness, new.session_id, '') ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER sync_session_update AFTER UPDATE OF project_id, started_ms, last_active_ms ON sessions
WHEN new.project_id IS NOT old.project_id
  OR new.started_ms IS NOT old.started_ms
  OR new.last_active_ms IS NOT old.last_active_ms BEGIN
    INSERT INTO sync_dirty VALUES ('session', new.harness, new.session_id, '') ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER sync_quota_insert AFTER INSERT ON quota_snapshots BEGIN
    INSERT INTO sync_dirty VALUES ('quota', new.harness, new.account_key, '') ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER sync_quota_update AFTER UPDATE ON quota_snapshots BEGIN
    INSERT INTO sync_dirty VALUES ('quota', old.harness, old.account_key, '') ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('quota', new.harness, new.account_key, '') ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER sync_quota_delete AFTER DELETE ON quota_snapshots BEGIN
    INSERT INTO sync_dirty VALUES ('quota', old.harness, old.account_key, '') ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER sync_plan_insert AFTER INSERT ON plan_history BEGIN
    INSERT INTO sync_dirty VALUES ('plan', new.harness, new.account_key, CAST(new.at_ms AS TEXT)) ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER sync_plan_update AFTER UPDATE ON plan_history BEGIN
    INSERT INTO sync_dirty VALUES ('plan', old.harness, old.account_key, CAST(old.at_ms AS TEXT)) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('plan', new.harness, new.account_key, CAST(new.at_ms AS TEXT)) ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER sync_plan_delete AFTER DELETE ON plan_history BEGIN
    INSERT INTO sync_dirty VALUES ('plan', old.harness, old.account_key, CAST(old.at_ms AS TEXT)) ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER sync_daily_project AFTER UPDATE OF project_id ON daily_rollups
WHEN new.project_id IS NOT old.project_id BEGIN
    INSERT INTO sync_dirty VALUES ('day', new.local_date, new.harness, new.model) ON CONFLICT DO NOTHING;
END;


-- Labels are a separate projection so a rename does not retransmit usage.
CREATE TRIGGER sync_project_update AFTER UPDATE OF name, base_name, root_path ON projects
WHEN new.name IS NOT old.name OR new.base_name IS NOT old.base_name OR new.root_path IS NOT old.root_path
BEGIN
    INSERT INTO sync_dirty VALUES ('project', new.id, '', '') ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER sync_project_insert AFTER INSERT ON projects BEGIN
    INSERT INTO sync_dirty VALUES ('project', new.id, '', '') ON CONFLICT DO NOTHING;
END;

CREATE INDEX sync_project_reference ON sync_rows (json_extract(payload, '$.project_id'));
