use super::*;
use rusqlite::Connection;
use std::fs;
use tokencup_model::MemorySink;

const USAGE: &str = include_str!("../../../../fixtures/zcode/usage.sql");

fn sync(source: &ZCodeSource, sink: &mut MemorySink) -> SyncStats {
    let stats = source.sync(sink);
    assert!(stats.errors.is_empty(), "{stats:?}");
    stats
}

#[test]
fn derives_a_missing_duration_from_request_timestamps() {
    let root = tempfile::tempdir().unwrap();
    let source = ZCodeSource::new(root.path());
    fs::create_dir_all(source.database.parent().unwrap()).unwrap();
    let db = Connection::open(&source.database).unwrap();
    db.execute_batch(USAGE).unwrap();
    db.execute_batch(
        "ALTER TABLE model_usage ADD COLUMN finished_at INTEGER;
         UPDATE model_usage SET duration_ms = NULL, finished_at = started_at + 1800
         WHERE id = 'complete';",
    )
    .unwrap();
    drop(db);
    let mut sink = MemorySink::default();
    assert_eq!(sync(&source, &mut sink).events_inserted, 4);
    let event = &sink.events["zcode:complete"];
    assert_eq!(event.latency_ms, Some(1800));
    assert!(event.timing_estimated);
}

#[test]
fn imports_final_requests_and_revisits_running_rows_in_live_wal() {
    let root = tempfile::tempdir().unwrap();
    let source = ZCodeSource::new(root.path());
    fs::create_dir_all(source.database.parent().unwrap()).unwrap();
    let conn = Connection::open(&source.database).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    conn.execute_batch(USAGE).unwrap();
    let mut sink = MemorySink::default();

    assert_eq!(sync(&source, &mut sink).events_inserted, 4);
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    let complete = &sink.events["zcode:complete"];
    assert_eq!(complete.model, "GLM-5.3");
    assert_eq!(complete.tokens.input, 700);
    assert_eq!(complete.tokens.output, 100);
    assert_eq!(complete.tokens.cache_read, 200);
    assert_eq!(complete.tokens.cache_write, 100);
    assert_eq!(complete.tokens.reasoning, 30);
    assert_eq!(complete.latency_ms, Some(1500));
    assert_eq!(complete.ttft_ms, Some(400));
    assert_eq!(complete.ts_ms, 1_700_000_001_500);
    assert_eq!(complete.cwd.as_deref(), Some("c:/work/demo"));
    assert!(!complete.timing_estimated);
    assert_eq!(
        sink.sessions[&(Harness::Zcode, "s1".into())]
            .title
            .as_deref(),
        Some("Repair the build")
    );
    assert!(sink.events["zcode:error"].is_error);
    assert!(sink.events["zcode:error"].is_subagent);
    assert!(sink.events["zcode:error"].cwd.is_none());
    assert!(!sink.events["zcode:cancel"].is_subagent);
    assert_eq!(sink.events["zcode:nil"].model, "unknown");

    conn.execute_batch(
        "UPDATE model_usage SET status = 'completed' WHERE id = 'running';
         INSERT INTO model_usage SELECT 'append', provider_id, model_id, input_tokens, output_tokens,
           reasoning_tokens, cache_read_input_tokens, cache_creation_input_tokens, duration_ms,
           time_to_first_token_ms, status, started_at, session_id FROM model_usage WHERE id = 'complete';",
    ).unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 2);
    assert!(sink.events.contains_key("zcode:running"));
    assert!(sink.events.contains_key("zcode:append"));
    assert!(!sink.events.contains_key("zcode:pending"));

    conn.execute(
        "UPDATE model_usage SET status = 'error' WHERE id = 'pending'",
        [],
    )
    .unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 1);
    assert!(sink.events["zcode:pending"].is_error);
    assert_eq!(sync(&source, &mut sink).files_changed, 0);

    conn.execute_batch(
        "DELETE FROM model_usage WHERE id IN ('running', 'pending', 'append');
         UPDATE model_usage SET output_tokens = 123 WHERE id = 'complete';",
    )
    .unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    assert_eq!(sink.events["zcode:complete"].tokens.output, 123);
}

#[test]
fn running_finishes_after_rewrite_even_with_old_mtime() {
    let root = tempfile::tempdir().unwrap();
    let source = ZCodeSource::new(root.path());
    fs::create_dir_all(source.database.parent().unwrap()).unwrap();
    let conn = Connection::open(&source.database).unwrap();
    conn.execute_batch(USAGE).unwrap();
    let mut sink = MemorySink::default();
    assert_eq!(sync(&source, &mut sink).events_inserted, 4);
    let modified = fs::metadata(&source.database).unwrap().modified().unwrap();
    conn.execute(
        "UPDATE model_usage SET status = 'completed' WHERE id = 'running'",
        [],
    )
    .unwrap();
    let file = fs::OpenOptions::new()
        .write(true)
        .open(&source.database)
        .unwrap();
    file.set_modified(modified).unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 1);
    assert_eq!(sink.events["zcode:running"].tokens.input, 700);
}

#[test]
fn missing_usage_is_distinct_from_a_broken_schema() {
    let root = tempfile::tempdir().unwrap();
    let source = ZCodeSource::new(root.path());
    fs::create_dir_all(source.database.parent().unwrap()).unwrap();
    let conn = Connection::open(&source.database).unwrap();
    let mut sink = MemorySink::default();
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);
    conn.execute_batch(
        "CREATE TABLE model_usage (id TEXT); INSERT INTO model_usage VALUES ('broken');",
    )
    .unwrap();
    assert_eq!(source.sync(&mut sink).errors.len(), 1);
    assert!(sink.events.is_empty());
}
