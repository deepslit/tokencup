#![allow(
    clippy::collapsible_if,
    clippy::too_many_arguments,
    clippy::type_complexity
)]
//! Reproducible `--release` benchmark & R01/R02 comparison harness for TokenCup
//! on >= 10,000 sessions and >= 100,000 events (`seed = 20261219`).
//!
//! Phases (run in separate OS processes to isolate VmRSS / VmHWM / page caches):
//!   1. `--phase ingest --codex-home <DIR> --db <FILE>`
//!   2. `--phase query  --db <FILE> [--iters 50]`
//!   3. `--phase cold   --db <FILE>`
//!   4. `--phase mutation --db <FILE>`
//!   5. `--phase reconcile --db <FILE>`
//!   6. `--phase upgrade_v26 --db <FILE> --codex-home <DIR>`

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use rusqlite::ffi::{sqlite3_memory_highwater, sqlite3_memory_used};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::json;
use tokencup_collector::codex::CodexSource;
use tokencup_collector::common::ReadControl;
use tokencup_insights::{project, projects, sessions, settings, Ctx};
use tokencup_model::{
    Harness, RequestCapture, SessionKind, SessionLineage, SessionMeta, SessionQuery, TimeRange,
    TokenCounts, UsageEvent, UsageSink,
};
use tokencup_pricing::PriceTable;
use tokencup_store::{
    run_codex_lineage_backfill_pass, sync_live_source, LineageBackfillOptions, Store,
};

fn read_proc_kb(file: &str, key: &str) -> u64 {
    let Ok(text) = fs::read_to_string(file) else {
        return 0;
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            if let Some(num) = rest.split_whitespace().next() {
                if let Ok(val) = num.parse::<u64>() {
                    return val;
                }
            }
        }
    }
    0
}

fn memory_snapshot() -> serde_json::Value {
    let sqlite_used = unsafe { sqlite3_memory_used() };
    let sqlite_highwater = unsafe { sqlite3_memory_highwater(0) };
    json!({
        "vm_rss_kib": read_proc_kb("/proc/self/status", "VmRSS:"),
        "vm_hwm_kib": read_proc_kb("/proc/self/status", "VmHWM:"),
        "pss_kib": read_proc_kb("/proc/self/smaps_rollup", "Pss:"),
        "private_dirty_kib": read_proc_kb("/proc/self/smaps_rollup", "Private_Dirty:"),
        "sqlite_used_bytes": sqlite_used,
        "sqlite_highwater_bytes": sqlite_highwater,
    })
}

fn stats_ms_with_raw(raw: Vec<f64>) -> serde_json::Value {
    let rounded_raw: Vec<f64> = raw.iter().map(|v| (v * 1000.0).round() / 1000.0).collect();
    let mut samples = raw;
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = samples.len();
    let mean = samples.iter().sum::<f64>() / (n as f64);
    let p50 = samples[n / 2];
    let p95_idx = ((n as f64) * 0.95).ceil() as usize;
    let p95 = samples[p95_idx.saturating_sub(1).min(n - 1)];
    let min = samples[0];
    let max = samples[n - 1];
    json!({
        "iters": n,
        "min_ms": (min * 1000.0).round() / 1000.0,
        "p50_ms": (p50 * 1000.0).round() / 1000.0,
        "p95_ms": (p95 * 1000.0).round() / 1000.0,
        "mean_ms": (mean * 1000.0).round() / 1000.0,
        "max_ms": (max * 1000.0).round() / 1000.0,
        "raw_ms": rounded_raw,
    })
}

fn db_total_bytes(db_path: &Path) -> u64 {
    let mut total = fs::metadata(db_path).map_or(0, |m| m.len());
    for ext in ["-wal", "-shm"] {
        let mut s = db_path.as_os_str().to_owned();
        s.push(ext);
        total += fs::metadata(PathBuf::from(s)).map_or(0, |m| m.len());
    }
    total
}

fn bench_range() -> TimeRange {
    let from_ms = Utc
        .with_ymd_and_hms(2026, 12, 1, 0, 0, 0)
        .unwrap()
        .timestamp_millis();
    let to_ms = Utc
        .with_ymd_and_hms(2026, 12, 20, 0, 0, 0)
        .unwrap()
        .timestamp_millis();
    TimeRange { from_ms, to_ms }
}

fn run_ingest(codex_home: &Path, db_path: &Path) {
    let _ = fs::remove_file(db_path);
    for ext in ["-wal", "-shm"] {
        let mut s = db_path.as_os_str().to_owned();
        s.push(ext);
        let _ = fs::remove_file(PathBuf::from(s));
    }

    let t0 = Instant::now();
    let mut store = Store::open(db_path).expect("open store");
    store.set_pricer(Arc::new(PriceTable::bundled()));
    let stats = sync_live_source(&mut store, &CodexSource::new(codex_home)).expect("initial sync");
    let ingest_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let noop = sync_live_source(&mut store, &CodexSource::new(codex_home)).expect("noop resync");
    let noop_resync_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let mem = memory_snapshot();
    drop(store);

    let out = json!({
        "variant": "r02",
        "phase": "ingest",
        "files_scanned": stats.files_scanned,
        "sessions_upserted": stats.sessions_upserted,
        "events_inserted": stats.events_inserted,
        "ingest_ms": (ingest_ms * 100.0).round() / 100.0,
        "noop_resync_ms": (noop_resync_ms * 100.0).round() / 100.0,
        "noop_events_inserted": noop.events_inserted,
        "db_bytes": db_total_bytes(db_path),
        "memory": mem,
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}

fn time_loop<T>(warmup: usize, iters: usize, mut f: impl FnMut() -> T) -> (serde_json::Value, T) {
    let mut last = None;
    let mut warmup_ms = Vec::with_capacity(warmup);
    for _ in 0..warmup {
        let t = Instant::now();
        last = Some(f());
        warmup_ms.push((t.elapsed().as_secs_f64() * 1_000_000.0).round() / 1000.0);
    }
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        last = Some(f());
        samples.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let mut summary = stats_ms_with_raw(samples);
    summary["warmup_ms"] = json!(warmup_ms);
    (summary, last.unwrap())
}

fn run_query(db_path: &Path, iters: usize) {
    let mem_before_open = memory_snapshot();
    let mut store = Store::open(db_path).expect("open existing benchmark db");
    store.set_pricer(Arc::new(PriceTable::bundled()));

    let app_settings = settings::defaults();
    let range = bench_range();
    let ctx = Ctx {
        store: &store,
        now_ms: range.to_ms,
        settings: &app_settings,
    };

    let (projects_lat, projs) = time_loop(5, iters, || projects(&ctx, range).unwrap());
    let top_project_id = projs[0].id.clone();

    let q_proj_raw = SessionQuery {
        range: Some(range),
        harness: None,
        project_id: Some(top_project_id.clone()),
        search: None,
        session_id: None,
        group_by_task: None,
        sort: None,
        limit: 50,
        offset: 0,
    };
    let (proj_raw_lat, proj_raw_rows) =
        time_loop(5, iters, || sessions(&ctx, &q_proj_raw).unwrap());

    let q_proj_grouped = SessionQuery {
        group_by_task: Some(true),
        ..q_proj_raw.clone()
    };
    let (proj_grouped_lat, proj_grouped_rows) =
        time_loop(5, iters, || sessions(&ctx, &q_proj_grouped).unwrap());

    let q_proj_search_role = SessionQuery {
        search: Some("动效".into()),
        group_by_task: Some(true),
        ..q_proj_grouped.clone()
    };
    let (proj_search_role_lat, role_hits) =
        time_loop(5, iters, || sessions(&ctx, &q_proj_search_role).unwrap());

    let q_global_raw = SessionQuery {
        range: Some(range),
        harness: None,
        project_id: None,
        search: None,
        session_id: None,
        group_by_task: None,
        sort: None,
        limit: 50,
        offset: 0,
    };
    let (global_raw_lat, _) = time_loop(5, iters, || sessions(&ctx, &q_global_raw).unwrap());

    let q_global_grouped = SessionQuery {
        group_by_task: Some(true),
        ..q_global_raw.clone()
    };
    let (global_grouped_lat, global_grouped_rows) =
        time_loop(5, iters, || sessions(&ctx, &q_global_grouped).unwrap());

    let q_global_search_raw = SessionQuery {
        search: Some("批次 #42".into()),
        ..q_global_raw.clone()
    };
    let (global_search_raw_lat, _) =
        time_loop(5, iters, || sessions(&ctx, &q_global_search_raw).unwrap());

    let q_global_search_grouped = SessionQuery {
        search: Some("批次 #42".into()),
        group_by_task: Some(true),
        ..q_global_raw.clone()
    };
    let (global_search_grouped_lat, global_search_hits) = time_loop(5, iters, || {
        sessions(&ctx, &q_global_search_grouped).unwrap()
    });

    // R02 ProjectSessions.tsx actual page calls: get_project + get_sessions(limit: 51, offset: 0, groupByTask: true)
    let q_r02_project_page = SessionQuery {
        range: Some(range),
        harness: None,
        project_id: Some(top_project_id.clone()),
        search: None,
        session_id: None,
        group_by_task: Some(true),
        sort: None,
        limit: 51,
        offset: 0,
    };
    let (get_project_only_lat, _) =
        time_loop(5, iters, || project(&ctx, &top_project_id, range).unwrap());
    let (project_page_actual_lat, _) = time_loop(5, iters, || {
        let p = project(&ctx, &top_project_id, range).unwrap();
        let s = sessions(&ctx, &q_r02_project_page).unwrap();
        (p, s.len())
    });

    let mem_after_queries = memory_snapshot();

    let out = json!({
        "variant": "r02",
        "phase": "query",
        "projects_count": projs.len(),
        "top_project_id": top_project_id,
        "top_project_raw_page_len": proj_raw_rows.len(),
        "top_project_grouped_page_len": proj_grouped_rows.len(),
        "top_project_role_search_hits": role_hits.len(),
        "global_grouped_page_len": global_grouped_rows.len(),
        "global_search_grouped_hits": global_search_hits.len(),
        "latencies": {
            "projects_list": projects_lat,
            "get_project_single": get_project_only_lat,
            "project_sessions_raw_page50": proj_raw_lat,
            "project_sessions_grouped_page50": proj_grouped_lat,
            "project_search_grouped_child_role_page50": proj_search_role_lat,
            "global_sessions_raw_page50": global_raw_lat,
            "global_sessions_grouped_page50": global_grouped_lat,
            "global_search_raw_page50": global_search_raw_lat,
            "global_search_grouped_title_page50": global_search_grouped_lat,
            "project_page_actual_calls": project_page_actual_lat,
        },
        "memory_before_open": mem_before_open,
        "memory_after_queries": mem_after_queries,
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}

fn run_cold(db_path: &Path) {
    let app_settings = settings::defaults();
    let range = bench_range();

    let top_project_id = {
        let store = Store::open(db_path).expect("open db for top project");
        let ctx = Ctx {
            store: &store,
            now_ms: range.to_ms,
            settings: &app_settings,
        };
        projects(&ctx, range).unwrap()[0].id.clone()
    };

    let measure_cold_one = |q: SessionQuery| -> (f64, usize) {
        let store = Store::open(db_path).expect("cold open store");
        let ctx = Ctx {
            store: &store,
            now_ms: range.to_ms,
            settings: &app_settings,
        };
        let t0 = Instant::now();
        let rows = sessions(&ctx, &q).unwrap();
        (
            (t0.elapsed().as_secs_f64() * 1_000_000.0).round() / 1000.0,
            rows.len(),
        )
    };

    let (proj_grouped_ms, proj_grouped_n) = measure_cold_one(SessionQuery {
        range: Some(range),
        harness: None,
        project_id: Some(top_project_id.clone()),
        search: None,
        session_id: None,
        group_by_task: Some(true),
        sort: None,
        limit: 50,
        offset: 0,
    });
    let (proj_search_ms, proj_search_n) = measure_cold_one(SessionQuery {
        range: Some(range),
        harness: None,
        project_id: Some(top_project_id),
        search: Some("动效".into()),
        session_id: None,
        group_by_task: Some(true),
        sort: None,
        limit: 50,
        offset: 0,
    });
    let (global_grouped_ms, global_grouped_n) = measure_cold_one(SessionQuery {
        range: Some(range),
        harness: None,
        project_id: None,
        search: None,
        session_id: None,
        group_by_task: Some(true),
        sort: None,
        limit: 50,
        offset: 0,
    });
    let (global_search_ms, global_search_n) = measure_cold_one(SessionQuery {
        range: Some(range),
        harness: None,
        project_id: None,
        search: Some("批次 #42".into()),
        session_id: None,
        group_by_task: Some(true),
        sort: None,
        limit: 50,
        offset: 0,
    });

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "variant": "r02",
            "phase": "cold",
            "cold_first_query_ms": {
                "project_sessions_grouped_page50": { "ms": proj_grouped_ms, "rows": proj_grouped_n },
                "project_search_grouped_child_role_page50": { "ms": proj_search_ms, "rows": proj_search_n },
                "global_sessions_grouped_page50": { "ms": global_grouped_ms, "rows": global_grouped_n },
                "global_search_grouped_title_page50": { "ms": global_search_ms, "rows": global_search_n },
            }
        }))
        .unwrap()
    );
}

fn run_mutation(source_db: &Path) {
    let temp_db = source_db.with_extension("mutation_temp.db");
    let _ = fs::remove_file(&temp_db);
    for ext in ["-wal", "-shm"] {
        let mut s = temp_db.as_os_str().to_owned();
        s.push(ext);
        let _ = fs::remove_file(PathBuf::from(s));
    }
    fs::copy(source_db, &temp_db).expect("copy db for mutation bench");

    let mut store = Store::open(&temp_db).expect("open temp mutation db");
    store.set_pricer(Arc::new(PriceTable::bundled()));
    let app_settings = settings::defaults();
    let range = bench_range();

    let (top_proj_id, top_proj_cwd) = {
        let ctx = Ctx {
            store: &store,
            now_ms: range.to_ms,
            settings: &app_settings,
        };
        let p = &projects(&ctx, range).unwrap()[0];
        (p.id.clone(), p.root_path.clone())
    };

    // Mutate DB with a brand-new root session + subagent child event, then immediately run all 4 queries.
    let ts_ms = range.to_ms - 60_000;
    store
        .upsert_session(SessionMeta {
            harness: Harness::Codex,
            session_id: "mut-root-01".into(),
            cwd: Some(top_proj_cwd.clone()),
            git_branch: Some("main".into()),
            title: Some("变更后即时查询 批次 #42".into()),
            started_ms: ts_ms - 5_000,
            last_active_ms: ts_ms,
            source_path: None,
            project_id: None,
        })
        .unwrap();
    store
        .upsert_session(SessionMeta {
            harness: Harness::Codex,
            session_id: "mut-child-01".into(),
            cwd: Some(top_proj_cwd.clone()),
            git_branch: Some("main".into()),
            title: Some("动效子代理增量验证".into()),
            started_ms: ts_ms - 3_000,
            last_active_ms: ts_ms,
            source_path: None,
            project_id: None,
        })
        .unwrap();
    store
        .record_session_lineage(
            Harness::Codex,
            "mut-child-01",
            SessionLineage {
                parent_session_id: Some("mut-root-01".into()),
                parent_call_id: None,
                agent_role: Some("动效验证员".into()),
                agent_path: Some("/root/mut-child-01".into()),
                session_kind: Some(SessionKind::Subagent),
                effort: Some("high".into()),
            },
        )
        .unwrap();
    store
        .insert_events(vec![
            UsageEvent {
                id: "codex:mut-root-01:1".into(),
                harness: Harness::Codex,
                session_id: "mut-root-01".into(),
                cwd: Some(top_proj_cwd.clone()),
                project_id: None,
                git_branch: Some("main".into()),
                model: "gpt-5.4".into(),
                ts_ms: ts_ms - 2_000,
                tokens: TokenCounts {
                    input: 2000,
                    output: 500,
                    ..Default::default()
                },
                cost_usd: Some(1.25),
                latency_ms: Some(450),
                ttft_ms: Some(80),
                timing_estimated: false,
                tool_calls: 1,
                tool_names: vec![],
                is_error: false,
                capture: RequestCapture {
                    observed: true,
                    error_kind: None,
                    effort: Some("medium".into()),
                },
                is_subagent: false,
            },
            UsageEvent {
                id: "codex:mut-child-01:1".into(),
                harness: Harness::Codex,
                session_id: "mut-child-01".into(),
                cwd: Some(top_proj_cwd),
                project_id: None,
                git_branch: Some("main".into()),
                model: "gpt-5.4-mini".into(),
                ts_ms,
                tokens: TokenCounts {
                    input: 1000,
                    output: 300,
                    ..Default::default()
                },
                cost_usd: Some(0.75),
                latency_ms: Some(320),
                ttft_ms: Some(60),
                timing_estimated: false,
                tool_calls: 1,
                tool_names: vec![],
                is_error: false,
                capture: RequestCapture {
                    observed: true,
                    error_kind: None,
                    effort: Some("high".into()),
                },
                is_subagent: true,
            },
        ])
        .unwrap();

    let ctx = Ctx {
        store: &store,
        now_ms: range.to_ms,
        settings: &app_settings,
    };

    let measure_now = |q: SessionQuery| -> (f64, usize, String, f64) {
        let t0 = Instant::now();
        let rows = sessions(&ctx, &q).unwrap();
        let ms = (t0.elapsed().as_secs_f64() * 1_000_000.0).round() / 1000.0;
        let first_id = rows
            .first()
            .map(|r| r.session_id.clone())
            .unwrap_or_default();
        let first_cost = rows.first().map_or(0.0, |r| r.cost_usd);
        (ms, rows.len(), first_id, first_cost)
    };

    let (m1_ms, m1_n, m1_first, m1_cost) = measure_now(SessionQuery {
        range: Some(range),
        project_id: Some(top_proj_id.clone()),
        group_by_task: Some(true),
        limit: 50,
        offset: 0,
        ..Default::default()
    });
    assert_eq!(m1_first, "mut-root-01");
    assert!((m1_cost - 2.0).abs() < 1e-6);

    let (m2_ms, m2_n, m2_first, _) = measure_now(SessionQuery {
        range: Some(range),
        project_id: Some(top_proj_id),
        search: Some("动效".into()),
        group_by_task: Some(true),
        limit: 50,
        offset: 0,
        ..Default::default()
    });
    assert_eq!(m2_first, "mut-root-01");

    let (m3_ms, m3_n, m3_first, _) = measure_now(SessionQuery {
        range: Some(range),
        group_by_task: Some(true),
        limit: 50,
        offset: 0,
        ..Default::default()
    });
    assert_eq!(m3_first, "mut-root-01");

    let (m4_ms, m4_n, m4_first, _) = measure_now(SessionQuery {
        range: Some(range),
        search: Some("批次 #42".into()),
        group_by_task: Some(true),
        limit: 50,
        offset: 0,
        ..Default::default()
    });
    assert_eq!(m4_first, "mut-root-01");

    drop(store);
    let _ = fs::remove_file(&temp_db);
    for ext in ["-wal", "-shm"] {
        let mut s = temp_db.as_os_str().to_owned();
        s.push(ext);
        let _ = fs::remove_file(PathBuf::from(s));
    }

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "variant": "r02",
            "phase": "mutation",
            "post_mutation_first_query_ms": {
                "project_sessions_grouped_page50": { "ms": m1_ms, "rows": m1_n, "top_session_id": m1_first, "top_cost_usd": m1_cost },
                "project_search_grouped_child_role_page50": { "ms": m2_ms, "rows": m2_n, "top_session_id": m2_first },
                "global_sessions_grouped_page50": { "ms": m3_ms, "rows": m3_n, "top_session_id": m3_first },
                "global_search_grouped_title_page50": { "ms": m4_ms, "rows": m4_n, "top_session_id": m4_first },
            }
        }))
        .unwrap()
    );
}

fn run_reconcile(db_path: &Path) {
    let store = Store::open(db_path).expect("open db");
    let app_settings = settings::defaults();
    let range = bench_range();
    let ctx = Ctx {
        store: &store,
        now_ms: range.to_ms,
        settings: &app_settings,
    };
    let projs = projects(&ctx, range).unwrap();
    let mut per_project = Vec::new();
    let mut total_roots = 0_usize;
    let mut total_raw = 0_usize;
    for p in &projs {
        let detail = project(&ctx, &p.id, range).unwrap().unwrap();
        let task_stats = detail
            .task_stats
            .as_ref()
            .expect("get_project returns task_stats");
        let all_grouped = sessions(
            &ctx,
            &SessionQuery {
                range: Some(range),
                harness: None,
                project_id: Some(p.id.clone()),
                search: None,
                session_id: None,
                group_by_task: Some(true),
                sort: None,
                limit: 20_000,
                offset: 0,
            },
        )
        .unwrap();
        let all_raw = sessions(
            &ctx,
            &SessionQuery {
                range: Some(range),
                harness: None,
                project_id: Some(p.id.clone()),
                search: None,
                session_id: None,
                group_by_task: Some(false),
                sort: None,
                limit: 20_000,
                offset: 0,
            },
        )
        .unwrap();
        let grouped_cost: f64 = all_grouped.iter().map(|s| s.cost_usd).sum();
        let grouped_reqs: u64 = all_grouped.iter().map(|s| s.requests).sum();
        let raw_cost: f64 = all_raw.iter().map(|s| s.cost_usd).sum();
        let raw_reqs: u64 = all_raw.iter().map(|s| s.requests).sum();
        assert!((grouped_cost - detail.cost_usd).abs() < 1e-6);
        assert!((raw_cost - detail.cost_usd).abs() < 1e-6);
        assert_eq!(grouped_reqs, detail.requests);
        assert_eq!(raw_reqs, detail.requests);
        assert_eq!(task_stats.root_tasks as usize, all_grouped.len());
        assert_eq!(task_stats.raw_sessions as usize, all_raw.len());
        total_roots += all_grouped.len();
        total_raw += all_raw.len();
        per_project.push(json!({
            "project_id": p.id,
            "project_name": p.name,
            "root_tasks": all_grouped.len(),
            "task_stats_root_tasks": task_stats.root_tasks,
            "raw_sessions": all_raw.len(),
            "task_stats_raw_sessions": task_stats.raw_sessions,
            "requests": detail.requests,
            "unpriced_requests": detail.unpriced_requests.unwrap_or(0),
            "project_cost_usd": (detail.cost_usd * 1e6).round() / 1e6,
            "grouped_sum_cost_usd": (grouped_cost * 1e6).round() / 1e6,
            "raw_sum_cost_usd": (raw_cost * 1e6).round() / 1e6,
        }));
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "variant": "r02",
            "phase": "reconcile",
            "projects_count": projs.len(),
            "total_root_tasks": total_roots,
            "total_raw_sessions": total_raw,
            "projects": per_project,
        }))
        .unwrap()
    );
}

fn run_upgrade_v26(source_db: &Path, codex_home: &Path) {
    let v26_db = source_db.with_extension("legacy_v26.db");
    let _ = fs::remove_file(&v26_db);
    for ext in ["-wal", "-shm", ".before-v26.bak"] {
        let mut s = v26_db.as_os_str().to_owned();
        s.push(ext);
        let _ = fs::remove_file(PathBuf::from(s));
    }
    fs::copy(source_db, &v26_db).expect("copy db to v26 temp");
    {
        let conn = Connection::open(&v26_db).expect("open v26 db");
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS event_agents_cleanup;
             DROP INDEX IF EXISTS event_agents_session;
             DROP INDEX IF EXISTS events_session_effort;
             DROP TABLE IF EXISTS event_agents;
             DROP TABLE IF EXISTS session_spawn_claims;
             DROP TRIGGER IF EXISTS session_lineages_cleanup;
             DROP INDEX IF EXISTS session_lineages_parent;
             DROP INDEX IF EXISTS sessions_project_active;
             DROP INDEX IF EXISTS read_session_hours_project_hour;
             DROP INDEX IF EXISTS read_session_hours_routes_project_hour;
             DROP TABLE IF EXISTS session_lineages;
             DELETE FROM kv WHERE key = 'upgrade.codex_lineage_v27';
             PRAGMA user_version = 26;
             PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .expect("downgrade copy to user_version=26");
    }

    // 1. Measure Store::open startup time AND concurrent write-lock contention duration
    let probe_path = v26_db.clone();
    let started_flag = Arc::new(AtomicBool::new(false));
    let done_flag = Arc::new(AtomicBool::new(false));
    let sf = started_flag.clone();
    let df = done_flag.clone();

    let probe = thread::spawn(move || {
        let mut conn = Connection::open(&probe_path).expect("open probe conn");
        conn.busy_timeout(Duration::ZERO).unwrap();
        while !sf.load(Ordering::Acquire) {
            thread::yield_now();
        }
        let mut max_blocked_ms = 0.0_f64;
        let mut blocked_start: Option<Instant> = None;
        while !df.load(Ordering::Acquire) {
            match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => {
                    if let Some(bs) = blocked_start.take() {
                        max_blocked_ms = max_blocked_ms.max(bs.elapsed().as_secs_f64() * 1000.0);
                    }
                    drop(tx);
                    thread::sleep(Duration::from_micros(250));
                }
                Err(_) => {
                    if blocked_start.is_none() {
                        blocked_start = Some(Instant::now());
                    }
                    thread::sleep(Duration::from_micros(200));
                }
            }
        }
        if let Some(bs) = blocked_start.take() {
            max_blocked_ms = max_blocked_ms.max(bs.elapsed().as_secs_f64() * 1000.0);
        }
        max_blocked_ms
    });

    started_flag.store(true, Ordering::Release);
    let t0 = Instant::now();
    let mut store = Store::open(&v26_db).expect("upgrade v26 -> v27");
    let open_ms = t0.elapsed().as_secs_f64() * 1000.0;
    done_flag.store(true, Ordering::Release);
    let max_write_lock_ms = probe.join().unwrap();
    let migrations = store.migrations_applied();
    let backfill_pending_after_open = store.codex_lineage_backfill_pending().unwrap();

    let lineage_rows_sync: i64 = Connection::open(&v26_db)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM session_lineages", [], |r| r.get(0))
        .unwrap();

    // 2. Measure throttled background CPU share (`throttle: true, core_divisor: 64`) on initial slice
    let homes = vec![codex_home.to_path_buf()];
    let control = ReadControl::default();
    let (paced_step, _) = control.run(|| {
        run_codex_lineage_backfill_pass(
            &mut store,
            &homes,
            LineageBackfillOptions {
                batch_size: 16,
                max_sessions: 96,
                throttle: true,
                core_divisor: 64,
                pause: None,
            },
        )
        .unwrap()
    });
    let paced_wall_ms = paced_step.wall.as_secs_f64() * 1000.0;
    let paced_cpu_ms = paced_step.cpu.as_secs_f64() * 1000.0;
    let paced_core_pct = if paced_wall_ms > 0.0 {
        (paced_cpu_ms / paced_wall_ms) * 100.0
    } else {
        0.0
    };
    let cursor_after_first_slice = paced_step.progress.after_session_id.clone();

    // 3. Simulate mid-way exit & reopen, then finish remaining backfill resuming from cursor
    drop(store);
    let mut store = Store::open(&v26_db).expect("reopen after mid-way exit");
    store.set_pricer(Arc::new(PriceTable::bundled()));
    let resume_step = run_codex_lineage_backfill_pass(
        &mut store,
        &homes,
        LineageBackfillOptions {
            batch_size: 16,
            max_sessions: usize::MAX,
            throttle: false,
            core_divisor: 64,
            pause: None,
        },
    )
    .unwrap();
    assert!(!resume_step.pending);
    assert!(resume_step.progress.done);
    assert_eq!(resume_step.progress.scanned, 10_000);
    assert_eq!(
        paced_step.scanned_in_pass + resume_step.scanned_in_pass,
        10_000
    );

    // 4. Verify second live sync inserts 0 duplicate events
    let resync = sync_live_source(&mut store, &CodexSource::new(codex_home)).unwrap();
    assert_eq!(resync.events_inserted, 0);
    drop(store);

    let lineage_rows_final: i64 = Connection::open(&v26_db)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM session_lineages", [], |r| r.get(0))
        .unwrap();
    assert!(
        lineage_rows_final >= 9_000,
        "expected >= 9000 backfilled lineage rows, got {lineage_rows_final}"
    );

    let _ = fs::remove_file(&v26_db);
    for ext in ["-wal", "-shm", ".before-v26.bak"] {
        let mut s = v26_db.as_os_str().to_owned();
        s.push(ext);
        let _ = fs::remove_file(PathBuf::from(s));
    }

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "variant": "r02",
            "phase": "upgrade_v26",
            "sessions_in_db": 10000,
            "migrations_applied": migrations,
            "store_open_startup_ms": (open_ms * 1000.0).round() / 1000.0,
            "observed_write_lock_blocked_ms": (max_write_lock_ms * 1000.0).round() / 1000.0,
            "lineage_rows_populated_synchronously_in_tx": lineage_rows_sync,
            "backfill_queued_after_open": backfill_pending_after_open,
            "throttled_background_sample": {
                "core_divisor": 64,
                "sessions_scanned": paced_step.scanned_in_pass,
                "wall_ms": (paced_wall_ms * 1000.0).round() / 1000.0,
                "thread_cpu_ms": (paced_cpu_ms * 1000.0).round() / 1000.0,
                "single_core_cpu_pct": (paced_core_pct * 1000.0).round() / 1000.0,
                "max_batch_write_lock_ms": (paced_step.max_write_lock.as_secs_f64() * 1_000_000.0).round() / 1000.0,
                "checkpoint_cursor": cursor_after_first_slice,
            },
            "resumed_completion": {
                "scanned_after_reopen": resume_step.scanned_in_pass,
                "total_scanned_no_rescan": resume_step.progress.scanned,
                "total_updated": resume_step.progress.updated,
                "max_batch_write_lock_ms": (resume_step.max_write_lock.as_secs_f64() * 1_000_000.0).round() / 1000.0,
                "unthrottled_remaining_wall_ms": (resume_step.wall.as_secs_f64() * 1_000_000.0).round() / 1000.0,
                "lineage_rows_after_backfill": lineage_rows_final,
                "second_sync_events_inserted": resync.events_inserted,
            }
        }))
        .unwrap()
    );
}

fn run_export_ui_rpc(codex_home_acc: &Path, codex_home_2001: &Path, out_json: &Path) {
    let range = TimeRange {
        from_ms: Utc
            .with_ymd_and_hms(2026, 12, 1, 0, 0, 0)
            .unwrap()
            .timestamp_millis(),
        to_ms: Utc
            .with_ymd_and_hms(2026, 12, 20, 0, 0, 0)
            .unwrap()
            .timestamp_millis(),
    };
    let mut app_settings = settings::defaults();
    app_settings.language = "zh-CN".into();

    // 1. Acceptance dataset (R + 5 children + 2 Guardians + independent same-title S = $107.00)
    let mut store_acc = Store::open_in_memory().unwrap();
    store_acc.set_pricer(Arc::new(PriceTable::bundled()));
    sync_live_source(&mut store_acc, &CodexSource::new(codex_home_acc)).unwrap();
    let ctx_acc = Ctx {
        store: &store_acc,
        now_ms: range.to_ms,
        settings: &app_settings,
    };
    let acc_projects = projects(&ctx_acc, range).unwrap();
    let acc_pid = acc_projects[0].id.clone();
    let acc_project = project(&ctx_acc, &acc_pid, range).unwrap().unwrap();
    let acc_grouped = sessions(
        &ctx_acc,
        &SessionQuery {
            range: Some(range),
            project_id: Some(acc_pid.clone()),
            group_by_task: Some(true),
            limit: 51,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();

    // 2. Large >2,000-session project (R1..R2001 + earlier child unique-marker = $2,002.00)
    let mut store_2001 = Store::open_in_memory().unwrap();
    store_2001.set_pricer(Arc::new(PriceTable::bundled()));
    sync_live_source(&mut store_2001, &CodexSource::new(codex_home_2001)).unwrap();
    let ctx_2001 = Ctx {
        store: &store_2001,
        now_ms: range.to_ms,
        settings: &app_settings,
    };
    let l_projects = projects(&ctx_2001, range).unwrap();
    let l_pid = l_projects[0].id.clone();
    let l_project = project(&ctx_2001, &l_pid, range).unwrap().unwrap();
    let l_grouped_p0 = sessions(
        &ctx_2001,
        &SessionQuery {
            range: Some(range),
            project_id: Some(l_pid.clone()),
            group_by_task: Some(true),
            limit: 51,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    let l_search_unique = sessions(
        &ctx_2001,
        &SessionQuery {
            range: Some(range),
            project_id: Some(l_pid.clone()),
            search: Some("unique-marker".into()),
            group_by_task: Some(true),
            limit: 51,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();

    let payload = json!({
        "settings": app_settings,
        "acceptance": {
            "project_id": acc_pid,
            "projects": acc_projects,
            "project": acc_project,
            "grouped_page0": acc_grouped,
        },
        "large2001": {
            "project_id": l_pid,
            "projects": l_projects,
            "project": l_project,
            "grouped_page0": l_grouped_p0,
            "search_unique_marker": l_search_unique,
        }
    });
    fs::write(out_json, serde_json::to_string_pretty(&payload).unwrap()).unwrap();
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut phase = "query".to_owned();
    let mut codex_home: Option<PathBuf> = None;
    let mut codex_home2: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut db_path: Option<PathBuf> = None;
    let mut iters: usize = 50;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--phase" => {
                phase = args[i + 1].clone();
                i += 2;
            }
            "--codex-home" => {
                codex_home = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--codex-home2" => {
                codex_home2 = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--out" => {
                out_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--db" => {
                db_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--iters" => {
                iters = args[i + 1].parse().expect("valid --iters");
                i += 2;
            }
            other => panic!("unknown argument: {other}"),
        }
    }

    if phase == "export_ui_rpc" {
        run_export_ui_rpc(
            &codex_home.expect("--codex-home"),
            &codex_home2.expect("--codex-home2"),
            &out_path.expect("--out"),
        );
        return;
    }
    let db = db_path.expect("--db is required");
    match phase.as_str() {
        "ingest" => run_ingest(&codex_home.expect("--codex-home is required"), &db),
        "query" => run_query(&db, iters),
        "cold" => run_cold(&db),
        "mutation" => run_mutation(&db),
        "reconcile" => run_reconcile(&db),
        "upgrade_v26" => run_upgrade_v26(&db, &codex_home.expect("--codex-home is required")),
        other => panic!("unknown --phase: {other}"),
    }
}
