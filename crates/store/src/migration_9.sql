ALTER TABLE events ADD COLUMN history_source TEXT;
ALTER TABLE events ADD COLUMN history_rank INTEGER;
ALTER TABLE events ADD COLUMN history_message TEXT;
ALTER TABLE sessions ADD COLUMN history_collected INTEGER NOT NULL DEFAULT 1;

UPDATE sessions SET history_collected = 0 WHERE source_path IS NULL
  AND EXISTS (SELECT 1 FROM events WHERE harness = sessions.harness AND session_id = sessions.session_id AND imported = 1)
  AND NOT EXISTS (SELECT 1 FROM events WHERE harness = sessions.harness AND session_id = sessions.session_id AND imported = 0);

UPDATE events SET history_source = 'cc-switch', history_rank = 2,
    history_message = CASE WHEN harness = 'claude' AND id LIKE 'cc-switch:claude:session:%'
                           THEN substr(id, 26) END
WHERE imported = 1;

-- Candidates survive a losing claim, so removing a winner restores the next source.
CREATE TABLE history_candidates (
    id TEXT PRIMARY KEY NOT NULL,
    source TEXT NOT NULL,
    priority INTEGER NOT NULL,
    part TEXT NOT NULL,
    harness TEXT NOT NULL,
    rank INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    message_id TEXT,
    from_ms INTEGER NOT NULL,
    to_ms INTEGER NOT NULL,
    model TEXT NOT NULL,
    payload TEXT NOT NULL
) STRICT;
CREATE INDEX history_source_part ON history_candidates (source, part);
CREATE INDEX history_session_claim ON history_candidates (harness, session_id, rank, source) WHERE rank IN (2, 3);
CREATE INDEX history_message_claim ON history_candidates (message_id) WHERE message_id IS NOT NULL;
CREATE INDEX history_bucket_claim ON history_candidates (harness, from_ms, to_ms, model) WHERE rank = 5;
CREATE INDEX history_event_span ON events (harness, ts_ms);
CREATE INDEX history_active_source ON events (history_source, history_rank) WHERE imported = 1;
CREATE INDEX history_active_message ON events (history_message) WHERE history_message IS NOT NULL;

CREATE TABLE history_shortfalls (
    id TEXT PRIMARY KEY NOT NULL,
    harness TEXT NOT NULL,
    from_ms INTEGER NOT NULL,
    to_ms INTEGER NOT NULL,
    model TEXT NOT NULL,
    source TEXT NOT NULL
) STRICT;
CREATE INDEX history_shortfall_span ON history_shortfalls (harness, from_ms, to_ms);

INSERT INTO history_candidates
SELECT id, 'cc-switch', 0, 'main', harness, 2, session_id, history_message, ts_ms, ts_ms, model,
    json_object('id', id, 'harness', harness, 'sessionId', session_id, 'model', model, 'tsMs', ts_ms,
        'cwd', cwd, 'projectId', NULL, 'gitBranch', NULL, 'costUsd', NULL, 'latencyMs', NULL, 'ttftMs', NULL,
        'timingEstimated', json('true'), 'toolCalls', 0, 'toolNames', json('[]'),
        'isError', json(CASE WHEN is_error THEN 'true' ELSE 'false' END), 'isSubagent', json('false'),
        'tokens', json_object('input', input, 'output', output, 'cacheRead', cache_read, 'cacheWrite', cache_write,
                              'cacheWrite1h', cache_write_1h, 'reasoning', reasoning))
FROM events WHERE imported = 1;
CREATE TABLE history_pruned_messages (event_id TEXT PRIMARY KEY) STRICT, WITHOUT ROWID;
CREATE TABLE history_pruned_usage (
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    from_ms INTEGER NOT NULL,
    local_date TEXT NOT NULL,
    input INTEGER NOT NULL,
    output INTEGER NOT NULL,
    cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    cache_write_1h INTEGER NOT NULL,
    reasoning INTEGER NOT NULL,
    PRIMARY KEY (harness, from_ms, model, local_date)
) STRICT, WITHOUT ROWID;
CREATE INDEX history_pruned_date ON history_pruned_usage (harness, local_date);
