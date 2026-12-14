use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tokencup_model::Harness;

use super::FULL_INTERVAL;

pub(super) const PASS_LIMIT: Duration = Duration::from_secs(60);
const SOURCE_STALL_LIMIT: Duration = PASS_LIMIT.saturating_mul(2);
const COMPLETION_LIMIT: Duration = FULL_INTERVAL.saturating_mul(2);

enum Progress {
    Start(Instant),
    Phase(&'static str),
    Complete(Instant),
    SourceDispatched(Harness, Instant, SourcePhase),
    SourceCompleted(Harness),
}

#[derive(Clone)]
pub(super) struct SourcePhase(Arc<Mutex<&'static str>>);

impl SourcePhase {
    pub(super) fn set(&self, phase: &'static str) {
        if let Ok(mut current) = self.0.lock() {
            *current = phase;
        }
    }

    pub(super) fn current(&self) -> &'static str {
        self.0.lock().map_or("unknown phase", |current| *current)
    }
}

struct Monitor {
    last_complete: Option<Instant>,
    pass_start: Option<Instant>,
    phase: &'static str,
    warned: bool,
    sources: BTreeMap<Harness, (Instant, SourcePhase)>,
}

impl Monitor {
    fn new() -> Self {
        Self {
            last_complete: None,
            pass_start: None,
            phase: "starting",
            warned: false,
            sources: BTreeMap::new(),
        }
    }

    fn update(&mut self, progress: Progress) {
        match progress {
            Progress::Start(start) => self.pass_start = Some(start),
            Progress::Phase(phase) => self.phase = phase,
            Progress::Complete(end) => {
                self.last_complete = Some(end);
                self.pass_start = None;
                self.phase = "waiting for a request";
                self.warned = false;
            }
            Progress::SourceDispatched(harness, at, phase) => {
                self.sources
                    .insert(harness, (at + SOURCE_STALL_LIMIT, phase));
            }
            Progress::SourceCompleted(harness) => {
                self.sources.remove(&harness);
            }
        }
    }

    fn coordinator_deadline(&self) -> Option<Instant> {
        if self.warned {
            return None;
        }
        self.pass_start
            .map(|start| start + PASS_LIMIT)
            .into_iter()
            .chain(self.last_complete.map(|end| end + COMPLETION_LIMIT))
            .min()
    }

    fn deadline(&self) -> Option<Instant> {
        self.sources
            .values()
            .map(|(due, _)| *due)
            .chain(self.coordinator_deadline())
            .min()
    }

    fn warning(&mut self, now: Instant) -> Option<&'static str> {
        if self.coordinator_deadline().is_none_or(|due| now < due) {
            return None;
        }
        self.warned = true;
        Some(self.phase)
    }
}

#[derive(Clone, Default)]
pub(super) struct Watchdog(Option<Sender<Progress>>);

impl Watchdog {
    pub(super) fn start() -> Self {
        let (send, receive) = mpsc::channel();
        match thread::Builder::new()
            .name("usage-watchdog".into())
            .spawn(move || monitor(receive, Monitor::new()))
        {
            Ok(_) => Self(Some(send)),
            Err(_) => {
                log::warn!("Could not start the sync watchdog");
                Self::default()
            }
        }
    }

    fn send(&self, progress: Progress) {
        if let Some(send) = &self.0 {
            let _ = send.send(progress);
        }
    }

    pub(super) fn begin(&self) {
        self.send(Progress::Start(Instant::now()));
        self.phase("discovering sources");
    }

    pub(super) fn phase(&self, name: &'static str) {
        self.send(Progress::Phase(name));
    }

    pub(super) fn complete(&self) {
        self.send(Progress::Complete(Instant::now()));
    }

    pub(super) fn dispatch_source(&self, harness: Harness, now: Instant) -> SourcePhase {
        let phase = SourcePhase(Arc::new(Mutex::new("starting the collector")));
        self.send(Progress::SourceDispatched(harness, now, phase.clone()));
        phase
    }

    pub(super) fn complete_source(&self, harness: Harness) {
        self.send(Progress::SourceCompleted(harness));
    }
}

fn monitor(receive: Receiver<Progress>, mut monitor: Monitor) {
    loop {
        let progress = match monitor.deadline() {
            Some(due) => receive.recv_timeout(due.saturating_duration_since(Instant::now())),
            None => receive.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match progress {
            Ok(progress) => {
                if let Progress::Complete(end) = progress {
                    if let Some(phase) = monitor.warning(end) {
                        log::warn!("Usage sync stalled during {phase}");
                    }
                }
                monitor.update(progress);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                if !monitor.warned && monitor.pass_start.is_some() {
                    log::warn!("Usage sync stopped during {}", monitor.phase);
                }
                break;
            }
        }
        let now = Instant::now();
        if let Some(phase) = monitor.warning(now) {
            log::warn!("Usage sync stalled during {phase}");
        }
        monitor.sources.retain(|harness, (due, phase)| {
            if now < *due {
                return true;
            }
            log::warn!(
                "Usage sync is still stalled for {} during {}",
                harness.display_name(),
                phase.current()
            );
            false
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_stalled_phase_once_until_a_pass_completes() {
        let start = Instant::now();
        let mut monitor = Monitor::new();
        monitor.update(Progress::Start(start));
        monitor.update(Progress::Phase("waiting for local storage"));
        assert_eq!(monitor.warning(start + Duration::from_secs(59)), None);
        assert_eq!(
            monitor.warning(start + PASS_LIMIT),
            Some("waiting for local storage")
        );
        assert_eq!(monitor.warning(start + COMPLETION_LIMIT), None);
        monitor.update(Progress::Complete(start + COMPLETION_LIMIT));
        assert_eq!(
            monitor.warning(start + 2 * COMPLETION_LIMIT),
            Some("waiting for a request")
        );
    }

    #[test]
    fn source_deadline_survives_coordinator_progress() {
        let start = Instant::now();
        let mut monitor = Monitor::new();
        let phase = Watchdog::default().dispatch_source(Harness::Claude, start);
        monitor.update(Progress::SourceDispatched(
            Harness::Claude,
            start,
            phase.clone(),
        ));
        monitor.update(Progress::Complete(start + PASS_LIMIT));
        phase.set("checkpointing the startup database");
        assert_eq!(monitor.deadline(), Some(start + SOURCE_STALL_LIMIT));
        assert_eq!(
            monitor.sources[&Harness::Claude].1.current(),
            "checkpointing the startup database"
        );
        monitor.update(Progress::SourceCompleted(Harness::Claude));
        assert_eq!(
            monitor.deadline(),
            Some(start + PASS_LIMIT + COMPLETION_LIMIT)
        );
    }
}
