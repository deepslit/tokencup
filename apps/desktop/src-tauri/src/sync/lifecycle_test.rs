use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{self, SyncSender, TryRecvError};
use std::sync::Mutex;

use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::{Listener, RunEvent, WebviewUrl, WebviewWindowBuilder};
use tokencup_collector::claude::ClaudeSource;
use tokencup_model::{TimeRange, UsageSink};

use super::*;
use crate::{commands, handle_run_event, metrics, windows};

struct GatedClaude {
    source: ClaudeSource,
    started: SyncSender<()>,
    release: Mutex<Option<Receiver<()>>>,
}

impl UsageSource for GatedClaude {
    fn harness(&self) -> Harness {
        Harness::Claude
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        self.source.watch_roots()
    }

    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let stats = self.source.sync(sink);
        if let Some(release) = self.release.lock().unwrap().take() {
            self.started.send(()).unwrap();
            release
                .recv_timeout(HANDSHAKE_TIMEOUT)
                .expect("test did not release the initial pass");
        }
        stats
    }
}

fn append(project: &Path, request: &str) -> (i64, Instant) {
    let fixture = include_str!("../../../../../fixtures/claude/request-timing.jsonl");
    let mut record: serde_json::Value =
        serde_json::from_str(fixture.lines().nth(1).unwrap()).unwrap();
    let ts = now_ms();
    record["timestamp"] = chrono::DateTime::from_timestamp_millis(ts)
        .unwrap()
        .to_rfc3339()
        .into();
    record["sessionId"] = "fixture".into();
    record["uuid"] = request.into();
    record["message"]["id"] = request.into();
    let mut line = serde_json::to_vec(&record).unwrap();
    line.push(b'\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(project.join("fixture.jsonl"))
        .unwrap();
    let start = Instant::now();
    file.write_all(&line).unwrap();
    (ts, start)
}

fn wait_for_commit(
    state: &AppState,
    reader: &Store,
    ts: Option<i64>,
    after: i64,
    deadline: Instant,
) -> Option<(i64, Instant)> {
    while Instant::now() < deadline {
        // Usage rows are committed one file at a time. Wait until the
        // coordinator has also processed the pass result and last_success.
        if ts.is_none_or(|ts| {
            reader
                .last_collected_event_ms()
                .is_ok_and(|last| last == Some(ts))
        }) && state.status.lock().is_ok_and(|status| !status.syncing)
        {
            if let Ok(Some(success)) = reader.last_source_sync_ms(Harness::Claude) {
                let observed = Instant::now();
                if success > after && observed < deadline {
                    return Some((success, observed));
                }
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    None
}

/// Time for the pass itself on top of a batch window, on a developer machine.
const PASS_BUDGET: Duration = Duration::from_millis(1_250);

/// What a CI runner may add to a deadline. Shared runners, macOS ones above
/// all, now and then deliver a file event or wake a thread a second or more
/// late. The product budget stays the measure: a commit past it is printed,
/// and with the allowance the visible deadline still ends well before the
/// hidden batch window, so a dashboard that kept the hidden pace after
/// reopening fails on every machine.
fn runner_allowance() -> Duration {
    if std::env::var_os("CI").is_some() {
        Duration::from_millis(2_500)
    } else {
        Duration::ZERO
    }
}

/// Passes when `elapsed` is within the product budget, or within the CI
/// allowance on top of it, which it reports.
fn within(what: &str, elapsed: Duration, budget: Duration) -> bool {
    if elapsed > budget && elapsed <= budget + runner_allowance() {
        println!(
            "{what} took {:.3} s, over the {:.3} s budget, accepted with the CI allowance",
            elapsed.as_secs_f64(),
            budget.as_secs_f64()
        );
    }
    elapsed <= budget + runner_allowance()
}

fn live(app: &AppHandle<MockRuntime>) -> (Option<i64>, f64) {
    let live = tauri::async_runtime::block_on(commands::get_live(app.clone())).unwrap();
    (live.last_event_ms, live.tokens_per_sec_series.iter().sum())
}

#[test]
fn tray_keeps_ingesting_and_live_usage_resumes_after_reopen() {
    let hidden_budget = watcher::HIDDEN_WINDOW + PASS_BUDGET * 2;
    let visible_budget = watcher::VISIBLE_WINDOW + PASS_BUDGET;
    let live_budget = visible_budget + Duration::from_millis(1_500);
    // A reopened dashboard that kept collecting at the hidden pace must
    // miss the visible deadline, also with the CI allowance.
    assert!(visible_budget + runner_allowance() < watcher::HIDDEN_WINDOW);
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("projects/fixture");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.path().join("fixture.db");
    let (state, receivers, _) = AppState::open(db.clone()).unwrap();
    initialize_fixture_claude_parser(&state, dir.path());
    append(&project, "initial");
    let reader = Store::open_read_only(db).unwrap();
    let app = mock_builder()
        .manage(state)
        .build(mock_context(noop_assets()))
        .unwrap();
    let main = WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
        .build()
        .unwrap();
    let widget = WebviewWindowBuilder::new(&app, "widget", WebviewUrl::default())
        .build()
        .unwrap();
    let app_handle = app.handle().clone();
    windows::update_usage_visibility(&app_handle);
    assert!(app_handle.state::<AppState>().is_usage_visible());
    let emits = Arc::new(AtomicUsize::new(0));
    let seen = emits.clone();
    app.listen(USAGE_UPDATED, move |_| {
        seen.fetch_add(1, Ordering::Relaxed);
    });

    let (started, start) = mpsc::sync_channel(1);
    let (release, released) = mpsc::sync_channel(1);
    let source: Arc<dyn UsageSource> = Arc::new(GatedClaude {
        source: ClaudeSource::new(dir.path()),
        started,
        release: Mutex::new(Some(released)),
    });
    let worker_app = app_handle.clone();
    let sync_thread = thread::spawn(move || {
        run_coordinator(
            worker_app,
            receivers.sync,
            || (vec![source.clone()], None),
            None,
            |_| None,
            |_| {},
        );
    });
    let metric_app = app_handle.clone();
    let metrics_thread = thread::spawn(move || {
        metrics::run_loop(
            &metric_app.state::<AppState>(),
            receivers.metrics,
            |_| {},
            |_| {},
            || {},
        );
    });
    start
        .recv_timeout(HANDSHAKE_TIMEOUT)
        .expect("initial pass did not reach the test gate");
    let (in_flight, _) = append(&project, "in-flight");

    let (tray, tray_ready) = mpsc::sync_channel(1);
    let (reopen, reopen_request) = mpsc::sync_channel(1);
    let (reopened, reopened_ready) = mpsc::sync_channel(1);
    let driver_app = app_handle.clone();
    let driver = thread::spawn(move || {
        let state = driver_app.state::<AppState>();
        tray_ready
            .recv_timeout(HANDSHAKE_TIMEOUT)
            .expect("mock window close did not reach the tray");
        assert!(!state.is_usage_visible());
        release.send(()).unwrap();
        // Finish the gated startup pass before timing a separate hidden append.
        let (startup_success, _) =
            wait_for_commit(&state, &reader, None, 0, Instant::now() + HANDSHAKE_TIMEOUT)
                .expect("initial pass did not finish after release");
        let (ts, hidden_start) = append(&project, "hidden");
        let (hidden_success, hidden_commit) = wait_for_commit(
            &state,
            &reader,
            Some(ts),
            startup_success,
            hidden_start + hidden_budget + runner_allowance(),
        )
        .unwrap_or_else(|| {
            let status = state.status.lock().unwrap();
            let last = reader.last_collected_event_ms().unwrap();
            panic!(
                "hidden usage missed its batch deadline (syncing {}, in-flight latest {}, hidden latest {}, recorded success {})",
                status.syncing,
                last == Some(in_flight),
                last == Some(ts),
                reader.last_source_sync_ms(Harness::Claude).unwrap().is_some(),
            );
        });
        let hidden_elapsed = hidden_commit.duration_since(hidden_start);
        assert!(within("hidden commit", hidden_elapsed, hidden_budget));
        let mut imported_in_flight = false;
        reader
            .for_each_live_event(
                TimeRange {
                    from_ms: in_flight,
                    to_ms: in_flight + 1,
                },
                |event| {
                    imported_in_flight |= event.session_id == "fixture";
                },
            )
            .unwrap();
        assert!(imported_in_flight, "the append made during sync was lost");
        assert_eq!(
            emits.load(Ordering::Relaxed),
            0,
            "hidden sync emitted a usage update"
        );

        reopen.send(()).unwrap();
        reopened_ready
            .recv_timeout(HANDSHAKE_TIMEOUT)
            .expect("mock dashboard did not reopen");
        assert!(state.is_usage_visible());
        let (_, previous_series) = live(&driver_app);
        let (ts, visible_start) = append(&project, "visible-again");
        let (_, visible_commit) = wait_for_commit(
            &state,
            &reader,
            Some(ts),
            hidden_success,
            visible_start + visible_budget + runner_allowance(),
        )
        .expect("usage missed its visible deadline after reopening");
        let visible_elapsed = visible_commit.duration_since(visible_start);
        assert!(within("reopened commit", visible_elapsed, visible_budget));
        let live_limit = live_budget + runner_allowance();
        let live_elapsed = loop {
            let elapsed = visible_start.elapsed();
            assert!(
                elapsed < live_limit,
                "live usage stayed stale after reopening"
            );
            let (last, series) = live(&driver_app);
            if state.live_ready.load(Ordering::Acquire)
                && last == Some(ts)
                && series > previous_series
            {
                break visible_start.elapsed();
            }
            thread::sleep(Duration::from_millis(20));
        };
        assert!(
            within("live refresh", live_elapsed, live_budget),
            "live usage stayed stale after reopening"
        );
        println!("Mock lifecycle latency in seconds, hidden commit {:.3}, reopened commit {:.3}, live refresh {:.3}", hidden_elapsed.as_secs_f64(), visible_elapsed.as_secs_f64(), live_elapsed.as_secs_f64());
    });

    let mut widget = Some(widget);
    let mut main_reopened = None;
    let mut first_exit_request = true;
    app.run(move |app, event| match event {
        RunEvent::Ready => main.destroy().unwrap(),
        RunEvent::ExitRequested { code: None, .. } if first_exit_request => {
            first_exit_request = false;
            handle_run_event(app, event);
            let _ = tray.send(());
        }
        // Allow MockRuntime to exit after the driver has finished or failed an assertion.
        RunEvent::ExitRequested { code: None, .. } => {}
        RunEvent::MainEventsCleared => {
            if let Some(widget) = widget.take() {
                widget.destroy().unwrap();
            }
            match reopen_request.try_recv() {
                Ok(()) => {
                    // The mock removes its runtime window but emits no Destroyed event to
                    // clear Tauri's label registry, so this generation needs a fresh label.
                    main_reopened = Some(
                        WebviewWindowBuilder::new(app, "main-reopened", WebviewUrl::default())
                            .build()
                            .unwrap(),
                    );
                    windows::update_usage_visibility(app);
                    let _ = reopened.send(());
                }
                Err(TryRecvError::Disconnected) => {
                    if let Some(window) = main_reopened.take() {
                        window.destroy().unwrap();
                    } else {
                        // A failed hidden-ingest assertion still needs to stop the event loop.
                        let window =
                            WebviewWindowBuilder::new(app, "test-exit", WebviewUrl::default())
                                .build()
                                .unwrap();
                        window.destroy().unwrap();
                    }
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        event => handle_run_event(app, event),
    });

    sync_thread.join().unwrap();
    let state = app_handle.state::<AppState>();
    state.metrics_stopped.store(true, Ordering::Release);
    state.invalidate_live();
    metrics_thread.join().unwrap();
    driver.join().unwrap();
}
