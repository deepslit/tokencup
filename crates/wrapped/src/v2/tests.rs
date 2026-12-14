use chrono::{NaiveDate, Weekday};
use tokencup_model::{Harness, YearWrapped};
use tokencup_store::Store;

use super::*;
use crate::{cache_key, get_collected_year_wrapped, get_year_wrapped, year_range, Logs};

#[test]
fn persona_thresholds_in_axis_order() {
    for (index, threshold, high, low) in [
        (0, 10.0, "A", "H"),
        (1, 0.20, "N", "D"),
        (2, 0.25, "M", "S"),
        (3, 120.0, "V", "T"),
    ] {
        for (value, letter) in [
            (threshold * 0.99, low),
            (threshold, high),
            (threshold * 1.01, high),
        ] {
            let mut inputs = [Some(0.0); 4];
            inputs[index] = Some(value);
            let axis = &persona(inputs).unwrap().axes[index];
            assert_eq!(axis.letter, letter);
            assert_eq!(axis.value, Some(value));
            assert_eq!(axis.score, value / (value + threshold));
        }
    }
    let result = persona([Some(10.0), Some(0.20), Some(0.25), Some(120.0)]).unwrap();
    assert_eq!(result.code, "ANMV");
    assert_eq!(
        result
            .axes
            .iter()
            .map(|axis| axis.id.as_str())
            .collect::<Vec<_>>(),
        ["autonomy", "hours", "parallel", "verbosity"]
    );
    assert!(persona([None, Some(0.20), None, None]).is_none());
    let result = persona([None, Some(0.20), Some(0.25), None]).unwrap();
    assert_eq!(result.code, "HNMT");
    assert_eq!(result.axes[0].value, None);
    assert_eq!(result.axes[0].score, 0.5);
}

#[test]
fn active_time_and_waiting_exclude_long_gaps() {
    let session = (Harness::Codex, "synthetic".into());
    let turn = |started_ms, ended_ms| Turn {
        session: session.clone(),
        started_ms,
        ended_ms,
        prompts: 1,
        prompt_chars: 42,
        model_calls: 3,
        tool_calls: 4,
        interrupted: false,
    };
    let end = 612 * MINUTE;
    let next = end + WAITING_GAP;
    let last = next + WAITING_GAP + 1;
    let totals = TurnTotals::new(
        vec![turn(0, end), turn(next, next), turn(last, last)],
        &HashMap::from([(
            session,
            vec![-1, 2 * MINUTE, 7 * MINUTE, 607 * MINUTE, end, end + 1],
        )]),
        TimeRange {
            from_ms: 0,
            to_ms: last + 1,
        },
    );
    assert_eq!(totals.longest.unwrap().active_ms, 10 * MINUTE);
    assert_eq!(totals.waiting.you_waited_ms, 10 * MINUTE);
    assert_eq!(totals.waiting.agent_waited_ms, WAITING_GAP);
    assert_eq!(totals.waiting.longest_agent_wait_ms, WAITING_GAP);
}

#[test]
fn failure_loops_require_consecutive_failures_of_the_same_normalized_tool() {
    let rank = |outcomes: &[bool]| {
        let mut totals = ToolTotals::default();
        for (index, &success) in outcomes.iter().enumerate() {
            totals.record(Tool {
                session: (Harness::Codex, "synthetic".into()),
                name: ["Bash", "exec", "shell"][index % 3].into(),
                command: None,
                started_ms: 0,
                ended_ms: None,
                success: Some(success),
            });
        }
        totals.finish().unwrap()
    };
    assert_eq!(rank(&[false; 3]).failure_loops, 1);
    assert_eq!(rank(&[false; 5]).failure_loops, 1);
    let ranking = rank(&[false, true, false, false]);
    assert_eq!(ranking.failure_loops, 0);
    assert_eq!(ranking.top[0].name, "shell");
    assert_eq!(ranking.most_failing.unwrap().failures, 3);
    assert_eq!(normalize_tool("mcp:fixture/tool"), "mcp:fixture");
    assert_eq!(normalize_tool("mcp__fixture__tool"), "mcp:fixture");
    assert_eq!(normalize_tool("Custom_Tool"), "Custom_Tool");
}

#[test]
fn years_have_twelve_months_and_cache_upgrades_then_refreshes() {
    let mut store = Store::open_in_memory().unwrap();
    let start = year_range(2026).unwrap().from_ms;
    let logs = Logs::default();
    let first = get_year_wrapped(2026, &mut store, &logs, start + 1, false).unwrap();
    let months = first.months.unwrap();
    assert_eq!(months.len(), 12);
    for (index, month) in months.iter().enumerate() {
        assert_eq!(month.month, index as u8 + 1);
        assert_eq!(
            (
                month.requests,
                month.cost_usd,
                month.tokens,
                month.lines_added
            ),
            (0, 0.0, 0, 0)
        );
    }
    let key = cache_key(2026);
    let mut legacy: serde_json::Value = store.kv_get(&key).unwrap().unwrap();
    legacy["version"] = 2.into();
    legacy["report"].as_object_mut().unwrap().remove("months");
    store.kv_set(&key, &legacy).unwrap();
    let get = |store: &mut Store, now: i64, refresh| -> YearWrapped {
        get_year_wrapped(2026, store, &logs, start + now, refresh).unwrap()
    };
    let upgraded = get(&mut store, 2, false);
    assert_eq!(upgraded.months.unwrap(), months);
    assert_eq!(get(&mut store, 3, false).generated_ms, start + 2);
    assert_eq!(get(&mut store, 4, true).generated_ms, start + 4);
    let unexpected_discovery = || panic!("A warm report should use the committed file cursors");
    let warm = get_collected_year_wrapped(
        2026,
        &mut store,
        unexpected_discovery,
        start + 5,
        false,
        &mut crate::AgentCache::default(),
    );
    assert_eq!(warm.unwrap().generated_ms, start + 4);
}

#[test]
fn database_capture_drives_the_report_without_prompt_logs() {
    use tokencup_model::{
        CaptureBatch, CapturedEdit, CapturedSessionFact, CapturedTool, CapturedTurn, DeviceKind,
        SessionFactKind, Subscription, TokenCounts, TurnOutcome, UsageEvent, UsageSink,
    };
    use tokencup_store::devices::{
        session_hash, Allocation, Change, Daily, Delta, DeviceMeta, Session, SummaryRow, Usage,
    };

    let mut store = Store::open_in_memory().unwrap();
    let start = Local
        .with_ymd_and_hms(2026, 1, 3, 22, 0, 0)
        .unwrap()
        .timestamp_millis();
    let mut settings = tokencup_insights::settings::load(&store).unwrap();
    settings.subscriptions.push(Subscription {
        id: "synthetic-plan".into(),
        harnesses: vec![Harness::Codex],
        model_prefixes: Vec::new(),
        label: "Synthetic subscription".into(),
        monthly_usd: 31.0,
        billing_day: 15,
        since_ms: Some(start),
        billing_source: None,
    });
    tokencup_insights::settings::save(&mut store, &settings).unwrap();
    let usage = |id: &str, session: &str, ts_ms, cost| UsageEvent {
        id: id.into(),
        session_id: session.into(),
        ts_ms,
        harness: Harness::Codex,
        model: match id {
            "second" => "synthetic-model [Fast?]",
            "third" => "synthetic-model [Fast]",
            _ => "synthetic-model",
        }
        .into(),
        cost_usd: Some(cost),
        tokens: TokenCounts {
            output: 100,
            ..Default::default()
        },
        latency_ms: Some(2_000),
        ttft_ms: Some(1_000),
        cwd: None,
        project_id: None,
        git_branch: None,
        timing_estimated: false,
        tool_calls: 0,
        tool_names: Vec::new(),
        is_error: false,
        is_subagent: false,
        capture: Default::default(),
    };
    store
        .insert_events(vec![
            usage("first", "turn-session", start, 1.0),
            usage("second", "overlap-session", start + 1_000, 2.0),
            usage("third", "turn-session", start + 3 * MINUTE, 2.0),
        ])
        .unwrap();
    let logs = Logs::default();
    let before = get_year_wrapped(2026, &mut store, &logs, start, false).unwrap();
    assert!(before.capture_since_ms.is_none());
    store
        .record_capture(
            Harness::Codex,
            "turn-session",
            "synthetic-source",
            CaptureBatch {
                reset: false,
                turns: vec![CapturedTurn {
                    id: "turn".into(),
                    started_ms: start,
                    ended_ms: start + 4 * MINUTE,
                    prompts: 1,
                    prompt_chars: 120,
                    generation_ms: 1,
                    other_ms: 0,
                    tool_ms: 1,
                    model_calls: 2,
                    tool_calls: 1,
                    outcome: TurnOutcome::Interrupted,
                }],
                tools: vec![CapturedTool {
                    id: "tool".into(),
                    turn_id: Some("turn".into()),
                    name: "apply_patch".into(),
                    started_ms: start + MINUTE,
                    ended_ms: Some(start + 2 * MINUTE),
                    success: Some(true),
                    command: None,
                    edits: vec![
                        CapturedEdit {
                            path: r"C:\synthetic\fixture.tsx".into(),
                            extension: Some("tsx".into()),
                            added: 5,
                            removed: 2,
                        },
                        CapturedEdit {
                            path: "/synthetic/other/note.md".into(),
                            extension: Some("md".into()),
                            added: 2,
                            removed: 0,
                        },
                    ],
                }],
                facts: vec![CapturedSessionFact {
                    id: "fact".into(),
                    ts_ms: start,
                    kind: SessionFactKind::SubagentSpawn,
                    duration_ms: None,
                    trigger: None,
                }],
            },
        )
        .unwrap();
    let report = get_year_wrapped(2026, &mut store, &logs, start + 1, false).unwrap();
    // An older cache has separate timestamp spans and stale rankings.
    let mut cached = crate::read_cache(&store, 2026).unwrap().unwrap();
    cached.version = 5;
    cached.local_recap.favorite_model = Some("synthetic-model [Fast]".into());
    cached.local_usage.model_spans = std::collections::HashMap::from([
        ("synthetic-model".into(), (start, start + 1000)),
        (
            "synthetic-model [Fast]".into(),
            (start + 3 * MINUTE, start + 3 * MINUTE),
        ),
    ]);
    store.kv_set(&cache_key(2026), &cached).unwrap();
    let local = get_collected_year_wrapped(
        2026,
        &mut store,
        || panic!("cached logs must be reused"),
        start + 1,
        false,
        &mut crate::AgentCache::default(),
    )
    .unwrap();
    assert_eq!(
        local.recap.favorite_model.as_deref(),
        Some("synthetic-model")
    );
    assert_eq!(
        local.models.as_ref().unwrap()[0].last_used_ms,
        start + 3 * MINUTE
    );
    assert_eq!(report.capture_since_ms, Some(start));
    assert_eq!(report.persona_v2.unwrap().code, "HNMV");
    assert_eq!(
        report.autonomy.unwrap().longest_run.unwrap().active_ms,
        3 * MINUTE
    );
    assert_eq!(report.waiting.unwrap().you_waited_ms, 3 * MINUTE);
    assert_eq!(report.session_facts.unwrap()[0].name, "subagent_spawn");
    assert_eq!(report.tools.unwrap().top[0].name, "edit");
    let code = report.code.unwrap();
    assert_eq!(code.languages[0].name, "TypeScript");
    assert_eq!(code.hottest_files[0].name, "fixture.tsx");
    assert_eq!(code.hottest_files[1].name, "note.md");
    assert!(code
        .hottest_files
        .iter()
        .all(|file| !file.name.contains(['/', '\\'])));
    assert_eq!(report.concurrency.unwrap().peak_sessions, 2);
    let money = report.money.unwrap();
    assert_eq!(money.api_equivalent_usd, 5.0);
    assert_eq!(money.paid_usd, None);
    assert_eq!(report.weekend_share, Some(1.0));
    let week = report.busiest_week.unwrap();
    assert_eq!(
        NaiveDate::parse_from_str(&week.date, "%Y-%m-%d")
            .unwrap()
            .weekday(),
        Weekday::Mon
    );
    let months = report.months.unwrap();
    assert_eq!(months[0].requests, 3);
    assert_eq!(months[0].lines_added, 7);
    let models = report.models.unwrap();
    assert_eq!(models.len(), 1);
    let model = &models[0];
    assert_eq!(
        (model.first_used_ms, model.last_used_ms),
        (start, start + 3 * MINUTE)
    );
    assert_eq!(model.speed, Some(100.0));

    let peer_time = |month, day| {
        Local
            .with_ymd_and_hms(2026, month, day, 0, 0, 0)
            .unwrap()
            .timestamp_millis()
    };
    let first = peer_time(1, 2);
    let latest = peer_time(2, 9);
    let hash = session_hash(Harness::Claude, "peer-session");
    let daily = |date: &str, model: String, requests, cost_usd| Change {
        key: format!("{date}:{model}"),
        rev: 1,
        row: Some(SummaryRow::Day(Daily {
            date: date.into(),
            harness: Harness::Claude,
            model,
            project_id: Some("peer-project".into()),
            account_key: None,
            usage: vec![Allocation(
                Some(hash.clone()),
                Usage {
                    tokens: [0, requests * 100, 0, 0, 0, 0],
                    requests,
                    cost_usd,
                    active_minutes: 1,
                    ..Usage::default()
                },
            )],
            total: Usage::default(),
        })),
    };
    let mut changes = vec![
        daily("2026-01-02", "synthetic-model".into(), 1, 2.0),
        daily("2026-02-09", "peer-model".into(), 4, 60.0),
    ];
    changes.extend((0..9).map(|n| daily("2026-02-09", format!("extra-{n}"), 2, 1.0)));
    changes.extend([
        Change {
            key: "peer-project".into(),
            rev: 1,
            row: Some(SummaryRow::Project {
                id: "peer-project".into(),
                label: "Synthetic peer project".into(),
            }),
        },
        Change {
            key: "peer-session".into(),
            rev: 1,
            row: Some(SummaryRow::Session(Session {
                hash,
                harness: Harness::Claude,
                project_id: Some("peer-project".into()),
                models: vec!["synthetic-model".into(), "peer-model".into()],
                started_ms: first,
                last_active_ms: latest,
                usage: Usage {
                    tokens: [0, 2300, 0, 0, 0, 0],
                    requests: 23,
                    cost_usd: 71.0,
                    active_minutes: 2,
                    ..Usage::default()
                },
            })),
        },
    ]);
    store
        .store_peer_delta(
            Delta {
                price_snapshot: None,
                proto: 1,
                device: DeviceMeta {
                    id: "synthetic-peer".into(),
                    name: "Synthetic peer".into(),
                    kind: DeviceKind::Laptop,
                    time_zone: String::new(),
                    app_version: "0".into(),
                    generated_ms: latest,
                    last_event_ms: Default::default(),
                },
                from_rev: 0,
                to_rev: 1,
                full: true,
                changes,
            },
            "2026-01-01",
        )
        .unwrap();

    let all = get_collected_year_wrapped(
        2026,
        &mut store,
        || panic!("Only peer summaries changed"),
        latest + 1,
        false,
        &mut crate::AgentCache::default(),
    )
    .unwrap();
    assert_eq!(all.devices, Some(2));
    assert_eq!(all.recap.cost_usd, 76.0);
    assert_eq!(all.recap.tokens.total(), 2600);
    assert_eq!(all.recap.requests, 26);
    assert_eq!(all.recap.sessions, 3);
    assert_eq!(all.recap.active_days, 3);
    assert_eq!(all.recap.longest_streak_days, 2);
    assert_eq!(all.recap.first_event_ms, Some(first));
    assert!(all.recap.longest_session.is_none());
    assert_eq!(all.recap.rhythm, local.recap.rhythm);
    assert_eq!(all.recap.latest_night_ms, local.recap.latest_night_ms);
    assert_eq!(all.peak_hour, local.peak_hour);
    assert_eq!(all.persona_v2, local.persona_v2);
    assert_eq!(all.autonomy, local.autonomy);
    assert_eq!(all.concurrency, local.concurrency);
    assert_eq!(all.waiting, local.waiting);
    assert_eq!(all.session_facts, local.session_facts);
    assert_eq!(all.tools, local.tools);
    assert_eq!(all.code, local.code);
    assert_eq!(all.swearing, local.swearing);
    assert_eq!(all.busiest_week.unwrap().requests, 22);
    assert_eq!(all.weekend_share, Some(3.0 / 26.0));
    let models = all.models.unwrap();
    assert_eq!(models.len(), 8);
    assert_eq!(models[0].model, "peer-model");
    assert_eq!(models[0].cost_usd, 60.0);
    assert_eq!(models[1].requests, 4);
    assert_eq!(models[1].first_used_ms, first);
    assert_eq!(models[1].harnesses.len(), 2);
    let money = all.money.unwrap();
    assert_eq!(money.api_equivalent_usd, 76.0);
    assert_eq!(money.paid_usd, None);
    assert_eq!(money.priciest_day.unwrap().cost_usd, 69.0);
    assert_eq!(
        money.priciest_day_project.as_deref(),
        Some("Synthetic peer project")
    );
    let months = all.months.unwrap();
    assert_eq!(months[0].requests, 4);
    assert_eq!(months[0].lines_added, 7);
    assert_eq!(months[1].requests, 22);
    assert_eq!(months[1].lines_added, 0);

    store.forget_peer("synthetic-peer").unwrap();
    let removed = get_year_wrapped(2026, &mut store, &logs, latest + 2, false).unwrap();
    assert_eq!(removed.devices, Some(1));
    assert_eq!(removed.recap, local.recap);
}
