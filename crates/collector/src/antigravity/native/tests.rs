use super::*;
use crate::antigravity::database::sidecar;
use std::path::PathBuf;

const SCHEMA: &str = include_str!("../../../../../fixtures/antigravity/native.sql");
const SESSION: &str = "4739ab0b-6e95-4e41-9104-07bbbb50549a";
const FORK: &str = "70cef75b-edce-47b6-8ab2-d9bf3283bed9";

fn read_steps(path: &Path, session: &str) -> BTreeMap<u64, NativeStep> {
    let mut cursor = Cursor::default();
    planner_steps(
        path,
        &AntigravityInterrupt::default(),
        &mut AntigravityReads::default(),
        session,
        &mut cursor,
        BTreeSet::from([12]),
        None,
    )
    .unwrap();
    cursor.steps
}

#[derive(Clone, PartialEq, Message)]
struct FixtureEnvelope {
    #[prost(message, optional, tag = "1")]
    response: Option<FixtureResponse>,
}

#[derive(Clone, PartialEq, Message)]
struct FixtureResponse {
    #[prost(bytes = "vec", tag = "2")]
    irrelevant_payload: Vec<u8>,
    #[prost(message, optional, tag = "11")]
    first_token: Option<ProtoTime>,
    #[prost(message, optional, tag = "12")]
    streaming: Option<ProtoTime>,
    #[prost(string, tag = "19")]
    base: String,
    #[prost(string, tag = "21")]
    tier: String,
}

pub(in crate::antigravity) fn write_db(path: &Path, step: i64, session: &str) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    insert_step(&conn, step, session);
    write_generation(&conn);
}

/// A database whose planner steps came from the given source sessions, with its
/// writer still open in WAL mode, so that every read sees it live.
pub(in crate::antigravity) fn write_steps(path: &Path, steps: &[(i64, &str)]) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    for &(step, source) in steps {
        insert_step(&conn, step, source);
    }
    write_generation(&conn);
    conn
}

pub(in crate::antigravity) fn insert_step(conn: &Connection, step: i64, session: &str) {
    insert_generated_step(conn, step, session, 0);
}

fn insert_generated_step(conn: &Connection, step: i64, session: &str, generation: u64) {
    let metadata = StepMetadata {
        created: Some(ProtoTime {
            seconds: 1_780_387_201,
            nanos: 100_000_000,
        }),
        first_output: Some(ProtoTime {
            seconds: 1_780_387_201,
            nanos: 225_000_000,
        }),
        completed: Some(ProtoTime {
            seconds: 1_780_387_202,
            nanos: 100_000_000,
        }),
        usage: Some(StepUsage {
            input: 17,
            billed_output: 101,
            cache_write: 6,
            cache_read: 12,
            thinking: 3,
            response_output: Some(5),
        }),
        generation: Some(GenerationReference {
            index: generation,
            source_session: session.to_owned(),
        }),
    };
    conn.execute(
        "INSERT INTO steps VALUES (?1, 15, 3, ?2)",
        rusqlite::params![step, metadata.encode_to_vec()],
    )
    .unwrap();
}

fn write_generation(conn: &Connection) {
    write_generation_at(conn, 0);
}

fn write_generation_at(conn: &Connection, index: i64) {
    let data = FixtureEnvelope {
        response: Some(FixtureResponse {
            irrelevant_payload: vec![0x2a; 128 * 1024],
            base: "gemini-flash-worker-agy".into(),
            tier: "gemini-4-hydrogen-high".into(),
            first_token: Some(ProtoTime {
                seconds: 0,
                nanos: 125_000_000,
            }),
            streaming: Some(ProtoTime {
                seconds: 0,
                nanos: 875_000_000,
            }),
        }),
    }
    .encode_to_vec();
    conn.execute(
        "INSERT INTO gen_metadata VALUES (?1, ?2)",
        rusqlite::params![index, data],
    )
    .unwrap();
}

#[test]
fn estimates_latency_from_native_step_timestamps_without_generation_metrics() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("estimated.db");
    write_db(&path, 12, "test");
    let db = Connection::open(&path).unwrap();
    db.execute("DELETE FROM gen_metadata", []).unwrap();
    drop(db);

    let rows = read_steps(&path, "test");
    let timing = &rows[&12].generation;
    assert_eq!(timing.latency_ms, Some(1000));
    assert_eq!(timing.ttft_ms, Some(125));
    assert!(timing.timing_estimated);
}

#[test]
fn reads_committed_wal_without_changing_sqlite_files() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("test #1.db");
    let writer = Connection::open(&path).unwrap();
    writer
        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    writer.execute_batch(SCHEMA).unwrap();
    insert_step(&writer, 12, SESSION);
    write_generation(&writer);
    let files = [path.clone(), sidecar(&path, "-wal"), sidecar(&path, "-shm")];
    let fingerprint = |file: &PathBuf| crate::common::fnv1a64(&std::fs::read(file).unwrap());
    let before = files.each_ref().map(fingerprint);
    // A connection in the writer process can share its writable SQLite WAL index.
    // Exercise the boundary Tokencup uses: a reader in a different process.
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "antigravity::native::tests::wal_reader_process"])
        .env("TOKENCUP_TEST_WAL_PATH", &path)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    assert_eq!(files.each_ref().map(fingerprint), before);
}

#[test]
fn wal_reader_process() {
    let Some(path) = std::env::var_os("TOKENCUP_TEST_WAL_PATH").map(PathBuf::from) else {
        return;
    };
    let directory = path.with_file_name("snapshots");
    let rows = database::with_snapshot_directory(&directory, || read_steps(&path, SESSION));
    assert_eq!(rows[&12].tokens.unwrap().output, 8);
    assert_eq!(rows[&12].generation.latency_ms, Some(1000));
    assert_eq!(rows[&12].generation.ttft_ms, Some(125));
    assert_eq!(
        rows[&12].generation.model.as_deref(),
        Some("gemini-4-hydrogen-high")
    );
    assert!(
        database::with_snapshot_directory(&directory, || read_steps(&path, FORK))[&12]
            .tokens
            .is_none()
    );
    assert!(!directory.exists());
}

#[test]
fn workspace_uris_decode_windows_posix_and_unc_on_any_platform() {
    assert_eq!(
        workspace_path("file:///C:/A%20B/").as_deref(),
        Some("c:/A B")
    );
    assert_eq!(
        workspace_path("file:///home/synthetic/%E8%B7%AF/").as_deref(),
        Some("/home/synthetic/路")
    );
    assert_eq!(
        workspace_path("file://example-host/share/Project").as_deref(),
        Some("//example-host/share/Project")
    );
    assert!(workspace_path("https://example.invalid/project").is_none());
}

fn read_into(path: &Path, session: &str, cursor: &mut Cursor, exported: &[i64]) -> BTreeSet<u64> {
    planner_steps(
        path,
        &AntigravityInterrupt::default(),
        &mut AntigravityReads::default(),
        session,
        cursor,
        exported.iter().copied().collect(),
        None,
    )
    .unwrap()
    .unwrap_or_default()
}

#[test]
fn only_a_different_uuid_marks_a_step_as_copied_from_another_conversation() {
    assert!(!is_foreign(SESSION, SESSION));
    assert!(!is_foreign(SESSION, &SESSION.to_ascii_uppercase()));
    assert!(!is_foreign(SESSION, &format!("{{{SESSION}}}")));
    assert!(!is_foreign(SESSION, &SESSION.replace('-', "")));
    assert!(!is_foreign(SESSION, &format!("urn:uuid:{SESSION}")));
    assert!(is_foreign(SESSION, FORK));
    // Not a UUID: local, whatever the conversation id is.
    for source in [
        "",
        "fork",
        "4739ab0b-6e95-4e41-9104-07bbbb50549",
        "4739ab0b_6e95_4e41_9104_07bbbb50549a",
    ] {
        assert!(!is_foreign(SESSION, source), "{source}");
    }
    // A UUID source in a conversation whose id is not one belongs elsewhere.
    assert!(is_foreign("synthetic", FORK));
}

#[test]
fn copied_fork_steps_have_no_usage_and_the_light_check_finds_them() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("fork.db");
    let mut steps = vec![(1, SESSION), (2, SESSION)];
    steps.extend((3..=12).map(|step| (step, FORK)));
    let _writer = write_steps(&path, &steps);

    let mut cursor = Cursor::default();
    read_into(&path, FORK, &mut cursor, &[1, 2, 3]);
    assert!(cursor.steps[&1].foreign && cursor.steps[&1].tokens.is_none());
    assert!(cursor.steps[&1].generation.model.is_none());
    assert!(!cursor.steps[&3].foreign);
    assert_eq!(cursor.steps[&3].tokens.unwrap().input, 17);

    // The light check reads only metadata and leaves the full cursor alone.
    let check = |from, to| {
        let mut forks = ForkCheck::new(from, to);
        let mut untouched = Cursor::default();
        let read = planner_steps(
            &path,
            &AntigravityInterrupt::default(),
            &mut AntigravityReads::default(),
            FORK,
            &mut untouched,
            BTreeSet::new(),
            Some(&mut forks),
        )
        .unwrap();
        assert!(read.is_some() || !forks.done());
        forks
    };
    let all = check(-1, 12);
    assert_eq!(all.foreign, BTreeSet::from([1, 2]));
    assert!(all.done());
    let rest = check(1, 7);
    assert_eq!(rest.foreign, BTreeSet::from([2]));
    assert_eq!(rest.through, 7);
    // Past the last step: nothing to read, done.
    assert_eq!(check(12, 40).through, 40);
}

#[test]
fn a_late_generation_record_still_names_an_older_finished_step() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("late.db");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    insert_generated_step(&conn, 1, SESSION, 7);
    insert_generated_step(&conn, 2, SESSION, 8);
    // Push both out of the recent tail that is always read again.
    for step in 3..=20 {
        insert_step(&conn, step, SESSION);
    }
    write_generation(&conn);

    let mut cursor = Cursor::default();
    read_into(&path, SESSION, &mut cursor, &[1, 2]);
    assert!(cursor.steps[&1].generation.model.is_none());
    assert!(cursor.steps[&1].generation.timing_estimated);
    assert_eq!(
        cursor.generation_pending.keys().collect::<Vec<_>>(),
        [&1, &2]
    );

    write_generation_at(&conn, 7);
    let changed = read_into(&path, SESSION, &mut cursor, &[1, 2]);
    assert!(changed.contains(&1) && !changed.contains(&2));
    let step = &cursor.steps[&1].generation;
    assert_eq!(step.model.as_deref(), Some("gemini-4-hydrogen-high"));
    assert_eq!(step.latency_ms, Some(1000));
    assert!(!step.timing_estimated);
    assert_eq!(cursor.generation_pending.keys().collect::<Vec<_>>(), [&2]);

    // A record that never arrives is given up after a few reads.
    for _ in 0..GENERATION_ATTEMPTS {
        read_into(&path, SESSION, &mut cursor, &[1, 2]);
    }
    assert!(cursor.generation_pending.is_empty());
}
