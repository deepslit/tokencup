use std::thread;

use chrono::{Datelike, Local};
use serde_json::{json, Value};
use tauri::ipc::{CallbackFn, InvokeBody, InvokeResponseBody};
use tauri::test::{
    get_ipc_response, mock_builder, mock_context, noop_assets, MockRuntime, INVOKE_KEY,
};
use tauri::webview::InvokeRequest;
use tauri::{Listener, WebviewWindowBuilder};
use tokencup_model::{
    Harness, LiveSession, QuotaSink, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind,
    ResourceSnapshot, TokenCounts, UsageEvent, UsageSink,
};
use tokencup_store::ProjectIdentitySink;

use crate::state::{now_ms, read_ctx, AppState, QUOTA_SHARES_UPDATED, QUOTA_UPDATED};
use crate::{command_handler, quota, sync};

#[test]
fn provider_commands_follow_network_rule_and_keep_credentials_out_of_ipc_and_kv() {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use reqwest::header::{HeaderMap, AUTHORIZATION};
    use reqwest::Method;
    use tauri::Manager;
    use tokencup_quota::providers::{
        FetchMode, ProviderSources, QuotaHttp, Secret, SecretResult, SecretStore, MANUAL_KEY,
        STATE_KEY,
    };
    use tokencup_quota::HttpError;

    #[derive(Clone, Default)]
    struct Secrets(Arc<Mutex<BTreeMap<String, Secret>>>);

    impl SecretStore for Secrets {
        fn get(&self, id: &str) -> SecretResult<Option<Secret>> {
            Ok(self.0.lock().unwrap().get(id).cloned())
        }
        fn set(&self, id: &str, key: &str) -> SecretResult<()> {
            self.0
                .lock()
                .unwrap()
                .insert(id.into(), Secret::new(key.into()));
            Ok(())
        }
        fn delete(&self, id: &str) -> SecretResult<()> {
            self.0.lock().unwrap().remove(id);
            Ok(())
        }
    }

    #[derive(Clone, Default)]
    struct Http(Arc<AtomicUsize>, Arc<AtomicBool>);

    impl QuotaHttp for Http {
        fn request(&self, method: Method, _: &str, headers: HeaderMap) -> Result<Value, String> {
            assert_eq!(method, Method::GET);
            assert!(headers[AUTHORIZATION].is_sensitive());
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(json!({"user_level_name":"Fixture plan","usages":{"limit_5h":{"used_ratio":0.42}}}))
        }

        fn request_with_retry(
            &self,
            method: Method,
            endpoint: &str,
            headers: HeaderMap,
        ) -> Result<Value, HttpError> {
            let response = self.request(method, endpoint, headers)?;
            if self.1.load(Ordering::Relaxed) {
                return Err(HttpError {
                    message: "rate limited, try later".into(),
                    retry_after: Some(std::time::Duration::from_secs(120)),
                });
            }
            Ok(response)
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("provider-contract.db");
    let (mut state, workers, _) = AppState::open(db.clone()).unwrap();
    let secrets = Secrets::default();
    let http = Http::default();
    let mut sources = ProviderSources::default();
    let settings = temp.path().join("settings.json");
    let original = include_bytes!("../../../../fixtures/switch/claude-settings.json");
    std::fs::write(&settings, original).unwrap();
    let cc_switch_db = temp.path().join("cc-switch.db");
    let cc_switch_fixture = include_bytes!("../../../../fixtures/switch/cc-switch.db.fixture");
    std::fs::write(&cc_switch_db, cc_switch_fixture).unwrap();
    sources.claude_settings.push(settings.clone());
    sources.cc_switch_db = Some(cc_switch_db.clone());
    state.providers = crate::providers::ProviderRuntime::for_test(secrets.clone(), http.clone())
        .with_test_sources(sources);
    let app = mock_builder()
        .manage(state)
        .invoke_handler(command_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let call = |command, args| invoke(&window, command, args).unwrap();
    let key = "synthetic-value";
    let saved = call(
        "save_provider",
        json!({"provider": {
            "name":"Fixture", "baseUrl":"https://api.kimi.com/coding/v1", "apiKey":key
        }}),
    );
    let id = saved["id"].as_str().unwrap();
    assert_eq!(saved["origin"], "manual");
    assert_eq!(saved["hasKey"], true);
    // Domestic platform: polled automatically (docs/design/PROVIDERS.md, "Network rule").
    assert_eq!(saved["quotaEnabled"], true);
    assert_eq!(saved["kind"], "kimi");
    assert_eq!(saved["accountKey"].as_str().unwrap().len(), 16);
    assert!(saved.get("apiKey").is_none());
    assert!(!saved.to_string().contains(key));
    let fixture_entry = |configs: Value| {
        configs
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(fixture_entry(call("get_providers", json!({}))), saved);
    let state = app.state::<AppState>();
    let (events, received) = std::sync::mpsc::channel();
    for name in [QUOTA_UPDATED, QUOTA_SHARES_UPDATED] {
        let events = events.clone();
        app.listen(name, move |event| {
            events.send((name, event.payload().to_owned())).unwrap()
        });
    }
    crate::providers::poll(app.handle(), &state).unwrap();
    assert_eq!(http.0.load(Ordering::Relaxed), 1);
    assert_eq!(
        received.try_recv().unwrap(),
        ("quota://updated", "null".into())
    );
    assert!(received.try_recv().is_err());
    assert_eq!(QUOTA_SHARES_UPDATED, "quota-shares://updated");
    assert_eq!(
        call(
            "get_quota_shares",
            json!({"range":{"fromMs":0,"toMs":now_ms()+1},"group":"total"})
        ),
        json!({"pools":[], "rows":[]})
    );
    let quota = call("get_quotas", json!({}));
    assert_eq!(quota[0]["snapshot"]["vendor"], "kimi");
    assert_eq!(quota[0]["snapshot"]["providerId"], id);
    assert_eq!(quota[0]["snapshot"]["windows"][0]["usedPercent"], 42.0);

    // The user's switch wins: off stops polling, an explicit Sync turns it back on.
    let disabled = call("set_provider_quota", json!({"id":id,"enabled":false}));
    assert_eq!(disabled["quotaEnabled"], false);
    crate::providers::poll(app.handle(), &state).unwrap();
    assert_eq!(http.0.load(Ordering::Relaxed), 1);
    let synced = std::thread::scope(|scope| {
        let handle = app.handle().clone();
        let db = db.clone();
        let requests = workers.quota;
        scope.spawn(move || {
            for request in requests {
                if let quota::Request::SyncProviders(ids, reply) = request {
                    let reader = tokencup_store::Store::open_read_only(&db).unwrap();
                    let result = quota::Scheduler::default().refresh(
                        &handle,
                        &handle.state::<AppState>(),
                        &reader,
                        tokencup_quota::providers::FetchMode::Sync(ids.as_deref()),
                    );
                    reply.send(result).unwrap();
                    break;
                }
            }
        });
        fixture_entry(call("sync_providers", json!({"ids":[id]})))
    });
    assert_eq!(synced["quotaEnabled"], true);
    assert!(synced["lastSyncMs"].is_number());
    assert_eq!(http.0.load(Ordering::Relaxed), 2);
    crate::providers::poll(app.handle(), &state).unwrap();
    assert_eq!(http.0.load(Ordering::Relaxed), 3);
    call("set_provider_quota", json!({"id":id,"enabled":false}));

    // Overseas platform: never contacted until the user syncs or switches it on.
    let overseas = call(
        "save_provider",
        json!({"provider": {"name":"Overseas", "baseUrl":"https://api.z.ai/api/anthropic", "apiKey":key}}),
    );
    assert_eq!(overseas["kind"], "zhipu_en");
    assert_eq!(overseas["quotaEnabled"], false);
    crate::providers::poll(app.handle(), &state).unwrap();
    assert_eq!(http.0.load(Ordering::Relaxed), 3);
    let on = call(
        "set_provider_quota",
        json!({"id":overseas["id"],"enabled":true}),
    );
    assert_eq!(on["quotaEnabled"], true);
    call("delete_provider", json!({"id":overseas["id"]}));
    let reader = tokencup_store::Store::open_read_only(&db).unwrap();
    // A manual refresh during the cooldown returns the saved windows and a countdown.
    call("set_provider_quota", json!({"id":id,"enabled":true}));
    http.1.store(true, Ordering::Relaxed);
    let mut scheduler = quota::Scheduler::default();
    scheduler
        .refresh(app.handle(), &state, &reader, FetchMode::Refresh)
        .unwrap();
    let limited = scheduler.views(&state).unwrap().remove(0);
    assert_eq!(limited.snapshot.windows[0].used_percent, 42.0);
    assert!(limited
        .last_error
        .as_deref()
        .unwrap()
        .starts_with("rate limited, try in "));
    let saved_quota = call("get_quotas", json!({}));
    assert_eq!(
        saved_quota[0]["lastAttemptMs"].as_i64(),
        limited.last_attempt_ms
    );
    assert!(saved_quota[0]["lastError"].is_string());
    let sync = scheduler
        .refresh(
            app.handle(),
            &state,
            &reader,
            FetchMode::Sync(Some(&[id.into()])),
        )
        .unwrap();
    assert!(sync
        .iter()
        .find(|config| config.id == id)
        .unwrap()
        .last_error
        .as_deref()
        .unwrap()
        .starts_with("rate limited, try in "));
    scheduler
        .refresh(app.handle(), &state, &reader, FetchMode::Refresh)
        .unwrap();
    assert_eq!(http.0.load(Ordering::Relaxed), 4);
    let still_limited = scheduler.views(&state).unwrap().remove(0);
    assert_eq!(still_limited.snapshot, limited.snapshot);
    assert_eq!(still_limited.last_attempt_ms, limited.last_attempt_ms);
    for entry in [MANUAL_KEY, STATE_KEY] {
        assert!(!reader
            .kv_get::<Value>(entry)
            .unwrap()
            .unwrap()
            .to_string()
            .contains(key));
    }
    assert_eq!(call("delete_provider", json!({"id":id})), Value::Null);
    let entries = call("get_providers", json!({}));
    assert_eq!(
        entries
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["kind"] == "official_login")
            .count(),
        3
    );
    assert!(secrets.get(id).unwrap().is_none());
    assert_eq!(reader.kv_get::<Value>(STATE_KEY).unwrap(), Some(json!({})));

    assert!(entries
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| { entry["switchable"] == false && entry["switchBlocked"].is_null() }));
    assert_eq!(std::fs::read(&settings).unwrap(), original);
    assert_eq!(std::fs::read(&cc_switch_db).unwrap(), cc_switch_fixture);
}

pub(crate) fn invoke(
    window: &tauri::WebviewWindow<MockRuntime>,
    cmd: &str,
    args: Value,
) -> Result<Value, Value> {
    invoke_body(window, cmd, args).map(|body| body.deserialize::<Value>().unwrap())
}

pub(crate) fn invoke_body(
    window: &tauri::WebviewWindow<MockRuntime>,
    cmd: &str,
    args: Value,
) -> Result<InvokeResponseBody, Value> {
    get_ipc_response(
        window,
        InvokeRequest {
            cmd: cmd.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: if cfg!(windows) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .unwrap(),
            body: InvokeBody::Json(args),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
}

#[path = "heavy_read_bench.rs"]
mod heavy_read_bench;

#[test]
fn analytics_commands_use_contract_json_and_cache_multiple_ranges() {
    use tauri::Manager;

    let dir = tempfile::tempdir().unwrap();
    let (state, _, _) = AppState::open(dir.path().join("analytics.db")).unwrap();
    let ts = now_ms().div_euclid(3_600_000) * 3_600_000 + 1_000;
    let event = UsageEvent {
        id: "request-a".into(),
        harness: Harness::Codex,
        session_id: "session-1".into(),
        model: "gpt-5".into(),
        ts_ms: ts,
        tokens: TokenCounts {
            input: 10,
            output: 100,
            cache_read: 30,
            ..TokenCounts::default()
        },
        cost_usd: Some(2.0),
        latency_ms: Some(1_250),
        ttft_ms: Some(250),
        timing_estimated: true,
        tool_calls: 2,
        tool_names: Vec::new(),
        is_error: false,
        capture: tokencup_model::RequestCapture {
            effort: Some("high".into()),
            ..tokencup_model::RequestCapture::observed()
        },
        is_subagent: false,
        cwd: None,
        git_branch: None,
        project_id: None,
    };
    state
        .writer
        .lock()
        .unwrap()
        .insert_events(vec![event.clone()])
        .unwrap();
    let app = mock_builder()
        .manage(state)
        .invoke_handler(command_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let state = app.state::<AppState>();
    let call = |command, args: Value| invoke(&window, command, args).unwrap();
    let range = json!({"fromMs": ts - 1, "toMs": ts + 100});
    let request_args = json!({"query": {"range": range, "limit": 10, "offset": 0}});
    let page = call("get_requests", request_args.clone());
    assert_eq!(page["total"], 1);
    assert_eq!(page.get("nextCursor"), Some(&Value::Null));
    let row = &page["rows"][0];
    assert_eq!(row["tsMs"], ts);
    assert_eq!(row["sessionId"], "session-1");
    assert_eq!(row["tokens"]["cacheRead"], 30);
    assert_eq!(row["speed"], 100.0);
    assert_eq!(row["status"], "ok");
    assert_eq!(row["timingEstimated"], true);
    assert_eq!(row["toolCalls"], 2);
    assert_eq!(row["contextTokens"], 40);
    assert_eq!(row["effort"], "high");
    assert_eq!(row["errorKind"], Value::Null);
    for key in ["deviceId", "projectId", "projectName"] {
        assert_eq!(row.get(key), Some(&Value::Null));
    }

    let breakdown_args = json!({"range": range, "by": "harness"});
    let groups = call("get_breakdown", breakdown_args.clone());
    assert_eq!(groups[0]["key"], "codex");
    assert_eq!(groups[0]["successRate"], 1.0);
    assert_eq!(groups[0]["ttftMs"], 250.0);
    assert_eq!(groups[0]["ttftP90Ms"], 250.0);
    assert_eq!(groups[0]["speedP90"], 100.0);
    assert_eq!(groups[0]["trendTokens"], json!([140]));
    assert_eq!(groups[0]["trendCost"], json!([2.0]));
    assert_eq!(groups[0]["cacheHitRate"], 0.75);
    assert_eq!(groups[0]["costPerMOutput"], 20_000.0);
    let series_args = json!({"range": range});
    let series = call("get_series", series_args.clone());
    assert_eq!(series["bucket"], "hour");
    assert!(series["points"][0]["startMs"].is_i64());
    assert_eq!(series["totals"]["requests"], 1);
    assert_eq!(series["previous"]["requests"], 0);
    assert_eq!(
        series["previousPoints"].as_array().unwrap().len(),
        series["points"].as_array().unwrap().len()
    );
    assert_eq!(series.get("groups"), Some(&Value::Null));
    let grouped = call(
        "get_series",
        json!({"range": range, "groupBy": "model",
        "scope": {"model": "gpt-5", "projectId": "__unknown__"}}),
    );
    assert_eq!(grouped["groups"][0]["key"], "gpt-5");
    assert_eq!(grouped["groups"][0]["points"], series["points"]);
    assert_eq!(series["totals"]["costUsd"], 2.0);

    // Simulate a write whose usage notification has not been published yet.
    state
        .writer
        .lock()
        .unwrap()
        .insert_events(vec![UsageEvent {
            id: "request-b".into(),
            is_error: true,
            capture: tokencup_model::RequestCapture {
                error_kind: Some(tokencup_model::ErrorKind::RateLimit),
                ..tokencup_model::RequestCapture::observed()
            },
            ..event
        }])
        .unwrap();
    let different = json!({"fromMs": ts - 2, "toMs": ts + 100});
    assert_eq!(
        call(
            "get_requests",
            json!({"query": {"range": different, "limit": 10, "offset": 0}})
        )["total"],
        2
    );
    assert_eq!(
        call(
            "get_breakdown",
            json!({"range": different, "by": "harness"})
        )[0]["requests"],
        2
    );
    assert_eq!(
        call("get_series", json!({"range": different}))["totals"]["requests"],
        2
    );
    assert_eq!(call("get_requests", request_args.clone()), page);
    assert_eq!(call("get_breakdown", breakdown_args.clone()), groups);
    assert_eq!(call("get_series", series_args.clone()), series);
    assert_eq!(
        call(
            "get_series",
            json!({"range": range, "bucket": "day", "scope": {"subscription": "unknown"}})
        )["totals"]["requests"],
        0
    );
    state.invalidate_usage();
    let first = call(
        "get_requests",
        json!({"query": {"range": range, "limit": 1}}),
    );
    assert!(first["nextCursor"].is_string());
    assert_eq!(first["rows"][0]["errorKind"], "rate_limit");
    let series_with_error = call("get_series", json!({"range": range, "groupBy": "harness"}));
    for point in [
        &series_with_error["points"][0],
        &series_with_error["groups"][0]["points"][0],
    ] {
        assert_eq!(point["errors"], 1);
        assert_eq!(point["errorsByKind"], json!({"rate_limit":1}));
    }
    let next = json!({"fromMs": ts + 100, "toMs": ts + 201});
    let previous = call("get_series", json!({"range": next}));
    assert_eq!(
        previous["previousPoints"][0]["errorsByKind"],
        json!({"rate_limit":1})
    );
    let second = call(
        "get_requests",
        json!({"query": {"range": range, "limit": 1, "offset": 99,
        "cursor": first["nextCursor"]}}),
    );
    assert_eq!(second["rows"][0]["id"], "request-a");
    assert_eq!(second.get("nextCursor"), Some(&Value::Null));
    assert_eq!(call("get_requests", request_args)["total"], 2);
    assert_eq!(call("get_breakdown", breakdown_args)[0]["requests"], 2);
    assert_eq!(call("get_series", series_args)["totals"]["requests"], 2);
}

#[test]
fn overview_reads_committed_data_during_a_long_write() {
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::{Duration, Instant};

    use tauri::Manager;
    use tokencup_model::Pricer;

    struct HoldTransaction {
        held: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl Pricer for HoldTransaction {
        fn cost_usd(&self, _: Harness, model: &str, _: &TokenCounts) -> Option<f64> {
            if model == "hold-transaction" {
                self.held.send(()).unwrap();
                self.release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            }
            Some(1.0)
        }

        fn cache_savings_usd(&self, _: Harness, _: &str, _: &TokenCounts) -> Option<f64> {
            None
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let (state, _, _) = AppState::open(temp.path().join("read-during-write.db")).unwrap();
    let (held, ready) = mpsc::channel();
    let (release, parked) = mpsc::channel();
    state
        .writer
        .lock()
        .unwrap()
        .set_pricer(Arc::new(HoldTransaction {
            held,
            release: Mutex::new(parked),
        }));
    let app = mock_builder()
        .manage(state)
        .invoke_handler(command_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let timestamp = now_ms();
    let event = |id: &str, model: &str| UsageEvent {
        id: id.into(),
        harness: Harness::Codex,
        session_id: "test-writer".into(),
        cwd: None,
        project_id: None,
        git_branch: None,
        model: model.into(),
        ts_ms: timestamp,
        tokens: TokenCounts {
            input: 10,
            ..Default::default()
        },
        cost_usd: None,
        latency_ms: None,
        ttft_ms: None,
        timing_estimated: false,
        tool_calls: 0,
        tool_names: Vec::new(),
        is_error: false,
        capture: Default::default(),
        is_subagent: false,
    };
    let read = || {
        invoke(
            &window,
            "get_overview",
            json!({
                "range": {"fromMs": timestamp - 1_000, "toMs": timestamp + 1_000}
            }),
        )
    };
    assert_eq!(read().unwrap()["requests"], 0);

    thread::scope(|scope| {
        let state = app.state::<AppState>();
        let writer = scope.spawn(move || {
            state
                .writer
                .lock()
                .unwrap()
                .insert_events(vec![
                    event("one", "normal"),
                    event("two", "hold-transaction"),
                ])
                .unwrap()
        });
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        let mut measured = Vec::new();
        for _ in 0..20 {
            let start = Instant::now();
            let result = read();
            measured.push((start.elapsed(), result));
        }
        release.send(()).unwrap();
        assert_eq!(writer.join().unwrap(), 2);
        measured.sort_unstable_by_key(|(elapsed, _)| *elapsed);
        let p95 = measured[18].0;
        println!("Overview during a held write transaction p95: {p95:?}");
        assert!(
            p95 < Duration::from_millis(20),
            "transaction must not delay the overview read"
        );
        for (_, result) in measured {
            assert_eq!(result.unwrap()["requests"], 0);
        }
    });

    assert_eq!(read().unwrap()["requests"], 2);
}

#[test]
fn registered_commands_accept_frontend_args_and_return_contract_json() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("test.db");
    let (state, workers, _) = AppState::open(db.clone()).unwrap();
    let now = now_ms();
    let alpha = temp.path().join("alpha").to_string_lossy().into_owned();
    let beta = temp.path().join("beta").to_string_lossy().into_owned();
    {
        let mut writer = state.writer.lock().unwrap();
        // Explicit splits give the synthetic temp directories project identities.
        writer.split_project(&alpha).unwrap();
        writer.split_project(&beta).unwrap();
        let mut sink = ProjectIdentitySink::new(&mut writer).unwrap();
        for (key, cwd) in [("a", &alpha), ("b", &beta)] {
            sink.insert_events(vec![UsageEvent {
                id: key.into(),
                harness: Harness::Codex,
                session_id: key.into(),
                cwd: Some(cwd.clone()),
                project_id: None,
                git_branch: None,
                model: "gpt-5".into(),
                ts_ms: now - 1,
                tokens: TokenCounts {
                    output: 5,
                    ..Default::default()
                },
                cost_usd: Some(2.0),
                latency_ms: Some(10),
                ttft_ms: Some(4),
                timing_estimated: false,
                tool_calls: 0,
                tool_names: Vec::new(),
                is_error: false,
                capture: Default::default(),
                is_subagent: false,
            }])
            .unwrap();
        }
        let observation = QuotaSnapshot {
            harness: Harness::Codex,
            account_key: "fixture".into(),
            account_label: None,
            vendor: None,
            provider_id: None,
            plan: Some("plus".into()),
            source: QuotaSource::SessionLog,
            fetched_ms: now - 1,
            windows: vec![QuotaWindow {
                kind: QuotaWindowKind::FiveHour,
                label: "5h".into(),
                used_percent: 63.0,
                resets_at_ms: Some(now + 3_600_000),
                window_minutes: Some(300),
                scope: None,
            }],
            credits_usd: None,
            error: None,
        };
        writer.record_quota(observation.clone()).unwrap();
        writer
            .record_quota(QuotaSnapshot {
                source: QuotaSource::Api,
                fetched_ms: now,
                windows: Vec::new(),
                error: Some("Synthetic failure".into()),
                ..observation
            })
            .unwrap();
    }
    state.subscription_usage.invalidate();
    *state.live.write().unwrap() = read_ctx(&db, |ctx| {
        state
            .subscription_usage
            .refresh_if_due(ctx.store, ctx.now_ms)?;
        state.subscription_usage.live_local_with_speeds(ctx)
    })
    .unwrap();
    let live_sessions = json!([{
        "harness": "codex", "sessionId": "a", "projectId": "fixture-project",
        "projectName": "Fixture", "cwd": alpha, "title": null, "model": "gpt-5",
        "activity": "waiting_approval", "activitySinceMs": now - 2,
        "startedMs": now - 1_000, "lastEventMs": now - 10,
        "turnStartedMs": now - 100, "turnOutputTokens": 5, "endedMs": null,
        "activityExact": null, "contextTokens": 1024, "contextWindow": 8192,
        "cacheExpiresMs": null, "reasoningEffort": "high",
    }]);
    *state.live_sessions.write().unwrap() =
        serde_json::from_value::<Vec<LiveSession>>(live_sessions.clone()).unwrap();
    let status = state.sync_status().unwrap();
    let sync_thread = thread::spawn(move || {
        let sync::Request::Full(Some(reply)) = workers.sync.recv().unwrap() else {
            panic!("expected a full sync request")
        };
        reply.send(Ok(status)).unwrap();
    });
    let quota_thread = thread::spawn(move || {
        let quota::Request::Refresh(reply) = workers.quota.recv().unwrap() else {
            panic!("expected a quota refresh request")
        };
        reply
            .send(read_ctx(&db, tokencup_insights::quotas))
            .unwrap();
    });

    let app = mock_builder()
        .manage(state)
        .invoke_handler(command_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let call = |command, args| {
        invoke(&window, command, args).unwrap_or_else(|err| panic!("{command}: {err}"))
    };
    let range = json!({"fromMs": now - 600_000, "toMs": now + 600_000});
    let range_args = json!({"range": range});
    let overview = call("get_overview", range_args.clone());
    assert_eq!(overview["range"], range);
    assert_eq!(overview["costUsd"], 4.0);
    assert_eq!(overview["activeProjects"], 2);
    assert_eq!(overview["tokens"]["output"], 10);
    assert!(overview.get("cacheSavingsUsd").is_some());

    let projects = call("get_projects", range_args.clone());
    let first = projects[0]["id"].as_str().unwrap();
    let second = projects[1]["id"].as_str().unwrap();
    let git_projects = call("get_git_projects", json!({}));
    let git_project = git_projects
        .as_array()
        .unwrap()
        .iter()
        .find(|project| project["projectId"] == first)
        .unwrap();
    assert_eq!(git_project["status"], "off");
    assert_eq!(git_project["enabled"], false);
    assert_eq!(git_project["commits"], 0);
    assert_eq!(
        call(
            "get_commits",
            json!({
                "query": {"range": range, "prsOnly": true, "sort": "cost_desc", "limit": 10},
                "scope": {"projectId": first},
            })
        ),
        json!({"rows": [], "total": 0, "nextCursor": null})
    );
    assert_eq!(
        call(
            "get_git_summary",
            json!({"range": range, "scope": {"projectId": first}})
        ),
        json!({"enabled": false, "commits": 0, "prs": 0, "linesAdded": 0,
            "linesRemoved": 0, "committedCostUsd": 0.0, "uncommittedCostUsd": 0.0,
            "costPerCommit": null, "costPerKLines": null, "languages": []})
    );
    let project = call("get_project", json!({"id": first, "range": range}));
    assert_eq!(project["id"], first);
    assert!(project["rootPath"].is_string());
    assert_eq!(
        call("get_project", json!({"id": "missing", "range": range})),
        Value::Null
    );
    let renamed = call("rename_project", json!({"id": first, "name": "Fixture"}));
    assert_eq!(renamed["kind"], "rename");
    assert_eq!(renamed["projectId"], first);
    let hidden = call("set_project_hidden", json!({"id": first, "hidden": true}));
    assert_eq!(hidden["kind"], "hide");
    assert_eq!(hidden["hidden"], true);
    let merged = call("merge_projects", json!({"ids": [first, second]}));
    assert_eq!(merged["projectIds"], json!([first, second]));
    assert_eq!(merged["name"], Value::Null);
    let split = call("split_project", json!({"path": format!("{beta}/child")}));
    assert_eq!(split["kind"], "split");
    assert!(split["path"].is_string());
    assert_eq!(
        call("get_project_rules", json!({}))
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert_eq!(
        call("delete_project_rule", json!({"id": hidden["id"]})),
        true
    );
    assert!(call("get_project_suggestions", json!({})).is_array());

    let query =
        json!({"query": {"limit": 10, "offset": 0, "harness": "codex", "projectId": first}});
    let session = call("get_sessions", query.clone())[0]["sessionId"].clone();
    let rating = json!({"harness": "codex", "sessionId": session, "rating": 1});
    assert_eq!(call("rate_session", rating), Value::Null);
    let sessions = call("get_sessions", query.clone());
    assert!(sessions
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["sessionId"] == session && row["rating"] == 1));
    assert_eq!(
        call(
            "rate_session",
            json!({"harness": "codex", "sessionId": session, "rating": null})
        ),
        Value::Null
    );
    assert!(invoke(
        &window,
        "rate_session",
        json!({"harness": "codex", "session_id": session, "rating": 1})
    )
    .is_err());
    assert_eq!(
        call("get_model_stats", range_args.clone())[0]["avgTtftMs"],
        4.0
    );

    let quotas = call("get_quotas", json!({}));
    assert_eq!(quotas[0]["snapshot"]["windows"][0]["usedPercent"], 63.0);
    assert_eq!(quotas[0]["snapshot"]["fetchedMs"], now - 1);
    assert!(quotas[0]["snapshot"]["error"].is_null());
    assert_eq!(quotas[0]["lastError"], "Synthetic failure");
    assert_eq!(quotas[0]["lastAttemptMs"], now);
    assert_eq!(quotas[0]["vendor"], "openai");
    assert_eq!(quotas[0]["usage"]["requests7d"], 2);
    assert_eq!(quotas[0]["frequent"], true);
    assert_eq!(call("refresh_quotas", json!({})), quotas);
    assert_eq!(
        call("get_live", json!({}))["tightestQuota"]["usedPercent"],
        63.0
    );
    assert_eq!(call("get_live_sessions", json!({})), live_sessions);
    let resources = call("get_resources", json!({}));
    assert_eq!(resources.as_object().unwrap().len(), 10);
    assert!(resources["tsMs"].as_i64().is_some_and(|ts| ts >= now));
    assert_eq!(resources["cpuReady"], false);
    assert_eq!(resources["totalCpuPercent"], 0.0);
    assert_eq!(resources["appCpuPercent"], 0.0);
    assert!(resources["totalMemoryBytes"].is_u64());
    assert!(resources["appMemoryBytes"].is_u64());
    assert_eq!(resources["appUiCpuPercent"], 0.0);
    assert!(resources["appUiMemoryBytes"]
        .as_u64()
        .zip(resources["appMemoryBytes"].as_u64())
        .is_some_and(|(ui, total)| ui <= total));
    assert!(resources["cpuCount"]
        .as_u64()
        .is_some_and(|count| count >= 1));
    assert!(resources["harnesses"].is_array());
    assert!(serde_json::from_value::<ResourceSnapshot>(resources).is_ok());
    assert_eq!(
        call("get_heatmap", json!({"year": Local::now().year()}))[0]["requests"],
        2
    );
    assert_eq!(
        call("get_rhythm", range_args.clone())
            .as_array()
            .unwrap()
            .len(),
        168
    );
    assert_eq!(call("get_subscription_roi", range_args.clone()), json!([]));
    assert_eq!(
        call("get_subscription_history", json!({"cycles": 2})),
        json!([])
    );
    assert_eq!(
        call("get_detected_plans", json!({}))[0]["alreadyConfigured"],
        false
    );
    let recap = call("get_recap", json!({"range": range, "period": "year"}));
    assert_eq!(recap["period"], "year");
    assert!(recap["persona"]["id"].is_string());
    let status = call("get_sync_status", json!({}));
    assert_eq!(
        status["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["harness"] == "codex")
            .unwrap()["eventsTotal"],
        2
    );
    assert_eq!(call("sync_now", json!({})), status);
    let mut settings = call("get_settings", json!({}));
    assert!(settings["widget"]["alwaysOnTop"].is_boolean());
    settings["widget"]["opacity"] = json!(0.8);
    assert_eq!(
        call("set_settings", json!({"settings": settings})),
        settings
    );
    assert_eq!(call("get_settings", json!({})), settings);

    assert_eq!(call("open_main_window", json!({})), Value::Null);
    for cmd in ["show_widget", "hide_widget"] {
        assert_eq!(
            invoke(&window, cmd, json!({})),
            Err(json!("Widget is unavailable"))
        );
    }
    assert_eq!(
        invoke(
            &window,
            "save_png",
            json!({"dataUrl": "invalid", "suggestedName": "fixture.png"})
        ),
        Err(json!("Expected a base64 PNG data URL"))
    );
    sync_thread.join().unwrap();
    quota_thread.join().unwrap();
}

#[test]
fn git_commands_use_local_scope_and_clear_disabled_projects_headlessly() {
    use std::collections::BTreeMap;
    use tauri::Manager;
    use tokencup_store::git::{Commit, Refresh};

    let temp = tempfile::tempdir().unwrap();
    let (state, _, _) = AppState::open(temp.path().join("test.db")).unwrap();
    let root = temp.path().join("fixture");
    std::fs::create_dir(&root).unwrap();
    let now = now_ms();
    let project = {
        let mut writer = state.writer.lock().unwrap();
        let cwd = root.to_string_lossy().into_owned();
        writer.split_project(&cwd).unwrap();
        writer
            .insert_events(vec![UsageEvent {
                id: "git-fixture-usage".into(),
                harness: Harness::Codex,
                session_id: "git-fixture-session".into(),
                cwd: Some(cwd),
                project_id: None,
                git_branch: Some("main".into()),
                model: "gpt-5".into(),
                ts_ms: now - 1,
                tokens: TokenCounts {
                    output: 5,
                    ..Default::default()
                },
                cost_usd: Some(2.0),
                latency_ms: None,
                ttft_ms: None,
                timing_estimated: false,
                tool_calls: 0,
                tool_names: Vec::new(),
                is_error: false,
                capture: Default::default(),
                is_subagent: false,
            }])
            .unwrap();
        writer.project_records().unwrap().remove(0)
    };
    let app = mock_builder()
        .manage(state)
        .invoke_handler(command_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let call = |command, args| {
        invoke(&window, command, args).unwrap_or_else(|err| panic!("{command}: {err}"))
    };
    let mut settings = call("get_settings", json!({}));
    settings["git"] = json!({"projectIds": [project.id]});
    settings["subscriptions"] = json!([{
        "id": "fixture-plan", "label": "Fixture", "harnesses": ["codex"],
        "modelPrefixes": ["gpt-"], "monthlyUsd": 10.0, "billingDay": 1
    }]);
    assert_eq!(
        call("set_settings", json!({"settings": settings}))["git"]["projectIds"][0],
        project.id
    );
    let device = {
        let state = app.state::<AppState>();
        let mut writer = state.writer.lock().unwrap();
        let source = writer.git_source(&project.id).unwrap().unwrap();
        let hash = "a".repeat(40);
        let change = Refresh {
            tips: BTreeMap::from([("main".into(), hash.clone())]),
            commits: vec![Commit {
                subject: "Fixture (#1)".into(),
                ts_ms: now,
                files: 1,
                added: 4,
                hash,
                mine: true,
                pr_number: Some(1),
                ..Commit::default()
            }],
            ..Refresh::default()
        };
        assert!(writer
            .save_git_refresh(&source, "fixture", now, Some(&change))
            .unwrap());
        writer.local_device_id().unwrap()
    };
    let git = call("get_git_projects", json!({}));
    assert_eq!(git[0]["status"], "ok");
    assert_eq!(git[0]["lastReadMs"], now);
    let scope = json!({"devices": [device], "projectId": project.id});
    let range = json!({"fromMs": now - 1, "toMs": now + 1});
    let query = json!({"range": range, "limit": 1, "prsOnly": true});
    let result = call("get_commits", json!({"query": query, "scope": scope}));
    assert_eq!(result["total"], 1);
    assert_eq!(result["rows"][0]["hash"], "a".repeat(12));
    assert_eq!(result["rows"][0]["branch"], "main");
    assert_eq!(result["rows"][0]["prNumber"], 1);
    assert_eq!(result["rows"][0]["requests"], 1);
    assert_eq!(result["rows"][0]["windowStartMs"], Value::Null);
    assert_eq!(
        call("get_git_summary", json!({"range": range, "scope": scope}))["linesAdded"],
        4
    );
    assert_eq!(
        call(
            "get_commits",
            json!({"query": query, "scope": {"devices": ["peer"]}})
        )["total"],
        0
    );
    assert_eq!(
        call(
            "get_git_summary",
            json!({"range": range, "scope": {"subscription": "absent"}})
        )["commits"],
        0
    );
    assert_eq!(
        call(
            "get_git_summary",
            json!({"range": range, "scope": {
                "subscription": "fixture-plan", "model": "gpt-5",
            }})
        )["committedCostUsd"],
        2.0
    );
    settings["git"]["projectIds"] = json!([]);
    call("set_settings", json!({"settings": settings}));
    assert_eq!(call("get_git_projects", json!({}))[0]["status"], "off");
    assert_eq!(
        call("get_commits", json!({"query": query, "scope": scope}))["total"],
        0
    );
}

#[test]
fn widget_modules_round_trip_and_publish_per_size() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _workers, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
    let app = mock_builder()
        .manage(state)
        .invoke_handler(command_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let dashboard = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let (published, received) = std::sync::mpsc::channel();
    app.listen(crate::state::SETTINGS_CHANGED, move |event| {
        published
            .send(serde_json::from_str::<Value>(event.payload()).unwrap())
            .unwrap();
    });
    let mut settings = invoke(&dashboard, "get_settings", json!({})).unwrap();
    let original = settings.clone();
    settings["widget"]["hiddenModulesBySize"] = json!({
        "compact": ["quota"],
        "regular": [],
        "expanded": ["speed", "chart"],
    });
    assert_eq!(
        invoke(&dashboard, "set_settings", json!({"settings": settings})).unwrap(),
        settings
    );
    assert_eq!(
        invoke(&dashboard, "get_settings", json!({})).unwrap(),
        settings
    );
    assert_eq!(
        received
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap(),
        settings
    );
    // A stale window must not undo the already-committed widget edit.
    let mut next = original.clone();
    next["language"] = json!("en");
    assert_eq!(
        invoke(
            &dashboard,
            "set_settings",
            json!({"settings": next, "base": original})
        ),
        Err(json!("settings_conflict"))
    );
    let mut invalid = settings.clone();
    invalid["budgetDailyUsd"] = json!(-1);
    assert_eq!(
        invoke(
            &dashboard,
            "set_settings",
            json!({"settings": invalid, "base": settings})
        ),
        Err(json!("invalid_billing_settings"))
    );
    invalid = settings.clone();
    invalid["subscriptions"] = json!([{
        "id": "test", "label": "Synthetic", "harnesses": ["claude"],
        "modelPrefixes": [], "billingDay": 1, "sinceMs": null, "monthlyUsd": -0.1
    }]);
    assert_eq!(
        invoke(
            &dashboard,
            "set_settings",
            json!({"settings": invalid, "base": settings})
        ),
        Err(json!("invalid_billing_settings"))
    );
    assert_eq!(
        invoke(&dashboard, "get_settings", json!({})).unwrap(),
        settings
    );
    assert!(received.try_recv().is_err());
    next = settings.clone();
    next["budgetDailyUsd"] = json!(1.25);
    assert_eq!(
        invoke(
            &dashboard,
            "set_settings",
            json!({"settings": next, "base": settings})
        )
        .unwrap(),
        next
    );
    assert_eq!(
        invoke(&dashboard, "fit_widget", json!({"height": 100})),
        Err(json!("Widget is unavailable"))
    );
}

#[test]
fn wrapped_commands_cache_import_watch_and_clear_headlessly() {
    use std::fs;
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::Duration;

    use tokencup_wrapped::{Logs, STILL_SCANNING};

    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("test.db");
    let (state, _, _) = AppState::open(db.clone()).unwrap();
    let project = {
        let cwd = temp.path().join("synthetic").to_string_lossy().into_owned();
        let mut writer = state.writer.lock().unwrap();
        writer.split_project(&cwd).unwrap();
        let mut sink = ProjectIdentitySink::new(&mut writer).unwrap();
        sink.insert_events(vec![UsageEvent {
            id: "synthetic".into(),
            harness: Harness::Codex,
            session_id: "synthetic".into(),
            cwd: Some(cwd),
            project_id: None,
            git_branch: None,
            model: "gpt-5".into(),
            ts_ms: 1_780_000_000_000,
            tokens: TokenCounts {
                output: 5,
                ..Default::default()
            },
            cost_usd: Some(2.0),
            latency_ms: Some(10),
            ttft_ms: Some(4),
            timing_estimated: false,
            tool_calls: 0,
            tool_names: Vec::new(),
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        }])
        .unwrap();
        writer.project_records().unwrap()[0].id.clone()
    };
    let (notify_start, starts) = mpsc::channel();
    let (release, wait_release) = mpsc::channel();
    let wait_release = Mutex::new(wait_release);
    state.wrapped.lock().unwrap().logs = Arc::new(move |_| {
        notify_start.send(()).unwrap();
        wait_release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        Logs::default()
    });
    let app = mock_builder()
        .manage(state)
        .invoke_handler(command_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let call = |command, args| {
        invoke(&window, command, args).unwrap_or_else(|err| panic!("{command}: {err}"))
    };
    let (events, imported) = mpsc::channel();
    app.listen(crate::wrapped::AGENT_IMPORTED, move |event| {
        let _ = events.send(serde_json::from_str::<Value>(event.payload()).unwrap());
    });

    let (send_progress, progress) = mpsc::channel();
    app.listen(crate::wrapped::PROGRESS, move |event| {
        let _ = send_progress.send(serde_json::from_str::<Value>(event.payload()).unwrap());
    });
    let (notify_update, updates) = mpsc::channel();
    app.listen(crate::wrapped::UPDATED, move |event| {
        let _ = notify_update.send(serde_json::from_str::<Value>(event.payload()).unwrap());
    });
    let timeout = Duration::from_secs(5);
    let args = json!({"year": 2026});
    let report = call("get_year_wrapped", args.clone());
    assert_eq!(report["year"], 2026);
    assert_eq!(report["recap"]["period"], "year");
    assert_eq!(report["scannedHarnesses"], json!([]));
    assert_eq!(report["transcriptsPending"], true);
    assert_eq!(report["agent"], Value::Null);
    starts.recv_timeout(timeout).unwrap();
    assert_eq!(call("get_year_wrapped", args.clone()), report);
    let prompt_args = json!({"year": 2026, "language": "en"});
    assert_eq!(
        invoke(&window, "get_wrapped_agent_prompt", prompt_args.clone()),
        Err(json!(STILL_SCANNING))
    );
    assert!(starts.try_recv().is_err());
    assert!(updates.try_recv().is_err());

    // Project changes invalidate a running snapshot. Reopening without
    // explicit refresh must not reuse it or publish its completion event.
    call("set_project_hidden", json!({"id": project, "hidden": true}));
    let reopened = call("get_year_wrapped", args.clone());
    assert_eq!(reopened["transcriptsPending"], true);
    assert_eq!(report["recap"]["requests"], 1);
    assert_eq!(reopened["recap"]["requests"], 0);
    release.send(()).unwrap();
    starts.recv_timeout(timeout).unwrap();
    assert!(updates.try_recv().is_err());

    let restarted = call("get_year_wrapped", json!({"year": 2026, "refresh": true}));
    assert_eq!(restarted["transcriptsPending"], true);
    assert_eq!(call("get_year_wrapped", args.clone()), restarted);
    assert!(starts.try_recv().is_err());
    release.send(()).unwrap();
    starts.recv_timeout(timeout).unwrap();
    assert!(updates.try_recv().is_err());
    release.send(()).unwrap();
    let completed = updates.recv_timeout(timeout).unwrap();
    let scan = progress.recv_timeout(timeout).unwrap();
    assert_eq!(scan["year"], 2026);
    assert_eq!(scan["generatedMs"], restarted["generatedMs"]);
    assert!(scan
        .as_object()
        .unwrap()
        .values()
        .all(|v| v.is_number() || v.is_null()));
    assert_eq!(completed["transcriptsPending"], Value::Null);
    assert_eq!(completed["recap"], restarted["recap"]);
    assert_eq!(call("get_year_wrapped", args.clone()), completed);
    assert!(updates.try_recv().is_err());
    assert!(starts.try_recv().is_err());
    assert!(!temp.path().join("wrapped").exists());

    let prepared = call(
        "get_wrapped_agent_prompt",
        json!({"year": 2026, "language": "en"}),
    );
    let result = prepared["resultPath"].as_str().unwrap();
    let digest = prepared["digestPath"].as_str().unwrap();
    assert_eq!(
        fs::metadata(digest).unwrap().len(),
        prepared["digestBytes"].as_u64().unwrap()
    );
    assert!(prepared["prompt"].as_str().unwrap().contains(result));

    let draft = |headline| {
        json!({
            "version": 1, "agent": "codex", "language": "en", "headline": headline,
            "cards": [{"id":"roast", "title":"Fixture title", "body":"Fixture body"}], "advice": [],
        })
        .to_string()
    };
    fs::write(result, draft("File created")).unwrap();
    let from_file = imported.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(from_file["headline"], "File created");
    fs::write(result, draft("File modified")).unwrap();
    let modified = imported.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(modified["headline"], "File modified");
    let explicit_file = call("import_wrapped_agent", json!({"year": 2026, "json": null}));
    assert_eq!(explicit_file, modified);
    assert_eq!(
        imported.recv_timeout(Duration::from_secs(1)).unwrap(),
        modified
    );

    let pasted = call(
        "import_wrapped_agent",
        json!({"year": 2026, "json": draft("Pasted")}),
    );
    assert_eq!(pasted["headline"], "Pasted");
    assert_eq!(
        imported.recv_timeout(Duration::from_secs(1)).unwrap(),
        pasted
    );
    assert_eq!(call("get_year_wrapped", args.clone())["agent"], pasted);
    assert_eq!(call("clear_year_wrapped", args), Value::Null);
    assert!(!temp.path().join("wrapped/2026").exists());

    let store = tokencup_store::Store::open_read_only(&db).unwrap();
    for key in ["wrapped:2026", "wrapped:2026:agent"] {
        assert!(store.kv_get::<Value>(key).unwrap().is_none());
    }
}

#[test]
fn quotas_page_opened_notifies_the_quota_worker() {
    let temp = tempfile::tempdir().unwrap();
    let (state, workers, _) = AppState::open(temp.path().join("quota.db")).unwrap();
    let app = mock_builder()
        .manage(state)
        .invoke_handler(command_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();

    assert_eq!(
        invoke(&window, "quotas_page_opened", json!({})).unwrap(),
        Value::Null
    );
    assert!(matches!(
        workers.quota.try_recv(),
        Ok(quota::Request::QuotasPageOpened)
    ));
}

#[test]
#[ignore = "headless quota command latency measurement"]
fn quota_command_latency() {
    use std::sync::atomic::Ordering;
    use std::time::Instant;
    use tauri::Manager;

    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("quota.db");
    let (state, _, _) = AppState::open(db.clone()).unwrap();
    let now = now_ms();
    {
        let mut writer = state.writer.lock().unwrap();
        for account in 0..10 {
            let harness = if account == 0 {
                Harness::Codex
            } else {
                Harness::Claude
            };
            for tick in 0..=288 {
                let failed = account < 3 && tick == 288;
                writer
                    .record_quota(QuotaSnapshot {
                        harness,
                        account_key: format!("fixture-{account}"),
                        account_label: None,
                        vendor: None,
                        provider_id: None,
                        plan: None,
                        source: QuotaSource::Api,
                        fetched_ms: now - (288 - tick) * 300_000,
                        windows: if failed {
                            vec![]
                        } else {
                            vec![QuotaWindow {
                                kind: QuotaWindowKind::FiveHour,
                                label: "5h".into(),
                                used_percent: 25.0,
                                resets_at_ms: None,
                                window_minutes: Some(300),
                                scope: None,
                            }]
                        },
                        credits_usd: None,
                        error: failed.then(|| "Synthetic failure".into()),
                    })
                    .unwrap();
            }
        }
    }
    // This test needs one estimated and one unpriced model even when the
    // bundled catalog learns a new release. Pin only the synthetic predecessor.
    let prior = tokencup_pricing::ModelPrice {
        output: 2.0,
        ..Default::default()
    };
    state.writer.lock().unwrap().set_price_table(
        [("gpt-1.0-quota-fixture".into(), prior)]
            .into_iter()
            .collect(),
    );
    let recent = now_ms();
    state
        .writer
        .lock()
        .unwrap()
        .insert_events(
            (0..100)
                .map(|i| UsageEvent {
                    id: format!("speed-event-{i}"),
                    session_id: format!("speed-session-{i}"),
                    harness: Harness::Codex,
                    ts_ms: recent,
                    model: if i % 2 == 0 {
                        "gpt-1.1-quota-fixture"
                    } else {
                        "gpt-fixture"
                    }
                    .into(),
                    tokens: TokenCounts {
                        output: 400,
                        ..Default::default()
                    },
                    // Short outputs need a first-token timestamp for a speed sample.
                    // 400 output tokens in 8 seconds of generation = 50 tokens/s.
                    latency_ms: Some(9_000),
                    cwd: None,
                    project_id: None,
                    git_branch: None,
                    cost_usd: None,
                    ttft_ms: Some(1_000),
                    timing_estimated: false,
                    tool_calls: 0,
                    tool_names: Vec::new(),
                    is_error: false,
                    capture: Default::default(),
                    is_subagent: false,
                })
                .collect(),
        )
        .unwrap();
    *state.live.write().unwrap() = read_ctx(&db, |ctx| {
        state.subscription_usage.live_local_with_speeds(ctx)
    })
    .unwrap();
    let app = mock_builder()
        .manage(state)
        .invoke_handler(command_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let measure = |command| {
        invoke(&window, command, json!({})).unwrap();
        let mut elapsed = [0; 50];
        for sample in &mut elapsed {
            let start = Instant::now();
            invoke(&window, command, json!({})).unwrap();
            *sample = start.elapsed().as_micros();
        }
        elapsed.sort_unstable();
        elapsed[47]
    };
    let quotas_p95 = measure("get_quotas");
    let live_p95 = measure("get_live");
    let live = invoke(&window, "get_live", json!({})).unwrap();
    // 50 requests × 400 tokens at $2 per million output tokens.
    assert!((live["estimatedCostUsd"].as_f64().unwrap() - 0.04).abs() < 1e-8);
    assert_eq!(live["unpricedRequests"], 50);
    assert_eq!(
        invoke(&window, "get_live", json!({})).unwrap()["sessionOutputTokensPerSec"],
        50.0
    );
    let state = app.state::<AppState>();
    state.set_usage_visible(true);
    {
        let mut cache = state.live.write().unwrap();
        cache.0.session_output_tokens_per_sec = None;
        cache.1 = Default::default();
    }
    state.live_ready.store(true, Ordering::Release);
    let uncached_speed_p95 = measure("get_live");
    assert_eq!(
        invoke(&window, "get_live", json!({})).unwrap()["sessionOutputTokensPerSec"],
        50.0
    );
    println!("get_quotas p95 {quotas_p95} us, get_live p95 {live_p95} us, get_live with an empty speed cache p95 {uncached_speed_p95} us");
    assert!(quotas_p95 < 20_000 && live_p95 < 5_000 && uncached_speed_p95 < 5_000);
}

/// The real app enforces `permissions/windows.toml`; the mock runtime above does not. Every command registered in
/// `lib.rs` must be allowed for the dashboard, or it fails only in the real app.
#[test]
fn permissions_cover_commands() {
    let lib = include_str!("lib.rs");
    let start = lib.find("generate_handler![").expect("handler list") + "generate_handler![".len();
    let end = start + lib[start..].find(']').expect("handler list end");
    let registered: Vec<&str> = lib[start..end]
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    assert!(registered.len() > 10, "parsed {registered:?}");
    let permissions = include_str!("../permissions/windows.toml");
    let dashboard = &permissions[permissions
        .find("identifier = \"dashboard\"")
        .expect("dashboard set")..];
    let dashboard = &dashboard[..dashboard.find("[[permission]]").unwrap_or(dashboard.len())];
    for command in registered {
        if matches!(command, "widget_frame_ready" | "fit_widget") {
            assert!(!dashboard.contains(&format!("\"{command}\"")));
            continue;
        }
        assert!(
            dashboard.contains(&format!("\"{command}\"")),
            "command `{command}` is registered but not allowed in permissions/windows.toml"
        );
    }
    for command in [
        "widget_frame_ready",
        "fit_widget",
        "show_widget_menu",
        "get_live",
        "get_devices",
        "get_live_sessions",
        "get_resources",
        "get_quotas",
        "get_quota_shares",
        "set_settings",
    ] {
        let widget = &permissions[permissions
            .find("identifier = \"widget\"")
            .expect("widget set")..];
        assert!(
            widget.contains(&format!("\"{command}\"")),
            "widget needs `{command}`"
        );
    }
    assert!(include_str!("../capabilities/widget.json").contains("\"core:event:allow-listen\""));
}

#[test]
fn provider_switch_commands_are_absent_from_handler_and_permissions() {
    let lib = include_str!("lib.rs");
    let handler = lib
        .split_once("generate_handler![")
        .unwrap()
        .1
        .split_once(']')
        .unwrap()
        .0;
    let permissions = include_str!("../permissions/windows.toml");
    for command in [
        "switch_provider",
        "undo_provider_switch",
        "get_provider_switches",
    ] {
        assert!(!handler
            .split(',')
            .any(|registered| registered.trim() == command));
        assert!(!permissions.contains(&format!(r#""{command}""#)));
    }
}

#[test]
fn quota_share_commands_return_the_rate_contract() {
    use tokencup_model::{QuotaSink, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind};

    const HOUR: i64 = 3_600_000;
    let dir = tempfile::tempdir().unwrap();
    let (state, _, _) = AppState::open(dir.path().join("rate.db")).unwrap();
    let now = now_ms();
    let start = now - 4 * 24 * HOUR;
    {
        let mut writer = state.writer.lock().unwrap();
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
            writer
                .insert_events(vec![UsageEvent {
                    id: format!("request-{slot}"),
                    harness: Harness::Codex,
                    session_id: "fixture".into(),
                    model: "gpt-fixture".into(),
                    ts_ms: at - HOUR,
                    tokens: TokenCounts::default(),
                    cost_usd: Some(4.0),
                    latency_ms: None,
                    ttft_ms: None,
                    timing_estimated: false,
                    tool_calls: 0,
                    tool_names: Vec::new(),
                    is_error: false,
                    capture: Default::default(),
                    is_subagent: false,
                    cwd: None,
                    git_branch: None,
                    project_id: None,
                }])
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

    let app = mock_builder()
        .manage(state)
        .invoke_handler(command_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let result = invoke(
        &window,
        "get_quota_shares",
        json!({"range": {"fromMs": start - 2 * HOUR, "toMs": now + 1},
            "group":"total", "scope":{"subscription":"fixture-subscription"}}),
    )
    .unwrap();
    assert_eq!(result.as_object().unwrap().len(), 2);
    let pool = &result["pools"][0];
    assert_eq!(pool.as_object().unwrap().len(), 9);
    assert_eq!(pool["windowKind"], "weekly");
    assert_eq!(pool["usedPercentNow"], 64.0);
    assert!(pool["estimatePercentNow"].is_number());
    let rate = &pool["rate"];
    assert_eq!(rate.as_object().unwrap().len(), 7);
    assert_eq!(rate["status"], "ready");
    assert_eq!(rate["percentPerUsd"], 1.0);
    assert_eq!(rate["uncertainty"], 0.0);
    assert!(rate["evidenceDays"].as_u64().unwrap() >= 3);
    assert_eq!(rate["evidencePercent"], 64.0);
    assert_eq!(rate["needDays"], Value::Null);
    assert_eq!(rate["trackedFromMs"], start);
    let share = &result["rows"][0]["shares"][0];
    assert_eq!(share.as_object().unwrap().len(), 3);
    assert_eq!(share["poolId"], pool["id"]);
    assert_eq!(share["percent"], 68.0);
    assert_eq!(share["extrapolated"], true);
    let weights = invoke(&window, "get_quota_weights", json!({})).unwrap();
    assert_eq!(weights[0]["weight"], 1.0);
    assert_eq!(weights[0]["reference"], true);
}
