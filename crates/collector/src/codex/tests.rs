use std::fs::{self, OpenOptions};
use std::io::Write;

use tokencup_model::{Harness, MemorySink, TokenCounts, UsageSource};

use super::CodexSource;

const ROLLOUT: &str = include_str!("../../../../fixtures/codex/counters-and-tools.jsonl");
const ARCHIVED: &str = include_str!("../../../../fixtures/codex/archived-subagent.jsonl");
const REWRITE: &str = include_str!("../../../../fixtures/codex/rewritten.jsonl");

#[test]
fn service_tier_separates_settings_from_usage_across_checkpoints() {
    let root = tempfile::tempdir().unwrap();
    let sessions = root.path().join("sessions");
    fs::create_dir(&sessions).unwrap();
    let path = sessions.join("rollout-tiers.jsonl");
    let mut file = fs::File::create(&path).unwrap();
    let mut sink = MemorySink::default();
    let lines = include_str!("../../../../fixtures/codex/service-tiers.jsonl");
    for line in lines.lines() {
        writeln!(file, "{line}").unwrap();
        let stats = CodexSource::new(root.path()).sync(&mut sink);
        assert!(stats.errors.is_empty());
    }
    let mut rows: Vec<_> = sink
        .events
        .values()
        .map(|event| (event.tokens.output, event.model.as_str()))
        .collect();
    rows.sort_unstable();
    assert_eq!(
        rows,
        [
            (11, "gpt-demo [Fast?]"),
            (12, "gpt-demo [Standard]"),
            (13, "gpt-demo [Fast]"),
            (14, "gpt-demo"),
            (15, "gpt-demo [Ultrafast?]"),
            (16, "gpt-demo [Ultrafast]"),
            (17, "gpt-demo"),
            (18, "gpt-demo [Flex]"),
            (19, "test [Fast] [Raw]"),
            (20, "gpt-demo-fast"),
            (21, "gpt-demo"), // explicit null clears the inherited turn preference
            (22, "gpt-demo [Fast?]"), // next turn still inherits the thread preference
            (23, "gpt-demo"), // cancel in the middle of a turn
            (24, "gpt-demo [Fast]"), // actual delivery takes priority
            (25, "gpt-demo"), // explicit thread reset wins over the fallback
        ]
    );
    let mut fresh = MemorySink::default();
    CodexSource::new(root.path()).sync(&mut fresh);
    assert_eq!(fresh.events, sink.events);
}

#[test]
#[ignore = "release-mode timing on 256 MB of synthetic rollouts"]
fn tier_scan_time() {
    let root = tempfile::tempdir().unwrap();
    let sessions = root.path().join("sessions");
    fs::create_dir(&sessions).unwrap();
    let text = ROLLOUT.repeat((64 << 20) / ROLLOUT.len());
    assert!(text.len() > 63 << 20);
    for name in 0..4 {
        fs::write(sessions.join(format!("rollout-{name}.jsonl")), &text).unwrap();
    }
    let source = CodexSource::new(root.path());
    let mut sink = MemorySink::default();
    for pass in ["first", "unchanged"] {
        let began = std::time::Instant::now();
        let stats =
            crate::common::with_replay_scope(crate::ReplayScope::Usage, || source.sync(&mut sink));
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);
        assert_eq!((stats.files_scanned, stats.files_changed), (4, 0));
        println!("{pass} pass over 256 MB: {:?}", began.elapsed());
    }
}

#[test]
fn usage_replay_parses_only_rollouts_with_an_accelerated_setting() {
    let root = tempfile::tempdir().unwrap();
    let sessions = root.path().join("sessions");
    fs::create_dir(&sessions).unwrap();
    let tiers = include_str!("../../../../fixtures/codex/service-tiers.jsonl");
    fs::write(sessions.join("rollout-tiers.jsonl"), tiers).unwrap();
    fs::write(sessions.join("rollout-plain.jsonl"), ROLLOUT).unwrap();
    // A default setting and a quoted one inside a prompt change nothing.
    let quoted = r#"{"timestamp":"2026-11-26T10:00:01Z","type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{"service_tier":"default"}}}
{"timestamp":"2026-11-26T10:00:02Z","type":"event_msg","payload":{"type":"user_message","message":"{\"service_tier\":\"priority\"}"}}
"#;
    let ordinary = sessions.join("rollout-quoted.jsonl");
    fs::write(&ordinary, format!("{quoted}{ROLLOUT}")).unwrap();
    // The setting is split between two reads of a large file.
    let padding = "x".repeat(256 * 1024 - 40);
    let large = format!(
        "{{\"type\":\"pad\",\"payload\":\"{padding}\"}}\n{}",
        tiers.replace("fictional-speed", "fictional-large")
    );
    assert!(large.len() > 256 * 1024);
    fs::write(sessions.join("rollout-split.jsonl"), large).unwrap();

    let source = CodexSource::new(root.path());
    let replay = |sink: &mut MemorySink| {
        crate::common::with_replay_scope(crate::ReplayScope::Usage, || source.sync(sink))
    };
    let mut sink = MemorySink::default();
    let stats = replay(&mut sink);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!((stats.files_scanned, stats.files_changed), (4, 2));
    // Only marked requests are written, with the ids of an ordinary pass.
    let mut full = MemorySink::default();
    source.sync(&mut full);
    full.events
        .retain(|_, event| tokencup_model::ServiceTier::split(&event.model).1.is_some());
    assert!(!sink.events.is_empty());
    assert_eq!(sink.events, full.events);

    // Finished files are not opened again until they grow.
    let (stats, reads) = crate::common::ReadControl::default().run(|| replay(&mut sink));
    assert_eq!((stats.files_changed, reads.transcript_opens), (0, 0));
    let mut file = OpenOptions::new().append(true).open(&ordinary).unwrap();
    for line in tiers.lines().skip(1).take(3) {
        writeln!(file, "{line}").unwrap();
    }
    drop(file);
    let stats = replay(&mut sink);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(stats.files_changed, 1);
}

#[test]
fn watched_appends_are_visible_on_the_next_pass_while_rewrites_remain_paced() {
    let root = tempfile::tempdir().unwrap();
    let relative = std::path::PathBuf::from("sessions/rollout-active.jsonl");
    let path = root.path().join(&relative);
    fs::create_dir(root.path().join("sessions")).unwrap();
    let source = CodexSource::changed_rollouts(root.path(), [relative].into());
    let control = crate::common::ReadControl::default();
    let mut sink = MemorySink::default();
    let mut file = fs::File::create(&path).unwrap();
    let lines = include_str!("../../../../fixtures/codex/service-tiers.jsonl");
    for line in lines.lines() {
        writeln!(file, "{line}").unwrap();
        let (stats, reads) = control.run(|| source.sync(&mut sink));
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);
        assert_eq!(stats.files_changed, 1);
        assert!(reads.retry_at.is_none());
    }
    let mut fresh = MemorySink::default();
    CodexSource::new(root.path()).sync(&mut fresh);
    assert_eq!(sink.events, fresh.events);
    assert_eq!(sink.events.len(), 15);
    let (_, same) = control.run(|| source.sync(&mut sink));
    assert_eq!(same.transcript_opens, 0);
    // A replacement file can be longer. Verify the checkpoint before
    // accepting its tail, and keep the original document throttle on reset.
    drop(file);
    fs::write(&path, format!("{REWRITE}{lines}")).unwrap();
    let (_, replacement) = control.run(|| source.sync(&mut sink));
    assert!(replacement.retry_at.is_some());
    assert_eq!(sink.events, fresh.events);
}

#[test]
fn capture_replay_skips_title_inputs_and_usage_events() {
    let root = tempfile::tempdir().unwrap();
    let sessions = root.path().join("sessions");
    fs::create_dir(&sessions).unwrap();
    fs::write(sessions.join("rollout-capture.jsonl"), ROLLOUT).unwrap();
    fs::write(root.path().join("state_10.sqlite"), "not a SQLite database").unwrap();
    let source = CodexSource::new(root.path());
    let mut sink = MemorySink::default();
    let stats =
        crate::common::with_replay_scope(crate::ReplayScope::Capture, || source.sync(&mut sink));
    assert!(stats.errors.is_empty());
    assert_eq!(stats.files_changed, 1);
    assert!(sink.events.is_empty());
    assert!(sink.sessions.is_empty());
}

#[test]
fn a_dated_rollout_keeps_its_checkpoint_when_archived() {
    let root = tempfile::tempdir().unwrap();
    let sessions = root.path().join("sessions/2026/11/26");
    let archives = root.path().join("archived_sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::create_dir(&archives).unwrap();
    let file = "rollout-2026-11-26T10-00-00-fixture.jsonl";
    let original = sessions.join(file);
    let archived = archives.join(file);
    fs::write(&original, ROLLOUT).unwrap();
    let source = CodexSource::new(root.path());
    let mut sink = MemorySink::default();
    assert!(source.sync(&mut sink).events_inserted > 0);
    for event in sink.events.values_mut() {
        event.latency_ms = Some(123);
    }
    fs::rename(original, archived).unwrap();
    let extra = archives.join("untouched.jsonl");
    fs::write(extra, ARCHIVED).unwrap();
    let targeted = CodexSource::changed_rollouts(
        root.path(),
        [
            std::path::PathBuf::from("sessions/2026/11/26").join(file),
            std::path::PathBuf::from("archived_sessions").join(file),
        ]
        .into(),
    );
    let (stats, reads) = crate::common::ReadControl::default().run(|| targeted.sync(&mut sink));
    assert!(stats.errors.is_empty());
    assert_eq!(stats.files_scanned, 1);
    assert_eq!(stats.events_inserted, 0);
    assert_eq!(stats.sessions_upserted, 1);
    assert_eq!(reads.transcript_opens, 1);
    assert!(sink
        .events
        .values()
        .all(|event| event.latency_ms == Some(123)));
    let (stats, reads) = crate::common::ReadControl::default().run(|| source.sync(&mut sink));
    assert!(stats.errors.is_empty());
    assert_eq!(stats.files_scanned, 2);
    assert_eq!(reads.transcript_opens, 1);
    let (stats, reads) = crate::common::ReadControl::default().run(|| source.sync(&mut sink));
    assert_eq!(stats.files_changed, 0);
    assert_eq!(stats.events_inserted, 0);
    assert_eq!(reads.transcript_opens, 0);
}

#[test]
fn names_refresh_without_rollout_changes_or_new_events() {
    let root = tempfile::tempdir().unwrap();
    let sessions = root.path().join("sessions");
    fs::create_dir(&sessions).unwrap();
    let rollout = sessions.join("rollout-demo.jsonl");
    fs::write(&rollout, ROLLOUT).unwrap();
    let source = CodexSource::new(root.path());
    let mut sink = MemorySink::default();
    let key = (Harness::Codex, "thread-demo".to_owned());
    assert!(source.sync(&mut sink).errors.is_empty());
    let original = sink.sessions[&key].clone();
    assert_eq!(
        original.title.as_deref(),
        Some("Improve the synthetic tests")
    );
    let events = sink.events.clone();
    let db = rusqlite::Connection::open(root.path().join("state_10.sqlite")).unwrap();
    db.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
    db.execute_batch(include_str!("../../../../fixtures/codex/thread-titles.sql"))
        .unwrap();
    // A retired schema version sorts after the active one lexically.
    fs::write(root.path().join("state_9.sqlite"), "retired").unwrap();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty());
    assert_eq!(stats.files_changed, 1);
    assert_eq!(stats.sessions_upserted, 1);
    assert_eq!(
        sink.sessions[&key].title.as_deref(),
        Some("Generated thread title")
    );

    db.execute(
        "UPDATE threads SET name = 'Database rename', updated_at_ms = 200",
        [],
    )
    .unwrap();
    assert!(source.sync(&mut sink).errors.is_empty());
    assert_eq!(
        sink.sessions[&key].title.as_deref(),
        Some("Database rename")
    );
    let index = root.path().join("session_index.jsonl");
    fs::write(
        &index,
        include_str!("../../../../fixtures/codex/session-index.jsonl"),
    )
    .unwrap();
    assert!(source.sync(&mut sink).errors.is_empty());
    assert_eq!(
        sink.sessions[&key].title.as_deref(),
        Some("Latest index rename")
    );

    db.execute(
        "UPDATE threads SET name = 'Unseen older name', updated_at_ms = 199",
        [],
    )
    .unwrap();
    fs::write(&index, "").unwrap();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty());
    assert_eq!(stats.events_inserted, 0);
    let mut expected = original;
    expected.title = Some("Database rename".into());
    assert_eq!(sink.sessions[&key], expected);
    assert_eq!(sink.events, events);
    assert_eq!(source.sync(&mut sink).sessions_upserted, 0);
}

#[test]
fn estimates_request_timing_across_a_tool_result_in_the_cursor() {
    let fixture = include_str!("../../../../fixtures/codex/request-timing.jsonl");
    let root = tempfile::tempdir().unwrap();
    let sessions = root.path().join("sessions");
    fs::create_dir(&sessions).unwrap();
    let path = sessions.join("rollout-timing.jsonl");
    let split = fixture
        .find(r#"{"timestamp":"2026-11-26T10:00:41Z""#)
        .unwrap();
    fs::write(&path, &fixture[..split]).unwrap();
    let source = CodexSource::new(root.path());
    let mut sink = MemorySink::default();
    let first = source.sync(&mut sink);
    assert!(first.errors.is_empty());
    assert_eq!(first.events_inserted, 1);

    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(&fixture.as_bytes()[split..])
        .unwrap();
    let appended = source.sync(&mut sink);
    assert!(appended.errors.is_empty());
    assert_eq!(appended.events_inserted, 3);
    for (time, expected) in [
        ("10:00:07", Some(5_000)),
        ("10:00:44", None),
        ("10:30:45", None),
        ("10:30:48", None),
    ] {
        let event = &sink.events[&format!("codex:thread-timing:2026-11-26T{time}Z:0")];
        assert_eq!(event.latency_ms, expected);
        assert_eq!(event.timing_estimated, expected.is_some());
        assert_eq!(event.ttft_ms, None);
    }
    let mut replay = MemorySink::default();
    assert!(source.sync(&mut replay).errors.is_empty());
    assert_eq!(replay.events, sink.events);
}

#[test]
fn usage_records_do_not_supply_a_missing_input_or_output() {
    let fixture = include_str!("../../../../fixtures/codex/request-reinvocation.jsonl");
    let root = tempfile::tempdir().unwrap();
    let sessions = root.path().join("sessions");
    fs::create_dir(&sessions).unwrap();
    let path = sessions.join("rollout-reinvocation.jsonl");
    let split = fixture
        .find(r#"{"timestamp":"2026-11-26T11:00:18Z""#)
        .unwrap();
    fs::write(&path, &fixture[..split]).unwrap();
    let source = CodexSource::new(root.path());
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);

    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(&fixture.as_bytes()[split..])
        .unwrap();
    let appended = source.sync(&mut sink);
    assert!(appended.errors.is_empty());
    assert_eq!(appended.events_inserted, 2);
    for (time, expected) in [
        ("11:00:10", None),
        ("11:00:25", Some(19_000)),
        ("11:00:35", None),
    ] {
        let event = &sink.events[&format!("codex:thread-reinvocation:2026-11-26T{time}Z:0")];
        assert_eq!(event.latency_ms, expected);
        assert_eq!(event.timing_estimated, expected.is_some());
        assert_eq!(event.ttft_ms, None);
    }
}

#[test]
fn delayed_count_uses_the_last_output_before_parallel_tool_results() {
    let fixture = include_str!("../../../../fixtures/codex/delayed-token-count.jsonl");
    let root = tempfile::tempdir().unwrap();
    let sessions = root.path().join("sessions");
    fs::create_dir(&sessions).unwrap();
    let path = sessions.join("rollout-delayed.jsonl");
    let split = fixture
        .find(r#"{"timestamp":"2026-12-07T10:00:24.764Z""#)
        .unwrap();
    fs::write(&path, &fixture[..split]).unwrap();
    let source = CodexSource::new(root.path());
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 0);
    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(&fixture.as_bytes()[split..])
        .unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 2);
    let first = &sink.events["codex:thread-delayed:2026-12-07T10:00:24.764Z:0"];
    assert_eq!(first.latency_ms, Some(24_384));
    assert_eq!(
        first.ts_ms,
        chrono::DateTime::parse_from_rfc3339("2026-12-07T10:00:24.384Z")
            .unwrap()
            .timestamp_millis()
    );
    assert!((first.tokens.output as f64 * 1000.0 / 24_384.0 - 47.0).abs() < 0.01);
    let second = &sink.events["codex:thread-delayed:2026-12-07T10:00:28.900Z:0"];
    assert_eq!(second.latency_ms, Some(4000));
}

#[test]
fn fork_and_compaction_do_not_reuse_inherited_or_compacted_input() {
    let fixture = [
        r#"{"timestamp":"2026-12-07T10:00:03Z","type":"session_meta","payload":{"id":"fork","model":"gpt-fixture","forked_from_id":"original"}}"#,
        r#"{"timestamp":"2026-12-07T10:00:00Z","type":"event_msg","payload":{"type":"turn_started"}}"#,
        r#"{"timestamp":"2026-12-07T10:00:01Z","type":"response_item","payload":{"type":"reasoning"}}"#,
        r#"{"timestamp":"2026-12-07T10:00:02Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"output_tokens":100}}}}"#,
        r#"{"timestamp":"2026-12-07T10:00:04Z","type":"response_item","payload":{"type":"reasoning"}}"#,
        r#"{"timestamp":"2026-12-07T10:00:05Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"output_tokens":150}}}}"#,
        r#"{"timestamp":"2026-12-07T10:00:06Z","type":"event_msg","payload":{"type":"turn_started"}}"#,
        r#"{"timestamp":"2026-12-07T10:00:07Z","type":"compacted"}"#,
        r#"{"timestamp":"2026-12-07T10:00:08Z","type":"response_item","payload":{"type":"message","role":"assistant"}}"#,
        r#"{"timestamp":"2026-12-07T10:00:09Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"output_tokens":200}}}}"#,
    ];
    let events = super::parser::State::default().parse(
        fixture.into_iter().map(str::to_owned).collect(),
        None,
        &mut Default::default(),
    );
    assert_eq!(events.len(), 2);
    assert!(events
        .iter()
        .all(|event| event.tokens.output == 50 && event.latency_ms.is_none()));
}

#[test]
fn continues_usage_and_tools_across_passes_then_replays_after_archiving() {
    let root = tempfile::tempdir().unwrap();
    let day = root.path().join("sessions/2026/11/26");
    fs::create_dir_all(&day).unwrap();
    let path = day.join("rollout-demo.jsonl");
    let offset = ROLLOUT.find(ROLLOUT.lines().nth(11).unwrap()).unwrap();
    fs::write(&path, &ROLLOUT[..offset]).unwrap();

    let mut sink = MemorySink::default();
    let source = CodexSource::new(root.path());
    assert_eq!(
        source.watch_roots(),
        vec![
            root.path().join("sessions"),
            root.path().join("archived_sessions")
        ]
    );
    let first = source.sync(&mut sink);
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.events_inserted, 1);
    let first_id = "codex:thread-demo:2026-11-26T10:00:08Z:0";
    let event = &sink.events[first_id];
    assert_eq!(event.cwd.as_deref(), Some("g:/work/demo"));
    assert_eq!(event.git_branch.as_deref(), Some("main"));
    assert_eq!(event.model, "gpt-demo");
    assert_eq!(event.tool_calls, 4);
    assert_eq!(event.tool_names, ["local_shell_call", "patch", "read"]);
    assert_eq!(
        event.tokens,
        TokenCounts {
            input: 20,
            cache_read: 80,
            output: 20,
            reasoning: 10,
            ..TokenCounts::default()
        }
    );

    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&ROLLOUT.as_bytes()[offset..])
        .unwrap();
    let second = source.sync(&mut sink);
    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert_eq!(second.events_inserted, 2);
    let event = &sink.events["codex:thread-demo:2026-11-26T10:00:14Z:0"];
    assert_eq!(event.cwd.as_deref(), Some("/work/other"));
    assert_eq!(event.git_branch.as_deref(), Some("main"));
    assert_eq!(event.model, "gpt-demo-next");
    assert_eq!(event.tool_names, ["next-tool"]);
    assert_eq!(event.tool_calls, 1);
    assert!(event.is_error);
    assert_eq!(
        event.tokens,
        TokenCounts {
            input: 9,
            cache_read: 11,
            output: 4,
            reasoning: 3,
            ..TokenCounts::default()
        }
    );
    let event = &sink.events["codex:thread-demo:2026-11-26T10:00:15Z:0"];
    assert_eq!(event.tokens.input, 0);
    assert_eq!(event.tokens.cache_read, 40);
    assert_eq!(event.tokens.output, 7);
    assert_eq!(event.tokens.reasoning, 1);
    assert!(!event.is_error);
    let session_key = (Harness::Codex, "thread-demo".to_owned());
    assert_eq!(
        sink.sessions[&session_key].title.as_deref(),
        Some("Improve the synthetic tests")
    );
    let unchanged = source.sync(&mut sink);
    assert_eq!(unchanged.files_changed, 0);
    assert_eq!(unchanged.events_inserted, 0);

    let archive = root.path().join("archived_sessions");
    fs::create_dir(&archive).unwrap();
    let moved = archive.join("rollout-demo.jsonl");
    fs::rename(&path, &moved).unwrap();
    let events_before = sink.events.clone();
    let replay = source.sync(&mut sink);
    assert!(replay.errors.is_empty(), "{:?}", replay.errors);
    assert_eq!(replay.events_inserted, 0);
    assert_eq!(events_before, sink.events);
    assert_eq!(
        sink.sessions[&session_key].source_path.as_deref(),
        moved.to_str()
    );

    fs::write(&moved, REWRITE).unwrap();
    let rewrite = source.sync(&mut sink);
    assert!(rewrite.errors.is_empty(), "{:?}", rewrite.errors);
    assert_eq!(rewrite.events_inserted, 0);
    let event = &sink.events[first_id];
    assert_eq!(event.cwd, None);
    assert_eq!(event.git_branch, None);
    assert_eq!(event.tokens.input, 2);
    assert_eq!(event.tokens.output, 5);
    assert_eq!(event.tool_calls, 0);
}

#[test]
fn archives_preserve_subagents_and_separate_last_only_events_at_the_same_timestamp() {
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("archived_sessions");
    fs::create_dir(&archive).unwrap();
    fs::write(archive.join("rollout-child.jsonl"), ARCHIVED).unwrap();

    let mut sink = MemorySink::default();
    let source = CodexSource::new(root.path());
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(stats.events_inserted, 3);
    let first = &sink.events["codex:thread-child:2026-11-26T10:00:03Z:0"];
    let second = &sink.events["codex:thread-child:2026-11-26T10:00:03Z:1"];
    assert!(first.is_subagent && second.is_subagent);
    assert_eq!(first.model, "gpt-worker");
    assert_eq!(first.cwd, None);
    assert!(!first.is_error);
    assert!(second.is_error);
    assert!(sink
        .events
        .contains_key("codex:thread-child:2026-11-26T10:00:03.100Z:ordinal:5"));
    let session = &sink.sessions[&(Harness::Codex, "thread-child".to_owned())];
    assert_eq!(session.title.as_deref(), Some("Investigate tests"));
    assert_eq!(source.sync(&mut sink).events_inserted, 0);
}
