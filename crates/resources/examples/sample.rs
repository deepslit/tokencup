//! Headless two-minute measurement. Output contains only timings, totals and harness counts.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::thread;
use std::time::{Duration, Instant};

use tokencup_resources::{ResourceSampler, SampleKind};

struct CountingAllocator;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: Every allocation and deallocation is forwarded to System with the
// original layout. The counters only account for live Rust heap allocations.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            let live = LIVE.fetch_add(layout.size(), Relaxed) + layout.size();
            PEAK.fetch_max(live, Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(pointer, layout) };
    }
}

struct Timing {
    samples: Vec<Duration>,
}

impl Timing {
    fn new(capacity: usize) -> Self {
        Self {
            samples: Vec::with_capacity(capacity),
        }
    }

    fn add(&mut self, elapsed: Duration) {
        self.samples.push(elapsed);
    }

    fn print(&mut self, label: &str) {
        self.samples.sort_unstable();
        let count = self.samples.len();
        if count == 0 {
            println!("{label}: no calls");
            return;
        }
        let percentile_ms = |percent: usize| {
            let index = (count * percent).div_ceil(100) - 1;
            1_000.0 * self.samples[index].as_secs_f64()
        };
        let p50 = percentile_ms(50);
        let p95 = percentile_ms(95);
        println!("{label}: {count} calls, p50 {p50:.4} ms, p95 {p95:.4} ms");
    }
}

fn main() {
    const CADENCE: Duration = Duration::from_secs(5);
    const ROUNDS: usize = 25;
    let mut sampler = ResourceSampler::default();
    let mut cached = Timing::new(ROUNDS);
    let mut targeted = Timing::new(ROUNDS);
    let mut full = Timing::new(ROUNDS);
    let baseline_bytes = LIVE.load(Relaxed);
    PEAK.store(baseline_bytes, Relaxed);
    let cpu_start = process_cpu_time();
    let start = Instant::now();
    let mut next = start;

    for _ in 0..ROUNDS {
        thread::sleep(next.saturating_duration_since(Instant::now()));
        let started = Instant::now();
        let (snapshot, kind) = sampler.sample();
        let timing = match kind {
            SampleKind::Cached => &mut cached,
            SampleKind::PidRefresh => &mut targeted,
            SampleKind::FullScan => &mut full,
        };
        timing.add(started.elapsed());
        drop(snapshot);
        let cached_start = Instant::now();
        let (snapshot, kind) = sampler.sample();
        cached.add(cached_start.elapsed());
        assert_eq!(kind, SampleKind::Cached);
        drop(snapshot);
        // Anchor the next poll after this call, so timer jitter cannot hit the cache boundary early.
        next = Instant::now() + CADENCE;
    }

    let elapsed = start.elapsed();
    let process_cpu = process_cpu_time()
        .zip(cpu_start)
        .map(|(end, start)| end.saturating_sub(start));
    let retained = LIVE.load(Relaxed).saturating_sub(baseline_bytes);
    let peak = PEAK.load(Relaxed).saturating_sub(baseline_bytes);

    cached.print("Cached");
    targeted.print("Known PID refresh");
    full.print("Full discovery");
    if let Some(cpu) = process_cpu {
        let percent = 100.0 * cpu.as_secs_f64() / elapsed.as_secs_f64();
        println!(
            "Sampler process CPU: {percent:.4}% of one core ({:.3} ms over {:.3} s)",
            1000.0 * cpu.as_secs_f64(),
            elapsed.as_secs_f64()
        );
    } else {
        println!("Sampler process CPU unavailable");
    }
    println!("Sampler heap: {retained} bytes retained, {peak} bytes peak");
    let (snapshot, _) = sampler.sample();
    println!("Harness rows: {}", snapshot.harnesses.len());
    for row in snapshot.harnesses {
        let label = row
            .variant
            .as_deref()
            .unwrap_or_else(|| row.harness.display_name());
        println!(
            "{label}: {} harness processes, {} descendants",
            row.processes, row.child_processes
        );
    }
}

#[cfg(windows)]
fn process_cpu_time() -> Option<Duration> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    let [mut start, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: GetCurrentProcess is a pseudo-handle and the times are writable.
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut start,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    }
    .ok()?;
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    Some(Duration::from_nanos(
        ticks(kernel)
            .saturating_add(ticks(user))
            .saturating_mul(100),
    ))
}

#[cfg(unix)]
fn process_cpu_time() -> Option<Duration> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: The timespec is writable and the clock reads only this process's CPU time.
    let result = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) };
    (result == 0).then(|| Duration::new(time.tv_sec as u64, time.tv_nsec as u32))
}

#[cfg(not(any(unix, windows)))]
fn process_cpu_time() -> Option<Duration> {
    None
}
