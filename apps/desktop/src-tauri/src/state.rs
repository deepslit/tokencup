use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, RwLock, TryLockError};
use std::time::{Duration, Instant};

use chrono::Utc;
use tauri::ipc::{InvokeResponseBody, IpcResponse};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokencup_insights::{settings, Ctx, RecentRequestSpeeds, SubscriptionCache, SyncSource};
use tokencup_model::{
    AppSettings, Harness, LiveSession, LiveStats, QuotaShares, QuotaView, SyncStatus,
};
use tokencup_quota::ClaudeApi;
use tokencup_resources::ResourceSampler;
use tokencup_store::{Store, StoreError, StoreResult};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{devices::DeviceSync, git, live_sessions, providers, quota, sync, windows, wrapped};

pub const USAGE_UPDATED: &str = "usage://updated";
pub const QUOTA_UPDATED: &str = "quota://updated";
pub const QUOTA_SHARES_UPDATED: &str = "quota-shares://updated";
pub const SETTINGS_CHANGED: &str = "settings://changed";

const READ_CONNECTIONS: usize = 4;
const FOREGROUND_READ_CONNECTIONS: usize = 2;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const SLOW_READ: Duration = Duration::from_millis(100);

pub type CommandResult<T> = Result<T, String>;

pub struct AppState {
    pub(crate) claude_otel: crate::otel::Control,
    pub(crate) codex_otel: crate::otel::Control,
    pub(crate) otel_hub: crate::otel::Hub,
    pub db: PathBuf,
    pub(crate) startup_started: Instant,
    pub(crate) migrations_applied: u32,
    pub writer: Mutex<Store>,
    pub(crate) project_path_refresh: Mutex<()>,
    pub sync: mpsc::Sender<sync::Request>,
    pub git: git::GitRuntime,
    pub quota: mpsc::Sender<quota::Request>,
    pub(crate) prices: crate::prices::PriceRuntime,
    metrics: mpsc::SyncSender<()>,
    pub(crate) metrics_dirty: AtomicBool,
    pub(crate) refreshing_live: AtomicBool,
    pub metrics_stopped: AtomicBool,
    pub usage_visible: Arc<AtomicBool>,
    pub(crate) live_ready: AtomicBool,
    pub status: Mutex<SyncProgress>,
    pub history: RwLock<Vec<tokencup_model::HistorySource>>,
    pub live: RwLock<(LiveStats, RecentRequestSpeeds)>,
    pub subscription_usage: SubscriptionCache,
    pub(crate) quota_shares: tokencup_insights::quota_share::Cache,
    pub(crate) analytics: crate::analytics::AnalyticsCache,
    pub(crate) overview: crate::analytics::AnalyticsCache,
    read_slots: Arc<Semaphore>,
    foreground_read_slots: Arc<Semaphore>,
    idle_readers: Mutex<Vec<Store>>,
    read_settings: RwLock<Option<CachedSettings>>,
    quota_response: Mutex<Option<QuotaResponse>>,
    share_response: Mutex<Option<ShareResponse>>,
    pub resources: Mutex<ResourceSampler>,
    pub live_sessions: RwLock<Vec<LiveSession>>,
    pub live_session_updates: mpsc::Sender<live_sessions::Request>,
    pub wrapped: Mutex<wrapped::WrappedState>,
    pub wrapped_visibility: Arc<tokencup_wrapped::ScanVisibility>,
    pub providers: providers::ProviderRuntime,
    pub(crate) devices: DeviceSync,
    // Serialize resolved Claude rekeys with login and backfill writes.
    pub(crate) claude_identity_revision: Mutex<u64>,
    settings_revision: AtomicU64,
}

struct CachedSettings {
    revision: u64,
    json: Option<String>,
    prefs: Arc<AppSettings>,
}

struct ShareResponse {
    shares: std::sync::Weak<QuotaShares>,
    body: InvokeResponseBody,
}

struct QuotaResponse {
    views: Vec<QuotaView>,
    body: InvokeResponseBody,
}

pub struct Workers {
    pub sync: mpsc::Receiver<sync::Request>,
    pub git: mpsc::Receiver<()>,
    pub quota: mpsc::Receiver<quota::Request>,
    pub(crate) prices: mpsc::Receiver<crate::prices::Request>,
    pub metrics: mpsc::Receiver<()>,
    pub live_sessions: mpsc::Receiver<live_sessions::Request>,
}

#[derive(Clone)]
pub struct SyncProgress {
    pub syncing: bool,
    pub sources: Vec<SyncSource>,
}

impl AppState {
    #[cfg(test)]
    pub fn open(db: PathBuf) -> StoreResult<(Self, Workers, AppSettings)> {
        Self::open_workers(db, [])
    }

    pub(crate) fn open_workers(
        db: PathBuf,
        claude: impl IntoIterator<Item = ClaudeApi>,
    ) -> StoreResult<(Self, Workers, AppSettings)> {
        let started = Instant::now();
        let mut writer = Store::open(&db)?;
        // The usage, quota, and device workers all start with this repaired history.
        for api in claude {
            let mut evidence_error = None;
            let upgrade = api.confirm_local_upgrade(|key, provisional, stamp, since| {
                settings::known_claude_login(&writer, key, provisional, stamp, since)
                    .unwrap_or_else(|error| {
                        evidence_error = Some(error);
                        false
                    })
            });
            if let Some(error) = evidence_error {
                return Err(error);
            }
            if let Some((provisional, real, stamp)) = upgrade {
                // Undo only a split recorded for this exact credential generation.
                if writer.claude_login_was_split(&real, &provisional, stamp)?
                    && !writer.claude_account_aliases()?.contains_key(&provisional)
                {
                    writer.rekey_claude_account(&provisional, &real)?;
                    // Normalize aliases before the quota worker takes its first cursor.
                    settings::apply_plan_dates(&mut writer, &[])?;
                }
            } else if let Some((old, plan, provisional, observed_ms)) = api.legacy_plan_mismatch() {
                writer.repair_legacy_claude_plan_identity(&old, plan, &provisional, observed_ms)?;
            }
        }
        crate::prices::import_legacy_cache(&mut writer, &db.with_file_name("prices.json"))?;
        Self::from_store(db, writer, started)
    }

    #[cfg(test)]
    pub(crate) fn open_replay(db: PathBuf) -> StoreResult<Self> {
        // `db` is a disposable backup copy: bring it to the current schema first, since the
        // user's running app may still be on an older one.
        drop(Store::open(&db)?);
        let reader = Store::open_read_only(&db)?;
        Self::from_store(db, reader, Instant::now()).map(|(state, _, _)| state)
    }

    fn from_store(
        db: PathBuf,
        mut writer: Store,
        startup_started: Instant,
    ) -> StoreResult<(Self, Workers, AppSettings)> {
        let settings = settings::load(&writer)?;
        let (prices, prices_rx) =
            crate::prices::PriceRuntime::new(&mut writer, settings.prices_online.unwrap_or(true))?;
        let history = crate::history::initial(&writer)?;
        let devices = DeviceSync::new(tokencup_peerdata::local_identity(&writer)?);
        let now = now_ms();
        let subscription_usage = SubscriptionCache::load(&writer, now)?;
        let sources = Harness::ALL
            .into_iter()
            .map(|harness| {
                Ok(SyncSource {
                    harness,
                    detected: false,
                    last_sync_ms: writer.last_source_sync_ms(harness)?,
                    last_error: None,
                })
            })
            .collect::<StoreResult<_>>()?;
        let (sync, sync_rx) = mpsc::channel();
        let (git, git_rx) = git::GitRuntime::new(
            &writer,
            tokencup_store::git::enabled_projects(&settings),
            now,
        )?;
        let (quota, quota_rx) = mpsc::channel();
        let (metrics, metrics_rx) = mpsc::sync_channel(1);
        let (live_session_updates, live_sessions_rx) = mpsc::channel();
        Ok((
            Self {
                db,
                startup_started,
                migrations_applied: writer.migrations_applied(),
                claude_otel: crate::otel::Control::new(&writer, crate::otel::Source::Claude)?,
                codex_otel: crate::otel::Control::new(&writer, crate::otel::Source::Codex)?,
                otel_hub: Default::default(),
                writer: Mutex::new(writer),
                project_path_refresh: Mutex::new(()),
                sync,
                git,
                quota,
                prices,
                metrics,
                metrics_dirty: AtomicBool::new(true),
                refreshing_live: AtomicBool::new(false),
                metrics_stopped: AtomicBool::new(false),
                usage_visible: Arc::new(AtomicBool::new(false)),
                live_ready: AtomicBool::new(true),
                history: RwLock::new(history),
                subscription_usage,
                quota_shares: tokencup_insights::quota_share::Cache::default(),
                analytics: Default::default(),
                overview: Default::default(),
                read_slots: Arc::new(Semaphore::new(READ_CONNECTIONS)),
                foreground_read_slots: Arc::new(Semaphore::new(FOREGROUND_READ_CONNECTIONS)),
                idle_readers: Mutex::default(),
                read_settings: RwLock::default(),
                quota_response: Mutex::default(),
                share_response: Mutex::default(),
                resources: Mutex::default(),
                live_sessions: RwLock::default(),
                live_session_updates,
                wrapped: Mutex::default(),
                wrapped_visibility: Arc::default(),
                providers: providers::ProviderRuntime::default(),
                devices,
                claude_identity_revision: Mutex::default(),
                settings_revision: AtomicU64::new(0),
                status: Mutex::new(SyncProgress {
                    syncing: true,
                    sources,
                }),
                live: RwLock::new((
                    LiveStats {
                        ts_ms: now,
                        output_tokens_per_sec: 0.0,
                        output_by_harness: Some(Vec::new()),
                        refresh_pending: None,
                        tokens_per_sec_series: Vec::new(),
                        recent_output_tokens_per_sec: None,
                        session_output_tokens_per_sec: None,
                        active_sessions: 0,
                        today_cost_usd: 0.0,
                        estimated_cost_usd: None,
                        unpriced_requests: None,
                        today_tokens: 0,
                        last_event_ms: None,
                        tightest_quota: None,
                    },
                    RecentRequestSpeeds::default(),
                )),
            },
            Workers {
                sync: sync_rx,
                git: git_rx,
                quota: quota_rx,
                prices: prices_rx,
                metrics: metrics_rx,
                live_sessions: live_sessions_rx,
            },
            settings,
        ))
    }

    pub fn sync_status(&self) -> CommandResult<SyncStatus> {
        self.try_read(|ctx| self.read_sync_status(ctx))
    }

    pub fn read_sync_status(&self, ctx: &Ctx<'_>) -> CommandResult<SyncStatus> {
        let progress = self
            .status
            .lock()
            .map_err(|_| "Sync state unavailable")?
            .clone();
        tokencup_insights::sync_status(ctx, progress.syncing, &progress.sources)
            .map_err(store_error)
    }

    pub fn invalidate_live(&self) {
        self.metrics_dirty.store(true, Ordering::Release);
        let _ = self.metrics.try_send(());
    }

    pub(crate) fn is_usage_visible(&self) -> bool {
        self.usage_visible.load(Ordering::Acquire)
    }

    /// Publish window visibility from the main thread and wake workers on both edges.
    pub(crate) fn set_usage_visible(&self, visible: bool) {
        if self.is_usage_visible() != visible {
            if visible {
                self.live_ready.store(false, Ordering::Release);
            }
            self.usage_visible.store(visible, Ordering::Release);
            self.git.set_visible(visible);
            self.invalidate_live();
            self.prices.wake();
            let _ = self.sync.send(sync::Request::VisibilityChanged);
            let _ = self.quota.send(quota::Request::VisibilityChanged);
            let _ = self
                .live_session_updates
                .send(live_sessions::Request::VisibilityChanged);
            if !visible {
                // Dashboard responses can retain two 4 MiB caches after the
                // last WebView closes. Tray totals use their own reader.
                self.analytics.invalidate();
                self.overview.invalidate();
                self.git.cache.invalidate();
                if let Ok(mut readers) = self.idle_readers.lock() {
                    readers.clear();
                }
                if let Ok(writer) = self.writer.try_lock() {
                    let _ = writer.release_cached_pages();
                }
            }
        }
    }

    pub fn invalidate_usage(&self) {
        self.prices.wake();
        self.git.cache.invalidate();
        self.devices.local_usage_changed();
        self.invalidate_peer_usage();
    }

    pub(crate) fn invalidate_peer_usage(&self) {
        let _cpu = crate::cpu::measure("cache_invalidation");
        self.subscription_usage.invalidate();
        self.analytics.invalidate();
        let _ = self.sync.send(sync::Request::QuotaSharesPending);
        self.invalidate_live();
    }

    pub fn live_stats(&self) -> CommandResult<LiveStats> {
        self.live_stats_at(now_ms())
    }

    /// Cache hits stay on the dispatcher. A cold cache or pending publication
    /// without a usable median can require SQLite and belongs on a read worker.
    pub(super) fn immediate_live(&self, now: i64) -> CommandResult<Option<LiveStats>> {
        Ok(self
            .cached_live(now)?
            .filter(|row| !Self::needs_recent_read(row)))
    }

    fn needs_recent_read(live: &LiveStats) -> bool {
        live.session_output_tokens_per_sec.is_none() && live.refresh_pending == Some(true)
    }

    fn cached_live(&self, now: i64) -> CommandResult<Option<LiveStats>> {
        if self.metrics_stopped.load(Ordering::Acquire) || !self.live_ready.load(Ordering::Acquire)
        {
            return Ok(None);
        }
        let mut live = {
            let cache = self.live.read().map_err(|_| "Live usage unavailable")?;
            let (stats, speeds) = &*cache;
            let mut live = stats.clone();
            // An invalidation can reach the UI before its replacement snapshot.
            // Check under the read lock so publication cannot slip between the two.
            live.refresh_pending = (self.is_usage_visible()
                && (self.metrics_dirty.load(Ordering::Acquire)
                    || self.refreshing_live.load(Ordering::Acquire)))
            .then_some(true);
            if speeds.needs_aging(stats.ts_ms, now) {
                live.session_output_tokens_per_sec = speeds.median_at(now);
            }
            live
        };
        live.ts_ms = now;
        self.devices.add_today(&mut live);
        Ok(Some(live))
    }

    pub(super) fn live_stats_at(&self, now: i64) -> CommandResult<LiveStats> {
        // Recheck after scheduling. The worker may have published while we
        // waited. Cached day totals already include the device snapshot.
        if let Some(mut live) = self.cached_live(now)? {
            // No eligible timing sample is a valid cached result. The worker
            // ages the series. Only bridge the gap between a usage notification
            // and publication of its snapshot. A busy pool can use the cached
            // value and refresh_pending schedules a trailing UI read.
            if Self::needs_recent_read(&live) {
                if let Ok(permit) = Arc::clone(&self.read_slots).try_acquire_owned() {
                    self.read_with_permit(permit, |_, ctx| {
                        tokencup_insights::refresh_recent_live(ctx.store, now, &mut live)
                            .map_err(store_error)
                    })?;
                }
            }
            return Ok(live);
        }
        let stopped = self.metrics_stopped.load(Ordering::Acquire);
        // On first reveal the pool and metrics worker may be opening their
        // first SQLite handles concurrently. Reuse the already-open handle
        // only if it is completely idle. Never wait for a write or run the
        // stopped-worker rebuild while holding the ingestion lock.
        if !stopped
            && self.is_usage_visible()
            && self
                .idle_readers
                .try_lock()
                .is_ok_and(|readers| readers.is_empty())
        {
            if let Some(mut live) = self.try_initial_live(now)? {
                self.devices.add_today(&mut live);
                return Ok(live);
            }
        }
        let mut live = self.try_read(|ctx| {
            let usage = &self.subscription_usage;
            if stopped {
                usage.refresh_if_due(ctx.store, now).map_err(store_error)?;
            }
            usage
                .live_local(&Ctx {
                    now_ms: now,
                    ..*ctx
                })
                .map_err(store_error)
        })?;
        live.ts_ms = now;
        self.devices.add_today(&mut live);
        Ok(live)
    }

    fn try_initial_live(&self, now_ms: i64) -> CommandResult<Option<LiveStats>> {
        let Ok(store) = self.writer.try_lock() else {
            return Ok(None);
        };
        if !store.is_autocommit() {
            return Ok(None);
        }
        store
            .read_snapshot(|| {
                let settings = self.cached_settings(&store)?;
                self.subscription_usage.live_local(&Ctx {
                    store: &store,
                    settings: &settings,
                    now_ms,
                })
            })
            .map(Some)
            .map_err(store_error)
    }

    /// The insights cache validates revisions and window boundaries before
    /// returning this Arc. A weak reference cannot keep evicted rows alive.
    pub fn encode_shares(&self, shares: Arc<QuotaShares>) -> CommandResult<InvokeResponseBody> {
        let identity = Arc::downgrade(&shares);
        if let Ok(cached) = self.share_response.try_lock() {
            if let Some(hit) = cached
                .as_ref()
                .filter(|entry| entry.shares.ptr_eq(&identity))
            {
                return Ok(hit.body.clone());
            }
        }
        let body = shares.as_ref().body().map_err(|error| error.to_string())?;
        if matches!(&body, InvokeResponseBody::Json(json) if json.len() <= 1024 * 1024) {
            if let Ok(mut cached) = self.share_response.try_lock() {
                *cached = Some(ShareResponse {
                    shares: identity,
                    body: body.clone(),
                });
            }
        }
        Ok(body)
    }

    /// Reuse the encoding only when the freshly computed quota views still match.
    pub fn encode_quotas(&self, views: Vec<QuotaView>) -> CommandResult<InvokeResponseBody> {
        let encode = |views: &[QuotaView]| views.body().map_err(|error| error.to_string());
        let Ok(mut cached) = self.quota_response.try_lock() else {
            return encode(&views);
        };
        if let Some(previous) = cached.as_ref().filter(|previous| previous.views == views) {
            return Ok(previous.body.clone());
        }
        let body = encode(&views)?;
        *cached = Some(QuotaResponse {
            views,
            body: body.clone(),
        });
        Ok(body)
    }

    pub fn lock_writer(&self) -> CommandResult<MutexGuard<'_, Store>> {
        lock_with_timeout(&self.writer).ok_or_else(|| "Local database unavailable or busy".into())
    }

    pub(crate) fn settings_revision(&self) -> u64 {
        self.settings_revision.load(Ordering::Acquire)
    }

    pub fn next_settings_revision(&self) -> u64 {
        self.analytics.invalidate();
        self.settings_revision.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn try_read<T>(&self, query: impl FnOnce(&Ctx<'_>) -> CommandResult<T>) -> CommandResult<T> {
        let permit = Arc::clone(&self.read_slots)
            .try_acquire_owned()
            .map_err(|_| "Local database readers are busy")?;
        self.read_with_permit(permit, |_, ctx| query(ctx))
    }

    fn read_with_permit<T>(
        &self,
        _permit: OwnedSemaphorePermit,
        query: impl FnOnce(&Self, &Ctx<'_>) -> CommandResult<T>,
    ) -> CommandResult<T> {
        let started_visible = self.is_usage_visible();
        let idle = self
            .idle_readers
            .lock()
            .map_err(|_| "Local readers unavailable")?
            .pop();
        let mut store = match idle {
            Some(store) => store,
            None => Store::open_pooled_reader(&self.db).map_err(store_error)?,
        };
        store.set_pricer(self.prices.book());
        let result = store
            .read_snapshot(|| {
                let prefs = self.cached_settings(&store)?;
                Ok(query(
                    self,
                    &Ctx {
                        store: &store,
                        settings: &prefs,
                        now_ms: now_ms(),
                    },
                ))
            })
            .map_err(store_error)
            .and_then(std::convert::identity);
        // Queries own their snapshots. Drop a reader if a query left a
        // transaction open so it cannot retain a WAL read mark while idle.
        if store.is_autocommit() {
            let mut idle = self
                .idle_readers
                .lock()
                .map_err(|_| "Local readers unavailable")?;
            // Drop late UI reads after close. Keep at most one warm handle
            // for requests started in the tray (e.g. manual sync status).
            if self.is_usage_visible() || (!started_visible && idle.is_empty()) {
                idle.push(store);
            }
        }
        result
    }

    pub(crate) fn cached_settings(&self, store: &Store) -> StoreResult<Arc<AppSettings>> {
        let revision = self.settings_revision.load(Ordering::Acquire);
        store.read_snapshot(|| {
            // The stored value also catches writes by a second connection and
            // a settings commit whose caller failed before it could publish.
            let json = store.kv_json("settings")?;
            if let Some(prefs) = self.read_settings.read().ok().and_then(|cache| {
                cache
                    .as_ref()
                    .filter(|cached| cached.revision == revision && cached.json == json)
                    .map(|cached| Arc::clone(&cached.prefs))
            }) {
                return Ok(prefs);
            }
            let prefs = Arc::new(settings::load(store)?);
            if let Ok(mut cache) = self.read_settings.write() {
                if cache
                    .as_ref()
                    .is_none_or(|cached| cached.revision <= revision)
                {
                    *cache = Some(CachedSettings {
                        revision,
                        json,
                        prefs: Arc::clone(&prefs),
                    });
                }
            }
            Ok(prefs)
        })
    }
}

/// These locks can be held during I/O. Keep callers off an unbounded mutex wait.
pub fn lock_with_timeout<T>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(_)) => return None,
            Err(TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return None;
                }
                std::thread::sleep(remaining.min(Duration::from_millis(25)));
            }
        }
    }
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub fn store_error(error: StoreError) -> String {
    match error {
        StoreError::ProjectRule(message) | StoreError::Price(message) => message.into(),
        _ => "Local database operation failed".into(),
    }
}

pub fn read_ctx<T>(db: &Path, query: impl FnOnce(&Ctx<'_>) -> StoreResult<T>) -> CommandResult<T> {
    let store = Store::open_read_only(db).map_err(store_error)?;
    read_store(&store, query)
}

fn read_store<T>(
    store: &Store,
    query: impl FnOnce(&Ctx<'_>) -> StoreResult<T>,
) -> CommandResult<T> {
    let settings = settings::load(store).map_err(store_error)?;
    query(&Ctx {
        store,
        settings: &settings,
        now_ms: now_ms(),
    })
    .map_err(store_error)
}

pub async fn on_worker<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    run: impl FnOnce(&AppHandle<R>, &AppState) -> CommandResult<T> + Send + 'static,
) -> CommandResult<T> {
    let worker = tauri::async_runtime::spawn_blocking(move || run(&app, &app.state::<AppState>()));
    tokio::time::timeout(Duration::from_secs(120), worker)
        .await
        .map_err(|_| "Background operation is still running".to_owned())?
        .map_err(|_| "Background operation stopped".to_owned())?
}

pub async fn read<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    command: &'static str,
    query: impl FnOnce(&Ctx<'_>) -> StoreResult<T> + Send + 'static,
) -> CommandResult<T> {
    read_with_state(app, command, move |_, ctx| query(ctx).map_err(store_error)).await
}

pub async fn read_with_state<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    command: &'static str,
    query: impl FnOnce(&AppState, &Ctx<'_>) -> CommandResult<T> + Send + 'static,
) -> CommandResult<T> {
    timed_read(command, async move {
        // Wait asynchronously before starting a blocking task. Only checked
        // out readers occupy a worker thread.
        let state = app.state::<AppState>();
        let permits = Arc::clone(match command {
            "get_overview" | "get_quota_shares" | "get_quotas" | "get_sync_status" => {
                &state.foreground_read_slots
            }
            _ => &state.read_slots,
        });
        let permit = permits
            .acquire_owned()
            .await
            .map_err(|_| "Local readers unavailable")?;
        blocking_read(app, command, move |state| {
            state.read_with_permit(permit, query)
        })
        .await
    })
    .await
}

pub async fn on_read_worker<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    command: &'static str,
    run: impl FnOnce(&AppState) -> CommandResult<T> + Send + 'static,
) -> CommandResult<T> {
    timed_read(command, blocking_read(app, command, run)).await
}

async fn blocking_read<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    command: &'static str,
    run: impl FnOnce(&AppState) -> CommandResult<T> + Send + 'static,
) -> CommandResult<T> {
    tauri::async_runtime::spawn_blocking(move || {
        let _cpu = crate::cpu::measure(command);
        run(&app.state::<AppState>())
    })
    .await
    .map_err(|_| "Read worker stopped".to_owned())?
}

async fn timed_read<T>(
    command: &'static str,
    read: impl Future<Output = CommandResult<T>>,
) -> CommandResult<T> {
    let start = Instant::now();
    let result = tokio::time::timeout(READ_TIMEOUT, read).await;
    warn_if_slow_read(command, start);
    result.map_err(|_| format!("{command} timed out. Please retry."))?
}

pub fn warn_if_slow_read(command: &'static str, start: Instant) {
    let elapsed = start.elapsed();
    if elapsed > SLOW_READ {
        log::warn!(
            "Read {command} took {:.1} ms",
            elapsed.as_secs_f64() * 1_000.0
        );
    }
}

pub async fn write<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    change: impl FnOnce(&mut Store) -> StoreResult<T> + Send + 'static,
) -> CommandResult<T> {
    write_inner(app, change, false).await
}

pub async fn write_project<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    change: impl FnOnce(&mut Store) -> StoreResult<T> + Send + 'static,
) -> CommandResult<T> {
    write_inner(app, change, true).await
}

async fn write_inner<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    change: impl FnOnce(&mut Store) -> StoreResult<T> + Send + 'static,
    projects_changed: bool,
) -> CommandResult<T> {
    on_worker(app, move |_, state| {
        // Serialize visibility changes with Wrapped's final fingerprint check
        // and save. Always lock Wrapped before the writer, as in agent imports.
        let result = {
            let wrapped = projects_changed
                .then(|| {
                    state
                        .wrapped
                        .lock()
                        .map_err(|_| "Wrapped state unavailable")
                })
                .transpose()?;
            let result = {
                let mut writer = state.lock_writer()?;
                change(&mut writer).map_err(store_error)?
            };
            if let Some(mut wrapped) = wrapped {
                wrapped.projects_changed();
            }
            result
        };
        state.analytics.invalidate();
        state.devices.notify_changed();
        state.invalidate_live();
        let _ = state
            .live_session_updates
            .send(live_sessions::Request::Refresh);
        Ok(result)
    })
    .await
}

pub fn update_settings<R: Runtime>(
    app: &AppHandle<R>,
    change: impl FnOnce(&mut AppSettings),
) -> CommandResult<AppSettings> {
    update_settings_if_current(app, None, change)
}

/// Compare under the same writer lock as the save. An older window can re-read
/// and replay just its own edits without losing a tray action or detected plan.
pub fn update_settings_if_current<R: Runtime>(
    app: &AppHandle<R>,
    base: Option<&AppSettings>,
    change: impl FnOnce(&mut AppSettings),
) -> CommandResult<AppSettings> {
    let state = app.state::<AppState>();
    let mut writer = state.lock_writer()?;
    let mut prefs = settings::load(&writer).map_err(store_error)?;
    if base.is_some_and(|expected| expected != &prefs) {
        return Err("settings_conflict".into());
    }
    let previous_zone = prefs.statistics_time_zone.clone();
    let previous_subscriptions = prefs.subscriptions.clone();
    let read_cc_switch = prefs.read_cc_switch;
    let history_sources = prefs.history_sources.clone();
    change(&mut prefs);
    if prefs
        .statistics_time_zone
        .as_deref()
        .is_some_and(|name| !tokencup_insights::ReportCalendar::valid_name(name))
    {
        return Err("invalid_statistics_time_zone".into());
    }
    let invalid_money = |v: f64| !v.is_finite() || v < 0.0;
    if prefs.budget_daily_usd.is_some_and(invalid_money)
        || prefs.budget_monthly_usd.is_some_and(invalid_money)
        || prefs
            .subscriptions
            .iter()
            .any(|s| invalid_money(s.monthly_usd) || !(1..=28).contains(&s.billing_day))
    {
        return Err("invalid_billing_settings".into());
    }
    if prefs.history_sources.is_none() {
        prefs.history_sources.clone_from(&history_sources);
    }
    if let Some(sources) = prefs.history_sources.as_mut() {
        if prefs.read_cc_switch == read_cc_switch {
            if let Some(source) = sources.get("cc-switch") {
                prefs.read_cc_switch = source.enabled;
            }
        }
        sources.insert(
            "cc-switch".into(),
            tokencup_model::HistorySourcePref {
                enabled: prefs.read_cc_switch,
            },
        );
    }
    settings::deduplicate_subscriptions(&writer, &previous_subscriptions, &mut prefs)
        .map_err(store_error)?;
    // Insights saves the settings and project workspace roots in one transaction.
    settings::save(&mut writer, &prefs).map_err(store_error)?;
    if let Some(updates) = app.try_state::<crate::updates::Updates>() {
        updates.configure(&prefs);
    }
    state.prices.set_online(prefs.prices_online.unwrap_or(true));
    state
        .git
        .configure(tokencup_store::git::enabled_projects(&prefs));
    let revision = state.next_settings_revision();
    drop(writer);
    if previous_zone != prefs.statistics_time_zone {
        state.devices.local_usage_changed();
        if let Ok(mut wrapped) = state.wrapped.lock() {
            wrapped.projects_changed();
        }
    }
    if read_cc_switch != prefs.read_cc_switch || history_sources != prefs.history_sources {
        let _ = state.sync.send(sync::Request::CheckHistory);
    }
    publish_settings(app, &state, prefs.clone(), revision);
    Ok(prefs)
}

pub fn publish_settings<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    saved: AppSettings,
    revision: u64,
) {
    state.git.cache.invalidate();
    state.devices.apply_settings(
        app,
        &state.db,
        saved.sync.clone().unwrap_or_default(),
        revision,
    );
    let handle = app.clone();
    // The runtime can run this callback inline on the main thread.
    let _ = app.run_on_main_thread(move || {
        if handle
            .state::<AppState>()
            .settings_revision
            .load(Ordering::Acquire)
            == revision
        {
            if handle.try_state::<windows::WindowState>().is_some() {
                windows::apply_settings(&handle, &saved);
            }
            let _ = handle.emit(SETTINGS_CHANGED, &saved);
        }
    });
    let _ = state.quota.send(quota::Request::SettingsChanged);
    state.subscription_usage.invalidate();
    state.quota_shares.invalidate();
    let _ = state.sync.send(sync::Request::QuotaSharesPending);
    state.invalidate_live();
    let _ = state
        .live_session_updates
        .send(live_sessions::Request::Refresh);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_request_median_is_a_cache_hit_even_under_reader_pressure() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _workers, _) = AppState::open(dir.path().join("live.db")).unwrap();
        state.set_usage_visible(true);
        assert!(state.immediate_live(now_ms()).unwrap().is_none());
        state.metrics_dirty.store(false, Ordering::Release);
        state.live_ready.store(true, Ordering::Release);
        let now = now_ms();
        {
            let mut cache = state.live.write().unwrap();
            cache.0.ts_ms = now;
            cache.0.output_tokens_per_sec = 13.0;
            cache.0.session_output_tokens_per_sec = None;
        }
        for _ in 0..100 {
            let row = state.immediate_live(now).unwrap().unwrap();
            assert_eq!(row.output_tokens_per_sec, 13.0);
            assert_eq!(row.refresh_pending, None);
        }
        assert!(state.idle_readers.lock().unwrap().is_empty());

        let held = state
            .read_slots
            .try_acquire_many(READ_CONNECTIONS as u32)
            .unwrap();
        state.invalidate_live();
        assert!(state.immediate_live(now).unwrap().is_none());
        assert!(state.idle_readers.lock().unwrap().is_empty());
        let stale = state.live_stats_at(now).unwrap();
        assert_eq!(stale.output_tokens_per_sec, 13.0);
        assert_eq!(stale.refresh_pending, Some(true));
        drop(held);
        let fresh = state.live_stats_at(now).unwrap();
        assert_eq!(fresh.output_tokens_per_sec, 0.0);
        assert_eq!(fresh.refresh_pending, Some(true));
        state.live.write().unwrap().0.session_output_tokens_per_sec = Some(39.0);
        let usable = state.immediate_live(now).unwrap().unwrap();
        assert_eq!(usable.session_output_tokens_per_sec, Some(39.0));
        assert_eq!(usable.refresh_pending, Some(true));
        state.metrics_stopped.store(true, Ordering::Release);
        assert!(state.immediate_live(now).unwrap().is_none());
    }

    #[test]
    fn first_live_snapshot_uses_only_an_idle_handle_and_never_waits_for_ingestion() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _workers, _) = AppState::open(dir.path().join("first-live.db")).unwrap();
        state.set_usage_visible(true);
        let now = now_ms();
        let first = state.live_stats_at(now).unwrap();
        assert_eq!(first.ts_ms, now);
        assert!(state.idle_readers.lock().unwrap().is_empty());
        let writer = state.writer.try_lock().unwrap();
        assert!(writer.is_autocommit());
        assert!(state.try_initial_live(now).unwrap().is_none());
        // With the writer held, a fresh read must use an independent reader.
        let independent = state.live_stats_at(now).unwrap();
        assert_eq!(independent, first);
        assert_eq!(state.idle_readers.lock().unwrap().len(), 1);
        drop(writer);
        assert_eq!(state.live_stats_at(now).unwrap(), first);
    }

    #[test]
    fn pooled_settings_cache_reloads_committed_changes() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, mut prefs) = AppState::open(dir.path().join("settings.db")).unwrap();
        let reader = Store::open_pooled_reader(&state.db).unwrap();
        let load = || state.cached_settings(&reader);
        let initial = load().unwrap();
        assert!(Arc::ptr_eq(&initial, &load().unwrap()));

        prefs.language = "en-GB".into();
        {
            let mut writer = state.writer.lock().unwrap();
            settings::save(&mut writer, &prefs).unwrap();
            state.next_settings_revision();
        }
        let saved = load().unwrap();
        assert_eq!(saved.language, "en-GB");
        assert!(!Arc::ptr_eq(&initial, &saved));
        assert!(Arc::ptr_eq(&saved, &load().unwrap()));

        // The commit is visible even when a second writer cannot publish an app revision.
        let mut other = Store::open(&state.db).unwrap();
        prefs.language = "zh-CN".into();
        settings::save(&mut other, &prefs).unwrap();
        assert_eq!(load().unwrap().language, "zh-CN");
    }

    #[test]
    fn tray_drops_readers_including_queries_finishing_after_close() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, _) = AppState::open(dir.path().join("tray.db")).unwrap();
        state.set_usage_visible(true);
        state.try_read(|_| Ok(())).unwrap();
        assert_eq!(state.idle_readers.lock().unwrap().len(), 1);
        state
            .try_read(|_| {
                state.set_usage_visible(false);
                Ok(())
            })
            .unwrap();
        assert!(state.idle_readers.lock().unwrap().is_empty());
        state.set_usage_visible(true);
        state.try_read(|_| Ok(())).unwrap();
        assert_eq!(state.idle_readers.lock().unwrap().len(), 1);
    }

    #[test]
    fn pooled_readers_allow_wal_truncation_after_writes_stop() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, _) = AppState::open(dir.path().join("checkpoint.db")).unwrap();
        let wal = dir.path().join("checkpoint.db-wal");

        let failed = state.try_read::<()>(|ctx| {
            ctx.store
                .read_snapshot(|| Err(StoreError::Uninitialized))
                .map_err(store_error)
        });
        assert!(failed.is_err());
        assert_eq!(state.idle_readers.lock().unwrap().len(), 1);

        let payload = "x".repeat(17 * 1024 * 1024);
        state
            .writer
            .lock()
            .unwrap()
            .kv_set("test", &payload)
            .unwrap();
        assert!(std::fs::metadata(&wal).unwrap().len() > 16 * 1024 * 1024);
        state
            .try_read(|ctx| {
                ctx.store
                    .read_snapshot(|| {
                        assert_eq!(
                            ctx.store.kv_get::<String>("test")?.as_deref(),
                            Some(payload.as_str())
                        );
                        Ok(())
                    })
                    .map_err(store_error)
            })
            .unwrap();
        assert_eq!(state.idle_readers.lock().unwrap().len(), 1);

        Store::checkpoint_large_wal(&state.db).unwrap();
        assert_eq!(std::fs::metadata(wal).unwrap().len(), 0);
    }
}
