use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use tokencup_collector::codex::CodexSource;
use tokencup_collector::common::{ReadControl, ReadOutcome};
use tokencup_collector::remote::RemoteSource;
use tokencup_collector::replay_versions;
use tokencup_collector::{antigravity, claude::ClaudeSource};
use tokencup_model::{Harness, LiveSession, SyncStats, UsageSource};
use tokencup_store::quota_share::thread_cpu_time;
use tokencup_store::{ReplayJob, ReplayReport, Store, SyncStorage};

mod quota_share;
mod replay_gate;
mod startup;
use replay_gate::ReplayGate;

const REPLAY_RECHECK: Duration = Duration::from_secs(3);
const REPLAY_YIELD: Duration = Duration::from_millis(500);
// Coalesce appends while keeping explicit and recovery scans immediate. With several
// sessions running, one write and one refresh of the page cover all of them.
const CODEX_WATCH_CORE_DIVISOR: u32 = 128;
const CODEX_WATCH_MAX_DELAY: Duration = Duration::from_secs(3);
const BUSY_WATCH_INTERVAL: Duration = Duration::from_secs(5);
const ACTIVE_SESSION_MS: i64 = 60_000;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Whether two or more sessions were written to within the last minute. The state of a session
/// doesn't matter: short turns that end and start again cost as much as one long turn.
fn several_active(sessions: &[LiveSession], harness: Harness, now: i64) -> bool {
    sessions
        .iter()
        .filter(|session| {
            session.harness == harness
                && session.last_event_ms.saturating_add(ACTIVE_SESSION_MS) > now
        })
        .nth(1)
        .is_some()
}

const SOURCE_HEALTH: &str = "sync://health";

/// The pace of a parser-upgrade replay, as a core divisor. A replay keeps running while
/// no window is visible, at the slowest pace, so it finishes for people who keep Tokencup
/// in the tray (docs/design/UPGRADE-REPLAY.md, rule 6). The gate's pauses still apply.
/// This is the only background work that runs while hidden.
fn replay_pace(gate: Option<u32>, visible: bool) -> Option<u32> {
    if visible {
        gate
    } else {
        gate.map(|_| replay_gate::BUSY_DIVISOR)
    }
}

/// The harness whose replay runs next: among those ready and due, the one that waited
/// longest since its last turn. Otherwise the earliest time one asked to run again, or
/// `None` when a due replay only waits for its harness's live pass.
fn next_replay(
    candidates: impl Iterator<Item = (Harness, bool, Option<Instant>, Option<Instant>)>,
    now: Instant,
) -> Result<Harness, Option<Instant>> {
    let mut next = None;
    let mut earliest: Option<Instant> = None;
    let mut due_but_busy = false;
    for (harness, ready, replay_at, replayed_at) in candidates {
        match replay_at.filter(|at| *at > now) {
            Some(at) => earliest = Some(earliest.map_or(at, |old| old.min(at))),
            None if !ready => due_but_busy = true,
            None if next.is_none_or(|(_, last)| replayed_at < last) => {
                next = Some((harness, replayed_at));
            }
            None => {}
        }
    }
    next.map(|(harness, _)| harness)
        .ok_or(earliest.filter(|_| !due_but_busy))
}

#[cfg(all(test, windows))]
use super::real_cpu_bench::{collection_stage, CollectionStage};
use super::watchdog::{SourcePhase, Watchdog, PASS_LIMIT};
use super::{
    finish_source_sync, live_sessions, quota, sync_source, AppState, Request, SyncWriter,
    UsageChanges,
};

const STORAGE_RETRY: Duration = Duration::from_secs(5);

#[derive(Clone)]
enum Source {
    Remote(RemoteSource),
    Claude(Arc<ClaudeSource>),
    Other(Arc<dyn UsageSource>),
}

impl Source {
    fn usage(&self) -> &dyn UsageSource {
        match self {
            Self::Remote(source) => source,
            Self::Claude(source) => source.as_ref(),
            Self::Other(source) => source.as_ref(),
        }
    }
}

pub(crate) struct Finished {
    pub(super) cpu: Duration,
    pub(super) started: Instant,
    result: Option<(SyncStats, Option<i64>)>,
    replay_jobs: Option<Vec<ReplayJob>>,
    replay: Option<(ReplayJob, Option<ReplayReport>)>,
    collected_at: Instant,
    pub(super) reads: ReadOutcome,
    waits: startup::Waits,
    retry_storage: bool,
    retry_paths: Option<BTreeSet<PathBuf>>,
    projects_changed: bool,
    pub(super) history_changed: bool,
    git_projects: BTreeSet<String>,
    reader: Option<Store>,
}

fn elapsed_cpu(started: Instant, before: Option<Duration>) -> Duration {
    before
        .zip(thread_cpu_time())
        .map_or_else(|| started.elapsed(), |(a, b)| b.saturating_sub(a))
}

struct Collection {
    prepare_replay: bool,
    startup: bool,
}

impl Finished {
    #[cfg(all(test, windows))]
    pub(super) fn usage_changed(&self) -> bool {
        self.stats().is_some_and(|stats| stats.files_changed > 0)
    }

    #[cfg(all(test, windows))]
    pub(super) fn stats(&self) -> Option<&SyncStats> {
        self.result.as_ref().map(|(stats, _)| stats)
    }

    fn collect<R: Runtime>(
        app: &AppHandle<R>,
        input: &Source,
        control: &ReadControl,
        paths: Option<BTreeSet<PathBuf>>,
        phase: &SourcePhase,
        reader: Option<Store>,
        collection: Collection,
    ) -> Self {
        let source = input.usage();
        let _cpu = crate::cpu::measure("collection");
        #[cfg(all(test, windows))]
        let _sample = super::steady_bench::busy::measure("collect");
        let started = Instant::now();
        let cpu_start = thread_cpu_time();
        let state = app.state::<AppState>();
        phase.set("opening local storage");
        let storage = {
            #[cfg(all(test, windows))]
            let _stage = collection_stage(CollectionStage::Reader);
            SyncWriter::for_collection(&state, reader)
        };
        let Ok(mut writer) = storage else {
            return Self {
                cpu: elapsed_cpu(started, cpu_start),
                started,
                result: None,
                replay_jobs: None,
                replay: None,
                collected_at: Instant::now(),
                reads: ReadOutcome::default(),
                waits: startup::Waits::default(),
                retry_storage: true,
                retry_paths: paths,
                projects_changed: false,
                history_changed: false,
                git_projects: BTreeSet::new(),
                reader: None,
            };
        };
        let harness = source.harness();
        writer.harness = Some(harness);
        writer.startup_scan = collection.startup;
        if harness == Harness::Antigravity && collection.prepare_replay {
            phase.set("cleaning up old usage snapshots");
            antigravity::cleanup_snapshots(&state.db.with_file_name("antigravity-snapshots"));
        }
        phase.set("checking parser and cursor state");
        let replay_jobs = if collection.prepare_replay && !matches!(input, Source::Remote(_)) {
            #[cfg(all(test, windows))]
            let _stage = collection_stage(CollectionStage::Parser);
            tokencup_store::prepare_replays(&mut writer, harness, replay_versions(harness)).ok()
        } else {
            None
        };
        phase.set("reading and committing usage");
        #[cfg(all(test, windows))]
        let _stage = collection_stage(CollectionStage::Ingest);
        let prepare = started.elapsed();
        let (result, reads) = control.run(|| {
            if let Source::Remote(remote) = input {
                return sync_source(remote, &mut writer);
            }
            let remote = RemoteSource::new(&state.db, harness);
            let extra = if remote.present() {
                Some(tokencup_store::sync_live_source(&mut writer, &remote)?)
            } else {
                None
            };
            let mut stats = match (input, paths.as_ref()) {
                (_, Some(paths)) if harness == Harness::Claude => {
                    if let Some(root) = source.watch_roots().pop() {
                        let changed = ClaudeSource::changed_transcripts(root, paths.clone());
                        tokencup_store::sync_indexed_claude(&mut writer, &changed)?
                    } else {
                        tokencup_store::sync_live_source(&mut writer, source)?
                    }
                }
                (Source::Claude(claude), None) => {
                    tokencup_store::sync_indexed_claude(&mut writer, claude)?
                }
                (_, Some(paths)) if harness == Harness::Codex => {
                    if let Some(home) = source.watch_roots().first().and_then(|root| root.parent())
                    {
                        tokencup_store::sync_live_source(
                            &mut writer,
                            &CodexSource::changed_rollouts(home, paths.clone()),
                        )?
                    } else {
                        tokencup_store::sync_live_source(&mut writer, source)?
                    }
                }
                _ if harness == Harness::Antigravity => {
                    let directory = state.db.with_file_name("antigravity-snapshots");
                    antigravity::with_watch_paths(
                        paths.clone().unwrap_or_default(),
                        &directory,
                        || tokencup_store::sync_live_source(&mut writer, source),
                    )?
                }
                _ => tokencup_store::sync_live_source(&mut writer, source)?,
            };
            if let Some(extra) = extra {
                stats.files_scanned += extra.files_scanned;
                stats.files_changed += extra.files_changed;
                stats.events_inserted += extra.events_inserted;
                stats.sessions_upserted += extra.sessions_upserted;
                stats.errors.extend(extra.errors);
            }
            finish_source_sync(&mut writer, harness, stats)
        });
        let git_projects = std::mem::take(&mut writer.git_projects);
        let keep_reader = !writer.unavailable && writer.reader().is_autocommit();
        Self {
            cpu: elapsed_cpu(started, cpu_start),
            started,
            result: result.ok(),
            replay_jobs,
            replay: None,
            collected_at: Instant::now(),
            reads,
            waits: startup::Waits {
                prepare,
                lock: writer.lock_wait,
                pacing: writer.write_pacing,
            },
            retry_storage: writer.unavailable,
            retry_paths: if harness != Harness::Antigravity || writer.unavailable {
                paths
            } else {
                None
            },
            projects_changed: writer.projects_changed,
            history_changed: writer.history_changed,
            git_projects,
            reader: keep_reader.then(|| writer.into_reader()),
        }
    }

    fn replay(
        state: &AppState,
        source: &dyn UsageSource,
        control: &ReadControl,
        job: ReplayJob,
        core_divisor: u32,
    ) -> Self {
        let _cpu = crate::cpu::measure("parser_replay");
        let started = Instant::now();
        let cpu_start = thread_cpu_time();
        let mut history_changed = false;
        let (report, reads) = control.run(|| {
            let mut writer = SyncWriter::open(state).ok()?;
            writer.replay_core_divisor = core_divisor;
            let mut replay = || tokencup_store::run_replay(&mut writer, source, job);
            let result = if source.harness() == Harness::Antigravity {
                let directory = state.db.with_file_name("antigravity-snapshots");
                antigravity::with_watch_paths(BTreeSet::new(), &directory, replay).ok()
            } else {
                replay().ok()
            };
            history_changed = writer.history_changed;
            result
        });
        Self {
            cpu: elapsed_cpu(started, cpu_start),
            started,
            result: None,
            replay_jobs: None,
            replay: Some((job, report)),
            collected_at: Instant::now(),
            reads,
            waits: startup::Waits::default(),
            retry_storage: false,
            retry_paths: None,
            projects_changed: false,
            history_changed,
            git_projects: BTreeSet::new(),
            reader: None,
        }
    }
}

struct Running {
    replay_thread: Option<thread::Thread>,
    watched: bool,
    deadline: Instant,
    warned: bool,
    phase: SourcePhase,
    dispatched: Instant,
}

impl Running {
    fn is_replay(&self) -> bool {
        self.replay_thread.is_some()
    }

    fn interrupt(&self, control: &ReadControl) {
        control.interrupt();
        if let Some(thread) = &self.replay_thread {
            thread.unpark();
        }
    }

    fn expire(&mut self, now: Instant, control: &ReadControl) -> bool {
        if self.warned || now < self.deadline {
            return false;
        }
        self.warned = true;
        self.interrupt(control);
        true
    }
}

#[derive(Default)]
struct Worker {
    source: Option<Source>,
    control: ReadControl,
    running: Option<Running>,
    next: Option<Instant>,
    next_transcripts: Option<BTreeSet<PathBuf>>,
    next_antigravity: BTreeSet<PathBuf>,
    next_watched: bool,
    watch_at: Option<Instant>,
    read_budget_logged: bool,
    replays: Vec<ReplayJob>,
    replays_checked: bool,
    /// When this harness's replay asked to run again. Each harness keeps its own, so a
    /// replay waiting on a busy input never holds back another harness's replay.
    replay_at: Option<Instant>,
    /// Last replay launch, to take turns between harnesses.
    replayed_at: Option<Instant>,
    reader: Option<Store>,
}

impl Worker {
    fn interrupt_replay(&self) {
        if let Some(active) = self.running.as_ref().filter(|active| active.is_replay()) {
            active.interrupt(&self.control);
        }
    }

    fn queue(&mut self, at: Instant) {
        self.next = Some(self.next.map_or(at, |old| old.min(at)));
        self.next_transcripts = None;
        self.next_watched = false;
    }

    fn queue_watch(&mut self, at: Instant, paths: Option<&BTreeSet<PathBuf>>) {
        if self.next.is_none_or(|queued| at < queued) {
            self.next_watched = true;
        }
        self.queue_transcripts(at, paths);
    }

    fn due(&self) -> Option<Instant> {
        self.next.map(|next| {
            if self.next_watched {
                next.max(self.watch_at.unwrap_or(next))
            } else {
                next
            }
        })
    }

    fn queue_transcripts(&mut self, at: Instant, paths: Option<&BTreeSet<PathBuf>>) {
        if self.next.is_none() || paths.is_none() {
            self.next_transcripts = paths.cloned();
        } else if let (Some(queued), Some(paths)) = (&mut self.next_transcripts, paths) {
            queued.extend(paths.iter().cloned());
            if queued.len() > super::watcher::PATH_LIMIT {
                self.next_transcripts = None;
            }
        }
        self.next = Some(self.next.map_or(at, |old| old.min(at)));
    }

    fn queue_antigravity(&mut self, at: Instant, paths: &BTreeSet<PathBuf>) {
        self.queue(at);
        self.next_antigravity.extend(paths.iter().cloned());
    }

    fn launch<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        now: Instant,
        startup: bool,
        watchdog: &Watchdog,
    ) {
        if self.running.is_some() || self.due().is_none_or(|at| at > now) {
            return;
        }
        self.next = None;
        let watched = std::mem::take(&mut self.next_watched);
        let Some(source) = self.source.clone() else {
            return;
        };
        let harness = source.usage().harness();
        let paths = match harness {
            Harness::Antigravity => Some(std::mem::take(&mut self.next_antigravity)),
            _ => self.next_transcripts.take(),
        };
        let app = app.clone();
        let control = self.control.clone();
        let reader = self.reader.take();
        let prepare_replay = !self.replays_checked;
        let dispatched = Instant::now();
        control.reset_interrupt();
        let phase = watchdog.dispatch_source(harness, now);
        let worker_phase = phase.clone();
        let worker_watchdog = watchdog.clone();
        let spawned = thread::Builder::new()
            .name(format!("usage-{}", harness.as_str()))
            .spawn(move || {
                // Background priority also throttles directory and WAL I/O.
                // Only the initial Claude catch-up uses normal priority.
                if !(startup && prepare_replay && harness == Harness::Claude) {
                    super::writer::priority::lower_worker_priority();
                }
                let result = Finished::collect(
                    &app,
                    &source,
                    &control,
                    paths,
                    &worker_phase,
                    reader,
                    Collection {
                        prepare_replay,
                        startup,
                    },
                );
                let state = app.state::<AppState>();
                let release_pages = result
                    .result
                    .as_ref()
                    .is_some_and(|(stats, _)| stats.files_changed > 0)
                    && result.started.elapsed() > Duration::from_millis(250);
                worker_watchdog.complete_source(harness);
                let _ = state
                    .sync
                    .send(Request::Finished(harness, Box::new(result)));
                if release_pages {
                    if let Ok(writer) = state.writer.try_lock() {
                        let _ = writer.release_cached_pages();
                    }
                }
            });
        if spawned.is_ok() {
            self.running = Some(Running {
                replay_thread: None,
                watched,
                deadline: now + PASS_LIMIT,
                warned: false,
                phase,
                dispatched,
            });
        } else {
            watchdog.complete_source(harness);
            log::warn!("Could not start usage sync for {}", harness.display_name());
            self.queue(now + STORAGE_RETRY);
        }
    }

    fn launch_replay<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        now: Instant,
        watchdog: &Watchdog,
        core_divisor: u32,
    ) {
        let (Some(source), Some(&job)) = (self.source.clone(), self.replays.first()) else {
            return;
        };
        let harness = source.usage().harness();
        let app = app.clone();
        let control = self.control.clone();
        control.reset_interrupt();
        let phase = watchdog.dispatch_source(harness, now);
        phase.set("replaying parser history");
        let worker_watchdog = watchdog.clone();
        let spawned = thread::Builder::new()
            .name(format!("replay-{}", harness.as_str()))
            .spawn(move || {
                super::writer::priority::lower_worker_priority();
                let state = app.state::<AppState>();
                let finished =
                    Finished::replay(&state, source.usage(), &control, job, core_divisor);
                worker_watchdog.complete_source(harness);
                let _ = state
                    .sync
                    .send(Request::Finished(harness, Box::new(finished)));
            });
        if let Ok(spawned) = spawned {
            self.running = Some(Running {
                replay_thread: Some(spawned.thread().clone()),
                watched: false,
                deadline: now + PASS_LIMIT,
                warned: false,
                phase,
                dispatched: now,
            });
        } else {
            watchdog.complete_source(harness);
        }
    }
}

/// One active invocation per harness. The coordinator never joins a worker.
/// A blocked OS read still owns its slot until it returns.
pub(super) struct Workers {
    sources: BTreeMap<Harness, Worker>,
    watchdog: Watchdog,
    replay_gate: ReplayGate,
    replay_at: Option<Instant>,
    quota_share: quota_share::Work,
    startup: Option<startup::Startup>,
    #[cfg(all(test, windows))]
    pub(super) unpaced_watch: bool,
}

impl Workers {
    pub(super) fn new(watchdog: Watchdog) -> Self {
        Self {
            sources: BTreeMap::new(),
            watchdog,
            replay_gate: ReplayGate::default(),
            replay_at: None,
            quota_share: quota_share::Work::default(),
            startup: None,
            #[cfg(all(test, windows))]
            unpaced_watch: false,
        }
    }

    pub(super) fn update(
        &mut self,
        state: &AppState,
        sources: &[Arc<dyn UsageSource>],
        claude: Option<&Arc<ClaudeSource>>,
    ) {
        let remote: BTreeSet<_> = Harness::ALL
            .into_iter()
            .filter(|&h| h != Harness::Unknown && RemoteSource::new(&state.db, h).present())
            .collect();
        for (&harness, worker) in &mut self.sources {
            if !sources.iter().any(|source| source.harness() == harness)
                && !remote.contains(&harness)
            {
                if let Some(startup) = &mut self.startup {
                    startup.removed(harness);
                }
                worker.source = None;
                worker.next = None;
                worker.next_transcripts = None;
                worker.next_antigravity.clear();
                worker.replays.clear();
                worker.replays_checked = false;
                worker.replay_at = None;
                worker.reader = None;
            }
        }
        for source in sources {
            let worker = self.sources.entry(source.harness()).or_default();
            if worker
                .source
                .as_ref()
                .is_none_or(|old| old.usage().watch_roots() != source.watch_roots())
            {
                worker.source = Some(
                    claude
                        .filter(|_| source.harness() == Harness::Claude)
                        .map_or_else(
                            || Source::Other(source.clone()),
                            |source| Source::Claude(source.clone()),
                        ),
                );
                worker.replays_checked = false;
            }
        }
        for &harness in &remote {
            if !sources.iter().any(|s| s.harness() == harness) {
                let worker = self.sources.entry(harness).or_default();
                worker.source = Some(Source::Remote(RemoteSource::new(&state.db, harness)));
                worker.replays.clear();
                worker.replays_checked = true;
            }
        }
        let present: BTreeSet<_> = sources
            .iter()
            .filter(|source| tokencup_collector::is_present(source.as_ref()))
            .map(|source| source.harness())
            .chain(remote)
            .collect();
        if let Ok(mut status) = state.status.lock() {
            for item in &mut status.sources {
                item.detected = present.contains(&item.harness);
            }
        }
    }

    pub(super) fn request<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        affected: Option<&BTreeSet<Harness>>,
        claude: Option<&BTreeSet<PathBuf>>,
        startup: bool,
    ) {
        self.request_with_paths(app, affected, claude, None, None, startup);
    }

    pub(super) fn request_with_paths<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        affected: Option<&BTreeSet<Harness>>,
        claude: Option<&BTreeSet<PathBuf>>,
        codex: Option<&BTreeSet<PathBuf>>,
        antigravity: Option<&BTreeSet<PathBuf>>,
        startup: bool,
    ) {
        let now = Instant::now();
        let state = app.state::<AppState>();
        if startup {
            self.startup = Some(startup::Startup::new(state.startup_started, now));
        }
        #[cfg(all(test, windows))]
        let coalesce = !self.unpaced_watch;
        #[cfg(not(all(test, windows)))]
        let coalesce = true;
        for (&harness, worker) in &mut self.sources {
            if worker.source.is_some() && affected.is_none_or(|set| set.contains(&harness)) {
                if let Some(paths) = antigravity.filter(|_| harness == Harness::Antigravity) {
                    worker.queue_antigravity(now, paths);
                } else if let Some(paths) =
                    claude.filter(|_| harness == Harness::Claude && affected.is_some())
                {
                    if coalesce {
                        worker.queue_watch(now, Some(paths));
                    } else {
                        worker.queue_transcripts(now, Some(paths));
                    }
                } else if coalesce && harness == Harness::Codex && affected.is_some() {
                    worker.queue_watch(now, codex);
                } else {
                    worker.queue(now);
                }
                if worker.due().is_some_and(|due| due <= now) {
                    worker.interrupt_replay();
                }
                if let Some(work) = self.startup.as_mut().filter(|_| startup) {
                    work.add(harness, worker.source.as_ref().map(Source::usage));
                }
                let startup = self
                    .startup
                    .as_ref()
                    .is_some_and(|work| work.tracks(harness));
                worker.launch(app, now, startup, &self.watchdog);
            }
        }
        self.log_startup_if_ready(app, &state);
        self.update_syncing(&state);
        if affected.is_none() {
            let _ = state.quota.send(quota::Request::Offline);
        }
    }

    pub(super) fn advance<R: Runtime>(&mut self, app: &AppHandle<R>, now: Instant) {
        let _cpu = crate::cpu::measure("sync");
        let state = app.state::<AppState>();
        let mut health_changed = false;
        for (&harness, worker) in &mut self.sources {
            if !state.is_usage_visible() {
                worker.reader = None;
            }
            if worker.due().is_some_and(|due| due <= now) {
                // Other harnesses have their own worker slot. Their watcher
                // batches must not keep restarting a paced replay.
                worker.interrupt_replay();
            }
            if let Some(active) = &mut worker.running {
                if active.expire(now, &worker.control) && !active.is_replay() {
                    log::warn!(
                        "Usage sync exceeded its budget for {} during {}",
                        harness.display_name(),
                        active.phase.current()
                    );
                    if let Ok(mut status) = state.status.lock() {
                        if let Some(item) = status
                            .sources
                            .iter_mut()
                            .find(|item| item.harness == harness)
                        {
                            let timeout = "Usage sync exceeded its time budget";
                            health_changed |= item.last_error.as_deref() != Some(timeout);
                            item.last_error = Some(timeout.into());
                        }
                    }
                }
            } else {
                let startup = self
                    .startup
                    .as_ref()
                    .is_some_and(|work| work.tracks(harness));
                worker.launch(app, now, startup, &self.watchdog);
            }
        }
        let ingesting = self.sources.values().any(|worker| {
            worker
                .running
                .as_ref()
                .is_some_and(|active| !active.is_replay())
                || worker.due().is_some_and(|at| at <= now)
        });
        self.quota_share
            .advance(app, &state, now, ingesting, &mut self.replay_gate);
        self.advance_replay(app, &state, now, ingesting);
        self.update_syncing(&state);
        if health_changed && state.is_usage_visible() {
            let _ = app.emit_to("main", SOURCE_HEALTH, ());
        }
    }

    fn advance_replay<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        state: &AppState,
        now: Instant,
        ingesting: bool,
    ) {
        let candidates = || {
            self.sources
                .iter()
                .filter(|(_, worker)| worker.source.is_some() && !worker.replays.is_empty())
        };
        if candidates().next().is_none() {
            self.replay_at = None;
            self.stop_replay();
            return;
        }
        if self.replay_at.is_some_and(|at| now < at) {
            return;
        }
        let divisor = replay_pace(
            self.replay_gate.divisor(state, now, ingesting),
            state.is_usage_visible(),
        );
        if divisor.is_none() {
            self.stop_replay();
        }
        let mut recheck = now + REPLAY_RECHECK;
        if let Some(divisor) = divisor.filter(|_| {
            !self
                .sources
                .values()
                .any(|w| w.running.as_ref().is_some_and(Running::is_replay))
        }) {
            let candidate = next_replay(
                candidates().map(|(harness, worker)| {
                    let ready = worker.running.is_none() && worker.due().is_none_or(|at| at > now);
                    (*harness, ready, worker.replay_at, worker.replayed_at)
                }),
                now,
            );
            match candidate {
                Ok(harness) => {
                    if let Some(worker) = self.sources.get_mut(&harness) {
                        worker.replayed_at = Some(now);
                        worker.launch_replay(app, now, &self.watchdog, divisor);
                    }
                }
                // Sleep until the earliest replay asked to run again.
                Err(Some(due)) => recheck = recheck.max(due),
                Err(None) => {}
            }
        }
        self.replay_at = Some(recheck);
    }

    fn stop_replay(&self) {
        for worker in self.sources.values() {
            worker.interrupt_replay();
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.sources
            .values()
            .filter_map(|worker| match &worker.running {
                Some(active) => (!active.warned).then_some(active.deadline),
                None => worker.due(),
            })
            .chain(self.replay_at)
            .chain(self.quota_share.deadline())
            .min()
    }

    pub(super) fn quota_shares_pending(&mut self) {
        self.quota_share.pending();
    }

    pub(super) fn prices_repriced(&mut self) {
        self.quota_share.prices_repriced();
    }

    fn log_startup_if_ready<R: Runtime>(&mut self, app: &AppHandle<R>, state: &AppState) {
        if let Some(work) = &mut self.startup {
            work.log_summary(app, state);
            if work.is_done() {
                self.startup = None;
            }
        }
    }

    pub(super) fn syncing(&self) -> bool {
        self.sources.values().any(|worker| {
            worker
                .running
                .as_ref()
                .is_some_and(|active| !active.warned && !active.is_replay())
        })
    }

    #[cfg(all(test, windows))]
    pub(super) fn has_usage_work(&self) -> bool {
        self.syncing() || self.sources.values().any(|worker| worker.next.is_some())
    }

    fn update_syncing(&self, state: &AppState) {
        if let Ok(mut status) = state.status.lock() {
            status.syncing = self.syncing();
        }
    }

    pub(super) fn interrupt(&self) {
        for worker in self.sources.values() {
            if let Some(active) = &worker.running {
                active.interrupt(&worker.control);
            }
        }
    }

    pub(super) fn finished<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        harness: Harness,
        mut finished: Finished,
        changes: &mut UsageChanges,
    ) {
        let _cpu = crate::cpu::measure("sync");
        let Some(worker) = self.sources.get_mut(&harness) else {
            return;
        };
        let active = worker.running.take();
        let timed_out = active.as_ref().is_some_and(|active| active.warned);
        let watched = active.as_ref().is_some_and(|active| active.watched);
        let state = app.state::<AppState>();
        let now = Instant::now();
        if let Some((job, report)) = finished.replay {
            if let Some(report) = report {
                if !report.pending {
                    worker.replays.retain(|pending| *pending != job);
                    log::info!(
                        "Parser replay {} {}: {} files, {:.3}s wall, {:.3}s CPU",
                        harness.display_name(),
                        job.scope(),
                        report.files,
                        report.wall.as_secs_f64(),
                        report.cpu.as_secs_f64(),
                    );
                }
                if report.changed && job.affects_usage() {
                    changes.add(
                        harness,
                        &SyncStats {
                            files_changed: 1,
                            ..SyncStats::default()
                        },
                    );
                    state.invalidate_usage();
                }
            }
            worker.replay_at = Some(
                finished
                    .reads
                    .retry_at
                    .unwrap_or(now + REPLAY_RECHECK)
                    .max(now + REPLAY_YIELD),
            );
            self.replay_at = Some(now + REPLAY_YIELD);
            self.update_syncing(&state);
            return;
        }
        if state.is_usage_visible()
            && worker.source.is_some()
            && matches!(harness, Harness::Claude | Harness::Codex)
        {
            worker.reader = finished.reader.take();
        }
        let busy = matches!(harness, Harness::Claude | Harness::Codex)
            && state
                .live_sessions
                .read()
                .is_ok_and(|sessions| several_active(&sessions, harness, crate::state::now_ms()));
        if harness == Harness::Codex {
            // Run offline quota discovery on the coalesced Codex schedule,
            // rather than walking the same trees on every watcher batch.
            if watched {
                let _ = state.quota.send(quota::Request::Offline);
            }
            // Windows can round a short-lived worker's CPU time to zero.
            let cost = if finished.cpu.is_zero() {
                finished
                    .collected_at
                    .saturating_duration_since(finished.started)
            } else {
                finished.cpu
            };
            let paced_at = (finished.started + cost.saturating_mul(CODEX_WATCH_CORE_DIVISOR))
                .min(now + CODEX_WATCH_MAX_DELAY);
            worker.watch_at = Some(if busy {
                paced_at.max(finished.started + BUSY_WATCH_INTERVAL)
            } else {
                paced_at
            });
            #[cfg(all(test, windows))]
            super::steady_bench::busy::codex_pass(busy, watched, finished.reads.retry_at.is_some());
        }
        if harness == Harness::Claude {
            worker.watch_at = busy.then(|| finished.started + BUSY_WATCH_INTERVAL);
        }
        let found_replays = finished
            .replay_jobs
            .as_ref()
            .is_some_and(|replays| !replays.is_empty());
        if let Some(replays) = &finished.replay_jobs {
            worker.replays.clone_from(replays);
            worker.replays_checked = true;
        }
        if !worker.replays.is_empty()
            && (found_replays || self.replay_at.is_none())
            && self.replay_at.is_none_or(|at| at > now + REPLAY_YIELD)
        {
            self.replay_at = Some(now + REPLAY_YIELD);
        }
        let retry = worker
            .source
            .is_some()
            .then(|| {
                finished
                    .reads
                    .retry_at
                    .into_iter()
                    .chain((finished.retry_storage || timed_out).then_some(now + STORAGE_RETRY))
                    .min()
            })
            .flatten();
        if let Some(retry) = retry {
            if let Some(paths) = finished
                .retry_paths
                .as_ref()
                .filter(|_| harness == Harness::Antigravity)
            {
                worker.queue_antigravity(retry, paths);
            } else if watched {
                worker.queue_watch(retry, finished.retry_paths.as_ref());
            } else if let Some(paths) = &finished.retry_paths {
                worker.queue_transcripts(retry, Some(paths));
            } else {
                worker.queue(retry);
            }
        }
        if finished.reads.budget_exceeded && !timed_out && !worker.read_budget_logged {
            log::debug!(
                "Usage input exceeded its read budget for {}",
                harness.display_name()
            );
        }
        worker.read_budget_logged = finished.reads.budget_exceeded;
        for _ in 0..finished.reads.oversized_record_files {
            log::debug!(
                "Found an oversized usage record in a file for {}",
                harness.display_name(),
            );
        }
        for _ in 0..finished.reads.oversized_documents {
            log::warn!(
                "Skipped a usage document over 256 MiB for {}",
                harness.display_name(),
            );
        }
        let changed = finished.result.as_ref().is_some_and(|(stats, _)| {
            stats.files_changed != 0 || stats.events_inserted != 0 || stats.sessions_upserted != 0
        });
        let startup = self.startup.as_mut().and_then(|work| {
            work.record(
                harness,
                &finished,
                active.as_ref().map(|run| run.dispatched),
                retry,
                timed_out,
            )
        });
        changes.projects_changed |= finished.projects_changed;
        if changed || finished.projects_changed {
            #[cfg(all(test, windows))]
            let sample = super::steady_bench::busy::measure("invalidate");
            state.invalidate_usage();
            #[cfg(all(test, windows))]
            drop(sample);
            if state.is_usage_visible() {
                let _ = state
                    .live_session_updates
                    .send(live_sessions::Request::Refresh);
            }
        }
        if !finished.git_projects.is_empty() {
            let projects: Vec<_> = finished.git_projects.into_iter().collect();
            state.git.request(Some(&projects), false);
        }
        if finished
            .result
            .as_ref()
            .is_some_and(|(stats, _)| stats.events_inserted > 0)
        {
            let _ = state.quota.send(quota::Request::UsageCollected(
                harness,
                finished.collected_at,
            ));
        }
        let mut health_changed = false;
        if let Ok(mut status) = state.status.lock() {
            if let Some(item) = status
                .sources
                .iter_mut()
                .find(|item| item.harness == harness)
            {
                let previous = item.last_error.take();
                item.last_error = match &finished.result {
                    Some((stats, last_sync_ms)) => {
                        item.last_sync_ms = last_sync_ms.or(item.last_sync_ms);
                        if timed_out {
                            Some("Usage sync exceeded its time budget".into())
                        } else {
                            (!stats.errors.is_empty() && finished.reads.retry_at.is_none())
                                .then(|| "Some usage data could not be imported".into())
                        }
                    }
                    None if timed_out => Some("Usage sync exceeded its time budget".into()),
                    None => Some("Local usage storage was unavailable".into()),
                };
                health_changed = previous != item.last_error;
            }
        }
        self.update_syncing(&state);
        // Failed reads can change status without producing any usage events.
        if health_changed && state.is_usage_visible() {
            let _ = app.emit_to("main", SOURCE_HEALTH, ());
        }
        if let Some((stats, _)) = &finished.result {
            if startup.is_some_and(|ready| ready || changed) && state.is_usage_visible() {
                super::publish_usage(
                    app,
                    &state,
                    tokencup_model::UsageUpdated {
                        ts_ms: crate::state::now_ms(),
                        new_events: u32::try_from(stats.events_inserted).unwrap_or(u32::MAX),
                        harnesses: vec![harness],
                    },
                );
            } else {
                changes.add(harness, stats);
            }
        }
        self.log_startup_if_ready(app, &state);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::Mutex;

    use tauri::test::{mock_builder, mock_context, noop_assets};
    use tokencup_model::UsageSink;
    use tokencup_store::Store;

    use super::super::{initialize_fixture_claude_parser, HANDSHAKE_TIMEOUT};
    use super::*;

    struct StalledSource {
        entered: Sender<()>,
        release: Mutex<Option<Receiver<()>>>,
    }

    impl UsageSource for StalledSource {
        fn harness(&self) -> Harness {
            Harness::Claude
        }

        fn watch_roots(&self) -> Vec<PathBuf> {
            Vec::new()
        }

        fn sync(&self, _: &mut dyn UsageSink) -> SyncStats {
            self.entered.send(()).unwrap();
            if let Some(release) = self.release.lock().unwrap().take() {
                release
                    .recv_timeout(HANDSHAKE_TIMEOUT)
                    .expect("test did not release the interrupted pass");
                assert!(tokencup_collector::common::interrupt_requested());
            } else {
                assert!(!tokencup_collector::common::interrupt_requested());
            }
            SyncStats::default()
        }
    }

    #[test]
    fn watchdog_interrupts_only_the_overdue_harness_once() {
        let start = Instant::now();
        let slow = ReadControl::default();
        let fast = ReadControl::default();
        let mut active = Running {
            replay_thread: None,
            watched: false,
            deadline: start + PASS_LIMIT,
            warned: false,
            phase: Watchdog::default().dispatch_source(Harness::Claude, start),
            dispatched: start,
        };
        assert!(!active.expire(start, &slow));
        assert!(active.expire(start + PASS_LIMIT, &slow));
        assert!(!active.expire(start + PASS_LIMIT, &slow));
        assert!(slow.run(tokencup_collector::common::interrupt_requested).0);
        assert!(!fast.run(tokencup_collector::common::interrupt_requested).0);
    }

    #[test]
    fn two_recently_written_sessions_of_one_tool_count_as_busy() {
        let session = |harness: &str, last: i64| -> LiveSession {
            serde_json::from_value(serde_json::json!({
                "harness": harness, "sessionId": format!("{harness}-{last}"), "projectId": null,
                "projectName": null, "cwd": null, "title": null, "model": null,
                "activity": "waiting_input", "activitySinceMs": last, "startedMs": 0,
                "lastEventMs": last, "turnStartedMs": null, "turnOutputTokens": 0, "endedMs": null,
            }))
            .unwrap()
        };
        let now = 10 * ACTIVE_SESSION_MS;
        let mut sessions = vec![
            session("claude", now - 1_000),
            session("codex", now - 1_000),
        ];
        assert!(!several_active(&sessions, Harness::Claude, now));
        sessions.push(session("claude", now - ACTIVE_SESSION_MS));
        assert!(!several_active(&sessions, Harness::Claude, now));
        sessions.push(session("claude", now - 30_000));
        assert!(several_active(&sessions, Harness::Claude, now));
        assert!(!several_active(&sessions, Harness::Codex, now));
    }

    #[test]
    fn a_hidden_replay_runs_at_the_slowest_pace_and_still_pauses_on_a_busy_machine() {
        use replay_gate::BUSY_DIVISOR;
        // Visible: the gate's pace.
        assert_eq!(replay_pace(Some(64), true), Some(64));
        assert_eq!(replay_pace(Some(BUSY_DIVISOR), true), Some(BUSY_DIVISOR));
        // Hidden: always the slowest pace, about 0.8 % of one core.
        assert_eq!(replay_pace(Some(64), false), Some(BUSY_DIVISOR));
        assert_eq!(replay_pace(Some(BUSY_DIVISOR), false), Some(BUSY_DIVISOR));
        // The gate closes on a busy machine (CPU >= 70 %), hidden or not.
        assert_eq!(replay_pace(None, false), None);
        assert_eq!(replay_pace(None, true), None);
    }

    #[test]
    fn a_waiting_replay_lets_other_harnesses_take_turns() {
        let now = Instant::now();
        let later = now + Duration::from_secs(1800);
        let earlier = now - Duration::from_secs(60);
        // Antigravity waits for a busy input; Kimi and Claude are ready.
        let candidates = [
            (Harness::Antigravity, true, Some(later), None),
            (Harness::Kimi, true, None, Some(earlier)),
            (Harness::Claude, true, Some(now), None),
        ];
        assert_eq!(
            next_replay(candidates.into_iter(), now),
            Ok(Harness::Claude)
        );
        // After Claude's turn Kimi goes next, not Claude again.
        let candidates = [
            (Harness::Antigravity, true, Some(later), None),
            (Harness::Kimi, true, None, Some(earlier)),
            (Harness::Claude, true, None, Some(now)),
        ];
        assert_eq!(next_replay(candidates.into_iter(), now), Ok(Harness::Kimi));
        // A harness whose live pass is due is skipped, and checked again soon: the far
        // retry of another harness doesn't hold it back.
        let candidates = [
            (Harness::Antigravity, true, Some(later), None),
            (Harness::Kimi, false, None, None),
        ];
        assert_eq!(next_replay(candidates.into_iter(), now), Err(None));
        // With nothing due, sleep until the earliest requested time.
        let candidates = [
            (Harness::Antigravity, true, Some(later), None),
            (
                Harness::Kimi,
                false,
                Some(now + Duration::from_secs(60)),
                None,
            ),
        ];
        assert_eq!(
            next_replay(candidates.into_iter(), now),
            Err(Some(now + Duration::from_secs(60)))
        );
    }

    #[test]
    fn watcher_work_coalesces_and_an_explicit_sync_can_run_immediately() {
        let now = Instant::now();
        let allowed = now + Duration::from_secs(2);
        let mut worker = Worker {
            watch_at: Some(allowed),
            ..Worker::default()
        };
        worker.queue_watch(now, None);
        worker.queue_watch(now + Duration::from_secs(1), None);
        assert_eq!(worker.due(), Some(allowed));
        worker.queue(now + Duration::from_secs(1));
        worker.queue_watch(now + Duration::from_secs(1), None);
        assert!(worker.due().is_some_and(|due| due < allowed));
    }

    #[test]
    fn antigravity_records_freshness_with_deferred_reads() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("fixture.db");
        let (state, _, _) = AppState::open(db.clone()).unwrap();
        let mut writer = SyncWriter::open(&state).unwrap();
        let reader = Store::open_read_only(db).unwrap();
        let control = ReadControl::default();
        let harness = Harness::Antigravity;
        let (result, outcome) = control.run(|| {
            tokencup_collector::common::defer_read_pass(Duration::from_secs(15));
            tokencup_collector::common::pause_current_read_pass();
            finish_source_sync(&mut writer, harness, SyncStats::default())
        });
        assert!(result.unwrap().1.is_some());
        assert!(outcome.retry_at.is_some());
        assert!(reader.last_source_sync_ms(harness).unwrap().is_some());
        assert_eq!(
            reader.kv_get("sync.deferred.antigravity").unwrap(),
            Some(true)
        );
        control
            .run(|| finish_source_sync(&mut writer, harness, SyncStats::default()))
            .0
            .unwrap();
        assert_eq!(
            reader.kv_get("sync.deferred.antigravity").unwrap(),
            Some(false)
        );
    }

    #[test]
    fn antigravity_legacy_replay_completes_through_the_paced_worker() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let log = root.join("brain/fixture/.system_generated/logs/transcript_full");
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(
            &log,
            include_bytes!("../../../../../fixtures/antigravity/desktop.jsonl"),
        )
        .unwrap();
        let (state, _, _) = AppState::open(root.join("fixture.db")).unwrap();
        let source = antigravity::AntigravitySource::new(root);
        let harness = source.harness();
        let version = tokencup_collector::legacy_parser_version(harness);
        let control = ReadControl::default();
        let mut writer = SyncWriter::open(&state).unwrap();
        let stats = control
            .run(|| {
                antigravity::with_watch_paths(BTreeSet::new(), root, || {
                    tokencup_store::sync_live_source(&mut writer, &source)
                })
            })
            .0
            .unwrap();
        assert_eq!(stats.files_changed, 1);
        let jobs = tokencup_store::prepare_replays(&mut writer, harness, replay_versions(harness))
            .unwrap();
        assert_eq!(jobs.first(), Some(&ReplayJob::Legacy(version)));
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        loop {
            let finished = Finished::replay(&state, &source, &control, jobs[0], 128);
            let report = finished.replay.unwrap().1.unwrap();
            if !report.pending {
                assert!(report.files > 0);
                break;
            }
            assert!(Instant::now() < deadline);
            if let Some(retry) = finished.reads.retry_at {
                thread::sleep(retry.saturating_duration_since(Instant::now()));
            }
        }
        assert!(!Store::open_read_only(&state.db)
            .unwrap()
            .needs_timing_replay(harness, version)
            .unwrap());
    }

    #[test]
    fn remote_receipts_reach_the_desktop_with_and_without_native_logs() {
        use tokencup_collector::remote::Receipt;
        for native in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("fixture.db");
            let (state, receivers, _) = AppState::open(db.clone()).unwrap();
            let harness = Harness::Antigravity;
            let remote = RemoteSource::new(&db, harness);
            remote
                .append(&Receipt {
                    session: "synthetic".into(),
                    request: "1".into(),
                    model: "test".into(),
                    at_ms: chrono::Utc::now().timestamp_millis(),
                    tokens: tokencup_model::TokenCounts {
                        input: 4,
                        ..Default::default()
                    },
                    caller: None,
                    failed: false,
                })
                .unwrap();
            let mut sources: Vec<Arc<dyn UsageSource>> = vec![];
            if native {
                sources.push(Arc::new(antigravity::AntigravitySource::new(
                    dir.path().join("agy"),
                )));
            }
            let mut workers = Workers::new(Watchdog::default());
            workers.update(&state, &sources, None);
            let app = mock_builder()
                .manage(state)
                .build(mock_context(noop_assets()))
                .unwrap();
            workers.request(app.handle(), None, None, false);
            let Request::Finished(_, result) =
                receivers.sync.recv_timeout(HANDSHAKE_TIMEOUT).unwrap()
            else {
                panic!("expected finished worker")
            };
            let stats = result.result.unwrap().0;
            assert_eq!(stats.events_inserted, 1, "{stats:?}");
            assert!(Store::open_read_only(&db)
                .unwrap()
                .get_session(harness, "remote:synthetic")
                .unwrap()
                .is_some());
        }
    }

    #[test]
    fn a_tool_counts_as_found_once_its_folder_exists() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _receivers, _) = AppState::open(dir.path().join("tokencup.db")).unwrap();
        let home = dir.path().join("kimi");
        let sources: Vec<Arc<dyn UsageSource>> =
            vec![Arc::new(tokencup_collector::kimi::KimiSource::new(&home))];
        let found = || {
            let status = state.status.lock().unwrap();
            status.sources.iter().any(|source| source.detected)
        };
        let mut workers = Workers::new(Watchdog::default());
        workers.update(&state, &sources, None);
        assert!(!found());
        std::fs::create_dir_all(home.join("sessions")).unwrap();
        workers.update(&state, &sources, None);
        assert!(found());
    }

    #[test]
    fn an_interrupted_pass_retries_after_releasing_its_slot() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("fixture.db");
        let (state, receivers, _) = AppState::open(db.clone()).unwrap();
        initialize_fixture_claude_parser(&state, dir.path());
        let app = mock_builder()
            .manage(state)
            .build(mock_context(noop_assets()))
            .unwrap();
        let reader = Store::open_read_only(db).unwrap();
        let (entered, starts) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let sources: Vec<Arc<dyn UsageSource>> = vec![Arc::new(StalledSource {
            entered,
            release: Mutex::new(Some(released)),
        })];
        let mut workers = Workers::new(Watchdog::default());
        let mut changes = UsageChanges::default();
        let harness = Harness::Claude;
        let state = app.state::<AppState>();
        workers.update(&state, &sources, None);
        workers.request(app.handle(), None, None, false);
        starts
            .recv_timeout(HANDSHAKE_TIMEOUT)
            .expect("initial pass did not reach the source");
        let timeout = workers.deadline().unwrap();
        workers.advance(app.handle(), timeout);
        assert!(!workers.syncing());
        workers.advance(app.handle(), timeout + STORAGE_RETRY);
        assert!(starts.try_recv().is_err());
        release.send(()).unwrap();

        let receive_result = || {
            let request = receivers
                .sync
                .recv_timeout(HANDSHAKE_TIMEOUT)
                .expect("worker did not report its pass result");
            let Request::Finished(_, result) = request else {
                panic!("expected a worker result");
            };
            *result
        };
        workers.finished(app.handle(), harness, receive_result(), &mut changes);
        assert!(reader.last_source_sync_ms(harness).unwrap().is_none());
        let retry = workers.deadline().unwrap();
        workers.advance(app.handle(), retry);
        starts
            .recv_timeout(HANDSHAKE_TIMEOUT)
            .expect("retry did not reach the source");
        workers.finished(app.handle(), harness, receive_result(), &mut changes);
        assert!(reader.last_source_sync_ms(harness).unwrap().is_some());
    }
}
