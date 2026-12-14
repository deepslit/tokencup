CREATE TABLE events (
    id TEXT PRIMARY KEY NOT NULL,
    harness TEXT NOT NULL,
    session_id TEXT NOT NULL,
    project_path TEXT,
    git_branch TEXT,
    model TEXT NOT NULL,
    ts_ms INTEGER NOT NULL,
    input INTEGER NOT NULL,
    output INTEGER NOT NULL,
    cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    cache_write_1h INTEGER NOT NULL,
    reasoning INTEGER NOT NULL,
    cost_usd REAL,
    latency_ms INTEGER,
    ttft_ms INTEGER,
    timing_estimated INTEGER NOT NULL,
    tool_calls INTEGER NOT NULL,
    tool_names TEXT NOT NULL,
    is_error INTEGER NOT NULL,
    is_subagent INTEGER NOT NULL,
    local_date TEXT NOT NULL,
    local_hour INTEGER NOT NULL,
    weekday INTEGER NOT NULL,
    cache_savings_usd REAL NOT NULL,
    priced INTEGER NOT NULL
) STRICT;
CREATE INDEX events_ts ON events (ts_ms);
CREATE INDEX events_project_ts ON events (project_path, ts_ms);
CREATE INDEX events_session ON events (harness, session_id, ts_ms);
CREATE INDEX events_model_ts ON events (model, ts_ms);
CREATE INDEX events_local_date ON events (local_date);

CREATE TABLE sessions (
    harness TEXT NOT NULL,
    session_id TEXT NOT NULL,
    project_path TEXT,
    git_branch TEXT,
    title TEXT,
    started_ms INTEGER NOT NULL,
    last_active_ms INTEGER NOT NULL,
    source_path TEXT,
    rating INTEGER,
    PRIMARY KEY (harness, session_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE cursors (
    key TEXT PRIMARY KEY,
    byte_offset INTEGER NOT NULL,
    mtime_ms INTEGER NOT NULL,
    tail_fingerprint INTEGER NOT NULL,
    parser_state TEXT
) STRICT, WITHOUT ROWID;

CREATE TABLE quota_snapshots (
    id INTEGER PRIMARY KEY,
    harness TEXT NOT NULL,
    account_key TEXT NOT NULL,
    fetched_ms INTEGER NOT NULL,
    source TEXT NOT NULL,
    payload TEXT NOT NULL,
    max_used_percent REAL
) STRICT;
CREATE INDEX quota_account_time ON quota_snapshots (harness, account_key, fetched_ms);

CREATE TABLE daily_rollups (
    local_date TEXT NOT NULL,
    harness TEXT NOT NULL,
    project_path TEXT NOT NULL,
    model TEXT NOT NULL,
    requests INTEGER NOT NULL,
    errors INTEGER NOT NULL,
    input INTEGER NOT NULL,
    output INTEGER NOT NULL,
    cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    cache_write_1h INTEGER NOT NULL,
    reasoning INTEGER NOT NULL,
    cost_usd REAL NOT NULL,
    cache_savings_usd REAL NOT NULL,
    sessions INTEGER NOT NULL,
    PRIMARY KEY (local_date, harness, project_path, model)
) STRICT, WITHOUT ROWID;

CREATE TABLE rollup_sessions (
    local_date TEXT NOT NULL,
    harness TEXT NOT NULL,
    project_path TEXT NOT NULL,
    model TEXT NOT NULL,
    session_id TEXT NOT NULL,
    requests INTEGER NOT NULL,
    PRIMARY KEY (local_date, harness, project_path, model, session_id),
    FOREIGN KEY (local_date, harness, project_path, model)
        REFERENCES daily_rollups (local_date, harness, project_path, model)
        DEFERRABLE INITIALLY DEFERRED
) STRICT, WITHOUT ROWID;

CREATE TABLE kv (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT, WITHOUT ROWID;
