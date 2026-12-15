use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use walkdir::{IntoIter, WalkDir};

use super::{
    contained_file, transcript_paths, AntigravityInterrupt, Conversation, DatabaseStamp, Root,
    Runtime,
};
use crate::common;
use tokencup_model::SyncStats;

use super::database::RECONCILIATION_INTERVAL as WALK_INTERVAL;
const WALK_SLICE: Duration = Duration::from_millis(300);
const PASS_SLICE: Duration = Duration::from_secs(3);
/// A replay gives up a conversation that failed this often. The live parser keeps
/// reading it, and the replay of every other conversation can finish.
const REPLAY_ATTEMPTS: u32 = 3;

thread_local! {
    static WATCHED: RefCell<Option<BTreeSet<PathBuf>>> = const { RefCell::new(None) };
}

#[test]
fn live_appends_do_not_restart_an_indexed_replay() {
    let mut index = Index::default();
    let now = Instant::now();
    index.note(0, Hint::Brain("existing", None), now, false);
    assert_eq!(index.take(true), VecDeque::from(["existing".to_owned()]));
    index.note(0, Hint::Brain("existing", None), now, true);
    index.note(0, Hint::Brain("newly-discovered", None), now, false);
    assert_eq!(
        index.take(true),
        VecDeque::from(["newly-discovered".to_owned()])
    );
    assert!(index.take(true).is_empty());
    assert_eq!(index.take(false).len(), 2);
}

/// Run one desktop pass with the paths reported by the watcher. Paths may be
/// empty for startup, periodic reconciliation, and deferred work.
pub fn with_watch_paths<T>(
    paths: BTreeSet<PathBuf>,
    snapshot_dir: &Path,
    work: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<BTreeSet<PathBuf>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            WATCHED.with(|watched| watched.replace(self.0.take()));
        }
    }
    let _restore = Restore(WATCHED.with(|watched| watched.replace(Some(paths))));
    super::database::with_snapshot_directory(snapshot_dir, work)
}

pub(super) fn take_watch_paths() -> Option<BTreeSet<PathBuf>> {
    WATCHED.with(|watched| watched.borrow_mut().as_mut().map(std::mem::take))
}

enum Hint<'a> {
    Summary,
    Database(&'a str),
    Brain(&'a str, Option<PathBuf>),
}

fn hint(relative: &Path) -> Option<Hint<'_>> {
    let mut parts = relative.iter();
    let first = parts.next()?.to_str()?;
    let second = parts.next();
    if second.is_none()
        && matches!(
            first,
            "conversation_summaries.db" | "conversation_summaries.db-wal"
        )
    {
        return Some(Hint::Summary);
    }
    let name = second?.to_str()?;
    if first == "conversations" && parts.next().is_none() {
        return Some(Hint::Database(
            name.strip_suffix(".db")
                .or_else(|| name.strip_suffix(".db-wal"))?,
        ));
    }
    if first != "brain" {
        return None;
    }
    let tail: Vec<_> = parts.collect();
    if let Some(position) = tail.iter().position(|part| *part == "logs") {
        let rest = &tail[position + 1..];
        if rest.first().is_some_and(|name| !usage_log_name(name)) {
            return None;
        }
        let mut logs = PathBuf::from("brain").join(name);
        logs.extend(&tail[..=position]);
        let session = &tail[..position];
        let id = session
            .iter()
            .rev()
            .find(|part| **part != ".system_generated")
            .and_then(|part| part.to_str())
            .unwrap_or(name);
        return Some(Hint::Brain(id, Some(logs)));
    }
    (tail.is_empty() || tail.as_slice() == [OsStr::new(".system_generated")])
        .then_some(Hint::Brain(name, None))
}

fn usage_log_name(name: &OsStr) -> bool {
    matches!(
        name.to_str(),
        Some("chunks" | "transcript_full" | "transcript_full.jsonl")
    ) || Path::new(name)
        .file_stem()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.parse::<u64>().is_ok())
}

/// Coalesce SQLite sidecars and transcript chunks to one usage path per input.
pub fn watch_path(relative: &Path) -> Option<PathBuf> {
    Some(match hint(relative)? {
        Hint::Summary => PathBuf::from("conversation_summaries.db"),
        Hint::Database(id) => PathBuf::from("conversations").join(format!("{id}.db")),
        Hint::Brain(id, None) => PathBuf::from("brain").join(id),
        Hint::Brain(_, Some(logs)) => logs,
    })
}

#[derive(Default)]
pub(super) struct Index {
    known: BTreeSet<String>,
    logs: HashMap<(usize, String), PathBuf>,
    changed_databases: BTreeSet<(usize, String)>,
    watched: BTreeSet<String>,
    summaries: HashMap<usize, (DatabaseStamp, super::Summaries)>,
    pending_summaries: BTreeMap<usize, Instant>,
    directories: HashMap<PathBuf, SystemTime>,
    walk: VecDeque<Walk>,
    next_walk: Option<Instant>,
    pending: BTreeMap<String, Instant>,
    replay: Option<BTreeMap<String, Instant>>,
    replay_failures: HashMap<String, u32>,
}

struct Walk {
    root: usize,
    brain: bool,
    iter: IntoIter,
}

impl Index {
    pub(super) fn observe(
        &mut self,
        roots: &[Root<'_>],
        paths: BTreeSet<PathBuf>,
        runtime: &mut Runtime,
        interrupt: &AntigravityInterrupt,
        stats: &mut SyncStats,
    ) {
        let now = Instant::now();
        for (index, root) in roots.iter().enumerate() {
            let mut summary_changed = false;
            let canonical = (!paths.is_empty())
                .then(|| root.path.canonicalize().ok())
                .flatten();
            for path in &paths {
                let Some(relative) = path
                    .strip_prefix(root.path)
                    .ok()
                    .or_else(|| path.strip_prefix(canonical.as_ref()?).ok())
                else {
                    continue;
                };
                match hint(relative) {
                    Some(Hint::Summary) => summary_changed = true,
                    Some(hint @ Hint::Database(id)) => {
                        self.changed_databases.insert((index, id.to_owned()));
                        self.note(index, hint, now, true);
                    }
                    Some(hint) => self.note(index, hint, now, true),
                    None => {}
                }
            }
            if summary_changed {
                // Windows can delay a last-write timestamp until the writer closes its handle.
                runtime.summaries.remove(&root.summary);
            }
            if summary_changed
                || (self.next_walk.is_none_or(|due| now >= due)
                    && self
                        .summaries
                        .get(&index)
                        .is_some_and(|(stamp, _)| stamp != &root.summary_stamp))
            {
                self.pending_summaries.entry(index).or_insert(now);
            }
            // The persisted conversation cursors already carry the summary
            // stamp. On discovery they open the summary only if it changed.
            self.summaries
                .entry(index)
                .or_insert_with(|| (root.summary_stamp.clone(), std::sync::Arc::default()));
        }

        self.pending_summaries.retain(|&index, due| {
            if *due > now || common::cancelled() {
                return true;
            }
            let root = &roots[index];
            let old = self.summaries.get(&index).map(|(_, summaries)| summaries);
            let (summaries, retry, _) =
                common::antigravity_retry(|| root.summaries(runtime, interrupt, stats));
            let Some(summaries) = summaries else {
                *due = retry.unwrap_or(now + common::READ_INTERVAL);
                return true;
            };
            for id in old
                .iter()
                .flat_map(|summaries| summaries.keys())
                .chain(summaries.keys())
            {
                if self.known.contains(id)
                    && old.as_ref().and_then(|old| old.get(id)) != summaries.get(id)
                {
                    self.pending.entry(id.clone()).or_insert(now);
                }
            }
            self.summaries
                .insert(index, (root.summary_stamp.clone(), summaries.clone()));
            false
        });
        if let Some(due) = self.pending_summaries.values().min() {
            common::retry_at(*due);
        }
    }

    fn note(&mut self, root: usize, hint: Hint<'_>, now: Instant, watched: bool) {
        let id = match hint {
            Hint::Summary => return,
            Hint::Database(id) | Hint::Brain(id, None) => id,
            Hint::Brain(id, Some(logs)) => {
                self.logs.insert((root, id.to_owned()), logs);
                id
            }
        };
        if watched {
            self.watched.insert(id.to_owned());
        }
        // Once an indexed input has replayed, future appends and summary
        // changes belong to the live parser, which already uses this version.
        if self.known.insert(id.to_owned()) {
            if let Some(replay) = &mut self.replay {
                replay.entry(id.to_owned()).or_insert(now);
            }
        }
        self.pending.entry(id.to_owned()).or_insert(now);
    }

    pub(super) fn next_reconciliation(&self, now: Instant) -> Instant {
        self.next_walk
            .filter(|due| *due > now)
            .unwrap_or(now + WALK_INTERVAL)
    }

    pub(super) fn discover(&mut self, roots: &[Root<'_>], now: Instant) {
        if self.walk.is_empty() && self.next_walk.is_none_or(|due| now >= due) {
            self.next_walk = Some(now + WALK_INTERVAL);
            // Recheck known inputs when notifications were missed. A directory's
            // mtime does not change when an existing transcript is appended.
            for id in &self.known {
                self.pending.entry(id.clone()).or_insert(now);
            }
            for (root, path) in roots.iter().enumerate() {
                self.walk.push_back(Walk {
                    root,
                    brain: false,
                    iter: WalkDir::new(path.path.join("conversations"))
                        .follow_root_links(false)
                        .min_depth(1)
                        .max_depth(1)
                        .into_iter(),
                });
                self.walk.push_back(Walk {
                    root,
                    brain: true,
                    iter: WalkDir::new(path.path.join("brain"))
                        .follow_root_links(false)
                        .min_depth(1)
                        .into_iter(),
                });
            }
        }
        let deadline = Instant::now() + WALK_SLICE;
        while Instant::now() < deadline && !common::cancelled() {
            let Some(mut walk) = self.walk.pop_front() else {
                break;
            };
            let Some(entry) = walk.iter.next() else {
                continue;
            };
            if let Ok(entry) = entry {
                let root = &roots[walk.root];
                if let Ok(relative) = entry.path().strip_prefix(root.path) {
                    if walk.brain && entry.file_type().is_dir() {
                        let standard = entry.depth() == 1
                            && entry.path().join(".system_generated/logs").is_dir();
                        if standard || entry.file_name() == "logs" {
                            if let Some(hint) = hint(relative) {
                                self.note(walk.root, hint, now, false);
                            }
                        }
                        let unchanged = entry
                            .metadata()
                            .ok()
                            .and_then(|meta| meta.modified().ok())
                            .is_some_and(|mtime| {
                                self.directories.insert(entry.path().to_owned(), mtime)
                                    == Some(mtime)
                            });
                        if standard || unchanged || entry.file_name() == "logs" {
                            walk.iter.skip_current_dir();
                        }
                    } else if !walk.brain && entry.file_type().is_file() {
                        if let Some(hint) = hint(relative) {
                            self.note(walk.root, hint, now, false);
                        }
                    }
                }
            }
            self.walk.push_front(walk);
        }
        if !self.walk.is_empty() {
            common::defer_read_pass(Duration::from_secs(1));
        }
    }

    pub(super) fn conversation(
        &self,
        roots: &[Root<'_>],
        id: &str,
    ) -> Option<(usize, Conversation)> {
        let mut first = None;
        for (index, root) in roots.iter().enumerate() {
            let brain = root.path.join("brain");
            let standard = brain.join(id).join(".system_generated/logs");
            let mut logs = if standard.is_dir() {
                transcript_paths(&standard, &brain)
            } else {
                Vec::new()
            };
            if logs.is_empty() {
                if let Some(relative) = self.logs.get(&(index, id.to_owned())) {
                    logs = transcript_paths(&root.path.join(relative), &brain);
                }
            }
            let path = root.path.join("conversations").join(format!("{id}.db"));
            let db = contained_file(&path, root.path).then_some(path);
            let dirty = self.changed_databases.contains(&(index, id.to_owned()));
            if !logs.is_empty() {
                return Some((index, Conversation { logs, db, dirty }));
            }
            if db.is_some() && first.is_none() {
                first = Some((index, Conversation { logs, db, dirty }));
            }
        }
        first
    }

    pub(super) fn take(&mut self, replay: bool) -> VecDeque<String> {
        let now = Instant::now();
        if replay && self.replay.is_none() {
            self.replay = Some(self.known.iter().map(|id| (id.clone(), now)).collect());
        }
        let pending = if replay {
            self.replay.get_or_insert_with(BTreeMap::new)
        } else {
            &mut self.pending
        };
        let mut watched = VecDeque::new();
        let mut discovered = VecDeque::new();
        pending.retain(|id, due| {
            if *due <= now {
                if !replay && self.watched.contains(id) {
                    watched.push_back(id.clone());
                } else {
                    discovered.push_back(id.clone());
                }
                false
            } else {
                true
            }
        });
        watched.append(&mut discovered);
        watched
    }

    fn queue(&mut self, replay: bool) -> &mut BTreeMap<String, Instant> {
        if replay {
            self.replay.get_or_insert_with(BTreeMap::new)
        } else {
            &mut self.pending
        }
    }

    pub(super) fn pass_deadline() -> Instant {
        Instant::now() + PASS_SLICE
    }

    pub(super) fn finish(&mut self, replay: bool, remaining: VecDeque<String>) {
        let now = Instant::now();
        if replay && !self.walk.is_empty() {
            // The normal worker is still feeding the index. An empty replay
            // queue during that walk does not mean all inputs were visited.
            common::defer_read_pass(Duration::from_secs(1));
        }
        let pending = self.queue(replay);
        pending.extend(
            remaining
                .into_iter()
                .map(|id| (id, now + Duration::from_secs(1))),
        );
        if let Some(due) = pending.values().min() {
            common::retry_at(*due);
        }
    }

    pub(super) fn retry(&mut self, replay: bool, id: String, due: Instant) {
        self.queue(replay)
            .insert(id, due.max(Instant::now() + Duration::from_secs(1)));
    }

    /// Count a failed replay of `id`; true once the replay should give it up.
    pub(super) fn replay_failed(&mut self, id: &str) -> bool {
        let failures = self.replay_failures.entry(id.to_owned()).or_default();
        *failures += 1;
        *failures >= REPLAY_ATTEMPTS
    }

    pub(super) fn acknowledge(&mut self, roots: usize, id: &str) {
        self.watched.remove(id);
        for root in 0..roots {
            self.changed_databases.remove(&(root, id.to_owned()));
        }
    }

    #[cfg(test)]
    pub(super) fn retry_now(&mut self, id: &str) {
        *self.pending.get_mut(id).unwrap() = Instant::now();
    }
}
