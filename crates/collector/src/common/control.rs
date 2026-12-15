use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use rusqlite::InterruptHandle;

pub(crate) const READ_INTERVAL: Duration = Duration::from_secs(15);
pub(crate) const LARGE_DOCUMENT_INTERVAL: Duration = Duration::from_secs(300);
const QUIET: Duration = Duration::from_secs(2);
pub(crate) const FILE_BUDGET: Duration = Duration::from_secs(2);
const CHECKPOINT_LIMIT: usize = 4_096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Revision {
    pub len: u64,
    pub modified: SystemTime,
    pub created: Option<SystemTime>,
}

impl Revision {
    pub(crate) fn from_metadata(meta: &std::fs::Metadata) -> std::io::Result<Self> {
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            created: meta.created().ok(),
        })
    }

    pub(crate) fn accepts_append(self, other: Self) -> bool {
        self == other || (other.created == self.created && other.len > self.len)
    }

    pub(crate) fn read(path: &Path) -> std::io::Result<Self> {
        Self::from_metadata(&std::fs::metadata(path)?)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Change(pub Revision, pub Option<Revision>);

struct Observation {
    revision: Change,
    observed: Instant,
    read: Option<(Instant, Change)>,
}

#[derive(Default)]
struct Observations {
    entries: HashMap<PathBuf, Observation>,
    next_prune: Option<Instant>,
}

#[derive(Clone, Default)]
pub struct ReadControl(Arc<State>);

#[derive(Default)]
struct State {
    cancelled: AtomicBool,
    active: Mutex<Option<Arc<InterruptHandle>>>,
    observations: Mutex<Observations>,
    large_documents: Mutex<Observations>,
    reported_records: Mutex<HashSet<PathBuf>>,
    reported_documents: Mutex<HashSet<PathBuf>>,
    claude_checkpoints: Mutex<ClaudeCheckpoints>,
}

#[derive(Default)]
struct ClaudeCheckpoints {
    live: HashMap<PathBuf, Revision>,
    replay: HashMap<PathBuf, Revision>,
    replay_version: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TranscriptTiming {
    pub listing: Duration,
    pub subagents: Duration,
    pub metadata: Duration,
    pub cursors: Duration,
    pub open: Duration,
    pub read: Duration,
    pub bytes: u64,
    pub parse: Duration,
}

pub(crate) fn record(update: impl FnOnce(&mut TranscriptTiming)) {
    PASS.with(|pass| {
        if let Some(pass) = pass.borrow_mut().as_mut() {
            update(&mut pass.outcome.timing);
        }
    });
}

#[derive(Clone, Copy, Default)]
pub struct ReadOutcome {
    pub timing: TranscriptTiming,
    pub transcript_opens: usize,
    pub retry_at: Option<Instant>,
    pub budget_exceeded: bool,
    pub oversized_records: usize,
    pub skipped_records: usize,
    pub oversized_record_files: usize,
    pub oversized_documents: usize,
}

pub(crate) fn transcript_opened() {
    PASS.with(|pass| {
        if let Some(pass) = pass.borrow_mut().as_mut() {
            pass.outcome.transcript_opens += 1;
        }
    });
}

thread_local! {
    static PASS: RefCell<Option<Pass>> = const { RefCell::new(None) };
}

struct Pass {
    control: ReadControl,
    outcome: ReadOutcome,
    admitted: HashSet<PathBuf>,
    admitted_documents: HashSet<PathBuf>,
    parser_replay: bool,
    paused: bool,
}

impl ReadControl {
    /// Ensure deferred reads are tracked for standalone replay callers.
    pub fn run_if_needed<T>(work: impl FnOnce() -> T) -> T {
        if Self::current().is_some() {
            work()
        } else {
            Self::default().run(work).0
        }
    }

    /// Install the harness's cancellation and change tracking for a worker pass.
    /// The caller must run at most one pass at a time on this control.
    pub fn run<T>(&self, work: impl FnOnce() -> T) -> (T, ReadOutcome) {
        struct Restore(Option<Pass>);
        impl Drop for Restore {
            fn drop(&mut self) {
                PASS.with(|pass| *pass.borrow_mut() = self.0.take());
            }
        }
        let _restore = Restore(PASS.with(|pass| {
            pass.replace(Some(Pass {
                control: self.clone(),
                outcome: ReadOutcome::default(),
                admitted: HashSet::new(),
                admitted_documents: HashSet::new(),
                parser_replay: false,
                paused: false,
            }))
        }));
        let result = work();
        let outcome = PASS.with(|pass| pass.borrow().as_ref().map(|pass| pass.outcome));
        (result, outcome.unwrap_or_default())
    }

    /// Rearm before publishing the new job to the worker.
    pub fn reset_interrupt(&self) {
        self.0.cancelled.store(false, Ordering::Relaxed);
    }

    pub fn interrupt(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
        if let Ok(active) = self.0.active.lock() {
            if let Some(handle) = &*active {
                handle.interrupt();
            }
        }
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Relaxed)
    }

    pub(crate) fn current() -> Option<Self> {
        PASS.with(|pass| pass.borrow().as_ref().map(|pass| pass.control.clone()))
    }

    pub(crate) fn register(&self, handle: Arc<InterruptHandle>) -> Registration {
        if let Ok(mut active) = self.0.active.lock() {
            *active = Some(handle);
        }
        Registration(self.clone())
    }

    fn admit(
        &self,
        path: &Path,
        revision: Change,
        now: Instant,
        interval: Duration,
    ) -> Option<Instant> {
        let observations = if interval == LARGE_DOCUMENT_INTERVAL {
            &self.0.large_documents
        } else {
            &self.0.observations
        };
        let Ok(mut observations) = observations.lock() else {
            return None;
        };
        if observations.entries.len() >= CHECKPOINT_LIMIT
            && !observations.entries.contains_key(path)
        {
            if observations.next_prune.is_none_or(|due| now >= due) {
                observations.entries.retain(|_, entry| {
                    now.saturating_duration_since(entry.observed) < interval
                        || entry
                            .read
                            .is_some_and(|(at, _)| now.saturating_duration_since(at) < interval)
                });
                observations.next_prune = Some(now + interval);
            }
            if observations.entries.len() >= CHECKPOINT_LIMIT {
                return None;
            }
        }
        let entry = observations
            .entries
            .entry(path.to_owned())
            .or_insert(Observation {
                revision,
                observed: now,
                read: None,
            });
        if entry.revision != revision {
            entry.revision = revision;
            entry.observed = now;
        }
        if let Some((last, previous)) = entry.read {
            if previous == revision {
                // Finish bounded batches of an already admitted snapshot.
                return None;
            }
            let due = (last + interval).min(entry.observed + QUIET);
            if now < due {
                return Some(due);
            }
        }
        entry.read = Some((now, revision));
        None
    }
}

/// Keep committed live and replay checkpoints independent within a worker.
/// The control belongs to one source and database for its lifetime.
pub fn with_parser_replay<T>(version: u32, work: impl FnOnce() -> T) -> T {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            PASS.with(|pass| {
                if let Some(pass) = pass.borrow_mut().as_mut() {
                    pass.parser_replay = false;
                }
            });
        }
    }
    PASS.with(|pass| {
        if let Some(pass) = pass.borrow_mut().as_mut() {
            pass.parser_replay = true;
            if let Ok(mut checkpoints) = pass.control.0.claude_checkpoints.lock() {
                if checkpoints.replay_version != Some(version) {
                    checkpoints.replay.clear();
                    checkpoints.replay_version = Some(version);
                }
            }
        }
    });
    let _restore = Restore;
    work()
}

fn claude_checkpoints<T>(
    use_entries: impl FnOnce(&mut HashMap<PathBuf, Revision>) -> T,
) -> Option<T> {
    PASS.with(|pass| {
        let pass = pass.borrow();
        let pass = pass.as_ref()?;
        let mut entries = pass.control.0.claude_checkpoints.lock().ok()?;
        Some(use_entries(if pass.parser_replay {
            &mut entries.replay
        } else {
            &mut entries.live
        }))
    })
}

pub(crate) fn claude_checkpoint_matches(path: &Path, revision: Revision) -> bool {
    claude_checkpoints(|entries| {
        if entries.get(path) == Some(&revision) {
            return true;
        }
        entries.remove(path);
        false
    })
    .unwrap_or_default()
}

pub(crate) fn remember_claude_checkpoint(path: &Path, revision: Revision) {
    claude_checkpoints(|entries| {
        if entries.len() < CHECKPOINT_LIMIT {
            entries.insert(path.to_owned(), revision);
        }
    });
}

pub fn clear_parser_replay_checkpoints() {
    if let Some(control) = ReadControl::current() {
        if let Ok(mut checkpoints) = control.0.claude_checkpoints.lock() {
            checkpoints.replay = HashMap::new();
            checkpoints.replay_version = None;
        }
    }
}

pub(crate) struct Registration(ReadControl);

impl Drop for Registration {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0 .0.active.lock() {
            *active = None;
        }
    }
}

pub fn cancelled() -> bool {
    PASS.with(|pass| {
        pass.borrow()
            .as_ref()
            .is_some_and(|pass| pass.paused || pass.control.cancelled())
    })
}

/// A watchdog or shutdown asked the worker to stop.
pub fn external_interrupt_requested() -> bool {
    ReadControl::current().is_some_and(|control| control.cancelled())
}

pub(crate) fn retry_at(at: Instant) {
    PASS.with(|pass| {
        if let Some(Pass { outcome, .. }) = pass.borrow_mut().as_mut() {
            outcome.retry_at = Some(outcome.retry_at.map_or(at, |old| old.min(at)));
        }
    });
}

pub(crate) fn antigravity_retry<T>(work: impl FnOnce() -> T) -> (T, Option<Instant>, bool) {
    let take = || {
        PASS.with(|pass| {
            pass.borrow_mut().as_mut().map_or((None, false), |pass| {
                (
                    pass.outcome.retry_at.take(),
                    std::mem::take(&mut pass.outcome.budget_exceeded),
                )
            })
        })
    };
    let (previous, was_over_budget) = take();
    let result = work();
    let (due, over_budget) = take();
    if let Some(time) = previous {
        retry_at(time);
    }
    if was_over_budget || over_budget {
        PASS.with(|pass| {
            if let Some(pass) = pass.borrow_mut().as_mut() {
                pass.outcome.budget_exceeded = true;
            }
        });
    }
    (result, due, over_budget)
}

pub(crate) fn is_parser_replay() -> bool {
    PASS.with(|pass| {
        pass.borrow()
            .as_ref()
            .is_some_and(|pass| pass.parser_replay)
    })
}

pub(crate) fn budget_exceeded() {
    PASS.with(|pass| {
        if let Some(Pass { outcome, .. }) = pass.borrow_mut().as_mut() {
            outcome.budget_exceeded = true;
        }
    });
    retry_at(Instant::now() + READ_INTERVAL);
}

pub(crate) fn admit(path: &Path, revision: Change) -> bool {
    admit_with_interval(path, revision, READ_INTERVAL)
}

pub(crate) fn admit_large_document(path: &Path, revision: Revision) -> bool {
    admit_with_interval(path, Change(revision, None), LARGE_DOCUMENT_INTERVAL)
}

fn admit_with_interval(path: &Path, revision: Change, interval: Duration) -> bool {
    if cancelled() {
        return false;
    }
    let due = PASS.with(|pass| {
        let mut pass = pass.borrow_mut();
        let pass = pass.as_mut()?;
        let admitted = if interval == LARGE_DOCUMENT_INTERVAL {
            &mut pass.admitted_documents
        } else {
            &mut pass.admitted
        };
        if admitted.contains(path) {
            return None;
        }
        if pass.parser_replay || super::scoped_replay() {
            // A replay is paced by its CPU budget and visits a file once per pass. The live
            // throttle would defer a file that keeps growing in every pass, so a replay with
            // two active sessions could never finish, and a replay read would postpone the
            // live read of the same file. New lines are the live parser's either way.
            admitted.insert(path.to_owned());
            return None;
        }
        let due = pass.control.admit(path, revision, Instant::now(), interval);
        if due.is_none() {
            admitted.insert(path.to_owned());
        }
        due
    });
    if let Some(due) = due {
        retry_at(due);
        return false;
    }
    true
}

pub(crate) fn oversized_records(path: &Path, records: usize, skipped: usize) {
    if records == 0 {
        return;
    }
    PASS.with(|pass| {
        if let Some(pass) = pass.borrow_mut().as_mut() {
            pass.outcome.oversized_records += records;
            pass.outcome.skipped_records += skipped;
            if pass
                .control
                .0
                .reported_records
                .lock()
                .is_ok_and(|mut paths| {
                    paths.len() < CHECKPOINT_LIMIT && paths.insert(path.to_owned())
                })
            {
                pass.outcome.oversized_record_files += 1;
            }
        }
    });
}

pub(crate) fn oversized_document(path: &Path) {
    PASS.with(|pass| {
        if let Some(pass) = pass.borrow_mut().as_mut() {
            if pass
                .control
                .0
                .reported_documents
                .lock()
                .is_ok_and(|mut paths| {
                    paths.len() < CHECKPOINT_LIMIT && paths.insert(path.to_owned())
                })
            {
                pass.outcome.oversized_documents += 1;
            }
        }
    });
}

/// Timing replay must wait for every deferred input before promoting cursors.
pub fn has_deferred_reads() -> bool {
    PASS.with(|pass| {
        pass.borrow().as_ref().is_some_and(|pass| {
            pass.outcome.retry_at.is_some() || pass.paused || pass.control.cancelled()
        })
    })
}

/// Ask the worker to schedule another pass without interrupting current work.
pub fn defer_read_pass(delay: Duration) {
    retry_at(Instant::now() + delay);
}

/// Stop at the next collector checkpoint, leaving committed cursors resumable.
pub fn pause_current_read_pass() {
    PASS.with(|pass| {
        if let Some(pass) = pass.borrow_mut().as_mut() {
            pass.paused = true;
        }
    });
}

pub(crate) fn check(deadline: Instant) -> std::io::Result<()> {
    if cancelled() || Instant::now() >= deadline {
        budget_exceeded();
        return Err(std::io::Error::other("collector read budget exceeded"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuous_changes_and_trailing_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture");
        std::fs::write(&path, b"").unwrap();
        let mut revision = Revision::read(&path).unwrap();
        let control = ReadControl::default();
        let start = Instant::now();
        let mut reads = 0;
        for index in 0..100 {
            revision.len = index;
            if control
                .admit(
                    &path,
                    Change(revision, None),
                    start + Duration::from_millis(index * 100),
                    READ_INTERVAL,
                )
                .is_none()
            {
                reads += 1;
            }
        }
        assert_eq!(reads, 1);
        assert!(control
            .admit(
                &path,
                Change(revision, None),
                start + Duration::from_secs(12),
                READ_INTERVAL,
            )
            .is_none());
    }

    #[test]
    fn large_documents_are_throttled_for_five_minutes_with_a_trailing_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture");
        std::fs::write(&path, b"").unwrap();
        let mut revision = Revision::read(&path).unwrap();
        let control = ReadControl::default();
        let start = Instant::now();
        let mut reads = 0;
        for index in 0..3000 {
            revision.len = index;
            if control
                .admit(
                    &path,
                    Change(revision, None),
                    start + Duration::from_millis(index * 100),
                    LARGE_DOCUMENT_INTERVAL,
                )
                .is_none()
            {
                reads += 1;
            }
        }
        assert_eq!(reads, 1);
        revision.len += 1;
        assert!(control
            .admit(
                &path,
                Change(revision, None),
                start + LARGE_DOCUMENT_INTERVAL,
                LARGE_DOCUMENT_INTERVAL
            )
            .is_none());
        revision.len += 1;
        assert!(control
            .admit(
                &path,
                Change(revision, None),
                start + LARGE_DOCUMENT_INTERVAL + Duration::from_secs(1),
                LARGE_DOCUMENT_INTERVAL
            )
            .is_some());
        assert!(control
            .admit(
                &path,
                Change(revision, None),
                start + LARGE_DOCUMENT_INTERVAL + Duration::from_secs(3),
                LARGE_DOCUMENT_INTERVAL
            )
            .is_none());
    }
}
