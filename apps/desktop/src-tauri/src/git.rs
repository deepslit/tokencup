use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};
use tokencup_insights::git::GitCache;
use tokencup_model::{GitProject, GitRepoStatus, UsageUpdated};
use tokencup_store::git::{ProjectSource, ReadError, Reader};
use tokencup_store::{Store, StoreResult};

use crate::state::{now_ms, AppState, USAGE_UPDATED};

const READ_INTERVAL: Duration = Duration::from_secs(10 * 60);
const BETWEEN_REPOS: Duration = Duration::from_millis(100);

pub struct GitRuntime {
    pub cache: GitCache,
    schedule: Mutex<Schedule>,
    wake: SyncSender<()>,
}

#[derive(Default)]
struct Schedule {
    visible: bool,
    stopped: bool,
    sequence: u64,
    projects: BTreeMap<String, Project>,
    repos: HashMap<String, Attempt>,
    next_read: Option<Instant>,
}

struct Project {
    generation: u64,
    pending: Option<bool>,
    repo: Option<String>,
    active: bool,
    failure: Option<(GitRepoStatus, String)>,
}

struct Attempt {
    started: Instant,
    failed: Option<(GitRepoStatus, String)>,
}

struct Work {
    id: String,
    generation: u64,
    explicit: bool,
}

impl Schedule {
    fn configure(&mut self, enabled: &[String], explicit: bool) {
        self.projects.retain(|id, _| enabled.contains(id));
        for id in enabled {
            if let Some(project) = self.projects.get_mut(id) {
                if project.failure.take().is_some() {
                    project.pending = Some(explicit);
                }
            } else {
                self.sequence = self.sequence.wrapping_add(1);
                self.projects.insert(
                    id.clone(),
                    Project {
                        generation: self.sequence,
                        pending: Some(explicit),
                        repo: None,
                        active: false,
                        failure: None,
                    },
                );
            }
        }
        if explicit {
            // Settings can requeue failures. Keep their original cooldown.
            self.repos
                .retain(|_, attempt| attempt.started.elapsed() < READ_INTERVAL);
            for attempt in self.repos.values_mut() {
                attempt.failed = None;
            }
        }
    }

    fn allowed(&self, work: &Work) -> bool {
        !self.stopped
            && (work.explicit || self.visible)
            && self
                .projects
                .get(&work.id)
                .is_some_and(|project| project.generation == work.generation)
    }

    fn take(&mut self, now: Instant) -> (Option<Work>, Option<Instant>) {
        let mut next = None;
        for (id, project) in &mut self.projects {
            let Some(explicit) = project.pending.filter(|explicit| *explicit || self.visible)
            else {
                continue;
            };
            let due = project
                .repo
                .as_ref()
                .and_then(|repo| self.repos.get(repo))
                .map(|attempt| attempt.started + READ_INTERVAL)
                .into_iter()
                .chain(self.next_read)
                .max();
            if let Some(due) = due.filter(|due| *due > now) {
                next = Some(next.map_or(due, |old: Instant| old.min(due)));
                continue;
            }
            project.pending = None;
            project.active = true;
            return (
                Some(Work {
                    id: id.clone(),
                    generation: project.generation,
                    explicit,
                }),
                None,
            );
        }
        (None, next)
    }
}

impl GitRuntime {
    pub fn new(
        store: &Store,
        enabled: &[String],
        now_ms: i64,
    ) -> StoreResult<(Self, Receiver<()>)> {
        let (wake, receiver) = mpsc::sync_channel(1);
        let mut schedule = Schedule::default();
        schedule.configure(enabled, false);
        for (id, project) in &mut schedule.projects {
            let Some(repo) = store.git_source(id)?.and_then(|source| source.repo) else {
                continue;
            };
            project.pending = None;
            project.repo = Some(repo.clone());
            if let Some(last_read_ms) = store.git_repo_read_at(&repo)? {
                let elapsed =
                    Duration::from_millis(now_ms.saturating_sub(last_read_ms).max(0) as u64);
                if elapsed < READ_INTERVAL {
                    let now = Instant::now();
                    schedule.repos.insert(
                        repo,
                        Attempt {
                            started: now.checked_sub(elapsed).unwrap_or(now),
                            failed: None,
                        },
                    );
                }
            }
        }
        Ok((
            Self {
                cache: GitCache::default(),
                schedule: Mutex::new(schedule),
                wake,
            },
            receiver,
        ))
    }

    pub fn configure(&self, enabled: &[String]) {
        if let Ok(mut schedule) = self.schedule.lock() {
            schedule.configure(enabled, true);
        }
        self.cache.invalidate();
        let _ = self.wake.try_send(());
    }

    pub(crate) fn set_visible(&self, visible: bool) {
        if let Ok(mut schedule) = self.schedule.lock() {
            schedule.visible = visible;
            if !schedule.projects.is_empty() {
                let _ = self.wake.try_send(());
            }
        }
    }

    pub fn enabled(&self) -> bool {
        self.schedule
            .lock()
            .is_ok_and(|schedule| !schedule.projects.is_empty())
    }

    pub fn request(&self, ids: Option<&[String]>, explicit: bool) {
        let Ok(mut schedule) = self.schedule.lock() else {
            return;
        };
        let mut changed = false;
        for (id, project) in &mut schedule.projects {
            if project.failure.is_none()
                && !(explicit && project.active)
                && ids.is_none_or(|ids| ids.contains(id))
            {
                let pending = Some(explicit || project.pending.unwrap_or(false));
                changed |= pending != project.pending;
                project.pending = pending;
            }
        }
        if changed {
            let _ = self.wake.try_send(());
        }
    }

    pub fn statuses(&self, projects: &mut [GitProject]) {
        if let Ok(schedule) = self.schedule.lock() {
            for dto in projects.iter_mut().filter(|project| project.enabled) {
                if let Some(project) = schedule.projects.get(&dto.project_id) {
                    if let Some((status, note)) = &project.failure {
                        dto.status = *status;
                        dto.note = Some(note.clone());
                    } else if project.active && dto.last_read_ms.is_none() {
                        dto.status = GitRepoStatus::Reading;
                    }
                }
            }
        }
    }

    pub fn shutdown(&self) {
        if let Ok(mut schedule) = self.schedule.lock() {
            schedule.stopped = true;
        }
        let _ = self.wake.try_send(());
    }
}

pub fn run(app: AppHandle, wake: Receiver<()>) {
    let state = app.state::<AppState>();
    loop {
        let (work, deadline) = match state.git.schedule.lock() {
            Ok(mut schedule) if !schedule.stopped => schedule.take(Instant::now()),
            _ => return,
        };
        if let Some(work) = work {
            let mut repo = None;
            let result = refresh(&state, &work, &mut repo);
            if let Ok(mut schedule) = state.git.schedule.lock() {
                schedule.next_read = Some(Instant::now() + BETWEEN_REPOS);
                if let Some(project) = schedule
                    .projects
                    .get_mut(&work.id)
                    .filter(|project| project.generation == work.generation)
                {
                    project.active = false;
                    project.repo = repo;
                    match &result {
                        Err(ReadError::Paused) => {
                            project.pending =
                                Some(work.explicit || project.pending.unwrap_or(false));
                        }
                        Err(error) => {
                            project.failure = Some((error.status(), error.to_string()));
                            project.pending = None;
                        }
                        _ => {}
                    }
                }
            }
            if matches!(result, Ok(true)) {
                state.git.cache.invalidate();
            }
            if !matches!(result, Ok(false) | Err(ReadError::Paused)) {
                let _ = app.emit(
                    USAGE_UPDATED,
                    UsageUpdated {
                        ts_ms: now_ms(),
                        new_events: 0,
                        harnesses: Vec::new(),
                    },
                );
            }
        } else if let Some(deadline) = deadline {
            if wake.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                == Err(RecvTimeoutError::Disconnected)
            {
                return;
            }
        } else if wake.recv().is_err() {
            return;
        }
    }
}

fn refresh(
    state: &AppState,
    work: &Work,
    repo_out: &mut Option<String>,
) -> Result<bool, ReadError> {
    let reader = Store::open_pooled_reader(&state.db).map_err(|_| ReadError::Failed)?;
    let source = reader
        .git_source(&work.id)
        .map_err(|_| ReadError::Failed)?
        .ok_or(ReadError::NotARepo)?;
    let gate = |operation: &mut dyn FnMut()| {
        let Ok(schedule) = state.git.schedule.lock() else {
            return false;
        };
        if !schedule.allowed(work) {
            return false;
        }
        operation();
        true
    };
    let enabled = [work.id.clone()];
    let git = Reader::for_project(Path::new(&source.root), &work.id, &enabled, &gate)
        .ok_or(ReadError::Paused)?;
    let repo = match &source.repo {
        Some(repo) => repo.clone(),
        None => git.probe()?,
    };
    *repo_out = Some(repo.clone());
    {
        let mut schedule = state.git.schedule.lock().map_err(|_| ReadError::Failed)?;
        if !schedule.allowed(work) {
            return Err(ReadError::Paused);
        }
        if let Some(attempt) = schedule
            .repos
            .get(&repo)
            .filter(|attempt| attempt.started.elapsed() < READ_INTERVAL)
        {
            if let Some((status, _)) = attempt.failed {
                return Err(match status {
                    GitRepoStatus::NoGit => ReadError::NoGit,
                    GitRepoStatus::NotARepo => ReadError::NotARepo,
                    _ => ReadError::Failed,
                });
            }
            drop(schedule);
            if reader
                .git_repo_read_at(&repo)
                .map_err(|_| ReadError::Failed)?
                .is_none()
            {
                // Its last project was disabled, so there is no history to
                // share. Leave the new backfill queued until the cooldown ends.
                return Err(ReadError::Paused);
            }
            return attach(state, work, &source, &repo, None);
        }
        schedule.repos.insert(
            repo.clone(),
            Attempt {
                started: Instant::now(),
                failed: None,
            },
        );
    }
    let result = reader
        .read_git_refresh(&git, &repo, now_ms())
        .and_then(|update| attach(state, work, &source, &repo, Some(&update)));
    if let Err(error) = &result {
        if !matches!(error, ReadError::Paused) {
            if let Ok(mut schedule) = state.git.schedule.lock() {
                if let Some(attempt) = schedule.repos.get_mut(&repo) {
                    attempt.failed = Some((error.status(), error.to_string()));
                }
            }
        }
    }
    result
}

fn attach(
    state: &AppState,
    work: &Work,
    source: &ProjectSource,
    repo: &str,
    update: Option<&tokencup_store::git::Refresh>,
) -> Result<bool, ReadError> {
    let mut writer = state.lock_writer().map_err(|_| ReadError::Failed)?;
    if !state
        .git
        .schedule
        .lock()
        .is_ok_and(|schedule| schedule.allowed(work))
    {
        return Err(ReadError::Paused);
    }
    writer
        .save_git_refresh(source, repo, now_ms(), update)
        .map_err(|_| ReadError::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_work_is_dispatched_with_git_off_or_while_hidden() {
        let db = Store::open_in_memory().unwrap();
        let (runtime, _) = GitRuntime::new(&db, &[], 0).unwrap();
        runtime.request(None, true);
        let mut schedule = runtime.schedule.lock().unwrap();
        let now = Instant::now();
        assert!(schedule.take(now).0.is_none());
        schedule.configure(&["fixture".into()], false);
        assert!(schedule.take(now).0.is_none());
        schedule.visible = true;
        let work = schedule.take(now).0.unwrap();
        assert!(schedule.allowed(&work));
        schedule.visible = false;
        assert!(!schedule.allowed(&work));
        schedule.configure(&[], true);
        assert!(schedule.take(now).0.is_none());
    }

    #[test]
    fn pending_work_waits_for_its_repo_and_failures_wait_for_settings() {
        let mut schedule = Schedule::default();
        schedule.configure(&["fixture".into()], true);
        let now = Instant::now();
        let project = schedule.projects.get_mut("fixture").unwrap();
        project.repo = Some("repo".into());
        schedule.repos.insert(
            "repo".into(),
            Attempt {
                started: now,
                failed: None,
            },
        );
        let (work, due) = schedule.take(now);
        assert!(work.is_none());
        assert_eq!(due, Some(now + READ_INTERVAL));
        let work = schedule.take(now + READ_INTERVAL).0.unwrap();
        assert!(schedule.allowed(&work)); // Explicit requests may run while hidden.
        let project = schedule.projects.get_mut("fixture").unwrap();
        project.failure = Some((GitRepoStatus::NoGit, "Git was not found".into()));
        assert!(schedule.take(now + READ_INTERVAL).0.is_none());
        schedule.configure(&["fixture".into()], true);
        assert!(schedule.take(now + READ_INTERVAL).0.is_some());
    }
}
