use super::*;

#[test]
fn captures_exported_tool_arguments_as_metadata_and_both_compaction_markers() {
    let steps = [
        serde_json::json!({"step_index": 0, "type": "USER_INPUT",
            "created_at": 1780418400100i64, "content": "<USER_REQUEST>Keep going</USER_REQUEST>"}),
        serde_json::json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": 1780418400200i64, "tool_calls": [
                {"function": {"name": "run_command", "arguments": "{\"CommandLine\":\"cd demo && cargo test\"}"}},
                {"name": "write_file", "arguments": {"path": "demo.rs", "content": "one\ntwo"}},
                {"name": "write_file", "success": false, "arguments": {"path": "failed.rs", "content": "three"}}
            ]}),
        serde_json::json!({"step_index": 2, "type": "CONTEXT_COMPACTED", "created_at": 1780418400300i64}),
        serde_json::json!({"step_index": 3, "type": "CONTEXT_COMPACTION", "created_at": 1780418400400i64}),
    ].into_iter().enumerate().map(|(index, step)| (index as u64, serde_json::from_value(step).unwrap())).collect();
    let capture = capture_transcript(&steps, None);
    assert_eq!(capture.turns[0].prompts, 1);
    assert_eq!(capture.turns[0].tool_calls, 3);
    assert_eq!(capture.tools[0].command.as_deref(), Some("cargo"));
    assert_eq!(capture.tools[1].edits[0].added, 2);
    assert!(capture.tools[2].edits.is_empty());
    assert_eq!(capture.facts.len(), 2);
}
use rusqlite::Connection;
use tokencup_model::{MemorySink, TokenCounts};

const DESKTOP: &str = include_str!("../../../../fixtures/antigravity/desktop.jsonl");
const CLI: &str = include_str!("../../../../fixtures/antigravity/cli.jsonl");
const SUMMARY: &str = include_str!("../../../../fixtures/antigravity/summary.sql");
const FORK_PARENT: &str = include_str!("../../../../fixtures/antigravity/fork-parent.jsonl");
const FORK_CHILD: &str = include_str!("../../../../fixtures/antigravity/fork-child.jsonl");
const PARENT_ID: &str = "4739ab0b-6e95-4e41-9104-07bbbb50549a";
const FORK_ID: &str = "70cef75b-edce-47b6-8ab2-d9bf3283bed9";

fn write_file(base: &Path, file: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
    let path = base.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, bytes).unwrap();
    path
}

fn end_cooldown(source: &AntigravitySource, path: &Path) {
    let mut state = source.runtime.lock().unwrap();
    let last = state.live.attempts.get_mut(path).unwrap();
    last.due = Instant::now();
}

#[test]
fn capture_replay_reads_only_exported_conversations() {
    let home = tempfile::tempdir().unwrap();
    write_file(
        home.path(),
        "brain/desktop/.system_generated/logs/transcript_full",
        DESKTOP,
    );
    for file in [
        "conversations/native-only.db",
        "conversations/desktop.db",
        "conversation_summaries.db",
    ] {
        write_file(home.path(), file, "not a SQLite database");
    }
    let source = AntigravitySource::new(home.path());
    let mut sink = MemorySink::default();
    let stats =
        crate::common::with_replay_scope(crate::ReplayScope::Capture, || source.sync(&mut sink));
    assert!(stats.errors.is_empty());
    assert_eq!((stats.files_scanned, stats.files_changed), (1, 1));
    assert!(sink.events.is_empty());
    assert!(sink.sessions.is_empty());
}

#[test]
fn numbered_chunks_resume_an_oversized_step_with_usage() {
    use std::io::Write;

    let tmp = tempfile::tempdir().unwrap();
    let cli = tmp.path().join("antigravity-cli");
    let chunk_dir = "brain/cli/logs/chunks/transcript_full";
    let (head, tail) = CLI.split_once("\"input_tokens\"").unwrap();
    let first = write_file(&cli, &format!("{chunk_dir}/00000000.jsonl"), []);
    let second = write_file(&cli, &format!("{chunk_dir}/00000001.jsonl"), []);
    let mut first = fs::File::create(first).unwrap();
    let mut second = fs::File::create(second).unwrap();
    write!(first, "{head}\"detail\":\"").unwrap();
    for chunk in [&mut first, &mut second] {
        for _ in 0..160 {
            chunk.write_all(&[b'x'; 64 * 1024]).unwrap();
        }
    }
    write!(second, "\",\"input_tokens\"{tail}").unwrap();
    drop((first, second));
    let source = AntigravitySource::new(tmp.path());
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
    assert_eq!(totals, (1, 1, 0));
    assert_eq!(sink.events["antigravity:cli:1"].tokens.output, 21);
}

#[test]
fn both_layouts_deduplicate_steps_and_recover_native_only_usage() {
    let tmp = tempfile::tempdir().unwrap();
    let desktop = tmp.path().join("antigravity");
    let cli = tmp.path().join("antigravity-cli");
    let full = write_file(
        &desktop,
        "brain/desktop/.system_generated/logs/transcript_full",
        DESKTOP,
    );
    let split = CLI.find("\"cache_read_tokens\"").unwrap();
    let chunk_dir = "brain/deeper/cli/logs/chunks/transcript_full";
    write_file(
        &cli,
        &format!("{chunk_dir}/00000000.jsonl"),
        &CLI.as_bytes()[..split],
    );
    write_file(
        &cli,
        &format!("{chunk_dir}/00000001.jsonl"),
        &CLI.as_bytes()[split..],
    );
    // Duplicate CLI conversation under the desktop root.
    write_file(
        &desktop,
        "brain/cli/.system_generated/logs/transcript_full.jsonl",
        CLI,
    );
    let summary = desktop.join("conversation_summaries.db");
    let db = Connection::open(&summary).unwrap();
    db.execute_batch(SUMMARY).unwrap();
    drop(db);
    fs::create_dir(desktop.join("conversations")).unwrap();
    let recovered = desktop.join("conversations/recovered.db");
    native::tests::write_db(&recovered, 42, "recovered");
    let original = fs::read(&recovered).unwrap();

    let source = AntigravitySource::new(tmp.path());
    assert_eq!(
        source.watch_roots(),
        vec![
            cli.clone(),
            desktop.clone(),
            tmp.path().join("antigravity-ide"),
            tmp.path().join("antigravity-acp"),
        ]
    );
    let mut sink = MemorySink::default();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty(), "{stats:?}");
    assert_eq!(stats.events_inserted, 4);
    let desktop_event = &sink.events["antigravity:desktop:1"];
    assert_eq!(desktop_event.model, "gemini-4-hydrogen-high");
    assert_eq!(desktop_event.tokens.input, 14);
    assert_eq!(desktop_event.tokens.output, 32);
    assert_eq!(desktop_event.tokens.cache_read, 120);
    assert_eq!(desktop_event.tokens.cache_write, 10);
    assert_eq!(desktop_event.tokens.reasoning, 12);
    assert_eq!(desktop_event.tool_calls, 3);
    assert_eq!(desktop_event.tool_names, ["read_file", "run_command"]);
    assert_eq!(desktop_event.cwd.as_deref(), Some("d:/Example Desktop"));
    let error_event = &sink.events["antigravity:desktop:3"];
    assert!(error_event.is_error);
    assert_eq!(error_event.model, "gemini-4-argon-low");
    assert_eq!(
        sink.sessions[&(HARNESS, "desktop".into())].title.as_deref(),
        Some("Synthetic desktop title")
    );
    let cli_event = &sink.events["antigravity:cli:1"];
    assert_eq!(cli_event.cwd.as_deref(), Some("c:/Example CLI"));
    assert_eq!(cli_event.git_branch.as_deref(), Some("feature/demo"));
    assert_eq!(
        sink.sessions[&(HARNESS, "cli".into())].title.as_deref(),
        Some("Check the CLI export")
    );
    let native = &sink.events["antigravity:recovered:42"];
    assert!(native.is_subagent);
    assert_eq!(native.tokens.output, 8);
    assert_eq!(native.tokens.reasoning, 3);
    assert_eq!(fs::read(&recovered).unwrap(), original);
    assert!(!desktop.join("conversations/recovered.db-wal").exists());

    let unchanged = source.sync(&mut sink);
    assert!(unchanged.errors.is_empty(), "{unchanged:?}");
    assert_eq!((unchanged.files_changed, unchanged.events_inserted), (0, 0));

    // Native timing arrives after the transcript. An unchanged export still gets enriched.
    fs::create_dir(cli.join("conversations")).unwrap();
    native::tests::write_db(&cli.join("conversations/cli.db"), 1, "cli");
    let refreshed = source.sync(&mut sink);
    assert!(refreshed.errors.is_empty(), "{refreshed:?}");
    assert_eq!(refreshed.events_inserted, 0);
    let event = &sink.events["antigravity:cli:1"];
    assert_eq!(event.latency_ms, Some(1000));
    assert_eq!(event.ttft_ms, Some(125));
    assert_eq!(event.ts_ms, 1_780_387_202_100);
    assert!(!event.timing_estimated);
    assert_eq!(event.model, "gemini-4-hydrogen-high");
    assert_eq!(event.tokens.output, 21);

    fs::write(
        &full,
        DESKTOP
            .lines()
            .take(3)
            .collect::<Vec<_>>()
            .join("\n")
            .replace("\"output_tokens\":32", "\"output_tokens\":42"),
    )
    .unwrap();
    let rewritten = source.sync(&mut sink);
    assert!(rewritten.errors.is_empty(), "{rewritten:?}");
    assert_eq!(rewritten.events_inserted, 0);
    assert_eq!(sink.events["antigravity:desktop:1"].tokens.output, 42);
}

fn input_total(sink: &MemorySink) -> u64 {
    sink.events.values().map(|event| event.tokens.input).sum()
}

#[test]
fn forked_steps_are_skipped_retracted_and_never_return() {
    let home = tempfile::tempdir().unwrap();
    let logs = ".system_generated/logs/transcript_full.jsonl";
    write_file(
        home.path(),
        &format!("brain/{PARENT_ID}/{logs}"),
        FORK_PARENT,
    );
    write_file(home.path(), &format!("brain/{FORK_ID}/{logs}"), FORK_CHILD);
    let event = |session: &str, step: u64| format!("antigravity:{session}:{step}");

    // The transcripts are exported before the native databases exist.
    let source = AntigravitySource::new(home.path());
    let mut sink = MemorySink::default();
    let early = source.sync(&mut sink);
    assert!(early.errors.is_empty(), "{early:?}");
    assert_eq!(sink.events.len(), 5);
    assert_eq!(input_total(&sink), 2 * 1800 + 400);

    // The fork's database says its first two steps came from the parent.
    let conversations = home.path().join("conversations");
    fs::create_dir(&conversations).unwrap();
    let _parent = native::tests::write_steps(
        &conversations.join(format!("{PARENT_ID}.db")),
        &[(1, PARENT_ID), (2, PARENT_ID)],
    );
    let fork_db = conversations.join(format!("{FORK_ID}.db"));
    let fork =
        native::tests::write_steps(&fork_db, &[(1, PARENT_ID), (2, PARENT_ID), (3, FORK_ID)]);
    let healed = source.sync(&mut sink);
    assert!(healed.errors.is_empty(), "{healed:?}");
    for step in [1, 2] {
        let retracted = &sink.events[&event(FORK_ID, step)];
        assert_eq!(retracted.tokens, TokenCounts::default());
        assert_eq!(retracted.model, "gemini-4-neon-xhigh");
        assert_eq!(
            sink.events[&event(PARENT_ID, step)].tokens.cache_read,
            5000 + 1000 * (step - 1)
        );
    }
    assert_eq!(sink.events[&event(FORK_ID, 3)].tokens.input, 400);
    assert_eq!(input_total(&sink), 1800 + 400);
    let steady = source.sync(&mut sink);
    assert_eq!((steady.files_changed, steady.events_inserted), (0, 0));

    // With the databases already there, the copied steps are never published.
    let mut fresh = MemorySink::default();
    let first = AntigravitySource::new(home.path()).sync(&mut fresh);
    assert!(first.errors.is_empty(), "{first:?}");
    let mut ids: Vec<_> = fresh.events.keys().cloned().collect();
    ids.sort();
    assert_eq!(
        ids,
        [event(PARENT_ID, 1), event(PARENT_ID, 2), event(FORK_ID, 3)]
    );

    // A fork whose database went away keeps its copied steps out.
    drop(fork);
    fs::remove_file(&fork_db).unwrap();
    let source = AntigravitySource::new(home.path());
    for sink in [&mut sink, &mut fresh] {
        let rescanned = source.sync(sink);
        assert!(rescanned.errors.is_empty(), "{rescanned:?}");
        assert_eq!(input_total(sink), 1800 + 400);
    }
    assert!(!fresh.events.contains_key(&event(FORK_ID, 1)));
}

/// Restores the default slice sizes when a test ends, even if it fails.
struct SliceRows;

impl SliceRows {
    fn set(full: usize, check: usize) -> Self {
        native::SLICE_ROWS.with(|rows| rows.set((full, check)));
        Self
    }
}

impl Drop for SliceRows {
    fn drop(&mut self) {
        native::SLICE_ROWS.with(|rows| rows.set((usize::MAX, usize::MAX)));
    }
}

#[test]
fn a_long_conversation_is_published_after_the_fork_check_before_its_full_read() {
    let home = tempfile::tempdir().unwrap();
    let logs = ".system_generated/logs/transcript_full.jsonl";
    write_file(
        home.path(),
        &format!("brain/{PARENT_ID}/{logs}"),
        FORK_PARENT,
    );
    write_file(home.path(), &format!("brain/{FORK_ID}/{logs}"), FORK_CHILD);
    let conversations = home.path().join("conversations");
    fs::create_dir(&conversations).unwrap();
    let _parent = native::tests::write_steps(
        &conversations.join(format!("{PARENT_ID}.db")),
        &[(1, PARENT_ID), (2, PARENT_ID)],
    );
    let _fork = native::tests::write_steps(
        &conversations.join(format!("{FORK_ID}.db")),
        &[(1, PARENT_ID), (2, PARENT_ID), (3, FORK_ID)],
    );
    let event = |session: &str, step: u64| format!("antigravity:{session}:{step}");
    let published = |sink: &MemorySink| {
        let mut ids: Vec<_> = sink.events.keys().cloned().collect();
        ids.sort();
        ids
    };
    let expected = [event(PARENT_ID, 1), event(PARENT_ID, 2), event(FORK_ID, 3)];
    // Native timing of the synthetic steps; the transcript has its own times.
    let native_ts = 1_780_387_202_100;

    // One step per slice of the full read, a slice per read interval: like a database
    // with thousands of steps. The fork check fits in one slice.
    let _rows = SliceRows::set(1, usize::MAX);
    let mut sink = MemorySink::default();
    let first = AntigravitySource::new(home.path()).sync(&mut sink);
    assert!(first.errors.is_empty(), "{first:?}");
    assert_eq!(published(&sink), expected);
    assert_eq!(input_total(&sink), 1800 + 400);
    let fork_step = &sink.events[&event(FORK_ID, 3)];
    assert_eq!(fork_step.model, "gemini-4-carbon-high");
    assert_ne!(fork_step.ts_ms, native_ts, "the full read is not done yet");

    // A fork check that needs several slices resumes a second later, not after the
    // read cooldown, and publishes what it has confirmed so far.
    let _rows = SliceRows::set(1, 1);
    let source = AntigravitySource::new(home.path());
    let control = crate::common::ReadControl::default();
    let mut sink = MemorySink::default();
    let mut passes = 0;
    while published(&sink) != expected {
        passes += 1;
        assert!(passes <= 3, "{:?}", published(&sink));
        let started = Instant::now();
        let (stats, outcome) = control.run(|| source.sync(&mut sink));
        assert!(stats.errors.is_empty(), "{stats:?}");
        assert!(!sink.events.contains_key(&event(FORK_ID, 1)));
        assert!(!sink.events.contains_key(&event(FORK_ID, 2)));
        if published(&sink) != expected {
            let retry = outcome.retry_at.expect("the check resumes");
            assert!(retry <= started + Duration::from_millis(1500), "{retry:?}");
            std::thread::sleep(retry.saturating_duration_since(Instant::now()));
        }
    }
    assert_eq!(passes, 3);
    assert_eq!(input_total(&sink), 1800 + 400);
    assert_ne!(sink.events[&event(FORK_ID, 3)].ts_ms, native_ts);
}

#[test]
fn a_fork_check_that_cannot_run_soon_does_not_hold_back_usage() {
    let home = tempfile::tempdir().unwrap();
    let logs = ".system_generated/logs/transcript_full.jsonl";
    write_file(home.path(), &format!("brain/{FORK_ID}/{logs}"), FORK_CHILD);
    let conversations = home.path().join("conversations");
    fs::create_dir(&conversations).unwrap();
    let db = conversations.join(format!("{FORK_ID}.db"));
    let writer = native::tests::write_steps(&db, &[(1, PARENT_ID), (2, PARENT_ID), (3, FORK_ID)]);
    // A rollback-journal database is read from a copy, at most one per file in ten minutes.
    writer.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
    drop(writer);
    let event = |step: u64| format!("antigravity:{FORK_ID}:{step}");

    let mut sink = MemorySink::default();
    let first = AntigravitySource::new(home.path()).sync(&mut sink);
    assert!(first.errors.is_empty(), "{first:?}");
    assert_eq!(sink.events.keys().cloned().collect::<Vec<_>>(), [event(3)]);

    // A second reader of the same file must wait ten minutes for its copy. It publishes
    // now and leaves the copied steps for the full read to retract.
    let mut sink = MemorySink::default();
    let started = Instant::now();
    let source = AntigravitySource::new(home.path());
    let (second, _) = crate::common::ReadControl::default().run(|| source.sync(&mut sink));
    assert!(second.errors.is_empty(), "{second:?}");
    assert!(started.elapsed() < READ_INTERVAL);
    let mut ids: Vec<_> = sink.events.keys().cloned().collect();
    ids.sort();
    assert_eq!(ids, [event(1), event(2), event(3)]);
}

#[test]
fn reads_the_standalone_ide_and_acp_homes_once_per_conversation() {
    let tmp = tempfile::tempdir().unwrap();
    let logs = ".system_generated/logs/transcript_full";
    write_file(
        tmp.path(),
        &format!("antigravity-ide/brain/shared/{logs}"),
        DESKTOP,
    );
    write_file(
        tmp.path(),
        &format!("antigravity-acp/brain/shared/{logs}"),
        DESKTOP,
    );
    write_file(
        tmp.path(),
        &format!("antigravity-acp/brain/acp/{logs}"),
        CLI,
    );
    let source = AntigravitySource::new(tmp.path());
    let mut sink = MemorySink::default();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty(), "{stats:?}");
    let mut sessions: Vec<_> = sink.sessions.keys().map(|(_, id)| id.as_str()).collect();
    sessions.sort();
    assert_eq!(sessions, ["acp", "shared"]);
    assert_eq!(stats.files_scanned, 2);
    let first = tmp
        .path()
        .join("antigravity-ide")
        .join("brain")
        .join("shared")
        .join(".system_generated/logs")
        .join("transcript_full");
    assert_eq!(
        sink.sessions[&(HARNESS, "shared".into())]
            .source_path
            .as_deref(),
        Some(first.to_string_lossy().as_ref())
    );
    assert!(sink.events.contains_key("antigravity:acp:1"));
}

#[test]
fn fractional_epoch_seconds_are_accepted_as_creation_times() {
    let step = |created: serde_json::Value| -> Step {
        serde_json::from_value(serde_json::json!({
            "step_index": 1, "type": "PLANNER_RESPONSE", "created_at": created
        }))
        .unwrap()
    };
    assert_eq!(
        step(serde_json::json!(1780418400.25)).timestamp_ms(),
        Some(1_780_418_400_250)
    );
    assert_eq!(
        step(serde_json::json!(1780418400250.0)).timestamp_ms(),
        Some(1_780_418_400_250)
    );
    assert_eq!(
        step(serde_json::json!(1780418400)).timestamp_ms(),
        Some(1_780_418_400_000)
    );
    for invalid in [
        serde_json::json!(0.5),
        serde_json::json!(-3.0),
        serde_json::json!(0),
    ] {
        assert_eq!(step(invalid).timestamp_ms(), None);
    }
}

#[test]
fn changing_database_preserves_cursor_and_other_conversations_sync() {
    let tmp = tempfile::tempdir().unwrap();
    let conversations = tmp.path().join("conversations");
    fs::create_dir(&conversations).unwrap();
    let path = conversations.join("locked.db");
    native::tests::write_db(&path, 1, "locked");
    let source = AntigravitySource::new(tmp.path());
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    let saved = sink.cursors[&cursor_key(HARNESS, &path)].clone();
    let writer = Connection::open(&path).unwrap();
    native::tests::insert_step(&writer, 2, "locked");
    // Simulate a hot rollback journal while the writer is unavailable.
    let journal = database::sidecar(&path, "-journal");
    fs::write(&journal, [1; 8]).unwrap();
    let other = conversations.join("unlocked.db");
    native::tests::write_db(&other, 5, "unlocked");

    end_cooldown(&source, &path);
    let locked = source.sync(&mut sink);
    assert!(locked.errors.is_empty());
    assert_eq!(locked.events_inserted, 1);
    assert_eq!(sink.cursors[&saved.key], saved);

    fs::remove_file(journal).unwrap();
    let throttled = source.sync(&mut sink);
    assert!(throttled.errors.is_empty());
    assert_eq!(throttled.events_inserted, 0);
    assert_eq!(sink.cursors[&saved.key], saved);

    writer
        .execute_batch("PRAGMA journal_mode=WAL; UPDATE steps SET status=status WHERE idx=2;")
        .unwrap();
    end_cooldown(&source, &path);
    let resumed = source.sync(&mut sink);
    assert!(resumed.errors.is_empty(), "{resumed:?}");
    assert_eq!(resumed.events_inserted, 1);
    assert_eq!(sink.events.len(), 3);
    assert_eq!(source.sync(&mut sink).files_changed, 0);
}

#[test]
fn appends_and_late_completion_survive_restart_and_throttle() {
    let tmp = tempfile::tempdir().unwrap();
    let conversations = tmp.path().join("conversations");
    fs::create_dir(&conversations).unwrap();
    let path = conversations.join("delta.db");
    native::tests::write_db(&path, 1, "delta");
    let writer = Connection::open(&path).unwrap();
    writer
        .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE wal_fixture (id INTEGER);")
        .unwrap();
    writer.execute("UPDATE steps SET status=2", []).unwrap();
    for index in 2..=20 {
        native::tests::insert_step(&writer, index, "delta");
    }
    let mut sink = MemorySink::default();
    assert_eq!(
        AntigravitySource::new(tmp.path())
            .sync(&mut sink)
            .events_inserted,
        19
    );

    let source = AntigravitySource::new(tmp.path());
    writer
        .execute("UPDATE steps SET status=3 WHERE idx=1", [])
        .unwrap();
    native::tests::insert_step(&writer, 21, "delta");
    let updated = source.sync(&mut sink);
    assert!(updated.errors.is_empty(), "{updated:?}");
    assert_eq!(updated.events_inserted, 2);
    assert_eq!(sink.events.len(), 21);

    native::tests::insert_step(&writer, 22, "delta");
    assert_eq!(source.sync(&mut sink).events_inserted, 0);
    end_cooldown(&source, &path);
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    assert_eq!(source.sync(&mut sink).files_changed, 0);
}

#[test]
fn caches_summaries_for_new_conversations_across_passes() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        tmp.path(),
        "brain/desktop/.system_generated/logs/transcript_full",
        DESKTOP,
    );
    let summary = tmp.path().join("conversation_summaries.db");
    let writer = Connection::open(&summary).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    writer.execute_batch(SUMMARY).unwrap();

    let source = AntigravitySource::new(tmp.path());
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).sessions_upserted, 1);
    let cached = source.runtime.lock().unwrap().summaries[&summary].1.clone();
    write_file(
        tmp.path(),
        "brain/cli/.system_generated/logs/transcript_full",
        CLI,
    );
    assert_eq!(source.sync(&mut sink).sessions_upserted, 1);
    assert!(Arc::ptr_eq(
        &cached,
        &source.runtime.lock().unwrap().summaries[&summary].1
    ));

    writer
        .execute("UPDATE conversation_summaries SET title='Updated synthetic title' WHERE conversation_id='desktop'", [])
        .unwrap();
    assert_eq!(source.sync(&mut sink).sessions_upserted, 0);
    end_cooldown(&source, &summary);
    assert_eq!(source.sync(&mut sink).sessions_upserted, 1);
    assert_eq!(
        sink.sessions[&(HARNESS, "desktop".into())].title.as_deref(),
        Some("Updated synthetic title")
    );
}

#[test]
fn watched_changes_skip_the_tree_and_retries_back_off() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("antigravity");
    let snapshots = tmp.path().join("snapshots");
    let a = write_file(
        &home,
        "brain/a/.system_generated/logs/transcript_full",
        DESKTOP,
    );
    write_file(&home, "brain/b/.system_generated/logs/transcript_full", CLI);
    let db = home.join("conversations/c.db");
    fs::create_dir(db.parent().unwrap()).unwrap();
    native::tests::write_db(&db, 1, "c");
    let journal = database::sidecar(&db, "-journal");
    fs::write(&journal, [1; 8]).unwrap();
    let source = AntigravitySource::new(&home);
    let control = crate::common::ReadControl::default();
    let mut sink = MemorySink::default();
    let mut sync = |paths: Vec<PathBuf>| {
        control.run(|| {
            with_watch_paths(paths.into_iter().collect(), &snapshots, || {
                source.sync(&mut sink)
            })
        })
    };
    let (startup, outcome) = sync(vec![]);
    assert_eq!(startup.files_scanned, 3);
    assert!(outcome.retry_at.is_some());
    let initial = source.runtime.lock().unwrap().live.attempts[&db].due;
    let (watched, _) = sync(vec![a, db.clone()]);
    assert_eq!(watched.files_scanned, 1);
    assert_eq!(
        source.runtime.lock().unwrap().live.attempts[&db].due,
        initial
    );
    end_cooldown(&source, &db);
    // Force this fixture's indexed retry to become due as well.
    source.runtime.lock().unwrap().index.retry_now("c");
    let (retried, _) = sync(vec![]);
    assert_eq!(retried.files_scanned, 1);
    let due = source.runtime.lock().unwrap().live.attempts[&db].due;
    assert!(due.saturating_duration_since(Instant::now()) > READ_INTERVAL);

    fs::remove_file(journal).unwrap();
    end_cooldown(&source, &db);
    source.runtime.lock().unwrap().index.retry_now("c");
    assert_eq!(sync(vec![]).0.events_inserted, 1);
}

#[test]
fn antigravity_heavy_reads_do_not_wait_on_the_writer() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let tmp = tempfile::tempdir().unwrap();
    let source_home = tmp.path().join("antigravity");
    for index in 0..600 {
        fs::create_dir_all(source_home.join(format!("brain/fixture-{index}/artifacts"))).unwrap();
    }
    let path = source_home.join("conversations/active.db");
    fs::create_dir(path.parent().unwrap()).unwrap();
    native::tests::write_db(&path, 1, "active");
    let writer = Connection::open(&path).unwrap();
    writer.execute_batch("CREATE TABLE bench(value); INSERT INTO bench VALUES(0); CREATE TABLE payload(data); INSERT INTO payload VALUES(zeroblob(16777216));").unwrap();
    writer.busy_timeout(Duration::ZERO).unwrap();
    writer.pragma_update(None, "synchronous", "OFF").unwrap();
    let source = AntigravitySource::new(&source_home);
    let done = AtomicBool::new(false);
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::scope(|threads| {
        let done = &done;
        let fixture = threads.spawn(move || {
            let mut max = Duration::ZERO;
            let mut commits = 0;
            ready.send(()).unwrap();
            let limit = Instant::now() + Duration::from_secs(5);
            while !done.load(Ordering::Relaxed) && Instant::now() < limit {
                let start = Instant::now();
                writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
                max = max.max(start.elapsed());
                writer
                    .execute_batch("UPDATE bench SET value=value+1; COMMIT;")
                    .unwrap();
                commits += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            (commits, max)
        });
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        let start = Instant::now();
        let control = crate::common::ReadControl::default();
        let mut sink = MemorySink::default();
        let ((stats, _), copy_elapsed) = with_watch_paths(
            BTreeSet::from([path.clone()]),
            &tmp.path().join("snapshots"),
            || {
                let pass = control.run(|| source.sync(&mut sink));
                let reading = Instant::now();
                let _ = database::read(
                    &path,
                    &source.interrupt,
                    &mut database::AntigravityReads::default(),
                    |db, _| {
                        let _: i64 =
                            db.query_row("SELECT value FROM bench", [], |row| row.get(0))?;
                        std::thread::sleep(Duration::from_millis(40));
                        Ok(())
                    },
                );
                (pass, reading.elapsed())
            },
        );
        done.store(true, Ordering::Relaxed);
        let (commits, max) = fixture.join().unwrap();
        assert!(stats.files_scanned > 0);
        assert!(commits > 0);
        println!("Antigravity heavy pass {:.2} ms, concurrent snapshot attempt {:.2} ms, {commits} writer commits, max lock acquisition {:.3} ms", start.elapsed().as_secs_f64()*1000., copy_elapsed.as_secs_f64()*1000., max.as_secs_f64()*1000.);
        // With no busy timeout a held lock fails above. This only allows for a busy machine.
        assert!(max < Duration::from_millis(250));
    });
}

#[test]
#[ignore = "ten-minute headless WAL benchmark on synthetic usage"]
fn active_wal_ten_minute() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    let root =
        PathBuf::from(std::env::var_os("TOKENCUP_AGY_BENCH_DIR").expect("benchmark directory"));
    assert!(root.is_absolute() && root.components().any(|part| part.as_os_str() == ".dev"));
    let tmp = tempfile::tempdir_in(root).unwrap();
    let home = tmp.path().join("antigravity");
    let conversations = home.join("conversations");
    fs::create_dir_all(&conversations).unwrap();
    let path = conversations.join("fixture.db");
    let mut writer = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "antigravity::tests::active_wal_writer_process",
            "--ignored",
            "--nocapture",
        ])
        .env("TOKENCUP_TEST_ACTIVE_WAL", &path)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = BufReader::new(writer.stdout.take().unwrap());
    let mut lines = output.lines().map_while(Result::ok);
    let bytes = lines
        .find_map(|line| line.strip_prefix("ready ")?.parse::<u64>().ok())
        .unwrap();
    let start = Instant::now();
    let source = AntigravitySource::new(&home);
    let control = crate::common::ReadControl::default();
    let mut sink = MemorySink::default();
    let snapshots = tmp.path().join("snapshots");
    let mut passes = Vec::new();
    let mut read_passes = 0;
    for tick in 0..40 {
        // Leave room for the previous read and Windows timer granularity in
        // addition to the 15-second cooldown measured from the end of a read.
        let next = start + Duration::from_millis(100 + 15_200 * tick);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        let started = Instant::now();
        let (stats, _) = control.run(|| {
            with_watch_paths(BTreeSet::from([path.clone()]), &snapshots, || {
                source.sync(&mut sink)
            })
        });
        passes.push(started.elapsed());
        assert!(stats.errors.is_empty());
        read_passes += usize::from(stats.events_inserted > 0);
    }
    let result = lines.find_map(|line| {
        let (commits, micros) = line.strip_prefix("done ")?.split_once(' ')?;
        Some((commits.parse::<usize>().ok()?, micros.parse::<u128>().ok()?))
    });
    assert!(writer.wait().unwrap().success());
    let (commits, wait_us) = result.unwrap();
    let copied = if snapshots.exists() {
        "snapshot directory created"
    } else {
        "0 snapshot bytes (0 B/h)"
    };
    passes.sort_unstable();
    println!(
        "{bytes} database bytes, {:.1} s, {commits} commits, {read_passes}/40 ingest passes, {copied}, writer max {:.3} ms, source max {:.3} ms, restrictive hold max {:.3} ms, pass p50 {:.3} ms / max {:.3} ms",
        start.elapsed().as_secs_f64(),
        wait_us as f64 / 1000.0,
        database::MAX_SOURCE_HOLD.with(|max| max.get().as_secs_f64()) * 1000.0,
        database::MAX_DIRECT_HOLD.with(|max| max.get().as_secs_f64()) * 1000.0,
        passes[passes.len() / 2].as_secs_f64() * 1000.0,
        passes.last().unwrap().as_secs_f64() * 1000.0,
    );
    assert_eq!(commits, 200);
    assert!(read_passes >= 35);
    assert!(!snapshots.exists());
    assert!(wait_us < 10_000);
}

#[test]
#[ignore = "writer subprocess for active_wal_ten_minute"]
fn active_wal_writer_process() {
    let Some(path) = std::env::var_os("TOKENCUP_TEST_ACTIVE_WAL").map(PathBuf::from) else {
        return;
    };
    native::tests::write_db(&path, 0, "fixture");
    let writer = Connection::open(&path).unwrap();
    writer.execute_batch("PRAGMA synchronous=OFF; CREATE TABLE payload(data); INSERT INTO payload VALUES(zeroblob(149700000)); PRAGMA journal_mode=WAL;").unwrap();
    writer.busy_timeout(Duration::ZERO).unwrap();
    let start = Instant::now();
    let mut max_wait = Duration::ZERO;
    for tick in 0..200 {
        std::thread::sleep(
            (start + Duration::from_secs(3 * tick)).saturating_duration_since(Instant::now()),
        );
        let before = Instant::now();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        max_wait = max_wait.max(before.elapsed());
        native::tests::insert_step(&writer, tick as i64 + 1, "fixture");
        writer.execute_batch("COMMIT").unwrap();
        if tick == 0 {
            println!("ready {}", fs::metadata(&path).unwrap().len());
        }
    }
    std::thread::sleep(
        (start + Duration::from_secs(600)).saturating_duration_since(Instant::now()),
    );
    println!("done 200 {}", max_wait.as_micros());
}
