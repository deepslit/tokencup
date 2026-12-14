use std::ffi::{OsStr, OsString};
use std::path::Path;

/// `PATH` for finding and running a harness's own program. Apps opened from the macOS
/// Finder or a Linux desktop menu do not get the shell's `PATH`, so add the folders the
/// Claude Code and Antigravity installers, Homebrew, npm and Bun use.
pub fn search_path() -> Option<OsString> {
    let path = std::env::var_os("PATH");
    if cfg!(unix) {
        let home = std::env::var_os("HOME").filter(|home| !home.is_empty());
        with_user_folders(path.as_deref(), home.as_deref().map(Path::new))
    } else {
        path
    }
}

fn with_user_folders(path: Option<&OsStr>, home: Option<&Path>) -> Option<OsString> {
    const HOME: [&str; 4] = [".local/bin", ".claude/local", ".npm-global/bin", ".bun/bin"];
    const SYSTEM: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];
    // The user's own order wins. Added folders only serve programs it does not have.
    let mut folders: Vec<_> = path.into_iter().flat_map(std::env::split_paths).collect();
    let extra = HOME
        .iter()
        .filter_map(|folder| Some(home?.join(folder)))
        .chain(SYSTEM.map(Into::into));
    for folder in extra {
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    std::env::join_paths(folders).ok()
}

#[test]
fn search_path_keeps_the_users_order_and_adds_missing_install_folders() {
    let home = Path::new("home");
    let joined = |folders: &[&str]| std::env::join_paths(folders).unwrap();
    let finder = joined(&["/usr/bin", "/bin"]);
    let path = with_user_folders(Some(&finder), Some(home)).unwrap();
    let folders: Vec<_> = std::env::split_paths(&path).collect();
    assert_eq!(folders[..2], [Path::new("/usr/bin"), Path::new("/bin")]);
    assert!(folders.contains(&home.join(".local/bin")));
    assert!(folders.contains(&"/opt/homebrew/bin".into()));
    // A folder the user already has keeps its place and is not repeated.
    let shell = joined(&["/usr/local/bin", "/usr/bin"]);
    let path = with_user_folders(Some(&shell), None).unwrap();
    assert_eq!(
        path,
        joined(&["/usr/local/bin", "/usr/bin", "/opt/homebrew/bin"])
    );
    assert!(with_user_folders(None, Some(home)).is_some());
}

#[cfg(unix)]
mod platform {
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    unsafe extern "C" {
        fn getpriority(which: i32, who: u32) -> i32;
        fn setpriority(which: i32, who: u32, priority: i32) -> i32;
        fn kill(pid: i32, signal: i32) -> i32;
    }

    pub fn configure(command: &mut Command) {
        command.process_group(0);
        // SAFETY: the pre-exec callback calls only process-local system calls.
        unsafe {
            command.pre_exec(|| {
                if setpriority(0, 0, getpriority(0, 0).max(10)) == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
    }

    pub struct Tree(i32);

    impl Tree {
        pub fn attach(child: &mut tokio::process::Child) -> Result<Self, &'static str> {
            let id = child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .ok_or("CLI process unavailable")?;
            Ok(Self(id))
        }

        pub fn stop(&self) {
            // SAFETY: a negative PID addresses the dedicated process group.
            unsafe { kill(-self.0, 9) };
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> RawHandle;
        fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
        fn TerminateJobObject(job: RawHandle, exit_code: u32) -> i32;
    }

    pub fn configure(command: &mut Command) {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }

    pub struct Tree(OwnedHandle);

    impl Tree {
        pub fn attach(child: &mut tokio::process::Child) -> Result<Self, &'static str> {
            // SAFETY: null arguments request an unnamed job with default security.
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if job.is_null() {
                return Err("CLI process isolation unavailable");
            }
            // SAFETY: the non-null job handle is owned by this call.
            let job = unsafe { OwnedHandle::from_raw_handle(job) };
            let handle = child.raw_handle().ok_or("CLI process unavailable")?;
            // SAFETY: both handles stay live across the call.
            if unsafe { AssignProcessToJobObject(job.as_raw_handle(), handle) } == 0
                && !matches!(child.try_wait(), Ok(Some(_)))
            {
                return Err("CLI process isolation unavailable");
            }
            Ok(Self(job))
        }

        pub fn stop(&self) {
            // SAFETY: the job handle is live and only owns this subprocess's process tree.
            unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

pub use platform::{configure, Tree};
