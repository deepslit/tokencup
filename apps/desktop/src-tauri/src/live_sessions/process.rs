#[cfg(windows)]
#[path = "process/windows.rs"]
mod platform;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "process/unix.rs"]
mod platform;

#[cfg(all(test, windows))]
pub(super) use platform::own_start;
pub(super) use platform::ProcessWatch;

pub(super) enum ProcessStatus {
    Watching { _watch: ProcessWatch },
    Gone,
    Unavailable,
}

pub(super) fn watch(
    pid: u32,
    start: &str,
    on_exit: impl FnOnce() + Send + 'static,
) -> ProcessStatus {
    platform::watch(pid, start, on_exit)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod platform {
    use super::ProcessStatus;

    pub(in super::super) struct ProcessWatch;

    pub(super) fn watch(_: u32, _: &str, _: impl FnOnce() + Send + 'static) -> ProcessStatus {
        ProcessStatus::Unavailable
    }
}
