// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::fs::{self, OpenOptions};
use std::io::Write;

use tokencup_model::{MemorySink, ModelResult};

use super::*;

const OMP: &str = include_str!("../../../../fixtures/omp/usage.jsonl");

#[test]
fn imports_title_slot_and_off_thread_usage_with_measured_timing() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    fs::write(&path, OMP).unwrap();
    let source = OmpSource::new(root.path());
    let mut sink = MemorySink::default();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(stats.events_inserted, 2);
    assert_eq!(source.sync(&mut sink).files_changed, 0);
    let session = &sink.sessions[&(Harness::Omp, "omp-demo".into())];
    assert!(session.cwd.is_none());
    assert_eq!(session.title.as_deref(), Some("Oh My Pi demo"));
    let event = &sink.events["omp:assistant:1700000001500:request"];
    assert_eq!(event.latency_ms, Some(1035));
    assert_eq!(event.ttft_ms, Some(410));
    assert!(!event.timing_estimated);
    assert_eq!(event.tokens.input, 5);
    assert_eq!(event.tokens.cache_read, 6);
    assert_eq!(event.tokens.reasoning, 1);
    assert!(sink.events["omp:model_usage:1700000002000:judge"].is_error);
}

#[test]
fn append_reuses_header_and_shorter_rewrite_keeps_the_id() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    fs::write(&path, OMP).unwrap();
    let source = OmpSource::new(root.path());
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 2);
    let appended = r#"{"type":"model_usage","id":"late","timestamp":"2023-11-14T22:13:24Z","model":"late","usage":{"input":10}}"#;
    writeln!(
        OpenOptions::new().append(true).open(&path).unwrap(),
        "{appended}"
    )
    .unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    assert_eq!(
        sink.events["omp:model_usage:1700000004000:late"].session_id,
        "omp-demo"
    );
    fs::write(
        &path,
        format!(
            "{}\n{appended}\n",
            OMP.lines().take(2).collect::<Vec<_>>().join("\n")
        ),
    )
    .unwrap();
    let result = source.sync(&mut sink);
    assert_eq!((result.files_changed, result.events_inserted), (1, 0));
}

#[test]
fn validates_profile_components() {
    assert_eq!(parser::profile(Some(" work-1 ")), Some(Some("work-1")));
    assert_eq!(parser::profile(Some("default")), Some(None));
    assert_eq!(parser::profile(Some("../bad")), None);
    assert_eq!(parser::profile(Some("com1.profile")), None);
}

#[test]
fn picks_up_a_title_slot_edit_alongside_an_append() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    let padding = " ".repeat(5000);
    fs::write(&path, format!("{OMP}{padding}\n")).unwrap();
    let source = OmpSource::new(root.path());
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 2);
    let content = OMP.replace("Oh My Pi demo", "Edited title!");
    fs::write(&path, format!("{content}{padding}\n{{\"type\":\"model_usage\",\"id\":\"new\",\"usage\":{{\"input\":1}}}}\n")).unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    assert_eq!(
        sink.sessions[&(Harness::Omp, "omp-demo".into())]
            .title
            .as_deref(),
        Some("Edited title!")
    );
}

/// Model keys by entry id.
fn models(sink: &MemorySink) -> Vec<(&str, &str)> {
    let mut models: Vec<_> = sink
        .events
        .iter()
        .map(|(id, event)| (id.rsplit(':').next().unwrap(), event.model.as_str()))
        .collect();
    models.sort_unstable();
    models
}

const TIERS: &str = include_str!("../../../../fixtures/omp/service-tiers.jsonl");
const TIER_MODELS: [(&str, &str); 16] = [
    ("a1", "gpt-demo"),
    ("a2", "gpt-demo [Fast?]"),
    ("a3", "openrouter/claude-demo"),
    ("a4", "claude-demo [Ultrafast?]"),
    ("a5", "gpt-demo [Fast]"),
    ("a6", "gpt-demo [Standard]"),
    ("a7", "gpt-demo [Flex]"),
    ("a8", "gpt-demo"),
    ("a9", "gpt-demo"),
    ("b1", "gemini-demo"),
    ("b2", "other-demo"),
    ("c1", "gpt-demo"),
    ("c2", "gpt-demo [Fast?]"),
    ("c3", "claude-demo [Fast?]"),
    ("c4", "gpt-demo"),
    ("m1", "gpt-demo"),
];

#[test]
fn reads_served_tiers_first_and_settings_only_as_requests() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    let source = OmpSource::new(root.path());
    let mut sink = MemorySink::default();
    fs::write(&path, TIERS).unwrap();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(models(&sink), TIER_MODELS);

    // The setting survives a checkpoint between any two lines.
    let mut sink = MemorySink::default();
    fs::write(&path, "").unwrap();
    for line in TIERS.lines() {
        writeln!(
            OpenOptions::new().append(true).open(&path).unwrap(),
            "{line}"
        )
        .unwrap();
        assert!(source.sync(&mut sink).errors.is_empty());
    }
    assert_eq!(models(&sink), TIER_MODELS);
}

/// Usage replay 2 (repeated responses) parses every session, with or without a tier.
#[test]
fn usage_replay_reads_every_session() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("tiers.jsonl"), TIERS).unwrap();
    fs::write(root.path().join("plain.jsonl"), OMP).unwrap();
    let source = OmpSource::new(root.path());
    let mut sink = MemorySink::default();
    let stats =
        crate::common::with_replay_scope(crate::ReplayScope::Usage, || source.sync(&mut sink));
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!((stats.files_scanned, stats.files_changed), (2, 2));
    let marked: Vec<_> = TIER_MODELS
        .into_iter()
        .filter(|(_, model)| model.ends_with(']'))
        .collect();
    let read = models(&sink);
    assert!(marked.iter().all(|model| read.contains(model)));
    assert!(read.len() > marked.len());
}

/// Oh My Pi 19.6 can append one response twice under new entry ids. A later response
/// with the same id but other usage (a provider with fixed ids) still counts.
#[test]
fn a_repeated_response_is_counted_once_across_reads() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    let log = include_str!("../../../../fixtures/omp/repeated-response.jsonl");
    let lines: Vec<&str> = log.lines().collect();
    // The first copy arrives in one read and the repeat in the next.
    fs::write(&path, format!("{}\n", lines[..4].join("\n"))).unwrap();
    let source = OmpSource::new(root.path());
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    fs::write(&path, log).unwrap();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(stats.events_inserted, 1);
    let mut ids: Vec<_> = sink.events.keys().cloned().collect();
    ids.sort();
    assert_eq!(
        ids,
        [
            "omp:assistant:1797321602000:a1",
            "omp:assistant:1797321605000:a3"
        ]
    );
    let mut fresh = MemorySink::default();
    assert_eq!(
        OmpSource::new(root.path()).sync(&mut fresh).events_inserted,
        2
    );
}

/// A response repeated in the middle of a turn is no extra model call of the turn.
#[test]
fn a_repeated_response_is_not_captured_twice() {
    #[derive(Default)]
    struct Captures {
        inner: MemorySink,
        turns: std::collections::BTreeMap<String, tokencup_model::CapturedTurn>,
    }
    impl tokencup_model::UsageSink for Captures {
        fn get_cursor(&self, key: &str) -> ModelResult<Option<tokencup_model::FileCursor>> {
            self.inner.get_cursor(key)
        }
        fn set_cursor(&mut self, cursor: tokencup_model::FileCursor) -> ModelResult<()> {
            self.inner.set_cursor(cursor)
        }
        fn upsert_session(&mut self, session: tokencup_model::SessionMeta) -> ModelResult<()> {
            self.inner.upsert_session(session)
        }
        fn insert_events(&mut self, events: Vec<tokencup_model::UsageEvent>) -> ModelResult<usize> {
            self.inner.insert_events(events)
        }
        fn record_capture(
            &mut self,
            _: Harness,
            _: &str,
            _: &str,
            batch: tokencup_model::CaptureBatch,
        ) -> ModelResult<()> {
            for turn in batch.turns {
                self.turns.insert(turn.id.clone(), turn);
            }
            Ok(())
        }
    }
    let root = tempfile::tempdir().unwrap();
    // The repeated response asks for a tool, so the turn goes on.
    let log = include_str!("../../../../fixtures/omp/repeated-response.jsonl").replace(
        r#""stopReason":"stop","timestamp":1797321601900"#,
        r#""stopReason":"toolUse","timestamp":1797321601900"#,
    );
    fs::write(root.path().join("session.jsonl"), log).unwrap();
    let mut sink = Captures::default();
    let stats = OmpSource::new(root.path()).sync(&mut sink);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    let calls: Vec<_> = sink.turns.values().map(|turn| turn.model_calls).collect();
    assert_eq!(calls, [2]);
}
