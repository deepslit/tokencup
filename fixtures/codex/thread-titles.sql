CREATE TABLE threads (id TEXT PRIMARY KEY, name TEXT, title TEXT, updated_at_ms INTEGER);
CREATE INDEX threads_updated_at ON threads (updated_at_ms);
INSERT INTO threads VALUES ('thread-demo', NULL, 'Generated thread title', 100);
