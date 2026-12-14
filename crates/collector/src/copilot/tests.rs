use super::*;
use std::{fs, io::Write};
use tokencup_model::MemorySink;

const EVENTS: &str = include_str!("../../../../fixtures/copilot/usage.jsonl");
const WORKSPACE: &str = include_str!("../../../../fixtures/copilot/workspace.yaml");

#[test]
fn capture_keeps_only_metadata_and_joins_tools_across_appends() {
    let mut state = State::default();
    let mut batch = tokencup_model::CaptureBatch::default();
    let lines = [
        r#"{"type":"user.message","timestamp":"2026-10-10T09:08:00Z","data":{"content":"<environment_context>Injected</environment_context>"}}"#,
        r#"{"type":"user.message","timestamp":"2026-10-10T09:08:01Z","data":{"content":"Please fix the tests"}}"#,
        r#"{"type":"assistant.message","timestamp":"2026-10-10T09:08:02Z","data":{"toolRequests":[{"toolCallId":"test","name":"bash","arguments":{"command":"cd test && cargo test"}},{"toolCallId":"edit","name":"edit","arguments":{"path":"test.rs","old_str":"one","new_str":"two"}}]}}"#,
        r#"{"type":"tool.execution_start","timestamp":"2026-10-10T09:08:03Z","data":{"toolCallId":"test","toolName":"bash"}}"#,
    ].map(str::to_owned);
    state.parse(&lines, &mut batch);
    assert_eq!(batch.tools.len(), 2);
    assert_eq!(batch.tools[0].command.as_deref(), Some("cargo"));
    let encoded = serde_json::to_string(&state).unwrap();
    let capture =
        serde_json::from_str::<serde_json::Value>(&encoded).unwrap()["capture"].to_string();
    assert!(!capture.contains("Please fix"));
    assert!(!capture.contains("cargo test"));
    assert_eq!(batch.tools[1].edits[0].added, 1);
    let mut state: State = serde_json::from_str(&encoded).unwrap();
    let mut batch = tokencup_model::CaptureBatch::default();
    let lines = [
        r#"{"type":"tool.execution_complete","timestamp":"2026-10-10T09:08:04Z","data":{"toolCallId":"test","success":true}}"#,
        r#"{"type":"tool.execution_complete","timestamp":"2026-10-10T09:08:05Z","data":{"toolCallId":"edit","success":false}}"#,
        r#"{"type":"subagent.started","timestamp":"2026-10-10T09:08:05Z","data":{"parentToolCallId":"test"}}"#,
        r#"{"type":"session.compaction_complete","timestamp":"2026-10-10T09:08:06Z","data":{"success":true}}"#,
        r#"{"type":"assistant.turn_abort","timestamp":"2026-10-10T09:08:07Z","data":{}}"#,
    ].map(str::to_owned);
    state.parse(&lines, &mut batch);
    assert_eq!(batch.tools[0].success, Some(true));
    assert_eq!(batch.tools[1].success, Some(false));
    assert!(batch.tools[1].edits.is_empty());
    assert_eq!(batch.facts.len(), 2);
    assert_eq!(batch.turns[0].prompts, 1);
    assert_eq!(batch.turns[0].prompt_chars, 20);
    assert_eq!(batch.turns[0].tool_calls, 2);
    assert_eq!(
        batch.turns[0].outcome,
        tokencup_model::TurnOutcome::Interrupted
    );
}

fn fixture(root: &Path) -> PathBuf {
    let folder = root.join("session-state/local-1");
    fs::create_dir_all(&folder).unwrap();
    folder.join("events.jsonl")
}

fn sync(source: &CopilotSource, sink: &mut MemorySink) -> SyncStats {
    let stats = source.sync(sink);
    assert!(stats.errors.is_empty(), "{stats:?}");
    stats
}

#[test]
fn imports_detail_and_fallback_tokens_with_parallel_tools_and_workspace() {
    let root = tempfile::tempdir().unwrap();
    let path = fixture(root.path());
    fs::write(&path, EVENTS).unwrap();
    let source = CopilotSource::new(root.path());
    let mut sink = MemorySink::default();
    assert_eq!(sync(&source, &mut sink).events_inserted, 2);
    assert_eq!(sync(&source, &mut sink).files_changed, 0);

    let session_key = (Harness::Copilot, "local-1".to_string());
    assert_eq!(
        sink.sessions[&session_key].title.as_deref(),
        Some("Fix the build")
    );
    assert_eq!(
        sink.sessions[&session_key].cwd.as_deref(),
        Some("c:/work/demo-app")
    );
    let main = &sink.events["copilot:local-1:u1"];
    let child = &sink.events["copilot:local-1:seq2"];
    assert_eq!(main.tokens, child.tokens);
    assert_eq!(main.tokens.input, 17621);
    assert_eq!(main.tokens.output, 85);
    assert_eq!(main.tokens.cache_read, 7680);
    assert_eq!(main.tokens.cache_write, 2);
    assert_eq!(main.latency_ms, Some(2988));
    assert_eq!(main.ttft_ms, Some(2907));
    assert!(!main.timing_estimated);
    assert_eq!(main.tool_calls, 2);
    assert_eq!(main.tool_names, ["bash"]);
    assert_eq!(main.git_branch.as_deref(), Some("test"));
    assert!(!main.is_subagent);
    assert!(child.is_subagent);
    assert_eq!(child.tool_names, ["view"]);

    fs::write(path.with_file_name("workspace.yaml"), WORKSPACE).unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    let session = &sink.sessions[&session_key];
    assert_eq!(session.title.as_deref(), Some("Repair the build: Windows"));
    assert_eq!(session.cwd.as_deref(), Some("d:/work/workspace override"));
    assert_eq!(session.last_active_ms, 1_791_709_678_221);
    assert_eq!(sink.events["copilot:local-1:u1"].cwd, session.cwd);
}

#[test]
fn late_usage_uses_the_assistant_output_before_the_tool_result() {
    let root = tempfile::tempdir().unwrap();
    let path = fixture(root.path());
    fs::write(
        path,
        concat!(
            r#"{"type":"tool.execution_complete","timestamp":"2026-10-10T09:08:00Z","data":{"toolCallId":"example"}}"#,
            "\n",
            r#"{"type":"assistant.message","timestamp":"2026-10-10T09:08:03Z","data":{"toolRequests":[{"name":"bash"}]}}"#,
            "\n",
            r#"{"type":"tool.execution_complete","timestamp":"2026-10-10T09:08:05Z","data":{"toolCallId":"next"}}"#,
            "\n",
            r#"{"type":"session.usage_record","id":"timed","timestamp":"2026-10-10T09:08:06Z","data":{"usage":{"outputTokens":60}}}"#,
            "\n"
        ),
    )
    .unwrap();
    let mut sink = MemorySink::default();
    let source = CopilotSource::new(root.path());
    assert_eq!(sync(&source, &mut sink).events_inserted, 1);
    let event = &sink.events["copilot:local-1:timed"];
    assert_eq!(event.latency_ms, Some(3000));
    assert!(event.timing_estimated);
    assert_eq!(event.ttft_ms, None);
}

#[test]
fn defers_partial_tail_and_enriches_usage_across_passes_then_resets() {
    let root = tempfile::tempdir().unwrap();
    let path = fixture(root.path());
    let mut file = fs::File::create(&path).unwrap();
    let usage = r#"{"type":"session.usage_record","id":"u2","timestamp":"2026-10-10T09:08:03.054Z","data":{"usage":{"inputTokens":50}}}"#;
    write!(file, "{usage}").unwrap();
    let source = CopilotSource::new(root.path());
    let mut sink = MemorySink::default();
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    writeln!(file).unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 1);
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    assert!(sink.events["copilot:local-1:u2"].cwd.is_none());

    let assistant = r#"{"type":"assistant.message","timestamp":"2026-10-10T09:08:04Z","data":{"toolRequests":[{"name":"edit"}]}}"#;
    writeln!(file, "{assistant}").unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    assert_eq!(sink.events["copilot:local-1:u2"].tool_names, ["edit"]);
    drop(file);

    let replacement = usage.replace("50", "12");
    fs::write(&path, format!("{replacement}\n")).unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    assert_eq!(sink.events["copilot:local-1:u2"].tokens.input, 12);
    assert!(sink.events["copilot:local-1:u2"].tool_names.is_empty());
}
