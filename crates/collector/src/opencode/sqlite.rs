//! Read-only SQLite access shared by the OpenCode and ZCode collectors.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::time::UNIX_EPOCH;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tokencup_model::{FileCursor, ModelError};

use crate::common::{database, fnv1a64};

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<u64>,
    created: Option<u64>,
    header: u64,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Snapshot {
    db: FileStamp,
    wal: Option<FileStamp>,
    wal_mode: bool,
}

impl Snapshot {
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        let (db, header) = file_stamp::<100>(path)?;
        let wal = match file_stamp::<32>(Path::new(&sidecar(path, "-wal"))) {
            Ok((stamp, _)) => Some(stamp),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let wal_mode = header.starts_with(b"SQLite format 3\0") && header[18] == 2;
        Ok(Self { db, wal, wal_mode })
    }

    pub(crate) fn replaced(&self, prior: &Self) -> bool {
        self.db.created != prior.db.created
    }

    pub(crate) fn cursor(&self, key: String, parser_state: String) -> FileCursor {
        FileCursor {
            key,
            byte_offset: self.db.len,
            mtime_ms: self
                .db
                .modified
                .into_iter()
                .chain(self.wal.as_ref().and_then(|wal| wal.modified))
                .max()
                .map_or(0, |time| (time / 1_000_000) as i64),
            tail_fingerprint: self.db.header,
            parser_state: Some(parser_state),
        }
    }
}

fn sidecar(path: &Path, suffix: &str) -> OsString {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name
}

fn file_stamp<const N: usize>(path: &Path) -> io::Result<(FileStamp, [u8; N])> {
    if path.symlink_metadata()?.is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "symlinked SQLite files are unsupported",
        ));
    }
    let file = File::open(path)?;
    let meta = file.metadata()?;
    let nanos = |time: io::Result<std::time::SystemTime>| {
        let value = time.ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
        u64::try_from(value).ok()
    };
    let mut header = [0; N];
    let read = meta.len().min(N as u64) as usize;
    file.take(read as u64).read_exact(&mut header[..read])?;
    Ok((
        FileStamp {
            len: meta.len(),
            modified: nanos(meta.modified()),
            created: nanos(meta.created()),
            header: fnv1a64(&header[..read]),
        },
        header,
    ))
}

pub(crate) fn columns(connection: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    let mut query = connection.prepare("SELECT name FROM pragma_table_info(?1)")?;
    let rows = query.query_map([table], |row| row.get(0))?;
    rows.collect()
}

pub(crate) fn column_or_null<'a>(columns: &HashSet<String>, column: &'a str) -> &'a str {
    if columns.contains(column) {
        column
    } else {
        "NULL"
    }
}

pub(crate) fn sql_error(error: rusqlite::Error) -> ModelError {
    database::note_sql_error(&error);
    // Type mismatches and SQL failures can include values from the source.
    // Report the SQLite error class without including data from source rows.
    let message = match error.sqlite_error_code() {
        Some(code) => format!("SQLite {code:?}"),
        None => match error {
            rusqlite::Error::InvalidColumnType(_, name, _)
            | rusqlite::Error::InvalidColumnName(name) => {
                format!("unexpected SQLite column {name}")
            }
            _ => "could not read SQLite usage schema".into(),
        },
    };
    ModelError::Storage(message)
}

pub(crate) fn io_error(error: io::Error) -> ModelError {
    ModelError::Io(error.to_string())
}
