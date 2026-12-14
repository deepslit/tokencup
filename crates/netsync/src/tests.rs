use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use zeroize::Zeroizing;

use super::*;
use crate::protocol::{test_connection, Raw, MAX_FRAME};
use crate::state::{allowed, PUSH_INTERVAL, REMOTE_UNPAIRED};

mod matrix;
mod proxy;
#[path = "../../../fixtures/sync_lab/store.rs"]
mod synthetic;

#[derive(Default)]
struct MemoryStore {
    current: AtomicU64,
    received: Mutex<BTreeMap<String, u64>>,
    acked: Mutex<BTreeMap<String, u64>>,
    builds: AtomicUsize,
    payload_len: usize,
    apply_gate: Mutex<Option<rusqlite::Connection>>,
}

impl MemoryStore {
    fn received(&self, peer: &str) -> u64 {
        self.received
            .lock()
            .unwrap()
            .get(peer)
            .copied()
            .unwrap_or(0)
    }
}

impl SummaryStore for MemoryStore {
    fn local_revision(&self) -> Result<u64> {
        Ok(self.current.load(Relaxed))
    }

    fn delta_since(&self, _: &str, since: u64) -> Result<Vec<u8>> {
        let rev = self.current.load(Relaxed);
        if rev <= since {
            return Err(NetError::Summary);
        }
        self.builds.fetch_add(1, Relaxed);
        let mut bytes = rev.to_be_bytes().to_vec();
        bytes.resize(self.payload_len.max(8), 0x42);
        Ok(bytes)
    }

    fn apply(&self, peer: &str, bytes: &[u8]) -> Result<u64> {
        if let Some(db) = self.apply_gate.lock().unwrap().as_mut() {
            db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .and_then(|tx| tx.commit())
                .map_err(|_| NetError::Summary)?;
        }
        let revision = bytes
            .get(..8)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u64::from_be_bytes)
            .ok_or(NetError::Summary)?;
        if bytes[8..].iter().any(|byte| *byte != 0x42) {
            return Err(NetError::Summary);
        }
        let mut received = self.received.lock().unwrap();
        let previously = received.entry(peer.to_owned()).or_default();
        *previously = (*previously).max(revision);
        Ok(revision)
    }

    fn forget(&self, peer: &str) -> Result<()> {
        self.received.lock().unwrap().remove(peer);
        self.acked.lock().unwrap().remove(peer);
        Ok(())
    }

    fn acked(&self, peer: &str) -> Result<u64> {
        Ok(self.acked.lock().unwrap().get(peer).copied().unwrap_or(0))
    }

    fn set_acked(&self, peer: &str, rev: u64) -> Result<()> {
        self.acked.lock().unwrap().insert(peer.into(), rev);
        Ok(())
    }
}

struct Node {
    net: NetSync,
    config: NetConfig,
    key: u8,
    store: Arc<MemoryStore>,
    events: Receiver<NetEvent>,
    _dir: tempfile::TempDir,
}

impl Node {
    fn new(id: &str, key: u8) -> Self {
        Self::with_port(id, key, 0, 0)
    }

    fn with_port(id: &str, key: u8, port: u16, payload_len: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = NetConfig::new(dir.path().to_owned(), id.to_owned(), id.to_owned());
        config.bind_ip = Ipv4Addr::LOCALHOST.into();
        config.port = port;
        let store = Arc::new(MemoryStore {
            current: AtomicU64::new(1),
            payload_len,
            ..MemoryStore::default()
        });
        let (net, events) = test_start(config.clone(), Arc::clone(&store), key).unwrap();
        assert!(net.local_addr().ip() == config.bind_ip);
        Self {
            net,
            config,
            key,
            store,
            events,
            _dir: dir,
        }
    }

    fn address(&self) -> String {
        format!("localhost:{}", self.net.local_addr().port())
    }

    fn id(&self) -> &str {
        &self.config.device_id
    }

    fn row(&self, peer: &Node) -> Option<DeviceInfo> {
        self.net
            .devices()
            .into_iter()
            .find(|row| row.id == peer.id())
    }

    fn wait(&self, predicate: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(15);
        while !predicate() {
            assert!(
                self.events
                    .recv_timeout(end.saturating_duration_since(Instant::now()))
                    .is_ok(),
                "expected device event from {}: {:?}",
                self.id(),
                self.net.devices()
            );
        }
    }

    fn restart(&mut self) {
        self.net.stop();
        let (replacement, events) =
            test_start(self.config.clone(), Arc::clone(&self.store), self.key).unwrap();
        self.net = replacement;
        self.events = events;
    }
}

fn test_start(
    config: NetConfig,
    store: Arc<impl SummaryStore + 'static>,
    key: u8,
) -> Result<(NetSync, Receiver<NetEvent>)> {
    let (sender, receiver) = mpsc::channel();
    let net = NetSync::start_inner(
        config,
        store,
        move |event| {
            let _ = sender.send(event);
        },
        |_| {
            Ok((
                Identity::from_secret(Zeroizing::new([key; 32]))?,
                KeyStorage::OsCredentialStore,
            ))
        },
    )?;
    Ok((net, receiver))
}

fn pair(joiner: &Node, host: &Node) {
    let discovered = joiner.net.add_address(host.address()).unwrap();
    assert!(discovered.link == DeviceLink::Discovered);
    let code = host.net.start_pairing().unwrap();
    assert!(code.code.len() == 6);
    let paired = joiner
        .net
        .pair(PairTarget::Device(host.id().into()), &code.code)
        .unwrap();
    assert!(paired.link == DeviceLink::Paired);
    paired_and_synced(joiner, host);
}

fn paired_and_synced(a: &Node, b: &Node) {
    a.wait(|| a.row(b).is_some_and(|row| row.last_sync_ms.is_some()));
    b.wait(|| b.row(a).is_some_and(|row| row.last_sync_ms.is_some()));
    // With a session in each direction, the one with nothing to send can end first.
    a.wait(|| a.store.received(b.id()) == 1 && a.store.acked(b.id()) == Ok(1));
    b.wait(|| b.store.received(a.id()) == 1 && b.store.acked(a.id()) == Ok(1));
}

#[test]
fn pair_and_sync_both_directions_across_noise_records() {
    let a = Node::with_port("a", 1, 0, 200_000);
    let b = Node::with_port("b", 2, 0, 130_000);
    pair(&a, &b);
    assert!(a.row(&b).unwrap().bytes_sent.unwrap_or_default() > 200_000);
    assert!(a.row(&b).unwrap().bytes_received.unwrap_or_default() > 130_000);
    assert_eq!(a.store.builds.load(Relaxed), 1);
    assert_eq!(b.store.builds.load(Relaxed), 1);
}

#[test]
fn five_wrong_codes_lock_even_after_code_reissue_and_cancellation() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    let target = PairTarget::Address(b.address());
    for remaining in (0..5).rev() {
        let code = b.net.start_pairing().unwrap();
        let wrong = if code.code == "000000" {
            "999999"
        } else {
            "000000"
        };
        assert_eq!(
            a.net.pair(target.clone(), wrong),
            Err(NetError::WrongCode(remaining))
        );
        b.net.cancel_pairing().unwrap();
    }
    assert!(matches!(
        b.net.start_pairing(),
        Err(NetError::PairingLocked)
    ));
    assert!(matches!(
        a.net.pair(target, "000000"),
        Err(NetError::PairingLocked)
    ));
    assert!(a.row(&b).is_none());
    assert!(b.row(&a).is_none());
    assert_eq!(
        a.store.builds.load(Relaxed) + b.store.builds.load(Relaxed),
        0
    );
}

#[test]
fn cancellation_rejects_connections_with_the_old_code() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    let code = b.net.start_pairing().unwrap();
    b.net.cancel_pairing().unwrap();
    assert!(matches!(
        a.net.pair(PairTarget::Address(b.address()), &code.code),
        Err(NetError::PairingClosed)
    ));
}

#[test]
fn notify_changed_coalesces_and_waits_for_the_peer_window() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    pair(&a, &b);
    for rev in 2..=10 {
        a.store.current.store(rev, Relaxed);
        a.net.notify_changed();
    }
    // Synchronize with the worker until it has consumed the coalesced notification.
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        let state = a.net.shared.state();
        let row = state.rows.get(b.id()).unwrap();
        if let Some(due) = row.due {
            assert_eq!(due - row.last_push.unwrap(), PUSH_INTERVAL);
            break;
        }
        drop(state);
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(b.store.received(a.id()), 1);
    assert_eq!(a.store.builds.load(Relaxed), 1);
    // Move the pending deadline to the elapsed boundary without sleeping for a minute.
    {
        let mut state = a.net.shared.state();
        let row = state.rows.get_mut(b.id()).unwrap();
        row.last_push = Some(tokio::time::Instant::now() - PUSH_INTERVAL);
        row.due = Some(row.push_due());
    }
    a.net.notify_changed();
    a.wait(|| a.store.acked(b.id()).unwrap() == 10);
    assert_eq!(b.store.received(a.id()), 10);
    assert_eq!(a.store.builds.load(Relaxed), 2);
}

#[test]
fn unpair_is_authenticated_and_forgets_both_stores() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    pair(&a, &b);
    a.net.unpair(b.id()).unwrap();
    assert_eq!(a.store.received(b.id()) + b.store.received(a.id()), 0);
    assert_eq!(
        a.store.acked(b.id()).unwrap() + b.store.acked(a.id()).unwrap(),
        0
    );
    assert!(a.row(&b).unwrap().link == DeviceLink::Discovered);
    assert!(b.row(&a).unwrap().last_error.as_deref() == Some(REMOTE_UNPAIRED));
    assert!(a.net.shared.get_pin(&b.net.shared.local.key).is_err());
    assert!(b.net.shared.get_pin(&a.net.shared.local.key).is_err());
}

#[test]
fn persisted_pins_and_cursors_reconnect_without_resending() {
    let a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    pair(&a, &b);
    let old_port = b.net.local_addr().port();
    b.restart();
    b.wait(|| b.row(&a).is_some_and(|row| row.last_sync_ms.is_some()));
    assert_eq!(a.store.builds.load(Relaxed), 1);
    assert_eq!(b.store.builds.load(Relaxed), 1);
    assert!(
        a.net
            .shared
            .get_pin(&b.net.shared.local.key)
            .unwrap()
            .peer
            .address
            .port()
            == b.net.local_addr().port()
    );
    assert!(old_port != 0);
}

#[test]
fn occupied_loopback_port_falls_back_to_ephemeral_and_stop_closes_it() {
    let a = Node::new("a", 1);
    let b = Node::with_port("b", 2, a.net.local_addr().port(), 0);
    assert!(a.net.local_addr().port() != b.net.local_addr().port());
    b.net.stop();
    b.net.stop();
    assert!(
        std::net::TcpStream::connect_timeout(&b.net.local_addr(), Duration::from_secs(1)).is_err()
    );
}

#[test]
fn limits_connection_work_to_eight_slots() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    let mut connections = Vec::new();
    for _ in 0..8 {
        connections.push(std::net::TcpStream::connect(a.net.local_addr()).unwrap());
    }
    let end = Instant::now() + Duration::from_secs(3);
    while a.net.shared.wakeups.load(Relaxed) < 8 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(matches!(
        a.net.add_address(b.address()),
        Err(NetError::Busy)
    ));
    connections.pop();
    let end = Instant::now() + Duration::from_secs(3);
    while a.net.shared.wakeups.load(Relaxed) < 10 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(a.net.add_address(b.address()).is_ok());
}

#[test]
fn unknown_noise_key_and_protocol_mismatch_are_rejected() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    let rogue = Node::new("rogue", 3);
    pair(&a, &b);
    let pin = a.net.shared.get_pin(&b.net.shared.local.key).unwrap();
    runtime().block_on(async {
        let mut raw = connect_raw(b.net.local_addr()).await;
        assert!(matches!(
            test_connection::unknown(&mut raw, &rogue.net.shared, &pin).await,
            Err(NetError::UnknownPeer)
        ));
        let mut raw = connect_raw(b.net.local_addr()).await;
        assert!(matches!(
            test_connection::version(&mut raw, &a.net.shared, &pin, PROTOCOL_MAJOR + 1).await,
            Err(NetError::ProtocolMismatch)
        ));
    });
    b.wait(|| {
        b.row(&a).is_some_and(|row| {
            row.last_error.as_deref() == Some(&NetError::ProtocolMismatch.to_string())
        })
    });
    assert!(b.row(&rogue).is_none());
    assert_eq!(b.store.builds.load(Relaxed), 1);
}

#[test]
fn oversized_plaintext_and_encrypted_headers_are_rejected_without_the_body() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    pair(&a, &b);
    let pin = a.net.shared.get_pin(&b.net.shared.local.key).unwrap();
    runtime().block_on(async {
        let mut stream = TcpStream::connect(b.net.local_addr()).await.unwrap();
        stream.write_u32((MAX_FRAME + 1) as u32).await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(3), stream.read_u8()).await;
        assert!(result.is_ok_and(|read| read.is_err()));
        let mut raw = connect_raw(b.net.local_addr()).await;
        test_connection::oversize(&mut raw, &a.net.shared, &pin)
            .await
            .unwrap();
    });
    b.wait(|| {
        b.row(&a).is_some_and(|row| {
            row.last_error.as_deref() == Some(&NetError::OversizeFrame.to_string())
        })
    });
}

#[test]
fn address_filter_covers_boundaries_and_ipv4_mapped_ipv6() {
    let private = [
        "127.0.0.1",
        "10.0.0.0",
        "172.16.0.0",
        "172.31.255.255",
        "192.168.0.1",
        "100.64.0.0",
        "100.127.255.255",
        "::1",
        "fc00::1",
        "fdff::1",
        "fe80::1",
        "febf::1",
        "::ffff:192.168.0.1",
    ];
    let public = [
        "0.0.0.0",
        "172.15.255.255",
        "172.32.0.0",
        "169.254.0.1",
        "100.63.255.255",
        "100.128.0.0",
        "224.0.0.1",
        "::",
        "fe7f::1",
        "fec0::1",
        "2001:db8::1",
        "::ffff:8.8.8.8",
    ];
    assert!(private.iter().all(|ip| allowed(ip.parse().unwrap())));
    assert!(public.iter().all(|ip| !allowed(ip.parse().unwrap())));
    let mut config = NetConfig::new(Default::default(), "a".into(), "Synthetic".into());
    config.bind_ip = Ipv4Addr::LOCALHOST.into();
    assert!(matches!(
        runtime().block_on(crate::discovery::resolve("remote.example", &config)),
        Err(NetError::NetworkNotAllowed)
    ));
}

#[test]
fn discovery_refreshes_an_address_and_loses_the_last_source() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    let first = b.net.local_addr();
    let mut changed = first;
    changed.set_port(if first.port() == 1 {
        2
    } else {
        first.port() - 1
    });
    let beacon = crate::discovery::Beacon::new(&b.net.shared.local);
    let source = "mdns:fixture";
    let announcement = beacon.clone().into_announcement(vec![first]).unwrap();
    a.net
        .shared
        .announce(source.into(), announcement, None)
        .unwrap();
    assert!(matches!(a.events.try_recv(), Ok(NetEvent::Discovered(_))));
    let announcement = beacon.into_announcement(vec![changed]).unwrap();
    a.net
        .shared
        .announce(source.into(), announcement, None)
        .unwrap();
    assert!(matches!(a.events.try_recv(), Ok(NetEvent::Updated(_))));
    assert!(a.row(&b).unwrap().address.as_deref() == Some(&changed.to_string()));
    a.net.shared.lost(source);
    assert!(matches!(a.events.try_recv(), Ok(NetEvent::Lost(_))));
    assert!(a.row(&b).is_none());
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

async fn connect_raw(addr: SocketAddr) -> Raw {
    assert!(addr.ip() == std::net::IpAddr::V4(Ipv4Addr::LOCALHOST));
    Raw::new(TcpStream::connect(addr).await.unwrap())
}

#[cfg(windows)]
#[test]
#[ignore = "opt-in 60-second idle measurement on IPv4 loopback; no mDNS"]
fn idle_cost_60_seconds() {
    let baseline_threads = process_threads().len();
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    pair(&a, &b);
    let worker_ids = [worker_thread_id(&a.net), worker_thread_id(&b.net)];
    assert_ne!(worker_ids[0], worker_ids[1]);
    std::thread::sleep(Duration::from_millis(100));
    let wakeups = || a.net.shared.wakeups.load(Relaxed) + b.net.shared.wakeups.load(Relaxed);
    let start_wakeups = wakeups();
    let start_threads = process_threads();
    let start_cpu = process_cpu();
    let wall = Instant::now();
    std::thread::sleep(Duration::from_secs(60));
    let elapsed = wall.elapsed();
    let cpu = process_cpu() - start_cpu;
    let total_wakeups = wakeups() - start_wakeups;
    let end_threads = process_threads();
    let workers_present =
        |threads: &[u32]| worker_ids.iter().filter(|id| threads.contains(id)).count();
    let start_workers = workers_present(&start_threads);
    let end_workers = workers_present(&end_threads);
    println!(
        "elapsed_ms={} cpu_ms={:.4} worker_wakeups={} threads_before={} threads_start={} threads_end={} workers_start={} workers_end={}",
        elapsed.as_millis(), cpu as f64 / 10_000.0, total_wakeups, baseline_threads,
        start_threads.len(), end_threads.len(), start_workers, end_workers,
    );
    assert_eq!(total_wakeups, 0);
    assert_eq!(start_workers, 2);
    assert_eq!(end_workers, 2);
}

#[cfg(windows)]
fn worker_thread_id(net: &NetSync) -> u32 {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::GetThreadId;

    let worker = net.worker.lock().unwrap();
    // The join handle remains open for the duration of the call.
    let id = unsafe { GetThreadId(worker.as_ref().unwrap().as_raw_handle()) };
    assert_ne!(id, 0);
    id
}

#[cfg(windows)]
fn process_cpu() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut creation, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // The pseudo-handle needs no cleanup. All four outputs are valid writable pointers.
    assert!(
        unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        } != 0
    );
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    ticks(kernel) + ticks(user)
}

#[cfg(windows)]
fn process_threads() -> Vec<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;

    // The snapshot is closed once. Each enumeration call receives initialized storage.
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        assert!(handle != INVALID_HANDLE_VALUE);
        let mut thread = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..THREADENTRY32::default()
        };
        let mut has_next = Thread32First(handle, &mut thread);
        let mut ids = Vec::new();
        while has_next != 0 {
            if thread.th32OwnerProcessID == GetCurrentProcessId() {
                ids.push(thread.th32ThreadID);
            }
            has_next = Thread32Next(handle, &mut thread);
        }
        CloseHandle(handle);
        ids
    }
}
