use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokencup_model::{
    Harness, ManualPrice, ManualPriceInput, PriceError, PriceSource, PriceStatus, PriceTableSource,
    UsageUpdated,
};
use tokencup_pricing::schedule::{Schedule, DAY_MS};
use tokencup_pricing::{
    fetch_snapshot_for, CatalogFetcher, CatalogSource, ModelPrice, PriceBook, PriceSnapshot,
    PriceTable, PublicFetcher,
};
use tokencup_store::prices::Catalog;
use tokencup_store::{Store, StoreResult};
use tokio::sync::oneshot;

use crate::state::{now_ms, store_error, AppState, CommandResult, USAGE_UPDATED};
use crate::sync::Request as SyncRequest;

const ATTEMPT: &str = "prices:attempt";
type Reply = oneshot::Sender<CommandResult<PriceStatus>>;

pub(crate) enum Request {
    Wake,
    Refresh(Reply),
    Manual(String, Option<Harness>, Option<ManualPriceInput>, Reply),
    Stop,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Attempt {
    ms: Option<i64>,
    error: Option<PriceError>,
}

pub(crate) struct PriceRuntime {
    send: Sender<Request>,
    wake_pending: AtomicBool,
    online: AtomicBool,
    status: RwLock<PriceStatus>,
    book: RwLock<Arc<PriceBook>>,
}

impl PriceRuntime {
    pub(crate) fn new(writer: &mut Store, online: bool) -> StoreResult<(Self, Receiver<Request>)> {
        let catalog = writer.price_catalog()?;
        let manual = writer.price_manual()?;
        let book = catalog.book(&manual);
        let status = status_of(&catalog, manual, attempt(writer)?);
        writer.set_pricer(Arc::clone(&book) as Arc<dyn tokencup_model::Pricer>);
        let (send, receive) = mpsc::channel();
        Ok((
            Self {
                send,
                wake_pending: AtomicBool::new(false),
                online: AtomicBool::new(online),
                status: RwLock::new(status),
                book: RwLock::new(book),
            },
            receive,
        ))
    }

    pub(crate) fn wake(&self) {
        if !self.wake_pending.swap(true, Ordering::AcqRel) {
            let _ = self.send.send(Request::Wake);
        }
    }

    pub(crate) fn stop(&self) {
        self.online.store(false, Ordering::Release);
        let _ = self.send.send(Request::Stop);
    }

    pub(crate) fn set_online(&self, enabled: bool) {
        if self.online.swap(enabled, Ordering::AcqRel) != enabled {
            self.wake();
        }
    }

    fn online(&self) -> bool {
        self.online.load(Ordering::Acquire)
    }

    fn status(&self) -> CommandResult<PriceStatus> {
        let mut status = self
            .status
            .read()
            .map_err(|_| "Price status unavailable")?
            .clone();
        if !self.online() {
            status.last_error = Some(PriceError::Disabled);
        }
        Ok(status)
    }

    pub(crate) fn book(&self) -> Arc<PriceBook> {
        Arc::clone(
            &self
                .book
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

fn attempt(store: &Store) -> StoreResult<Attempt> {
    Ok(match store.kv_get(ATTEMPT)? {
        Some(attempt) => attempt,
        None => Attempt {
            ms: store.kv_get("prices_last_attempt_ms")?,
            error: None,
        },
    })
}

fn status_of(catalog: &Catalog, manual: Vec<ManualPrice>, attempt: Attempt) -> PriceStatus {
    PriceStatus {
        updated_ms: catalog
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.fetched_ms),
        source: Some(
            catalog
                .snapshot
                .as_ref()
                .map_or(PriceTableSource::Bundled, |snapshot| {
                    if catalog.from_peer {
                        PriceTableSource::Peer
                    } else {
                        snapshot.source
                    }
                }),
        ),
        last_attempt_ms: attempt.ms,
        last_error: attempt.error,
        manual,
        ..PriceStatus::default()
    }
}

pub(crate) fn import_legacy_cache(writer: &mut Store, path: &Path) -> StoreResult<()> {
    if writer.price_catalog()?.snapshot.is_some() || !path.is_file() {
        return Ok(());
    }
    let Ok(rows) = PriceTable::load(path) else {
        log::warn!("Could not read the cached price table");
        return Ok(());
    };
    let fetched_ms = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map_or_else(
            |_| now_ms(),
            |at| {
                chrono::DateTime::<chrono::Utc>::from(at)
                    .timestamp_millis()
                    .min(now_ms())
            },
        );
    let catalog = Catalog {
        snapshot: Some(PriceSnapshot {
            rows,
            fetched_ms,
            source: PriceTableSource::ModelsDev,
        }),
        from_peer: false,
    };
    let book = catalog.book(&writer.price_manual()?);
    writer.install_prices(Some(&catalog), None, book, &[])?;
    if attempt(writer)?.ms.is_none() {
        writer.kv_set(
            ATTEMPT,
            &Attempt {
                ms: Some(fetched_ms),
                error: None,
            },
        )?;
    }
    Ok(())
}

struct EnabledFetcher<'a> {
    runtime: &'a PriceRuntime,
    client: Option<PublicFetcher>,
}

impl CatalogFetcher for EnabledFetcher<'_> {
    fn get(&mut self, source: CatalogSource) -> Result<Vec<u8>, PriceError> {
        if !self.runtime.online() {
            return Err(PriceError::Disabled);
        }
        if source == CatalogSource::ModelsDev {
            self.client = None;
        }
        self.client
            .get_or_insert_with(PublicFetcher::new)
            .get(source)
    }
}

struct Worker<'a> {
    state: &'a AppState,
    reader: Store,
    catalog: Catalog,
    manual: Vec<ManualPrice>,
    book: Arc<PriceBook>,
    attempt: Attempt,
    schedule: Schedule,
    upgrade_at: Option<Instant>,
}

impl Worker<'_> {
    fn scan_unlisted(&mut self, now: i64, startup: bool) -> StoreResult<()> {
        let models = self.reader.price_unlisted(&self.book)?;
        let mut status = status_of(&self.catalog, self.manual.clone(), self.attempt);
        for entry in models {
            let model = entry.model;
            let first = if startup && entry.last_seen_ms > now - DAY_MS {
                entry.last_seen_ms
            } else {
                model.first_seen_ms
            };
            self.schedule
                .observe(model.harness, model.model.clone(), first, now);
            status.unlisted.push(model);
        }
        if startup {
            for (key, first) in self.reader.legacy_unlisted_since(now - DAY_MS)? {
                self.schedule.observe(key.harness, key.model, first, now);
            }
        }
        self.schedule.retain(|harness, model| {
            matches!(
                self.book.resolve(harness, model).source,
                PriceSource::Estimated | PriceSource::None
            )
        });
        *self
            .state
            .prices
            .status
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = status;
        Ok(())
    }

    fn install(
        &mut self,
        catalog: Catalog,
        manual: Vec<ManualPrice>,
        is_snapshot: bool,
    ) -> StoreResult<()> {
        let book = catalog.book(&manual);
        let differs = |key: &tokencup_store::prices::ModelKey| {
            self.book.resolve(key.harness, &key.model) != book.resolve(key.harness, &key.model)
        };
        // Compare the used models outside the writer lock. Catch models arriving
        // between the read and publication before ingest switches to the new book.
        let inventory: std::collections::HashSet<_> =
            self.reader.price_models()?.into_iter().collect();
        let changed = inventory
            .iter()
            .filter(|key| differs(key))
            .cloned()
            .collect::<Vec<_>>();
        let affected = {
            let mut writer = self
                .state
                .writer
                .lock()
                .map_err(|_| tokencup_store::StoreError::WriterUnavailable)?;
            let mut changed = changed;
            let mut late = writer
                .price_arrivals()?
                .into_iter()
                .filter(|key| !inventory.contains(key) && differs(key))
                .collect();
            changed.append(&mut late);
            writer.install_prices(
                is_snapshot.then_some(&catalog),
                (!is_snapshot).then_some(manual.as_slice()),
                Arc::clone(&book),
                &changed,
            )?;
            *self
                .state
                .prices
                .book
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::clone(&book);
            !changed.is_empty()
        };
        if affected {
            self.state.analytics.invalidate();
        }
        self.catalog = catalog;
        self.manual = manual;
        self.book = book;
        if is_snapshot {
            self.state.devices.notify_changed();
        }
        Ok(())
    }

    fn accept_snapshot(&mut self, snapshot: PriceSnapshot, from_peer: bool) -> StoreResult<()> {
        if self
            .catalog
            .snapshot
            .as_ref()
            .is_none_or(|old| snapshot.fetched_ms > old.fetched_ms)
        {
            self.install(
                Catalog {
                    snapshot: Some(snapshot),
                    from_peer,
                },
                self.manual.clone(),
                true,
            )?;
        }
        Ok(())
    }

    fn manual(
        &mut self,
        model: &str,
        harness: Option<Harness>,
        price: Option<ManualPriceInput>,
    ) -> StoreResult<()> {
        let key = PriceBook::manual_key(model);
        if key.is_empty() || key.len() > 512 || key.chars().any(char::is_control) {
            return Err(tokencup_store::StoreError::Price("Invalid model ID"));
        }
        if let Some(price) = &price {
            ModelPrice::from(price).validate().map_err(|_| {
                tokencup_store::StoreError::Price("Prices must be finite and nonnegative")
            })?;
        }
        let mut manual = self.manual.clone();
        let previous = manual
            .iter()
            .position(|p| p.harness == harness && PriceBook::manual_key(&p.model) == key);
        if previous
            .and_then(|index| manual.get(index))
            .map(|p| &p.price)
            == price.as_ref()
        {
            return Ok(());
        }
        if let Some(index) = previous {
            manual.remove(index);
        }
        if let Some(price) = price {
            manual.push(ManualPrice {
                model: model.trim().into(),
                harness,
                price,
                set_ms: now_ms(),
            });
        }
        manual.sort_by(|a, b| (&a.model, a.harness).cmp(&(&b.model, b.harness)));
        self.install(self.catalog.clone(), manual, false)
    }

    fn fetch(&mut self, now: i64, fetcher: &mut impl CatalogFetcher) -> StoreResult<()> {
        if !self.state.prices.online() {
            return Ok(());
        }
        self.schedule.attempted(now);
        self.attempt.ms = Some(now);
        self.attempt.error = None;
        self.persist_attempt()?;
        let fetched = fetch_snapshot_for(true, now, fetcher, self.schedule.pending_public(now));
        match fetched {
            Ok(mut snapshot) if self.state.prices.online() => {
                snapshot.fetched_ms = now_ms();
                self.accept_snapshot(snapshot, false)?;
            }
            Ok(_) | Err(PriceError::Disabled) => {}
            Err(error) => {
                self.attempt.error = Some(error);
                log::warn!("Public model price refresh failed ({error:?})");
            }
        }
        self.persist_attempt()
    }

    fn persist_attempt(&self) -> StoreResult<()> {
        self.state
            .writer
            .lock()
            .map_err(|_| tokencup_store::StoreError::WriterUnavailable)?
            .kv_set(ATTEMPT, &self.attempt)
    }

    fn drain(&mut self, changed: &mut bool, forced: bool) -> StoreResult<bool> {
        while forced || self.state.is_usage_visible() {
            let Some(batch) = self.reader.next_price_batch(&self.book)? else {
                return Ok(true);
            };
            *changed |= self.write(batch)? != 0;
            std::thread::yield_now();
        }
        Ok(false)
    }

    fn write(&self, batch: tokencup_store::prices::PriceBatch) -> StoreResult<usize> {
        self.state
            .writer
            .lock()
            .map_err(|_| tokencup_store::StoreError::WriterUnavailable)?
            .apply_price_batch(batch, &self.book)
    }

    fn upgrade(&mut self) -> StoreResult<bool> {
        if !self.state.is_usage_visible() {
            self.upgrade_at = None;
            return Ok(false);
        }
        // Pacing uses the same 2% CPU duty cycle as the schema replay policy.
        if self
            .state
            .live_sessions
            .read()
            .is_ok_and(|sessions| !sessions.is_empty())
        {
            self.upgrade_at = Some(Instant::now() + Duration::from_secs(2));
            return Ok(false);
        }
        let start = Instant::now();
        let Some(batch) = self.reader.next_price_upgrade(&self.book)? else {
            self.upgrade_at = None;
            return Ok(false);
        };
        let changed = self.write(batch)? != 0;
        self.upgrade_at = Some(
            start
                + start
                    .elapsed()
                    .saturating_mul(50)
                    .max(Duration::from_millis(10)),
        );
        Ok(changed)
    }
}

pub(crate) fn run<R: Runtime>(app: AppHandle<R>, requests: Receiver<Request>) {
    crate::devices::lower_priority();
    let state = app.state::<AppState>();
    let mut fetcher = EnabledFetcher {
        runtime: &state.prices,
        client: None,
    };
    if let Err(error) = run_worker(&state, requests, &mut fetcher, || {
        publish_usage(&app, &state)
    }) {
        log::warn!("Price worker stopped: {}", store_error(error));
    }
}

fn run_worker(
    state: &AppState,
    requests: Receiver<Request>,
    fetcher: &mut impl CatalogFetcher,
    mut usage_updated: impl FnMut(),
) -> StoreResult<()> {
    let reader = Store::open_read_only(&state.db)?;
    let attempt = attempt(&reader)?;
    let mut schedule = Schedule::default();
    schedule.last_attempt_ms = attempt.ms;
    let mut worker = Worker {
        state,
        catalog: reader.price_catalog()?,
        manual: reader.price_manual()?,
        book: state.prices.book(),
        reader,
        attempt,
        schedule,
        upgrade_at: Some(Instant::now()),
    };
    state
        .writer
        .lock()
        .map_err(|_| tokencup_store::StoreError::WriterUnavailable)?
        .reconcile_unlisted_prices(&worker.book)?;
    worker.scan_unlisted(now_ms(), true)?;
    let mut repriced = false;
    let mut upgrade_changed = false;
    let mut request = Some(Request::Wake);
    loop {
        let mut reply = None;
        let process = (|| -> StoreResult<()> {
            if let Some(snapshot) = worker.reader.price_peer_inbox()? {
                worker.accept_snapshot(snapshot, true)?;
            }
            let now = now_ms();
            match request.take() {
                Some(Request::Wake) => {
                    state.prices.wake_pending.store(false, Ordering::Release);
                    worker.scan_unlisted(now, false)?;
                    if worker.upgrade_at.is_none()
                        && state.is_usage_visible()
                        && worker.reader.price_upgrade_pending()?
                    {
                        worker.upgrade_at = Some(Instant::now());
                    }
                }
                Some(Request::Refresh(response)) => {
                    reply = Some(response);
                    worker.fetch(now, fetcher)?;
                }
                Some(Request::Manual(model, harness, price, response)) => {
                    reply = Some(response);
                    worker.manual(&model, harness, price)?;
                }
                _ => {}
            }
            if reply.is_none()
                && worker
                    .schedule
                    .next(now, state.prices.online() && state.is_usage_visible())
                    .is_some_and(|at| at <= now)
            {
                worker.fetch(now, fetcher)?;
            }
            if worker.upgrade_at.is_some_and(|at| at <= Instant::now()) {
                upgrade_changed |= worker.upgrade()?;
            }
            let drained = worker.drain(&mut repriced, reply.is_some())?;
            if drained && repriced || (upgrade_changed && !worker.reader.price_upgrade_pending()?) {
                usage_updated();
                repriced = false;
                upgrade_changed = false;
            }
            worker.scan_unlisted(now_ms(), false)?;
            Ok(())
        })();
        let failed = process.is_err();
        if let Some(reply) = reply {
            let result = process
                .map_err(store_error)
                .and_then(|()| state.prices.status());
            let _ = reply.send(result);
        } else if let Err(error) = process {
            log::warn!("Price maintenance failed: {}", store_error(error));
        }
        let now = now_ms();
        let fetch_at = worker
            .schedule
            .next(now, state.prices.online() && state.is_usage_visible());
        let wait = if failed {
            Some(Duration::from_secs(5))
        } else {
            fetch_at
                .map(|at| Duration::from_millis(at.saturating_sub(now).max(0) as u64))
                .into_iter()
                .chain(
                    worker
                        .upgrade_at
                        .map(|at| at.saturating_duration_since(Instant::now())),
                )
                .min()
        };
        let recv = wait.map_or_else(
            || requests.recv().map_err(|_| RecvTimeoutError::Disconnected),
            |wait| requests.recv_timeout(wait),
        );
        request = match recv {
            Ok(Request::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(request) => Some(request),
            Err(RecvTimeoutError::Timeout) => None,
        };
    }
    Ok(())
}

fn publish_usage<R: Runtime>(app: &AppHandle<R>, state: &AppState) {
    state.invalidate_usage();
    let _ = state.sync.send(SyncRequest::PricesRepriced);
    let _ = app.emit(
        USAGE_UPDATED,
        UsageUpdated {
            ts_ms: now_ms(),
            new_events: 0,
            harnesses: Vec::new(),
        },
    );
}

#[tauri::command]
pub fn get_price_status(state: tauri::State<'_, AppState>) -> CommandResult<PriceStatus> {
    state.prices.status()
}

#[tauri::command]
pub async fn refresh_prices<R: Runtime>(app: AppHandle<R>) -> CommandResult<PriceStatus> {
    let state = app.state::<AppState>();
    if !state.prices.online() {
        return state.prices.status();
    }
    submit(&state.prices, Request::Refresh).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn set_manual_price<R: Runtime>(
    app: AppHandle<R>,
    model: String,
    harness: Option<Harness>,
    price: Option<ManualPriceInput>,
) -> CommandResult<PriceStatus> {
    let state = app.state::<AppState>();
    submit(&state.prices, |reply| {
        Request::Manual(model, harness, price, reply)
    })
    .await
}

async fn submit(
    runtime: &PriceRuntime,
    request: impl FnOnce(Reply) -> Request,
) -> CommandResult<PriceStatus> {
    let (send, result) = oneshot::channel();
    runtime
        .send
        .send(request(send))
        .map_err(|_| "Price worker unavailable")?;
    result.await.map_err(|_| "Price worker stopped")?
}

#[cfg(test)]
mod tests {
    use tokencup_model::{TokenCounts, UsageEvent, UsageSink};

    use super::*;

    const MODEL: &str = "claude-opus-5-6";

    fn event(model: &str) -> UsageEvent {
        UsageEvent {
            id: model.into(),
            harness: Harness::Codex,
            session_id: "fixture".into(),
            model: model.into(),
            ts_ms: now_ms(),
            tokens: TokenCounts {
                input: 100,
                ..Default::default()
            },
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: vec![],
            is_error: false,
            is_subagent: false,
            capture: Default::default(),
            cwd: None,
            git_branch: None,
            project_id: None,
        }
    }

    struct FixtureFetcher {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        pause: Option<(Sender<()>, Receiver<()>)>,
    }

    impl CatalogFetcher for FixtureFetcher {
        fn get(&mut self, source: CatalogSource) -> Result<Vec<u8>, PriceError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if let Some((started, release)) = self.pause.take() {
                started.send(()).unwrap();
                release.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            Ok(match source {
                CatalogSource::ModelsDev => {
                    include_bytes!("../../../../fixtures/pricing/b96-models-dev.json").to_vec()
                }
                _ => include_bytes!("../../../../fixtures/pricing/b96-litellm.json").to_vec(),
            })
        }
    }

    #[test]
    fn fixture_refresh_reprices_once_and_status_reads_without_the_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("price-command.db");
        let mut writer = Store::open(&path).unwrap();
        writer
            .kv_set(
                ATTEMPT,
                &Attempt {
                    ms: Some(now_ms()),
                    error: None,
                },
            )
            .unwrap();
        drop(writer);
        let (state, workers, _) = AppState::open(path).unwrap();
        {
            let mut writer = state.writer.lock().unwrap();
            writer
                .insert_events(vec![event(MODEL), event("private-fixture")])
                .unwrap();
            assert_eq!(
                writer.price_unlisted(&state.prices.book()).unwrap().len(),
                2
            );
        }

        let state = Arc::new(state);
        let counts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let updates = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (started, start) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let worker = {
            let state = Arc::clone(&state);
            let mut fetcher = FixtureFetcher {
                calls: Arc::clone(&counts),
                pause: Some((started, released)),
            };
            let updates = Arc::clone(&updates);
            std::thread::spawn(move || {
                run_worker(&state, workers.prices, &mut fetcher, || {
                    updates.fetch_add(1, Ordering::Relaxed);
                })
                .unwrap();
            })
        };
        let refresh = || {
            let (reply, status) = oneshot::channel();
            state.prices.send.send(Request::Refresh(reply)).unwrap();
            status.blocking_recv().unwrap().unwrap()
        };

        let (reply, result) = oneshot::channel();
        state.prices.send.send(Request::Refresh(reply)).unwrap();
        start.recv_timeout(Duration::from_secs(2)).unwrap();
        {
            let writer = state
                .writer
                .try_lock()
                .expect("fetch leaves the ingest writer available");
            assert!(writer.price_unlisted(&state.prices.book()).unwrap().len() > 1);
        }
        release.send(()).unwrap();
        let status = result.blocking_recv().unwrap().unwrap();
        assert_eq!(status.source, Some(PriceTableSource::ModelsDev));
        assert_eq!(status.unlisted.len(), 1);
        assert_eq!(updates.load(Ordering::Relaxed), 1);
        assert_eq!(counts.load(Ordering::Relaxed), 2);
        refresh();
        assert_eq!(updates.load(Ordering::Relaxed), 1);
        state.prices.set_online(false);
        assert_eq!(refresh().last_error, Some(PriceError::Disabled));
        assert_eq!(counts.load(Ordering::Relaxed), 4);

        let read_times = {
            let _writer = state.writer.lock().unwrap();
            let mut samples = (0..1_000)
                .map(|_| {
                    let start = Instant::now();
                    assert_eq!(state.prices.status().unwrap().unlisted.len(), 1);
                    start.elapsed()
                })
                .collect::<Vec<_>>();
            samples.sort_unstable();
            samples
        };
        println!(
            "b96 price_status_p95_us={:.3}",
            read_times[949].as_secs_f64() * 1e6
        );
        state.prices.stop();
        worker.join().unwrap();
    }

    #[test]
    fn startup_repairs_unpriced_b96_rows_once_while_offline() {
        const ASTRA: &str = "gpt-6.3-astra";
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("startup-prices.db");
        let mut writer = Store::open(&db).unwrap();
        writer
            .insert_events(vec![event(ASTRA), event("private-fixture")])
            .unwrap();
        drop(writer);

        for expected_updates in [1, 0] {
            let (state, workers, _) = AppState::open(db.clone()).unwrap();
            state.prices.set_online(false);
            state.set_usage_visible(true);
            let (reply, status) = oneshot::channel();
            state.prices.send.send(Request::Refresh(reply)).unwrap();
            state.prices.stop();
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let mut fetcher = FixtureFetcher {
                calls: Arc::clone(&calls),
                pause: None,
            };
            let mut updates = 0;
            run_worker(&state, workers.prices, &mut fetcher, || updates += 1).unwrap();
            assert_eq!(updates, expected_updates);
            assert_eq!(calls.load(Ordering::Relaxed), 0);
            assert_eq!(status.blocking_recv().unwrap().unwrap().unlisted.len(), 1);
            let reader = Store::open_read_only(&db).unwrap();
            let rows = reader
                .rollup_groups("2000-01-01", "2100-01-01", Default::default())
                .unwrap();
            let astra = rows.iter().find(|r| r.model == ASTRA).unwrap();
            assert!((astra.cost_usd - 0.0008).abs() < 1e-9);
            assert_eq!(astra.unpriced_requests, 0);
        }
    }
}
