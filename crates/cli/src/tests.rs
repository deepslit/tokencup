use std::error::Error;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset, TimeZone};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use tokencup_model::{
    Harness, QuotaSink, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind, TokenCounts,
    UsageEvent, UsageSink,
};
use tokencup_store::Store;

use crate::{db, doctor, input, run_status, status, Cli, MISSING_DB, UNAVAILABLE_DB};
use clap::Parser;

type TestResult = Result<(), Box<dyn Error>>;
const CWD: &str = "/__tokencup_cli_fixture__/demo";

fn now() -> DateTime<FixedOffset> {
    FixedOffset::east_opt(8 * 3600)
        .unwrap()
        .with_ymd_and_hms(2025, 12, 5, 0, 3, 0)
        .unwrap()
}

fn performance_clock() -> DateTime<FixedOffset> {
    now() + chrono::Duration::hours(23)
}

fn event(id: &str, ts_ms: i64, cost: f64, output: u64, cwd: Option<&str>) -> UsageEvent {
    UsageEvent {
        id: id.into(),
        harness: Harness::Claude,
        session_id: "test-session".into(),
        cwd: cwd.map(str::to_owned),
        project_id: None,
        git_branch: None,
        model: "synthetic".into(),
        ts_ms,
        tokens: TokenCounts {
            input: 5,
            output,
            cache_read: 2,
            cache_write: 3,
            cache_write_1h: 4,
            reasoning: output / 2,
        },
        cost_usd: Some(cost),
        latency_ms: None,
        ttft_ms: None,
        timing_estimated: false,
        tool_calls: 0,
        tool_names: Vec::new(),
        is_error: false,
        capture: Default::default(),
        is_subagent: false,
    }
}

fn snapshot(
    harness: Harness,
    account: &str,
    fetched_ms: i64,
    windows: Vec<QuotaWindow>,
) -> QuotaSnapshot {
    QuotaSnapshot {
        harness,
        account_key: account.into(),
        account_label: Some("synthetic-private-label".into()),
        vendor: None,
        provider_id: None,
        plan: None,
        source: QuotaSource::SessionLog,
        fetched_ms,
        windows,
        credits_usd: None,
        error: None,
    }
}

fn window(kind: QuotaWindowKind, label: &str, percent: f64, reset: Option<i64>) -> QuotaWindow {
    QuotaWindow {
        kind,
        label: label.into(),
        used_percent: percent,
        resets_at_ms: reset,
        window_minutes: None,
        scope: None,
    }
}

fn seed_usage(path: &Path) -> Result<Store, Box<dyn Error>> {
    let mut store = Store::open(path)?;
    let ms = now().timestamp_millis();
    let mut other = event("other", ms - 61_000, 9.30, 100, None);
    // Identical session IDs across harnesses are separate sessions.
    other.harness = Harness::Codex;
    store.insert_events(vec![
        event("project", ms - 1_000, 3.10, 10_920, Some(CWD)),
        other,
        event("prior-day", ms - 181_000, 999.0, 999, Some(CWD)),
    ])?;
    Ok(store)
}

#[test]
fn status_uses_saved_calendar_and_can_return_to_system() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("calendar.sqlite");
    let mut store = seed_usage(&path)?;
    let conn = db::open(&path)?;
    let pacific = now().with_timezone(&FixedOffset::west_opt(8 * 3600).unwrap());
    for (zone, expected) in [
        (None, 1011.4),
        (Some("Asia/Shanghai"), 12.4),
        (Some("America/Los_Angeles"), 1011.4),
        (None, 1011.4),
    ] {
        store.kv_set("settings", &json!({"statisticsTimeZone": zone}))?;
        let cost = db::read_status(&conn, pacific, None)?.today_cost_usd;
        assert!((cost - expected).abs() < 1e-8);
    }
    Ok(())
}

#[test]
fn live_speed_counts_only_the_overlapping_part_of_a_request() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("overlap.sqlite");
    let mut store = Store::open(&path)?;
    let mut row = event("slow", now().timestamp_millis() - 30_000, 1.0, 400, None);
    row.latency_ms = Some(40_000);
    store.insert_events(vec![row])?;
    let status = db::read_status(&db::open(&path)?, now(), None)?;
    assert_eq!(status.output_tokens_per_sec, 5.0);
    Ok(())
}

fn seed_quotas(store: &mut Store) -> TestResult {
    use QuotaWindowKind::{FiveHour, Weekly};
    let ms = now().timestamp_millis();
    let reset = ms + 72 * 60_000;
    for entry in [
        snapshot(
            Harness::Claude,
            "private-account-1",
            ms - 3_600_000,
            vec![window(FiveHour, "5h", 96.0, None)],
        ),
        snapshot(
            Harness::Claude,
            "private-account-1",
            ms - 60_000,
            vec![window(FiveHour, "5h", 63.0, Some(reset))],
        ),
        snapshot(
            Harness::Claude,
            "private-account-2",
            ms - 30_000,
            vec![window(Weekly, "Weekly", 65.0, Some(ms - 1))],
        ),
        snapshot(
            Harness::Codex,
            "private-account-1",
            ms - 20_000,
            vec![window(Weekly, "Weekly", 41.0, None)],
        ),
    ] {
        store.record_quota(entry)?;
    }
    Ok(())
}

#[test]
fn line_json_and_template() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tokencup.db");
    let mut store = seed_usage(&path)?;
    seed_quotas(&mut store)?;
    let conn = db::open(&path)?;
    let ms = now().timestamp_millis();

    let global = db::read_status(&conn, now(), None)?;
    assert_eq!(
        global.render("line", false, ms)?,
        "$12.40 today · 5h 37% ↻1h12m · 182 tok/s"
    );

    let data = db::read_status(&conn, now(), Some(CWD))?;
    let project = data.project.as_ref().ok_or("missing project")?;
    assert_eq!(
        data.render("line", false, ms)?,
        "demo $3.10 · today $12.40 · 5h 37% ↻1h12m · 182 tok/s"
    );
    assert_eq!(
        data.render(
            "{today_cost} {quota_5h} {quota_7d} {project} ({project_cost}) {unknown}",
            false,
            ms
        )?,
        "$12.40 5h 37% ↻1h12m 7d 59% demo ($3.10) {unknown}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&data.render("json", true, ms)?)?,
        json!({
            "todayCostUsd": 12.4,
            "todayTokens": 11_048,
            "outputTokensPerSec": 182.0,
            "activeSessions": 2,
            "project": {"id": project.id, "name": "demo", "todayCostUsd": 3.10},
            "quotas": [
                {"harness": "claude", "label": "5h", "usedPercent": 63.0, "resetsAtMs": ms + 72 * 60_000},
                {"harness": "codex", "label": "Weekly", "usedPercent": 41.0, "resetsAtMs": null}
            ],
            "lastEventMs": ms - 1_000
        })
    );
    Ok(())
}

#[test]
fn missing_quota_and_database() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tokencup.db");
    assert_eq!(
        run_status(Some(&path), now(), "json", None, false),
        MISSING_DB
    );
    assert!(!path.exists());
    let mut store = Store::open(&path)?;
    let conn = db::open(&path)?;
    let ms = now().timestamp_millis();
    let empty = db::read_status(&conn, now(), None)?;
    assert_eq!(empty.render("line", false, ms)?, "");
    assert_eq!(
        empty.render("{quota_5h}{quota_7d}{project}{last_event_ms}", false, ms)?,
        ""
    );
    store.insert_events(vec![event("event", ms - 120_000, 2.0, 6, None)])?;
    assert_eq!(
        db::read_status(&conn, now(), None)?.render("line", false, ms)?,
        "$2.00 today"
    );
    let corrupt = dir.path().join("corrupt.db");
    std::fs::write(&corrupt, b"not a SQLite database")?;
    assert_eq!(
        run_status(Some(&corrupt), now(), "line", None, false),
        UNAVAILABLE_DB
    );
    Ok(())
}

#[test]
fn cwd_map_and_resolver_preserve_stored_project_name() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tokencup.db");
    let mut store = seed_usage(&path)?;
    let conn = db::open(&path)?;
    let indexed = db::read_status(&conn, now(), Some(CWD))?
        .project
        .ok_or("missing indexed project")?;
    store.rename_project(&indexed.id, "renamed demo")?;

    for cwd in [
        CWD.to_owned(),
        format!("file://{CWD}"),
        format!("{CWD}/uncached-child"),
    ] {
        let resolved = db::read_status(&conn, now(), Some(&cwd))?
            .project
            .ok_or("cwd did not resolve")?;
        assert_eq!(resolved.id, indexed.id, "{cwd}");
        assert_eq!(resolved.name, "renamed demo");
        assert_eq!(resolved.today_cost_usd, 3.10);
    }
    assert!(
        db::read_status(&conn, now(), Some("/__tokencup_cli_fixture__/different"))?
            .project
            .is_none()
    );
    let split = format!("{CWD}/packages");
    let split_cwd = format!("{split}/indexed-child");
    let uncached_cwd = format!("{split}/uncached-child");
    let other_cwd = "/__tokencup_cli_fixture__/different";
    let ms = now().timestamp_millis();
    store.insert_events(vec![
        event("split", ms, 4.0, 5, Some(&split_cwd)),
        event("other-project", ms, 5.0, 6, Some(other_cwd)),
    ])?;
    store.split_project(&split)?;
    let split = db::read_status(&conn, now(), Some(&uncached_cwd))?
        .project
        .ok_or("missing split project")?;
    assert_eq!(split.today_cost_usd, 4.0);
    let target = db::read_status(&conn, now(), Some(other_cwd))?
        .project
        .ok_or("missing merge target")?;
    store.merge_projects(&[target.id.clone(), split.id], None)?;
    let merged = db::read_status(&conn, now(), Some(&uncached_cwd))?
        .project
        .ok_or("missing merged split project")?;
    assert_eq!(merged.id, target.id);
    assert_eq!(merged.today_cost_usd, 9.0);
    Ok(())
}

#[test]
fn read_only_while_writer_has_uncommitted_wal_changes() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tokencup.db");
    let _store = seed_usage(&path)?;
    let writer = Connection::open(&path)?;
    writer
        .execute_batch("BEGIN IMMEDIATE; UPDATE events SET cost_usd = 1000 WHERE id = 'project'")?;
    let reader = db::open(&path)?;
    assert!(reader.execute("DELETE FROM events", []).is_err());
    assert_eq!(db::read_status(&reader, now(), None)?.today_cost_usd, 12.4);
    writer.execute_batch("ROLLBACK")?;
    Ok(())
}

#[test]
fn quota_colors_respect_thresholds_and_opt_outs() -> TestResult {
    assert!(status::use_color(false, false, true, false));
    assert!(status::use_color(false, false, false, true));
    assert!(!status::use_color(false, false, false, false));
    assert!(!status::use_color(true, false, true, true));
    assert!(!status::use_color(false, true, true, true));

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tokencup.db");
    let mut store = Store::open(&path)?;
    let ms = now().timestamp_millis();
    let reader = db::open(&path)?;
    for (used, left, color) in [
        (79.0, 21, 32),
        (80.0, 20, 33),
        (90.0, 10, 33),
        (90.6, 9, 31),
    ] {
        store.record_quota(snapshot(
            Harness::Claude,
            "a",
            ms,
            vec![window(QuotaWindowKind::FiveHour, "5h", used, None)],
        ))?;
        let data = db::read_status(&reader, now(), None)?;
        assert_eq!(
            data.render("line", true, ms)?,
            format!("\x1b[{color}m5h {left}%\x1b[0m")
        );
    }
    Ok(())
}

#[test]
fn statusline_shows_the_latest_empty_reset_for_the_selected_subscription() -> TestResult {
    use QuotaWindowKind::{FiveHour, Weekly, WeeklyOpus};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tokencup.db");
    let mut store = Store::open(&path)?;
    let ms = now().timestamp_millis();
    let hour = 3_600_000;
    store.record_quota(snapshot(
        Harness::Claude,
        "a",
        ms,
        vec![
            window(FiveHour, "5h", 99.6, Some(ms + 3 * hour)),
            window(Weekly, "Weekly", 100.0, Some(ms + 2 * hour)),
            window(WeeklyOpus, "Opus weekly", 100.0, Some(ms + 50 * hour)),
        ],
    ))?;
    store.record_quota(snapshot(
        Harness::Codex,
        "b",
        ms,
        vec![window(FiveHour, "5h", 100.0, Some(ms + 5 * hour))],
    ))?;
    let reader = db::open(&path)?;
    let data = db::read_status(&reader, now(), None)?;
    assert_eq!(data.render("line", false, ms)?, "7d 0% · 5h ↻3h00m");
    assert_eq!(
        data.render("{quota_5h} · {quota_7d}", false, ms)?,
        "5h 0% ↻3h00m · 7d 0%"
    );
    Ok(())
}

#[test]
fn stdin_payloads_prefer_workspace_and_ignore_unrecognized_input() {
    let claude = br#"{"cwd":"/old","workspace":{"current_dir":"/new"},"model":{"id":"synthetic"}}"#;
    assert_eq!(
        input::read(&claude[..]).and_then(|ctx| ctx.cwd).as_deref(),
        Some("/new")
    );
    let fallback = br#"{"cwd":"/old","workspace":{"current_dir":""}}"#;
    assert_eq!(
        input::read(&fallback[..])
            .and_then(|ctx| ctx.cwd)
            .as_deref(),
        Some("/old")
    );
    assert!(input::read(&b"{broken json"[..]).is_none());
    assert!(input::read(&br#"{"other":"data"}"#[..]).is_none());
}

#[test]
fn doctor_reports_schema_counts_and_age_without_account_values() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tokencup.db");
    let mut store = seed_usage(&path)?;
    seed_quotas(&mut store)?;
    let conn =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let report = doctor::report(Some(&path), now().timestamp_millis());
    assert!(report
        .lines()
        .any(|line| line == format!("Schema version: {version}")));
    assert!(report.contains("Last event: 2025-12-04T16:02:59+00:00"));
    assert!(report
        .lines()
        .any(|line| line.starts_with("  claude:") && line.ends_with(" / 2")));
    assert!(report.contains("claude account 1: 0h 1m 0s ago"));
    assert!(report.contains("claude account 2: 0h 0m 30s ago"));
    assert!(report.contains("codex account 1: 0h 0m 20s ago"));
    assert!(!report.contains("private-account"));
    assert!(!report.contains("synthetic-private-label"));
    Ok(())
}

// Run the real status entry point in a fresh process with an injected path,
// leaving platform app data and the public CLI interface alone.
#[test]
fn status_child() -> TestResult {
    let Some(path) = std::env::var_os("B8_TEST_DB") else {
        return Ok(());
    };
    let mut args = vec!["tokencup".into(), "status".into()];
    if let Ok(cwd) = std::env::var("B8_TEST_CWD") {
        args.extend(["--cwd".into(), cwd]);
    }
    let crate::Command::Status {
        format,
        cwd,
        no_color,
    } = Cli::try_parse_from(args)?.command
    else {
        return Err("expected status".into());
    };
    let clock = if std::env::var_os("B8_TEST_PERF_CLOCK").is_some() {
        performance_clock()
    } else {
        now()
    };
    println!(
        "{}",
        run_status(
            Some(Path::new(&path)),
            clock,
            &format,
            cwd.as_deref(),
            no_color
        )
    );
    Ok(())
}

fn child(path: &Path) -> Result<Command, std::io::Error> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["--exact", "tests::status_child", "--nocapture"])
        .env("B8_TEST_DB", path)
        .env_remove("B8_TEST_CWD")
        .env_remove("B8_TEST_PERF_CLOCK")
        .env_remove("NO_COLOR");
    Ok(command)
}

#[test]
fn pipe_input_does_not_require_eof_or_block_when_idle() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tokencup.db");
    let mut store = seed_usage(&path)?;
    seed_quotas(&mut store)?;
    for (payload, cwd, expect_project, expect_color) in [
        (None, None, false, false),
        (Some(format!("{{\"cwd\":\"{CWD}\"}}")), None, true, true),
        (
            Some(format!("{{\"cwd\":\"{CWD}\"}}")),
            Some("/__tokencup_cli_fixture__/different"),
            false,
            true,
        ),
    ] {
        let mut command = child(&path)?;
        if let Some(cwd) = cwd {
            command.env("B8_TEST_CWD", cwd);
        }
        let mut process = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut pipe = process.stdin.take().ok_or("missing child stdin")?;
        if let Some(payload) = payload {
            pipe.write_all(payload.as_bytes())?;
        }
        // Generous: the child is a debug test binary and CI machines are busy; the CLI itself waits <= 50 ms.
        let deadline = Instant::now() + Duration::from_millis(3000);
        while process.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                process.kill()?;
                process.wait()?;
                return Err("status blocked on an open stdin pipe".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let output = process.wait_with_output()?;
        drop(pipe);
        assert!(output.status.success());
        let output = String::from_utf8(output.stdout)?;
        assert_eq!(output.contains("demo $3.10"), expect_project, "{output}");
        assert_eq!(output.contains("\x1b[32m5h"), expect_color, "{output}");
        assert!(output.contains("$12.40"), "{output}");
    }
    Ok(())
}

#[test]
#[ignore = "builds a year of events and snapshots, then times cold processes with warm disk cache"]
fn year_of_usage_status_performance() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tokencup.db");
    let store = seed_usage(&path)?;
    drop(store);
    let conn = Connection::open(&path)?;
    let ms = performance_clock().timestamp_millis();
    conn.execute(
        "WITH RECURSIVE sequence(value) AS (
            VALUES (1) UNION ALL SELECT value + 1 FROM sequence WHERE value < 365000
         )
         INSERT INTO events (id, harness, session_id, cwd, model, ts_ms, input, output, cache_read,
             cache_write, cache_write_1h, reasoning, cost_usd, timing_estimated, tool_calls, tool_names,
             is_error, is_subagent, local_date, local_hour, weekday, cache_savings_usd, priced, project_id)
         SELECT 'perf-' || value, harness, 'session-' || (value / 30), cwd, model, ?1 - value * 86400,
             input, 120, cache_read, cache_write, cache_write_1h, 0, 0.02, 0, 0, '[]',
             0, 0, date((?1 - value * 86400) / 1000, 'unixepoch', '+8 hours'), 0, 0, 0, 1, project_id
         FROM events, sequence WHERE id = 'project'",
        [ms],
    )?;
    let quota = serde_json::to_string(&snapshot(
        Harness::Claude,
        "test-a",
        ms,
        vec![window(QuotaWindowKind::FiveHour, "5h", 63.0, None)],
    ))?;
    let codex = serde_json::to_string(&snapshot(
        Harness::Codex,
        "test-b",
        ms,
        vec![window(QuotaWindowKind::Weekly, "Weekly", 41.0, None)],
    ))?;
    conn.execute(
        "WITH RECURSIVE sequence(value) AS (
            VALUES (0) UNION ALL SELECT value + 1 FROM sequence WHERE value < 105119
         )
         INSERT INTO quota_snapshots (harness, account_key, fetched_ms, source, payload, max_used_percent)
         SELECT 'claude', 'test-a', ?1 - value * 300000, 'session_log', ?2, 63 FROM sequence
         UNION ALL SELECT 'codex', 'test-b', ?1 - value * 300000, 'session_log', ?3, 41 FROM sequence",
        params![ms, quota, codex],
    )?;
    drop(conn);

    let mut command = child(&path)?;
    command
        .env("B8_TEST_CWD", CWD)
        .env("B8_TEST_PERF_CLOCK", "1")
        .stdin(Stdio::null());
    assert!(command.output()?.status.success());
    let mut durations = Vec::new();
    for _ in 0..11 {
        let start = Instant::now();
        let output = command.output()?;
        durations.push(start.elapsed());
        let stdout = String::from_utf8(output.stdout)?;
        assert!(output.status.success() && stdout.contains("5h 37%"));
    }
    durations.sort_unstable();
    eprintln!(
        "status on 365,003 events and 210,240 snapshots: min {:?}, median {:?}, max {:?}",
        durations[0], durations[5], durations[10]
    );
    assert!(durations[5] < Duration::from_millis(50));
    Ok(())
}
