use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Mutex;

use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::Listener;
use tokencup_collector::codex::CodexSource;
use tokencup_model::{SessionActivity, UsageSink};

use super::*;

struct SlowAntigravity {
    entered: Sender<()>,
    release: Mutex<Option<Receiver<()>>>,
}

impl UsageSource for SlowAntigravity {
    fn harness(&self) -> Harness {
        Harness::Antigravity
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    fn sync(&self, _: &mut dyn UsageSink) -> SyncStats {
        if let Some(release) = self.release.lock().unwrap().take() {
            let _ = self.entered.send(());
            let _ = release.recv_timeout(HANDSHAKE_TIMEOUT);
            tokencup_collector::common::defer_read_pass(Duration::from_millis(100));
        }
        SyncStats::default()
    }
}

fn sources(root: &Path) -> (Arc<ClaudeSource>, Arc<CodexSource>) {
    let project = root.join("projects/fixture");
    let sessions = root.join("sessions");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        project.join("fixture.jsonl"),
        include_bytes!("../../../../../fixtures/claude/request-timing.jsonl"),
    )
    .unwrap();
    std::fs::write(
        sessions.join("rollout-fixture.jsonl"),
        include_bytes!("../../../../../fixtures/codex/counters-and-tools.jsonl"),
    )
    .unwrap();
    (
        Arc::new(ClaudeSource::new(root)),
        Arc::new(CodexSource::new(root)),
    )
}

fn listen(app: &AppHandle<MockRuntime>) -> Receiver<UsageUpdated> {
    let (send, receive) = mpsc::channel();
    app.listen(USAGE_UPDATED, move |event| {
        send.send(serde_json::from_str(event.payload()).unwrap())
            .unwrap();
    });
    receive
}

#[test]
fn startup_publishes_each_committed_source_while_history_and_another_source_wait() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("fixture.db");
    let (claude, codex) = sources(dir.path());
    let (state, rx, _) = AppState::open(db.clone()).unwrap();
    state.set_usage_visible(true);
    let app = mock_builder()
        .manage(state)
        .build(mock_context(noop_assets()))
        .unwrap();
    let events = listen(app.handle());
    let (history, history_requests) = mpsc::channel();
    let (entered, slow_entered) = mpsc::channel();
    let (release, slow_release) = mpsc::channel();
    let slow = Arc::new(SlowAntigravity {
        entered,
        release: Mutex::new(Some(slow_release)),
    });
    let handle = app.handle().clone();
    let coordinator = thread::spawn(move || {
        run_coordinator(
            handle,
            rx.sync,
            || {
                (
                    vec![claude.clone(), codex.clone(), slow.clone()],
                    Some(claude.clone()),
                )
            },
            None,
            |_| Some(history),
            |_| {},
        );
    });
    history_requests.recv_timeout(HANDSHAKE_TIMEOUT).unwrap();
    slow_entered.recv_timeout(HANDSHAKE_TIMEOUT).unwrap();
    let reader = Store::open_read_only(&db).unwrap();
    let mut ready = BTreeSet::new();
    for _ in 0..2 {
        let event = events.recv_timeout(HANDSHAKE_TIMEOUT).unwrap();
        assert_eq!(event.harnesses.len(), 1);
        assert!(event.new_events > 0);
        let harness = event.harnesses[0];
        assert!(ready.insert(harness));
        assert!(reader.event_count_by_harness().unwrap()[&harness] > 0);
        assert!(reader.last_source_sync_ms(harness).unwrap().is_some());
    }
    assert_eq!(ready, BTreeSet::from([Harness::Claude, Harness::Codex]));
    assert!(app.state::<AppState>().sync_status().unwrap().syncing);
    release.send(()).unwrap();
    let event = events.recv_timeout(HANDSHAKE_TIMEOUT).unwrap();
    assert_eq!(event.harnesses, vec![Harness::Antigravity]);
    assert_eq!(event.new_events, 0);
    app.state::<AppState>()
        .sync
        .send(Request::Shutdown)
        .unwrap();
    coordinator.join().unwrap();
}

#[test]
fn unchanged_startup_publishes_while_codex_is_busy_and_the_writer_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("fixture.db");
    let (claude, codex) = sources(dir.path());
    let mut store = Store::open(&db).unwrap();
    for source in [claude.as_ref() as &dyn UsageSource, codex.as_ref()] {
        // Only the first start after a parser change has to record its replay.
        let versions = tokencup_collector::replay_versions(source.harness());
        let jobs = tokencup_store::prepare_replays(&mut store, source.harness(), versions);
        assert!(jobs.unwrap().is_empty());
        store
            .sync_usage_source(
                source,
                tokencup_collector::legacy_parser_version(source.harness()),
            )
            .unwrap();
    }
    drop(store);
    let (state, rx, _) = AppState::open(db).unwrap();
    state.set_usage_visible(true);
    let mut live = state.live_sessions.write().unwrap();
    for index in 0..2 {
        live.push(
            serde_json::from_value(serde_json::json!({
                "harness": Harness::Codex,
                "sessionId": format!("fixture-{index}"),
                "activity": SessionActivity::Running,
                "activitySinceMs": 0,
                "startedMs": 0,
                "lastEventMs": 0,
                "turnOutputTokens": 0
            }))
            .unwrap(),
        );
    }
    drop(live);
    let app = mock_builder()
        .manage(state)
        .build(mock_context(noop_assets()))
        .unwrap();
    let state = app.state::<AppState>();
    let events = listen(app.handle());
    let writer = state.lock_writer().unwrap();
    let handle = app.handle().clone();
    let started = Instant::now();
    let coordinator = thread::spawn(move || {
        run_coordinator(
            handle,
            rx.sync,
            || (vec![claude.clone(), codex.clone()], Some(claude.clone())),
            Some(super::tests::isolated_logins()),
            |_| None,
            |_| {},
        );
    });
    let mut ready = BTreeSet::new();
    for _ in 0..2 {
        let budget = Duration::from_secs(2).saturating_sub(started.elapsed());
        let event = events.recv_timeout(budget).unwrap();
        assert_eq!(event.harnesses.len(), 1);
        assert_eq!(event.new_events, 0);
        ready.extend(event.harnesses);
    }
    assert_eq!(ready, BTreeSet::from([Harness::Claude, Harness::Codex]));
    drop(writer);
    state.sync.send(Request::Shutdown).unwrap();
    coordinator.join().unwrap();
}

#[test]
fn claude_restart_budget() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;
    use tokencup_collector::common::ReadControl;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let db = root.join("restart.db");
    let (source, codex) = sources(root);
    let mut store = Store::open(&db)?;
    let large = format!(
        "{{\"type\":\"progress\",\"data\":\"{}\"}}\n",
        "x".repeat(8192)
    )
    .repeat(96);
    for i in 0..239 {
        let folder = root.join(format!("projects/project-{i}"));
        std::fs::create_dir_all(&folder)?;
        std::fs::write(
            folder.join("session.jsonl"),
            if i < 24 { &large } else { "{}\n" },
        )?;
        if i < 119 {
            let agents = folder.join("session/subagents");
            std::fs::create_dir_all(&agents)?;
            std::fs::write(agents.join("agent.jsonl"), "{}\n")?;
        }
    }
    store.sync_usage_source(
        codex.as_ref(),
        tokencup_collector::legacy_parser_version(Harness::Codex),
    )?;
    let stats = tokencup_store::sync_indexed_claude(&mut store, &source)?;
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    drop(store);
    for changed in [0, 1] {
        if changed == 1 {
            writeln!(
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(root.join("projects/project-0/session.jsonl"))?,
                "{{}}"
            )?;
        }
        let start = Instant::now();
        thread::scope(|scope| {
            scope
                .spawn(|| {
                    let wake = start.elapsed();
                    let mut store = Store::open(&db).unwrap();
                    let (stats, reads) = ReadControl::default()
                        .run(|| tokencup_store::sync_indexed_claude(&mut store, &source));
                    let stats = stats.unwrap();
                    println!(
                        "Claude restart {:?}, wake {wake:?}, {} opens, {:?}",
                        start.elapsed(),
                        reads.transcript_opens,
                        reads.timing
                    );
                    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
                    assert_eq!((stats.files_scanned, stats.files_changed), (359, changed));
                    assert_eq!(reads.transcript_opens, changed);
                    assert_eq!(reads.timing.bytes == 0, changed == 0);
                    assert!(reads.retry_at.is_none());
                })
                .join()
                .unwrap()
        });
    }

    // Also time readiness through the coordinator, with both workers active
    // and an actual usage record appended after the persisted checkpoint.
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(root.join("projects/project-0/session.jsonl"))?;
    file.write_all(include_bytes!(
        "../../../../../fixtures/claude/subagent.jsonl"
    ))?;
    writeln!(file)?;
    drop(file);
    let start = Instant::now();
    let (state, rx, _) = AppState::open(db)?;
    state.set_usage_visible(true);
    let app = mock_builder()
        .manage(state)
        .build(mock_context(noop_assets()))?;
    let events = listen(app.handle());
    let handle = app.handle().clone();
    let coordinator = thread::spawn(move || {
        run_coordinator(
            handle,
            rx.sync,
            || (vec![source.clone(), codex.clone()], Some(source.clone())),
            Some(super::tests::isolated_logins()),
            |_| None,
            |_| {},
        );
    });
    let mut ready = BTreeSet::new();
    for _ in 0..2 {
        let event = events.recv_timeout(HANDSHAKE_TIMEOUT)?;
        println!("Startup {:?} ready {:?}", event.harnesses, start.elapsed());
        if event.harnesses == [Harness::Claude] {
            assert!(event.new_events > 0);
        }
        ready.extend(event.harnesses);
    }
    app.state::<AppState>()
        .sync
        .send(Request::Shutdown)
        .unwrap();
    coordinator.join().unwrap();
    assert_eq!(ready, BTreeSet::from([Harness::Claude, Harness::Codex]));
    Ok(())
}
