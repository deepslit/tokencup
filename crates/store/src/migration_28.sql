-- Same-session sub-agent attribution for harnesses whose sub-agents share one
-- `session_id` (Claude Code `subagents/`, Kimi Code `agents/<id>/wire.jsonl`,
-- ZCode rolled-in subagent sessions). Kept in a companion WITHOUT ROWID table so
-- standalone sessions pay zero storage overhead.
CREATE TABLE IF NOT EXISTS event_agents (
    event_id TEXT PRIMARY KEY,
    harness TEXT NOT NULL,
    session_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    parent_agent_id TEXT,
    agent_role TEXT,
    agent_path TEXT
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS event_agents_session
    ON event_agents (harness, session_id, agent_id);

CREATE TRIGGER IF NOT EXISTS event_agents_cleanup AFTER DELETE ON events BEGIN
    DELETE FROM event_agents WHERE event_id = old.id;
END;

-- Verifiable parent tool-call spawn claims (`call_id -> child_session_id`, e.g.
-- Gemini CLI `toolCalls[].{id, agentId}`) used to reject conflicting parent links.
CREATE TABLE IF NOT EXISTS session_spawn_claims (
    harness TEXT NOT NULL,
    parent_session_id TEXT NOT NULL,
    call_id TEXT NOT NULL,
    child_session_id TEXT NOT NULL,
    PRIMARY KEY (harness, parent_session_id, call_id)
) STRICT, WITHOUT ROWID;

-- Invalidate the hourly session rollup if a replay or upsert updates an event's effort.
CREATE TRIGGER IF NOT EXISTS read_event_effort_update AFTER UPDATE OF effort ON events
WHEN old.effort IS NOT new.effort BEGIN
    INSERT INTO read_dirty_hours
    SELECT new.ts_ms - ((new.ts_ms % 3600000 + 3600000) % 3600000), new.local_date, new.harness
    WHERE NOT EXISTS (SELECT 1 FROM read_pending WHERE event_row = old.rowid)
    ON CONFLICT DO NOTHING;
END;

-- Partial index so fast search paths can locate sessions with missing cwd metadata in O(1)
-- without scanning populated sessions.
CREATE INDEX IF NOT EXISTS sessions_null_cwd
    ON sessions (harness, session_id)
    WHERE cwd IS NULL;

-- Companion set of event-backed sessions that currently have no row in `sessions`.
-- Empty on normal databases; enables O(1) coverage of event-only sessions in seed-first search.
CREATE TABLE IF NOT EXISTS event_only_sessions (
    harness TEXT NOT NULL,
    session_id TEXT NOT NULL,
    PRIMARY KEY (harness, session_id)
) STRICT, WITHOUT ROWID;

CREATE TRIGGER IF NOT EXISTS event_only_sessions_route_insert
    AFTER INSERT ON read_session_hours_routes
    WHEN NOT EXISTS (
        SELECT 1 FROM sessions m
        WHERE m.harness = new.harness AND m.session_id = new.session_id
    )
BEGIN
    INSERT OR IGNORE INTO event_only_sessions (harness, session_id)
    VALUES (new.harness, new.session_id);
END;

CREATE TRIGGER IF NOT EXISTS event_only_sessions_route_delete
    AFTER DELETE ON read_session_hours_routes
    WHEN NOT EXISTS (
        SELECT 1 FROM read_session_hours_routes r
        WHERE r.harness = old.harness AND r.session_id = old.session_id
    ) AND NOT EXISTS (
        SELECT 1 FROM read_session_hours r
        WHERE r.harness = old.harness AND r.session_id = old.session_id
    )
BEGIN
    DELETE FROM event_only_sessions
    WHERE harness = old.harness AND session_id = old.session_id;
END;

CREATE TRIGGER IF NOT EXISTS event_only_sessions_legacy_insert
    AFTER INSERT ON read_session_hours
    WHEN NOT EXISTS (
        SELECT 1 FROM sessions m
        WHERE m.harness = new.harness AND m.session_id = new.session_id
    )
BEGIN
    INSERT OR IGNORE INTO event_only_sessions (harness, session_id)
    VALUES (new.harness, new.session_id);
END;

CREATE TRIGGER IF NOT EXISTS event_only_sessions_legacy_delete
    AFTER DELETE ON read_session_hours
    WHEN NOT EXISTS (
        SELECT 1 FROM read_session_hours_routes r
        WHERE r.harness = old.harness AND r.session_id = old.session_id
    ) AND NOT EXISTS (
        SELECT 1 FROM read_session_hours r
        WHERE r.harness = old.harness AND r.session_id = old.session_id
    )
BEGIN
    DELETE FROM event_only_sessions
    WHERE harness = old.harness AND session_id = old.session_id;
END;

CREATE TRIGGER IF NOT EXISTS event_only_sessions_meta_insert
    AFTER INSERT ON sessions
    WHEN EXISTS (SELECT 1 FROM event_only_sessions)
BEGIN
    DELETE FROM event_only_sessions
    WHERE harness = new.harness AND session_id = new.session_id;
END;

CREATE TRIGGER IF NOT EXISTS event_only_sessions_meta_delete
    AFTER DELETE ON sessions
    WHEN EXISTS (
        SELECT 1 FROM read_session_hours_routes r
        WHERE r.harness = old.harness AND r.session_id = old.session_id
    ) OR EXISTS (
        SELECT 1 FROM read_session_hours r
        WHERE r.harness = old.harness AND r.session_id = old.session_id
    )
BEGIN
    INSERT OR IGNORE INTO event_only_sessions (harness, session_id)
    VALUES (old.harness, old.session_id);
END;

