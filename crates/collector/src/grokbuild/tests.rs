// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::fs;
use std::io::Write;

use tokencup_model::{Harness, MemorySink, UsageSource};

use super::GrokBuildSource;
use crate::common::BATCH_BYTES;

const LOG: &str = include_str!("../../../../fixtures/grokbuild/updates.jsonl");
const SUMMARY: &str = include_str!("../../../../fixtures/grokbuild/summary.json");

#[test]
fn imports_completed_turns_at_face_value_and_recovers_partial_lines() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("sessions/demo/session-grok");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("updates.jsonl");
    fs::write(&path, &LOG[..LOG.len() - 1]).unwrap();
    let source = GrokBuildSource::new(root.path());
    let mut sink = MemorySink::default();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(stats.events_inserted, 4);
    let p1 = &sink.events["grokbuild:session-grok:p1:grok-demo"];
    assert_eq!(
        (
            p1.tokens.input,
            p1.tokens.output,
            p1.tokens.cache_read,
            p1.tokens.reasoning
        ),
        (200, 40, 1000, 7)
    );
    assert_eq!(p1.cwd, None);
    assert_eq!(p1.cost_usd, None);
    assert_eq!(p1.latency_ms, Some(500));
    assert_eq!(p1.tool_names, ["Read"]);
    let p2 = &sink.events["grokbuild:session-grok:p2:grok-demo"];
    assert_eq!(p2.ts_ms % 1000, 350);
    assert_eq!(p2.tokens.input, 100);
    assert!(p2.is_error);
    assert_eq!(
        sink.events["grokbuild:session-grok:p2:worker"].latency_ms,
        None
    );
    assert_eq!(source.sync(&mut sink).events_inserted, 0);

    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    assert_eq!(source.sync(&mut sink).files_changed, 0);
    fs::write(dir.join("summary.json"), SUMMARY).unwrap();
    let backfill = source.sync(&mut sink);
    assert!(backfill.errors.is_empty(), "{:?}", backfill.errors);
    assert_eq!(backfill.events_inserted, 0);
    let p1 = &sink.events["grokbuild:session-grok:p1:grok-demo"];
    assert_eq!(p1.cwd.as_deref(), Some("g:/work/grok-demo"));
    assert_eq!(p1.git_branch.as_deref(), Some("main"));
    let meta = &sink.sessions[&(Harness::Grokbuild, "session-grok".into())];
    assert_eq!(meta.title.as_deref(), Some("Fix synthetic build"));

    let archive = root.path().join("archived_sessions");
    fs::create_dir(&archive).unwrap();
    let moved = archive.join("session-grok");
    fs::rename(&dir, &moved).unwrap();
    let before = sink.events.clone();
    assert_eq!(source.sync(&mut sink).events_inserted, 0);
    assert_eq!(sink.events, before);

    let retained = LOG.lines().skip(4).collect::<Vec<_>>().join("\n") + "\n";
    fs::write(moved.join("updates.jsonl"), retained).unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 0);
    assert_eq!(sink.events, before);
}

#[test]
fn oversized_tool_payload_does_not_block_following_turns() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("sessions/session-grok");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("updates.jsonl");
    let mut file = fs::File::create(&path).unwrap();
    file.set_len(BATCH_BYTES * 2).unwrap();
    drop(file);
    let source = GrokBuildSource::new(root.path());
    let mut sink = MemorySink::default();
    let incomplete = source.sync(&mut sink);
    assert!(incomplete.errors.is_empty(), "{:?}", incomplete.errors);
    assert_eq!(incomplete.events_inserted, 0);

    file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(b"\n").unwrap();
    file.write_all(LOG.as_bytes()).unwrap();
    drop(file);
    let mut inserted = 0;
    // Each pass stops after two seconds, so a slow machine needs more of them.
    for _ in 0..50 {
        let completed = source.sync(&mut sink);
        assert!(completed.errors.is_empty(), "{:?}", completed.errors);
        inserted += completed.events_inserted;
        if completed.files_changed == 0 {
            break;
        }
    }
    assert_eq!(inserted, 5);
    assert_eq!(source.sync(&mut sink).files_changed, 0);
}
