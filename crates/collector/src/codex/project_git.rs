use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use serde::Deserialize;
use serde_json::value::RawValue;

use super::CodexSource;
use crate::project::{normalize_cwd, normalize_remote, path_key};

const MAX_HEADER_BYTES: u64 = 256 * 1024;

#[derive(Deserialize)]
struct Header<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct SessionMeta {
    #[serde(alias = "thread_id", alias = "threadId")]
    id: String,
    cwd: String,
    git: Option<Git>,
}

#[derive(Deserialize)]
struct Git {
    repository_url: Option<String>,
}

impl CodexSource {
    /// Read a sanitized repository identity from a stored session's rollout
    /// header. The caller supplies the session and cwd the record must match.
    pub fn recorded_project_remote(
        &self,
        source_path: &Path,
        session_id: &str,
        cwd: &str,
    ) -> Option<String> {
        let sessions = self.home.join("sessions");
        let archived = self.home.join("archived_sessions");
        if source_path.extension().is_none_or(|ext| ext != "jsonl")
            || !(source_path.starts_with(&sessions) || source_path.starts_with(&archived))
        {
            return None;
        }
        let home = fs::canonicalize(&self.home).ok()?;
        let cwd = path_key(&normalize_cwd(cwd)?);
        let archived_path = archived.join(source_path.file_name()?);
        [source_path, archived_path.as_path()]
            .iter()
            .find_map(|path| {
                let path = fs::canonicalize(path).ok()?;
                if !(path.starts_with(home.join("sessions"))
                    || path.starts_with(home.join("archived_sessions")))
                    || !path.is_file()
                {
                    return None;
                }
                remote_from_header(File::open(path).ok()?, session_id, &cwd)
            })
    }
}

fn remote_from_header(file: File, session_id: &str, cwd: &str) -> Option<String> {
    let mut reader = BufReader::new(file).take(MAX_HEADER_BYTES);
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).ok()? != 0 {
        if let Ok(header) = serde_json::from_slice::<Header>(&line) {
            if header.kind == "session_meta" {
                let meta = serde_json::from_str::<SessionMeta>(header.payload?.get()).ok()?;
                if meta.id != session_id || path_key(&normalize_cwd(&meta.cwd)?) != cwd {
                    return None;
                }
                return normalize_remote(&meta.git?.repository_url?);
            }
        }
        line.clear();
    }
    None
}
