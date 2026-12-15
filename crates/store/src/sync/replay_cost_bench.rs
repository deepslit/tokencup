//! Cost of the 0.1.3 usage replays (Kimi Code, Pi, Oh My Pi) and the 0.1.4 ZCode replay
//! on synthetic sessions.
//!
//! `cargo test -p tokencup-store --release replay_cost -- --ignored --nocapture`
//! Optional: `TOKENCUP_REPLAY_SESSIONS` (default 300) and `TOKENCUP_REPLAY_TURNS` (40).

use super::*;
use std::fmt::Write as _;
use std::path::Path;
use tokencup_collector::{
    common::ReadControl, kimi::KimiSource, omp::OmpSource, pi::PiSource, zcode::ZCodeSource,
    ReplayScope,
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

/// Writes what 0.1.3 stored for ZCode: subagent requests under their own session
/// `c<n>`, with a session row for it.
struct ZcodeLegacy<'a>(&'a mut Store);

impl UsageSink for ZcodeLegacy<'_> {
    fn get_cursor(&self, key: &str) -> ModelResult<Option<FileCursor>> {
        self.0.get_cursor(key)
    }
    fn set_cursor(&mut self, cursor: FileCursor) -> ModelResult<()> {
        self.0.set_cursor(cursor)
    }
    fn upsert_session(&mut self, session: SessionMeta) -> ModelResult<()> {
        self.0.upsert_session(session)
    }
    fn insert_events(&mut self, mut events: Vec<UsageEvent>) -> ModelResult<usize> {
        for event in &mut events {
            if event.is_subagent {
                event.session_id = event.session_id.replacen('s', "c", 1);
                self.0.upsert_session(SessionMeta {
                    harness: Harness::Zcode,
                    session_id: event.session_id.clone(),
                    cwd: None,
                    project_id: None,
                    git_branch: None,
                    title: Some("Worker".into()),
                    started_ms: event.ts_ms,
                    last_active_ms: event.ts_ms,
                    source_path: None,
                })?;
            }
        }
        self.0.insert_events(events)
    }
}

#[test]
#[ignore = "benchmark: builds a synthetic ZCode database"]
fn replay_cost_of_the_0_1_4_zcode_bump() {
    let sessions = env("TOKENCUP_REPLAY_SESSIONS", 300);
    let turns = turns();
    let work = checked(tempfile::tempdir());
    let root = work.path().join("zcode");
    let database = root.join("cli/db/db.sqlite");
    checked(std::fs::create_dir_all(database.parent().unwrap_or(&root)));
    let mut conn = checked(rusqlite::Connection::open(&database));
    checked(conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, directory TEXT, time_created INTEGER,
           time_updated INTEGER, task_type TEXT, parent_id TEXT);
         CREATE TABLE model_usage (id TEXT PRIMARY KEY, provider_id TEXT, model_id TEXT,
           input_tokens INTEGER, output_tokens INTEGER, reasoning_tokens INTEGER,
           cache_read_input_tokens INTEGER, cache_creation_input_tokens INTEGER, duration_ms INTEGER,
           time_to_first_token_ms INTEGER, status TEXT, started_at INTEGER, session_id TEXT,
           message_id TEXT);
         CREATE TABLE part (id TEXT PRIMARY KEY, session_id TEXT, message_id TEXT, data TEXT);
         CREATE INDEX part_message ON part (session_id, message_id);",
    ));
    // Every fourth session starts a subagent that makes a quarter of its requests.
    let start = epoch_ms() - 20 * 86_400_000;
    let tx = checked(conn.transaction());
    let mut children = 0;
    for session in 0..sessions {
        let begin = start + session as i64 * 3_600_000;
        let parent = format!("s{session}");
        let child = format!("c{session}");
        checked(tx.execute(
            "INSERT INTO session VALUES (?1, 'Demo task', ?2, ?3, ?3, 'interactive', NULL)",
            rusqlite::params![parent, format!("/work/demo-{}", session % 7), begin],
        ));
        let spawns = session.is_multiple_of(4);
        if spawns {
            children += 1;
            checked(tx.execute(
                "INSERT INTO session VALUES (?1, 'Worker', NULL, ?2, ?2, 'subagent', ?3)",
                rusqlite::params![child, begin, parent],
            ));
        }
        for turn in 0..turns {
            let owner = if spawns && turn % 4 == 3 {
                &child
            } else {
                &parent
            };
            let message = format!("m{session}-{turn}");
            checked(tx.execute(
                "INSERT INTO model_usage VALUES (?1, 'p', 'GLM-5.3', ?2, 20, 5, 300, 100, 1500,
                   400, 'completed', ?3, ?4, ?5)",
                rusqlite::params![
                    format!("u{session}-{turn}"),
                    1100 + turn as i64,
                    begin + turn as i64 * 60_000,
                    owner,
                    message
                ],
            ));
            checked(tx.execute(
                "INSERT INTO part VALUES (?1, ?2, ?3, '{\"type\":\"tool\",\"tool\":\"read\"}')",
                rusqlite::params![format!("p{session}-{turn}"), owner, message],
            ));
        }
    }
    checked(tx.commit());
    // ZCode stays open, as while it runs: a closed WAL database is read after 2 s quiet.

    let source = ZCodeSource::new(&root);
    let harness = Harness::Zcode;
    let mut store = checked(Store::open(work.path().join("zcode.db")));
    let versions = tokencup_collector::replay_versions(harness);
    assert!(checked(prepare_replays(&mut store, harness, versions)).is_empty());
    let (stats, _) = ReadControl::default().run(|| source.sync(&mut ZcodeLegacy(&mut store)));
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    checked(
        store
            .conn
            .execute("DELETE FROM kv WHERE key = ?", ["sync.parser.usage.zcode"]),
    );
    let count = |store: &Store, sql: &str| -> i64 {
        checked(store.conn.query_row(sql, [], |row| row.get(0)))
    };
    let child_events = "SELECT COUNT(*) FROM events WHERE session_id GLOB 'c*'";
    let child_sessions = "SELECT COUNT(*) FROM sessions WHERE session_id GLOB 'c*'";
    let before = count(&store, "SELECT COUNT(*) FROM events");
    assert_eq!(before, (sessions * turns) as i64);
    assert_eq!(count(&store, child_sessions), children);
    let moved = count(&store, child_events);
    let jobs = checked(prepare_replays(&mut store, harness, versions));
    assert_eq!(jobs, [ReplayJob::Scoped(ReplayScope::Usage, 1)]);

    let started = Instant::now();
    let cpu_before = replay_budget::thread_cpu_time().unwrap_or_default();
    let mut passes = 0;
    loop {
        passes += 1;
        let (report, _) = ReadControl::default().run(|| run_replay(&mut store, &source, jobs[0]));
        if !checked(report).pending {
            break;
        }
        assert!(passes < 1000, "ZCode replay does not finish");
    }
    let cpu = (replay_budget::thread_cpu_time().unwrap_or_default() - cpu_before).as_secs_f64();
    let wall = started.elapsed().as_secs_f64();
    assert_eq!(count(&store, "SELECT COUNT(*) FROM events"), before);
    assert_eq!(count(&store, child_events), 0);
    assert_eq!(count(&store, child_sessions), 0);
    println!("harness requests moved child_sessions MB passes cpu_s wall_s paced_64_s paced_128_s");
    println!(
        "zcode {before} {moved} {children} {:.1} {passes} {cpu:.2} {wall:.2} {:.0} {:.0}",
        dir_bytes(&root) as f64 / 1e6,
        cpu * 64.0,
        cpu * 128.0,
    );
}

// ---- 0.1.4: Antigravity usage 1 (forked conversations) ----

fn agy_id(session: usize) -> String {
    format!("{session:08x}-0000-4000-8000-{session:012x}")
}

fn agy_varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn agy_field(tag: u64, body: &[u8], out: &mut Vec<u8>) {
    agy_varint(tag << 3 | 2, out);
    agy_varint(body.len() as u64, out);
    out.extend_from_slice(body);
}

/// Native step metadata: times, usage and the conversation its generation came from.
fn agy_metadata(step: u64, start_s: i64, source: &str) -> Vec<u8> {
    let time = |seconds: i64| {
        let mut out = Vec::new();
        agy_varint(1 << 3, &mut out);
        agy_varint(seconds as u64, &mut out);
        out
    };
    let mut usage = Vec::new();
    for (field, value) in [(2, 100 + step), (3, 20), (5, 300)] {
        agy_varint(field << 3, &mut usage);
        agy_varint(value, &mut usage);
    }
    let mut reference = Vec::new();
    agy_varint(3 << 3, &mut reference);
    agy_varint(step, &mut reference);
    agy_field(4, source.as_bytes(), &mut reference);
    let mut out = Vec::new();
    agy_field(1, &time(start_s), &mut out);
    agy_field(7, &time(start_s + 2), &mut out);
    agy_field(9, &usage, &mut out);
    agy_field(20, &reference, &mut out);
    out
}

/// One conversation: a transcript and its native database. Every fifth one is a fork
/// of the conversation before it and starts with the first half of its steps.
fn agy_conversation(root: &Path, session: usize, turns: usize, start: i64) -> usize {
    let id = agy_id(session);
    let parent = (session % 5 == 4).then(|| agy_id(session - 1));
    let copied = if parent.is_some() { turns / 2 } else { 0 };
    let mut transcript = String::new();
    let conn = checked(rusqlite::Connection::open(
        root.join("conversations").join(format!("{id}.db")),
    ));
    checked(conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER, metadata BLOB);
         CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);
         BEGIN;",
    ));
    for turn in 0..turns {
        let ts = start + turn as i64 * 60_000;
        let (prompt, reply) = (2 * turn as u64, 2 * turn as u64 + 1);
        let _ = writeln!(
            transcript,
            r#"{{"step_index":{prompt},"type":"USER_INPUT","status":"DONE","created_at":"{}","content":"<USER_REQUEST>{}</USER_REQUEST>"}}"#,
            iso(ts),
            filler(turn)
        );
        let _ = writeln!(
            transcript,
            r#"{{"step_index":{reply},"type":"PLANNER_RESPONSE","status":"DONE","created_at":"{}","model":"gemini-4-neon-high","input_tokens":{},"cache_read_tokens":300,"output_tokens":20,"tool_calls":[{{"id":"call-{turn}","name":"run_command"}}]}}"#,
            iso(ts + 1_000),
            100 + turn
        );
        let source = match &parent {
            Some(parent) if turn < copied => parent.as_str(),
            _ => id.as_str(),
        };
        checked(conn.execute(
            "INSERT INTO steps VALUES (?1, 15, 3, ?2)",
            rusqlite::params![reply as i64, agy_metadata(reply, ts / 1000, source)],
        ));
        let mut response = Vec::new();
        agy_field(19, b"gemini-4-neon", &mut response);
        let mut generation = Vec::new();
        agy_field(1, &response, &mut generation);
        checked(conn.execute(
            "INSERT INTO gen_metadata VALUES (?1, ?2)",
            rusqlite::params![reply as i64, generation],
        ));
    }
    checked(conn.execute_batch("COMMIT;"));
    drop(conn);
    let path = root
        .join("brain")
        .join(&id)
        .join(".system_generated/logs/transcript_full.jsonl");
    checked(std::fs::create_dir_all(path.parent().unwrap_or(root)));
    checked(std::fs::write(&path, transcript));
    copied
}

/// Age every closed conversation database past the quiet period after its writer.
fn agy_settle(root: &Path) {
    let old = std::time::SystemTime::now() - Duration::from_secs(60);
    for entry in checked(std::fs::read_dir(root.join("conversations"))).flatten() {
        let file = checked(std::fs::File::options().write(true).open(entry.path()));
        checked(file.set_modified(old));
    }
}

#[test]
#[ignore = "benchmark: writes a few hundred MB of synthetic conversations"]
fn replay_cost_of_the_0_1_4_antigravity_bump() {
    use tokencup_collector::antigravity::AntigravitySource;

    let sessions = env("TOKENCUP_REPLAY_SESSIONS", 300);
    let turns = turns();
    let work = checked(tempfile::tempdir());
    let root = work.path().join("antigravity");
    checked(std::fs::create_dir_all(root.join("conversations")));
    let start = epoch_ms() - 20 * 86_400_000;
    let mut copied = 0;
    for session in 0..sessions {
        copied += agy_conversation(&root, session, turns, start + session as i64 * 3_600_000);
    }
    let source = AntigravitySource::new(&root);
    let harness = Harness::Antigravity;
    let mut store = checked(Store::open(work.path().join("antigravity.db")));
    let versions = tokencup_collector::replay_versions(harness);
    assert!(checked(prepare_replays(&mut store, harness, versions)).is_empty());
    // What 0.1.3 stored: the native databases were not consulted for forks. Reading
    // before they exist publishes every exported step, the copied ones included.
    let conversations = root.join("conversations");
    let hidden = work.path().join("conversations-hidden");
    checked(std::fs::rename(&conversations, &hidden));
    let stats = source.sync(&mut store);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    checked(std::fs::rename(&hidden, &conversations));
    agy_settle(&root);
    checked(store.conn.execute(
        "DELETE FROM kv WHERE key = ?",
        ["sync.parser.usage.antigravity"],
    ));
    let count = |store: &Store| -> i64 {
        checked(
            store
                .conn
                .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0)),
        )
    };
    let before = count(&store);
    assert_eq!(before, (sessions * turns) as i64);
    let jobs = checked(prepare_replays(&mut store, harness, versions));
    assert_eq!(
        jobs,
        [ReplayJob::Scoped(ReplayScope::Usage, versions.usage)]
    );

    let source = AntigravitySource::new(&root);
    let started = Instant::now();
    let cpu_before = replay_budget::thread_cpu_time().unwrap_or_default();
    let mut passes = 0;
    loop {
        passes += 1;
        let (report, _) = ReadControl::default().run(|| run_replay(&mut store, &source, jobs[0]));
        if !checked(report).pending {
            break;
        }
        assert!(passes < 1000, "Antigravity replay does not finish");
    }
    let cpu = (replay_budget::thread_cpu_time().unwrap_or_default() - cpu_before).as_secs_f64();
    let wall = started.elapsed().as_secs_f64();
    let after = count(&store);
    assert_eq!(after, before - copied as i64);
    println!(
        "harness files MB events_before events_after passes cpu_s wall_s paced_64_s paced_128_s"
    );
    println!(
        "antigravity {sessions} {:.1} {before} {after} {passes} {cpu:.2} {wall:.2} {:.0} {:.0}",
        dir_bytes(&root) as f64 / 1e6,
        cpu * 64.0,
        cpu * 128.0,
    );
}

/// A long conversation whose writer is still open, like one Antigravity is working in:
/// `steps` planner steps, each with a generation record of about `generation` bytes and
/// followed by `tools` tool steps with about 2 KB of metadata.
fn agy_long_conversation(
    root: &Path,
    steps: usize,
    generation: usize,
    tools: usize,
    start: i64,
) -> rusqlite::Connection {
    let id = agy_id(0);
    let conn = checked(rusqlite::Connection::open(
        root.join("conversations").join(format!("{id}.db")),
    ));
    checked(conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER, metadata BLOB);
         CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);
         BEGIN;",
    ));
    let mut transcript = String::new();
    let context = vec![b'x'; generation];
    let output = vec![b'y'; 2048];
    let stride = 2 + tools as u64;
    for turn in 0..steps {
        let ts = start + turn as i64 * 10_000;
        let (prompt, reply) = (stride * turn as u64, stride * turn as u64 + 1);
        for tool in 0..tools as u64 {
            let mut metadata = Vec::new();
            agy_field(30, &output, &mut metadata);
            checked(conn.execute(
                "INSERT INTO steps VALUES (?1, 7, 3, ?2)",
                rusqlite::params![(reply + 1 + tool) as i64, metadata],
            ));
        }
        let _ = writeln!(
            transcript,
            r#"{{"step_index":{prompt},"type":"USER_INPUT","status":"DONE","created_at":"{}","content":"<USER_REQUEST>step {turn}</USER_REQUEST>"}}"#,
            iso(ts),
        );
        let _ = writeln!(
            transcript,
            r#"{{"step_index":{reply},"type":"PLANNER_RESPONSE","status":"DONE","created_at":"{}","model":"gemini-4-neon-high","input_tokens":{},"cache_read_tokens":300,"output_tokens":20}}"#,
            iso(ts + 1_000),
            100 + turn
        );
        checked(conn.execute(
            "INSERT INTO steps VALUES (?1, 15, 3, ?2)",
            rusqlite::params![reply as i64, agy_metadata(reply, ts / 1000, &id)],
        ));
        let mut response = Vec::new();
        agy_field(19, b"gemini-4-neon", &mut response);
        let mut record = Vec::new();
        agy_field(1, &response, &mut record);
        // The request context the generation record carries, which the reader skips.
        agy_field(2, &context, &mut record);
        checked(conn.execute(
            "INSERT INTO gen_metadata VALUES (?1, ?2)",
            rusqlite::params![reply as i64, record],
        ));
    }
    checked(conn.execute_batch("COMMIT;"));
    let path = root
        .join("brain")
        .join(&id)
        .join(".system_generated/logs/transcript_full.jsonl");
    checked(std::fs::create_dir_all(path.parent().unwrap_or(root)));
    checked(std::fs::write(&path, transcript));
    conn
}

/// Passes and time until a long conversation that appears while Antigravity has it open
/// is first published, and until all of its steps are. Passes run when the reader asks
/// for one (or 15 s later, standing in for the writer's file events).
///
/// `cargo test -p tokencup-store --release --lib first_publish -- --ignored --nocapture`
/// Optional: `TOKENCUP_AGY_STEPS` (default 8000), `TOKENCUP_AGY_GENERATION_BYTES` (16384),
/// `TOKENCUP_AGY_TOOL_STEPS` per planner step (3), `TOKENCUP_AGY_SECONDS` (give up after,
/// default 1800).
#[test]
#[ignore = "benchmark: runs for up to half an hour of paced passes"]
fn first_publish_of_a_long_antigravity_conversation() {
    use tokencup_collector::antigravity::AntigravitySource;

    let steps = env("TOKENCUP_AGY_STEPS", 8000);
    let generation = env("TOKENCUP_AGY_GENERATION_BYTES", 16384);
    let tools = env("TOKENCUP_AGY_TOOL_STEPS", 3);
    let limit = Duration::from_secs(env("TOKENCUP_AGY_SECONDS", 1800) as u64);
    let work = checked(tempfile::tempdir());
    let root = work.path().join("antigravity");
    checked(std::fs::create_dir_all(root.join("conversations")));
    let _writer = agy_long_conversation(&root, steps, generation, tools, epoch_ms() - 86_400_000);
    let db_mb = dir_bytes(&root.join("conversations")) as f64 / 1e6;
    let source = AntigravitySource::new(&root);
    let mut store = checked(Store::open(work.path().join("antigravity.db")));
    let control = ReadControl::default();
    let started = std::time::Instant::now();
    let cpu_before = replay_budget::thread_cpu_time().unwrap_or_default();
    let mut passes = 0;
    let mut first = None;
    let events = loop {
        passes += 1;
        let (stats, outcome) = control.run(|| source.sync(&mut store));
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);
        let events: i64 = checked(
            store
                .conn
                .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0)),
        );
        if events > 0 && first.is_none() {
            first = Some((passes, started.elapsed().as_secs_f64(), events));
        }
        if events >= steps as i64 || started.elapsed() >= limit {
            break events;
        }
        let now = std::time::Instant::now();
        let next = outcome
            .retry_at
            .unwrap_or(now + Duration::from_secs(15))
            .min(now + Duration::from_secs(15));
        std::thread::sleep(next.saturating_duration_since(now));
    };
    let cpu = (replay_budget::thread_cpu_time().unwrap_or_default() - cpu_before).as_secs_f64();
    let (first_passes, first_s, first_events) = first.unwrap_or_default();
    println!(
        "steps generation_bytes tool_steps db_mb first_passes first_s first_events \
         all_passes all_s events cpu_s"
    );
    println!(
        "{steps} {generation} {tools} {db_mb:.0} {first_passes} {first_s:.1} {first_events} \
         {passes} {:.1} {events} {cpu:.2}",
        started.elapsed().as_secs_f64()
    );
}
