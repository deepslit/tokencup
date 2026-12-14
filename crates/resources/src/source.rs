use std::ffi::{OsStr, OsString};
use std::time::Duration;

use sysinfo::{CpuRefreshKind, Pid, System};

#[cfg(any(test, target_os = "linux", target_os = "android"))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[derive(Clone, Copy)]
pub(crate) struct Process {
    pub pid: Pid,
    pub parent: Option<Pid>,
    pub started: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct Counters {
    pub started: u64,
    pub instance: u64,
    pub cpu_time: Duration,
    pub memory_bytes: u64,
}

pub(crate) trait Source {
    fn cpu_count(&mut self) -> u32;
    fn discover(&mut self, visit: impl FnMut(Process, &OsStr));
    fn executable(&mut self, process: Process) -> Option<OsString>;
    fn interpreter_stamp(&mut self, process: Process) -> Option<u64> {
        Some(process.started)
    }
    fn interpreter_args(&mut self, process: Process, stamp: u64) -> Vec<OsString>;
    fn measure(&mut self, pids: impl Iterator<Item = Pid>) -> Vec<Option<Counters>>;
}

#[derive(Default)]
pub(crate) struct Platform;

impl Source for Platform {
    fn cpu_count(&mut self) -> u32 {
        let Ok(mut system) = System::new() else {
            return std::thread::available_parallelism().map_or(1, |count| count.get() as u32);
        };
        system.refresh_cpu_list(CpuRefreshKind::nothing());
        system.cpus().len().max(1) as u32
    }

    fn discover(&mut self, visit: impl FnMut(Process, &OsStr)) {
        #[cfg(target_os = "macos")]
        macos::discover(visit);
        #[cfg(not(target_os = "macos"))]
        portable::discover(visit);
    }

    fn executable(&mut self, process: Process) -> Option<OsString> {
        native::executable(process)
    }

    #[cfg(windows)]
    fn interpreter_stamp(&mut self, process: Process) -> Option<u64> {
        windows::interpreter_stamp(process)
    }

    fn interpreter_args(&mut self, process: Process, stamp: u64) -> Vec<OsString> {
        native::interpreter_args(process, stamp)
    }

    fn measure(&mut self, pids: impl Iterator<Item = Pid>) -> Vec<Option<Counters>> {
        native::measure(pids)
    }
}

#[cfg(target_os = "macos")]
use macos as native;
#[cfg(not(any(windows, target_os = "macos")))]
use portable as native;
#[cfg(windows)]
use windows as native;

#[cfg(not(target_os = "macos"))]
mod portable {
    use super::*;
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate};

    pub(super) fn discover(mut visit: impl FnMut(Process, &OsStr)) {
        let Ok(mut system) = System::new() else {
            return;
        };
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().without_tasks(),
        );
        for process in system.processes().values() {
            visit(
                Process {
                    pid: process.pid(),
                    parent: process.parent(),
                    started: process.start_time(),
                },
                process.name(),
            );
        }
    }

    // sysinfo's filtered refresh targets /proc/<pid> directly on Linux. Its
    // Windows and macOS implementations enumerate the process list first.
    #[cfg(not(windows))]
    mod targeted {
        use super::*;
        use sysinfo::UpdateKind;

        fn inspect(pids: &[Pid], kind: ProcessRefreshKind) -> Option<System> {
            let mut system = System::new().ok()?;
            system.refresh_processes_specifics(ProcessesToUpdate::Some(pids), true, kind);
            Some(system)
        }

        pub(crate) fn executable(process: Process) -> Option<OsString> {
            let kind = ProcessRefreshKind::nothing()
                .without_tasks()
                .with_exe(UpdateKind::OnlyIfNotSet);
            let system = inspect(&[process.pid], kind)?;
            let entry = system.process(process.pid)?;
            if entry.start_time() != process.started {
                return None;
            }
            entry.exe().map(|exe| exe.as_os_str().to_owned())
        }

        pub(crate) fn interpreter_args(process: Process, stamp: u64) -> Vec<OsString> {
            let kind = ProcessRefreshKind::nothing()
                .without_tasks()
                .with_cmd(UpdateKind::OnlyIfNotSet);
            let Some(system) = inspect(&[process.pid], kind) else {
                return Vec::new();
            };
            system
                .process(process.pid)
                .filter(|entry| entry.start_time() == stamp)
                .map_or_else(Vec::new, |entry| entry.cmd().to_vec())
        }

        pub(crate) fn measure(pids: impl Iterator<Item = Pid>) -> Vec<Option<Counters>> {
            let pids: Vec<_> = pids.collect();
            let kind = ProcessRefreshKind::nothing().without_tasks().with_cpu();
            let system = inspect(&pids, kind);
            pids.into_iter()
                .map(|pid| {
                    let process = system.as_ref()?.process(pid)?;
                    Some(Counters {
                        started: process.start_time(),
                        instance: process.start_time(),
                        cpu_time: Duration::from_millis(process.accumulated_cpu_time()),
                        // The portable sampler can measure private residency on procfs targets.
                        #[cfg(any(target_os = "linux", target_os = "android"))]
                        memory_bytes: linux::private_memory_bytes(pid).unwrap_or_default(),
                        #[cfg(not(any(target_os = "linux", target_os = "android")))]
                        memory_bytes: 0,
                    })
                })
                .collect()
        }
    }

    #[cfg(not(windows))]
    pub(super) use targeted::*;
}
