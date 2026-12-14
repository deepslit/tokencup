//! Headless IPC benchmark. The input directory must contain a disposable
//! SQLite backup named baseline.db. The source database is never opened here.

use std::hint::black_box;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use chrono::{Datelike, Local};
use serde_json::{json, Value};
use tauri::ipc::InvokeResponseBody;
use tauri::test::{mock_builder, mock_context, noop_assets};
use tauri::{Manager, WebviewWindowBuilder};
use tokencup_model::{Harness, TokenCounts, UsageEvent, UsageSink};

use super::invoke_body;
use crate::{command_handler, state::AppState};

const DRAW: usize = 21;
const DAY: i64 = 86_400_000;

#[test]
#[ignore = "uses a private SQLite backup and writes only inside its benchmark directory"]
fn heavy_read_backup() {
    let root = PathBuf::from(std::env::var_os("TOKENCUP_B55_BENCH_DIR").expect("backup directory"));
    let phase = std::env::var("TOKENCUP_B55_PHASE").expect("before or after");
    assert!(matches!(phase.as_str(), "before" | "after"));
    assert!(root.join("baseline.db").is_file());
    let db = root.join(format!("{phase}.db"));
    assert!(db.is_file());
    let (state, _workers, _) = AppState::open(db).unwrap();
    let end = {
        let store = state.writer.lock().unwrap();
        let manual = store
            .kv_get::<serde_json::Map<String, Value>>(tokencup_quota::providers::MANUAL_KEY)
            .unwrap()
            .unwrap_or_default();
        assert!(
            manual.is_empty(),
            "the benchmark does not read system keychain entries"
        );
        store.last_event_ms().unwrap().unwrap() + 1
    };
    let app = mock_builder()
        .manage(state)
        .invoke_handler(command_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let call =
        |cmd, args| invoke_body(&window, cmd, args).unwrap_or_else(|_| panic!("{cmd} failed"));
    let span = |from, to| json!({"range": {"fromMs": from, "toMs": to}});
    let range = |days| span(end - days * DAY, end);
    let session =
        |offset| json!({"query": {"range": range(30)["range"], "limit": 50, "offset": offset}});
    let mut cases = vec![
        ("overview 30d", "get_overview", range(30)),
        ("overview 1d", "get_overview", range(1)),
        ("projects 7d", "get_projects", range(7)),
        ("projects 90d", "get_projects", range(90)),
        ("projects 365d", "get_projects", range(365)),
        ("sessions 50", "get_sessions", session(0)),
        ("sessions next 50", "get_sessions", session(50)),
        ("models 30d", "get_model_stats", range(30)),
        (
            "models previous 7d",
            "get_model_stats",
            span(end - 14 * DAY, end - 7 * DAY),
        ),
        ("models 1d", "get_model_stats", range(1)),
        ("quotas", "get_quotas", json!({})),
        ("providers", "get_providers", json!({})),
        ("subscription ROI", "get_subscription_roi", range(30)),
        (
            "subscription history",
            "get_subscription_history",
            json!({"cycles": 6}),
        ),
        (
            "recap 30d",
            "get_recap",
            json!({"range": range(30)["range"], "period": "month"}),
        ),
        (
            "recap 365d",
            "get_recap",
            json!({"range": range(365)["range"], "period": "year"}),
        ),
        ("rhythm 30d", "get_rhythm", range(30)),
        (
            "heatmap",
            "get_heatmap",
            json!({"year": Local::now().year()}),
        ),
        ("detected plans", "get_detected_plans", json!({})),
        ("settings", "get_settings", json!({})),
        ("sync status", "get_sync_status", json!({})),
        ("history sources", "get_history_sources", json!({})),
        ("project rules", "get_project_rules", json!({})),
        ("project suggestions", "get_project_suggestions", json!({})),
        ("devices", "get_devices", json!({})),
        ("live", "get_live", json!({})),
        ("live sessions", "get_live_sessions", json!({})),
        ("resources", "get_resources", json!({})),
    ];
    let projects = call("get_projects", range(365))
        .deserialize::<Value>()
        .unwrap();
    if let Some(id) = projects[0]["id"].as_str() {
        cases.push((
            "project 365d",
            "get_project",
            json!({"id": id, "range": range(365)["range"]}),
        ));
    }
    let oracle = root.join("before-responses.json");
    let expected: Option<Vec<Value>> = (phase == "after")
        .then(|| serde_json::from_slice(&std::fs::read(&oracle).unwrap()).unwrap());
    let mut actual = Vec::new();
    for (index, (label, cmd, args)) in cases.iter().enumerate() {
        let result = sample(label, "idle  ", || call(cmd, args.clone()));
        if matches!(
            *cmd,
            "get_projects"
                | "get_project"
                | "get_sessions"
                | "get_model_stats"
                | "get_recap"
                | "get_rhythm"
                | "get_providers"
        ) {
            if let Some(expected) = &expected {
                compare(&expected[index], &result, label);
            }
            actual.push(result);
        } else {
            actual.push(Value::Null);
        }
    }
    if phase == "before" {
        std::fs::write(oracle, serde_json::to_vec(&actual).unwrap()).unwrap();
    }

    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        let (started, ready) = mpsc::channel();
        let state = app.state::<AppState>();
        let stop_ref = &stop;
        let worker = scope.spawn(move || {
            let mut ingest = Vec::new();
            let mut batch = 0;
            loop {
                let events = (0..1_000)
                    .map(|ordinal| UsageEvent {
                        id: format!("b55-{batch}-{ordinal}"),
                        harness: Harness::Codex,
                        session_id: format!("b55-{batch}-{}", ordinal / 25),
                        cwd: None,
                        project_id: None,
                        git_branch: None,
                        model: "gpt-5.4".into(),
                        ts_ms: end + DAY + batch * 3_600_000 + ordinal * 1_000,
                        tokens: TokenCounts {
                            input: 150,
                            output: 120,
                            ..TokenCounts::default()
                        },
                        cost_usd: None,
                        latency_ms: Some(1_500 + ordinal),
                        ttft_ms: Some(250),
                        timing_estimated: true,
                        tool_calls: 0,
                        tool_names: Vec::new(),
                        is_error: false,
                        capture: Default::default(),
                        is_subagent: false,
                    })
                    .collect();
                let start = Instant::now();
                assert_eq!(
                    state.writer.lock().unwrap().insert_events(events).unwrap(),
                    1_000
                );
                ingest.push(ms(start.elapsed()));
                if batch == 0 {
                    started.send(()).unwrap();
                }
                batch += 1;
                if stop_ref.load(Ordering::Relaxed) && batch >= 8 {
                    break;
                }
            }
            ingest.sort_unstable_by(f64::total_cmp);
            println!(
                "ingest/1k ({} batches) p50 {:.2} p95 {:.2}",
                ingest.len(),
                ingest[ingest.len() / 2],
                percentile(&ingest)
            );
        });
        ready.recv().unwrap();
        let measured = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for (label, cmd, args) in cases {
                sample(label, "writer", || call(cmd, args.clone()));
            }
        }));
        stop.store(true, Ordering::Relaxed);
        worker.join().unwrap();
        measured.unwrap();
    });
}

fn sample(label: &str, state: &str, mut call: impl FnMut() -> InvokeResponseBody) -> Value {
    let mut measured = || {
        let start = Instant::now();
        let body = call();
        let encoded = ms(start.elapsed());
        let value = body.deserialize::<Value>().unwrap();
        (value, encoded, ms(start.elapsed()))
    };
    let (first, encoded_first, cold) = measured();
    let mut samples = Vec::with_capacity(DRAW);
    let mut encoded_samples = Vec::with_capacity(DRAW);
    for _ in 0..DRAW {
        let (value, encoded, decoded) = measured();
        black_box(value);
        encoded_samples.push(encoded);
        samples.push(decoded);
    }
    samples.sort_unstable_by(f64::total_cmp);
    encoded_samples.sort_unstable_by(f64::total_cmp);
    println!(
        "{label:25} {state} {cold:7.2} {:7.2} {:7.2} | {encoded_first:7.2} {:7.2} {:7.2}",
        samples[DRAW / 2],
        percentile(&samples),
        encoded_samples[DRAW / 2],
        percentile(&encoded_samples),
    );
    first
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

fn percentile(samples: &[f64]) -> f64 {
    samples[(95 * samples.len()).div_ceil(100) - 1]
}

fn compare(left: &Value, right: &Value, path: &str) {
    match (left, right) {
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(a.len(), b.len(), "{path} length");
            for (index, (x, y)) in a.iter().zip(b).enumerate() {
                compare(x, y, &format!("{path}[{index}]"));
            }
        }
        (Value::Object(a), Value::Object(b)) => {
            assert_eq!(a.len(), b.len(), "{path} object size");
            for (key, x) in a {
                compare(
                    x,
                    b.get(key).expect("same output fields"),
                    &format!("{path}.{key}"),
                );
            }
        }
        (Value::Number(a), Value::Number(b)) if a.is_f64() || b.is_f64() => {
            assert!(
                (a.as_f64().unwrap() - b.as_f64().unwrap()).abs() <= 1e-6,
                "{path} differs"
            );
        }
        _ => assert!(left == right, "{path} differs"),
    }
}

#[test]
fn heavy_year_read_budget() {
    use tokencup_model::{QuotaSink, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind};
    const HOUR: i64 = 3_600_000;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("year.db");
    let now = crate::state::now_ms();
    let start = now - 4 * DAY;
    let from = now - 365 * DAY;
    {
        let mut writer = tokencup_store::Store::open(&db).unwrap();
        let project = |i: i64| {
            dir.path()
                .join(format!("project-{i}"))
                .to_string_lossy()
                .into_owned()
        };
        for i in 0..300 {
            writer.split_project(&project(i)).unwrap();
        }
        for i in 0..1000_i64 {
            writer
                .upsert_session(tokencup_model::SessionMeta {
                    harness: Harness::Codex,
                    session_id: format!("session-{i}"),
                    cwd: Some(project(i % 300)),
                    project_id: None,
                    git_branch: None,
                    title: Some(format!("Session {i}")),
                    started_ms: from + i * 365 * DAY / 1000,
                    last_active_ms: from + (i * 80 + 79) * 365 * DAY / 80_000,
                    source_path: None,
                })
                .unwrap();
        }
        for batch in 0..20 {
            let events = (batch * 4000..(batch + 1) * 4000)
                .map(|i| UsageEvent {
                    id: format!("event-{i}"),
                    harness: Harness::Codex,
                    session_id: format!("session-{}", i / 80),
                    cwd: Some(project(i / 80 % 300)),
                    project_id: None,
                    git_branch: None,
                    model: "gpt-5.4".into(),
                    ts_ms: from + i * 365 * DAY / 80_000,
                    tokens: TokenCounts {
                        input: 1000,
                        output: 100,
                        ..Default::default()
                    },
                    cost_usd: Some(0.01),
                    latency_ms: Some(1500),
                    ttft_ms: Some(250),
                    timing_estimated: false,
                    tool_calls: 0,
                    tool_names: vec![],
                    is_error: false,
                    capture: Default::default(),
                    is_subagent: false,
                })
                .collect();
            assert_eq!(writer.insert_events(events).unwrap(), 4000);
        }
        let mut prefs = tokencup_insights::settings::load(&writer).unwrap();
        prefs.subscriptions.push(tokencup_model::Subscription {
            id: "fixture-subscription".into(),
            label: "Fixture".into(),
            harnesses: vec![Harness::Codex],
            model_prefixes: vec![],
            monthly_usd: 20.0,
            billing_day: 1,
            since_ms: None,
            billing_source: None,
        });
        tokencup_insights::settings::save(&mut writer, &prefs).unwrap();
        for slot in 0..=16 {
            let at = start + slot * 6 * HOUR;
            writer
                .record_quota(QuotaSnapshot {
                    harness: Harness::Codex,
                    account_key: "default".into(),
                    account_label: None,
                    vendor: None,
                    provider_id: None,
                    plan: Some("plus".into()),
                    source: QuotaSource::Api,
                    fetched_ms: at,
                    windows: vec![QuotaWindow {
                        kind: QuotaWindowKind::Weekly,
                        label: "Weekly".into(),
                        used_percent: slot as f64 * 4.0,
                        resets_at_ms: Some(start + 7 * 24 * HOUR),
                        window_minutes: Some(10_080),
                        scope: None,
                    }],
                    credits_usd: None,
                    error: None,
                })
                .unwrap();
        }
        let ctx = tokencup_insights::Ctx {
            store: &writer,
            settings: &prefs,
            now_ms: now,
        };
        while tokencup_insights::quota_share::advance(&ctx, 32)
            .unwrap()
            .remaining
        {}
    }

    let (state, _workers, _) = AppState::open(db).unwrap();
    let app = mock_builder()
        .manage(state)
        .invoke_handler(command_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();

    let range = json!({"fromMs":from,"toMs":now+1});
    for (cmd, args) in [
        (
            "get_sessions",
            json!({"query":{"range":range,"limit":60,"offset":0}}),
        ),
        (
            "get_quota_shares",
            json!({"range":range,"group":"session","scope":{"subscription":"fixture-subscription"}}),
        ),
        ("get_projects", json!({"range":range})),
        ("get_model_stats", json!({"range":range})),
        ("get_quotas", json!({})),
    ] {
        let call = || invoke_body(&window, cmd, args.clone()).unwrap();
        let start = Instant::now();
        let cold = call();
        let first = start.elapsed();
        let mut times = [Duration::ZERO; 20];
        let mut last = None;
        for time in &mut times {
            let start = Instant::now();
            let body = call();
            *time = start.elapsed();
            last = Some(body);
        }
        times.sort_unstable();
        println!("{cmd}: first {first:?}, warm p95 {:?}", times[18]);
        let result = last.unwrap().deserialize::<Value>().unwrap();
        match cmd {
            "get_sessions" => {
                assert_eq!(result.as_array().unwrap().len(), 60);
                assert_eq!(result[0]["sessionId"], "session-999");
                assert_eq!(result[0]["requests"], 80);
            }
            "get_projects" => {
                let rows = result.as_array().unwrap();
                assert_eq!(rows.len(), 300);
                assert_eq!(
                    rows.iter()
                        .map(|r| r["requests"].as_u64().unwrap())
                        .sum::<u64>(),
                    80_000
                );
            }
            "get_model_stats" => assert_eq!(result[0]["requests"], 80_000),
            "get_quota_shares" => {
                assert_eq!(result["pools"][0]["usedPercentNow"], 64.0);
                assert!(!result["rows"].as_array().unwrap().is_empty());
            }
            "get_quotas" => {
                assert_eq!(result.as_array().unwrap().len(), 1);
                assert_eq!(result[0]["snapshot"]["windows"][0]["usedPercent"], 64.0);
                continue;
            }
            _ => unreachable!(),
        }
        assert_eq!(cold.deserialize::<Value>().unwrap(), result);
    }
}
