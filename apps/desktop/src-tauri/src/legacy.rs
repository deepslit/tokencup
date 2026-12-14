use std::{io, path::Path};

// Check the actual file, since another instance can use a different override.
// Denying write sharing fails if SQLite already has a writable handle.
#[cfg(windows)]
pub(super) fn available(db: &Path) -> io::Result<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    match std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(db)
    {
        Ok(_) => Ok(true),
        Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => Ok(false),
        Err(error) => Err(error),
    }
}

// A live SQLite WAL connection holds a POSIX shared lock on the database.
// Query conflicts without taking a lock or writing to the database.
#[cfg(unix)]
pub(super) fn available(db: &Path) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    let file = std::fs::File::open(db)?;
    // SAFETY: flock is a plain C record. Zero start/length means the whole file.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as _;
    lock.l_whence = libc::SEEK_SET as _;
    // SAFETY: file and the writable flock outlive this synchronous query.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut lock) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(lock.l_type == libc::F_UNLCK as libc::c_short)
}

pub(super) fn remove_autostart() -> Result<(), Box<dyn std::error::Error>> {
    let old = auto_launch::AutoLaunchBuilder::new()
        .set_app_name("ccpulse")
        .set_app_path(&std::env::current_exe()?.to_string_lossy())
        .build()?;
    // auto-launch's is_enabled also checks Task Manager on Windows. A
    // disabled Run entry still exists and must be removed on upgrade.
    #[cfg(windows)]
    let present = {
        use windows_registry::{CURRENT_USER, LOCAL_MACHINE};
        [CURRENT_USER, LOCAL_MACHINE].into_iter().any(|root| {
            root.open(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run")
                .and_then(|key| key.get_string("ccpulse"))
                .is_ok()
        })
    };
    #[cfg(not(windows))]
    let present = old.is_enabled()?;
    if present {
        old.disable()?;
    }
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
fn live_writer_blocks_only_its_own_database() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("ccpulse.db");
    let other = temp.path().join("other.db");
    let writer = tokencup_store::Store::open(&db).unwrap();
    std::fs::write(&other, []).unwrap();
    assert!(!available(&db).unwrap());
    assert!(available(&other).unwrap());
    drop(writer);
    assert!(available(&db).unwrap());
}
