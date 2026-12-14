use std::io::{self, IsTerminal, Read};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

const INPUT_TIMEOUT: Duration = Duration::from_millis(50);
const MAX_BYTES: u64 = 64 * 1024;

pub(crate) struct Input {
    pub cwd: Option<String>,
}

pub(crate) fn from_stdin() -> Option<Input> {
    if io::stdin().is_terminal() {
        return None;
    }
    // A host may keep its write end open. The process can exit even if the
    // detached reader is still waiting for the next byte.
    let start = Instant::now();
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .spawn(move || {
            let _ = sender.send(read(io::stdin().lock()));
        })
        .ok()?;
    receiver
        .recv_timeout(INPUT_TIMEOUT.saturating_sub(start.elapsed()))
        .ok()?
}

pub(crate) fn read(reader: impl Read) -> Option<Input> {
    let mut reader = reader.take(MAX_BYTES);
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let length = reader.read(&mut chunk).ok()?;
        if length == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..length]);
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) => return recognize(&value),
            Err(error) if error.is_eof() => continue,
            Err(_) => return None,
        }
    }
}

fn recognize(value: &Value) -> Option<Input> {
    let cwd = [&value["workspace"]["current_dir"], &value["cwd"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|cwd| !cwd.trim().is_empty())
        .map(str::to_owned);
    (cwd.is_some() || (value["session_id"].is_string() && value["model"].is_object()))
        .then_some(Input { cwd })
}
