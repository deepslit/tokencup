use std::path::PathBuf;

use chrono::{DateTime, Timelike};
use serde_json::Value;
use tokencup_model::{SessionMeta, TokenCounts, UsageEvent, UsageSink};

use super::*;

fn fixtures() -> Logs {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/wrapped");
    Logs(
        [
            (Harness::Claude, "claude", "claude-demo"),
            (Harness::Codex, "codex", "codex-demo"),
            (Harness::Kimi, "kimi", "kimi-demo"),
            (Harness::Antigravity, "antigravity", "antigravity-demo"),
        ]
        .into_iter()
        .map(|(harness, name, id)| {
            Input::new(harness, root.join(format!("{name}.jsonl")), id.into())
        })
        .collect(),
    )
}

fn ms(iso: &str) -> i64 {
    DateTime::parse_from_rfc3339(iso)
        .unwrap()
        .timestamp_millis()
}

#[test]
fn scan_joins_usage_filters_injected_messages_and_counts_distinct_compactions() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("tokencup.db");
    let mut store = Store::open(&db).unwrap();
    let start = ms("2026-06-02T16:00:00Z");
    let project = tmp.path().join("fixture-project");
    let cwd = project.to_string_lossy().into_owned();
    store.split_project(&cwd).unwrap();
    store
        .upsert_session(SessionMeta {
            harness: Harness::Claude,
            session_id: "claude-demo".into(),
            cwd: Some(cwd.clone()),
            title: Some("Synthetic title excluded from Wrapped cache".into()),
            git_branch: None,
            started_ms: start,
            last_active_ms: start + 1_000,
            source_path: None,
            project_id: None,
        })
        .unwrap();
    store
        .insert_events(vec![UsageEvent {
            id: "synthetic-event".into(),
            harness: Harness::Claude,
            session_id: "claude-demo".into(),
            cwd: Some(cwd),
            project_id: None,
            git_branch: None,
            model: "fixture-model".into(),
            ts_ms: start,
            tokens: TokenCounts {
                input: 70,
                output: 30,
                reasoning: 10,
                ..Default::default()
            },
            cost_usd: Some(0.5),
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: Vec::new(),
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        }])
        .unwrap();

    let prepared = PendingYear::prepare(2026, &store, start).unwrap();
    let pending = prepared.report(&store).unwrap();
    assert_eq!(pending.transcripts_pending, Some(true));
    assert_eq!(pending.recap.requests, 1);
    assert_eq!(pending.recap.tokens.total(), 100);
    assert_eq!(pending.money.unwrap().api_equivalent_usd, 0.5);
    assert_eq!(pending.models.unwrap().len(), 1);
    assert_eq!(pending.months.unwrap().len(), 12);
    assert_eq!(pending.prompts, 0);
    assert_eq!(pending.prompt_chars, 0);
    assert_eq!(pending.longest_prompt_chars, 0);
    assert_eq!(pending.total_compactions, 0);
    assert!(pending.top_phrases.is_empty());
    assert!(pending.habits.is_empty());
    assert!(pending.swearing.top.is_empty());
    assert_eq!(pending.swearing.total, 0);
    assert_eq!(pending.swearing.angriest_day_count, 0);
    assert!(pending.swearing.angriest_day.is_none());
    assert!(pending.swearing.angriest_session.is_none());
    assert!(pending.latest_night_prompt_ms.is_none());
    assert!(pending.peak_hour.is_none());
    assert!(pending.scanned_harnesses.is_empty());
    assert!(pending.longest_sessions.is_empty());
    assert!(pending.most_compacted_sessions.is_empty());
    assert!(pending.recap.longest_session.is_none());
    assert!(
        load_collected_year(2026, &store, start, || Store::open(&db))
            .unwrap()
            .is_none()
    );
    let scanned = prepared
        .scan(&store, fixtures, &ScanControl::new(|| {}))
        .unwrap();
    let report = scanned
        .save(&mut store, &mut AgentCache::default())
        .unwrap();
    assert_eq!(report.transcripts_pending, None);
    assert_eq!(
        load_collected_year(2026, &store, start, || Store::open(&db)).unwrap(),
        Some(report.clone())
    );
    let found = fixtures();
    assert_eq!(
        report.scanned_harnesses,
        [
            Harness::Claude,
            Harness::Codex,
            Harness::Antigravity,
            Harness::Kimi
        ]
    );
    assert_eq!(report.prompts, 7);
    assert_eq!(report.total_compactions, 5);
    assert_eq!(
        report.top_phrases,
        [NamedCount {
            name: "continue".into(),
            count: 3
        }]
    );
    let habits: BTreeMap<_, _> = report
        .habits
        .iter()
        .map(|row| (row.name.as_str(), row.count))
        .collect();
    assert_eq!(
        habits,
        BTreeMap::from([
            ("continue", 5),
            ("please", 1),
            ("question", 3),
            ("sorry", 1),
            ("thanks", 2),
            ("why", 2)
        ])
    );
    assert_eq!(report.swearing.total, 2);
    let compacted = &report.most_compacted_sessions;
    assert_eq!(compacted[0].harness, Harness::Codex);
    assert_eq!(compacted[0].compactions, 2);
    // Ranked by active time: Codex 15:00–16:10 has ~10 min of work, Claude ~9 min.
    assert_eq!(report.longest_sessions[0].harness, Harness::Codex);
    assert_eq!(report.longest_sessions[0].duration_ms, 601_000);
    let longest = report
        .longest_sessions
        .iter()
        .find(|s| s.harness == Harness::Claude)
        .expect("claude session ranked");
    // Active time only: 17:00–17:09; the other gaps are breaks (> 30 min). Wall clock is 10 h.
    assert_eq!(longest.duration_ms, 9 * 60_000);
    assert_eq!(longest.ended_ms - longest.started_ms, 10 * 3_600_000);
    assert_eq!(longest.user_turns, 3);
    assert_eq!(longest.requests, 1);
    assert_eq!(longest.tokens, 100);
    assert_eq!(longest.cost_usd, 0.5);
    assert!(longest.project_id.is_some());
    assert_eq!(longest.project_name.as_deref(), Some("fixture-project"));
    assert_eq!(report.recap.requests, 1);
    assert!(report.peak_hour.is_some_and(|hour| hour < 24));
    let ranked_night = [
        "2026-06-02T08:00:00Z",
        "2026-06-02T16:00:00Z",
        "2026-06-02T17:00:00Z",
        "2026-06-02T17:02:01Z",
        "2026-06-02T21:00:00Z",
    ]
    .into_iter()
    .map(ms)
    .chain([1780418400100])
    .filter(|&ms| {
        let hour = Local.timestamp_millis_opt(ms).single().unwrap().hour();
        !(6..22).contains(&hour)
    })
    .max_by_key(|&ms| {
        let time = Local.timestamp_millis_opt(ms).single().unwrap();
        (
            time.num_seconds_from_midnight() + if time.hour() < 6 { 86_400 } else { 0 },
            ms,
        )
    });
    assert_eq!(report.latest_night_prompt_ms, ranked_night);

    let stored = store
        .kv_get::<Value>("wrapped:2026")
        .unwrap()
        .unwrap()
        .to_string();
    assert!(!stored.contains("Synthetic title excluded"));
    assert!(!stored.contains("Shit, sorry"));
    assert!(stored.contains("file_count"));
    assert_eq!(
        get_year_wrapped(2026, &mut store, &found, start + 1, false).unwrap(),
        report
    );
    assert_eq!(
        get_year_wrapped(2026, &mut store, &found, start + 1, true)
            .unwrap()
            .generated_ms,
        start + 1
    );
    store
        .set_project_hidden(longest.project_id.as_deref().unwrap(), true)
        .unwrap();
    let hidden = get_year_wrapped(2026, &mut store, &found, start + 2, false).unwrap();
    assert_eq!(hidden.prompts, 4);
    assert_eq!(hidden.recap.requests, 0);
    assert!(hidden
        .longest_sessions
        .iter()
        .all(|session| session.harness != Harness::Claude));
    assert_eq!(
        get_year_wrapped(2026, &mut store, &Logs::default(), start + 2, false)
            .unwrap()
            .prompts,
        0
    );
}

#[test]
fn normalization_and_lexicon_keep_words_with_boundaries_and_drop_code_and_credentials() {
    let normalized = normalize("  THANKS  C:\\fixture\\src.ts https://example.test/data KEEP\n```rs\nfn secret() {}\n```\n GOING? ");
    let normalized = fold(&normalized);
    assert_eq!(normalized, "thanks keep going?");
    assert_eq!(
        habit_names(&normalized).collect::<Vec<_>>(),
        ["continue", "thanks", "question"]
    );
    assert_eq!(
        normalize("before <file_content>private snapshot</file_content> after"),
        "before after"
    );
    assert_eq!(
        normalize("before <system-reminder>hidden</system-reminder> after"),
        "before after"
    );
    assert_eq!(
        swear_words("Passage, asset, assessment, Scunthorpe. 傻瓜。").count(),
        0
    );
    assert_eq!(
        swear_words("FUCK, bullshit. 傻逼，操你妈。").collect::<Vec<_>>(),
        ["f**k", "b******t", "傻*", "操**"]
    );
    let secrets = "password=\"some phrase\" sk-syntheticABC ghp_syntheticGHI fake@example.test 012345678901234567890123 QWxhZGRpbjpvcGVuIHNlc2FtZQAAAABB==";
    assert_eq!(
        text::mask_secrets(secrets),
        "[redacted] [redacted] [redacted] [redacted] [redacted] [redacted]"
    );
}

#[test]
fn raw_scan_and_digest_are_distinct_and_write_only_on_explicit_request() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("tokencup.db");
    let mut store = Store::open(&db).unwrap();
    let settings = settings::defaults();
    let now_ms = ms("2026-12-01T01:00:00Z");
    let ctx = Ctx {
        store: &store,
        settings: &settings,
        now_ms,
    };
    let mut cache = database_report(2026, &ctx).unwrap();
    attach_transcripts(&store, &mut cache, &fixtures(), Deadline::default()).unwrap();
    let report = cache.report;
    let recap = report.recap.longest_session.unwrap();
    let active = &report.longest_sessions[0];
    assert_eq!(
        (recap.harness, &recap.session_id),
        (active.harness, &active.session_id)
    );
    assert!(!dir.path().join("wrapped").exists());

    let result =
        get_wrapped_agent_prompt(2026, "zh-CN", dir.path(), &mut store, &fixtures(), now_ms)
            .unwrap();
    let digest = std::fs::read_to_string(&result.digest_path).unwrap();
    assert_eq!(result.digest_bytes, digest.len() as u64);
    assert!(result.prompt.contains("请只读取"));
    assert!(result.prompt.contains(&result.digest_path));
    assert!(result.prompt.contains(&result.result_path));
    assert!(digest.contains("Masked swearing examples"));
    assert!(digest.contains("S**t, sorry"));
    assert!(!digest.contains("synthetic tool response"));
    assert!(!digest.contains("Internal summary"));
    assert!(!std::path::Path::new(&result.result_path).exists());
}

#[test]
fn codex_response_only_rollout_filters_instructions_and_ignores_archive_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let rollout = r#"{"type":"session_meta","timestamp":"2026-06-02T15:00:00Z","payload":{"id":"legacy"}}
{"type":"response_item","timestamp":"2026-06-02T15:01:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<user_instructions>Generated</user_instructions>"}]}}
{"type":"response_item","timestamp":"2026-06-02T15:02:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>Generated context</environment_context>"},{"type":"input_text","text":"Synthetic legacy prompt"}]}}
{"type":"response_item","timestamp":"2026-06-02T15:03:00Z","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Synthetic response"}]}}"#;
    let inputs: Vec<_> = ["active", "archived"]
        .into_iter()
        .map(|name| {
            let path = dir.path().join(format!("{name}.jsonl"));
            std::fs::write(&path, rollout).unwrap();
            Input::new(Harness::Codex, path, name.into())
        })
        .collect();
    let mut results = Vec::new();
    logs::visit(
        &inputs,
        year_range(2026).unwrap(),
        Deadline::default(),
        |_, _, session| results.push(session),
    );
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].id, "legacy");
    assert_eq!(
        results[0].prompts,
        [(ms("2026-06-02T15:02:00Z"), "Synthetic legacy prompt".into())]
    );
    assert_eq!(results[0].last, Some(ms("2026-06-02T15:03:00Z")));
}

#[test]
fn opencode_reads_user_text_once_from_the_latest_layout_and_skips_synthetic_parts() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("opencode.db");
    let connection = rusqlite::Connection::open(&db).unwrap();
    connection
        .execute_batch(include_str!("../../../fixtures/opencode/mixed.sql"))
        .unwrap();
    let t = ms("2026-06-02T15:00:00Z");
    connection
        .execute(
            "INSERT INTO message VALUES ('old-prompt', 'wrapped-fixture', ?1, ?1, ?2)",
            rusqlite::params![t, r#"{"role":"user"}"#],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO part VALUES ('old-part', 'wrapped-fixture', 'old-prompt', ?1, ?2)",
            rusqlite::params![t, r#"{"type":"text","text":"Discarded old projection"}"#],
        )
        .unwrap();
    connection.execute(
        "INSERT INTO session_message VALUES ('old-prompt', 'wrapped-fixture', 'user', ?1, ?2, '{}')",
        [t, t + 1],
    ).unwrap();
    for (index, data) in [
        r#"{"text":"Discarded synthetic projection","synthetic":true}"#,
        r#"{"text":"Synthetic fixture prompt"}"#,
    ]
    .into_iter()
    .enumerate()
    {
        connection.execute(
            "INSERT INTO session_part VALUES ('old-prompt', 'wrapped-fixture', ?1, 'text', ?2, ?3)",
            rusqlite::params![index, t + 1, data],
        ).unwrap();
    }
    drop(connection);
    let reports = logs::read(
        &Input::new(Harness::Opencode, db, String::new()),
        year_range(2026).unwrap(),
        Deadline::default(),
    )
    .unwrap();
    let found = reports
        .iter()
        .find(|session| session.id == "wrapped-fixture")
        .unwrap();
    assert_eq!(found.prompts, [(t, "Synthetic fixture prompt".into())]);
}
