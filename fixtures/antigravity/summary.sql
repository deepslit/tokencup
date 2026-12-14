CREATE TABLE conversation_summaries (
    conversation_id TEXT PRIMARY KEY,
    title TEXT, workspace_uris TEXT, preview TEXT, last_modified_time TEXT,
    nesting_depth INTEGER, agent_name TEXT
);
INSERT INTO conversation_summaries VALUES
    ('desktop', 'Synthetic desktop title', '["file:///D:/Example%20Desktop/"]', NULL,
     '2026-06-01 08:04:00.000', 0, ''),
    ('recovered', '', '["file:///home/example/native"]', '<USER_REQUEST>Recover usage</USER_REQUEST>',
     '2026-06-02 08:03:00', 1, 'synthetic-worker');
