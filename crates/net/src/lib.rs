//! Shared network plumbing for price and quota clients.

use std::process::{Command, Output, Stdio};
use std::time::Duration;

use tokio::io::AsyncReadExt;

pub mod process;
pub mod proxy;

const RESPONSE_BYTES: u64 = 1024 * 1024;

pub fn run_command(mut command: Command, timeout: Duration) -> Result<Output, &'static str> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    process::configure(&mut command);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "Could not initialize quota subprocess")?;
    runtime.block_on(async {
        let mut child = tokio::process::Command::from(command)
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "Could not launch quota subprocess")?;
        let tree = match process::Tree::attach(&mut child) {
            Ok(tree) => tree,
            Err(error) => {
                let _ = child.kill().await;
                return Err(error);
            }
        };
        let read = async {
            let mut stdout = Vec::new();
            child
                .stdout
                .take()
                .ok_or("Quota subprocess output unavailable")?
                .take(RESPONSE_BYTES + 1)
                .read_to_end(&mut stdout)
                .await
                .map_err(|_| "Could not read quota subprocess output")?;
            if stdout.len() as u64 > RESPONSE_BYTES {
                return Err("Quota subprocess output too large");
            }
            let status = child
                .wait()
                .await
                .map_err(|_| "Could not wait for quota subprocess")?;
            Ok(Output {
                status,
                stdout,
                stderr: Vec::new(),
            })
        };
        match tokio::time::timeout(timeout, read).await {
            Ok(Ok(output)) => Ok(output),
            result => {
                tree.stop();
                let _ = child.kill().await;
                result.unwrap_or(Err("Quota subprocess timed out"))
            }
        }
    })
}
