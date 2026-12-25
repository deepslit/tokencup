use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use notify::event::{AccessKind, AccessMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use notify_debouncer_full::file_id::{get_file_id, FileId};
use tokencup_collector::live::ClaudeSessionFile;
use tokencup_insights::live_sessions::{END_AFTER_IDLE_MS, IDLE_AFTER_MS, KEEP_ENDED_MS};
use tokencup_model::SessionActivity;

use super::process::{self, ProcessStatus};
use super::Request;

pub(super) struct DirectoryWatch {
    root: PathBuf,
    watcher: RecommendedWatcher,
    watched: BTreeMap<PathBuf, Option<FileId>>,
    aliases: Arc<Mutex<Aliases>>,
}

/// (real path, watched path) for watched folders behind a link. FSEvents on macOS reports
/// real paths, so a linked `~/.claude` or `/var` → `/private/var` never matched the root.
type Aliases = Vec<(PathBuf, PathBuf)>;

/// The path as seen through the watched folder it belongs to.
fn watched_path(aliases: &Aliases, path: &Path) -> PathBuf {
    aliases
        .iter()
        .find_map(|(real, watched)| Some(watched.join(path.strip_prefix(real).ok()?)))
        .unwrap_or_else(|| path.to_owned())
}

impl DirectoryWatch {
    pub(super) fn new(root: PathBuf, updates: Sender<Request>) -> Option<Self> {
        let directory = root.clone();
        let settings = directory.with_file_name("settings.json");
        let aliases = Arc::new(Mutex::new(Aliases::new()));
        let event_aliases = aliases.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let Ok(event) = event else {
                return;
            };
            if event.kind.is_access()
                && event.kind != EventKind::Access(AccessKind::Close(AccessMode::Write))
            {
                return;
            }
            let paths: Vec<_> = match event_aliases.lock() {
                Ok(aliases) if !aliases.is_empty() => event
                    .paths
                    .iter()
                    .map(|path| watched_path(&aliases, path))
                    .collect(),
                _ => event.paths.clone(),
            };
            // Windows also reports a directory last-write change to the parent
            // when a session file is created or removed. The child watch already
            // routes that file. Only structural changes need a fresh directory scan.
            let metadata_only =
                cfg!(windows) && event.kind == EventKind::Modify(notify::event::ModifyKind::Any);
            if event.need_rescan()
                || (!metadata_only && paths.iter().any(|path| directory.starts_with(path)))
            {
                let _ = updates.send(Request::ClaudeSeed);
            } else {
                if paths.contains(&settings) {
                    let _ = updates.send(Request::ClaudeSettingsChanged);
                }
                let paths: Vec<_> = paths
                    .into_iter()
                    .filter(|path| is_session_path(&directory, path))
                    .collect();
                if !paths.is_empty() {
                    let _ = updates.send(Request::ClaudeChanged(paths));
                }
            }
        })
        .ok()?;
        Some(Self {
            root,
            watcher,
            watched: BTreeMap::new(),
            aliases,
        })
    }

    pub(super) fn register(&mut self) {
        // The nearest existing parent detects creation and replacement of
        // the session directory. Neither registration walks a tree.
        let mut desired = BTreeMap::new();
        if let Some(parent) = self.root.ancestors().skip(1).find(|path| path.is_dir()) {
            desired.insert(parent.to_owned(), get_file_id(parent).ok());
        }
        if self.root.is_dir() {
            desired.insert(self.root.clone(), get_file_id(&self.root).ok());
        }
        // notify on Windows overwrites its bookkeeping on a second watch()
        // without cancelling the first read. Reuse a live watch only while the
        // directory is the same, even across a rename and recreate at one path.
        self.watched.retain(|path, id| {
            if id.is_some() && desired.get(path) == Some(id) {
                return true;
            }
            let _ = self.watcher.unwatch(path);
            false
        });
        // Before watching, so the first events already map back.
        let mut aliases: Aliases = desired
            .keys()
            .filter_map(|path| {
                let real = path.canonicalize().ok()?;
                (real != *path).then(|| (real, path.clone()))
            })
            .collect();
        // The deepest folder first: the root inside a linked parent maps to the root.
        aliases.sort_by_key(|(real, _)| std::cmp::Reverse(real.components().count()));
        if let Ok(mut current) = self.aliases.lock() {
            *current = aliases;
        }
        for (path, id) in desired {
            if let std::collections::btree_map::Entry::Vacant(entry) = self.watched.entry(path) {
                if self
                    .watcher
                    .watch(entry.key(), RecursiveMode::NonRecursive)
                    .is_ok()
                {
                    entry.insert(id);
                }
            }
        }
    }
}

fn is_session_path(root: &Path, path: &Path) -> bool {
    path.parent() == Some(root) && ClaudeSessionFile::pid_for_path(path).is_some()
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ClaudeState {
    pub(super) activity: Option<SessionActivity>,
    pub(super) exact: bool,
    pub(super) since_ms: i64,
    pub(super) updated_ms: i64,
    pub(super) name: Option<String>,
}

struct Entry {
    file: ClaudeSessionFile,
    process: ProcessStatus,
    state: ClaudeState,
}

#[derive(Default)]
pub(super) struct SessionFiles {
    files: BTreeMap<u32, Entry>,
    ended: BTreeMap<String, ClaudeState>,
}

impl SessionFiles {
    pub(super) fn seed(&self, root: &Path, paths: &mut BTreeSet<PathBuf>) {
        match std::fs::read_dir(root) {
            Ok(entries) => paths.extend(entries.flatten().filter_map(|entry| {
                let path = entry.path();
                is_session_path(root, &path).then_some(path)
            })),
            Err(error) if error.kind() != ErrorKind::NotFound => return,
            Err(_) => {}
        }
        // Also visit paths that may have been removed during watcher recovery.
        paths.extend(
            self.files
                .keys()
                .map(|pid| root.join(format!("{pid}.json"))),
        );
    }

    pub(super) fn read(&mut self, path: &Path, now: i64, updates: &Sender<Request>) -> bool {
        let Some(pid) = ClaudeSessionFile::pid_for_path(path) else {
            return false;
        };
        match ClaudeSessionFile::read(path) {
            Ok(Some(file)) => self.observe(file, now, |pid, start| {
                let start = start.to_owned();
                let updates = updates.clone();
                process::watch(pid, &start, {
                    let start = start.clone();
                    move || {
                        let _ = updates.send(Request::ClaudeExit(pid, start));
                    }
                })
            }),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if let Some(entry) = self.files.remove(&pid) {
                    self.end(entry.file.session_id, entry.state, now);
                    true
                } else {
                    false
                }
            }
            // A write notification can arrive while the JSON is incomplete.
            _ => false,
        }
    }

    fn observe(
        &mut self,
        file: ClaudeSessionFile,
        now: i64,
        watch: impl FnOnce(u32, &str) -> ProcessStatus,
    ) -> bool {
        let prior = self.files.remove(&file.pid);
        let same_process = prior
            .as_ref()
            .is_some_and(|entry| entry.file.proc_start == file.proc_start);
        let mut prior_state = None;
        let mut process = None;
        if let Some(prior) = prior {
            if same_process {
                process = Some(prior.process);
            }
            if prior.file.session_id == file.session_id && same_process {
                prior_state = Some(prior.state);
            } else {
                self.end(prior.file.session_id, prior.state, now);
            }
        }
        let process = process.unwrap_or_else(|| watch(file.pid, &file.proc_start));
        let alive = matches!(process, ProcessStatus::Watching { .. });
        let stale = matches!(process, ProcessStatus::Gone);
        let activity = if stale {
            Some(SessionActivity::Ended)
        } else {
            alive.then(|| file.activity()).flatten()
        };
        let updated_ms = file.updated_ms().unwrap_or(now).min(now);
        let since_ms = if stale {
            prior_state
                .as_ref()
                .map_or(updated_ms, |prior| prior.since_ms)
        } else {
            file.since_ms().unwrap_or(updated_ms).min(now)
        };
        let state = ClaudeState {
            activity,
            exact: alive && activity.is_some(),
            since_ms,
            updated_ms,
            name: if alive {
                file.name()
            } else {
                prior_state.as_ref().and_then(|prior| prior.name.clone())
            },
        };
        let changed = prior_state.as_ref() != Some(&state);
        self.files.insert(
            file.pid,
            Entry {
                file,
                process,
                state,
            },
        );
        changed
    }

    pub(super) fn exit(&mut self, pid: u32, start: &str, now: i64) -> bool {
        let Some(entry) = self.files.get_mut(&pid).filter(|entry| {
            entry.file.proc_start == start
                && matches!(entry.process, ProcessStatus::Watching { .. })
        }) else {
            return false;
        };
        entry.process = ProcessStatus::Gone;
        entry.state.activity = Some(SessionActivity::Ended);
        entry.state.exact = false;
        entry.state.since_ms = now;
        true
    }

    fn end(&mut self, id: String, mut state: ClaudeState, now: i64) {
        if state.activity == Some(SessionActivity::Ended) {
            self.ended.insert(id, state);
        } else if state.exact {
            state.activity = Some(SessionActivity::Ended);
            state.exact = false;
            state.since_ms = now;
            self.ended.insert(id, state);
        }
    }

    pub(super) fn snapshot(&mut self, now: i64) -> BTreeMap<String, ClaudeState> {
        let lifetime = IDLE_AFTER_MS + END_AFTER_IDLE_MS + KEEP_ENDED_MS;
        self.ended
            .retain(|_, state| now.saturating_sub(state.since_ms) < lifetime);
        let mut sessions = self.ended.clone();
        for entry in self.files.values() {
            let state = &entry.state;
            let rank = |state: &ClaudeState| {
                (
                    state.exact,
                    state.activity != Some(SessionActivity::Ended),
                    state.updated_ms,
                )
            };
            match sessions.entry(entry.file.session_id.clone()) {
                std::collections::btree_map::Entry::Occupied(mut current) => {
                    if rank(state) >= rank(current.get()) {
                        current.insert(state.clone());
                    }
                }
                std::collections::btree_map::Entry::Vacant(new) => {
                    new.insert(state.clone());
                }
            }
        }
        sessions
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;

    fn await_request(receive: &mpsc::Receiver<Request>, matches: &dyn Fn(Request) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let update = receive
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("expected session directory event");
            if matches(update) {
                break;
            }
        }
    }

    #[test]
    fn real_paths_map_back_to_the_watched_folder() {
        let aliases = vec![
            (
                PathBuf::from("/private/home/.dotfiles/claude/sessions"),
                PathBuf::from("/home/.claude/sessions"),
            ),
            (
                PathBuf::from("/private/home/.dotfiles/claude"),
                PathBuf::from("/home/.claude"),
            ),
        ];
        let map = |path: &str| watched_path(&aliases, Path::new(path));
        assert_eq!(
            map("/private/home/.dotfiles/claude/sessions/12.json"),
            Path::new("/home/.claude/sessions/12.json")
        );
        assert_eq!(
            map("/private/home/.dotfiles/claude/settings.json"),
            Path::new("/home/.claude/settings.json")
        );
        assert_eq!(
            map("/private/home/.dotfiles/claude/sessions"),
            Path::new("/home/.claude/sessions")
        );
        assert_eq!(map("/elsewhere/12.json"), Path::new("/elsewhere/12.json"));
    }

    /// Users link `~/.claude` to a dotfiles folder, and macOS reports real paths.
    #[cfg(unix)]
    #[test]
    fn session_files_behind_a_linked_folder_are_routed() {
        let directory = tempfile::tempdir().unwrap();
        let real = directory.path().join("dotfiles/claude");
        std::fs::create_dir_all(real.join("sessions")).unwrap();
        let link = directory.path().join(".claude");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let root = link.join("sessions");
        let (send, receive) = mpsc::channel();
        let mut watch = DirectoryWatch::new(root.clone(), send).unwrap();
        watch.register();

        std::fs::write(real.join("sessions/1001.json"), "{}").unwrap();
        let path = root.join("1001.json");
        await_request(&receive, &|request| match request {
            Request::ClaudeChanged(paths) => paths.contains(&path),
            _ => false,
        });
        std::fs::write(real.join("settings.json"), "{}").unwrap();
        await_request(&receive, &|request| {
            matches!(request, Request::ClaudeSettingsChanged)
        });
    }

    #[cfg(windows)]
    #[test]
    fn repeated_seeds_do_not_multiply_session_notifications() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("sessions");
        std::fs::create_dir(&root).unwrap();
        let (send, receive) = mpsc::channel();
        let mut watch = DirectoryWatch::new(root.clone(), send).unwrap();
        for _ in 0..257 {
            watch.register();
        }

        // Windows may report creation and several modifications for one write,
        // but the number of notifications must not scale with the seed count.
        let path = root.join("1001.json");
        std::fs::write(&path, "{}").unwrap();
        let is_change = |request: Request| matches!(request, Request::ClaudeChanged(paths) if paths.contains(&path));
        await_request(&receive, &is_change);
        let mut count = 1;
        while let Ok(request) = receive.recv_timeout(Duration::from_millis(100)) {
            if is_change(request) {
                count += 1;
                assert!(count <= 8, "one session write caused {count} updates");
            }
        }
    }

    #[test]
    fn reseed_follows_a_replaced_session_directory() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("sessions");
        std::fs::create_dir(&root).unwrap();
        let (send, receive) = mpsc::channel();
        let mut watch = DirectoryWatch::new(root.clone(), send).unwrap();
        watch.register();

        std::fs::rename(&root, directory.path().join("previous")).unwrap();
        std::fs::create_dir(&root).unwrap();
        await_request(&receive, &|request| matches!(request, Request::ClaudeSeed));
        watch.register();

        let path = root.join("1001.json");
        std::fs::write(&path, "{}").unwrap();
        await_request(
            &receive,
            &|request| matches!(request, Request::ClaudeChanged(paths) if paths.contains(&path)),
        );
    }

    #[test]
    fn session_watch_routes_creation_updates_and_removal() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("sessions");
        let (send, receive) = mpsc::channel();
        let mut watch = DirectoryWatch::new(root.clone(), send).unwrap();
        watch.register();

        let await_request = |matches: &dyn Fn(Request) -> bool| await_request(&receive, matches);
        std::fs::create_dir(&root).unwrap();
        await_request(&|request| matches!(request, Request::ClaudeSeed));
        watch.register();

        let path = root.join("1001.json");
        let is_change = |request| match request {
            Request::ClaudeChanged(paths) => paths.contains(&path),
            _ => false,
        };
        std::fs::write(&path, "{}").unwrap();
        await_request(&is_change);
        std::fs::write(&path, "{ }").unwrap();
        await_request(&is_change);
        std::fs::remove_file(&path).unwrap();
        await_request(&is_change);

        std::fs::write(directory.path().join("settings.json"), "{}").unwrap();
        await_request(&|request| matches!(request, Request::ClaudeSettingsChanged));
    }

    #[cfg(windows)]
    #[test]
    fn pid_creation_time_gates_claude_status_and_name() {
        use crate::live_sessions::tracker::Tracker;
        use tokencup_collector::live::Probe;
        use tokencup_model::Harness;

        let now = 1_778_407_205_000;
        let mut files = SessionFiles::default();
        let mut tracker = Tracker::default();
        let fixtures =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/live/claude-sessions");
        let own_start = process::own_start();
        let pid = std::process::id();
        for fixture_pid in [1001, 1002, 1003] {
            let file = ClaudeSessionFile::read(&fixtures.join(format!("{fixture_pid}.json")))
                .unwrap()
                .unwrap();
            let id = file.session_id.clone();
            let mut probe = Probe::new(Harness::Claude, id, now - 10_000, now - 500);
            probe.title = Some("Transcript name".into());
            probe.last_turn_end_ms = Some(now - 500);
            tracker.observe(fixture_pid.to_string().into(), probe, now);
            files.observe(file, now, |_, recorded_start| {
                let start = if fixture_pid == 1003 {
                    recorded_start
                } else {
                    &own_start
                };
                process::watch(pid, start, || {})
            });
        }
        tracker.set_claude(files.snapshot(now));
        assert!(tracker.update(now));
        let rows = tracker.rows();
        assert_eq!(rows[0].activity, SessionActivity::WaitingInput);
        assert_eq!(rows[0].activity_exact, Some(true));
        assert_eq!(rows[1].activity, SessionActivity::Running);
        assert_eq!(rows[1].activity_exact, Some(true));
        assert_eq!(rows[1].activity_since_ms, now - 3_000);
        assert_eq!(rows[1].title.as_deref(), Some("Fixture name"));
        assert_eq!(rows[2].activity, SessionActivity::Ended);
        assert_eq!(rows[2].activity_exact, None);

        assert!(!files.exit(1001, "outdated generation", now + 1));
        assert!(files.exit(1001, "134000000000000001", now + 1));
        tracker.set_claude(files.snapshot(now + 1));
        assert!(tracker.update(now + 1));
        assert_eq!(tracker.rows()[2].activity, SessionActivity::Ended);
        assert_eq!(tracker.rows()[2].ended_ms, Some(now + 1));
    }
}
