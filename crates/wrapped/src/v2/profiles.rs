use std::path::PathBuf;

use chrono::{Local, TimeZone, Utc};
use serde_json::{json, Value};
use tokencup_collector::history::{Cursor, Page, Row, Unit};
use tokencup_model::{
    CaptureBatch, CapturedTurn, Harness, TokenCounts, TurnOutcome, UsageEvent, UsageSink,
    YearWrapped,
};
use tokencup_store::Store;

use super::MINUTE;
use crate::{get_year_wrapped, logs::Input, Logs};

const YEAR: i32 = 2026;

fn time(month: u32, day: u32, hour: u32) -> i64 {
    Local
        .with_ymd_and_hms(YEAR, month, day, hour, 0, 0)
        .unwrap()
        .timestamp_millis()
}

fn request(
    harness: Harness,
    session: &str,
    ts_ms: i64,
    tokens: u64,
    cost: Option<f64>,
) -> UsageEvent {
    UsageEvent {
        id: format!("fixture:{harness:?}:{session}:{ts_ms}"),
        session_id: session.into(),
        ts_ms,
        harness,
        model: "unpriced-fixture".into(),
        cost_usd: cost,
        tokens: TokenCounts {
            output: tokens,
            ..Default::default()
        },
        cwd: None,
        project_id: None,
        git_branch: None,
        latency_ms: None,
        ttft_ms: None,
        timing_estimated: false,
        tool_calls: 0,
        tool_names: vec![],
        is_error: false,
        is_subagent: false,
        capture: Default::default(),
    }
}

fn turn(store: &mut Store, harness: Harness, session: &str, start: i64, chars: u64, tools: u32) {
    store
        .record_capture(
            harness,
            session,
            "",
            CaptureBatch {
                turns: vec![CapturedTurn {
                    id: start.to_string(),
                    started_ms: start,
                    ended_ms: start + 3 * MINUTE,
                    prompts: 1,
                    prompt_chars: chars,
                    model_calls: 2,
                    tool_calls: tools,
                    generation_ms: 0,
                    tool_ms: 0,
                    other_ms: (3 * MINUTE) as u64,
                    outcome: TurnOutcome::Completed,
                }],
                ..Default::default()
            },
        )
        .unwrap();
}

fn report(store: &mut Store, logs: &Logs) -> YearWrapped {
    let now = time(12, 31, 12);
    let cold = get_year_wrapped(YEAR, store, logs, now, false).unwrap();
    let warm = get_year_wrapped(YEAR, store, logs, now + 1, false).unwrap();
    assert_eq!(warm.generated_ms, now);
    assert_eq!(cold.devices, Some(1));
    assert_eq!(warm.devices, cold.devices);
    assert!(cold.models.as_ref().is_none_or(|models| models.len() <= 8));
    assert_eq!(
        cold.months
            .as_ref()
            .unwrap()
            .iter()
            .map(|month| month.month)
            .collect::<Vec<_>>(),
        (1..=12).collect::<Vec<_>>()
    );
    fn nonnegative(value: &Value) {
        match value {
            Value::Number(number) => {
                assert!(number.as_f64().is_some_and(|n| n >= 0.0 && n.is_finite()))
            }
            Value::Array(values) => values.iter().for_each(nonnegative),
            Value::Object(values) => values.values().for_each(nonnegative),
            _ => {}
        }
    }
    let serialized = serde_json::to_value(&cold).unwrap();
    // Required floats must survive as numbers. Present optional floats must
    // survive the JSON round trip instead of becoming null.
    let decoded: YearWrapped = serde_json::from_value(serialized.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), serialized);
    if let Some(persona) = &cold.persona_v2 {
        assert!(persona.axes.iter().filter_map(|axis| axis.value).count() >= 2);
        for axis in &persona.axes {
            assert!((0.0..=1.0).contains(&axis.score));
            assert!(axis
                .value
                .is_none_or(|value| value.is_finite() && value >= 0.0));
        }
    }
    for speed in cold.models.iter().flatten().filter_map(|model| model.speed) {
        assert!(speed.is_finite() && speed > 0.0);
    }
    assert!(cold
        .weekend_share
        .is_none_or(|share| (0.0..=1.0).contains(&share)));
    nonnegative(&serialized);
    cold
}

#[test]
fn light_single_device_with_december_only_usage() {
    let mut store = Store::open_in_memory().unwrap();
    store
        .insert_events(
            (1..=10)
                .map(|day| {
                    request(
                        Harness::Codex,
                        "short-session",
                        time(12, day, 10),
                        500,
                        Some(2.0),
                    )
                })
                .collect(),
        )
        .unwrap();
    let first = time(12, 1, 10);
    turn(&mut store, Harness::Codex, "short-session", first, 15, 0);
    let report = report(&mut store, &Logs::default());
    assert_eq!(report.recap.requests, 10);
    assert_eq!(report.recap.active_days, 10);
    assert_eq!(report.recap.first_event_ms, Some(first));
    assert_eq!(report.capture_since_ms, Some(first));
    assert_eq!(report.money.unwrap().api_equivalent_usd, 20.0);
    let months = report.months.unwrap();
    assert!(months[..11].iter().all(|month| month.requests == 0));
    assert_eq!(months[11].requests, 10);
    assert!(report.tools.is_none());
    assert!(report.code.is_none());
    assert!(report.waiting.is_none());
    assert!(report.autonomy.unwrap().longest_run.is_none());
    assert!(report.session_facts.is_none());
}

#[test]
fn codex_kimi_and_antigravity_work_independently() {
    for harness in [Harness::Codex, Harness::Kimi, Harness::Antigravity] {
        let mut store = Store::open_in_memory().unwrap();
        let id = format!("{}-demo", harness.as_str());
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/wrapped");
        let logs = Logs(vec![Input::new(
            harness,
            root.join(format!("{}.jsonl", harness.as_str())),
            id.clone(),
        )]);
        let start = time(6, 2, 12);
        store
            .insert_events(vec![request(harness, &id, start + MINUTE, 100, Some(1.0))])
            .unwrap();
        turn(&mut store, harness, &id, start, 8, 0);
        let report = report(&mut store, &logs);
        assert_eq!(report.scanned_harnesses, [harness]);
        assert_eq!(report.models.unwrap()[0].speed, None);
        assert_eq!(report.capture_since_ms, Some(start));
        assert!(report.prompts >= 1);
        assert!(report.total_compactions >= 1);
        assert!(report.session_facts.is_none());
        assert!(report.code.is_none());
    }
}

fn add_history(store: &mut Store) {
    let start = time(3, 5, 0);
    store
        .apply_history_page(
            "codeburn",
            Page {
                part: "main",
                rows: vec![Row {
                    event: request(Harness::Claude, "imported", start, 200, Some(2.0)),
                    unit: Unit::Bucket {
                        end_ms: start + 60 * MINUTE,
                        unmodelled: false,
                        replace: true,
                    },
                    message_id: None,
                }],
                position: None,
                skipped: 0,
                reset: false,
                complete: true,
            },
            &Cursor::default(),
        )
        .unwrap();
}

#[test]
fn mixed_history_uses_native_requests_for_time_and_prompt_axes() {
    let mut store = Store::open_in_memory().unwrap();
    add_history(&mut store);
    let h = Harness::Codex;
    let late = time(6, 1, 22);
    let early = time(6, 2, 6);
    store
        .insert_events(vec![
            request(h, "main", late, 100, Some(0.2)),
            request(h, "other", late + 500, 100, Some(0.2)),
            request(h, "main", early, 100, Some(0.2)),
        ])
        .unwrap();
    turn(&mut store, h, "main", late, 180, 12);
    let result = report(&mut store, &Logs::default());
    assert_eq!(result.recap.requests, 4);
    assert_eq!(result.recap.tokens.total(), 500);
    assert!(result.recap.latest_night_ms.is_none());
    let c = result.concurrency.unwrap();
    assert_eq!(c.peak_sessions, 2);
    assert_eq!(c.multi_share, 0.5);
    let persona = result.persona_v2.unwrap();
    assert_eq!(persona.code, "ANMV");
    assert_eq!(persona.axes[1].value, Some(2.0 / 3.0));
    assert_eq!(persona.axes[2].value, Some(0.5));

    // A previous release saved null time axes. Opening the existing report
    // repairs it without rediscovering transcripts or changing the totals.
    let key = crate::cache_key(YEAR);
    let mut old: Value = store.kv_get(&key).unwrap().unwrap();
    old.as_object_mut().unwrap().remove("native_time_axes");
    old["report"]["concurrency"] = Value::Null;
    old["report"]["personaV2"] = Value::Null;
    old["report"]["prompts"] = json!(42);
    store.kv_set(&key, &old).unwrap();
    let upgraded = crate::get_collected_year_wrapped(
        YEAR,
        &mut store,
        || panic!("unexpected scan"),
        time(12, 31, 13),
        false,
        &mut crate::AgentCache::default(),
    )
    .unwrap();
    assert_eq!(upgraded.prompts, 42);
    assert_eq!(upgraded.recap.requests, 4);
    assert_eq!(upgraded.persona_v2.unwrap().code, "ANMV");
    assert!(
        crate::read_cache(&store, YEAR)
            .unwrap()
            .unwrap()
            .native_time_axes
    );
}

#[test]
fn imported_history_has_usage_and_no_capture_pages() {
    let mut store = Store::open_in_memory().unwrap();
    add_history(&mut store);
    let report = report(&mut store, &Logs::default());
    assert_eq!(report.recap.requests, 1);
    assert_eq!(report.recap.tokens.total(), 200);
    assert!(report.capture_since_ms.is_none());
    assert!(report.recap.latest_night_ms.is_none());
    for key in [
        "personaV2",
        "autonomy",
        "tools",
        "code",
        "waiting",
        "sessionFacts",
        "concurrency",
    ] {
        assert!(
            serde_json::to_value(&report).unwrap()[key].is_null(),
            "{key}"
        );
    }
    assert!(report.longest_sessions.is_empty());
    assert!(report.habits.is_empty());
    assert!(report.models.unwrap()[0].speed.is_none());
}

#[test]
fn heavy_and_unpriced_usage_keep_tokens_and_cap_models() {
    for cost in [Some(5_000.0), None] {
        let mut store = Store::open_in_memory().unwrap();
        let start = time(10, 5, 14);
        store
            .insert_events(
                (0..10)
                    .map(|index| {
                        let mut event = request(
                            Harness::Kimi,
                            "large-session",
                            start + index * MINUTE,
                            10_000_000_000,
                            cost,
                        );
                        event.model = format!("unpriced-fixture-{index}");
                        event
                    })
                    .collect(),
            )
            .unwrap();
        let report = report(&mut store, &Logs::default());
        assert_eq!(report.recap.tokens.total(), 100_000_000_000);
        assert_eq!(report.models.unwrap().len(), 8);
        if cost.is_some() {
            let money = report.money.unwrap();
            assert_eq!(money.api_equivalent_usd, 50_000.0);
            assert_eq!(money.paid_usd, None);
        } else {
            assert!(report.money.is_none());
            assert_eq!(report.recap.cost_usd, 0.0);
        }
    }
}

#[test]
fn realistic_usage_reaches_both_poles_of_every_axis() {
    for (hour, chars, tools, parallel, expected) in
        [(10, 18, 2, false, "HDST"), (23, 180, 12, true, "ANMV")]
    {
        let mut store = Store::open_in_memory().unwrap();
        let start = time(10, 5, hour);
        let mut events: Vec<_> = [MINUTE, 2 * MINUTE]
            .into_iter()
            .map(|gap| request(Harness::Codex, "main", start + gap, 200, Some(0.01)))
            .collect();
        if parallel {
            events.push(request(
                Harness::Codex,
                "second",
                start + MINUTE + 100,
                200,
                Some(0.01),
            ));
        }
        store.insert_events(events).unwrap();
        turn(&mut store, Harness::Codex, "main", start, chars, tools);
        let report = report(&mut store, &Logs::default());
        assert_eq!(report.capture_since_ms, Some(start));
        let persona = report.persona_v2.unwrap();
        assert_eq!(persona.code, expected);
        assert_eq!(
            persona
                .axes
                .iter()
                .map(|axis| axis.value.unwrap())
                .collect::<Vec<_>>(),
            [
                f64::from(tools),
                if parallel { 1.0 } else { 0.0 },
                if parallel { 0.5 } else { 0.0 },
                chars as f64
            ]
        );
        assert_eq!(report.recap.latest_night_ms.is_some(), parallel);
    }
}

#[test]
fn mixed_harnesses_do_not_present_partial_prompt_axes_as_complete() {
    let mut store = Store::open_in_memory().unwrap();
    let start = time(10, 5, 10);
    store
        .insert_events(vec![
            request(Harness::Codex, "main", start + MINUTE, 200, Some(1.0)),
            request(
                Harness::Zcode,
                "other",
                start + MINUTE + 100,
                200,
                Some(1.0),
            ),
        ])
        .unwrap();
    turn(&mut store, Harness::Codex, "main", start, 180, 12);
    let report = report(&mut store, &Logs::default());
    assert_eq!(report.capture_since_ms, Some(start));
    assert!(report.autonomy.is_none());
    let persona = report.persona_v2.unwrap();
    assert_eq!(persona.axes[0].value, None);
    assert_eq!(persona.axes[3].value, None);
    assert_eq!(persona.axes[1].value, Some(0.0));
    assert_eq!(persona.axes[2].value, Some(1.0));
}

#[test]
fn english_prompt_habits_and_swears_count_words_and_mask_swears() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("rollout.jsonl");
    let start = time(12, 5, 10);
    let mut prompts = vec!["Continue"; 20];
    prompts.extend([
        "Please keep going",
        "THANKS, why?",
        "Damn, bullshit! Fuck.",
        "discontinue thanksgiving whydunit class",
    ]);
    let lines: Vec<_> = prompts
        .iter()
        .enumerate()
        .map(|(index, prompt)| {
            let timestamp = Utc
                .timestamp_millis_opt(start + MINUTE * index as i64)
                .unwrap()
                .to_rfc3339();
            json!({"type": "event_msg", "timestamp": timestamp,
            "payload": {"type": "user_message", "message": prompt}})
            .to_string()
        })
        .collect();
    std::fs::write(&path, lines.join("\n")).unwrap();
    let logs = Logs(vec![Input::new(Harness::Codex, path, "english".into())]);
    let mut store = Store::open_in_memory().unwrap();
    let report = report(&mut store, &logs);
    assert_eq!(report.prompts, 24);
    assert_eq!(report.peak_hour, Some(10));
    assert!(report.latest_night_prompt_ms.is_none());
    assert_eq!(report.top_phrases[0].count, 20);
    let counts: Vec<_> = report
        .habits
        .iter()
        .map(|row| (row.name.as_str(), row.count))
        .collect();
    for expected in [
        ("continue", 21),
        ("thanks", 1),
        ("please", 1),
        ("why", 1),
        ("question", 1),
    ] {
        assert!(counts.contains(&expected));
    }
    assert_eq!(report.swearing.total, 3);
    assert!(report
        .swearing
        .top
        .iter()
        .all(|word| word.name.contains('*')));
}

#[test]
fn pi_and_omp_read_primary_prompts_without_replaying_fork_history() {
    for harness in [Harness::Pi, Harness::Omp] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("session.jsonl");
        let line = |time, payload: Value| {
            let mut payload = payload;
            payload["timestamp"] = Utc.timestamp_millis_opt(time).unwrap().to_rfc3339().into();
            payload.to_string()
        };
        let start = time(11, 4, 10);
        std::fs::write(&path, [
            line(start, json!({"type": "session", "id": "fork", "parentSession": "fixture.jsonl"})),
            line(start - MINUTE, json!({"type": "message", "message": {"role": "user", "content": "Thanks"}})),
            line(start + MINUTE, json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": "Please continue"}]}})),
            line(start + 2 * MINUTE, json!({"type": "compaction"})),
        ].join("\n")).unwrap();
        let logs = Logs(vec![Input::new(harness, path, "fallback".into())]);
        let mut store = Store::open_in_memory().unwrap();
        let report = report(&mut store, &logs);
        assert_eq!(report.prompts, 1);
        assert_eq!(report.total_compactions, 1);
        assert_eq!(report.longest_sessions[0].session_id, "fork");
        assert_eq!(report.longest_sessions[0].duration_ms, 2 * MINUTE);
        assert!(report.habits.iter().all(|habit| habit.name != "thanks"));
    }
}
