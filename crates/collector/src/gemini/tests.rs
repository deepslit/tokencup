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
