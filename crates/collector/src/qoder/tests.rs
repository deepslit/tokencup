// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use tokencup_model::{Harness, MemorySink, UsageSource};

use super::QoderSource;

const LOG: &str = include_str!("../../../../fixtures/qoder/transcript.jsonl");
const WORKER: &str = include_str!("../../../../fixtures/qoder/worker.jsonl");
const SETTINGS: &str = include_str!("../../../../fixtures/qoder/settings.jsonc");

fn setup(root: &Path) -> PathBuf {
    let project = root.join("projects/demo");
    fs::create_dir_all(&project).unwrap();
    fs::write(root.join("settings.json"), SETTINGS).unwrap();
    project.join("session.jsonl")
}

#[test]
fn editions_deduplicate_streams_and_distinguish_input_semantics() {
    let root = tempfile::tempdir().unwrap();
    let path = setup(root.path());
    fs::write(&path, LOG).unwrap();
    // Both editions can be pointed at one location. Their cursor namespaces
    // must still stay distinct, just like their request IDs.
    let source = QoderSource {
        global: Some(root.path().into()),
        china: Some(root.path().into()),
    };
    let mut sink = MemorySink::default();
    let first = source.sync(&mut sink);
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.events_inserted, 8);
    for edition in ["global", "cn"] {
        let error = &sink.events[&format!("qoder:{edition}:api-error")];
        assert_eq!(
            error.capture.error_kind,
            Some(tokencup_model::ErrorKind::RateLimit)
        );
        assert_eq!(error.tokens, tokencup_model::TokenCounts::default());
        let reply = &sink.events[&format!("qoder:{edition}:reply")];
        assert_eq!(
            (
                reply.tokens.input,
                reply.tokens.output,
                reply.tokens.cache_read,
                reply.tokens.cache_write
            ),
            (70, 10, 20, 10)
        );
        assert_eq!(reply.ts_ms % 1000, 123);
        assert_eq!(reply.latency_ms, Some(1_123));
        assert!(reply.timing_estimated);
        assert_eq!(reply.model, "demo");
        assert_eq!(reply.tool_names, ["Read"]);
        assert_eq!(reply.cwd.as_deref(), Some("c:/work/qoder-demo"));
        assert_eq!(reply.git_branch.as_deref(), Some("main"));
        let cached = &sink.events[&format!("qoder:{edition}:cached")];
        assert_eq!(
            (
                cached.tokens.input,
                cached.tokens.cache_write,
                cached.tokens.cache_write_1h
            ),
            (100, 6, 4)
        );
        let official = &sink.events[&format!("qoder:{edition}:official")];
        assert_eq!(official.tokens.input, 0);
        assert_eq!(official.cost_usd, None);
    }
    let session = &sink.sessions[&(Harness::Qoder, "global:session".into())];
    assert_eq!(session.title.as_deref(), Some("Verify synthetic requests"));
    assert_eq!(source.sync(&mut sink).files_changed, 0);
}

#[test]
fn inherited_requests_keep_main_attribution_and_partial_updates_keep_high_water() {
    let root = tempfile::tempdir().unwrap();
    let path = setup(root.path());
    fs::write(&path, LOG).unwrap();
    let source = QoderSource::new(root.path());
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 4);

    let agents = path.with_extension("").join("subagents");
    fs::create_dir_all(&agents).unwrap();
    let worker = agents.join("agent.jsonl");
    fs::write(&worker, &WORKER[..WORKER.len() - 1]).unwrap();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(stats.events_inserted, 1);
    assert!(!sink.events["qoder:global:reply"].is_subagent);
    assert_eq!(sink.events["qoder:global:reply"].tokens.output, 10);
    let agent = &sink.events["qoder:global:worker-request"];
    assert_eq!(agent.session_id, "global:session");
    assert!(agent.is_subagent);
    assert_eq!(agent.cwd.as_deref(), Some("c:/work/qoder-demo"));

    let mut file = fs::OpenOptions::new().append(true).open(&worker).unwrap();
    file.write_all(b"\n").unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    let fuller = WORKER
        .lines()
        .nth(1)
        .unwrap()
        .replace(r#""output_tokens":3"#, r#""output_tokens":12"#);
    writeln!(file, "{fuller}").unwrap();
    drop(file);
    assert_eq!(source.sync(&mut sink).events_inserted, 0);
    assert_eq!(sink.events["qoder:global:worker-request"].tokens.output, 12);

    fs::write(&worker, WORKER.lines().nth(1).unwrap().to_owned() + "\n").unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 0);
    assert_eq!(sink.events["qoder:global:worker-request"].tokens.output, 12);
    let standalone = path.with_file_name("no-cwd.jsonl");
    let line = WORKER
        .lines()
        .nth(1)
        .unwrap()
        .replace("worker-request", "standalone");
    fs::write(&standalone, format!("{line}\n")).unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    assert_eq!(sink.events["qoder:global:standalone"].cwd, None);
}
