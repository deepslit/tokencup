//! The 0.1.4 Antigravity usage replay removes the rows earlier versions stored for the
//! steps a forked conversation copied from its parent, including a fork that has no
//! steps of its own yet. Synthetic data only (`fixtures/`).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use tokencup_collector::antigravity::AntigravitySource;
use tokencup_collector::common::ReadControl;
use tokencup_collector::{replay_versions, ReplayScope};
use tokencup_model::{
    FileCursor, Harness, ModelResult, SessionMeta, UsageEvent, UsageSink, UsageSource,
};
use tokencup_store::{prepare_replays, run_replay, sync_live_source, ReplayJob, Store};

const PARENT: &str = include_str!("../../../fixtures/antigravity/fork-parent.jsonl");
const CHILD: &str = include_str!("../../../fixtures/antigravity/fork-child.jsonl");
const NATIVE: &str = include_str!("../../../fixtures/antigravity/native.sql");
const PARENT_ID: &str = "4739ab0b-6e95-4e41-9104-07bbbb50549a";
const FORK_ID: &str = "70cef75b-edce-47b6-8ab2-d9bf3283bed9";
/// Forked a moment ago: only the parent's steps so far.
const NEW_FORK_ID: &str = "0f6d1c3e-9a3b-4c55-8f0e-2b7a51c9d104";

fn varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn message(tag: u64, body: &[u8], out: &mut Vec<u8>) {
    varint(tag << 3 | 2, out);
    varint(body.len() as u64, out);
    out.extend_from_slice(body);
}

/// Step metadata: creation and completion times, usage, and the conversation the
/// step's generation came from (field 20 → 4).
fn metadata(step: i64, source: &str) -> Vec<u8> {
    let time = |seconds: i64| {
        let mut out = Vec::new();
        varint(1 << 3, &mut out);
        varint(seconds as u64, &mut out);
        out
    };
    let mut usage = Vec::new();
    for (field, value) in [(2, 11), (3, 5)] {
        varint(field << 3, &mut usage);
        varint(value, &mut usage);
    }
    let mut reference = Vec::new();
    message(4, source.as_bytes(), &mut reference);
    let mut out = Vec::new();
    let start = 1_780_387_200 + step * 10;
    message(1, &time(start), &mut out);
    message(7, &time(start + 1), &mut out);
    message(9, &usage, &mut out);
    message(20, &reference, &mut out);
    out
}

/// A conversation database in WAL mode with its writer still open.
fn database(path: &Path, steps: &[(i64, &str)]) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(&format!("PRAGMA journal_mode=WAL; {NATIVE}"))
        .unwrap();
    for &(step, source) in steps {
        conn.execute(
            "INSERT INTO steps VALUES (?1, 15, 3, ?2)",
            rusqlite::params![step, metadata(step, source)],
        )
        .unwrap();
    }
    conn
}

fn transcript(root: &Path, id: &str, text: &str) {
    let path = root
        .join("brain")
        .join(id)
        .join(".system_generated/logs/transcript_full.jsonl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Stores rows like an earlier version, without its checkpoints.
struct Legacy<'a>(&'a mut Store);

impl UsageSink for Legacy<'_> {
    fn get_cursor(&self, _: &str) -> ModelResult<Option<FileCursor>> {
        Ok(None)
    }
    fn set_cursor(&mut self, _: FileCursor) -> ModelResult<()> {
        Ok(())
    }
    fn upsert_session(&mut self, session: SessionMeta) -> ModelResult<()> {
        self.0.upsert_session(session)
    }
    fn insert_events(&mut self, events: Vec<UsageEvent>) -> ModelResult<usize> {
        self.0.insert_events(events)
    }
}

fn rows(db: &Path) -> (Vec<String>, i64, i64) {
    let conn = Connection::open(db).unwrap();
    let ids = conn
        .prepare("SELECT id FROM events ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let (input, requests) = conn
        .query_row(
            "SELECT COALESCE(SUM(input), 0), COALESCE(SUM(requests), 0) FROM daily_rollups
             WHERE harness = 'antigravity'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    (ids, input, requests)
}

#[test]
fn usage_replay_removes_rows_of_steps_a_fork_copied() {
    let dir = tempfile::tempdir().unwrap();
    let root: PathBuf = dir.path().join("antigravity");
    let db = dir.path().join("tokencup.db");
    transcript(&root, PARENT_ID, PARENT);
    transcript(&root, FORK_ID, CHILD);
    transcript(&root, NEW_FORK_ID, PARENT);
    let source = AntigravitySource::new(&root);
    let mut store = Store::open(&db).unwrap();
    let versions = replay_versions(Harness::Antigravity);
    assert_eq!(versions.usage, 1);
    assert!(prepare_replays(&mut store, Harness::Antigravity, versions)
        .unwrap()
        .is_empty());

    // What 0.1.3 stored: every exported step, the copied ones included.
    assert!(source.sync(&mut Legacy(&mut store)).errors.is_empty());
    let (ids, input, requests) = rows(&db);
    assert_eq!((ids.len(), input, requests), (7, 3 * 1800 + 400, 7));

    let conversations = root.join("conversations");
    fs::create_dir_all(&conversations).unwrap();
    let copied = [(1, PARENT_ID), (2, PARENT_ID)];
    let _parent = database(&conversations.join(format!("{PARENT_ID}.db")), &copied);
    let fork = database(
        &conversations.join(format!("{FORK_ID}.db")),
        &[(1, PARENT_ID), (2, PARENT_ID), (3, FORK_ID)],
    );
    let _new_fork = database(&conversations.join(format!("{NEW_FORK_ID}.db")), &copied);

    Connection::open(&db)
        .unwrap()
        .execute(
            "DELETE FROM kv WHERE key = 'sync.parser.usage.antigravity'",
            [],
        )
        .unwrap();
    let jobs = prepare_replays(&mut store, Harness::Antigravity, versions).unwrap();
    let job = ReplayJob::Scoped(ReplayScope::Usage, 1);
    assert_eq!(jobs, [job]);
    let mut passes = 0;
    loop {
        passes += 1;
        let (report, _) = ReadControl::default().run(|| run_replay(&mut store, &source, job));
        if !report.unwrap().pending {
            break;
        }
        assert!(passes < 50, "the replay does not finish");
    }
    let expected = [
        format!("antigravity:{PARENT_ID}:1"),
        format!("antigravity:{PARENT_ID}:2"),
        format!("antigravity:{FORK_ID}:3"),
    ];
    assert_eq!(rows(&db), (expected.to_vec(), 1800 + 400, 3));

    // New steps of the fork are counted; its copied steps stay out.
    let mut text = CHILD.to_owned();
    text.push_str(
        r#"{"step_index":4,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-06-02T09:40:00Z","model":"gemini-4-carbon-high","input_tokens":300,"output_tokens":20}"#,
    );
    text.push('\n');
    transcript(&root, FORK_ID, &text);
    fork.execute(
        "INSERT INTO steps VALUES (4, 15, 3, ?1)",
        [metadata(4, FORK_ID)],
    )
    .unwrap();
    // Live passes as the worker runs them: again at the retry time a pass asks for.
    // A new source, as after a restart: the one above read the transcript a moment ago.
    let source = AntigravitySource::new(&root);
    let control = ReadControl::default();
    let deadline = Instant::now() + Duration::from_secs(30);
    let step = format!("antigravity:{FORK_ID}:4");
    while !rows(&db).0.contains(&step) {
        let (stats, outcome) = control.run(|| sync_live_source(&mut store, &source));
        assert!(stats.unwrap().errors.is_empty());
        let retry = outcome.retry_at.filter(|at| *at < deadline);
        let Some(at) = retry else { break };
        std::thread::sleep(at.saturating_duration_since(Instant::now()));
    }
    let (ids, input, requests) = rows(&db);
    assert_eq!((ids.len(), input, requests), (4, 1800 + 400 + 300, 4));
    assert!(ids.contains(&format!("antigravity:{FORK_ID}:4")));
}
