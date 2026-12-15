use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(test))]
use std::sync::LazyLock;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{guard, retry_at, sidecar, ReadError, ReadLimit, Revision};

pub(super) const MAX_BYTES: u64 = 64 * 1024 * 1024;
const HOURLY_BYTES: u64 = 256 * 1024 * 1024;
const FILE_INTERVAL: Duration = Duration::from_secs(600);
const HOUR: Duration = Duration::from_secs(3600);
type FileId = (u64, u64);

#[derive(Default)]
struct CopyBudget {
    files: HashMap<FileId, Option<Instant>>,
    completed: VecDeque<(Instant, u64)>,
    charged: u64,
}

impl CopyBudget {
    /// `cap` is the hourly allowance of this caller. A parser replay gets half of it, so new
    /// usage can always copy the database it needs, however much history is replayed.
    fn reserve(&mut self, id: FileId, bytes: u64, now: Instant, cap: u64) -> Result<(), Instant> {
        while let Some((at, bytes)) = self.completed.front().copied() {
            if at + HOUR > now {
                break;
            }
            self.completed.pop_front();
            self.charged -= bytes;
        }
        self.files.retain(|_, due| due.is_none_or(|due| due > now));
        if let Some(due) = self.files.get(&id) {
            return Err(due.unwrap_or(now + FILE_INTERVAL));
        }
        if self.charged + bytes > cap {
            let mut charged = self.charged;
            for &(at, bytes_freed) in &self.completed {
                charged -= bytes_freed;
                if charged + bytes <= cap {
                    return Err(at + HOUR);
                }
            }
            return Err(now + super::super::READ_INTERVAL);
        }
        self.files.insert(id, None);
        self.charged += bytes;
        Ok(())
    }

    fn finish(&mut self, id: FileId, reserved: u64, copied: u64, now: Instant) {
        self.charged -= reserved - copied;
        self.files.insert(id, Some(now + FILE_INTERVAL));
        if copied > 0 {
            self.completed.push_back((now, copied));
        }
    }
}

#[cfg(not(test))]
fn copy_budget() -> &'static Mutex<CopyBudget> {
    static BUDGET: LazyLock<Mutex<CopyBudget>> = LazyLock::new(Mutex::default);
    &BUDGET
}

/// One budget per test: Unix gives the id of a deleted file to the next new file,
/// so parallel tests would hold back each other's copies.
#[cfg(test)]
fn copy_budget() -> &'static Mutex<CopyBudget> {
    thread_local! {
        static BUDGET: &'static Mutex<CopyBudget> = Box::leak(Box::default());
    }
    BUDGET.with(|budget| *budget)
}

struct CopyCharge {
    id: FileId,
    reserved: u64,
    copied: u64,
}

impl CopyCharge {
    fn reserve(id: FileId, bytes: u64) -> Result<Self, ReadError> {
        let mut budget = copy_budget().lock().map_err(|_| ReadError::Deferred)?;
        let cap = if crate::common::is_parser_replay() {
            HOURLY_BYTES / 2
        } else {
            HOURLY_BYTES
        };
        budget
            .reserve(id, bytes, Instant::now(), cap)
            .map_err(|due| {
                retry_at(due);
                ReadError::Deferred
            })?;
        Ok(Self {
            id,
            reserved: bytes,
            copied: 0,
        })
    }
}

impl Drop for CopyCharge {
    fn drop(&mut self) {
        if let Ok(mut budget) = copy_budget().lock() {
            budget.finish(self.id, self.reserved, self.copied, Instant::now());
        }
    }
}

thread_local! {
    static DIRECTORY: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

pub(crate) fn cleanup(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("agy-snapshot-")
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

pub(crate) fn with_directory<T>(directory: &Path, work: impl FnOnce() -> T) -> T {
    struct Restore(Option<PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            DIRECTORY.with(|path| path.replace(self.0.take()));
        }
    }
    let _restore = Restore(DIRECTORY.with(|path| path.replace(Some(directory.to_owned()))));
    work()
}

pub(super) struct Snapshot(PathBuf);

impl Snapshot {
    fn create() -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = DIRECTORY
            .with(|path| path.borrow().clone())
            .or_else(tokencup_paths::override_dir)
            .unwrap_or_else(std::env::temp_dir);
        fs::create_dir_all(&base)?;
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        loop {
            let next = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!("agy-snapshot-{}-{next}", std::process::id()));
            match builder.create(&dir) {
                Ok(()) => return Ok(Self(dir.join("source.db"))),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }

    pub(super) fn copy(
        mut source: Source,
        path: &Path,
        limit: &ReadLimit,
    ) -> Result<Self, ReadError> {
        limit.check()?;
        let bytes = source.bytes();
        if bytes > MAX_BYTES {
            return Err(ReadError::Deferred);
        }
        let stamp = &source.stamp;
        let mut charge = CopyCharge::reserve(stamp.main_id, bytes)?;
        let snapshot = Self::create()?;
        copy_file(
            &mut source.main,
            &stamp.header,
            stamp.main.len,
            snapshot.path(),
            limit,
            &mut charge,
        )?;
        if let Some((wal, _, revision, header)) = &mut source.wal {
            if revision.len != 0 {
                copy_file(
                    wal,
                    header,
                    revision.len,
                    &sidecar(snapshot.path(), "-wal"),
                    limit,
                    &mut charge,
                )?;
            }
        }
        source.verify(path)?;
        limit.check()?;
        Ok(snapshot)
    }
}

type WalFile = (File, FileId, Revision, [u8; 32]);
type ShmStamp = (FileId, [u8; 96]);
type SourcePins = (Option<File>, Option<File>, Option<File>);

struct SourceStamp {
    main: Revision,
    main_id: FileId,
    header: [u8; 100],
    shm: Option<ShmStamp>,
}

pub(super) struct Source {
    main: File,
    wal: Option<WalFile>,
    stamp: SourceStamp,
}

impl Source {
    pub(super) fn open(path: &Path) -> Result<Self, ReadError> {
        let mut main = guard(path)?;
        let header = header::<100>(&mut main)?;
        if !header.starts_with(b"SQLite format 3\0") {
            return Err(io::Error::from(io::ErrorKind::InvalidData).into());
        }
        let main_id = file_id(&main)?;
        let main_revision = Revision::from_metadata(&main.metadata()?)?;
        if main_revision.len < header.len() as u64 {
            return Err(ReadError::Deferred);
        }
        let wal = optional_file(&sidecar(path, "-wal"))?
            .map(|mut file| -> Result<_, ReadError> {
                let id = file_id(&file)?;
                let revision = Revision::from_metadata(&file.metadata()?)?;
                let prefix = match revision.len {
                    0 => [0; 32],
                    1..=31 => return Err(ReadError::Deferred),
                    _ => self::header(&mut file)?,
                };
                Ok((file, id, revision, prefix))
            })
            .transpose()?;
        let shm = if header[18..20] == [2, 2] {
            wal_index_header(&sidecar(path, "-shm"))?
        } else {
            // Windows may delay mtime updates while a writer holds the DB open.
            if wal.is_some() || active_journal(&sidecar(path, "-journal"))? {
                return Err(ReadError::Deferred);
            }
            None
        };
        Ok(Self {
            main,
            wal,
            stamp: SourceStamp {
                main: main_revision,
                main_id,
                header,
                shm,
            },
        })
    }

    pub(super) fn wal_mode(&self) -> bool {
        self.stamp.header[18..20] == [2, 2]
    }

    /// A WAL database without `-wal` and `-shm`: its last connection checkpointed and closed it.
    pub(super) fn closed(&self) -> bool {
        self.wal_mode() && self.wal.is_none() && self.stamp.shm.is_none()
    }

    pub(super) fn modified(&self) -> std::time::SystemTime {
        self.stamp.main.modified
    }

    pub(super) fn bytes(&self) -> u64 {
        self.stamp.main.len.saturating_add(
            self.wal
                .as_ref()
                .map_or(0, |(_, _, revision, _)| revision.len),
        )
    }

    pub(super) fn pin_for_read(&self, path: &Path) -> Result<SourcePins, ReadError> {
        // Match the Windows VFS sharing mode before invoking its retrying open.
        // This also prevents winHandleOpen's OPEN_ALWAYS from recreating a
        // removed SHM between the check and the SQLite open.
        #[cfg(windows)]
        let (main, wal) = (
            Some(pin(path, self.stamp.main_id, false)?),
            self.wal
                .as_ref()
                .map(|(_, id, _, _)| pin(&sidecar(path, "-wal"), *id, false))
                .transpose()?,
        );
        #[cfg(not(windows))]
        let (main, wal) = (None, None);
        let shm = if self.wal_mode() {
            let Some((expected, _)) = self.stamp.shm else {
                return Err(ReadError::Deferred);
            };
            // Check write permission on the existing index. SQLite uses a
            // read-only mapping and cannot initialize or update the index.
            Some(pin(&sidecar(path, "-shm"), expected, true)?)
        } else {
            None
        };
        Ok((main, wal, shm))
    }

    pub(super) fn verify(&self, path: &Path) -> Result<(), ReadError> {
        let current = Self::open(path)?;
        let wal_stamp =
            |wal: &Option<WalFile>| wal.as_ref().map(|(_, id, rev, head)| (*id, *rev, *head));
        if current.stamp.main != self.stamp.main
            || current.stamp.main_id != self.stamp.main_id
            || current.stamp.header != self.stamp.header
            || current.stamp.shm != self.stamp.shm
            || wal_stamp(&current.wal) != wal_stamp(&self.wal)
        {
            return Err(ReadError::Deferred);
        }
        Ok(())
    }
}

fn pin(path: &Path, expected: FileId, writable: bool) -> Result<File, ReadError> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(ReadError::Deferred);
    }
    let mut options = File::options();
    options.read(true).write(writable);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0x1 | 0x2).custom_flags(0x0020_0000);
    }
    let file = options.open(path).map_err(|_| ReadError::Deferred)?;
    if file_id(&file)? != expected || !file.metadata()?.is_file() {
        return Err(ReadError::Deferred);
    }
    Ok(file)
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.path());
        for suffix in ["-wal", "-shm", "-journal"] {
            let _ = fs::remove_file(sidecar(self.path(), suffix));
        }
        if let Some(dir) = self.path().parent() {
            let _ = fs::remove_dir(dir);
        }
    }
}

fn header<const N: usize>(file: &mut File) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn optional_file(path: &Path) -> io::Result<Option<File>> {
    match guard(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
fn file_id(file: &File) -> io::Result<(u64, u64)> {
    use std::os::windows::io::{AsRawHandle, RawHandle};

    #[repr(C)]
    #[derive(Default)]
    struct FileInformation {
        attributes: u32,
        creation: [u32; 2],
        access: [u32; 2],
        write: [u32; 2],
        volume: u32,
        size: [u32; 2],
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(handle: RawHandle, info: *mut FileInformation) -> i32;
    }
    let mut info = FileInformation::default();
    // SAFETY: The handle belongs to the open File and info uses Win32's layout.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        u64::from(info.volume),
        u64::from(info.index_high) << 32 | u64::from(info.index_low),
    ))
}

#[cfg(unix)]
fn file_id(file: &File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(not(any(windows, unix)))]
fn file_id(_: &File) -> io::Result<(u64, u64)> {
    Ok((0, 0)) // The revision and header checks still apply.
}

fn active_journal(path: &Path) -> io::Result<bool> {
    let mut file = match guard(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let mut prefix = [0; 8];
    let _ = file.read(&mut prefix)?;
    Ok(prefix != [0; 8])
}

fn wal_index_header(path: &Path) -> Result<Option<ShmStamp>, ReadError> {
    let file = optional_file(path).map_err(|error| {
        if error.kind() == io::ErrorKind::PermissionDenied {
            ReadError::Deferred
        } else {
            error.into()
        }
    })?;
    let Some(mut file) = file else {
        return Ok(None);
    };
    let header = header::<96>(&mut file)?;
    if header[..48] != header[48..] {
        return Err(ReadError::Deferred);
    }
    Ok(Some((file_id(&file)?, header)))
}

fn copy_file(
    input: &mut File,
    prefix: &[u8],
    len: u64,
    destination: &Path,
    limit: &ReadLimit,
    charge: &mut CopyCharge,
) -> Result<(), ReadError> {
    let mut output = File::create_new(destination)?;
    charge.copied += prefix.len() as u64;
    output.write_all(prefix)?;
    let mut remaining = len - prefix.len() as u64;
    let mut bytes = [0; 128 * 1024];
    while remaining != 0 {
        limit.check()?;
        let size = remaining.min(bytes.len() as u64) as usize;
        input.read_exact(&mut bytes[..size])?;
        // Charge before writing so partial writes also count against the cap.
        charge.copied += size as u64;
        output.write_all(&bytes[..size])?;
        remaining -= size as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hourly_copy_budget_includes_in_flight_and_recent_copies() {
        let mut budget = CopyBudget::default();
        let now = Instant::now();
        for index in 0..4 {
            budget
                .reserve((0, index), MAX_BYTES, now, HOURLY_BYTES)
                .unwrap();
        }
        assert!(budget.reserve((0, 4), 1, now, HOURLY_BYTES).is_err());
        for index in 0..4 {
            budget.finish((0, index), MAX_BYTES, MAX_BYTES, now);
        }
        assert_eq!(
            budget.reserve((0, 0), 1, now, HOURLY_BYTES),
            Err(now + FILE_INTERVAL)
        );
        assert_eq!(
            budget.reserve((0, 4), 1, now + HOUR - Duration::from_secs(1), HOURLY_BYTES),
            Err(now + HOUR)
        );
        assert!(budget.reserve((0, 4), 1, now + HOUR, HOURLY_BYTES).is_ok());
    }

    #[test]
    fn a_replay_leaves_half_of_the_copy_budget_to_new_usage() {
        let mut budget = CopyBudget::default();
        let now = Instant::now();
        for index in 0..2 {
            budget
                .reserve((0, index), MAX_BYTES, now, HOURLY_BYTES / 2)
                .unwrap();
            budget.finish((0, index), MAX_BYTES, MAX_BYTES, now);
        }
        assert!(budget.reserve((0, 2), 1, now, HOURLY_BYTES / 2).is_err());
        for index in 2..4 {
            budget
                .reserve((0, index), MAX_BYTES, now, HOURLY_BYTES)
                .unwrap();
        }
    }

    #[test]
    fn startup_removes_only_snapshot_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let stale = tmp.path().join("agy-snapshot-1-0");
        let other = tmp.path().join("other");
        let file = tmp.path().join("agy-snapshot-file");
        fs::create_dir(&stale).unwrap();
        fs::write(stale.join("source.db"), []).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(&file, []).unwrap();
        cleanup(tmp.path());
        assert!(!stale.exists() && other.is_dir() && file.is_file());
    }
}
