//! Read-only discovery of project identity facts from working directories.

use std::path::{Path, PathBuf};
use std::{fs, io};

use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::common::{dir_from_env_or_home, home_dir, normalize_project_path};

const MAX_GIT_ANCESTORS: usize = 12;
const MARKER_FILES: &[&str] = &["CLAUDE.md", "AGENTS.md", "GEMINI.md"];
const MARKER_DIRS: &[&str] = &[".claude", ".codex", ".cursor"];
const MANIFESTS: &[&str] = &[
    "package.json",
    "Cargo.toml",
    "pyproject.toml",
    "go.mod",
    "pom.xml",
    "deno.json",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectMethod {
    Git,
    AgentMarker,
    Manifest,
    Cwd,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFacts {
    pub root: String,
    pub keys: Vec<String>,
    pub remote: Option<String>,
    pub name_hint: String,
    pub method: ProjectMethod,
    /// Directory containing the linked worktree's .git pointer, if distinct
    /// from the main checkout. Used as a prefix for missing descendants.
    #[serde(default)]
    pub linked_worktree: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedCwd {
    /// Comparison spelling, including resolved symlinks and junctions.
    pub canonical: String,
    pub facts: Option<ProjectFacts>,
}

/// Filesystem discovery. The caller owns the durable cwd cache and supplies
/// known project roots for directories that no longer exist.
pub struct ProjectResolver {
    home: Vec<String>,
    excluded: Vec<String>,
    containers: Vec<String>,
    workspace_roots: Vec<String>,
}

impl ProjectResolver {
    pub fn new(workspace_roots: &[String]) -> Self {
        let home = home_dir();
        let temp = std::env::temp_dir();
        let mut resolver = Self::with_dirs(
            home.as_deref().and_then(Path::to_str),
            temp.to_str(),
            workspace_roots,
        );
        for (env, relative) in [
            ("CLAUDE_CONFIG_DIR", ".claude"),
            ("CODEX_HOME", ".codex"),
            ("KIMI_CODE_HOME", ".kimi-code"),
            ("TOKENCUP_AGY_HOME", ".gemini/antigravity"),
        ] {
            if let Some(path) =
                dir_from_env_or_home(env, relative).and_then(|p| p.to_str().map(str::to_owned))
            {
                resolver.excluded.extend(path_spellings(&path));
            }
        }
        resolver
    }

    pub fn with_dirs(home: Option<&str>, temp: Option<&str>, workspace_roots: &[String]) -> Self {
        let mut excluded: Vec<_> = temp.into_iter().flat_map(path_spellings).collect();
        if let Some(home) = home {
            for dir in [
                ".claude",
                ".codex",
                ".kimi-code",
                ".gemini/antigravity",
                ".gemini/antigravity-cli",
                ".gemini/antigravity-ide",
                ".gemini/antigravity-acp",
            ] {
                excluded.extend(path_spellings(&format!(
                    "{}/{dir}",
                    home.trim_end_matches(['/', '\\'])
                )));
            }
        }
        Self {
            home: home.into_iter().flat_map(path_spellings).collect(),
            excluded,
            containers: workspace_roots
                .iter()
                .flat_map(|path| path_spellings(path))
                .collect(),
            workspace_roots: workspace_roots.to_vec(),
        }
    }

    pub fn workspace_roots(&self) -> &[String] {
        &self.workspace_roots
    }

    pub fn resolve(&self, cwd: &str, known_roots: &[String]) -> Option<ProjectFacts> {
        self.resolve_cwd(cwd, known_roots)?.facts
    }

    pub fn resolve_cwd(&self, cwd: &str, known_roots: &[String]) -> Option<ResolvedCwd> {
        let spelling = normalize_cwd(cwd)?;
        let native = native_path(&spelling);
        let live = native
            .as_ref()
            .and_then(|path| fs::canonicalize(path).ok())
            .filter(|path| path.is_dir());
        let display = match live.as_deref() {
            Some(path) => display_path(path),
            None => native.as_deref().and_then(missing_spelling),
        }
        .unwrap_or(spelling);
        let canonical = path_key(&display);
        if self.is_excluded(&canonical) {
            return Some(ResolvedCwd {
                canonical,
                facts: None,
            });
        }

        let facts = match live.as_deref() {
            Some(path) => self
                .git_project(path)
                .unwrap_or_else(|| self.non_git_project(path, &display)),
            None => {
                let root = known_roots
                    .iter()
                    .filter(|root| is_path_prefix(&path_key(root), &canonical))
                    .max_by_key(|root| root.len())
                    .cloned()
                    .unwrap_or(display);
                ProjectFacts::new(root, None, None, ProjectMethod::Missing)
            }
        };
        Some(ResolvedCwd {
            canonical,
            facts: Some(facts),
        })
    }

    fn git_project(&self, path: &Path) -> Option<ProjectFacts> {
        for dir in path.ancestors().take(MAX_GIT_ANCESTORS + 1) {
            let root = display_path(dir)?;
            if self.is_broad(&path_key(&root)) {
                break;
            }
            let dot_git = dir.join(".git");
            let Some(git_dir) = git_dir(&dot_git) else {
                continue;
            };
            let common_dir =
                read_git_file(&git_dir.join("commondir")).filter(|value| !value.trim().is_empty());
            let common = common_dir
                .as_deref()
                .map(|value| git_path(&git_dir, value.trim()))
                .unwrap_or(git_dir);
            let common = fs::canonicalize(&common).unwrap_or(common);
            // A linked worktree's main checkout is the parent of its common
            // .git directory. Submodules and separate git dirs use their cwd root.
            let main = common_dir
                .filter(|_| common.file_name().is_some_and(|name| name == ".git"))
                .and_then(|_| common.parent())
                .and_then(display_path)
                .unwrap_or_else(|| root.clone());
            if self.is_broad(&path_key(&main)) {
                return None;
            }
            let git_key = common
                .is_dir()
                .then(|| display_path(&common))
                .flatten()
                .map(|path| path_key(&path));
            let remote = read_git_file(&common.join("config"))
                .as_deref()
                .and_then(origin);
            let linked = path_key(&main) != path_key(&root);
            let mut facts = ProjectFacts::new(main, git_key, remote, ProjectMethod::Git);
            facts.linked_worktree = linked.then_some(root);
            return Some(facts);
        }
        None
    }

    fn non_git_project(&self, path: &Path, cwd: &str) -> ProjectFacts {
        let mut marker = None;
        let mut manifest = None;
        for dir in path.ancestors() {
            let Some(root) = display_path(dir) else { break };
            let key = path_key(&root);
            if self.is_broad(&key) || self.containers.contains(&key) {
                break;
            }
            if MARKER_FILES.iter().any(|file| dir.join(file).is_file())
                || MARKER_DIRS.iter().any(|name| dir.join(name).is_dir())
            {
                marker = Some(root.clone());
            }
            if manifest.is_none() && marker.is_none() && has_manifest(dir) {
                manifest = Some(root);
            }
        }
        let (root, method) = if let Some(root) = marker {
            (root, ProjectMethod::AgentMarker)
        } else if let Some(root) = manifest {
            (root, ProjectMethod::Manifest)
        } else {
            (cwd.to_owned(), ProjectMethod::Cwd)
        };
        ProjectFacts::new(root, None, None, method)
    }

    fn is_broad(&self, path: &str) -> bool {
        self.home.iter().any(|home| home == path)
            || path == "/"
            || is_drive_root(path)
            || path
                .strip_prefix("//")
                .is_some_and(|rest| rest.split('/').count() <= 2)
    }

    fn is_excluded(&self, path: &str) -> bool {
        self.excluded.iter().any(|root| is_path_prefix(root, path))
    }
}

impl ProjectFacts {
    fn new(
        root: String,
        git: Option<String>,
        remote: Option<String>,
        method: ProjectMethod,
    ) -> Self {
        let mut keys = Vec::with_capacity(3);
        if let Some(git) = git {
            keys.push(format!("git:{git}"));
        }
        if let Some(remote) = &remote {
            keys.push(format!("remote:{remote}"));
        }
        keys.push(format!("path:{}", path_key(&root)));
        let name_hint = file_name(remote.as_deref().unwrap_or(&root)).to_owned();
        Self {
            root,
            keys,
            remote,
            name_hint,
            method,
            linked_worktree: None,
        }
    }
}

pub fn file_name(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}

/// Normalize input syntax without walking the filesystem or changing display case.
pub fn normalize_cwd(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
    {
        let url = Url::parse(raw).ok()?;
        let path = percent_decode_str(url.path()).decode_utf8().ok()?;
        if let Some(host) = url.host_str() {
            return normalize_project_path(&format!("//{host}{path}"));
        }
        let drive_path = path.strip_prefix('/').filter(|path| is_drive_path(path));
        return normalize_project_path(drive_path.unwrap_or(&path));
    }
    let path = raw.replace('\\', "/");
    let path = if let Some(unc) = path
        .strip_prefix("//?/UNC/")
        .or_else(|| path.strip_prefix("//?/unc/"))
    {
        format!("//{unc}")
    } else {
        path.strip_prefix("//?/").unwrap_or(&path).to_owned()
    };
    if let Some(wsl) = path.strip_prefix("/mnt/") {
        let (drive, rest) = wsl.split_once('/').unwrap_or((wsl, ""));
        if drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic() {
            return normalize_project_path(&format!("{drive}:/{rest}"));
        }
    }
    normalize_project_path(&path)
}

pub fn path_key(path: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) || is_drive_path(path) || path.starts_with("//") {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

pub fn canonicalize_existing_cwd(path: &str) -> Option<String> {
    let native = native_path(path)?;
    let canonical = fs::canonicalize(native).ok()?;
    canonical
        .is_dir()
        .then(|| display_path(&canonical))
        .flatten()
}

pub fn is_path_prefix(root: &str, path: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|tail| root.ends_with('/') || tail.starts_with('/'))
}

fn path_spellings(raw: &str) -> Vec<String> {
    let Some(path) = normalize_cwd(raw) else {
        return Vec::new();
    };
    let mut spellings = vec![path_key(&path)];
    if let Some(real) = native_path(&path).and_then(|path| match fs::canonicalize(&path) {
        Ok(real) => display_path(&real),
        Err(_) => missing_spelling(&path),
    }) {
        let real = path_key(&real);
        if real != spellings[0] {
            spellings.push(real);
        }
    }
    spellings
}

/// The real spelling of a path that does not exist: its nearest existing folder is resolved,
/// so links and Windows short names (`RUNNER~1`) match the spelling used while it existed.
/// Network shares are left alone, because each lookup on an unreachable one can take seconds.
fn missing_spelling(path: &Path) -> Option<String> {
    if path.to_str()?.replace('\\', "/").starts_with("//") {
        return None;
    }
    for dir in path.ancestors().skip(1) {
        match fs::canonicalize(dir) {
            Ok(real) => return display_path(&real.join(path.strip_prefix(dir).ok()?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    None
}

fn display_path(path: &Path) -> Option<String> {
    normalize_cwd(path.to_str()?)
}

fn is_drive_path(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', b'/', ..] if drive.is_ascii_alphabetic())
}

fn is_drive_root(path: &str) -> bool {
    path.len() == 3 && is_drive_path(path)
}

fn native_path(path: &str) -> Option<PathBuf> {
    if !cfg!(windows) && is_drive_path(path) {
        return Some(PathBuf::from(format!("/mnt/{}{}", &path[..1], &path[2..])));
    }
    let path = PathBuf::from(path);
    path.is_absolute().then_some(path)
}

fn git_dir(path: &Path) -> Option<PathBuf> {
    if path.is_dir() {
        return Some(path.to_path_buf());
    }
    let contents = read_git_file(path)?;
    let target = contents.trim().strip_prefix("gitdir:")?.trim();
    (!target.is_empty()).then(|| git_path(path.parent().unwrap_or(path), target))
}

fn git_path(base: &Path, target: &str) -> PathBuf {
    normalize_cwd(target)
        .as_deref()
        .and_then(native_path)
        .unwrap_or_else(|| base.join(target))
}

fn read_git_file(path: &Path) -> Option<String> {
    path.is_file()
        .then(|| crate::common::read_small_text(path).ok())
        .flatten()
}

fn has_manifest(dir: &Path) -> bool {
    MANIFESTS.iter().any(|file| dir.join(file).is_file())
        || fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .any(|item| {
                let name = item.file_name();
                let name = name.to_string_lossy();
                (name.ends_with(".sln") || name.starts_with("build.gradle"))
                    && item.file_type().is_ok_and(|kind| kind.is_file())
            })
}

fn origin(config: &str) -> Option<String> {
    let mut in_origin = false;
    let mut remote = None;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            let section = line.split_once(']').map_or(line, |(section, _)| section);
            in_origin = section
                .get(1..)
                .and_then(|section| section.split_once(char::is_whitespace))
                .is_some_and(|(section, name)| {
                    section.eq_ignore_ascii_case("remote") && name.trim() == "\"origin\""
                });
        } else if in_origin {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim().eq_ignore_ascii_case("url") {
                    let value = value.trim();
                    let value = if let Some(quoted) = value.strip_prefix('"') {
                        quoted.split_once('"').map_or(quoted, |(url, _)| url)
                    } else {
                        value.split(['#', ';']).next().unwrap_or_default().trim()
                    };
                    remote = remote.or_else(|| normalize_remote(value));
                }
            }
        }
    }
    remote
}

/// Sanitize a forge remote into host and repository path. Userinfo, query,
/// and fragment are discarded before the remote can reach storage.
pub fn normalize_remote(raw: &str) -> Option<String> {
    let (host, path) = if raw.contains("://") {
        let url = Url::parse(raw).ok()?;
        if !matches!(url.scheme(), "http" | "https" | "ssh" | "git") {
            return None;
        }
        (url.host_str()?.to_lowercase(), url.path().to_owned())
    } else {
        let (authority, path) = raw.split_once(':')?;
        let host = authority.rsplit('@').next()?;
        if host.len() <= 1 || host.contains(['/', '\\', ' ', '?', '#']) {
            return None;
        }
        (
            host.to_lowercase(),
            path.split(['?', '#']).next()?.to_owned(),
        )
    };
    let path = path.trim_matches('/');
    let path = if host == "github.com" {
        path.to_lowercase()
    } else {
        path.to_owned()
    };
    let repo = path.strip_suffix(".git").unwrap_or(&path);
    let (owner, name) = repo.rsplit_once('/')?;
    if owner.is_empty()
        || name.is_empty()
        || repo
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || repo.contains(['@', '\\', ' ', ':'])
    {
        return None;
    }
    Some(format!("{host}/{repo}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The temp folder itself can be a link or a Windows short name.
    fn path(path: &Path) -> String {
        match fs::canonicalize(path) {
            Ok(real) => display_path(&real).unwrap(),
            Err(_) => missing_spelling(path).unwrap(),
        }
    }

    fn create(path: &Path) {
        fs::create_dir_all(path).unwrap();
    }

    #[test]
    fn linked_worktree_and_clone_share_keys_with_main_checkout() {
        let tree = tempfile::tempdir().unwrap();
        let main = tree.path().join("Main");
        let git = main.join(".git");
        let linked_dir = git.join("worktrees/linked");
        let linked = tree.path().join("linked Working Copy");
        let clone = tree.path().join("clone");
        create(&linked_dir);
        create(&main.join("src"));
        create(&linked.join("src"));
        create(&clone.join(".git"));
        fs::write(
            git.join("config"),
            "[remote \"origin\"]\n url = git@github.com:o/r.git\n",
        )
        .unwrap();
        fs::write(linked_dir.join("commondir"), "../..\n").unwrap();
        fs::write(
            linked.join(".git"),
            format!("gitdir: {}\n", linked_dir.display()),
        )
        .unwrap();
        fs::write(
            clone.join(".git/config"),
            "[REMOTE  \"origin\"]\n URL = \"https://user:secret@GitHub.COM/O/r?private=x\" # foo\n",
        )
        .unwrap();
        let resolver = ProjectResolver::with_dirs(None, None, &[]);
        let facts = resolver.resolve(&path(&main.join("src")), &[]).unwrap();
        assert_eq!(facts.method, ProjectMethod::Git);
        assert_eq!(facts.root, path(&main));
        let linked_facts = resolver.resolve(&path(&linked.join("src")), &[]).unwrap();
        assert_eq!(linked_facts.keys, facts.keys);
        assert_eq!(linked_facts.root, facts.root);
        assert_eq!(
            linked_facts.linked_worktree.as_deref(),
            Some(path(&linked).as_str())
        );
        let clone = resolver.resolve(&path(&clone), &[]).unwrap();
        assert_eq!(facts.remote.as_deref(), Some("github.com/o/r"));
        assert_eq!(clone.remote, facts.remote);
        assert_eq!(clone.keys[1], facts.keys[1]);
        assert_ne!(clone.keys[0], facts.keys[0]);
        assert_eq!(clone.name_hint, "r");
    }

    #[test]
    fn chooses_git_then_outer_marker_then_nearest_manifest_and_stops_at_containers() {
        let tree = tempfile::tempdir().unwrap();
        let home = tree.path();
        let container = home.join("workspace");
        let outer = container.join("outer");
        let inner = outer.join("inner");
        let leaf = inner.join("deep");
        let nested = leaf.join("nested");
        create(&home.join(".git"));
        create(&nested.join(".git"));
        create(&outer.join(".cursor"));
        fs::write(container.join("AGENTS.md"), "").unwrap();
        fs::write(inner.join("CLAUDE.md"), "").unwrap();
        fs::write(outer.join("build.gradle.kts"), "").unwrap();
        fs::write(inner.join("demo.sln"), "").unwrap();
        let resolver = ProjectResolver::with_dirs(Some(&path(home)), None, &[path(&container)]);

        let facts = resolver.resolve(&path(&nested), &[]).unwrap();
        assert_eq!(facts.method, ProjectMethod::Git);
        assert_eq!(facts.root, path(&nested));
        let facts = resolver.resolve(&path(&leaf), &[]).unwrap();
        assert_eq!(facts.method, ProjectMethod::AgentMarker);
        assert_eq!(facts.root, path(&outer));

        fs::remove_dir(outer.join(".cursor")).unwrap();
        let facts = resolver.resolve(&path(&leaf), &[]).unwrap();
        assert_eq!(facts.root, path(&inner));
        fs::remove_file(inner.join("CLAUDE.md")).unwrap();
        let facts = resolver.resolve(&path(&leaf), &[]).unwrap();
        assert_eq!(facts.method, ProjectMethod::Manifest);
        assert_eq!(facts.root, path(&inner));
        fs::remove_file(inner.join("demo.sln")).unwrap();
        let facts = resolver.resolve(&path(&leaf), &[]).unwrap();
        assert_eq!(facts.root, path(&outer));
        fs::remove_file(outer.join("build.gradle.kts")).unwrap();
        let facts = resolver.resolve(&path(&leaf), &[]).unwrap();
        assert_eq!(facts.method, ProjectMethod::Cwd);
        assert_eq!(facts.root, path(&leaf));
    }

    #[test]
    fn a_folder_keeps_one_spelling_behind_a_link() {
        let tree = tempfile::tempdir().unwrap();
        let real = tree.path().join("real");
        let link = tree.path().join("link");
        create(&real.join("app"));
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .args([&link, &real])
            .output()
            .unwrap()
            .status
            .success());
        // As home, the test folder stops the search for a checkout around it.
        let home = path(tree.path());
        let resolver = ProjectResolver::with_dirs(Some(&home), None, &[]);
        let linked = display_path(&link.join("app/src")).unwrap();
        let missing = resolver.resolve_cwd(&linked, &[]).unwrap();
        assert_eq!(missing.facts.unwrap().method, ProjectMethod::Missing);
        create(&real.join("app/src"));
        let live = resolver.resolve_cwd(&linked, &[]).unwrap();
        assert_eq!(live.facts.unwrap().method, ProjectMethod::Cwd);
        assert_eq!(missing.canonical, live.canonical);

        // Also when the excluded folder appears only after startup.
        let cache = display_path(&link.join("cache")).unwrap();
        let resolver = ProjectResolver::with_dirs(None, Some(&cache), &[]);
        create(&real.join("cache/notes"));
        assert!(resolver
            .resolve(&path(&real.join("cache/notes")), &[])
            .is_none());
    }

    #[test]
    fn excludes_temp_and_harness_data_and_matches_longest_missing_root() {
        let tree = tempfile::tempdir().unwrap();
        let home = tree.path().join("home");
        let temporary = tree.path().join("scratch");
        let resolver = ProjectResolver::with_dirs(Some(&path(&home)), Some(&path(&temporary)), &[]);
        for dir in [
            temporary.join("notes"),
            home.join(".claude/worktrees/x"),
            home.join(".codex/sessions"),
            home.join(".gemini/antigravity-cli/brain"),
        ] {
            create(&dir);
            assert!(resolver.resolve(&path(&dir), &[]).is_none());
        }
        let root = home.join("Project");
        let deeper = root.join("nested");
        let peer = home.join("Project-sibling");
        let roots = [path(&root), path(&deeper), path(&peer)];
        let facts = resolver
            .resolve(&path(&deeper.join("missing")), &roots)
            .unwrap();
        assert_eq!(facts.method, ProjectMethod::Missing);
        assert_eq!(facts.root, path(&deeper));
        let facts = resolver
            .resolve(&path(&root.with_file_name("Project-sibling-two")), &roots)
            .unwrap();
        assert_eq!(
            facts.root,
            path(&root.with_file_name("Project-sibling-two"))
        );
    }

    #[test]
    fn normalizes_portable_cwd_and_remote_spellings() {
        for input in [
            r"\\?\G:\Work Folder\",
            "/mnt/g/Work Folder",
            "file:///G:/Work%20Folder/",
        ] {
            assert_eq!(normalize_cwd(input).as_deref(), Some("g:/Work Folder"));
        }
        assert_eq!(
            normalize_cwd("file://example.org/Share/Notes%20A").as_deref(),
            Some("//example.org/Share/Notes A")
        );
        assert_eq!(
            normalize_cwd(r"\\?\UNC\example.org\Share\").as_deref(),
            Some("//example.org/Share")
        );
        for remote in [
            "git@github.com:o/r.git",
            "https://github.com/O/r",
            "ssh://git@github.com/o/r",
        ] {
            assert_eq!(normalize_remote(remote).as_deref(), Some("github.com/o/r"));
        }
        assert_eq!(
            normalize_remote("https://alice:secret@example.com/Org/R.git?token=xyz").as_deref(),
            Some("example.com/Org/R")
        );
        assert_eq!(normalize_remote("/local/git/repo"), None);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_resolves_before_exclusions_and_keying() {
        let tree = tempfile::tempdir().unwrap();
        let repo = tree.path().join("repo");
        let alias = tree.path().join("alias");
        create(&repo.join(".git"));
        std::os::unix::fs::symlink(&repo, &alias).unwrap();
        let resolver = ProjectResolver::with_dirs(None, None, &[]);
        assert_eq!(
            resolver.resolve(&path(&alias), &[]),
            resolver.resolve(&path(&repo), &[])
        );
        let resolver = ProjectResolver::with_dirs(None, Some(&path(&repo)), &[]);
        assert!(resolver.resolve(&path(&alias), &[]).is_none());
    }
}
