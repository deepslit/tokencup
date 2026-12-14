-- Watched Claude transcripts update only the response fragments in each tail.
-- The cursor and its response rows advance in one transaction.
ALTER TABLE cursors ADD COLUMN claude_response_set BLOB;
CREATE UNIQUE INDEX cursors_claude_response_set ON cursors(claude_response_set);
CREATE TABLE claude_cursor_responses (
    cursor_set BLOB NOT NULL REFERENCES cursors(claude_response_set) ON DELETE CASCADE,
    response_id TEXT NOT NULL,
    state TEXT NOT NULL,
    PRIMARY KEY (cursor_set, response_id)
) STRICT, WITHOUT ROWID;

-- Live totals exclude history imports, while the hourly rollups count them.
CREATE INDEX events_imported_time ON events(ts_ms) WHERE imported = 1;
