CREATE TABLE IF NOT EXISTS retained_event_counts (
    harness TEXT PRIMARY KEY,
    count INTEGER NOT NULL,
    revision INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

INSERT INTO retained_event_counts
SELECT harness, COUNT(*), 0 FROM events GROUP BY harness
ON CONFLICT (harness) DO UPDATE SET count = excluded.count;

CREATE TRIGGER IF NOT EXISTS retained_event_count_insert AFTER INSERT ON events BEGIN
    INSERT INTO retained_event_counts VALUES (new.harness, 1, 1)
    ON CONFLICT (harness) DO UPDATE SET count = count + 1, revision = revision + 1;
END;

CREATE TRIGGER IF NOT EXISTS retained_event_count_delete AFTER DELETE ON events BEGIN
    UPDATE retained_event_counts SET count = count - 1, revision = revision + 1
    WHERE harness = old.harness;
END;

CREATE TRIGGER IF NOT EXISTS retained_event_count_edit AFTER UPDATE ON events
WHEN (old.harness, old.ts_ms, old.local_date, old.project_id, old.model, old.session_id,
      old.input, old.output, old.cache_read, old.cache_write, old.cache_write_1h, old.reasoning,
      old.cost_usd, old.cache_savings_usd, old.is_error)
 IS NOT
     (new.harness, new.ts_ms, new.local_date, new.project_id, new.model, new.session_id,
      new.input, new.output, new.cache_read, new.cache_write, new.cache_write_1h, new.reasoning,
      new.cost_usd, new.cache_savings_usd, new.is_error)
BEGIN
    UPDATE retained_event_counts SET count = count - 1, revision = revision + 1
    WHERE harness = old.harness;
    INSERT INTO retained_event_counts VALUES (new.harness, 1, 1)
    ON CONFLICT (harness) DO UPDATE SET count = count + 1, revision = revision + 1;
END;

CREATE TABLE IF NOT EXISTS overview_meta_revision (
    revision INTEGER NOT NULL
) STRICT;
INSERT INTO overview_meta_revision SELECT 0
WHERE NOT EXISTS (SELECT 1 FROM overview_meta_revision);

CREATE TRIGGER IF NOT EXISTS overview_project_name AFTER UPDATE OF name ON projects
WHEN old.name IS NOT new.name BEGIN
    UPDATE overview_meta_revision SET revision = revision + 1;
END;

-- Peer deduplication also observes local sessions with no project mapping.
CREATE TRIGGER IF NOT EXISTS overview_session_insert AFTER INSERT ON sessions
WHEN new.project_id IS NULL BEGIN
    UPDATE overview_meta_revision SET revision = revision + 1;
END;

CREATE TRIGGER IF NOT EXISTS overview_session_delete AFTER DELETE ON sessions
WHEN old.project_id IS NULL BEGIN
    UPDATE overview_meta_revision SET revision = revision + 1;
END;
