//! Headless fixture and copied-data measurements. Reports counts and timings only.
//! Run with `cargo run --offline -p tokencup-collector --example hardening -- kit`.
//! For `copies`, point source overrides and the process home at an isolated copy.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use tokencup_collector::common::{read_new_lines, ReadControl};
use tokencup_collector::{
    antigravity::AntigravitySource, claude::ClaudeSource, codebuddy::CodeBuddySource,
    codebuddy_ide::CodeBuddyIdeSource, codex::CodexSource, copilot::CopilotSource, dsh::DshSource,
    gemini::GeminiSource, grokbuild::GrokBuildSource, kimi::KimiSource, mcode::McodeSource,
    omp::OmpSource, opencode::OpenCodeSource, pi::PiSource, qoder::QoderSource,
    workbuddy::WorkBuddySource, zcode::ZCodeSource,
};
use tokencup_model::{Harness, MemorySink, SyncStats, UsageSource};

const LARGE: usize = 256 * 1024 * 1024;

#[cfg(windows)]
fn cpu() -> u64 {
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> *mut std::ffi::c_void;
        fn GetThreadTimes(
            thread: *mut std::ffi::c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }

    let (mut creation, mut exit, mut kernel, mut user) = Default::default();
    // The output buffers are valid for the duration of the call.
    let ok = unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    assert_ne!(ok, 0);
    ((u64::from(kernel.high) << 32) | u64::from(kernel.low))
        + ((u64::from(user.high) << 32) | u64::from(user.low))
}

#[cfg(not(windows))]
fn cpu() -> u64 {
    0
}

#[derive(Default)]
struct PassControl(ReadControl);

impl PassControl {
    fn sync(&self, source: &dyn UsageSource, sink: &mut MemorySink) -> SyncStats {
        self.0.run(|| source.sync(sink)).0
    }
}

fn timed(work: impl FnOnce()) -> (f64, f64) {
    let started = Instant::now();
    let ticks = cpu();
    work();
    (
        (cpu() - ticks) as f64 / 10_000.0,
        started.elapsed().as_secs_f64() * 1_000.0,
    )
}

fn fixture(name: &str) -> Vec<u8> {
    fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures")
            .join(name),
    )
    .unwrap()
}

fn write(root: &Path, local: &str, bytes: &[u8]) -> PathBuf {
    let path = root.join(local);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, bytes).unwrap();
    path
}

struct Case {
    source: Box<dyn UsageSource>,
    path: PathBuf,
    contents: Vec<u8>,
    database: Option<Connection>,
    document: bool,
}

fn text(
    root: &Path,
    source: impl UsageSource + 'static,
    path: &str,
    fixture_name: &str,
    document: bool,
) -> Case {
    let contents = fixture(fixture_name);
    Case {
        source: Box::new(source),
        path: write(root, path, &contents),
        contents,
        database: None,
        document,
    }
}

fn database(root: &Path, source: impl UsageSource + 'static, path: &str, sql: &str) -> Case {
    let path = write(root, path, &[]);
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(std::str::from_utf8(&fixture(sql)).unwrap())
        .unwrap();
    connection
        .execute_batch(
            "CREATE TABLE padding (data BLOB); INSERT INTO padding VALUES (zeroblob(268435456));",
        )
        .unwrap();
    Case {
        source: Box::new(source),
        path,
        contents: Vec::new(),
        database: Some(connection),
        document: false,
    }
}

fn kit_case(mut case: Case) {
    let source = &*case.source;
    let label = source.harness().as_str();
    let mut sink = MemorySink::default();
    let baseline = PassControl::default().sync(source, &mut sink);
    assert!(baseline.errors.is_empty(), "{label}");
    let mut idle_errors = 0;
    let idle = timed(|| {
        let control = PassControl::default();
        for _ in 0..200 {
            let pass = control.sync(source, &mut sink);
            assert_eq!(pass.events_inserted, 0, "{label}");
            idle_errors += pass.errors.len();
        }
    });
    let events = sink.events.clone();
    let mut lock_ms = 0.0;
    let mut cursor_changes_on_lock = 0;
    let cursors = sink.cursors.clone();
    if let Some(db) = &case.database {
        db.execute_batch("INSERT INTO padding VALUES (zeroblob(1)); BEGIN EXCLUSIVE;")
            .unwrap();
        let elapsed = Instant::now();
        PassControl::default().sync(source, &mut sink);
        assert!(elapsed.elapsed() < Duration::from_secs(3), "{label}");
        lock_ms = elapsed.elapsed().as_secs_f64() * 1_000.0;
        assert!(!cursors.is_empty(), "{label}");
        cursor_changes_on_lock = usize::from(sink.cursors != cursors);
        db.execute_batch("COMMIT").unwrap();
    } else if case.document {
        fs::write(&case.path, b"{").unwrap();
        PassControl::default().sync(source, &mut sink);
        assert_eq!(sink.cursors, cursors, "{label}");
        fs::write(&case.path, &case.contents).unwrap();
    } else {
        let mut log = OpenOptions::new().append(true).open(&case.path).unwrap();
        let mut block = vec![b' '; 64 * 1024];
        *block.last_mut().unwrap() = b'\n';
        for _ in 0..LARGE / block.len() {
            log.write_all(&block).unwrap();
        }
    }
    let mut incremental = SyncStats::default();
    let active = timed(|| incremental = PassControl::default().sync(source, &mut sink));
    assert_eq!(incremental.events_inserted, 0, "{label}");
    assert_eq!(sink.events, events, "{label}");
    println!(
        "{label} {} {} {} {:.3} {:.3} {:.3} {:.3} {:.3} {}",
        baseline.events_inserted,
        idle_errors,
        incremental.errors.len(),
        idle.0 / 200.0,
        idle.1 / 200.0,
        active.0,
        active.1,
        lock_ms,
        cursor_changes_on_lock
    );
    assert_eq!(cursor_changes_on_lock, 0, "{label}");
    case.database.take();
}

fn kit() {
    let run = |make: &dyn Fn(&Path) -> Case| {
        let dir = tempfile::tempdir().unwrap();
        kit_case(make(dir.path()));
        dir.close().unwrap();
    };
    let cases: &[fn(&Path) -> Case] = &[
        |r| {
            text(
                r,
                AntigravitySource::new(r),
                "brain/desktop/.system_generated/logs/transcript_full",
                "antigravity/desktop.jsonl",
                false,
            )
        },
        |r| {
            text(
                r,
                ClaudeSource::new(r),
                "projects/demo/session.jsonl",
                "claude/streaming.jsonl",
                false,
            )
        },
        |r| {
            text(
                r,
                CodeBuddySource::new(r),
                "projects/demo/session.jsonl",
                "codebuddy/steps.jsonl",
                false,
            )
        },
        |r| {
            let dir = "account/jetbrains/scope/history/workspace";
            for (path, name) in [
                ("index.json", "workspace.json"),
                ("conv/messages/prompt.json", "prompt.json"),
                ("conv/messages/answer.json", "answer.json"),
            ] {
                write(
                    r,
                    &format!("{dir}/{path}"),
                    &fixture(&format!("codebuddy_ide/{name}")),
                );
            }
            text(
                r,
                CodeBuddyIdeSource::new(r),
                &format!("{dir}/conv/index.json"),
                "codebuddy_ide/conversation.json",
                true,
            )
        },
        |r| {
            text(
                r,
                CodexSource::new(r),
                "sessions/rollout-demo.jsonl",
                "codex/counters-and-tools.jsonl",
                false,
            )
        },
        |r| {
            text(
                r,
                CopilotSource::new(r),
                "session-state/demo/events.jsonl",
                "copilot/usage.jsonl",
                false,
            )
        },
        |r| {
            text(
                r,
                DshSource::new(r),
                "workspace/demo/session.v4.jsonl",
                "dsh/session.v4.jsonl",
                false,
            )
        },
        |r| {
            text(
                r,
                GeminiSource::new(r),
                "tmp/workspace/chats/session-demo.jsonl",
                "gemini/revisions.jsonl",
                false,
            )
        },
        |r| {
            text(
                r,
                GrokBuildSource::new(r),
                "sessions/session-grok/updates.jsonl",
                "grokbuild/updates.jsonl",
                false,
            )
        },
        |r| {
            text(
                r,
                KimiSource::new(r),
                "sessions/workspace/demo/wire.jsonl",
                "kimi/legacy.jsonl",
                false,
            )
        },
        |r| {
            database(
                r,
                McodeSource::new(r),
                "v2/sqlite/runtime-state.sqlite",
                "mcode/runtime-state.sql",
            )
        },
        |r| text(r, OmpSource::new(r), "demo.jsonl", "omp/usage.jsonl", false),
        |r| {
            database(
                r,
                OpenCodeSource::new(r),
                "opencode.db",
                "opencode/mixed.sql",
            )
        },
        |r| {
            text(
                r,
                PiSource::new(r),
                "project/demo.jsonl",
                "pi/usage-carriers.jsonl",
                false,
            )
        },
        |r| {
            text(
                r,
                QoderSource::new(r),
                "projects/demo/session.jsonl",
                "qoder/transcript.jsonl",
                false,
            )
        },
        |r| {
            text(
                r,
                WorkBuddySource::new(r),
                "projects/demo/session.jsonl",
                "workbuddy/requests.jsonl",
                false,
            )
        },
        |r| {
            database(
                r,
                ZCodeSource::new(r),
                "cli/db/db.sqlite",
                "zcode/usage.sql",
            )
        },
    ];
    for make in cases {
        run(make);
    }
}

fn copies() {
    for source in tokencup_collector::default_sources() {
        let mut sink = MemorySink::default();
        let mut warm = SyncStats::default();
        let first = timed(|| warm = PassControl::default().sync(source.as_ref(), &mut sink));
        if warm.files_scanned == 0 {
            continue;
        }
        let mut errors = 0;
        let mut events = 0;
        let pass = timed(|| {
            let control = PassControl::default();
            for _ in 0..100 {
                let stats = control.sync(source.as_ref(), &mut sink);
                errors += stats.errors.len();
                events += stats.events_inserted;
            }
        });
        println!(
            "{} {} {} {} {} {} {:.3} {:.3} {:.3} {:.3}",
            source.harness().as_str(),
            warm.files_scanned,
            warm.events_inserted,
            warm.errors.len(),
            events,
            errors,
            first.0,
            first.1,
            pass.0 / 100.0,
            pass.1 / 100.0
        );
    }
}

fn records(path: &Path) {
    let mut cursor = None;
    let mut oversized = 0;
    let mut skipped = 0;
    let mut batches = 0;
    let control = ReadControl::default();
    let duration = timed(|| loop {
        let (result, outcome) =
            control.run(|| read_new_lines(Harness::Codex, path, cursor.as_ref()));
        let read = result.unwrap();
        oversized += outcome.oversized_records;
        skipped += outcome.skipped_records;
        if read.unchanged {
            break;
        }
        cursor = Some(read.into_cursor());
        batches += 1;
    });
    println!(
        "{batches} {oversized} {skipped} {:.3} {:.3}",
        duration.0, duration.1
    );
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("kit") => kit(),
        Some("copies") => copies(),
        Some("records") => records(Path::new(
            &std::env::args_os().nth(2).expect("copied JSONL"),
        )),
        _ => panic!("expected kit, copies, or records"),
    }
}
