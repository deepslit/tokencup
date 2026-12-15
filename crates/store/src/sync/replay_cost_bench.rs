//! Cost of the 0.1.3 usage replays (Kimi Code, Pi, Oh My Pi) on synthetic sessions.
//!
//! `cargo test -p tokencup-store --release replay_cost -- --ignored --nocapture`
//! Optional: `TOKENCUP_REPLAY_SESSIONS` (default 300) and `TOKENCUP_REPLAY_TURNS` (40).

use super::*;
use std::fmt::Write as _;
use std::path::Path;
use tokencup_collector::{
    common::ReadControl, kimi::KimiSource, omp::OmpSource, pi::PiSource, ReplayScope,
};

fn checked<T, E: std::fmt::Debug>(value: Result<T, E>) -> T {
    value.unwrap_or_else(|error| panic!("benchmark setup or operation failed: {error:?}"))
}

fn env(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// About 3 KB of text per turn, like a short tool result.
fn filler(seed: usize) -> String {
    let mut text = String::new();
    while text.len() < 3000 {
        let _ = write!(text, "line {seed} of synthetic tool output; ");
    }
    text
}

fn iso(ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .map(|time| time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

/// A Pi or Oh My Pi session. Oh My Pi repeats one response; every third Pi session
/// writes 1-hour cache.
fn pi_session(harness: Harness, session: usize, turns: usize, start: i64) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        r#"{{"type":"session","version":3,"id":"s{session}","timestamp":"{}","cwd":"/home/user/work/demo-{}"}}"#,
        iso(start),
        session % 7
    );
    let one_hour = harness == Harness::Pi && session.is_multiple_of(3);
    for turn in 0..turns {
        let ts = start + turn as i64 * 60_000;
        let text = filler(turn);
        let _ = writeln!(
            out,
            r#"{{"type":"message","id":"u{turn}","timestamp":"{}","message":{{"role":"user","content":[{{"type":"text","text":"{text}"}}],"timestamp":{ts}}}}}"#,
            iso(ts)
        );
        let usage = if one_hour {
            format!(
                r#""usage":{{"input":{},"output":20,"cacheRead":300,"cacheWrite":700,"cacheWrite1h":400}}"#,
                100 + turn
            )
        } else {
            format!(
                r#""usage":{{"input":{},"output":20,"cacheRead":300,"cacheWrite":700}}"#,
                100 + turn
            )
        };
        let assistant = |id: &str, at: i64| {
            format!(
                r#"{{"type":"message","id":"{id}","timestamp":"{}","message":{{"role":"assistant","content":[{{"type":"text","text":"Done {turn}."}}],"api":"openai-completions","provider":"demo","model":"demo-model",{usage},"stopReason":"stop","timestamp":{},"responseId":"resp-{session}-{turn}"}}}}"#,
                iso(at),
                ts + 1_000
            )
        };
        let _ = writeln!(out, "{}", assistant(&format!("a{turn}"), ts + 1_500));
        if harness == Harness::Omp && turn == turns / 2 {
            let _ = writeln!(out, "{}", assistant(&format!("r{turn}"), ts + 1_507));
        }
    }
    out
}

fn kimi_wire(turns: usize, start: i64) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        r#"{{"type":"metadata","protocol_version":"1.5","created_at":{start},"min_protocol_version":"1.5"}}"#
    );
    for turn in 0..turns {
        let ts = start + turn as i64 * 60_000;
        let text = filler(turn);
        let usage = format!(
            r#"{{"inputOther":{},"output":20,"inputCacheRead":300,"inputCacheCreation":0}}"#,
            100 + turn
        );
        let _ = writeln!(
            out,
            r#"{{"type":"turn.prompt","agentId":"main","input":[{{"type":"text","text":"prompt {turn}"}}],"origin":{{"kind":"user"}},"promptId":"p{turn}","turnId":{turn},"trigger":"normal","time":{ts}}}"#
        );
        let _ = writeln!(
            out,
            r#"{{"type":"context.append_loop_event","agentId":"main","event":{{"type":"step.begin","uuid":"step-{turn}","turnId":"{turn}","step":1}},"time":{}}}"#,
            ts + 100
        );
        let _ = writeln!(
            out,
            r#"{{"type":"usage.record","agentId":"main","model":"__kimi_env_model__","usage":{usage},"usageScope":"turn","time":{}}}"#,
            ts + 300
        );
        let _ = writeln!(
            out,
            r#"{{"type":"context.append_loop_event","agentId":"main","event":{{"type":"content.part","uuid":"part-{turn}","turnId":"{turn}","step":1,"stepUuid":"step-{turn}","block":0,"part":{{"type":"text","text":"{text}"}},"startedAt":{},"durationMs":0}},"time":{}}}"#,
            ts + 290,
            ts + 301
        );
        let _ = writeln!(
            out,
            r#"{{"type":"context.append_loop_event","agentId":"main","event":{{"type":"step.end","uuid":"step-{turn}","turnId":"{turn}","step":1,"finishReason":"end_turn","usage":{usage},"llmFirstTokenLatencyMs":150,"llmStreamDurationMs":40,"messageId":"msg-{turn}","providerFinishReason":"completed","rawFinishReason":"stop"}},"time":{}}}"#,
            ts + 302
        );
        let _ = writeln!(
            out,
            r#"{{"type":"turn.ended","agentId":"main","turnId":{turn},"reason":"completed","durationMs":300,"modelSteps":[{{"model":"demo-provider-model","provider":"openai","step":1,"role":"step"}}],"continuation":"none","time":{}}}"#,
            ts + 303
        );
    }
    out
}

/// Writes what 0.1.2 stored: Kimi under the alias, Pi without the 1-hour split and
/// Oh My Pi with the repeated response as its own row.
struct Legacy<'a>(&'a mut Store);

impl UsageSink for Legacy<'_> {
    fn get_cursor(&self, key: &str) -> ModelResult<Option<FileCursor>> {
        self.0.get_cursor(key)
    }
    fn set_cursor(&mut self, cursor: FileCursor) -> ModelResult<()> {
        self.0.set_cursor(cursor)
    }
    fn upsert_session(&mut self, session: SessionMeta) -> ModelResult<()> {
        self.0.upsert_session(session)
    }
    fn insert_events(&mut self, events: Vec<UsageEvent>) -> ModelResult<usize> {
        let mut stored = Vec::with_capacity(events.len());
        for mut event in events {
            match event.harness {
                Harness::Kimi => event.model = "__kimi_env_model__".into(),
                Harness::Pi => {
                    event.tokens.cache_write += event.tokens.cache_write_1h;
                    event.tokens.cache_write_1h = 0;
                }
                Harness::Omp if event.id.ends_with(&format!(":a{}", turns() / 2)) => {
                    let mut repeat = event.clone();
                    repeat.id = format!("{}-repeat", event.id);
                    repeat.ts_ms += 7;
                    stored.push(repeat);
                }
                _ => {}
            }
            stored.push(event);
        }
        self.0.insert_events(stored)
    }
}

fn turns() -> usize {
    env("TOKENCUP_REPLAY_TURNS", 40)
}

fn dir_bytes(root: &Path) -> u64 {
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| match entry.metadata() {
            Ok(meta) if meta.is_dir() => dir_bytes(&entry.path()),
            Ok(meta) => meta.len(),
            Err(_) => 0,
        })
        .sum()
}

#[test]
#[ignore = "benchmark: writes a few hundred MB of synthetic sessions"]
fn replay_cost_of_the_0_1_3_usage_bumps() {
    let sessions = env("TOKENCUP_REPLAY_SESSIONS", 300);
    let turns = turns();
    let work = checked(tempfile::tempdir());
    let start = epoch_ms() - 20 * 86_400_000;
    let cases: [(Harness, Box<dyn UsageSource>); 3] = [
        (
            Harness::Kimi,
            Box::new(KimiSource::new(work.path().join("kimi"))),
        ),
        (Harness::Pi, Box::new(PiSource::new(work.path().join("pi")))),
        (
            Harness::Omp,
            Box::new(OmpSource::new(work.path().join("omp"))),
        ),
    ];
    println!(
        "harness files MB events_before events_after passes cpu_s wall_s paced_64_s paced_128_s"
    );
    for (harness, source) in cases {
        let root = match harness {
            Harness::Kimi => work.path().join("kimi"),
            Harness::Pi => work.path().join("pi"),
            _ => work.path().join("omp"),
        };
        for session in 0..sessions {
            let begin = start + session as i64 * 3_600_000;
            let (path, text) = match harness {
                Harness::Kimi => (
                    root.join(format!("sessions/ws{}/s{session}/wire.jsonl", session % 7)),
                    kimi_wire(turns, begin),
                ),
                _ => (
                    root.join(format!("--work-demo-{}--/s{session}.jsonl", session % 7)),
                    pi_session(harness, session, turns, begin),
                ),
            };
            checked(std::fs::create_dir_all(path.parent().unwrap_or(&root)));
            checked(std::fs::write(&path, text));
        }
        let mut store = checked(Store::open(
            work.path().join(format!("{}.db", harness.as_str())),
        ));
        let versions = tokencup_collector::replay_versions(harness);
        assert!(checked(prepare_replays(&mut store, harness, versions)).is_empty());
        let stats = source.sync(&mut Legacy(&mut store));
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);
        checked(store.conn.execute(
            "DELETE FROM kv WHERE key = ?",
            [format!("sync.parser.usage.{}", harness.as_str())],
        ));
        let count = |store: &Store| -> i64 {
            checked(
                store
                    .conn
                    .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0)),
            )
        };
        let before = count(&store);
        assert!(
            before >= (sessions * turns) as i64,
            "{harness:?}: {before} rows"
        );
        let jobs = checked(prepare_replays(&mut store, harness, versions));
        assert_eq!(
            jobs,
            [ReplayJob::Scoped(ReplayScope::Usage, versions.usage)]
        );

        let started = Instant::now();
        let cpu_before = replay_budget::thread_cpu_time().unwrap_or_default();
        let mut passes = 0;
        loop {
            passes += 1;
            let (report, _) =
                ReadControl::default().run(|| run_replay(&mut store, source.as_ref(), jobs[0]));
            if !checked(report).pending {
                break;
            }
            assert!(passes < 1000, "{harness:?} replay does not finish");
        }
        let cpu = (replay_budget::thread_cpu_time().unwrap_or_default() - cpu_before).as_secs_f64();
        let wall = started.elapsed().as_secs_f64();
        let after = count(&store);
        match harness {
            Harness::Omp => assert_eq!(after, before - sessions as i64),
            _ => assert_eq!(after, before),
        }
        let (aliased, one_hour): (i64, i64) = checked(store.conn.query_row(
            "SELECT COUNT(*) FILTER (WHERE model = '__kimi_env_model__'),
                    COUNT(*) FILTER (WHERE cache_write_1h = 400 AND cache_write = 300)
             FROM events",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ));
        assert_eq!(aliased, 0);
        if harness == Harness::Pi {
            assert_eq!(one_hour, (sessions.div_ceil(3) * turns) as i64);
        }
        println!(
            "{} {} {:.1} {before} {after} {passes} {cpu:.2} {wall:.2} {:.0} {:.0}",
            harness.as_str(),
            sessions,
            dir_bytes(&root) as f64 / 1e6,
            cpu * 64.0,
            cpu * 128.0,
        );
    }
}
