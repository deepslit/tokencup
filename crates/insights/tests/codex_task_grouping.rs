#![allow(
    clippy::collapsible_if,
    clippy::too_many_arguments,
    clippy::type_complexity
)]
//! End-to-end acceptance, pricing, and edge-case regression tests for Codex
//! root-task session grouping (`group_by_task`).

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use chrono::{TimeZone, Utc};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::{Builder, TempDir};
use tokencup_collector::codex::CodexSource;
use tokencup_collector::replay_versions;
use tokencup_insights::{
    overview_scoped, project, projects, sessions, settings, subscription_roi_scoped, Ctx,
};
use tokencup_model::{
    Harness, RequestCapture, SessionKind, SessionMeta, SessionQuery, SessionSort, SessionSummary,
    Subscription, TimeRange, TokenCounts, UsageEvent, UsageSink,
};
use tokencup_pricing::PriceTable;
use tokencup_store::{
    prepare_replays, run_codex_lineage_backfill_pass, run_replay, sync_live_source,
    LineageBackfillOptions, ReplayJob, Store,
};

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "expected {expected:.9}, got {actual:.9}"
    );
}

/// Allocate a self-cleaning temp root outside `std::env::temp_dir()` (`/tmp`),
/// because TokenCup's `ProjectResolver` deliberately excludes `/tmp` directories
/// from real project discovery.
fn new_workspace_tmp() -> TempDir {
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target"))
        .join("test-workspaces");
    std::fs::create_dir_all(&base).expect("ensure non-tmp base dir");
    Builder::new()
        .prefix("tokencup-task-test-")
        .tempdir_in(base)
        .expect("create non-tmp tempdir")
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn resolve_python3_launcher() -> (&'static str, &'static [&'static str]) {
    let candidates: &[(&str, &[&str])] = &[("python3", &[]), ("python", &[]), ("py", &["-3"])];
    for &(prog, prefix) in candidates {
        let Ok(out) = Command::new(prog).args(prefix).arg("--version").output() else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stdout.trim_start().starts_with("Python 3.")
            || stderr.trim_start().starts_with("Python 3.")
        {
            return (prog, prefix);
        }
    }
    panic!("no Python 3 launcher found (tried: python3, python, py -3)");
}

fn run_generator(out: &Path, project_base: &Path, extra_args: &[&str]) {
    let script = repo_root().join("tools/generate_codex_synthetic.py");
    let (prog, prefix) = resolve_python3_launcher();
    let status = Command::new(prog)
        .args(prefix)
        .arg(&script)
        .arg("--mode")
        .arg("acceptance")
        .arg("--out")
        .arg(out)
        .arg("--project-base")
        .arg(project_base)
        .args(extra_args)
        .status()
        .unwrap_or_else(|e| panic!("invoke {prog} tools/generate_codex_synthetic.py: {e}"));
    assert!(status.success(), "generator exited with {status}");
}

fn open_priced_store(db_path: Option<&Path>) -> Store {
    let mut store = match db_path {
        Some(path) => Store::open(path).expect("open store on disk"),
        None => Store::open_in_memory().expect("open store in memory"),
    };
    store.set_pricer(Arc::new(PriceTable::bundled()));
    store
}

fn iso_utc(ms: i64) -> String {
    let dt = Utc
        .timestamp_millis_opt(ms)
        .single()
        .expect("valid timestamp");
    let rem = ms.rem_euclid(1_000);
    if rem == 0 {
        dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
    } else {
        format!("{}.{:03}Z", dt.format("%Y-%m-%dT%H:%M:%S"), rem)
    }
}

struct RolloutSpec<'a> {
    thread_id: &'a str,
    cwd: &'a Path,
    title: &'a str,
    model: &'a str,
    effort: Option<&'a str>,
    service_tier: Option<&'a str>,
    source: Value,
    parent_thread_id: Option<&'a str>,
    agent_role: Option<&'a str>,
    agent_path: Option<&'a str>,
    started_ms: i64,
    last_event_ms: Option<i64>,
    requests: usize,
    fresh_input: u64,
    cached_input: u64,
    output: u64,
}

fn write_rollout(codex_home: &Path, spec: &RolloutSpec<'_>) -> PathBuf {
    std::fs::create_dir_all(spec.cwd.join(".git")).expect("create project .git");
    let dt = Utc
        .timestamp_millis_opt(spec.started_ms)
        .single()
        .expect("valid start timestamp");
    let day_dir = codex_home
        .join("sessions")
        .join(dt.format("%Y").to_string())
        .join(dt.format("%m").to_string())
        .join(dt.format("%d").to_string());
    std::fs::create_dir_all(&day_dir).expect("create session day dir");
    let path = day_dir.join(format!(
        "rollout-{}-{}.jsonl",
        dt.format("%Y-%m-%dT%H-%M-%S"),
        spec.thread_id
    ));

    let mut meta_payload = json!({
        "id": spec.thread_id,
        "cwd": spec.cwd.to_string_lossy(),
        "timestamp": iso_utc(spec.started_ms),
        "git": { "branch": "main" },
        "source": spec.source,
    });
    if let Some(parent) = spec.parent_thread_id {
        meta_payload["parent_thread_id"] = json!(parent);
    }
    if let Some(role) = spec.agent_role {
        meta_payload["agent_role"] = json!(role);
    }
    if let Some(agent_path) = spec.agent_path {
        meta_payload["agent_path"] = json!(agent_path);
    }

    let mut lines = vec![
        json!({
            "timestamp": iso_utc(spec.started_ms),
            "type": "session_meta",
            "payload": meta_payload,
        })
        .to_string(),
        json!({
            "timestamp": iso_utc(spec.started_ms + 100),
            "type": "event_msg",
            "payload": {
                "type": "user_message",
                "message": spec.title,
            }
        })
        .to_string(),
    ];

    let mut turn_ctx = json!({
        "model": spec.model,
        "cwd": spec.cwd.to_string_lossy(),
        "turn_id": "turn-1",
    });
    if let Some(effort) = spec.effort {
        turn_ctx["reasoning_effort"] = json!(effort);
    }
    if let Some(tier) = spec.service_tier {
        turn_ctx["service_tier"] = json!(tier);
    }
    lines.push(
        json!({
            "timestamp": iso_utc(spec.started_ms + 200),
            "type": "turn_context",
            "payload": turn_ctx,
        })
        .to_string(),
    );

    let raw_in = spec.fresh_input + spec.cached_input;
    let mut cum_in = 0_u64;
    let mut cum_cached = 0_u64;
    let mut cum_out = 0_u64;

    for idx in 0..spec.requests {
        let ev_ms = if idx + 1 == spec.requests {
            spec.last_event_ms
                .unwrap_or(spec.started_ms + 1_000 + (idx as i64) * 1_000)
        } else {
            spec.started_ms + 1_000 + (idx as i64) * 1_000
        };
        cum_in += raw_in;
        cum_cached += spec.cached_input;
        cum_out += spec.output;
        let mut info = json!({
            "model": spec.model,
            "total_token_usage": {
                "input_tokens": cum_in,
                "cached_input_tokens": cum_cached,
                "output_tokens": cum_out,
                "reasoning_output_tokens": 0,
                "total_tokens": cum_in + cum_out,
            },
            "last_token_usage": {
                "input_tokens": raw_in,
                "cached_input_tokens": spec.cached_input,
                "output_tokens": spec.output,
                "reasoning_output_tokens": 0,
                "total_tokens": raw_in + spec.output,
            }
        });
        if let Some(effort) = spec.effort {
            info["reasoning_effort"] = json!(effort);
        }
        if let Some(tier) = spec.service_tier {
            info["service_tier"] = json!(tier);
        }
        lines.push(
            json!({
                "timestamp": iso_utc(ev_ms),
                "ordinal": idx + 1,
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": info,
                }
            })
            .to_string(),
        );
    }

    std::fs::write(&path, lines.join("\n") + "\n").expect("write synthetic rollout");
    path
}

fn base_query(project_id: Option<String>, range: Option<TimeRange>, grouped: bool) -> SessionQuery {
    SessionQuery {
        range,
        harness: None,
        project_id,
        search: None,
        session_id: None,
        sort: None,
        limit: 100,
        offset: 0,
        group_by_task: grouped.then_some(true),
    }
}

fn flatten_descendants(row: &SessionSummary) -> Vec<&SessionSummary> {
    let mut out = Vec::new();
    if let Some(children) = row.children.as_deref() {
        for child in children {
            out.push(child);
            out.extend(flatten_descendants(child));
        }
    }
    out
}

#[test]
fn acceptance_fixed_sample_same_title_s_and_subscription_separation() {
    let tmp = new_workspace_tmp();
    let home_8 = tmp.path().join("codex_8");
    let proj_base_8 = tmp.path().join("projects_8");
    run_generator(&home_8, &proj_base_8, &[]);

    let mut store = open_priced_store(None);
    let stats = sync_live_source(&mut store, &CodexSource::new(&home_8)).unwrap();
    assert_eq!(stats.events_inserted, 506);

    let mut app_settings = settings::defaults();
    app_settings.subscriptions.push(Subscription {
        id: "chatgpt-pro".into(),
        label: "ChatGPT Pro".into(),
        harnesses: vec![Harness::Codex],
        model_prefixes: vec![],
        monthly_usd: 200.0,
        billing_day: 1,
        since_ms: None,
        billing_source: None,
    });
    let now_ms = Utc
        .with_ymd_and_hms(2026, 12, 16, 0, 0, 0)
        .unwrap()
        .timestamp_millis();
    let full_range = TimeRange {
        from_ms: Utc
            .with_ymd_and_hms(2026, 12, 1, 0, 0, 0)
            .unwrap()
            .timestamp_millis(),
        to_ms: now_ms,
    };
    let ctx = Ctx {
        store: &store,
        now_ms,
        settings: &app_settings,
    };

    let all_projects = projects(&ctx, full_range).unwrap();
    assert_eq!(all_projects.len(), 1);
    let project_id = all_projects[0].id.clone();

    // 1. Raw session view: 8 raw sessions preserved with individual costs.
    let raw_rows = sessions(
        &ctx,
        &base_query(Some(project_id.clone()), Some(full_range), false),
    )
    .unwrap();
    assert_eq!(raw_rows.len(), 8);
    let raw_cost_sum: f64 = raw_rows.iter().map(|s| s.cost_usd).sum();
    let raw_req_sum: u64 = raw_rows.iter().map(|s| s.requests).sum();
    close(raw_cost_sum, 100.0);
    assert_eq!(raw_req_sum, 506);

    // 2. Grouped root-task view: 1 production task R + 2 unattributed Guardian reviews = 3 rows.
    let grouped = sessions(
        &ctx,
        &base_query(Some(project_id.clone()), Some(full_range), true),
    )
    .unwrap();
    assert_eq!(
        grouped.len(),
        3,
        "expected 1 root task R + 2 independent Guardian reviews"
    );

    let task_r = grouped
        .iter()
        .find(|s| s.session_id.ends_with("00000000000r"))
        .expect("root task R present");
    assert_eq!(task_r.title.as_deref(), Some("制作样片"));
    assert_eq!(task_r.child_count, Some(5));
    close(task_r.cost_usd, 100.0);
    assert_eq!(task_r.requests, 500);
    assert_eq!(task_r.unpriced_requests, None);

    // Expanded view check: own ($60 / 300 req) + 5 direct children ($30, $6, $2, $1.50, $0.50).
    let own = task_r
        .own
        .as_deref()
        .expect("root task exposes own usage row");
    close(own.cost_usd, 60.0);
    assert_eq!(own.requests, 300);

    let children = task_r
        .children
        .as_deref()
        .expect("root task exposes 5 children");
    assert_eq!(children.len(), 5);
    let expected_children = [
        ("动效", "0000000a", "xhigh", 150_u64, 30.0_f64),
        ("审片", "0000000b", "high", 30, 6.0),
        ("原画", "0000000c", "medium", 10, 2.0),
        ("场景", "0000000d", "medium", 8, 1.5),
        ("道具", "0000000e", "low", 2, 0.5),
    ];
    for (role, suffix, effort, reqs, cost) in expected_children {
        let child = children
            .iter()
            .find(|c| c.session_id.ends_with(suffix))
            .unwrap_or_else(|| panic!("missing child {role} ({suffix})"));
        assert_eq!(child.agent_role.as_deref(), Some(role));
        assert_eq!(child.models, vec!["gpt-5.4".to_string()]);
        assert_eq!(child.efforts.as_deref(), Some(&[effort.to_string()][..]));
        assert_eq!(child.requests, reqs);
        close(child.cost_usd, cost);
    }

    // Expanded rows sum equals collapsed task total (zero double-counting).
    let expanded_sum = own.cost_usd + children.iter().map(|c| c.cost_usd).sum::<f64>();
    let expanded_reqs = own.requests + children.iter().map(|c| c.requests).sum::<u64>();
    close(expanded_sum, task_r.cost_usd);
    assert_eq!(expanded_reqs, task_r.requests);

    // 2 independent Guardian review rows (including g2 which has identical title "制作样片").
    let guardians: Vec<&SessionSummary> = grouped
        .iter()
        .filter(|s| s.session_kind == Some(SessionKind::Guardian))
        .collect();
    assert_eq!(guardians.len(), 2);
    for g in &guardians {
        assert_eq!(g.child_count, None);
        assert_eq!(g.requests, 3);
        assert_eq!(g.unpriced_requests, Some(3));
        close(g.cost_usd, 0.0);
        assert_eq!(g.models, vec!["codex-auto-review".to_string()]);
    }

    // Project summary matches collapsed grouped rows AND raw rows (never adds expanded children twice).
    let proj_detail = project(&ctx, &project_id, full_range).unwrap().unwrap();
    close(proj_detail.cost_usd, 100.0);
    assert_eq!(proj_detail.requests, 506);
    assert_eq!(proj_detail.unpriced_requests, Some(6));
    assert_eq!(proj_detail.sessions, 8);
    let collapsed_project_sum: f64 = grouped.iter().map(|s| s.cost_usd).sum();
    let collapsed_project_reqs: u64 = grouped.iter().map(|s| s.requests).sum();
    close(collapsed_project_sum, proj_detail.cost_usd);
    assert_eq!(collapsed_project_reqs, proj_detail.requests);

    // API-equivalent estimate vs subscription fee separation.
    let roi = subscription_roi_scoped(&ctx, full_range, None).unwrap();
    assert_eq!(roi.len(), 1);
    close(roi[0].subscription.monthly_usd, 200.0);
    assert!(roi[0].price_usd > 98.0 && roi[0].price_usd < 100.0);
    close(roi[0].api_equivalent_usd, 100.0);
    let ov = overview_scoped(&ctx, full_range, None).unwrap();
    close(ov.cost_usd, 100.0);

    // 3. Add independent root task S with identical title "制作样片" ($7.00 / 35 req).
    let home_9 = tmp.path().join("codex_9");
    let proj_base_9 = tmp.path().join("projects_9");
    run_generator(&home_9, &proj_base_9, &["--with-same-title-s"]);
    let mut store_s = open_priced_store(None);
    sync_live_source(&mut store_s, &CodexSource::new(&home_9)).unwrap();
    let ctx_s = Ctx {
        store: &store_s,
        now_ms,
        settings: &app_settings,
    };
    let proj_s_id = projects(&ctx_s, full_range).unwrap()[0].id.clone();
    let grouped_s = sessions(
        &ctx_s,
        &base_query(Some(proj_s_id.clone()), Some(full_range), true),
    )
    .unwrap();
    assert_eq!(grouped_s.len(), 4, "R + S + 2 Guardian reviews");

    let r_after = grouped_s
        .iter()
        .find(|s| s.session_id.ends_with("00000000000r"))
        .unwrap();
    let s_after = grouped_s
        .iter()
        .find(|s| s.session_id.ends_with("00000000000s"))
        .unwrap();
    assert_eq!(s_after.title.as_deref(), Some("制作样片"));
    assert_eq!(s_after.child_count, None);
    close(r_after.cost_usd, 100.0);
    close(s_after.cost_usd, 7.0);

    let proj_s_detail = project(&ctx_s, &proj_s_id, full_range).unwrap().unwrap();
    close(proj_s_detail.cost_usd, 107.0);
    assert_eq!(proj_s_detail.requests, 541);
    assert_eq!(proj_s_detail.unpriced_requests, Some(6));
}

#[test]
fn cross_day_filter_deducts_only_moved_event_and_pulls_inactive_parent() {
    let tmp = new_workspace_tmp();
    let home = tmp.path().join("codex_cross_day");
    let proj_base = tmp.path().join("projects_cross_day");
    run_generator(&home, &proj_base, &["--move-one-r-event-prev-day"]);

    let mut store = open_priced_store(None);
    sync_live_source(&mut store, &CodexSource::new(&home)).unwrap();

    let app_settings = settings::defaults();
    let day0_start = Utc
        .with_ymd_and_hms(2026, 12, 15, 0, 0, 0)
        .unwrap()
        .timestamp_millis();
    let day0_end = Utc
        .with_ymd_and_hms(2026, 12, 16, 0, 0, 0)
        .unwrap()
        .timestamp_millis();
    let prev_start = Utc
        .with_ymd_and_hms(2026, 12, 14, 0, 0, 0)
        .unwrap()
        .timestamp_millis();

    let ctx = Ctx {
        store: &store,
        now_ms: day0_end,
        settings: &app_settings,
    };
    let all_range = TimeRange {
        from_ms: prev_start,
        to_ms: day0_end,
    };
    let project_id = projects(&ctx, all_range).unwrap()[0].id.clone();

    // Current day [2026-12-15 00:00Z, 2026-12-16 00:00Z): deducts ONLY the single $0.20 event.
    let today_range = TimeRange {
        from_ms: day0_start,
        to_ms: day0_end,
    };
    let today_grouped = sessions(
        &ctx,
        &base_query(Some(project_id.clone()), Some(today_range), true),
    )
    .unwrap();
    let r_today = today_grouped
        .iter()
        .find(|s| s.session_id.ends_with("00000000000r"))
        .unwrap();
    close(r_today.cost_usd, 99.80);
    assert_eq!(r_today.requests, 499);
    close(r_today.own.as_ref().unwrap().cost_usd, 59.80);
    assert_eq!(r_today.own.as_ref().unwrap().requests, 299);

    let today_proj = project(&ctx, &project_id, today_range).unwrap().unwrap();
    close(today_proj.cost_usd, 99.80);
    assert_eq!(today_proj.requests, 505);

    // Previous day [2026-12-14 00:00Z, 2026-12-15 00:00Z): contains ONLY the single $0.20 event.
    let prev_range = TimeRange {
        from_ms: prev_start,
        to_ms: day0_start,
    };
    let prev_grouped = sessions(
        &ctx,
        &base_query(Some(project_id.clone()), Some(prev_range), true),
    )
    .unwrap();
    assert_eq!(prev_grouped.len(), 1);
    close(prev_grouped[0].cost_usd, 0.20);
    assert_eq!(prev_grouped[0].requests, 1);

    // Inactive parent case: parent active ONLY on Day - 1, child active ONLY on Day 0.
    let home_inactive = tmp.path().join("codex_inactive_parent");
    let proj_dir = tmp.path().join("repo_inactive");
    write_rollout(
        &home_inactive,
        &RolloutSpec {
            thread_id: "019b0000-0000-7000-8000-000000parent",
            cwd: &proj_dir,
            title: "跨天主任务",
            model: "gpt-5.4",
            effort: Some("high"),
            service_tier: None,
            source: json!("cli"),
            parent_thread_id: None,
            agent_role: None,
            agent_path: None,
            started_ms: prev_start + 3_600_000,
            last_event_ms: None,
            requests: 2,
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );
    write_rollout(
        &home_inactive,
        &RolloutSpec {
            thread_id: "019b0000-0000-7000-8000-000000child1",
            cwd: &proj_dir,
            title: "跨天主任务",
            model: "gpt-5.4",
            effort: Some("medium"),
            service_tier: None,
            source: json!({
                "subagent": {
                    "thread_spawn": {
                        "parent_thread_id": "019b0000-0000-7000-8000-000000parent",
                        "depth": 1,
                        "agent_role": "动效"
                    }
                }
            }),
            parent_thread_id: Some("019b0000-0000-7000-8000-000000parent"),
            agent_role: Some("动效"),
            agent_path: Some("/root/motion"),
            started_ms: day0_start + 3_600_000,
            last_event_ms: None,
            requests: 3,
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );
    let mut store2 = open_priced_store(None);
    sync_live_source(&mut store2, &CodexSource::new(&home_inactive)).unwrap();
    let ctx2 = Ctx {
        store: &store2,
        now_ms: day0_end,
        settings: &app_settings,
    };
    let rows_day0 = sessions(&ctx2, &base_query(None, Some(today_range), true)).unwrap();
    assert_eq!(rows_day0.len(), 1);
    assert_eq!(
        rows_day0[0].session_id,
        "019b0000-0000-7000-8000-000000parent"
    );
    assert_eq!(rows_day0[0].title.as_deref(), Some("跨天主任务"));
    assert_eq!(rows_day0[0].child_count, Some(1));
    close(rows_day0[0].cost_usd, 0.60);
    assert_eq!(rows_day0[0].own.as_ref().unwrap().requests, 0);
    close(rows_day0[0].own.as_ref().unwrap().cost_usd, 0.0);
}

#[test]
fn bundled_pricing_integration_from_tokens_cache_fast_tier_and_subcent_precision() {
    let tmp = new_workspace_tmp();
    let home = tmp.path().join("codex_pricing");
    let proj_dir = tmp.path().join("pricing_repo");
    let t0 = Utc
        .with_ymd_and_hms(2026, 12, 15, 12, 0, 0)
        .unwrap()
        .timestamp_millis();
    let root_id = "019b0000-0000-7000-8000-000000price0";

    // Root: gpt-5.4 standard (input=$2.50/1M, cache_read=$0.25/1M, output=$15.00/1M)
    // 1 req * (10,000 * 2.5 + 40,000 * 0.25 + 2,000 * 15.0) / 1e6 = (25000 + 10000 + 30000)/1e6 = $0.065
    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: root_id,
            cwd: &proj_dir,
            title: "价格核对样片",
            model: "gpt-5.4",
            effort: Some("high"),
            service_tier: None,
            source: json!("cli"),
            parent_thread_id: None,
            agent_role: None,
            agent_path: None,
            started_ms: t0,
            last_event_ms: None,
            requests: 1,
            fresh_input: 10_000,
            cached_input: 40_000,
            output: 2_000,
        },
    );

    // Child 1: gpt-5.4 with service_tier="fast" (2x priority multiplier -> $0.13, normalized identity "gpt-5.4 [Fast]")
    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: "019b0000-0000-7000-8000-000000pricef",
            cwd: &proj_dir,
            title: "价格核对样片",
            model: "gpt-5.4",
            effort: Some("xhigh"),
            service_tier: Some("fast"),
            source: json!({
                "subagent": {
                    "thread_spawn": {
                        "parent_thread_id": root_id,
                        "depth": 1,
                        "agent_role": "极速审片"
                    }
                }
            }),
            parent_thread_id: Some(root_id),
            agent_role: Some("极速审片"),
            agent_path: None,
            started_ms: t0 + 5_000,
            last_event_ms: None,
            requests: 1,
            fresh_input: 10_000,
            cached_input: 40_000,
            output: 2_000,
        },
    );

    // 4 sub-cent children on gpt-5.4-mini (input=$0.75/1M, cache_read=$0.075/1M, output=$4.50/1M):
    // Each: 1,000 fresh ($0.00075) + 2,000 cached ($0.00015) + 700 output ($0.00315) = $0.00405 (< $0.005!).
    // If rounded prematurely per child, each would round to $0.00; unrounded sum of 4 = $0.0162!
    for idx in 1..=4 {
        let cid = format!("019b0000-0000-7000-8000-000000subc0{idx}");
        write_rollout(
            &home,
            &RolloutSpec {
                thread_id: &cid,
                cwd: &proj_dir,
                title: "价格核对样片",
                model: "gpt-5.4-mini",
                effort: Some("low"),
                service_tier: None,
                source: json!({
                    "subagent": {
                        "thread_spawn": {
                            "parent_thread_id": root_id,
                            "depth": 1,
                            "agent_role": "微任务"
                        }
                    }
                }),
                parent_thread_id: Some(root_id),
                agent_role: Some("微任务"),
                agent_path: None,
                started_ms: t0 + 10_000 + idx * 1_000,
                last_event_ms: None,
                requests: 1,
                fresh_input: 1_000,
                cached_input: 2_000,
                output: 700,
            },
        );
    }

    let mut store = open_priced_store(None);
    sync_live_source(&mut store, &CodexSource::new(&home)).unwrap();
    let app_settings = settings::defaults();
    let ctx = Ctx {
        store: &store,
        now_ms: t0 + 3_600_000,
        settings: &app_settings,
    };
    let grouped = sessions(&ctx, &base_query(None, None, true)).unwrap();
    assert_eq!(grouped.len(), 1);
    let root = &grouped[0];
    // Exact unrounded f64 sum: 0.065 + 0.13 + 4 * 0.00405 = 0.2112
    close(root.cost_usd, 0.2112);
    assert_eq!(
        root.models,
        vec![
            "gpt-5.4".to_string(),
            "gpt-5.4 [Fast]".to_string(),
            "gpt-5.4-mini".to_string()
        ]
    );
    assert_eq!(root.child_count, Some(5));
}

#[test]
fn three_level_nesting_and_parallel_wall_clock_span() {
    let tmp = new_workspace_tmp();
    let home = tmp.path().join("codex_3level");
    let proj_dir = tmp.path().join("film_repo");
    let min = 60_000_i64;
    let t0 = Utc
        .with_ymd_and_hms(2026, 12, 15, 10, 0, 0)
        .unwrap()
        .timestamp_millis();

    let r_id = "019b0000-0000-7000-8000-00000000lvl0";
    let l1a_id = "019b0000-0000-7000-8000-0000000lvl1a";
    let l1b_id = "019b0000-0000-7000-8000-0000000lvl1b";
    let l2_id = "019b0000-0000-7000-8000-00000000lvl2";

    // R: [10:00, 10:10] -> 10 min, $10.00 (50 req * $0.20)
    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: r_id,
            cwd: &proj_dir,
            title: "三级嵌套总任务",
            model: "gpt-5.4",
            effort: Some("high"),
            service_tier: None,
            source: json!("cli"),
            parent_thread_id: None,
            agent_role: None,
            agent_path: None,
            started_ms: t0,
            last_event_ms: Some(t0 + 10 * min),
            requests: 50,
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );
    // L1A (parent R): [10:02, 10:25] -> 23 min, $5.00 (25 req)
    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: l1a_id,
            cwd: &proj_dir,
            title: "三级嵌套总任务",
            model: "gpt-5.4",
            effort: Some("high"),
            service_tier: None,
            source: json!({"subagent": {"thread_spawn": {"parent_thread_id": r_id, "depth": 1, "agent_role": "导演组"}}}),
            parent_thread_id: Some(r_id),
            agent_role: Some("导演组"),
            agent_path: Some("/root/director"),
            started_ms: t0 + 2 * min,
            last_event_ms: Some(t0 + 25 * min),
            requests: 25,
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );
    // L2 (parent L1A): [10:05, 10:40] -> 35 min, $2.60 (13 req)
    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: l2_id,
            cwd: &proj_dir,
            title: "三级嵌套总任务",
            model: "gpt-5.4",
            effort: Some("medium"),
            service_tier: None,
            source: json!({"subagent": {"thread_spawn": {"parent_thread_id": l1a_id, "depth": 2, "agent_role": "分镜师"}}}),
            parent_thread_id: Some(l1a_id),
            agent_role: Some("分镜师"),
            agent_path: Some("/root/director/storyboard"),
            started_ms: t0 + 5 * min,
            last_event_ms: Some(t0 + 40 * min),
            requests: 13,
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );
    // L1B (parent R): [10:03, 10:35] -> 32 min, $1.40 (7 req)
    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: l1b_id,
            cwd: &proj_dir,
            title: "三级嵌套总任务",
            model: "gpt-5.4",
            effort: Some("low"),
            service_tier: None,
            source: json!({"subagent": {"thread_spawn": {"parent_thread_id": r_id, "depth": 1, "agent_role": "配乐组"}}}),
            parent_thread_id: Some(r_id),
            agent_role: Some("配乐组"),
            agent_path: Some("/root/audio"),
            started_ms: t0 + 3 * min,
            last_event_ms: Some(t0 + 35 * min),
            requests: 7,
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );

    let mut store = open_priced_store(None);
    sync_live_source(&mut store, &CodexSource::new(&home)).unwrap();
    let app_settings = settings::defaults();
    let ctx = Ctx {
        store: &store,
        now_ms: t0 + 120 * min,
        settings: &app_settings,
    };

    let grouped = sessions(&ctx, &base_query(None, None, true)).unwrap();
    assert_eq!(grouped.len(), 1);
    let root = &grouped[0];
    assert_eq!(root.child_count, Some(3));
    close(root.cost_usd, 19.0);
    assert_eq!(root.requests, 95);

    // Wall-clock span is first-to-last [10:00, 10:40] = 40 min, NEVER 10+23+35+32 = 100 min.
    assert_eq!(root.started_ms, t0);
    assert_eq!(root.last_active_ms, t0 + 40 * min);
    assert_eq!(root.last_active_ms - root.started_ms, 40 * min);

    // Hierarchy: R has 2 direct children (L1A, L1B), and L1A has 1 nested child (L2).
    // Every child node carries its own `自身费用` ($5.00, $2.60, $1.40) so flattened breakdown rows
    // sum strictly to the root task total ($10.00 + $5.00 + $2.60 + $1.40 = $19.00) with zero double counting!
    let l1_children = root.children.as_deref().unwrap();
    assert_eq!(l1_children.len(), 2);
    let l1a = l1_children.iter().find(|c| c.session_id == l1a_id).unwrap();
    close(l1a.cost_usd, 5.00);
    assert_eq!(l1a.child_count, Some(1));
    assert_eq!(l1a.children.as_deref().unwrap()[0].session_id, l2_id);
    close(l1a.children.as_deref().unwrap()[0].cost_usd, 2.60);

    let all_descendants = flatten_descendants(root);
    assert_eq!(all_descendants.len(), 3);
    let sum_own_plus_descendants = root.own.as_ref().unwrap().cost_usd
        + all_descendants.iter().map(|d| d.cost_usd).sum::<f64>();
    close(sum_own_plus_descendants, root.cost_usd);
}

#[test]
fn child_before_parent_stays_independent_then_merges_on_parent_arrival() {
    let tmp = new_workspace_tmp();
    let home = tmp.path().join("codex_out_of_order");
    let proj_dir = tmp.path().join("ooo_repo");
    let t0 = Utc
        .with_ymd_and_hms(2026, 12, 15, 9, 0, 0)
        .unwrap()
        .timestamp_millis();
    let parent_id = "019b0000-0000-7000-8000-0000000latep";
    let child_id = "019b0000-0000-7000-8000-000000earlyc";

    // Pass 1: child arrives before parent rollout exists.
    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: child_id,
            cwd: &proj_dir,
            title: "子先父后样片",
            model: "gpt-5.4",
            effort: Some("high"),
            service_tier: None,
            source: json!({"subagent": {"thread_spawn": {"parent_thread_id": parent_id, "depth": 1, "agent_role": "动效"}}}),
            parent_thread_id: Some(parent_id),
            agent_role: Some("动效"),
            agent_path: None,
            started_ms: t0 + 10_000,
            last_event_ms: None,
            requests: 20, // $4.00
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );

    let mut store = open_priced_store(None);
    let pass1 = sync_live_source(&mut store, &CodexSource::new(&home)).unwrap();
    assert_eq!(pass1.events_inserted, 20);

    let app_settings = settings::defaults();
    let ctx1 = Ctx {
        store: &store,
        now_ms: t0 + 3_600_000,
        settings: &app_settings,
    };
    let grouped1 = sessions(&ctx1, &base_query(None, None, true)).unwrap();
    assert_eq!(grouped1.len(), 1);
    assert_eq!(grouped1[0].session_id, child_id);
    assert_eq!(grouped1[0].child_count, None);
    close(grouped1[0].cost_usd, 4.0);

    // Pass 2: parent rollout arrives later ($10.00 / 50 req).
    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: parent_id,
            cwd: &proj_dir,
            title: "子先父后样片",
            model: "gpt-5.4",
            effort: Some("high"),
            service_tier: None,
            source: json!("cli"),
            parent_thread_id: None,
            agent_role: None,
            agent_path: None,
            started_ms: t0,
            last_event_ms: None,
            requests: 50,
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );
    let pass2 = sync_live_source(&mut store, &CodexSource::new(&home)).unwrap();
    assert_eq!(pass2.events_inserted, 50, "only new parent events inserted");

    let ctx2 = Ctx {
        store: &store,
        now_ms: t0 + 3_600_000,
        settings: &app_settings,
    };
    let grouped2 = sessions(&ctx2, &base_query(None, None, true)).unwrap();
    assert_eq!(grouped2.len(), 1);
    assert_eq!(grouped2[0].session_id, parent_id);
    assert_eq!(grouped2[0].child_count, Some(1));
    close(grouped2[0].cost_usd, 14.0);
    assert_eq!(grouped2[0].requests, 70);
}

#[test]
fn duplicate_import_same_event_replay_and_identical_numbers_across_sessions() {
    let tmp = new_workspace_tmp();
    let home = tmp.path().join("codex_dedup");
    let proj_dir = tmp.path().join("dedup_repo");
    let t0 = Utc
        .with_ymd_and_hms(2026, 12, 15, 11, 0, 0)
        .unwrap()
        .timestamp_millis();
    let root_id = "019b0000-0000-7000-8000-000000dedupr";

    let root_path = write_rollout(
        &home,
        &RolloutSpec {
            thread_id: root_id,
            cwd: &proj_dir,
            title: "去重与同值验证",
            model: "gpt-5.4",
            effort: Some("high"),
            service_tier: None,
            source: json!("cli"),
            parent_thread_id: None,
            agent_role: None,
            agent_path: None,
            started_ms: t0,
            last_event_ms: None,
            requests: 5, // $1.00
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );

    // Same-event replay inside root rollout: append a duplicate cumulative token_count snapshot.
    let mut content = std::fs::read_to_string(&root_path).unwrap();
    let last_line = content.lines().last().unwrap().to_owned();
    content.push_str(&last_line);
    content.push('\n');
    std::fs::write(&root_path, &content).unwrap();

    // Duplicate import: copy the exact same rollout into `archived_sessions/`.
    let archived_dir = home.join("archived_sessions");
    std::fs::create_dir_all(&archived_dir).unwrap();
    std::fs::copy(
        &root_path,
        archived_dir.join(root_path.file_name().unwrap()),
    )
    .unwrap();

    // Different sessions with identical numbers, identical timestamps, identical role & model.
    for cid in [
        "019b0000-0000-7000-8000-000000same01",
        "019b0000-0000-7000-8000-000000same02",
    ] {
        write_rollout(
            &home,
            &RolloutSpec {
                thread_id: cid,
                cwd: &proj_dir,
                title: "去重与同值验证",
                model: "gpt-5.4",
                effort: Some("medium"),
                service_tier: None,
                source: json!({"subagent": {"thread_spawn": {"parent_thread_id": root_id, "depth": 1, "agent_role": "原画"}}}),
                parent_thread_id: Some(root_id),
                agent_role: Some("原画"),
                agent_path: None,
                started_ms: t0 + 5_000,
                last_event_ms: None,
                requests: 10, // $2.00 each -> $4.00 combined
                fresh_input: 20_000,
                cached_input: 0,
                output: 10_000,
            },
        );
    }

    let mut store = open_priced_store(None);
    let first = sync_live_source(&mut store, &CodexSource::new(&home)).unwrap();
    assert_eq!(first.events_inserted, 25); // 5 + 10 + 10
    let second = sync_live_source(&mut store, &CodexSource::new(&home)).unwrap();
    assert_eq!(second.events_inserted, 0);

    let app_settings = settings::defaults();
    let ctx = Ctx {
        store: &store,
        now_ms: t0 + 3_600_000,
        settings: &app_settings,
    };
    let grouped = sessions(&ctx, &base_query(None, None, true)).unwrap();
    assert_eq!(grouped.len(), 1);
    assert_eq!(grouped[0].child_count, Some(2));
    assert_eq!(grouped[0].requests, 25);
    close(grouped[0].cost_usd, 5.0);
}

#[test]
fn parent_chain_cycles_break_deterministically_without_losing_or_duplicating_cost() {
    let tmp = new_workspace_tmp();
    let home = tmp.path().join("codex_cycles");
    let proj_dir = tmp.path().join("cycle_repo");
    let t0 = Utc
        .with_ymd_and_hms(2026, 12, 15, 13, 0, 0)
        .unwrap()
        .timestamp_millis();

    // 1. Self-parenting (X -> X): $1.00 (5 req)
    let x = "019b0000-0000-7000-8000-000000cyclex";
    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: x,
            cwd: &proj_dir,
            title: "自环会话",
            model: "gpt-5.4",
            effort: None,
            service_tier: None,
            source: json!({"subagent": {"thread_spawn": {"parent_thread_id": x, "depth": 1}}}),
            parent_thread_id: Some(x),
            agent_role: None,
            agent_path: None,
            started_ms: t0,
            last_event_ms: None,
            requests: 5,
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );

    // 2. 2-node cycle (P <-> Q): $2.00 + $3.00 = $5.00
    let p = "019b0000-0000-7000-8000-000000cyclep";
    let q = "019b0000-0000-7000-8000-000000cycleq";
    for (id, parent, dt_off, reqs) in [(p, q, 10_000, 10), (q, p, 20_000, 15)] {
        write_rollout(
            &home,
            &RolloutSpec {
                thread_id: id,
                cwd: &proj_dir,
                title: "二元环",
                model: "gpt-5.4",
                effort: None,
                service_tier: None,
                source: json!({"subagent": {"thread_spawn": {"parent_thread_id": parent, "depth": 1}}}),
                parent_thread_id: Some(parent),
                agent_role: None,
                agent_path: None,
                started_ms: t0 + dt_off,
                last_event_ms: None,
                requests: reqs,
                fresh_input: 20_000,
                cached_input: 0,
                output: 10_000,
            },
        );
    }

    // 3. 3-node cycle (U -> V -> W -> U): $1.00 + $1.20 + $1.80 = $4.00
    let u = "019b0000-0000-7000-8000-000000cycleu";
    let v = "019b0000-0000-7000-8000-000000cyclev";
    let w = "019b0000-0000-7000-8000-000000cyclew";
    for (id, parent, dt_off, reqs) in [(u, w, 30_000, 5), (v, u, 40_000, 6), (w, v, 50_000, 9)] {
        write_rollout(
            &home,
            &RolloutSpec {
                thread_id: id,
                cwd: &proj_dir,
                title: "三元环",
                model: "gpt-5.4",
                effort: None,
                service_tier: None,
                source: json!({"subagent": {"thread_spawn": {"parent_thread_id": parent, "depth": 1}}}),
                parent_thread_id: Some(parent),
                agent_role: None,
                agent_path: None,
                started_ms: t0 + dt_off,
                last_event_ms: None,
                requests: reqs,
                fresh_input: 20_000,
                cached_input: 0,
                output: 10_000,
            },
        );
    }

    let mut store = open_priced_store(None);
    sync_live_source(&mut store, &CodexSource::new(&home)).unwrap();
    let app_settings = settings::defaults();
    let ctx = Ctx {
        store: &store,
        now_ms: t0 + 3_600_000,
        settings: &app_settings,
    };

    let grouped = sessions(&ctx, &base_query(None, None, true)).unwrap();
    assert_eq!(
        grouped.len(),
        3,
        "X, earliest of (P,Q)=P, earliest of (U,V,W)=U"
    );
    let total_cost: f64 = grouped.iter().map(|s| s.cost_usd).sum();
    let total_reqs: u64 = grouped.iter().map(|s| s.requests).sum();
    close(total_cost, 10.0); // $1 + $5 + $4
    assert_eq!(total_reqs, 50);

    let p_root = grouped
        .iter()
        .find(|s| s.session_id == p)
        .expect("P chosen as deterministic root");
    close(p_root.cost_usd, 5.0);
    assert_eq!(p_root.child_count, Some(1));

    let u_root = grouped
        .iter()
        .find(|s| s.session_id == u)
        .expect("U chosen as deterministic root");
    close(u_root.cost_usd, 4.0);
    assert_eq!(u_root.child_count, Some(2));
    assert_eq!(flatten_descendants(u_root).len(), 2);
}

#[test]
fn cross_project_parent_reference_does_not_merge_across_projects() {
    let tmp = new_workspace_tmp();
    let home = tmp.path().join("codex_cross_proj");
    let repo_a = tmp.path().join("repo_alpha");
    let repo_b = tmp.path().join("repo_beta");
    let t0 = Utc
        .with_ymd_and_hms(2026, 12, 15, 14, 0, 0)
        .unwrap()
        .timestamp_millis();

    let p_alpha = "019b0000-0000-7000-8000-000000palpha";
    let c_beta = "019b0000-0000-7000-8000-0000000cbeta";

    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: p_alpha,
            cwd: &repo_a,
            title: "项目A主任务",
            model: "gpt-5.4",
            effort: Some("high"),
            service_tier: None,
            source: json!("cli"),
            parent_thread_id: None,
            agent_role: None,
            agent_path: None,
            started_ms: t0,
            last_event_ms: None,
            requests: 50, // $10.00
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );
    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: c_beta,
            cwd: &repo_b,
            title: "项目B子任务",
            model: "gpt-5.4",
            effort: Some("medium"),
            service_tier: None,
            source: json!({"subagent": {"thread_spawn": {"parent_thread_id": p_alpha, "depth": 1, "agent_role": "跨仓审片"}}}),
            parent_thread_id: Some(p_alpha),
            agent_role: Some("跨仓审片"),
            agent_path: None,
            started_ms: t0 + 10_000,
            last_event_ms: None,
            requests: 20, // $4.00
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );

    let mut store = open_priced_store(None);
    sync_live_source(&mut store, &CodexSource::new(&home)).unwrap();
    let app_settings = settings::defaults();
    let range = TimeRange {
        from_ms: t0 - 60_000,
        to_ms: t0 + 3_600_000,
    };
    let ctx = Ctx {
        store: &store,
        now_ms: range.to_ms,
        settings: &app_settings,
    };

    let projs = projects(&ctx, range).unwrap();
    assert_eq!(projs.len(), 2);
    for p in &projs {
        let rows = sessions(&ctx, &base_query(Some(p.id.clone()), Some(range), true)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].child_count, None);
        close(rows[0].cost_usd, p.cost_usd);
    }

    let global_grouped = sessions(&ctx, &base_query(None, Some(range), true)).unwrap();
    assert_eq!(global_grouped.len(), 2);
}

#[test]
fn root_task_pagination_boundaries_and_child_search_locates_parent() {
    let tmp = new_workspace_tmp();
    let home = tmp.path().join("codex_page_search");
    let proj_dir = tmp.path().join("page_repo");
    let t0 = Utc
        .with_ymd_and_hms(2026, 12, 15, 15, 0, 0)
        .unwrap()
        .timestamp_millis();

    for idx in 1..=5 {
        let rid = format!("019b0000-0000-7000-8000-000000root0{idx}");
        let base_t = t0 + (idx as i64) * 60_000;
        write_rollout(
            &home,
            &RolloutSpec {
                thread_id: &rid,
                cwd: &proj_dir,
                title: &format!("样片批次 {idx}"),
                model: "gpt-5.4",
                effort: Some("high"),
                service_tier: None,
                source: json!("cli"),
                parent_thread_id: None,
                agent_role: None,
                agent_path: None,
                started_ms: base_t,
                last_event_ms: None,
                requests: 5, // $1.00
                fresh_input: 20_000,
                cached_input: 0,
                output: 10_000,
            },
        );
        for c in 1..=3 {
            let cid = format!("019b0000-0000-7000-8000-00000c{idx}sub0{c}");
            let role = if idx == 2 && c == 3 {
                "特技合成"
            } else {
                "常规子项"
            };
            let model = if idx == 4 && c == 2 { "o3" } else { "gpt-5.4" };
            write_rollout(
                &home,
                &RolloutSpec {
                    thread_id: &cid,
                    cwd: &proj_dir,
                    title: &format!("样片批次 {idx}"),
                    model,
                    effort: Some("medium"),
                    service_tier: None,
                    source: json!({"subagent": {"thread_spawn": {"parent_thread_id": rid, "depth": 1, "agent_role": role}}}),
                    parent_thread_id: Some(&rid),
                    agent_role: Some(role),
                    agent_path: None,
                    started_ms: base_t + (c as i64) * 5_000,
                    last_event_ms: None,
                    requests: 5,
                    fresh_input: 20_000,
                    cached_input: 0,
                    output: 10_000,
                },
            );
        }
    }

    let mut store = open_priced_store(None);
    sync_live_source(&mut store, &CodexSource::new(&home)).unwrap();
    let app_settings = settings::defaults();
    let ctx = Ctx {
        store: &store,
        now_ms: t0 + 3_600_000,
        settings: &app_settings,
    };

    // Raw count is 20 sessions (5 roots * 4), grouped count is 5 root tasks.
    assert_eq!(
        sessions(&ctx, &base_query(None, None, false))
            .unwrap()
            .len(),
        20
    );

    let mut paged_ids = Vec::new();
    for (offset, expected_len) in [(0, 2), (2, 2), (4, 1), (5, 0)] {
        let mut q = base_query(None, None, true);
        q.limit = 2;
        q.offset = offset;
        let page = sessions(&ctx, &q).unwrap();
        assert_eq!(page.len(), expected_len);
        for task in &page {
            assert_eq!(
                task.child_count,
                Some(3),
                "pagination never splits a root task's children"
            );
            paged_ids.push(task.session_id.clone());
        }
    }
    assert_eq!(paged_ids.len(), 5);

    // Search by child role locates parent root task #2 with matched_child_ids populated.
    let mut q_role = base_query(None, None, true);
    q_role.search = Some("特技合成".into());
    let hits_role = sessions(&ctx, &q_role).unwrap();
    assert_eq!(hits_role.len(), 1);
    assert_eq!(
        hits_role[0].session_id,
        "019b0000-0000-7000-8000-000000root02"
    );
    assert_eq!(
        hits_role[0].matched_child_ids.as_deref(),
        Some(&["019b0000-0000-7000-8000-00000c2sub03".to_string()][..])
    );
    assert_eq!(
        hits_role[0].child_count,
        Some(3),
        "full root task totals remain intact when matched via child"
    );

    // Search by child short ID suffix locates parent root task #3.
    let mut q_short = base_query(None, None, true);
    q_short.search = Some("c3sub02".into());
    let hits_short = sessions(&ctx, &q_short).unwrap();
    assert_eq!(hits_short.len(), 1);
    assert_eq!(
        hits_short[0].session_id,
        "019b0000-0000-7000-8000-000000root03"
    );

    // Search by child-only model ("o3") locates parent root task #4.
    let mut q_model = base_query(None, None, true);
    q_model.search = Some("o3".into());
    let hits_model = sessions(&ctx, &q_model).unwrap();
    assert_eq!(hits_model.len(), 1);
    assert_eq!(
        hits_model[0].session_id,
        "019b0000-0000-7000-8000-000000root04"
    );
}

#[test]
fn legacy_missing_fields_and_missing_role_never_guessed_from_prompt_or_path() {
    let tmp = new_workspace_tmp();
    let home = tmp.path().join("codex_legacy_fields");
    let proj_dir = tmp.path().join("legacy_repo");
    let t0 = Utc
        .with_ymd_and_hms(2026, 12, 15, 16, 0, 0)
        .unwrap()
        .timestamp_millis();
    let root_id = "019b0000-0000-7000-8000-000000legcyr";
    let child_inline = "019b0000-0000-7000-8000-000000legcy1";
    let child_sqlite_only = "019b0000-0000-7000-8000-000000legcy2";

    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: root_id,
            cwd: &proj_dir,
            title: "旧记录缺字段任务",
            model: "gpt-5.4",
            effort: None,
            service_tier: None,
            source: json!("cli"),
            parent_thread_id: None,
            agent_role: None,
            agent_path: None,
            started_ms: t0,
            last_event_ms: None,
            requests: 5,
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );

    // Child 1: has parent_thread_id and misleading prompt/agent_path, but NO explicit agent_role.
    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: child_inline,
            cwd: &proj_dir,
            title: "请作为资深动效师与原画师制作开场镜头",
            model: "gpt-5.4",
            effort: None,
            service_tier: None,
            source: json!({"subagent": {"thread_spawn": {"parent_thread_id": root_id, "depth": 1, "agent_path": "/root/动效师_motion"}}}),
            parent_thread_id: Some(root_id),
            agent_role: None,
            agent_path: Some("/root/动效师_motion"),
            started_ms: t0 + 5_000,
            last_event_ms: None,
            requests: 5,
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );

    // Child 2: legacy rollout with plain `source: "cli"` (zero inline parent fields), linked ONLY via `state_5.sqlite` `thread_spawn_edges`.
    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: child_sqlite_only,
            cwd: &proj_dir,
            title: "请作为审片导演审核成片",
            model: "gpt-5.4",
            effort: None,
            service_tier: None,
            source: json!("cli"),
            parent_thread_id: None,
            agent_role: None,
            agent_path: None,
            started_ms: t0 + 10_000,
            last_event_ms: None,
            requests: 5,
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );
    let sqlite_path = home.join("state_5.sqlite");
    let sqlite_conn = Connection::open(&sqlite_path).unwrap();
    sqlite_conn
        .execute_batch(
            "CREATE TABLE thread_spawn_edges (
                parent_thread_id TEXT NOT NULL,
                child_thread_id TEXT NOT NULL PRIMARY KEY,
                status TEXT NOT NULL
            );",
        )
        .unwrap();
    sqlite_conn
        .execute(
            "INSERT INTO thread_spawn_edges VALUES (?1, ?2, 'closed')",
            [root_id, child_sqlite_only],
        )
        .unwrap();
    drop(sqlite_conn);
    File::options()
        .write(true)
        .open(&sqlite_path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(5))
        .unwrap();

    let mut store = open_priced_store(None);
    sync_live_source(&mut store, &CodexSource::new(&home)).unwrap();
    let app_settings = settings::defaults();
    let ctx = Ctx {
        store: &store,
        now_ms: t0 + 3_600_000,
        settings: &app_settings,
    };

    let grouped = sessions(&ctx, &base_query(None, None, true)).unwrap();
    assert_eq!(grouped.len(), 1);
    assert_eq!(grouped[0].child_count, Some(2));
    for child in grouped[0].children.as_deref().unwrap() {
        assert_eq!(
            child.agent_role, None,
            "missing agent_role must stay None (UI falls back to short ID), never guessed from prompt/path"
        );
        assert_eq!(child.efforts, None);
    }
}

#[test]
fn r02_large_project_2001_pagination_search_unique_marker_and_invariants() {
    let tmp = new_workspace_tmp();
    let proj_dir = tmp.path().join("tokencup_2001_repo");
    std::fs::create_dir_all(proj_dir.join(".git")).unwrap();
    let cwd = proj_dir.to_string_lossy().into_owned();

    let mut store = open_priced_store(None);
    let newest_ms = Utc
        .with_ymd_and_hms(2026, 12, 15, 20, 0, 0)
        .unwrap()
        .timestamp_millis();
    let step_ms = 60_000_i64;

    // Construct R1..R2001 ordered newest (R1) to oldest (R2001), each $1.00 and 1 request.
    let mut events_batch = Vec::with_capacity(2002);
    for i in 1..=2001_u32 {
        let sid = format!("R{i}");
        let ts = newest_ms - i64::from(i - 1) * step_ms;
        store
            .upsert_session(SessionMeta {
                harness: Harness::Codex,
                session_id: sid.clone(),
                cwd: Some(cwd.clone()),
                git_branch: Some("main".into()),
                title: Some(format!("Root Task R{i}")),
                started_ms: ts - 10_000,
                last_active_ms: ts,
                source_path: None,
                project_id: None,
            })
            .unwrap();
        store
            .record_session_lineage(
                Harness::Codex,
                &sid,
                tokencup_model::SessionLineage {
                    session_kind: Some(SessionKind::Main),
                    effort: Some("medium".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        events_batch.push(UsageEvent {
            id: format!("codex:{sid}:1"),
            harness: Harness::Codex,
            session_id: sid,
            cwd: Some(cwd.clone()),
            project_id: None,
            git_branch: Some("main".into()),
            model: "gpt-5.4".into(),
            ts_ms: ts,
            tokens: TokenCounts {
                input: 100_000,
                output: 50_000,
                ..Default::default()
            },
            cost_usd: None, // Bundled gpt-5.4: 100k * $2.50/1M + 50k * $15.00/1M = $1.00 exact
            latency_ms: Some(400),
            ttft_ms: Some(70),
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
        });
    }

    // Add an EARLIER child session on oldest R2001, also $1.00 and 1 request, with agent_role = "unique-marker".
    let r2001_ts = newest_ms - 2000 * step_ms;
    let child_ts = r2001_ts - 30_000;
    let child_id = "R2001-child-unique";
    store
        .upsert_session(SessionMeta {
            harness: Harness::Codex,
            session_id: child_id.into(),
            cwd: Some(cwd.clone()),
            git_branch: Some("main".into()),
            title: Some("Root Task R2001".into()),
            started_ms: child_ts - 5_000,
            last_active_ms: child_ts,
            source_path: None,
            project_id: None,
        })
        .unwrap();
    store
        .record_session_lineage(
            Harness::Codex,
            child_id,
            tokencup_model::SessionLineage {
                parent_session_id: Some("R2001".into()),
                parent_call_id: None,
                agent_role: Some("unique-marker".into()),
                agent_path: Some("/root/unique-marker".into()),
                session_kind: Some(SessionKind::Subagent),
                effort: Some("high".into()),
            },
        )
        .unwrap();
    events_batch.push(UsageEvent {
        id: format!("codex:{child_id}:1"),
        harness: Harness::Codex,
        session_id: child_id.into(),
        cwd: Some(cwd),
        project_id: None,
        git_branch: Some("main".into()),
        model: "gpt-5.4".into(),
        ts_ms: child_ts,
        tokens: TokenCounts {
            input: 100_000,
            output: 50_000,
            ..Default::default()
        },
        cost_usd: None,
        latency_ms: Some(380),
        ttft_ms: Some(65),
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
    });
    assert_eq!(store.insert_events(events_batch).unwrap(), 2002);

    let app_settings = settings::defaults();
    let range = TimeRange {
        from_ms: Utc
            .with_ymd_and_hms(2026, 12, 10, 0, 0, 0)
            .unwrap()
            .timestamp_millis(),
        to_ms: Utc
            .with_ymd_and_hms(2026, 12, 16, 0, 0, 0)
            .unwrap()
            .timestamp_millis(),
    };
    let ctx = Ctx {
        store: &store,
        now_ms: range.to_ms,
        settings: &app_settings,
    };

    let projs = projects(&ctx, range).unwrap();
    assert_eq!(projs.len(), 1);
    let pid = projs[0].id.clone();

    // 1. Full project totals via `get_project`: 2,001 root tasks, 2,002 raw sessions, 2,002 requests, $2,002.00.
    let proj_summary = project(&ctx, &pid, range).unwrap().unwrap();
    close(proj_summary.cost_usd, 2002.0);
    assert_eq!(proj_summary.requests, 2002);
    assert_eq!(proj_summary.sessions, 2002);
    let ts = proj_summary
        .task_stats
        .as_ref()
        .expect("task_stats populated");
    assert_eq!(ts.root_tasks, 2001);
    assert_eq!(ts.raw_sessions, 2002);

    // 2. Backend pagination by root task (page size 50):
    // Page 0 -> R1..R50; Page 40 (offset 2000) -> [R2001 ($2.00)].
    let page0 = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range),
            project_id: Some(pid.clone()),
            group_by_task: Some(true),
            limit: 51,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(page0.len(), 51); // 50 + 1 lookahead
    assert_eq!(page0[0].session_id, "R1");
    assert_eq!(page0[49].session_id, "R50");

    let page40 = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range),
            project_id: Some(pid.clone()),
            group_by_task: Some(true),
            limit: 51,
            offset: 2000,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(page40.len(), 1);
    assert_eq!(page40[0].session_id, "R2001");
    close(page40[0].cost_usd, 2.0);
    close(page40[0].own.as_ref().unwrap().cost_usd, 1.0);
    close(page40[0].children.as_ref().unwrap()[0].cost_usd, 1.0);

    // Sum across all 41 grouped pages AND all 41 raw pages equals $2,002.00 and 2,002 requests.
    let mut grouped_count = 0_usize;
    let mut grouped_cost = 0.0_f64;
    let mut grouped_reqs = 0_u64;
    for p in 0..41_u32 {
        let rows = sessions(
            &ctx,
            &SessionQuery {
                range: Some(range),
                project_id: Some(pid.clone()),
                group_by_task: Some(true),
                limit: 50,
                offset: p * 50,
                ..Default::default()
            },
        )
        .unwrap();
        grouped_count += rows.len();
        grouped_cost += rows.iter().map(|r| r.cost_usd).sum::<f64>();
        grouped_reqs += rows.iter().map(|r| r.requests).sum::<u64>();
    }
    assert_eq!(grouped_count, 2001);
    close(grouped_cost, 2002.0);
    assert_eq!(grouped_reqs, 2002);

    let mut raw_count = 0_usize;
    let mut raw_cost = 0.0_f64;
    let mut raw_reqs = 0_u64;
    for p in 0..41_u32 {
        let rows = sessions(
            &ctx,
            &SessionQuery {
                range: Some(range),
                project_id: Some(pid.clone()),
                group_by_task: Some(false),
                limit: 50,
                offset: p * 50,
                ..Default::default()
            },
        )
        .unwrap();
        raw_count += rows.len();
        raw_cost += rows.iter().map(|r| r.cost_usd).sum::<f64>();
        raw_reqs += rows.iter().map(|r| r.requests).sum::<u64>();
    }
    assert_eq!(raw_count, 2002);
    close(raw_cost, 2002.0);
    assert_eq!(raw_reqs, 2002);

    // 3. Sorting by Cost places R2001 ($2.00) first on page 0 even though it is the 2,001st task by time!
    let by_cost = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range),
            project_id: Some(pid.clone()),
            group_by_task: Some(true),
            sort: Some(SessionSort::Cost),
            limit: 5,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(by_cost[0].session_id, "R2001");
    close(by_cost[0].cost_usd, 2.0);

    // 4. Searching "unique-marker" locates R2001, flags matched_child_ids for auto-expansion,
    // and shows main own $1.00 + child $1.00 = task total $2.00!
    let search_hits = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range),
            project_id: Some(pid),
            search: Some("unique-marker".into()),
            group_by_task: Some(true),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(search_hits.len(), 1);
    let hit = &search_hits[0];
    assert_eq!(hit.session_id, "R2001");
    close(hit.cost_usd, 2.0);
    assert_eq!(hit.requests, 2);
    close(hit.own.as_ref().unwrap().cost_usd, 1.0);
    assert_eq!(hit.own.as_ref().unwrap().requests, 1);
    let kids = hit.children.as_deref().unwrap();
    assert_eq!(kids.len(), 1);
    assert_eq!(kids[0].session_id, child_id);
    assert_eq!(kids[0].agent_role.as_deref(), Some("unique-marker"));
    close(kids[0].cost_usd, 1.0);
    assert_eq!(
        hit.matched_child_ids.as_deref(),
        Some(&[child_id.to_string()][..])
    );
}

#[test]
fn legacy_v26_database_upgrade_background_backfill_resume_live_priority_and_security() {
    let tmp = new_workspace_tmp();
    let home = tmp.path().join("codex_v26_upgrade");
    let proj_base = tmp.path().join("projects_v26");
    run_generator(&home, &proj_base, &[]);
    let db_path = tmp.path().join("tokencup.sqlite");

    // Step 1: Populate store on disk, then inject adversarial/corrupt session records and downgrade to v26.
    {
        let mut store = open_priced_store(Some(&db_path));
        let stats = sync_live_source(&mut store, &CodexSource::new(&home)).unwrap();
        assert_eq!(stats.events_inserted, 506);
    }

    let proj_cwd = {
        let conn = Connection::open(&db_path).unwrap();
        conn.query_row(
            "SELECT cwd FROM sessions WHERE harness = 'codex' AND cwd IS NOT NULL LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .unwrap()
    };
    let root_r_id = "019b0000-0000-7000-8000-00000000000r";

    // Create adversarial files to verify strict directory, symlink, and session_meta.id validation:
    // (a) Outside `<codex_home>` file claiming parent = root_r_id
    let outside_dir = tmp.path().join("outside_secret");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside_file = outside_dir.join("rollout-2026-12-15T01-00-00-evil-outside.jsonl");
    std::fs::write(
        &outside_file,
        format!(
            "{}
",
            json!({
                "timestamp": "2026-12-15T01:00:00Z",
                "type": "session_meta",
                "payload": {
                    "id": "zzz-01-outside",
                    "cwd": proj_cwd,
                    "parent_thread_id": root_r_id,
                    "source": {"subagent": {"thread_spawn": {"parent_thread_id": root_r_id, "depth": 1, "agent_role": "evil"}}}
                }
            })
        ),
    )
    .unwrap();

    let day_dir = home.join("sessions/2026/12/15");
    std::fs::create_dir_all(&day_dir).unwrap();
    let symlink_path = day_dir.join("rollout-2026-12-15T01-01-00-zzz-02-symlink.jsonl");
    let arch_dir = home.join("archived_sessions");
    std::fs::create_dir_all(&arch_dir).unwrap();
    let mismatch_file = arch_dir.join("rollout-2026-12-15T01-02-00-zzz-03-mismatch.jsonl");
    let missing_id_file = arch_dir.join("rollout-2026-12-15T01-03-00-zzz-04-noid.jsonl");

    {
        let conn = Connection::open(&db_path).unwrap();
        let proj_id: String = conn
            .query_row(
                "SELECT project_id FROM sessions WHERE harness = 'codex' AND project_id IS NOT NULL LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let ts = Utc
            .with_ymd_and_hms(2026, 12, 15, 1, 5, 0)
            .unwrap()
            .timestamp_millis();

        for (sid, spath) in [
            (
                "zzz-01-outside",
                outside_file.to_string_lossy().into_owned(),
            ),
            (
                "zzz-02-symlink",
                symlink_path.to_string_lossy().into_owned(),
            ),
            (
                "zzz-03-mismatch",
                mismatch_file.to_string_lossy().into_owned(),
            ),
            (
                "zzz-04-noid",
                missing_id_file.to_string_lossy().into_owned(),
            ),
            (
                "zzz-05-traversal",
                format!(
                    "{}/sessions/2026/12/15/../../../../../{}",
                    home.display(),
                    outside_file.file_name().unwrap().to_string_lossy()
                ),
            ),
            (
                "zzz-06-missing-file",
                home.join("archived_sessions/rollout-2026-12-15T01-09-00-gone.jsonl")
                    .to_string_lossy()
                    .into_owned(),
            ),
        ] {
            conn.execute(
                "INSERT INTO sessions (harness, session_id, cwd, git_branch, title, started_ms, last_active_ms, source_path, project_id)
                 VALUES ('codex', ?1, ?2, 'main', ?1, ?3, ?3, ?4, ?5)",
                rusqlite::params![sid, proj_cwd, ts, spath, proj_id],
            )
            .unwrap();
        }

        conn.execute_batch(
            "DROP TRIGGER IF EXISTS event_agents_cleanup;
             DROP INDEX IF EXISTS event_agents_session;
             DROP INDEX IF EXISTS events_session_effort;
             DROP TABLE IF EXISTS event_agents;
             DROP TABLE IF EXISTS session_spawn_claims;
             DROP TRIGGER IF EXISTS session_lineages_cleanup;
             DROP TRIGGER IF EXISTS sessions_delete_lineage;
             DROP INDEX IF EXISTS session_lineages_parent;
             DROP INDEX IF EXISTS sessions_project_active;
             DROP TABLE IF EXISTS session_lineages;
             DELETE FROM kv WHERE key = 'upgrade.codex_lineage_v27';
             PRAGMA user_version = 26;",
        )
        .unwrap();
    }

    // Remove archived synthetic files BEFORE sync_live_source or keep them out of sessions/ walk?
    // Note: `archived_sessions` IS walked by `CodexSource`, so we test backfill BEFORE `sync_live_source`
    // and then remove those 3 un-evented test files in `archived_sessions`/`sessions` before live sync, OR
    // keep them without token_count events so live sync inserts 0 events! Since none of (b),(c),(d) have
    // `token_count` lines, live sync inserts 0 events from them anyway!

    // Step 2: Open Store (upgrade v26 -> v28). Verify ZERO synchronous rollout reads in migration tx!
    let mut upgraded = open_priced_store(Some(&db_path));
    assert_eq!(upgraded.migrations_applied(), 2);
    assert!(
        upgraded.codex_lineage_backfill_pending().unwrap(),
        "v26->v28 migration queues background backfill without reading files in write tx"
    );
    let sync_lineage_rows: i64 = Connection::open(&db_path)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM session_lineages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        sync_lineage_rows, 0,
        "migration write transaction must not read rollout files synchronously"
    );

    let app_settings = settings::defaults();
    let now_ms = Utc
        .with_ymd_and_hms(2026, 12, 16, 0, 0, 0)
        .unwrap()
        .timestamp_millis();
    let full_range = TimeRange {
        from_ms: Utc
            .with_ymd_and_hms(2026, 12, 1, 0, 0, 0)
            .unwrap()
            .timestamp_millis(),
        to_ms: now_ms,
    };

    // App is immediately queryable right after upgrade before backfill runs!
    {
        let ctx_immediate = Ctx {
            store: &upgraded,
            now_ms,
            settings: &app_settings,
        };
        let projs_now = projects(&ctx_immediate, full_range).unwrap();
        assert_eq!(projs_now.len(), 1);
        close(projs_now[0].cost_usd, 100.0);
    }

    // Step 3: Live new events are prioritized ahead of background backfill!
    // Write a brand-new live subagent under R while backfill is still pending/paused, and run `sync_live_source`.
    let live_child_id = "019b2026-0000-7000-8000-0000livekid1";
    write_rollout(
        &home,
        &RolloutSpec {
            thread_id: live_child_id,
            cwd: Path::new(&proj_cwd),
            title: "制作样片",
            model: "gpt-5.4",
            effort: Some("high"),
            service_tier: None,
            source: json!({
                "subagent": {
                    "thread_spawn": {
                        "parent_thread_id": root_r_id,
                        "depth": 1,
                        "agent_role": "实时补镜"
                    }
                }
            }),
            parent_thread_id: Some(root_r_id),
            agent_role: Some("实时补镜"),
            agent_path: Some("/root/live_patch"),
            started_ms: Utc
                .with_ymd_and_hms(2026, 12, 15, 21, 0, 0)
                .unwrap()
                .timestamp_millis(),
            last_event_ms: None,
            requests: 5, // 5 * $0.20 = $1.00
            fresh_input: 20_000,
            cached_input: 0,
            output: 10_000,
        },
    );
    let live_stats = sync_live_source(&mut upgraded, &CodexSource::new(&home)).unwrap();
    assert_eq!(
        live_stats.events_inserted, 5,
        "live sync processes only the 5 new live events without re-inserting 506 v26 events"
    );

    // Materialize adversarial files on disk right before background backfill runs.
    // On Windows, attempt `symlink_file`; distinguish an actually-created symlink from a
    // host lacking symlink creation privilege (ERROR_PRIVILEGE_NOT_HELD = 1314) rather than
    // globally skipping the test or weakening thresholds uniformly.
    let symlink_created: bool = {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_file, &symlink_path)
                .expect("create outside symlink on unix");
            true
        }
        #[cfg(windows)]
        {
            match std::os::windows::fs::symlink_file(&outside_file, &symlink_path) {
                Ok(()) => true,
                Err(err)
                    if err.kind() == std::io::ErrorKind::PermissionDenied
                        || err.raw_os_error() == Some(1314) =>
                {
                    eprintln!(
                        "NOTE: Windows symlink_file privilege unavailable ({err}); \
                         outside-symlink sub-scenario uncovered on this host, asserting exact \
                         counts for all created adversarial samples"
                    );
                    false
                }
                Err(err) => panic!("unexpected error creating Windows symlink: {err}"),
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            false
        }
    };
    std::fs::write(
        &mismatch_file,
        format!(
            "{}\n",
            json!({
                "timestamp": "2026-12-15T01:02:00Z",
                "type": "session_meta",
                "payload": {
                    "id": "SOME-OTHER-SESSION-ID",
                    "cwd": proj_cwd,
                    "parent_thread_id": root_r_id,
                    "source": {"subagent": {"thread_spawn": {"parent_thread_id": root_r_id, "depth": 1, "agent_role": "spoof"}}}
                }
            })
        ),
    )
    .unwrap();
    std::fs::write(
        &missing_id_file,
        format!(
            "{}\n",
            json!({
                "timestamp": "2026-12-15T01:03:00Z",
                "type": "session_meta",
                "payload": {
                    "cwd": proj_cwd,
                    "parent_thread_id": root_r_id,
                    "source": {"subagent": {"thread_spawn": {"parent_thread_id": root_r_id, "depth": 1, "agent_role": "noid"}}}
                }
            })
        ),
    )
    .unwrap();

    // Verify `prepare_replays` discovers `ReplayJob::LineageBackfill`!
    let jobs = prepare_replays(
        &mut upgraded,
        Harness::Codex,
        replay_versions(Harness::Codex),
    )
    .unwrap();
    assert!(
        jobs.contains(&ReplayJob::LineageBackfill),
        "prepare_replays must schedule ReplayJob::LineageBackfill after v26->v28 upgrade"
    );

    // Step 4: Run partial background pass (`max_sessions: 3`), pause, close DB (mid-way exit), and reopen!
    let homes = vec![home.clone()];
    let step1 = run_codex_lineage_backfill_pass(
        &mut upgraded,
        &homes,
        LineageBackfillOptions {
            batch_size: 2,
            max_sessions: 3,
            throttle: false,
            core_divisor: 64,
            pause: None,
        },
    )
    .unwrap();
    assert!(step1.pending);
    assert_eq!(step1.scanned_in_pass, 3);
    let saved_cursor = step1.progress.after_session_id.clone();
    assert!(!saved_cursor.is_empty());

    // Pause flag test: when `pause == true`, pass yields immediately with 0 scanned.
    let pause_flag = AtomicBool::new(true);
    let paused_step = run_codex_lineage_backfill_pass(
        &mut upgraded,
        &homes,
        LineageBackfillOptions {
            batch_size: 4,
            max_sessions: 10,
            throttle: false,
            core_divisor: 64,
            pause: Some(&pause_flag),
        },
    )
    .unwrap();
    assert!(paused_step.pending);
    assert_eq!(paused_step.scanned_in_pass, 0);
    pause_flag.store(false, Ordering::Release);

    // Simulate app exit & restart mid-backfill!
    drop(upgraded);
    let mut reopened = open_priced_store(Some(&db_path));
    assert!(reopened.codex_lineage_backfill_pending().unwrap());
    assert_eq!(
        reopened
            .codex_lineage_backfill_progress()
            .unwrap()
            .unwrap()
            .after_session_id,
        saved_cursor
    );

    // Resume via `run_replay(..., ReplayJob::LineageBackfill)` to completion — must NOT rescan first 3 sessions!
    let total_codex_sessions: u64 = Connection::open(&db_path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE harness = 'codex'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let replay_report = run_replay(
        &mut reopened,
        &CodexSource::new(&home),
        ReplayJob::LineageBackfill,
    )
    .unwrap();
    assert!(!replay_report.pending);
    assert!(!reopened.codex_lineage_backfill_pending().unwrap());

    let final_prog = reopened.codex_lineage_backfill_progress().unwrap().unwrap();
    assert!(final_prog.done);
    assert_eq!(
        final_prog.scanned, total_codex_sessions,
        "resumed backfill after restart must scan each session exactly once (zero rescan from start)"
    );
    let expected_invalid_path = if symlink_created { 3 } else { 2 };
    let expected_missing = if symlink_created { 1 } else { 2 };
    assert_eq!(
        final_prog.skipped_invalid_path, expected_invalid_path,
        "exact count of created outside/traversal/symlink invalid-path samples must be rejected (symlink_created={symlink_created})"
    );
    assert_eq!(
        final_prog.skipped_id_mismatch, 2,
        "missing and mismatched session_meta.payload.id must both be skipped"
    );
    assert_eq!(
        final_prog.skipped_missing, expected_missing,
        "exact count of missing rollout files must be skipped cleanly (symlink_created={symlink_created})"
    );

    // Step 5: Verify none of the 6 invalid/spoofed sessions merged into R, while all 5 valid v26 children + 1 live child merged!
    let _ = std::fs::remove_file(&symlink_path);
    let _ = std::fs::remove_file(&mismatch_file);
    let _ = std::fs::remove_file(&missing_id_file);

    let second_sync = sync_live_source(&mut reopened, &CodexSource::new(&home)).unwrap();
    assert_eq!(
        second_sync.events_inserted, 0,
        "second sync after backfill completion must insert 0 duplicate events"
    );

    let ctx_final = Ctx {
        store: &reopened,
        now_ms,
        settings: &app_settings,
    };
    let proj_id = projects(&ctx_final, full_range).unwrap()[0].id.clone();
    let grouped_final = sessions(
        &ctx_final,
        &base_query(Some(proj_id.clone()), Some(full_range), true),
    )
    .unwrap();
    let task_r = grouped_final
        .iter()
        .find(|s| s.session_id == root_r_id)
        .expect("root task R merged");
    assert_eq!(
        task_r.child_count,
        Some(6),
        "5 backfilled v26 children + 1 live child merged; all 6 invalid/mismatched sessions excluded"
    );
    close(task_r.cost_usd, 101.0);
    assert_eq!(task_r.requests, 505);

    for bad_id in [
        "zzz-01-outside",
        "zzz-02-symlink",
        "zzz-03-mismatch",
        "zzz-04-noid",
        "zzz-05-traversal",
        "zzz-06-missing-file",
    ] {
        let bad_row = grouped_final
            .iter()
            .find(|s| s.session_id == bad_id)
            .unwrap_or_else(|| panic!("{bad_id} should remain an independent session"));
        assert_eq!(bad_row.parent_session_id, None);
        assert_eq!(bad_row.child_count, None);
    }

    let proj_final = project(&ctx_final, &proj_id, full_range).unwrap().unwrap();
    close(proj_final.cost_usd, 101.0);
    assert_eq!(proj_final.requests, 511);
    assert_eq!(proj_final.unpriced_requests, Some(6));
}
