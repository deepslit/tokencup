use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
    time::Instant,
};
use tokencup_collector::remote::RemoteSource;
use tokencup_model::{Harness, MemorySink, TimeRange, UsageSource};
use tokencup_store::{sync_live_source, Store};

const DATA: &str = include_str!("../../../fixtures/remote/results.jsonl");

fn capture(dir: &Path, tool: &str, input: &str, run: &str) -> bool {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tokencup"))
        .env("TOKENCUP_DATA_DIR", dir)
        .args([
            "remote",
            tool,
            "--tee",
            "--at-ms",
            "1797777777000",
            "--run-id",
            run,
            "--model",
            "test-model",
            "--caller",
            "codex:parent",
            "--session",
            "test-remote",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.stdout, input.as_bytes());
    assert!(!String::from_utf8_lossy(&result.stderr).contains("private-example"));
    result.status.success()
}

#[test]
fn remote_formats_use_disjoint_buckets_and_drop_content() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let lines: Vec<_> = DATA.lines().collect();
    for (tool, start, end) in [
        ("agy", 0, 2),
        ("codex", 2, 4),
        ("claude", 4, 5),
        ("opencode", 5, 6),
        ("copilot", 6, 7),
        ("pi", 7, 9),
        ("omp", 7, 9),
        ("gemini", 9, 10),
    ] {
        let input = lines[start..end].join("\n");
        assert!(capture(dir, tool, &input, "run1"), "{tool}");
        let h = Harness::parse(tool);
        let source = RemoteSource::new(&dir.join("tokencup.db"), h);
        let mut sink = MemorySink::default();
        let stats = source.sync(&mut sink);
        assert_eq!(stats.events_inserted, 1, "{tool}: {stats:?}");
        let e = sink.events.values().next().unwrap();
        assert_eq!(e.session_id, "remote:test-remote");
        assert_eq!(e.model, "test-model");
        let t = e.tokens;
        assert_eq!((t.total(), t.cache_read, t.output), (20, 5, 7));
        if tool == "claude" {
            assert_eq!((t.cache_write, t.cache_write_1h), (1, 2));
        } else {
            assert_eq!(t.reasoning, 3);
        }
        let saved = std::fs::read_to_string(&source.watch_roots()[0]).unwrap();
        assert!(!saved.contains("private-example"));
        assert!(sink
            .sessions
            .values()
            .next()
            .unwrap()
            .title
            .as_ref()
            .unwrap()
            .contains("codex:parent"));
    }
}

#[test]
fn remote_replay_and_resume_are_distinct_in_sqlite() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("tokencup.db");
    let mut store = Store::open(&db).unwrap();
    let source = RemoteSource::new(&db, Harness::Antigravity);
    let input = DATA.lines().nth(1).unwrap();
    for (run, expected) in [("first", 1), ("first", 0), ("resumed", 1)] {
        assert!(capture(dir, "agy", input, run));
        let stats = sync_live_source(&mut store, &source).unwrap();
        assert!(stats.errors.is_empty(), "{stats:?}");
        assert_eq!(stats.events_inserted, expected);
    }
    assert_eq!(
        store
            .event_count(TimeRange {
                from_ms: 1797777777000,
                to_ms: 1797777777001
            })
            .unwrap(),
        2
    );
    assert!(store
        .get_session(Harness::Antigravity, "remote:test-remote")
        .unwrap()
        .is_some());
    let start = Instant::now();
    for _ in 0..100 {
        assert_eq!(
            sync_live_source(&mut store, &source).unwrap().files_changed,
            0
        );
    }
    eprintln!("100 unchanged remote syncs: {:?}", start.elapsed());
}

#[test]
fn remote_partial_tail_does_not_swallow_the_next_result() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let source = RemoteSource::new(&dir.join("tokencup.db"), Harness::Antigravity);
    let input = DATA.lines().nth(1).unwrap();
    assert!(capture(dir, "agy", input, "one"));
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    let path = &source.watch_roots()[0];
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(b"{")
        .unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 0);
    assert!(capture(dir, "agy", input, "two"));
    let stats = source.sync(&mut sink);
    assert_eq!(stats.errors.len(), 1);
    assert_eq!(sink.events.len(), 2);
    assert!(source.sync(&mut sink).errors.is_empty());
}

#[test]
fn remote_non_usage_and_invalid_totals_are_not_saved() {
    let tmp = tempfile::tempdir().unwrap();
    for input in [
        DATA.lines().next().unwrap(),
        r#"{"conversation_id":"test","usage":{"input_tokens":1,"output_tokens":2,"total_tokens":5}}"#,
        "{",
    ] {
        assert!(!capture(tmp.path(), "agy", input, "test"));
    }
    assert!(!tmp.path().join("remote-usage").exists());
}
