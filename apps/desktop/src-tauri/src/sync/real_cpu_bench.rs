use std::hint::black_box;
use std::io::{Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicU64, AtomicUsize};

use serde::Deserialize;
use tauri::{
    test::{mock_builder, mock_context, noop_assets, MockRuntime},
    Listener,
};
use tokencup_collector::{claude::ClaudeSource, codex::CodexSource, common::cursor_key};
use tokencup_model::{
    BreakdownBy, FileCursor, QuotaShareGroup, TimeRange, TokenCounts, UsageEvent, UsageSink,
};

use super::steady_bench::{
    busy::{self, Transcript},
    sample, thread_cpu,
};
use super::*;
use crate::state::QUOTA_SHARES_UPDATED;
use crate::{commands, metrics};

const DAY: i64 = 86_400_000;

pub(super) enum CollectionStage {
    Reader,
    Parser,
    Projects,
    Ingest,
    Finish,
    Write,
}

const STAGES: [&str; 6] = ["reader", "parser", "projects", "ingest", "finish", "write"];
static PROFILE: AtomicBool = AtomicBool::new(false);
static STAGE_TICKS: [AtomicU64; STAGES.len()] = [const { AtomicU64::new(0) }; STAGES.len()];
static STAGE_CALLS: [AtomicU64; STAGES.len()] = [const { AtomicU64::new(0) }; STAGES.len()];

pub(super) struct StageSample(usize, u64);

impl Drop for StageSample {
    fn drop(&mut self) {
        if let Some(end) = crate::cpu::thread_ticks() {
            STAGE_TICKS[self.0].fetch_add(end.saturating_sub(self.1), Ordering::Relaxed);
            STAGE_CALLS[self.0].fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(super) fn collection_stage(stage: CollectionStage) -> Option<StageSample> {
    if !PROFILE.load(Ordering::Relaxed) {
        return None;
    }
    crate::cpu::thread_ticks().map(|start| StageSample(stage as usize, start))
}

#[test]
#[ignore = "creates a synthetic database for real_cpu_bench.py"]
fn seed_cpu_fixture() {
    let db =
        PathBuf::from(std::env::var_os("TOKENCUP_B86_SEED").expect("new fixture path required"));
    assert!(!db.exists());
    let mut store = checked(Store::open(&db));
    let now = now_ms() - 3_600_000;
    let mut events = Vec::new();
    for (harness, model, recent_counts) in [
        (Harness::Claude, "claude-sonnet-4-6", &[61, 59, 54, 50][..]),
        (Harness::Codex, "gpt-5.4", &[47, 44, 41, 38, 36, 32, 28]),
    ] {
        // The seeded events represent an already collected installation.
        let replay = checked(tokencup_store::prepare_replays(
            &mut store,
            harness,
            tokencup_collector::replay_versions(harness),
        ));
        assert!(replay.is_empty());
        for (index, &recent) in recent_counts.iter().enumerate() {
            let session = format!("{}-fixture-{index}", harness.as_str());
            for row in 0..(6_200 + recent) {
                let at = if row < 6_200 {
                    now - 4 * DAY + row * 55_000
                } else {
                    now - (6_200 + recent - row) * (3_600_000 / recent)
                };
                events.push(UsageEvent {
                    id: format!("{session}-{row}"),
                    harness,
                    session_id: session.clone(),
                    cwd: None,
                    project_id: None,
                    git_branch: None,
                    model: model.into(),
                    ts_ms: at,
                    tokens: TokenCounts {
                        input: 360,
                        output: 220,
                        ..Default::default()
                    },
                    cost_usd: Some(0.02),
                    latency_ms: Some(1_000),
                    ttft_ms: Some(100),
                    timing_estimated: false,
                    tool_calls: 0,
                    tool_names: Vec::new(),
                    is_error: false,
                    capture: Default::default(),
                    is_subagent: false,
                });
            }
            checked(store.insert_events(std::mem::take(&mut events)));
        }
    }
    for (folder, count) in [("sessions", 351), ("archived_sessions", 4)] {
        for index in 0..count {
            checked(store.set_cursor(FileCursor {
                key: format!("codex:fixture/{folder}/rollout-{index}.jsonl"),
                byte_offset: 4_096,
                ..FileCursor::default()
            }));
        }
    }
    busy::setup_quota(&mut store, now, true);
    let prefs = checked(tokencup_insights::settings::load(&store));
    let ctx = tokencup_insights::Ctx {
        store: &store,
        now_ms: now,
        settings: &prefs,
    };
    while checked(tokencup_insights::quota_share::advance(&ctx, 128)).remaining {}
}

#[derive(Deserialize)]
struct Workload {
    claude: Vec<Vec<u64>>,
    codex: Vec<Vec<u64>>,
    rollouts: Vec<u64>,
    archived: Vec<u64>,
}

#[track_caller]
fn checked<T, E>(value: Result<T, E>) -> T {
    match value {
        Ok(value) => value,
        Err(_) => panic!("Headless benchmark operation failed"),
    }
}

fn record_logins(
    app: &AppHandle<MockRuntime>,
    state: &AppState,
    logins: &mut LoginDiscovery,
    usage: &mut UsageChanges,
    check_configs: bool,
    refresh_plans: bool,
) {
    usage.harnesses.extend(publish_account_changes(
        app,
        state,
        logins.refresh_current(state, check_configs, refresh_plans),
    ));
}

fn seed_tree(store: &mut Store, root: &Path, folder: &str, sizes: &[u64]) {
    for (index, size) in sizes.iter().copied().enumerate() {
        let directory = if folder == "sessions" {
            root.join(folder).join(format!(
                "2026/{:02}/{:02}",
                index / 280 + 1,
                index / 10 % 28 + 1
            ))
        } else {
            root.join(folder)
        };
        checked(std::fs::create_dir_all(&directory));
        let path = directory.join(format!("rollout-fixture-{index}.jsonl"));
        let mut file = checked(std::fs::File::create(&path));
        checked(file.seek(SeekFrom::Start(size.saturating_sub(1))));
        checked(file.write_all(b"\n"));
        let meta = checked(file.metadata());
        checked(store.set_cursor(FileCursor {
            key: cursor_key(Harness::Codex, &path),
            byte_offset: meta.len(),
            mtime_ms:
                checked(checked(meta.modified()).duration_since(SystemTime::UNIX_EPOCH)).as_millis()
                    as i64,
            ..FileCursor::default()
        }));
    }
}

#[derive(Default)]
struct Reads {
    counts: BTreeMap<&'static str, (usize, Duration, Duration)>,
}

impl Reads {
    async fn run<T, E>(
        &mut self,
        name: &'static str,
        read: impl std::future::Future<Output = Result<T, E>>,
    ) {
        let before = Instant::now();
        black_box(checked(read.await));
        let row = self.counts.entry(name).or_default();
        let elapsed = before.elapsed();
        row.0 += 1;
        row.1 += elapsed;
        row.2 = row.2.max(elapsed);
    }

    fn print(&self, phase: &str) {
        for (name, (count, total, max)) in &self.counts {
            println!(
                "{phase} {name} {count} calls, mean {:.3} ms, max {:.3} ms",
                total.as_secs_f64() * 1000.0 / *count as f64,
                max.as_secs_f64() * 1000.0
            );
        }
    }
}

fn measure_groups(app: &AppHandle<MockRuntime>, state: &AppState, range: TimeRange, prefix: &str) {
    let mut cold = Reads::default();
    let mut warm = Reads::default();
    for _ in 0..8 {
        state.quota_shares.invalidate();
        tauri::async_runtime::block_on(async {
            for (page, group) in [
                ("Overview", QuotaShareGroup::Total),
                ("Projects", QuotaShareGroup::Project),
                ("Sessions", QuotaShareGroup::Session),
            ] {
                cold.run(
                    page,
                    commands::get_quota_shares(app.clone(), range, group, None, None),
                )
                .await;
                warm.run(
                    page,
                    commands::get_quota_shares(app.clone(), range, group, None, None),
                )
                .await;
            }
        });
    }
    cold.print(&format!("{prefix} cold"));
    warm.print(&format!("{prefix} warm"));
}

#[test]
#[ignore = "requires a disposable backup and anonymous workload; run alone in release"]
fn real_cpu() {
    let db =
        PathBuf::from(std::env::var_os("TOKENCUP_B85_COPY").expect("disposable database required"));
    let workload: Workload = checked(serde_json::from_str(&checked(std::fs::read_to_string(
        std::env::var_os("TOKENCUP_B85_WORKLOAD").expect("anonymous workload required"),
    ))));
    let duration = checked(
        std::env::var("TOKENCUP_B85_SECONDS")
            .unwrap_or_else(|_| "120".into())
            .parse::<u64>(),
    );
    let no_appends = std::env::var_os("TOKENCUP_B85_NO_APPENDS").is_some();
    let startup = std::env::var_os("TOKENCUP_B92_STARTUP").is_some();
    let runtime = checked(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build(),
    );
    tauri::async_runtime::set(runtime.handle().clone());
    let input = checked(tempfile::tempdir_in(
        db.parent().expect("benchmark directory"),
    ));
    let root = checked(input.path().canonicalize());
    // Codex project discovery must only look in the synthetic fixture.
    std::env::set_var("CODEX_HOME", &root);
    let project = root.join("fixture");
    checked(std::fs::create_dir_all(&project));
    let mut cursors = checked(Store::open(&db));
    let latest = checked(cursors.last_event_ms()).expect("event data");
    let analytics_range = TimeRange {
        from_ms: latest - 6 * DAY,
        to_ms: latest + DAY,
    };
    let widget_range = TimeRange {
        from_ms: latest - DAY,
        to_ms: latest + DAY,
    };
    let clock = now_ms();
    checked(std::fs::create_dir_all(root.join("archived_sessions")));
    seed_tree(&mut cursors, &root, "sessions", &workload.rollouts);
    seed_tree(&mut cursors, &root, "archived_sessions", &workload.archived);
    let mut sessions = Vec::new();
    for (harness, times) in [
        (Harness::Claude, workload.claude),
        (Harness::Codex, workload.codex),
    ] {
        for timestamps in times {
            let mut transcript = Transcript::new(&root, &project, harness, sessions.len(), clock);
            if harness == Harness::Codex {
                transcript.with_weekly_quota(clock + DAY);
            }
            sessions.push((transcript, timestamps, 0));
        }
    }
    if startup {
        let projects = root.join("projects").join("old");
        checked(std::fs::create_dir_all(&projects));
        for i in 0..400 {
            let path = projects.join(format!("fixture-{i}.jsonl"));
            let mut file = checked(std::fs::File::create(path));
            checked(file.write_all(b"{}\n"));
            checked(file.set_modified(SystemTime::now() - Duration::from_secs(7200)));
        }
        checked(cursors.sync_usage_source(&ClaudeSource::new(&root), 0));
    }
    drop(cursors);
    let mut reporter = crate::cpu::Reporter::new();
    let _ = reporter.bench_report(Duration::from_secs(1));
    let started = Instant::now();
    let initial_cpu = sample().0;
    let (state, receivers, _) = checked(AppState::open(db.clone()));
    let reader = checked(Store::open_read_only(&db));
    let app = checked(
        mock_builder()
            .manage(state)
            .build(mock_context(noop_assets())),
    );
    let app = app.handle();
    let state = app.state::<AppState>();
    let usage = Arc::new(AtomicUsize::new(0));
    let quotas = Arc::new(AtomicUsize::new(0));
    let shares = Arc::new(AtomicUsize::new(0));
    for (event, counter) in [
        (USAGE_UPDATED, &usage),
        (QUOTA_UPDATED, &quotas),
        (QUOTA_SHARES_UPDATED, &shares),
    ] {
        let counter = Arc::clone(counter);
        app.listen(event, move |_| {
            counter.fetch_add(1, Ordering::Relaxed);
        });
    }
    let claude = Arc::new(ClaudeSource::new(&root));
    let sources: Vec<Arc<dyn UsageSource>> =
        vec![claude.clone(), Arc::new(CodexSource::new(&root))];
    let mut workers = Workers::new(Watchdog::start());
    workers.update(&state, &sources, Some(&claude));
    let mut changes = UsageChanges::default();
    let fixture_directory = root.clone();
    let quitting = Arc::new(AtomicBool::new(false));
    let history = history::start_with(app.clone(), quitting.clone(), None, move || {
        tokencup_collector::history::SOURCES
            .iter()
            .map(|source| source.adapter_at(&fixture_directory.join(source.id)))
            .collect()
    })
    .expect("fixture history worker");
    let mut logins = LoginDiscovery {
        sources: ProviderSources::default(),
        codex: Some(root.clone()),
        antigravity: None,
        antigravity_quota_rekeyed: false,
        claude_identity_revision: 0,
        official: BTreeMap::new(),
        plans: KeyPlans::default(),
        applied: None,
        plan_dates_dirty: true,
    };
    let login_file = root.join("auth.json");
    checked(std::fs::write(
        &login_file,
        include_bytes!("../../../../../fixtures/quota/codex-api-expired-auth.json"),
    ));
    state.set_usage_visible(true);
    record_logins(app, &state, &mut logins, &mut changes, true, true);
    workers.request(app, None, None, true);
    checked(history.send(history::RequestKind::Scan));
    while workers.syncing() {
        if let Request::Finished(harness, result) =
            checked(receivers.sync.recv_timeout(HANDSHAKE_TIMEOUT))
        {
            if startup {
                if let Some(stats) = result.stats() {
                    println!(
                        "startup {} {:.3} ms, {} files, {} changed, {} line opens",
                        harness.as_str(),
                        result.started.elapsed().as_secs_f64() * 1000.0,
                        stats.files_scanned,
                        stats.files_changed,
                        result.reads.transcript_opens
                    );
                }
            }
            workers.finished(app, harness, *result, &mut changes);
        }
    }
    let watcher = Watcher::start(&state).expect("fixture watcher");
    watcher.update_and_wait(&sources);
    state.set_usage_visible(true);
    let metrics_app = app.clone();
    let metrics_thread = checked(thread::Builder::new().name("bench-metrics".into()).spawn(
        move || {
            let _state = metrics_app.state::<AppState>();
            metrics::run_loop(&_state, receivers.metrics, |_| {}, |_| {}, || {});
        },
    ));
    let mut offline = quota::Scheduler::offline_fixture(&root);
    let mut tracker = busy::BenchTracker::default();
    let mut reads = Reads::default();
    let mut previous_usage = 0;
    let mut previous_quotas = 0;
    let mut previous_shares = 0;
    let mut usage_pending = true;
    let mut next_analytics = Instant::now();
    let mut next_live = next_analytics;
    let mut next_week = next_analytics;
    let mut live_pending = true;
    let mut week_pending = true;
    let mut offline_cpu = Duration::ZERO;
    // Drop attributed scopes from startup before timing the steady workload.
    let (started, initial_cpu) = if startup {
        (started, initial_cpu)
    } else {
        let _ = reporter.bench_report(Duration::from_secs(1));
        (Instant::now(), sample().0)
    };
    PROFILE.store(true, Ordering::Relaxed);
    let mut fixture_cpu = Duration::ZERO;
    let mut next_append = started;
    let mut append_count = 0;
    let mut event_reads = 0;
    let mut quota_reads = 0;
    let mut share_reads = 0;
    let mut evidence_ready = None;
    let mut collection = BTreeMap::<Harness, (usize, usize, Duration)>::new();
    let mut opened = BTreeMap::new();
    while started.elapsed() < Duration::from_secs(duration) {
        let now = Instant::now();
        if !no_appends && now >= next_append {
            let before = thread_cpu();
            let elapsed = started.elapsed().as_millis() as u64;
            for (transcript, times, index) in &mut sessions {
                while times.get(*index).is_some_and(|at| *at <= elapsed) {
                    *index += 1;
                    transcript.append(*index, now_ms() - 5);
                    append_count += 1;
                }
            }
            fixture_cpu += thread_cpu() - before;
            next_append += Duration::from_millis(250);
        }
        if let Some(batch) = watcher.take_due(true, now) {
            batch.publish_live(&state);
            for harness in &batch.affected {
                opened
                    .entry(*harness)
                    .or_insert(batch.opened_at().unwrap_or(now));
            }
            workers.request_with_paths(
                app,
                Some(&batch.affected),
                batch.claude.as_ref(),
                batch.codex.as_ref(),
                None,
                false,
            );
            record_logins(app, &state, &mut logins, &mut changes, false, false);
        }
        workers.advance(app, now);
        let mut offline_due = false;
        for request in receivers.quota.try_iter() {
            offline_due |= matches!(request, quota::Request::Offline);
        }
        if offline_due {
            let before = thread_cpu();
            offline.poll_offline_fixture(app, &state);
            offline_cpu += thread_cpu() - before;
        }
        tracker.update(&state, app, &reader, &receivers.live_sessions);
        if let Some(event) = changes.take_due(now, now_ms()) {
            let _cpu = crate::cpu::measure("event_emit");
            checked(app.emit(USAGE_UPDATED, event));
        }
        let n = usage.load(Ordering::Relaxed);
        if n != previous_usage {
            previous_usage = n;
            usage_pending = true;
            live_pending = true;
            week_pending = true;
        }
        let n = quotas.load(Ordering::Relaxed);
        let quota_call = previous_quotas != n || quota_reads == 0;
        previous_quotas = n;
        let n = shares.load(Ordering::Relaxed);
        let share_call = previous_shares != n || share_reads == 0;
        previous_shares = n;
        if share_call
            && evidence_ready.is_none()
            && !checked(tokencup_insights::quota_share::has_history(&reader))
        {
            evidence_ready = Some(started.elapsed());
        }
        let analytics = usage_pending && now >= next_analytics;
        let live = live_pending && now >= next_live;
        let week = week_pending && now >= next_week;
        if analytics || live || week || quota_call || share_call {
            tauri::async_runtime::block_on(async {
                if live || quota_call {
                    for _ in 0..2 {
                        reads.run("get_live", commands::get_live(app.clone())).await;
                    }
                    live_pending = false;
                    next_live = now + Duration::from_secs(1);
                }
                if analytics {
                    reads
                        .run(
                            "get_overview",
                            commands::get_overview(app.clone(), analytics_range, None),
                        )
                        .await;
                    reads
                        .run(
                            "get_series",
                            commands::get_series(app.clone(), analytics_range, None, None, None),
                        )
                        .await;
                    for group in [BreakdownBy::Harness, BreakdownBy::Model] {
                        reads
                            .run(
                                "get_breakdown",
                                commands::get_breakdown(
                                    app.clone(),
                                    analytics_range,
                                    group,
                                    None,
                                    None,
                                ),
                            )
                            .await;
                    }
                    reads
                        .run("get_sync_status", commands::get_sync_status(app.clone()))
                        .await;
                    usage_pending = false;
                    event_reads += 1;
                    next_analytics = now + Duration::from_millis(2500);
                }
                if share_call {
                    for group in [
                        QuotaShareGroup::Total,
                        QuotaShareGroup::Day,
                        QuotaShareGroup::Model,
                    ] {
                        reads
                            .run(
                                "get_quota_shares",
                                commands::get_quota_shares(
                                    app.clone(),
                                    analytics_range,
                                    group,
                                    None,
                                    None,
                                ),
                            )
                            .await;
                    }
                    reads
                        .run(
                            "get_quota_shares",
                            commands::get_quota_shares(
                                app.clone(),
                                widget_range,
                                QuotaShareGroup::Total,
                                None,
                                None,
                            ),
                        )
                        .await;
                    share_reads += 1;
                }
                if quota_call {
                    for _ in 0..2 {
                        reads
                            .run("get_quotas", commands::get_quotas(app.clone()))
                            .await;
                    }
                    quota_reads += 1;
                }
                if week {
                    reads
                        .run(
                            "get_overview widget",
                            commands::get_overview(app.clone(), analytics_range, None),
                        )
                        .await;
                    week_pending = false;
                    next_week = now + Duration::from_secs(10);
                }
            });
        }
        let deadline = [
            (!no_appends).then_some(next_append),
            watcher.deadline(true),
            workers.deadline(),
            changes.due_at(now),
            tracker.emit_at(now),
            usage_pending.then_some(next_analytics),
            live_pending.then_some(next_live),
            week_pending.then_some(next_week),
            Some(started + Duration::from_secs(duration)),
        ]
        .into_iter()
        .flatten()
        .min()
        .expect("benchmark deadline");
        match receivers
            .sync
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(Request::Finished(harness, finished)) => {
                if finished.history_changed {
                    checked(history.send(history::RequestKind::Refresh));
                }
                if let Some(stats) = finished.stats() {
                    let result = collection.entry(harness).or_default();
                    result.0 += 1;
                    result.1 += stats.files_scanned;
                    if stats.events_inserted > 0 {
                        if let Some(at) = opened.remove(&harness) {
                            result.2 = result.2.max(at.elapsed());
                        }
                    }
                }
                workers.finished(app, harness, *finished, &mut changes)
            }
            Ok(Request::QuotaSharesPending) => workers.quota_shares_pending(),
            Ok(Request::QuotaPlansChanged) => {
                record_logins(app, &state, &mut logins, &mut changes, false, true);
            }
            _ => {}
        }
    }
    let wall = started.elapsed();
    let cpu = (sample().0 - initial_cpu).saturating_sub(fixture_cpu);
    PROFILE.store(false, Ordering::Relaxed);
    let stages: Vec<_> = STAGES
        .iter()
        .enumerate()
        .map(|(index, name)| {
            (
                *name,
                STAGE_TICKS[index].swap(0, Ordering::Relaxed),
                STAGE_CALLS[index].swap(0, Ordering::Relaxed),
            )
        })
        .collect();
    if let Some(line) = reporter.bench_report_with_costs(
        wall,
        &[
            "subscription_usage",
            "collection",
            "live_tracker",
            "quota_rate_evidence",
            "quota_rate_fit",
            "quota_rate_cleanup",
            "get_quota_shares",
        ],
        &stages,
    ) {
        println!("\n{line}");
    }
    println!(
        "wall {:.2} s, CPU {:.3} s ({:.2}% of one core), offline {:.3} CPU s",
        wall.as_secs_f64(),
        cpu.as_secs_f64(),
        100.0 * cpu.as_secs_f64() / wall.as_secs_f64(),
        offline_cpu.as_secs_f64()
    );
    println!("appends {append_count}, usage events {previous_usage}, quota events {previous_quotas}, share events {previous_shares}, usage read batches {event_reads}, quota read batches {quota_reads}, share read batches {share_reads}");
    for (harness, (passes, files, max)) in collection {
        println!(
            "{}: {passes} passes, {files} files, max watcher-to-ingest {:.3} s",
            harness.as_str(),
            max.as_secs_f64()
        );
    }
    if let Some(ready) = evidence_ready {
        println!(
            "Stored quota evidence processed at {:.3} s",
            ready.as_secs_f64()
        );
    }
    reads.print("event");
    if startup {
        let mut cold = Reads::default();
        let mut concurrent = Reads::default();
        for (reading, writing) in [(&mut cold, false), (&mut concurrent, true)] {
            for i in 0..12 {
                let range = TimeRange {
                    from_ms: analytics_range.from_ms + i,
                    ..analytics_range
                };
                let writer = writing.then(|| {
                    let app = app.clone();
                    thread::spawn(move || {
                        let state = app.state::<AppState>();
                        for j in 0..20 {
                            checked(checked(state.lock_writer()).insert_events(vec![UsageEvent {
                                id: format!("b92-fixture-{i}-{j}"),
                                harness: Harness::Claude,
                                session_id: "b92-fixture".into(),
                                model: "claude-sonnet-4-6".into(),
                                ts_ms: range.to_ms - 10 - j,
                                tokens: TokenCounts {
                                    input: 10,
                                    ..Default::default()
                                },
                                cwd: None,
                                project_id: None,
                                git_branch: None,
                                cost_usd: None,
                                latency_ms: None,
                                ttft_ms: None,
                                timing_estimated: false,
                                tool_calls: 0,
                                tool_names: Vec::new(),
                                is_error: false,
                                capture: Default::default(),
                                is_subagent: false,
                            }]));
                            thread::sleep(Duration::from_millis(2));
                        }
                    })
                });
                state.quota_shares.invalidate();
                tauri::async_runtime::block_on(async {
                    reading
                        .run("overview", commands::get_overview(app.clone(), range, None))
                        .await;
                    reading
                        .run(
                            "quota shares",
                            commands::get_quota_shares(
                                app.clone(),
                                range,
                                QuotaShareGroup::Total,
                                None,
                                None,
                            ),
                        )
                        .await;
                    reading
                        .run("sync status", commands::get_sync_status(app.clone()))
                        .await;
                });
                if let Some(writer) = writer {
                    checked(writer.join());
                }
            }
        }
        cold.print("idle cold");
        concurrent.print("concurrent cold");
    }
    measure_groups(app, &state, analytics_range, "weekly");
    measure_groups(
        app,
        &state,
        TimeRange {
            from_ms: latest - 29 * DAY,
            to_ms: latest + DAY,
        },
        "30-day weekly",
    );
    state.metrics_stopped.store(true, Ordering::Release);
    state.invalidate_live();
    checked(metrics_thread.join());
    quitting.store(true, Ordering::Relaxed);
    drop(history);
    drop(runtime);
}
