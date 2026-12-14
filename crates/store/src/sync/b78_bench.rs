use super::*;
use std::{collections::BTreeSet, path::PathBuf};
use tokencup_collector::{
    antigravity, claude::ClaudeSource, codex::CodexSource, common::ReadControl,
};

fn checked<T, E>(value: Result<T, E>) -> T {
    value.unwrap_or_else(|_| panic!("benchmark setup or operation failed"))
}

#[test]
#[ignore = "requires an explicit private SQLite backup under .dev"]
fn b78_private_startup() {
    let work = PathBuf::from(std::env::var_os("TOKENCUP_B78_DIR").expect("benchmark directory"));
    let tag = std::env::var("TOKENCUP_B78_TAG").unwrap_or_else(|_| "baseline".into());
    let path = work.join(format!("{tag}.db"));
    assert!(path.is_file());
    let mut store = checked(Store::open(&path));
    let codex = CodexSource::detect();
    let sources: [Option<Box<dyn UsageSource>>; 3] = [
        ClaudeSource::detect().map(|s| Box::new(s) as Box<dyn UsageSource>),
        CodexSource::detect().map(|s| Box::new(s) as Box<dyn UsageSource>),
        antigravity::AntigravitySource::detect().map(|s| Box::new(s) as Box<dyn UsageSource>),
    ];
    for source in sources.into_iter().flatten() {
        let control = ReadControl::default();
        let harness = source.harness();
        for pass in 0..2 {
            let started = Instant::now();
            let cpu_before = replay_budget::thread_cpu_time().unwrap_or_default();
            let git_started = Instant::now();
            if harness == Harness::Codex {
                if let Some(codex) = &codex {
                    checked(store.seed_project_git());
                    let observations = checked(store.observe_project_git(codex));
                    // Collect only the timing of reading harness headers.
                    std::hint::black_box(observations);
                }
            }
            let git_secs = git_started.elapsed().as_secs_f64();
            let (result, read) = control.run(|| {
                let mut sync = || {
                    if tag == "baseline" {
                        store.sync_usage_source(source.as_ref(), 0)
                    } else {
                        sync_live_source(&mut store, source.as_ref())
                    }
                };
                if harness == Harness::Antigravity {
                    antigravity::with_watch_paths(BTreeSet::new(), &work, sync)
                } else {
                    sync()
                }
            });
            let stats = checked(result);
            let cpu = replay_budget::thread_cpu_time().unwrap_or_default() - cpu_before;
            println!(
                "{} {} {:.4} {:.4} {:.4} {} {} {} {} {}",
                harness.display_name(),
                pass,
                started.elapsed().as_secs_f64(),
                cpu.as_secs_f64(),
                git_secs,
                stats.files_scanned,
                stats.files_changed,
                stats.events_inserted,
                stats.errors.len(),
                u8::from(read.retry_at.is_some())
            );
        }
    }
}

struct Paced(Store);

impl SyncStorage for Paced {
    fn reader(&self) -> &Store {
        &self.0
    }

    fn throttles_parser_replay(&self) -> bool {
        true
    }

    fn write<T, E: From<StoreError>>(
        &mut self,
        operation: impl FnOnce(&mut Store) -> Result<T, E>,
    ) -> Result<T, E> {
        operation(&mut self.0)
    }
}

#[test]
#[ignore = "requires an explicit private SQLite backup under .dev"]
fn b78_private_capture() {
    let work = PathBuf::from(std::env::var_os("TOKENCUP_B78_DIR").expect("benchmark directory"));
    let path = work.join("after.db");
    assert!(path.is_file());
    let mut storage = Paced(checked(Store::open(&path)));
    let source = ClaudeSource::detect().expect("benchmark source");
    let versions = tokencup_collector::ReplayVersions {
        capture: 1,
        usage: 0,
    };
    let jobs = checked(prepare_replays(&mut storage, Harness::Claude, versions));
    let Some(job) = jobs.into_iter().find(|job| job.scope() == "capture") else {
        panic!("capture replay was not scheduled");
    };
    let control = ReadControl::default();
    let started = Instant::now();
    let limit = std::env::var("TOKENCUP_B78_SECONDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(60);
    loop {
        let (result, outcome) = control.run(|| run_replay(&mut storage, &source, job));
        let report = checked(result);
        let elapsed = started.elapsed().as_secs_f64();
        let active = report.wall.as_secs_f64();
        let cpu = report.cpu.as_secs_f64();
        println!(
            "{} {:.3} {:.3} {:.3} {:.3} {}",
            report.files,
            elapsed,
            active,
            cpu,
            if active > 0.0 {
                cpu * 100.0 / active
            } else {
                0.0
            },
            u8::from(report.pending),
        );
        if !report.pending || elapsed >= limit as f64 {
            break;
        }
        let now = Instant::now();
        let retry = outcome
            .retry_at
            .unwrap_or(now + Duration::from_secs(1))
            .max(now + Duration::from_millis(500));
        std::thread::sleep(
            retry
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(20)),
        );
    }
}
