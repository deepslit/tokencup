use std::os::windows::ffi::OsStringExt;
use std::ptr::null_mut;

use ::windows::core::{PCWSTR, PWSTR};
use ::windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
use ::windows::Win32::Foundation::{
    CloseHandle, LocalFree, FILETIME, HANDLE, HLOCAL, STILL_ACTIVE, UNICODE_STRING,
};
use ::windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX, PROCESS_MEMORY_COUNTERS_EX2,
};
use ::windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use ::windows::Win32::UI::Shell::CommandLineToArgvW;

use super::*;

const TICKS_PER_SECOND: u64 = 10_000_000;
const WINDOWS_TO_UNIX_SECONDS: u64 = 11_644_473_600;

struct ProcessHandle(HANDLE);

impl ProcessHandle {
    fn open(pid: Pid) -> Option<Self> {
        // SAFETY: Only query access is requested; this handle is closed by Drop.
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid.as_u32()) }
            .ok()
            .map(Self)
    }

    fn times(&self) -> Option<(u64, Duration)> {
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: The handle is live and all output pointers are initialized FILETIMEs.
        unsafe { GetProcessTimes(self.0, &mut creation, &mut exit, &mut kernel, &mut user) }
            .ok()?;
        let cpu_ticks = filetime(kernel).saturating_add(filetime(user));
        Some((
            filetime(creation),
            Duration::from_nanos(cpu_ticks.saturating_mul(100)),
        ))
    }

    fn memory_counters_ex2(&self) -> Option<PROCESS_MEMORY_COUNTERS_EX2> {
        let mut memory = PROCESS_MEMORY_COUNTERS_EX2 {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            PrivateWorkingSetSize: usize::MAX,
            ..Default::default()
        };
        let size = memory.cb;
        // SAFETY: The live handle and writable EX2 buffer match the supplied size.
        unsafe { GetProcessMemoryInfo(self.0, (&raw mut memory).cast(), size) }.ok()?;
        // A downlevel implementation may write only the prefix it knows about.
        (memory.cb == size && memory.PrivateWorkingSetSize != usize::MAX).then_some(memory)
    }

    fn private_memory_bytes(&self) -> Option<u64> {
        if let Some(memory) = self.memory_counters_ex2() {
            return Some(memory.PrivateWorkingSetSize as u64);
        }

        // Older Windows versions can lack EX2. Use private commit as a fallback.
        // Deriving private residency page by page would add work on every sample.
        let mut memory = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let size = memory.cb;
        // SAFETY: The live handle and writable EX buffer match the supplied size.
        unsafe { GetProcessMemoryInfo(self.0, (&raw mut memory).cast(), size) }.ok()?;
        Some(memory.PrivateUsage as u64)
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: This is the uniquely owned handle returned by OpenProcess.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn filetime(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

fn start_seconds(stamp: u64) -> u64 {
    (stamp / TICKS_PER_SECOND).saturating_sub(WINDOWS_TO_UNIX_SECONDS)
}

pub(super) fn executable(process: Process) -> Option<OsString> {
    let handle = ProcessHandle::open(process.pid)?;
    let (stamp, _) = handle.times()?;
    if start_seconds(stamp) != process.started {
        return None;
    }
    let mut path = [0_u16; 1024];
    let mut len = path.len() as u32;
    // SAFETY: The output buffer holds len UTF-16 code units and the handle stays open.
    unsafe {
        QueryFullProcessImageNameW(
            handle.0,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    Some(OsString::from_wide(path.get(..len as usize)?))
}

pub(super) fn interpreter_stamp(process: Process) -> Option<u64> {
    let (stamp, _) = ProcessHandle::open(process.pid)?.times()?;
    (start_seconds(stamp) == process.started).then_some(stamp)
}

pub(super) fn interpreter_args(process: Process, stamp: u64) -> Vec<OsString> {
    read_args(process.pid, stamp).unwrap_or_default()
}

fn read_args(pid: Pid, expected_stamp: u64) -> Option<Vec<OsString>> {
    let handle = ProcessHandle::open(pid)?;
    let (stamp, _) = handle.times()?;
    if stamp != expected_stamp {
        return None;
    }
    let mut required = 0;
    // SAFETY: The null buffer and zero size request the required buffer length only.
    let _ = unsafe {
        NtQueryInformationProcess(
            handle.0,
            ProcessCommandLineInformation,
            null_mut(),
            0,
            &mut required,
        )
    };
    let size = required as usize;
    if !(size_of::<UNICODE_STRING>()..=128 * 1024).contains(&size) {
        return None;
    }
    // usize storage supplies UNICODE_STRING's alignment and initializes the buffer.
    let mut buffer = vec![0_usize; size.div_ceil(size_of::<usize>())];
    let ptr = buffer.as_mut_ptr();
    // SAFETY: ptr is aligned and has at least `required` bytes available.
    unsafe {
        NtQueryInformationProcess(
            handle.0,
            ProcessCommandLineInformation,
            ptr.cast(),
            required,
            &mut required,
        )
    }
    .ok()
    .ok()?;
    // SAFETY: The successful call initialized the UNICODE_STRING header.
    let header = unsafe { &*ptr.cast::<UNICODE_STRING>() };
    let offset = (header.Buffer.0 as usize).checked_sub(ptr as usize)?;
    let len = usize::from(header.Length);
    if len == 0
        || !len.is_multiple_of(2)
        || !offset.is_multiple_of(2)
        || offset.checked_add(len)? > size
    {
        return None;
    }
    // SAFETY: The UTF-16 range is aligned and was checked against the allocation.
    let units =
        unsafe { std::slice::from_raw_parts(ptr.cast::<u8>().add(offset).cast::<u16>(), len / 2) };
    let mut terminated = units.to_vec();
    terminated.push(0);
    let mut argc = 0;
    // SAFETY: `terminated` is a NUL-terminated UTF-16 buffer.
    let argv = unsafe { CommandLineToArgvW(PCWSTR(terminated.as_ptr()), &mut argc) };
    if argv.is_null() {
        return None;
    }
    // SAFETY: CommandLineToArgvW returned argc string pointers in one allocation.
    let args = unsafe {
        let args = std::slice::from_raw_parts(argv, argc.max(0) as usize)
            .iter()
            .map(|arg| OsString::from_wide(arg.as_wide()))
            .collect();
        let _ = LocalFree(Some(HLOCAL(argv.cast())));
        args
    };
    Some(args)
}

// sysinfo's Windows PID filter still walks a Tool Help process snapshot. Query
// these handles directly so only discovery enumerates the whole machine.
pub(super) fn measure(pids: impl Iterator<Item = Pid>) -> Vec<Option<Counters>> {
    pids.map(|pid| {
        let handle = ProcessHandle::open(pid)?;
        let mut exit_code = 0;
        // SAFETY: The handle stays open and the output pointer is valid.
        unsafe { GetExitCodeProcess(handle.0, &mut exit_code) }.ok()?;
        if exit_code != STILL_ACTIVE.0 as u32 {
            return None;
        }
        let (instance, cpu_time) = handle.times()?;
        Some(Counters {
            started: start_seconds(instance),
            instance,
            cpu_time,
            memory_bytes: handle.private_memory_bytes().unwrap_or_default(),
        })
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_working_set_is_positive_and_at_most_the_working_set() {
        let pid = Pid::from_u32(std::process::id());
        let handle = ProcessHandle::open(pid).unwrap();
        let private = handle.private_memory_bytes().unwrap();
        assert!(private > 0);
        if let Some(memory) = handle.memory_counters_ex2() {
            assert!(private <= memory.WorkingSetSize as u64);
        }
    }

    /// Pass a space-separated list of PIDs from the same Get-Counter capture.
    /// Each result line reports a readable PID followed by its private bytes.
    #[test]
    #[ignore = "read-only comparison against Windows performance counters"]
    fn read_private_memory_for_counter_comparison() -> Result<(), Box<dyn std::error::Error>> {
        let pids = std::env::var("TOKENCUP_B58_PIDS")?
            .split_ascii_whitespace()
            .map(|pid| pid.parse::<u32>().map(Pid::from_u32))
            .collect::<Result<Vec<_>, _>>()?;
        assert!(!pids.is_empty());
        for (pid, row) in pids.iter().zip(measure(pids.iter().copied())) {
            if let Some(row) = row {
                println!("{} {}", pid.as_u32(), row.memory_bytes);
            }
        }
        Ok(())
    }
}
