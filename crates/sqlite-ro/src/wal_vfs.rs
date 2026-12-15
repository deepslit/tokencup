use std::ffi::{c_char, c_int};
use std::sync::OnceLock;

use rusqlite::ffi;

/// The VFS name for `Connection::open_with_flags_and_vfs`.
pub const NAME: &str = "tokencup-wal-read";

type Open = unsafe extern "C" fn(
    *mut ffi::sqlite3_vfs,
    ffi::sqlite3_filename,
    *mut ffi::sqlite3_file,
    c_int,
    *mut c_int,
) -> c_int;

static BASE_OPEN: OnceLock<Open> = OnceLock::new();

/// Registers, once per process, a VFS that opens only an existing main database and its
/// existing WAL, both read-only, and refuses deletes. Every other file (journals, temp
/// files) fails to open. SQLite never creates or removes a file through it.
pub fn register() -> rusqlite::Result<()> {
    static RESULT: OnceLock<c_int> = OnceLock::new();
    let code = *RESULT.get_or_init(|| {
        // SAFETY: SQLite initializes the default VFS on lookup. Its callbacks
        // and application data live for the lifetime of the process.
        unsafe {
            let Some(base) = ffi::sqlite3_vfs_find(std::ptr::null()).as_ref() else {
                return ffi::SQLITE_CANTOPEN;
            };
            let Some(open) = base.xOpen else {
                return ffi::SQLITE_CANTOPEN;
            };
            BASE_OPEN.get_or_init(|| open);
            let vfs = Box::new(ffi::sqlite3_vfs {
                pNext: std::ptr::null_mut(),
                zName: c"tokencup-wal-read".as_ptr(),
                xOpen: Some(open_existing),
                xDelete: Some(deny_delete),
                ..*base
            });
            let vfs = Box::into_raw(vfs);
            let result = ffi::sqlite3_vfs_register(vfs, 0);
            if result != ffi::SQLITE_OK {
                drop(Box::from_raw(vfs));
            }
            result
        }
    });
    if code == ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None))
    }
}

unsafe extern "C" fn open_existing(
    vfs: *mut ffi::sqlite3_vfs,
    name: ffi::sqlite3_filename,
    file: *mut ffi::sqlite3_file,
    flags: c_int,
    out: *mut c_int,
) -> c_int {
    // Even for mode=ro SQLite requests READWRITE|CREATE when opening a WAL.
    let allowed = ffi::SQLITE_OPEN_MAIN_DB | ffi::SQLITE_OPEN_WAL;
    let denied = ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE;
    if let Some(open) = BASE_OPEN.get().filter(|_| flags & allowed != 0) {
        // SAFETY: SQLite supplied the arguments and the wrapper retains the
        // default VFS's file size, callbacks and platform data.
        unsafe {
            open(
                vfs,
                name,
                file,
                (flags & !denied) | ffi::SQLITE_OPEN_READONLY,
                out,
            )
        }
    } else {
        // SAFETY: SQLite provides space for a sqlite3_file even on open failure.
        unsafe { (*file).pMethods = std::ptr::null() };
        ffi::SQLITE_CANTOPEN
    }
}

unsafe extern "C" fn deny_delete(_: *mut ffi::sqlite3_vfs, _: *const c_char, _: c_int) -> c_int {
    ffi::SQLITE_READONLY
}
