//! On-demand resource accounting for local harnesses and tokencup.
//! Process names, executable paths and arguments are used only during discovery.

mod identify;
mod source;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sysinfo::Pid;
use tokencup_model::{HarnessResources, ResourceSnapshot};

use identify::{identify, is_interpreter, needs_executable, HarnessKey};
use source::{Counters, Platform, Process, Source};

const CACHE_AGE: Duration = Duration::from_secs(5);
const SCAN_INTERVAL: Duration = Duration::from_secs(30);
const IDLE_EXPIRY: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleKind {
    Cached,
    PidRefresh,
    FullScan,
}

/// Single pull-based sampler. Share one instance across callers and call on a
/// worker thread. It starts no threads and holds no open process handles.
pub struct ResourceSampler {
    platform: Platform,
    state: SamplerState,
}

impl Default for ResourceSampler {
    fn default() -> Self {
        Self {
            platform: Platform,
            state: SamplerState::new(Pid::from_u32(std::process::id())),
        }
    }
}

impl ResourceSampler {
    /// Return the current snapshot and which refresh path produced it.
    pub fn sample(&mut self) -> (ResourceSnapshot, SampleKind) {
        let ts_ms = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(elapsed) => i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX),
            Err(before_epoch) => {
                -i64::try_from(before_epoch.duration().as_millis()).unwrap_or(i64::MAX)
            }
        };
        self.state.sample(&mut self.platform, Instant::now(), ts_ms)
    }
}

#[derive(Clone, Copy)]
enum Owner {
    Harness(HarnessKey),
    Tokencup,
}

#[derive(Clone, Copy)]
struct Node {
    process: Process,
    owner: Option<Owner>,
    webview2: bool,
}

struct Tracked {
    process: Process,
    owner: Owner,
    parent: Option<Pid>,
    tokencup_ui: bool,
    previous: Option<Counters>,
}

type InterpreterMatches = HashMap<Pid, (u64, Option<HarnessKey>)>;

struct Active {
    last_call: Instant,
    last_scan: Instant,
    last_sample: Instant,
    snapshot: Option<ResourceSnapshot>,
    tracked: Vec<Tracked>,
    interpreters: InterpreterMatches,
}

struct SamplerState {
    own_pid: Pid,
    cpu_count: Option<u32>,
    active: Option<Active>,
}

impl SamplerState {
    fn new(own_pid: Pid) -> Self {
        Self {
            own_pid,
            cpu_count: None,
            active: None,
        }
    }

    fn sample(
        &mut self,
        source: &mut impl Source,
        now: Instant,
        ts_ms: i64,
    ) -> (ResourceSnapshot, SampleKind) {
        // Expire lazily so an idle sampler uses zero CPU. The next pull starts
        // with fresh tables and a fresh CPU baseline.
        if self
            .active
            .as_ref()
            .is_some_and(|active| now - active.last_call >= IDLE_EXPIRY)
        {
            self.active = None;
        }
        let active = self.active.get_or_insert_with(|| Active {
            last_call: now,
            last_scan: now,
            last_sample: now,
            snapshot: None,
            tracked: Vec::new(),
            interpreters: HashMap::new(),
        });
        active.last_call = now;
        let elapsed = now - active.last_sample;
        if let Some(snapshot) = &active.snapshot {
            if elapsed < CACHE_AGE {
                return (snapshot.clone(), SampleKind::Cached);
            }
        }

        let cpu_count = *self
            .cpu_count
            .get_or_insert_with(|| source.cpu_count().max(1));
        let cpu_ready = active.snapshot.is_some();
        let full_scan = !cpu_ready || now - active.last_scan >= SCAN_INTERVAL;
        if full_scan {
            active.last_scan = now;
            active.discover(source, self.own_pid);
        }
        let snapshot = active.read(source, ts_ms, cpu_count, cpu_ready, elapsed, full_scan);
        active.last_sample = now;
        active.snapshot = Some(snapshot.clone());
        let kind = if full_scan {
            SampleKind::FullScan
        } else {
            SampleKind::PidRefresh
        };
        (snapshot, kind)
    }
}

impl Active {
    fn discover(&mut self, source: &mut impl Source, own_pid: Pid) {
        let mut names = Vec::new();
        source.discover(|process, name| names.push((process, name.to_owned())));
        let mut interpreters = HashMap::new();
        let nodes = names
            .into_iter()
            .map(|(process, name)| {
                let name = name.to_string_lossy();
                let owner = if process.pid == own_pid {
                    Some(Owner::Tokencup)
                } else if is_interpreter(&name) {
                    source.interpreter_stamp(process).and_then(|stamp| {
                        let result = self
                            .interpreters
                            .get(&process.pid)
                            .filter(|(previous_stamp, _)| *previous_stamp == stamp)
                            .map_or_else(
                                || identify(&name, None, &source.interpreter_args(process, stamp)),
                                |(_, previous_match)| *previous_match,
                            );
                        interpreters.insert(process.pid, (stamp, result));
                        result.map(Owner::Harness)
                    })
                } else {
                    let exe = needs_executable(&name)
                        .then(|| source.executable(process))
                        .flatten();
                    let exe = exe.as_deref().map(|path| path.to_string_lossy());
                    identify(&name, exe.as_deref(), &[]).map(Owner::Harness)
                };
                Node {
                    process,
                    owner,
                    webview2: name.eq_ignore_ascii_case("msedgewebview2.exe"),
                }
            })
            .collect::<Vec<_>>();
        self.interpreters = interpreters;
        let previous: HashMap<_, _> = self
            .tracked
            .drain(..)
            .filter_map(|tracked| Some((tracked.process.pid, tracked.previous?)))
            .collect();
        self.tracked = attributed(&nodes, &previous);
    }

    fn read(
        &mut self,
        source: &mut impl Source,
        ts_ms: i64,
        cpu_count: u32,
        cpu_ready: bool,
        elapsed: Duration,
        full_scan: bool,
    ) -> ResourceSnapshot {
        let readings = source.measure(self.tracked.iter().map(|entry| entry.process.pid));
        let mut readings = readings.into_iter();
        let mut live = HashSet::with_capacity(self.tracked.len());
        let mut totals = Totals::default();
        self.tracked.retain_mut(|entry| {
            let Some(counters) = readings.next().flatten() else {
                return false;
            };
            if counters.started != entry.process.started
                || entry.parent.is_some_and(|parent| !live.contains(&parent))
            {
                return false;
            }
            let previous = entry
                .previous
                .filter(|previous| previous.instance == counters.instance);
            if !full_scan && previous.is_none() {
                // The old process exited and the PID was reused between discoveries.
                return false;
            }
            let cpu_percent = previous.filter(|_| cpu_ready).map_or(0.0, |previous| {
                let cpu_time = counters.cpu_time.saturating_sub(previous.cpu_time);
                (100.0 * cpu_time.as_secs_f64() / elapsed.as_secs_f64() / f64::from(cpu_count))
                    .clamp(0.0, 100.0)
            });
            live.insert(entry.process.pid);
            entry.previous = Some(counters);
            totals.add(
                entry.owner,
                entry.parent.is_some(),
                entry.tokencup_ui,
                cpu_percent,
                counters.memory_bytes,
            );
            true
        });
        totals.snapshot(ts_ms, cpu_count, cpu_ready)
    }
}

/// Traverse from every owner, stopping an ancestor's traversal at nested owners.
/// Only rooted paths are visited, and the output visits parents before children.
fn attributed(nodes: &[Node], previous: &HashMap<Pid, Counters>) -> Vec<Tracked> {
    let starts: HashMap<_, _> = nodes
        .iter()
        .map(|node| (node.process.pid, node.process.started))
        .collect();
    let mut children: HashMap<Pid, Vec<&Node>> = HashMap::new();
    let mut tracked = Vec::new();
    let track = |node: &Node, owner, parent| Tracked {
        process: node.process,
        owner,
        parent,
        tokencup_ui: matches!(owner, Owner::Tokencup) && parent.is_some() && node.webview2,
        previous: previous.get(&node.process.pid).copied(),
    };
    for node in nodes {
        let process = node.process;
        if let Some(owner) = node.owner {
            tracked.push(track(node, owner, None));
        } else if let Some(parent) = process.parent {
            // A reused parent PID cannot own an older child.
            if starts
                .get(&parent)
                .is_some_and(|start| *start <= process.started)
            {
                children.entry(parent).or_default().push(node);
            }
        }
    }
    let mut index = 0;
    while let Some(entry) = tracked.get(index) {
        let (pid, owner) = (entry.process.pid, entry.owner);
        if let Some(descendants) = children.remove(&pid) {
            tracked.extend(
                descendants
                    .into_iter()
                    .map(|node| track(node, owner, Some(pid))),
            );
        }
        index += 1;
    }
    tracked
}

#[derive(Default)]
struct Totals {
    harnesses: BTreeMap<HarnessKey, HarnessResources>,
    app_cpu_percent: f64,
    app_memory_bytes: u64,
    app_ui_cpu_percent: f64,
    app_ui_memory_bytes: u64,
}

impl Totals {
    fn add(&mut self, owner: Owner, child: bool, tokencup_ui: bool, cpu: f64, memory: u64) {
        let Owner::Harness(key) = owner else {
            self.app_cpu_percent += cpu;
            self.app_memory_bytes = self.app_memory_bytes.saturating_add(memory);
            if tokencup_ui {
                self.app_ui_cpu_percent += cpu;
                self.app_ui_memory_bytes = self.app_ui_memory_bytes.saturating_add(memory);
            }
            return;
        };
        let row = self
            .harnesses
            .entry(key)
            .or_insert_with(|| HarnessResources {
                harness: key.0,
                variant: key.1.map(str::to_owned),
                processes: 0,
                cpu_percent: 0.0,
                memory_bytes: 0,
                child_processes: 0,
                child_cpu_percent: 0.0,
                child_memory_bytes: 0,
            });
        if child {
            row.child_processes += 1;
            row.child_cpu_percent += cpu;
            row.child_memory_bytes = row.child_memory_bytes.saturating_add(memory);
        } else {
            row.processes += 1;
            row.cpu_percent += cpu;
            row.memory_bytes = row.memory_bytes.saturating_add(memory);
        }
    }

    fn snapshot(self, ts_ms: i64, cpu_count: u32, cpu_ready: bool) -> ResourceSnapshot {
        let mut harnesses: Vec<_> = self.harnesses.into_values().collect();
        let row_cpu = |row: &HarnessResources| row.cpu_percent + row.child_cpu_percent;
        harnesses.sort_by(|a, b| row_cpu(b).total_cmp(&row_cpu(a)));
        let total_cpu_percent = harnesses.iter().map(row_cpu).sum::<f64>().min(100.0);
        let total_memory_bytes = harnesses.iter().fold(0_u64, |total, row| {
            total
                .saturating_add(row.memory_bytes)
                .saturating_add(row.child_memory_bytes)
        });
        for row in &mut harnesses {
            row.cpu_percent = row.cpu_percent.min(100.0);
            row.child_cpu_percent = row.child_cpu_percent.min(100.0);
        }
        ResourceSnapshot {
            ts_ms,
            cpu_ready,
            harnesses,
            total_cpu_percent,
            total_memory_bytes,
            app_cpu_percent: self.app_cpu_percent.min(100.0),
            app_memory_bytes: self.app_memory_bytes,
            app_ui_cpu_percent: self.app_ui_cpu_percent.min(100.0),
            app_ui_memory_bytes: self.app_ui_memory_bytes,
            cpu_count,
        }
    }
}

#[cfg(test)]
mod tests;
