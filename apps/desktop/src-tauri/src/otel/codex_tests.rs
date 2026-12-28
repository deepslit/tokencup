use super::tests::{post, sample};
use super::*;
use crate::contract_tests::invoke;
use serde_json::{json, Value};
use std::{fs, time::Instant};
use tauri::{
    test::{mock_builder, mock_context, noop_assets},
    WebviewWindowBuilder,
};
use tokencup_model::Harness;

fn fixture(now: i64) -> Value {
    json!({"resourceLogs":[{"scopeLogs":[{"logRecords":[
        {"body":{"stringValue":"discard"},"attributes":[{"key":"event.name","value":{"stringValue":"codex.tool_result"}}]},
        {"timeUnixNano":"0","observedTimeUnixNano":(now*1_000_000+3).to_string(),"attributes":[
            {"key":"event.name","value":{"stringValue":"codex.sse_event"}},
            {"key":"event.kind","value":{"stringValue":"response.completed"}},
            {"key":"conversation.id","value":{"stringValue":"7fa32efb-c6aa-4c86-95cd-cd363aa27c3b"}},
            {"key":"model","value":{"stringValue":"gpt-5.4"}},
            {"key":"input_token_count","value":{"stringValue":"123"}},
            {"key":"output_token_count","value":{"stringValue":"45"}},
            {"key":"cached_token_count","value":{"intValue":"23"}},
            {"key":"cache_write_token_count","value":{"intValue":"5"}},
            {"key":"reasoning_token_count","value":{"intValue":"12"}},
            {"key":"tool_token_count","value":{"stringValue":"168"}},
            {"key":"user.email","value":{"stringValue":"discard@example.test"}}
        ]}
    ]}]}]})
}

#[test]
fn codex_counts_one_completion_per_observation() {
    let now = state::now_ms();
    let read =
        |value: &Value| parse::decode(Source::Codex, value.to_string().as_bytes(), now).unwrap();
    let mut raw = fixture(now);
    let first = read(&raw);
    assert_eq!(first.len(), 1);
    let event = &first[0];
    assert_eq!(event.harness, Harness::Codex);
    assert_eq!(event.ts_ms, now);
    assert_eq!(event.tokens.input, 95);
    assert_eq!(event.tokens.cache_read, 23);
    assert_eq!(event.tokens.cache_write, 5);
    assert_eq!(event.tokens.reasoning, 12);
    assert_eq!(event.tokens.total(), 168);
    assert!(!serde_json::to_string(event).unwrap().contains("discard"));
    assert_eq!(event.id, read(&raw)[0].id);
    raw["resourceLogs"][0]["scopeLogs"][0]["logRecords"][1]["observedTimeUnixNano"] =
        json!((now * 1_000_000 + 4).to_string());
    assert_ne!(event.id, read(&raw)[0].id);
    assert!(
        parse::decode(Source::Claude, raw.to_string().as_bytes(), now)
            .unwrap()
            .is_empty()
    );
    assert!(read(&sample()).is_empty());
    let data = raw.to_string();
    for bad in [
        data.replace("response.completed", "response.in_progress"),
        data.replace("codex.sse_event", "codex.api_request"),
        data.replace("input_token_count", "missing_input"),
        data.replace("\"123\"", "\"-1\""),
        data.replace("\"123\"", "\"0\"").replace("\"45\"", "\"0\""),
    ] {
        assert!(read(&serde_json::from_str(&bad).unwrap()).is_empty());
    }
}

#[test]
fn codex_config_preserves_unrelated_edits() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    let load = || Settings::load(Source::Codex, file.clone());
    for raw in [
        "[otel]\nexporter = 'none'",
        "[profiles.work.otel]\nlog_user_prompt=true",
        "otel.exporter = 'none'",
        "[broken",
    ] {
        fs::write(&file, raw).unwrap();
        assert!(load()
            .and_then(|mut p| p.install(22222, "/tokencup/test"))
            .is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), raw);
    }
    let original = "# initial comment\r\nmodel = 'gpt-5.4'\r\n[profiles.work]\r\nmodel = 'gpt-5.4'";
    fs::write(&file, original).unwrap();
    let enable = || {
        let mut p = load().unwrap();
        let r = p.install(22222, "/tokencup/test").unwrap();
        p.save(&r).unwrap();
        assert_eq!(load().unwrap().active_path(&r).unwrap(), "/tokencup/test");
        r
    };
    let r = enable();
    load().unwrap().uninstall(&r).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), original);
    let r = enable();
    let edited = fs::read_to_string(&file)
        .unwrap()
        .replace("log_user_prompt = false", "log_user_prompt = true")
        + "\n[projects.example]\ntrust_level = 'untrusted'\n";
    fs::write(&file, &edited).unwrap();
    assert!(load().unwrap().active_path(&r).is_err());
    load().unwrap().uninstall(&r).unwrap();
    let saved = fs::read_to_string(&file).unwrap();
    assert!(
        saved.contains("# initial comment")
            && saved.contains("log_user_prompt = true")
            && saved.contains("trust_level = 'untrusted'")
    );
    assert!(!saved.contains("tokencup") && !saved.contains("exporter"));
    fs::write(&file, original).unwrap();
    let r = enable();
    let foreign = fs::read_to_string(&file)
        .unwrap()
        .replace("/tokencup/test", "/other");
    fs::write(&file, &foreign).unwrap();
    load().unwrap().uninstall(&r).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), foreign);
}

#[test]
fn independent_switches_share_a_listener_and_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("config.toml");
    let claude = dir.path().join("settings.json");
    let original = "model = 'gpt-5.4'\n";
    fs::write(&codex, original).unwrap();
    let open = || {
        let (mut state, _, _) = AppState::open(dir.path().join("test.db")).unwrap();
        state.claude_otel.0.get_mut().unwrap().profile = Ok(claude.clone());
        state.codex_otel.0.get_mut().unwrap().profile = Ok(codex.clone());
        let app = mock_builder()
            .manage(state)
            .invoke_handler(crate::command_handler())
            .build(mock_context(noop_assets()))
            .unwrap();
        startup(app.handle());
        let main = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        (app, main)
    };
    let (port, path, other) = {
        let (app, main) = open();
        let widget = WebviewWindowBuilder::new(&app, "widget", Default::default())
            .build()
            .unwrap();
        assert!(invoke(&widget, "set_codex_collection", json!({"enabled":true})).is_err());
        assert_eq!(
            invoke(&main, "get_codex_collection", json!({})).unwrap(),
            "off"
        );
        assert_eq!(
            invoke(&main, "set_codex_collection", json!({"enabled":true})).unwrap(),
            "on"
        );
        assert!(!claude.exists());
        assert_eq!(
            invoke(&main, "set_claude_collection", json!({"enabled":true})).unwrap(),
            "on"
        );
        let state = app.state::<AppState>();
        let route = |control: &Control| {
            let c = control.0.lock().unwrap();
            let r = c.registration.as_ref().unwrap();
            (
                r.port,
                Settings::load(c.source, c.profile.clone().unwrap())
                    .unwrap()
                    .active_path(r)
                    .unwrap(),
            )
        };
        let (port, path) = route(&state.codex_otel);
        let (second, other) = route(&state.claude_otel);
        assert_eq!(port, second);
        assert_ne!(path, other);
        state.codex_otel.shutdown();
        state.claude_otel.shutdown();
        (port, path, other)
    };
    let (app, main) = open();
    assert_eq!(
        invoke(&main, "get_codex_collection", json!({})).unwrap(),
        "on"
    );
    let raw = fixture(state::now_ms()).to_string();
    let mut timings = Vec::new();
    for _ in 0..24 {
        let start = Instant::now();
        assert!(post(port, &path, "", &raw));
        timings.push(start.elapsed().as_micros());
    }
    timings.sort();
    println!(
        "Codex loopback ACK: median {} us, max {} us",
        timings[12], timings[23]
    );
    assert_eq!(
        invoke(&main, "set_codex_collection", json!({"enabled":false})).unwrap(),
        "off"
    );
    assert!(!post(port, &path, "", &raw));
    assert_eq!(fs::read_to_string(&codex).unwrap(), original);
    assert!(post(port, &other, "", &sample().to_string()));
    assert_eq!(
        invoke(&main, "set_claude_collection", json!({"enabled":false})).unwrap(),
        "off"
    );
    let state = app.state::<AppState>();
    let db = state.writer.lock().unwrap();
    for source in ["codex-otel", "claude-otel"] {
        assert_eq!(db.history_source_usage(source).unwrap().events, 1);
    }
}
