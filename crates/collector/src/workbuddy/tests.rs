// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::fs;
use std::io::Write;

use tokencup_model::{Harness, MemorySink, UsageSource};

use super::WorkBuddySource;

const REQUESTS: &str = include_str!("../../../../fixtures/workbuddy/requests.jsonl");
const AGENT: &str = include_str!("../../../../fixtures/workbuddy/worker.jsonl");

#[test]
fn imports_usage_on_messages_and_calls_and_replays_rewrites() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("projects/demo");
    let path = project.join("s1.jsonl");
    fs::create_dir_all(&project).unwrap();
    fs::write(&path, &REQUESTS[..REQUESTS.len() - 1]).unwrap();
    let source = WorkBuddySource::new(root.path());
    let mut sink = MemorySink::default();
    let first = source.sync(&mut sink);
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.events_inserted, 1);
    let event = &sink.events["workbuddy:s1:a1"];
    assert_eq!(
        (
            event.tokens.input,
            event.tokens.cache_read,
            event.tokens.output
        ),
        (200, 1000, 34)
    );
    assert_eq!(event.model, "demo");
    assert_eq!(event.cwd, None);
    assert_eq!(event.cost_usd, None);
    let session = &sink.sessions[&(Harness::Workbuddy, "s1".into())];
    assert_eq!(session.title.as_deref(), Some("Read synthetic inputs"));

    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    let second = source.sync(&mut sink);
    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert_eq!(second.events_inserted, 1);
    let event = &sink.events["workbuddy:s1:c1"];
    assert_eq!(
        (
            event.tokens.input,
            event.tokens.cache_write,
            event.tokens.reasoning
        ),
        (400, 100, 4)
    );
    assert_eq!(event.tool_calls, 2);
    assert_eq!(event.tool_names, ["Glob", "Read"]);

    let agents = project.join("s1/subagents");
    fs::create_dir_all(&agents).unwrap();
    fs::write(agents.join("agent-x.jsonl"), AGENT).unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    let child = &sink.events["workbuddy:s1:c2"];
    assert!(child.is_subagent);
    assert_eq!(child.session_id, "s1");
    assert_eq!(child.tokens.input, 100);
    assert_eq!(child.tokens.cache_read, 900);
    assert_eq!(source.sync(&mut sink).files_changed, 0);

    let shorter = REQUESTS.lines().nth(2).unwrap().to_owned() + "\n";
    fs::write(&path, shorter).unwrap();
    let rewrite = source.sync(&mut sink);
    assert!(rewrite.errors.is_empty(), "{:?}", rewrite.errors);
    assert_eq!(rewrite.events_inserted, 0);
    assert_eq!(sink.events.len(), 3);
}

#[test]
fn nonexistent_root_is_empty() {
    let root = tempfile::tempdir().unwrap();
    let result = WorkBuddySource::new(root.path()).sync(&mut MemorySink::default());
    assert_eq!(result, tokencup_model::SyncStats::default());
}
