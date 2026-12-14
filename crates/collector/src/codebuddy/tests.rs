// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::fs;
use std::io::Write;

use tokencup_model::{Harness, MemorySink, UsageSource};

use super::{shared, CodeBuddySource};

const STEPS: &str = include_str!("../../../../fixtures/codebuddy/steps.jsonl");
const AGENT: &str = include_str!("../../../../fixtures/codebuddy/worker.jsonl");

#[test]
fn counts_steps_once_and_keeps_tools_across_syncs() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("projects/demo");
    let agents = project.join("s1/subagents");
    fs::create_dir_all(&agents).unwrap();
    let path = project.join("s1.jsonl");
    let split = STEPS.find(r#"{"type":"function_call","id":"c1""#).unwrap();
    fs::write(&path, &STEPS[..split]).unwrap();
    let source = CodeBuddySource::new(root.path());
    let mut sink = MemorySink::default();
    let first = source.sync(&mut sink);
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.events_inserted, 0);

    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(&STEPS.as_bytes()[split..STEPS.len() - 1])
        .unwrap();
    let next = source.sync(&mut sink);
    assert!(next.errors.is_empty(), "{:?}", next.errors);
    assert_eq!(next.events_inserted, 2);
    let step = &sink.events["codebuddy:s1:m1:1"];
    assert_eq!(
        (
            step.tokens.input,
            step.tokens.cache_read,
            step.tokens.output,
            step.tokens.reasoning
        ),
        (200, 1000, 40, 3)
    );
    assert_eq!(step.model, "gpt-demo");
    assert_eq!(step.cwd.as_deref(), Some("g:/work/sample"));
    assert_eq!(step.git_branch.as_deref(), Some("main"));
    assert_eq!(step.tool_calls, 2);
    assert_eq!(step.tool_names, ["Bash", "Read"]);
    let second = &sink.events["codebuddy:s1:m1:2"];
    assert_eq!(second.latency_ms, Some(100));
    assert!(second.timing_estimated);
    assert_eq!(
        (
            second.tokens.input,
            second.tokens.cache_read,
            second.tokens.output
        ),
        (100, 400, 7)
    );
    assert_eq!(
        sink.sessions[&(Harness::Codebuddy, "s1".into())]
            .title
            .as_deref(),
        Some("Add synthetic parser coverage")
    );
    file.write_all(b"\n").unwrap();
    drop(file);

    fs::write(agents.join("agent.jsonl"), AGENT).unwrap();
    let next = source.sync(&mut sink);
    assert!(next.errors.is_empty(), "{:?}", next.errors);
    assert_eq!(next.events_inserted, 1);
    let agent = &sink.events["codebuddy:agent-session:m1:1"];
    assert!(agent.is_subagent);
    assert_eq!(agent.session_id, "s1");
    assert_eq!(agent.cwd.as_deref(), Some("g:/work/sample"));
    let meta = &sink.sessions[&(Harness::Codebuddy, "s1".into())];
    assert_eq!(meta.title.as_deref(), Some("Collector test session"));
    assert_eq!(
        meta.source_path.as_deref().map(std::path::Path::new),
        Some(path.as_path())
    );
    assert_eq!(source.sync(&mut sink).files_changed, 0);

    // Truncation resets the inherited cwd, branch and tool counts.
    fs::write(&path, STEPS.lines().nth(4).unwrap().to_owned() + "\n").unwrap();
    let rewrite = source.sync(&mut sink);
    assert!(rewrite.errors.is_empty(), "{:?}", rewrite.errors);
    assert_eq!(rewrite.events_inserted, 0);
    let step = &sink.events["codebuddy:s1:m1:1"];
    assert_eq!(step.cwd, None);
    assert_eq!(step.tool_names, ["Bash"]);
}

#[test]
fn raw_token_aliases_and_write_tokens_are_normalized() {
    let counts = shared::sdk_tokens(&serde_json::json!({"rawUsage": {
        "prompt_tokens": 1000, "completion_tokens": 50,
        "cache_read_input_tokens": 600, "cached_tokens": 600, "cache_creation_input_tokens": 100,
        "completion_tokens_details": {"reasoning_tokens": 20}
    }}))
    .unwrap();
    assert_eq!(
        (
            counts.input,
            counts.output,
            counts.cache_read,
            counts.cache_write,
            counts.reasoning
        ),
        (300, 50, 600, 100, 20)
    );
}
