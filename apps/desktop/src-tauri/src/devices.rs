use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tokencup_insights::{settings, PeerToday};
use tokencup_model::{
    DeviceInfo, DeviceLink, LiveStats, PairingCode, QuotaSnapshot, SyncSettings, UsageUpdated,
};
use tokencup_netsync::{NetConfig, NetError, NetSync, PairTarget, Result, SummaryStore};
use tokencup_peerdata::{self as peerdata, BuildOptions, DeviceMeta};
use tokencup_store::Store;

use crate::state::{now_ms, on_worker, AppState, CommandResult, QUOTA_UPDATED, USAGE_UPDATED};

const DEVICES_CHANGED: &str = "devices://changed";
const ACKS_KEY: &str = "sync:acknowledgements";

enum Update {
    Devices(Vec<DeviceInfo>),
    Usage,
    PriceCatalog,
    PeerData { quotas_changed: bool },
}

type Publish = Arc<dyn Fn(Update) + Send + Sync>;

#[derive(Default)]
struct Lifecycle {
    revision: u64,
    prefs: Option<SyncSettings>,
    stopped: bool,
    session: Option<Session>,
}

pub(crate) struct DeviceSync {
    local: DeviceInfo,
    lifecycle: Mutex<Lifecycle>,
    active: RwLock<Option<Handle>>,
    snapshot: Arc<Snapshot>,
}

struct Snapshot {
    devices: RwLock<Vec<DeviceInfo>>,
    today: RwLock<PeerToday>,
}

impl Snapshot {
    fn publish_devices(&self, devices: Vec<DeviceInfo>, publish: &Publish) {
        {
            let mut current = self.devices.write().unwrap_or_else(PoisonError::into_inner);
            if *current == devices {
                return;
            }
            *current = devices.clone();
        }
        publish(Update::Devices(devices));
    }
}

impl DeviceSync {
    pub(crate) fn new(meta: DeviceMeta) -> Self {
        let local = DeviceInfo {
            id: meta.id,
            name: meta.name,
            kind: meta.kind,
            link: DeviceLink::Local,
            online: true,
            last_sync_ms: None,
            last_seen_ms: None,
            address: None,
            app_version: Some(meta.app_version),
            time_zone: Some(meta.time_zone),
            fingerprint: None,
            bytes_sent: None,
            bytes_received: None,
            overlapping_sessions: None,
            last_error: None,
        };
        Self {
            snapshot: Arc::new(Snapshot {
                devices: RwLock::new(vec![local.clone()]),
                today: RwLock::default(),
            }),
            local,
            lifecycle: Mutex::default(),
            active: RwLock::default(),
        }
    }

    pub(crate) fn apply_settings<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        db: &Path,
        prefs: SyncSettings,
        revision: u64,
    ) {
        let publish = emitter(app.clone());
        if let Err(error) = self.configure(db, prefs, revision, publish, |config, store, events| {
            #[cfg(test)]
            if !config.bind_ip.is_loopback() {
                return Err(NetError::Listen);
            }
            NetSync::start_with_events(config, store, events)
        }) {
            log::warn!("Device sync could not start: {error}");
        }
    }

    fn configure(
        &self,
        db: &Path,
        prefs: SyncSettings,
        revision: u64,
        publish: Publish,
        start: impl FnOnce(NetConfig, Arc<dyn SummaryStore>, EventCallback) -> Result<NetSync>,
    ) -> Result<()> {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if lifecycle.stopped || revision < lifecycle.revision {
            return Ok(());
        }
        lifecycle.revision = revision;
        let mut local = self.local.clone();
        local.name = display_name(&prefs).to_owned();
        let previous = lifecycle.prefs.replace(prefs.clone());
        if let Some(session) = &lifecycle.session {
            if prefs.enabled
                && previous
                    .as_ref()
                    .is_some_and(|old| same_listener(old, &prefs))
            {
                if previous
                    .as_ref()
                    .is_some_and(|old| old.widget_all_devices != prefs.widget_all_devices)
                {
                    session.handle.store.call(move |worker| {
                        worker.widget_all_devices = prefs.widget_all_devices;
                        worker.refresh_today();
                        (worker.publish)(Update::Usage);
                        Ok(())
                    })?;
                }
                if previous
                    .as_ref()
                    .is_some_and(|old| old.share_project_names != prefs.share_project_names)
                {
                    session.handle.net.notify_changed();
                }
                return Ok(());
            }
        }
        self.stop_session(&mut lifecycle);
        if !prefs.enabled {
            self.snapshot.publish_devices(vec![local], &publish);
            if previous.is_some_and(|old| old.enabled) {
                publish(Update::Usage);
            }
            return Ok(());
        }
        let dir = db.parent().ok_or(NetError::Persistence)?;
        let mut config = NetConfig::new(dir.to_path_buf(), local.id.clone(), local.name.clone());
        config.device_kind = local.kind;
        config.app_version.clone_from(&local.app_version);
        config.time_zone.clone_from(&local.time_zone);
        config.allow_any_network = prefs.allow_any_network;
        config.manual_addresses = prefs.manual_addresses;
        match Session::start(
            db,
            config,
            prefs.widget_all_devices,
            Arc::clone(&self.snapshot),
            Arc::clone(&publish),
            start,
        ) {
            Ok(session) => {
                log::info!(
                    "Device sync listening on port {}",
                    session.handle.net.local_addr().port()
                );
                *self.active.write().unwrap_or_else(PoisonError::into_inner) =
                    Some(session.handle.clone());
                lifecycle.session = Some(session);
                Ok(())
            }
            Err(error) => {
                self.stop_session(&mut lifecycle);
                local.last_error = Some(message(error));
                self.snapshot.publish_devices(vec![local], &publish);
                Err(error)
            }
        }
    }

    pub(crate) fn shutdown(&self) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        lifecycle.stopped = true;
        self.stop_session(&mut lifecycle);
    }

    fn stop_session(&self, lifecycle: &mut Lifecycle) {
        self.active
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(lifecycle.session.take());
        *self
            .snapshot
            .today
            .write()
            .unwrap_or_else(PoisonError::into_inner) = PeerToday::default();
    }

    fn handle(&self) -> Option<Handle> {
        self.active
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn notify_changed(&self) {
        if let Some(active) = self.handle() {
            active.net.notify_changed();
        }
    }

    pub(crate) fn local_usage_changed(&self) {
        if let Some(active) = self.handle() {
            active.net.notify_changed();
            let _ = active.store.send.send(Work::LocalUsage);
        }
    }

    fn devices(&self) -> Vec<DeviceInfo> {
        self.snapshot
            .devices
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn add_today(&self, live: &mut LiveStats) {
        let today = self
            .snapshot
            .today
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        live.today_cost_usd += today.usage.cost_usd;
        if today.usage.estimated_cost_usd > 0.0 {
            live.estimated_cost_usd =
                Some(live.estimated_cost_usd.unwrap_or_default() + today.usage.estimated_cost_usd);
        }
        if today.usage.unpriced_requests != 0 {
            live.unpriced_requests = Some(
                live.unpriced_requests
                    .unwrap_or_default()
                    .saturating_add(today.usage.unpriced_requests),
            );
        }
        live.today_tokens = live
            .today_tokens
            .saturating_add(today.usage.token_counts().total());
    }
}

fn display_name(prefs: &SyncSettings) -> &str {
    prefs
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| tokencup_store::devices::host_name())
}

fn emitter<R: Runtime>(app: AppHandle<R>) -> Publish {
    Arc::new(move |update| {
        match update {
            Update::Devices(devices) => {
                let _ = app.emit(DEVICES_CHANGED, devices);
                return;
            }
            Update::Usage => {}
            Update::PriceCatalog => {
                app.state::<AppState>().prices.wake();
                return;
            }
            Update::PeerData { quotas_changed } => {
                let state = app.state::<AppState>();
                state.prices.wake();
                state.invalidate_peer_usage();
                if quotas_changed {
                    let _ = app.emit(QUOTA_UPDATED, ());
                }
            }
        }
        let _ = app.emit(
            USAGE_UPDATED,
            UsageUpdated {
                ts_ms: now_ms(),
                new_events: 0,
                harnesses: Vec::new(),
            },
        );
    })
}

fn same_listener(old: &SyncSettings, new: &SyncSettings) -> bool {
    display_name(old) == display_name(new)
        && old.allow_any_network == new.allow_any_network
        && old.manual_addresses == new.manual_addresses
}

type EventCallback = Box<dyn Fn(tokencup_netsync::NetEvent) + Send + Sync>;

#[derive(Clone)]
struct Handle {
    net: Arc<NetSync>,
    store: Arc<Adapter>,
}

struct Session {
    handle: Handle,
    worker: StoreThread,
}

impl Session {
    fn start(
        db: &Path,
        config: NetConfig,
        widget_all_devices: bool,
        snapshot: Arc<Snapshot>,
        publish: Publish,
        start: impl FnOnce(NetConfig, Arc<dyn SummaryStore>, EventCallback) -> Result<NetSync>,
    ) -> Result<Self> {
        let worker = StoreThread::start(db.to_path_buf(), widget_all_devices, snapshot, publish)?;
        let store = Arc::clone(&worker.adapter);
        let send = store.send.clone();
        let net = Arc::new(start(
            config,
            store.clone(),
            Box::new(move |_| {
                let _ = send.send(Work::NetChanged);
            }),
        )?);
        let attached = Arc::downgrade(&net);
        store.call(move |worker| {
            worker.net = attached;
            worker.refresh_devices();
            (worker.publish)(Update::Usage);
            Ok(())
        })?;
        Ok(Self {
            handle: Handle { net, store },
            worker,
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.handle.net.stop();
        self.worker.stop();
    }
}

type Task = Box<dyn FnOnce(&mut StoreWorker) + Send>;

enum Work {
    Run(Task),
    LocalUsage,
    NetChanged,
    Stop,
}

struct Adapter {
    send: Sender<Work>,
}

impl Adapter {
    fn call<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut StoreWorker) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, receive) = mpsc::channel();
        self.send
            .send(Work::Run(Box::new(move |worker| {
                let _ = reply.send(run(worker));
            })))
            .map_err(|_| NetError::Stopped)?;
        receive.recv().map_err(|_| NetError::Stopped)?
    }
}

impl SummaryStore for Adapter {
    fn local_revision(&self) -> Result<u64> {
        self.call(|worker| peerdata::local_revision(&worker.store).map_err(|_| NetError::Summary))
    }

    fn delta_since(&self, _peer: &str, since_rev: u64) -> Result<Vec<u8>> {
        self.call(move |worker| {
            peerdata::build_delta_with(&worker.store, since_rev, |store| {
                let prefs = settings::load(store)?.sync.unwrap_or_default();
                if !prefs.enabled {
                    return Err(tokencup_store::StoreError::DeviceSummary(
                        "device sync is disabled",
                    ));
                }
                Ok(BuildOptions::from_settings(&prefs))
            })
            .map_err(|_| NetError::Summary)
        })
    }

    fn apply(&self, peer: &str, bytes: &[u8]) -> Result<u64> {
        let peer = peer.to_owned();
        let bytes = bytes.to_vec();
        self.call(move |worker| {
            let applied = peerdata::apply_delta(&mut worker.store, &peer, &bytes)
                .map_err(|_| NetError::Summary)?;
            if applied.price_only {
                (worker.publish)(Update::PriceCatalog);
            } else if !applied.duplicate {
                worker.usage_changed();
            }
            Ok(applied.revision)
        })
    }

    fn forget(&self, peer: &str) -> Result<()> {
        let peer = peer.to_owned();
        self.call(move |worker| {
            let mut acks = worker.acknowledgements()?;
            if acks.remove(&peer).is_some() {
                worker
                    .store
                    .kv_set(ACKS_KEY, &acks)
                    .map_err(|_| NetError::Persistence)?;
            }
            let existed = peerdata::peer_revision(&worker.store, &peer)
                .map_err(|_| NetError::Summary)?
                .is_some();
            peerdata::forget_device(&mut worker.store, &peer).map_err(|_| NetError::Summary)?;
            if existed {
                worker.usage_changed();
            }
            Ok(())
        })
    }

    fn acked(&self, peer: &str) -> Result<u64> {
        let peer = peer.to_owned();
        self.call(move |worker| Ok(worker.acknowledgements()?.get(&peer).copied().unwrap_or(0)))
    }

    fn set_acked(&self, peer: &str, rev: u64) -> Result<()> {
        let peer = peer.to_owned();
        self.call(move |worker| {
            let mut acks = worker.acknowledgements()?;
            acks.insert(peer, rev);
            worker
                .store
                .kv_set(ACKS_KEY, &acks)
                .map_err(|_| NetError::Persistence)
        })
    }
}

struct StoreThread {
    adapter: Arc<Adapter>,
    thread: Option<JoinHandle<()>>,
    #[cfg(all(test, windows))]
    wakeups: Arc<std::sync::atomic::AtomicU64>,
}

impl StoreThread {
    fn start(
        db: PathBuf,
        widget_all_devices: bool,
        snapshot: Arc<Snapshot>,
        publish: Publish,
    ) -> Result<Self> {
        let (send, receive) = mpsc::channel();
        let (ready, opened) = mpsc::channel();
        #[cfg(all(test, windows))]
        let wakeups = Arc::new(std::sync::atomic::AtomicU64::new(0));
        #[cfg(all(test, windows))]
        let worker_wakeups = Arc::clone(&wakeups);
        let thread = thread::Builder::new()
            .name("tokencup-peer-store".into())
            .spawn(move || {
                lower_priority();
                let store = Store::open(db).map_err(|_| NetError::Summary);
                let mut worker = match store {
                    Ok(store) => StoreWorker {
                        quotas: tokencup_store::devices::peer_quotas(&store).unwrap_or_default(),
                        store,
                        widget_all_devices,
                        snapshot,
                        publish,
                        net: Weak::new(),
                        overlaps: BTreeMap::new(),
                        deadline_ms: None,
                    },
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                worker.refresh_today();
                worker.refresh_overlaps();
                let _ = ready.send(Ok(()));
                worker.run(
                    receive,
                    #[cfg(all(test, windows))]
                    worker_wakeups,
                );
            })
            .map_err(|_| NetError::Summary)?;
        let result = Self {
            adapter: Arc::new(Adapter { send }),
            thread: Some(thread),
            #[cfg(all(test, windows))]
            wakeups,
        };
        opened.recv().map_err(|_| NetError::Stopped)??;
        Ok(result)
    }

    fn stop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = self.adapter.send.send(Work::Stop);
            let _ = thread.join();
        }
    }
}

impl Drop for StoreThread {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The nice value of the calling thread (Linux nice values are per thread).
#[cfg(target_os = "linux")]
pub(crate) fn current_nice() -> Option<i32> {
    // SAFETY: errno is thread-local; getpriority only reads the calling thread's value.
    unsafe {
        *libc::__errno_location() = 0;
        let nice = libc::getpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t);
        (nice != -1 || *libc::__errno_location() == 0).then_some(nice)
    }
}

/// Raises the calling thread's nice value to at least `nice`. Never lowers it, so it never
/// raises priority, and repeated calls (also in threads that inherited it) don't add up.
#[cfg(target_os = "linux")]
pub(crate) fn nice_at_least(nice: i32) {
    if current_nice().is_some_and(|current| current < nice) {
        // SAFETY: the thread id selects only the calling thread.
        let _ =
            unsafe { libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, nice) };
    }
}

pub(crate) fn lower_priority() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        // The pseudo-handle refers only to this dedicated store thread.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    }
    #[cfg(target_os = "linux")]
    nice_at_least(5);
    #[cfg(target_os = "macos")]
    {
        // Set the QoS of the calling thread.
        let _ =
            unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) };
    }
}

struct StoreWorker {
    store: Store,
    widget_all_devices: bool,
    snapshot: Arc<Snapshot>,
    publish: Publish,
    net: Weak<NetSync>,
    overlaps: BTreeMap<String, u32>,
    quotas: Vec<QuotaSnapshot>,
    deadline_ms: Option<i64>,
}

impl StoreWorker {
    fn acknowledgements(&self) -> Result<BTreeMap<String, u64>> {
        self.store
            .kv_get(ACKS_KEY)
            .map(Option::unwrap_or_default)
            .map_err(|_| NetError::Persistence)
    }

    fn run(
        &mut self,
        receive: Receiver<Work>,
        #[cfg(all(test, windows))] wakeups: Arc<std::sync::atomic::AtomicU64>,
    ) {
        loop {
            let work = match self.deadline_ms {
                Some(deadline) => {
                    let remaining = deadline.saturating_sub(now_ms()).max(0) as u64;
                    receive.recv_timeout(Duration::from_millis(remaining))
                }
                None => receive.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            #[cfg(all(test, windows))]
            wakeups.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match work {
                Ok(Work::Run(run)) => run(self),
                Ok(Work::LocalUsage) => {
                    self.refresh_today();
                    self.refresh_overlaps();
                    self.refresh_devices();
                }
                Ok(Work::NetChanged) => self.refresh_devices(),
                Ok(Work::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self
                .deadline_ms
                .is_some_and(|deadline| deadline <= now_ms())
            {
                self.refresh_today();
                (self.publish)(Update::Usage);
            }
        }
    }

    fn refresh_today(&mut self) {
        let today = if self.widget_all_devices {
            tokencup_insights::peer_today(&self.store, now_ms()).unwrap_or_else(|_| {
                log::warn!("Could not refresh peer totals");
                PeerToday::default()
            })
        } else {
            PeerToday::default()
        };
        self.deadline_ms = today.next_midnight_ms;
        *self
            .snapshot
            .today
            .write()
            .unwrap_or_else(PoisonError::into_inner) = today;
    }

    fn refresh_overlaps(&mut self) {
        self.overlaps = peerdata::overlapping_sessions(&self.store, now_ms()).unwrap_or_default();
    }

    fn refresh_devices(&self) {
        let Some(net) = self.net.upgrade() else {
            return;
        };
        let mut devices = net.devices();
        for device in &mut devices {
            device.overlapping_sessions = self.overlaps.get(&device.id).copied();
            if device.last_error.as_deref()
                == Some("The device sync protocol versions are incompatible")
            {
                device.last_error = Some(message(NetError::ProtocolMismatch));
            }
        }
        self.snapshot.publish_devices(devices, &self.publish);
    }

    fn usage_changed(&mut self) {
        self.refresh_today();
        self.refresh_overlaps();
        // A transport update following the commit will publish the device row.
        let quotas_changed = match tokencup_store::devices::peer_quotas(&self.store) {
            Ok(quotas) => {
                let changed = self.quotas != quotas;
                self.quotas = quotas;
                changed
            }
            Err(_) => {
                log::warn!("Could not read peer quota snapshots");
                false
            }
        };
        (self.publish)(Update::PeerData { quotas_changed });
    }
}

fn message(error: NetError) -> String {
    match error {
        NetError::WrongCode(0) | NetError::PairingLocked => "配对失败次数过多，请 10 分钟后再试",
        NetError::WrongCode(remaining) => {
            return format!("配对码不正确（还可再试 {remaining} 次）")
        }
        NetError::InvalidCode | NetError::PairingFailed => "配对码不正确",
        NetError::PairingClosed => "对方未开启配对或配对码已过期",
        NetError::ProtocolMismatch => "版本不兼容",
        NetError::UnknownPeer | NetError::InvalidAddress | NetError::UnexpectedDevice => {
            "找不到该设备"
        }
        NetError::Unreachable => "对方未开启同步",
        NetError::NetworkNotAllowed => "该地址不在允许的网络内",
        NetError::Timeout => "设备连接超时",
        NetError::Busy => "设备正忙，请稍后再试",
        NetError::Stopped => "本机未开启同步",
        NetError::Listen | NetError::Discovery => "无法启动设备同步",
        NetError::Credentials => "无法访问系统凭据存储",
        _ => "设备同步失败",
    }
    .into()
}

async fn with_net<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    operation: impl FnOnce(&NetSync) -> Result<T> + Send + 'static,
) -> CommandResult<T> {
    on_worker(app, move |_, state| {
        let active = state
            .devices
            .handle()
            .ok_or_else(|| message(NetError::Stopped))?;
        let result = operation(&active.net).map_err(message)?;
        // Make the just-completed change visible to the next get_devices call.
        let _ = active.store.call(|worker| {
            worker.refresh_devices();
            Ok(())
        });
        Ok(result)
    })
    .await
}

#[tauri::command]
pub fn get_devices(state: State<'_, AppState>) -> Vec<DeviceInfo> {
    let _cpu = crate::cpu::measure("get_devices");
    state.devices.devices()
}

#[tauri::command]
pub async fn start_pairing<R: Runtime>(app: AppHandle<R>) -> CommandResult<PairingCode> {
    with_net(app, NetSync::start_pairing).await
}

#[tauri::command]
pub async fn cancel_pairing<R: Runtime>(app: AppHandle<R>) -> CommandResult<()> {
    with_net(app, NetSync::cancel_pairing).await
}

#[tauri::command]
pub async fn pair_device<R: Runtime>(
    app: AppHandle<R>,
    id: Option<String>,
    address: Option<String>,
    code: String,
) -> CommandResult<DeviceInfo> {
    let target = id
        .map(PairTarget::Device)
        .or_else(|| address.map(PairTarget::Address))
        .ok_or_else(|| message(NetError::UnknownPeer))?;
    with_net(app, move |net| net.pair(target, &code)).await
}

#[tauri::command]
pub async fn unpair_device<R: Runtime>(app: AppHandle<R>, id: String) -> CommandResult<bool> {
    with_net(app, move |net| match net.unpair(&id) {
        Ok(()) => Ok(true),
        Err(NetError::UnknownPeer) => Ok(false),
        Err(error) => Err(error),
    })
    .await
}

#[tauri::command]
pub async fn add_device_address<R: Runtime>(
    app: AppHandle<R>,
    address: String,
) -> CommandResult<DeviceInfo> {
    with_net(app, move |net| net.add_address(address)).await
}

#[cfg(test)]
mod tests;
