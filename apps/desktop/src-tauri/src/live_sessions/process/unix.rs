use std::io::{self, PipeWriter};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use super::ProcessStatus;

pub(in super::super) struct ProcessWatch {
    // Dropping the writer wakes the wait via hangup on the reader.
    _cancel: PipeWriter,
}

pub(super) fn watch(
    pid: u32,
    start: &str,
    on_exit: impl FnOnce() + Send + 'static,
) -> ProcessStatus {
    let process = match exit_descriptor(pid).and_then(|process| {
        if same_start(pid, start)? {
            Ok(process)
        } else {
            Err(io::ErrorKind::NotFound.into())
        }
    }) {
        Ok(process) => process,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(3) =>
        {
            return ProcessStatus::Gone;
        }
        Err(_) => return ProcessStatus::Unavailable,
    };
    let Ok((wake, cancel)) = io::pipe() else {
        return ProcessStatus::Unavailable;
    };
    let mut descriptors = [
        PollFd::readable(process.as_raw_fd()),
        PollFd::readable(wake.as_raw_fd()),
    ];
    match wait(&mut descriptors[..1], 0) {
        Ok(false) => {}
        Ok(true) => return ProcessStatus::Gone,
        Err(_) => return ProcessStatus::Unavailable,
    }
    let started = std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(move || {
            if wait(&mut descriptors, -1).unwrap_or(false)
                && descriptors[0].returned != 0
                && descriptors[1].returned == 0
            {
                on_exit();
            }
            drop((process, wake));
        });
    if started.is_err() {
        return ProcessStatus::Unavailable;
    }
    ProcessStatus::Watching {
        _watch: ProcessWatch { _cancel: cancel },
    }
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    returned: i16,
}

impl PollFd {
    fn readable(fd: i32) -> Self {
        Self {
            fd,
            events: 1, // POLLIN
            returned: 0,
        }
    }
}

#[cfg(target_os = "linux")]
type Nfds = std::ffi::c_ulong;
#[cfg(target_os = "macos")]
type Nfds = u32;

unsafe extern "C" {
    fn poll(fds: *mut PollFd, len: Nfds, timeout: i32) -> i32;
}

fn wait(descriptors: &mut [PollFd], timeout: i32) -> io::Result<bool> {
    loop {
        // poll borrows the initialized array for the duration of the call.
        let result = unsafe { poll(descriptors.as_mut_ptr(), descriptors.len() as Nfds, timeout) };
        if result >= 0 {
            return Ok(result > 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(target_os = "linux")]
fn same_start(pid: u32, expected: &str) -> io::Result<bool> {
    let stat = std::fs::read(format!("/proc/{pid}/stat"))?;
    // The command name is parenthesized and can itself contain spaces or
    // parentheses. Start time is field 22, measured in ticks since boot.
    let Some(command_end) = stat.iter().rposition(|&byte| byte == b')') else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let start = stat[command_end + 1..]
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|field| !field.is_empty())
        .nth(19)
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(start == expected.as_bytes())
}

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm"
    )
))]
fn exit_descriptor(pid: u32) -> io::Result<OwnedFd> {
    use std::ffi::{c_int, c_long};

    unsafe extern "C" {
        fn syscall(number: c_long, ...) -> c_long;
    }
    const SYS_PIDFD_OPEN: c_long = 434;
    let pid = c_int::try_from(pid).map_err(|_| io::ErrorKind::InvalidInput)?;
    // pidfd_open returns a newly owned, close-on-exec descriptor, for observing exit.
    let fd = unsafe { syscall(SYS_PIDFD_OPEN, pid, 0 as c_int) };
    owned_descriptor(fd as i32)
}

#[cfg(all(
    target_os = "linux",
    not(any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm"
    ))
))]
fn exit_descriptor(_: u32) -> io::Result<OwnedFd> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "macos")]
fn same_start(pid: u32, expected: &str) -> io::Result<bool> {
    let output = std::process::Command::new("/bin/ps")
        .env("LC_ALL", "C")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output()?;
    if !output.status.success() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let start = std::str::from_utf8(&output.stdout).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(start
        .split_ascii_whitespace()
        .eq(expected.split_ascii_whitespace()))
}

#[cfg(target_os = "macos")]
fn exit_descriptor(pid: u32) -> io::Result<OwnedFd> {
    // Darwin's kevent uses 4-byte packing, including on 64-bit targets.
    #[repr(C, packed(4))]
    struct Kevent {
        ident: usize,
        filter: i16,
        flags: u16,
        fflags: u32,
        data: isize,
        udata: *mut std::ffi::c_void,
    }

    unsafe extern "C" {
        fn kqueue() -> i32;
        fn kevent(
            queue: i32,
            changes: *const Kevent,
            nchanges: i32,
            events: *mut Kevent,
            nevents: i32,
            timeout: *const std::ffi::c_void,
        ) -> i32;
        fn fcntl(fd: i32, command: i32, ...) -> i32;
    }

    let queue = owned_descriptor(unsafe { kqueue() })?;
    let fd = queue.as_raw_fd();
    let change = Kevent {
        ident: pid as usize,
        filter: -5,          // EVFILT_PROC
        flags: 0x0011,       // EV_ADD | EV_ONESHOT
        fflags: 0x8000_0000, // NOTE_EXIT
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // F_SETFD / FD_CLOEXEC, then register a single exit event. No process
    // control is requested. The queue becomes readable when the event arrives.
    if unsafe { fcntl(fd, 2, 1_i32) } < 0
        || unsafe { kevent(fd, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(queue)
}

#[cfg(any(
    target_os = "macos",
    target_arch = "x86_64",
    target_arch = "x86",
    target_arch = "aarch64",
    target_arch = "arm"
))]
fn owned_descriptor(fd: i32) -> io::Result<OwnedFd> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}
