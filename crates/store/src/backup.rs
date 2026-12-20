use super::{Connection, OpenFlags, Path, StoreResult};
use std::fs;

// A second connection sees committed WAL pages even while the migrator holds
// BEGIN IMMEDIATE. Copying the database file alone could lose those pages.
pub(super) fn snapshot(path: &Path, version: u32) -> StoreResult<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let prefix = format!("{name}.before-v");
    let output = dir.join(format!("{prefix}{version}.bak"));
    // BEGIN IMMEDIATE excludes a concurrent backup for this database.
    // A crash can leave both the copy and its SQLite sidecar files.
    let temporary = format!("{name}.before-migration-");
    for entry in fs::read_dir(dir)?.flatten() {
        let file = entry.file_name();
        let Some(rest) = file.to_str().and_then(|s| s.strip_prefix(&temporary)) else {
            continue;
        };
        if [".tmp", ".tmp-journal", ".tmp-wal", ".tmp-shm"]
            .iter()
            .any(|suffix| {
                rest.strip_suffix(suffix).is_some_and(|id| {
                    id.len() == 12 && id.bytes().all(|c| c.is_ascii_alphanumeric())
                })
            })
        {
            let _ = fs::remove_file(entry.path());
        }
    }
    let temp = tempfile::Builder::new()
        .prefix(&temporary)
        .rand_bytes(12)
        .suffix(".tmp")
        .tempfile_in(dir)?;
    let reader = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    {
        let mut dst = Connection::open(temp.path())?;
        dst.pragma_update(None, "journal_mode", "OFF")?;
        dst.pragma_update(None, "synchronous", "OFF")?;
        dst.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
        let backup = rusqlite::backup::Backup::new(&reader, &mut dst)?;
        backup.step(-1)?;
        drop(backup);
        dst.close().map_err(|(_, e)| e)?;
    }
    drop(reader);
    temp.as_file().sync_all()?;
    temp.persist(&output).map_err(|e| e.error)?;
    for entry in fs::read_dir(dir)?.flatten() {
        let file = entry.file_name();
        let old = file
            .to_str()
            .and_then(|s| s.strip_prefix(&prefix))
            .and_then(|s| s.strip_suffix(".bak"))
            .and_then(|s| s.parse::<u32>().ok());
        if old.is_some_and(|n| n < version) {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Store, StoreError};

    #[test]
    fn snapshot_once_and_only_for_upgrades() -> StoreResult<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("test.db");
        drop(Store::open(&db)?);
        drop(Store::open(&db)?);
        assert!(!fs::read_dir(dir.path())?
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "bak")));
        fs::remove_file(&db)?;
        let conn = Connection::open(&db)?;
        conn.execute_batch(crate::MIGRATIONS[0])?;
        conn.pragma_update(None, "user_version", 1)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE marker(x); INSERT INTO marker VALUES(42)",
        )?;
        let copy = dir.path().join("test.db.before-v1.bak");
        assert!(matches!(
            Store::open_read_only(&db),
            Err(StoreError::Uninitialized)
        ));
        assert!(!copy.exists());
        let previous = dir.path().join("test.db.before-v0.bak");
        fs::write(&previous, b"previous")?;
        drop(Store::open(&db)?);
        assert!(!previous.exists());
        let saved = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        assert_eq!(crate::schema_version(&saved)?, 1);
        assert_eq!(
            saved.query_row("SELECT x FROM marker", [], |r| r.get::<_, i64>(0))?,
            42
        );
        drop(saved);
        fs::remove_file(&copy)?;
        drop(Store::open(&db)?);
        assert!(!copy.exists());
        Ok(())
    }

    #[test]
    fn failed_publish_preserves_previous_and_allows_migration() -> StoreResult<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("test.db");
        let conn = Connection::open(&db)?;
        conn.execute_batch(crate::MIGRATIONS[0])?;
        conn.pragma_update(None, "user_version", 1)?;
        drop(conn);
        let previous = dir.path().join("test.db.before-v0.bak");
        fs::write(&previous, b"previous")?;
        let stale = dir.path().join("test.db.before-migration-aZ09aZ09aZ09.tmp");
        let journal = stale.with_extension("tmp-journal");
        let other = dir
            .path()
            .join("other.db.before-migration-aZ09aZ09aZ09.tmp");
        for file in [&stale, &journal, &other] {
            fs::write(file, b"partial")?;
        }
        fs::create_dir(dir.path().join("test.db.before-v1.bak"))?;
        assert!(Store::open(&db)?.migrations_applied() > 0);
        assert!(!stale.exists() && !journal.exists() && other.exists());
        assert_eq!(fs::read(previous)?, b"previous");
        Ok(())
    }
}
