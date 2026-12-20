use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, FixedOffset, Utc};
use tokencup_model::{
    MemorySink, QuotaSink, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind, TimeRange,
    TokenCounts,
};

use super::*;

const DAY: i64 = 86_400_000;
const START: i64 = 1_767_225_600_000;
type TestResult = Result<(), Box<dyn std::error::Error>>;

fn event(id: &str, ts_ms: i64) -> UsageEvent {
    UsageEvent {
        id: id.into(),
        harness: Harness::Codex,
        session_id: "thread-1".into(),
        project_id: None,
        cwd: Some("g:/work".into()),
        git_branch: Some("main".into()),
        model: "test-model".into(),
        ts_ms,
        tokens: TokenCounts {
            input: 13,
            output: 12,
            cache_read: 11,
            cache_write: 10,
            cache_write_1h: 9,
            reasoning: 8,
        },
        cost_usd: Some(1.5),
        latency_ms: Some(221),
        ttft_ms: Some(15),
        timing_estimated: true,
        tool_calls: 3,
        tool_names: vec!["search".into(), "read".into()],
        is_error: true,
        capture: Default::default(),
        is_subagent: true,
    }
}

#[test]
fn live_totals_match_detail_at_hour_edges_and_exclude_imports() -> StoreResult<()> {
    let mut store = Store::open_in_memory()?;
    store.set_price_table(tokencup_pricing::PriceTable::bundled());
    let event_with_cost = |id, ts_ms, cost| UsageEvent {
        cost_usd: Some(cost),
        ..event(id, ts_ms)
    };
    store.write_events(vec![
        event_with_cost("leading", 200, 1.0),
        event_with_cost("complete", 3_600_100, 2.0),
        event_with_cost("imported", 3_600_200, 4.0),
        UsageEvent {
            model: "gpt-6.3-astra".into(),
            cost_usd: None,
            ..event("imported-estimate", 3_600_300)
        },
        UsageEvent {
            cost_usd: None,
            ..event("imported-unpriced", 3_600_301)
        },
        event_with_cost("trailing", 7_200_100, 8.0),
        event_with_cost("outside", 7_200_400, 16.0),
    ])?;
    store.conn.execute(
        "UPDATE events SET imported = 1 WHERE id LIKE 'imported%'",
        [],
    )?;
    let totals = store.live_usage_totals(TimeRange {
        from_ms: 100,
        to_ms: 7_200_200,
    })?;
    assert!((totals.cost_usd - 11.0).abs() < 1e-9);
    assert_eq!(totals.estimated_cost_usd, 0.0);
    assert_eq!(totals.unpriced_requests, 0);
    assert_eq!(totals.tokens, 3 * (13 + 12 + 11 + 10 + 9));
    Ok(())
}

fn session(id: &str) -> SessionMeta {
    SessionMeta {
        harness: Harness::Codex,
        session_id: id.into(),
        project_id: None,
        cwd: Some("g:/work".into()),
        git_branch: Some("main".into()),
        title: Some("Écrire le test %".into()),
        started_ms: START,
        last_active_ms: START + 10,
        source_path: Some("g:/test-log.jsonl".into()),
    }
}

fn quota(harness: Harness, account: &str, fetched_ms: i64, used: f64) -> QuotaSnapshot {
    QuotaSnapshot {
        harness,
        account_key: account.into(),
        account_label: Some("Synthetic Account".into()),
        vendor: None,
        provider_id: None,
        plan: Some("test plan".into()),
        source: QuotaSource::SessionLog,
        fetched_ms,
        windows: vec![QuotaWindow {
            kind: QuotaWindowKind::FiveHour,
            label: "5h".into(),
            used_percent: used,
            resets_at_ms: Some(fetched_ms + 123),
            window_minutes: Some(300),
            scope: None,
        }],
        credits_usd: Some(13.5),
        error: None,
    }
}

fn scan(store: &Store, range: TimeRange, filter: UsageFilter<'_>) -> StoreResult<Vec<EventRow>> {
    let mut events = Vec::new();
    store.for_each_event_in_range(range, filter, |row| events.push(row))?;
    Ok(events)
}

fn all_rollups(store: &Store) -> StoreResult<Vec<DailyRollup>> {
    store.rollups_by_local_date("0000-01-01", "9999-12-31", UsageFilter::default())
}

#[test]
fn overview_rollup_queries_respect_timestamp_edges_after_offset_changes() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let hour = DAY / 24;
    let utc = FixedOffset::east_opt(0).unwrap();
    let plus = FixedOffset::east_opt(3_600).unwrap();
    let minus = FixedOffset::west_opt(3_600).unwrap();
    for (id, time, offset) in [
        ("old", START - hour / 2, plus),
        ("current", START + hour, utc),
        ("shifted", START + hour / 2, minus),
    ] {
        let mut row = event(id, time);
        row.session_id = id.to_owned();
        store.write_events_at_offset(vec![row], offset)?;
    }
    let range = TimeRange {
        from_ms: START,
        to_ms: START + DAY,
    };
    let filter = UsageFilter::default();
    let today = events::local_time(START, utc)?.date().to_string();
    let yesterday = events::local_time(START - DAY, utc)?.date().to_string();
    assert_eq!(store.complete_rollup_detail(&today, &today, range)?, None);
    assert_eq!(
        store.rollup_spill_date(&today, &today, range.from_ms, true, filter)?,
        Some(today.clone())
    );
    let sessions = store.rollup_sessions(&today, &today, range, filter, false)?;
    assert_eq!(sessions.len(), 2);
    assert!(sessions
        .iter()
        .any(|row| row.session_id == "old" && !row.retained));
    assert!(sessions
        .iter()
        .any(|row| row.session_id == "current" && row.retained));
    let edge = store.daily_edge_usage(
        range,
        Some([&yesterday, &yesterday]),
        [&today, &today],
        0,
        filter,
    )?;
    assert_eq!(edge.len(), 1);
    assert_eq!(edge[0].0.local_date, today);
    assert_eq!(edge[0].1, "shifted");
    let mut later = event("later", START + 2 * DAY);
    later.session_id = "shifted".into();
    store.write_events_at_offset(vec![later], utc)?;
    let totals = store.event_usage_by_model(TimeRange {
        to_ms: START + 5 * DAY,
        ..range
    })?;
    assert_eq!(totals.len(), 1);
    assert_eq!(totals[0].requests, 3);
    assert_eq!(totals[0].sessions, 2);
    assert_eq!(totals[0].tokens.input, 39);
    assert_eq!(totals[0].cost_usd, 4.5);
    Ok(())
}

#[test]
fn tables_round_trip_across_reopen() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("data").join("test.db");
    let mut store = Store::open(&path)?;
    let mut raw_event = event("e1", START);
    let mut meta = session("thread-1");
    let cursor = FileCursor {
        key: "codex:g:/test-log.jsonl".into(),
        byte_offset: u64::MAX,
        mtime_ms: START,
        tail_fingerprint: u64::MAX - 42,
        parser_state: Some(r#"{"offset":"synthetic"}"#.into()),
    };
    let quota = quota(Harness::Codex, "hash-1", START, 75.75);
    let settings = serde_json::json!({"view": [5, "usage"], "flag": true});
    assert_eq!(store.insert_events(vec![raw_event.clone()])?, 1);
    store.upsert_session(meta.clone())?;
    assert!(store.set_session_rating(meta.harness, &meta.session_id, Some(1))?);
    store.set_cursor(cursor.clone())?;
    store.record_quota(quota.clone())?;
    store.kv_set("settings", &false)?;
    store.kv_set("settings", &settings)?;
    drop(store);

    let store = Store::open_read_only(&path)?;
    let range = TimeRange {
        from_ms: START,
        to_ms: START + 1,
    };
    let rows = scan(&store, range, UsageFilter::default())?;
    raw_event.project_id = store.project_records()?.into_iter().next().map(|p| p.id);
    meta.project_id.clone_from(&raw_event.project_id);
    assert_eq!(rows[0].event, raw_event);
    assert!(rows[0].priced);
    assert_eq!(rows[0].cache_savings_usd, 0.0);
    assert_eq!(store.last_event_ms()?, Some(START));
    assert_eq!(
        store.event_count_by_harness()?,
        BTreeMap::from([(Harness::Codex, 1)])
    );
    assert_eq!(store.get_cursor(&cursor.key)?, Some(cursor));
    assert_eq!(
        store.get_session(meta.harness, &meta.session_id)?,
        Some(meta.clone())
    );
    assert_eq!(store.latest_quota_per_account()?, vec![quota]);
    assert_eq!(store.kv_get("settings")?, Some(settings));
    assert_eq!(store.kv_get::<String>("missing")?, None);
    let rollups = store.rollups_in_range(range, UsageFilter::default())?;
    assert_eq!(
        (rollups[0].requests, rollups[0].errors, rollups[0].sessions),
        (1, 1, 1)
    );
    assert_eq!(rollups[0].tokens, raw_event.tokens);
    assert_eq!(rollups[0].cost_usd, 1.5);
    let listed = store.sessions(&SessionQuery {
        limit: 10,
        ..Default::default()
    })?;
    assert_eq!(listed[0].meta, meta);
    assert_eq!(listed[0].rating, Some(1));
    Ok(())
}

#[test]
fn replacement_debits_old_bucket_and_counts_distinct_sessions() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let first = event("a", START);
    let second = event("b", START + 1);
    let mut third = event("c", START + 2);
    third.session_id = "other".into();
    let originals = vec![first.clone(), second.clone(), third.clone()];
    assert_eq!(store.insert_events(originals.clone())?, 3);
    let initial = all_rollups(&store)?;
    assert_eq!((initial[0].requests, initial[0].sessions), (3, 2));
    assert_eq!(store.insert_events(originals)?, 0);
    assert_eq!(all_rollups(&store)?, initial);

    let mut moved = first;
    moved.harness = Harness::Kimi;
    moved.cwd = None;
    moved.model = "updated-model".into();
    moved.ts_ms += DAY;
    moved.cost_usd = None;
    moved.is_error = false;
    moved.tokens.output = 99;
    assert_eq!(store.insert_events(vec![moved.clone()])?, 0);
    let buckets = all_rollups(&store)?;
    assert_eq!(buckets.len(), 2);
    let old = &buckets[0];
    assert_eq!(
        (old.requests, old.errors, old.sessions, old.cost_usd),
        (2, 2, 2, 3.0)
    );
    let mut old_tokens = second.tokens;
    old_tokens.add(&third.tokens);
    assert_eq!(old.tokens, old_tokens);
    let new = &buckets[1];
    assert_eq!(
        (new.requests, new.errors, new.sessions, new.cost_usd),
        (1, 0, 1, 0.0)
    );
    assert_eq!(new.tokens, moved.tokens);
    assert_eq!(new.project_id, UNKNOWN_PROJECT);

    let mut replacement = moved.clone();
    replacement.tokens.input = 20;
    replacement.is_error = true;
    let after_duplicate = store.insert_events(vec![moved, replacement.clone()])?;
    assert_eq!(after_duplicate, 0);
    let rows = scan(
        &store,
        TimeRange {
            from_ms: START,
            to_ms: START + 2 * DAY,
        },
        UsageFilter {
            harness: Some(Harness::Kimi),
            project_id: Some(UNKNOWN_PROJECT),
            include_hidden: false,
            model: Some("updated-model"),
            ..UsageFilter::default()
        },
    )?;
    assert_eq!(rows[0].event, replacement);
    assert!(!rows[0].priced);
    assert_eq!(all_rollups(&store)?[1].tokens, replacement.tokens);

    for mut e in [second, third] {
        e.ts_ms += DAY;
        store.insert_events(vec![e])?;
    }
    assert_eq!(all_rollups(&store)?.len(), 2); // the original date is now absent
    Ok(())
}

#[test]
fn failed_batch_rolls_back_events_and_rollups() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let stored = event("e1", START);
    store.insert_events(vec![stored.clone()])?;
    let before = all_rollups(&store)?;
    let mut replacement = stored.clone();
    replacement.ts_ms += DAY;
    let mut invalid = event("e2", START);
    invalid.tokens.input = u64::MAX;
    assert!(store.insert_events(vec![replacement, invalid]).is_err());
    assert_eq!(store.last_event_ms()?, Some(stored.ts_ms));
    assert_eq!(all_rollups(&store)?, before);
    Ok(())
}

#[test]
fn local_midnight_and_weekday_are_recorded_at_insert() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let offset = FixedOffset::east_opt(8 * 3600).ok_or("invalid test offset")?;
    let midnight = DateTime::parse_from_rfc3339("2026-01-05T00:00:00+08:00")?.timestamp_millis();
    let batch = vec![event("before", midnight - 1), event("after", midnight)];
    store.write_events_at_offset(batch.clone(), offset)?;
    let range = TimeRange {
        from_ms: midnight - 1,
        to_ms: midnight + 1,
    };
    let before = scan(&store, range, UsageFilter::default())?;
    assert_eq!(
        (
            before[0].local_date.as_str(),
            before[0].local_hour,
            before[0].weekday
        ),
        ("2026-01-04", 23, 6)
    );
    assert_eq!(
        (
            before[1].local_date.as_str(),
            before[1].local_hour,
            before[1].weekday
        ),
        ("2026-01-05", 0, 0)
    );
    let other_offset = FixedOffset::west_opt(5 * 3600).ok_or("invalid test offset")?;
    assert_eq!(store.write_events_at_offset(batch, other_offset)?, 0);
    assert_eq!(scan(&store, range, UsageFilter::default())?, before);
    assert_eq!(
        scan(
            &store,
            TimeRange {
                from_ms: midnight - 1,
                to_ms: midnight
            },
            UsageFilter::default()
        )?
        .len(),
        1
    );
    Ok(())
}

#[test]
fn sessions_merge_like_memory_sink_and_support_filtered_aggregates() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let mut memory = MemorySink::default();
    let older = SessionMeta {
        started_ms: START - 1,
        last_active_ms: START - 1,
        project_id: None,
        cwd: None,
        title: None,
        git_branch: Some("older-branch".into()),
        source_path: None,
        ..session("thread-1")
    };
    for meta in [session("thread-1"), older] {
        memory.upsert_session(meta.clone())?;
        store.upsert_session(meta)?;
        store.set_session_rating(Harness::Codex, "thread-1", Some(-1))?;
    }
    let actual = store.get_session(Harness::Codex, "thread-1")?;
    let mut expected = memory.sessions[&(Harness::Codex, "thread-1".to_owned())].clone();
    expected.project_id = store.project_records()?.into_iter().next().map(|p| p.id);
    assert_eq!(actual.as_ref(), Some(&expected),);
    let mut outside = event("outside", START + DAY);
    outside.model = "another-model".into();
    let mut orphan = event("orphan", START + 20);
    orphan.session_id = "orphan".into();
    orphan.harness = Harness::Claude;
    store.insert_events(vec![event("in", START), outside, orphan])?;
    assert!(store.set_session_rating(Harness::Claude, "orphan", Some(1))?);

    let query = SessionQuery {
        range: Some(TimeRange {
            from_ms: START,
            to_ms: START + 10,
        }),
        harness: Some(Harness::Codex),
        project_id: store.project_records()?.into_iter().next().map(|p| p.id),
        session_id: None,
        search: Some("ÉCRIRE".into()),
        limit: 10,
        offset: 0,
        ..Default::default()
    };
    let rows = store.sessions(&query)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].rating, Some(-1));
    assert_eq!(
        (rows[0].cost_usd, rows[0].requests, rows[0].tool_calls),
        (1.5, 1, 3)
    );
    assert_eq!(rows[0].models, ["test-model"]);
    assert_eq!(rows[0].tokens, event("in", START).tokens);
    let exact = SessionQuery {
        session_id: Some("thread-1".into()),
        ..query.clone()
    };
    assert_eq!(store.sessions(&exact)?, rows);
    assert_eq!(
        store.sessions(&SessionQuery {
            harness: None,
            ..exact.clone()
        })?,
        rows
    );
    for other in [
        SessionQuery {
            session_id: Some("thread".into()),
            ..exact.clone()
        },
        SessionQuery {
            harness: Some(Harness::Claude),
            ..exact.clone()
        },
        SessionQuery {
            project_id: Some("wrong".into()),
            ..exact.clone()
        },
        SessionQuery {
            offset: 1,
            ..exact.clone()
        },
        SessionQuery {
            search: Some("another-model".into()),
            ..exact
        },
    ] {
        assert!(store.sessions(&other)?.is_empty());
    }
    assert_eq!(
        store
            .sessions(&SessionQuery {
                offset: 1,
                ..query.clone()
            })?
            .len(),
        0
    );
    assert_eq!(
        store
            .sessions(&SessionQuery {
                search: Some("another-model".into()),
                ..query.clone()
            })?
            .len(),
        0
    );
    assert_eq!(
        store.sessions(&SessionQuery {
            search: Some("ANOTHER-MODEL".into()),
            range: None,
            ..query
        })?[0]
            .models,
        ["another-model", "test-model"]
    );
    let rows = store.sessions(&SessionQuery {
        limit: 10,
        ..Default::default()
    })?;
    assert_eq!(rows[0].meta.last_active_ms, START + DAY);
    assert_eq!(rows[1].meta.session_id, "orphan");
    assert_eq!(rows[1].rating, Some(1));
    Ok(())
}

#[test]
fn quota_latest_history_and_tightest_account() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let old = quota(Harness::Codex, "a", START, 98.0);
    let latest = quota(Harness::Codex, "a", START + 1, 45.0);
    let tied_latest = quota(Harness::Codex, "a", START + 1, 55.0);
    let tightest = quota(Harness::Claude, "a", START, 75.0);
    let mut unavailable = quota(Harness::Codex, "b", START, 0.0);
    unavailable.windows.clear();
    unavailable.error = Some("synthetic failure".into());
    for q in [
        latest.clone(),
        old,
        tightest.clone(),
        unavailable.clone(),
        tied_latest.clone(),
    ] {
        store.record_quota(q)?;
    }
    assert_eq!(
        store.latest_quota_per_account()?,
        [tightest.clone(), tied_latest.clone(), unavailable]
    );
    assert_eq!(
        store.quota_history(Harness::Codex, "a", START + 1)?,
        [latest, tied_latest]
    );
    assert_eq!(store.tightest_quota_snapshot()?, Some(tightest));
    Ok(())
}

#[test]
fn antigravity_rekey_rolls_back_and_leaves_other_harnesses_alone() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path().join("quota.db"))?;
    let account = "0123456789abcdef";
    let legacy = quota(Harness::Antigravity, "default", START, 12.0);
    let other = quota(Harness::Gemini, "default", START, 34.0);
    store.record_quota(legacy.clone())?;
    store.record_quota(other.clone())?;
    store.conn.execute(
        "INSERT INTO quota_snapshots (harness, account_key, fetched_ms, source, payload)
         VALUES ('antigravity', 'default', ?1, 'cli', 'null')",
        [START + 1],
    )?;
    assert!(store.rekey_legacy_antigravity_quota(account).is_err());
    assert!(store
        .quota_history(Harness::Antigravity, account, 0)?
        .is_empty());

    store.conn.execute(
        "DELETE FROM quota_snapshots WHERE fetched_ms = ?1",
        [START + 1],
    )?;
    assert_eq!(store.rekey_legacy_antigravity_quota(account)?, 1);
    let expected = QuotaSnapshot {
        account_key: account.into(),
        ..legacy
    };
    assert_eq!(
        store.quota_history(Harness::Antigravity, account, 0)?,
        [expected]
    );
    assert_eq!(store.quota_history(Harness::Gemini, "default", 0)?, [other]);
    Ok(())
}

struct TestPricer;
impl Pricer for TestPricer {
    fn cost_usd(&self, _: Harness, model: &str, _: &TokenCounts) -> Option<f64> {
        (model == "test-model").then_some(2.25)
    }

    fn cache_savings_usd(&self, _: Harness, model: &str, _: &TokenCounts) -> Option<f64> {
        (model == "test-model").then_some(0.25)
    }
}

#[test]
fn pricer_preserves_supplied_cost_and_handles_unknown_models() -> TestResult {
    let mut store = Store::open_in_memory()?;
    store.set_pricer(Arc::new(TestPricer));
    let explicit = event("explicit", START);
    let inferred = UsageEvent {
        cost_usd: None,
        ..event("inferred", START + 1)
    };
    let unknown = UsageEvent {
        cost_usd: None,
        model: "unknown".into(),
        ..event("unknown", START + 2)
    };
    store.insert_events(vec![explicit, inferred, unknown])?;
    let rows = scan(
        &store,
        TimeRange {
            from_ms: START,
            to_ms: START + 3,
        },
        UsageFilter::default(),
    )?;
    assert_eq!(rows[0].event.cost_usd, Some(1.5));
    assert_eq!(rows[0].cache_savings_usd, 0.25);
    assert_eq!(rows[1].event.cost_usd, Some(2.25));
    assert!(rows[1].priced);
    assert_eq!(rows[2].event.cost_usd, None);
    assert!(!rows[2].priced);
    store.reprice_all(&TestPricer)?;
    let buckets = all_rollups(&store)?;
    assert_eq!(
        (buckets[0].cost_usd, buckets[0].cache_savings_usd),
        (4.5, 0.5)
    );
    Ok(())
}

#[test]
fn retained_day_bounds_respect_extreme_offsets_and_pruning() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let east = FixedOffset::east_opt(14 * 3_600).unwrap();
    let west = FixedOffset::west_opt(14 * 3_600).unwrap();
    let east_midnight = START - 14 * 3_600_000;
    let west_midnight = START + 14 * 3_600_000;
    for (id, ts, offset, day) in [
        ("east-before", east_midnight - 1, east, "2025-12-31"),
        ("east-after", east_midnight, east, "2026-01-01"),
        ("west-before", west_midnight - 1, west, "2025-12-31"),
        ("west-after", west_midnight, west, "2026-01-01"),
    ] {
        let mut row = event(id, ts);
        row.session_id = id.into();
        store.write_events_at_offset(vec![row], offset)?;
        let stored_date: String =
            store
                .conn
                .query_row("SELECT local_date FROM events WHERE id = ?", [id], |r| {
                    r.get(0)
                })?;
        assert_eq!(stored_date, day);
    }

    let day = "2026-01-01";
    let range = TimeRange {
        from_ms: east_midnight,
        to_ms: west_midnight + 1,
    };
    assert_eq!(store.complete_rollup_detail(day, day, range)?, Some(2));
    assert!(store.may_have_detail_outside_days(day, day, range)?);
    assert!(!store.may_have_detail_outside_days("2025-12-31", day, range)?);
    for edge in [
        TimeRange {
            from_ms: east_midnight + 1,
            ..range
        },
        TimeRange {
            to_ms: west_midnight,
            ..range
        },
    ] {
        let coverage = store.complete_rollup_detail(day, day, edge)?;
        assert_eq!(coverage, None);
        let rows =
            store.rollup_sessions(day, day, edge, UsageFilter::default(), coverage.is_some())?;
        assert_eq!(rows.iter().filter(|row| row.retained).count(), 1);
    }

    // Run the retention DELETE with a fixed cutoff through the first part of
    // January 1. History stays, but the session identities need a detail check.
    assert_eq!(
        store
            .conn
            .execute("DELETE FROM events WHERE ts_ms < ?", [east_midnight + 1])?,
        2
    );
    let coverage = store.complete_rollup_detail(day, day, range)?;
    assert_eq!(coverage, None);
    let rows =
        store.rollup_sessions(day, day, range, UsageFilter::default(), coverage.is_some())?;
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .any(|r| r.session_id == "east-after" && !r.retained));
    assert!(rows
        .iter()
        .any(|r| r.session_id == "west-after" && r.retained));
    let sessions = store.sessions(&SessionQuery {
        range: Some(range),
        limit: 10,
        ..Default::default()
    })?;
    let ids: Vec<_> = sessions
        .iter()
        .map(|row| row.meta.session_id.as_str())
        .collect();
    assert_eq!(ids, ["west-after", "west-before"]);
    Ok(())
}

#[test]
fn sync_projections_refresh_only_when_requested() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let now = Utc::now().timestamp_millis();
    let mut first = event("first", now);
    let mut second = first.clone();
    second.id = "second".into();
    store.insert_events(vec![first.clone(), second])?;
    let clock = |store: &Store| -> StoreResult<(u64, u64, u64)> {
        Ok(store.conn.query_row(
            "SELECT rev, (SELECT COUNT(*) FROM sync_rows), (SELECT COUNT(*) FROM sync_dirty) FROM sync_clock",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    };
    assert_eq!(clock(&store)?, (0, 0, 4));
    let rev = store.local_summary_revision()?;
    assert_eq!(clock(&store)?, (rev, 4, 0));

    first.tokens.output += 1;
    store.insert_events(vec![first.clone()])?;
    assert_eq!(clock(&store)?, (rev, 4, 3));
    assert_eq!(
        store.sessions(&SessionQuery {
            limit: 10,
            ..Default::default()
        })?[0]
            .tokens
            .output,
        25
    );
    first.tokens.output -= 1;
    store.insert_events(vec![first])?;
    assert_eq!(store.local_summary_revision()?, rev);
    assert_eq!(clock(&store)?, (rev, 4, 0));

    store.kv_set(
        "settings",
        &serde_json::json!({"sync":{"shareProjectNames":false}}),
    )?;
    assert_eq!(clock(&store)?, (rev, 4, 0));
    assert_eq!(store.local_summary_revision()?, rev + 1);
    assert_eq!(store.local_summary_revision()?, rev + 1);
    Ok(())
}

#[test]
fn pruning_preserves_rollups_and_repricing_updates_only_retained_contributions() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let cutoff = Utc::now().timestamp_millis() - DAY;
    // Position the cutoff at noon to keep both test events in the same local day.
    let seconds = 43_200 - (cutoff / 1000).rem_euclid(86_400) as i32;
    let offset = FixedOffset::east_opt(seconds).ok_or("invalid test offset")?;
    let newer = event("new", cutoff + 60_000);
    store.write_events_at_offset(vec![event("old", cutoff - 60_000), newer.clone()], offset)?;
    let before = all_rollups(&store)?;
    assert_eq!(store.prune_events_older_than(1)?, 1);
    assert_eq!(all_rollups(&store)?, before);
    assert_eq!(store.last_event_ms()?, Some(newer.ts_ms));
    store.reprice_all(&TestPricer)?;
    let repriced = all_rollups(&store)?;
    assert_eq!(repriced[0].requests, 2);
    assert_eq!(repriced[0].sessions, 1);
    assert_eq!(repriced[0].cost_usd, 3.75);
    assert_eq!(repriced[0].cache_savings_usd, 0.25);
    let replacement = UsageEvent {
        cost_usd: Some(0.5),
        ..newer
    };
    store.insert_events(vec![replacement])?;
    let buckets = all_rollups(&store)?;
    assert_eq!(
        (
            buckets[0].requests,
            buckets[0].sessions,
            buckets[0].cost_usd
        ),
        (2, 1, 2.0)
    );
    store.vacuum()?;
    assert_eq!(all_rollups(&store)?, buckets);
    Ok(())
}

#[test]
fn migrations_run_once_and_read_only_cannot_write() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("reopen.db");
    let mut store = Store::open(&path)?;
    let pragma =
        |key| -> rusqlite::Result<i64> { store.conn.pragma_query_value(None, key, |r| r.get(0)) };
    assert_eq!(pragma("busy_timeout")?, 5000);
    assert_eq!(pragma("synchronous")?, 1);
    assert_eq!(pragma("foreign_keys")?, 1);
    let journal: String = store
        .conn
        .pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    assert_eq!(journal, "wal");
    assert_eq!(schema_version(&store.conn)?, SCHEMA_VERSION);
    store.kv_set("marker", &42)?;
    let mut ro = Store::open_read_only(&path)?;
    assert_eq!(ro.kv_get("marker")?, Some(42));
    assert!(ro.kv_set("marker", &43).is_err());
    assert!(ro.insert_events(vec![event("e", START)]).is_err());
    assert!(ro.prune_events_older_than(1).is_err());
    assert!(ro.vacuum().is_err());
    drop(ro);
    drop(store);

    let reopened = Store::open(&path)?;
    assert_eq!(schema_version(&reopened.conn)?, SCHEMA_VERSION);
    assert_eq!(reopened.migrations_applied(), 0);
    assert_eq!(reopened.kv_get("marker")?, Some(42));
    reopened
        .conn
        .pragma_update(None, "user_version", SCHEMA_VERSION + 1)?;
    assert!(matches!(
        Store::open(&path),
        Err(StoreError::NewerSchema(_))
    ));
    assert!(matches!(
        Store::open_read_only(&path),
        Err(StoreError::NewerSchema(_))
    ));
    Ok(())
}

#[test]
fn retained_event_count_and_overview_revision_follow_committed_edits() -> TestResult {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("fixture.db");
    let mut writer = Store::open(&db)?;
    let reader = Store::open_read_only(&db)?;
    let initial = reader.overview_revision()?;
    let mut item = event("fixture", START);
    let harness = item.harness;
    writer.insert_events(vec![item.clone()])?;
    let inserted = reader.overview_revision()?;
    assert_ne!(initial, inserted);
    assert_eq!(reader.event_count_by_harness()?.get(&harness), Some(&1));

    writer.kv_set("fixture-unrelated", &true)?;
    assert_eq!(reader.overview_revision()?, inserted);
    item.tokens.output += 1;
    writer.insert_events(vec![item])?;
    assert_ne!(reader.overview_revision()?, inserted);
    assert_eq!(reader.event_count_by_harness()?.get(&harness), Some(&1));
    assert_eq!(writer.prune_events_before(START + 1)?, 1);
    assert!(reader.event_count_by_harness()?.is_empty());
    Ok(())
}

#[test]
#[ignore = "release-mode storage benchmark"]
fn bench_insert_and_scan() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path().join("bench.db"))?;
    store.set_pricer(Arc::new(TestPricer));
    let batch = (0..100_000)
        .map(|i| {
            let mut e = event(&format!("event-{i}"), START + i * (30 * DAY / 50_000));
            e.harness = Harness::ALL[(i % 7) as usize];
            e.session_id = format!("session-{}", i / 12);
            e.cwd = Some(format!("g:/work/{:02}", i % 60));
            e.model = format!("model-{}", i % 15);
            e
        })
        .collect();
    let start = Instant::now();
    let inserted = store.insert_events(batch)?;
    let insert_elapsed = start.elapsed();
    assert_eq!(inserted, 100_000);
    let mut scanned = 0;
    let mut tokens = 0;
    let start = Instant::now();
    store.for_each_event_in_range(
        TimeRange {
            from_ms: START,
            to_ms: START + 30 * DAY,
        },
        UsageFilter::default(),
        |row| {
            scanned += 1;
            tokens += row.event.tokens.total();
        },
    )?;
    let scan_elapsed = start.elapsed();
    assert_eq!(scanned, 50_000);
    assert_eq!(tokens, 2_750_000);
    println!(
        "inserted {inserted} events in {insert_elapsed:?}; scanned {scanned} in {scan_elapsed:?}"
    );
    Ok(())
}

#[test]
#[ignore = "release-mode speed histogram repair benchmark"]
fn bench_speed_histogram_repair() -> TestResult {
    // A heavy day from a real profile: ~2,000 timed requests across two
    // harnesses, most without a first-token time.
    const DAYS: i64 = 60;
    const PER_DAY: i64 = 2_000;
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path().join("bench.db"))?;
    store.set_pricer(Arc::new(TestPricer));
    for day in 0..DAYS {
        let batch = (0..PER_DAY)
            .map(|i| {
                let mut e = event(
                    &format!("event-{day}-{i}"),
                    START + day * DAY + i * (DAY / PER_DAY),
                );
                e.harness = if i % 2 == 0 {
                    Harness::Codex
                } else {
                    Harness::Claude
                };
                e.session_id = format!("session-{day}-{}", i / 40);
                e.cwd = Some(format!("g:/work/{:02}", i % 12));
                e.model = format!("model-{}", i % 4);
                e.tokens.output = 50 + (i as u64 * 37) % 3_000;
                e.ttft_ms = (i % 4 == 1).then_some(1_500);
                e.latency_ms = Some(3_000 + (i % 50) * 400);
                e
            })
            .collect();
        store.insert_events(batch)?;
    }
    assert!(!store.speed_histograms_ready()?);
    let mut steps = Vec::new();
    loop {
        let start = Instant::now();
        let done = store.rebuild_speed_histograms_day()?;
        steps.push(start.elapsed());
        if done {
            break;
        }
    }
    let total: std::time::Duration = steps.iter().sum();
    let max = steps.iter().max().copied().unwrap_or_default();
    println!(
        "repacked {DAYS} days of {PER_DAY} requests in {} steps: total {total:?}, mean {:?}, max {max:?}",
        steps.len(),
        total / steps.len().max(1) as u32,
    );
    Ok(())
}

fn cwd(path: &std::path::Path) -> String {
    tokencup_collector::project::normalize_cwd(&path.to_string_lossy()).unwrap()
}

#[test]
fn project_keys_union_old_ids_across_harnesses_and_aliases_survive_reopen() -> TestResult {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("projects.db");
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    std::fs::create_dir_all(left.join(".git"))?;
    std::fs::create_dir_all(right.join("src"))?;
    std::fs::write(
        left.join(".git/config"),
        "[remote \"origin\"]\nurl = git@github.com:o/r.git",
    )?;
    let mut store = Store::open(&db)?;
    // Keep the unversioned right directory independent of any repository
    // containing the test temp directory.
    store.resolver = Some(tokencup_collector::project::ProjectResolver::with_dirs(
        dir.path().to_str(),
        None,
        &[],
    ));
    let mut first = event("first", START);
    first.harness = Harness::Claude;
    first.cwd = Some(cwd(&left));
    let mut second = event("second", START);
    second.cwd = Some(cwd(&right));
    ProjectIdentitySink::new(&mut store)?.insert_events(vec![first, second])?;
    let old = store.project_records()?;
    assert_eq!(old.len(), 2);
    assert_eq!(old[0].id.len(), 14);
    assert!(old[0].id.starts_with("p_"));
    assert!(old[0].id[2..]
        .bytes()
        .all(|c| c.is_ascii_lowercase() || (b'2'..=b'7').contains(&c)));

    std::fs::create_dir_all(right.join(".git"))?;
    std::fs::write(
        right.join(".git/config"),
        "[remote \"origin\"]\nurl = https://github.com/O/r",
    )?;
    let mut bridge = event("bridge", START);
    bridge.harness = Harness::Antigravity;
    bridge.cwd = Some(cwd(&right.join("src")));
    let mut meta = session("thread-1");
    meta.cwd = bridge.cwd.clone();
    let expected_cwd = bridge.cwd.clone();
    {
        let mut sink = ProjectIdentitySink::new(&mut store)?;
        sink.upsert_session(meta)?;
        sink.insert_events(vec![bridge.clone()])?;
    }
    assert_eq!(store.project_records()?[0].paths.len(), 3);
    assert_eq!(
        store.canonical_project_id(&old[1].id)?,
        Some(old[0].id.clone())
    );
    assert_eq!(
        store.get_session(Harness::Codex, "thread-1")?.unwrap().cwd,
        expected_cwd
    );
    assert!(all_rollups(&store)?
        .iter()
        .all(|r| r.project_id == old[0].id));
    drop(store);

    // Both the identity and the absence of filesystem work survive a reopen.
    std::fs::remove_file(right.join(".git/config"))?;
    let mut store = Store::open(&db)?;
    assert!(store.resolver.is_none());
    assert_eq!(
        ProjectIdentitySink::new(&mut store)?.insert_events(vec![bridge])?,
        0
    );
    assert!(store.resolver.is_none());
    assert_eq!(
        store.canonical_project_id(&old[1].id)?,
        Some(old[0].id.clone())
    );
    Ok(())
}

#[test]
fn manual_merge_split_undo_and_hide_preserve_pruned_rollups() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let mut left = event("left", START);
    left.cwd = Some("g:/synthetic/a/app/src".into());
    let mut right = event("right", START);
    right.cwd = Some("g:/synthetic/b/app/src".into());
    store.insert_events(vec![left.clone(), right.clone()])?;
    let original = store.project_records()?;
    let initial = all_rollups(&store)?;
    let keep = &original[1].id;
    let alias = &original[0].id;
    assert_eq!(store.prune_events_older_than(0)?, 2);

    let merge = store.merge_projects(&[keep.clone(), alias.clone()], Some("Combined".into()))?;
    assert_eq!(store.canonical_project_id(alias)?.as_ref(), Some(keep));
    let combined = store.project_records()?;
    assert_eq!(combined[0].name, "Combined");
    assert_eq!(combined[0].root_path, original[1].root_path);
    let combined_rollup = all_rollups(&store)?;
    assert_eq!(combined_rollup.len(), 1);
    assert_eq!(combined_rollup[0].requests, 2);
    assert_eq!(combined_rollup[0].sessions, 1);
    assert_eq!(combined_rollup[0].cost_usd, 3.0);

    let split = store.split_project("G:/synthetic/a/app")?;
    let split_rollup = all_rollups(&store)?;
    assert_eq!(split_rollup.len(), 2);
    let split_id = store
        .project_records()?
        .into_iter()
        .find(|p| p.root_path == "g:/synthetic/a/app")
        .unwrap()
        .id;
    let rename = store.rename_project(&split_id, "Package")?;
    let hide = store.set_project_hidden(&split_id, true)?;
    assert_eq!(
        store
            .project_records()?
            .into_iter()
            .find(|p| p.id == split_id)
            .unwrap()
            .name,
        "Package"
    );
    assert_eq!(
        all_rollups(&store)?.iter().map(|r| r.requests).sum::<u64>(),
        1
    );
    assert_eq!(store.project_rules()?.len(), 4);
    assert!(store.delete_project_rule(&hide.id)?);
    assert!(store.delete_project_rule(&rename.id)?);
    assert_eq!(all_rollups(&store)?, split_rollup);

    assert!(store.delete_project_rule(&split.id)?);
    assert_eq!(all_rollups(&store)?, combined_rollup);
    assert!(store.delete_project_rule(&merge.id)?);
    assert_eq!(store.project_records()?, original);
    assert_eq!(all_rollups(&store)?, initial);
    assert!(!store.delete_project_rule(&merge.id)?);
    Ok(())
}

#[test]
fn missing_cwd_retries_when_it_appears_and_harness_exclusion_can_be_overridden() -> TestResult {
    let dir = tempfile::tempdir()?;
    let workspace = dir.path().join("workspace");
    let scratch = dir.path().join("scratch");
    let nested = workspace.join("new/.git");
    std::fs::create_dir_all(&workspace)?;
    std::fs::create_dir_all(&scratch)?;
    let mut store = Store::open_in_memory()?;
    store.resolver = Some(tokencup_collector::project::ProjectResolver::with_dirs(
        None,
        Some(&cwd(&scratch)),
        &[],
    ));
    let work_cwd = cwd(&workspace.join("new"));
    let mut work = event("work", START);
    work.cwd = Some(cwd(&workspace));
    let mut absent = event("absent", START);
    absent.cwd = Some(work_cwd.clone());
    let mut excluded = event("excluded", START);
    excluded.cwd = Some(cwd(&scratch));
    store.insert_events(vec![work, absent, excluded])?;
    let parent = store.project_records()?;
    assert_eq!(parent.len(), 1);
    assert_eq!(parent[0].paths.len(), 2);
    std::fs::create_dir_all(&nested)?;
    assert_eq!(store.refresh_missing_projects()?, 1);
    assert_eq!(store.project_records()?.len(), 2);

    let rule = store.split_project(&cwd(&scratch))?;
    assert_eq!(store.project_records()?.len(), 3);
    assert!(store.delete_project_rule(&rule.id)?);
    assert_eq!(store.project_records()?.len(), 2);
    Ok(())
}

#[test]
fn missing_worktree_uses_a_corroborated_repo_named_container() -> TestResult {
    let dir = tempfile::tempdir()?;
    let container = dir.path().join("demo-wt");
    let main = dir.path().join("primary");
    let git = main.join(".git");
    std::fs::create_dir_all(&git)?;
    std::fs::write(
        git.join("config"),
        "[remote \"origin\"]\nurl = https://github.com/o/demo",
    )?;
    for name in ["task-a", "task-b"] {
        let worktree = container.join(name);
        let pointer = git.join("worktrees").join(name);
        std::fs::create_dir_all(&worktree)?;
        std::fs::create_dir_all(&pointer)?;
        std::fs::write(pointer.join("commondir"), "../..")?;
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}", pointer.display()),
        )?;
    }
    let mut store = Store::open_in_memory()?;
    store.resolver = Some(tokencup_collector::project::ProjectResolver::with_dirs(
        None,
        None,
        &[],
    ));
    let mut old = event("task-old", START);
    old.cwd = Some(cwd(&container.join("task-old")));
    store.insert_events(vec![old])?;
    let first_id = store.project_records()?[0].id.clone();
    for name in ["task-a", "task-b"] {
        let mut live = event(name, START);
        live.cwd = Some(cwd(&container.join(name)));
        store.insert_events(vec![live])?;
        assert_eq!(store.project_records()?.len(), 1);
    }
    let records = store.project_records()?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, first_id);
    assert_eq!(records[0].root_path, cwd(&std::fs::canonicalize(&main)?));
    assert_eq!(records[0].paths.len(), 3);

    let other = dir.path().join("other-checkout/.git/worktrees/foreign");
    let foreign = container.join("foreign");
    std::fs::create_dir_all(&other)?;
    std::fs::create_dir_all(&foreign)?;
    std::fs::write(other.join("commondir"), "../..")?;
    std::fs::write(foreign.join(".git"), format!("gitdir: {}", other.display()))?;
    let mut unrelated = event("foreign", START);
    unrelated.cwd = Some(cwd(&foreign));
    store.insert_events(vec![unrelated])?;
    let records = store.project_records()?;
    assert_eq!(records.len(), 3);
    assert_eq!(
        records[0].root_path,
        cwd(&std::fs::canonicalize(&container)?.join("task-old"))
    );
    Ok(())
}

#[test]
fn suggestions_and_duplicate_names_follow_project_metadata() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let mut first = event("first", START);
    first.cwd = Some("g:/synthetic/a/catalog".into());
    let mut second = event("second", START);
    second.cwd = Some("g:/synthetic/b/catalog".into());
    store.insert_events(vec![first, second])?;
    let records = store.project_records()?;
    assert_eq!(records[0].name, "catalog (a)");
    assert_eq!(records[1].name, "catalog (b)");
    let suggestions = store.project_suggestions()?;
    assert_eq!(suggestions.len(), 1);
    assert_eq!(
        suggestions[0].kind,
        tokencup_model::ProjectSuggestionKind::SameName
    );
    assert_eq!(
        suggestions[0].project_ids,
        [records[0].id.clone(), records[1].id.clone()]
    );
    store.set_project_hidden(&records[0].id, true)?;
    assert!(store.project_suggestions()?.is_empty());
    Ok(())
}

#[test]
fn migration_two_preserves_legacy_pruned_usage_and_cursors() -> TestResult {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("old.db");
    {
        let conn = Connection::open(&db)?;
        conn.execute_batch(include_str!("migration_1.sql"))?;
        conn.execute_batch(
            "PRAGMA user_version = 1;
             INSERT INTO daily_rollups VALUES ('2025-01-01', 'codex', 'g:/legacy/app', 'model',
                  2, 0, 14, 10, 0, 0, 0, 0, 4.0, 0.0, 1);
             INSERT INTO rollup_sessions VALUES ('2025-01-01', 'codex', 'g:/legacy/app', 'model', 's', 2);
             INSERT INTO sessions (harness, session_id, project_path, started_ms, last_active_ms, rating)
                  VALUES ('codex', 's', 'g:/legacy/app', 0, 0, 1);
             INSERT INTO cursors VALUES ('old-cursor', 10, 0, 0, NULL);",
        )?;
    }
    let store = Store::open(&db)?;
    let project = &store.project_records()?[0];
    assert_eq!(project.root_path, "g:/legacy/app");
    let row = &all_rollups(&store)?[0];
    assert_eq!(row.project_id, project.id);
    assert_eq!(
        (row.requests, row.sessions, row.tokens.input, row.cost_usd),
        (2, 1, 14, 4.0)
    );
    assert_eq!(
        store
            .get_session(Harness::Codex, "s")?
            .unwrap()
            .project_id
            .as_ref(),
        Some(&project.id)
    );
    assert_eq!(store.get_cursor("old-cursor")?.unwrap().byte_offset, 10);
    assert_eq!(schema_version(&store.conn)?, SCHEMA_VERSION);
    Ok(())
}

#[test]
fn account_login_migration_preserves_schema_three_data() -> TestResult {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("v3.db");
    {
        let conn = Connection::open(&db)?;
        for sql in &MIGRATIONS[..3] {
            conn.execute_batch(sql)?;
        }
        conn.pragma_update(None, "user_version", 3)?;
        conn.execute("INSERT INTO kv (key, value) VALUES ('marker', '42')", [])?;
    }
    let copy = dir.path().join("copy.db");
    std::fs::copy(&db, &copy)?;
    let store = Store::open(&copy)?;
    assert_eq!(schema_version(&store.conn)?, SCHEMA_VERSION);
    assert_eq!(store.kv_get("marker")?, Some(42));
    assert!(store.account_logins()?.is_empty());
    assert_eq!(schema_version(&Connection::open(&db)?)?, 3);
    Ok(())
}

#[test]
fn account_login_transitions_are_half_open_and_unchanged_observations_do_not_write() -> TestResult {
    const FIRST: &str = "0000000000000001";
    const SECOND: &str = "0000000000000002";
    let mut store = Store::open_in_memory()?;
    let harness = Harness::Codex;
    let changes = |store: &Store| -> rusqlite::Result<u64> {
        store
            .conn
            .query_row("SELECT total_changes()", [], |row| row.get(0))
    };
    assert!(store.record_account_login(harness, Some(FIRST), START)?);
    let before = changes(&store)?;
    assert!(!store.record_account_login(harness, Some(FIRST), START + 2)?);
    assert_eq!(changes(&store)?, before);
    assert!(store.record_account_login(harness, Some(SECOND), START + 3)?);
    assert!(store.record_account_login(harness, None, START + 5)?);
    assert!(!store.record_account_login(harness, None, START + 6)?);
    assert!(store.record_account_login(harness, Some(FIRST), START + 7)?);
    assert_eq!(
        store
            .account_logins()?
            .iter()
            .map(|login| (login.from_ms, login.to_ms))
            .collect::<Vec<_>>(),
        [
            (START, Some(START + 3)),
            (START + 3, Some(START + 5)),
            (START + 7, None)
        ]
    );
    store.insert_events(
        [-1, 0, 2, 3, 4, 5, 6, 7]
            .into_iter()
            .map(|offset| event(&format!("event-{offset}"), START + offset))
            .collect(),
    )?;
    let totals: BTreeMap<_, _> = store
        .subscription_usage_by_login(
            TimeRange {
                from_ms: START - 1,
                to_ms: START + 8,
            },
            false,
        )?
        .into_iter()
        .map(|row| (row.account_key, row.totals.requests_7d))
        .collect();
    assert_eq!(
        totals,
        BTreeMap::from([(None, 1), (Some(FIRST.into()), 3), (Some(SECOND.into()), 2)])
    );
    Ok(())
}

#[test]
#[ignore = "release-mode project resolution benchmark"]
fn bench_project_resolution() -> TestResult {
    let directory = tempfile::tempdir()?;
    let repo = directory.path().join("repo");
    std::fs::create_dir_all(repo.join(".git"))?;
    let paths: Vec<_> = (0..100)
        .map(|i| {
            let member = repo.join(format!("member-{i}"));
            std::fs::create_dir_all(&member)?;
            Ok(cwd(&member))
        })
        .collect::<std::io::Result<_>>()?;
    let mut store = Store::open_in_memory()?;
    store.resolver = Some(tokencup_collector::project::ProjectResolver::with_dirs(
        None,
        None,
        &[],
    ));
    for pass in ["new cwd", "cached cwd"] {
        let start = Instant::now();
        for path in &paths {
            let tx = store
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            projects::ensure_cwds(&tx, &mut store.resolver, [path.as_str()])?;
            tx.commit()?;
        }
        println!(
            "{pass}: {:.3} ms/cwd",
            start.elapsed().as_secs_f64() * 1_000.0 / paths.len() as f64
        );
    }
    Ok(())
}

#[test]
fn live_history_migrates_and_replays_without_resurrecting_pruned_usage() -> TestResult {
    use tokencup_collector::claude::ClaudeSource;
    use tokencup_model::UsageSource;

    let dir = tempfile::tempdir()?;
    let db = dir.path().join("history.db");
    let transcript = dir.path().join("projects/fixture/fixture-claude.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap())?;
    std::fs::write(
        &transcript,
        include_bytes!("../../../fixtures/live/claude.jsonl"),
    )?;
    let source = ClaudeSource::new(dir.path());
    let saved_rollups;
    {
        let mut store = Store::open(&db)?;
        let stats = source.sync(&mut ProjectIdentitySink::new(&mut store)?);
        assert!(stats.errors.is_empty());
        assert!(stats.events_inserted > 0);
        // This pre-pricing snapshot has only permanent rollups. Its pruned
        // requests have no surviving priced flags to backfill.
        saved_rollups = all_rollups(&store)?
            .into_iter()
            .map(|mut rollup| {
                rollup.unpriced_requests = 0;
                rollup
            })
            .collect::<Vec<_>>();
        store
            .conn
            .execute_batch(crate::quota_share::DROP_SHARE_SCHEMA)?;
        undo_price_schema(&store.conn)?;
        store.conn.execute_batch(UNDO_CLAUDE_CURSOR_SCHEMA)?;
        store.conn.execute_batch(UNDO_CAPTURE_SCHEMA)?;
        store.conn.execute_batch(UNDO_SUBSCRIPTION_USAGE_SCHEMA)?;
        store.conn.execute_batch(UNDO_ROUTE_SCHEMA)?;
        store.conn.execute_batch(
            "DROP TABLE git_pr_members;
             DROP TABLE git_language_lines;
             DROP TABLE git_branch_tips;
             DROP TABLE git_commits;
             DROP TABLE git_projects;
             DROP TABLE git_repos;
             DROP TRIGGER read_request_insert;
             DROP TRIGGER read_request_update;
             DROP TRIGGER read_request_delete;
             DROP VIEW read_request_fields;
             DROP TABLE read_request_index;
             DELETE FROM kv WHERE key = 'read.request_index';
             DROP TRIGGER read_event_insert;
             DROP TRIGGER read_event_update;
             DROP TRIGGER read_event_delete;
             DROP VIEW read_changed_events;
             DROP VIEW read_hours;
             DROP VIEW read_tools;
             DROP TABLE read_hour_usage;
             DROP TABLE read_hour_tools;
             DROP TABLE read_timing_chunks;
             DROP TABLE read_session_hours;
             DROP TABLE read_pending;
             DROP TABLE read_dirty_days;
             DROP INDEX sessions_rated;
             DELETE FROM events;
             UPDATE cursors SET parser_state = json_remove(parser_state, '$.turns');
             DROP TABLE history_shortfalls;
             DROP TABLE history_candidates;
             DROP TABLE history_pruned_usage;
             DROP TABLE history_pruned_messages;
             DROP INDEX history_active_source;
             DROP INDEX history_active_message;
             DROP INDEX history_event_span;
             ALTER TABLE events DROP COLUMN history_source;
             ALTER TABLE events DROP COLUMN history_rank;
             ALTER TABLE events DROP COLUMN history_message;
             ALTER TABLE sessions DROP COLUMN history_collected;
             DROP TRIGGER sync_imported_event_delete;
             DROP INDEX events_imported_session;
             DROP INDEX rollup_sessions_identity;
             DROP TRIGGER retained_day_add;
             DROP TRIGGER retained_day_remove;
             DROP TRIGGER retained_day_move;
             DROP TABLE retained_day_bounds;
             DROP INDEX events_local_date;
             CREATE INDEX events_local_date ON events (local_date);
             DROP TRIGGER sync_event_insert;
             DROP TRIGGER sync_event_update;
             DROP TRIGGER sync_event_delete;
             ALTER TABLE events DROP COLUMN imported;
             DROP TRIGGER sync_session_insert;
             DROP TRIGGER sync_session_update;
             DROP TRIGGER sync_quota_insert;
             DROP TRIGGER sync_quota_update;
             DROP TRIGGER sync_quota_delete;
             DROP TRIGGER sync_plan_insert;
             DROP TRIGGER sync_plan_update;
             DROP TRIGGER sync_plan_delete;
             DROP TRIGGER sync_daily_project;
             DROP TRIGGER sync_project_update;
             DROP TRIGGER sync_project_insert;
             DROP TABLE sync_peer_rows;
             DROP TABLE sync_peers;
             DROP TABLE sync_peer_version;
             DROP TABLE sync_rows;
             DROP TABLE sync_dirty;
             DROP TABLE sync_login_dirty;
             DROP TABLE sync_clock;
             DELETE FROM kv WHERE key = 'device:id';
             DROP INDEX sessions_last_active;
             ALTER TABLE sessions DROP COLUMN busy_ms;
             ALTER TABLE sessions DROP COLUMN awaiting_user_ms;
             DROP TABLE account_logins;
             DROP TABLE plan_history;
             DELETE FROM kv WHERE key = 'subscription:plan-version';
             INSERT INTO project_rules (id, action) VALUES
                 ('older-hide', json_object('kind', 'hide', 'projectId', 'legacy', 'hidden', json('true'))),
                 ('latest-hide', json_object('kind', 'hide', 'projectId', 'legacy', 'hidden', json('false')));
             PRAGMA user_version = 2;",
        )?;
    }

    let mut store = Store::open(&db)?;
    let rules = store.project_rules()?;
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].id, "latest-hide");
    assert!(matches!(
        rules[0].action,
        tokencup_model::ProjectRuleAction::Hide { hidden: false, .. }
    ));
    let query = SessionQuery {
        range: None,
        harness: Some(Harness::Claude),
        project_id: None,
        session_id: None,
        search: None,
        limit: 10,
        offset: 0,
        ..Default::default()
    };
    assert_eq!(store.sessions(&query)?[0].busy_ms, None);
    let replay = source.sync(&mut ProjectIdentitySink::new(&mut store)?);
    assert!(replay.errors.is_empty());
    assert_eq!(replay.files_changed, 0);
    assert_eq!(replay.sessions_upserted, 1);
    assert_eq!(replay.events_inserted, 0);
    assert_eq!(all_rollups(&store)?, saved_rollups);
    let rows = store.sessions(&query)?;
    assert_eq!(
        (rows[0].busy_ms, rows[0].awaiting_user_ms),
        (Some(35_000), Some(10_000))
    );
    assert_eq!(rows[0].requests, 0);
    assert_eq!(source.sync(&mut store).files_changed, 0);

    let mut file = std::fs::OpenOptions::new().append(true).open(&transcript)?;
    use std::io::Write;
    writeln!(
        file,
        r#"{{"type":"assistant","timestamp":"2026-05-10T13:00:55Z","message":{{"stop_reason":"end_turn"}}}}"#
    )?;
    let stats = source.sync(&mut store);
    assert!(stats.errors.is_empty());
    let row = &store.sessions(&query)?[0];
    assert_eq!(
        (row.busy_ms, row.awaiting_user_ms),
        (Some(45_000), Some(10_000))
    );
    Ok(())
}

#[test]
fn opencode_history_uses_native_message_boundaries() -> TestResult {
    use tokencup_collector::opencode::OpenCodeSource;
    use tokencup_model::UsageSource;

    let dir = tempfile::tempdir()?;
    {
        let conn = Connection::open(dir.path().join("opencode.db"))?;
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, directory TEXT,
                time_created INTEGER, time_updated INTEGER);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT,
                time_created INTEGER, time_updated INTEGER, data TEXT);",
        )?;
        conn.execute_batch(include_str!("../../../fixtures/live/opencode.sql"))?;
    }
    let mut store = Store::open_in_memory()?;
    let stats = OpenCodeSource::new(dir.path()).sync(&mut store);
    assert!(stats.errors.is_empty());
    let rows = store.sessions(&SessionQuery {
        range: None,
        harness: Some(Harness::Opencode),
        project_id: None,
        session_id: None,
        search: None,
        limit: 10,
        offset: 0,
        ..Default::default()
    })?;
    assert_eq!(
        (rows[0].busy_ms, rows[0].awaiting_user_ms),
        (Some(4_000), Some(1_000))
    );
    Ok(())
}

#[test]
fn recap_session_activity_matches_metadata_edges_hidden_cwds_and_ties() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let range = TimeRange {
        from_ms: START + 10,
        to_ms: START + 2 * DAY + 10,
    };
    let compare = |store: &Store| -> TestResult {
        let mut groups = Vec::new();
        let found = store.session_activity(range, true, |_, h, _, _, id, t| {
            groups.push((h, id.to_owned(), t));
        })?;
        assert_eq!(found, store.longest_session(range)?);
        assert!(groups
            .iter()
            .all(|(_, _, time)| (range.from_ms..range.to_ms).contains(time)));
        Ok(())
    };
    compare(&store)?;
    let mut events = Vec::new();
    for (harness, id) in [
        (Harness::Claude, "x"),
        (Harness::Codex, "x"),
        (Harness::Codex, "a"),
    ] {
        for offset in [9, 10, DAY, 2 * DAY + 9, 2 * DAY + 10] {
            let mut row = event(&format!("{harness:?}-{id}-{offset}"), START + offset);
            row.session_id = id.into();
            row.harness = harness;
            events.push(row);
        }
    }
    store.insert_events(events)?;
    compare(&store)?;
    for (id, first, last, cwd) in [
        ("x", -DAY, 3 * DAY, "g:/work"),
        ("a", -5 * DAY, DAY, "/synthetic-recap/hidden"),
        ("only-meta", -10 * DAY, DAY, "g:/work"),
    ] {
        store.upsert_session(SessionMeta {
            cwd: Some(cwd.into()),
            started_ms: START + first,
            last_active_ms: START + last,
            ..session(id)
        })?;
        compare(&store)?;
        if id == "a" {
            let hidden = store
                .project_records()?
                .into_iter()
                .find(|p| p.name == "hidden")
                .unwrap();
            store.set_project_hidden(&hidden.id, true)?;
            compare(&store)?;
        }
    }
    Ok(())
}

#[test]
fn session_pages_keep_legacy_prices_and_route_boundaries() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let window = TimeRange {
        from_ms: START,
        to_ms: START + DAY,
    };
    let mut outside_page = event("other-session", START + 10);
    outside_page.session_id = "other".into();
    store.insert_events(vec![
        event("pre-route", START + 5),
        event("route-a", START + 3_600_005),
        event("route-b", START + 3_600_006),
        outside_page,
    ])?;
    // Simulate legacy summaries before routes and before price provenance.
    // Two routed rows share the same hour and must not double-count either price.
    store.conn.execute_batch(
        "UPDATE events SET price_source = 2 WHERE id IN ('pre-route', 'route-a');
         UPDATE events SET imported_route = 'subscription' WHERE id = 'route-a';
         UPDATE events SET imported_route = 'api', price_source = 0, cost_usd = NULL WHERE id = 'route-b';"
    )?;
    heavy_reads::refresh(&store.conn)?;
    store.conn.execute_batch(
        "INSERT INTO read_session_hours
         SELECT harness, session_id, hour_ms, local_date, project_key, model, first_ms, last_ms,
                first_event, requests, tool_calls, cost_usd, input, output, cache_read, cache_write,
                cache_write_1h, reasoning, NULL, NULL, NULL, NULL
         FROM read_session_hours_routes WHERE route = 'unknown';
         DELETE FROM read_session_hours_routes WHERE route = 'unknown';
         UPDATE read_session_hours_routes SET estimated_cost_usd = NULL, unpriced_requests = NULL;",
    )?;
    let query = SessionQuery {
        range: Some(window),
        limit: 1,
        ..Default::default()
    };
    let row = store.sessions(&query)?.remove(0);
    assert_eq!(row.meta.session_id, "thread-1");
    assert_eq!((row.requests, row.tool_calls), (3, 9));
    assert_eq!(row.estimated_cost_usd, 3.0);
    assert_eq!(row.unpriced_requests, 1);
    let other = store
        .sessions(&SessionQuery { offset: 1, ..query })?
        .remove(0);
    assert_eq!(other.meta.session_id, "other");
    assert_eq!(
        (
            other.requests,
            other.estimated_cost_usd,
            other.unpriced_requests
        ),
        (1, 0.0, 0)
    );
    Ok(())
}

#[test]
fn recent_session_queries_preserve_hidden_usage_and_exact_range_edges() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let now = chrono::Utc::now().timestamp_millis();
    let mut visible = event("cache-visible", now - 60_000);
    visible.cwd = Some("/b37-fixture/visible".into());
    visible.tool_calls = 3;
    let mut hidden = visible.clone();
    hidden.id = "cache-hidden".into();
    hidden.cwd = Some("/b37-fixture/hidden".into());
    hidden.ts_ms += 30_000;
    hidden.tool_calls = 10;
    store.insert_events(vec![visible.clone(), hidden.clone()])?;
    let hidden_project = store
        .project_records()?
        .into_iter()
        .find(|project| project.name == "hidden")
        .unwrap();
    let hide = store.set_project_hidden(&hidden_project.id, true)?;

    let mut query = SessionQuery {
        range: Some(TimeRange {
            from_ms: now - 120_000,
            to_ms: now + 1,
        }),
        limit: 1,
        ..SessionQuery::default()
    };
    let row = store.sessions(&query)?.remove(0);
    assert_eq!((row.requests, row.tool_calls), (1, 3));
    assert_eq!(row.meta.last_active_ms, visible.ts_ms);

    let show = store.set_project_hidden(&hidden_project.id, false)?;
    assert_eq!(show.id, hide.id);
    assert_eq!(store.project_rules()?, vec![show]);
    let row = store.sessions(&query)?.remove(0);
    assert_eq!((row.requests, row.tool_calls), (2, 13));
    query.range.as_mut().unwrap().from_ms = hidden.ts_ms;
    let row = store.sessions(&query)?.remove(0);
    assert_eq!((row.requests, row.tool_calls), (1, 10));
    Ok(())
}

#[test]
fn heavy_read_summaries_follow_replacements_repricing_and_pruning() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let mut original = event("streaming", START + 15);
    original.tokens.output = 75;
    let mut other = original.clone();
    other.id = "retained".into();
    other.ts_ms += DAY;
    let mut another_harness = original.clone();
    another_harness.id = "parallel-harness".into();
    another_harness.harness = Harness::Claude;
    original.capture.observed = true;
    original.capture.error_kind = Some(tokencup_model::ErrorKind::Timeout);
    store.insert_events(vec![original.clone(), other.clone(), another_harness])?;

    let range = TimeRange {
        from_ms: START,
        to_ms: START + 3 * DAY,
    };
    let filter = UsageFilter::default();
    let verify = |store: &Store| -> TestResult {
        let raw = scan(store, range, filter)?;
        let hours = store.hour_usage(range, filter)?;
        assert_eq!(
            hours.iter().map(|hour| hour.requests).sum::<u64>(),
            raw.len() as u64
        );
        assert_eq!(
            hours.iter().map(|hour| hour.tokens.output).sum::<u64>(),
            raw.iter().map(|row| row.event.tokens.output).sum::<u64>()
        );
        let raw_cost: f64 = raw.iter().filter_map(|row| row.event.cost_usd).sum();
        let rollup_cost: f64 = hours.iter().map(|hour| hour.cost_usd).sum();
        assert!((raw_cost - rollup_cost).abs() <= 1e-6);
        let mut tools = BTreeMap::<String, u64>::new();
        store.tool_counts(range, filter, |name, count| {
            *tools.entry(name).or_default() += count
        })?;
        assert_eq!(
            tools.values().sum::<u64>(),
            raw.iter()
                .map(|row| row.event.tool_names.len() as u64)
                .sum::<u64>()
        );
        let mut timed = 0;
        store.timing_histograms(range, filter, |_, _, samples| {
            timed += samples.iter().map(|sample| sample.count).sum::<u64>()
        })?;
        assert_eq!(timed, raw.len() as u64);
        let mut kinds = [0; 8];
        store.analytics_error_kinds(range, filter, None, |_, _, _, _, kind, count| {
            kinds[usize::from(crate::capture::error_code(kind))] += count;
        })?;
        let mut expected = [0; 8];
        for row in &raw {
            if let Some(kind) = row.event.capture.error_kind {
                expected[usize::from(crate::capture::error_code(kind))] += 1;
            }
        }
        assert_eq!(kinds, expected);
        let page = store.sessions(&SessionQuery {
            range: Some(range),
            limit: 50,
            ..Default::default()
        })?;
        assert_eq!(
            page.iter().map(|row| row.requests).sum::<u64>(),
            raw.len() as u64
        );
        assert_eq!(
            page.iter().map(|row| row.tool_calls).sum::<u64>(),
            raw.iter()
                .map(|row| u64::from(row.event.tool_calls))
                .sum::<u64>()
        );
        Ok(())
    };
    verify(&store)?;
    original.ts_ms += DAY / 24;
    original.model = "final".into();
    original.tokens.output = 150;
    original.tool_calls = 1;
    original.tool_names.clear();
    original.capture.error_kind = Some(tokencup_model::ErrorKind::RateLimit);
    assert_eq!(store.insert_events(vec![original.clone()])?, 0);
    assert_eq!(store.insert_events(vec![original])?, 0);
    verify(&store)?;
    store.reprice_all(&TestPricer)?;
    verify(&store)?;
    store.prune_events_before(other.ts_ms + 1)?;
    verify(&store)
}

pub(crate) const UNDO_CAPTURE_SCHEMA: &str = "
    DROP TRIGGER read_event_update;
    DROP TRIGGER read_event_delete;
    CREATE TRIGGER read_event_update AFTER UPDATE ON events BEGIN SELECT 1; END;
    CREATE TRIGGER read_event_delete AFTER DELETE ON events BEGIN SELECT 1; END;
    DROP VIEW routed_changed_events;
    DROP TABLE read_dirty_hours;
    DROP INDEX events_error_kind_time;
    DROP INDEX IF EXISTS events_session_effort;
    DROP TRIGGER IF EXISTS read_event_effort_update;
    DROP VIEW read_error_hours;
    DROP TABLE read_hour_error_kinds;
    DROP TABLE archived_daily_error_kinds;
    DROP TABLE captured_edits;
    DROP TABLE captured_tools;
    DROP TABLE captured_turns;
    DROP TABLE captured_session_facts;
    DROP TABLE captured_session_models;
    ALTER TABLE events DROP COLUMN effort;
    ALTER TABLE events DROP COLUMN error_kind;
    ALTER TABLE events DROP COLUMN capture_observed;
";

pub(crate) const UNDO_CLAUDE_CURSOR_SCHEMA: &str = "
    DROP TABLE claude_cursor_responses;
    DROP INDEX cursors_claude_response_set;
    ALTER TABLE cursors DROP COLUMN claude_response_set;
    DROP INDEX events_imported_time;";

pub(crate) const UNDO_ROUTE_SCHEMA: &str = "
DROP TRIGGER read_request_update;
CREATE TRIGGER read_request_update AFTER UPDATE ON events BEGIN SELECT 1; END;
DROP VIEW read_request_fields;
CREATE VIEW read_request_fields AS SELECT id AS event_id FROM events;
DROP VIEW routed_events;
DROP VIEW read_timings;
DROP VIEW read_sessions_hours;
DROP VIEW read_hours;
DROP VIEW read_tools;
CREATE VIEW read_hours AS SELECT *, NULLIF(project_key, '') AS project_id FROM read_hour_usage;
CREATE VIEW read_tools AS SELECT *, NULLIF(project_key, '') AS project_id FROM read_hour_tools;
DROP TABLE read_hour_usage_routes;
DROP TABLE read_hour_tools_routes;
DROP TABLE read_timing_chunks_routes;
DROP TRIGGER IF EXISTS event_only_sessions_route_insert;
DROP TRIGGER IF EXISTS event_only_sessions_route_delete;
DROP TRIGGER IF EXISTS event_only_sessions_legacy_insert;
DROP TRIGGER IF EXISTS event_only_sessions_legacy_delete;
DROP TRIGGER IF EXISTS event_only_sessions_meta_insert;
DROP TRIGGER IF EXISTS event_only_sessions_meta_delete;
DROP TABLE IF EXISTS event_only_sessions;
DROP INDEX IF EXISTS sessions_null_cwd;
DROP TABLE read_session_hours_routes;
DROP TABLE route_logins;
DROP TABLE route_labels;
ALTER TABLE events DROP COLUMN imported_route;
ALTER TABLE history_candidates DROP COLUMN imported_route;
";

pub(crate) const UNDO_SUBSCRIPTION_USAGE_SCHEMA: &str = "
DROP TRIGGER subscription_usage_edit;
DROP TRIGGER subscription_usage_delete;
DROP TRIGGER subscription_usage_route_insert;
DROP TRIGGER subscription_usage_route_update;
DROP TRIGGER subscription_usage_route_delete;
DROP TRIGGER subscription_usage_quota_edit;
DROP TRIGGER subscription_usage_quota_delete;
DROP TRIGGER subscription_usage_plan_insert;
DROP TRIGGER subscription_usage_plan_edit;
DROP TRIGGER subscription_usage_plan_delete;
DROP TABLE subscription_usage_repairs;
DROP TABLE subscription_usage_revision;
";

pub(crate) fn undo_price_schema(conn: &Connection) -> StoreResult<()> {
    let original_triggers = [
        ("sync_event_update", include_str!("migration_7.sql")),
        ("read_request_update", include_str!("migration_11.sql")),
        ("subscription_usage_edit", include_str!("migration_19.sql")),
        ("quota_rate_usage_edit", include_str!("migration_20.sql")),
        (
            "retained_event_count_edit",
            include_str!("migration_22.sql"),
        ),
    ];
    for (name, migration) in original_triggers {
        if conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = ?)",
            [name],
            |r| r.get(0),
        )? {
            let plain = format!("CREATE TRIGGER {name}");
            let optional = format!("CREATE TRIGGER IF NOT EXISTS {name}");
            let (_, body) = migration
                .split_once(&plain)
                .or_else(|| migration.split_once(&optional))
                .unwrap();
            let (body, _) = body.split_once("\nEND;").unwrap();
            conn.execute_batch(&format!("DROP TRIGGER {name}; {plain}{body}\nEND;"))?;
        }
    }
    conn.execute_batch(
        "DROP TRIGGER price_seen_estimate_insert;
         DROP TRIGGER price_seen_estimate_delete;
         DROP TRIGGER price_seen_estimate_edit;
         DROP TABLE price_seen_estimates;
         DROP TRIGGER price_summary_edit;
         ALTER TABLE sync_clock DROP COLUMN price_provenance;
         DROP VIEW read_sessions_hours;
         ALTER TABLE read_session_hours DROP COLUMN estimated_cost_usd;
         ALTER TABLE read_session_hours DROP COLUMN unpriced_requests;
         ALTER TABLE read_session_hours DROP COLUMN estimated_requests;
         ALTER TABLE read_session_hours_routes DROP COLUMN estimated_cost_usd;
         ALTER TABLE read_session_hours_routes DROP COLUMN unpriced_requests;
         ALTER TABLE read_session_hours_routes DROP COLUMN estimated_requests;
         CREATE VIEW read_sessions_hours AS
         SELECT *, 'unknown' AS route, NULLIF(project_key, '') AS project_id FROM read_session_hours
         UNION ALL SELECT *, NULLIF(project_key, '') AS project_id FROM read_session_hours_routes;
         DROP TRIGGER price_seen_insert;
         DROP TRIGGER price_seen_delete;
         DROP TRIGGER price_seen_edit;
         DROP TRIGGER price_overview_revision;
         DROP TRIGGER read_event_update;
         DROP TRIGGER price_arrival;
         DROP TABLE price_arrivals;
         DROP TABLE price_reprice_queue;
         DROP TABLE price_upgrade;
         DROP TABLE price_seen;
         DROP VIEW read_hours;
         ALTER TABLE events DROP COLUMN price_source;
         ALTER TABLE events DROP COLUMN price_from;
         ALTER TABLE events DROP COLUMN price_patch;
         ALTER TABLE daily_rollups DROP COLUMN estimated_cost_usd;
         ALTER TABLE daily_rollups DROP COLUMN unpriced_requests;
         ALTER TABLE daily_rollups DROP COLUMN estimated_requests;
         ALTER TABLE read_hour_usage DROP COLUMN estimated_cost_usd;
         ALTER TABLE read_hour_usage DROP COLUMN unpriced_requests;
         ALTER TABLE read_hour_usage DROP COLUMN estimated_requests;
         ALTER TABLE read_hour_usage_routes DROP COLUMN estimated_cost_usd;
         ALTER TABLE read_hour_usage_routes DROP COLUMN unpriced_requests;
         ALTER TABLE read_hour_usage_routes DROP COLUMN estimated_requests;
         CREATE VIEW read_hours AS
         SELECT *, 'unknown' AS route, NULLIF(project_key, '') AS project_id FROM read_hour_usage
         UNION ALL SELECT *, NULLIF(project_key, '') AS project_id FROM read_hour_usage_routes;
         CREATE TRIGGER read_event_update AFTER UPDATE ON events BEGIN SELECT 1; END;",
    )?;
    Ok(())
}

#[test]
fn sparse_session_page_includes_event_only_rows_ties_and_full_range_totals() -> TestResult {
    let mut store = Store::open_in_memory()?;
    for (id, day) in [("a", 30), ("c", 20), ("d", 20), ("e", 10)] {
        store.upsert_session(SessionMeta {
            last_active_ms: START + day * DAY,
            ..session(id)
        })?;
    }
    store.insert_events(vec![
        UsageEvent {
            session_id: "b".into(),
            ..event("recent", START + 20 * DAY)
        },
        UsageEvent {
            session_id: "b".into(),
            ..event("old", START + DAY)
        },
    ])?;
    let rows = store.sessions(&SessionQuery {
        range: Some(TimeRange {
            from_ms: START,
            to_ms: START + 31 * DAY,
        }),
        limit: 2,
        offset: 1,
        ..Default::default()
    })?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].meta.session_id, "b");
    assert_eq!(rows[0].requests, 2);
    assert_eq!(rows[1].meta.session_id, "c");
    Ok(())
}

#[test]
fn legacy_file_reopens_in_place_with_events_and_settings() -> TestResult {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("ccpulse.db");
    {
        let mut store = Store::open(&path)?;
        store.kv_set("settings", "retained")?;
        store.insert_events(vec![event("retained", START)])?;
    }
    let paths = DataPaths::in_dir(temp.path().to_owned());
    assert_eq!(paths.db, path);
    let store = Store::open(paths.db)?;
    assert_eq!(
        store.kv_get::<String>("settings")?.as_deref(),
        Some("retained")
    );
    let count = |sql| store.conn.query_row(sql, [], |row| row.get::<_, i64>(0));
    assert_eq!(count("SELECT COUNT(*) FROM events WHERE id='retained'")?, 1);
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM sqlite_schema
         WHERE sql GLOB '*ccpulse_*' OR sql GLOB '*tokencup_*'"
        )?,
        0
    );
    assert!(!temp.path().join("tokencup.db").exists());
    Ok(())
}

#[test]
fn recent_model_search_keeps_ties_old_usage_and_sparse_matches() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let mut events = Vec::new();
    for i in 0..540 {
        let id = format!("raw-{i:03}");
        // Pairs share a timestamp, including across the page boundary.
        let ts = START + (i / 2 + 1) * 60_000;
        store.upsert_session(SessionMeta {
            last_active_ms: ts,
            ..session(&id)
        })?;
        events.push(UsageEvent {
            session_id: id.clone(),
            model: if i < 5 { "rare-model" } else { "dense-model" }.into(),
            ..event(&id, ts)
        });
    }
    // An event-only row ranks first, and a recent row also has older spend.
    for id in ["event-only", "raw-539"] {
        events.push(UsageEvent {
            session_id: id.into(),
            model: "dense-model".into(),
            ..event(
                &format!("extra-{id}"),
                if id == "event-only" {
                    START + DAY
                } else {
                    START + 1
                },
            )
        });
    }
    store.insert_events(events)?;
    let mut q = SessionQuery {
        range: Some(TimeRange {
            from_ms: START + 1,
            to_ms: START + DAY + 1,
        }),
        limit: 4,
        search: Some("DENSE-MODEL".into()),
        ..Default::default()
    };
    let page = store.sessions(&q)?;
    assert_eq!(page[0].meta.session_id, "event-only");
    assert_eq!(page[2].meta.session_id, "raw-539");
    assert_eq!(page[2].requests, 2);
    for offset in [0, 4, 12] {
        q.offset = offset;
        assert_eq!(
            store.sessions(&q)?,
            store.session_rows(&q, i64::MIN, START + 1, None, None)?
        );
    }
    // A model name is only a hint. All five hits predate the indexed probe.
    q.search = Some("rare-model".into());
    q.offset = 3;
    let sparse = store.sessions(&q)?;
    assert_eq!(sparse.len(), 2);
    assert_eq!(
        sparse,
        store.session_rows(&q, i64::MIN, START + 1, None, None)?
    );
    Ok(())
}

#[test]
fn grouped_window_preserves_old_child_matches_and_falls_back_on_skew() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let mut events = Vec::new();
    for i in 0..1200 {
        let id = format!("tree-{i:04}");
        let ts = START + (i / 3 + 1) * 60_000 + i64::from(i == 1199);
        store.upsert_session(SessionMeta {
            title: (i < 850).then(|| "archive".into()),
            last_active_ms: ts,
            ..session(&id)
        })?;
        events.push(UsageEvent {
            session_id: id.clone(),
            ..event(&id, ts)
        });
        if i < 810 || i % 2 == 0 {
            store.write_session_lineage(
                Harness::Codex,
                &id,
                tokencup_model::SessionLineage {
                    parent_session_id: (i == 0).then(|| "tree-1199".into()),
                    agent_role: Some("reviewer".into()),
                    ..Default::default()
                },
            )?;
        }
    }
    store.insert_events(events)?;
    for term in ["reviewer", "archive"] {
        let mut q = SessionQuery {
            range: Some(TimeRange {
                from_ms: START,
                to_ms: START + DAY,
            }),
            group_by_task: Some(true),
            limit: 2000, // Full scan as the reference for each ordered page.
            search: Some(term.into()),
            ..Default::default()
        };
        let all = store.sessions(&q)?;
        assert!(all.len() > 800);
        assert_eq!(all[0].meta.session_id, "tree-1199");
        assert_eq!(all[0].requests, 2);
        assert_eq!(
            all[0].matched_child_ids.as_deref(),
            Some(&["tree-0000".to_string()][..])
        );
        // Most archive matches are old. Never return a short window as a full page.
        q.limit = 17;
        for offset in [0, 17, 34, 119] {
            q.offset = offset;
            let page = store.sessions(&q)?;
            assert_eq!(page, &all[offset as usize..offset as usize + 17]);
        }
    }
    Ok(())
}

#[test]
fn large_session_search_null_columns_unicode_wildcards_event_only_and_hidden() -> TestResult {
    let mut store = Store::open_in_memory()?;
    let hour = DAY / 24;
    let alpha_cwd = "g:/work/alpha";
    let beta_cwd = "g:/work/beta";
    let hidden_cwd = "g:/work/secret-hidden";

    // Seed 540 sessions (> 512 threshold so `try_sessions_raw_search_fast` and grouped search
    // closure both activate) with widespread NULL metadata (`title`, `git_branch`, `cwd`, lineage).
    let mut batch_events = Vec::with_capacity(560);
    let mut batch_sessions = Vec::with_capacity(560);
    for i in 0..540_i64 {
        let sid = format!("bulk-sess-{i:04}");
        let ts = START + (i % 48) * hour;
        let cwd = if i % 2 == 0 { alpha_cwd } else { beta_cwd };
        let null_title = i % 3 == 0;
        let null_branch = i % 2 == 0;
        batch_sessions.push(SessionMeta {
            harness: Harness::Codex,
            session_id: sid.clone(),
            project_id: None,
            cwd: Some(cwd.into()),
            git_branch: (!null_branch).then(|| "main".into()),
            title: (!null_title).then(|| format!("Bulk item {i}")),
            started_ms: ts,
            last_active_ms: ts + 100,
            source_path: None,
        });
        batch_events.push(UsageEvent {
            session_id: sid,
            cwd: Some(cwd.into()),
            git_branch: (!null_branch).then(|| "main".into()),
            ..event(&format!("ev-bulk-{i:04}"), ts)
        });
    }

    // 1. Session with NULL `title` and NULL `git_branch` in `sessions`, matching ONLY via
    // event-level `git_branch` (ASCII + non-ASCII Unicode).
    batch_sessions.push(SessionMeta {
        harness: Harness::Codex,
        session_id: "null-branch-ev-ascii".into(),
        project_id: None,
        cwd: Some(alpha_cwd.into()),
        git_branch: None,
        title: None,
        started_ms: START + 10 * hour,
        last_active_ms: START + 10 * hour + 50,
        source_path: None,
    });
    batch_events.push(UsageEvent {
        session_id: "null-branch-ev-ascii".into(),
        cwd: Some(alpha_cwd.into()),
        git_branch: Some("feat/EventBranchMarker".into()),
        ..event("ev-null-branch-ascii", START + 10 * hour)
    });

    batch_sessions.push(SessionMeta {
        harness: Harness::Codex,
        session_id: "null-branch-ev-unicode".into(),
        project_id: None,
        cwd: Some(alpha_cwd.into()),
        git_branch: None,
        title: None,
        started_ms: START + 11 * hour,
        last_active_ms: START + 11 * hour + 50,
        source_path: None,
    });
    batch_events.push(UsageEvent {
        session_id: "null-branch-ev-unicode".into(),
        cwd: Some(alpha_cwd.into()),
        git_branch: Some("ÉCRIRE-BRANCHE".into()),
        ..event("ev-null-branch-unicode", START + 11 * hour)
    });

    // 2. Session with NULL `cwd`, NULL `git_branch`, NULL `title` in `sessions`, resolved
    // to project alpha via its event's `cwd` + `git_branch`.
    batch_sessions.push(SessionMeta {
        harness: Harness::Codex,
        session_id: "null-cwd-sess".into(),
        project_id: None,
        cwd: None,
        git_branch: None,
        title: None,
        started_ms: START + 12 * hour,
        last_active_ms: START + 12 * hour + 50,
        source_path: None,
    });
    batch_events.push(UsageEvent {
        session_id: "null-cwd-sess".into(),
        cwd: Some(alpha_cwd.into()),
        git_branch: Some("NullCwdBranchToken".into()),
        ..event("ev-null-cwd", START + 12 * hour)
    });

    // 3. Event-only session (NO `sessions` row at all!) belonging to project alpha.
    batch_events.push(UsageEvent {
        session_id: "event-only-orphan-77".into(),
        cwd: Some(alpha_cwd.into()),
        git_branch: Some("OrphanEventBranch99".into()),
        ..event("ev-orphan-77", START + 13 * hour)
    });

    // 4. Literal `%`, `_`, `!` title cases + near-miss decoys to verify LIKE escaping.
    for (sid, title) in [
        ("lit-pct-hit", "Progress 100% done"),
        ("lit-pct-miss", "Progress 1000 done"),
        ("lit-under-hit", "Token foo_bar check"),
        ("lit-under-miss", "Token fooXbar check"),
        ("lit-bang-hit", "Alert wow!%end"),
        ("lit-bang-miss", "Alert wow!Xend"),
        ("uni-title-hit", "ÉCRIRE LE RAPPORT ÜBER МОСКВА"),
    ] {
        batch_sessions.push(SessionMeta {
            harness: Harness::Codex,
            session_id: sid.into(),
            project_id: None,
            cwd: Some(alpha_cwd.into()),
            git_branch: None,
            title: Some(title.into()),
            started_ms: START + 14 * hour,
            last_active_ms: START + 14 * hour + 50,
            source_path: None,
        });
        batch_events.push(UsageEvent {
            session_id: sid.into(),
            cwd: Some(alpha_cwd.into()),
            git_branch: None,
            ..event(&format!("ev-{sid}"), START + 14 * hour)
        });
    }

    // 5. Hidden project session + hidden event-only session containing matching terms.
    batch_sessions.push(SessionMeta {
        harness: Harness::Codex,
        session_id: "hidden-meta-sess".into(),
        project_id: None,
        cwd: Some(hidden_cwd.into()),
        git_branch: Some("feat/EventBranchMarker".into()),
        title: Some("ÉCRIRE 100% foo_bar".into()),
        started_ms: START + 15 * hour,
        last_active_ms: START + 15 * hour + 50,
        source_path: None,
    });
    batch_events.push(UsageEvent {
        session_id: "hidden-meta-sess".into(),
        cwd: Some(hidden_cwd.into()),
        git_branch: Some("feat/EventBranchMarker".into()),
        ..event("ev-hidden-meta", START + 15 * hour)
    });
    batch_events.push(UsageEvent {
        session_id: "hidden-event-only-77".into(),
        cwd: Some(hidden_cwd.into()),
        git_branch: Some("OrphanEventBranch99".into()),
        ..event("ev-hidden-orphan", START + 15 * hour)
    });

    store.insert_events(batch_events)?;
    for meta in batch_sessions {
        store.upsert_session(meta)?;
    }

    // Add a lineage row with NULL `agent_role`/`agent_path`/`session_kind` to stress LEFT JOIN NULLs.
    store.conn.execute(
        "INSERT INTO session_lineages (harness, session_id, parent_session_id, agent_role, agent_path, session_kind, effort)
         VALUES ('codex', 'bulk-sess-0001', NULL, NULL, NULL, NULL, NULL)",
        [],
    )?;

    let projects = store.project_records()?;
    let alpha_id = projects
        .iter()
        .find(|p| p.root_path == alpha_cwd)
        .expect("alpha project")
        .id
        .clone();
    let hidden_id = projects
        .iter()
        .find(|p| p.root_path == hidden_cwd)
        .expect("hidden project")
        .id
        .clone();
    store.set_project_hidden(&hidden_id, true)?;

    // Confirm > 512 sessions and event_only_sessions tracked both event-only rows.
    let sess_count: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
    assert!(
        sess_count > 512,
        "expected > 512 sessions, got {sess_count}"
    );
    let eos_count: i64 =
        store
            .conn
            .query_row("SELECT COUNT(*) FROM event_only_sessions", [], |r| r.get(0))?;
    assert_eq!(eos_count, 2);

    let full_range = TimeRange {
        from_ms: START - DAY,
        to_ms: START + 4 * DAY,
    };

    let run = |search: &str, project_id: Option<&str>, grouped: bool| -> StoreResult<Vec<String>> {
        let rows = store.sessions(&SessionQuery {
            range: Some(full_range),
            project_id: project_id.map(str::to_owned),
            search: Some(search.into()),
            group_by_task: Some(grouped),
            limit: 50,
            offset: 0,
            ..Default::default()
        })?;
        Ok(rows.into_iter().map(|r| r.meta.session_id).collect())
    };

    for grouped in [false, true] {
        for proj in [None, Some(alpha_id.as_str())] {
            // Search misses across ASCII, caseless, and non-ASCII Unicode (must never error on NULLs).
            assert!(run("definitely-missing-zzzz", proj, grouped)?.is_empty());
            assert!(run("999888777", proj, grouped)?.is_empty());
            assert!(run("inexistant-écrire-zzzz", proj, grouped)?.is_empty());

            // Hidden project explicitly queried always returns empty.
            assert!(run("100%", Some(hidden_id.as_str()), grouped)?.is_empty());

            // Event-level git_branch match when `sessions.git_branch IS NULL` (hidden excluded).
            assert_eq!(
                run("eventbranchmarker", proj, grouped)?,
                vec!["null-branch-ev-ascii"]
            );
            assert_eq!(
                run("écrire-branche", proj, grouped)?,
                vec!["null-branch-ev-unicode"]
            );

            // `sessions.cwd IS NULL` resolved via event project & event branch.
            assert_eq!(
                run("nullcwdbranchtoken", proj, grouped)?,
                vec!["null-cwd-sess"]
            );

            // Event-only session (no `sessions` row) matched by session_id and event git_branch.
            assert_eq!(
                run("event-only-orphan-77", proj, grouped)?,
                vec!["event-only-orphan-77"]
            );
            assert_eq!(
                run("orphaneventbranch99", proj, grouped)?,
                vec!["event-only-orphan-77"]
            );

            // Literal `%`, `_`, `!` escaping (never acts as SQLite LIKE wildcard).
            assert_eq!(run("100%", proj, grouped)?, vec!["lit-pct-hit"]);
            assert_eq!(run("foo_bar", proj, grouped)?, vec!["lit-under-hit"]);
            assert_eq!(run("wow!%", proj, grouped)?, vec!["lit-bang-hit"]);

            // Non-ASCII Unicode case-folding with NULL columns across table.
            assert_eq!(run("le rapport", proj, grouped)?, vec!["uni-title-hit"]);
            assert_eq!(run("über", proj, grouped)?, vec!["uni-title-hit"]);
            assert_eq!(run("москва", proj, grouped)?, vec!["uni-title-hit"]);
            let mut ecrire = run("écrire", proj, grouped)?;
            ecrire.sort();
            assert_eq!(ecrire, vec!["null-branch-ev-unicode", "uni-title-hit"]);
        }
    }
    Ok(())
}

#[test]
fn real_v26_upgrade_preserves_time_scoped_efforts_and_invalidates_on_update() -> TestResult {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("tokencup.db");
    let hour = DAY / 24;
    let h1 = START + hour;
    let h2 = START + 5 * hour;
    let proj_cwd = "g:/work/v26-proj";

    // Populate a DB with two hours of distinct efforts plus an event-only session,
    // then rewind its physical schema to authentic v26 (no `efforts` column on
    // `read_session_hours[_routes]`, no v27/v28 tables/triggers/indexes).
    {
        let mut store = Store::open(&path)?;
        store.insert_events(vec![
            UsageEvent {
                session_id: "v26-sess".into(),
                cwd: Some(proj_cwd.into()),
                ..event("v26-e1", h1 + 1_000)
            },
            UsageEvent {
                session_id: "v26-sess".into(),
                cwd: Some(proj_cwd.into()),
                ..event("v26-e2", h2 + 1_000)
            },
            UsageEvent {
                session_id: "v26-event-only".into(),
                cwd: Some(proj_cwd.into()),
                ..event("v26-e3", h1 + 2_000)
            },
        ])?;
        store.conn.execute_batch(
            "UPDATE events SET effort = 'low' WHERE id = 'v26-e1';
             UPDATE events SET effort = 'xhigh' WHERE id = 'v26-e2';
             UPDATE events SET effort = 'high' WHERE id = 'v26-e3';",
        )?;
        heavy_reads::refresh(&store.conn)?;
        store.upsert_session(SessionMeta {
            harness: Harness::Codex,
            session_id: "v26-sess".into(),
            project_id: None,
            cwd: Some(proj_cwd.into()),
            git_branch: Some("main".into()),
            title: Some("Upgraded v26 session".into()),
            started_ms: h1 + 1_000,
            last_active_ms: h2 + 1_000,
            source_path: None,
        })?;

        store.conn.execute_batch(
            "DROP TRIGGER IF EXISTS read_event_effort_update;
             DROP TRIGGER IF EXISTS event_only_sessions_route_insert;
             DROP TRIGGER IF EXISTS event_only_sessions_route_delete;
             DROP TRIGGER IF EXISTS event_only_sessions_legacy_insert;
             DROP TRIGGER IF EXISTS event_only_sessions_legacy_delete;
             DROP TRIGGER IF EXISTS event_only_sessions_meta_insert;
             DROP TRIGGER IF EXISTS event_only_sessions_meta_delete;
             DROP TABLE IF EXISTS event_only_sessions;
             DROP INDEX IF EXISTS sessions_null_cwd;
             DROP TRIGGER IF EXISTS event_agents_cleanup;
             DROP TABLE IF EXISTS event_agents;
             DROP TABLE IF EXISTS session_spawn_claims;
             DROP TRIGGER IF EXISTS session_lineages_cleanup;
             DROP INDEX IF EXISTS session_lineages_parent;
             DROP TABLE IF EXISTS session_lineages;
             DROP INDEX IF EXISTS sessions_project_active;
             DROP VIEW IF EXISTS read_sessions_hours;
             ALTER TABLE read_session_hours DROP COLUMN efforts;
             ALTER TABLE read_session_hours_routes DROP COLUMN efforts;
             CREATE VIEW read_sessions_hours AS
             SELECT *, 'unknown' AS route, NULLIF(project_key, '') AS project_id FROM read_session_hours
             UNION ALL
             SELECT *, NULLIF(project_key, '') AS project_id FROM read_session_hours_routes;
             PRAGMA user_version = 26;",
        )?;

        let ver: u32 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(ver, 26);
        let has_efforts: bool = store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('read_session_hours_routes') WHERE name = 'efforts')",
            [],
            |r| r.get(0),
        )?;
        assert!(!has_efforts, "v26 schema must not have efforts column yet");
    }

    // Reopen to trigger real v26 -> v27 -> v28 migration.
    let store = Store::open(&path)?;
    assert_eq!(store.migrations_applied(), 2);
    let ver: u32 = store
        .conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(ver, SCHEMA_VERSION);

    // Pre-existing `read_session_hours_routes` rows must have `efforts IS NULL` after ALTER TABLE.
    let null_efforts: i64 = store.conn.query_row(
        "SELECT COUNT(*) FROM read_session_hours_routes WHERE efforts IS NULL",
        [],
        |r| r.get(0),
    )?;
    assert!(
        null_efforts >= 3,
        "expected legacy NULL efforts rows, got {null_efforts}"
    );

    // Event-only session was backfilled during migration 28.
    let eos_has: bool = store.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM event_only_sessions WHERE session_id = 'v26-event-only')",
        [],
        |r| r.get(0),
    )?;
    assert!(eos_has);

    let full = TimeRange {
        from_ms: START,
        to_ms: START + DAY,
    };
    let early = TimeRange {
        from_ms: h1,
        to_ms: h1 + hour,
    };
    let late = TimeRange {
        from_ms: h2,
        to_ms: h2 + hour,
    };

    for grouped in [false, true] {
        // Full range retains both `low` and `xhigh`.
        let rows = store.sessions(&SessionQuery {
            range: Some(full),
            session_id: Some("v26-sess".into()),
            group_by_task: Some(grouped),
            limit: 10,
            ..Default::default()
        })?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].efforts, vec!["low", "xhigh"]);

        // Early hour retains only `low`; searching `low` matches, `xhigh` misses.
        let early_rows = store.sessions(&SessionQuery {
            range: Some(early),
            session_id: Some("v26-sess".into()),
            group_by_task: Some(grouped),
            limit: 10,
            ..Default::default()
        })?;
        assert_eq!(early_rows.len(), 1);
        assert_eq!(early_rows[0].efforts, vec!["low"]);
        let early_low = store.sessions(&SessionQuery {
            range: Some(early),
            search: Some("low".into()),
            group_by_task: Some(grouped),
            limit: 10,
            ..Default::default()
        })?;
        assert_eq!(
            early_low
                .iter()
                .map(|r| r.meta.session_id.as_str())
                .collect::<Vec<_>>(),
            vec!["v26-sess"]
        );
        let early_xhigh = store.sessions(&SessionQuery {
            range: Some(early),
            search: Some("xhigh".into()),
            group_by_task: Some(grouped),
            limit: 10,
            ..Default::default()
        })?;
        assert!(early_xhigh.is_empty());

        // Late hour retains only `xhigh`; searching `xhigh` matches, `low` misses.
        let late_rows = store.sessions(&SessionQuery {
            range: Some(late),
            session_id: Some("v26-sess".into()),
            group_by_task: Some(grouped),
            limit: 10,
            ..Default::default()
        })?;
        assert_eq!(late_rows.len(), 1);
        assert_eq!(late_rows[0].efforts, vec!["xhigh"]);
        let late_xhigh = store.sessions(&SessionQuery {
            range: Some(late),
            search: Some("xhigh".into()),
            group_by_task: Some(grouped),
            limit: 10,
            ..Default::default()
        })?;
        assert_eq!(
            late_xhigh
                .iter()
                .map(|r| r.meta.session_id.as_str())
                .collect::<Vec<_>>(),
            vec!["v26-sess"]
        );
        let late_low = store.sessions(&SessionQuery {
            range: Some(late),
            search: Some("low".into()),
            group_by_task: Some(grouped),
            limit: 10,
            ..Default::default()
        })?;
        assert!(late_low.is_empty());
    }

    // Filtered path also preserves legacy NULL efforts accurately per time range.
    let filt_early = store.sessions_filtered(
        &SessionQuery {
            range: Some(early),
            session_id: Some("v26-sess".into()),
            limit: 10,
            ..Default::default()
        },
        None,
        &[],
        i64::MIN,
        UsageFilter::default(),
    )?;
    assert_eq!(filt_early.len(), 1);
    assert_eq!(filt_early[0].efforts, vec!["low"]);
    let filt_late_search = store.sessions_filtered(
        &SessionQuery {
            range: Some(late),
            search: Some("xhigh".into()),
            limit: 10,
            ..Default::default()
        },
        None,
        &[],
        i64::MIN,
        UsageFilter::default(),
    )?;
    assert_eq!(filt_late_search.len(), 1);
    assert_eq!(filt_late_search[0].meta.session_id, "v26-sess");

    // Mutate event effort post-upgrade and verify trigger invalidates `read_session_hours_routes`.
    store.conn.execute(
        "UPDATE events SET effort = 'medium' WHERE id = 'v26-e1'",
        [],
    )?;
    heavy_reads::refresh(&store.conn)?;
    let updated_rollup_effort: Option<String> = store.conn.query_row(
        "SELECT efforts FROM read_session_hours_routes WHERE session_id = 'v26-sess' AND hour_ms = ?",
        [h1],
        |r| r.get(0),
    )?;
    assert_eq!(updated_rollup_effort.as_deref(), Some("medium"));
    for grouped in [false, true] {
        let rows = store.sessions(&SessionQuery {
            range: Some(early),
            search: Some("medium".into()),
            group_by_task: Some(grouped),
            limit: 10,
            ..Default::default()
        })?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].efforts, vec!["medium"]);
        let stale_low = store.sessions(&SessionQuery {
            range: Some(early),
            search: Some("low".into()),
            group_by_task: Some(grouped),
            limit: 10,
            ..Default::default()
        })?;
        assert!(stale_low.is_empty());
    }
    Ok(())
}

#[test]
fn ranked_pages_match_full_rows_and_subtrees() -> TestResult {
    use tokencup_model::{SessionLineage, SessionSort};
    let mut store = Store::open_in_memory()?;
    let mut events = Vec::new();
    for i in 0..30 {
        let id = format!("rank-{i:02}");
        if i != 29 {
            store.upsert_session(session(&id))?;
        }
        if i < 27 && i % 3 != 0 {
            store.write_session_lineage(
                Harness::Codex,
                &id,
                SessionLineage {
                    parent_session_id: Some(format!("rank-{:02}", i - 1)),
                    ..Default::default()
                },
            )?;
        }
        if i == 28 {
            continue;
        } // metadata only
        for j in 0..3 {
            let ts = START + (j + 1) * 3_600_000 + i % 4 * j;
            events.push(UsageEvent {
                session_id: id.clone(),
                cost_usd: Some(((i + j) % 5) as f64 / 8.0),
                model: format!("model-{j}"),
                ..event(&format!("{id}-{j}"), ts)
            });
        }
    }
    store.insert_events(events)?;
    for group in [false, true] {
        for sort in [SessionSort::Cost, SessionSort::Duration] {
            for range in [
                None,
                Some(TimeRange {
                    from_ms: START,
                    to_ms: START + DAY,
                }),
                Some(TimeRange {
                    from_ms: START + 3_600_001,
                    to_ms: START + 10_800_004,
                }),
            ] {
                for floor in [i64::MIN, START + 10_800_002] {
                    let mut q = SessionQuery {
                        range,
                        group_by_task: Some(group),
                        sort: Some(sort),
                        limit: 4,
                        ..Default::default()
                    };
                    for offset in [0, 4, 9, 28, 31] {
                        q.offset = offset;
                        let reference = if group {
                            store.sessions_grouped(&q, floor)?
                        } else {
                            store.sessions_raw_sorted(&q, floor)?
                        };
                        assert_eq!(
                            store.try_ranked_page(&q, floor)?,
                            Some(reference),
                            "{sort:?} grouped={group} offset={offset}"
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn hourly_reads_match_detail_across_edges_login_gaps_and_repairs() -> TestResult {
    use tokencup_model::{RequestQuery, RequestStatus};
    let mut store = Store::open_in_memory()?;
    const H: i64 = 3_600_000;
    let range = TimeRange {
        from_ms: START + 1,
        to_ms: START + 4 * H + 10,
    };
    let h = Harness::Codex;
    for (offset, account) in [
        (H, Some("0000000000000001")),
        (H + 10, None),
        (H + 20, Some("0000000000000002")),
        (3 * H, Some("0000000000000001")),
    ] {
        store.record_account_login(h, account, START + offset)?;
    }
    let events = [
        0,
        1,
        H,
        H + 9,
        H + 10,
        H + 20,
        2 * H,
        3 * H,
        4 * H,
        4 * H + 10,
    ]
    .into_iter()
    .enumerate()
    .map(|(i, t)| UsageEvent {
        is_error: i % 2 == 0,
        ..event(&format!("sample-{i}"), START + t)
    })
    .collect();
    store.insert_events(events)?;
    store.conn.execute_batch(
        "UPDATE events SET imported_route='official' WHERE id='sample-6';
         UPDATE projects SET hidden=1;",
    )?;
    heavy_reads::refresh(&store.conn)?;
    let compare = |store: &Store| -> TestResult {
        for unrouted in [true, false] {
            let read = |after| -> StoreResult<Vec<_>> {
                Ok(store
                    .subscription_usage_by_login_rows(range, unrouted, after, None)?
                    .into_iter()
                    .map(|r| (r.harness, r.model, r.account_key, r.totals))
                    .collect())
            };
            assert_eq!(read(None)?, read(Some(0))?);
            assert_eq!(
                store.subscription_usage(range, unrouted)?[0].2.requests_7d,
                if unrouted { 7 } else { 8 }
            );
        }
        let filter = UsageFilter {
            harness: Some(h),
            subscription_route: Some(&SubscriptionRoute::Legacy),
            include_hidden: true,
            ..Default::default()
        };
        let total = store.subscription_routed_totals(range, filter, None, None)?;
        assert_eq!(total.requests_7d, 7);
        assert_eq!(
            total,
            store.subscription_routed_totals(range, filter, Some(0), None)?
        );
        for status in [None, Some(RequestStatus::Ok), Some(RequestStatus::Error)] {
            let q = RequestQuery {
                range,
                harness: Some(h),
                model: Some("test-model".into()),
                project_id: None,
                session_id: None,
                status,
                sort: None,
                limit: 2,
                offset: 0,
                cursor: None,
            };
            let page = store.request_page(&q, None, &[])?;
            let alias_page = store.request_page(
                &RequestQuery {
                    harness: None,
                    ..q.clone()
                },
                None,
                &[],
            )?;
            assert_eq!(page, alias_page);
            let detail = store.request_page(
                &RequestQuery {
                    session_id: Some("thread-1".into()),
                    ..q.clone()
                },
                None,
                &[],
            )?;
            assert_eq!(page, detail);
            assert_eq!(page.total, if status.is_some() { 4 } else { 8 });
            let next = store.request_page(
                &RequestQuery {
                    cursor: page.next_cursor,
                    ..q
                },
                None,
                &[],
            )?;
            assert_eq!(next.total, page.total);
            assert_eq!(next.rows.len(), 2);
        }
        Ok(())
    };
    compare(&store)?;
    store
        .conn
        .execute("UPDATE events SET input=987 WHERE id='sample-7'", [])?;
    assert!(!heavy_reads::hours_current(&store.conn)?);
    compare(&store)?;
    heavy_reads::refresh(&store.conn)?;
    compare(&store)
}
