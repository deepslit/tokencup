use super::*;
use rusqlite::Connection;
use serde_json::Value;
use std::fs;
use std::path::Path;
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
    // The subagent session s2 rolls into s1 and takes its directory.
    assert_eq!(sink.events["zcode:error"].session_id, "s1");
    assert_eq!(
        sink.events["zcode:error"].cwd.as_deref(),
        Some("c:/work/demo")
    );
    assert!(!sink.sessions.contains_key(&(Harness::Zcode, "s2".into())));
    // A fork is a session of its own.
    assert_eq!(sink.events["zcode:cancel"].session_id, "s3");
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

fn open_fixture(root: &Path, extra: &str) -> (ZCodeSource, Connection) {
    let source = ZCodeSource::new(root);
    fs::create_dir_all(source.database.parent().unwrap()).unwrap();
    let conn = Connection::open(&source.database).unwrap();
    conn.execute_batch(USAGE).unwrap();
    conn.execute_batch(extra).unwrap();
    (source, conn)
}

#[test]
fn nested_subagents_roll_into_the_top_session_and_loops_stay_put() {
    let root = tempfile::tempdir().unwrap();
    let (source, _conn) = open_fixture(
        root.path(),
        "INSERT INTO session VALUES
           ('s4','Nested',NULL,1700000000000,1700000009000,'subagent','s2'),
           ('w1','Workflow','/work/flow',1690000000000,1700000000000,'workflow_parent',NULL),
           ('w2','Step',NULL,1700000000000,1700000000000,'workflow_child','w1'),
           ('f2','Fork child',NULL,1700000000000,1700000000000,'subagent','s3'),
           ('l1','Loop',NULL,1700000000000,1700000000000,'subagent','l2'),
           ('l2','Loop',NULL,1700000000000,1700000000000,'subagent','l1'),
           ('d1','Dangling',NULL,1700000000000,1700000000000,'subagent','gone');
         INSERT INTO model_usage VALUES
           ('nested','p','GLM-5.3',10,1,0,0,0,NULL,NULL,'completed',1700000005000,'s4'),
           ('step','p','GLM-5.3',10,1,0,0,0,NULL,NULL,'completed',1700000000000,'w2'),
           ('forked','p','GLM-5.3',10,1,0,0,0,NULL,NULL,'completed',1700000000000,'f2'),
           ('loop','p','GLM-5.3',10,1,0,0,0,NULL,NULL,'completed',1700000000000,'l1'),
           ('dangling','p','GLM-5.3',10,1,0,0,0,NULL,NULL,'completed',1700000000000,'d1');",
    );
    let mut sink = MemorySink::default();
    sync(&source, &mut sink);
    let session = |id: &str| sink.events[&format!("zcode:{id}")].session_id.clone();
    assert_eq!(session("nested"), "s1");
    assert_eq!(session("step"), "w1");
    assert_eq!(session("forked"), "s3");
    assert_eq!(session("loop"), "l1");
    // Missing parent keeps d1 independent until verified.
    assert_eq!(session("dangling"), "d1");
    for id in ["nested", "step", "forked", "loop", "dangling"] {
        assert!(sink.events[&format!("zcode:{id}")].is_subagent, "{id}");
    }
    assert_eq!(sink.events["zcode:step"].cwd.as_deref(), Some("/work/flow"));
    let mut ids: Vec<_> = sink.sessions.keys().map(|(_, id)| id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["d1", "l1", "request:nil", "s1", "s3", "w1"]);
    let parent = &sink.sessions[&(Harness::Zcode, "s1".into())];
    assert_eq!(parent.title.as_deref(), Some("Repair the build"));
    assert_eq!(parent.last_active_ms, 1_700_000_009_000);
    let workflow = &sink.sessions[&(Harness::Zcode, "w1".into())];
    assert_eq!(workflow.started_ms, 1_690_000_000_000);
    assert_eq!(workflow.title.as_deref(), Some("Workflow"));
    let dangling = &sink.sessions[&(Harness::Zcode, "d1".into())];
    assert_eq!(dangling.title.as_deref(), Some("Dangling"));
}

#[test]
fn changes_outside_model_usage_skip_the_rescan() {
    let root = tempfile::tempdir().unwrap();
    let (source, conn) = open_fixture(
        root.path(),
        "UPDATE model_usage SET status = 'completed' WHERE status = 'running';",
    );
    let mut sink = Counting::default();
    assert!(source.sync(&mut sink).errors.is_empty());
    assert_eq!(sink.events, 6);

    sink.events = 0;
    conn.execute("UPDATE session SET title = 'Renamed' WHERE id = 's1'", [])
        .unwrap();
    let stats = source.sync(&mut sink);
    assert!(stats.errors.is_empty(), "{stats:?}");
    assert_eq!((sink.events, stats.files_changed), (0, 0));

    // An in-place change to a request already read is still found.
    conn.execute(
        "UPDATE model_usage SET output_tokens = 77 WHERE id = 'complete'",
        [],
    )
    .unwrap();
    assert!(source.sync(&mut sink).errors.is_empty());
    assert_eq!(sink.events, 6);
    assert_eq!(sink.inner.events["zcode:complete"].tokens.output, 77);
    assert_eq!(
        sink.inner.sessions[&(Harness::Zcode, "s1".into())]
            .title
            .as_deref(),
        Some("Renamed")
    );

    // An append reads only the new row, even with an unrelated change alongside.
    sink.events = 0;
    conn.execute_batch(
        "UPDATE session SET title = 'Again' WHERE id = 's1';
         INSERT INTO model_usage VALUES
           ('later','p','GLM-5.3',10,1,0,0,0,NULL,NULL,'completed',1700000009000,'s2');",
    )
    .unwrap();
    assert!(source.sync(&mut sink).errors.is_empty());
    assert_eq!(sink.events, 1);
    assert_eq!(sink.inner.events["zcode:later"].session_id, "s1");
    assert_eq!(
        sink.inner.sessions[&(Harness::Zcode, "s1".into())]
            .title
            .as_deref(),
        Some("Again")
    );
}

#[test]
fn a_cursor_from_before_the_fingerprint_reads_once_more() {
    let root = tempfile::tempdir().unwrap();
    let (source, conn) = open_fixture(root.path(), "");
    let mut sink = Counting::default();
    assert!(source.sync(&mut sink).errors.is_empty());
    // Rewrite the stored cursor in the 0.1.3 shape.
    let key = cursor_key(Harness::Zcode, &source.database);
    let mut cursor = sink.inner.get_cursor(&key).unwrap().unwrap();
    let mut state: Value = serde_json::from_str(cursor.parser_state.as_deref().unwrap()).unwrap();
    let usage = state["usage"].as_object_mut().unwrap();
    assert!(usage.remove("settled").is_some());
    usage.insert("row_count".into(), Value::from(7));
    cursor.parser_state = Some(state.to_string());
    sink.inner.set_cursor(cursor).unwrap();

    sink.events = 0;
    conn.execute("UPDATE session SET title = 'Renamed' WHERE id = 's1'", [])
        .unwrap();
    assert!(source.sync(&mut sink).errors.is_empty());
    assert_eq!(sink.events, 4);
    sink.events = 0;
    conn.execute("UPDATE session SET title = 'Again' WHERE id = 's1'", [])
        .unwrap();
    assert!(source.sync(&mut sink).errors.is_empty());
    assert_eq!(sink.events, 0);
}

#[test]
fn an_older_schema_without_timing_or_reasoning_columns_still_syncs() {
    let root = tempfile::tempdir().unwrap();
    let source = ZCodeSource::new(root.path());
    fs::create_dir_all(source.database.parent().unwrap()).unwrap();
    let conn = Connection::open(&source.database).unwrap();
    conn.execute_batch(
        "CREATE TABLE model_usage (id TEXT PRIMARY KEY, model_id TEXT, input_tokens INTEGER,
           output_tokens INTEGER, cache_read_input_tokens INTEGER,
           cache_creation_input_tokens INTEGER, status TEXT, started_at INTEGER, session_id TEXT);
         INSERT INTO model_usage VALUES ('old','GLM-5.3',100,10,0,0,'completed',1700000000000,'s1');",
    )
    .unwrap();
    let mut sink = MemorySink::default();
    assert_eq!(sync(&source, &mut sink).events_inserted, 1);
    let event = &sink.events["zcode:old"];
    assert_eq!((event.tokens.input, event.tokens.reasoning), (100, 0));
    assert_eq!((event.latency_ms, event.ttft_ms), (None, None));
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

/// Counts the events written, including rewrites of stored ones.
#[derive(Default)]
struct Counting {
    inner: MemorySink,
    events: usize,
}

impl UsageSink for Counting {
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
        self.events += events.len();
        self.inner.insert_events(events)
    }
}

/// Cost of a sync after the database changed without a new `model_usage` row.
/// `cargo test -p tokencup-collector --release zcode_noop_sync_cost -- --ignored --nocapture`
/// Optional: `TOKENCUP_ZCODE_ROWS` (default 20000).
#[test]
#[ignore = "benchmark: builds a synthetic ZCode database"]
fn zcode_noop_sync_cost() {
    let rows: usize = std::env::var("TOKENCUP_ZCODE_ROWS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(20_000);
    let root = tempfile::tempdir().unwrap();
    let source = ZCodeSource::new(root.path());
    fs::create_dir_all(source.database.parent().unwrap()).unwrap();
    let mut conn = Connection::open(&source.database).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, directory TEXT, time_created INTEGER,
           time_updated INTEGER, task_type TEXT, parent_id TEXT);
         CREATE TABLE model_usage (id TEXT PRIMARY KEY, provider_id TEXT, model_id TEXT,
           input_tokens INTEGER, output_tokens INTEGER, reasoning_tokens INTEGER,
           cache_read_input_tokens INTEGER, cache_creation_input_tokens INTEGER, duration_ms INTEGER,
           time_to_first_token_ms INTEGER, status TEXT, started_at INTEGER, session_id TEXT,
           message_id TEXT);
         CREATE TABLE part (id TEXT PRIMARY KEY, session_id TEXT, message_id TEXT, data TEXT);
         CREATE INDEX part_message ON part (session_id, message_id);",
    )
    .unwrap();
    let tx = conn.transaction().unwrap();
    for session in 0..rows.div_ceil(40) {
        tx.execute(
            "INSERT INTO session VALUES (?1, 'Demo task', '/work/demo', 1700000000000, 1700000000000,
               'interactive', NULL)",
            [format!("s{session}")],
        )
        .unwrap();
    }
    for row in 0..rows {
        let session = format!("s{}", row / 40);
        let message = format!("m{row}");
        tx.execute(
            "INSERT INTO model_usage VALUES (?1, 'p', 'GLM-5.3', 1000, 100, 30, 200, 100, 1500, 400,
               'completed', ?2, ?3, ?4)",
            rusqlite::params![
                format!("u{row}"),
                1_700_000_000_000i64 + row as i64 * 1_000,
                session,
                message
            ],
        )
        .unwrap();
        for part in 0..2 {
            tx.execute(
                "INSERT INTO part VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    format!("p{row}-{part}"),
                    session,
                    message,
                    r#"{"type":"tool","tool":"read"}"#
                ],
            )
            .unwrap();
        }
    }
    tx.commit().unwrap();
    let mut sink = Counting::default();
    let first = std::time::Instant::now();
    assert!(source.sync(&mut sink).errors.is_empty());
    assert_eq!(sink.events, rows);
    let first = first.elapsed();
    let mut times = Vec::new();
    let mut rewritten = 0;
    for round in 0..5 {
        conn.execute(
            "UPDATE session SET time_updated = time_updated + 1, title = ?1 WHERE id = 's0'",
            [format!("Demo task {round}")],
        )
        .unwrap();
        sink.events = 0;
        let started = std::time::Instant::now();
        assert!(source.sync(&mut sink).errors.is_empty());
        rewritten += sink.events;
        times.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "rows {rows} first_sync_ms {:.1} noop_sync_ms median {:.2} max {:.2} events_rewritten_per_sync {}",
        first.as_secs_f64() * 1000.0,
        times[times.len() / 2],
        times[times.len() - 1],
        rewritten / times.len()
    );
}

#[test]
fn guards_missing_cross_project_cycles_self_forks_and_supports_lazy_arrival() {
    let root = tempfile::tempdir().unwrap();
    let (source, conn) = open_fixture(
        root.path(),
        "UPDATE session SET directory = '/work/demo' WHERE id = 's1';
         UPDATE model_usage SET status = 'completed' WHERE status = 'running';
         INSERT INTO session VALUES
           ('s4', 'Nested', '/work/demo', 1700000000000, 1700000009000, 'subagent', 's2'),
           ('d1', 'Deferred', '/work/demo', 1700000000000, 1700000001000, 'subagent', 'missing_root'),
           ('d_bad', 'DeferredCross', '/work/demo', 1700000000000, 1700000001000, 'subagent', 'missing_other'),
           ('x1', 'CrossProject', '/work/other_repo', 1700000000000, 1700000001000, 'subagent', 's1'),
           ('self1', 'SelfLink', '/work/demo', 1700000000000, 1700000001000, 'subagent', 'self1'),
           ('c1', 'CycleA', '/work/demo', 1700000000000, 1700000001000, 'subagent', 'c2'),
           ('c2', 'CycleB', '/work/demo', 1700000000000, 1700000001000, 'subagent', 'c1');
         INSERT INTO model_usage VALUES
           ('u_nested', 'p', 'GLM-5.3', 10, 2, 0, 0, 0, NULL, NULL, 'completed', 1700000002000, 's4'),
           ('u_d1', 'p', 'GLM-5.3', 10, 2, 0, 0, 0, NULL, NULL, 'completed', 1700000002000, 'd1'),
           ('u_dbad', 'p', 'GLM-5.3', 10, 2, 0, 0, 0, NULL, NULL, 'completed', 1700000002000, 'd_bad'),
           ('u_x1', 'p', 'GLM-5.3', 10, 2, 0, 0, 0, NULL, NULL, 'completed', 1700000002000, 'x1'),
           ('u_self', 'p', 'GLM-5.3', 10, 2, 0, 0, 0, NULL, NULL, 'completed', 1700000002000, 'self1'),
           ('u_cycle', 'p', 'GLM-5.3', 10, 2, 0, 0, 0, NULL, NULL, 'completed', 1700000002000, 'c1');",
    );

    let mut sink = MemorySink::default();
    sync(&source, &mut sink);
    assert_eq!(sink.events["zcode:u_nested"].session_id, "s1");
    assert_eq!(sink.events["zcode:cancel"].session_id, "s3");
    assert!(!sink.events["zcode:cancel"].is_subagent);
    assert_eq!(sink.events["zcode:u_d1"].session_id, "d1");
    assert_eq!(sink.events["zcode:u_dbad"].session_id, "d_bad");
    assert_eq!(sink.events["zcode:u_x1"].session_id, "x1");
    assert_eq!(sink.events["zcode:u_self"].session_id, "self1");
    assert_eq!(sink.events["zcode:u_cycle"].session_id, "c1");
    assert!(!sink
        .sessions
        .contains_key(&(Harness::Zcode, "missing_root".into())));

    // Native subagent_roots must agree identically with batch attribution.
    let roots = source.subagent_roots();
    assert_eq!(roots.get("s2").map(String::as_str), Some("s1"));
    assert_eq!(roots.get("s4").map(String::as_str), Some("s1"));
    for rejected in ["s3", "d1", "d_bad", "x1", "self1", "c1", "c2"] {
        assert!(
            !roots.contains_key(rejected),
            "unexpected root for {rejected}"
        );
    }

    // Lazy arrival: missing_root arrives in same project -> d1 re-attributes cleanly without rescanning everything.
    conn.execute(
        "INSERT INTO session VALUES ('missing_root', 'Late Root', '/work/demo', 1699999999000, 1700000005000, 'interactive', NULL)",
        [],
    )
    .unwrap();
    let lazy = sync(&source, &mut sink);
    assert_eq!(lazy.events_inserted, 0);
    assert_eq!(sink.events["zcode:u_d1"].session_id, "missing_root");
    assert_eq!(
        sink.sessions[&(Harness::Zcode, "missing_root".into())]
            .title
            .as_deref(),
        Some("Late Root")
    );
    assert_eq!(
        source.subagent_roots().get("d1").map(String::as_str),
        Some("missing_root")
    );

    // Lazy arrival with conflicting project -> stays independent and is rejected.
    conn.execute(
        "INSERT INTO session VALUES ('missing_other', 'Other Repo Root', '/work/other_repo', 1699999999000, 1700000005000, 'interactive', NULL)",
        [],
    )
    .unwrap();
    sync(&source, &mut sink);
    assert_eq!(sink.events["zcode:u_dbad"].session_id, "d_bad");
    assert!(!source.subagent_roots().contains_key("d_bad"));
    // No further unresolved parents remain -> unrelated session update is a zero-event no-op.
    conn.execute(
        "UPDATE session SET title = 'Still Quiet' WHERE id = 's1'",
        [],
    )
    .unwrap();
    let quiet = sync(&source, &mut sink);
    assert_eq!((quiet.files_changed, quiet.events_inserted), (0, 0));
}

#[test]
fn detect_respects_non_default_zcode_home_without_touching_external_store() {
    let custom = tempfile::tempdir().unwrap();
    let empty = tempfile::tempdir().unwrap();
    let (expected_source, conn) = open_fixture(custom.path(), "");
    drop(conn);
    let before = fs::read(&expected_source.database).unwrap();

    assert!(ZCodeSource::detect_with(|key| {
        (key == "ZCODE_HOME").then(|| empty.path().as_os_str().to_os_string())
    })
    .is_none());

    let detected = ZCodeSource::detect_with(|key| {
        (key == "ZCODE_HOME").then(|| custom.path().as_os_str().to_os_string())
    });

    let source = detected.expect("detect() must honor non-default ZCODE_HOME");
    assert_eq!(source.database, expected_source.database);
    let mut sink = MemorySink::default();
    assert_eq!(sync(&source, &mut sink).events_inserted, 4);
    assert_eq!(fs::read(&expected_source.database).unwrap(), before);
}
