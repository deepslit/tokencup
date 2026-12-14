//! LAN and manually addressed sync. Call [`NetSync::start`] only after the user enables sync.
//! The caller supplies the install identity and implements [`SummaryStore`] for summary data.

mod discovery;
mod identity;
#[cfg(feature = "sync-lab")]
#[doc(hidden)]
pub mod lab;
mod pairing;
mod protocol;
mod state;
#[cfg(test)]
mod tests;
mod worker;

use std::fs::{File, OpenOptions};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use identity::Identity;
use state::Shared;
pub use tokencup_model::{DeviceInfo, DeviceKind, DeviceLink, PairingCode};
use tokio::sync::{mpsc as async_mpsc, watch};
use worker::Command;
use zeroize::Zeroizing;

pub const DEFAULT_PORT: u16 = 47321;
pub const PROTOCOL_MAJOR: u16 = 1;

pub type Result<T> = std::result::Result<T, NetError>;

/// Errors use fixed messages suitable for displaying in device status.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NetError {
    #[error("本机未开启设备同步，请开启后重试")]
    Stopped,
    #[error("无法监听同步端口，请检查本机网络设置")]
    Listen,
    #[error("无法启动局域网发现，请检查网络或手动添加地址")]
    Discovery,
    #[error("无法读写同步状态，请检查磁盘空间和目录权限")]
    Persistence,
    #[error("无法访问系统凭据存储，请解锁后重试")]
    Credentials,
    #[error("设备身份无效，请检查是否复制了其他设备的同步数据")]
    Identity,
    #[error("无法获取系统随机数，请重启后重试")]
    Randomness,
    #[error("无法读写同步摘要，请检查数据库是否被占用或磁盘是否已满")]
    Summary,
    #[error("此数据目录的同步已在运行，请关闭重复实例")]
    AlreadyRunning,
    #[error("设备地址无效或无法解析，请检查主机名和端口")]
    InvalidAddress,
    #[error("设备地址不在允许的网络内，请检查同步网络设置")]
    NetworkNotAllowed,
    #[error("无法连接设备，请检查对方同步、网络和地址")]
    Unreachable,
    #[error("设备连接超时，请检查对方是否在线以及防火墙设置")]
    Timeout,
    #[error("设备正忙，请稍后重试")]
    Busy,
    #[error("请输入六位配对码")]
    InvalidCode,
    #[error("对方未开启配对或配对码已过期，请获取新配对码")]
    PairingClosed,
    #[error("配对失败次数过多，请 10 分钟后重试")]
    PairingLocked,
    #[error("配对验证失败，请检查配对码并重新配对")]
    PairingFailed,
    #[error("配对码错误，剩余 {0} 次尝试")]
    WrongCode(u8),
    #[error("设备身份不符，请核对地址和指纹，并检查是否复制了同步数据")]
    UnexpectedDevice,
    #[error("对方未认可此设备的配对，请检查对方配对状态")]
    UnknownPeer,
    #[error("同步协议版本不兼容，请将两台设备更新至兼容版本")]
    ProtocolMismatch,
    #[error("收到无效同步消息，请检查两台设备的版本后重试")]
    InvalidFrame,
    #[error("同步摘要超过大小上限，请更新两台设备后重试")]
    OversizeFrame,
}

#[derive(Clone)]
pub struct NetConfig {
    pub data_dir: PathBuf,
    pub device_id: String,
    pub device_name: String,
    pub device_kind: DeviceKind,
    pub app_version: Option<String>,
    pub time_zone: Option<String>,
    /// An unspecified IPv6 address requests a dual-stack listener, with IPv4 fallback.
    pub bind_ip: IpAddr,
    /// Zero requests an ephemeral port. A busy configured port also falls back to ephemeral.
    pub port: u16,
    /// A loopback listener always disables discovery and restricts outbound addresses to loopback.
    pub mdns: bool,
    pub allow_any_network: bool,
    pub manual_addresses: Vec<String>,
}

impl NetConfig {
    pub fn new(data_dir: PathBuf, device_id: String, device_name: String) -> Self {
        Self {
            data_dir,
            device_id,
            device_name,
            device_kind: DeviceKind::Unknown,
            app_version: None,
            time_zone: None,
            bind_ip: Ipv6Addr::UNSPECIFIED.into(),
            port: DEFAULT_PORT,
            mdns: true,
            allow_any_network: false,
            manual_addresses: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyStorage {
    OsCredentialStore,
    LinuxFileFallback,
}

#[derive(Clone, PartialEq, Eq)]
pub enum PairTarget {
    Device(String),
    Address(String),
}

/// Each event carries a device ID. Use [`NetSync::devices`] for the current rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetEvent {
    Discovered(String),
    Updated(String),
    Lost(String),
}

/// Store only the approved summary format. Revisions are monotonic per device.
/// Calls run on the transport worker and should complete promptly.
pub trait SummaryStore: Send + Sync {
    fn local_revision(&self) -> Result<u64>;
    fn delta_since(&self, peer: &str, since_rev: u64) -> Result<Vec<u8>>;
    /// Atomic and idempotent. Return the remote revision that was durably applied.
    fn apply(&self, peer: &str, bytes: &[u8]) -> Result<u64>;
    /// Clear peer data and its acknowledgement cursor. May be retried.
    fn forget(&self, peer: &str) -> Result<()>;
    /// The most recent local revision acknowledged by this peer, or zero.
    fn acked(&self, peer: &str) -> Result<u64>;
    fn set_acked(&self, peer: &str, rev: u64) -> Result<()>;
}

pub struct NetSync {
    shared: Arc<Shared>,
    commands: async_mpsc::UnboundedSender<Command>,
    changes: watch::Sender<()>,
    worker: Mutex<Option<JoinHandle<()>>>,
    addr: SocketAddr,
    key_storage: KeyStorage,
}

impl NetSync {
    pub fn start(
        config: NetConfig,
        store: Arc<dyn SummaryStore>,
        events: Sender<NetEvent>,
    ) -> Result<Self> {
        Self::start_with_events(config, store, move |event| {
            let _ = events.send(event);
        })
    }

    /// The callback runs on the sending thread and must only enqueue or signal work.
    /// It can be called while the transport holds its device state lock.
    pub fn start_with_events(
        config: NetConfig,
        store: Arc<dyn SummaryStore>,
        events: impl Fn(NetEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::start_inner(config, store, events, Identity::load)
    }

    #[cfg(feature = "test-support")]
    pub fn start_loopback_for_test(
        mut config: NetConfig,
        store: Arc<dyn SummaryStore>,
        events: impl Fn(NetEvent) + Send + Sync + 'static,
        key: u8,
    ) -> Result<Self> {
        config.bind_ip = std::net::Ipv4Addr::LOCALHOST.into();
        config.mdns = false;
        Self::start_inner(config, store, events, |_| {
            Ok((
                Identity::from_secret(Zeroizing::new([key; 32]))?,
                KeyStorage::OsCredentialStore,
            ))
        })
    }

    #[cfg(feature = "test-support")]
    pub fn worker_wakeups_for_test(&self) -> u64 {
        self.shared
            .wakeups
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn start_inner(
        config: NetConfig,
        store: Arc<dyn SummaryStore>,
        events: impl Fn(NetEvent) + Send + Sync + 'static,
        load_key: impl FnOnce(&NetConfig) -> Result<(Identity, KeyStorage)>,
    ) -> Result<Self> {
        std::fs::create_dir_all(&config.data_dir).map_err(|_| NetError::Persistence)?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(config.data_dir.join("netsync.lock"))
            .map_err(|_| NetError::Persistence)?;
        lock.try_lock().map_err(|_| NetError::AlreadyRunning)?;
        let (identity, key_storage) = load_key(&config)?;
        let listener = worker::bind(&config)?;
        let addr = listener.local_addr().map_err(|_| NetError::Listen)?;
        let shared = Arc::new(Shared::new(
            config,
            identity,
            store,
            Box::new(events),
            addr,
        )?);
        let (commands, command_rx) = async_mpsc::unbounded_channel();
        let (changes, change_rx) = watch::channel(());
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let state = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("tokencup-netsync".into())
            .spawn(move || {
                run_worker(state, listener, command_rx, change_rx, ready_tx, lock);
            })
            .map_err(|_| NetError::Listen)?;
        let startup = ready_rx.recv().unwrap_or(Err(NetError::Stopped));
        if let Err(error) = startup {
            let _ = thread.join();
            return Err(error);
        }
        Ok(Self {
            shared,
            commands,
            changes,
            worker: Mutex::new(Some(thread)),
            addr,
            key_storage,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn key_storage(&self) -> KeyStorage {
        self.key_storage
    }

    /// Stop the listener, discovery and outstanding connections. Safe to call twice.
    pub fn stop(&self) {
        if let Some(thread) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = self.commands.send(Command::Stop);
            let _ = thread.join();
        }
    }

    pub fn start_pairing(&self) -> Result<PairingCode> {
        self.request(Command::StartPairing)
    }

    pub fn cancel_pairing(&self) -> Result<()> {
        self.request(Command::CancelPairing)
    }

    /// Blocking network operation. Run it on a background thread in GUI or async callers.
    pub fn pair(&self, target: PairTarget, code: &str) -> Result<DeviceInfo> {
        if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(NetError::InvalidCode);
        }
        self.request(|reply| Command::Pair(target, Zeroizing::new(code.to_owned()), reply))
    }

    /// Revoke locally, then attempt to notify the remote device over Noise.
    pub fn unpair(&self, id: &str) -> Result<()> {
        self.request(|reply| Command::Unpair(id.to_owned(), reply))
    }

    /// Resolve and probe a host or host:port. The probe returns discovery metadata only.
    pub fn add_address(&self, address: impl Into<String>) -> Result<DeviceInfo> {
        self.request(|reply| Command::Address(address.into(), reply))
    }

    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.shared.devices()
    }

    /// Coalesces updates and returns immediately. Notify after committing summary changes.
    pub fn notify_changed(&self) {
        let _ = self.changes.send(());
    }

    fn request<T>(&self, command: impl FnOnce(Sender<Result<T>>) -> Command) -> Result<T> {
        let (send, receive) = mpsc::channel();
        self.commands
            .send(command(send))
            .map_err(|_| NetError::Stopped)?;
        receive.recv().map_err(|_| NetError::Stopped)?
    }
}

impl Drop for NetSync {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_worker(
    shared: Arc<Shared>,
    listener: std::net::TcpListener,
    commands: async_mpsc::UnboundedReceiver<Command>,
    changes: watch::Receiver<()>,
    ready: mpsc::SyncSender<Result<()>>,
    _lock: File,
) {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => {
            runtime.block_on(worker::run(shared, listener, commands, changes, ready));
            runtime.shutdown_timeout(Duration::from_millis(100));
        }
        Err(_) => {
            let _ = ready.send(Err(NetError::Listen));
        }
    }
}
