-- Verifiable parent-child session attribution, subagent roles, Guardian classification,
-- and session-level default reasoning effort. Kept in a companion WITHOUT ROWID table so
-- non-multi-agent sessions pay zero storage overhead and schema rewinds stay idempotent.
CREATE TABLE IF NOT EXISTS session_lineages (
    harness TEXT NOT NULL,
    session_id TEXT NOT NULL,
    parent_session_id TEXT,
    agent_role TEXT,
    agent_path TEXT,
    session_kind TEXT,
    effort TEXT,
    PRIMARY KEY (harness, session_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS session_lineages_parent
    ON session_lineages (harness, parent_session_id)
    WHERE parent_session_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS sessions_project_active
    ON sessions (project_id, last_active_ms DESC);

CREATE TRIGGER IF NOT EXISTS session_lineages_cleanup AFTER DELETE ON sessions BEGIN
    DELETE FROM session_lineages
    WHERE harness = old.harness AND session_id = old.session_id
      AND NOT EXISTS (SELECT 1 FROM events e INDEXED BY events_session
                      WHERE e.harness = old.harness AND e.session_id = old.session_id);
END;
