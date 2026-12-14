use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::core::HRESULT;
use windows::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Threading::{
    CloseThreadpoolWait, CreateThreadpoolWait, GetProcessTimes, OpenProcess, SetThreadpoolWait,
    WaitForSingleObject, WaitForThreadpoolWaitCallbacks, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PTP_CALLBACK_INSTANCE, PTP_WAIT,
};

use super::ProcessStatus;

type OnExit = Box<dyn FnOnce() + Send>;

pub(in super::super) struct ProcessWatch {
    wait: PTP_WAIT,
    context: *mut Option<OnExit>,
    _process: OwnedHandle,
}

impl Drop for ProcessWatch {
    fn drop(&mut self) {
        // The disarmed wait can no longer queue callbacks. Drain a callback
        // already running before freeing its context or closing the process.
        unsafe {
            SetThreadpoolWait(self.wait, None, None);
            WaitForThreadpoolWaitCallbacks(self.wait, true);
            CloseThreadpoolWait(self.wait);
            drop(Box::from_raw(self.context));
        }
    }
}

unsafe extern "system" fn process_exited(
    _: PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    _: PTP_WAIT,
    _: u32,
) {
    // A threadpool wait fires once per registration. Drop waits for this
    // callback before reclaiming the sole owner of the context.
    if let Some(on_exit) = unsafe { &mut *context.cast::<Option<OnExit>>() }.take() {
        on_exit();
    }
}

pub(super) fn watch(
    pid: u32,
    start: &str,
    on_exit: impl FnOnce() + Send + 'static,
) -> ProcessStatus {
    let Ok(start) = start.parse::<u64>() else {
        return ProcessStatus::Unavailable;
    };
    // The handle can query creation time and observe exit. It cannot modify,
    // suspend, debug, signal or terminate the process.
    let process = match unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )
    } {
        Ok(handle) => unsafe { OwnedHandle::from_raw_handle(handle.0) },
        // ERROR_INVALID_PARAMETER is returned for a nonexistent PID.
        Err(error) if error.code() == HRESULT::from_win32(ERROR_INVALID_PARAMETER.0) => {
            return ProcessStatus::Gone;
        }
        Err(_) => return ProcessStatus::Unavailable,
    };
    let handle = HANDLE(process.as_raw_handle());
    let Some(created) = creation_stamp(handle) else {
        return ProcessStatus::Unavailable;
    };
    if created != start {
        return ProcessStatus::Gone;
    }
    match unsafe { WaitForSingleObject(handle, 0) } {
        WAIT_TIMEOUT => {}
        WAIT_OBJECT_0 => return ProcessStatus::Gone,
        _ => return ProcessStatus::Unavailable,
    }

    let context = Box::into_raw(Box::new(Some(Box::new(on_exit) as OnExit)));
    let wait =
        match unsafe { CreateThreadpoolWait(Some(process_exited), Some(context.cast()), None) } {
            Ok(wait) => wait,
            Err(_) => {
                unsafe { drop(Box::from_raw(context)) };
                return ProcessStatus::Unavailable;
            }
        };
    // The process may exit after the zero-time check. The wait also fires
    // when registered against an already exited process.
    unsafe { SetThreadpoolWait(wait, Some(handle), None) };
    ProcessStatus::Watching {
        _watch: ProcessWatch {
            wait,
            context,
            _process: process,
        },
    }
}

fn creation_stamp(handle: HANDLE) -> Option<u64> {
    let mut created = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe { GetProcessTimes(handle, &mut created, &mut exit, &mut kernel, &mut user) }.ok()?;
    Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

#[cfg(test)]
pub(in super::super) fn own_start() -> String {
    use windows::Win32::System::Threading::GetCurrentProcess;

    creation_stamp(unsafe { GetCurrentProcess() })
        .unwrap()
        .to_string()
}
