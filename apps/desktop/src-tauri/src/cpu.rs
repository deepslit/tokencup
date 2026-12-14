use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const PERIOD: Duration = Duration::from_secs(600);
const HOURLY: Duration = Duration::from_secs(3600);
const TOP: usize = 8;
const ITEM_SLOTS: usize = 128;

struct Item {
    name: OnceLock<&'static str>,
    ticks: AtomicU64,
    calls: AtomicU64,
}

static ITEMS: [Item; ITEM_SLOTS] = [const {
    Item {
        name: OnceLock::new(),
        ticks: AtomicU64::new(0),
        calls: AtomicU64::new(0),
    }
}; ITEM_SLOTS];

thread_local! {
    // CPU already attributed to child work on this thread.
    static CHILDREN: Cell<u64> = const { Cell::new(0) };
}

#[must_use]
pub(crate) struct Sample {
    item: &'static Item,
    started: u64,
    parent: u64,
    thread: PhantomData<Rc<()>>,
}

/// Time a synchronous work item on its own thread. Labels must be static
/// command or work-item names. Nested scopes charge CPU only to the leaf.
pub(crate) fn measure(name: &'static str) -> Option<Sample> {
    let hash = name.bytes().fold(0usize, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(usize::from(byte))
    });
    for offset in 0..ITEM_SLOTS {
        let item = &ITEMS[(hash.wrapping_add(offset)) % ITEM_SLOTS];
        if *item.name.get_or_init(|| name) == name {
            let started = thread_ticks()?;
            return Some(Sample {
                item,
                started,
                parent: CHILDREN.replace(0),
                thread: PhantomData,
            });
        }
    }
    None
}

impl Drop for Sample {
    fn drop(&mut self) {
        if let Some(end) = thread_ticks() {
            let elapsed = end.saturating_sub(self.started);
            let children = CHILDREN.replace(self.parent.saturating_add(elapsed));
            self.item
                .ticks
                .fetch_add(elapsed.saturating_sub(children), Relaxed);
        } else {
            CHILDREN.set(self.parent);
        }
        self.item.calls.fetch_add(1, Relaxed);
    }
}

pub(crate) struct Reporter {
    started: Instant,
    next_hourly: Instant,
    before: Option<(u64, u64)>,
    first: bool,
}

impl Reporter {
    pub(crate) fn new() -> Self {
        let started = Instant::now();
        Self {
            started,
            next_hourly: started + HOURLY,
            before: process_ticks(),
            first: true,
        }
    }

    pub(crate) fn deadline(&self) -> Instant {
        (self.started + PERIOD).min(self.next_hourly)
    }

    pub(crate) fn report_if_due(&mut self, now: Instant) {
        if now < self.deadline() {
            return;
        }
        let elapsed = now.saturating_duration_since(self.started);
        self.started = now;
        let hourly = now >= self.next_hourly;
        if hourly {
            self.next_hourly = now + HOURLY;
        }
        let first = std::mem::take(&mut self.first);
        if let Some(line) = self.snapshot(elapsed, (!first && !hourly).then_some(2.0), &[], &[]) {
            log::info!("{line}");
        }
    }

    #[cfg(all(test, windows))]
    pub(crate) fn bench_report(&mut self, elapsed: Duration) -> Option<String> {
        self.snapshot(elapsed, None, &[], &[])
    }

    #[cfg(all(test, windows))]
    pub(crate) fn bench_report_with_costs(
        &mut self,
        elapsed: Duration,
        names: &[&str],
        extra: &[(&str, u64, u64)],
    ) -> Option<String> {
        self.snapshot(elapsed, None, names, extra)
    }

    fn snapshot(
        &mut self,
        elapsed: Duration,
        threshold: Option<f64>,
        costs: &[&str],
        extra: &[(&str, u64, u64)],
    ) -> Option<String> {
        let end = process_ticks();
        let start = std::mem::replace(&mut self.before, end);
        let mut items = [("", 0, 0); ITEM_SLOTS];
        for ((name, ticks, calls), item) in items.iter_mut().zip(&ITEMS) {
            *name = item.name.get().copied().unwrap_or("");
            *ticks = item.ticks.swap(0, Relaxed);
            *calls = item.calls.swap(0, Relaxed);
        }
        let ((cpu, ticks), (old_cpu, old_ticks)) = end.zip(start)?;
        let ticks = ticks.saturating_sub(old_ticks);
        let percent = 100.0 * cpu.saturating_sub(old_cpu) as f64 / elapsed.as_nanos() as f64;
        if threshold.is_some_and(|limit| percent <= limit) {
            return None;
        }
        items.sort_unstable_by_key(|(name, ticks, _)| (std::cmp::Reverse(*ticks), *name));
        let one_tick = if ticks == 0 {
            0.0
        } else {
            percent / ticks as f64
        };
        let unmeasured = ticks.saturating_sub(items.iter().map(|(_, ticks, _)| ticks).sum());
        let mut line = format!(
            "CPU {:.0}s total={percent:.2}% one core",
            elapsed.as_secs_f64()
        );
        for (name, ticks, calls) in items
            .into_iter()
            .take(TOP)
            .filter(|(_, ticks, _)| *ticks > 0)
        {
            use std::fmt::Write;
            let _ = write!(line, " {name}={:.2}%/{calls}", ticks as f64 * one_tick);
        }
        use std::fmt::Write;
        let _ = write!(line, " unattributed={:.2}%", unmeasured as f64 * one_tick);
        for (name, ticks, calls) in items
            .into_iter()
            .filter(|(name, _, _)| costs.contains(name))
            .chain(extra.iter().copied())
            .filter(|(_, _, calls)| *calls > 0)
        {
            let ms = ticks as f64 * one_tick * elapsed.as_secs_f64() * 10.0 / calls as f64;
            let _ = write!(line, "\nwork {name} {calls} calls, mean {ms:.3} CPU ms");
        }
        Some(line)
    }
}

#[cfg(windows)]
pub(crate) fn thread_ticks() -> Option<u64> {
    use windows::Win32::System::Threading::GetCurrentThread;
    #[link(name = "kernel32")]
    extern "system" {
        fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
    }
    let mut cycles = 0;
    // SAFETY: the pseudo-handle identifies this thread and cycles is writable.
    let ok = unsafe { QueryThreadCycleTime(GetCurrentThread().0, &mut cycles) };
    (ok != 0).then_some(cycles)
}

#[cfg(windows)]
fn process_ticks() -> Option<(u64, u64)> {
    use windows::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
    };
    #[link(name = "kernel32")]
    extern "system" {
        fn QueryProcessCycleTime(process: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
    }
    let mut times = [FILETIME::default(); 4];
    let [creation, exit, kernel, user] = &mut times;
    let mut cycles = 0;
    // SAFETY: the pseudo-handle identifies this process and outputs are distinct.
    unsafe {
        let process = GetCurrentProcess();
        GetProcessTimes(process, creation, exit, kernel, user).ok()?;
        if QueryProcessCycleTime(process.0, &mut cycles) == 0 {
            return None;
        }
    }
    let ticks =
        |time: &FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    Some(((ticks(kernel) + ticks(user)) * 100, cycles))
}

#[cfg(unix)]
fn thread_ticks() -> Option<u64> {
    Some(tokencup_store::quota_share::thread_cpu_time()?.as_nanos() as u64)
}

#[cfg(unix)]
fn process_ticks() -> Option<(u64, u64)> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: time is writable and the clock measures the current process.
    let ok = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) };
    let nanos = (ok == 0).then(|| time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64)?;
    Some((nanos, nanos))
}

#[cfg(not(any(unix, windows)))]
fn thread_ticks() -> Option<u64> {
    None
}

#[cfg(not(any(unix, windows)))]
fn process_ticks() -> Option<(u64, u64)> {
    None
}
