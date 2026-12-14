CREATE TABLE proxy_request_logs (
    request_id TEXT PRIMARY KEY,
    data_source TEXT NOT NULL,
    session_id TEXT,
    model TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER NOT NULL,
    cache_creation_tokens INTEGER NOT NULL,
    input_token_semantics INTEGER NOT NULL DEFAULT 0,
    status_code INTEGER NOT NULL DEFAULT 200
);

INSERT INTO proxy_request_logs VALUES
    ('claude', 'session_log', 'shared', 'claude-sonnet-4-5', 1795700000, 12, 3, 25, 9, 0, 200),
    ('codex', 'codex_session', 'codex-missing', 'gpt-5', 1795700000, 80, 4, 50, 10, 1, 200),
    ('codex-2', 'codex_session', 'codex-missing', 'gpt-5', 1795700001, 80, 4, 50, 10, 1, 200),
    ('agy', 'agy_session', 'shared', 'gemini-2.5-pro', 1795700000, 90, 5, 30, 0, 2, 200),
    ('kimi', 'kimi_session', 'kimi-missing', 'kimi-k2.5', 1795700000, 60, 6, 25, 0, 2, 200),
    ('codex-legacy', 'codex_session', 'codex-legacy', 'gpt-5', 1795700000, 60, 8, 25, 0, 0, 200),
    ('proxy', 'proxy', 'proxy-only', 'gpt-5', 1795700000, 200, 4, 0, 0, 0, 200),
    ('unknown', 'future_source', 'unknown', 'gpt-5', 1795700000, 200, 4, 0, 0, 0, 200),
    ('malformed', 'codex_session', NULL, 'gpt-5', 1795700000, 30, 4, 0, 0, 0, 200);
