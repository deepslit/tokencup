// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::fs::{self, OpenOptions};
use std::io::Write;

use tokencup_model::MemorySink;

use super::*;

const SESSION: &str = include_str!("../../../../fixtures/dsh/session.v4.jsonl");
const NEXT: &str = r#"{"type":"assistant/message","time":1700000005000,"data":{"turn":1,"step":2,"message":{"id":"reply2","source":{"model":"other-model"},"stopReason":"aborted"},"usage":{"inputTokens":12}}}"#;

#[test]
fn captures_only_human_turns_and_keeps_individual_tools_without_native_ids() {
    let mut state = parser::State::default();
    let mut batch = tokencup_model::CaptureBatch::default();
    let fixture = SESSION.replace("\"delegationDepth\":1", "\"delegationDepth\":0");
    for line in fixture.lines() {
        state.line(line.as_bytes(), None, &mut batch);
    }
    let turn = &batch.turns[0];
    assert_eq!(turn.prompts, 1);
    assert_eq!(turn.prompt_chars, 19);
    assert_eq!(turn.model_calls, 1);
    assert_eq!(turn.tool_calls, 2);
    assert_ne!(batch.tools[0].id, batch.tools[1].id);
}

fn path(root: &Path, session: &str, compressed: bool) -> PathBuf {
    let directory = root.join("project").join(session);
    fs::create_dir_all(&directory).unwrap();
    directory.join(if compressed {
        "session.v4.jsonl.zstd"
    } else {
        "session.v4.jsonl"
    })
}

fn frame(text: &str) -> Vec<u8> {
    zstd::encode_all(text.as_bytes(), 3).unwrap()
}

#[test]
fn parses_concatenated_frames_and_waits_for_the_torn_tail() {
    let root = tempfile::tempdir().unwrap();
    let path = path(root.path(), "demo", true);
    let (prefix, assistant) = SESSION.trim_end().rsplit_once('\n').unwrap();
    let next_frame = frame(&format!("{NEXT}\n"));
    let mid = next_frame.len() / 2;
    let mut bytes = frame(&format!("{prefix}\n"));
    bytes.extend(frame(&format!("{assistant}\n")));
    bytes.extend_from_slice(&next_frame[..mid]);
    fs::write(&path, &bytes).unwrap();
    let source = DshSource::new(root.path());
    let mut sink = MemorySink::default();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(stats.events_inserted, 1);
    assert_eq!(source.sync(&mut sink).files_changed, 0);
    let event = &sink.events["dsh:reply1"];
    assert_eq!(event.cwd.as_deref(), Some("d:/demo"));
    assert_eq!(event.git_branch.as_deref(), Some("feature/demo"));
    assert_eq!(event.model, "global:deepseek-flash");
    assert_eq!(event.ts_ms, 1_700_000_004_000);
    assert_eq!(event.latency_ms, Some(3000));
    assert_eq!(event.ttft_ms, Some(200));
    assert!(event.timing_estimated && event.is_subagent);
    assert_eq!(event.tokens.input, 100);
    assert_eq!(event.tokens.cache_read, 900);
    assert_eq!(event.tokens.reasoning, 20);
    assert_eq!(event.tool_calls, 2);
    assert_eq!(event.tool_names, ["test"]);
    assert_eq!(event.cost_usd, None);
    assert_eq!(
        sink.sessions[&(Harness::Dsh, "dsh-demo".into())]
            .title
            .as_deref(),
        Some("Run the demo checks")
    );

    let pruned = sink.events.remove("dsh:reply1").unwrap();
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&next_frame[mid..])
        .unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    assert!(!sink.events.contains_key("dsh:reply1"));
    sink.events.insert(pruned.id.clone(), pruned);
    assert!(sink.events["dsh:reply2"].is_error);
    fs::write(&path, frame(SESSION)).unwrap();
    let stats = source.sync(&mut sink);
    assert_eq!((stats.files_changed, stats.events_inserted), (1, 0));
}

#[test]
fn plain_jsonl_reuses_step_context_across_syncs() {
    let root = tempfile::tempdir().unwrap();
    let path = path(root.path(), "no-cwd", false);
    let (prefix, assistant) = SESSION.trim_end().rsplit_once('\n').unwrap();
    let prefix = prefix.replace(r#","cwd":"D:\\demo\\""#, "");
    fs::write(&path, format!("{prefix}\n")).unwrap();
    let source = DshSource::new(root.path());
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 0);
    writeln!(
        OpenOptions::new().append(true).open(&path).unwrap(),
        "{assistant}"
    )
    .unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    assert_eq!(sink.events["dsh:reply1"].ttft_ms, Some(200));
    assert!(sink.events["dsh:reply1"].cwd.is_none());
    assert_eq!(source.sync(&mut sink).files_changed, 0);
}

#[test]
fn oversized_usage_in_one_frame_resumes_across_passes() {
    let root = tempfile::tempdir().unwrap();
    let path = path(root.path(), "demo", true);
    let mut encoder =
        zstd::stream::write::Encoder::new(fs::File::create(&path).unwrap(), 1).unwrap();
    encoder.write_all(SESSION.as_bytes()).unwrap();
    let (head, tail) = NEXT.split_once("\"usage\"").unwrap();
    write!(encoder, "{head}\"detail\":\"").unwrap();
    for _ in 0..320 {
        encoder.write_all(&[b'x'; 64 * 1024]).unwrap();
    }
    writeln!(encoder, "\",\"usage\"{tail}").unwrap();
    encoder.finish().unwrap();
    let source = DshSource::new(root.path());
    let mut sink = MemorySink::default();
    let control = crate::common::ReadControl::default();
    let mut totals = (0, 0, 0);
    for _ in 0..5 {
        let (stats, outcome) = control.run(|| source.sync(&mut sink));
        assert!(stats.errors.is_empty());
        totals.0 += stats.events_inserted;
        totals.1 += outcome.oversized_records;
        totals.2 += outcome.skipped_records;
    }
    assert_eq!(totals, (2, 1, 0));
    assert_eq!(sink.events["dsh:reply2"].tokens.input, 12);
}

#[test]
fn seeded_copies_share_ids_and_surface_replacements_are_ignored() {
    let root = tempfile::tempdir().unwrap();
    fs::write(path(root.path(), "origin", false), SESSION).unwrap();
    let copied = SESSION.replace(
        r#""id":"dsh-demo""#,
        r#""id":"fork","isSeeded":true,"seedLength":5"#,
    );
    let mut replacement = serde_json::from_str::<serde_json::Value>(NEXT).unwrap();
    replacement["surfaceOp"] = serde_json::json!({"op":"replace"});
    fs::write(
        path(root.path(), "fork", true),
        frame(&format!("{copied}{replacement}\n{NEXT}\n")),
    )
    .unwrap();
    let source = DshSource::new(root.path());
    let mut sink = MemorySink::default();
    let result = source.sync(&mut sink);
    assert_eq!(result.events_inserted, 2);
    assert_eq!(sink.events.len(), 2);
    assert_eq!(sink.sessions.len(), 2);
}
