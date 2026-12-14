use super::*;
use crate::antigravity::database::sidecar;
use std::path::PathBuf;

const SCHEMA: &str = include_str!("../../../../../fixtures/antigravity/native.sql");

fn read_steps(path: &Path, session: &str) -> BTreeMap<u64, NativeStep> {
    let mut cursor = Cursor::default();
    planner_steps(
        path,
        &AntigravityInterrupt::default(),
        &mut AntigravityReads::default(),
        session,
        &mut cursor,
        BTreeSet::from([12]),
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

pub(in crate::antigravity) fn insert_step(conn: &Connection, step: i64, session: &str) {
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
            index: 0,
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
    conn.execute("INSERT INTO gen_metadata VALUES (0, ?1)", [data])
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
    insert_step(&writer, 12, "test");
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
    let rows = database::with_snapshot_directory(&directory, || read_steps(&path, "test"));
    assert_eq!(rows[&12].tokens.unwrap().output, 8);
    assert_eq!(rows[&12].generation.latency_ms, Some(1000));
    assert_eq!(rows[&12].generation.ttft_ms, Some(125));
    assert_eq!(
        rows[&12].generation.model.as_deref(),
        Some("gemini-4-hydrogen-high")
    );
    assert!(
        database::with_snapshot_directory(&directory, || read_steps(&path, "fork"))[&12]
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
