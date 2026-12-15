use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use tokencup_model::Harness;
use tokencup_store::{Store, StoreError, StoreResult, SyncStorage};

use crate::state::AppState;

const WRITE_BURST: Duration = Duration::from_millis(100);
// Foreground callers retry every 25 ms. Leave room for Windows timer granularity.
const FOREGROUND_WINDOW: Duration = Duration::from_millis(45);

pub(super) struct SyncWriter<'a> {
    state: &'a AppState,
    reader: Store,
    burst_started: Instant,
    write_burst: Duration,
    last_release: Option<Instant>,
    pub(super) unavailable: bool,
    pub(super) projects_changed: bool,
    pub(super) history_changed: bool,
    pub(super) harness: Option<Harness>,
    pub(super) startup_scan: bool,
    pub(super) lock_wait: Duration,
    pub(super) write_pacing: Duration,
    pub(super) git_projects: BTreeSet<String>,
    track_git_projects: bool,
    pub(super) replay_core_divisor: u32,
    #[cfg(test)]
    pub(super) throttle_parser_replay: bool,
}

impl<'a> SyncWriter<'a> {
    pub(super) fn open(state: &'a AppState) -> StoreResult<Self> {
        Self::with_reader(state, None, WRITE_BURST)
    }

    pub(super) fn open_history(state: &'a AppState) -> StoreResult<Self> {
        Self::with_reader(state, None, Duration::from_millis(300))
    }

    pub(super) fn for_collection(state: &'a AppState, reader: Option<Store>) -> StoreResult<Self> {
        Self::with_reader(state, reader, WRITE_BURST)
    }

    pub(super) fn into_reader(self) -> Store {
        self.reader
    }

    pub(super) fn refresh_project_mappings(
        &mut self,
        codex: Option<tokencup_collector::codex::CodexSource>,
    ) -> StoreResult<()> {
        if let Ok(_refresh) = self.state.project_path_refresh.try_lock() {
            if self.write(|store| Ok::<_, StoreError>(store.missing_project_paths_due()))? {
                let observed = self.reader.observe_missing_project_paths()?;
                self.projects_changed |=
                    self.write(|store| store.apply_missing_project_paths(observed))? != 0;
            }
        }
        if let Some(source) = codex {
            self.write(Store::seed_project_git)?;
            let observations = self.reader.observe_project_git(&source)?;
            if !observations.is_empty() && !tokencup_collector::common::interrupt_requested() {
                self.projects_changed |=
                    self.write(|store| store.apply_project_git(observations))?;
            }
        }
        Ok(())
    }

    fn with_reader(
        state: &'a AppState,
        reader: Option<Store>,
        write_burst: Duration,
    ) -> StoreResult<Self> {
        Ok(Self {
            state,
            reader: reader.map_or_else(|| Store::open_read_only(&state.db), Ok)?,
            burst_started: Instant::now(),
            write_burst,
            last_release: None,
            unavailable: false,
            projects_changed: false,
            history_changed: false,
            harness: None,
            startup_scan: false,
            lock_wait: Duration::ZERO,
            write_pacing: Duration::ZERO,
            git_projects: BTreeSet::new(),
            track_git_projects: state.git.enabled(),
            replay_core_divisor: 64,
            #[cfg(test)]
            throttle_parser_replay: true,
        })
    }
}

impl SyncStorage for SyncWriter<'_> {
    fn reader(&self) -> &Store {
        &self.reader
    }

    fn tracks_usage_projects(&self) -> bool {
        self.track_git_projects
    }

    fn usage_projects_seen(&mut self, ids: BTreeSet<String>) {
        self.git_projects.extend(ids);
    }

    fn throttles_parser_replay(&self) -> bool {
        #[cfg(test)]
        {
            self.throttle_parser_replay
        }
        #[cfg(not(test))]
        {
            true
        }
    }

    fn parser_replay_core_divisor(&self) -> u32 {
        self.replay_core_divisor
    }

    fn refresh_projects(&mut self) -> StoreResult<()> {
        if self.startup_scan {
            return Ok(());
        }
        #[cfg(all(test, windows))]
        let _stage = super::real_cpu_bench::collection_stage(
            super::real_cpu_bench::CollectionStage::Projects,
        );
        let codex = (self.harness == Some(Harness::Codex))
            .then(tokencup_collector::codex::CodexSource::detect)
            .flatten();
        self.refresh_project_mappings(codex)
    }

    fn write<T, E: From<StoreError>>(
        &mut self,
        operation: impl FnOnce(&mut Store) -> Result<T, E>,
    ) -> Result<T, E> {
        #[cfg(all(test, windows))]
        let _stage =
            super::real_cpu_bench::collection_stage(super::real_cpu_bench::CollectionStage::Write);
        if self.unavailable {
            return Err(StoreError::WriterUnavailable.into());
        }
        if let Some(last_release) = self.last_release {
            let now = Instant::now();
            if now.duration_since(self.burst_started) >= self.write_burst {
                let remaining = FOREGROUND_WINDOW.saturating_sub(now.duration_since(last_release));
                if !remaining.is_zero() {
                    std::thread::sleep(remaining);
                    if self.startup_scan {
                        self.write_pacing += now.elapsed();
                    }
                }
            }
        }
        // Foreground operations wait on this writer, so the database work
        // inside the lock needs normal CPU and I/O priority (Windows, macOS).
        let _priority = priority::SharedWrite::enter();
        let waiting = self.startup_scan.then(Instant::now);
        let lock = self.state.lock_writer();
        if let Some(waiting) = waiting {
            self.lock_wait += waiting.elapsed();
        }
        let Ok(mut writer) = lock else {
            self.unavailable = true;
            return Err(StoreError::WriterUnavailable.into());
        };
        let acquired = Instant::now();
        if self
            .last_release
            .is_none_or(|last| acquired.duration_since(last) >= FOREGROUND_WINDOW)
        {
            self.burst_started = acquired;
        }
        #[cfg(all(test, windows))]
        let _sample = super::steady_bench::busy::measure("write");
        let _cpu = crate::cpu::measure("store_write");
        let history_before = writer.collected_history_revision();
        let result = operation(&mut writer);
        self.history_changed |= writer.collected_history_revision() != history_before;
        drop(writer);
        self.last_release = Some(Instant::now());
        result
    }
}

#[cfg(windows)]
pub(super) mod priority {
    use std::ffi::c_void;

    const THREAD_MODE_BACKGROUND_BEGIN: i32 = 0x0001_0000;
    const THREAD_MODE_BACKGROUND_END: i32 = 0x0002_0000;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> *mut c_void;
        fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
    }

    fn set_priority(mode: i32) -> bool {
        unsafe { SetThreadPriority(GetCurrentThread(), mode) != 0 }
    }

    pub(in crate::sync) fn lower_worker_priority() {
        set_priority(THREAD_MODE_BACKGROUND_BEGIN);
    }

    pub(in crate::sync) struct SharedWrite(bool);

    impl SharedWrite {
        pub(in crate::sync) fn enter() -> Self {
            Self(set_priority(THREAD_MODE_BACKGROUND_END))
        }
    }

    impl Drop for SharedWrite {
        fn drop(&mut self) {
            if self.0 {
                lower_worker_priority();
            }
        }
    }
}

/// macOS: the thread background state (`PRIO_DARWIN_BG`) lowers CPU and I/O priority
/// like Windows background mode, and the thread can leave it again for shared writes.
#[cfg(target_os = "macos")]
pub(super) mod priority {
    use std::cell::Cell;

    thread_local! {
        static LOWERED: Cell<bool> = const { Cell::new(false) };
    }

    fn set_background(on: bool) -> bool {
        let value = if on { libc::PRIO_DARWIN_BG } else { 0 };
        // SAFETY: who = 0 selects only the calling thread.
        let done = unsafe { libc::setpriority(libc::PRIO_DARWIN_THREAD, 0, value) } == 0;
        if done {
            LOWERED.with(|lowered| lowered.set(on));
        }
        done
    }

    pub(in crate::sync) fn lower_worker_priority() {
        set_background(true);
    }

    pub(in crate::sync) struct SharedWrite(bool);

    impl SharedWrite {
        /// Back to the thread's normal priority, never above it, and only if it was lowered.
        pub(in crate::sync) fn enter() -> Self {
            Self(LOWERED.with(Cell::get) && set_background(false))
        }
    }

    impl Drop for SharedWrite {
        fn drop(&mut self) {
            if self.0 {
                lower_worker_priority();
            }
        }
    }

    #[cfg(test)]
    pub(in crate::sync) fn lowered() -> bool {
        LOWERED.with(Cell::get)
    }
}

/// Linux: a higher nice value for the calling thread (nice values are per thread, and the
/// I/O priority follows them). An unprivileged thread can't lower its nice value again, so
/// shared writes keep it: never raise priority.
#[cfg(target_os = "linux")]
pub(super) mod priority {
    pub(crate) const WORKER_NICE: i32 = 10;

    pub(in crate::sync) fn lower_worker_priority() {
        crate::devices::nice_at_least(WORKER_NICE);
    }

    pub(in crate::sync) struct SharedWrite;

    impl SharedWrite {
        pub(in crate::sync) fn enter() -> Self {
            Self
        }
    }
}

/// Elsewhere setpriority would change the whole process: keep normal priority.
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(super) mod priority {
    pub(in crate::sync) fn lower_worker_priority() {}

    pub(in crate::sync) struct SharedWrite;

    impl SharedWrite {
        pub(in crate::sync) fn enter() -> Self {
            Self
        }
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod priority_tests {
    #[cfg(target_os = "macos")]
    #[test]
    fn background_workers_return_to_normal_only_while_they_write() {
        std::thread::spawn(|| {
            assert!(!super::priority::lowered());
            // A worker that was never lowered stays as it is.
            drop(super::priority::SharedWrite::enter());
            assert!(!super::priority::lowered());
            super::priority::lower_worker_priority();
            assert!(super::priority::lowered());
            let write = super::priority::SharedWrite::enter();
            assert!(!super::priority::lowered());
            drop(write);
            assert!(super::priority::lowered());
        })
        .join()
        .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn background_workers_get_a_fixed_nice_value_once() {
        let before = crate::devices::current_nice();
        let worker = std::thread::spawn(|| {
            super::priority::lower_worker_priority();
            let once = crate::devices::current_nice();
            super::priority::lower_worker_priority();
            let _write = super::priority::SharedWrite::enter();
            (once, crate::devices::current_nice())
        })
        .join()
        .unwrap();
        let expected = before.map(|nice| nice.max(super::priority::WORKER_NICE));
        assert_eq!(worker, (expected, expected));
        // Only the worker thread changed.
        assert_eq!(crate::devices::current_nice(), before);
    }
}
