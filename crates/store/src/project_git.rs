use std::collections::HashMap;
use std::path::Path;

use rusqlite::{params, Connection};
use tokencup_collector::codex::CodexSource;

use crate::{read_kv, write_kv, StoreResult};

const BACKFILL_KEY: &str = "projects.session-git-backfill-v1";
const BATCH_SIZE: usize = 32;

pub(super) fn backlog(conn: &Connection) -> StoreResult<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM project_git_pending)",
        [],
        |row| row.get(0),
    )?)
}

pub(super) fn refresh(conn: &Connection, source: Option<&CodexSource>) -> StoreResult<bool> {
    seed(conn)?;
    let Some(source) = source else {
        return Ok(false);
    };
    apply(conn, observe(conn, source)?)
}

pub(super) fn seed(conn: &Connection) -> StoreResult<()> {
    if !read_kv::<bool>(conn, BACKFILL_KEY)?.unwrap_or(false) {
        conn.execute(
            "INSERT OR IGNORE INTO project_git_pending
             SELECT s.session_id, s.cwd, s.source_path
             FROM cwd_map c JOIN sessions s ON s.cwd = c.cwd
             WHERE c.missing AND s.harness = 'codex' AND s.source_path IS NOT NULL",
            [],
        )?;
        write_kv(conn, BACKFILL_KEY, &true)?;
    }
    Ok(())
}

pub struct ProjectGitObservation {
    id: String,
    cwd: String,
    path: String,
    remote: Option<String>,
}

pub(super) fn observe(
    conn: &Connection,
    source: &CodexSource,
) -> StoreResult<Vec<ProjectGitObservation>> {
    let mut stmt = conn.prepare_cached(
        "SELECT q.session_id, q.cwd, q.source_path, c.missing
         FROM project_git_pending q LEFT JOIN cwd_map c ON c.cwd = q.cwd
         ORDER BY q.session_id LIMIT ?",
    )?;
    let pending = stmt
        .query_map([BATCH_SIZE], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<bool>>(3)?.unwrap_or(false),
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(pending
        .into_iter()
        .take_while(|_| !tokencup_collector::common::interrupt_requested())
        .map(|(id, cwd, path, missing)| {
            let remote = missing
                .then(|| source.recorded_project_remote(Path::new(&path), &id, &cwd))
                .flatten();
            ProjectGitObservation {
                id,
                cwd,
                path,
                remote,
            }
        })
        .take_while(|_| !tokencup_collector::common::interrupt_requested())
        .collect())
}

pub(super) fn apply(
    conn: &Connection,
    observations: Vec<ProjectGitObservation>,
) -> StoreResult<bool> {
    let mut changed = false;
    let mut insert = conn.prepare_cached(
        "INSERT OR IGNORE INTO project_git_remotes SELECT ?1, ?2
            WHERE EXISTS (SELECT 1 FROM cwd_map WHERE cwd = ?1 AND missing)",
    )?;
    let mut delete = conn.prepare_cached(
        "DELETE FROM project_git_pending WHERE session_id = ? AND cwd = ? AND source_path = ?",
    )?;
    for ProjectGitObservation {
        id,
        cwd,
        path,
        remote,
    } in observations
    {
        if delete.execute(params![id, cwd, path])? != 0 {
            if let Some(remote) = remote {
                changed |= insert.execute(params![cwd, remote])? != 0;
            }
        }
    }
    Ok(changed)
}

pub(super) fn unambiguous_remotes(conn: &Connection) -> StoreResult<HashMap<String, String>> {
    // Project identity migration 2 also rebuilds the cwd map.
    let available: bool = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'project_git_remotes')",
        )?
        .query_row([], |row| row.get(0))?;
    if !available {
        return Ok(HashMap::new());
    }
    let mut stmt = conn.prepare_cached(
        "SELECT cwd, min(remote) FROM project_git_remotes GROUP BY cwd HAVING count(*) = 1",
    )?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
