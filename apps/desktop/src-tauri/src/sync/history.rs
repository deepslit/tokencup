use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokencup_collector::history::{Error as ReadError, HistoryAdapter, Source, Stamp, SOURCES};
use tokencup_insights::history;
use tokencup_model::{HistorySource, HistorySourceStatus as Status};
use tokencup_store::{Store, StoreResult, SyncStorage};

use super::{Request, SyncWriter};
use crate::state::{now_ms, AppState};

const EMIT_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
pub(super) enum RequestKind {
    Scan,
    Refresh,
}

pub(super) fn start<R: Runtime>(
    app: AppHandle<R>,
    quitting: Arc<AtomicBool>,
    cc_switch: Option<PathBuf>,
) -> Option<mpsc::Sender<RequestKind>> {
    let home = tokencup_collector::common::home_dir();
    let route_db = cc_switch.clone();
    start_with(app, quitting, cc_switch, move || {
        SOURCES
            .iter()
            .map(|source| source.adapter(home.as_deref(), route_db.as_deref()))
            .collect()
    })
}

pub(super) fn start_with<R: Runtime>(
    app: AppHandle<R>,
    quitting: Arc<AtomicBool>,
    cc_switch: Option<PathBuf>,
    mut adapters: impl FnMut() -> Vec<Box<dyn HistoryAdapter>> + Send + 'static,
) -> Option<mpsc::Sender<RequestKind>> {
    let (request, requests) = mpsc::channel();
    thread::Builder::new()
        .name("history-sources".into())
        .spawn(move || {
            #[cfg(windows)]
            super::writer::priority::lower_worker_priority();
            let state = app.state::<AppState>();
            let mut first = true;
            let mut events = Events::default();
            let mut no_routes = None;
            loop {
                events.flush(&app, &state);
                let request = match events.remaining() {
                    Some(wait) => match requests.recv_timeout(wait) {
                        Ok(request) => request,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    },
                    None => match requests.recv() {
                        Ok(request) => request,
                        Err(_) => break,
                    },
                };
                if quitting.load(Ordering::Relaxed) {
                    break;
                }
                let _cpu = crate::cpu::measure("history_sources");
                let mut scan = false;
                let mut refresh = false;
                for request in std::iter::once(request).chain(requests.try_iter()) {
                    scan |= matches!(request, RequestKind::Scan);
                    refresh |= matches!(request, RequestKind::Refresh);
                }
                if scan {
                    let mut pass = Pass {
                        app: &app,
                        state: &state,
                        quitting: &quitting,
                        events: &mut events,
                        stats_dirty: first || refresh,
                        no_routes: &mut no_routes,
                        visible_until: None,
                        is_visible: &|| state.is_usage_visible(),
                        clock: &now_ms,
                    };
                    if pass
                        .run_with_routes(cc_switch.as_deref(), &mut adapters)
                        .is_err()
                    {
                        log::warn!("Could not update usage from history sources");
                    }
                    first = false;
                } else if let Ok(reader) = Store::open_read_only(&state.db) {
                    let _ = reader.read_snapshot(|| refresh_usage(&state, &reader));
                }
                if crate::history::cached(&state).is_ok_and(|current| current != events.last) {
                    events.pending = true;
                }
            }
        })
        .ok()?;
    Some(request)
}

#[derive(Default)]
struct Events {
    last: Vec<HistorySource>,
    next: Option<Instant>,
    pending: bool,
}

impl Events {
    fn remaining(&self) -> Option<Duration> {
        if !self.pending {
            return None;
        }
        Some(self.next.map_or(Duration::ZERO, |next| {
            next.saturating_duration_since(Instant::now())
        }))
    }

    fn flush(&mut self, app: &AppHandle<impl Runtime>, state: &AppState) {
        if self.remaining().is_some_and(|wait| wait.is_zero()) {
            self.pending = false;
            if let Ok(sources) = crate::history::cached(state) {
                if sources != self.last {
                    let _cpu = crate::cpu::measure("event_emit");
                    let _ = app.emit("history://updated", &sources);
                    self.last = sources;
                    self.next = Some(Instant::now() + EMIT_INTERVAL);
                }
            }
        }
    }
}

struct Pass<'a, R: Runtime> {
    app: &'a AppHandle<R>,
    state: &'a AppState,
    quitting: &'a AtomicBool,
    events: &'a mut Events,
    stats_dirty: bool,
    no_routes: &'a mut Option<Stamp>,
    visible_until: Option<Instant>,
    is_visible: &'a dyn Fn() -> bool,
    clock: &'a dyn Fn() -> i64,
}

impl<R: Runtime> Pass<'_, R> {
    #[cfg(test)]
    fn run(
        &mut self,
        adapters: &mut impl FnMut() -> Vec<Box<dyn HistoryAdapter>>,
    ) -> StoreResult<()> {
        self.run_with_routes(None, adapters)
    }

    fn run_with_routes(
        &mut self,
        cc_switch: Option<&std::path::Path>,
        adapters: &mut impl FnMut() -> Vec<Box<dyn HistoryAdapter>>,
    ) -> StoreResult<()> {
        let mut writer = SyncWriter::open_history(self.state)?;
        let preferences = history::preferences(writer.reader())?;
        self.visible_until = (self.is_visible)().then(|| Instant::now() + EMIT_INTERVAL);
        let adapters = self
            .visible_until
            .is_some()
            .then(adapters)
            .unwrap_or_default();
        let mut changed = false;
        for (index, source) in SOURCES.iter().enumerate() {
            if self.quitting.load(Ordering::Relaxed) {
                break;
            }
            let enabled = preferences.get(source.id).copied().unwrap_or(true);
            if !enabled {
                if writer.reader().has_history_source(source.id)? {
                    let changes = writer.write(|store| -> StoreResult<_> {
                        if history::preferences(store)?.get(source.id) == Some(&false) {
                            store.clear_history_source(source.id).map(Some)
                        } else {
                            Ok(None)
                        }
                    })?;
                    if let Some(changes) = changes {
                        changed |= self.usage_changed(&changes);
                        self.stats_dirty = true;
                    }
                }
                let detected = if self.visible() {
                    adapters
                        .get(index)
                        .and_then(|adapter| adapter.detect().ok())
                } else {
                    None
                };
                self.update(source.id, |row| {
                    row.enabled = false;
                    row.status = Status::Off;
                    row.last_read_ms = None;
                    row.note = None;
                    if let Some(detection) = detected {
                        row.detected = detection.detected;
                    }
                });
            } else if let Some(adapter) = adapters.get(index).filter(|_| self.visible()) {
                match self.read(
                    &mut writer,
                    *source,
                    adapter.as_ref(),
                    cc_switch.filter(|_| source.id == "cc-switch"),
                ) {
                    Ok(source_changed) => changed |= source_changed,
                    Err(_) => self.failed(source.id, ReadError::Read),
                }
            }
        }
        if self.stats_dirty && Store::checkpoint_large_wal(&self.state.db).is_err() {
            log::warn!("Could not checkpoint the database after history import");
        }
        if changed || self.stats_dirty {
            writer
                .reader()
                .read_snapshot(|| refresh_usage(self.state, writer.reader()))?;
        }
        Ok(())
    }

    fn visible(&mut self) -> bool {
        let Some(until) = self.visible_until else {
            return false;
        };
        let now = Instant::now();
        if now >= until {
            self.visible_until = (self.is_visible)().then(|| now + EMIT_INTERVAL);
        }
        self.visible_until.is_some()
    }

    fn usage_changed(&self, changes: &tokencup_store::history::Changes) -> bool {
        if !changes.changed() {
            return false;
        }
        self.state.invalidate_usage();
        let _ = self
            .state
            .sync
            .send(Request::HistoryUsageChanged(changes.inserted));
        true
    }

    fn read(
        &mut self,
        writer: &mut SyncWriter<'_>,
        source: Source,
        adapter: &dyn HistoryAdapter,
        cc_switch: Option<&std::path::Path>,
    ) -> StoreResult<bool> {
        let detection = match adapter.detect() {
            Ok(detection) => detection,
            Err(err) => {
                self.failed(source.id, err);
                return Ok(false);
            }
        };
        let mut cursor = writer.reader().history_cursor(source.id)?;
        self.update(source.id, |row| {
            row.enabled = true;
            row.detected = detection.detected;
            row.last_read_ms = cursor.last_read_ms;
        });
        let Some(stamp) = detection.stamp.as_ref() else {
            self.update(source.id, |row| {
                row.status = if row.imported_events > 0 {
                    Status::Imported
                } else {
                    Status::NothingToImport
                };
                row.note = (source.id == "claude-monitor").then(|| "Warehouse not enabled".into());
            });
            return Ok(false);
        };
        let route_upgrade = cc_switch.is_some()
            && self.no_routes.as_ref() != Some(stamp)
            && !writer.reader().cc_switch_routes_enabled()?;
        if cursor.stamp.as_ref() == Some(stamp) && !route_upgrade {
            if cursor.unsupported {
                self.failed(source.id, ReadError::Unsupported);
            } else {
                self.update(source.id, |row| {
                    row.status = if row.imported_events > 0 {
                        Status::Imported
                    } else {
                        Status::NothingToImport
                    };
                    row.note = skipped_note(cursor.skipped);
                });
            }
            return Ok(false);
        }
        let routes = match cc_switch.filter(|path| path.is_file()) {
            Some(path) => {
                let Some(Ok(routes)) = std::path::absolute(path).ok().and_then(|path| {
                    let url = tauri::Url::from_file_path(&path).ok()?;
                    Some(tokencup_store::history::CcSwitchRoutes::open(
                        &path,
                        url.as_str(),
                    ))
                }) else {
                    self.failed(source.id, ReadError::Read);
                    return Ok(false);
                };
                if route_upgrade && routes.is_some() {
                    writer.write(Store::enable_cc_switch_routes)?;
                    cursor = writer.reader().history_cursor(source.id)?;
                } else if routes.is_none() {
                    *self.no_routes = Some(stamp.clone());
                }
                routes
            }
            None => None,
        };
        let opened = match adapter.schema_ok(&detection) {
            Ok(true) => adapter.read_since(&detection, &cursor),
            Ok(false) => Err(ReadError::Unsupported),
            Err(err) => Err(err),
        };
        let mut changed = false;
        let mut inserted = 0;
        let mut skipped = 0;
        let mut error = None;
        match opened {
            Err(err) => error = Some(err),
            Ok(mut pages) => {
                self.update(source.id, |row| {
                    row.status = Status::Importing;
                    row.note = None;
                });
                loop {
                    if self.quitting.load(Ordering::Relaxed) {
                        break;
                    }
                    if !self.visible() {
                        break;
                    }
                    let Some(result) = pages.next() else { break };
                    let page = match result {
                        Ok(page) => page,
                        Err(err) => {
                            error = Some(err);
                            break;
                        }
                    };
                    let provider_ids = routes
                        .as_ref()
                        .map(|routes| routes.page(&page))
                        .transpose()?
                        .unwrap_or_default();
                    let expected = cursor.clone();
                    let done = page.complete;
                    if page.reset {
                        skipped = 0;
                    }
                    skipped += page.skipped;
                    cursor.stamp = done.then(|| stamp.clone());
                    cursor.position = page.position.clone();
                    cursor.unsupported = false;
                    cursor.last_read_ms = Some((self.clock)());
                    cursor.skipped = skipped;
                    let changes = writer.write(|store| -> StoreResult<_> {
                        if history::preferences(store)?.get(source.id) == Some(&false)
                            || store.history_cursor(source.id)? != expected
                        {
                            return Ok(None);
                        }
                        store
                            .apply_history_page_with_routes(source.id, page, &cursor, &provider_ids)
                            .map(Some)
                    })?;
                    let Some(changes) = changes else {
                        cursor = expected;
                        break;
                    };
                    self.stats_dirty = true;
                    changed |= changes.changed();
                    inserted += changes.inserted;
                    if done {
                        break;
                    }
                }
            }
        }
        if changed {
            self.state.invalidate_usage();
            let _ = self.state.sync.send(Request::HistoryUsageChanged(inserted));
        }
        if let Some(err) = error {
            if matches!(err, ReadError::Unsupported) {
                cursor.stamp = Some(stamp.clone());
                cursor.unsupported = true;
                cursor.last_read_ms = Some((self.clock)());
                writer.write(|store| -> StoreResult<()> {
                    if history::preferences(store)?.get(source.id) != Some(&false) {
                        store.record_history_cursor(source.id, &cursor)?;
                    }
                    Ok(())
                })?;
            }
            self.failed(source.id, err);
            self.update(source.id, |row| row.last_read_ms = cursor.last_read_ms);
        } else if cursor.stamp.as_ref() == Some(stamp) {
            self.update(source.id, |row| {
                row.status = Status::NothingToImport;
                row.last_read_ms = cursor.last_read_ms;
                row.note = skipped_note(skipped);
            });
        }
        Ok(changed)
    }

    fn failed(&mut self, id: &str, error: ReadError) {
        self.update(id, |row| {
            row.status = match error {
                ReadError::Unsupported => Status::Unsupported,
                ReadError::Read => Status::Error,
            };
            row.note = Some(error.to_string());
        });
    }

    fn update(&mut self, id: &str, change: impl FnOnce(&mut HistorySource)) {
        if let Ok(mut cache) = self.state.history.write() {
            if let Some(row) = cache.iter_mut().find(|row| row.id == id) {
                let previous = row.clone();
                change(row);
                self.events.pending |= *row != previous;
            }
        }
        self.events.flush(self.app, self.state);
    }
}

fn skipped_note(skipped: u64) -> Option<String> {
    (skipped > 0).then(|| format!("{skipped} rows skipped"))
}

fn refresh_usage(state: &AppState, reader: &Store) -> StoreResult<()> {
    let previous = crate::history::cached(state).unwrap_or_default();
    let mut sources = previous.clone();
    for source in &mut sources {
        history::update_usage(reader, source)?;
    }
    if let Ok(mut cache) = state.history.write() {
        // Keep a switch committed by the command while this read was in flight.
        for ((current, previous), next) in cache.iter_mut().zip(previous).zip(sources) {
            if *current == previous {
                *current = next;
            }
        }
    }
    Ok(())
}

#[test]
fn worker_keeps_sixty_day_old_history_through_retention_and_rescan(
) -> Result<(), Box<dyn std::error::Error>> {
    use tauri::test::{mock_builder, mock_context, noop_assets};
    use tokencup_store::UsageFilter;

    let dir = tempfile::tempdir()?;
    let magpie = dir.path().join("usage.jsonl");
    std::fs::write(
        &magpie,
        include_bytes!("../../../../../fixtures/history/magpie.jsonl"),
    )?;
    let cc_switch = dir.path().join("tracker.db");
    std::fs::write(
        &cc_switch,
        include_bytes!("../../../../../fixtures/history/cc-switch-archived.db.fixture"),
    )?;
    let (state, workers, _) = AppState::open(dir.path().join("history.db"))?;
    let app = mock_builder().build(mock_context(noop_assets()))?;
    let mut events = Events::default();
    let latest = chrono::DateTime::parse_from_rfc3339("2026-10-15T10:00:01Z")?.timestamp_millis();
    let day = 86_400_000;
    let now = latest + 60 * day;
    let mut pass = Pass {
        app: app.handle(),
        state: &state,
        quitting: &AtomicBool::new(false),
        events: &mut events,
        stats_dirty: true,
        no_routes: &mut None,
        visible_until: None,
        is_visible: &|| true,
        clock: &|| now,
    };
    let mut adapters = || {
        SOURCES
            .iter()
            .map(|source| {
                let path = match source.id {
                    "cc-switch" => cc_switch.clone(),
                    "magpie" => magpie.clone(),
                    _ => dir.path().join(source.id),
                };
                source.adapter_at(&path)
            })
            .collect()
    };
    pass.run(&mut adapters)?;

    let check = || -> Result<_, Box<dyn std::error::Error>> {
        let reader = Store::open_read_only(&state.db)?;
        let (tokens, cost, requests) =
            reader.rollup_usage_totals("", "z", UsageFilter::default())?;
        assert_eq!((tokens.total(), requests), (372, 4));
        assert!(cost > 0.0);
        let sources = crate::history::cached(&state)?;
        for (id, sessions) in [("cc-switch", 1), ("magpie", 2)] {
            let source = sources
                .iter()
                .find(|source| source.id == id)
                .ok_or("Missing tracker status")?;
            assert_eq!(source.status, Status::Imported);
            assert_eq!(source.imported_units, sessions);
            assert_eq!(source.imported_events, 2);
            assert_eq!(source.last_read_ms, Some(now));
            assert!(source.imported_cost_usd > 0.0);
        }
        Ok((
            reader.history_cursor("cc-switch")?,
            reader.history_cursor("magpie")?,
            cost,
        ))
    };
    let original = check()?;
    {
        let mut writer = state.lock_writer()?;
        assert_eq!(writer.prune_events_before(now - 30 * day)?, 0);
    }
    pass.stats_dirty = false;
    let tomorrow = || now + day;
    pass.clock = &tomorrow;
    pass.run(&mut adapters)?;
    assert!(check()? == original);
    let changes: Vec<_> = workers
        .sync
        .try_iter()
        .filter(|request| !matches!(request, Request::QuotaSharesPending))
        .collect();
    assert!(matches!(
        changes.as_slice(),
        [
            Request::HistoryUsageChanged(2),
            Request::HistoryUsageChanged(2)
        ]
    ));
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().append(true).open(&magpie)?;
        writeln!(
            file,
            r#"{{"t":"2026-10-15T10:00:32Z","agent":"codex","session":"fixture-add","rid":"fixture-add","model":"gpt-5","in":5,"out":2}}"#
        )?;
    }
    pass.run(&mut adapters)?;
    let sources = crate::history::cached(&state)?;
    let updated = sources
        .iter()
        .find(|source| source.id == "magpie")
        .ok_or("Missing tracker status")?;
    assert_eq!(updated.imported_events, 3);
    assert_eq!(updated.last_read_ms, Some(now + day));
    assert!(matches!(
        workers
            .sync
            .try_iter()
            .find(|request| !matches!(request, Request::QuotaSharesPending)),
        Some(Request::HistoryUsageChanged(1))
    ));
    Ok(())
}
