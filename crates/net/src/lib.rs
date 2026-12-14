//! Shared network plumbing for price and quota clients.

use std::process::{Command, Output, Stdio};
use std::time::Duration;

use tokio::io::AsyncReadExt;

pub mod process;
pub mod proxy;

const RESPONSE_BYTES: u64 = 1024 * 1024;

pub fn run_command(command: Command, timeout: Duration) -> Result<Output, &'static str> {
    if tokio::runtime::Handle::try_current().is_err() {
        return run(command, timeout);
    }
    // A thread that is driving async work cannot start a second runtime: it panics.
    std::thread::scope(|scope| scope.spawn(|| run(command, timeout)).join())
        .unwrap_or(Err("Quota subprocess failed"))
}

fn run(mut command: Command, timeout: Duration) -> Result<Output, &'static str> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_also_run_while_the_thread_drives_async_work() {
        let version = || {
            let mut command = Command::new("cargo");
            command.arg("--version");
            run_command(command, Duration::from_secs(30))
        };
        assert!(version().unwrap().status.success());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        assert!(runtime
            .block_on(async { version() })
            .unwrap()
            .status
            .success());
    }
}
