//! A pending parser replay must neither hold back new usage, of its own harness or of
//! another, nor run forever. Synthetic data only (`fixtures/`).

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use rusqlite::Connection;
use serde_json::json;
use tokencup_collector::antigravity::{with_watch_paths, AntigravitySource};
use tokencup_collector::claude::ClaudeSource;
use tokencup_collector::common::ReadControl;
use tokencup_collector::{legacy_parser_version, replay_versions};
use tokencup_model::{Harness, SyncStats};
use tokencup_store::{
    prepare_replays, run_replay, sync_live_source, ReplayJob, ReplayReport, Store,
};

const CLAUDE: &str = include_str!("../../../fixtures/claude/request-timing.jsonl");
const DESKTOP: &str = include_str!("../../../fixtures/antigravity/desktop.jsonl");
const NATIVE: &str = include_str!("../../../fixtures/antigravity/native.sql");
const CONVERSATIONS: usize = 24;
const READ_INTERVAL: Duration = Duration::from_secs(15);

struct Home {
    _dir: tempfile::TempDir,
    root: PathBuf,
    db: PathBuf,
    snapshots: PathBuf,
}

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("antigravity");
        let db = dir.path().join("tokencup.db");
        let snapshots = dir.path().join("snapshots");
        let home = Self {
            root,
            db,
            snapshots,
            _dir: dir,
        };
        for index in 0..CONVERSATIONS {
            let id = conversation(index);
            let transcript = home.transcript(&id);
            fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            fs::write(&transcript, DESKTOP).unwrap();
            fs::create_dir_all(home.root.join("conversations")).unwrap();
            // Antigravity writes its conversation databases in WAL mode and closes them
            // between steps: the last connection checkpoints and removes `-wal` and `-shm`.
            let path = home.database(&id);
            let writer = Connection::open(&path).unwrap();
            writer
                .execute_batch(&format!("PRAGMA journal_mode=WAL; {NATIVE}"))
                .unwrap();
            writer
                .execute("INSERT INTO steps VALUES (0, 1, 3, x'')", [])
                .unwrap();
            drop(writer);
            settle(&path);
        }
        home
    }

    fn transcript(&self, id: &str) -> PathBuf {
        self.root
            .join("brain")
            .join(id)
            .join(".system_generated/logs/transcript_full.jsonl")
    }

    fn database(&self, id: &str) -> PathBuf {
        self.root.join("conversations").join(format!("{id}.db"))
    }

    /// Antigravity appends an exported step and records it in the conversation database.
    fn append_step(&self, id: &str, step: u64, output: u64) {
        let line = json!({"step_index": step, "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": "2026-06-01T08:10:00Z", "input_tokens": 7, "output_tokens": output});
        let mut transcript = fs::OpenOptions::new()
            .append(true)
            .open(self.transcript(id))
            .unwrap();
        writeln!(transcript, "{line}").unwrap();
        let writer = Connection::open(self.database(id)).unwrap();
        writer
            .execute("INSERT INTO steps VALUES (?1, 1, 3, x'')", [step as i64])
            .unwrap();
    }
}

fn conversation(index: usize) -> String {
    format!("conversation-{index:02}")
}

/// Age the database past the quiet period after its writer closed it.
fn settle(path: &Path) {
    let old = SystemTime::now() - Duration::from_secs(30);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert!(!sidecar(path, "-wal").exists() && !sidecar(path, "-shm").exists());
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn has_event(home: &Home, id: &str) -> bool {
    Connection::open(&home.db)
        .unwrap()
        .query_row("SELECT count(*) FROM events WHERE id = ?1", [id], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
        == 1
}

/// Live passes as the worker runs them: with the paths the file watcher reported, then at
/// the retry time a pass asks for, until `done` or for at most the normal read interval.
fn live(
    store: &mut Store,
    source: &AntigravitySource,
    control: &ReadControl,
    home: &Home,
    changed: Option<&str>,
    done: impl Fn() -> bool,
) -> Duration {
    let started = Instant::now();
    let deadline = started + READ_INTERVAL;
    let mut paths = changed.map(|id| BTreeSet::from([home.transcript(id), home.database(id)]));
    loop {
        let (stats, outcome) = control.run(|| {
            with_watch_paths(paths.take().unwrap_or_default(), &home.snapshots, || {
                sync_live_source(store, source)
            })
        });
        let stats: SyncStats = stats.unwrap();
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);
        if done() {
            return started.elapsed();
        }
        match outcome.retry_at.filter(|at| *at < deadline) {
            Some(at) => std::thread::sleep(at.saturating_duration_since(Instant::now())),
            None => return started.elapsed(),
        }
    }
}

/// One replay pass as the worker runs it, and the time it asked to run again.
fn replay(
    store: &mut Store,
    source: &AntigravitySource,
    control: &ReadControl,
    home: &Home,
    job: ReplayJob,
) -> (ReplayReport, Option<Instant>) {
    let (report, outcome) = control.run(|| {
        with_watch_paths(BTreeSet::new(), &home.snapshots, || {
            run_replay(store, source, job)
        })
    });
    (report.unwrap(), outcome.retry_at)
}

#[test]
fn new_usage_is_recorded_while_a_replay_runs_and_the_replay_finishes() {
    let home = Home::new();
    let mut store = Store::open(&home.db).unwrap();
    let source = AntigravitySource::new(&home.root);
    let control = ReadControl::default();
    let event = |id: &str, step: u64| format!("antigravity:{id}:{step}");

    // Every conversation database is closed between writes. All are read.
    let all_read =
        || (0..CONVERSATIONS).all(|index| has_event(&home, &event(&conversation(index), 1)));
    live(&mut store, &source, &control, &home, None, all_read);
    assert!(all_read(), "closed conversation databases were not read");

    // The state of the user's app: a parser upgrade left the legacy replay pending.
    let version = legacy_parser_version(Harness::Antigravity);
    assert!(version > 0);
    store
        .kv_set(
            "sync.parser_version.antigravity",
            &json!({"version": version, "replay_pending": true, "replay_parsed": false}),
        )
        .unwrap();
    let jobs = prepare_replays(
        &mut store,
        Harness::Antigravity,
        replay_versions(Harness::Antigravity),
    )
    .unwrap();
    let job = ReplayJob::Legacy(version);
    assert!(jobs.contains(&job));

    // Antigravity is writing one conversation: a new step in its transcript and its
    // database written a moment ago. The replay replays every other conversation and
    // waits only for that one.
    let active = conversation(0);
    home.append_step(&active, 5, 9);
    let started = Instant::now();
    let cpu = cpu_time();
    let (first, mut retry) = replay(&mut store, &source, &control, &home, job);
    let first_pass = (started.elapsed(), cpu_time().zip(cpu));
    assert!(first.pending);
    assert_eq!(
        store
            .replay_checkpoint_count(Harness::Antigravity, job)
            .unwrap(),
        CONVERSATIONS as u64 - 1
    );

    // New usage is recorded within the normal interval while the replay is pending.
    let waited = live(&mut store, &source, &control, &home, Some(&active), || {
        has_event(&home, &event(&active, 5))
    });
    assert!(
        has_event(&home, &event(&active, 5)),
        "new step waited for the replay"
    );
    home.append_step(&active, 6, 11);
    live(&mut store, &source, &control, &home, Some(&active), || {
        has_event(&home, &event(&active, 6))
    });
    assert!(has_event(&home, &event(&active, 6)));
    assert!(store
        .needs_timing_replay(Harness::Antigravity, version)
        .unwrap());

    // Once the database is quiet the replay finishes, without starting over.
    settle(&home.database(&active));
    let mut passes = 1;
    let mut report = first;
    let deadline = Instant::now() + Duration::from_secs(120);
    while report.pending && Instant::now() < deadline {
        if let Some(at) = retry {
            std::thread::sleep(at.saturating_duration_since(Instant::now()));
        }
        (report, retry) = replay(&mut store, &source, &control, &home, job);
        passes += 1;
    }
    assert!(
        !report.pending,
        "replay still pending after {passes} passes"
    );
    assert!(passes <= 4, "{passes} replay passes");
    assert_eq!(
        store
            .kv_get::<serde_json::Value>("sync.parser_version.antigravity")
            .unwrap()
            .unwrap()["replay_pending"],
        false
    );
    assert_eq!(
        store
            .replay_checkpoint_count(Harness::Antigravity, job)
            .unwrap(),
        0
    );
    println!(
        "Antigravity replay pass over {CONVERSATIONS} conversations: {:.1} ms wall, {:.1} ms CPU; \
         {passes} passes in all; new step recorded after {:.1} ms",
        first_pass.0.as_secs_f64() * 1000.0,
        first_pass
            .1
            .map_or(0.0, |(after, before)| (after - before).as_secs_f64()
                * 1000.0),
        waited.as_secs_f64() * 1000.0,
    );
}

/// Claude Code sessions: a few finished ones and two that keep growing.
struct Claude {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

const CLAUDE_SESSIONS: [&str; 6] = ["active-a", "active-b", "old-c", "old-d", "old-e", "old-f"];

impl Claude {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let claude = Self { _dir: dir, root };
        for session in CLAUDE_SESSIONS {
            let lines = CLAUDE
                .replace("\"id\":\"", &format!("\"id\":\"{session}-"))
                .replace(
                    "\"sessionId\":\"timing\"",
                    &format!("\"sessionId\":\"{session}\""),
                );
            let path = claude.transcript(session);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, lines).unwrap();
        }
        claude
    }

    fn transcript(&self, session: &str) -> PathBuf {
        self.root
            .join("projects/demo")
            .join(format!("{session}.jsonl"))
    }

    fn append(&self, session: &str, step: u32) -> String {
        let id = format!("{session}-new-{step}");
        let line = json!({"type": "assistant", "sessionId": session, "uuid": id,
            "timestamp": format!("2026-11-26T11:{step:02}:00Z"),
            "message": {"id": id, "model": "claude-demo", "stop_reason": "end_turn",
                "usage": {"input_tokens": 3, "output_tokens": 5}}});
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(self.transcript(session))
            .unwrap();
        writeln!(file, "{line}").unwrap();
        format!("claude:{id}")
    }
}

fn claude_live(
    store: &mut Store,
    source: &ClaudeSource,
    control: &ReadControl,
    done: impl Fn() -> bool,
) {
    let deadline = Instant::now() + READ_INTERVAL;
    loop {
        let (stats, outcome) = control.run(|| sync_live_source(store, source));
        stats.unwrap();
        if done() {
            return;
        }
        match outcome.retry_at.filter(|at| *at < deadline) {
            Some(at) => std::thread::sleep(at.saturating_duration_since(Instant::now())),
            None => return,
        }
    }
}

fn set_pending(store: &mut Store, harness: Harness) -> ReplayJob {
    let version = legacy_parser_version(harness);
    store
        .kv_set(
            &format!("sync.parser_version.{}", harness.as_str()),
            &json!({"version": version, "replay_pending": true, "replay_parsed": false}),
        )
        .unwrap();
    let job = ReplayJob::Legacy(version);
    assert!(prepare_replays(store, harness, replay_versions(harness))
        .unwrap()
        .contains(&job));
    job
}

/// Two Claude sessions are still writing when every replay pass starts. Their new lines
/// are recorded by the live passes, and the replay still finishes. Live and replay passes
/// share one read control, as in the app's worker.
#[test]
fn claude_replay_finishes_while_sessions_keep_growing() {
    let claude = Claude::new();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("tokencup.db");
    let mut store = Store::open(&db).unwrap();
    let source = ClaudeSource::new(&claude.root);
    let control = ReadControl::default();
    let (live_control, replay_control) = (&control, &control);
    let count = |id: &str| {
        Connection::open(&db)
            .unwrap()
            .query_row("SELECT count(*) FROM events WHERE id = ?1", [id], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    claude_live(&mut store, &source, live_control, || {
        count("claude:old-f-timed") == 1
    });
    assert_eq!(count("claude:old-f-timed"), 1);
    let job = set_pending(&mut store, Harness::Claude);

    let mut report = ReplayReport {
        pending: true,
        ..ReplayReport::default()
    };
    let mut passes = 0;
    let mut step = 0;
    let mut written = Vec::new();
    while report.pending && passes < 6 {
        let new = [
            claude.append("active-a", step),
            claude.append("active-b", step),
        ];
        step += 1;
        claude_live(&mut store, &source, live_control, || {
            new.iter().all(|id| count(id) == 1)
        });
        for id in &new {
            assert_eq!(count(id), 1, "{id} waited for the replay");
        }
        // Both sessions write again just before the replay pass.
        written.push(claude.append("active-a", step));
        written.push(claude.append("active-b", step));
        step += 1;
        report = replay_control
            .run(|| run_replay(&mut store, &source, job))
            .0
            .unwrap();
        passes += 1;
    }
    assert!(
        !report.pending,
        "Claude replay still pending after {passes} passes"
    );
    claude_live(&mut store, &source, live_control, || {
        written.iter().all(|id| count(id) == 1)
    });
    for id in &written {
        assert_eq!(count(id), 1);
    }
    assert!(!store
        .needs_timing_replay(Harness::Claude, job_version(job))
        .unwrap());
}

fn job_version(job: ReplayJob) -> u32 {
    match job {
        ReplayJob::Legacy(version) | ReplayJob::Scoped(_, version) => version,
        ReplayJob::LineageBackfill => 27,
    }
}

/// An Antigravity replay that can't finish (one conversation stays busy) holds back
/// neither Claude's new usage nor Claude's own replay in the same database.
#[test]
fn a_waiting_replay_of_one_harness_holds_back_no_other() {
    let home = Home::new();
    let claude = Claude::new();
    let mut store = Store::open(&home.db).unwrap();
    let antigravity = AntigravitySource::new(&home.root);
    let claude_source = ClaudeSource::new(&claude.root);
    let (agy_control, claude_control) = (ReadControl::default(), ReadControl::default());
    let all_read = || {
        (0..CONVERSATIONS)
            .all(|index| has_event(&home, &format!("antigravity:{}:1", conversation(index))))
    };
    live(
        &mut store,
        &antigravity,
        &agy_control,
        &home,
        None,
        all_read,
    );
    claude_live(&mut store, &claude_source, &claude_control, || {
        has_event(&home, "claude:old-f-timed")
    });
    let agy_job = set_pending(&mut store, Harness::Antigravity);
    let claude_job = set_pending(&mut store, Harness::Claude);

    let busy = home.database(&conversation(0));
    let mut claude_report = ReplayReport {
        pending: true,
        ..ReplayReport::default()
    };
    for step in 0..4 {
        // Antigravity keeps writing this conversation, so its replay keeps waiting for it.
        home.append_step(&conversation(0), 10 + u64::from(step), 3);
        let (agy, _) = replay(&mut store, &antigravity, &agy_control, &home, agy_job);
        assert!(agy.pending);
        let new = claude.append("active-a", step);
        claude_live(&mut store, &claude_source, &claude_control, || {
            has_event(&home, &new)
        });
        assert!(has_event(&home, &new));
        if claude_report.pending {
            claude_report = claude_control
                .run(|| run_replay(&mut store, &claude_source, claude_job))
                .0
                .unwrap();
        }
    }
    assert!(!claude_report.pending);
    assert!(store
        .needs_timing_replay(Harness::Antigravity, job_version(agy_job))
        .unwrap());
    assert!(fs::metadata(&busy).is_ok());
}

#[cfg(windows)]
fn cpu_time() -> Option<Duration> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> *mut std::ffi::c_void;
        fn GetThreadTimes(
            thread: *mut std::ffi::c_void,
            creation: *mut u64,
            exit: *mut u64,
            kernel: *mut u64,
            user: *mut u64,
        ) -> i32;
    }
    let (mut creation, mut exit, mut kernel, mut user) = (0, 0, 0, 0);
    // SAFETY: the pseudo-handle is valid and every output is a FILETIME-sized integer.
    let ok = unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    (ok != 0).then(|| Duration::from_nanos((kernel + user) * 100))
}

#[cfg(not(windows))]
fn cpu_time() -> Option<Duration> {
    None
}
