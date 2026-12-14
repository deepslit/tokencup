//! Local-only Git history and project-scoped usage inputs.

mod reader;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use rusqlite::{
    params, params_from_iter, types::Value, Connection, OptionalExtension, TransactionBehavior,
};
use tokencup_model::{AppSettings, GitProject, GitRepoStatus, Harness, LanguageLines, TokenCounts};

use crate::{append_subscription_periods, Store, StoreResult, UsagePeriod};
pub use reader::{ReadError, Reader};

#[derive(Debug, Default)]
pub struct Refresh {
    pub tips: BTreeMap<String, String>,
    pub commits: Vec<Commit>,
    pub pr_members: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Default)]
pub struct Commit {
    pub hash: String,
    pub first_parent: Option<String>,
    pub second_parent: Option<String>,
    pub ts_ms: i64,
    pub subject: String,
    pub mine: bool,
    pub files: u32,
    pub added: u64,
    pub removed: u64,
    pub pr_number: Option<u32>,
    pub languages: BTreeMap<String, LanguageLines>,
}

pub struct RepoHistory {
    pub tips: BTreeMap<String, String>,
    pub commits: Vec<Commit>,
    pub pr_members: BTreeMap<String, Vec<String>>,
}

#[derive(Debug)]
pub struct Usage {
    pub ts_ms: i64,
    pub branch: Option<String>,
    pub harness: Harness,
    pub session: String,
    pub cost_usd: f64,
    pub tokens: TokenCounts,
}

pub struct ProjectSource {
    pub id: String,
    pub name: String,
    pub root: String,
    pub repo: Option<String>,
}

pub fn enabled_projects(settings: &AppSettings) -> &[String] {
    settings.git.as_ref().map_or(&[], |git| &git.project_ids)
}

pub(crate) fn prune_disabled(conn: &Connection, settings: &AppSettings) -> StoreResult<()> {
    let enabled = enabled_projects(settings);
    let mut existing = conn.prepare_cached("SELECT project_id FROM git_projects")?;
    let projects = existing
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut removed = false;
    for id in projects.iter().filter(|id| !enabled.contains(id)) {
        removed |= conn.execute("DELETE FROM git_projects WHERE project_id = ?", [id])? != 0;
    }
    if removed {
        prune_orphan_repos(conn)?;
    }
    Ok(())
}

fn prune_orphan_repos(conn: &Connection) -> StoreResult<()> {
    conn.execute(
        "DELETE FROM git_repos WHERE id NOT IN (SELECT repo_id FROM git_projects)",
        [],
    )?;
    Ok(())
}

impl Store {
    /// No filesystem access. A stored cursor is usable only for the same project root.
    pub fn git_source(&self, project: &str) -> StoreResult<Option<ProjectSource>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT p.id, COALESCE(p.name, p.root_path), p.root_path, g.repo_id FROM projects p
             LEFT JOIN git_projects g ON g.project_id = p.id AND g.root_path = p.root_path
             WHERE p.id = ? AND p.alias_of IS NULL AND p.root_path IS NOT NULL",
            )?
            .query_row([project], |row| {
                Ok(ProjectSource {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    root: row.get(2)?,
                    repo: row.get(3)?,
                })
            })
            .optional()?)
    }

    pub fn git_project_statuses(&self, enabled: &[String]) -> StoreResult<Vec<GitProject>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT p.id, COALESCE(p.name, p.root_path), r.last_read_ms,
                (SELECT count(*) FROM git_commits c WHERE c.repo_id = r.id)
             FROM projects p
             LEFT JOIN git_projects g ON g.project_id = p.id AND g.root_path = p.root_path
             LEFT JOIN git_repos r ON r.id = g.repo_id
             WHERE p.alias_of IS NULL AND p.root_path IS NOT NULL ORDER BY p.seq",
        )?;
        let rows = stmt.query_map([], |row| {
            let project_id = row.get::<_, String>(0)?;
            let enabled = enabled.contains(&project_id);
            let last_read_ms: Option<i64> = row.get(2)?;
            let status = match (enabled, last_read_ms) {
                (false, _) => GitRepoStatus::Off,
                (true, None) => GitRepoStatus::Reading,
                (true, Some(_)) => GitRepoStatus::Ok,
            };
            Ok(GitProject {
                project_id,
                project_name: row.get(1)?,
                enabled,
                status,
                commits: if enabled { row.get(3)? } else { 0 },
                last_read_ms: last_read_ms.filter(|_| enabled),
                note: None,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn git_repo_read_at(&self, repo: &str) -> StoreResult<Option<i64>> {
        Ok(self
            .conn
            .prepare_cached("SELECT last_read_ms FROM git_repos WHERE id = ?")?
            .query_row([repo], |row| row.get(0))
            .optional()?)
    }

    pub fn read_git_refresh(
        &self,
        reader: &Reader<'_>,
        repo: &str,
        now_ms: i64,
    ) -> Result<Refresh, ReadError> {
        let tips = git_tips(&self.conn, repo).map_err(|_| ReadError::Failed)?;
        reader.refresh(
            &tips,
            || {
                let mut stmt = self
                    .conn
                    .prepare_cached("SELECT hash FROM git_commits WHERE repo_id = ?")?;
                let rows = stmt.query_map([repo], |row| row.get(0))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            },
            now_ms,
        )
    }

    /// Store a refresh and advance its cursor atomically. Verify current settings and
    /// the project root again under the writer transaction after the subprocess exits.
    pub fn save_git_refresh(
        &mut self,
        source: &ProjectSource,
        repo: &str,
        now_ms: i64,
        update: Option<&Refresh>,
    ) -> StoreResult<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prefs = crate::read_kv::<serde_json::Value>(&tx, "settings")?;
        let enabled = prefs
            .as_ref()
            .and_then(|prefs| prefs["git"]["projectIds"].as_array())
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(&source.id)));
        let root = tx
            .query_row(
                "SELECT root_path FROM projects WHERE id = ? AND alias_of IS NULL",
                [&source.id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        if !enabled || root.as_deref() != Some(&source.root) {
            return Ok(false);
        }
        if update.is_some() {
            tx.execute(
                "INSERT INTO git_repos VALUES (?, ?) ON CONFLICT(id) DO UPDATE
                 SET last_read_ms = excluded.last_read_ms",
                params![repo, now_ms],
            )?;
        }
        let attached = tx.execute(
            "INSERT INTO git_projects SELECT ?1, ?2, ?3 WHERE EXISTS
             (SELECT 1 FROM git_repos WHERE id = ?3)
             ON CONFLICT(project_id) DO UPDATE SET root_path = excluded.root_path,
             repo_id = excluded.repo_id WHERE (root_path, repo_id) IS NOT
             (excluded.root_path, excluded.repo_id)",
            params![source.id, source.root, repo],
        )? != 0;
        let mut changed = attached;
        if let Some(update) = update {
            let old = git_tips(&tx, repo)?;
            if update.tips != old {
                changed = true;
                let mut delete = tx.prepare_cached(
                    "DELETE FROM git_branch_tips WHERE repo_id = ? AND branch = ?",
                )?;
                for branch in old
                    .keys()
                    .filter(|branch| !update.tips.contains_key(*branch))
                {
                    delete.execute(params![repo, branch])?;
                }
                let mut upsert = tx.prepare_cached(
                    "INSERT INTO git_branch_tips VALUES (?, ?, ?) ON CONFLICT(repo_id, branch)
                     DO UPDATE SET tip = excluded.tip",
                )?;
                for (branch, tip) in update
                    .tips
                    .iter()
                    .filter(|(branch, tip)| old.get(*branch) != Some(*tip))
                {
                    upsert.execute(params![repo, branch, tip])?;
                }
            }
            changed |= write_commits(&tx, repo, update)?;
        }
        if attached {
            prune_orphan_repos(&tx)?;
        }
        tx.commit()?;
        Ok(changed)
    }

    pub fn git_history(&self, repo: &str) -> StoreResult<RepoHistory> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT hash, first_parent, second_parent, ts_ms, subject, mine, files, added, removed, pr_number
             FROM git_commits WHERE repo_id = ? ORDER BY hash",
        )?;
        let rows = stmt.query_map([repo], |row| {
            Ok(Commit {
                hash: row.get(0)?,
                first_parent: row.get(1)?,
                second_parent: row.get(2)?,
                ts_ms: row.get(3)?,
                subject: row.get(4)?,
                mine: row.get(5)?,
                files: row.get(6)?,
                added: row.get(7)?,
                removed: row.get(8)?,
                pr_number: row.get(9)?,
                languages: BTreeMap::new(),
            })
        })?;
        let mut commits = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut lines = self.conn.prepare_cached(
            "SELECT hash, language, added, removed FROM git_language_lines WHERE repo_id = ? ORDER BY hash",
        )?;
        let mut lines = lines.query([repo])?;
        let mut commits_iter = commits.iter_mut().peekable();
        while let Some(row) = lines.next()? {
            let hash: String = row.get(0)?;
            while commits_iter.peek().is_some_and(|commit| commit.hash < hash) {
                commits_iter.next();
            }
            if let Some(commit) = commits_iter.peek_mut().filter(|commit| commit.hash == hash) {
                let language: String = row.get(1)?;
                commit.languages.insert(
                    language.clone(),
                    LanguageLines {
                        language,
                        added: row.get(2)?,
                        removed: row.get(3)?,
                    },
                );
            }
        }
        let mut members = self.conn.prepare_cached(
            "SELECT hash, member FROM git_pr_members WHERE repo_id = ? ORDER BY hash, member",
        )?;
        let mut rows = members.query([repo])?;
        let mut pr_members = BTreeMap::<String, Vec<String>>::new();
        while let Some(row) = rows.next()? {
            pr_members.entry(row.get(0)?).or_default().push(row.get(1)?);
        }
        Ok(RepoHistory {
            tips: git_tips(&self.conn, repo)?,
            commits,
            pr_members,
        })
    }

    /// Stream the minimum event fields needed for attribution. The project/time index
    /// avoids a scan of other projects. No peer summary contains branch-level detail.
    pub fn for_each_git_usage(
        &self,
        project: &str,
        model: Option<&str>,
        subscription: Option<(&[UsagePeriod], &[String])>,
        mut visit: impl FnMut(Usage),
    ) -> StoreResult<()> {
        let mut sql = String::new();
        let mut values = Vec::<Value>::new();
        sql.push_str(
            "SELECT ts_ms, git_branch, harness, session_id, COALESCE(cost_usd, 0),
                input, output, cache_read, cache_write, cache_write_1h, reasoning",
        );
        sql.push_str(if subscription.is_some() {
            " FROM routed_events WHERE project_id = ?"
        } else {
            " FROM events WHERE project_id = ?"
        });
        values.push(project.to_owned().into());
        if let Some(model) = model {
            crate::append_models(
                &mut sql,
                &mut values,
                tokencup_model::ServiceTier::aliases(model),
            );
        }
        if let Some((periods, prefixes)) = subscription {
            append_subscription_periods(
                &mut sql,
                &mut values,
                &self.conn,
                periods,
                prefixes,
                tokencup_model::TimeRange {
                    from_ms: i64::MIN,
                    to_ms: i64::MAX,
                },
            )?;
        }
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            visit(Usage {
                ts_ms: row.get(0)?,
                branch: row
                    .get::<_, Option<String>>(1)?
                    .filter(|branch| !branch.is_empty()),
                harness: crate::read_harness(row, 2)?,
                session: row.get(3)?,
                cost_usd: row.get(4)?,
                tokens: TokenCounts {
                    input: row.get(5)?,
                    output: row.get(6)?,
                    cache_read: row.get(7)?,
                    cache_write: row.get(8)?,
                    cache_write_1h: row.get(9)?,
                    reasoning: row.get(10)?,
                },
            });
        }
        Ok(())
    }
}

fn git_tips(conn: &Connection, repo: &str) -> StoreResult<BTreeMap<String, String>> {
    let mut stmt =
        conn.prepare_cached("SELECT branch, tip FROM git_branch_tips WHERE repo_id = ?")?;
    let tips = stmt
        .query_map([repo], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(tips)
}

fn write_commits(conn: &Connection, repo: &str, update: &Refresh) -> StoreResult<bool> {
    let mut insert = conn.prepare_cached(
        "INSERT OR IGNORE INTO git_commits VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )?;
    let mut languages =
        conn.prepare_cached("INSERT INTO git_language_lines VALUES (?, ?, ?, ?, ?)")?;
    let mut members = conn.prepare_cached("INSERT INTO git_pr_members VALUES (?, ?, ?)")?;
    let mut changed = false;
    for commit in &update.commits {
        if insert.execute(params![
            repo,
            commit.hash,
            commit.first_parent,
            commit.second_parent,
            commit.ts_ms,
            commit.subject,
            commit.mine,
            commit.files,
            commit.added,
            commit.removed,
            commit.pr_number
        ])? == 0
        {
            continue;
        }
        changed = true;
        for entry in commit.languages.values() {
            languages.execute(params![
                repo,
                commit.hash,
                entry.language,
                entry.added,
                entry.removed
            ])?;
        }
        for member in update.pr_members.get(&commit.hash).into_iter().flatten() {
            members.execute(params![repo, commit.hash, member])?;
        }
    }
    Ok(changed)
}
