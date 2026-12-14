use super::proxy::{Cut, Proxy, Rule};
use super::synthetic::SyntheticStore;
use super::*;
use crate::discovery::Beacon;
use crate::pairing::Pairing;
use crate::state::{epoch_ms, FIRST_RETRY};

const CUT_AT: usize = 96_000;
const MULTI_RECORD: usize = 240_000;

fn pair_via(a: &Node, b: &Node, addr: SocketAddr) -> Result<DeviceInfo> {
    let code = b.net.start_pairing()?;
    a.net
        .pair(PairTarget::Address(addr.to_string()), &code.code)
}

fn advance(net: &NetSync, duration: Duration) {
    net.request(|reply| Command::Advance(duration, reply))
        .unwrap();
}

fn await_error(node: &Node, peer: &Node, expected: NetError) {
    let expected = expected.to_string();
    node.wait(|| node.row(peer).and_then(|row| row.last_error).as_ref() == Some(&expected));
}

fn announce(node: &Node, peer: &Node, addr: SocketAddr) {
    let beacon = Beacon::new(&peer.net.shared.local);
    let advertisement = beacon.into_announcement(vec![addr]).unwrap();
    node.net
        .shared
        .announce("mdns:matrix".into(), advertisement, None)
        .unwrap();
    node.net.notify_changed();
}

#[test]
fn restart_either_side_mid_sync() {
    let started = Instant::now();
    for (restart_sender, fault) in [(true, Cut::Drop), (false, Cut::Reset)] {
        let mut a = Node::with_port("a", 1, 0, MULTI_RECORD);
        let mut b = Node::with_port("b", 2, 0, MULTI_RECORD);
        let proxy = Proxy::start(
            b.net.local_addr(),
            Rule {
                cut: Some((CUT_AT, fault)),
                ..Rule::default()
            },
        );
        pair_via(&a, &b, proxy.addr()).unwrap();
        assert_eq!(proxy.cut_at(), CUT_AT);
        assert_eq!(b.store.received(a.id()), 0);
        assert_eq!(a.store.acked(b.id()).unwrap(), 0);
        await_error(&a, &b, NetError::Unreachable);
        proxy.reroute(b.net.local_addr(), Rule::default());
        if restart_sender {
            a.restart();
        } else {
            b.restart();
            proxy.reroute(b.net.local_addr(), Rule::default());
            advance(&a.net, PUSH_INTERVAL);
        }
        paired_and_synced(&a, &b);
        assert!(a.row(&b).unwrap().last_error.is_none());
        // Model an ACK lost after the receiver made the revision durable.
        a.store.acked.lock().unwrap().remove(b.id());
        let builds = a.store.builds.load(Relaxed);
        a.restart();
        a.wait(|| a.store.acked(b.id()).unwrap() == 1);
        assert_eq!(a.store.builds.load(Relaxed), builds);
    }
    println!(
        "restart_cases=2 cut_bytes={} elapsed_ms={}",
        CUT_AT,
        started.elapsed().as_millis()
    );
}

#[test]
fn silent_for_ten_minutes_then_returns() {
    let started = Instant::now();
    let a = Node::with_port("a", 1, 0, MULTI_RECORD);
    let b = Node::new("b", 2);
    let proxy = Proxy::start(
        b.net.local_addr(),
        Rule {
            cut: Some((CUT_AT, Cut::Silence)),
            ..Rule::default()
        },
    );
    pair_via(&a, &b, proxy.addr()).unwrap();
    assert_eq!(proxy.cut_at(), CUT_AT);
    assert!(a.row(&b).unwrap().last_error.is_none());
    advance(&a.net, crate::protocol::IO_TIMEOUT + Duration::from_secs(3));
    await_error(&a, &b, NetError::Timeout);
    assert!(!a.row(&b).unwrap().online);
    advance(&b.net, crate::protocol::IO_TIMEOUT + Duration::from_secs(1));
    await_error(&b, &a, NetError::Timeout);
    assert_eq!(b.store.received(a.id()), 0);
    // Restore forwarding for new connections at the ten-minute boundary.
    proxy.reroute(b.net.local_addr(), Rule::default());
    advance(&a.net, Duration::from_secs(587));
    paired_and_synced(&a, &b);
    println!(
        "offline_ms=600000 timeout_ms=10000 elapsed_ms={}",
        started.elapsed().as_millis()
    );
}

#[test]
fn stale_manual_address_recovers_on_discovery_refresh() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    let old = Proxy::start(b.net.local_addr(), Rule::default());
    pair_via(&a, &b, old.addr()).unwrap();
    paired_and_synced(&a, &b);
    let new = Proxy::start(b.net.local_addr(), Rule::default());
    assert_ne!(old.addr(), new.addr());
    drop(old);
    a.store.current.store(2, Relaxed);
    a.net.notify_changed();
    advance(&a.net, PUSH_INTERVAL);
    await_error(&a, &b, NetError::Unreachable);
    assert_eq!(b.store.received(a.id()), 1);
    let started = Instant::now();
    announce(&a, &b, new.addr());
    a.wait(|| a.store.acked(b.id()).unwrap() == 2);
    assert_eq!(b.store.received(a.id()), 2);
    assert_eq!(
        a.row(&b).unwrap().address.as_deref(),
        Some(new.addr().to_string().as_str())
    );
    assert!(a.row(&b).unwrap().last_error.is_none());
    println!("address_recovery_ms={}", started.elapsed().as_millis());
}

#[test]
fn clock_skew_keeps_offer_expiry_and_revision_order_monotonic() {
    let now = epoch_ms();
    runtime().block_on(async {
        tokio::time::pause();
        for skew in [-86_400_000, -300_000, 300_000, 86_400_000] {
            let mut offer = Pairing::default();
            let code = offer.start_at_wall_time(now + skew).unwrap();
            assert_eq!(code.expires_ms, now + skew + 120_000);
            tokio::time::advance(Duration::from_millis(119_999)).await;
            offer.expire();
            assert!(offer.expires().is_some());
            tokio::time::advance(Duration::from_millis(1)).await;
            offer.expire();
            assert!(offer.expires().is_none());
        }
    });
    let (_a_dir, a_store, a_events, a) = synthetic_node(1, 1, now + 86_400_000);
    let (_b_dir, b_store, b_events, b) = synthetic_node(2, 1, now);
    let a_id = a_store.id().unwrap();
    let b_id = b_store.id().unwrap();
    let mut previous = a_store.local_revision().unwrap();
    pair_synthetic(&a, &b);
    wait_for(&a_events, || a_store.acked(&b_id).unwrap() == previous);
    wait_for(&b_events, || b_store.received(&a_id).unwrap() == previous);
    for skew in [-300_000, 300_000, 86_400_000] {
        a_store.change_at(now - skew).unwrap();
        let next = a_store.local_revision().unwrap();
        assert!(next > previous);
        a.notify_changed();
        advance(&a, PUSH_INTERVAL);
        wait_for(&a_events, || a_store.acked(&b_id).unwrap() == next);
        assert_eq!(b_store.received(&a_id).unwrap(), next);
        previous = next;
    }
}

#[test]
fn wire_version_skew_is_rejected_but_app_version_skew_syncs() {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    a.config.app_version = Some("0.1.0".into());
    b.config.app_version = Some("9.0.0".into());
    a.restart();
    b.restart();
    pair(&a, &b);
    assert_eq!(a.row(&b).unwrap().app_version.as_deref(), Some("9.0.0"));
    assert_eq!(b.row(&a).unwrap().app_version.as_deref(), Some("0.1.0"));
    let incompatible = Node::new("incompatible", 3);
    for proto in [PROTOCOL_MAJOR - 1, PROTOCOL_MAJOR + 1] {
        let mut synthetic = Shared::new(
            incompatible.config.clone(),
            Identity::from_secret(Zeroizing::new([3; 32])).unwrap(),
            incompatible.store.clone(),
            Box::new(|_| {}),
            incompatible.net.local_addr(),
        )
        .unwrap();
        synthetic.local.meta.proto = proto;
        let code = b.net.start_pairing().unwrap();
        let pin = a.net.shared.get_pin(&b.net.shared.local.key).unwrap();
        runtime().block_on(async {
            let addr = b.net.local_addr();
            let mut raw = connect_raw(addr).await;
            assert!(matches!(
                crate::pairing::outgoing(&mut raw, addr, &synthetic, &code.code, None, None).await,
                Err(NetError::ProtocolMismatch)
            ));
            let mut raw = connect_raw(b.net.local_addr()).await;
            assert_eq!(
                test_connection::version(&mut raw, &a.net.shared, &pin, proto).await,
                Err(NetError::ProtocolMismatch),
            );
        });
        await_error(&b, &a, NetError::ProtocolMismatch);
        a.net.notify_changed();
        advance(&a.net, PUSH_INTERVAL);
        b.wait(|| b.row(&a).unwrap().last_error.is_none());
    }
    assert_eq!(
        a.store.builds.load(Relaxed) + b.store.builds.load(Relaxed),
        2
    );
}

#[test]
fn simultaneous_pairing_converges() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    let a_code = a.net.start_pairing().unwrap();
    let b_code = b.net.start_pairing().unwrap();
    let barrier = std::sync::Barrier::new(2);
    let a_net = &a.net;
    let target_b = PairTarget::Address(b.address());
    let rendezvous = &barrier;
    std::thread::scope(|scope| {
        let pair_ab = scope.spawn(move || {
            rendezvous.wait();
            a_net.pair(target_b, &b_code.code)
        });
        barrier.wait();
        let paired = b
            .net
            .pair(PairTarget::Address(a.address()), &a_code.code)
            .unwrap();
        assert_eq!(paired.link, DeviceLink::Paired);
        assert_eq!(pair_ab.join().unwrap().unwrap().link, DeviceLink::Paired);
    });
    paired_and_synced(&a, &b);
    assert_eq!(a.net.devices().len() + b.net.devices().len(), 4);
}

#[test]
fn wrong_code_lockout_ends_after_ten_minutes() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    let code = b.net.start_pairing().unwrap();
    let wrong = if code.code == "000000" {
        "000001"
    } else {
        "000000"
    };
    let target = PairTarget::Address(b.address());
    for remaining in (0..5).rev() {
        assert_eq!(
            a.net.pair(target.clone(), wrong),
            Err(NetError::WrongCode(remaining))
        );
    }
    advance(&b.net, Duration::from_secs(590));
    assert_eq!(b.net.start_pairing(), Err(NetError::PairingLocked));
    advance(&b.net, Duration::from_secs(10));
    assert_eq!(
        pair_via(&a, &b, b.net.local_addr()).unwrap().link,
        DeviceLink::Paired
    );
    paired_and_synced(&a, &b);
}

#[test]
fn an_offline_revoked_peer_forgets_on_reconnect() {
    let a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    pair(&a, &b);
    b.net.stop();
    a.net.unpair(b.id()).unwrap();
    assert_eq!(a.store.received(b.id()), 0);
    assert_eq!(b.store.received(a.id()), 1);
    let started = Instant::now();
    b.restart();
    b.wait(|| {
        b.row(&a)
            .is_some_and(|row| row.last_error.as_deref() == Some(REMOTE_UNPAIRED))
            && b.store.received(a.id()) == 0
    });
    assert_eq!(b.row(&a).unwrap().link, DeviceLink::Discovered);
    assert_eq!(b.store.acked(a.id()).unwrap(), 0);
    println!("revocation_recovery_ms={}", started.elapsed().as_millis());
}

#[test]
fn three_devices_converge_then_remove_one() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    let c = Node::new("c", 3);
    for (sender, receiver) in [(&a, &b), (&b, &c), (&c, &a)] {
        pair(sender, receiver);
    }
    for node in [&a, &b, &c] {
        assert_eq!(
            node.net
                .devices()
                .iter()
                .filter(|row| row.link == DeviceLink::Paired)
                .count(),
            2
        );
    }
    a.net.unpair(c.id()).unwrap();
    b.net.unpair(c.id()).unwrap();
    assert_eq!(c.store.received(a.id()) + c.store.received(b.id()), 0);
    assert_eq!(a.store.received(c.id()) + b.store.received(c.id()), 0);
    a.store.current.store(2, Relaxed);
    a.net.notify_changed();
    advance(&a.net, PUSH_INTERVAL);
    a.wait(|| a.store.acked(b.id()).unwrap() == 2);
    assert_eq!(b.store.received(a.id()), 2);
    assert_eq!(c.store.received(a.id()), 0);
}

#[test]
fn duplicate_device_ids_and_keys_do_not_replace_a_pin() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    pair(&a, &b);
    let clone = Node::new("a", 3);
    assert!(matches!(
        pair_via(&clone, &a, a.net.local_addr()),
        Err(NetError::UnexpectedDevice)
    ));
    assert!(matches!(
        pair_via(&clone, &b, b.net.local_addr()),
        Err(NetError::UnexpectedDevice)
    ));
    let exact = Node::new("a", 1);
    assert!(matches!(
        pair_via(&exact, &a, a.net.local_addr()),
        Err(NetError::UnexpectedDevice)
    ));
    // A copied key and ID look like a restart to a third party. No new pin is created.
    assert_eq!(
        pair_via(&exact, &b, b.net.local_addr()).unwrap().link,
        DeviceLink::Paired
    );
    assert_eq!(b.net.devices().len(), 2);
    assert_eq!(b.store.received(a.id()), 1);
}

#[test]
fn first_sync_of_a_year_of_synthetic_usage() {
    let now = epoch_ms();
    let (_a_dir, a_store, a_events, a) = synthetic_node(1, 365, now);
    let (_b_dir, b_store, b_events, b) = synthetic_node(2, 0, now);
    let a_id = a_store.id().unwrap();
    let b_id = b_store.id().unwrap();
    let expected = a_store.local_revision().unwrap();
    assert!(expected >= 4_380);
    let started = Instant::now();
    pair_synthetic(&a, &b);
    let paired = Instant::now();
    wait_for(&a_events, || {
        a_store.acked(&b_id).unwrap() == expected
            && a.devices()
                .iter()
                .any(|row| row.id == b_id && row.last_sync_ms.is_some())
    });
    wait_for(&b_events, || b_store.received(&a_id).unwrap() == expected);
    let elapsed = started.elapsed();
    let row = a.devices().into_iter().find(|row| row.id == b_id).unwrap();
    assert!(row.last_error.is_none());
    println!(
        "days=365 synthetic_events=4380 revision={} elapsed_ms={} after_pair_ms={} wire_bytes={}{}",
        expected,
        elapsed.as_millis(),
        paired.elapsed().as_millis(),
        row.bytes_sent.unwrap_or_default() + row.bytes_received.unwrap_or_default(),
        process_peak(),
    );
    a.stop();
    b.stop();
}

#[test]
fn receiver_sqlite_write_lock_leaves_no_partial_apply() {
    let a = Node::new("a", 1);
    let b = Node::new("b", 2);
    let db_path = b.config.data_dir.join("write-lock.sqlite");
    let mut blocker = rusqlite::Connection::open(&db_path).unwrap();
    let receiver = rusqlite::Connection::open(db_path).unwrap();
    receiver.busy_timeout(Duration::ZERO).unwrap();
    *b.store.apply_gate.lock().unwrap() = Some(receiver);
    let lock = blocker
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    pair_via(&a, &b, b.net.local_addr()).unwrap();
    await_error(&b, &a, NetError::Summary);
    await_error(&a, &b, NetError::Unreachable);
    assert_eq!(a.store.acked(b.id()).unwrap(), 0);
    assert_eq!(b.store.received(a.id()), 0);
    lock.rollback().unwrap();
    let started = Instant::now();
    advance(&a.net, FIRST_RETRY + PUSH_INTERVAL);
    paired_and_synced(&a, &b);
    println!("sqlite_recovery_ms={}", started.elapsed().as_millis());
}

#[test]
fn throttled_100_kb_per_second_frame_exceeds_old_total_timeout() {
    const LEN: usize = 1_060_000;
    let a = Node::with_port("a", 1, 0, LEN);
    let b = Node::new("b", 2);
    let proxy = Proxy::start(
        b.net.local_addr(),
        Rule {
            delay: Duration::from_millis(10),
            bytes_per_second: Some(100_000),
            ..Rule::default()
        },
    );
    let started = Instant::now();
    pair_via(&a, &b, proxy.addr()).unwrap();
    wait_for(&a.events, || a.store.acked(b.id()).unwrap() == 1);
    paired_and_synced(&a, &b);
    assert!(started.elapsed() > crate::protocol::IO_TIMEOUT);
    assert!(a.row(&b).unwrap().last_error.is_none());
    println!(
        "link_bytes_per_second=100000 payload_bytes={} elapsed_ms={}",
        LEN,
        started.elapsed().as_millis()
    );
}

fn wait_for(events: &Receiver<NetEvent>, predicate: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(25);
    while !predicate() {
        events
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap();
    }
}

fn synthetic_node(
    key: u8,
    days: u16,
    now_ms: i64,
) -> (
    tempfile::TempDir,
    Arc<SyntheticStore>,
    Receiver<NetEvent>,
    NetSync,
) {
    let dir = tempfile::Builder::new()
        .prefix("tokencup-b47-")
        .tempdir()
        .unwrap();
    let store =
        Arc::new(SyntheticStore::open(&dir.path().join("synthetic.sqlite"), days, now_ms).unwrap());
    let mut config = NetConfig::new(
        dir.path().to_owned(),
        store.id().unwrap(),
        "Synthetic".into(),
    );
    config.bind_ip = Ipv4Addr::LOCALHOST.into();
    config.port = 0;
    let (net, events) = test_start(config, Arc::clone(&store), key).unwrap();
    // Bind in this order so the worker and SQLite connection drop before the directory.
    (dir, store, events, net)
}

fn pair_synthetic(a: &NetSync, b: &NetSync) {
    let code = b.start_pairing().unwrap();
    a.pair(PairTarget::Address(b.local_addr().to_string()), &code.code)
        .unwrap();
}

#[cfg(windows)]
fn process_peak() -> String {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size,
        ..Default::default()
    };
    // The pseudo-handle stays valid and the output structure owns its storage.
    assert_ne!(
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) },
        0
    );
    format!(
        " process_peak_working_set_bytes={}",
        counters.PeakWorkingSetSize
    )
}

#[cfg(not(windows))]
fn process_peak() -> &'static str {
    ""
}
