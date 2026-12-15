//! Read-only access to SQLite databases that belong to other apps (cc-switch, Antigravity).
//!
//! A plain `mode=ro` connection can still create a missing `-wal` or `-shm` file and writes
//! the shared-memory index, and `immutable=1` never looks at the WAL, so rows the other app
//! has not checkpointed yet are missing. [`open`] reads those rows without creating,
//! writing or deleting any file of the other app, on every OS.

use std::fs::File;
use std::io;
use std::path::Path;
use std::time::Duration;

use rusqlite::{config::DbConfig, Connection, OpenFlags};

pub mod wal_vfs;

const FLAGS: OpenFlags = OpenFlags::SQLITE_OPEN_READ_ONLY.union(OpenFlags::SQLITE_OPEN_URI);

/// Opens another app's database read-only.
///
/// When its `-wal` and `-shm` files both exist, the connection reads the WAL too, through a
/// read-only index ([`wal_vfs`], `readonly_shm=1`), and holds a read transaction from the
/// start: every query sees the same snapshot until the connection is dropped. Otherwise it
/// reads the last checkpoint (`immutable=1`). A WAL that disappears or is busy while
/// opening also falls back to the checkpoint.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let absolute =
        std::path::absolute(path).map_err(|_| rusqlite::Error::InvalidPath(path.to_owned()))?;
    let uri = |query: &str| -> rusqlite::Result<String> {
        let mut uri = url::Url::from_file_path(&absolute)
            .map_err(|_| rusqlite::Error::InvalidPath(path.to_owned()))?;
        uri.set_query(Some(query));
        Ok(uri.into())
    };
    if let Some(conn) = open_live(path, &uri("mode=ro&readonly_shm=1")?) {
        return Ok(conn);
    }
    Connection::open_with_flags(uri("mode=ro&immutable=1")?, FLAGS)
}

fn open_live(path: &Path, uri: &str) -> Option<Connection> {
    // On Windows the held files can't be deleted or replaced while the read starts.
    // Elsewhere the VFS refuses to create a replacement, so the open fails instead.
    let _wal = hold(&sidecar(path, "-wal")).ok()?;
    let _shm = hold(&sidecar(path, "-shm")).ok()?;
    wal_vfs::register().ok()?;
    let conn = Connection::open_with_flags_and_vfs(uri, FLAGS, wal_vfs::NAME).ok()?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .ok()?;
    conn.busy_timeout(Duration::ZERO).ok()?;
    conn.execute_batch("BEGIN; SELECT name FROM sqlite_schema LIMIT 1")
        .ok()?;
    Some(conn)
}

fn sidecar(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn hold(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0x1 | 0x2); // READ | WRITE, not DELETE
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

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

    fn count(conn: &Connection) -> i64 {
        conn.query_row("SELECT count(*) FROM rows", [], |row| row.get(0))
            .unwrap()
    }

    /// Leaves `rows` committed only in the WAL, as an app that exits without a checkpoint does.
    fn leave_in_wal(path: &Path, rows: i64) {
        let writer = Connection::open(path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE IF NOT EXISTS rows (id INTEGER PRIMARY KEY);",
            )
            .unwrap();
        writer
            .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .unwrap();
        for _ in 0..rows {
            writer
                .execute("INSERT INTO rows DEFAULT VALUES", [])
                .unwrap();
        }
    }

    #[test]
    fn rows_left_in_the_wal_are_read_without_touching_any_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("other.db");
        leave_in_wal(&path, 3);
        assert!(sidecar(&path, "-wal").is_file() && sidecar(&path, "-shm").is_file());
        let before = files(dir.path());

        let conn = open(&path).unwrap();
        assert_eq!(count(&conn), 3);
        drop(conn);
        assert!(files(dir.path()) == before);
        // The table and rows really are only in the WAL: the checkpoint doesn't have them.
        let mut checkpoint = url::Url::from_file_path(&path).unwrap();
        checkpoint.set_query(Some("mode=ro&immutable=1"));
        let checkpoint = Connection::open_with_flags(checkpoint.as_str(), FLAGS).unwrap();
        assert!(checkpoint
            .query_row("SELECT count(*) FROM rows", [], |row| row.get::<_, i64>(0))
            .is_err());
    }

    #[test]
    fn a_checkpointed_database_is_read_without_creating_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("other.db");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; CREATE TABLE rows (id INTEGER PRIMARY KEY);
                 INSERT INTO rows DEFAULT VALUES;",
            )
            .unwrap();
        drop(writer);
        let before = files(dir.path());
        assert_eq!(before.len(), 1);

        assert_eq!(count(&open(&path).unwrap()), 1);
        assert!(files(dir.path()) == before);
    }

    #[test]
    fn a_missing_index_falls_back_to_the_checkpoint_without_creating_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("other.db");
        leave_in_wal(&path, 2);
        std::fs::remove_file(sidecar(&path, "-shm")).unwrap();
        let before = files(dir.path());

        let conn = open(&path).unwrap();
        // Only the checkpoint is visible, which may predate the table.
        let _ = conn.query_row("SELECT count(*) FROM rows", [], |row| row.get::<_, i64>(0));
        drop(conn);
        assert!(files(dir.path()) == before);
    }

    #[test]
    fn the_snapshot_holds_until_the_connection_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("other.db");
        // The other app keeps writing while Tokencup reads.
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE rows (id INTEGER PRIMARY KEY); INSERT INTO rows DEFAULT VALUES;",
            )
            .unwrap();
        let conn = open(&path).unwrap();
        writer
            .execute("INSERT INTO rows DEFAULT VALUES", [])
            .unwrap();
        assert_eq!(count(&conn), 1);
        drop(conn);
        assert_eq!(count(&open(&path).unwrap()), 2);
    }
}
