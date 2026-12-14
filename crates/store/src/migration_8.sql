ALTER TABLE events ADD COLUMN imported INTEGER NOT NULL DEFAULT 0;
CREATE INDEX events_imported_session ON events (harness, session_id) WHERE imported = 1;
CREATE INDEX rollup_sessions_identity ON rollup_sessions (harness, session_id);

-- Backfill accounts for new retained rows and sync partitions once per page.
DROP TRIGGER retained_day_add;
CREATE TRIGGER retained_day_add AFTER INSERT ON events WHEN new.imported = 0 BEGIN
    INSERT INTO retained_day_bounds VALUES (new.local_date, 1, new.ts_ms, new.ts_ms)
    ON CONFLICT (local_date) DO UPDATE SET
        event_count = event_count + 1,
        first_ms = MIN(first_ms, new.ts_ms),
        last_ms = MAX(last_ms, new.ts_ms);
END;

DROP TRIGGER sync_event_insert;
CREATE TRIGGER sync_event_insert AFTER INSERT ON events WHEN new.imported = 0 BEGIN
    INSERT INTO sync_dirty VALUES ('day', new.local_date, new.harness, new.model) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('hour', printf('%018d', new.ts_ms - ((new.ts_ms % 3600000 + 3600000) % 3600000)), new.harness, new.model) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('session', new.harness, new.session_id, '') ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER sync_imported_event_delete AFTER DELETE ON events WHEN old.imported = 1
BEGIN
    INSERT INTO sync_dirty VALUES ('day', old.local_date, old.harness, old.model) ON CONFLICT DO NOTHING;
    INSERT INTO sync_dirty VALUES ('hour', printf('%018d', old.ts_ms - ((old.ts_ms % 3600000 + 3600000) % 3600000)), old.harness, old.model) ON CONFLICT DO NOTHING;
END;
