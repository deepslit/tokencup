ALTER TABLE events ADD COLUMN capture_observed INTEGER;
ALTER TABLE events ADD COLUMN error_kind INTEGER;
ALTER TABLE events ADD COLUMN effort TEXT;
CREATE INDEX events_error_kind_time ON events(ts_ms) WHERE error_kind IS NOT NULL;

CREATE TABLE captured_turns (
    harness TEXT NOT NULL, session_id TEXT NOT NULL, source_id TEXT NOT NULL, id TEXT NOT NULL,
    started_ms INTEGER NOT NULL, ended_ms INTEGER NOT NULL, prompts INTEGER NOT NULL,
    prompt_chars INTEGER NOT NULL, generation_ms INTEGER NOT NULL, tool_ms INTEGER NOT NULL,
    other_ms INTEGER NOT NULL, model_calls INTEGER NOT NULL, tool_calls INTEGER NOT NULL,
    outcome TEXT NOT NULL,
    PRIMARY KEY(harness, session_id, source_id, id)
) STRICT, WITHOUT ROWID;
CREATE INDEX captured_turns_time ON captured_turns(started_ms);

CREATE TABLE captured_tools (
    harness TEXT NOT NULL, session_id TEXT NOT NULL, source_id TEXT NOT NULL, id TEXT NOT NULL,
    turn_id TEXT, name TEXT NOT NULL, started_ms INTEGER NOT NULL,
    ended_ms INTEGER, success INTEGER, command TEXT,
    PRIMARY KEY(harness, session_id, source_id, id)
) STRICT, WITHOUT ROWID;
CREATE INDEX captured_tools_time ON captured_tools(started_ms);

CREATE TABLE captured_edits (
    harness TEXT NOT NULL, session_id TEXT NOT NULL, source_id TEXT NOT NULL, tool_id TEXT NOT NULL,
    path TEXT NOT NULL, extension TEXT, lines_added INTEGER NOT NULL, lines_removed INTEGER NOT NULL,
    PRIMARY KEY(harness, session_id, source_id, tool_id, path),
    FOREIGN KEY (harness, session_id, source_id, tool_id)
      REFERENCES captured_tools(harness, session_id, source_id, id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE captured_session_facts (
    harness TEXT NOT NULL, session_id TEXT NOT NULL, source_id TEXT NOT NULL, id TEXT NOT NULL,
    ts_ms INTEGER NOT NULL, kind TEXT NOT NULL, trigger TEXT, duration_ms INTEGER,
    PRIMARY KEY(harness, session_id, source_id, id)
) STRICT, WITHOUT ROWID;
CREATE INDEX captured_session_facts_time ON captured_session_facts(ts_ms);

CREATE TABLE captured_session_models (
    harness TEXT NOT NULL, session_id TEXT NOT NULL, model TEXT NOT NULL,
    peak_context INTEGER NOT NULL,
    PRIMARY KEY(harness, session_id, model)
) STRICT, WITHOUT ROWID;

CREATE TABLE read_hour_error_kinds (
    hour_ms INTEGER NOT NULL, local_date TEXT NOT NULL, harness TEXT NOT NULL, project_key TEXT NOT NULL,
    model TEXT NOT NULL, route TEXT NOT NULL, error_kind INTEGER NOT NULL, requests INTEGER NOT NULL,
    PRIMARY KEY(hour_ms, local_date, harness, project_key, model, route, error_kind)
) STRICT, WITHOUT ROWID;
CREATE INDEX read_hour_error_kinds_date ON read_hour_error_kinds(local_date);
CREATE VIEW read_error_hours AS
SELECT *, NULLIF(project_key, '') AS project_id FROM read_hour_error_kinds;

CREATE TABLE archived_daily_error_kinds (
    local_date TEXT NOT NULL, harness TEXT NOT NULL, cwd TEXT NOT NULL, model TEXT NOT NULL,
    route TEXT NOT NULL, error_kind INTEGER NOT NULL, requests INTEGER NOT NULL,
    PRIMARY KEY(local_date, harness, cwd, model, route, error_kind)
) STRICT, WITHOUT ROWID;

CREATE TRIGGER read_error_kind_update AFTER UPDATE OF error_kind ON events
WHEN old.error_kind IS NOT new.error_kind BEGIN
    INSERT INTO read_dirty_days VALUES (old.local_date), (new.local_date) ON CONFLICT DO NOTHING;
END;
