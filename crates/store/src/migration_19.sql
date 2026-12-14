-- Appended rows use the event rowid cursor. These revisions mark days whose
-- existing contributions must be read again, including both ends of a move.
CREATE TABLE subscription_usage_repairs (
    day INTEGER PRIMARY KEY,
    revision INTEGER NOT NULL
) STRICT;

CREATE TABLE subscription_usage_revision (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    rowid_epoch INTEGER NOT NULL DEFAULT 0,
    routes INTEGER NOT NULL DEFAULT 0,
    quota_edits INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO subscription_usage_revision (id) VALUES (1);

CREATE TRIGGER subscription_usage_edit AFTER UPDATE OF ts_ms, harness, model, input,
    output, cache_read, cache_write, cache_write_1h, cost_usd, imported_route ON events
WHEN old.ts_ms IS NOT new.ts_ms OR old.harness IS NOT new.harness OR old.model IS NOT new.model
  OR old.input IS NOT new.input OR old.output IS NOT new.output OR old.cache_read IS NOT new.cache_read
  OR old.cache_write IS NOT new.cache_write OR old.cache_write_1h IS NOT new.cache_write_1h
  OR old.cost_usd IS NOT new.cost_usd OR old.imported_route IS NOT new.imported_route
BEGIN
    INSERT INTO subscription_usage_repairs VALUES (old.ts_ms / 86400000 - (old.ts_ms % 86400000 < 0), 1)
    ON CONFLICT (day) DO UPDATE SET revision = revision + 1;
    INSERT INTO subscription_usage_repairs SELECT new.ts_ms / 86400000 - (new.ts_ms % 86400000 < 0), 1
    WHERE new.ts_ms / 86400000 - (new.ts_ms % 86400000 < 0) <> old.ts_ms / 86400000 - (old.ts_ms % 86400000 < 0)
    ON CONFLICT (day) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER subscription_usage_delete AFTER DELETE ON events BEGIN
    INSERT INTO subscription_usage_repairs VALUES (old.ts_ms / 86400000 - (old.ts_ms % 86400000 < 0), 1)
    ON CONFLICT (day) DO UPDATE SET revision = revision + 1;
    -- If SQLite can reuse a deleted rowid, cursors from before the delete
    -- can no longer distinguish every new row from an old one.
    UPDATE subscription_usage_revision SET rowid_epoch = rowid_epoch + 1
    WHERE id = 1 AND old.rowid > COALESCE((SELECT MAX(rowid) FROM events), 0);
END;

CREATE TRIGGER subscription_usage_route_insert AFTER INSERT ON route_logins BEGIN
    UPDATE subscription_usage_revision SET routes = routes + 1 WHERE id = 1;
END;
CREATE TRIGGER subscription_usage_route_update AFTER UPDATE ON route_logins BEGIN
    UPDATE subscription_usage_revision SET routes = routes + 1 WHERE id = 1;
END;
CREATE TRIGGER subscription_usage_route_delete AFTER DELETE ON route_logins BEGIN
    UPDATE subscription_usage_revision SET routes = routes + 1 WHERE id = 1;
END;

-- Inserts advance the quota rowid. Rekeys and removals can change attribution
-- or first evidence without advancing it.
CREATE TRIGGER subscription_usage_quota_edit AFTER UPDATE ON quota_snapshots BEGIN
    UPDATE subscription_usage_revision SET quota_edits = quota_edits + 1 WHERE id = 1;
END;
CREATE TRIGGER subscription_usage_quota_delete AFTER DELETE ON quota_snapshots BEGIN
    UPDATE subscription_usage_revision SET quota_edits = quota_edits + 1 WHERE id = 1;
END;

-- Official Codex plan history can resolve the legacy default account.
CREATE TRIGGER subscription_usage_plan_insert AFTER INSERT ON plan_history WHEN new.harness = 'codex' BEGIN
    UPDATE subscription_usage_revision SET quota_edits = quota_edits + 1 WHERE id = 1;
END;
CREATE TRIGGER subscription_usage_plan_edit AFTER UPDATE ON plan_history WHEN old.harness = 'codex' OR new.harness = 'codex' BEGIN
    UPDATE subscription_usage_revision SET quota_edits = quota_edits + 1 WHERE id = 1;
END;
CREATE TRIGGER subscription_usage_plan_delete AFTER DELETE ON plan_history WHEN old.harness = 'codex' BEGIN
    UPDATE subscription_usage_revision SET quota_edits = quota_edits + 1 WHERE id = 1;
END;
