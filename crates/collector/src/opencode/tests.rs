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

#[test]
fn v2_fork_excludes_copied_pre_fork_messages_and_preserves_authentic_post_fork_calls() {
    let root = tempfile::tempdir().unwrap();
    let source = OpenCodeSource::new(root.path());
    let conn = Connection::open(&source.database).unwrap();
    // Variant with fork_session_id only (no fork_boundary / fork_seq / seq columns):
    // root, subagent, nested agent, ordinary fork with 1 copied pre-fork msg (new ID) + 1 new post-fork msg.
    // Expect 4 unique events, not 5.
    conn.execute_batch(
        r#"
        CREATE TABLE session_v2 (
            id TEXT PRIMARY KEY,
            title TEXT,
            directory TEXT,
            time_created INTEGER,
            time_updated INTEGER,
            parent_id TEXT,
            fork_session_id TEXT
        );
        CREATE TABLE session_message (
            id TEXT PRIMARY KEY,
            session_id TEXT,
            type TEXT,
            time_created INTEGER,
            time_updated INTEGER,
            data TEXT
        );
        INSERT INTO session_v2 VALUES
            ('root', 'Root task', '/work/demo', 1000, 1200, NULL, NULL),
            ('sub', 'Subagent', '/work/demo', 1300, 1500, 'root', NULL),
            ('nested', 'Nested agent', '/work/demo', 1600, 1800, 'sub', NULL),
            ('fork1', 'Root task (fork #1)', '/work/demo', 2000, 2300, NULL, 'root');
        INSERT INTO session_message VALUES
            ('m_root_u', 'root', 'user', 1050, 1050, '{"content":"Inspect repo"}'),
            ('m_root_a', 'root', 'assistant', 1100, 1200, '{"model":{"id":"deepseek-v4-pro"},"cost":9.99,"tokens":{"input":100,"output":40,"cache":{"read":20,"write":5}},"time":{"created":1100,"completed":1200}}'),
            ('m_sub_a', 'sub', 'assistant', 1400, 1500, '{"model":{"id":"claude-haiku-4-5"},"tokens":{"input":50,"output":20},"time":{"created":1400,"completed":1500}}'),
            ('m_nested_a', 'nested', 'assistant', 1700, 1800, '{"model":{"id":"claude-haiku-4-5"},"tokens":{"input":30,"output":10},"time":{"created":1700,"completed":1800}}'),
            ('fork_evt_1', 'fork1', 'user', 1050, 1050, '{"content":"Inspect repo"}'),
            ('fork_evt_2', 'fork1', 'assistant', 1100, 1200, '{"model":{"id":"deepseek-v4-pro"},"cost":9.99,"tokens":{"input":100,"output":40,"cache":{"read":20,"write":5}},"time":{"created":1100,"completed":1200}}'),
            ('m_fork_new', 'fork1', 'assistant', 2100, 2300, '{"model":{"id":"unknown-synthetic-model"},"cost":1.23,"tokens":{"input":80,"output":25},"time":{"created":2100,"completed":2300}}');
        "#,
    )
    .unwrap();

    let mut sink = MemorySink::default();
    let stats = sync(&source, &mut sink);
    assert_eq!(stats.events_inserted, 4);
    assert_eq!(sink.events.len(), 4);
    assert!(sink.events.contains_key("opencode:root:m_root_a"));
    assert!(sink.events.contains_key("opencode:sub:m_sub_a"));
    assert!(sink.events.contains_key("opencode:nested:m_nested_a"));
    assert!(sink.events.contains_key("opencode:fork1:m_fork_new"));
    assert!(!sink.events.contains_key("opencode:fork1:fork_evt_2"));

    assert!(!sink.events["opencode:root:m_root_a"].is_subagent);
    assert!(sink.events["opencode:sub:m_sub_a"].is_subagent);
    assert!(sink.events["opencode:nested:m_nested_a"].is_subagent);
    assert!(!sink.events["opencode:fork1:m_fork_new"].is_subagent);
    // Collector must never copy self-reported JSON cost; pricing comes only from repository rates.
    for event in sink.events.values() {
        assert_eq!(event.cost_usd, None, "{}", event.id);
    }
    assert_eq!(sync(&source, &mut sink).events_inserted, 0);

    // A later authentic post-fork call with identical model/tokens at a new timestamp is preserved.
    conn.execute(
        r#"INSERT INTO session_message VALUES
           ('m_fork_repeat', 'fork1', 'assistant', 2500, 2600,
            '{"model":{"id":"deepseek-v4-pro"},"tokens":{"input":100,"output":40,"cache":{"read":20,"write":5}},"time":{"created":2500,"completed":2600}}')"#,
        [],
    )
    .unwrap();
    assert_eq!(sync(&source, &mut sink).events_inserted, 1);
    assert_eq!(sink.events.len(), 5);
    assert!(sink.events.contains_key("opencode:fork1:m_fork_repeat"));
    assert!(!sink.events.contains_key("opencode:fork1:fork_evt_2"));
}

#[test]
fn v2_fork_boundary_and_v1_coexistence_handle_missing_or_cyclic_parents_safely() {
    let root = tempfile::tempdir().unwrap();
    let source = OpenCodeSource::new(root.path());
    let conn = Connection::open(&source.database).unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE session (
            id TEXT PRIMARY KEY,
            title TEXT,
            directory TEXT,
            time_created INTEGER,
            time_updated INTEGER,
            parent_id TEXT
        );
        CREATE TABLE message (
            id TEXT PRIMARY KEY,
            session_id TEXT,
            time_created INTEGER,
            time_updated INTEGER,
            data TEXT
        );
        CREATE TABLE session_v2 (
            id TEXT PRIMARY KEY,
            title TEXT,
            directory TEXT,
            time_created INTEGER,
            time_updated INTEGER,
            parent_id TEXT,
            fork_session_id TEXT,
            fork_boundary TEXT
        );
        CREATE TABLE session_message (
            id TEXT PRIMARY KEY,
            session_id TEXT,
            type TEXT,
            seq INTEGER,
            time_created INTEGER,
            time_updated INTEGER,
            data TEXT
        );
        INSERT INTO session VALUES ('v1_only', 'Legacy', '/work/demo', 500, 600, NULL);
        INSERT INTO message VALUES
            ('v1_msg', 'v1_only', 550, 600, '{"role":"assistant","modelID":"deepseek-v4-pro","tokens":{"input":10,"output":5},"time":{"created":550,"completed":600}}');
        INSERT INTO session_v2 VALUES
            ('p1', 'Parent', '/work/demo', 1000, 1400, NULL, NULL, NULL),
            ('f_before', 'Fork before', '/work/demo', 2000, 2200, NULL, 'p1', '{"type":"before","messageID":"p_m2"}'),
            ('f_orphan', 'Orphan fork', '/work/demo', 2000, 2200, NULL, 'missing_parent', NULL),
            ('f_self', 'Self fork', '/work/demo', 2000, 2200, NULL, 'f_self', NULL);
        INSERT INTO session_message VALUES
            ('p_m1', 'p1', 'assistant', 1, 1100, 1200, '{"model":{"id":"claude-sonnet-4-5"},"tokens":{"input":10,"output":2},"time":{"created":1100,"completed":1200}}'),
            ('p_m2', 'p1', 'assistant', 2, 1300, 1400, '{"model":{"id":"claude-sonnet-4-5"},"tokens":{"input":20,"output":4},"time":{"created":1300,"completed":1400}}'),
            ('clone_1', 'f_before', 'assistant', 1, 1100, 1200, '{"model":{"id":"claude-sonnet-4-5"},"tokens":{"input":10,"output":2},"time":{"created":1100,"completed":1200}}'),
            ('post_2', 'f_before', 'assistant', 2, 2100, 2200, '{"model":{"id":"claude-sonnet-4-5"},"tokens":{"input":30,"output":6},"time":{"created":2100,"completed":2200}}'),
            ('orphan_m', 'f_orphan', 'assistant', 1, 1100, 1200, '{"model":{"id":"claude-sonnet-4-5"},"tokens":{"input":40,"output":8},"time":{"created":1100,"completed":1200}}'),
            ('self_m', 'f_self', 'assistant', 1, 2100, 2200, '{"model":{"id":"claude-sonnet-4-5"},"tokens":{"input":50,"output":9},"time":{"created":2100,"completed":2200}}');
        "#,
    )
    .unwrap();

    let mut sink = MemorySink::default();
    let stats = sync(&source, &mut sink);
    assert_eq!(stats.events_inserted, 6);
    assert!(sink.events.contains_key("opencode:v1_only:v1_msg"));
    assert!(sink.events.contains_key("opencode:p1:p_m1"));
    assert!(sink.events.contains_key("opencode:p1:p_m2"));
    assert!(!sink.events.contains_key("opencode:f_before:clone_1"));
    assert!(sink.events.contains_key("opencode:f_before:post_2"));
    // Unverified missing parent and self-fork keep their events conservatively.
    assert!(sink.events.contains_key("opencode:f_orphan:orphan_m"));
    assert!(sink.events.contains_key("opencode:f_self:self_m"));
}
