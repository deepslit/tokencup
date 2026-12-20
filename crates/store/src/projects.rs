use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::Value;
use tokencup_collector::codex::CodexSource;
use tokencup_collector::project::{
    canonicalize_existing_cwd, file_name, is_path_prefix, normalize_cwd, path_key, ProjectFacts,
    ProjectMethod, ProjectResolver, ResolvedCwd,
};
use tokencup_model::{
    AppSettings, FileCursor, Harness, ModelResult, ProjectRule, ProjectRuleAction, SessionMeta,
    UsageEvent, UsageSink,
};

use crate::{Store, StoreError, StoreResult, UNKNOWN_PROJECT};

#[path = "project_git.rs"]
mod project_git;
pub use project_git::ProjectGitObservation;
#[path = "project_merge.rs"]
mod project_merge;
#[cfg(test)]
#[path = "project_merge_tests.rs"]
mod project_merge_tests;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRecord {
    pub id: String,
    pub name: String,
    pub root_path: String,
    pub remote: Option<String>,
    pub paths: Vec<String>,
    pub hidden: bool,
}

/// Ingests usage without rewriting the collector's cwd. Create one per sync
/// pass. Provisional mappings are retried on startup and at most every five minutes.
pub struct ProjectIdentitySink<'a> {
    store: &'a mut Store,
}

impl<'a> ProjectIdentitySink<'a> {
    pub fn new(store: &'a mut Store) -> StoreResult<Self> {
        if store
            .last_missing_refresh
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(300))
        {
            store.refresh_missing_projects()?;
        } else if project_git::backlog(&store.conn)? {
            store.refresh_project_git(CodexSource::detect().as_ref())?;
        }
        Ok(Self { store })
    }
}

impl UsageSink for ProjectIdentitySink<'_> {
    fn record_session_lineage(
        &mut self,
        harness: Harness,
        session_id: &str,
        lineage: tokencup_model::SessionLineage,
    ) -> ModelResult<()> {
        self.store
            .record_session_lineage(harness, session_id, lineage)
    }

    fn record_event_agents(
        &mut self,
        harness: Harness,
        session_id: &str,
        attributions: Vec<tokencup_model::EventAgentAttribution>,
    ) -> ModelResult<()> {
        self.store
            .record_event_agents(harness, session_id, attributions)
    }

    fn record_spawn_claims(
        &mut self,
        harness: Harness,
        parent_session_id: &str,
        claims: Vec<tokencup_model::SpawnClaim>,
    ) -> ModelResult<()> {
        self.store
            .record_spawn_claims(harness, parent_session_id, claims)
    }

    fn record_turns(
        &mut self,
        harness: Harness,
        session_id: &str,
        totals_ms: Option<(u64, u64)>,
    ) -> ModelResult<()> {
        self.store.record_turns(harness, session_id, totals_ms)
    }

    fn get_cursor(&self, key: &str) -> ModelResult<Option<FileCursor>> {
        self.store.get_cursor(key)
    }

    fn set_cursor(&mut self, cursor: FileCursor) -> ModelResult<()> {
        self.store.set_cursor(cursor)
    }

    fn record_capture(
        &mut self,
        harness: Harness,
        session_id: &str,
        source_id: &str,
        batch: tokencup_model::CaptureBatch,
    ) -> ModelResult<()> {
        self.store
            .record_capture(harness, session_id, source_id, batch)
    }

    fn commit_capture(
        &mut self,
        cursor: FileCursor,
        harness: Harness,
        session_id: &str,
        source_id: &str,
        batch: tokencup_model::CaptureBatch,
    ) -> ModelResult<()> {
        self.store
            .commit_capture(cursor, harness, session_id, source_id, batch)
    }

    fn upsert_session(&mut self, session: SessionMeta) -> ModelResult<()> {
        self.store.upsert_session(session)
    }

    fn insert_events(&mut self, events: Vec<UsageEvent>) -> ModelResult<usize> {
        self.store.insert_events(events)
    }
}

impl Store {
    pub fn canonical_project_id(&self, id: &str) -> StoreResult<Option<String>> {
        canonical_id(&self.conn, id)
    }

    /// Labels for the active projects, without resolving their working directories.
    pub fn project_names(&self) -> StoreResult<BTreeMap<String, String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, name FROM projects WHERE alias_of IS NULL AND root_path IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Active project identities, including hidden projects for manual management.
    pub fn project_records(&self) -> StoreResult<Vec<ProjectRecord>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, name, root_path, remote, hidden FROM projects
             WHERE alias_of IS NULL AND root_path IS NOT NULL ORDER BY seq",
        )?;
        let mut paths = self
            .conn
            .prepare_cached("SELECT cwd FROM cwd_map WHERE project_id = ? ORDER BY cwd")?;
        let rows = stmt.query_map([], |row| {
            Ok(ProjectRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                root_path: row.get(2)?,
                remote: row.get(3)?,
                paths: Vec::new(),
                hidden: row.get(4)?,
            })
        })?;
        let mut records = Vec::new();
        for row in rows {
            let mut record = row?;
            record.paths = paths
                .query_map([&record.id], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            records.push(record);
        }
        Ok(records)
    }

    pub fn project_rules(&self) -> StoreResult<Vec<ProjectRule>> {
        rules(&self.conn)
    }

    pub fn merge_projects(
        &mut self,
        ids: &[String],
        name: Option<String>,
    ) -> StoreResult<ProjectRule> {
        self.add_project_rule(ProjectRuleAction::Merge {
            project_ids: ids.to_vec(),
            name,
        })
    }

    pub fn split_project(&mut self, path: &str) -> StoreResult<ProjectRule> {
        let path = normalize_cwd(path)
            .ok_or(StoreError::ProjectRule("a split needs a working directory"))?;
        if !(path.starts_with('/') || path.as_bytes().get(1..3) == Some(b":/")) {
            return Err(StoreError::ProjectRule("a split needs an absolute path"));
        }
        let path = canonicalize_existing_cwd(&path).unwrap_or(path);
        self.add_project_rule(ProjectRuleAction::Split { path })
    }

    pub fn rename_project(&mut self, id: &str, name: &str) -> StoreResult<ProjectRule> {
        self.add_project_rule(ProjectRuleAction::Rename {
            project_id: id.to_owned(),
            name: name.trim().to_owned(),
        })
    }

    pub fn set_project_hidden(&mut self, id: &str, hidden: bool) -> StoreResult<ProjectRule> {
        self.add_project_rule(ProjectRuleAction::Hide {
            project_id: id.to_owned(),
            hidden,
        })
    }

    pub fn delete_project_rule(&mut self, id: &str) -> StoreResult<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = tx.execute("DELETE FROM project_rules WHERE id = ?", [id])? != 0;
        if removed {
            rebuild(&tx)?;
            crate::heavy_reads::refresh(&tx)?;
        }
        tx.commit()?;
        Ok(removed)
    }

    fn add_project_rule(&mut self, action: ProjectRuleAction) -> StoreResult<ProjectRule> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match &action {
            ProjectRuleAction::Merge { project_ids, name } => {
                let mut distinct = HashSet::new();
                for id in project_ids {
                    distinct.insert(require_id(&tx, id)?);
                }
                if distinct.len() < 2 || name.as_deref().is_some_and(|s| s.trim().is_empty()) {
                    return Err(StoreError::ProjectRule(
                        "a merge needs distinct projects and a non-empty optional name",
                    ));
                }
            }
            ProjectRuleAction::Split { path } => {
                let key = path_key(path);
                if rules(&tx)?.iter().any(|rule| {
                    matches!(
                        &rule.action, ProjectRuleAction::Split { path } if path_key(path) == key
                    )
                }) {
                    return Err(StoreError::ProjectRule(
                        "this path already has a split rule",
                    ));
                }
                let existing: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM projects WHERE split_path = ?)",
                    [&key],
                    |r| r.get(0),
                )?;
                if !existing {
                    tx.execute(
                        "INSERT INTO projects (id, split_path) VALUES (?, ?)",
                        params![random_id(&tx, "p")?, key],
                    )?;
                }
            }
            ProjectRuleAction::Rename { project_id, name } => {
                require_id(&tx, project_id)?;
                if name.trim().is_empty() {
                    return Err(StoreError::ProjectRule("a project name cannot be empty"));
                }
            }
            ProjectRuleAction::Hide { project_id, .. } => {
                require_id(&tx, project_id)?;
            }
        }
        let serialized = serde_json::to_string(&action)?;
        let existing = if let ProjectRuleAction::Hide { project_id, .. } = &action {
            // Advance the rule in replay order so a toggle through a merged
            // alias still takes precedence over older rules on the component.
            tx.query_row(
                "UPDATE project_rules SET action = ?2, seq = (SELECT MAX(seq) + 1 FROM project_rules)
                 WHERE json_extract(action, '$.kind') = 'hide'
                   AND json_extract(action, '$.projectId') = ?1 RETURNING id",
                params![project_id, serialized],
                |row| row.get(0),
            ).optional()?
        } else {
            None
        };
        let id = if let Some(id) = existing {
            id
        } else {
            let id = random_id(&tx, "r")?;
            tx.execute(
                "INSERT INTO project_rules (id, action) VALUES (?, ?)",
                params![id, serialized],
            )?;
            id
        };
        rebuild(&tx)?;
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        Ok(ProjectRule { id, action })
    }

    /// Persist workspace containers and re-resolve cached paths atomically.
    pub fn save_project_settings(&mut self, settings: &AppSettings) -> StoreResult<()> {
        self.save_project_settings_with_kv(settings, None)
    }

    /// Save a companion preference record in the same transaction as settings.
    pub fn save_project_settings_with_kv(
        &mut self,
        settings: &AppSettings,
        companion: Option<(&str, &serde_json::Value)>,
    ) -> StoreResult<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = workspace_roots(&tx)? != settings.workspace_roots;
        let mut resolver = None;
        if changed {
            let new = ProjectResolver::new(&settings.workspace_roots);
            let cached = cached_cwds(&tx)?;
            let roots = known_roots(&cached);
            let mut updated = Vec::with_capacity(cached.len());
            for cwd in cached {
                if let Some(mut found) = new.resolve_cwd(&cwd.path, &roots) {
                    // A directory discovered alive retains its facts after it disappears.
                    if is_missing(&found)
                        && !is_missing(&cwd.resolved)
                        && cwd.resolved.facts.is_some()
                    {
                        found = cwd.resolved;
                    }
                    updated.push((cwd.path, found));
                }
            }
            cache_resolutions(&tx, updated)?;
            rebuild(&tx)?;
            crate::heavy_reads::refresh(&tx)?;
            resolver = Some(new);
        }
        let mut saved = settings.clone();
        if saved.history_sources.is_none() {
            saved.history_sources = super::read_kv::<serde_json::Value>(&tx, "settings")
                .ok()
                .flatten()
                .and_then(|value| serde::Deserialize::deserialize(&value["historySources"]).ok());
        }
        if let Some(history) = saved.history_sources.as_mut() {
            history.insert(
                "cc-switch".into(),
                tokencup_model::HistorySourcePref {
                    enabled: settings.read_cc_switch,
                },
            );
        }
        super::write_kv(&tx, "settings", &saved)?;
        crate::git::prune_disabled(&tx, &saved)?;
        if let Some((key, value)) = companion {
            super::write_kv(&tx, key, value)?;
        }
        tx.commit()?;
        if changed {
            self.resolver = resolver;
        }
        Ok(())
    }

    /// Retry provisional mappings and process a batch of recorded Git facts.
    /// Directories seen alive are never probed here.
    pub fn refresh_missing_projects(&mut self) -> StoreResult<usize> {
        let count = self.refresh_missing_project_paths()?;
        self.refresh_project_git(CodexSource::detect().as_ref())?;
        Ok(count)
    }

    pub fn missing_project_paths_due(&self) -> bool {
        self.last_missing_refresh
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(300))
    }

    fn refresh_missing_project_paths(&mut self) -> StoreResult<usize> {
        let observed = self.observe_missing_project_paths()?;
        self.apply_missing_project_paths(observed)
    }

    /// Probe outside the SQLite transaction and shared desktop writer lock.
    pub fn observe_missing_project_paths(&self) -> StoreResult<MissingProjectPaths> {
        let (roots, missing) = self.read_snapshot(|| {
            let mut stmt = self
                .conn
                .prepare_cached("SELECT cwd FROM cwd_map WHERE missing ORDER BY seq")?;
            let missing = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((workspace_roots(&self.conn)?, missing))
        })?;
        let mut resolved = Vec::new();
        if !missing.is_empty() {
            let fallback;
            let resolver = match self
                .resolver
                .as_ref()
                .filter(|r| r.workspace_roots() == roots)
            {
                Some(resolver) => resolver,
                None => {
                    fallback = ProjectResolver::new(&roots);
                    &fallback
                }
            };
            for cwd in missing {
                if let Some(found) = resolver.resolve_cwd(&cwd, &[]).filter(|r| !is_missing(r)) {
                    resolved.push((cwd, found));
                }
            }
        }
        Ok(MissingProjectPaths { roots, resolved })
    }

    pub fn apply_missing_project_paths(
        &mut self,
        observed: MissingProjectPaths,
    ) -> StoreResult<usize> {
        if observed.resolved.is_empty() {
            self.last_missing_refresh = Some(Instant::now());
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if observed.roots != workspace_roots(&tx)? {
            return Ok(0);
        }
        let mut updated = Vec::new();
        for (cwd, mut found) in observed.resolved {
            let canonical: Option<String> = tx
                .query_row(
                    "SELECT canonical FROM cwd_map WHERE cwd = ? AND missing",
                    [&cwd],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(canonical) = canonical {
                if let Some(facts) = &mut found.facts {
                    let previous_key = format!("path:{canonical}");
                    let had_own_key: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM project_keys WHERE key = ?)",
                        [&previous_key],
                        |row| row.get(0),
                    )?;
                    if had_own_key && !facts.keys.contains(&previous_key) {
                        facts.keys.push(previous_key);
                    }
                }
                updated.push((cwd, found));
            }
        }
        let count = updated.len();
        if count != 0 {
            cache_resolutions(&tx, updated)?;
            rebuild(&tx)?;
            crate::heavy_reads::refresh(&tx)?;
        }
        tx.commit()?;
        self.last_missing_refresh = Some(Instant::now());
        Ok(count)
    }

    pub fn seed_project_git(&mut self) -> StoreResult<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        project_git::seed(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn observe_project_git(
        &self,
        source: &CodexSource,
    ) -> StoreResult<Vec<ProjectGitObservation>> {
        project_git::observe(&self.conn, source)
    }

    pub fn apply_project_git(
        &mut self,
        observations: Vec<ProjectGitObservation>,
    ) -> StoreResult<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = project_git::apply(&tx, observations)?;
        if changed {
            rebuild(&tx)?;
            crate::heavy_reads::refresh(&tx)?;
        }
        tx.commit()?;
        Ok(changed)
    }

    fn refresh_project_git(&mut self, source: Option<&CodexSource>) -> StoreResult<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if project_git::refresh(&tx, source)? {
            rebuild(&tx)?;
            crate::heavy_reads::refresh(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }
}

pub(crate) fn canonical_id(conn: &Connection, id: &str) -> StoreResult<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT COALESCE(alias_of, id) FROM projects WHERE id = ?",
            [id],
            |row| row.get(0),
        )
        .optional()?)
}

fn require_id(conn: &Connection, id: &str) -> StoreResult<String> {
    canonical_id(conn, id)?.ok_or(StoreError::ProjectRule("project ID was not found"))
}

fn rules(conn: &Connection) -> StoreResult<Vec<ProjectRule>> {
    let mut stmt = conn.prepare_cached("SELECT id, action FROM project_rules ORDER BY seq")?;
    let rows = stmt.query_map([], |row| {
        Ok(ProjectRule {
            id: row.get(0)?,
            action: crate::decode_json(row, 1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn random_id(conn: &Connection, prefix: &str) -> StoreResult<String> {
    let bytes: Vec<u8> = conn.query_row("SELECT randomblob(8)", [], |r| r.get(0))?;
    let array = <[u8; 8]>::try_from(bytes)
        .map_err(|_| StoreError::ProjectRule("SQLite returned an invalid random ID"))?;
    let bits = u64::from_le_bytes(array);
    let alphabet = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut id = format!("{prefix}_");
    for i in 0..12 {
        id.push(char::from(alphabet[((bits >> (5 * i)) & 31) as usize]));
    }
    Ok(id)
}

fn workspace_roots(conn: &Connection) -> StoreResult<Vec<String>> {
    let saved: Option<String> = conn
        .query_row("SELECT value FROM kv WHERE key = 'settings'", [], |r| {
            r.get(0)
        })
        .optional()?;
    let settings = saved
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    Ok(settings
        .as_ref()
        .and_then(|s| s["workspaceRoots"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect())
}

fn get_resolver<'a>(
    conn: &Connection,
    resolver: &'a mut Option<ProjectResolver>,
) -> StoreResult<&'a ProjectResolver> {
    let roots = workspace_roots(conn)?;
    if let Some(resolver) = resolver {
        if resolver.workspace_roots() != roots {
            *resolver = ProjectResolver::new(&roots);
        }
        return Ok(resolver);
    }
    Ok(resolver.insert(ProjectResolver::new(&roots)))
}

pub(crate) fn migrate(conn: &Connection) -> StoreResult<()> {
    let mut stmt = conn.prepare(
        "SELECT cwd FROM events WHERE cwd IS NOT NULL
         UNION SELECT cwd FROM sessions WHERE cwd IS NOT NULL
         UNION SELECT cwd FROM daily_rollups WHERE cwd <> ? ORDER BY cwd",
    )?;
    let cwds = stmt
        .query_map([UNKNOWN_PROJECT], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure_cwds(conn, &mut None, cwds.iter().map(String::as_str))?;
    Ok(())
}

pub(crate) fn ensure_cwds<'a>(
    conn: &Connection,
    resolver: &mut Option<ProjectResolver>,
    cwds: impl IntoIterator<Item = &'a str>,
) -> StoreResult<HashMap<String, Option<String>>> {
    let mut seen = HashSet::new();
    let mut ids = HashMap::new();
    let mut unseen = Vec::new();
    let mut find = conn.prepare_cached("SELECT project_id FROM cwd_map WHERE cwd = ?")?;
    for cwd in cwds {
        if seen.insert(cwd) {
            match find.query_row([cwd], |row| row.get(0)).optional()? {
                Some(id) => {
                    ids.insert(cwd.to_owned(), id);
                }
                None => unseen.push(cwd),
            }
        }
    }
    if unseen.is_empty() {
        return Ok(ids);
    }
    let resolver = get_resolver(conn, resolver)?;
    let mut updated = Vec::new();
    for cwd in &unseen {
        let found = resolver.resolve_cwd(cwd, &[]).unwrap_or(ResolvedCwd {
            canonical: String::new(),
            facts: None,
        });
        updated.push(((*cwd).to_owned(), found));
    }
    cache_resolutions(conn, updated)?;
    rebuild(conn)?;
    // Discovering a new key can merge IDs already present in this batch.
    for (cwd, id) in &mut ids {
        *id = find.query_row([cwd], |row| row.get(0))?;
    }
    for cwd in unseen {
        ids.insert(cwd.to_owned(), find.query_row([cwd], |row| row.get(0))?);
    }
    Ok(ids)
}

struct CachedCwd {
    path: String,
    resolved: ResolvedCwd,
    project_id: Option<String>,
    indexed: bool,
}

pub struct MissingProjectPaths {
    roots: Vec<String>,
    resolved: Vec<(String, ResolvedCwd)>,
}

fn cached_cwds(conn: &Connection) -> StoreResult<Vec<CachedCwd>> {
    let mut stmt = conn.prepare_cached(
        "SELECT cwd, canonical, facts, project_id, indexed FROM cwd_map ORDER BY seq",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(CachedCwd {
            path: r.get(0)?,
            resolved: ResolvedCwd {
                canonical: r.get(1)?,
                facts: if matches!(r.get_ref(2)?, rusqlite::types::ValueRef::Null) {
                    None
                } else {
                    Some(crate::decode_json(r, 2)?)
                },
            },
            project_id: r.get(3)?,
            indexed: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn known_roots(cwds: &[CachedCwd]) -> Vec<String> {
    cwds.iter()
        .filter_map(|cwd| cwd.resolved.facts.as_ref())
        .filter(|f| f.method != ProjectMethod::Missing)
        .map(|f| f.root.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn known_root_prefixes(cwds: &[CachedCwd]) -> BTreeMap<String, String> {
    let mut prefixes: BTreeMap<_, _> = known_roots(cwds)
        .into_iter()
        .map(|root| (path_key(&root), root))
        .collect();
    let mut containers = BTreeMap::<String, BTreeMap<String, &ProjectFacts>>::new();
    for facts in cwds.iter().filter_map(|cwd| cwd.resolved.facts.as_ref()) {
        let Some(worktree) = &facts.linked_worktree else {
            continue;
        };
        let worktree = path_key(worktree);
        prefixes
            .entry(worktree.clone())
            .or_insert_with(|| facts.root.clone());
        if let Some((parent, _)) = worktree.rsplit_once('/') {
            containers
                .entry(parent.into())
                .or_default()
                .insert(worktree.clone(), facts);
        }
    }
    for (container, worktrees) in containers {
        // A dedicated, repo-named worktree directory can outlive individual
        // registrations. Require a verified checkout and refuse containers
        // with evidence of more than one Git common directory.
        let Some(first) = worktrees.values().next() else {
            continue;
        };
        let common = first.keys.first().filter(|key| key.starts_with("git:"));
        if common.is_none() || worktrees.values().any(|facts| facts.keys.first() != common) {
            continue;
        }
        let folder = file_name(&container).to_lowercase();
        let named_for_repo = ["-wt", "-worktrees"].iter().any(|suffix| {
            folder.strip_suffix(suffix).is_some_and(|name| {
                name == first.name_hint.to_lowercase()
                    || name == file_name(&first.root).to_lowercase()
            })
        });
        if named_for_repo {
            prefixes
                .entry(container)
                .or_insert_with(|| first.root.clone());
        }
    }
    prefixes
}

fn is_missing(found: &ResolvedCwd) -> bool {
    found
        .facts
        .as_ref()
        .is_some_and(|f| f.method == ProjectMethod::Missing)
}

fn cache_resolutions(conn: &Connection, updated: Vec<(String, ResolvedCwd)>) -> StoreResult<()> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO cwd_map (cwd, canonical, facts, missing) VALUES (?, ?, ?, ?)
         ON CONFLICT (cwd) DO UPDATE SET canonical = excluded.canonical, facts = excluded.facts,
                                        missing = excluded.missing",
    )?;
    for (cwd, resolved) in updated {
        stmt.execute(params![
            cwd,
            resolved.canonical,
            resolved
                .facts
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
            is_missing(&resolved)
        ])?;
    }
    Ok(())
}

#[derive(Default)]
struct Components(HashMap<i64, i64>);

impl Components {
    fn find(&mut self, id: i64) -> i64 {
        let mut root = id;
        while let Some(parent) = self.0.get(&root) {
            root = *parent;
        }
        let mut next = id;
        while next != root {
            next = self.0.insert(next, root).unwrap_or(root);
        }
        root
    }

    fn join_older(&mut self, a: i64, b: i64) {
        let a = self.find(a);
        let b = self.find(b);
        if a != b {
            self.0.insert(a.max(b), a.min(b));
        }
    }

    fn join_into(&mut self, target: i64, source: i64) {
        let target = self.find(target);
        let source = self.find(source);
        if target != source {
            self.0.insert(source, target);
        }
    }
}

struct Identity {
    was_hidden: bool,
    seq: i64,
    id: String,
    split_path: Option<String>,
}

#[derive(Clone)]
struct Display {
    root: String,
    name: String,
    remote: Option<String>,
    method: ProjectMethod,
    hidden: bool,
}

impl Display {
    fn from_facts(facts: &ProjectFacts) -> Self {
        Self {
            root: facts.root.clone(),
            name: facts.name_hint.clone(),
            remote: facts.remote.clone(),
            method: facts.method,
            hidden: false,
        }
    }

    fn split(path: &str) -> Self {
        Self {
            root: path.to_owned(),
            name: file_name(path).into(),
            remote: None,
            method: ProjectMethod::Cwd,
            hidden: false,
        }
    }

    fn add_remote(&mut self, remote: &Option<String>) {
        if self.remote.is_none() {
            if let Some(remote) = remote {
                self.remote = Some(remote.clone());
                self.name = file_name(remote).into();
            }
        }
    }
}

fn rebuild(conn: &Connection) -> StoreResult<()> {
    let mut cwds = cached_cwds(conn)?;
    let active_rules = rules(conn)?;
    let roots = known_root_prefixes(&cwds);
    let mut prior_roots = conn.prepare_cached(
        "SELECT root_path FROM projects WHERE root_path IS NOT NULL AND split_path IS NULL",
    )?;
    let prior_roots = prior_roots
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut keys = load_keys(conn)?;
    let mut components = Components::default();
    let mut split_paths = HashMap::new();
    let mut by_path = HashMap::new();
    let mut verified_remotes = HashMap::new();
    let mut mark_indexed = conn.prepare_cached("UPDATE cwd_map SET indexed = 1 WHERE cwd = ?")?;

    // Assign keys in first-seen order. Each key has its own stable owner so a
    // temporary split or a workspace change can remove a link from the graph.
    for cached in &mut cwds {
        let spelled = normalize_cwd(&cached.path).unwrap_or_default();
        let spelled_key = path_key(&spelled);
        let split = active_rules
            .iter()
            .filter_map(|rule| match &rule.action {
                ProjectRuleAction::Split { path } => Some((path_key(path), path.as_str())),
                _ => None,
            })
            .filter(|(key, _)| {
                is_path_prefix(key, &spelled_key) || is_path_prefix(key, &cached.resolved.canonical)
            })
            .max_by_key(|(key, _)| key.len());
        if let Some((key, path)) = split {
            split_paths.insert(cached.path.clone(), (key, path));
            // Existing automatic links survive a split. A new cwd observed
            // under an active split can only add automatic links after undo.
            if !cached.indexed {
                continue;
            }
        }
        let Some(facts) = &mut cached.resolved.facts else {
            continue;
        };
        if facts.method == ProjectMethod::Missing {
            // A previously unseen path can be attributed using roots discovered
            // in the same batch, or in a later sync.
            let root = roots
                .iter()
                .filter(|(prefix, _)| is_path_prefix(prefix, &cached.resolved.canonical))
                .max_by_key(|(prefix, _)| prefix.len())
                .map(|(_, root)| root)
                .or_else(|| {
                    prior_roots
                        .iter()
                        .filter(|root| is_path_prefix(&path_key(root), &cached.resolved.canonical))
                        .max_by_key(|root| root.len())
                })
                // The resolver's spelling, which a checkout found there later shares.
                .unwrap_or(&facts.root)
                .clone();
            facts.name_hint = file_name(&root).into();
            facts.keys = vec![format!("path:{}", path_key(&root))];
            facts.root = root;
            let prior_key = format!("path:{}", cached.resolved.canonical);
            if prior_key != facts.keys[0] && keys.contains_key(&prior_key) {
                facts.keys.push(prior_key);
            }
        }
        let mut owner = None;
        for key in &facts.keys {
            let seq = match keys.get(key) {
                Some(seq) => *seq,
                None => {
                    conn.execute(
                        "INSERT INTO projects (id) VALUES (?)",
                        [random_id(conn, "p")?],
                    )?;
                    let seq = conn.last_insert_rowid();
                    conn.execute("INSERT INTO project_keys VALUES (?, ?)", params![key, seq])?;
                    keys.insert(key.clone(), seq);
                    seq
                }
            };
            if let Some(first) = owner {
                components.join_older(first, seq);
            } else {
                owner = Some(seq);
            }
        }
        if let Some(owner) = owner {
            if !cached.indexed {
                mark_indexed.execute([&cached.path])?;
            }
            by_path.insert(cached.path.clone(), owner);
            if let Some(remote) = facts.remote.as_ref().filter(|_| {
                facts.method == ProjectMethod::Git && !split_paths.contains_key(&cached.path)
            }) {
                verified_remotes.entry(remote.clone()).or_insert(owner);
            }
        }
    }

    // Session records only link a missing cwd to a verified checkout. Keep
    // the checkout's stable ID even if the missing cwd was imported first.
    let live_components: HashSet<_> = cwds
        .iter()
        .filter(|cached| !is_missing(&cached.resolved))
        .filter_map(|cached| by_path.get(&cached.path))
        .map(|&owner| components.find(owner))
        .collect();
    let recorded = project_git::unambiguous_remotes(conn)?;
    let mut remote_links = BTreeMap::<_, BTreeSet<_>>::new();
    for cached in &cwds {
        if is_missing(&cached.resolved) && !split_paths.contains_key(&cached.path) {
            if let Some((&source, &target)) = by_path.get(&cached.path).zip(
                recorded
                    .get(&cached.path)
                    .and_then(|remote| verified_remotes.get(remote)),
            ) {
                let source = components.find(source);
                if !live_components.contains(&source) {
                    remote_links
                        .entry(source)
                        .or_default()
                        .insert(components.find(target));
                }
            }
        }
    }
    for (source, targets) in remote_links {
        if targets.len() == 1 {
            if let Some(target) = targets.first() {
                components.join_into(*target, source);
            }
        }
    }

    let mut stmt =
        conn.prepare_cached("SELECT seq, id, split_path, hidden FROM projects ORDER BY seq")?;
    let identities = stmt
        .query_map([], |r| {
            Ok(Identity {
                was_hidden: r.get(3)?,
                seq: r.get(0)?,
                id: r.get(1)?,
                split_path: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let by_id: HashMap<_, _> = identities.iter().map(|p| (p.id.as_str(), p.seq)).collect();
    let by_split: HashMap<_, _> = identities
        .iter()
        .filter_map(|p| Some((p.split_path.as_deref()?, p.seq)))
        .collect();
    let ids: HashMap<_, _> = identities.iter().map(|p| (p.seq, p.id.as_str())).collect();
    let mut display = BTreeMap::<i64, Display>::new();
    for cached in &cwds {
        if let Some((split, path)) = split_paths.get(&cached.path) {
            let seq = *by_split.get(split.as_str()).ok_or(StoreError::ProjectRule(
                "split rule has no project identity",
            ))?;
            by_path.insert(cached.path.clone(), seq);
            display.entry(seq).or_insert_with(|| Display::split(path));
        } else if let (Some(&seq), Some(facts)) =
            (by_path.get(&cached.path), &cached.resolved.facts)
        {
            let fields = display
                .entry(components.find(seq))
                .or_insert_with(|| Display::from_facts(facts));
            if (fields.method == ProjectMethod::Missing && facts.method != ProjectMethod::Missing)
                || (fields.method != ProjectMethod::Git && facts.method == ProjectMethod::Git)
            {
                *fields = Display::from_facts(facts);
            } else {
                fields.add_remote(&facts.remote);
            }
        }
    }

    for rule in &active_rules {
        if let ProjectRuleAction::Merge { project_ids, .. } = &rule.action {
            let mut members = project_ids
                .iter()
                .filter_map(|id| by_id.get(id.as_str()))
                .copied();
            if let Some(target) = members.next() {
                for member in members {
                    components.join_into(target, member);
                }
            }
        }
    }
    for (seq, fields) in display.clone() {
        let target = components.find(seq);
        if target != seq {
            display
                .entry(target)
                .or_insert_with(|| fields.clone())
                .add_remote(&fields.remote);
            display.remove(&seq);
        }
    }

    for rule in &active_rules {
        let (id, name, hide) = match &rule.action {
            ProjectRuleAction::Merge { project_ids, name } => {
                (project_ids.first(), name.as_deref(), None)
            }
            ProjectRuleAction::Rename { project_id, name } => {
                (Some(project_id), Some(name.as_str()), None)
            }
            ProjectRuleAction::Hide { project_id, hidden } => {
                (Some(project_id), None, Some(*hidden))
            }
            ProjectRuleAction::Split { .. } => continue,
        };
        if let Some(fields) = id
            .and_then(|id| by_id.get(id.as_str()))
            .and_then(|seq| display.get_mut(&components.find(*seq)))
        {
            if let Some(name) = name {
                fields.name = name.trim().into();
            }
            if let Some(hidden) = hide {
                fields.hidden = hidden;
            }
        }
    }

    // An undone split keeps its former ID as a link to its current project.
    for (&split, &seq) in &by_split {
        if !display.contains_key(&components.find(seq))
            && !split_paths.values().any(|(path, _)| path == split)
        {
            let target = cwds
                .iter()
                .find(|cwd| {
                    is_path_prefix(split, &cwd.resolved.canonical)
                        && by_path.contains_key(&cwd.path)
                })
                .and_then(|cwd| by_path.get(&cwd.path));
            if let Some(&target) = target {
                components.join_into(target, seq);
            }
        }
    }

    let mut newly_hidden = false;
    let names = display_names(&display);
    let mut set_project = conn.prepare_cached(
        "UPDATE projects SET alias_of = ?1, root_path = ?2, remote = ?3,
                base_name = ?4, name = ?5, hidden = ?6
         WHERE seq = ?7 AND (alias_of, root_path, remote, base_name, name, hidden)
                            IS NOT (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for identity in identities.iter() {
        let target = components.find(identity.seq);
        let fields = display.get(&identity.seq);
        let alias = (target != identity.seq && display.contains_key(&target)).then(|| ids[&target]);
        newly_hidden |= !identity.was_hidden && fields.is_some_and(|f| f.hidden);
        set_project.execute(params![
            alias,
            fields.map(|f| &f.root),
            fields.and_then(|f| f.remote.as_deref()),
            fields.map(|f| &f.name),
            names.get(&identity.seq),
            fields.is_some_and(|f| f.hidden),
            identity.seq,
        ])?;
    }

    let mut set_cwd = conn.prepare_cached("UPDATE cwd_map SET project_id = ? WHERE cwd = ?")?;
    for cached in cwds {
        let assigned = by_path
            .get(&cached.path)
            .map(|seq| ids[&components.find(*seq)]);
        if assigned != cached.project_id.as_deref() {
            newly_hidden |= assigned
                .and_then(|id| by_id.get(id))
                .and_then(|seq| display.get(seq))
                .is_some_and(|f| f.hidden);
            set_cwd.execute(params![assigned, cached.path])?;
        }
    }
    // Hiding a project can also happen via merge, split or undo. Purge
    // prior transcript fragments atomically with the new visibility rules.
    // No journal exists until someone opens Wrapped.
    if newly_hidden {
        conn.execute(
            "DELETE FROM kv WHERE key GLOB 'wrapped:[0-9]*:part:*'
                      OR key GLOB 'wrapped:[0-9]*:offsets'
                      OR (key GLOB 'wrapped:[0-9]*' AND instr(substr(key,9),':')=0)",
            [],
        )?;
    }
    Ok(())
}

fn load_keys(conn: &Connection) -> StoreResult<HashMap<String, i64>> {
    let mut stmt = conn.prepare_cached("SELECT key, project_seq FROM project_keys")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn display_names(projects: &BTreeMap<i64, Display>) -> HashMap<i64, String> {
    let mut counts = HashMap::<String, usize>::new();
    for fields in projects.values() {
        *counts.entry(fields.name.to_lowercase()).or_default() += 1;
    }
    let mut result = HashMap::new();
    for (&seq, fields) in projects {
        let name = if counts[&fields.name.to_lowercase()] > 1 {
            let parent = fields
                .root
                .trim_end_matches('/')
                .rsplit_once('/')
                .map(|(parent, _)| parent)
                .unwrap_or("");
            let suffix = if parent.is_empty() {
                &fields.root
            } else {
                file_name(parent)
            };
            format!("{} ({suffix})", fields.name)
        } else {
            fields.name.clone()
        };
        result.insert(seq, name);
    }
    let mut unique = HashMap::<String, usize>::new();
    for name in result.values() {
        *unique.entry(name.to_lowercase()).or_default() += 1;
    }
    for (seq, name) in &mut result {
        if unique[&name.to_lowercase()] > 1 {
            *name = format!("{} ({})", projects[seq].name, projects[seq].root);
        }
    }
    result
}
