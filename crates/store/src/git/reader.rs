use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokencup_model::{GitRepoStatus, LanguageLines};

use super::{Commit, Refresh};
use crate::StoreResult;

const TIMEOUT: Duration = Duration::from_secs(10);
const DAY_MS: i64 = 86_400_000;
const HEADER: &[u8] = b"tokencup-commit";
type Gate<'a> = dyn Fn(&mut dyn FnMut()) -> bool + 'a;

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("Git was not found")]
    NoGit,
    #[error("The project is not a Git work tree")]
    NotARepo,
    #[error("Git read timed out")]
    Timeout,
    #[error("Git history could not be read")]
    Failed,
    #[error("Git returned invalid history data")]
    Invalid,
    #[error("Git reading paused")]
    Paused,
}

impl ReadError {
    pub fn status(&self) -> GitRepoStatus {
        match self {
            Self::NoGit => GitRepoStatus::NoGit,
            Self::NotARepo => GitRepoStatus::NotARepo,
            _ => GitRepoStatus::Error,
        }
    }
}

pub struct Reader<'a> {
    root: &'a Path,
    gate: &'a Gate<'a>,
    #[cfg(test)]
    calls: std::cell::RefCell<Vec<String>>,
}

impl<'a> Reader<'a> {
    pub fn for_project(
        root: &'a Path,
        id: &str,
        enabled: &[String],
        gate: &'a Gate<'a>,
    ) -> Option<Self> {
        enabled.iter().any(|value| value == id).then_some(Self {
            root,
            gate,
            #[cfg(test)]
            calls: Default::default(),
        })
    }

    #[cfg(test)]
    pub(super) fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }

    /// Worktrees sharing a common Git directory share a cursor and rate limit.
    pub fn probe(&self) -> Result<String, ReadError> {
        let output = self.run(
            &[
                "rev-parse",
                "--path-format=absolute",
                "--is-inside-work-tree",
                "--git-common-dir",
            ],
            None,
        )?;
        Self::parse_repo(&output)
    }

    fn parse_repo(output: &[u8]) -> Result<String, ReadError> {
        let raw = std::str::from_utf8(output).map_err(|_| ReadError::Invalid)?;
        let mut lines = raw.lines();
        if lines.next() != Some("true") {
            return Err(ReadError::NotARepo);
        }
        let dir = lines.next().ok_or(ReadError::Invalid)?;
        #[cfg(windows)]
        let dir = dir.to_lowercase();
        use std::fmt::Write as _;
        let mut id = String::with_capacity(64);
        for byte in Sha256::digest(dir.as_bytes()) {
            let _ = write!(id, "{byte:02x}");
        }
        Ok(id)
    }

    pub fn refresh(
        &self,
        previous: &BTreeMap<String, String>,
        known_hashes: impl FnOnce() -> StoreResult<BTreeSet<String>>,
        now_ms: i64,
    ) -> Result<Refresh, ReadError> {
        let raw = self.run(
            &[
                "for-each-ref",
                "--format=%(objectname)%09%(refname:lstrip=2)",
                "refs/heads/",
            ],
            None,
        )?;
        let tips = parse_tips(&raw)?;
        let mut result = Refresh {
            tips,
            commits: Vec::new(),
            pr_members: BTreeMap::new(),
        };
        let changed: BTreeSet<_> = result
            .tips
            .values()
            .filter(|tip| !previous.values().any(|old| old == *tip))
            .collect();
        if changed.is_empty() {
            return Ok(result);
        }

        let cutoff = now_ms.saturating_sub(400 * DAY_MS);
        let since = format!("--since-as-filter=@{}", cutoff.div_euclid(1000));
        let revisions = |exclude_old| {
            let mut input = String::new();
            for tip in &changed {
                input.push_str(tip);
                input.push('\n');
            }
            if exclude_old {
                for tip in previous.values().collect::<BTreeSet<_>>() {
                    input.push('^');
                    input.push_str(tip);
                    input.push('\n');
                }
            }
            self.run(&["rev-list", &since, "--stdin"], Some(input))
        };
        let hashes = match revisions(!previous.is_empty()) {
            // A reflog expiry or force-push followed by GC can remove an old tip.
            Err(ReadError::Failed) if !previous.is_empty() => revisions(false)?,
            result => result?,
        };
        let known = known_hashes().map_err(|_| ReadError::Failed)?;
        let mut input = String::new();
        for hash in parse_hashes(&hashes)? {
            if !known.contains(hash) {
                input.push_str(hash);
                input.push('\n');
            }
        }
        if input.is_empty() {
            return Ok(result);
        }
        let email = String::from_utf8(self.run(&["config", "--get", "user.email"], None)?)
            .map_err(|_| ReadError::Invalid)?;
        let output = self.run(
            &[
                "log",
                "--no-walk=unsorted",
                "--encoding=UTF-8",
                "--no-color",
                "--no-show-signature",
                "--no-notes",
                "--no-ext-diff",
                "--no-textconv",
                "--diff-merges=first-parent",
                "--find-renames",
                "--numstat",
                "-z",
                "--format=%x00tokencup-commit%x00%H%x00%P%x00%at%x00%ae%x00%s%x00",
                "--stdin",
            ],
            Some(input),
        )?;
        result.commits = parse_log(&output, email.trim(), cutoff)?;
        for commit in &result.commits {
            if let (Some(_), Some(first), Some(second)) = (
                merge_pr(&commit.subject),
                &commit.first_parent,
                &commit.second_parent,
            ) {
                let exclude = format!("^{first}");
                let members = self.run(&["rev-list", &since, second, &exclude, "--"], None)?;
                result.pr_members.insert(
                    commit.hash.clone(),
                    parse_hashes(&members)?
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                );
            }
        }
        Ok(result)
    }

    fn run(&self, args: &[&str], input: Option<String>) -> Result<Vec<u8>, ReadError> {
        let mut command = Command::new("git");
        let probe = args[0] == "rev-parse";
        command
            .current_dir(self.root)
            .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("LC_ALL", "C")
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(if probe { Stdio::piped() } else { Stdio::null() });
        set_priority(&mut command);
        let mut spawned = None;
        if !(self.gate)(&mut || spawned = Some(command.spawn())) {
            return Err(ReadError::Paused);
        }
        #[cfg(test)]
        self.calls.borrow_mut().push(args[0].to_owned());
        let mut child = spawned.ok_or(ReadError::Failed)?.map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound && self.root.is_dir() {
                ReadError::NoGit
            } else {
                ReadError::Failed
            }
        })?;
        let started = Instant::now();
        let stdout = child.stdout.take();
        let stdin = child.stdin.take();
        let stderr = child.stderr.take();
        thread::scope(|scope| {
            let drain = scope.spawn(move || {
                let mut bytes = Vec::new();
                stdout
                    .ok_or(ReadError::Failed)?
                    .read_to_end(&mut bytes)
                    .map_err(|_| ReadError::Failed)?;
                Ok(bytes)
            });
            let feed = stdin.zip(input).map(|(mut stdin, input)| {
                scope.spawn(move || {
                    let _ = stdin.write_all(input.as_bytes());
                })
            });
            let error_pipe = stderr.map(|mut stderr| {
                scope.spawn(move || {
                    let mut bytes = Vec::new();
                    let _ = stderr.read_to_end(&mut bytes);
                    bytes
                })
            });
            let outcome = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break Ok(status),
                    Ok(None) if started.elapsed() >= TIMEOUT => break Err(ReadError::Timeout),
                    Ok(None) if !(self.gate)(&mut || {}) => break Err(ReadError::Paused),
                    Ok(None) => thread::sleep(Duration::from_millis(5)),
                    Err(_) => break Err(ReadError::Failed),
                }
            };
            if outcome.is_err() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let status = outcome?;
            if !status.success() {
                if args[0] == "config" && status.code() == Some(1) {
                    // git config --get exits 1 when the key is absent.
                    return Ok(Vec::new());
                }
                if error_pipe.is_some_and(|pipe| {
                    pipe.join()
                        .is_ok_and(|message| message.starts_with(b"fatal: not a git repository"))
                }) {
                    return Err(ReadError::NotARepo);
                }
                return Err(ReadError::Failed);
            }
            if let Some(feed) = feed {
                feed.join().map_err(|_| ReadError::Failed)?;
            }
            drain.join().map_err(|_| ReadError::Failed)?
        })
    }
}

#[cfg(windows)]
fn set_priority(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
    command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
}

#[cfg(unix)]
fn set_priority(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // setpriority is async-signal-safe here and only touches the child.
    unsafe {
        command.pre_exec(|| {
            libc::setpriority(libc::PRIO_PROCESS, 0, 5);
            Ok(())
        });
    }
}

fn valid_hash(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn parse_hashes(raw: &[u8]) -> Result<Vec<&str>, ReadError> {
    std::str::from_utf8(raw)
        .map_err(|_| ReadError::Invalid)?
        .lines()
        .map(|hash| valid_hash(hash).then_some(hash).ok_or(ReadError::Invalid))
        .collect()
}

fn parse_tips(raw: &[u8]) -> Result<BTreeMap<String, String>, ReadError> {
    String::from_utf8_lossy(raw)
        .lines()
        .map(|line| {
            let (tip, branch) = line.split_once('\t').ok_or(ReadError::Invalid)?;
            if !valid_hash(tip) || branch.is_empty() {
                return Err(ReadError::Invalid);
            }
            Ok((branch.to_owned(), tip.to_owned()))
        })
        .collect()
}

fn parse_log(raw: &[u8], email: &str, cutoff: i64) -> Result<Vec<Commit>, ReadError> {
    let mut records = raw.split(|byte| *byte == 0);
    let mut commits = Vec::new();
    let mut current: Option<Commit> = None;
    while let Some(record) = records.next() {
        if record == HEADER {
            commits.extend(current.take().filter(|commit| commit.ts_ms >= cutoff));
            let mut field = || {
                records
                    .next()
                    .map(String::from_utf8_lossy)
                    .ok_or(ReadError::Invalid)
            };
            let hash = field()?.into_owned();
            let parents = field()?;
            let mut parents = parents.split_ascii_whitespace();
            let first_parent = parents.next().map(str::to_owned);
            let second_parent = parents.next().map(str::to_owned);
            if !valid_hash(&hash)
                || [&first_parent, &second_parent]
                    .into_iter()
                    .flatten()
                    .any(|parent| !valid_hash(parent))
            {
                return Err(ReadError::Invalid);
            }
            let ts_ms = field()?
                .parse::<i64>()
                .ok()
                .and_then(|seconds| seconds.checked_mul(1000))
                .ok_or(ReadError::Invalid)?;
            let author = field()?;
            let raw_subject = field()?;
            let subject = raw_subject.lines().next().unwrap_or_default();
            let pr_number = if second_parent.is_some() {
                merge_pr(subject)
            } else {
                squash_pr(subject)
            };
            current = Some(Commit {
                hash,
                first_parent,
                second_parent,
                ts_ms,
                subject: subject.chars().take(200).collect(),
                mine: !email.is_empty() && email.eq_ignore_ascii_case(&author),
                pr_number,
                ..Commit::default()
            });
        } else {
            let record = record.trim_ascii_start();
            if record.is_empty() {
                continue;
            }
            let commit = current.as_mut().ok_or(ReadError::Invalid)?;
            let mut columns = record.splitn(3, |byte| *byte == b'\t');
            let added = count(columns.next())?;
            let removed = count(columns.next())?;
            let mut path = columns.next().ok_or(ReadError::Invalid)?;
            if path.is_empty() {
                // -z writes renames as an empty path, old path, and new path.
                records.next().ok_or(ReadError::Invalid)?;
                path = records.next().ok_or(ReadError::Invalid)?;
            }
            commit.files = commit.files.saturating_add(1);
            commit.added = commit.added.saturating_add(added);
            commit.removed = commit.removed.saturating_add(removed);
            if added != 0 || removed != 0 {
                let name = language(path);
                let lines =
                    commit
                        .languages
                        .entry(name.to_owned())
                        .or_insert_with(|| LanguageLines {
                            language: name.to_owned(),
                            added: 0,
                            removed: 0,
                        });
                lines.added = lines.added.saturating_add(added);
                lines.removed = lines.removed.saturating_add(removed);
            }
        }
    }
    commits.extend(current.filter(|commit| commit.ts_ms >= cutoff));
    Ok(commits)
}

fn count(value: Option<&[u8]>) -> Result<u64, ReadError> {
    match value {
        Some(b"-") => Ok(0),
        Some(value) => std::str::from_utf8(value)
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or(ReadError::Invalid),
        None => Err(ReadError::Invalid),
    }
}

pub(super) fn merge_pr(subject: &str) -> Option<u32> {
    subject
        .strip_prefix("Merge pull request #")?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn squash_pr(subject: &str) -> Option<u32> {
    subject
        .trim_end()
        .strip_suffix(')')?
        .rsplit_once("(#")?
        .1
        .parse()
        .ok()
}

fn language(path: &[u8]) -> &'static str {
    let name = path.rsplit(|byte| *byte == b'/').next().unwrap_or_default();
    let extension = name
        .iter()
        .rposition(|byte| *byte == b'.')
        .map(|i| &name[i + 1..]);
    match extension.map(|ext| ext.to_ascii_lowercase()).as_deref() {
        Some(b"rs") => "Rust",
        Some(b"ts" | b"tsx" | b"mts" | b"cts") => "TypeScript",
        Some(b"js" | b"jsx" | b"mjs" | b"cjs") => "JavaScript",
        Some(b"py" | b"pyi") => "Python",
        Some(b"md" | b"mdx" | b"markdown") => "Markdown",
        Some(b"json" | b"jsonc") => "JSON",
        Some(b"yml" | b"yaml") => "YAML",
        Some(b"toml") => "TOML",
        Some(b"html" | b"htm") => "HTML",
        Some(b"css" | b"scss" | b"sass" | b"less") => "CSS",
        Some(b"sql") => "SQL",
        Some(b"go") => "Go",
        Some(b"java") => "Java",
        Some(b"kt" | b"kts") => "Kotlin",
        Some(b"swift") => "Swift",
        Some(b"c" | b"h") => "C",
        Some(b"cc" | b"cpp" | b"cxx" | b"hh" | b"hpp") => "C++",
        Some(b"cs") => "C#",
        Some(b"rb") => "Ruby",
        Some(b"php") => "PHP",
        Some(b"sh" | b"bash" | b"zsh") => "Shell",
        Some(b"ps1" | b"psm1") => "PowerShell",
        Some(b"lua") => "Lua",
        Some(b"vue") => "Vue",
        Some(b"svelte") => "Svelte",
        _ => "其他",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numstat_parses_crlf_binary_rename_and_unicode_without_persisting_paths() {
        let hash = "a".repeat(40);
        let first = "b".repeat(40);
        let second = "c".repeat(40);
        let raw = format!(
            "\0tokencup-commit\0{hash}\0{first} {second}\0{}\0agent@example.invalid\0Merge pull request #7 from eg/修复\r\n\0\r\n3\t2\t\0secret-old.js\0新.RS\0-\t-\tblob.bin\0",
            123,
        );
        let commits = parse_log(raw.as_bytes(), "AGENT@example.invalid", 123_000).unwrap();
        let commit = &commits[0];
        assert_eq!(commit.second_parent.as_deref(), Some(second.as_str()));
        assert_eq!(commit.subject, "Merge pull request #7 from eg/修复");
        assert_eq!(commit.pr_number, Some(7));
        assert!(commit.mine);
        assert_eq!((commit.files, commit.added, commit.removed), (2, 3, 2));
        assert_eq!(commit.languages.keys().collect::<Vec<_>>(), &["Rust"]);
        assert!(parse_log(raw.as_bytes(), "", 123_001).unwrap().is_empty());
    }

    #[test]
    fn language_and_pr_rules() {
        for (path, expected) in [
            ("web/a.TSX", "TypeScript"),
            ("doc/社区.md", "Markdown"),
            ("data", "其他"),
            ("staging.test/main", "其他"),
            ("script.PS1", "PowerShell"),
        ] {
            assert_eq!(language(path.as_bytes()), expected);
        }
        assert_eq!(squash_pr("修复 (#12)"), Some(12));
        assert_eq!(squash_pr("fix (#12) follow-up"), None);
        assert_eq!(merge_pr("Merge pull request #34 from user/task"), Some(34));
    }
}
