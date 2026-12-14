use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

use chrono::{Days, Local, NaiveDate};
use rusqlite::{params, Connection};
use tokencup_collector::common::home_dir;
use tokencup_collector::project::normalize_cwd;
use tokencup_model::{MergeCandidate, MergeSignal, ProjectSuggestion, ProjectSuggestionKind};

use super::{cached_cwds, file_name, is_missing, is_path_prefix, path_key, project_git};
use crate::{Store, StoreResult};

const SIGNALS: [(MergeSignal, f64); 9] = [
    (MergeSignal::SameRemote, 0.9),
    (MergeSignal::LinkedWorktree, 0.9),
    (MergeSignal::WorktreeFolder, 0.6),
    (MergeSignal::Nested, 0.6),
    (MergeSignal::SharedBranch, 0.35),
    (MergeSignal::ConcurrentSessions, 0.35),
    (MergeSignal::SameName, 0.4),
    (MergeSignal::SimilarName, 0.25),
    (MergeSignal::FolderGone, 0.1),
];

const CANDIDATE_MIN: f64 = 0.3;
const STRUCTURAL_CANDIDATE_MIN: f64 = 0.15;
const GROUP_MIN: f64 = 0.6;
const CANDIDATE_LIMIT: usize = 5;
const MAX_BRANCH_PROJECTS: usize = 2;
const MAX_CONCURRENT_PROJECTS: usize = 2;
const MIN_CONCURRENT_SESSIONS: usize = 2;
const CONCURRENT_RATIO: (usize, usize) = (3, 5);
const DEFAULT_BRANCHES: &[&str] = &[
    "main", "master", "develop", "dev", "trunk", "HEAD", "gh-pages", "release",
];

impl Store {
    pub fn project_merge_candidates(&self, project_id: &str) -> StoreResult<Vec<MergeCandidate>> {
        read_ranking(self, |ranking| ranking.candidates(project_id))
    }

    pub fn project_suggestions(&self) -> StoreResult<Vec<ProjectSuggestion>> {
        read_ranking(self, |ranking| {
            ranking
                .suggestions
                .get_or_insert_with(|| compute_suggestions(&ranking.projects))
                .clone()
        })
    }
}

#[derive(Default)]
struct Ranking {
    projects: Vec<Project>,
    candidates: HashMap<String, Vec<MergeCandidate>>,
    suggestions: Option<Vec<ProjectSuggestion>>,
}

impl Ranking {
    fn load(conn: &Connection, today: NaiveDate) -> StoreResult<Self> {
        Ok(Self {
            projects: load_projects(conn, today)?,
            ..Self::default()
        })
    }

    fn candidates(&mut self, id: &str) -> Vec<MergeCandidate> {
        if let Some(candidates) = self.candidates.get(id) {
            return candidates.clone();
        }
        let Some(index) = self
            .projects
            .iter()
            .position(|project| project.id == id && !project.hidden)
        else {
            return Vec::new();
        };
        let mut candidates: Vec<_> = self
            .projects
            .iter()
            .enumerate()
            .filter_map(|(target_index, target)| {
                let pair = Pair::new(&self.projects, index, target_index)?;
                if pair.source != index {
                    return None;
                }
                let evidence = Evidence::between(&self.projects, pair, false)?;
                Some((target, evidence))
            })
            .collect();
        candidates.sort_by(|a, b| {
            b.1.structural
                .cmp(&a.1.structural)
                .then_with(|| b.1.score.total_cmp(&a.1.score))
        });
        let candidates: Vec<_> = candidates
            .into_iter()
            .take(CANDIDATE_LIMIT)
            .map(|(target, evidence)| MergeCandidate {
                project_id: target.id.clone(),
                score: evidence.score,
                signals: signals(evidence.flags),
            })
            .collect();
        self.candidates.insert(id.to_owned(), candidates.clone());
        candidates
    }
}

struct CachedRanking {
    path: Option<String>,
    database_id: [u8; 16],
    revision: i64,
    date: NaiveDate,
    value: Ranking,
}

static CACHE: Mutex<Option<CachedRanking>> = Mutex::new(None);

fn read_ranking<T>(store: &Store, read: impl FnOnce(&mut Ranking) -> T) -> StoreResult<T> {
    let conn = &store.conn;
    let today = Local::now().date_naive();
    if !conn.is_autocommit() {
        // Keep a caller's existing snapshot, which may contain uncommitted data.
        return Ok(read(&mut Ranking::load(conn, today)?));
    }
    store.read_snapshot(|| {
        let (database_id, revision) = conn
            .prepare_cached("SELECT database_id, revision FROM project_merge_revision")?
            .query_row([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let path = conn.path();
        let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(entry) = cache.as_mut().filter(|entry| {
            entry.path.as_deref() == path
                && entry.database_id == database_id
                && entry.revision == revision
                && entry.date == today
        }) {
            return Ok(read(&mut entry.value));
        }
        let mut value = Ranking::load(conn, today)?;
        let out = read(&mut value);
        *cache = Some(CachedRanking {
            path: path.map(str::to_owned),
            database_id,
            revision,
            date: today,
            value,
        });
        Ok(out)
    })
}

#[derive(Default)]
struct Project {
    id: String,
    seq: i64,
    root: String,
    name: String,
    remote: Option<String>,
    cost: f64,
    starts: Vec<i64>,
    intervals: Vec<(i64, i64)>,
    specific_overlaps: OnceCell<Vec<usize>>,
    branches: BTreeSet<String>,
    checkout_dirs: BTreeSet<String>,
    linked_dirs: BTreeSet<String>,
    remotes: BTreeSet<String>,
    name_stems: BTreeSet<String>,
    names: BTreeSet<String>,
    containers: BTreeSet<String>,
    missing: bool,
    seen_cwd: bool,
    hidden: bool,
    container: bool,
    ephemeral: bool,
}

fn compute_suggestions(projects: &[Project]) -> Vec<ProjectSuggestion> {
    let mut legacy = Vec::new();
    let mut edges = Vec::new();
    let mut outermost_parent_len = vec![usize::MAX; projects.len()];
    for (index, project) in projects.iter().enumerate() {
        if project.ephemeral || project.hidden {
            continue;
        }
        for (other_index, other) in projects[..index].iter().enumerate() {
            if other.ephemeral || other.hidden {
                continue;
            }
            let Some(pair) = Pair::new(projects, index, other_index) else {
                continue;
            };
            if let Some(kind) = legacy_kind(project, other, pair.nested) {
                legacy.push((pair.target, pair.source, kind));
            }
            if pair.nested {
                let length = &mut outermost_parent_len[pair.source];
                *length = (*length).min(projects[pair.target].root.len());
            }
            if let Some(evidence) = Evidence::between(projects, pair, true) {
                edges.push((pair, evidence));
            }
        }
    }
    // A nested edge can only lead to the outermost eligible ancestor.
    edges.retain(|(pair, _)| {
        !pair.nested || projects[pair.target].root.len() == outermost_parent_len[pair.source]
    });
    // Claim the strongest links first. A claimed source cannot lead a group,
    // and an existing leader cannot become a source in a different group.
    edges.sort_unstable_by(|(a, a_evidence), (b, b_evidence)| {
        b_evidence
            .score
            .total_cmp(&a_evidence.score)
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| a.source.cmp(&b.source))
    });
    let mut assigned = vec![None; projects.len()];
    let mut groups = vec![Vec::new(); projects.len()];
    for (pair, evidence) in edges {
        if assigned[pair.source].is_none()
            && groups[pair.source].is_empty()
            && assigned[pair.target].is_none()
        {
            assigned[pair.source] = Some(pair.target);
            groups[pair.target].push((&projects[pair.source], evidence));
        }
    }
    let mut likely = Vec::new();
    for (target, members) in projects
        .iter()
        .zip(groups)
        .filter(|(_, group)| !group.is_empty())
    {
        likely.push(ProjectSuggestion {
            project_ids: std::iter::once(&target.id)
                .chain(members.iter().map(|(source, _)| &source.id))
                .cloned()
                .collect(),
            reason: "These projects share evidence of belonging to the same project".into(),
            kind: ProjectSuggestionKind::LikelyPart,
            target_id: Some(target.id.clone()),
            score: Some(members[0].1.score),
            signals: Some(signals(
                members
                    .iter()
                    .fold(0, |flags, (_, item)| flags | item.flags),
            )),
        });
    }
    likely.sort_by(|a, b| {
        b.score
            .unwrap_or_default()
            .total_cmp(&a.score.unwrap_or_default())
    });
    legacy.retain(|&(a, b, _)| assigned[a].unwrap_or(a) != assigned[b].unwrap_or(b));
    legacy.sort_unstable_by_key(|&(a, b, _)| {
        let (a, b) = (projects[a].seq, projects[b].seq);
        (a.min(b), a.max(b))
    });
    likely.extend(
        legacy
            .into_iter()
            .map(|(a, b, kind)| legacy_suggestion(&projects[a], &projects[b], kind)),
    );
    likely
}

fn load_projects(conn: &Connection, today: NaiveDate) -> StoreResult<Vec<Project>> {
    let roots = ContainerRoots::new(home_dir().as_deref(), &std::env::temp_dir());
    let mut stmt = conn.prepare_cached(
        "SELECT id, seq, root_path, base_name, remote, hidden FROM projects
         WHERE alias_of IS NULL AND root_path IS NOT NULL ORDER BY seq",
    )?;
    let mut projects = stmt
        .query_map([], |row| {
            let root: String = row.get(2)?;
            let name: String = row.get(3)?;
            let remote: Option<String> = row.get(4)?;
            let names: BTreeSet<_> = [
                Some(name.to_lowercase()),
                Some(file_name(&root).to_lowercase()),
                remote
                    .as_deref()
                    .map(|remote| file_name(remote).to_lowercase()),
            ]
            .into_iter()
            .flatten()
            .collect();
            let name_stems = names
                .iter()
                .filter_map(|name| stem(name))
                .map(str::to_owned)
                .collect();
            let root = path_key(&root);
            Ok(Project {
                id: row.get(0)?,
                seq: row.get(1)?,
                container: roots.is_container(&root),
                ephemeral: roots.is_ephemeral(&root),
                containers: container_stems(&root).collect(),
                root,
                name: name.to_lowercase(),
                remotes: remote.iter().cloned().collect(),
                remote,
                name_stems,
                names,
                missing: true,
                hidden: row.get(5)?,
                ..Project::default()
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let index: HashMap<_, _> = projects
        .iter()
        .enumerate()
        .map(|(i, p)| (p.id.clone(), i))
        .collect();

    let recorded = project_git::unambiguous_remotes(conn)?;
    for cwd in cached_cwds(conn)? {
        let Some(project) = cwd.project_id.as_ref().and_then(|id| index.get(id)) else {
            continue;
        };
        let project = &mut projects[*project];
        if project.hidden {
            continue;
        }
        project.missing &= is_missing(&cwd.resolved);
        project.seen_cwd = true;
        project
            .containers
            .extend(container_stems(&cwd.resolved.canonical));
        if let Some(facts) = cwd.resolved.facts {
            if let Some(remote) = facts.remote {
                project.remotes.insert(remote);
            }
            for git in facts.keys.into_iter().filter(|key| key.starts_with("git:")) {
                if facts.linked_worktree.is_some() {
                    project.linked_dirs.insert(git.clone());
                }
                project.checkout_dirs.insert(git);
            }
        }
        if let Some(remote) = recorded.get(&cwd.path) {
            project.remotes.insert(remote.clone());
        }
    }

    let mut stmt = conn.prepare_cached(
        "SELECT project_id, started_ms, last_active_ms, git_branch FROM sessions
         WHERE project_id IS NOT NULL ORDER BY started_ms",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let Some(&ix) = index.get(&id) else { continue };
        let project = &mut projects[ix];
        if let Some(branch) = row.get::<_, Option<String>>(3)? {
            if let Some(branch) = feature_branch(&branch) {
                if !project.branches.contains(branch) {
                    project.branches.insert(branch.to_owned());
                }
            }
        }
        let start: i64 = row.get(1)?;
        let end = row.get::<_, i64>(2)?.max(start);
        project.starts.push(start);
        match project.intervals.last_mut() {
            Some((_, last_end)) if start <= *last_end => *last_end = end.max(*last_end),
            _ => project.intervals.push((start, end)),
        }
    }

    // Completed local calendar days can come from the retained rollups. Use
    // the same calendar as ingestion for the trailing 90-day window.
    let from = today.checked_sub_days(Days::new(89)).unwrap_or(today);
    let mut stmt = conn.prepare_cached(
        "SELECT project_id, sum(cost_usd) FROM daily_rollups
         WHERE local_date BETWEEN ? AND ? AND project_id IS NOT NULL GROUP BY project_id",
    )?;
    let mut rows = stmt.query(params![from.to_string(), today.to_string()])?;
    while let Some(row) = rows.next()? {
        if let Some(&ix) = index.get(&row.get::<_, String>(0)?) {
            projects[ix].cost = row.get(1)?;
        }
    }

    let mut branch_counts = HashMap::new();
    for project in &projects {
        for branch in &project.branches {
            *branch_counts.entry(branch.as_str()).or_insert(0) += 1;
        }
    }
    let rare: HashSet<_> = branch_counts
        .into_iter()
        .filter(|&(_, count)| (2..=MAX_BRANCH_PROJECTS).contains(&count))
        .map(|(branch, _)| branch.to_owned())
        .collect();
    for project in &mut projects {
        project.branches.retain(|branch| rare.contains(branch));
    }
    projects.sort_by(|a, b| {
        b.cost
            .total_cmp(&a.cost)
            .then_with(|| b.starts.len().cmp(&a.starts.len()))
            .then_with(|| {
                a.starts
                    .first()
                    .unwrap_or(&i64::MAX)
                    .cmp(b.starts.first().unwrap_or(&i64::MAX))
            })
            .then_with(|| a.seq.cmp(&b.seq))
    });
    Ok(projects)
}

#[derive(Clone, Copy)]
struct Evidence {
    score: f64,
    flags: u16,
    structural: bool,
}

impl Evidence {
    fn between(projects: &[Project], pair: Pair, banner: bool) -> Option<Self> {
        let (source, target) = (&projects[pair.source], &projects[pair.target]);
        let structure = [
            !source.remotes.is_disjoint(&target.remotes),
            !source.linked_dirs.is_disjoint(&target.checkout_dirs)
                || !target.linked_dirs.is_disjoint(&source.checkout_dirs),
            source.containers.iter().any(|container| {
                target.names.iter().any(|name| {
                    name == container
                        || name
                            .strip_prefix(container)
                            .is_some_and(|rest| rest.starts_with(is_separator))
                })
            }),
            pair.nested,
            !source.branches.is_disjoint(&target.branches),
        ];
        let structural = structure.contains(&true);
        if !structural && (banner || source.ephemeral) {
            return None;
        }
        let same_name = source.name == target.name;
        let ancillary = [
            source
                .specific_overlaps
                .get_or_init(|| specific_overlaps(projects, pair.source))
                .contains(&pair.target),
            same_name && distinctive(&source.name),
            !same_name && !source.name_stems.is_disjoint(&target.name_stems),
            source.seen_cwd && source.missing,
        ];
        let mut residual = 1.0;
        let mut flags = 0;
        for (index, ((_, weight), present)) in SIGNALS
            .iter()
            .zip(structure.into_iter().chain(ancillary))
            .enumerate()
        {
            if present {
                flags |= 1 << index;
                residual *= 1.0 - weight;
            }
        }
        let score = (1.0_f64 - residual).clamp(0.0, 1.0);
        let minimum = if banner {
            GROUP_MIN
        } else if structural {
            STRUCTURAL_CANDIDATE_MIN
        } else {
            CANDIDATE_MIN
        };
        (score >= minimum).then_some(Self {
            score,
            flags,
            structural,
        })
    }
}

fn signals(flags: u16) -> Vec<MergeSignal> {
    SIGNALS
        .iter()
        .enumerate()
        .filter_map(|(index, (signal, _))| (flags & (1 << index) != 0).then_some(*signal))
        .collect()
}

fn specific_overlaps(projects: &[Project], source: usize) -> Vec<usize> {
    let mut matches = Vec::new();
    if projects[source].starts.len() < MIN_CONCURRENT_SESSIONS {
        return matches;
    }
    for (index, target) in projects.iter().enumerate() {
        if source != index && concurrent(&projects[source], target) {
            if matches.len() == MAX_CONCURRENT_PROJECTS {
                return Vec::new();
            }
            matches.push(index);
        }
    }
    matches
}

fn concurrent(source: &Project, target: &Project) -> bool {
    let total = source.starts.len();
    let Some(((first_start, _), (_, last_end))) =
        target.intervals.first().zip(target.intervals.last())
    else {
        return false;
    };
    if source.starts[0] > *last_end || source.starts[total - 1] < *first_start {
        return false;
    }
    let required = (total * CONCURRENT_RATIO.0)
        .div_ceil(CONCURRENT_RATIO.1)
        .max(MIN_CONCURRENT_SESSIONS);
    let mut matches = 0;
    for (i, start) in source.starts.iter().enumerate() {
        let following = target.intervals.partition_point(|(from, _)| from <= start);
        matches += usize::from(following != 0 && target.intervals[following - 1].1 >= *start);
        if matches >= required {
            return true;
        }
        if matches + total - i - 1 < required {
            return false;
        }
    }
    false
}

fn feature_branch(raw: &str) -> Option<&str> {
    let raw = raw.trim();
    let branch = raw
        .strip_prefix("refs/heads/")
        .or_else(|| {
            raw.strip_prefix("refs/remotes/")?
                .split_once('/')
                .map(|(_, branch)| branch)
        })
        .unwrap_or(raw);
    if branch.is_empty()
        || DEFAULT_BRANCHES
            .iter()
            .any(|name| branch.eq_ignore_ascii_case(name))
        || matches!(
            branch,
            "(no branch)" | "(detached)" | "detached" | "(detached HEAD)" | "detached HEAD"
        )
        || branch.starts_with("(HEAD detached ")
        || branch.starts_with("HEAD detached ")
        || (matches!(branch.len(), 40 | 64) && branch.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return None;
    }
    Some(branch)
}

fn stem(name: &str) -> Option<&str> {
    let token = name.split(is_separator).next()?;
    (distinctive(token) && !stamped_name(name)).then_some(token)
}

fn stamped_name(name: &str) -> bool {
    let tokens = name.split(is_separator);
    tokens.clone().any(|token| {
        token.len() >= 6
            && token.bytes().all(|byte| byte.is_ascii_hexdigit())
            && (token.len() >= 7
                || (token.bytes().any(|byte| byte.is_ascii_digit())
                    && token.bytes().any(|byte| byte.is_ascii_alphabetic())))
    }) || tokens
        .clone()
        .zip(tokens.clone().skip(1))
        .zip(tokens.skip(2))
        .any(|((year, month), day)| {
            year.len() == 4
                && month.len() == 2
                && day.len() == 2
                && year
                    .bytes()
                    .chain(month.bytes())
                    .chain(day.bytes())
                    .all(|byte| byte.is_ascii_digit())
        })
}

fn is_separator(c: char) -> bool {
    !c.is_alphanumeric()
}

fn distinctive(name: &str) -> bool {
    let generic = [
        "app",
        "web",
        "test",
        "tests",
        "demo",
        "src",
        "project",
        "projects",
        "new",
        "issue",
        "work",
        "workspace",
        "code",
        "temp",
        "copy",
        "main",
    ];
    name.chars().count() >= 4 && !generic.contains(&name)
}

fn container_stems(path: &str) -> impl Iterator<Item = String> + '_ {
    path.rsplit_once('/')
        .into_iter()
        .flat_map(|(parent, _)| parent.split('/'))
        .filter_map(|folder| {
            let folder = folder.to_lowercase();
            let prefix = ["-worktrees", "-worktree", ".worktrees", "-wt"]
                .iter()
                .find_map(|suffix| folder.strip_suffix(suffix))?;
            distinctive(prefix).then(|| prefix.to_owned())
        })
}

struct ContainerRoots {
    home: Option<String>,
    temp: Option<String>,
}

impl ContainerRoots {
    fn new(home: Option<&Path>, temp: &Path) -> Self {
        let key = |path: &Path| normalize_cwd(&path.to_string_lossy()).map(|path| path_key(&path));
        Self {
            home: home.and_then(key),
            temp: key(temp),
        }
    }

    fn is_container(&self, root: &str) -> bool {
        const DIRECTORIES: &[&str] = &["AppData", "Desktop", "Documents", "Downloads"];
        self.home.as_deref() == Some(root)
            || self.temp.as_deref() == Some(root)
            || root == "/"
            || matches!(root.as_bytes(), [drive, b':', b'/'] if drive.is_ascii_alphabetic())
            || DIRECTORIES
                .iter()
                .any(|dir| file_name(root).eq_ignore_ascii_case(dir))
    }

    fn is_ephemeral(&self, root: &str) -> bool {
        if self
            .temp
            .as_deref()
            .is_some_and(|temp| is_path_prefix(temp, root))
        {
            return true;
        }
        let components = root.split('/');
        components
            .clone()
            .any(|part| part.eq_ignore_ascii_case("side-session-notes"))
            || components
                .clone()
                .zip(components.clone().skip(1))
                .any(|(app, dir)| {
                    app.eq_ignore_ascii_case("claude")
                        && dir.eq_ignore_ascii_case("scratch-workspaces")
                })
            || components
                .clone()
                .zip(components.clone().skip(1))
                .zip(components.skip(2))
                .any(|((ancestor, parent), folder)| {
                    (ancestor.eq_ignore_ascii_case("appdata")
                        && parent.eq_ignore_ascii_case("local")
                        && folder.eq_ignore_ascii_case("temp"))
                        || (ancestor.eq_ignore_ascii_case("claude")
                            && folder.eq_ignore_ascii_case("scratchpad"))
                })
    }
}

#[derive(Clone, Copy)]
struct Pair {
    source: usize,
    target: usize,
    nested: bool,
}

impl Pair {
    fn new(projects: &[Project], a: usize, b: usize) -> Option<Self> {
        if a == b || projects[a].hidden || projects[b].hidden {
            return None;
        }
        // The project list is ordered by cost and the tie-breakers.
        let (mut source, mut target) = (a.max(b), a.min(b));
        let (source_root, target_root) = (&projects[source].root, &projects[target].root);
        let nested = if source_root.len() > target_root.len() {
            is_path_prefix(target_root, source_root)
        } else if target_root.len() > source_root.len() && is_path_prefix(source_root, target_root)
        {
            std::mem::swap(&mut source, &mut target);
            true
        } else {
            false
        };
        if projects[target].ephemeral || (nested && projects[target].container) {
            return None;
        }
        Some(Self {
            source,
            target,
            nested,
        })
    }
}

fn legacy_kind(first: &Project, second: &Project, nested: bool) -> Option<ProjectSuggestionKind> {
    if nested {
        Some(ProjectSuggestionKind::Nested)
    } else if first
        .remote
        .as_deref()
        .and_then(remote_owner)
        .zip(second.remote.as_deref().and_then(remote_owner))
        .is_some_and(|(a, b)| a == b)
        && file_name(&first.root).eq_ignore_ascii_case(file_name(&second.root))
    {
        Some(ProjectSuggestionKind::RelatedRemote)
    } else if first.name == second.name && first.root != second.root && distinctive(&first.name) {
        Some(ProjectSuggestionKind::SameName)
    } else {
        None
    }
}

fn legacy_suggestion(
    first: &Project,
    second: &Project,
    kind: ProjectSuggestionKind,
) -> ProjectSuggestion {
    let reason = match kind {
        ProjectSuggestionKind::Nested => "One project root is inside the other",
        ProjectSuggestionKind::RelatedRemote => {
            "The remotes share an owner and the root folders have the same name"
        }
        ProjectSuggestionKind::SameName => "The projects have the same name",
        ProjectSuggestionKind::LikelyPart => unreachable!("likely parts are built as groups"),
    };
    let nested = kind == ProjectSuggestionKind::Nested;
    let (first, second) = if nested || first.seq < second.seq {
        (first, second)
    } else {
        (second, first)
    };
    ProjectSuggestion {
        project_ids: vec![first.id.clone(), second.id.clone()],
        reason: reason.to_owned(),
        kind,
        target_id: nested.then(|| first.id.clone()),
        score: None,
        signals: None,
    }
}

fn remote_owner(remote: &str) -> Option<&str> {
    remote.rsplit_once('/').map(|(owner, _)| owner)
}
