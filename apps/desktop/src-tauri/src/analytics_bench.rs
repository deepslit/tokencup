use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{Datelike, Local};
use serde_json::{json, Value};
use tauri::test::{mock_builder, mock_context, noop_assets};
use tauri::{Manager, WebviewWindowBuilder};

use crate::contract_tests::{invoke, invoke_body};
use crate::{command_handler, state::AppState};

const DAY: i64 = 86_400_000;
const DRAWS: usize = 25;

#[test]
#[ignore = "requires a disposable local SQLite backup under .dev"]
fn benchmark_backup() {
    let db = PathBuf::from(std::env::var_os("TOKENCUP_B59_BACKUP").expect("backup path"));
    assert!(db.is_file());
    {
        let mut store = tokencup_store::Store::open(&db).expect("migrate disposable backup");
        let mut batches = 0;
        let start = Instant::now();
        while !store.request_index_ready().unwrap() {
            store.backfill_request_index().unwrap();
            batches += 1;
        }
        println!(
            "Request index backfill: {batches} batches, {:.3} ms total",
            start.elapsed().as_secs_f64() * 1_000.0
        );
    }
    let state = AppState::open_replay(db).expect("open disposable backup");
    let all = state
        .writer
        .lock()
        .unwrap()
        .event_count_by_harness()
        .unwrap();
    println!("Retained requests: {}", all.values().sum::<u64>());
    let app = mock_builder()
        .manage(state)
        .invoke_handler(command_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let state = app.state::<AppState>();
    let now = Local::now();
    let to = now.timestamp_millis() + 1;
    let today = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_local_timezone(Local)
        .earliest()
        .unwrap()
        .timestamp_millis();
    for (name, from) in [
        ("today", today),
        ("7d", to - 7 * DAY),
        ("30d", to - 30 * DAY),
        ("365d", to - 365 * DAY),
    ] {
        let range = json!({"fromMs": from, "toMs": to});
        let requests = json!({"query": {"range": range, "limit": 100, "offset": 0}});
        let breakdown = json!({"range": range, "by": "model"});
        let series_args = json!({"range": range});
        let page = invoke(&window, "get_requests", requests.clone()).expect("request count");
        let log = page["total"].as_u64().unwrap();
        let series = invoke(&window, "get_series", series_args.clone()).expect("series count");
        let overview =
            invoke(&window, "get_overview", series_args.clone()).expect("overview count");
        println!(
            "{name} request counts (log / series / overview): {log} / {} / {}",
            series["totals"]["requests"], overview["requests"]
        );
        let measure = |label: &str, command, args: Value| {
            let measure = |cold| {
                let mut times: Vec<Duration> = (0..DRAWS)
                    .map(|_| {
                        if cold {
                            state.analytics.invalidate();
                        }
                        let payload = args.clone();
                        let start = Instant::now();
                        let response = invoke_body(&window, command, payload);
                        let elapsed = start.elapsed();
                        assert!(response.is_ok(), "{command} failed");
                        elapsed
                    })
                    .collect();
                times.sort_unstable();
                (
                    times[DRAWS / 2].as_secs_f64() * 1_000.0,
                    times[(DRAWS * 95).div_ceil(100) - 1].as_secs_f64() * 1_000.0,
                )
            };
            let (cold50, cold95) = measure(true);
            let (warm50, warm95) = measure(false);
            println!(
                "{name} {label}: {cold50:.3}/{cold95:.3} cold, {warm50:.3}/{warm95:.3} cached ms"
            );
        };
        measure("requests", "get_requests", requests.clone());
        measure("breakdown model", "get_breakdown", breakdown);
        for by in ["harness", "project"] {
            measure(by, "get_breakdown", json!({"range": range, "by": by}));
        }
        measure("series", "get_series", series_args);
        measure(
            "series grouped model",
            "get_series",
            json!({"range": range, "groupBy": "model"}),
        );
        if let Some(first) = page["rows"].as_array().and_then(|rows| rows.first()) {
            let scope = json!({"model": first["model"]});
            let mut filtered_requests = requests.clone();
            filtered_requests["scope"] = scope.clone();
            measure("filtered requests", "get_requests", filtered_requests);
            measure(
                "filtered breakdown",
                "get_breakdown",
                json!({"range": range, "by": "model", "scope": scope}),
            );
            measure(
                "filtered series",
                "get_series",
                json!({"range": range, "scope": scope}),
            );
            measure(
                "filtered grouped model",
                "get_series",
                json!({"range": range, "groupBy": "model", "scope": scope}),
            );
            for command in [
                "get_overview",
                "get_projects",
                "get_model_stats",
                "get_rhythm",
            ] {
                measure(command, command, json!({"range": range, "scope": scope}));
            }
            if first["projectId"].is_string() {
                measure(
                    "get_project",
                    "get_project",
                    json!({"id": first["projectId"], "range": range, "scope": scope}),
                );
            }
            measure(
                "get_sessions",
                "get_sessions",
                json!({"query": {"range": range, "limit": 100, "offset": 0}, "scope": scope}),
            );
            measure(
                "get_heatmap",
                "get_heatmap",
                json!({"year": now.year(), "scope": scope}),
            );
            measure(
                "get_recap",
                "get_recap",
                json!({"range": range, "period": "month", "scope": scope}),
            );
        }
        for sort in ["oldest", "cost_desc", "tokens_desc", "latency_desc"] {
            let mut args = requests.clone();
            args["query"]["sort"] = json!(sort);
            measure(sort, "get_requests", args);
        }
        if let Some(first) = page["rows"].as_array().and_then(|rows| rows.first()) {
            for field in ["harness", "model", "projectId", "sessionId"] {
                let mut args = requests.clone();
                args["query"][field] = first[field].clone();
                args["query"]["sort"] = json!("tokens_desc");
                measure(field, "get_requests", args);
            }
        }
        for status in ["ok", "error"] {
            let mut args = requests.clone();
            args["query"]["status"] = json!(status);
            args["query"]["sort"] = json!("tokens_desc");
            measure(status, "get_requests", args);
        }
    }
}
