// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::fs::OpenOptions;
use std::io::Write;

use tokencup_model::{MemorySink, TokenCounts};

use super::*;

const CARRIERS: &str = include_str!("../../../../fixtures/pi/usage-carriers.jsonl");
const SUBAGENTS: &str = include_str!("../../../../fixtures/pi/subagents.jsonl");
const NEXT: &str = r#"{"type":"message","id":"next","timestamp":"2023-11-14T22:13:26Z","message":{"role":"assistant","model":"next-model","usage":{"input":50,"output":10}}}"#;

#[test]
fn parses_native_carriers_and_session_metadata() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("session.jsonl"), CARRIERS).unwrap();
    let source = PiSource::new(root.path());
    let mut sink = MemorySink::default();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(stats.events_inserted, 5);
    let session = &sink.sessions[&(Harness::Pi, "pi-demo".into())];
    assert_eq!(session.title.as_deref(), Some("Update the demo"));
    assert_eq!(session.last_active_ms, 1_700_000_005_000);
    let event = &sink.events["pi:assistant:1700000001500:request"];
    assert_eq!(event.cwd.as_deref(), Some("c:/work/demo-app"));
    assert_eq!(event.git_branch.as_deref(), Some("main"));
    assert_eq!(event.model, "actual-model");
    assert_eq!(event.latency_ms, Some(1500));
    assert!(event.timing_estimated);
    assert_eq!(event.tool_calls, 3);
    assert_eq!(event.tool_names, ["edit", "read"]);
    assert_eq!(event.cost_usd, None);
    assert_eq!(event.tokens.reasoning, 3);
    assert!(sink.events["pi:assistant:1700000005000:empty-error"].is_error);
    let mut total = TokenCounts::default();
    for event in sink.events.values() {
        total.add(&event.tokens);
    }
    assert_eq!(
        (
            total.input,
            total.output,
            total.cache_read,
            total.cache_write
        ),
        (37, 37, 12, 11)
    );
    assert_eq!(source.sync(&mut sink).files_changed, 0);
}

#[test]
fn handles_partial_append_and_rewrite_with_stable_ids() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    let source = PiSource::new(root.path());
    let mut sink = MemorySink::default();
    let mid = NEXT.len() / 2;
    fs::write(&path, format!("{CARRIERS}{}", &NEXT[..mid])).unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 5);
    writeln!(
        OpenOptions::new().append(true).open(&path).unwrap(),
        "{}",
        &NEXT[mid..]
    )
    .unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    assert_eq!(
        sink.events["pi:assistant:1700000006000:next"]
            .cwd
            .as_deref(),
        Some("c:/work/demo-app")
    );
    let header = CARRIERS.lines().next().unwrap();
    fs::write(&path, format!("{header}\n{}\n", NEXT.replace("50", "51"))).unwrap();
    let result = source.sync(&mut sink);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!((result.files_changed, result.events_inserted), (1, 0));
    assert_eq!(
        sink.events["pi:assistant:1700000006000:next"].tokens.input,
        51
    );
}

#[test]
fn official_extension_preserves_individual_and_summary_only_child_usage() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    fs::write(&path, SUBAGENTS).unwrap();
    let source = PiSource::new(root.path());
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 3);
    assert!(sink
        .events
        .values()
        .all(|event| event.is_subagent && event.cwd.is_none()));
    assert_eq!(
        sink.events
            .values()
            .filter(|event| event.model == "child-model")
            .count(),
        2
    );
    assert!(sink
        .events
        .values()
        .any(|event| event.model == "summary-model" && event.is_error));
    fs::copy(path, root.path().join("copy.jsonl")).unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 0);
}

#[test]
fn favors_discovered_child_logs_and_does_not_import_fork_history_twice() {
    let root = tempfile::tempdir().unwrap();
    let parent = root.path().join("parent.jsonl");
    let child = root.path().join("parent/run");
    fs::create_dir_all(&child).unwrap();
    let call = CARRIERS.lines().nth(2).unwrap();
    fs::write(
        &parent,
        format!(
            "{}\n{call}\n{}\n",
            CARRIERS.lines().next().unwrap(),
            serde_json::json!({
                "type":"message","id":"projection","timestamp":"2023-11-14T22:13:27Z",
                "message":{"role":"toolResult","usage":{"input":10},
                    "details":{"results":[{"sessionFile":child.join("child.jsonl")}]}}
            })
        ),
    )
    .unwrap();
    fs::write(
        child.join("child.jsonl"),
        format!(r#"{{"type":"session","id":"child"}}{0}{1}{0}"#, "\n", NEXT),
    )
    .unwrap();
    let fork = root.path().join("fork.jsonl");
    fs::write(&fork, format!(
        r#"{{"type":"session","id":"fork","timestamp":"2023-11-14T22:13:22Z","parentSession":"parent.jsonl"}}{0}{call}{0}"#,
        "\n",
    )).unwrap();
    let mut sink = MemorySink::default();
    let source = PiSource::new(root.path());
    assert_eq!(source.sync(&mut sink).events_inserted, 2);
    assert_eq!(
        sink.events["pi:assistant:1700000001500:request"].session_id,
        "pi-demo"
    );
    assert!(sink.events["pi:assistant:1700000006000:next"].is_subagent);
    fs::remove_file(parent).unwrap();
    let mut fresh = MemorySink::default();
    assert_eq!(source.sync(&mut fresh).events_inserted, 1);
    assert_eq!(
        fresh.events["pi:assistant:1700000001500:request"].session_id,
        "fork"
    );
}

#[test]
fn shared_directory_assigns_title_slot_files_to_omp_only() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("pi.jsonl"), CARRIERS).unwrap();
    fs::write(
        root.path().join("omp.jsonl"),
        include_str!("../../../../fixtures/omp/usage.jsonl"),
    )
    .unwrap();
    let mut sink = MemorySink::default();
    for (harness, events) in [(Harness::Pi, 5), (Harness::Omp, 2)] {
        let mut stats = SyncStats::default();
        SessionSource::new(root.path().into(), harness, Layout::Flat)
            .sync_root(&mut sink, &mut stats, true);
        assert_eq!((stats.files_scanned, stats.events_inserted), (1, events));
    }
    assert_eq!(sink.cursors.len(), 2);
    assert_eq!(sink.sessions.len(), 2);
}

#[test]
fn legacy_entries_keep_the_same_id_across_json_key_reordering() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("legacy.jsonl");
    let source = PiSource::new(root.path());
    let header = r#"{"type":"session","id":"legacy"}"#;
    let entry = r#"{"type":"message","timestamp":"2023-11-14T22:13:26Z","message":{"role":"assistant","usage":{"input":9,"output":2}}}"#;
    fs::write(&path, format!("{header}\n{entry}\n")).unwrap();
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    let changed = entry.replace(r#""input":9,"output":2"#, r#""output":2,"input":9"#);
    fs::write(&path, format!("{header}\n{changed}\n\n")).unwrap();
    let result = source.sync(&mut sink);
    assert_eq!((result.files_changed, result.events_inserted), (1, 0));
}

/// Pi 1.x keeps the whole Anthropic cache write in `cacheWrite` and its 1-hour part in
/// `cacheWrite1h`.
#[test]
fn splits_the_one_hour_cache_write() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("session.jsonl"),
        include_str!("../../../../fixtures/pi/cache-write-1h.jsonl"),
    )
    .unwrap();
    let mut sink = MemorySink::default();
    let stats = PiSource::new(root.path()).sync(&mut sink);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    let event = &sink.events["pi:assistant:1797321602000:a1"];
    assert_eq!(
        (
            event.tokens.input,
            event.tokens.cache_read,
            event.tokens.cache_write,
            event.tokens.cache_write_1h
        ),
        (100, 300, 300, 400)
    );
}

/// Pi's usage replay 1 parses only sessions with a 1-hour cache write.
#[test]
fn usage_replay_reads_only_sessions_with_a_one_hour_cache_write() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("cache.jsonl"),
        include_str!("../../../../fixtures/pi/cache-write-1h.jsonl"),
    )
    .unwrap();
    fs::write(root.path().join("plain.jsonl"), CARRIERS).unwrap();
    let source = PiSource::new(root.path());
    let mut sink = MemorySink::default();
    let stats =
        crate::common::with_replay_scope(crate::ReplayScope::Usage, || source.sync(&mut sink));
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!((stats.files_scanned, stats.files_changed), (2, 1));
    assert_eq!(sink.events.len(), 1);
    assert_eq!(
        sink.events["pi:assistant:1797321602000:a1"]
            .tokens
            .cache_write_1h,
        400
    );
}
