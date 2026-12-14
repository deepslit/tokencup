CREATE TABLE local_runtime_token_usage (
    id INTEGER PRIMARY KEY, session_id TEXT, turn_id TEXT, model TEXT, ts INTEGER,
    input_tokens INTEGER, output_tokens INTEGER, reasoning_tokens INTEGER,
    cache_read_tokens INTEGER, cache_write_tokens INTEGER, cost_usd REAL
);
CREATE TABLE local_runtime_sessions (
    session_id TEXT PRIMARY KEY, title TEXT, workspace_dir TEXT, parent_session_id TEXT,
    git_branch TEXT, created_at_ms INTEGER, updated_at_ms INTEGER
);
CREATE TABLE local_runtime_message_rows (
    id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, turn_id TEXT, created_at_ms INTEGER, data_json TEXT
);
CREATE TABLE local_runtime_pi_history_rows (
    id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, created_at_ms INTEGER, data_json TEXT
);
CREATE TABLE local_runtime_messages (
    session_id TEXT PRIMARY KEY, display_messages_json TEXT, pi_history_json TEXT
);
INSERT INTO local_runtime_sessions VALUES ('s1','Run demo','D:\demo\','parent','main',100000,120000);
INSERT INTO local_runtime_token_usage VALUES
    (1,'s1','t1','custom_provider:router/vendor/model',101000,10,20,3,40,5,0.25),
    (2,'s2','t2',NULL,102000,1,2,0,0,0,NULL),
    (3,'s2','t3',NULL,103000,1,2,0,0,0,NULL);
INSERT INTO local_runtime_message_rows VALUES
    (1,'s1','assistant','wrong-turn',101500,'{"usage":{"input_tokens":10,"output_tokens":20,"request_duration_ms":100}}'),
    (2,'s1','assistant','t1',103000,'{"usage":{"input_tokens":10,"output_tokens":20,"request_duration_ms":2000,"decode_duration_ms":1600},"content":[{"type":"toolCall","name":"read"}]}');
INSERT INTO local_runtime_pi_history_rows VALUES
    (1,'s2','assistant',102000,'{"role":"assistant","model":"mini-test"}');
INSERT INTO local_runtime_messages VALUES ('s2','[]','[{"role":"assistant","model":"vendor/legacy-model","timestamp":103000}]');
