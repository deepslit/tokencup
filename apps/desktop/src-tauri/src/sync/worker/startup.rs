use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, Runtime};
use tokencup_collector::codex::CodexSource;
use tokencup_insights::{quota_share, Ctx};
use tokencup_model::{Harness, UsageSource};
use tokencup_store::{ReplayJob, Store, StoreResult};

use super::{AppState, Finished};
use crate::state::now_ms;
use crate::sync::{Request, SyncWriter};

#[derive(Clone, Copy, Default)]
pub(super) struct Waits {
    pub prepare: Duration,
    pub lock: Duration,
    pub pacing: Duration,
}

pub(super) struct Startup {
    started: Instant,
    queued: Instant,
    pending: BTreeSet<Harness>,
    retrying: BTreeMap<Harness, Instant>,
    summary: Option<Summary>,
}

#[derive(Default)]
struct Summary {
    files: usize,
    changed: usize,
    deferred: usize,
    replays: Vec<(Harness, ReplayJob)>,
    has_sources: bool,
    codex_home: Option<PathBuf>,
}

impl Startup {
    pub(super) fn new(started: Instant, queued: Instant) -> Self {
        Self {
            started,
            queued,
            pending: BTreeSet::new(),
            retrying: BTreeMap::new(),
            summary: Some(Summary::default()),
        }
    }

    pub(super) fn add(&mut self, harness: Harness, source: Option<&dyn UsageSource>) {
        self.pending.insert(harness);
        if let Some(summary) = &mut self.summary {
            summary.has_sources = true;
            if harness == Harness::Codex {
                summary.codex_home = source
                    .and_then(|source| Some(source.watch_roots().first()?.parent()?.to_owned()));
            }
        }
    }

    pub(super) fn tracks(&self, harness: Harness) -> bool {
        self.pending.contains(&harness) || self.retrying.contains_key(&harness)
    }

    pub(super) fn removed(&mut self, harness: Harness) {
        self.pending.remove(&harness);
        self.retrying.remove(&harness);
    }

    pub(super) fn is_done(&self) -> bool {
        self.summary.is_none() && self.retrying.is_empty()
    }

    pub(super) fn record(
        &mut self,
        harness: Harness,
        finished: &Finished,
        dispatched: Option<Instant>,
        retry: Option<Instant>,
        timed_out: bool,
    ) -> Option<bool> {
        let initial = self.pending.remove(&harness);
        let previous_end = self.retrying.remove(&harness);
        if !initial && previous_end.is_none() {
            return None;
        }
        let (files, changed) = finished.result.as_ref().map_or((0, 0), |(stats, _)| {
            (stats.files_scanned, stats.files_changed)
        });
        let ready = retry.is_none()
            && !timed_out
            && finished
                .result
                .as_ref()
                .is_some_and(|(stats, _)| stats.errors.is_empty());
        if retry.is_some() {
            self.retrying.insert(harness, finished.collected_at);
        }
        if let Some(summary) = self.summary.as_mut().filter(|_| initial) {
            summary.files += files;
            summary.changed += changed;
            summary.deferred += usize::from(retry.is_some());
            summary.replays.extend(
                finished
                    .replay_jobs
                    .iter()
                    .flatten()
                    .map(|&job| (harness, job)),
            );
        }
        if initial || retry.is_none() {
            let attempt = Attempt {
                harness,
                elapsed: finished
                    .collected_at
                    .saturating_duration_since(self.started),
                setup: if initial {
                    self.queued.duration_since(self.started)
                } else {
                    Duration::ZERO
                },
                queue: dispatched
                    .unwrap_or(finished.started)
                    .saturating_duration_since(previous_end.unwrap_or(self.queued)),
                dispatch: finished
                    .started
                    .saturating_duration_since(dispatched.unwrap_or(finished.started)),
                wall: finished
                    .collected_at
                    .saturating_duration_since(finished.started),
                cpu: finished.cpu,
                reads: finished.reads,
                waits: finished.waits,
                files,
                changed,
                ready,
                retry: retry.map(|at| {
                    let reason = if timed_out || finished.reads.budget_exceeded {
                        "read budget"
                    } else if finished.retry_storage {
                        "storage backoff"
                    } else {
                        "input pacing/backoff"
                    };
                    (at.saturating_duration_since(finished.collected_at), reason)
                }),
                resumed: !initial,
            };
            startup_log(&attempt.line());
        }
        Some(ready)
    }

    pub(super) fn log_summary<R: Runtime>(&mut self, app: &AppHandle<R>, state: &AppState) {
        if !self.pending.is_empty() {
            return;
        }
        let Some(summary) = self.summary.take() else {
            return;
        };
        let elapsed = self.queued.elapsed();
        let migrations = state.migrations_applied;
        let app = app.clone();
        if thread::Builder::new()
            .name("usage-startup-maintenance".into())
            .spawn(move || {
                #[cfg(windows)]
                crate::sync::writer::priority::lower_worker_priority();
                let state = app.state::<AppState>();
                summary.log(&state, elapsed, migrations);
                let maintenance = Instant::now();
                if summary.has_sources {
                    if let Ok(mut writer) = SyncWriter::open(&state) {
                        if writer
                            .refresh_project_mappings(summary.codex_home.map(CodexSource::new))
                            .is_err()
                        {
                            log::warn!("Could not refresh startup project mappings");
                        }
                        if writer.projects_changed {
                            state.invalidate_usage();
                            let _ = state.sync.send(Request::StartupProjectsChanged);
                        }
                    }
                }
                let projects = maintenance.elapsed();
                let checkpoint = Instant::now();
                if summary.changed != 0 && Store::checkpoint_large_wal(&state.db).is_err() {
                    log::warn!("Could not checkpoint the database after startup usage sync");
                }
                if maintenance.elapsed() >= Duration::from_millis(250) {
                    log::info!(
                        "Startup maintenance: project refresh {:.3}s, WAL checkpoint {:.3}s",
                        projects.as_secs_f64(),
                        checkpoint.elapsed().as_secs_f64()
                    );
                }
            })
            .is_err()
        {
            log::warn!("Could not start usage startup maintenance");
        }
    }
}

struct Attempt {
    harness: Harness,
    elapsed: Duration,
    setup: Duration,
    queue: Duration,
    dispatch: Duration,
    wall: Duration,
    cpu: Duration,
    reads: tokencup_collector::common::ReadOutcome,
    waits: Waits,
    files: usize,
    changed: usize,
    ready: bool,
    retry: Option<(Duration, &'static str)>,
    resumed: bool,
}

impl Attempt {
    fn line(&self) -> String {
        let active = self
            .wall
            .saturating_sub(self.waits.lock + self.waits.pacing);
        let work = self.cpu.min(active);
        let input_wait = active - work;
        let wait = self.setup
            + self.queue
            + self.dispatch
            + self.waits.lock
            + self.waits.pacing
            + input_wait;
        let queue = if self.resumed {
            "retry queue"
        } else {
            "source queue"
        };
        let status = if self.ready {
            format!("ready@{:.3}s", self.elapsed.as_secs_f64())
        } else if let Some((delay, reason)) = self.retry {
            format!("deferred, retry in {:.3}s ({reason})", delay.as_secs_f64())
        } else {
            "unavailable".into()
        };
        let detail = if self.harness == Harness::Claude {
            let t = self.reads.timing;
            // Wall spans include CPU and can overlap writer waits in preparation.
            format!(", wall: wake {:?}, storage/replay prep {:?}, listing {:?}, subagent discovery {:?}, metadata {:?}, cursors {:?}, {} opens {:?}, read {} bytes {:?}, parse {:?}",
                self.dispatch, self.waits.prepare, t.listing, t.subagents, t.metadata, t.cursors,
                self.reads.transcript_opens, t.open, t.bytes, t.read, t.parse)
        } else {
            String::new()
        };
        format!(
            "Startup source {}: work {:.3}s CPU, wait {:.3}s (setup {:.3}s, {queue} {:.3}s, dispatch {:.3}s, writer lock {:.3}s, write pacing {:.3}s, I/O or scheduling {:.3}s), {status} ({} files, {} changed){detail}",
            self.harness.as_str(), work.as_secs_f64(), wait.as_secs_f64(), self.setup.as_secs_f64(), self.queue.as_secs_f64(), self.dispatch.as_secs_f64(), self.waits.lock.as_secs_f64(), self.waits.pacing.as_secs_f64(), input_wait.as_secs_f64(), self.files, self.changed
        )
    }
}

fn startup_log(line: &str) {
    log::info!("{line}");
    #[cfg(all(test, windows))]
    if std::env::var_os("TOKENCUP_B92_STARTUP").is_some() {
        println!("{line}");
    }
}

impl Summary {
    fn log(&self, state: &AppState, elapsed: Duration, migrations: u32) {
        let elapsed = elapsed.as_secs_f64();
        let details = self
            .upgrades(state)
            .unwrap_or_else(|_| "upgrade status unavailable".into());
        let line = format!(
            "Startup work: sync {elapsed:.3}s ({} files, {} changed, {} sources deferred), {} schema steps applied, {details}",
            self.files, self.changed, self.deferred, migrations
        );
        startup_log(&line);
    }

    fn upgrades(&self, state: &AppState) -> StoreResult<String> {
        let store = Store::open_pooled_reader(&state.db)?;
        store.read_snapshot(|| {
            let settings = state.cached_settings(&store)?;
            let ctx = Ctx {
                store: &store,
                settings: &settings,
                now_ms: now_ms(),
            };
            let revision = store.quota_rate_revision()?;
            let mut pending = Vec::new();
            if !store.request_index_ready()? {
                pending.push("request index".to_owned());
            }
            if !store.speed_histograms_ready()? {
                pending.push("speed histograms".to_owned());
            }
            if !store.plan_backfill_done()? {
                pending.push("plan history".to_owned());
            }
            if quota_share::needs_evidence_replay(&ctx, revision.snapshot_edits)? {
                pending.push("quota evidence".to_owned());
            }
            if store.legacy_quota_rates_pending()? {
                pending.push("quota cleanup".to_owned());
            }
            let replays = self
                .replays
                .iter()
                .map(|&(harness, job)| {
                    Ok(format!(
                        "{} {} ({} checkpoints, paced)",
                        harness.as_str(),
                        job.scope(),
                        store.replay_checkpoint_count(harness, job)?
                    ))
                })
                .collect::<StoreResult<Vec<_>>>()?;
            let list = |items: &[String]| {
                if items.is_empty() {
                    "none pending".into()
                } else {
                    items.join(", ")
                }
            };
            Ok(format!(
                "upgrades: {}, replay: {}",
                list(&pending),
                list(&replays)
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_line_reports_counts_timing_and_readiness() {
        let ms = Duration::from_millis;
        let mut attempt = Attempt {
            harness: Harness::Codex,
            elapsed: ms(390),
            setup: ms(10),
            queue: ms(20),
            dispatch: ms(30),
            wall: ms(330),
            cpu: ms(100),
            reads: Default::default(),
            waits: Waits {
                prepare: Duration::ZERO,
                lock: ms(40),
                pacing: ms(50),
            },
            files: 360,
            changed: 1,
            ready: true,
            retry: None,
            resumed: false,
        };
        assert_eq!(attempt.line(), "Startup source codex: work 0.100s CPU, wait 0.290s (setup 0.010s, source queue 0.020s, dispatch 0.030s, writer lock 0.040s, write pacing 0.050s, I/O or scheduling 0.140s), ready@0.390s (360 files, 1 changed)");
        attempt.harness = Harness::Claude;
        attempt.reads.timing.bytes = 123;
        let line = attempt.line();
        assert!(line.contains("wake 30ms"));
        assert!(line.contains("subagent discovery"));
        assert!(line.contains("read 123 bytes"));
        attempt.harness = Harness::Codex;
        attempt.ready = false;
        attempt.retry = Some((ms(440), "input pacing/backoff"));
        assert!(attempt
            .line()
            .ends_with("deferred, retry in 0.440s (input pacing/backoff) (360 files, 1 changed)"));
    }
}
