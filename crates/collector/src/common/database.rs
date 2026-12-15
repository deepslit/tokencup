use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant, SystemTime};

mod snapshot;

use tokencup_sqlite_ro::wal_vfs;

use rusqlite::{config::DbConfig, Connection, InterruptHandle, OpenFlags};
use url::Url;

use super::{
    budget_exceeded, retry_at, Change, ReadControl, Registration as PassRegistration, Revision,
    FILE_BUDGET,
};

// A closed WAL database is read once it has been quiet this long. With no `-wal` or `-shm`
// no connection is open, and every read is verified against the file afterwards, so a
// tool that closes its database between writes is read within seconds, not after a minute.
const CLOSED_QUIET: Duration = Duration::from_secs(2);
// Tests check what is read, and a busy machine can pause them for longer than 50 ms.
const WAL_BUDGET: Duration = Duration::from_millis(if cfg!(test) { 2_000 } else { 50 });
pub(crate) const RECONCILIATION_INTERVAL: Duration = Duration::from_secs(30 * 60);

pub(crate) fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ReadError {
    #[error("database file unavailable ({:?})", .0.kind())]
    File(#[from] io::Error),
    #[error("invalid SQLite file path")]
    InvalidPath,
    #[error("SQLite error ({:?})", .0.sqlite_error_code())]
    Sqlite(#[from] rusqlite::Error),
    #[error("database read interrupted")]
    Interrupted,
    #[error("database read deferred")]
    Deferred,
}

struct ActiveRead {
    handle: Arc<InterruptHandle>,
    cancelled: Arc<AtomicBool>,
}

/// A watchdog can retain this token while the source runs on a sync thread.
#[derive(Clone, Default)]
pub struct AntigravityInterrupt {
    active: Arc<Mutex<Option<ActiveRead>>>,
}

impl AntigravityInterrupt {
    /// The currently open SQLite connection, if any. A closed handle is inert.
    pub fn active_handle(&self) -> Option<Arc<InterruptHandle>> {
        self.active.lock().ok()?.as_ref().map(|r| r.handle.clone())
    }

    /// Cancel the current read, including work between SQLite statements.
    /// SQLite observes cancellation when it returns from native I/O.
    pub fn interrupt(&self) {
        if let Ok(active) = self.active.lock() {
            if let Some(read) = active.as_ref() {
                read.cancelled.store(true, Ordering::Relaxed);
                read.handle.interrupt();
            }
        }
    }
}

pub(crate) struct ReadLimit {
    deadline: Instant,
    yield_at: Instant,
    cancelled: Arc<AtomicBool>,
    control: Option<ReadControl>,
}

impl ReadLimit {
    fn new(budget: Duration) -> Arc<Self> {
        let deadline = Instant::now() + budget;
        Arc::new(Self {
            deadline,
            yield_at: deadline - Duration::from_millis(150).min(budget / 5),
            cancelled: Arc::new(AtomicBool::new(false)),
            control: ReadControl::current(),
        })
    }

    fn install(self: &Arc<Self>, db: &mut Connection) -> Result<(), ReadError> {
        let progress = self.clone();
        db.progress_handler(1_000, Some(move || progress.expired()))?;
        Ok(())
    }

    fn expired(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
            || self.control.as_ref().is_some_and(ReadControl::cancelled)
            || Instant::now() >= self.deadline
    }

    pub(crate) fn check(&self) -> Result<(), ReadError> {
        if self.expired() {
            budget_exceeded();
            return Err(ReadError::Interrupted);
        }
        Ok(())
    }

    pub(crate) fn nearing_deadline(&self) -> bool {
        Instant::now() >= self.yield_at
    }

    fn timed_out(&self) -> bool {
        Instant::now() >= self.deadline
            && !self.cancelled.load(Ordering::Relaxed)
            && !self.control.as_ref().is_some_and(ReadControl::cancelled)
    }
}

struct Registration<'a>(&'a AntigravityInterrupt);

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.active.lock() {
            *active = None;
        }
    }
}

fn guard(path: &Path) -> io::Result<File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Allow the source process to replace or retire an open file.
        options
            .share_mode(0x1 | 0x2 | 0x4) // READ | WRITE | DELETE
            .custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

pub(crate) fn revision(path: &Path) -> io::Result<Change> {
    let main = Revision::read(path)?;
    let wal = match Revision::read(&sidecar(path, "-wal")) {
        Ok(wal) => Some(wal),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    Ok(Change(main, wal))
}

pub(crate) struct Database<'a> {
    // Unregister before closing the connection. SQLite's interrupt handle
    // serializes with close, which can itself be blocked in native I/O.
    _registration: Option<Registration<'a>>,
    _pass: Option<PassRegistration>,
    conn: Connection,
    limit: Arc<ReadLimit>,
    immutable: Option<Change>,
    _files: (File, Option<File>, Option<File>),
}

impl std::ops::Deref for Database<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.conn
    }
}

impl std::ops::DerefMut for Database<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }
}

impl Database<'_> {
    pub(crate) fn verify(&self, path: &Path) -> Result<(), ReadError> {
        self.limit.check()?;
        if let Some(expected) = self.immutable {
            if revision(path)? != expected {
                retry_at(Instant::now());
                return Err(ReadError::Deferred);
            }
        }
        Ok(())
    }
}

pub(crate) fn open<'a>(
    path: &Path,
    interrupt: Option<&'a AntigravityInterrupt>,
) -> Result<Database<'a>, ReadError> {
    let limit = ReadLimit::new(FILE_BUDGET);
    limit.check()?;
    let stamp = revision(path)?;
    let mut main = guard(path)?;
    let wal = match guard(&sidecar(path, "-wal")) {
        Ok(file) => Some(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let mut header = [0; 20];
    let size = stamp.0.len.min(header.len() as u64) as usize;
    main.read_exact(&mut header[..size])?;
    limit.check()?;
    let wal_mode = header[18..20] == [2, 2];
    let shm = if wal_mode && wal.is_some() {
        Some(guard(&sidecar(path, "-shm"))?)
    } else {
        None
    };
    let immutable = if wal_mode && shm.is_none() {
        // Even a read-only SQLite connection can create missing WAL sidecars.
        let age = SystemTime::now()
            .duration_since(stamp.0.modified)
            .unwrap_or_default();
        if age < CLOSED_QUIET || stamp.1.is_some() || revision(path)? != stamp {
            retry_at(Instant::now() + CLOSED_QUIET.saturating_sub(age).max(CLOSED_QUIET));
            return Err(ReadError::Deferred);
        }
        Some(stamp)
    } else {
        None
    };
    let conn = connect(path, immutable.is_some())?;
    let (conn, registration, pass) = register(conn, &limit, interrupt)?;
    Ok(Database {
        conn,
        limit,
        immutable,
        _registration: registration,
        _pass: pass,
        _files: (main, wal, shm),
    })
}

/// SQLite's Unix VFS applies NOFOLLOW to every path component, so a home, data or
/// temp folder behind a link (macOS /var, /home on some Linux systems) would fail to
/// open. Resolve the folders only: a linked database file is still refused.
fn resolve_folders(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    #[cfg(unix)]
    if let Some((folder, name)) = path.parent().zip(path.file_name()) {
        return Ok(folder.canonicalize()?.join(name));
    }
    Ok(path)
}

fn read_uri(path: &Path, immutable: bool) -> Result<Url, ReadError> {
    let abs = resolve_folders(path)?;
    let mut uri = Url::from_file_path(abs).map_err(|_| ReadError::InvalidPath)?;
    uri.set_query(Some(if immutable {
        "mode=ro&immutable=1"
    } else {
        "mode=ro&readonly_shm=1"
    }));
    Ok(uri)
}

const READ_ONLY: OpenFlags = OpenFlags::SQLITE_OPEN_READ_ONLY
    .union(OpenFlags::SQLITE_OPEN_URI)
    .union(OpenFlags::SQLITE_OPEN_NOFOLLOW);

/// Open another app's database read-only through the VFS that never creates or deletes a
/// file. Sidecars are checked before the open, but the app can remove its `-wal` in
/// between, and SQLite's default VFS would then create an empty one in the app's folder.
/// With this VFS the open fails instead and is retried.
fn connect(path: &Path, immutable: bool) -> Result<Connection, ReadError> {
    wal_vfs::register()?;
    let uri = read_uri(path, immutable)?;
    Connection::open_with_flags_and_vfs(uri.as_str(), READ_ONLY, wal_vfs::NAME).map_err(|error| {
        if error.sqlite_error_code() == Some(rusqlite::ErrorCode::CannotOpen) && path.is_file() {
            retry_at(Instant::now() + CLOSED_QUIET);
            ReadError::Deferred
        } else {
            error.into()
        }
    })
}

type Registered<'a> = (
    Connection,
    Option<Registration<'a>>,
    Option<PassRegistration>,
);

fn register<'a>(
    mut conn: Connection,
    limit: &Arc<ReadLimit>,
    interrupt: Option<&'a AntigravityInterrupt>,
) -> Result<Registered<'a>, ReadError> {
    let handle = Arc::new(conn.get_interrupt_handle());
    let registration = interrupt.map(|interrupt| {
        if let Ok(mut active) = interrupt.active.lock() {
            *active = Some(ActiveRead {
                handle: handle.clone(),
                cancelled: limit.cancelled.clone(),
            });
        }
        Registration(interrupt)
    });
    let pass = limit
        .control
        .as_ref()
        .map(|control| control.register(handle));
    conn.busy_timeout(Duration::ZERO)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    limit.install(&mut conn)?;
    conn.pragma_update(None, "mmap_size", 0)?;
    limit.check()?;
    Ok((conn, registration, pass))
}

#[derive(Default)]
pub(crate) struct AntigravityReads {
    pending: HashMap<PathBuf, Retry>,
    next_reconciliation: Option<Instant>,
}

#[derive(Clone, Copy)]
enum Retry {
    Snapshot,
    Reconcile(Instant),
}

impl AntigravityReads {
    pub(crate) fn set_next_reconciliation(&mut self, due: Instant) {
        self.next_reconciliation = Some(due);
    }

    fn wait_for_reconciliation(&mut self, path: &Path, now: Instant) -> ReadError {
        let due = self
            .next_reconciliation
            .filter(|due| *due > now)
            .unwrap_or(now + RECONCILIATION_INTERVAL);
        self.pending.insert(path.to_owned(), Retry::Reconcile(due));
        retry_at(due);
        ReadError::Deferred
    }
}

pub(crate) fn read<T>(
    path: &Path,
    interrupt: &AntigravityInterrupt,
    reads: &mut AntigravityReads,
    query: impl FnOnce(&mut Connection, &ReadLimit) -> Result<T, ReadError>,
) -> Result<T, ReadError> {
    let now = Instant::now();
    let pending = reads.pending.get(path).copied();
    if let Some(Retry::Reconcile(due)) = pending {
        if due > now {
            retry_at(due);
            return Err(ReadError::Deferred);
        }
    }

    let short_limit = ReadLimit::new(WAL_BUDGET);
    short_limit.check()?;
    let source = snapshot::Source::open(path).map_err(transient_file_error)?;
    if source.closed() {
        let result = read_closed(path, &source, interrupt, query);
        if result.is_ok() {
            reads.pending.remove(path);
        }
        return result;
    }
    let oversized = source.bytes() > snapshot::MAX_BYTES;
    let reconciled = matches!(pending, Some(Retry::Reconcile(_)));
    let snapshot = !source.wal_mode() || matches!(pending, Some(Retry::Snapshot));
    if oversized && snapshot && !reconciled {
        return Err(reads.wait_for_reconciliation(path, now));
    }

    if snapshot && !oversized {
        let limit = ReadLimit::new(FILE_BUDGET);
        let snapshot =
            snapshot::Snapshot::copy(source, path, &limit).map_err(transient_file_error)?;
        // Only the private copy can run WAL recovery or create sidecars.
        let conn = Connection::open_with_flags(
            resolve_folders(snapshot.path())?,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        let result = run_query(conn, &limit, interrupt, query);
        if result.is_ok() {
            reads.pending.remove(path);
        }
        return result;
    }

    let limit = if reconciled {
        ReadLimit::new(FILE_BUDGET)
    } else {
        short_limit
    };
    let result = read_direct(path, &source, &limit, interrupt, query).map_err(transient_file_error);
    drop(source);
    #[cfg(test)]
    MAX_SOURCE_HOLD.with(|max| max.set(max.get().max(now.elapsed())));
    if result.is_ok() {
        reads.pending.remove(path);
    } else if limit.timed_out()
        && matches!(&result, Err(ReadError::Interrupted | ReadError::Sqlite(_)))
    {
        budget_exceeded();
        if oversized {
            return Err(reads.wait_for_reconciliation(path, now));
        }
        reads.pending.insert(path.to_owned(), Retry::Snapshot);
        return Err(ReadError::Interrupted);
    } else if reconciled && oversized {
        return Err(reads.wait_for_reconciliation(path, now));
    }
    result
}

fn transient_file_error(error: ReadError) -> ReadError {
    match error {
        ReadError::File(ref cause)
            if matches!(
                cause.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::UnexpectedEof | io::ErrorKind::WouldBlock
            ) || matches!(cause.raw_os_error(), Some(32 | 33)) && cfg!(windows) =>
        {
            ReadError::Deferred
        }
        error => error,
    }
}

/// Read a WAL database that no process has open: the writer checkpointed and removed its
/// `-wal` and `-shm` on close, so the main file holds every commit. SQLite opens it
/// `immutable`, which takes no locks and creates no sidecars, so the writer is never
/// blocked and nothing is written next to the source. The result is kept only if the
/// file is still closed and unchanged afterwards; a writer that opened it meanwhile
/// leaves a `-wal`/`-shm` or a new revision, and the read is retried once it is quiet.
fn read_closed<T>(
    path: &Path,
    source: &snapshot::Source,
    interrupt: &AntigravityInterrupt,
    query: impl FnOnce(&mut Connection, &ReadLimit) -> Result<T, ReadError>,
) -> Result<T, ReadError> {
    let age = SystemTime::now()
        .duration_since(source.modified())
        .unwrap_or_default();
    if age < CLOSED_QUIET {
        // The writer has just closed it, or is about to reopen it for the next step.
        retry_at(Instant::now() + CLOSED_QUIET.saturating_sub(age));
        return Err(ReadError::Deferred);
    }
    let limit = ReadLimit::new(FILE_BUDGET);
    let result = connect(path, true).and_then(|conn| run_query(conn, &limit, interrupt, query));
    if source.verify(path).is_err() {
        retry_at(Instant::now() + CLOSED_QUIET);
        return Err(ReadError::Deferred);
    }
    result
}

fn read_direct<T>(
    path: &Path,
    source: &snapshot::Source,
    limit: &Arc<ReadLimit>,
    interrupt: &AntigravityInterrupt,
    query: impl FnOnce(&mut Connection, &ReadLimit) -> Result<T, ReadError>,
) -> Result<T, ReadError> {
    wal_vfs::register()?;
    let uri = read_uri(path, false)?;
    #[cfg(test)]
    let started = Instant::now();
    let result = (|| {
        let _pins = source.pin_for_read(path)?;
        limit.check()?;
        let conn = Connection::open_with_flags_and_vfs(uri.as_str(), READ_ONLY, wal_vfs::NAME)?;
        run_query(conn, limit, interrupt, query)
    })();
    #[cfg(test)]
    MAX_DIRECT_HOLD.with(|max| max.set(max.get().max(started.elapsed())));
    let result = result.map_err(|error| match &error {
        ReadError::Sqlite(sql)
            if matches!(
                sql.sqlite_error_code(),
                Some(
                    rusqlite::ErrorCode::CannotOpen
                        | rusqlite::ErrorCode::ReadOnly
                        | rusqlite::ErrorCode::DatabaseBusy
                        | rusqlite::ErrorCode::DatabaseLocked
                )
            ) =>
        {
            ReadError::Deferred
        }
        _ => error,
    })?;
    // SQLite has closed its files before the second identity and header check.
    source.verify(path).map_err(|_| ReadError::Deferred)?;
    limit.check()?;
    Ok(result)
}

#[cfg(test)]
thread_local! {
    pub(crate) static MAX_DIRECT_HOLD: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
    pub(crate) static MAX_SOURCE_HOLD: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
}

fn run_query<T>(
    conn: Connection,
    limit: &Arc<ReadLimit>,
    interrupt: &AntigravityInterrupt,
    query: impl FnOnce(&mut Connection, &ReadLimit) -> Result<T, ReadError>,
) -> Result<T, ReadError> {
    let (mut conn, registration, pass) = register(conn, limit, Some(interrupt))?;
    let (_registration, _pass) = (registration, pass);
    conn.pragma_update(None, "query_only", true)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    let result = query(&mut conn, limit).inspect_err(|error| {
        if let ReadError::Sqlite(error) = error {
            note_sql_error(error);
        }
    })?;
    limit.check()?;
    Ok(result)
}

pub(crate) use snapshot::{
    cleanup as cleanup_snapshots, with_directory as with_snapshot_directory,
};

pub(crate) fn note_sql_error(error: &rusqlite::Error) {
    match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::OperationInterrupted) => budget_exceeded(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
            retry_at(Instant::now() + super::READ_INTERVAL);
        }
        _ => {}
    }
}

pub(crate) fn model_error(error: ReadError) -> tokencup_model::ModelError {
    if let ReadError::Sqlite(error) = &error {
        note_sql_error(error);
    }
    tokencup_model::ModelError::Storage(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpointed_wal_waits_until_stable_without_creating_sidecars() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("checkpointed.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE fixture (id INTEGER);")
            .unwrap();
        let wal = sidecar(&path, "-wal");
        let shm = sidecar(&path, "-shm");
        assert!(!wal.exists() && !shm.exists());
        let interrupt = AntigravityInterrupt::default();
        assert!(matches!(
            open(&path, Some(&interrupt)),
            Err(ReadError::Deferred)
        ));
        assert!(!wal.exists() && !shm.exists());
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - CLOSED_QUIET - Duration::from_secs(5))
            .unwrap();
        assert!(open(&path, Some(&interrupt)).is_ok());
        assert!(!wal.exists() && !shm.exists());
    }

    #[test]
    fn closed_wal_database_is_read_in_place_once_quiet() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("closed.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "PRAGMA journal_mode=WAL; CREATE TABLE fixture (id INTEGER); INSERT INTO fixture VALUES(7);",
            )
            .unwrap();
        let (wal, shm) = (sidecar(&path, "-wal"), sidecar(&path, "-shm"));
        assert!(!wal.exists() && !shm.exists());
        let age = |seconds| {
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(seconds))
                .unwrap();
        };
        let interrupt = AntigravityInterrupt::default();
        let mut reads = AntigravityReads::default();
        let snapshots = tmp.path().join("snapshots");
        let control = ReadControl::default();
        let read_id = |reads: &mut AntigravityReads| {
            control.run(|| {
                with_snapshot_directory(&snapshots, || {
                    read(&path, &interrupt, reads, |db, _| {
                        Ok(db.query_row("SELECT id FROM fixture", [], |row| row.get::<_, i64>(0))?)
                    })
                })
            })
        };

        // Just closed by its writer: wait for the quiet period, with a retry scheduled.
        let (fresh, outcome) = read_id(&mut reads);
        assert!(matches!(fresh, Err(ReadError::Deferred)));
        assert!(outcome
            .retry_at
            .is_some_and(|at| at <= Instant::now() + CLOSED_QUIET));

        age(5);
        assert_eq!(read_id(&mut reads).0.unwrap(), 7);

        // A writer that opens the file during the read invalidates it.
        let mut writer = None;
        let (changed, outcome) = control.run(|| {
            read(&path, &interrupt, &mut reads, |db, _| {
                let id: i64 = db.query_row("SELECT id FROM fixture", [], |row| row.get(0))?;
                let open = Connection::open(&path).unwrap();
                open.execute_batch("UPDATE fixture SET id=8").unwrap();
                writer = Some(open);
                Ok(id)
            })
        });
        assert!(matches!(changed, Err(ReadError::Deferred)));
        assert!(outcome.retry_at.is_some());
        drop(writer);
        age(5);
        assert_eq!(read_id(&mut reads).0.unwrap(), 8);
        // Read in place: no copy, and nothing is created next to the source.
        assert!(!wal.exists() && !shm.exists());
        assert!(!snapshots.exists());
    }

    /// Every file in a folder with its bytes.
    fn folder_bytes(folder: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        fs::read_dir(folder)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    fs::read(entry.path()).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn opening_another_apps_database_never_changes_its_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("app");
        fs::create_dir(&folder).unwrap();
        let path = folder.join("app.db");
        let id = |db: &Connection| {
            db.query_row("SELECT count(*) FROM fixture", [], |row| {
                row.get::<_, i64>(0)
            })
        };

        // The app has it open in another process: WAL with both sidecars and rows that are
        // only in the WAL. (A writer in this process would share its `-shm` with the read.)
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE fixture (id INTEGER); INSERT INTO fixture VALUES (1), (2);",
            )
            .unwrap();
        let open_folder = tmp.path().join("open");
        fs::create_dir(&open_folder).unwrap();
        for (name, bytes) in folder_bytes(&folder) {
            fs::write(open_folder.join(name), bytes).unwrap();
        }
        let open_path = open_folder.join("app.db");
        assert!(sidecar(&open_path, "-wal").exists() && sidecar(&open_path, "-shm").exists());
        let before = folder_bytes(&open_folder);
        let read = open(&open_path, None).and_then(|db| Ok(id(&db)?));
        assert!(read.is_err() || read.is_ok_and(|count| count == 2));
        assert_eq!(folder_bytes(&open_folder), before);

        // The app closed it: no sidecars, read in place once quiet.
        drop(writer);
        assert!(!sidecar(&path, "-wal").exists() && !sidecar(&path, "-shm").exists());
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - CLOSED_QUIET - Duration::from_secs(5))
            .unwrap();
        let before = folder_bytes(&folder);
        assert_eq!(id(&open(&path, None).unwrap()).unwrap(), 2);
        assert_eq!(folder_bytes(&folder), before);

        // The app removed its sidecars between the check and the open: SQLite's default VFS
        // would create an empty `-wal`. The read fails instead, and nothing is created.
        let raced = connect(&path, false).and_then(|db| Ok(id(&db)?));
        assert!(raced.is_err() || raced.is_ok_and(|count| count == 2));
        assert_eq!(folder_bytes(&folder), before);
    }

    #[cfg(unix)]
    #[test]
    fn databases_open_below_linked_folders_but_not_through_a_linked_file() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let alias = tmp.path().join("alias");
        fs::create_dir(&home).unwrap();
        symlink(&home, &alias).unwrap();
        let writer = Connection::open(home.join("live.db")).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE fixture(id INTEGER); INSERT INTO fixture VALUES(7);")
            .unwrap();
        Connection::open(home.join("rollback.db"))
            .unwrap()
            .execute_batch("CREATE TABLE fixture(id INTEGER); INSERT INTO fixture VALUES(7);")
            .unwrap();
        let id = |db: &Connection| {
            db.query_row("SELECT id FROM fixture", [], |row| row.get::<_, i64>(0))
        };
        for name in ["live.db", "rollback.db"] {
            let path = alias.join(name);
            assert_eq!(id(&open(&path, None).unwrap()).unwrap(), 7);
            // The rollback copy also goes through a linked snapshot folder.
            let value = with_snapshot_directory(&alias.join("snapshots"), || {
                read(
                    &path,
                    &AntigravityInterrupt::default(),
                    &mut AntigravityReads::default(),
                    |db, _| Ok(id(db)?),
                )
            });
            assert_eq!(value.unwrap(), 7);
        }
        symlink(home.join("rollback.db"), home.join("linked.db")).unwrap();
        assert!(open(&home.join("linked.db"), None).is_err());
    }

    #[test]
    fn progress_handler_aborts_a_long_query() {
        let mut db = Connection::open_in_memory().unwrap();
        ReadLimit::new(Duration::from_millis(100))
            .install(&mut db)
            .unwrap();
        let result = db.query_row(
            "WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<1000000000)
             SELECT sum(x) FROM n",
            [],
            |row| row.get::<_, i64>(0),
        );
        assert!(matches!(
            result,
            Err(error)
                if error.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted)
        ));
    }

    #[test]
    fn watchdog_cancels_an_open_read_between_statements() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("interrupt.db");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE fixture (id INTEGER);")
            .unwrap();
        let interrupt = AntigravityInterrupt::default();
        let mut reads = AntigravityReads::default();
        let result = read(&path, &interrupt, &mut reads, |_, _| {
            let watchdog = interrupt.clone();
            std::thread::spawn(move || watchdog.interrupt())
                .join()
                .unwrap();
            Ok(())
        });
        assert!(matches!(result, Err(ReadError::Interrupted)));
        assert!(interrupt.active_handle().is_none());
        assert!(read(&path, &interrupt, &mut reads, |_, _| Ok(())).is_ok());
    }

    #[test]
    fn wal_without_a_source_shm_defers_without_copying() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("active.db");
        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE fixture(id INTEGER); INSERT INTO fixture VALUES(7);").unwrap();
        let copy = tmp.path().join("copy.db");
        fs::copy(&path, &copy).unwrap();
        fs::copy(sidecar(&path, "-wal"), sidecar(&copy, "-wal")).unwrap();
        let snapshots = tmp.path().join("snapshots");
        with_snapshot_directory(&snapshots, || {
            assert!(matches!(
                read(
                    &copy,
                    &AntigravityInterrupt::default(),
                    &mut AntigravityReads::default(),
                    |_, _| -> Result<(), ReadError> { panic!("missing index") }
                ),
                Err(ReadError::Deferred)
            ));
        });
        assert!(!sidecar(&copy, "-shm").exists());
        assert!(!snapshots.exists());
    }

    #[test]
    fn source_can_write_and_rename_while_private_snapshot_is_open() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("source.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE fixture(id INTEGER); INSERT INTO fixture VALUES(7);")
            .unwrap();
        with_snapshot_directory(tmp.path(), || {
            read(
                &path,
                &AntigravityInterrupt::default(),
                &mut AntigravityReads::default(),
                |db, _| {
                    db.execute_batch("BEGIN")?;
                    let original = |db: &Connection| {
                        db.query_row("SELECT id FROM fixture", [], |row| row.get::<_, i64>(0))
                    };
                    assert_eq!(original(db)?, 7);
                    let writer = Connection::open(&path).unwrap();
                    writer.busy_timeout(Duration::ZERO).unwrap();
                    writer
                        .execute_batch("BEGIN EXCLUSIVE; UPDATE fixture SET id=8; COMMIT;")
                        .unwrap();
                    drop(writer);
                    fs::rename(&path, tmp.path().join("moved.db")).unwrap();
                    assert_eq!(original(db)?, 7);
                    Ok(())
                },
            )
        })
        .unwrap();
    }

    #[test]
    fn oversized_wal_read_waits_for_reconciliation_after_a_timeout() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("large.db");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("CREATE TABLE fixture (id INTEGER); INSERT INTO fixture VALUES(7);")
            .unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(snapshot::MAX_BYTES + 4096)
            .unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; UPDATE fixture SET id=9;")
            .unwrap();
        let interrupt = AntigravityInterrupt::default();
        let mut reads = AntigravityReads::default();
        let snapshots = tmp.path().join("snapshots");
        with_snapshot_directory(&snapshots, || {
            let slow = |db: &mut Connection, _: &ReadLimit| {
                Ok(db.query_row(
                    "WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<1000000000) SELECT sum(x) FROM n",
                    [], |row| row.get::<_, i64>(0),
                )?)
            };
            assert!(matches!(
                read(&path, &interrupt, &mut reads, slow),
                Err(ReadError::Deferred)
            ));
            assert!(matches!(
                read(
                    &path,
                    &interrupt,
                    &mut reads,
                    |_, _| -> Result<(), ReadError> { panic!("outside reconciliation") }
                ),
                Err(ReadError::Deferred)
            ));
            reads
                .pending
                .insert(path.clone(), Retry::Reconcile(Instant::now()));
            let value = read(&path, &interrupt, &mut reads, |db, _| {
                Ok(db.query_row("SELECT id FROM fixture", [], |row| row.get::<_, i64>(0))?)
            })
            .unwrap();
            assert_eq!(value, 9);
        });
        assert!(!snapshots.exists());
    }

    #[test]
    fn second_rollback_snapshot_defers() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("rollback.db");
        Connection::open(&path)
            .unwrap()
            .execute("CREATE TABLE fixture (id INTEGER)", [])
            .unwrap();
        let mut reads = AntigravityReads::default();
        let interrupt = AntigravityInterrupt::default();
        let snapshots = tmp.path().join("snapshots");
        with_snapshot_directory(&snapshots, || {
            read(&path, &interrupt, &mut reads, |_, _| Ok(()))
        })
        .unwrap();
        assert!(snapshots.exists());
        assert!(matches!(
            read(
                &path,
                &interrupt,
                &mut reads,
                |_, _| -> Result<(), ReadError> { panic!("per-file cap") }
            ),
            Err(ReadError::Deferred)
        ));
    }

    #[test]
    fn wal_commit_during_query_defers_without_blocking_the_writer() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("active.db");
        let writer = Connection::open(&path).unwrap();
        writer.busy_timeout(Duration::ZERO).unwrap();
        writer.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE fixture (id INTEGER); INSERT INTO fixture VALUES(7);").unwrap();
        let mut reads = AntigravityReads::default();
        let interrupt = AntigravityInterrupt::default();
        let read_id = |db: &Connection| {
            db.query_row("SELECT id FROM fixture", [], |row| row.get::<_, i64>(0))
        };
        let changed = read(&path, &interrupt, &mut reads, |db, _| {
            let tx = db.transaction()?;
            assert_eq!(read_id(&tx)?, 7);
            writer
                .execute_batch("BEGIN IMMEDIATE; UPDATE fixture SET id=9; COMMIT;")
                .unwrap();
            assert_eq!(read_id(&tx)?, 7);
            Ok(())
        });
        assert!(matches!(changed, Err(ReadError::Deferred)));
        let current = read(&path, &interrupt, &mut reads, |db, _| Ok(read_id(db)?)).unwrap();
        assert_eq!(current, 9);
    }

    #[test]
    fn over_budget_wal_read_uses_a_private_snapshot_on_retry() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("active.db");
        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE fixture (id INTEGER); INSERT INTO fixture VALUES(7);").unwrap();
        let mut reads = AntigravityReads::default();
        let interrupt = AntigravityInterrupt::default();
        let snapshots = tmp.path().join("snapshots");
        with_snapshot_directory(&snapshots, || {
            let result = read(&path, &interrupt, &mut reads, |_, limit| {
                std::thread::sleep(WAL_BUDGET);
                limit.check()
            });
            assert!(matches!(result, Err(ReadError::Interrupted)));
            assert!(!snapshots.exists());
            let value = read(&path, &interrupt, &mut reads, |db, _| {
                Ok(db.query_row("SELECT id FROM fixture", [], |row| row.get::<_, i64>(0))?)
            })
            .unwrap();
            assert_eq!(value, 7);
            assert_eq!(fs::read_dir(&snapshots).unwrap().count(), 0);
        });
    }
}
