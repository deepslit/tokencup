use std::time::{Duration, Instant};

use tokencup_model::SessionActivity;

use super::AppState;

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const CPU_BUSY_PERCENT: u64 = 70;
pub(super) const BUSY_DIVISOR: u32 = 128;
const IDLE_DIVISOR: u32 = 64;

#[derive(Default)]
pub(super) struct ReplayGate {
    sample: Option<(Instant, u64, u64)>,
    cpu_idle: bool,
}

impl ReplayGate {
    pub(super) fn divisor(
        &mut self,
        state: &AppState,
        now: Instant,
        ingesting: bool,
    ) -> Option<u32> {
        if self
            .sample
            .is_none_or(|(at, ..)| now.duration_since(at) >= SAMPLE_INTERVAL)
        {
            self.cpu_idle = if let Some((used, total)) = cpu_counters() {
                let previous = self.sample.replace((now, used, total));
                previous.is_some_and(|(_, old_used, old_total)| {
                    let used = used.saturating_sub(old_used);
                    let total = total.saturating_sub(old_total);
                    total > 0 && used.saturating_mul(100) < total.saturating_mul(CPU_BUSY_PERCENT)
                })
            } else {
                self.sample = None;
                false
            };
        }
        self.cpu_idle.then(|| {
            let sessions_running = state.live_sessions.read().map_or(true, |sessions| {
                sessions
                    .iter()
                    .any(|session| session.activity == SessionActivity::Running)
            });
            if ingesting || sessions_running {
                BUSY_DIVISOR
            } else {
                IDLE_DIVISOR
            }
        })
    }
}

#[cfg(windows)]
fn cpu_counters() -> Option<(u64, u64)> {
    use windows::Win32::{Foundation::FILETIME, System::Threading::GetSystemTimes};
    let ticks =
        |value: FILETIME| u64::from(value.dwHighDateTime) << 32 | u64::from(value.dwLowDateTime);
    let (mut idle, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: all three outputs point to distinct FILETIME buffers.
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
    let total = ticks(kernel) + ticks(user);
    Some((total.saturating_sub(ticks(idle)), total))
}

#[cfg(target_os = "linux")]
fn cpu_counters() -> Option<(u64, u64)> {
    use std::io::BufRead;
    let file = std::fs::File::open("/proc/stat").ok()?;
    let line = std::io::BufReader::new(file).lines().next()?.ok()?;
    let ticks: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let total = ticks.iter().sum::<u64>();
    Some((total.saturating_sub(*ticks.get(3)? + *ticks.get(4)?), total))
}

#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn cpu_counters() -> Option<(u64, u64)> {
    unsafe extern "C" {
        fn mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::kern_return_t;
    }
    let mut ticks = [0_u32; libc::HOST_CPU_LOAD_INFO_COUNT as usize];
    let mut count = ticks.len() as libc::mach_msg_type_number_t;
    // SAFETY: HOST_CPU_LOAD_INFO writes four integer counters to the supplied buffer.
    unsafe {
        let host = libc::mach_host_self();
        let result = libc::host_statistics(
            host,
            libc::HOST_CPU_LOAD_INFO,
            ticks.as_mut_ptr().cast(),
            &mut count,
        );
        mach_port_deallocate(libc::mach_task_self(), host);
        if result != libc::KERN_SUCCESS {
            return None;
        }
    }
    let total = ticks.into_iter().map(u64::from).sum::<u64>();
    Some((
        total.saturating_sub(u64::from(ticks[libc::CPU_STATE_IDLE as usize])),
        total,
    ))
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn cpu_counters() -> Option<(u64, u64)> {
    None
}
