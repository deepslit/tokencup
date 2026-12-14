CREATE TABLE projects (
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    alias_of TEXT REFERENCES projects (id),
    split_path TEXT UNIQUE,
    root_path TEXT,
    remote TEXT,
    base_name TEXT,
    name TEXT,
    hidden INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE project_keys (
    key TEXT PRIMARY KEY,
    project_seq INTEGER NOT NULL REFERENCES projects (seq)
) STRICT, WITHOUT ROWID;

CREATE TABLE cwd_map (
    seq INTEGER PRIMARY KEY,
    cwd TEXT NOT NULL UNIQUE,
    canonical TEXT NOT NULL,
    facts TEXT,
    missing INTEGER NOT NULL,
    indexed INTEGER NOT NULL DEFAULT 0,
    project_id TEXT REFERENCES projects (id)
) STRICT;
CREATE INDEX cwd_missing ON cwd_map (seq) WHERE missing;
CREATE INDEX cwd_project ON cwd_map (project_id);

CREATE TABLE project_rules (
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    action TEXT NOT NULL
) STRICT;

ALTER TABLE events RENAME COLUMN project_path TO cwd;
UPDATE events SET cwd = NULL WHERE cwd = '__unknown__';
ALTER TABLE events ADD COLUMN project_id TEXT REFERENCES projects (id);
DROP INDEX events_project_ts;
CREATE INDEX events_project_ts ON events (project_id, ts_ms);
CREATE INDEX events_cwd ON events (cwd);

ALTER TABLE sessions RENAME COLUMN project_path TO cwd;
UPDATE sessions SET cwd = NULL WHERE cwd = '__unknown__';
ALTER TABLE sessions ADD COLUMN project_id TEXT REFERENCES projects (id);
CREATE INDEX sessions_cwd ON sessions (cwd);

-- The cwd partition lets project membership change even after pruning
-- events. Reads group these partitions by project ID and deduplicate sessions.
ALTER TABLE daily_rollups RENAME COLUMN project_path TO cwd;
ALTER TABLE rollup_sessions RENAME COLUMN project_path TO cwd;
ALTER TABLE daily_rollups ADD COLUMN project_id TEXT REFERENCES projects (id);
CREATE INDEX rollups_project_date ON daily_rollups (project_id, local_date);
CREATE INDEX rollups_cwd ON daily_rollups (cwd);

CREATE TRIGGER update_cwd_project AFTER UPDATE OF project_id ON cwd_map
WHEN old.project_id IS NOT new.project_id
BEGIN
    UPDATE events SET project_id = new.project_id WHERE cwd = new.cwd;
    UPDATE sessions SET project_id = new.project_id WHERE cwd = new.cwd;
    UPDATE daily_rollups SET project_id = new.project_id WHERE cwd = new.cwd;
END;
