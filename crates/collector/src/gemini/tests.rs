use super::*;
use std::io::Write;
use tokencup_model::MemorySink;

const REVISIONS: &str = include_str!("../../../../fixtures/gemini/revisions.jsonl");
const LEGACY: &str = include_str!("../../../../fixtures/gemini/legacy.json");

fn sync(source: &GeminiSource, sink: &mut MemorySink) -> SyncStats {
    let stats = source.sync(sink);
    assert!(stats.errors.is_empty(), "{stats:?}");
    stats
}

#[test]
fn large_rewritten_session_imports_and_hard_limit_is_reported_once() {
    let root = tempfile::tempdir().unwrap();
    let chats = root.path().join("tmp/legacy/chats");
    fs::create_dir_all(&chats).unwrap();
    let path = chats.join("session-old.json");
    let mut file = fs::File::create(&path).unwrap();
    file.write_all(LEGACY.as_bytes()).unwrap();
    let padding = [b' '; 64 * 1024];
    for _ in 0..129 {
        file.write_all(&padding).unwrap();
    }
    drop(file);
    let source = GeminiSource::new(root.path());
    let mut sink = MemorySink::default();
    let control = crate::common::ReadControl::default();
    let (stats, _) = control.run(|| sync(&source, &mut sink));
    assert_eq!(stats.events_inserted, 1);
    assert_eq!(sink.events["gemini:old-session:answer"].tokens.output, 50);
    let cursors = sink.cursors.clone();
    let path = chats.join("session-over-limit.json");
    fs::File::create(path)
        .unwrap()
        .set_len(crate::common::MAX_DOCUMENT_BYTES + 1)
        .unwrap();
    let (_, first) = control.run(|| sync(&source, &mut sink));
    let (_, second) = control.run(|| sync(&source, &mut sink));
    assert_eq!(
        (first.oversized_documents, second.oversized_documents),
        (1, 0)
    );
    assert_eq!(sink.cursors, cursors);
}

#[test]
fn replays_revisions_checkpoints_and_rewinds_incrementally() {
    let root = tempfile::tempdir().unwrap();
    let chats = root.path().join("tmp/project/chats");
    fs::create_dir_all(&chats).unwrap();
    let marker = chats.parent().unwrap().join(".project_root");
    fs::write(&marker, "C:\\work\\demo-app\\\n").unwrap();
    let path = chats.join("session-synth.jsonl");
    fs::write(&path, REVISIONS).unwrap();
    let source = GeminiSource::new(root.path());
    let mut sink = MemorySink::default();

    assert_eq!(sync(&source, &mut sink).events_inserted, 2);
    assert_eq!(sync(&source, &mut sink).files_changed, 0);
    let session = &sink.sessions[&(Harness::Gemini, "g-session".into())];
    assert_eq!(session.cwd.as_deref(), Some("c:/work/demo-app"));
    assert_eq!(session.title.as_deref(), Some("Fix the build"));
    assert_eq!(session.last_active_ms, 1_791_109_800_000);
    let answer = &sink.events["gemini:g-session:g1"];
    assert_eq!(answer.git_branch.as_deref(), Some("main"));
    assert_eq!(answer.tokens.input, 5384);
    assert_eq!(answer.tokens.cache_read, 3138);
    assert_eq!(answer.tokens.output, 434);
    assert_eq!(answer.tokens.reasoning, 405);
    assert_eq!(answer.tool_calls, 2);
    assert_eq!(answer.tool_names, ["read_file"]);
    assert_eq!(answer.latency_ms, Some(2125));
    assert!(answer.timing_estimated);
    assert_eq!(
        sink.events["gemini:g-session:cache"].tokens.cache_read,
        5000
    );
    assert_eq!(sink.events["gemini:g-session:cache"].latency_ms, Some(1000));

    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(file, r#"{{"$rewindTo":"empty"}}"#).unwrap();
    let complete =
        r#"{"id":"next","type":"gemini","timestamp":"2026-10-04T10:30:02Z","tokens":{"input":10}}"#;
    write!(file, "{complete}").unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    writeln!(file).unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 1);
    assert!(sink.events.contains_key("gemini:g-session:next"));
    assert_eq!(sink.events["gemini:g-session:next"].latency_ms, None);
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    drop(file);

    fs::write(&marker, "/work/moved\n").unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    assert_eq!(
        sink.events["gemini:g-session:next"].cwd.as_deref(),
        Some("/work/moved")
    );

    fs::write(&path, concat!(
        "{\"sessionId\":\"g-session\"}\n",
        "{\"$set\":{\"messages\":[{\"id\":\"g1\",\"type\":\"gemini\",\"timestamp\":\"2026-10-04T10:00:03Z\",\"tokens\":{\"output\":2}}]}}\n",
    )).unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    assert_eq!(sink.events["gemini:g-session:g1"].tokens.output, 2);
}

#[test]
fn legacy_and_migrated_sessions_keep_the_same_id_with_missing_cwd() {
    let root = tempfile::tempdir().unwrap();
    let chats = root.path().join("tmp/legacy/chats");
    fs::create_dir_all(&chats).unwrap();
    let path = chats.join("session-old.json");
    fs::write(&path, LEGACY).unwrap();
    let source = GeminiSource::new(root.path());
    let mut sink = MemorySink::default();
    assert_eq!(sync(&source, &mut sink).events_inserted, 1);
    assert_eq!(sync(&source, &mut sink).files_changed, 0);
    let answer = &sink.events["gemini:old-session:answer"];
    assert_eq!(answer.tokens.input, 100);
    assert_eq!(answer.tokens.output, 50);
    assert!(answer.cwd.is_none());

    let doc: serde_json::Value = serde_json::from_str(LEGACY).unwrap();
    fs::write(path.with_extension("jsonl"), format!("{doc}\n")).unwrap();
    let migrated = sync(&source, &mut sink);
    assert_eq!(migrated.files_scanned, 1);
    assert_eq!(migrated.events_inserted, 0);
}

#[test]
fn nested_subagents_collect_incrementally_with_explicit_nonconflicting_evidence() {
    let root = tempfile::tempdir().unwrap();
    // Place decoy Google OAuth files at root; collector must never open or depend on them.
    fs::write(root.path().join("oauth_creds.json"), "not valid json").unwrap();
    fs::write(root.path().join("google_accounts.json"), "not valid json").unwrap();

    let proj_a = root.path().join("tmp").join("proj-a");
    let chats_a = proj_a.join("chats");
    let nested_dir = chats_a.join("parent-1");
    fs::create_dir_all(&nested_dir).unwrap();
    fs::write(proj_a.join(".project_root"), "/work/project-a\n").unwrap();

    let parent_path = chats_a.join("session-2026-10-04T10-00-parent-1.jsonl");
    fs::write(
        &parent_path,
        concat!(
            r#"{"sessionId":"parent-1","startTime":"2026-10-04T10:00:00Z","lastUpdated":"2026-10-04T10:00:05Z","kind":"main"}"#,
            "\n",
            r#"{"id":"u1","type":"user","timestamp":"2026-10-04T10:00:01Z","content":"Investigate repo"}"#,
            "\n",
            r#"{"id":"m1","type":"gemini","timestamp":"2026-10-04T10:00:02Z","model":"gemini-2.5-pro","tokens":{"input":500,"output":40,"cached":100},"toolCalls":[{"id":"call-parent-1","name":"codebase_investigator","args":{"objective":"scan"},"status":"success","agentId":"agent-ok"}]}"#,
            "\n",
        ),
    )
    .unwrap();

    // Valid nested subagent with matching parentSessionId, parentCallId, agentName, and agentId.
    let child_path = nested_dir.join("agent-ok.jsonl");
    fs::write(
        &child_path,
        concat!(
            r#"{"sessionId":"agent-ok","startTime":"2026-10-04T10:00:03Z","lastUpdated":"2026-10-04T10:00:04Z","kind":"subagent"}"#,
            "\n",
            r#"{"$set":{"subagentMetadata":{"agentName":"codebase_investigator","parentSessionId":"parent-1","parentCallId":"call-parent-1"}}}"#,
            "\n",
            r#"{"id":"m1","type":"gemini","timestamp":"2026-10-04T10:00:04Z","model":"gemini-2.5-flash","tokens":{"input":200,"output":25,"cached":50}}"#,
            "\n",
        ),
    )
    .unwrap();

    // Cross-project nested file referencing parent-1 from a different project directory must NOT merge.
    let proj_b = root.path().join("tmp").join("proj-b");
    let nested_b = proj_b.join("chats").join("parent-1");
    fs::create_dir_all(&nested_b).unwrap();
    fs::write(proj_b.join(".project_root"), "/work/project-b\n").unwrap();
    fs::write(
        nested_b.join("agent-cross.jsonl"),
        concat!(
            r#"{"sessionId":"agent-cross","startTime":"2026-10-04T10:00:03Z","lastUpdated":"2026-10-04T10:00:04Z","kind":"subagent","subagentMetadata":{"agentName":"codebase_investigator","parentSessionId":"parent-1","parentCallId":"call-parent-1"}}"#,
            "\n",
            r#"{"id":"m1","type":"gemini","timestamp":"2026-10-04T10:00:04Z","model":"gemini-2.5-flash","tokens":{"input":120,"output":15,"cached":0}}"#,
            "\n",
        ),
    )
    .unwrap();

    let source = GeminiSource::new(root.path());
    let mut sink = MemorySink::default();
    let first = sync(&source, &mut sink);
    assert_eq!(first.files_scanned, 3);
    assert_eq!(first.events_inserted, 3);

    // Parent and child share message id "m1" without colliding because event IDs use own session_id.
    let parent_ev = &sink.events["gemini:parent-1:m1"];
    assert_eq!(parent_ev.session_id, "parent-1");
    assert!(!parent_ev.is_subagent);
    assert_eq!(parent_ev.cwd.as_deref(), Some("/work/project-a"));

    let child_ev = &sink.events["gemini:agent-ok:m1"];
    assert_eq!(child_ev.session_id, "parent-1");
    assert!(child_ev.is_subagent);
    assert_eq!(child_ev.cwd.as_deref(), Some("/work/project-a"));
    assert!(!sink
        .sessions
        .contains_key(&(Harness::Gemini, "agent-ok".into())));
    assert_eq!(
        sink.sessions[&(Harness::Gemini, "parent-1".into())]
            .title
            .as_deref(),
        Some("Investigate repo")
    );

    // Cross-project child stays independent with its own project scope.
    let cross_ev = &sink.events["gemini:agent-cross:m1"];
    assert_eq!(cross_ev.session_id, "agent-cross");
    assert_eq!(cross_ev.cwd.as_deref(), Some("/work/project-b"));
    assert!(sink
        .sessions
        .contains_key(&(Harness::Gemini, "agent-cross".into())));

    // No-op sync does no work.
    let noop = sync(&source, &mut sink);
    assert_eq!((noop.files_changed, noop.events_inserted), (0, 0));

    // Incremental append to child while parent is unchanged keeps parent association via cached parent cursor.
    {
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&child_path)
            .unwrap();
        writeln!(
            f,
            r#"{{"id":"m2","type":"gemini","timestamp":"2026-10-04T10:00:06Z","model":"gemini-2.5-flash","tokens":{{"input":90,"output":12,"cached":0}}}}"#
        )
        .unwrap();
    }
    let appended = sync(&source, &mut sink);
    assert_eq!(appended.files_changed, 1);
    assert_eq!(appended.events_inserted, 1);
    assert_eq!(sink.events["gemini:agent-ok:m2"].session_id, "parent-1");
    assert!(sink.events["gemini:agent-ok:m2"].is_subagent);

    // Fresh replay matches incremental sink identically.
    let mut replay = MemorySink::default();
    assert_eq!(sync(&source, &mut replay).events_inserted, 4);
    assert_eq!(replay.events, sink.events);
    assert_eq!(replay.sessions, sink.sessions);

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("outside.jsonl");
        fs::write(&target, REVISIONS).unwrap();
        symlink(&target, nested_dir.join("linked-agent.jsonl")).unwrap();
        let after_link = sync(&source, &mut sink);
        assert_eq!(after_link.files_scanned, 3);
        assert_eq!(after_link.events_inserted, 0);
    }
}

#[test]
fn negative_conflicting_parent_call_and_nested_main_never_merge_and_preserve_both_usages() {
    let root = tempfile::tempdir().unwrap();
    let proj = root.path().join("tmp").join("proj-neg");
    let chats = proj.join("chats");
    let nested = chats.join("parent-1");
    fs::create_dir_all(&nested).unwrap();
    fs::write(proj.join(".project_root"), "/work/neg-demo\n").unwrap();

    // Parent has call-parent-1 naming a DIFFERENT agent ("different_agent").
    fs::write(
        chats.join("session-2026-10-04T11-00-parent-1.jsonl"),
        concat!(
            r#"{"sessionId":"parent-1","startTime":"2026-10-04T11:00:00Z","lastUpdated":"2026-10-04T11:00:05Z","kind":"main"}"#,
            "\n",
            r#"{"id":"u1","type":"user","timestamp":"2026-10-04T11:00:01Z","content":"Main session"}"#,
            "\n",
            r#"{"id":"p_msg","type":"gemini","timestamp":"2026-10-04T11:00:02Z","model":"gemini-2.5-pro","tokens":{"input":300,"output":30,"cached":0},"toolCalls":[{"id":"call-parent-1","name":"different_agent","args":{},"status":"success"},{"id":"call-delegate-1","name":"delegate_to_agent","args":{"agent_name":"other_worker"},"status":"success"}]}"#,
            "\n",
        ),
    )
    .unwrap();

    // Negative 1: child metadata parentCallId=call-parent-1 points at a call naming a different agent.
    fs::write(
        nested.join("agent-mismatch.jsonl"),
        concat!(
            r#"{"sessionId":"agent-mismatch","startTime":"2026-10-04T11:00:03Z","lastUpdated":"2026-10-04T11:00:04Z","kind":"subagent","subagentMetadata":{"agentName":"codebase_investigator","parentSessionId":"parent-1","parentCallId":"call-parent-1"}}"#,
            "\n",
            r#"{"id":"c_msg","type":"gemini","timestamp":"2026-10-04T11:00:04Z","model":"gemini-2.5-flash","tokens":{"input":150,"output":20,"cached":0}}"#,
            "\n",
        ),
    )
    .unwrap();

    // Negative 1b: delegate_to_agent args.agent_name names a different agent.
    fs::write(
        nested.join("agent-delegate-mismatch.jsonl"),
        concat!(
            r#"{"sessionId":"agent-delegate-mismatch","startTime":"2026-10-04T11:00:03Z","lastUpdated":"2026-10-04T11:00:04Z","kind":"subagent","subagentMetadata":{"agentName":"codebase_investigator","parentSessionId":"parent-1","parentCallId":"call-delegate-1"}}"#,
            "\n",
            r#"{"id":"d_msg","type":"gemini","timestamp":"2026-10-04T11:00:04Z","model":"gemini-2.5-flash","tokens":{"input":110,"output":11,"cached":0}}"#,
            "\n",
        ),
    )
    .unwrap();

    // Negative 2: kind=main without child metadata placed in nested directory.
    fs::write(
        nested.join("nested-main.jsonl"),
        concat!(
            r#"{"sessionId":"nested-main","startTime":"2026-10-04T11:00:03Z","lastUpdated":"2026-10-04T11:00:04Z","kind":"main"}"#,
            "\n",
            r#"{"id":"u_nm","type":"user","timestamp":"2026-10-04T11:00:03Z","content":"Independent nested main"}"#,
            "\n",
            r#"{"id":"nm_msg","type":"gemini","timestamp":"2026-10-04T11:00:04Z","model":"gemini-2.5-pro","tokens":{"input":210,"output":22,"cached":0}}"#,
            "\n",
        ),
    )
    .unwrap();

    let source = GeminiSource::new(root.path());
    let mut sink = MemorySink::default();
    let stats = sync(&source, &mut sink);
    assert_eq!(stats.files_scanned, 4);
    assert_eq!(stats.events_inserted, 4);

    // Every single session stays independent; nothing is merged and all usages are preserved.
    assert_eq!(sink.events["gemini:parent-1:p_msg"].session_id, "parent-1");
    assert_eq!(
        sink.events["gemini:agent-mismatch:c_msg"].session_id,
        "agent-mismatch"
    );
    assert_eq!(
        sink.events["gemini:agent-delegate-mismatch:d_msg"].session_id,
        "agent-delegate-mismatch"
    );
    assert_eq!(
        sink.events["gemini:nested-main:nm_msg"].session_id,
        "nested-main"
    );
    assert!(!sink.events["gemini:nested-main:nm_msg"].is_subagent);
    assert_eq!(sink.sessions.len(), 4);
    for id in [
        "parent-1",
        "agent-mismatch",
        "agent-delegate-mismatch",
        "nested-main",
    ] {
        assert!(
            sink.sessions.contains_key(&(Harness::Gemini, id.into())),
            "{id}"
        );
    }
    for event in sink.events.values() {
        assert_eq!(event.cwd.as_deref(), Some("/work/neg-demo"));
    }
}

#[test]
fn nested_subagent_reattributes_idempotently_when_parent_arrives_later() {
    let root = tempfile::tempdir().unwrap();
    let proj = root.path().join("tmp").join("proj-lazy");
    let chats = proj.join("chats");
    let nested = chats.join("parent-lazy");
    fs::create_dir_all(&nested).unwrap();
    fs::write(proj.join(".project_root"), "/work/lazy\n").unwrap();

    fs::write(
        nested.join("agent-lazy.jsonl"),
        concat!(
            r#"{"sessionId":"agent-lazy","startTime":"2026-10-04T12:00:01Z","lastUpdated":"2026-10-04T12:00:02Z","kind":"subagent","subagentMetadata":{"agentName":"researcher","parentSessionId":"parent-lazy","parentCallId":"call-lazy-1"}}"#,
            "\n",
            r#"{"id":"m1","type":"gemini","timestamp":"2026-10-04T12:00:02Z","model":"gemini-2.5-flash","tokens":{"input":80,"output":10,"cached":0}}"#,
            "\n",
        ),
    )
    .unwrap();

    let source = GeminiSource::new(root.path());
    let mut sink = MemorySink::default();
    let first = sync(&source, &mut sink);
    assert_eq!(first.events_inserted, 1);
    assert_eq!(sink.events["gemini:agent-lazy:m1"].session_id, "agent-lazy");

    // Parent arrives later with matching call-lazy-1.
    fs::write(
        chats.join("session-2026-10-04T12-00-parent-l.jsonl"),
        concat!(
            r#"{"sessionId":"parent-lazy","startTime":"2026-10-04T12:00:00Z","lastUpdated":"2026-10-04T12:00:05Z","kind":"main"}"#,
            "\n",
            r#"{"id":"m1","type":"gemini","timestamp":"2026-10-04T12:00:05Z","model":"gemini-2.5-pro","tokens":{"input":200,"output":20,"cached":0},"toolCalls":[{"id":"call-lazy-1","name":"researcher","args":{},"status":"success"}]}"#,
            "\n",
        ),
    )
    .unwrap();

    let second = sync(&source, &mut sink);
    // Only parent-lazy:m1 is newly inserted; agent-lazy:m1 updates in place with same stable ID.
    assert_eq!(second.events_inserted, 1);
    assert_eq!(sink.events.len(), 2);
    assert_eq!(
        sink.events["gemini:agent-lazy:m1"].session_id,
        "parent-lazy"
    );
    assert_eq!(
        sink.events["gemini:parent-lazy:m1"].session_id,
        "parent-lazy"
    );
    assert_eq!(sync(&source, &mut sink).files_changed, 0);
}
