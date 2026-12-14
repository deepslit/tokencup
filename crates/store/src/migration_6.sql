-- Queue only sessions whose cwd needs Git evidence. The background resolver
-- also seeds this queue once for sessions imported before this migration.
CREATE TABLE IF NOT EXISTS project_git_pending (
    session_id TEXT PRIMARY KEY,
    cwd TEXT NOT NULL,
    source_path TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TRIGGER IF NOT EXISTS queue_project_git_insert AFTER INSERT ON sessions
WHEN new.harness = 'codex' AND new.source_path IS NOT NULL
     AND EXISTS (SELECT 1 FROM cwd_map WHERE cwd = new.cwd AND missing)
BEGIN
    INSERT INTO project_git_pending VALUES (new.session_id, new.cwd, new.source_path)
    ON CONFLICT (session_id) DO UPDATE SET cwd = excluded.cwd, source_path = excluded.source_path;
END;

CREATE TRIGGER IF NOT EXISTS queue_project_git_update AFTER UPDATE OF cwd, source_path ON sessions
WHEN new.harness = 'codex'
     AND (new.cwd IS NOT old.cwd OR new.source_path IS NOT old.source_path)
BEGIN
    DELETE FROM project_git_pending WHERE session_id = new.session_id;
    INSERT INTO project_git_pending
    SELECT new.session_id, new.cwd, new.source_path
    WHERE new.source_path IS NOT NULL
      AND EXISTS (SELECT 1 FROM cwd_map WHERE cwd = new.cwd AND missing);
END;

CREATE TABLE IF NOT EXISTS project_git_remotes (
    cwd TEXT NOT NULL REFERENCES cwd_map (cwd) ON DELETE CASCADE,
    remote TEXT NOT NULL,
    PRIMARY KEY (cwd, remote)
) STRICT, WITHOUT ROWID;

-- Commands open independent read connections. This revision changes with the
-- inputs to their shared read model so quota, ratings and settings writes
-- do not invalidate rankings.
CREATE TABLE IF NOT EXISTS project_merge_revision (
    database_id BLOB NOT NULL,
    revision INTEGER NOT NULL
) STRICT;
INSERT INTO project_merge_revision SELECT randomblob(16), 0
WHERE NOT EXISTS (SELECT 1 FROM project_merge_revision);

CREATE TRIGGER IF NOT EXISTS project_merge_project_insert AFTER INSERT ON projects
WHEN new.root_path IS NOT NULL
BEGIN
    UPDATE project_merge_revision SET revision = revision + 1;
END;
CREATE TRIGGER IF NOT EXISTS project_merge_project_update
AFTER UPDATE OF alias_of, root_path, remote, base_name, hidden ON projects
WHEN (new.alias_of, new.root_path, new.remote, new.base_name, new.hidden)
  IS NOT (old.alias_of, old.root_path, old.remote, old.base_name, old.hidden)
BEGIN
    UPDATE project_merge_revision SET revision = revision + 1;
END;
CREATE TRIGGER IF NOT EXISTS project_merge_project_delete AFTER DELETE ON projects
WHEN old.root_path IS NOT NULL
BEGIN
    UPDATE project_merge_revision SET revision = revision + 1;
END;

CREATE TRIGGER IF NOT EXISTS project_merge_cwd_insert AFTER INSERT ON cwd_map
WHEN new.project_id IS NOT NULL
BEGIN
    UPDATE project_merge_revision SET revision = revision + 1;
END;
CREATE TRIGGER IF NOT EXISTS project_merge_cwd_update
AFTER UPDATE OF canonical, facts, missing, project_id ON cwd_map
WHEN (new.project_id IS NOT NULL OR old.project_id IS NOT NULL)
 AND (new.canonical, new.facts, new.missing, new.project_id)
     IS NOT (old.canonical, old.facts, old.missing, old.project_id)
BEGIN
    UPDATE project_merge_revision SET revision = revision + 1;
END;
CREATE TRIGGER IF NOT EXISTS project_merge_cwd_delete AFTER DELETE ON cwd_map
WHEN old.project_id IS NOT NULL
BEGIN
    UPDATE project_merge_revision SET revision = revision + 1;
END;

CREATE TRIGGER IF NOT EXISTS project_merge_session_insert AFTER INSERT ON sessions
WHEN new.project_id IS NOT NULL
BEGIN
    UPDATE project_merge_revision SET revision = revision + 1;
END;
CREATE TRIGGER IF NOT EXISTS project_merge_session_update
AFTER UPDATE OF project_id, started_ms, last_active_ms, git_branch ON sessions
WHEN (new.project_id IS NOT NULL OR old.project_id IS NOT NULL)
 AND (new.project_id, new.started_ms, new.last_active_ms, new.git_branch)
     IS NOT (old.project_id, old.started_ms, old.last_active_ms, old.git_branch)
BEGIN
    UPDATE project_merge_revision SET revision = revision + 1;
END;
CREATE TRIGGER IF NOT EXISTS project_merge_session_delete AFTER DELETE ON sessions
WHEN old.project_id IS NOT NULL
BEGIN
    UPDATE project_merge_revision SET revision = revision + 1;
END;

CREATE TRIGGER IF NOT EXISTS project_merge_rollup_insert AFTER INSERT ON daily_rollups
WHEN new.project_id IS NOT NULL AND new.cost_usd <> 0
BEGIN
    UPDATE project_merge_revision SET revision = revision + 1;
END;
CREATE TRIGGER IF NOT EXISTS project_merge_rollup_update
AFTER UPDATE OF project_id, cost_usd, local_date ON daily_rollups
WHEN (new.project_id IS NOT NULL AND new.cost_usd <> 0
      OR old.project_id IS NOT NULL AND old.cost_usd <> 0)
 AND (new.project_id, new.cost_usd, new.local_date) IS NOT (old.project_id, old.cost_usd, old.local_date)
BEGIN
    UPDATE project_merge_revision SET revision = revision + 1;
END;
CREATE TRIGGER IF NOT EXISTS project_merge_rollup_delete AFTER DELETE ON daily_rollups
WHEN old.project_id IS NOT NULL AND old.cost_usd <> 0
BEGIN
    UPDATE project_merge_revision SET revision = revision + 1;
END;

CREATE TRIGGER IF NOT EXISTS project_merge_recorded_remote_insert AFTER INSERT ON project_git_remotes
BEGIN
    UPDATE project_merge_revision SET revision = revision + 1;
END;
