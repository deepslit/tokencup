use std::path::Path;

use rusqlite::Connection;
use tokencup_collector::history::{Cursor, Page, Row, Source, Unit, SOURCES};
use tokencup_model::{Harness, SessionMeta, SessionQuery, TimeRange, TokenCounts, UsageEvent};
use tokencup_pricing::PriceTable;

use crate::{Store, StoreResult};

const TS: i64 = 1_792_058_400_000;
const RANGE: TimeRange = TimeRange {
    from_ms: 0,
    to_ms: 2_000_000_000_000,
};

fn event(id: &str, session: &str, amount: u64) -> UsageEvent {
    UsageEvent {
        id: id.into(),
        harness: Harness::Claude,
        session_id: session.into(),
        cwd: None,
        project_id: None,
        git_branch: None,
        model: "claude-sonnet-4-5".into(),
        ts_ms: TS,
        tokens: TokenCounts {
            input: amount,
            ..Default::default()
        },
        cost_usd: None,
        latency_ms: None,
        ttft_ms: None,
        timing_estimated: true,
        tool_calls: 0,
        tool_names: vec![],
        is_error: false,
        capture: Default::default(),
        is_subagent: false,
    }
}

fn row(source: &str, rank: u8, amount: u64) -> Row {
    let id = format!("{source}:fixture");
    Row {
        event: event(&id, "shared", amount),
        unit: match rank {
            2 | 3 => Unit::Session { rank },
            4 => Unit::Message,
            _ => Unit::Bucket {
                end_ms: TS + 3_600_000,
                unmodelled: false,
                replace: true,
            },
        },
        message_id: (rank <= 4).then(|| "msg_fixture".into()),
    }
}

fn apply(store: &mut Store, source: &str, rows: Vec<Row>) -> StoreResult<()> {
    store.apply_history_page(
        source,
        Page {
            part: "main",
            rows,
            position: None,
            skipped: 0,
            reset: false,
            complete: true,
        },
        &Cursor::default(),
    )?;
    Ok(())
}

fn totals(store: &Store) -> StoreResult<(u64, u64)> {
    Ok(store
        .subscription_usage_by_model(RANGE)?
        .iter()
        .fold((0, 0), |(tokens, rows), row| {
            (tokens + row.tokens.total(), rows + row.requests)
        }))
}

#[test]
fn tracker_base_totals_cover_all_native_tiers() -> StoreResult<()> {
    let mut store = Store::open_in_memory()?;
    apply(&mut store, "codeburn", vec![row("codeburn", 5, 30)])?;
    for (index, suffix) in [" [Standard]", " [Fast]", " [Fast?]"].iter().enumerate() {
        let mut native = event(&format!("native-{index}"), "session", 10);
        native.model.push_str(suffix);
        store.write_events(vec![native])?;
        assert_eq!(totals(&store)?.0, 30);
    }
    assert_eq!(totals(&store)?, (30, 3));
    Ok(())
}

#[test]
fn claude_otel_is_idempotent_and_yields_to_native_sessions() -> StoreResult<()> {
    let mut store = Store::open_in_memory()?;
    let a = event("claude-otel:a", "shared", 10);
    let b = event("claude-otel:b", "shared", 20);
    let c = event("claude-otel:c", "other", 50);
    let rows = [a.clone(), a, b, c];
    assert_eq!(store.record_otel(&rows)?.inserted, 3);
    assert!(!store.record_otel(&rows)?.changed());
    assert_eq!(totals(&store)?, (80, 3));
    apply(&mut store, "cc-switch", vec![row("cc-switch", 2, 30)])?;
    assert_eq!(totals(&store)?, (80, 2));
    store.clear_history_source("cc-switch")?;
    assert_eq!(totals(&store)?, (80, 3));
    store.write_events(vec![event("claude:msg_native", "shared", 33)])?;
    assert_eq!(totals(&store)?, (83, 2));
    assert!(!store.record_otel(&rows)?.changed());
    assert_eq!(totals(&store)?, (83, 2));
    let mut native_first = Store::open_in_memory()?;
    native_first.write_events(vec![event("claude:msg_native", "shared", 33)])?;
    assert_eq!(native_first.record_otel(&rows)?.inserted, 1);
    assert_eq!(totals(&native_first)?, (83, 2));
    Ok(())
}

#[test]
fn codex_otel_never_adds_to_native_or_crosses_harnesses() -> StoreResult<()> {
    let mut store = Store::open_in_memory()?;
    let codex = |id, amount| UsageEvent {
        harness: Harness::Codex,
        model: "gpt-5.4".into(),
        ..event(id, "shared", amount)
    };
    let rows = [
        codex("codex-otel:one", 10),
        codex("codex-otel:two", 20),
        event("claude-otel:one", "shared", 40),
    ];
    assert_eq!(store.record_otel(&rows)?.inserted, 3);
    assert!(!store.record_otel(&rows)?.changed());
    assert_eq!(totals(&store)?, (70, 3));
    store.write_events(vec![codex("codex:native", 31)])?;
    assert_eq!(totals(&store)?, (71, 2));
    assert_eq!(store.history_source_usage("codex-otel")?.events, 0);
    assert_eq!(store.history_source_usage("claude-otel")?.events, 1);
    assert!(!store
        .record_otel(&[codex("codex-otel:late", 100)])?
        .changed());
    assert_eq!(totals(&store)?, (71, 2));
    Ok(())
}

#[test]
fn every_rank_pair_and_catch_up() -> StoreResult<()> {
    let ranks = [
        "collector",
        "cc-switch",
        "token-monitor",
        "claude-monitor",
        "codeburn",
    ];
    for high in 1..=4 {
        for low in high + 1..=5 {
            let mut store = Store::open_in_memory()?;
            apply(
                &mut store,
                ranks[low - 1],
                vec![row(ranks[low - 1], low as u8, 10)],
            )?;
            assert_eq!(totals(&store)?, (10, 1));
            if high == 1 {
                store.write_events(vec![event("claude:msg_fixture", "shared", 10)])?;
            } else {
                apply(
                    &mut store,
                    ranks[high - 1],
                    vec![row(ranks[high - 1], high as u8, 10)],
                )?;
            }
            assert_eq!(totals(&store)?, (10, 1));
            assert_eq!(store.history_source_usage(ranks[low - 1])?.events, 0);
        }
    }
    Ok(())
}

#[test]
fn same_rank_prefers_row_count_then_registry_and_restores_when_disabled() -> StoreResult<()> {
    let mut store = Store::open_in_memory()?;
    apply(&mut store, "magpie", vec![row("magpie", 2, 30)])?;
    apply(&mut store, "cc-switch", vec![row("cc-switch", 2, 20)])?;
    assert_eq!(totals(&store)?, (20, 1));
    let mut extra = row("magpie", 2, 15);
    extra.event.id.push_str("-second");
    apply(&mut store, "magpie", vec![extra.clone()])?;
    assert_eq!(totals(&store)?, (45, 2));
    assert_eq!(
        store.sessions(&SessionQuery {
            limit: 10,
            ..Default::default()
        })?[0]
            .imported_from
            .as_deref(),
        Some("magpie")
    );
    store.clear_history_source("magpie")?;
    assert_eq!(totals(&store)?, (20, 1));
    for _ in 0..2 {
        apply(
            &mut store,
            "magpie",
            vec![row("magpie", 2, 30), extra.clone()],
        )?;
        assert_eq!(totals(&store)?, (45, 2));
    }
    Ok(())
}

#[test]
fn collector_metadata_waits_for_usage_before_claiming_a_session() -> StoreResult<()> {
    let mut store = Store::open_in_memory()?;
    let collector = event("collector", "shared", 70);
    let metadata = SessionMeta {
        harness: collector.harness,
        session_id: collector.session_id.clone(),
        started_ms: TS,
        last_active_ms: TS,
        cwd: None,
        project_id: None,
        git_branch: None,
        title: None,
        source_path: None,
    };
    store.write_session(metadata.clone())?;
    apply(&mut store, "cc-switch", vec![row("cc-switch", 2, 50)])?;
    store.write_session(metadata)?;
    assert_eq!(totals(&store)?, (50, 1));
    let before = store.collected_history_revision();
    store.write_events(vec![collector.clone()])?;
    assert_eq!(totals(&store)?, (70, 1));
    assert_eq!(store.history_source_usage("cc-switch")?.events, 0);
    let after = store.collected_history_revision();
    assert_ne!(after, before);
    store.write_events(vec![collector])?;
    store.write_events(vec![event("unrelated", "unrelated", 20)])?;
    assert_eq!(store.collected_history_revision(), after);
    Ok(())
}

#[test]
fn bucket_uses_largest_total_and_recomputes_scalar_shortfall() -> StoreResult<()> {
    let mut store = Store::open_in_memory()?;
    apply(&mut store, "codeburn", vec![row("codeburn", 5, 50)])?;
    apply(&mut store, "tokentracker", vec![row("tokentracker", 5, 40)])?;
    assert_eq!(totals(&store)?, (50, 1));
    let mut actual = event("claude:msg_fixture", "shared", 0);
    actual.tokens.output = 30;
    store.write_events(vec![actual.clone()])?;
    assert_eq!(totals(&store)?, (50, 2));
    store.clear_history_source("codeburn")?;
    assert_eq!(totals(&store)?, (40, 2));
    actual.tokens.output = 60;
    store.write_events(vec![actual])?;
    assert_eq!(totals(&store)?, (60, 1));
    Ok(())
}

fn adapter(source: Source, root: &Path) -> Box<dyn tokencup_collector::history::HistoryAdapter> {
    // Explicit roots keep fixtures isolated from every default source location.
    source.adapter_at(root)
}

fn import(store: &mut Store, index: usize, root: &Path) -> Result<u64, Box<dyn std::error::Error>> {
    let source = SOURCES[index];
    let adapter = adapter(source, root);
    let detected = adapter.detect()?;
    assert!(detected.detected && adapter.schema_ok(&detected)?);
    let mut cursor = store.history_cursor(source.id)?;
    if cursor.stamp == detected.stamp {
        return Ok(0);
    }
    let mut inserted = 0;
    for page in adapter.read_since(&detected, &cursor)? {
        let page = page?;
        cursor.stamp = page.complete.then(|| detected.stamp.clone()).flatten();
        cursor.position = page.position.clone();
        cursor.skipped += page.skipped;
        inserted += store.apply_history_page(source.id, page, &cursor)?.inserted as u64;
    }
    Ok(inserted)
}

#[test]
fn synthetic_files_cover_mapping_and_incremental_reads() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let magpie = dir.path().join("usage.jsonl");
    let queue = dir.path().join("queue.jsonl");
    let codeburn = dir.path().join("daily-cache.v1.json");
    let monitor = dir.path().join("usage.json");
    let session = dir.path().join("session-usage-archive.sqlite");
    let daily = dir.path().join("daily-history-archive.json");
    let cc = dir.path().join("cc-switch.db");
    std::fs::write(
        &magpie,
        include_bytes!("../../../../fixtures/history/magpie.jsonl"),
    )?;
    std::fs::write(
        &queue,
        include_bytes!("../../../../fixtures/history/queue.jsonl"),
    )?;
    std::fs::write(
        &codeburn,
        include_bytes!("../../../../fixtures/history/daily-cache.v1.json"),
    )?;
    std::fs::write(
        &monitor,
        include_bytes!("../../../../fixtures/history/usage.json"),
    )?;
    std::fs::write(
        &daily,
        include_bytes!("../../../../fixtures/history/daily-history-archive.json"),
    )?;
    let conn = Connection::open(&session)?;
    conn.execute_batch(include_str!(
        "../../../../fixtures/history/session-usage-archive.sql"
    ))?;
    let conn = Connection::open(&cc)?;
    conn.execute_batch(include_str!("../../../../fixtures/cc-switch/history.sql"))?;
    conn.execute("UPDATE proxy_request_logs SET request_id = 'session:msg_shared' WHERE request_id = 'claude'", [])?;
    let mut store = Store::open_in_memory()?;
    store.set_price_table(PriceTable::bundled());

    assert_eq!(import(&mut store, 1, &magpie)?, 2);
    assert_eq!(store.history_cursor("magpie")?.skipped, 3);
    assert_eq!(import(&mut store, 1, &magpie)?, 0);
    assert_eq!(totals(&store)?, (140, 2));
    assert_eq!(import(&mut store, 2, &session)?, 0);
    assert_eq!(store.history_source_usage("token-monitor")?.units, 1);
    assert_eq!(import(&mut store, 3, &monitor)?, 0);
    assert_eq!(import(&mut store, 4, &queue)?, 1);
    assert_eq!(store.history_source_usage("tokentracker")?.units, 1);
    assert_eq!(totals(&store)?, (155, 3));
    assert_eq!(import(&mut store, 5, &codeburn)?, 0);
    assert_eq!(import(&mut store, 2, &daily)?, 1);
    import(&mut store, 0, &cc)?;
    assert_eq!(store.history_source_usage("cc-switch")?.events, 6);
    assert!(store.history_source_usage("cc-switch")?.cost > 0.0);

    let unknown = dir.path().join("daily-cache.v99.json");
    std::fs::write(&unknown, "{}")?;
    let adapter = adapter(SOURCES[5], dir.path());
    let detected = adapter.detect()?;
    assert!(detected.detected && !adapter.schema_ok(&detected)?);
    Ok(())
}
#[test]
fn pruned_collector_detail_still_claims_its_message_and_bucket() -> StoreResult<()> {
    let mut store = Store::open_in_memory()?;
    let mut actual = event("claude:msg_fixture", "shared", 30);
    actual.ts_ms = TS.div_euclid(3_600_000) * 3_600_000;
    store.write_events(vec![actual.clone()])?;
    assert_eq!(store.prune_events_older_than(1)?, 1);
    apply(
        &mut store,
        "claude-monitor",
        vec![row("claude-monitor", 4, 30)],
    )?;
    let mut aggregate = row("codeburn", 5, 30);
    aggregate.event.ts_ms = actual.ts_ms;
    aggregate.unit = Unit::Bucket {
        end_ms: actual.ts_ms + 3_600_000,
        unmodelled: false,
        replace: true,
    };
    apply(&mut store, "codeburn", vec![aggregate])?;
    assert_eq!(store.history_source_usage("claude-monitor")?.events, 0);
    assert_eq!(store.history_source_usage("codeburn")?.events, 0);
    let (tokens, _, requests) =
        store.rollup_usage_totals("", "z", crate::UsageFilter::default())?;
    assert_eq!((tokens.total(), requests), (30, 1));
    Ok(())
}

#[test]
fn anonymous_legacy_rollups_cover_only_matching_session_rows() -> StoreResult<()> {
    let mut store = Store::open_in_memory()?;
    store.write_events(vec![event("collector", "old-session", 50)])?;
    assert_eq!(store.prune_events_before(TS + 1)?, 1);

    let mut unknown = row("cc-switch", 2, 50);
    unknown.event.session_id = "tracker-session".into();
    // With modern session claims, an unrelated id can still contribute.
    apply(&mut store, "cc-switch", vec![unknown.clone()])?;
    assert_eq!(store.history_source_usage("cc-switch")?.events, 1);
    store.clear_history_source("cc-switch")?;

    // Simulate a pre-B50 archive with only daily aggregates and no identity ledger.
    store
        .conn
        .execute_batch("DELETE FROM rollup_sessions; DELETE FROM history_pruned_usage;")?;
    let mut next_day = unknown.clone();
    next_day.event.id.push_str("-tomorrow");
    next_day.event.ts_ms += super::DAY;
    let mut different_model = unknown.clone();
    different_model.event.id.push_str("-model");
    different_model.event.model = "claude-opus-4-5".into();
    let mut different_harness = unknown.clone();
    different_harness.event.id.push_str("-harness");
    different_harness.event.harness = Harness::Codex;
    for _ in 0..2 {
        apply(
            &mut store,
            "cc-switch",
            vec![
                unknown.clone(),
                next_day.clone(),
                different_model.clone(),
                different_harness.clone(),
            ],
        )?;
        assert_eq!(store.history_source_usage("cc-switch")?.events, 3);
        let (tokens, _, requests) =
            store.rollup_usage_totals("", "z", crate::UsageFilter::default())?;
        assert_eq!((tokens.total(), requests), (200, 4));
    }
    Ok(())
}

#[test]
fn cc_switch_pruned_archive_fills_only_the_daily_shortfall(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("tracker.db");
    std::fs::write(
        &source,
        include_bytes!("../../../../fixtures/history/cc-switch-archived.db.fixture"),
    )?;
    let db = Connection::open(&source)?;
    let date = chrono::DateTime::from_timestamp_millis(TS)
        .ok_or("Invalid fixture timestamp")?
        .with_timezone(&chrono::Local)
        .date_naive()
        .to_string();
    db.execute("UPDATE usage_daily_rollups SET date = ?", [&date])?;

    let mut store = Store::open_in_memory()?;
    store.set_price_table(PriceTable::bundled());
    let mut current = event("collector", "collector-session", 25);
    current.harness = Harness::Codex;
    current.model = "gpt-5".into();
    store.write_events(vec![current])?;
    // 148 archived tokens, 84 detail tokens, 25 collector tokens. The
    // archive contributes 39 tokens as an estimated bucket.
    assert_eq!(import(&mut store, 0, &source)?, 2);
    assert_eq!(totals(&store)?, (148, 3));
    assert!(store.history_source_usage("cc-switch")?.cost > 0.0);
    assert_eq!(import(&mut store, 0, &source)?, 0);
    assert_eq!(store.prune_events_before(TS + 1)?, 1);
    // cc-switch moves the retained request into its archive on the next pass.
    db.execute_batch(
        "UPDATE usage_daily_rollups SET input_tokens = 40, output_tokens = 12,
        cache_read_tokens = 150, cache_creation_tokens = 30, request_count = 3;
        DELETE FROM proxy_request_logs;",
    )?;
    import(&mut store, 0, &source)?;
    let (tokens, _, requests) =
        store.rollup_usage_totals("", "z", crate::UsageFilter::default())?;
    assert_eq!((tokens.total(), requests), (232, 3));
    assert_eq!(import(&mut store, 0, &source)?, 0);
    store.clear_history_source("cc-switch")?;
    let (tokens, _, requests) =
        store.rollup_usage_totals("", "z", crate::UsageFilter::default())?;
    assert_eq!((tokens.total(), requests), (25, 1));
    assert_eq!(import(&mut store, 0, &source)?, 1);
    let (tokens, _, requests) =
        store.rollup_usage_totals("", "z", crate::UsageFilter::default())?;
    assert_eq!((tokens.total(), requests), (232, 2));
    Ok(())
}
#[test]
fn unsupported_sqlite_is_detected_and_history_is_kept_on_reopen(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("cc-switch.db");
    let db = dir.path().join("tokencup.db");
    {
        let conn = Connection::open(&source)?;
        conn.execute_batch("CREATE TABLE proxy_request_logs (request_id TEXT);")?;
    }
    let reader = adapter(SOURCES[0], &source);
    let detection = reader.detect()?;
    assert!(detection.detected && !reader.schema_ok(&detection)?);
    {
        let mut store = Store::open(&db)?;
        apply(&mut store, "cc-switch", vec![row("cc-switch", 2, 30)])?;
    }
    let mut store = Store::open(&db)?;
    assert_eq!(totals(&store)?, (30, 1));
    store.clear_history_source("cc-switch")?;
    assert_eq!(totals(&store)?, (0, 0));
    Ok(())
}

#[test]
fn cc_switch_normalizes_existing_token_semantics() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("cc-switch.db");
    let fixture = Connection::open(&source)?;
    fixture.execute_batch(include_str!("../../../../fixtures/cc-switch/history.sql"))?;
    let reader = adapter(SOURCES[0], &source);
    let detection = reader.detect()?;
    let rows = reader
        .read_since(&detection, &Cursor::default())?
        .next()
        .transpose()?
        .ok_or("fixture page missing")?
        .rows;
    let actual: Vec<_> = rows
        .iter()
        .map(|row| {
            let event = &row.event;
            (
                event.harness,
                event.tokens.input,
                event.tokens.cache_read,
                event.tokens.cache_write,
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            (Harness::Claude, 12, 25, 9),
            (Harness::Codex, 20, 50, 10),
            (Harness::Codex, 20, 50, 10),
            (Harness::Antigravity, 90, 30, 0),
            (Harness::Kimi, 60, 25, 0),
            (Harness::Codex, 35, 25, 0),
        ]
    );
    Ok(())
}
