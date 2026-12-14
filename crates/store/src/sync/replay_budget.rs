use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use tokencup_collector::common::{defer_read_pass, interrupt_requested, pause_current_read_pass};

// Preserve outstanding delay across workers and across interrupted passes.
static REPLAY_SLOT: Mutex<Option<Instant>> = Mutex::new(None);
const PASS_SLICE: Duration = Duration::from_secs(10);
const CHECK_INTERVAL: Duration = Duration::from_millis(40);

pub(crate) struct ReplayBudget {
    slot: Option<MutexGuard<'static, Option<Instant>>>,
    pass_started: Instant,
    started: Instant,
    cpu: Option<Duration>,
    core_divisor: u32,
}

impl ReplayBudget {
    pub(crate) fn start(throttle: bool, core_divisor: u32) -> Option<Self> {
        let now = Instant::now();
        let slot = if throttle {
            let slot = match REPLAY_SLOT.try_lock() {
                Ok(slot) => slot,
                Err(TryLockError::Poisoned(error)) => error.into_inner(),
                Err(TryLockError::WouldBlock) => {
                    defer_read_pass(Duration::from_secs(1));
                    return None;
                }
            };
            if let Some(wake) = *slot {
                if wake > now {
                    defer_read_pass(wake.duration_since(now));
                    return None;
                }
            }
            Some(slot)
        } else {
            None
        };
        Some(Self {
            slot,
            pass_started: now,
            started: now,
            cpu: throttle.then(thread_cpu_time).flatten(),
            core_divisor,
        })
    }

    fn charge(&mut self) {
        if let Some(slot) = &mut self.slot {
            let now = Instant::now();
            let cpu_now = thread_cpu_time();
            let elapsed = now.duration_since(self.started);
            let cpu = self
                .cpu
                .zip(cpu_now)
                .map_or(elapsed, |(before, after)| after.saturating_sub(before));
            let base = slot.unwrap_or(self.started).max(self.started);
            **slot = Some(base + cpu.saturating_mul(self.core_divisor));
            self.started = now;
            self.cpu = cpu_now;
        }
    }

    pub(super) fn pace(&mut self) {
        self.charge();
        let Some(wake) = self.slot.as_deref().copied().flatten() else {
            return;
        };
        let limit = self.pass_started + PASS_SLICE;
        while !interrupt_requested() {
            let delay = wake.min(limit).saturating_duration_since(Instant::now());
            if delay.is_zero() {
                break;
            }
            // The coordinator unparks an interrupted parser worker immediately.
            std::thread::park_timeout(delay.min(CHECK_INTERVAL));
        }
        if Instant::now() >= limit {
            defer_read_pass(wake.saturating_duration_since(Instant::now()));
            pause_current_read_pass();
        }
        self.started = Instant::now();
    }

    pub(super) fn checkpoint(&mut self) {
        // Cursor lookups can be numerous on a continuation that has already
        // finished most files. Include that work without a clock syscall per file.
        if self.slot.is_some() && self.started.elapsed() >= CHECK_INTERVAL {
            self.pace();
        }
    }
}

impl Drop for ReplayBudget {
    fn drop(&mut self) {
        self.charge();
    }
}

#[cfg(windows)]
pub(crate) fn thread_cpu_time() -> Option<Duration> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> *mut std::ffi::c_void;
        fn GetThreadTimes(
            thread: *mut std::ffi::c_void,
            creation: *mut [u32; 2],
            exit: *mut [u32; 2],
            kernel: *mut [u32; 2],
            user: *mut [u32; 2],
        ) -> i32;
    }
    let (mut creation, mut exit, mut kernel, mut user) = ([0; 2], [0; 2], [0; 2], [0; 2]);
    // SAFETY: The pseudo-handle is valid and each buffer has FILETIME layout.
    let ok = unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    let ticks = |[low, high]: [u32; 2]| u64::from(low) | (u64::from(high) << 32);
    (ok != 0).then(|| Duration::from_nanos((ticks(kernel) + ticks(user)).saturating_mul(100)))
}

#[cfg(unix)]
pub(crate) fn thread_cpu_time() -> Option<Duration> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: The pointer is valid and the clock measures this thread.
    let ok = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    (ok == 0).then(|| Duration::new(time.tv_sec as u64, time.tv_nsec as u32))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn thread_cpu_time() -> Option<Duration> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokencup_collector::common::ReadControl;

    #[test]
    #[ignore = "one-minute CPU budget benchmark"]
    fn replay_cpu_stays_under_two_percent_for_one_minute() {
        let started = Instant::now();
        let before = thread_cpu_time().expect("thread CPU clock");
        let control = ReadControl::default();
        let mut chunks = 0;
        while started.elapsed() < Duration::from_secs(60) {
            let ((), outcome) = control.run(|| {
                let Some(mut budget) = ReplayBudget::start(true, 64) else {
                    return;
                };
                while !interrupt_requested() && started.elapsed() < Duration::from_secs(60) {
                    // Model a series of bounded parser/write batches.
                    let until = Instant::now() + Duration::from_millis(5);
                    while Instant::now() < until {
                        std::hint::black_box(123456789_u64.wrapping_mul(123456789));
                    }
                    chunks += 1;
                    budget.pace();
                }
            });
            if let Some(retry) = outcome.retry_at {
                std::thread::sleep(retry.saturating_duration_since(Instant::now()));
            }
        }
        let cpu = thread_cpu_time()
            .expect("thread CPU clock")
            .saturating_sub(before);
        println!(
            "{chunks} {:.3} {:.3}",
            started.elapsed().as_secs_f64(),
            cpu.as_secs_f64()
        );
        assert!(chunks > 0);
        assert!(cpu <= Duration::from_millis(1200));
    }
}
