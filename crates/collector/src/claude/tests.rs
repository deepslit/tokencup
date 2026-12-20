use std::fs::{self, OpenOptions};
use std::io::Write;

use tokencup_model::{Harness, MemorySink, TokenCounts, UsageSource};

use super::ClaudeSource;

const STREAM: &str = include_str!("../../../../fixtures/claude/streaming.jsonl");
const WORKER: &str = include_str!("../../../../fixtures/claude/subagent.jsonl");
const REWRITE: &str = include_str!("../../../../fixtures/claude/rewritten.jsonl");
const TITLES: &str = include_str!("../../../../fixtures/claude/session-titles.jsonl");

#[test]
fn service_tier_survives_stream_fragments_without_leaking_to_another_response() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("projects/demo");
    fs::create_dir_all(&project).unwrap();
    let mut file = fs::File::create(project.join("tiers.jsonl")).unwrap();
    let mut sink = MemorySink::default();
    for line in include_str!("../../../../fixtures/claude/service-tiers.jsonl").lines() {
        writeln!(file, "{line}").unwrap();
        let stats = ClaudeSource::new(root.path()).sync(&mut sink);
        assert!(stats.errors.is_empty());
    }
    assert_eq!(sink.events.len(), 5);
    for (id, output, model) in [
        ("a", 22, "claude-opus-demo [Fast]"),
        ("b", 33, "claude-opus-demo [Fast]"),
        ("c", 44, "claude-opus-demo [Standard]"),
        ("d", 55, "claude-opus-demo"),
        ("e", 66, "claude-opus-demo"),
    ] {
        let event = &sink.events[&format!("claude:{id}")];
        assert_eq!(event.model, model);
        assert_eq!(event.tokens.output, output);
    }
    let mut fresh = MemorySink::default();
    ClaudeSource::new(root.path()).sync(&mut fresh);
    assert_eq!(fresh.events, sink.events);
}

#[test]
fn live_checkpoint_does_not_skip_replay() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("projects/demo");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("fixture.jsonl"), STREAM).unwrap();
    let source = ClaudeSource::new(root.path());
    let mut live = MemorySink::default();
    let mut replay = MemorySink::default();
    let control = crate::common::ReadControl::default();
    let (first, _) = control.run(|| source.sync(&mut live));
    assert_eq!(first.files_changed, 1);
    let (next, _) = control.run(|| source.sync(&mut live));
    assert_eq!(next.files_changed, 0);
    let (replayed, _) =
        control.run(|| crate::common::with_parser_replay(2, || source.sync(&mut replay)));
    assert_eq!(replayed.files_changed, 1);
    assert_eq!(live.events, replay.events);
}

#[test]
fn oversized_assistant_keeps_usage_and_following_events() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("projects/demo");
    fs::create_dir_all(&project).unwrap();
    let path = project.join("oversized.jsonl");
    let mut file = fs::File::create(&path).unwrap();
    let mut lines = STREAM.lines();
    for line in lines.by_ref().take(4) {
        writeln!(file, "{line}").unwrap();
    }
    let first = lines.next().unwrap();
    let (head, tail) = first.split_once("Synthetic thinking").unwrap();
    file.write_all(head.as_bytes()).unwrap();
    let chunk = [b'x'; 64 * 1024];
    for _ in 0..320 {
        file.write_all(&chunk).unwrap();
    }
    writeln!(file, "{tail}").unwrap();
    for line in lines {
        writeln!(file, "{line}").unwrap();
    }
    drop(file);
    let mut sink = MemorySink::default();
    let control = crate::common::ReadControl::default();
    let mut oversized = 0;
    let mut skipped = 0;
    for _ in 0..5 {
        // Only the usage sink carries parser state to a new source instance.
        let source = ClaudeSource::new(root.path());
        let (stats, outcome) = control.run(|| source.sync(&mut sink));
        assert!(stats.errors.is_empty());
        if outcome.oversized_records == 1 {
            assert_eq!(sink.events["claude:msg_stream"].tokens.output, 50);
        }
        oversized += outcome.oversized_records;
        skipped += outcome.skipped_records;
    }
    assert_eq!((oversized, skipped), (1, 0));
    let baseline = tempfile::tempdir().unwrap();
    let baseline_project = baseline.path().join("projects/demo");
    fs::create_dir_all(&baseline_project).unwrap();
    fs::write(baseline_project.join("oversized.jsonl"), STREAM).unwrap();
    let mut expected = MemorySink::default();
    let original = ClaudeSource::new(baseline.path()).sync(&mut expected);
    assert!(original.errors.is_empty());
    assert_eq!(sink.events, expected.events);
}

#[test]
fn names_follow_priority_on_tail_and_legacy_cursors() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("projects/demo");
    fs::create_dir_all(&project).unwrap();
    let path = project.join("title-demo.jsonl");
    let source = ClaudeSource::new(root.path());
    let mut sink = MemorySink::default();
    let key = (Harness::Claude, "title-demo".to_owned());
    let mut lines = TITLES.split_inclusive('\n');
    for expected in [
        "Initial synthetic prompt",
        "Generated agent name",
        "Generated summary",
        "First custom title",
        "Latest custom title",
        "Latest custom title",
        "Latest custom title",
    ] {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(lines.next().unwrap().as_bytes())
            .unwrap();
        let stats = source.sync(&mut sink);
        assert!(stats.errors.is_empty());
        assert_eq!(stats.events_inserted, 0);
        let session = &sink.sessions[&key];
        assert_eq!(session.title.as_deref(), Some(expected));
        assert_eq!(session.started_ms, session.last_active_ms);
    }
    // Ensure legacy recovery can cross a record wider than a backfill chunk.
    writeln!(
        OpenOptions::new().append(true).open(&path).unwrap(),
        "{{\"type\":\"system\",\"data\":\"{}\"}}",
        "x".repeat(140_000)
    )
    .unwrap();
    assert!(source.sync(&mut sink).errors.is_empty());
    let cursor = sink.cursors.values_mut().next().unwrap();
    let mut legacy: serde_json::Value =
        serde_json::from_str(cursor.parser_state.as_deref().unwrap()).unwrap();
    legacy.as_object_mut().unwrap().remove("names");
    // Keep the existing timeline marker first in the legacy cursor.
    cursor.parser_state = Some(format!(
        "{{\"turns\":{},{}",
        legacy.as_object_mut().unwrap().remove("turns").unwrap(),
        &legacy.to_string()[1..]
    ));
    sink.sessions.get_mut(&key).unwrap().title = Some("Initial synthetic prompt".into());
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty());
    assert_eq!(stats.events_inserted, 0);
    assert_eq!(
        sink.sessions[&key].title.as_deref(),
        Some("Latest custom title")
    );
    assert_eq!(source.sync(&mut sink).sessions_upserted, 0);
}

#[test]
fn estimates_from_user_and_tool_inputs_across_assistant_blocks() {
    let fixture = include_str!("../../../../fixtures/claude/request-timing.jsonl");
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("projects/demo");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("timing.jsonl"), fixture).unwrap();
    let mut sink = MemorySink::default();
    let stats = ClaudeSource::new(root.path()).sync(&mut sink);
    assert!(stats.errors.is_empty());
    assert_eq!(stats.events_inserted, 3);
    assert_eq!(sink.events["claude:timed"].latency_ms, Some(40_000));
    assert!(sink.events["claude:timed"].timing_estimated);
    assert_eq!(sink.events["claude:timed"].ttft_ms, None);
    assert_eq!(sink.events["claude:idle"].latency_ms, None);
    let from_tool = &sink.events["claude:from-tool"];
    assert_eq!(from_tool.latency_ms, Some(40_000));
    assert!(from_tool.timing_estimated);
    assert_eq!(from_tool.ttft_ms, None);
}

#[test]
fn streams_and_deduplicates_across_passes() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("projects/G--work-synthetic");
    fs::create_dir_all(&project).unwrap();
    let path = project.join("session-main.jsonl");
    let block = STREAM.lines().nth(6).unwrap();
    let offset = STREAM.find(block).unwrap() + block.len() / 2;
    fs::write(&path, &STREAM[..offset]).unwrap();

    let mut sink = MemorySink::default();
    let source = ClaudeSource::new(root.path());
    assert_eq!(source.watch_roots(), vec![root.path().join("projects")]);
    let first = source.sync(&mut sink);
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.events_inserted, 1);
    assert_eq!(sink.events["claude:msg_stream"].tokens.output, 50);
    let session_key = (Harness::Claude, "session-main".to_owned());
    assert_eq!(
        sink.sessions[&session_key].title.as_deref(),
        Some("Fix the synthetic build")
    );
    assert_eq!(
        sink.cursors.values().next().unwrap().byte_offset,
        STREAM.find(block).unwrap() as u64
    );

    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&STREAM.as_bytes()[offset..])
        .unwrap();
    let second = source.sync(&mut sink);
    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert_eq!(second.events_inserted, 1);
    let event = &sink.events["claude:msg_stream"];
    assert_eq!(event.cwd.as_deref(), Some("g:/work/synthetic"));
    assert_eq!(event.git_branch.as_deref(), Some("main"));
    assert_eq!(
        event.tokens,
        TokenCounts {
            input: 7,
            output: 30,
            cache_read: 40,
            cache_write: 20,
            cache_write_1h: 10,
            ..TokenCounts::default()
        }
    );
    assert!(event.timing_estimated);
    assert_eq!(event.latency_ms, Some(6000));
    assert_eq!(event.ttft_ms, Some(2000));
    assert_eq!(event.tool_calls, 3);
    assert_eq!(event.tool_names, ["Bash", "Read"]);
    assert!(sink.events["claude:msg_error"].is_error);
    assert_eq!(
        sink.events["claude:msg_error"].git_branch.as_deref(),
        Some("fix/test")
    );
    assert_eq!(
        sink.sessions[&session_key].title.as_deref(),
        Some("Build repaired")
    );
    assert_eq!(source.sync(&mut sink).files_changed, 0);
    assert_eq!(source.sync(&mut sink).events_inserted, 0);

    let mut replay = MemorySink::default();
    assert_eq!(source.sync(&mut replay).events_inserted, 2);
    assert_eq!(replay.events, sink.events);
    assert_eq!(replay.sessions, sink.sessions);

    fs::write(&path, REWRITE).unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 0);
    let event = &sink.events["claude:msg_stream"];
    assert_eq!(event.tokens.output, 8);
    assert_eq!(event.cwd, None);
    assert_eq!(event.tool_calls, 0);
    assert_eq!(event.latency_ms, None);
}

#[test]
fn scans_subagents_and_workflow_files_without_overwriting_the_main_title() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("projects/G--work-synthetic");
    let subagents = project.join("session-main/subagents");
    let workflow = subagents.join("workflows/wf_example/nested");
    fs::create_dir_all(&workflow).unwrap();
    let main = project.join("session-main.jsonl");
    fs::write(&main, STREAM).unwrap();
    fs::write(subagents.join("worker.jsonl"), WORKER).unwrap();
    fs::write(
        workflow.join("worker.jsonl"),
        WORKER.replace("msg_worker", "msg_workflow"),
    )
    .unwrap();

    let source = ClaudeSource::new(root.path());
    let mut sink = MemorySink::default();
    let first = source.sync(&mut sink);
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.files_scanned, 3);
    assert_eq!(first.events_inserted, 4);
    assert!(sink.events["claude:msg_worker"].is_subagent);
    assert!(sink.events["claude:msg_workflow"].is_subagent);
    assert_eq!(sink.events["claude:msg_worker"].session_id, "session-main");
    assert!(!sink.events["claude:msg_stream"].is_subagent);
    assert_eq!(sink.sessions.len(), 1);
    let session = &sink.sessions[&(Harness::Claude, "session-main".to_owned())];
    assert_eq!(session.title.as_deref(), Some("Build repaired"));
    assert_eq!(
        session.source_path.as_deref().map(std::path::Path::new),
        Some(main.as_path())
    );
    assert_eq!(
        session.last_active_ms,
        sink.events["claude:msg_worker"].ts_ms
    );
}

#[test]
fn title_skips_wrappers_and_redacts_recognizable_credentials() {
    assert_eq!(
        super::prompt_title(
            "<environment_context>cwd</environment_context> Review sk-demoabcdefghijkl"
        ),
        Some("Review [redacted]".to_owned())
    );
    let title = super::prompt_title(&"测".repeat(150)).unwrap();
    assert_eq!(title.chars().count(), 120);
}

#[test]
fn full_scan_reopens_same_length_replacement_after_rotation() -> std::io::Result<()> {
    let root = tempfile::tempdir()?;
    let project = root.path().join("projects/demo");
    fs::create_dir_all(&project)?;
    let path = project.join("session.jsonl");
    let source = ClaudeSource::new(root.path());
    let mut sink = MemorySink::default();
    for (index, id) in ["msg_stream", "msg_second", "msg_edited"]
        .into_iter()
        .enumerate()
    {
        if index == 1 {
            fs::rename(&path, project.join("session.old"))?;
        }
        fs::write(&path, STREAM.replace("msg_stream", id))?;
        OpenOptions::new().write(true).open(&path)?.set_modified(
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_780_000_000 + index as u64),
        )?;
        let (stats, reads) = crate::common::ReadControl::default().run(|| source.sync(&mut sink));
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);
        assert_eq!((stats.files_changed, reads.transcript_opens), (1, 1));
        assert!(sink.events.contains_key(&format!("claude:{id}")));
    }
    Ok(())
}

#[test]
fn is_transcript_and_changed_transcripts_match_full_nested_workflow_discovery() {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    assert!(ClaudeSource::is_transcript(Path::new(
        "project/thread.jsonl"
    )));
    assert!(ClaudeSource::is_transcript(Path::new(
        "project/thread/subagents/agent-a.jsonl"
    )));
    assert!(ClaudeSource::is_transcript(Path::new(
        "project/thread/subagents/workflows/f1/nested/agent-a.jsonl"
    )));
    for rejected in [
        "thread.jsonl",
        "project/thread/orphan.jsonl",
        "project/thread/other/agent-a.jsonl",
        "project/thread/teams/f1/agent-a.jsonl",
        "project/thread/subagents/workflows/f1/nested/agent-a.json",
        "../outside.jsonl",
        "project/thread/subagents/../../outside.jsonl",
        "./project/thread.jsonl",
        "/tmp/project/thread.jsonl",
    ] {
        assert!(
            !ClaudeSource::is_transcript(Path::new(rejected)),
            "expected rejected path: {rejected}"
        );
    }

    let root = tempfile::tempdir().unwrap();
    let projects = root.path().join("projects");
    let main_rel = PathBuf::from("project/thread.jsonl");
    let nested_rel = PathBuf::from("project/thread/subagents/workflows/f1/nested/agent-a.jsonl");
    let main_path = projects.join("project").join("thread.jsonl");
    let nested_path = projects
        .join("project")
        .join("thread")
        .join("subagents")
        .join("workflows")
        .join("f1")
        .join("nested")
        .join("agent-a.jsonl");
    fs::create_dir_all(nested_path.parent().unwrap()).unwrap();

    // Pass 1 (stream partial on main + nested subagent without inline sessionId,
    // verifying watch derives parent "thread" from the nested path).
    let partial_main = concat!(
        r#"{"type":"user","sessionId":"thread","cwd":"/work/demo","timestamp":"2026-11-26T10:00:00Z","message":{"content":"Main prompt"}}"#,
        "\n",
        r#"{"type":"assistant","sessionId":"thread","timestamp":"2026-11-26T10:00:01Z","message":{"id":"msg_stream_watch","model":"claude-opus-demo","usage":{"input_tokens":10,"output_tokens":50}}}"#,
        "\n",
    );
    let initial_nested = concat!(
        r#"{"type":"user","timestamp":"2026-11-26T10:00:02Z","isSidechain":true,"message":{"content":"Nested worker prompt"}}"#,
        "\n",
        r#"{"type":"assistant","timestamp":"2026-11-26T10:00:03Z","message":{"id":"msg_nested_1","model":"claude-haiku-demo","stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":15}}}"#,
        "\n",
        r#"{"type":"assistant","timestamp":"2026-11-26T10:00:04Z","message":{"id":"msg_mirrored","model":"claude-opus-demo","stop_reason":"end_turn","usage":{"input_tokens":12,"output_tokens":24}}}"#,
        "\n",
    );
    fs::write(&main_path, partial_main).unwrap();
    fs::write(&nested_path, initial_nested).unwrap();

    let watched = ClaudeSource::changed_transcripts(
        projects.clone(),
        BTreeSet::from([main_rel.clone(), nested_rel.clone()]),
    );
    let mut sink = MemorySink::default();
    let pass1 = watched.sync(&mut sink);
    assert!(pass1.errors.is_empty(), "{:?}", pass1.errors);
    assert_eq!(pass1.files_scanned, 2);
    assert_eq!(pass1.events_inserted, 3);
    assert_eq!(sink.events["claude:msg_nested_1"].session_id, "thread");
    assert!(sink.events["claude:msg_nested_1"].is_subagent);
    assert_eq!(sink.events["claude:msg_stream_watch"].tokens.output, 50);

    // Pass 2 (no-change pass).
    let noop = watched.sync(&mut sink);
    assert!(noop.errors.is_empty(), "{:?}", noop.errors);
    assert_eq!((noop.files_changed, noop.events_inserted), (0, 0));

    // Pass 3 (final arrives on main, plus main mirrors msg_mirrored, plus append on nested).
    {
        let mut f = OpenOptions::new().append(true).open(&main_path).unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","sessionId":"thread","timestamp":"2026-11-26T10:00:05Z","message":{{"id":"msg_stream_watch","model":"claude-opus-demo","stop_reason":"end_turn","usage":{{"input_tokens":10,"output_tokens":30}}}}}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","sessionId":"thread","timestamp":"2026-11-26T10:00:06Z","message":{{"id":"msg_mirrored","model":"claude-opus-demo","stop_reason":"end_turn","usage":{{"input_tokens":12,"output_tokens":24}}}}}}"#
        )
        .unwrap();
    }
    {
        let mut f = OpenOptions::new().append(true).open(&nested_path).unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","timestamp":"2026-11-26T10:00:07Z","message":{{"id":"msg_nested_2","model":"claude-haiku-demo","stop_reason":"end_turn","usage":{{"input_tokens":6,"output_tokens":18}}}}}}"#
        )
        .unwrap();
    }
    let pass3 = watched.sync(&mut sink);
    assert!(pass3.errors.is_empty(), "{:?}", pass3.errors);
    assert_eq!(pass3.files_changed, 2);
    // Only msg_nested_2 is new; msg_stream_watch and msg_mirrored update in place (no double-billing).
    assert_eq!(pass3.events_inserted, 1);
    assert_eq!(sink.events.len(), 4);
    assert_eq!(sink.events["claude:msg_stream_watch"].tokens.output, 30);
    assert!(!sink.events["claude:msg_mirrored"].is_subagent);
    assert_eq!(sink.events["claude:msg_nested_2"].session_id, "thread");
    assert!(sink.events["claude:msg_nested_2"].is_subagent);

    // Pass 4 (late streaming partial arrives AFTER final on main -> must not overwrite or double-bill).
    {
        let mut f = OpenOptions::new().append(true).open(&main_path).unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","sessionId":"thread","timestamp":"2026-11-26T10:00:08Z","message":{{"id":"msg_stream_watch","model":"claude-opus-demo","usage":{{"input_tokens":10,"output_tokens":99}}}}}}"#
        )
        .unwrap();
    }
    let pass4 =
        ClaudeSource::changed_transcripts(projects, BTreeSet::from([main_rel])).sync(&mut sink);
    assert!(pass4.errors.is_empty(), "{:?}", pass4.errors);
    assert_eq!(pass4.events_inserted, 0);
    assert_eq!(sink.events["claude:msg_stream_watch"].tokens.output, 30);

    // Main session metadata must not be overwritten by the nested subagent.
    assert_eq!(sink.sessions.len(), 1);
    let session = &sink.sessions[&(Harness::Claude, "thread".to_owned())];
    assert_eq!(session.title.as_deref(), Some("Main prompt"));
    let expected_main = std::path::absolute(&main_path).unwrap();
    assert_eq!(session.source_path.as_deref(), expected_main.to_str());

    // Full replay on a fresh sink must match incremental watched results identically.
    let mut replay = MemorySink::default();
    let full = ClaudeSource::new(root.path()).sync(&mut replay);
    assert!(full.errors.is_empty(), "{:?}", full.errors);
    assert_eq!(full.files_scanned, 2);
    assert_eq!(replay.events, sink.events);
    assert_eq!(replay.sessions, sink.sessions);
}

#[test]
fn changed_transcripts_rejects_outside_roots_and_symlinks() {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("secret.jsonl");
    fs::write(&outside_file, WORKER).unwrap();

    let projects = root.path().join("projects");
    let nested_dir = projects
        .join("proj")
        .join("thread")
        .join("subagents")
        .join("workflows")
        .join("f1");
    fs::create_dir_all(&nested_dir).unwrap();

    let base_bad_paths = [
        PathBuf::from("../secret.jsonl"),
        PathBuf::from("proj/thread/subagents/../../../../secret.jsonl"),
        outside_file.clone(),
    ];

    #[cfg(unix)]
    let symlink_bad_paths = {
        use std::os::unix::fs::symlink;
        let linked_file = nested_dir.join("linked-agent.jsonl");
        symlink(&outside_file, &linked_file).unwrap();
        let linked_dir = nested_dir.join("linked-dir");
        symlink(outside.path(), &linked_dir).unwrap();
        [
            PathBuf::from("proj/thread/subagents/workflows/f1/linked-agent.jsonl"),
            PathBuf::from("proj/thread/subagents/workflows/f1/linked-dir/secret.jsonl"),
        ]
    };
    #[cfg(not(unix))]
    let symlink_bad_paths: [PathBuf; 0] = [];

    let bad_paths: BTreeSet<PathBuf> = base_bad_paths
        .into_iter()
        .chain(symlink_bad_paths)
        .collect();

    let mut watched_sink = MemorySink::default();
    let watched =
        ClaudeSource::changed_transcripts(projects.clone(), bad_paths).sync(&mut watched_sink);
    assert!(watched.errors.is_empty(), "{:?}", watched.errors);
    assert_eq!(watched.files_scanned, 0);
    assert!(watched_sink.events.is_empty());

    let mut full_sink = MemorySink::default();
    let full = ClaudeSource::new(root.path()).sync(&mut full_sink);
    assert!(full.errors.is_empty(), "{:?}", full.errors);
    assert_eq!(full.files_scanned, 0);
    assert!(full_sink.events.is_empty());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link_root = tempfile::tempdir().unwrap();
        symlink(&projects, link_root.path().join("projects")).unwrap();
        let mut sink = MemorySink::default();
        let stats = ClaudeSource::changed_transcripts(
            link_root.path().join("projects"),
            BTreeSet::from([PathBuf::from("proj/thread.jsonl")]),
        )
        .sync(&mut sink);
        assert_eq!(stats.files_scanned, 0);
        assert!(sink.events.is_empty());
    }
}

#[test]
fn same_named_unrelated_teams_stay_separate_without_reading_team_configs_or_bodies() {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    let root = tempfile::tempdir().unwrap();
    // Write a decoy teams config that must never be consulted.
    let teams_dir = root.path().join("teams").join("team-alpha");
    fs::create_dir_all(&teams_dir).unwrap();
    fs::write(
        teams_dir.join("config.json"),
        r#"{"name":"team-alpha","leadSessionId":"thread-a","members":[{"sessionId":"thread-b","role":"lead"}]}"#,
    )
    .unwrap();

    let projects = root.path().join("projects");
    let rel_a_main = PathBuf::from("proj-a/thread-a.jsonl");
    let rel_a_sub =
        PathBuf::from("proj-a/thread-a/subagents/workflows/team-alpha/nested/agent-a.jsonl");
    let rel_b_main = PathBuf::from("proj-b/thread-b.jsonl");
    let rel_b_sub =
        PathBuf::from("proj-b/thread-b/subagents/workflows/team-alpha/nested/agent-a.jsonl");
    let path_a_main = projects.join("proj-a").join("thread-a.jsonl");
    let path_a_sub = projects
        .join("proj-a")
        .join("thread-a")
        .join("subagents")
        .join("workflows")
        .join("team-alpha")
        .join("nested")
        .join("agent-a.jsonl");
    let path_b_main = projects.join("proj-b").join("thread-b.jsonl");
    let path_b_sub = projects
        .join("proj-b")
        .join("thread-b")
        .join("subagents")
        .join("workflows")
        .join("team-alpha")
        .join("nested")
        .join("agent-a.jsonl");
    for path in [&path_a_sub, &path_b_sub] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
    }

    fs::write(
        &path_a_main,
        concat!(
            r#"{"type":"user","sessionId":"thread-a","cwd":"/work/repo-a","timestamp":"2026-11-26T10:00:00Z","message":{"content":"I am a subagent of thread-b in team-alpha"}}"#,
            "\n",
            r#"{"type":"assistant","sessionId":"thread-a","teamName":"team-alpha","timestamp":"2026-11-26T10:00:01Z","message":{"id":"msg_a_main","model":"claude-opus-demo","stop_reason":"end_turn","usage":{"input_tokens":10,"output_tokens":20}}}"#,
            "\n",
        ),
    )
    .unwrap();
    fs::write(
        &path_a_sub,
        concat!(
            r#"{"type":"assistant","teamName":"team-alpha","timestamp":"2026-11-26T10:00:02Z","message":{"id":"msg_a_sub","model":"claude-haiku-demo","stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":7}}}"#,
            "\n",
        ),
    )
    .unwrap();
    fs::write(
        &path_b_main,
        concat!(
            r#"{"type":"user","sessionId":"thread-b","cwd":"/work/repo-b","timestamp":"2026-11-26T10:01:00Z","message":{"content":"Lead of team-alpha"}}"#,
            "\n",
            r#"{"type":"assistant","sessionId":"thread-b","teamName":"team-alpha","timestamp":"2026-11-26T10:01:01Z","message":{"id":"msg_b_main","model":"claude-opus-demo","stop_reason":"end_turn","usage":{"input_tokens":11,"output_tokens":22}}}"#,
            "\n",
        ),
    )
    .unwrap();
    fs::write(
        &path_b_sub,
        concat!(
            r#"{"type":"assistant","teamName":"team-alpha","timestamp":"2026-11-26T10:01:02Z","message":{"id":"msg_b_sub","model":"claude-haiku-demo","stop_reason":"end_turn","usage":{"input_tokens":4,"output_tokens":8}}}"#,
            "\n",
        ),
    )
    .unwrap();

    let mut full_sink = MemorySink::default();
    let full = ClaudeSource::new(root.path()).sync(&mut full_sink);
    assert!(full.errors.is_empty(), "{:?}", full.errors);
    assert_eq!(full.files_scanned, 4);
    assert_eq!(full_sink.events.len(), 4);
    assert_eq!(full_sink.sessions.len(), 2);

    assert_eq!(full_sink.events["claude:msg_a_main"].session_id, "thread-a");
    assert!(!full_sink.events["claude:msg_a_main"].is_subagent);
    assert_eq!(full_sink.events["claude:msg_a_sub"].session_id, "thread-a");
    assert!(full_sink.events["claude:msg_a_sub"].is_subagent);
    assert_eq!(full_sink.events["claude:msg_b_main"].session_id, "thread-b");
    assert!(!full_sink.events["claude:msg_b_main"].is_subagent);
    assert_eq!(full_sink.events["claude:msg_b_sub"].session_id, "thread-b");
    assert!(full_sink.events["claude:msg_b_sub"].is_subagent);

    let mut watched_sink = MemorySink::default();
    let watched = ClaudeSource::changed_transcripts(
        projects,
        BTreeSet::from([rel_a_main, rel_a_sub, rel_b_main, rel_b_sub]),
    )
    .sync(&mut watched_sink);
    assert!(watched.errors.is_empty(), "{:?}", watched.errors);
    assert_eq!(watched_sink.events, full_sink.events);
    assert_eq!(watched_sink.sessions, full_sink.sessions);
}
