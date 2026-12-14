use super::*;
use rusqlite::Connection;
use tokencup_model::MemorySink;

const MIXED: &str = include_str!("../../../../fixtures/opencode/mixed.sql");

fn sync(source: &OpenCodeSource, sink: &mut MemorySink) -> SyncStats {
    let stats = source.sync(sink);
    assert!(stats.errors.is_empty(), "{stats:?}");
    stats
}

#[test]
fn mixed_layout_deduplicates_before_completion_and_handles_late_updates() {
    let root = tempfile::tempdir().unwrap();
    let source = OpenCodeSource::new(root.path());
    let conn = Connection::open(&source.database).unwrap();
    conn.execute_batch(MIXED).unwrap();
    let mut sink = MemorySink::default();

    assert_eq!(sync(&source, &mut sink).events_inserted, 4);
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    let same = &sink.events["opencode:mixed:same"];
    assert_eq!(same.model, "new-copy");
    assert_eq!(same.latency_ms, Some(150));
    assert_eq!(same.ts_ms, 1250);
    assert_eq!(same.tool_calls, 2);
    assert_eq!(same.tool_names, ["edit"]);
    assert!(same.timing_estimated);
    assert_eq!(same.cwd.as_deref(), Some("c:/work/demo-app"));
    let v1 = &sink.events["opencode:mixed:v1"];
    assert_eq!(v1.tokens.input, 3272);
    assert_eq!(v1.tokens.output, 802);
    assert_eq!(v1.tokens.reasoning, 419);
    assert_eq!(v1.tokens.cache_read, 52480);
    assert_eq!(v1.tokens.cache_write, 8);
    assert_eq!(v1.latency_ms, Some(300));
    assert_eq!(v1.ttft_ms, None);
    assert_eq!(v1.cost_usd, None);
    let compaction = &sink.events["opencode:mixed:compact"];
    assert_eq!(compaction.model, "test-compaction");
    assert!(compaction.is_error);
    assert_eq!(compaction.latency_ms, None);
    let child = &sink.events["opencode:child:child-msg"];
    assert!(child.cwd.is_none());
    assert!(child.is_subagent);
    assert!(!sink.events.contains_key("opencode:mixed:stale"));

    // A completion in V2 may have a lower timestamp than the V1 session watermark.
    // Deliberately leave its update timestamp alone to reproduce a same-ms completion.
    conn.execute("UPDATE session_message SET data = json_set(data, '$.time.completed', 1510) WHERE id = 'stale'", []).unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 1);
    assert_eq!(sink.events["opencode:mixed:stale"].model, "latest");
    assert_eq!(sync(&source, &mut sink).files_changed, 0);

    conn.execute_batch(
        r#"INSERT INTO message VALUES
         ('new','mixed',1300,1500,'{"role":"assistant","modelID":"old-cli","tokens":{"input":55},"time":{"created":1300,"completed":1500}}');
         INSERT INTO part VALUES ('two','mixed','v1',1900,'{"type":"tool","tool":"lint"}');"#,
    ).unwrap();
    let appended = sync(&source, &mut sink);
    assert_eq!(appended.events_inserted, 1);
    assert_eq!(appended.sessions_upserted, 1);
    assert_eq!(
        sink.events["opencode:mixed:v1"].tool_names,
        ["lint", "read"]
    );
    assert_eq!(
        sink.sessions[&(Harness::Opencode, "mixed".into())].last_active_ms,
        1900
    );

    conn.execute_batch(
        "DELETE FROM message WHERE id = 'new';
         DELETE FROM session_message WHERE id = 'same';
         UPDATE message SET data = json_set(data, '$.tokens.input', 8) WHERE id = 'same';",
    )
    .unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    assert_eq!(sink.events["opencode:mixed:same"].tokens.input, 8);

    // A same-shape rewrite can preserve row counts and update timestamps.
    conn.execute(
        "UPDATE message SET data = json_set(data, '$.tokens.input', 19) WHERE id = 'same'",
        [],
    )
    .unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    assert_eq!(sink.events["opencode:mixed:same"].tokens.input, 19);
}

#[test]
fn reads_live_wal_and_checkpointed_database_without_creating_sidecars() {
    let root = tempfile::tempdir().unwrap();
    let source = OpenCodeSource::from_database(root.path().join("usage #% test.db"));
    let conn = Connection::open(&source.database).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    conn.execute_batch(MIXED).unwrap();
    let mut sink = MemorySink::default();
    let wal = source.database.with_file_name("usage #% test.db-wal");
    assert!(wal.is_file());
    let before = std::fs::read(&wal).unwrap();

    assert_eq!(sync(&source, &mut sink).events_inserted, 4);
    assert_eq!(std::fs::read(&wal).unwrap(), before);
    conn.execute("UPDATE session_message SET time_updated = 1510, data = json_set(data, '$.time.completed', 1510) WHERE id = 'stale'", []).unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 1);
    drop(conn);
    assert!(!wal.exists());
    assert!(!source
        .database
        .with_file_name("usage #% test.db-shm")
        .exists());
    let mut fresh = MemorySink::default();
    assert_eq!(source.sync(&mut fresh).events_inserted, 0);
    assert!(fresh.cursors.is_empty());
    std::fs::File::options()
        .write(true)
        .open(&source.database)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(61))
        .unwrap();
    assert_eq!(sync(&source, &mut fresh).events_inserted, 5);
    assert!(!wal.exists());
    assert!(!source
        .database
        .with_file_name("usage #% test.db-shm")
        .exists());
}
