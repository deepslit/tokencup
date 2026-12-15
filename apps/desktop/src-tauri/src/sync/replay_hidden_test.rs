//! A parser-upgrade replay runs while no window is visible (UPGRADE-REPLAY rule 6).
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Mutex;

use tauri::test::{mock_builder, mock_context, noop_assets};
use tokencup_model::UsageSink;

use super::*;

/// An Antigravity source with nothing to read. Its replay pass can be held open.
struct ReplayProbe {
    replays: AtomicUsize,
    interrupted: AtomicBool,
    entered: Sender<()>,
    release: Mutex<Option<Receiver<()>>>,
}

impl ReplayProbe {
    fn new(hold: bool) -> (Arc<Self>, Receiver<()>, Sender<()>) {
        let (entered, on_enter) = mpsc::channel();
        let (release, on_release) = mpsc::channel();
        let probe = Arc::new(Self {
            replays: AtomicUsize::new(0),
            interrupted: AtomicBool::new(false),
            entered,
            release: Mutex::new(hold.then_some(on_release)),
        });
        (probe, on_enter, release)
    }
}

impl UsageSource for ReplayProbe {
    fn harness(&self) -> Harness {
        Harness::Antigravity
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    fn sync(&self, _: &mut dyn UsageSink) -> SyncStats {
        let replay = thread::current()
            .name()
            .is_some_and(|name| name.starts_with("replay-"));
        if replay {
            self.replays.fetch_add(1, Ordering::SeqCst);
            if let Some(release) = self.release.lock().unwrap().take() {
                self.entered.send(()).unwrap();
                release.recv_timeout(HANDSHAKE_TIMEOUT).unwrap();
                self.interrupted.store(
                    tokencup_collector::common::interrupt_requested(),
                    Ordering::SeqCst,
                );
            }
        }
        SyncStats::default()
    }
}

const KEY: &str = "sync.parser_version.antigravity";
// The replay waits while the machine's CPU is busy, as on a test runner.
const FINISH_TIMEOUT: Duration = Duration::from_secs(180);

fn pending_replay(db: &Path) {
    let version = tokencup_collector::legacy_parser_version(Harness::Antigravity);
    assert!(version > 0);
    Store::open(db)
        .unwrap()
        .kv_set(
            KEY,
            &serde_json::json!({"version": version, "replay_pending": true, "replay_parsed": false}),
        )
        .unwrap();
}

fn replay_pending(db: &Path) -> bool {
    Store::open_read_only(db)
        .unwrap()
        .kv_get::<serde_json::Value>(KEY)
        .unwrap()
        .is_none_or(|progress| progress["replay_pending"] != false)
}

fn wait_for_replay(db: &Path) {
    let deadline = Instant::now() + FINISH_TIMEOUT;
    while replay_pending(db) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
}

fn start(
    db: &Path,
    probe: Arc<ReplayProbe>,
    visible: bool,
) -> (tauri::App<tauri::test::MockRuntime>, thread::JoinHandle<()>) {
    let (state, rx, _) = AppState::open(db.to_owned()).unwrap();
    state.set_usage_visible(visible);
    let app = mock_builder()
        .manage(state)
        .build(mock_context(noop_assets()))
        .unwrap();
    let handle = app.handle().clone();
    let coordinator = thread::spawn(move || {
        run_coordinator(
            handle,
            rx.sync,
            move || (vec![probe.clone() as Arc<dyn UsageSource>], None),
            None,
            |_| None,
            |_| {},
        );
    });
    (app, coordinator)
}

#[test]
fn a_replay_finishes_while_no_window_is_visible() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("fixture.db");
    pending_replay(&db);
    let (probe, _, _) = ReplayProbe::new(false);
    let (app, coordinator) = start(&db, probe.clone(), false);
    assert!(!app.state::<AppState>().is_usage_visible());
    wait_for_replay(&db);
    assert!(!replay_pending(&db), "the hidden replay did not finish");
    assert_eq!(probe.replays.load(Ordering::SeqCst), 1);
    app.state::<AppState>()
        .sync
        .send(Request::Shutdown)
        .unwrap();
    coordinator.join().unwrap();
}

#[test]
fn a_running_replay_carries_on_when_the_window_hides() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("fixture.db");
    pending_replay(&db);
    let (probe, entered, release) = ReplayProbe::new(true);
    let (app, coordinator) = start(&db, probe.clone(), true);
    entered.recv_timeout(FINISH_TIMEOUT).unwrap();
    let state = app.state::<AppState>();
    state.set_usage_visible(false);
    // Let the coordinator handle the change before the pass goes on.
    thread::sleep(Duration::from_millis(1_500));
    release.send(()).unwrap();
    wait_for_replay(&db);
    assert!(
        !replay_pending(&db),
        "the replay stopped when the window hid"
    );
    assert!(!probe.interrupted.load(Ordering::SeqCst));
    // The pass that was running finished it: nothing started over.
    assert_eq!(probe.replays.load(Ordering::SeqCst), 1);
    state.sync.send(Request::Shutdown).unwrap();
    coordinator.join().unwrap();
}
