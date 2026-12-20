use super::*;
use std::io::Write;
use tokencup_model::MemorySink;

const LEGACY: &str = include_str!("../../../../fixtures/kimi/legacy.jsonl");
const WIRE: &str = include_str!("../../../../fixtures/kimi/wire.jsonl");
const SUBAGENT: &str = include_str!("../../../../fixtures/kimi/subagent.jsonl");
const STATE: &str = include_str!("../../../../fixtures/kimi/state.json");

#[test]
fn estimated_step_ends_at_the_last_tool_call_before_late_usage() {
    let messages = [
        r#"{"type":"context.append_loop_event","time":1780418400000,"event":{"type":"step.begin","uuid":"fixture"}}"#,
        r#"{"type":"llm.request","kind":"loop","model":"kimi-fixture","time":1780418401000}"#,
        r#"{"type":"context.append_loop_event","time":1780418402000,"event":{"type":"content.part","stepUuid":"fixture"}}"#,
        r#"{"type":"context.append_loop_event","time":1780418403000,"event":{"type":"tool.call","stepUuid":"fixture","toolCallId":"fixture","name":"Read"}}"#,
        r#"{"type":"context.append_loop_event","time":1780418410000,"event":{"type":"tool.result","stepUuid":"fixture"}}"#,
        r#"{"type":"context.append_loop_event","time":1780418411000,"event":{"type":"step.end","uuid":"fixture","usage":{"output":200}}}"#,
    ].map(str::to_owned);
    let events = super::wire::Parser::default().parse(
        &messages,
        "fixture",
        "main",
        None,
        None,
        &mut Default::default(),
    );
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].ts_ms, 1_780_418_403_000);
    assert_eq!(events[0].latency_ms, Some(2_000));
    assert!(events[0].timing_estimated);
}

fn write_file(base: &Path, file: &str, contents: &str) -> PathBuf {
    let path = base.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, contents).unwrap();
    path
}

#[test]
fn state_title_wins_over_first_prompt_without_replaying_usage() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let session = home.join("sessions").join("ws").join("demo");
    let wire = write_file(&session, "wire.jsonl", LEGACY);
    let state = write_file(
        &session,
        "state.json",
        r#"{"lastPrompt":"Later synthetic prompt"}"#,
    );
    let source = KimiSource::new(home);
    let mut sink = MemorySink::default();
    let key = (HARNESS, "demo".to_owned());
    assert!(source.sync(&mut sink).errors.is_empty());
    assert_eq!(
        sink.sessions[&key].title.as_deref(),
        Some("First synthetic prompt")
    );
    let events = sink.events.clone();

    // A B23 cache folded lastPrompt into title, even when the wire had a first prompt.
    for (path, title, prompt) in [
        (
            state.clone(),
            r#""title":null"#,
            r#""last_prompt":"Later synthetic prompt","#,
        ),
        (
            wire,
            r#""state_title":null"#,
            r#""state_last_prompt":"Later synthetic prompt","#,
        ),
    ] {
        let cursor = sink.cursors.get_mut(&cursor_key(HARNESS, &path)).unwrap();
        let cached = cursor.parser_state.as_deref().unwrap();
        assert!(cached.contains(title) && cached.contains(prompt));
        cursor.parser_state = Some(
            cached
                .replace(prompt, "")
                .replace(title, &title.replace("null", r#""Later synthetic prompt""#)),
        );
    }
    sink.sessions.get_mut(&key).unwrap().title = Some("Later synthetic prompt".into());
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty());
    assert_eq!(stats.events_inserted, 0);
    assert_eq!(sink.events, events);
    assert_eq!(
        sink.sessions[&key].title.as_deref(),
        Some("First synthetic prompt")
    );

    fs::write(
        state,
        r#"{"lastPrompt":"Later synthetic prompt","title":"Synthetic session name"}"#,
    )
    .unwrap();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty());
    assert_eq!(stats.events_inserted, 0);
    assert_eq!(
        sink.sessions[&key].title.as_deref(),
        Some("Synthetic session name")
    );
    assert_eq!(sink.events, events);
}

#[test]
fn reads_main_and_subagent_layouts_and_disjoint_counters() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    write_file(home, "sessions/ws/legacy/wire.jsonl", LEGACY);
    write_file(home, "sessions/ws/modern/session-meta/state.json", STATE);
    let main = write_file(home, "sessions/ws/modern/agents/main/wire.jsonl", WIRE);
    write_file(
        home,
        "sessions/ws/modern/agents/agent-1/wire.jsonl",
        SUBAGENT,
    );
    let source = KimiSource::new(home);
    let mut sink = MemorySink::default();

    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty(), "{stats:?}");
    assert_eq!((stats.files_scanned, stats.events_inserted), (3, 5));
    let event = &sink.events["kimi:modern:main:message:main-a"];
    assert_eq!(event.model, "kimi-k2.6");
    assert_eq!(event.tokens.input, 10);
    assert_eq!(event.tokens.output, 23);
    assert_eq!(event.tokens.cache_read, 100);
    assert_eq!(event.tokens.cache_write, 3);
    assert_eq!(event.ts_ms, 1_780_418_401_900);
    assert_eq!(event.latency_ms, Some(900));
    assert_eq!(event.ttft_ms, Some(150));
    assert!(!event.timing_estimated);
    assert_eq!(event.tool_calls, 2);
    assert_eq!(event.tool_names, ["Read"]);
    assert_eq!(event.cwd.as_deref(), Some("g:/Example Project"));
    let next = &sink.events["kimi:modern:main:step:step-two"];
    assert!(next.is_error);
    assert_eq!(next.model, "kimi-k2.5");
    let agent = &sink.events["kimi:modern:agent-1:step:agent-step"];
    assert!(agent.is_subagent);
    assert_eq!(agent.tool_names, ["Search"]);
    assert_eq!(agent.cwd, event.cwd);
    let modern = &sink.sessions[&(HARNESS, "modern".into())];
    assert_eq!(
        modern.title.as_deref(),
        Some("Inspect the synthetic project")
    );
    assert_eq!(
        modern.source_path.as_deref().map(Path::new),
        Some(main.as_path())
    );
    assert!(sink.events["kimi:legacy:main:message:legacy-b"].is_error);
    let missing_cwd = &sink.events["kimi:legacy:main:message:legacy-a"];
    assert!(missing_cwd.cwd.is_none());
    assert_eq!(missing_cwd.tool_calls, 2);
    assert_eq!(
        sink.sessions[&(HARNESS, "legacy".into())].title.as_deref(),
        Some("First synthetic prompt")
    );

    let second = source.sync(&mut sink);
    assert!(second.errors.is_empty(), "{second:?}");
    assert_eq!((second.files_changed, second.events_inserted), (0, 0));
}

#[test]
fn partial_append_joins_earlier_projection_and_rewrite_reuses_id() {
    let tmp = tempfile::tempdir().unwrap();
    let complete = WIRE
        .lines()
        .find(|line| line.contains("\"llmStreamDurationMs\""))
        .unwrap();
    let split = WIRE.find(complete).unwrap();
    let before = &WIRE[..split];
    let path = write_file(
        tmp.path(),
        "sessions/ws/live/wire.jsonl",
        &WIRE[..split + 50],
    );
    let source = KimiSource::new(tmp.path());
    let mut sink = MemorySink::default();
    let id = "kimi:live:main:message:main-a";
    let first = source.sync(&mut sink);
    assert!(first.errors.is_empty(), "{first:?}");
    assert_eq!(first.events_inserted, 1);
    assert_eq!(sink.events[id].tokens.output, 22);
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(file, "{}", &complete[50..]).unwrap();
    drop(file);
    let append = source.sync(&mut sink);
    assert!(append.errors.is_empty(), "{append:?}");
    assert_eq!((append.files_changed, append.events_inserted), (1, 0));
    assert_eq!(sink.events[id].tokens.output, 23);
    assert_eq!(sink.events[id].model, "kimi-k2.6");
    assert_eq!(sink.events[id].tool_calls, 2);
    assert_eq!(source.sync(&mut sink).files_changed, 0);

    let rewrite = format!(
        "{before}{}\n",
        complete.replace("\"output\":23", "\"output\":41")
    )
    .replace("\"retry-me\"", "\"retry\"");
    fs::write(path, rewrite).unwrap();
    let changed = source.sync(&mut sink);
    assert!(changed.errors.is_empty(), "{changed:?}");
    assert_eq!((changed.files_changed, changed.events_inserted), (1, 0));
    assert_eq!(sink.events[id].tokens.output, 41);
    assert!(sink.events[id].cwd.is_none());

    write_file(
        tmp.path(),
        "sessions/ws/live/state.json",
        r#"{"cwd":"C:/Example/","gitBranch":"demo","title":"Synthetic title"}"#,
    );
    let state = source.sync(&mut sink);
    assert!(state.errors.is_empty(), "{state:?}");
    assert_eq!(state.events_inserted, 0);
    assert_eq!(sink.events[id].cwd.as_deref(), Some("c:/Example"));
    assert_eq!(sink.events[id].git_branch.as_deref(), Some("demo"));
    assert_eq!(
        sink.sessions[&(HARNESS, "live".into())].title.as_deref(),
        Some("Synthetic title")
    );
}

/// Kimi Code 2.x writes the model alias in `usage.record` and the provider model only in
/// the later `turn.ended.modelSteps`, possibly in another read.
#[test]
fn turn_end_model_steps_replace_the_alias_across_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let log = include_str!("../../../../fixtures/kimi/model-steps.jsonl");
    let lines: Vec<&str> = log.lines().collect();
    let wire = write_file(
        home,
        "sessions/ws/steps/agents/main/wire.jsonl",
        &format!("{}\n", lines[..7].join("\n")),
    );
    let source = KimiSource::new(home);
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    let first = "kimi:steps:main:message:chatcmpl-demo-1";
    assert_eq!(sink.events[first].model, "__kimi_env_model__");

    fs::write(&wire, log).unwrap();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty(), "{stats:?}");
    assert_eq!(stats.events_inserted, 1);
    assert_eq!(sink.events.len(), 2);
    for event in sink.events.values() {
        assert_eq!(event.model, "demo-provider-model", "{}", event.id);
    }
    assert_eq!(sink.events[first].tokens.input, 100);
    assert_eq!(sink.events[first].tokens.cache_read, 300);

    let mut fresh = MemorySink::default();
    assert_eq!(KimiSource::new(home).sync(&mut fresh).events_inserted, 2);
    let mut a: Vec<_> = fresh.events.values().map(|e| (&e.id, &e.model)).collect();
    let mut b: Vec<_> = sink.events.values().map(|e| (&e.id, &e.model)).collect();
    a.sort();
    b.sort();
    assert_eq!(a, b);
}

/// Kimi's usage replay 1 parses only wires with model steps.
#[test]
fn usage_replay_reads_only_wires_with_model_steps() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    write_file(
        home,
        "sessions/ws/steps/agents/main/wire.jsonl",
        include_str!("../../../../fixtures/kimi/model-steps.jsonl"),
    );
    write_file(home, "sessions/ws/plain/wire.jsonl", WIRE);
    let source = KimiSource::new(home);
    let mut sink = MemorySink::default();
    let stats =
        crate::common::with_replay_scope(crate::ReplayScope::Usage, || source.sync(&mut sink));
    assert!(stats.errors.is_empty(), "{stats:?}");
    assert_eq!((stats.files_scanned, stats.files_changed), (2, 1));
    assert_eq!(sink.events.len(), 2);
    for event in sink.events.values() {
        assert_eq!(event.session_id, "steps");
        assert_eq!(event.model, "demo-provider-model");
    }
}

#[test]
fn main_and_subagent_wire_charging_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    write_file(home, "sessions/ws/idem/session-meta/state.json", STATE);
    let main_path = write_file(home, "sessions/ws/idem/agents/main/wire.jsonl", WIRE);
    let sub_path = write_file(home, "sessions/ws/idem/agents/agent-1/wire.jsonl", SUBAGENT);

    let source = KimiSource::new(home);
    let mut sink = MemorySink::default();

    let first = source.sync(&mut sink);
    assert!(first.errors.is_empty(), "{first:?}");
    assert_eq!(first.events_inserted, 3);
    let total_tokens =
        |s: &MemorySink| -> u64 { s.events.values().map(|e| e.tokens.total()).sum() };
    let initial_tokens = total_tokens(&sink);

    // Repeated sync with no changes must insert nothing and keep totals identical.
    let second = source.sync(&mut sink);
    assert!(second.errors.is_empty(), "{second:?}");
    assert_eq!((second.files_changed, second.events_inserted), (0, 0));
    assert_eq!(total_tokens(&sink), initial_tokens);

    // Appending a foreign-agent record to main and a duplicate step to agent-1 must not double-bill.
    {
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&main_path)
            .unwrap();
        writeln!(
            f,
            r#"{{"type":"context.append_loop_event","agentId":"agent-1","time":1780418405000,"event":{{"type":"step.end","uuid":"agent-step","usage":{{"inputOther":4,"output":27,"inputCacheRead":17}}}}}}"#
        )
        .unwrap();
    }
    {
        let mut f = fs::OpenOptions::new().append(true).open(&sub_path).unwrap();
        writeln!(
            f,
            r#"{{"type":"context.append_loop_event","agentId":"agent-1","time":1780418406000,"event":{{"type":"step.end","uuid":"agent-step","model":"kimi-k2.5","usage":{{"inputOther":4,"output":27,"inputCacheRead":17}}}}}}"#
        )
        .unwrap();
    }
    let third = source.sync(&mut sink);
    assert!(third.errors.is_empty(), "{third:?}");
    assert_eq!(third.events_inserted, 0);
    assert_eq!(sink.events.len(), 3);
    assert_eq!(total_tokens(&sink), initial_tokens);

    // Fresh replay produces the exact same event set and totals.
    let mut replay = MemorySink::default();
    let replayed = KimiSource::new(home).sync(&mut replay);
    assert!(replayed.errors.is_empty(), "{replayed:?}");
    assert_eq!(replay.events, sink.events);
}
