use rusqlite::Connection;
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use rusqlite::params;
use tokencup_model::MemorySink;

use super::*;

const SCHEMA: &str = include_str!("../../../../fixtures/mcode/runtime-state.sql");

fn source(root: &Path) -> McodeSource {
    let source = McodeSource::new(root.join("data#percent%"));
    fs::create_dir_all(source.database().parent().unwrap()).unwrap();
    source
}

#[test]
fn reads_projection_and_legacy_models_without_writing_the_database() {
    let root = tempfile::tempdir().unwrap();
    let source = source(root.path());
    let path = source.database();
    Connection::open(&path)
        .unwrap()
        .execute_batch(SCHEMA)
        .unwrap();
    let before = fs::read(&path).unwrap();
    let mut sink = MemorySink::default();
    let result = source.sync(&mut sink);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.events_inserted, 3);
    let event = &sink.events["mcode:s1:1"];
    assert_eq!(event.cwd.as_deref(), Some("d:/demo"));
    assert_eq!(event.git_branch.as_deref(), Some("main"));
    assert_eq!(event.model, "vendor/model");
    assert!(event.is_subagent);
    assert_eq!(event.cost_usd, None);
    assert_eq!(event.latency_ms, Some(2000));
    assert_eq!(event.ttft_ms, Some(400));
    assert!(!event.timing_estimated);
    assert_eq!(event.tool_names, ["read"]);
    assert_eq!(
        (
            event.tokens.input,
            event.tokens.output,
            event.tokens.reasoning,
            event.tokens.cache_read,
            event.tokens.cache_write
        ),
        (10, 23, 3, 40, 5)
    );
    assert_eq!(sink.events["mcode:s2:2"].model, "mini-test");
    assert_eq!(sink.events["mcode:s2:3"].model, "vendor/legacy-model");
    assert!(sink.events["mcode:s2:2"].cwd.is_none());
    assert_eq!(
        sink.sessions[&(Harness::Mcode, "s1".into())]
            .title
            .as_deref(),
        Some("Run demo")
    );
    assert_eq!(source.sync(&mut sink).files_changed, 0);
    assert_eq!(fs::read(&path).unwrap(), before);
    let opened = database::open(&path, None).unwrap();
    assert!(opened
        .execute("DELETE FROM local_runtime_token_usage", [])
        .is_err());
}

#[test]
fn late_wal_message_updates_the_original_event_and_new_usage_advances_the_cursor() {
    let root = tempfile::tempdir().unwrap();
    let source = source(root.path());
    let conn = Connection::open(source.database()).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    conn.execute("INSERT INTO local_runtime_token_usage VALUES (4,'s1','t4','namespace/demo',?1,238,130,0,0,0,NULL)", [now]).unwrap();
    let mut sink = MemorySink::default();
    let first = source.sync(&mut sink);
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.events_inserted, 4);
    assert_eq!(sink.events["mcode:s1:4"].latency_ms, None);
    conn.execute("INSERT INTO local_runtime_message_rows VALUES (3,'s1','assistant','t4',?1,?2)",
        params![now + 14250, r#"{"usage":{"input_tokens":238,"output_tokens":130,"request_duration_ms":14250,"decode_duration_ms":1626}}"#]).unwrap();
    let second = source.sync(&mut sink);
    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert_eq!(second.events_inserted, 0);
    assert_eq!(sink.events["mcode:s1:4"].latency_ms, Some(14250));
    assert_eq!(sink.events["mcode:s1:4"].ttft_ms, Some(12624));
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    conn.execute(
        "INSERT INTO local_runtime_token_usage VALUES (5,'s1','t5','m',?1,3,1,0,0,0,NULL)",
        [now],
    )
    .unwrap();
    let uncommitted = source.sync(&mut sink);
    assert!(uncommitted.errors.is_empty(), "{:?}", uncommitted.errors);
    assert_eq!(uncommitted.events_inserted, 0);
    assert!(!sink.events.contains_key("mcode:s1:5"));
    conn.execute_batch("COMMIT").unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
}

#[test]
fn projection_reset_replays_existing_ids_and_supports_schema_without_turns() {
    let root = tempfile::tempdir().unwrap();
    let source = source(root.path());
    let conn = Connection::open(source.database()).unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 3);
    conn.execute_batch(
        "DELETE FROM local_runtime_token_usage WHERE id > 1;
        UPDATE local_runtime_token_usage SET input_tokens = 11;
        ALTER TABLE local_runtime_token_usage DROP COLUMN turn_id;",
    )
    .unwrap();
    let second = source.sync(&mut sink);
    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert_eq!(second.events_inserted, 0);
    assert_eq!(sink.events["mcode:s1:1"].tokens.input, 11);
    assert_eq!(source.sync(&mut sink).files_changed, 0);
}

#[test]
fn reads_a_closed_wal_database_without_creating_native_sidecars() {
    let root = tempfile::tempdir().unwrap();
    let source = source(root.path());
    let path = source.database();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
        conn.execute_batch(SCHEMA).unwrap();
    }
    let wal = with_suffix(&path, "-wal");
    let shm = with_suffix(&path, "-shm");
    assert!(!wal.exists() && !shm.exists());
    let before = fs::read(&path).unwrap();
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 0);
    assert!(sink.cursors.is_empty());
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(61))
        .unwrap();
    let first = source.sync(&mut sink);
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.events_inserted, 3);
    assert_eq!(source.sync(&mut sink).files_changed, 0);
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(!wal.exists() && !shm.exists());
}

#[test]
fn orphaned_wal_waits_for_native_recovery_without_writing() {
    let root = tempfile::tempdir().unwrap();
    let source = source(root.path());
    let origin = root.path().join("origin.sqlite");
    let conn = Connection::open(&origin).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    let target = source.database();
    fs::copy(&origin, &target).unwrap();
    let wal = with_suffix(&target, "-wal");
    fs::copy(with_suffix(&origin, "-wal"), &wal).unwrap();
    let before = fs::read(&wal).unwrap();
    let mut sink = MemorySink::default();
    let first = source.sync(&mut sink);
    assert_eq!(first.errors.len(), 1);
    assert_eq!(first.events_inserted, 0);
    assert!(sink.cursors.is_empty());
    assert_eq!(fs::read(&wal).unwrap(), before);
    assert!(!with_suffix(&target, "-shm").exists());
}
