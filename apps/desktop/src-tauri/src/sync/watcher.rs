use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use notify::{
    event::ModifyKind, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _,
};
use tokencup_collector::remote::DIRECTORY;
use tokencup_collector::{antigravity, claude::ClaudeSource, codex::CodexSource};
use tokencup_model::{Harness, UsageSource};

use super::Request;
use crate::{live_sessions, state::AppState};

type Roots = BTreeMap<PathBuf, BTreeSet<Harness>>;
type Registration = (Roots, Option<Sender<()>>);
pub(super) const VISIBLE_WINDOW: Duration = Duration::from_millis(1_250);
pub(super) const HIDDEN_WINDOW: Duration = Duration::from_secs(10);
pub(super) const PATH_LIMIT: usize = 256;

#[derive(Default)]
pub(super) struct Batch {
    first: Option<Instant>,
    pub(super) full: bool,
    pub(super) affected: BTreeSet<Harness>,
    pub(super) claude: Option<BTreeSet<PathBuf>>,
    pub(super) codex: Option<BTreeSet<PathBuf>>,
    pub(super) antigravity: BTreeSet<PathBuf>,
    paths: BTreeSet<(Harness, PathBuf, PathBuf)>,
}

impl Batch {
    #[cfg(all(test, windows))]
    pub(super) fn opened_at(&self) -> Option<Instant> {
        self.first
    }

    fn deadline(&self, visible: bool) -> Option<Instant> {
        self.first.map(|at| {
            at + if visible {
                VISIBLE_WINDOW
            } else {
                HIDDEN_WINDOW
            }
        })
    }

    pub(super) fn publish_live(&self, state: &AppState) {
        let _cpu = crate::cpu::measure("watcher");
        #[cfg(all(test, windows))]
        let _sample = super::steady_bench::busy::measure("watch");
        if !state.is_usage_visible() {
            return;
        }
        let request = if self.full {
            live_sessions::Request::Seed
        } else {
            let paths = self
                .paths
                .iter()
                .filter_map(|(harness, root, path)| {
                    let path = path.canonicalize().ok()?;
                    path.starts_with(root).then_some((*harness, path))
                })
                .collect::<Vec<_>>();
            if paths.is_empty() {
                return;
            }
            live_sessions::Request::Changed(paths)
        };
        let _ = state.live_session_updates.send(request);
    }

    fn add(&mut self, event: Event, roots: &Roots, visible: bool, now: Instant) -> bool {
        if event.kind.is_access() {
            return false;
        }
        let unqueued = self.first.is_none();
        if unqueued {
            self.claude = Some(BTreeSet::new());
            self.codex = Some(BTreeSet::new());
        }
        if event.need_rescan() {
            self.full = true;
        } else {
            for path in event.paths {
                let subtree = matches!(
                    event.kind,
                    EventKind::Any
                        | EventKind::Other
                        | EventKind::Create(_)
                        | EventKind::Modify(ModifyKind::Name(_))
                ) && path.is_dir();
                for (root, harnesses) in roots {
                    let Ok(relative) = path.strip_prefix(root) else {
                        continue;
                    };
                    if root.file_name().is_some_and(|name| name == DIRECTORY)
                        && harnesses.contains(&Harness::Unknown)
                    {
                        if let Some(file) = relative.to_str().and_then(|s| s.strip_suffix(".jsonl"))
                        {
                            let h = Harness::parse(file);
                            if h != Harness::Unknown && file == h.as_str() {
                                if harnesses.contains(&h) {
                                    self.affected.insert(h);
                                } else {
                                    self.full = true;
                                }
                            }
                        }
                        continue;
                    }
                    let usage_path = harnesses
                        .contains(&Harness::Antigravity)
                        .then(|| antigravity::watch_path(relative))
                        .flatten();
                    let codex_path = root
                        .file_name()
                        .map(|folder| PathBuf::from(folder).join(relative));
                    let codex_transcript =
                        codex_path.as_deref().is_some_and(CodexSource::is_rollout);
                    let claude_transcript = ClaudeSource::is_transcript(relative);
                    let useful = |harness: &Harness| match harness {
                        Harness::Antigravity => usage_path.is_some(),
                        Harness::Claude => claude_transcript || subtree,
                        Harness::Codex => codex_transcript || subtree,
                        _ => true,
                    };
                    if let Some(path) = &usage_path {
                        self.antigravity.insert(root.join(path));
                    }
                    if self.full {
                        continue;
                    }
                    self.affected
                        .extend(harnesses.iter().filter(|&harness| useful(harness)));
                    if visible {
                        for &harness in harnesses.iter().filter(|&harness| useful(harness)) {
                            self.paths.insert((harness, root.clone(), path.clone()));
                        }
                    }
                    if harnesses.contains(&Harness::Claude) && useful(&Harness::Claude) {
                        if !claude_transcript {
                            // A subtree may have been moved into place.
                            self.claude = None;
                        } else if let Some(changed) = &mut self.claude {
                            changed.insert(relative.to_path_buf());
                            if changed.len() > PATH_LIMIT {
                                self.claude = None;
                            }
                        }
                    }
                    if harnesses.contains(&Harness::Codex) && useful(&Harness::Codex) {
                        if let Some(changed) = &mut self.codex {
                            if let Some(relative) = codex_path.filter(|_| codex_transcript) {
                                changed.insert(relative);
                                if changed.len() > PATH_LIMIT {
                                    self.codex = None;
                                }
                            } else {
                                self.codex = None;
                            }
                        }
                    }
                    if self.paths.len() > PATH_LIMIT {
                        self.paths.clear();
                        self.full = true;
                    }
                }
            }
        }
        if self.full || !self.affected.is_empty() {
            self.first.get_or_insert(now);
            return unqueued;
        }
        false
    }
}

pub(super) struct Watcher {
    register: SyncSender<Registration>,
    pending: Arc<Mutex<Batch>>,
}

impl Watcher {
    pub(super) fn start(state: &AppState) -> Option<Self> {
        let (send, receive) = mpsc::sync_channel::<(Roots, Option<Sender<()>>)>(1);
        let queue = state.sync.clone();
        let visible = state.usage_visible.clone();
        let pending = Arc::new(Mutex::new(Batch::default()));
        let changes = pending.clone();
        let receipts = state.db.with_file_name(DIRECTORY);
        let _ = std::fs::create_dir_all(&receipts);
        thread::Builder::new()
            .name("usage-watch".into())
            .spawn(move || {
                let mut registered = Roots::new();
                let mut watcher = None;
                while let Ok((roots, ready)) = receive.recv() {
                    let mut resolved = Roots::new();
                    for (root, harnesses) in roots {
                        if let Ok(root) = root.canonicalize() {
                            resolved.entry(root).or_default().extend(harnesses);
                        }
                    }
                    if let Ok(root) = receipts.canonicalize() {
                        // Mark the shared directory even before its first receipt. Never
                        // schedule Unknown. A new file needs worker discovery just once.
                        let mut tracked = BTreeSet::from([Harness::Unknown]);
                        for h in Harness::ALL {
                            if root.join(format!("{}.jsonl", h.as_str())).is_file() {
                                tracked.insert(h);
                            }
                        }
                        resolved.insert(root, tracked);
                    }
                    let mut added = BTreeSet::new();
                    if watcher.is_none() || resolved != registered {
                        added.extend(
                            resolved
                                .iter()
                                .filter(|(root, harnesses)| {
                                    registered.get(*root) != Some(*harnesses)
                                })
                                .flat_map(|(_, harnesses)| harnesses),
                        );
                        added.remove(&Harness::Unknown);
                        if let Some((next, complete)) =
                            watch(&resolved, queue.clone(), changes.clone(), visible.clone())
                        {
                            watcher = Some(next);
                            if complete {
                                registered = resolved;
                            }
                        }
                    }
                    if ready.is_some_and(|ready| ready.send(()).is_ok()) {
                        continue;
                    }
                    if !added.is_empty() {
                        // Catch changes made before registration acknowledged the new roots.
                        let _ = queue.send(Request::Changed(added));
                    }
                }
            })
            .map_err(|_| log::warn!("Could not start the filesystem watch worker"))
            .ok()?;
        Some(Self {
            register: send,
            pending,
        })
    }

    pub(super) fn deadline(&self, visible: bool) -> Option<Instant> {
        self.pending.lock().ok()?.deadline(visible)
    }

    pub(super) fn take_due(&self, visible: bool, now: Instant) -> Option<Batch> {
        let mut pending = self.pending.lock().ok()?;
        (pending.deadline(visible)? <= now).then(|| std::mem::take(&mut *pending))
    }

    pub(super) fn update(&self, sources: &[std::sync::Arc<dyn UsageSource>], startup: bool) {
        let roots = watch_roots(sources);
        if startup {
            let (ready, acknowledgment) = mpsc::channel();
            if self.register.try_send((roots, Some(ready))).is_ok()
                && acknowledgment
                    .recv_timeout(Duration::from_millis(250))
                    .is_err()
            {
                log::warn!("Filesystem watch registration is still pending");
            }
        } else {
            // A slow platform registration cannot stop usage collection.
            let _ = self.register.try_send((roots, None));
        }
    }

    #[cfg(test)]
    pub(super) fn update_and_wait(&self, sources: &[std::sync::Arc<dyn UsageSource>]) {
        let (ready, acknowledgment) = mpsc::channel();
        self.register
            .send((watch_roots(sources), Some(ready)))
            .unwrap();
        acknowledgment
            .recv_timeout(super::HANDSHAKE_TIMEOUT)
            .expect("filesystem watcher did not acknowledge registration");
    }
}

fn watch_roots(sources: &[std::sync::Arc<dyn UsageSource>]) -> Roots {
    let mut roots = Roots::new();
    for source in sources {
        for root in source.watch_roots() {
            roots.entry(root).or_default().insert(source.harness());
        }
    }
    roots
}

fn watch(
    roots: &Roots,
    queue: Sender<Request>,
    pending: Arc<Mutex<Batch>>,
    visible: Arc<std::sync::atomic::AtomicBool>,
) -> Option<(RecommendedWatcher, bool)> {
    let paths = roots.clone();
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
        let _cpu = crate::cpu::measure("watcher");
        #[cfg(all(test, windows))]
        let _sample = super::steady_bench::busy::measure("watch");
        let event = match result {
            Ok(event) => event,
            Err(_) => {
                log::warn!("A filesystem watch reported an error");
                return;
            }
        };
        if let Ok(mut pending) = pending.lock() {
            if pending.add(
                event,
                &paths,
                visible.load(std::sync::atomic::Ordering::Relaxed),
                Instant::now(),
            ) {
                let _ = queue.send(Request::WatchPending);
            }
        }
    })
    .map_err(|_| log::warn!("Filesystem watch unavailable; scheduled sync remains active"))
    .ok()?;
    let mut complete = true;
    for path in roots.keys() {
        if watcher.watch(path, RecursiveMode::Recursive).is_err() {
            complete = false;
            log::warn!("Could not watch a usage source root");
        }
    }
    Some((watcher, complete))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_first_receipt_discovers_a_worker_then_routes_only_its_harness() {
        let root = PathBuf::from(DIRECTORY);
        for known in [false, true] {
            let mut tracked = BTreeSet::from([Harness::Unknown]);
            if known {
                tracked.insert(Harness::Codex);
            }
            let roots = Roots::from([(root.clone(), tracked)]);
            let mut batch = Batch::default();
            let event = Event::new(notify::EventKind::Any).add_path(root.join("codex.jsonl"));
            assert!(batch.add(event, &roots, true, Instant::now()));
            assert_eq!(batch.full, !known);
            assert_eq!(batch.affected.contains(&Harness::Codex), known);
            assert!(batch.paths.is_empty());
        }
    }

    #[test]
    fn hidden_appends_use_one_fixed_window_and_become_due_on_show() {
        let root = PathBuf::from("projects");
        let path = root.join("fixture/session.jsonl");
        let roots = Roots::from([(root, BTreeSet::from([Harness::Claude]))]);
        let event = || Event::new(notify::EventKind::Any).add_path(path.clone());
        let now = Instant::now();
        let mut batch = Batch::default();
        assert!(batch.add(event(), &roots, false, now));
        for second in 1..10 {
            assert!(!batch.add(event(), &roots, false, now + Duration::from_secs(second)));
        }
        assert_eq!(batch.deadline(false), Some(now + Duration::from_secs(10)));
        assert_eq!(
            batch.deadline(true),
            Some(now + Duration::from_millis(1_250))
        );
        assert_eq!(batch.claude.unwrap().len(), 1);
        assert!(batch.paths.is_empty());
    }

    #[test]
    fn hidden_antigravity_batch_only_forwards_usage_paths() {
        let root = PathBuf::from("antigravity");
        let roots = Roots::from([(root.clone(), BTreeSet::from([Harness::Antigravity]))]);
        let event = |path| Event::new(notify::EventKind::Any).add_path(root.join(path));
        let mut batch = Batch::default();
        let now = Instant::now();
        assert!(!batch.add(event("brain/fixture/notes.md"), &roots, false, now));
        assert!(!batch.add(event("conversations/fixture.db-shm"), &roots, false, now));
        assert!(batch.add(event("conversations/fixture.db-wal"), &roots, false, now));
        assert!(!batch.add(
            event("brain/fixture/logs/chunks/transcript_full/0000.jsonl"),
            &roots,
            false,
            now
        ));
        assert_eq!(batch.affected, BTreeSet::from([Harness::Antigravity]));
        assert_eq!(batch.antigravity.len(), 2);
        assert!(batch.paths.is_empty());
    }

    #[test]
    fn edits_to_unrelated_files_do_not_wake_transcript_collectors() {
        let root = PathBuf::from("projects");
        let roots = Roots::from([(root.clone(), BTreeSet::from([Harness::Claude]))]);
        let mut batch = Batch::default();
        let event = Event::new(EventKind::Modify(ModifyKind::Any))
            .add_path(root.join("fixture/metadata.json"));
        assert!(!batch.add(event, &roots, true, Instant::now()));
        assert!(batch.affected.is_empty());
    }
}
