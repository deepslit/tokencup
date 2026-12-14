use std::ffi::{c_int, c_void};
use std::mem::{size_of, MaybeUninit};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::ptr::null_mut;
use std::sync::OnceLock;

use super::*;

pub(super) fn discover(mut visit: impl FnMut(Process, &OsStr)) {
    // sysinfo asks KERN_PROCARGS2 for every new macOS process even with command
    // and environment refresh disabled. libproc provides names and parents alone.
    // SAFETY: A null buffer queries the process count. The second buffer is writable.
    let count = unsafe { libc::proc_listallpids(null_mut(), 0) };
    if count <= 0 {
        return;
    }
    let mut pids = vec![0_i32; count as usize + 32];
    let bytes = c_int::try_from(size_of_val(pids.as_slice())).unwrap_or(c_int::MAX);
    let written = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    let own_pid = std::process::id();
    for pid in pids.into_iter().take(written.max(0) as usize) {
        if pid <= 0 {
            continue;
        }
        let pid = Pid::from_u32(pid as u32);
        let Some(info) = bsd_info(pid) else {
            continue;
        };
        let name = process_name(&info);
        let mut parent = info.pbi_ppid;
        // WKWebView also uses XPC helpers started by launchd. Resolve only WebKit
        // helpers, and adopt one only if macOS says this app is responsible for it.
        if parent == 1
            && name.as_encoded_bytes().starts_with(b"com.apple.WebKit")
            && responsible_pid(pid) == Some(own_pid)
        {
            parent = own_pid;
        }
        visit(
            Process {
                pid,
                parent: (parent != 0).then(|| Pid::from_u32(parent)),
                started: started(&info),
            },
            name,
        );
    }
}

fn process_name(info: &libc::proc_bsdinfo) -> &OsStr {
    fn bytes(field: &[libc::c_char]) -> &[u8] {
        let len = field.iter().position(|&ch| ch == 0).unwrap_or(field.len());
        // SAFETY: c_char has size/alignment one and only the validated prefix is borrowed.
        unsafe { std::slice::from_raw_parts(field.as_ptr().cast::<u8>(), len) }
    }
    let name = bytes(&info.pbi_name);
    OsStr::from_bytes(if name.is_empty() {
        bytes(&info.pbi_comm)
    } else {
        name
    })
}

fn started(info: &libc::proc_bsdinfo) -> u64 {
    info.pbi_start_tvsec.saturating_mul(1_000_000) + info.pbi_start_tvusec
}

fn bsd_info(pid: Pid) -> Option<libc::proc_bsdinfo> {
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as c_int;
    // SAFETY: The writable buffer matches the selected libproc record type and size.
    let written = unsafe {
        libc::proc_pidinfo(
            pid.as_u32() as c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    (written == size).then(|| unsafe { info.assume_init() })
}

fn responsible_pid(pid: Pid) -> Option<u32> {
    type ResponsiblePid = unsafe extern "C" fn(libc::pid_t) -> libc::pid_t;
    static LOOKUP: OnceLock<Option<ResponsiblePid>> = OnceLock::new();
    let lookup = (*LOOKUP.get_or_init(|| {
        // SAFETY: The symbol has this C signature when available in libSystem.
        let symbol = unsafe {
            libc::dlsym(
                libc::RTLD_DEFAULT,
                c"responsibility_get_pid_responsible_for_pid".as_ptr(),
            )
        };
        (!symbol.is_null())
            .then(|| unsafe { std::mem::transmute::<*mut c_void, ResponsiblePid>(symbol) })
    }))?;
    // SAFETY: The symbol was resolved above and takes only a PID.
    let responsible = unsafe { lookup(pid.as_u32() as libc::pid_t) };
    (responsible > 1).then_some(responsible as u32)
}

pub(super) fn executable(process: Process) -> Option<OsString> {
    if started(&bsd_info(process.pid)?) != process.started {
        return None;
    }
    let mut path = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: The path buffer is writable with the length passed to libproc.
    let written = unsafe {
        libc::proc_pidpath(
            process.pid.as_u32() as c_int,
            path.as_mut_ptr().cast(),
            path.len() as u32,
        )
    };
    if written <= 0 {
        return None;
    }
    let (path, _) = path.split_at(path.iter().position(|&ch| ch == 0).unwrap_or(path.len()));
    Some(OsString::from_vec(path.to_vec()))
}

pub(super) fn interpreter_args(process: Process, stamp: u64) -> Vec<OsString> {
    read_args(process.pid, stamp).unwrap_or_default()
}

fn read_args(pid: Pid, expected_stamp: u64) -> Option<Vec<OsString>> {
    if started(&bsd_info(pid)?) != expected_stamp {
        return None;
    }
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid.as_u32() as c_int];
    let mut size = 0;
    // SAFETY: The selector has three entries and this call only queries the size.
    let result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            null_mut(),
            &mut size,
            null_mut(),
            0,
        )
    };
    if result != 0 || !(size_of::<c_int>()..=1024 * 1024).contains(&size) {
        return None;
    }
    let mut data = vec![0_u8; size];
    // SAFETY: The initialized buffer can hold size bytes.
    let result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            data.as_mut_ptr().cast(),
            &mut size,
            null_mut(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    let (argc, rest) = data.get(..size)?.split_first_chunk::<4>()?;
    let argc = usize::try_from(c_int::from_ne_bytes(*argc)).ok()?;
    let path_end = rest.iter().position(|&ch| ch == 0)?;
    let rest = &rest[path_end..];
    let args_start = rest.iter().position(|&ch| ch != 0)?;
    // On some macOS versions this buffer includes trailing environment values.
    // Stop at argc so they are never interpreted, copied or retained.
    Some(
        rest[args_start..]
            .split(|&ch| ch == 0)
            .take(argc)
            .map(|arg| OsString::from_vec(arg.to_vec()))
            .collect(),
    )
}

#[allow(deprecated)] // Use the existing libc Mach bindings for this one call.
fn timebase() -> (u64, u64) {
    static TIMEBASE: OnceLock<(u64, u64)> = OnceLock::new();
    *TIMEBASE.get_or_init(|| {
        let mut info = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: The output pointer is valid for this Mach timebase record.
        let status = unsafe { libc::mach_timebase_info(&mut info) };
        if status == 0 && info.denom != 0 {
            (u64::from(info.numer), u64::from(info.denom))
        } else {
            (1, 1)
        }
    })
}

fn physical_footprint(pid: Pid) -> Option<u64> {
    let mut usage = MaybeUninit::<libc::rusage_info_v2>::uninit();
    // SAFETY: The writable buffer matches the rusage flavor and is initialized on success.
    let result = unsafe {
        libc::proc_pid_rusage(
            pid.as_u32() as c_int,
            libc::RUSAGE_INFO_V2,
            usage.as_mut_ptr().cast(),
        )
    };
    (result == 0).then(|| unsafe { usage.assume_init().ri_phys_footprint })
}

pub(super) fn measure(pids: impl Iterator<Item = Pid>) -> Vec<Option<Counters>> {
    let (numer, denom) = timebase();
    pids.map(|pid| {
        let mut info = MaybeUninit::<libc::proc_taskallinfo>::uninit();
        let size = size_of::<libc::proc_taskallinfo>() as c_int;
        // SAFETY: The writable buffer matches the selected libproc record type and size.
        let written = unsafe {
            libc::proc_pidinfo(
                pid.as_u32() as c_int,
                libc::PROC_PIDTASKALLINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if written != size {
            return None;
        }
        // SAFETY: libproc wrote the full record.
        let info = unsafe { info.assume_init() };
        let instance = started(&info.pbsd);
        let total = info
            .ptinfo
            .pti_total_user
            .saturating_add(info.ptinfo.pti_total_system);
        Some(Counters {
            started: instance,
            instance,
            cpu_time: Duration::from_nanos(total.saturating_mul(numer) / denom),
            memory_bytes: physical_footprint(pid).unwrap_or_default(),
        })
    })
    .collect()
}
