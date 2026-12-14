CREATE TABLE IF NOT EXISTS quota_rate_pools (
    id TEXT PRIMARY KEY NOT NULL,
    state TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS quota_rate_rises (
    pool TEXT NOT NULL,
    plan TEXT NOT NULL,
    through_ms INTEGER NOT NULL,
    ordinal INTEGER NOT NULL,
    from_ms INTEGER NOT NULL,
    window_ms INTEGER NOT NULL,
    percent REAL NOT NULL,
    PRIMARY KEY (pool, plan, through_ms, ordinal)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS quota_rate_evidence (
    pool TEXT NOT NULL,
    plan TEXT NOT NULL,
    history TEXT NOT NULL,
    PRIMARY KEY (pool, plan)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS quota_rate_revision (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    usage INTEGER NOT NULL DEFAULT 0,
    fit INTEGER NOT NULL DEFAULT 0,
    reading INTEGER NOT NULL DEFAULT 0,
    attribution INTEGER NOT NULL DEFAULT 0,
    snapshot_edits INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT OR IGNORE INTO quota_rate_revision (id) VALUES (1);

CREATE TABLE IF NOT EXISTS quota_rate_usage_changes (
    hour_ms INTEGER NOT NULL,
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    route TEXT NOT NULL,
    revision INTEGER NOT NULL,
    PRIMARY KEY (hour_ms, harness, model, route)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS quota_rate_usage_changes_revision ON quota_rate_usage_changes(revision);

-- Only changes to billable usage advance this stamp. Account and route
-- boundaries are applied to the existing hourly cost rollups in the read model.
CREATE TRIGGER IF NOT EXISTS quota_rate_usage_insert AFTER INSERT ON events
WHEN new.cost_usd > 0 BEGIN
    UPDATE quota_rate_revision SET usage = usage + 1 WHERE id = 1;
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
CREATE TRIGGER IF NOT EXISTS quota_rate_usage_delete AFTER DELETE ON events
WHEN old.cost_usd > 0 BEGIN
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
END;
CREATE TRIGGER IF NOT EXISTS quota_rate_usage_edit
AFTER UPDATE OF ts_ms, local_date, harness, model, project_id, session_id, imported_route, cost_usd ON events
WHEN (old.cost_usd > 0 OR new.cost_usd > 0) AND
    (old.ts_ms, old.local_date, old.harness, old.model, old.project_id, old.session_id, old.imported_route, old.cost_usd)
    IS NOT
    (new.ts_ms, new.local_date, new.harness, new.model, new.project_id, new.session_id, new.imported_route, new.cost_usd)
BEGIN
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
CREATE TRIGGER IF NOT EXISTS quota_rate_login_insert AFTER INSERT ON account_logins BEGIN
    UPDATE quota_rate_revision SET attribution = attribution + 1 WHERE id = 1;
END;
CREATE TRIGGER IF NOT EXISTS quota_rate_login_update AFTER UPDATE ON account_logins BEGIN
    UPDATE quota_rate_revision SET attribution = attribution + 1 WHERE id = 1;
END;
CREATE TRIGGER IF NOT EXISTS quota_rate_login_delete AFTER DELETE ON account_logins BEGIN
    UPDATE quota_rate_revision SET attribution = attribution + 1 WHERE id = 1;
END;
CREATE TRIGGER IF NOT EXISTS quota_rate_snapshot_edit
AFTER UPDATE OF harness, account_key, fetched_ms, payload ON quota_snapshots
WHEN (old.harness, old.account_key, old.fetched_ms, old.payload)
 IS NOT (new.harness, new.account_key, new.fetched_ms, new.payload)
BEGIN
    UPDATE quota_rate_revision SET snapshot_edits = snapshot_edits + 1 WHERE id = 1;
END;
CREATE TRIGGER IF NOT EXISTS quota_rate_snapshot_delete AFTER DELETE ON quota_snapshots BEGIN
    UPDATE quota_rate_revision SET snapshot_edits = snapshot_edits + 1 WHERE id = 1;
END;
