use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Instant;

use serde_json::{json, Value};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::{App, Listener, WebviewWindow, WebviewWindowBuilder};
use tokencup_model::{Harness, TokenCounts, UsageEvent, UsageSink};

use super::*;
use crate::contract_tests::invoke;
use crate::state::read_ctx;

struct Node {
    app: App<MockRuntime>,
    window: WebviewWindow<MockRuntime>,
    events: Receiver<()>,
    key: u8,
    _dir: tempfile::TempDir,
}

impl Node {
    fn new(key: u8) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        let ts_ms = now_ms();
        let cwd = dir.path().to_string_lossy().into_owned();
        {
            let mut writer = state.writer.lock().unwrap();
            writer.split_project(&cwd).unwrap();
            writer
                .insert_events(vec![UsageEvent {
                    id: format!("fixture-event-{key}"),
                    harness: Harness::Codex,
                    session_id: format!("fixture-session-{key}"),
                    cwd: Some(cwd),
                    project_id: None,
                    git_branch: None,
                    model: "gpt-5".into(),
                    ts_ms,
                    tokens: TokenCounts {
                        output: u64::from(key),
                        ..TokenCounts::default()
                    },
                    cost_usd: Some(f64::from(key)),
                    latency_ms: None,
                    ttft_ms: None,
                    timing_estimated: false,
                    tool_calls: 0,
                    tool_names: Vec::new(),
                    is_error: false,
                    capture: Default::default(),
                    is_subagent: false,
                }])
                .unwrap();
        }
        *state.live.write().unwrap() = read_ctx(&state.db, |ctx| {
            state.subscription_usage.live_local_with_speeds(ctx)
        })
        .unwrap();
        let app = mock_builder()
            .manage(state)
            .invoke_handler(crate::command_handler())
            .build(mock_context(noop_assets()))
            .unwrap();
        let window = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let (send, events) = mpsc::channel();
        app.listen_any(DEVICES_CHANGED, move |_| {
            let _ = send.send(());
        });
        Self {
            app,
            window,
            events,
            key,
            _dir: dir,
        }
    }

    fn state(&self) -> State<'_, AppState> {
        self.app.state()
    }

    fn configure(&self, prefs: SyncSettings) {
        let state = self.state();
        let revision = {
            let mut writer = state.writer.lock().unwrap();
            let mut persisted = settings::load(&writer).unwrap();
            persisted.sync = Some(prefs.clone());
            settings::save(&mut writer, &persisted).unwrap();
            state.next_settings_revision()
        };
        state
            .devices
            .configure(
                &state.db,
                prefs,
                revision,
                emitter(self.app.handle().clone()),
                |mut config, store, callback| {
                    config.port = 0;
                    NetSync::start_loopback_for_test(config, store, callback, self.key)
                },
            )
            .unwrap();
    }

    fn handle(&self) -> Handle {
        self.state().devices.handle().unwrap()
    }

    fn addr(&self) -> SocketAddr {
        let addr = self.handle().net.local_addr();
        assert!(addr.ip() == Ipv4Addr::LOCALHOST);
        addr
    }

    fn id(&self) -> String {
        self.state().devices.local.id.clone()
    }

    fn call(&self, command: &str, args: Value) -> Value {
        invoke(&self.window, command, args).unwrap()
    }

    fn wait_for_device(&self, predicate: impl Fn(&[DeviceInfo]) -> bool) {
        let end = Instant::now() + Duration::from_secs(6);
        while !predicate(&self.state().devices.devices()) {
            self.events
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .unwrap();
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.state().devices.shutdown();
    }
}

fn enabled() -> SyncSettings {
    SyncSettings {
        enabled: true,
        ..SyncSettings::default()
    }
}

fn connect(a: &Node, b: &Node) {
    a.configure(enabled());
    b.configure(SyncSettings {
        manual_addresses: vec![a.addr().to_string()],
        ..enabled()
    });
    let a_id = a.id();
    let b_id = b.id();
    b.wait_for_device(|rows| rows.iter().any(|row| row.id == a_id));
    let probe = a.call(
        "add_device_address",
        json!({"address": b.addr().to_string()}),
    );
    assert_eq!(probe["link"], "discovered");
    let offer = a.call("start_pairing", json!({}));
    let code = offer["code"].as_str().unwrap();
    let wrong = if code == "000000" { "999999" } else { "000000" };
    let error = invoke(&b.window, "pair_device", json!({"id": a_id, "code": wrong})).unwrap_err();
    assert_eq!(error, "配对码不正确（还可再试 4 次）");
    let paired = b.call("pair_device", json!({"id": a_id, "code": code}));
    assert_eq!(paired["link"], "paired");
    for (node, peer_id) in [(a, &b_id), (b, &a_id)] {
        node.wait_for_device(|rows| {
            rows.iter()
                .any(|row| row.id == *peer_id && row.last_sync_ms.is_some())
        });
    }
}

#[test]
fn loopback_pairs_scopes_and_unpairs_two_app_states() {
    let a = Node::new(1);
    let b = Node::new(2);
    let started = Instant::now();
    let local = a.call("get_devices", json!({}));
    assert_eq!(local.as_array().unwrap().len(), 1);
    assert_eq!(local[0]["link"], "local");
    assert!(a.state().devices.handle().is_none());

    connect(&a, &b);
    let paired_ms = started.elapsed().as_secs_f64() * 1000.0;
    let now = now_ms();
    let range = json!({"fromMs": now - 172_800_000, "toMs": now + 60_000});
    let mut read_max_ms: f64 = 0.0;
    for (node, peer) in [(&a, &b), (&b, &a)] {
        let rows = node.call("get_devices", json!({}));
        assert_eq!(rows[0]["id"], node.id());
        assert_eq!(rows[1]["id"], peer.id());
        let started = Instant::now();
        let both = node.call("get_overview", json!({"range": range}));
        read_max_ms = read_max_ms.max(started.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(both["requests"], 2);
        assert_eq!(both["byDevice"].as_array().unwrap().len(), 2);
        let local_scope = json!({"devices": [node.id()]});
        let peer_scope = json!({"devices": [peer.id()]});
        let local = node.call(
            "get_overview",
            json!({"range": range, "scope": local_scope}),
        );
        assert_eq!(local["requests"], 1);
        assert_eq!(local["costUsd"], f64::from(node.key));
        let scoped = node.call("get_overview", json!({"range": range, "scope": peer_scope}));
        assert_eq!(scoped["requests"], 1);
        assert_eq!(scoped["costUsd"], f64::from(peer.key));
        let sessions = node.call(
            "get_sessions",
            json!({"query": {"limit": 10, "offset": 0}, "scope": peer_scope}),
        );
        assert_eq!(sessions.as_array().unwrap().len(), 1);
        assert_eq!(sessions[0]["deviceId"], peer.id());
        let live = node.call("get_live", json!({}));
        assert_eq!(live["todayTokens"], 3);
        assert_eq!(live["activeSessions"], 1);
    }

    let mut live_max_ms: f64 = 0.0;
    for _ in 0..1000 {
        let started = Instant::now();
        let live = a.state().live_stats().unwrap();
        live_max_ms = live_max_ms.max(started.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(live.today_tokens, 3);
    }
    assert!(live_max_ms < 5.0);

    let prev_addr = a.addr();
    let mut prefs = a.call("get_settings", json!({}));
    prefs["sync"]["widgetAllDevices"] = json!(false);
    a.call("set_settings", json!({"settings": prefs}));
    assert_eq!(a.addr(), prev_addr);
    assert_eq!(a.call("get_live", json!({}))["todayTokens"], 1);
    assert_eq!(
        a.call("get_overview", json!({"range": range}))["requests"],
        2
    );

    let started = Instant::now();
    assert_eq!(a.call("unpair_device", json!({"id": b.id()})), true);
    b.wait_for_device(|rows| {
        rows.iter()
            .any(|row| row.id == a.id() && row.last_error.as_deref() == Some("已在对方取消配对"))
    });
    for (node, peer) in [(&a, &b), (&b, &a)] {
        assert_eq!(
            node.call("get_overview", json!({"range": range}))["requests"],
            1
        );
        assert_eq!(node.call("get_live", json!({}))["todayTokens"], node.key);
        assert_eq!(node.handle().store.acked(&peer.id()).unwrap(), 0);
        let old_addr = node.addr();
        node.configure(SyncSettings::default());
        assert!(node.state().devices.handle().is_none());
        assert_eq!(
            node.call("get_devices", json!({}))
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(TcpStream::connect_timeout(&old_addr, Duration::from_millis(100)).is_err());
    }
    println!(
        "paired_ms={paired_ms:.3} teardown_ms={:.3} overview_max_ms={read_max_ms:.3} live_calls=1000 live_max_ms={live_max_ms:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    );
}

#[test]
fn unchanged_settings_do_not_emit_and_projection_changes_advance_revision() {
    let node = Node::new(3);
    node.configure(enabled());
    node.events.try_iter().for_each(drop);
    let previous_addr = node.addr();
    let store = node.handle().store;
    let old_rev = store.local_revision().unwrap();
    let mut temp = Store::open_in_memory().unwrap();
    let snapshot = store.delta_since("fixture", 0).unwrap();
    peerdata::apply_delta(&mut temp, &node.id(), &snapshot).unwrap();
    assert_eq!(temp.peer_summaries().unwrap()[&node.id()].projects.len(), 1);
    node.configure(enabled());
    assert!(node.events.try_recv().is_err());
    node.configure(SyncSettings {
        share_project_names: false,
        ..enabled()
    });
    assert_eq!(node.addr(), previous_addr);
    let new_rev = store.local_revision().unwrap();
    assert!(new_rev > old_rev);
    let snapshot = store.delta_since("fixture", old_rev).unwrap();
    let applied = peerdata::apply_delta(&mut temp, &node.id(), &snapshot).unwrap();
    let peers = temp.peer_summaries().unwrap();
    assert_eq!(applied.revision, new_rev);
    assert!(peers[&node.id()].projects.is_empty());

    node.configure(SyncSettings {
        device_name: Some("Fixture rename".into()),
        allow_any_network: true,
        ..enabled()
    });
    assert_eq!(
        node.call("get_devices", json!({}))[0]["name"],
        "Fixture rename"
    );
    assert!(TcpStream::connect_timeout(&previous_addr, Duration::from_millis(100)).is_err());
    node.call("start_pairing", json!({}));
    node.call("cancel_pairing", json!({}));
}

#[cfg(windows)]
#[test]
#[ignore = "opt-in 60-second app sync idle measurement on IPv4 loopback"]
fn app_sync_idle_60_seconds() {
    use std::sync::atomic::Ordering::Relaxed;
    let a = Node::new(1);
    let b = Node::new(2);
    a.call("get_settings", json!({}));
    let off_threads = process_thread_count();
    assert!(a.state().devices.handle().is_none() && b.state().devices.handle().is_none());
    connect(&a, &b);
    let wakeups = || {
        [&a, &b]
            .into_iter()
            .map(|node| {
                let state = node.state();
                let lifecycle = state.devices.lifecycle.lock().unwrap();
                let session = lifecycle.session.as_ref().unwrap();
                (
                    session.handle.net.worker_wakeups_for_test(),
                    session.worker.wakeups.load(Relaxed),
                )
            })
            .fold((0, 0), |(n, s), (net, store)| (n + net, s + store))
    };
    thread::sleep(Duration::from_millis(150));
    let start_wakeups = wakeups();
    let start_threads = process_thread_count();
    let start_cpu = process_cpu();
    let wall = Instant::now();
    thread::sleep(Duration::from_secs(60));
    let elapsed = wall.elapsed();
    let cpu_ms = (process_cpu() - start_cpu) as f64 / 10_000.0;
    let end_wakeups = wakeups();
    let active_threads = process_thread_count();
    let mut closed = 0;
    for node in [&a, &b] {
        let addr = node.addr();
        node.configure(SyncSettings::default());
        assert!(node.state().devices.handle().is_none());
        assert!(node
            .state()
            .devices
            .lifecycle
            .lock()
            .unwrap()
            .session
            .is_none());
        if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_err() {
            closed += 1;
        }
    }
    let net_wakeups = end_wakeups.0 - start_wakeups.0;
    let store_wakeups = end_wakeups.1 - start_wakeups.1;
    println!(
        "elapsed_ms={} cpu_ms={cpu_ms:.4} net_wakeups={net_wakeups} store_wakeups={store_wakeups} threads_off_before={off_threads} threads_start={start_threads} threads_end={active_threads} threads_off_after={} closed_listeners={closed}",
        elapsed.as_millis(), process_thread_count()
    );
    assert_eq!((net_wakeups, store_wakeups, closed), (0, 0, 2));
}

#[cfg(windows)]
fn process_cpu() -> u64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // The pseudo-handle is valid for this process and the outputs are writable.
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    }
    .unwrap();
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    ticks(kernel) + ticks(user)
}

#[cfg(windows)]
fn process_thread_count() -> usize {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows::Win32::System::Threading::GetCurrentProcessId;
    // Each successful enumeration writes an entry into the initialized structure.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).unwrap();
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..THREADENTRY32::default()
        };
        let mut found = Thread32First(snapshot, &mut entry);
        let mut count = 0;
        while found.is_ok() {
            count += usize::from(entry.th32OwnerProcessID == GetCurrentProcessId());
            found = Thread32Next(snapshot, &mut entry);
        }
        CloseHandle(snapshot).unwrap();
        count
    }
}

#[test]
fn cached_peer_today_merges_price_parts_into_live() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
    {
        let mut live = state.live.write().unwrap();
        live.0.today_cost_usd = 7.0;
        live.0.estimated_cost_usd = Some(4.0);
        live.0.unpriced_requests = Some(1);
        *state.devices.snapshot.today.write().unwrap() = PeerToday {
            usage: tokencup_store::devices::Usage {
                cost_usd: 6.0,
                estimated_cost_usd: 2.0,
                unpriced_requests: 3,
                ..Default::default()
            },
            ..Default::default()
        };
    }
    let live = state.live_stats().unwrap();
    assert_eq!(live.today_cost_usd, 13.0);
    assert_eq!(live.estimated_cost_usd, Some(6.0));
    assert_eq!(live.unpriced_requests, Some(4));
}
