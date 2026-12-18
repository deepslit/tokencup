use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{new_debouncer, DebounceEventResult, Debouncer, RecommendedCache};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokencup_model::{WrappedAgentInsights, WrappedAgentPrompt, YearWrapped};
use tokencup_store::Store;
use tokencup_wrapped::{
    load_collected_year, AgentCache, AgentRequest, Logs, PendingYear, ScanControl, STILL_SCANNING,
};

use crate::state::{now_ms, on_worker, store_error, AppState, CommandResult};

pub const PROGRESS: &str = "wrapped://progress";
pub const UPDATED: &str = "wrapped://updated";
pub const AGENT_IMPORTED: &str = "wrapped://agent-imported";

type Watcher = Debouncer<RecommendedWatcher, RecommendedCache>;

struct ResultWatch {
    generation: Arc<()>,
    _watcher: Watcher,
}

pub struct WrappedState {
    watchers: BTreeMap<i32, ResultWatch>,
    agent: AgentCache,
    pub(super) logs: Arc<dyn Fn(&ScanControl) -> Logs + Send + Sync>,
    active: Option<ActiveScan>,
    queued: VecDeque<ScanJob>,
    running: bool,
    stopped: bool,
}

impl Default for WrappedState {
    fn default() -> Self {
        Self {
            watchers: BTreeMap::new(),
            agent: AgentCache::default(),
            logs: Arc::new(Logs::discover_for_scan),
            active: None,
            queued: VecDeque::new(),
            running: false,
            stopped: false,
        }
    }
}

struct ActiveScan {
    progress: Arc<Mutex<Option<tokencup_wrapped::ScanProgress>>>,
    pending: YearWrapped,
    control: Arc<ScanControl>,
}

struct ScanJob {
    pending: YearWrapped,
    prepared: PendingYear,
}

impl WrappedState {
    fn pending(&self, year: i32) -> Option<&YearWrapped> {
        self.queued
            .iter()
            .find(|job| job.pending.year == year)
            .map(|job| &job.pending)
            .or_else(|| {
                self.active
                    .as_ref()
                    .filter(|active| active.pending.year == year && !active.control.is_cancelled())
                    .map(|active| &active.pending)
            })
    }

    fn cancel(&mut self, year: i32) {
        self.queued.retain(|job| job.pending.year != year);
        if let Some(active) = self
            .active
            .as_ref()
            .filter(|active| active.pending.year == year)
        {
            active.control.cancel();
        }
    }

    pub(super) fn projects_changed(&mut self) {
        self.agent = AgentCache::default();
        self.queued.clear();
        if let Some(active) = &self.active {
            active.control.cancel();
        }
    }

    pub fn shutdown(&mut self) {
        self.stopped = true;
        self.projects_changed();
    }
}

fn data_dir(state: &AppState) -> CommandResult<&Path> {
    state
        .db
        .parent()
        .ok_or_else(|| "Application data directory unavailable".into())
}

#[tauri::command]
pub async fn get_year_wrapped<R: Runtime>(
    app: AppHandle<R>,
    year: i32,
    refresh: Option<bool>,
) -> CommandResult<YearWrapped> {
    on_worker(app, move |app, state| {
        let _cpu = crate::cpu::measure("get_year_wrapped");
        open_year(app, state, year, refresh.unwrap_or_default())
    })
    .await
}

fn open_year<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    year: i32,
    refresh: bool,
) -> CommandResult<YearWrapped> {
    let mut wrapped = state
        .wrapped
        .lock()
        .map_err(|_| "Wrapped state unavailable")?;
    if wrapped.stopped {
        return Err("Wrapped is shutting down".into());
    }
    if !refresh {
        if let Some(pending) = wrapped.pending(year) {
            if let Some(active) = wrapped
                .active
                .as_ref()
                .filter(|a| a.pending.year == year && !a.control.is_cancelled())
            {
                if let Some(last) = active.progress.lock().ok().and_then(|guard| *guard) {
                    let _ = app.emit(PROGRESS, last);
                }
            }
            return Ok(pending.clone());
        }
    }
    let store = Store::open_read_only(&state.db).map_err(store_error)?;
    let now = now_ms();
    if !refresh {
        if let Some(report) = load_collected_year(year, &store, now, || Store::open(&state.db))
            .map_err(|error| error.to_string())?
        {
            return Ok(report);
        }
    }
    let prepared = PendingYear::prepare(year, &store, now).map_err(|error| error.to_string())?;
    let pending = prepared.report(&store).map_err(|error| error.to_string())?;
    if refresh {
        wrapped.cancel(year);
        wrapped.agent.clear(year);
    }
    wrapped.queued.push_back(ScanJob {
        pending: pending.clone(),
        prepared,
    });
    if !wrapped.running {
        let app = app.clone();
        if std::thread::Builder::new()
            .name("wrapped-scan".into())
            .spawn(move || scan_worker(app))
            .is_err()
        {
            wrapped.cancel(year);
            return Err("Could not start the Wrapped scan".into());
        }
        wrapped.running = true;
    }
    Ok(pending)
}

// Only dedicated, short-lived transcript readers enter background mode.
// The coordinator acquires application locks and retains normal I/O priority.
fn lower_reader_priority() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
        };
        // The pseudo-handle is valid only for the current reader thread.
        if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }.is_ok() {
            return;
        }
    }
    crate::devices::lower_priority();
}

fn scan_worker<R: Runtime>(app: AppHandle<R>) {
    crate::devices::lower_priority();
    let state = app.state::<AppState>();
    loop {
        let (job, discover, control) = {
            let Ok(mut wrapped) = state.wrapped.lock() else {
                return;
            };
            let Some(job) = wrapped.queued.pop_front() else {
                wrapped.running = false;
                return;
            };
            let progress = Arc::new(Mutex::new(None));
            let latest = progress.clone();
            let handle = app.clone();
            let control = Arc::new(
                ScanControl::with_visibility(
                    lower_reader_priority,
                    state.wrapped_visibility.clone(),
                )
                .with_checkpoints(state.db.clone(), move |value| {
                    if let Ok(mut last) = latest.lock() {
                        *last = Some(value);
                    }
                    let _ = handle.emit(PROGRESS, value);
                }),
            );
            wrapped.active = Some(ActiveScan {
                progress,
                pending: job.pending,
                control: control.clone(),
            });
            (job.prepared, wrapped.logs.clone(), control)
        };
        // No Wrapped lock or shared database writer is held while discovering
        // and scanning transcripts. No read transaction spans the transcript I/O.
        let scanned = Store::open_read_only(&state.db)
            .map_err(|_| ())
            .and_then(|store| {
                job.scan(&store, || discover(&control), &control)
                    .map_err(|_| ())
            });
        let writer = (!control.is_cancelled()).then(|| Store::open(&state.db));
        let Ok(mut wrapped) = state.wrapped.lock() else {
            return;
        };
        if !control.is_cancelled() {
            if let (Ok(scanned), Some(Ok(mut writer))) = (scanned, writer) {
                match scanned.save(&mut writer, &mut wrapped.agent) {
                    Ok(report) => {
                        let _ = app.emit(UPDATED, &report);
                    }
                    Err(_) => log::warn!("Could not cache the Wrapped transcript scan"),
                }
            } else {
                log::warn!("Could not complete the Wrapped transcript scan");
            }
        }
        wrapped.active = None;
    }
}

#[tauri::command]
pub async fn get_wrapped_agent_prompt<R: Runtime>(
    app: AppHandle<R>,
    year: i32,
    language: String,
) -> CommandResult<WrappedAgentPrompt> {
    const TIMEOUT: Duration = Duration::from_secs(120);
    let deadline = Instant::now() + TIMEOUT;
    let worker = tauri::async_runtime::spawn_blocking(move || {
        let _cpu = crate::cpu::measure("get_wrapped_agent_prompt");
        let state = app.state::<AppState>();
        let mut wrapped = state
            .wrapped
            .lock()
            .map_err(|_| "Wrapped state unavailable")?;
        if wrapped.pending(year).is_some() {
            return Err(STILL_SCANNING.into());
        }
        if Instant::now() >= deadline {
            return Err("Wrapped operation timed out".into());
        }
        let mut store = Store::open(&state.db).map_err(store_error)?;
        let prompt = tokencup_wrapped::get_collected_wrapped_agent_prompt(
            AgentRequest {
                year,
                language: &language,
                data_dir: data_dir(&state)?,
            },
            &mut store,
            Logs::discover,
            now_ms(),
            &mut wrapped.agent,
            deadline,
        )
        .map_err(|error| error.to_string());
        if prompt.as_ref().is_err_and(|error| error == STILL_SCANNING) && Instant::now() < deadline
        {
            drop(wrapped);
            open_year(&app, &state, year, false)?;
            return Err(STILL_SCANNING.into());
        }
        let prompt = prompt?;
        if Instant::now() >= deadline {
            return Err("Wrapped operation timed out".into());
        }
        let result = PathBuf::from(&prompt.result_path);
        if let std::collections::btree_map::Entry::Vacant(entry) = wrapped.watchers.entry(year) {
            match watch_result(&app, year, result) {
                Ok(watcher) => {
                    if Instant::now() >= deadline {
                        return Err("Wrapped operation timed out".into());
                    }
                    entry.insert(watcher);
                }
                Err(_) => {
                    // Manual result-file and pasted import remain available.
                    log::warn!("Could not watch Wrapped agent result");
                }
            }
        }
        Ok(prompt)
    });
    tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), worker)
        .await
        .map_err(|_| "Wrapped operation timed out".to_owned())?
        .map_err(|_| "Wrapped operation stopped".to_owned())?
}

#[tauri::command]
pub async fn import_wrapped_agent<R: Runtime>(
    app: AppHandle<R>,
    year: i32,
    json: Option<String>,
) -> CommandResult<WrappedAgentInsights> {
    on_worker(app, move |app, state| {
        let _wrapped = state
            .wrapped
            .lock()
            .map_err(|_| "Wrapped state unavailable")?;
        let (insights, _) = import_result(state, year, json.as_deref())?;
        let _ = app.emit(AGENT_IMPORTED, &insights);
        Ok(insights)
    })
    .await
}

#[tauri::command]
pub async fn clear_year_wrapped<R: Runtime>(app: AppHandle<R>, year: i32) -> CommandResult<()> {
    on_worker(app, move |_, state| {
        let mut wrapped = state
            .wrapped
            .lock()
            .map_err(|_| "Wrapped state unavailable")?;
        wrapped.cancel(year);
        tokencup_wrapped::clear_year_wrapped(year, &state.db).map_err(|error| error.to_string())?;
        wrapped.watchers.remove(&year);
        wrapped.agent.clear(year);
        Ok(())
    })
    .await
}

fn import_result(
    state: &AppState,
    year: i32,
    json: Option<&str>,
) -> CommandResult<(WrappedAgentInsights, bool)> {
    let mut writer = state
        .writer
        .lock()
        .map_err(|_| "Local database unavailable")?;
    tokencup_wrapped::import_wrapped_agent(year, json, data_dir(state)?, &mut writer, now_ms())
        .map_err(|error| error.to_string())
}

fn watch_result<R: Runtime>(
    app: &AppHandle<R>,
    year: i32,
    result: PathBuf,
) -> notify::Result<ResultWatch> {
    let generation = Arc::new(());
    let active = generation.clone();
    let app = app.clone();
    let root = result
        .parent()
        .ok_or_else(|| notify::Error::generic("Missing Wrapped result directory"))?
        .canonicalize()?;
    let target = root.join("agent-result.json");
    let mut watcher = new_debouncer(
        Duration::from_millis(400),
        None,
        move |events: DebounceEventResult| {
            if let Ok(events) = events {
                let changed = events.iter().any(|event| {
                    (event.kind.is_create() || event.kind.is_modify())
                        && event.paths.iter().any(|path| path == &target)
                });
                if changed {
                    let app = app.clone();
                    let generation = active.clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        let Some(state) = app.try_state::<AppState>() else {
                            return;
                        };
                        let Ok(wrapped) = state.wrapped.lock() else {
                            return;
                        };
                        if wrapped
                            .watchers
                            .get(&year)
                            .is_some_and(|watch| Arc::ptr_eq(&watch.generation, &generation))
                        {
                            if let Ok((insights, true)) = import_result(&state, year, None) {
                                let _ = app.emit(AGENT_IMPORTED, &insights);
                            }
                        }
                    });
                }
            }
        },
    )?;
    watcher.watch(root, RecursiveMode::NonRecursive)?;
    Ok(ResultWatch {
        generation,
        _watcher: watcher,
    })
}
