use super::config::Profile;
use super::*;
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    thread,
    time::Instant,
};
use tauri::test::{mock_builder, mock_context, noop_assets};

#[cfg(any(windows, unix))]
#[test]
fn linked_profiles_round_trip_and_reject_retargeting() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("profile");
    let a = dir.path().join("local profile");
    let b = dir.path().join("other");
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    #[cfg(unix)]
    for root in [&a, &b] {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let point_to = |target: &std::path::Path| {
        if link.exists() {
            #[cfg(windows)]
            fs::remove_dir(&link).unwrap();
            #[cfg(unix)]
            fs::remove_file(&link).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target.file_name().unwrap(), &link).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&link)
            .arg(target)
            .output()
            .unwrap()
            .status
            .success());
    };
    for (source, file, original) in [
        (Source::Claude, "settings.json", r#"{"env":{"KEEP":"yes"}}"#),
        (
            Source::Codex,
            "config.toml",
            "# untouched\r\nmodel = 'test'\r\n",
        ),
    ] {
        point_to(&a);
        for root in [&a, &b] {
            fs::write(root.join(file), original).unwrap();
        }
        let load = || Settings::load(source, link.join(file)).unwrap();
        let mut pending = load();
        let r = pending.install(22222, "/tokencup/test").unwrap();
        point_to(&b);
        assert!(pending.save(&r).is_err());
        for root in [&a, &b] {
            assert_eq!(fs::read_to_string(root.join(file)).unwrap(), original);
        }
        point_to(&a);
        let mut pending = load();
        let r = pending.install(22222, "/tokencup/test").unwrap();
        pending.save(&r).unwrap();
        assert_eq!(load().active_path(&r).unwrap(), "/tokencup/test");
        fs::copy(a.join(file), b.join(file)).unwrap();
        point_to(&b);
        assert!(load().active_path(&r).is_err());
        assert!(load().uninstall(&r).is_err());
        point_to(&a);
        load().uninstall(&r).unwrap();
        assert_eq!(fs::read_to_string(a.join(file)).unwrap(), original);
    }
    // A link is only valid as the profile directory, never as the file.
    assert!(Settings::load(Source::Claude, link.clone()).is_err());
    assert!(Settings::load(Source::Codex, link.clone()).is_err());
    fs::rename(&a, dir.path().join("moved")).unwrap();
    assert!(Settings::load(Source::Claude, link.join("settings.json")).is_err());
    assert!(Settings::load(Source::Codex, link.join("config.toml")).is_err());
}

#[cfg(unix)]
#[test]
fn profile_symlinks_reject_shared_destinations_and_linked_files() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("real");
    let link = dir.path().join("profile");
    fs::create_dir(&target).unwrap();
    symlink(&target, &link).unwrap();
    for (source, file, content) in [
        (Source::Claude, "settings.json", "{}"),
        (Source::Codex, "config.toml", ""),
    ] {
        let load = || Settings::load(source, link.join(file));
        fs::set_permissions(&target, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(load().is_err());
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        let mut pending = load().unwrap();
        let registration = pending.install(22222, "/tokencup/test").unwrap();
        let outside = dir.path().join(file);
        fs::write(&outside, content).unwrap();
        symlink(&outside, target.join(file)).unwrap();
        assert!(pending.save(&registration).is_err());
        assert!(load().is_err());
        assert!(target.join(file).is_symlink());
        assert_eq!(fs::read_to_string(outside).unwrap(), content);
    }
}

pub(super) fn sample() -> Value {
    json!({"resourceLogs":[{"resource":{"attributes":[{"key":"user.email","value":{"stringValue":"omit@example.test"}}]},
    "scopeLogs":[{"logRecords":[{"timeUnixNano":(state::now_ms()*1_000_000).to_string(),
        "attributes":[
        {"key":"event.name","value":{"stringValue":"api_request"}},
        {"key":"query_source","value":{"stringValue":"sdk"}},
        {"key":"session.id","value":{"stringValue":"6dcf15bf-76ed-49ac-b336-602491ba35da"}},
        {"key":"model","value":{"stringValue":"claude-sonnet-4-6"}},
        {"key":"request_id","value":{"stringValue":"req_local"}},
        {"key":"input_tokens","value":{"intValue":"123"}},
        {"key":"output_tokens","value":{"intValue":45}},
        {"key":"cache_creation_tokens","value":{"intValue":345}},
        {"key":"cache_creation_1h_tokens","value":{"intValue":"90"}},
        {"key":"cache_read_tokens","value":{"intValue":234}},
        {"key":"prompt","value":{"stringValue":"omit this prompt"}},
        {"key":"user.email","value":{"stringValue":"omit@example.test"}}
    ]}]}]}]})
}
fn decode(input: &Value) -> Vec<tokencup_model::UsageEvent> {
    parse::decode(
        Source::Claude,
        &serde_json::to_vec(input).unwrap(),
        state::now_ms(),
    )
    .unwrap()
}

#[test]
fn privacy_and_counters() {
    let mut raw = sample();
    let parsed = decode(&raw);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].tokens.cache_write, 255);
    assert_eq!(parsed[0].tokens.cache_write_1h, 90);
    assert_eq!(parsed[0].tokens.total(), 747);
    assert!(!serde_json::to_string(&parsed).unwrap().contains("omit"));
    for i in 0..9 {
        let mut invalid = sample();
        invalid["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0]["attributes"][i]["value"] =
            json!({"intValue":-1});
        assert!(decode(&invalid).is_empty());
    }
    raw["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0]["timeUnixNano"] = json!("1000");
    assert!(decode(&raw).is_empty());
    assert!(parse::decode(Source::Claude, b"invalid", 0).is_none());
}

#[test]
fn toggling_preserves_exact_settings_and_only_owns_one_profile() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    for before in [
        "{}",
        "{\r\n \"model\": \"test\"\r\n}\r\n",
        r#"{ "env": {   } }"#,
        r#"{"z":1, "env": { "Z": "test", "A": "value" }, "a":1234567890123456789012}"#,
    ] {
        fs::write(&path, before).unwrap();
        let mut profile = Profile::load(path.clone()).unwrap();
        let r = profile.install(22222, "/tokencup/test").unwrap();
        profile.save(&r).unwrap();
        let another = dir.path().join("another.json");
        fs::copy(&path, &another).unwrap();
        assert!(Profile::load(another).unwrap().uninstall(&r).is_err());
        let profile = Profile::load(path.clone()).unwrap();
        assert_eq!(profile.active_path(&r).unwrap(), "/tokencup/test");
        profile.uninstall(&r).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }
}

#[test]
fn settings_are_owned_and_edits_win() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    for raw in [
        r#"{"env":{"OTEL_EXPORTER_OTLP_ENDPOINT":"existing"}}"#,
        r#"{"otelHeadersHelper":"existing"}"#,
        r#"{"env":true}"#,
        r#"{"env":{},"env":{}}"#,
        "{",
    ] {
        fs::write(&path, raw).unwrap();
        assert!(Profile::load(path.clone())
            .and_then(|mut p| p.install(22222, "/tokencup/test"))
            .is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    }
    fs::write(&path, "{}").unwrap();
    let mut profile = Profile::load(path.clone()).unwrap();
    let r = profile.install(22222, "/tokencup/test").unwrap();
    fs::write(&path, r#"{"model":"changed"}"#).unwrap();
    assert!(profile.save(&r).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"model":"changed"}"#);
    let mut profile = Profile::load(path.clone()).unwrap();
    let r = profile.install(22222, "/tokencup/test").unwrap();
    profile.save(&r).unwrap();
    let mut edited: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    edited["env"]["OTEL_LOGS_EXPORTER"] = json!("none");
    edited["env"]["KEEP"] = json!("keep");
    fs::write(&path, edited.to_string()).unwrap();
    let profile = Profile::load(path.clone()).unwrap();
    assert!(profile.active_path(&r).is_err());
    profile.uninstall(&r).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap(),
        json!({"model":"changed","env":{"OTEL_LOGS_EXPORTER":"none","KEEP":"keep"}})
    );
}

pub(super) fn post(port: u16, path: &str, extra: &str, payload: &str) -> bool {
    let mut sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let request=format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\n\r\n{payload}",payload.len());
    sock.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    if let Err(e) = sock.read_to_string(&mut response) {
        assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset);
        return false;
    }
    response.starts_with("HTTP/1.1 200")
}

#[test]
fn lifecycle_loopback_and_retries() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.json");
    let original = json!({"env":{"KEEP":"unchanged"},"model":"test"});
    fs::write(&file, original.to_string()).unwrap();
    let (state, _workers, _) = AppState::open(dir.path().join("test.db")).unwrap();
    let app = mock_builder()
        .manage(state)
        .build(mock_context(noop_assets()))
        .unwrap();
    let app = app.handle();
    let state = app.state::<AppState>();
    let mut c = state.claude_otel.0.lock().unwrap();
    c.profile = Ok(file.clone());
    assert_eq!(c.status(), Status::Off);
    assert_eq!(c.change(app, &state, true).unwrap(), Status::On);
    assert_eq!(c.change(app, &state, true).unwrap(), Status::On);
    let r = c.registration.as_ref().unwrap().clone();
    let path = Profile::load(file.clone())
        .unwrap()
        .active_path(&r)
        .unwrap();
    let payload = sample().to_string();
    assert!(!post(r.port, "/v1/logs", "", &payload));
    for header in [
        "Origin: https://example.test\r\n",
        "Transfer-Encoding: chunked\r\n",
        "Content-Length: 1\r\n",
        "Host: example.test\r\n",
    ] {
        assert!(!post(r.port, &path, header, &payload));
    }
    assert!(!post(r.port, &path, "", "not json"));
    let mut times = Vec::new();
    {
        let _database_busy = state.writer.lock().unwrap();
        for _ in 0..32 {
            let t = Instant::now();
            assert!(post(r.port, &path, "", &payload));
            times.push(t.elapsed().as_micros());
        }
    }
    times.sort();
    println!(
        "32 loopback acknowledgements with writer locked: median {} us, max {} us",
        times[16], times[31]
    );
    let wait = Instant::now();
    while state
        .writer
        .lock()
        .unwrap()
        .history_source_usage("claude-otel")
        .unwrap()
        .events
        != 1
    {
        assert!(wait.elapsed() < Duration::from_secs(4));
        thread::sleep(Duration::from_millis(15));
    }
    // The original listener still owns the port. Restore cannot steal it.
    let mut restarted = Control::new(&state.writer.lock().unwrap(), Source::Claude)
        .unwrap()
        .0
        .into_inner()
        .unwrap();
    restarted.profile = Ok(file.clone());
    assert_eq!(restarted.restore(app), Err("port"));
    assert_eq!(restarted.status(), Status::Blocked);
    c.stop_and_drain();
    let wait = Instant::now();
    while restarted.restore(app).is_err() {
        assert!(wait.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(10));
    }
    assert!(post(r.port, &path, "", &payload));
    assert!(post(
        r.port,
        &path,
        "",
        &payload.replace("req_local", "req_second")
    ));
    assert_eq!(restarted.change(app, &state, false).unwrap(), Status::Off);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap(),
        original
    );
    assert_eq!(
        Control::new(&state.writer.lock().unwrap(), Source::Claude)
            .unwrap()
            .0
            .lock()
            .unwrap()
            .status(),
        Status::Off
    );
    assert_eq!(
        state
            .writer
            .lock()
            .unwrap()
            .history_source_usage("claude-otel")
            .unwrap()
            .events,
        2
    );
    let wait = Instant::now();
    while TcpStream::connect(("127.0.0.1", r.port)).is_ok() {
        assert!(wait.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn dashboard_ipc_respects_consent_restart_and_cleanup() {
    use crate::contract_tests::invoke;
    use tauri::WebviewWindowBuilder;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("dashboard.db");
    let profile = dir.path().join("settings.json");
    let open = || {
        let (mut state, _, _) = AppState::open(db.clone()).unwrap();
        state.claude_otel.0.get_mut().unwrap().profile = Ok(profile.clone());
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
    let get = |window: &WebviewWindow<tauri::test::MockRuntime>| {
        invoke(window, "get_claude_collection", json!({})).unwrap()
    };
    let set = |window: &WebviewWindow<tauri::test::MockRuntime>, enabled: bool| {
        invoke(window, "set_claude_collection", json!({"enabled":enabled}))
    };
    let configured = {
        let (app, main) = open();
        assert_eq!(get(&main), "off");
        let widget = WebviewWindowBuilder::new(&app, "widget", Default::default())
            .build()
            .unwrap();
        assert!(set(&widget, true).is_err());
        assert!(!profile.exists());
        let foreign = r#"{"env":{"OTEL_LOGS_EXPORTER":"console"}}"#;
        fs::write(&profile, foreign).unwrap();
        assert_eq!(set(&main, true), Err(json!("conflict")));
        assert_eq!(get(&main), "off");
        assert_eq!(fs::read_to_string(&profile).unwrap(), foreign);
        fs::write(&profile, "{}").unwrap();
        assert_eq!(set(&main, true).unwrap(), "on");
        assert_eq!(get(&main), "on");
        let settings = fs::read(&profile).unwrap();
        app.state::<AppState>().claude_otel.shutdown();
        settings
    };
    {
        let (_app, main) = open();
        assert_eq!(get(&main), "on");
        assert_eq!(fs::read(&profile).unwrap(), configured);
        fs::write(&profile, "{").unwrap();
        assert_eq!(set(&main, false), Err(json!("profile")));
        assert_eq!(get(&main), "blocked");
        assert_eq!(fs::read_to_string(&profile).unwrap(), "{");
    }
    // Restoring a valid file after a failed disable must not restart the listener.
    fs::write(&profile, &configured).unwrap();
    let (_app, main) = open();
    assert_eq!(get(&main), "blocked");
    assert_eq!(set(&main, false).unwrap(), "off");
    assert_eq!(fs::read_to_string(&profile).unwrap(), "{}");
}
