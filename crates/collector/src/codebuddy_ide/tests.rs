// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tokencup_model::{Harness, MemorySink, UsageSource};

use super::{data_root_for, CodeBuddyIdeSource};

const INDEX: &str = include_str!("../../../../fixtures/codebuddy_ide/conversation.json");
const WORKSPACE: &str = include_str!("../../../../fixtures/codebuddy_ide/workspace.json");
const PROMPT: &str = include_str!("../../../../fixtures/codebuddy_ide/prompt.json");
const ANSWER: &str = include_str!("../../../../fixtures/codebuddy_ide/answer.json");

fn conversation(root: &Path, ide: &str, id: &str) -> PathBuf {
    let path = root.join(format!("account/{ide}/scope/history/workspace/{id}"));
    fs::create_dir_all(path.join("messages")).unwrap();
    path
}

#[test]
fn index_rewrites_import_finished_requests_and_retry_partial_json() {
    let root = tempfile::tempdir().unwrap();
    let dir = conversation(root.path(), "jetbrains", "conv");
    let index = dir.join("index.json");
    let workspace = dir.parent().unwrap().join("index.json");
    fs::write(&workspace, WORKSPACE).unwrap();
    fs::write(dir.join("messages/prompt.json"), PROMPT).unwrap();
    fs::write(dir.join("messages/answer.json"), ANSWER).unwrap();
    // A request may not escape the messages directory even if a file exists.
    fs::write(dir.join("outside.json"), ANSWER).unwrap();
    fs::write(&index, INDEX).unwrap();
    let source = CodeBuddyIdeSource::new(root.path());
    let mut sink = MemorySink::default();
    let first = source.sync(&mut sink);
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.events_inserted, 2);
    let event = &sink.events["codebuddy_ide:first"];
    assert_eq!(
        (
            event.tokens.input,
            event.tokens.cache_read,
            event.tokens.cache_write,
            event.tokens.output
        ),
        (300, 600, 100, 50)
    );
    assert_eq!(event.model, "demo-model");
    assert_eq!(event.cwd.as_deref(), Some("c:/work/ide-demo"));
    assert_eq!(event.tool_names, ["Read"]);
    assert_eq!(event.latency_ms, Some(110));
    assert!(event.timing_estimated);
    assert_eq!(event.cost_usd, None);
    assert_eq!(sink.events["codebuddy_ide:older"].model, "demo-fallback");
    let session = &sink.sessions[&(Harness::CodebuddyIde, "conv".into())];
    assert_eq!(session.title.as_deref(), Some("Test the IDE collector"));
    assert_eq!(source.sync(&mut sink).files_changed, 0);

    fs::write(&index, r#"{"requests":["#).unwrap();
    let partial = source.sync(&mut sink);
    assert_eq!(partial.events_inserted, 0);
    let mut completed: Value = serde_json::from_str(INDEX).unwrap();
    completed["requests"][1]["state"] = Value::String("complete".into());
    fs::write(&index, completed.to_string()).unwrap();
    let next = source.sync(&mut sink);
    assert!(next.errors.is_empty(), "{:?}", next.errors);
    assert_eq!(next.events_inserted, 1);
    assert_eq!(sink.events["codebuddy_ide:pending"].tokens.input, 50);

    // Another IDE can contain a mirror and an independent request.
    let other = conversation(root.path(), "vscode", "other");
    let mut rewritten: Value = serde_json::from_str(INDEX).unwrap();
    rewritten["requests"][2]["id"] = Value::String("different".into());
    fs::write(other.join("index.json"), rewritten.to_string()).unwrap();
    fs::write(other.parent().unwrap().join("index.json"), WORKSPACE).unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    assert_eq!(sink.events["codebuddy_ide:different"].model, "demo-older");
    assert_eq!(sink.events["codebuddy_ide:first"].model, "demo-model");
    assert_eq!(sink.events["codebuddy_ide:first"].session_id, "conv");

    let lone = conversation(root.path(), "standalone", "no-cwd");
    rewritten["requests"][2]["id"] = Value::String("unknown-project".into());
    fs::write(lone.join("index.json"), rewritten.to_string()).unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    assert_eq!(sink.events["codebuddy_ide:unknown-project"].cwd, None);
}

#[test]
fn uses_plugin_data_roots_per_platform() {
    let home = Path::new("home");
    for (os, base) in [
        ("windows", "AppData/Local"),
        ("macos", "Library/Application Support"),
        ("linux", ".local/share"),
    ] {
        assert_eq!(
            data_root_for(home, os),
            home.join(base).join("CodeBuddyExtension/Data")
        );
    }
}
