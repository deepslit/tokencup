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

const GLOBAL: &str = include_str!("../../../../fixtures/workbuddy/global.jsonl");

#[test]
fn reads_both_editions_side_by_side_with_their_own_cursors() {
    let china = tempfile::tempdir().unwrap();
    let global = tempfile::tempdir().unwrap();
    let write = |root: &std::path::Path, name: &str, text: &str| {
        let project = root.join("projects/demo");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join(name), text).unwrap();
    };
    write(china.path(), "s1.jsonl", REQUESTS);
    write(global.path(), "g1.jsonl", GLOBAL);
    let agents = global.path().join("projects/demo/g1/subagents");
    fs::create_dir_all(&agents).unwrap();
    fs::write(agents.join("agent-x.jsonl"), AGENT).unwrap();

    let source = WorkBuddySource::editions(
        Some(china.path().to_owned()),
        Some(global.path().to_owned()),
    );
    assert_eq!(source.watch_roots().len(), 2);
    let mut sink = MemorySink::default();
    let first = source.sync(&mut sink);
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.files_scanned, 3);
    // China ids are unchanged; Global records take their own session ID.
    assert!(sink.events.contains_key("workbuddy:s1:a1"));
    assert!(sink.events.contains_key("workbuddy:s1:c1"));
    let event = &sink.events["workbuddy:g1:a1"];
    assert_eq!(event.model, "demo-global");
    assert_eq!((event.tokens.input, event.tokens.cache_read), (200, 100));
    assert_eq!(event.cwd.as_deref(), Some("/work/global-demo"));
    let child = &sink.events["workbuddy:g1:c2"];
    assert!(child.is_subagent);
    assert_eq!(child.session_id, "g1");
    assert_eq!(child.cwd.as_deref(), Some("/work/global-demo"));
    let session = &sink.sessions[&(Harness::Workbuddy, "g1".into())];
    assert_eq!(session.title.as_deref(), Some("Summarize synthetic notes"));
    assert_eq!(sink.events.len(), 4);

    let again = source.sync(&mut sink);
    assert_eq!((again.files_changed, again.events_inserted), (0, 0));

    // A new line in one edition rereads only that file.
    let path = global.path().join("projects/demo/g1.jsonl");
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(
        br#"{"type":"message","id":"a2","sessionId":"g1","timestamp":1795657402000,"role":"assistant","providerData":{"model":"demo-global","rawUsage":{"prompt_tokens":50,"completion_tokens":5}}}
"#,
    )
    .unwrap();
    let appended = source.sync(&mut sink);
    assert!(appended.errors.is_empty(), "{:?}", appended.errors);
    assert_eq!((appended.files_changed, appended.events_inserted), (1, 1));
    assert!(sink.events.contains_key("workbuddy:g1:a2"));
}

#[test]
fn the_same_folder_for_both_editions_is_read_once() {
    let root = tempfile::tempdir().unwrap();
    let source =
        WorkBuddySource::editions(Some(root.path().to_owned()), Some(root.path().to_owned()));
    assert_eq!(source.watch_roots(), [root.path().join("projects")]);
}

#[test]
fn edition_overrides_follow_cc_switch() {
    use std::path::{Path, PathBuf};
    let home = Path::new("/home/demo");
    let dirs = |config, ai| super::data_dirs(Some(home), config, ai);
    let path = |p: &str| Some(PathBuf::from(p));
    assert_eq!(
        dirs(None, None),
        (
            path("/home/demo/.workbuddy"),
            path("/home/demo/.workbuddy-ai")
        )
    );
    // WORKBUDDY_CONFIG_DIR belongs to China unless it names the Global folder.
    assert_eq!(
        dirs(Some("/data/wb"), None),
        (path("/data/wb"), path("/home/demo/.workbuddy-ai"))
    );
    assert_eq!(
        dirs(Some("/data/.WorkBuddy-AI"), None),
        (path("/home/demo/.workbuddy"), path("/data/.WorkBuddy-AI"))
    );
    // WORKBUDDY_AI_CONFIG_DIR is Global only and wins over the shared variable.
    assert_eq!(
        dirs(Some("/data/wb"), Some("/data/ai")),
        (path("/data/wb"), path("/data/ai"))
    );
    assert_eq!(
        dirs(Some("/data/.workbuddy-ai"), Some("/data/ai")),
        (path("/home/demo/.workbuddy"), path("/data/ai"))
    );
    assert_eq!(
        dirs(Some("  "), Some("")),
        (
            path("/home/demo/.workbuddy"),
            path("/home/demo/.workbuddy-ai")
        )
    );
    assert_eq!(
        super::data_dirs(None, None, Some("/data/ai")),
        (None, path("/data/ai"))
    );
}
