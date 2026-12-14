use std::fs;
use std::io;
use std::path::{absolute, Path, PathBuf};

use serde::Deserialize;
use tokencup_model::SessionActivity;

const MAX_FILE_BYTES: u64 = 16 * 1024;

pub fn claude_sessions_dir() -> Option<PathBuf> {
    let config = crate::common::dir_from_env_or_home("CLAUDE_CONFIG_DIR", ".claude")?;
    Some(absolute(config).ok()?.join("sessions"))
}

pub fn claude_settings_use_1m() -> bool {
    crate::common::dir_from_env_or_home("CLAUDE_CONFIG_DIR", ".claude")
        .and_then(|root| settings_use_1m(&root.join("settings.json")))
        .unwrap_or_default()
}

fn settings_use_1m(path: &Path) -> Option<bool> {
    #[derive(Deserialize)]
    struct Settings {
        model: Option<String>,
    }

    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let bytes = crate::common::read_document(path, crate::common::SMALL_FILE_BYTES).ok()?;
    let settings: Settings = serde_json::from_slice(&bytes).ok()?;
    settings.model.as_deref().map(model_uses_1m)
}

pub(super) fn model_uses_1m(model: &str) -> bool {
    model.contains("[1m]") || model.contains("[1M]")
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSessionFile {
    pub pid: u32,
    #[serde(deserialize_with = "process_start")]
    pub proc_start: String,
    pub session_id: String,
    status: Option<String>,
    status_updated_at: Option<i64>,
    name: Option<String>,
    updated_at: Option<i64>,
}

impl ClaudeSessionFile {
    pub fn pid_for_path(path: &Path) -> Option<u32> {
        if path.extension()? != "json" {
            return None;
        }
        let name = path.file_stem()?.to_str()?;
        let pid = name.parse::<u32>().ok()?;
        (pid > 0 && pid.to_string() == name).then_some(pid)
    }

    /// Deserialize only the documented session fields. Serde skips all others.
    pub fn read(path: &Path) -> io::Result<Option<Self>> {
        let Some(pid) = Self::pid_for_path(path) else {
            return Ok(None);
        };
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
            return Ok(None);
        }
        let bytes = crate::common::read_document(path, MAX_FILE_BYTES)?;
        let session: Option<Self> = serde_json::from_slice(&bytes).ok();
        Ok(session.filter(|file| {
            file.pid == pid && !file.proc_start.is_empty() && !file.session_id.is_empty()
        }))
    }

    pub fn activity(&self) -> Option<SessionActivity> {
        let status = self.status.as_deref()?;
        match status {
            "busy" => Some(SessionActivity::Running),
            "idle" => Some(SessionActivity::WaitingInput),
            status if status.starts_with("wait") || status.contains("approval") => {
                Some(SessionActivity::WaitingApproval)
            }
            _ => None,
        }
    }

    pub fn since_ms(&self) -> Option<i64> {
        valid_time(self.status_updated_at).or_else(|| valid_time(self.updated_at))
    }

    pub fn updated_ms(&self) -> Option<i64> {
        valid_time(self.updated_at).max(valid_time(self.status_updated_at))
    }

    pub fn name(&self) -> Option<String> {
        self.name.as_deref().and_then(crate::claude::prompt_title)
    }
}

fn process_start<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stamp {
        Text(String),
        Number(u64),
    }

    Ok(match Stamp::deserialize(deserializer)? {
        Stamp::Text(text) => text,
        Stamp::Number(number) => number.to_string(),
    })
}

fn valid_time(value: Option<i64>) -> Option<i64> {
    value.filter(|&number| number > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_settings_only_use_the_model_field() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        assert_eq!(settings_use_1m(&path), None);
        for (contents, expected) in [
            (r#"{"model":"sonnet[1M]"}"#, Some(true)),
            (r#"{"model":"sonnet","notes":"[1m]"}"#, Some(false)),
            (r#"{"notes":"[1m]"}"#, None),
            (r#"{"model":17}"#, None),
        ] {
            fs::write(&path, contents).unwrap();
            assert_eq!(settings_use_1m(&path), expected);
        }
    }
}
