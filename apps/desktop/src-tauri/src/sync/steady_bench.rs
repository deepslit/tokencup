//! Run through tools/steady_bench.py with an offline release build.
//! Set TOKENCUP_B67_SCENARIO to s1 (script phase sync, 600 seconds), s1b
//! (sync, at least 70 seconds), or s3 (dashboard). The script creates and
//! deletes its own copies. The mock runtime creates no windows and only the
//! usage watcher, usage workers and metrics loop are started.
//! TOKENCUP_B67_SAFETY_SYNC=1 requires synthetic inputs in a fresh directory.
//! It adds the production five-minute incremental sweep and unique usage writes.
//! The "widget" variant reads live usage alone and never starts a WebView.

use std::fs::{File, OpenOptions};
use std::hint::black_box;
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Local;
use serde_json::json;
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::Manager;
use tokencup_collector::{claude::ClaudeSource, common::ReadControl, legacy_parser_version};
use tokencup_model::{BreakdownBy, Harness, RequestSort, TimeRange, UsageSource};
use tokencup_store::Store;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessIoCounters, GetProcessTimes, GetThreadTimes,
    IO_COUNTERS,
};

use super::{
    sync_source, AppState, Request, SyncWriter, UsageChanges, Watchdog, Watcher, Workers,
    HANDSHAKE_TIMEOUT,
};
use crate::{commands, metrics};

#[path = "busy_bench.rs"]
pub(super) mod busy;

fn ticks(time: FILETIME) -> u64 {
    u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
}

pub(super) fn thread_cpu() -> Duration {
    let mut times = [FILETIME::default(); 4];
    let [creation, exit, kernel, user] = &mut times;
    // SAFETY: The pseudo-handle is valid and all out parameters are distinct.
    unsafe { GetThreadTimes(GetCurrentThread(), creation, exit, kernel, user) }
        .expect("thread CPU counters");
    Duration::from_nanos((ticks(*kernel) + ticks(*user)) * 100)
}

pub(super) fn sample() -> (Duration, u64) {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let mut memory = PROCESS_MEMORY_COUNTERS_EX2 {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        PrivateWorkingSetSize: usize::MAX,
        ..Default::default()
    };
    // SAFETY: The pseudo-handle is valid for this process and all out buffers match their sizes.
    unsafe {
        let process = GetCurrentProcess();
        GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user)
            .expect("process CPU counters");
        GetProcessMemoryInfo(process, (&raw mut memory).cast(), memory.cb)
            .expect("process memory counters");
    }
    assert_ne!(memory.PrivateWorkingSetSize, usize::MAX);
    (
        Duration::from_nanos((ticks(kernel) + ticks(user)) * 100),
        memory.PrivateWorkingSetSize as u64,
    )
}

fn io_counts() -> IO_COUNTERS {
    let mut io = IO_COUNTERS::default();
    // SAFETY: the pseudo-handle belongs to this process and the output buffer is writable.
    unsafe { GetProcessIoCounters(GetCurrentProcess(), &mut io) }.expect("process I/O counters");
    io
}

fn report(label: &str, start: Instant, before: (Duration, u64)) {
    let (cpu, memory) = sample();
    let elapsed = start.elapsed().as_secs_f64();
    let cpu_per_min = (cpu - before.0).as_secs_f64() * 60.0 / elapsed;
    println!(
        "{label}: {elapsed:.2} s wall, {cpu_per_min:.3} CPU s/min ({:.2}% of one core), private WS {:.2} -> {:.2} MiB",
        cpu_per_min / 0.6,
        before.1 as f64 / 1_048_576.0,
        memory as f64 / 1_048_576.0
    );
}

// Errors from private inputs can contain paths or data. Emit only the step name.
fn checked<T, E>(result: Result<T, E>, operation: &str) -> T {
    result.unwrap_or_else(|_| panic!("{operation} failed"))
}

struct Append {
    path: PathBuf,
    batches: Vec<Vec<u8>>,
    unique: bool,
}

impl Append {
    fn open(root: &Path, relative: &str) -> Self {
        let relative = Path::new(relative);
        assert!(relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_))));
        let path = root.join("projects").join(relative);
        let file = File::open(&path).expect("open copied transcript");
        let size = file.metadata().expect("copied transcript metadata").len();
        let mut input = BufReader::new(file);
        input
            .seek(SeekFrom::Start(size.saturating_sub(4 * 1024 * 1024)))
            .expect("seek copied transcript");
        let mut line = Vec::new();
        input
            .read_until(b'\n', &mut line)
            .expect("discard partial line");
        let mut batches = Vec::new();
        let mut batch = Vec::new();
        let mut lines = 0;
        loop {
            line.clear();
            if input
                .read_until(b'\n', &mut line)
                .expect("read copied line")
                == 0
            {
                break;
            }
            if line.len() <= 64 * 1024 && line.ends_with(b"\n") {
                batch.extend(&line);
                lines += 1;
                if lines == 4 {
                    batches.push(std::mem::take(&mut batch));
                    lines = 0;
                }
            }
        }
        assert!(
            !batches.is_empty(),
            "copied transcript has no complete batches"
        );
        Self {
            path,
            batches,
            unique: std::env::var_os("TOKENCUP_B67_SAFETY_SYNC").is_some(),
        }
    }

    fn write(&self, tick: usize) {
        let record;
        let bytes = if self.unique {
            // A repeated message ID is de-duplicated. Give each synthetic turn a new
            // identity so the steady run also exercises allocation and invalidation.
            let id = self
                .path
                .file_stem()
                .and_then(|s| s.to_str())
                .expect("fixture name");
            let event = json!({
                "type": "assistant", "sessionId": id, "uuid": format!("{id}-{tick}"),
                "timestamp": chrono::Utc::now().to_rfc3339(),
                "message": {
                    "id": format!("msg_{id}_{tick}"), "model": "claude-opus-demo",
                    "content": [{"type": "text", "text": "fixture"}],
                    "usage": {"input_tokens": 10, "output_tokens": 20, "cache_read_input_tokens": 35}
                }
            });
            record = format!("{event}\n").into_bytes();
            &record
        } else {
            &self.batches[tick % self.batches.len()]
        };
        OpenOptions::new()
            .append(true)
            .open(&self.path)
            .and_then(|mut output| output.write_all(bytes))
            .expect("append to copied transcript");
    }
}

fn sync(state: &AppState, source: &ClaudeSource, control: &ReadControl) -> bool {
    let mut writer = SyncWriter::open(state).expect("open sync reader");
    writer.harness = Some(Harness::Claude);
    let (result, reads) = control.run(|| sync_source(source, &mut writer));
    let (stats, _) = checked(result, "sync copy");
    assert!(
        stats.errors.is_empty() || reads.retry_at.is_some(),
        "sync failed"
    );
    if stats.files_changed > 0 {
        state.invalidate_usage();
    }
    stats.files_changed > 0
}

#[derive(Default)]
struct ReadLatency {
    live: Duration,
    analytics: Duration,
    samples: std::collections::BTreeMap<&'static str, Vec<Duration>>,
}

impl ReadLatency {
    fn command<T, E>(&mut self, name: &'static str, start: Instant, result: Result<T, E>) -> T {
        let value = checked(result, name);
        let max = if name == "get_live" {
            &mut self.live
        } else {
            &mut self.analytics
        };
        let elapsed = start.elapsed();
        *max = (*max).max(elapsed);
        self.samples.entry(name).or_default().push(elapsed);
        value
    }

    fn print(&self, label: &str) {
        println!(
            "{label} maximum command latency: live {:.2} ms, analytics {:.2} ms",
            self.live.as_secs_f64() * 1000.0,
            self.analytics.as_secs_f64() * 1000.0
        );
        for (name, samples) in &self.samples {
            let mut sorted = samples.clone();
            sorted.sort_unstable();
            let n = sorted.len();
            let limit = Duration::from_millis(if *name == "get_live" { 5 } else { 20 });
            let over = sorted.iter().filter(|&&ms| ms >= limit).count();
            let ms = |index: usize| sorted[index].as_secs_f64() * 1e3;
            println!(
                "{label} {name} n={n} p50={:.4} p95={:.4} max={:.4} ms over_budget={over} first={:.4} ms",
                ms((n - 1) / 2),
                ms((n * 95).div_ceil(100) - 1),
                ms(n - 1),
                samples[0].as_secs_f64() * 1e3
            );
        }
    }
}

fn dashboard(
    app: &tauri::AppHandle<MockRuntime>,
    range: TimeRange,
    analytics: bool,
    latency: &mut ReadLatency,
) {
    tauri::async_runtime::block_on(async {
        let live = latency.command(
            "get_live",
            Instant::now(),
            commands::get_live(app.clone()).await,
        );
        black_box(checked(serde_json::to_vec(&live), "encode live"));
        if !analytics {
            return;
        }
        let overview = latency.command(
            "get_overview",
            Instant::now(),
            commands::get_overview(app.clone(), range, None).await,
        );
        black_box(overview);
        black_box(latency.command(
            "get_series",
            Instant::now(),
            commands::get_series(app.clone(), range, None, None, None).await,
        ));
        for by in [BreakdownBy::Harness, BreakdownBy::Model] {
            black_box(latency.command(
                "get_breakdown",
                Instant::now(),
                commands::get_breakdown(app.clone(), range, by, None, None).await,
            ));
        }
        let query = checked(
            serde_json::from_value(json!({
                "range": {"fromMs":range.from_ms,"toMs":range.to_ms}, "offset":0, "limit":50,
                "sort": RequestSort::Newest
            })),
            "request query",
        );
        black_box(latency.command(
            "get_requests",
            Instant::now(),
            commands::get_requests(app.clone(), query, None, None).await,
        ));
    });
}

fn seed_synthetic(root: &Path, database: &Path, phase: &str) {
    assert_ne!(phase, "replay");
    let input = include_str!("../../../../../fixtures/claude/streaming.jsonl");
    let projects = root.join("projects/synthetic");
    std::fs::create_dir_all(&projects).unwrap();
    let now = chrono::Utc::now() - chrono::Duration::seconds(30);
    let fixture_cwd = root.join("synthetic-project");
    std::fs::create_dir_all(&fixture_cwd).unwrap();
    let mut active = String::new();
    for name in ["first", "second"] {
        let mut output = File::create(projects.join(format!("{name}.jsonl"))).unwrap();
        for (index, line) in input.lines().enumerate() {
            let mut record: serde_json::Value = serde_json::from_str(line).unwrap();
            record["sessionId"] = json!(name);
            record["cwd"] = json!(fixture_cwd);
            record["timestamp"] =
                json!((now + chrono::Duration::seconds(index as i64)).to_rfc3339());
            writeln!(output, "{record}").unwrap();
        }
        active.push_str(&format!("synthetic/{name}.jsonl\n"));
    }
    std::fs::write(root.join("active.txt"), active).unwrap();
    let mut store = checked(Store::open(database), "open synthetic store");
    let source = ClaudeSource::new(root);
    let stats = checked(
        store.sync_usage_source(&source, legacy_parser_version(Harness::Claude)),
        "seed synthetic store",
    );
    assert!(stats.events_inserted > 0 && stats.errors.is_empty());
}

fn warm_live_p50(app: &tauri::AppHandle<MockRuntime>) -> Duration {
    let mut samples = [Duration::ZERO; 1001];
    tauri::async_runtime::block_on(async {
        for sample in &mut samples {
            let start = Instant::now();
            black_box(checked(commands::get_live(app.clone()).await, "get_live"));
            *sample = start.elapsed();
        }
    });
    samples.sort_unstable();
    samples[samples.len() / 2]
}

#[test]
#[ignore = "works on disposable local copies of the database and transcripts"]
fn steady_cpu_memory() {
    let root =
        PathBuf::from(std::env::var_os("TOKENCUP_B65_BENCH_DIR").expect("benchmark directory"));
    assert!(root.is_absolute() && root.components().any(|part| part.as_os_str() == ".dev"));
    let phase = std::env::var("TOKENCUP_B67_SCENARIO").unwrap_or_else(|_| {
        match std::env::var("TOKENCUP_B65_PHASE").as_deref() {
            Ok("sync") => "s1",
            Ok("dashboard") => "s3",
            Ok("replay") => "replay",
            _ => panic!("missing benchmark phase"),
        }
        .into()
    });
    let sweeps = std::env::var_os("TOKENCUP_B67_SAFETY_SYNC").is_some();
    if sweeps {
        assert!(std::env::var_os("TOKENCUP_B67_SYNTHETIC").is_some());
        assert!(!root.exists(), "use a fresh benchmark directory");
    }
    let db = root.join("run.db");
    if std::env::var_os("TOKENCUP_B67_SYNTHETIC").is_some() {
        seed_synthetic(&root, &db, &phase);
    }
    assert!(db.is_file());
    let startup = Instant::now();
    let initial = sample();
    drop(checked(Store::open(&db), "open or migrate backup"));
    report("Database open and migration", startup, initial);
    let open = Instant::now();
    let (state, receivers, _) = checked(AppState::open(db), "open benchmark state");
    report("App state open", open, initial);
    let app = mock_builder()
        .manage(state)
        .build(mock_context(noop_assets()))
        .expect("mock state");
    let state = app.state::<AppState>();
    let source = ClaudeSource::new(&root);
    let control = ReadControl::default();
    let version = legacy_parser_version(Harness::Claude);
    let pending = || {
        checked(
            state
                .writer
                .lock()
                .expect("writer lock")
                .needs_timing_replay(Harness::Claude, version),
            "read replay progress",
        )
    };
    if phase == "replay" {
        let start = Instant::now();
        let before = sample();
        let mut passes = 0;
        while pending() {
            sync(&state, &source, &control);
            passes += 1;
            if passes % 60 == 0 {
                report("replay progress", start, before);
            }
        }
        report("Claude replay", start, before);
        println!("Replay passes: {passes}");
        return;
    }
    let widget = phase == "widget";
    assert!(matches!(phase.as_str(), "s1" | "s1b" | "s3") || (widget && sweeps));
    assert!(!pending(), "steady-state backup must have completed replay");
    let sources: Vec<Arc<dyn UsageSource>> = vec![Arc::new(source)];
    let mut workers = Workers::new(Watchdog::start());
    workers.update(&state, &sources, None);
    let start = Instant::now();
    let before = sample();
    let mut changes = UsageChanges::default();
    workers.request(app.handle(), None, None, true);
    while workers.syncing() {
        let request = receivers
            .sync
            .recv_timeout(Duration::from_secs(60))
            .expect("startup usage pass");
        if let Request::Finished(harness, result) = request {
            workers.finished(app.handle(), harness, *result, &mut changes);
        }
    }
    report("First full Claude sync", start, before);
    let end = state
        .writer
        .lock()
        .expect("writer lock")
        .last_event_ms()
        .ok()
        .flatten()
        .expect("snapshot event time")
        + 1;
    let date = chrono::DateTime::from_timestamp_millis(end - 1)
        .expect("snapshot date")
        .with_timezone(&Local);
    let range = TimeRange {
        from_ms: date
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .expect("midnight")
            .and_local_timezone(Local)
            .earliest()
            .expect("local midnight")
            .timestamp_millis(),
        to_ms: end,
    };
    let ticks = std::env::var("TOKENCUP_B65_SECONDS")
        .ok()
        .and_then(|seconds| seconds.parse::<u64>().ok())
        .unwrap_or(60);
    let range = if sweeps {
        TimeRange {
            from_ms: range.from_ms,
            to_ms: crate::state::now_ms()
                .saturating_add((ticks as i64).saturating_add(60).saturating_mul(1000)),
        }
    } else {
        range
    };
    let appends: Vec<_> = if phase == "s1b" {
        Vec::new()
    } else {
        std::fs::read_to_string(root.join("active.txt"))
            .expect("benchmark inputs")
            .lines()
            .map(|relative| Append::open(&root, relative))
            .collect()
    };
    if !appends.is_empty() {
        let start = Instant::now();
        let before = sample();
        let paths = appends
            .iter()
            .map(|append| {
                append.write(0);
                append
                    .path
                    .strip_prefix(root.join("projects"))
                    .expect("copied transcript root")
                    .to_path_buf()
            })
            .collect();
        workers.request(
            app.handle(),
            Some(&[Harness::Claude].into()),
            Some(&paths),
            false,
        );
        while workers.syncing() {
            let request = receivers
                .sync
                .recv_timeout(Duration::from_secs(60))
                .expect("initial watched pass");
            if let Request::Finished(harness, result) = request {
                workers.finished(app.handle(), harness, *result, &mut changes);
            }
        }
        changes = UsageChanges::default();
        report("First watched append and cursor conversion", start, before);
    }
    let watcher = Watcher::start(&state).expect("usage watcher");
    watcher.update_and_wait(&sources);

    let tray_updates = Arc::new(AtomicUsize::new(0));
    let metrics_app = app.handle().clone();
    let tray_count = tray_updates.clone();
    let (tray_ready, first_tray) = mpsc::sync_channel(1);
    let metrics_thread = thread::Builder::new()
        .name("b67-metrics".into())
        .spawn(move || {
            let cpu = thread_cpu();
            metrics::run_loop(
                &metrics_app.state::<AppState>(),
                receivers.metrics,
                |_| {
                    tray_count.fetch_add(1, Ordering::Relaxed);
                    let _ = tray_ready.try_send(());
                },
                |_| {},
                || {},
            );
            thread_cpu() - cpu
        })
        .expect("metrics thread");
    first_tray
        .recv_timeout(HANDSHAKE_TIMEOUT)
        .expect("initial hidden metrics");
    let visible = phase == "s3" || widget;
    let mut reads = ReadLatency::default();
    if visible {
        state.set_usage_visible(true);
        dashboard(app.handle(), range, !widget, &mut reads);
        reads.print("First visible");
        println!(
            "Warm get_live p50 {:.4} ms",
            warm_live_p50(app.handle()).as_secs_f64() * 1000.0
        );
        reads = ReadLatency::default();
    }
    let start = Instant::now();
    let before = sample();
    let io_start = io_counts();
    let producer = (!appends.is_empty()).then(|| {
        assert_eq!(appends.len(), 2);
        thread::Builder::new()
            .name("b67-fixture-writer".into())
            .spawn(move || {
                let cpu = thread_cpu();
                for tick in 0..ticks {
                    for append in &appends {
                        append.write(tick as usize + usize::from(sweeps));
                    }
                    thread::sleep(
                        (start + Duration::from_secs(tick + 1))
                            .saturating_duration_since(Instant::now()),
                    );
                }
                thread_cpu() - cpu
            })
            .expect("fixture writer")
    });
    let mut changed = 0;
    let mut passes = 0;
    let mut batch_arrived = None;
    let mut max_batch_lag = Duration::ZERO;
    let mut analytics_due = None;
    let mut watch_signals = 0;
    let mut usage_emits = 0;
    let mut collection_cpu = Duration::ZERO;
    let mut next_full = sweeps.then_some(start + super::FULL_INTERVAL);
    let mut safety_passes = 0;
    let end = start + Duration::from_secs(ticks);
    loop {
        let now = Instant::now();
        workers.advance(app.handle(), now);
        if now < end && next_full.is_some_and(|at| now >= at) {
            // Keep discovery isolated to this generated directory. Exercise the
            // watcher and real incremental source workers on the same schedule.
            watcher.update(&sources, false);
            workers.update(&state, &sources, None);
            workers.request(app.handle(), None, None, false);
            safety_passes += 1;
            next_full = Some(now + super::FULL_INTERVAL);
        }
        if let Some(batch) = watcher.take_due(visible, now) {
            assert!(!batch.full, "unexpected benchmark watcher rescan");
            if batch_arrived.is_none() {
                batch_arrived = batch.opened_at();
            }
            workers.request(
                app.handle(),
                Some(&batch.affected),
                batch.claude.as_ref(),
                false,
            );
        }
        if visible && changes.take_due(now, crate::state::now_ms()).is_some() {
            usage_emits += 1;
            dashboard(app.handle(), range, false, &mut reads);
            if !widget {
                analytics_due.get_or_insert(now + Duration::from_millis(2500));
            }
        }
        if analytics_due.is_some_and(|due| now >= due) {
            dashboard(app.handle(), range, true, &mut reads);
            analytics_due = None;
        }
        if now >= end && !workers.syncing() && watcher.deadline(visible).is_none() {
            break;
        }
        let wake = [
            (now < end).then_some(end),
            next_full.filter(|_| now < end),
            watcher.deadline(visible),
            workers.deadline(),
            visible.then(|| changes.due_at(now)).flatten(),
            analytics_due,
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(end);
        match receivers
            .sync
            .recv_timeout(wake.saturating_duration_since(Instant::now()))
        {
            Ok(Request::Finished(harness, result)) => {
                passes += 1;
                collection_cpu += result.cpu;
                let arrived = batch_arrived.take();
                if result.usage_changed() {
                    changed += 1;
                    if let Some(arrived) = arrived {
                        max_batch_lag = max_batch_lag.max(Instant::now() - arrived);
                    }
                }
                workers.finished(app.handle(), harness, *result, &mut changes);
            }
            Ok(Request::WatchPending) => {
                watch_signals += 1;
            }
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("benchmark coordinator disconnected")
            }
        }
    }
    report(&phase, start, before);
    let io = io_counts();
    println!(
        "Scheduled passes {safety_passes}, process I/O read {} bytes ({} calls), written {} bytes ({} calls)",
        io.ReadTransferCount.saturating_sub(io_start.ReadTransferCount),
        io.ReadOperationCount.saturating_sub(io_start.ReadOperationCount),
        io.WriteTransferCount.saturating_sub(io_start.WriteTransferCount),
        io.WriteOperationCount.saturating_sub(io_start.WriteOperationCount),
    );
    println!("Usage passes {passes}, changed {changed}, watch wakes {watch_signals}, usage emits {usage_emits}, tray updates {}", tray_updates.load(Ordering::Relaxed));
    println!(
        "Longest watch signal to committed pass {:.2} ms",
        max_batch_lag.as_secs_f64() * 1000.0
    );
    reads.print("Steady");
    if let Some(bytes) = Store::sqlite_heap_bytes() {
        println!("SQLite heap {:.2} MiB", bytes as f64 / 1_048_576.0);
    }
    let fixture_cpu = producer.map_or(Duration::ZERO, |producer| {
        producer.join().expect("fixture writer completed")
    });
    state.metrics_stopped.store(true, Ordering::Release);
    state.invalidate_live();
    let metrics_cpu = metrics_thread.join().expect("metrics worker completed");
    println!(
        "CPU seconds for collection {:.3}, metrics {:.3}, fixture {:.3}",
        collection_cpu.as_secs_f64(),
        metrics_cpu.as_secs_f64(),
        fixture_cpu.as_secs_f64()
    );

    let before = sample();
    checked(
        state
            .writer
            .lock()
            .expect("writer lock")
            .release_cached_pages(),
        "release writer pages",
    );
    let after_release = sample();
    // SAFETY: The default process heap is valid for this process. HeapCompact
    // is a measurement only. It does not resize any live allocation.
    unsafe {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetProcessHeap() -> *mut std::ffi::c_void;
            fn HeapCompact(heap: *mut std::ffi::c_void, flags: u32) -> usize;
        }
        HeapCompact(GetProcessHeap(), 0);
    }
    println!("Private WS after stopping metrics, SQLite release, heap compact: {:.2} -> {:.2} -> {:.2} MiB",
        before.1 as f64 / 1_048_576.0, after_release.1 as f64 / 1_048_576.0, sample().1 as f64 / 1_048_576.0);
}
