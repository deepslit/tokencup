//! Other trackers' SQLite stores are read without creating, writing or deleting any file in
//! their folders, whether the WAL was checkpointed or still holds rows.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{config::DbConfig, Connection};

use super::*;

fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect()
}

fn source(id: &str) -> Source {
    *SOURCES.iter().find(|source| source.id == id).unwrap()
}

/// Every entry point an import uses: detection, the schema check and all pages.
fn read_all(adapter: &dyn HistoryAdapter, cursor: &Cursor) -> Vec<Page> {
    let detection = adapter.detect().unwrap();
    assert!(detection.detected && adapter.schema_ok(&detection).unwrap());
    adapter
        .read_since(&detection, cursor)
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn ids(pages: &[Page]) -> Vec<String> {
    pages
        .iter()
        .flat_map(|page| page.rows.iter().map(|row| row.event.id.clone()))
        .collect()
}

/// A WAL-mode database, checkpointed and closed: no sidecars remain.
fn checkpointed(path: &Path, schema: &str) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(schema).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
}

/// Runs `sql` and exits without a checkpoint, as a killed app does: the rows stay in the WAL.
fn left_in_wal(path: &Path, sql: &str) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .unwrap();
    conn.execute_batch(sql).unwrap();
}

const CC_SWITCH: &str = include_str!("../../../../fixtures/cc-switch/history.sql");
const EXTRA_REQUEST: &str = "INSERT INTO proxy_request_logs
    SELECT 'wal-only', data_source, session_id, model, created_at + 5, input_tokens,
           output_tokens, cache_read_tokens, cache_creation_tokens, input_token_semantics,
           status_code
    FROM proxy_request_logs WHERE request_id = 'claude';";

#[test]
fn cc_switch_history_leaves_its_folder_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cc-switch.db");
    let adapter = source("cc-switch").adapter(None, Some(&path));

    checkpointed(&path, CC_SWITCH);
    let before = files(dir.path());
    assert_eq!(before.len(), 1);
    let first = ids(&read_all(adapter.as_ref(), &Cursor::default()));
    assert!(!first.is_empty());
    assert!(files(dir.path()) == before);

    left_in_wal(&path, EXTRA_REQUEST);
    let before = files(dir.path());
    assert_eq!(before.len(), 3);
    let second = ids(&read_all(adapter.as_ref(), &Cursor::default()));
    assert_eq!(
        second.len(),
        first.len() + 1,
        "the request only in the WAL is read"
    );
    assert!(files(dir.path()) == before);
}

#[test]
fn token_monitor_history_leaves_its_folder_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session-usage-archive.sqlite");
    let adapter = source("token-monitor").adapter_at(&path);
    let schema = include_str!("../../../../fixtures/history/session-usage-archive.sql");

    checkpointed(&path, schema);
    let before = files(dir.path());
    assert_eq!(before.len(), 1);
    let first = ids(&read_all(adapter.as_ref(), &Cursor::default()));
    assert!(files(dir.path()) == before);

    left_in_wal(&path, "DELETE FROM sessions;");
    let before = files(dir.path());
    assert_eq!(before.len(), 3);
    let second = ids(&read_all(adapter.as_ref(), &Cursor::default()));
    assert!(!first.is_empty() && second.is_empty(), "the WAL is read");
    assert!(files(dir.path()) == before);
}

/// Each page opens its own snapshot, so cc-switch keeps writing during an import. The pass
/// reads every row up to where it started exactly once, and the next pass the rest.
#[test]
fn cc_switch_rows_written_between_pages_wait_for_the_next_pass() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cc-switch.db");
    let writer = Connection::open(&path).unwrap();
    writer.execute_batch(CC_SWITCH).unwrap();
    writer
        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    let copies = |prefix: &str, count: usize| {
        format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {count})
             INSERT INTO proxy_request_logs
             SELECT '{prefix}' || i, data_source, '{prefix}' || i, model, created_at + i,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    input_token_semantics, status_code
             FROM n, proxy_request_logs WHERE request_id = 'claude';"
        )
    };
    writer
        .execute_batch(&copies("bulk-", PAGE_SIZE + 200))
        .unwrap();
    let adapter = source("cc-switch").adapter(None, Some(&path));
    let detection = adapter.detect().unwrap();
    let mut pages = adapter.read_since(&detection, &Cursor::default()).unwrap();

    let mut first = vec![pages.next().unwrap().unwrap()];
    assert!(!first[0].complete);
    writer.execute_batch(&copies("late-", 10)).unwrap();
    first.extend(pages.map(Result::unwrap));
    let read = ids(&first);
    let unique: BTreeSet<_> = read.iter().collect();
    assert_eq!(unique.len(), read.len(), "no row is read twice");
    assert!(read.iter().any(|id| id.contains("bulk-1200")));
    assert!(!read.iter().any(|id| id.contains("late-")));
    assert!(first.last().unwrap().complete);

    let detail = first
        .iter()
        .rev()
        .find_map(|page| page.position.clone())
        .unwrap();
    let cursor = Cursor {
        position: Some(detail),
        ..Cursor::default()
    };
    let next = ids(&read_all(adapter.as_ref(), &cursor));
    let late: Vec<_> = next.iter().filter(|id| id.contains("late-")).collect();
    assert_eq!(late.len(), 10);
    assert!(!next.iter().any(|id| id.contains("bulk-")));
}
