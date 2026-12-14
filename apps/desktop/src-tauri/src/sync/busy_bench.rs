//! Headless Windows measurement. Run the ignored test alone in release mode.

use std::sync::atomic::AtomicU64;

use tauri::Emitter;
use tokencup_collector::codex::CodexSource;
use tokencup_insights::{quota_share, settings, Ctx};
use tokencup_model::{
    QuotaShareGroup, QuotaSink, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind,
    SessionActivity, Subscription,
};

use super::*;
use crate::{live_sessions, state::now_ms};

// The fixture drives the production transcript tracker without consulting the
// machine's process table or Claude runtime state files.
mod claude {
    #[derive(Clone, PartialEq, Eq)]
    pub(super) struct ClaudeState {
        pub(super) activity: Option<super::SessionActivity>,
        pub(super) exact: bool,
        pub(super) since_ms: i64,
        pub(super) updated_ms: i64,
        pub(super) name: Option<String>,
    }
}
#[allow(dead_code, clippy::duplicate_mod)]
#[path = "../live_sessions/tracker.rs"]
mod tracker;

const LABELS: [&str; 10] = [
    "watch",
    "collect",
    "write",
    "tracker",
    "metrics",
    "invalidate",
    "read",
    "quota",
    "emit",
    "history",
];
static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CYCLES: [AtomicU64; LABELS.len()] = [const { AtomicU64::new(0) }; LABELS.len()];
static CALLS: [AtomicU64; LABELS.len()] = [const { AtomicU64::new(0) }; LABELS.len()];
static HISTORY_LOCK_NS: AtomicU64 = AtomicU64::new(0);
static HISTORY_CPU_NS: AtomicU64 = AtomicU64::new(0);
static HISTORY_OVER_FIVE_MS: AtomicU64 = AtomicU64::new(0);
static CODEX_PASSES: AtomicU64 = AtomicU64::new(0);
static CODEX_BUSY_PASSES: AtomicU64 = AtomicU64::new(0);
static CODEX_WATCHED_PASSES: AtomicU64 = AtomicU64::new(0);
static CODEX_RETRIES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn codex_pass(busy: bool, watched: bool, retry: bool) {
    if ENABLED.load(Ordering::Relaxed) {
        CODEX_PASSES.fetch_add(1, Ordering::Relaxed);
        CODEX_BUSY_PASSES.fetch_add(u64::from(busy), Ordering::Relaxed);
        CODEX_WATCHED_PASSES.fetch_add(u64::from(watched), Ordering::Relaxed);
        CODEX_RETRIES.fetch_add(u64::from(retry), Ordering::Relaxed);
    }
}

pub(crate) fn history_batch(wall: Duration, cpu: Duration) {
    if ENABLED.load(Ordering::Relaxed) {
        HISTORY_LOCK_NS.fetch_max(wall.as_nanos() as u64, Ordering::Relaxed);
        HISTORY_CPU_NS.fetch_add(cpu.as_nanos() as u64, Ordering::Relaxed);
        if wall > Duration::from_millis(5) {
            HISTORY_OVER_FIVE_MS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn cycles() -> u64 {
    #[link(name = "kernel32")]
    extern "system" {
        fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, value: *mut u64) -> i32;
    }
    let mut value = 0;
    // SAFETY: The pseudo-handle identifies the current thread and value is writable.
    assert_ne!(
        unsafe { QueryThreadCycleTime(GetCurrentThread().0, &mut value) },
        0
    );
    value
}

thread_local! {
    static RUNTIME_THREAD_START: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(crate) struct Sample(usize, u64);

impl Drop for Sample {
    fn drop(&mut self) {
        CYCLES[self.0].fetch_add(cycles().saturating_sub(self.1), Ordering::Relaxed);
        CALLS[self.0].fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn measure(label: &str) -> Option<Sample> {
    ENABLED.load(Ordering::Relaxed).then(|| {
        let index = LABELS
            .iter()
            .position(|name| *name == label)
            .expect("work item");
        Sample(index, cycles())
    })
}

const ACCOUNT: &str = "0123456789abcdef";
const WEEK: i64 = 7 * 24 * 3_600_000;

fn quota(at: i64, reset: i64, used: f64) -> QuotaSnapshot {
    QuotaSnapshot {
        harness: Harness::Codex,
        account_key: ACCOUNT.into(),
        account_label: None,
        vendor: None,
        provider_id: None,
        plan: None,
        source: QuotaSource::Api,
        fetched_ms: at,
        windows: vec![QuotaWindow {
            kind: QuotaWindowKind::Weekly,
            label: "Weekly".into(),
            used_percent: used,
            resets_at_ms: Some(reset),
            window_minutes: Some((WEEK / 60_000) as u32),
            scope: None,
        }],
        credits_usd: None,
        error: None,
    }
}

pub(in crate::sync) struct Transcript {
    pub(in crate::sync) path: PathBuf,
    id: String,
    cwd: PathBuf,
    harness: Harness,
    templates: Vec<serde_json::Value>,
}

fn timestamp(at: i64) -> String {
    chrono::DateTime::from_timestamp_millis(at)
        .expect("synthetic time")
        .to_rfc3339()
}

impl Transcript {
    pub(in crate::sync) fn with_weekly_quota(&mut self, reset: i64) {
        self.templates[2]["payload"]["rate_limits"] = json!({
            "secondary": {"used_percent": 12, "window_minutes": 10080, "resets_at": reset / 1000}
        });
    }

    pub(in crate::sync) fn new(
        root: &Path,
        cwd: &Path,
        harness: Harness,
        index: usize,
        at: i64,
    ) -> Self {
        let id = format!("00000000-0000-4000-8000-{index:012}");
        let (path, templates, head) = if harness == Harness::Codex {
            let mut lines = include_str!("../../../../../fixtures/codex/request-timing.jsonl")
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap());
            let mut head = lines.next().unwrap();
            head["payload"]["id"] = json!(id);
            head["payload"]["cwd"] = json!(cwd);
            head["payload"]["model"] = json!("gpt-5.4");
            let user = lines.next().unwrap();
            let context = lines.next().unwrap();
            let token = lines
                .find(|row| row["payload"]["type"] == "token_count")
                .unwrap();
            (
                root.join("sessions/2026/12/10")
                    .join(format!("rollout-fixture-{id}.jsonl")),
                vec![user, context, token],
                head,
            )
        } else {
            let lines = include_str!("../../../../../fixtures/claude/streaming.jsonl")
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .collect::<Vec<_>>();
            let mut head = lines[0].clone();
            head["sessionId"] = json!(id);
            head["cwd"] = json!(cwd);
            (
                root.join("projects/fixture").join(format!("{id}.jsonl")),
                vec![lines[1].clone(), lines[4].clone(), lines[6].clone()],
                head,
            )
        };
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = File::create(&path).unwrap();
        let mut head = head;
        head["timestamp"] = json!(timestamp(at));
        writeln!(file, "{head}").unwrap();
        Self {
            path,
            id,
            cwd: cwd.into(),
            harness,
            templates,
        }
    }

    pub(in crate::sync) fn append(&mut self, seq: usize, at: i64) {
        let mut bytes = Vec::new();
        for (index, template) in self.templates.iter().enumerate() {
            let mut row = template.clone();
            row["timestamp"] = json!(timestamp(at + index as i64));
            if self.harness == Harness::Claude {
                row["sessionId"] = json!(self.id);
                row["cwd"] = json!(self.cwd);
                row["uuid"] = json!(format!("{seq}-{index}"));
                if index > 0 {
                    row["parentUuid"] = json!(format!("{seq}-0"));
                    row["message"]["id"] = json!(format!("request-{}-{seq}", self.id));
                    row["message"]["model"] = json!("claude-sonnet-4-6");
                }
            } else if row["type"] == "turn_context" {
                row["payload"]["turn_id"] = json!(format!("turn-{seq}"));
                row["payload"]["model"] = json!("gpt-5.4");
            } else if index == 2 {
                row["payload"]["info"]["total_token_usage"] =
                    json!({"input_tokens": 360 * seq, "output_tokens": 220 * seq});
            }
            writeln!(bytes, "{row}").unwrap();
        }
        OpenOptions::new()
            .append(true)
            .open(&self.path)
            .unwrap()
            .write_all(&bytes)
            .unwrap();
    }
}

pub(in crate::sync) fn setup_quota(store: &mut Store, now: i64, history: bool) {
    let mut prefs = settings::load(store).unwrap();
    prefs.subscriptions.push(Subscription {
        id: format!("codex:{ACCOUNT}"),
        label: "Fixture".into(),
        harnesses: vec![Harness::Codex],
        model_prefixes: vec![],
        monthly_usd: 20.0,
        billing_day: 1,
        since_ms: None,
        billing_source: None,
    });
    settings::save(store, &prefs).unwrap();
    store
        .record_account_login(Harness::Codex, Some(ACCOUNT), now - 7 * WEEK)
        .unwrap();
    if history {
        for week in (0..6).rev() {
            let start = now - 60_000 - week * WEEK;
            for index in 0..672 {
                // The latest week ends at startup. Other weeks are fully seeded.
                let at = start - WEEK + index * 900_000;
                store
                    .record_quota(quota(at, start, index as f64 * 0.12))
                    .unwrap();
            }
        }
    } else {
        quota_share::advance(
            &Ctx {
                store,
                now_ms: now,
                settings: &prefs,
            },
            8,
        )
        .unwrap();
    }
    store
        .record_quota(quota(now - 1, now + WEEK - 60_000, 1.0))
        .unwrap();
}

fn update_tracker(
    state: &AppState,
    app: &tauri::AppHandle<MockRuntime>,
    read: &Store,
    tracker: &mut tracker::Tracker,
    requests: &mpsc::Receiver<live_sessions::Request>,
) {
    let mut paths = std::collections::BTreeSet::new();
    let mut refresh = false;
    for request in requests.try_iter() {
        match request {
            live_sessions::Request::Changed(changed) => paths.extend(changed),
            live_sessions::Request::Refresh => refresh = true,
            _ => {}
        }
    }
    let now = now_ms();
    {
        let _cpu = crate::cpu::measure("live_tracker");
        let _sample = measure("tracker");
        for (harness, path) in paths {
            tracker.read_file(harness, path, now);
        }
        if refresh {
            tracker.set_metadata(read.recent_live_metadata(now - 3_600_000).unwrap());
        }
        if tracker.update(now) {
            *state.live_sessions.write().unwrap() = tracker.rows().to_vec();
        }
    }
    if let Some(rows) = tracker.take_event(Instant::now()) {
        let _cpu = crate::cpu::measure("event_emit");
        let _sample = measure("emit");
        app.emit(live_sessions::SESSIONS_LIVE, rows).unwrap();
    }
}

#[derive(Default)]
pub(in crate::sync) struct BenchTracker(tracker::Tracker);

impl BenchTracker {
    pub(in crate::sync) fn update(
        &mut self,
        state: &AppState,
        app: &tauri::AppHandle<MockRuntime>,
        read: &Store,
        requests: &mpsc::Receiver<live_sessions::Request>,
    ) {
        update_tracker(state, app, read, &mut self.0, requests);
    }

    pub(in crate::sync) fn emit_at(&self, now: Instant) -> Option<Instant> {
        self.0.emit_at(now)
    }
}

#[test]
#[ignore = "headless synthetic one-minute benchmark"]
fn busy_sessions() {
    // Opt-in verification adds one read per completed pass. Keep it off
    // when measuring the engine's own steady-state CPU.
    let verify = std::env::var_os("TOKENCUP_B84_VERIFY_EVENTS").is_some();
    let mut observed = std::collections::BTreeMap::new();
    let history = std::env::var_os("TOKENCUP_B84_HISTORY").is_some();
    let baseline = std::env::var_os("TOKENCUP_B84_BASELINE").is_some();
    let duration = std::env::var("TOKENCUP_B84_SECONDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(60);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .on_thread_start(|| RUNTIME_THREAD_START.set(cycles()))
        .on_thread_stop(|| {
            CYCLES[6].fetch_add(
                cycles().saturating_sub(RUNTIME_THREAD_START.get()),
                Ordering::Relaxed,
            );
        })
        .build()
        .unwrap();
    tauri::async_runtime::set(runtime.handle().clone());
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path();
    let project = root.join("fixture");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(root.join("archived_sessions")).unwrap();
    // The benchmark runs alone. The writer's Codex project discovery must
    // resolve inside the fixture, including on machines with a Codex install.
    let previous_codex = std::env::var_os("CODEX_HOME");
    std::env::set_var("CODEX_HOME", root);
    let clock = now_ms();
    let mut sessions = Vec::new();
    for (harness, offset) in [(Harness::Claude, 0), (Harness::Codex, 1_000)] {
        for index in 0..6 {
            sessions.push(Transcript::new(
                root,
                &project,
                harness,
                offset + index,
                clock - 3_000,
            ));
        }
    }
    for index in 0..600 {
        Transcript::new(
            root,
            &project,
            Harness::Codex,
            2_000 + index,
            clock - 2 * WEEK,
        );
    }
    let db = root.join("bench.db");
    setup_quota(&mut Store::open(&db).unwrap(), clock, history);
    let (state, receivers, _) = AppState::open(db.clone()).unwrap();
    let reader = Store::open_read_only(&db).unwrap();
    let app = mock_builder()
        .manage(state)
        .build(mock_context(noop_assets()))
        .unwrap();
    let state = app.state::<AppState>();
    let sources: Vec<Arc<dyn UsageSource>> = vec![
        Arc::new(ClaudeSource::new(root)),
        Arc::new(CodexSource::new(root)),
    ];
    let mut workers = Workers::new(Watchdog::start());
    workers.unpaced_codex_watch = baseline;
    workers.update(&state, &sources, None);
    let mut changes = UsageChanges::default();
    workers.request(app.handle(), None, None, true);
    while workers.syncing() {
        if let Request::Finished(harness, result) = receivers
            .sync
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
        {
            workers.finished(app.handle(), harness, *result, &mut changes);
        }
    }
    let watcher = Watcher::start(&state).unwrap();
    watcher.update_and_wait(&sources);
    state.set_usage_visible(true);
    let mut tracker = tracker::Tracker::default();
    let metrics_app = app.handle().clone();
    let (wake, ready) = mpsc::sync_channel(1);
    let metrics_thread = thread::spawn(move || {
        let start = cycles();
        let cpu = thread_cpu();
        let _ = wake.try_send(());
        metrics::run_loop(
            &metrics_app.state::<AppState>(),
            receivers.metrics,
            |_| {},
            |_| {},
            || {},
        );
        (cycles() - start, thread_cpu() - cpu)
    });
    ready.recv_timeout(HANDSHAKE_TIMEOUT).unwrap();
    let producer_app = app.handle().clone();
    let start = Instant::now();
    let end = start + Duration::from_secs(duration);
    let before = sample();
    let producer = thread::spawn(move || {
        let cpu = thread_cpu();
        for tick in 0..duration {
            let at = now_ms().saturating_sub(3);
            for session in &mut sessions {
                session.append(tick as usize + 1, at);
            }
            if tick > 0 && tick % 10 == 0 {
                let state = producer_app.state::<AppState>();
                state
                    .lock_writer()
                    .unwrap()
                    .record_quota(quota(at, clock + WEEK - 60_000, 1.0 + tick as f64 / 10.0))
                    .unwrap();
                state.sync.send(Request::QuotaSharesPending).unwrap();
            }
            thread::sleep(
                (start + Duration::from_secs(tick + 1)).saturating_duration_since(Instant::now()),
            );
        }
        thread_cpu() - cpu
    });
    ENABLED.store(true, Ordering::Relaxed);
    let range = TimeRange {
        from_ms: clock - 24 * 3_600_000,
        to_ms: clock + 3_600_000,
    };
    let mut next_read = start;
    let mut next_analytics = start;
    let mut reads = ReadLatency::default();
    let mut peak_running = 0;
    let mut batches = 0;
    let mut targeted_codex = 0;
    let mut max_lag = Duration::ZERO;
    let mut batch_started = None;
    let mut prior_history = 0;
    let mut checkpoint = start + Duration::from_secs(60);
    let mut first_weekly = None;
    loop {
        let now = Instant::now();
        if let Some(batch) = watcher.take_due(true, now) {
            batch_started = batch.opened_at();
            batches += 1;
            batch.publish_live(&state);
            // The desktop forwards changed Codex paths as well as Claude
            // paths. Omitting them scans all 600 dormant files on each pass.
            let codex = (!batch.full).then_some(batch.codex.as_ref()).flatten();
            if codex.is_some_and(|paths| !paths.is_empty()) {
                targeted_codex += 1;
            }
            workers.request_with_paths(
                app.handle(),
                (!batch.full).then_some(&batch.affected),
                batch.claude.as_ref(),
                codex,
                Some(&batch.antigravity),
                false,
            );
        }
        workers.advance(app.handle(), now);
        update_tracker(
            &state,
            app.handle(),
            &reader,
            &mut tracker,
            &receivers.live_sessions,
        );
        peak_running = peak_running.max(
            tracker
                .rows()
                .iter()
                .filter(|row| row.activity == SessionActivity::Running)
                .count(),
        );
        if let Some(event) = changes.take_due(now, now_ms()) {
            let _sample = measure("emit");
            app.emit(crate::state::USAGE_UPDATED, event).unwrap();
            state.devices.notify_changed();
        }
        if now >= next_read {
            let _sample = measure("read");
            let analytics = now >= next_analytics;
            dashboard(app.handle(), range, analytics, &mut reads);
            dashboard(app.handle(), range, false, &mut reads);
            if analytics {
                tauri::async_runtime::block_on(async {
                    let result = commands::get_quota_shares(
                        app.handle().clone(),
                        range,
                        QuotaShareGroup::Total,
                        None,
                        None,
                    )
                    .await
                    .unwrap();
                    let result = result.deserialize::<tokencup_model::QuotaShares>().unwrap();
                    if first_weekly.is_none() && !result.pools.is_empty() {
                        first_weekly = Some(start.elapsed());
                    }
                });
                next_analytics = now + Duration::from_millis(2_500);
            }
            next_read = now + Duration::from_secs(1);
        }
        if history && now >= checkpoint {
            let position = quota_share::snapshot_progress(&reader).unwrap().0;
            println!(
                "history snapshots in last minute {}",
                position - prior_history
            );
            prior_history = position;
            checkpoint += Duration::from_secs(60);
        }
        if now >= end && !workers.has_usage_work() && watcher.deadline(true).is_none() {
            break;
        }
        let deadline = [
            Some(next_read),
            watcher.deadline(true),
            workers.deadline(),
            changes.due_at(now),
            tracker.emit_at(now),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap();
        match receivers
            .sync
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(Request::Finished(harness, finished)) => {
                if let Some(opened) = batch_started {
                    max_lag = max_lag.max(opened.elapsed());
                }
                workers.finished(app.handle(), harness, *finished, &mut changes);
                if verify {
                    let now = now_ms();
                    reader
                        .for_each_live_event(
                            TimeRange {
                                from_ms: clock,
                                to_ms: now + 1,
                            },
                            |event| {
                                observed
                                    .entry((event.harness, event.session_id, event.ts_ms))
                                    .or_insert((now - event.ts_ms, event.output));
                            },
                        )
                        .unwrap();
                }
            }
            Ok(Request::QuotaSharesPending) => workers.quota_shares_pending(),
            _ => {}
        }
    }
    let elapsed = start.elapsed();
    let total_cpu = sample().0 - before.0;
    ENABLED.store(false, Ordering::Relaxed);
    let producer_cpu = producer.join().unwrap();
    state.metrics_stopped.store(true, Ordering::Release);
    state.invalidate_live();
    let (metrics_cycles, metrics_cpu) = metrics_thread.join().unwrap();
    CYCLES[4].store(metrics_cycles, Ordering::Relaxed);
    drop(runtime);
    if let Some(value) = previous_codex {
        std::env::set_var("CODEX_HOME", value);
    } else {
        std::env::remove_var("CODEX_HOME");
    }
    assert!(peak_running >= 10, "running peaks {peak_running}");
    assert!(batches >= duration / 3, "watch batches {batches}");
    assert!(reader
        .last_event_ms()
        .unwrap()
        .is_some_and(|at| at >= clock));
    println!(
        "wall {:.3} s, app CPU {:.3} s ({:.2}% one core), fixture CPU {:.3} s, metrics CPU {:.3} s",
        elapsed.as_secs_f64(),
        (total_cpu - producer_cpu).as_secs_f64(),
        100.0 * (total_cpu - producer_cpu).as_secs_f64() / elapsed.as_secs_f64(),
        producer_cpu.as_secs_f64(),
        metrics_cpu.as_secs_f64()
    );
    for (index, label) in LABELS.iter().enumerate() {
        println!(
            "{label} {:.3} Mcycles, {} calls",
            CYCLES[index].load(Ordering::Relaxed) as f64 / 1_000_000.0,
            CALLS[index].load(Ordering::Relaxed)
        );
    }
    println!("watch batches {batches}, peak running {peak_running}, max watch lag {:.2} ms, weekly first publish {:.2?}", max_lag.as_secs_f64() * 1_000.0, first_weekly);
    println!(
        "Codex passes {}, busy {}, watcher-paced {}, retry requests {}",
        CODEX_PASSES.load(Ordering::Relaxed),
        CODEX_BUSY_PASSES.load(Ordering::Relaxed),
        CODEX_WATCHED_PASSES.load(Ordering::Relaxed),
        CODEX_RETRIES.load(Ordering::Relaxed),
    );
    if history {
        println!(
            "history CPU {:.3} s, max writer hold {:.3} ms, holds over 5 ms {}",
            HISTORY_CPU_NS.load(Ordering::Relaxed) as f64 / 1_000_000_000.0,
            HISTORY_LOCK_NS.load(Ordering::Relaxed) as f64 / 1_000_000.0,
            HISTORY_OVER_FIVE_MS.load(Ordering::Relaxed)
        );
    }
    reads.print("Steady");
    println!("Targeted Codex batches {targeted_codex}");
    if verify {
        assert!(
            targeted_codex > 0,
            "no changed Codex paths reached the worker"
        );
        for (harness, output) in [(Harness::Claude, 30), (Harness::Codex, 220)] {
            let mut latencies = Vec::new();
            let mut total = 0;
            for ((source, _, _), (delay, tokens)) in &observed {
                if *source == harness {
                    latencies.push(*delay);
                    total += tokens;
                }
            }
            latencies.sort_unstable();
            let n = latencies.len();
            assert_eq!(n as u64, duration * 6);
            assert_eq!(total, duration * 6 * output);
            println!(
                "Visible {harness:?} n={n} output={total} p50={} p95={} max={} ms",
                latencies[(n - 1) / 2],
                latencies[(n * 95).div_ceil(100) - 1],
                latencies[n - 1]
            );
        }
    }
}
