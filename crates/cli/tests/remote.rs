use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Instant,
};
use tokencup_collector::remote::RemoteSource;
use tokencup_model::{
    Harness, MemorySink, SessionMeta, SessionQuery, TimeRange, TokenCounts, UsageEvent, UsageSink,
    UsageSource,
};
use tokencup_store::{sync_live_source, Store, UsageFilter};

const DATA: &str = include_str!("../../../fixtures/remote/results.jsonl");
const EXTENDED: &str = include_str!("../../../fixtures/remote/extended.jsonl");

#[derive(Default)]
struct Opts<'a> {
    at_ms: &'a str,
    model: Option<&'a str>,
    session: Option<&'a str>,
    caller: Option<&'a str>,
}

fn capture_opts(dir: &Path, tool: &str, input: &str, run: &str, opts: Opts<'_>) -> bool {
    let at_ms = if opts.at_ms.is_empty() {
        "1797777777000"
    } else {
        opts.at_ms
    };
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tokencup"));
    cmd.env("TOKENCUP_DATA_DIR", dir)
        .args(["remote", tool, "--tee", "--at-ms", at_ms, "--run-id", run]);
    if let Some(m) = opts.model {
        cmd.args(["--model", m]);
    }
    if let Some(c) = opts.caller {
        cmd.args(["--caller", c]);
    }
    if let Some(s) = opts.session {
        cmd.args(["--session", s]);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.stdout, input.as_bytes());
    assert!(!String::from_utf8_lossy(&result.stderr).contains("private-example"));
    result.status.success()
}

fn capture(dir: &Path, tool: &str, input: &str, run: &str) -> bool {
    capture_opts(
        dir,
        tool,
        input,
        run,
        Opts {
            at_ms: "1797777777000",
            model: Some("test-model"),
            session: Some("test-remote"),
            caller: Some("codex:parent"),
        },
    )
}

fn assert_no_private_leak(dir: &Path) {
    let remote_dir = dir.join("remote-usage");
    if remote_dir.is_dir() {
        for entry in std::fs::read_dir(&remote_dir).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            assert!(
                !String::from_utf8_lossy(&bytes).contains("private-example"),
                "prompt/response leaked into remote-usage receipt"
            );
        }
    }
    for name in ["tokencup.db", "tokencup.db-wal"] {
        let p = dir.join(name);
        if p.is_file() {
            let bytes = std::fs::read(p).unwrap();
            assert!(
                !String::from_utf8_lossy(&bytes).contains("private-example"),
                "prompt/response leaked into SQLite {name}"
            );
        }
    }
}

#[test]
fn remote_formats_use_disjoint_buckets_and_drop_content() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let lines: Vec<_> = DATA.lines().collect();
    for (tool, start, end) in [
        ("agy", 0, 2),
        ("codex", 2, 4),
        ("claude", 4, 5),
        ("opencode", 5, 6),
        ("copilot", 6, 7),
        ("pi", 7, 9),
        ("omp", 7, 9),
        ("gemini", 9, 10),
    ] {
        let input = lines[start..end].join("\n");
        assert!(capture(dir, tool, &input, "run1"), "{tool}");
        let h = Harness::parse(tool);
        let source = RemoteSource::new(&dir.join("tokencup.db"), h);
        let mut sink = MemorySink::default();
        let stats = source.sync(&mut sink);
        assert_eq!(stats.events_inserted, 1, "{tool}: {stats:?}");
        let e = sink.events.values().next().unwrap();
        assert_eq!(e.session_id, "remote:test-remote");
        assert_eq!(e.model, "test-model");
        let t = e.tokens;
        assert_eq!((t.total(), t.cache_read, t.output), (20, 5, 7));
        if tool == "claude" {
            assert_eq!((t.cache_write, t.cache_write_1h), (1, 2));
        } else {
            assert_eq!(t.reasoning, 3);
        }
        let saved = std::fs::read_to_string(&source.watch_roots()[0]).unwrap();
        assert!(!saved.contains("private-example"));
        assert!(sink
            .sessions
            .values()
            .next()
            .unwrap()
            .title
            .as_ref()
            .unwrap()
            .contains("codex:parent"));
    }
}

#[test]
fn extended_fourteen_harnesses_decode_multi_turn_resume_and_subagents() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("tokencup.db");
    let lines: Vec<_> = EXTENDED.lines().collect();

    // 1. Antigravity: multi-turn cumulative Gemini stream-json + Claude disjoint cache stream-json
    assert!(capture_opts(
        dir,
        "agy",
        &lines[0..3].join("\n"),
        "agy-gem",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: None,
            caller: Some("codex:agy-caller")
        }
    ));
    assert!(capture_opts(
        dir,
        "antigravity",
        &lines[3..6].join("\n"),
        "agy-cl",
        Opts {
            at_ms: "1797777778000",
            model: None,
            session: None,
            caller: None
        }
    ));
    let mut agy_sink = MemorySink::default();
    assert_eq!(
        RemoteSource::new(&db, Harness::Antigravity)
            .sync(&mut agy_sink)
            .events_inserted,
        3
    );
    let t1 = &agy_sink.events["remote/antigravity/agy-stream-1/agy-gem:1"];
    assert_eq!(t1.model, "gemini-2.5-pro");
    assert_eq!(
        (
            t1.tokens.input,
            t1.tokens.cache_read,
            t1.tokens.output,
            t1.tokens.reasoning
        ),
        (10, 5, 7, 3)
    );
    let t2 = &agy_sink.events["remote/antigravity/agy-stream-1/agy-gem:2"];
    assert_eq!(
        (
            t2.tokens.input,
            t2.tokens.cache_read,
            t2.tokens.output,
            t2.tokens.reasoning
        ),
        (8, 12, 9, 4)
    );
    let tc = &agy_sink.events["remote/antigravity/agy-claude-1/agy-cl:1"];
    assert_eq!(tc.model, "claude-sonnet-4-6");
    assert!(tc.is_error);
    assert_eq!(
        (
            tc.tokens.input,
            tc.tokens.cache_read,
            tc.tokens.output,
            tc.tokens.reasoning
        ),
        (4, 20, 5, 2)
    );

    // 2. Codex: --remote ws TurnCompletedEvent with cache_write_input_tokens
    assert!(capture_opts(
        dir,
        "codex",
        &lines[6..8].join("\n"),
        "cx-ws",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: None,
            caller: None
        }
    ));
    let mut cx_sink = MemorySink::default();
    assert_eq!(
        RemoteSource::new(&db, Harness::Codex)
            .sync(&mut cx_sink)
            .events_inserted,
        1
    );
    let cx = &cx_sink.events["remote/codex/codex-ws-1/codex-turn-1"];
    assert_eq!(cx.model, "gpt-5.4");
    assert_eq!(
        (
            cx.tokens.input,
            cx.tokens.cache_read,
            cx.tokens.cache_write,
            cx.tokens.output,
            cx.tokens.reasoning
        ),
        (12, 12, 6, 9, 4)
    );

    // 3. Claude: multi-model modelUsage ([1m] suffix + canonicalModel + subagent), multi-turn delta,
    // conversation_reset (/clear), idempotent replay, and cross-process --resume delta!
    assert!(capture_opts(
        dir,
        "claude",
        &lines[8..13].join("\n"),
        "cl-run1",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: None,
            caller: None
        }
    ));
    // Replaying exact same first turn with same uuid is idempotent; cross-process --resume with
    // cumulative modelUsage computes only Turn 3 delta!
    let resumed_turn = r#"{"type":"result","subtype":"success","is_error":false,"session_id":"claude-s1","uuid":"claude-u-resume","result":"private-example","usage":{"input_tokens":7,"cache_read_input_tokens":4,"cache_creation_input_tokens":0,"output_tokens":5,"output_tokens_details":{"thinking_tokens":1}},"modelUsage":{"claude-opus-4-6[1m]":{"canonicalModel":"claude-opus-4-6","inputTokens":22,"outputTokens":19,"thinkingTokens":6,"cacheReadInputTokens":19,"cacheCreationInputTokens":3,"cacheCreationEphemeral5mInputTokens":1,"cacheCreationEphemeral1hInputTokens":2},"claude-haiku-4-5-20251001":{"inputTokens":9,"outputTokens":6,"thinkingTokens":0,"cacheReadInputTokens":2,"cacheCreationInputTokens":0}}}"#;
    assert!(capture_opts(
        dir,
        "claude",
        resumed_turn,
        "cl-resume",
        Opts {
            at_ms: "1797777779000",
            model: None,
            session: None,
            caller: None
        }
    ));
    let mut cl_sink = MemorySink::default();
    assert_eq!(
        RemoteSource::new(&db, Harness::Claude)
            .sync(&mut cl_sink)
            .events_inserted,
        6
    );
    let u1_opus = &cl_sink.events["remote/claude/claude-s1/claude-u1._claude-opus-4-6"];
    assert_eq!(
        (
            u1_opus.tokens.input,
            u1_opus.tokens.cache_write,
            u1_opus.tokens.cache_write_1h,
            u1_opus.tokens.reasoning
        ),
        (10, 1, 2, 3)
    );
    let u2_opus = &cl_sink.events["remote/claude/claude-s1/claude-u2._claude-opus-4-6"];
    assert_eq!(
        (
            u2_opus.tokens.input,
            u2_opus.tokens.cache_read,
            u2_opus.tokens.output,
            u2_opus.tokens.reasoning
        ),
        (5, 10, 6, 2)
    );
    // Note: u2 had 2 models in modelUsage (haiku delta was 0 -> skipped by build_receipt!), so check key
    let res_opus = &cl_sink.events["remote/claude/claude-s1/claude-u-resume._claude-opus-4-6"];
    assert_eq!(
        (
            res_opus.tokens.input,
            res_opus.tokens.cache_read,
            res_opus.tokens.output,
            res_opus.tokens.reasoning
        ),
        (7, 4, 5, 1)
    );
    let res_haiku =
        &cl_sink.events["remote/claude/claude-s1/claude-u-resume._claude-haiku-4-5-20251001"];
    assert_eq!((res_haiku.tokens.input, res_haiku.tokens.output), (3, 2));
    let u3_reset = &cl_sink.events["remote/claude/claude-s2/claude-u3"];
    assert!(u3_reset.is_error);
    assert_eq!(
        (
            u3_reset.tokens.input,
            u3_reset.tokens.output,
            u3_reset.tokens.reasoning
        ),
        (4, 5, 2)
    );

    // 4. Gemini: stream-json (thoughts recovered from total_tokens - input_tokens - output_tokens) == json
    assert!(capture_opts(
        dir,
        "gemini",
        &lines[13..16].join("\n"),
        "gem-stream",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: None,
            caller: None
        }
    ));
    assert!(capture_opts(
        dir,
        "gemini",
        lines[16],
        "gem-json",
        Opts {
            at_ms: "1797777778000",
            model: None,
            session: None,
            caller: None
        }
    ));
    let mut gem_sink = MemorySink::default();
    assert_eq!(
        RemoteSource::new(&db, Harness::Gemini)
            .sync(&mut gem_sink)
            .events_inserted,
        2
    );
    let gs = &gem_sink.events["remote/gemini/gem-stream-1/gem-stream:1"];
    let gj = &gem_sink.events["remote/gemini/gem-stream-1/gem-json:1"];
    assert_eq!(gs.tokens, gj.tokens);
    assert_eq!(
        (
            gs.tokens.input,
            gs.tokens.cache_read,
            gs.tokens.output,
            gs.tokens.reasoning
        ),
        (8, 5, 7, 3)
    );

    // 5. OpenCode: `opencode session export` JSON (completed assistant + compaction; skips incomplete)
    assert!(capture_opts(
        dir,
        "opencode",
        lines[17],
        "oc-exp",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: None,
            caller: None
        }
    ));
    let mut oc_sink = MemorySink::default();
    assert_eq!(
        RemoteSource::new(&db, Harness::Opencode)
            .sync(&mut oc_sink)
            .events_inserted,
        2
    );
    let oc1 = &oc_sink.events["remote/opencode/oc-export-1/oc-m1"];
    assert_eq!(oc1.model, "anthropic/claude-sonnet-4-6");
    assert_eq!(
        (
            oc1.tokens.input,
            oc1.tokens.output,
            oc1.tokens.reasoning,
            oc1.tokens.cache_read,
            oc1.tokens.cache_write
        ),
        (8, 7, 3, 5, 2)
    );

    // 6. Copilot: session.start + session.usage_record
    assert!(capture_opts(
        dir,
        "copilot",
        &lines[18..20].join("\n"),
        "cop-1",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: None,
            caller: None
        }
    ));
    let mut cop_sink = MemorySink::default();
    assert_eq!(
        RemoteSource::new(&db, Harness::Copilot)
            .sync(&mut cop_sink)
            .events_inserted,
        1
    );
    let cop = &cop_sink.events["remote/copilot/cop-sess-1/cop-ev-1"];
    assert_eq!(
        (
            cop.tokens.input,
            cop.tokens.cache_read,
            cop.tokens.output,
            cop.tokens.reasoning
        ),
        (8, 5, 7, 3)
    );

    // 7 & 8. Pi & OMP: RPC get_state sessionId, responseId, persisted message, repeated compaction dedup, model_usage
    assert!(capture_opts(
        dir,
        "pi",
        &lines[20..22].join("\n"),
        "pi-1",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: None,
            caller: None
        }
    ));
    assert!(capture_opts(
        dir,
        "omp",
        &lines[20..24].join("\n"),
        "omp-1",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: None,
            caller: None
        }
    ));
    let mut pi_sink = MemorySink::default();
    assert_eq!(
        RemoteSource::new(&db, Harness::Pi)
            .sync(&mut pi_sink)
            .events_inserted,
        1
    );
    let pi_ev = &pi_sink.events["remote/pi/pi-rpc-1/pi-resp-1"];
    assert_eq!(
        (
            pi_ev.tokens.cache_write,
            pi_ev.tokens.cache_write_1h,
            pi_ev.tokens.reasoning
        ),
        (1, 2, 3)
    );
    let mut omp_sink = MemorySink::default();
    // Repeated pi-resp-1 in line 22 is deduplicated! Only pi-resp-1 + omp-sub-1 = 2 events!
    assert_eq!(
        RemoteSource::new(&db, Harness::Omp)
            .sync(&mut omp_sink)
            .events_inserted,
        2
    );

    // 9 & 10. CodeBuddy & WorkBuddy: stage upsert + --resume replay suppression + mid-turn EOF crash recovery
    // Note: in lines 24..29, line 25 is a replayed history `result` arriving BEFORE turnUsage is seen if first,
    // whereas in real `--resume`, turnUsage is seen on live turns or replay lacks turnUsage. Here let's test:
    // (a) CodeBuddy live stream with usage_update -> result (lines[24], lines[26..29], then trailing replay line[25] suppressed!)
    let cb_stream = [lines[24], lines[26], lines[27], lines[28], lines[25]].join("\n");
    assert!(capture_opts(
        dir,
        "codebuddy",
        &cb_stream,
        "cb-1",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: None,
            caller: None
        }
    ));
    let mut cb_sink = MemorySink::default();
    assert_eq!(
        RemoteSource::new(&db, Harness::Codebuddy)
            .sync(&mut cb_sink)
            .events_inserted,
        2
    );
    let cb1 = &cb_sink.events["remote/codebuddy/cb-sess-1/cb-req-1._st-1"];
    assert_eq!(cb1.model, "deepseek-v3.2");
    assert_eq!(
        (
            cb1.tokens.input,
            cb1.tokens.cache_read,
            cb1.tokens.cache_write,
            cb1.tokens.output,
            cb1.tokens.reasoning
        ),
        (8, 5, 2, 7, 3)
    );
    // (b) WorkBuddy mid-turn EOF crash (usage_update without terminal result -> settled as failed: true!)
    let wb_crash = [lines[24], lines[27]].join("\n");
    assert!(capture_opts(
        dir,
        "workbuddy",
        &wb_crash,
        "wb-crash",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: None,
            caller: None
        }
    ));
    let mut wb_sink = MemorySink::default();
    assert_eq!(
        RemoteSource::new(&db, Harness::Workbuddy)
            .sync(&mut wb_sink)
            .events_inserted,
        1
    );
    assert!(
        wb_sink.events["remote/workbuddy/cb-sess-1/cb-req-1._st-1"].is_error,
        "mid-turn EOF crash must settle as failed"
    );

    // 11. Grok Build (`grok` alias): json envelope + streaming-messages-json fail-closed result fallback
    assert!(capture_opts(
        dir,
        "grok",
        lines[29],
        "grok-j",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: None,
            caller: None
        }
    ));
    assert!(capture_opts(
        dir,
        "grokbuild",
        &lines[30..34].join("\n"),
        "grok-m",
        Opts {
            at_ms: "1797777778000",
            model: None,
            session: None,
            caller: None
        }
    ));
    let mut grok_sink = MemorySink::default();
    assert_eq!(
        RemoteSource::new(&db, Harness::Grokbuild)
            .sync(&mut grok_sink)
            .events_inserted,
        2
    );
    let gj_ev = &grok_sink.events["remote/grokbuild/grok-json-1/grok-req-1"];
    assert_eq!(
        (
            gj_ev.tokens.input,
            gj_ev.tokens.cache_read,
            gj_ev.tokens.cache_write,
            gj_ev.tokens.output
        ),
        (8, 5, 2, 7)
    );
    let gm_ev = &grok_sink.events["remote/grokbuild/grok-msg-1/msg-grok-1"];
    assert_eq!(
        (
            gm_ev.tokens.input,
            gm_ev.tokens.cache_read,
            gm_ev.tokens.cache_write,
            gm_ev.tokens.output,
            gm_ev.tokens.reasoning
        ),
        (10, 4, 1, 8, 3)
    );

    // 12. MCode: turn.completed + exec.completed deduplicated by turnId
    assert!(capture_opts(
        dir,
        "mcode",
        &lines[34..37].join("\n"),
        "mc-1",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: None,
            caller: None
        }
    ));
    let mut mc_sink = MemorySink::default();
    assert_eq!(
        RemoteSource::new(&db, Harness::Mcode)
            .sync(&mut mc_sink)
            .events_inserted,
        1
    );
    let mc = &mc_sink.events["remote/mcode/mcode-s1/mcode-t1"];
    assert_eq!(mc.model, "MiniMax-M2.7");
    assert_eq!(
        (
            mc.tokens.input,
            mc.tokens.cache_read,
            mc.tokens.cache_write,
            mc.tokens.output,
            mc.tokens.reasoning
        ),
        (8, 5, 2, 7, 3)
    );

    // 13. Kimi: `--wire` StatusUpdate + SubagentEvent + exported remote `wire.jsonl`
    assert!(capture_opts(
        dir,
        "kimi",
        &lines[37..41].join("\n"),
        "kimi-wire",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: Some("kimi-s1"),
            caller: None
        }
    ));
    assert!(capture_opts(
        dir,
        "kimi",
        &lines[41..44].join("\n"),
        "kimi-file",
        Opts {
            at_ms: "1797777778000",
            model: None,
            session: Some("kimi-s2"),
            caller: None
        }
    ));
    let mut kimi_sink = MemorySink::default();
    assert_eq!(
        RemoteSource::new(&db, Harness::Kimi)
            .sync(&mut kimi_sink)
            .events_inserted,
        3
    );
    let kw = &kimi_sink.events["remote/kimi/kimi-s1/kimi-m1"];
    assert_eq!(
        (
            kw.tokens.input,
            kw.tokens.cache_read,
            kw.tokens.cache_write,
            kw.tokens.output,
            kw.tokens.reasoning
        ),
        (8, 5, 2, 7, 3)
    );
    let ksub = &kimi_sink.events["remote/kimi/kimi-s1/sub1._kimi-sub-m1"];
    assert_eq!((ksub.tokens.input, ksub.tokens.output), (6, 4));
    let kf = &kimi_sink.events["remote/kimi/kimi-s2/kimi-file-m1"];
    assert_eq!(kf.model, "kimi-k2.5");

    // 14. DSH: seeded fork skips parent message & replace op, records only live child message
    assert!(capture_opts(
        dir,
        "dsh",
        &lines[44..48].join("\n"),
        "dsh-1",
        Opts {
            at_ms: "1797777777000",
            model: None,
            session: None,
            caller: None
        }
    ));
    let mut dsh_sink = MemorySink::default();
    assert_eq!(
        RemoteSource::new(&db, Harness::Dsh)
            .sync(&mut dsh_sink)
            .events_inserted,
        1
    );
    let dsh_ev = &dsh_sink.events["remote/dsh/dsh-fork-1/dsh-live-m1"];
    assert_eq!(dsh_ev.model, "deepseek-reasoner");
    assert_eq!(
        (
            dsh_ev.tokens.input,
            dsh_ev.tokens.cache_read,
            dsh_ev.tokens.cache_write,
            dsh_ev.tokens.output,
            dsh_ev.tokens.reasoning
        ),
        (8, 5, 2, 7, 3)
    );

    assert_no_private_leak(dir);
}

#[test]
fn unsupported_harnesses_and_zero_or_inconsistent_outputs_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();

    // Unsupported CLI remote formats: qoder, zcode, codebuddy_ide, unknown
    for unsupported in [
        "qoder",
        "zcode",
        "codebuddy-ide",
        "codebuddy_ide",
        "unknown",
    ] {
        assert!(
            !capture(
                dir,
                unsupported,
                r#"{"usage":{"input_tokens":10,"output_tokens":5}}"#,
                "u1"
            ),
            "{unsupported} must be rejected"
        );
    }

    // Zero-token / text-only / inconsistent outputs across harnesses
    let negative_cases = [
        // Codex `--cloud --json` issue #68605 zeroed usage
        (
            "codex",
            r#"{"type":"thread.started","thread_id":"cloud-1"}
{"type":"turn.completed","usage":{"input_tokens":0,"cached_input_tokens":0,"output_tokens":0}}"#,
        ),
        // Kimi `--print --output-format=stream-json` text-only output
        (
            "kimi",
            r#"{"role":"assistant","content":[{"type":"text","text":"private-example"}]}"#,
        ),
        // DSH `--profile headless --json` text-only output
        (
            "dsh",
            r#"{"sessionId":"s1","messages":[{"role":"assistant","text":"private-example"}]}"#,
        ),
        // Grok inconsistent total_tokens
        (
            "grokbuild",
            r#"{"sessionId":"g1","stopReason":"end_turn","usage":{"input_tokens":5,"output_tokens":5,"total_tokens":99}}"#,
        ),
        // MCode inconsistent totalTokens with usageTotalIncludesCacheRead: true
        (
            "mcode",
            r#"{"type":"exec.result","sessionId":"m1","turnId":"t1","status":"succeeded","usageTotalIncludesCacheRead":true,"usage":{"inputTokens":5,"outputTokens":5,"cacheReadTokens":4,"totalTokens":10}}"#,
        ),
        // CodeBuddy reasoning > output
        (
            "codebuddy",
            r#"{"type":"result","subtype":"success","session_id":"c1","_meta":{"codebuddy.ai/turnUsage":{"requestId":"r1","stages":[{"id":"s1","source":"model","usage":{"input_tokens":10,"output_tokens":2,"reasoning_tokens":5}}]}}}"#,
        ),
    ];
    for (tool, payload) in negative_cases {
        assert!(!capture(dir, tool, payload, "neg"), "{tool} negative case");
    }
    assert!(!dir.join("remote-usage").exists());
}

#[test]
fn native_and_remote_sessions_deduplicate_bidirectionally_in_sqlite() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("tokencup.db");
    let mut store = Store::open(&db).unwrap();
    let ts = 1_797_777_777_000;
    let range = TimeRange {
        from_ms: ts - 1_000,
        to_ms: ts + 10_000,
    };

    // Case A: Native local session already collected (e.g. `agy --remote-control`),
    // followed by a remote receipt for the same session ID -> remote shadow is suppressed!
    store
        .upsert_session(SessionMeta {
            harness: Harness::Antigravity,
            session_id: "local-rc-1".into(),
            cwd: Some("/workspace/demo".into()),
            project_id: None,
            git_branch: Some("main".into()),
            title: Some("Local Remote Control".into()),
            started_ms: ts,
            last_active_ms: ts,
            source_path: None,
        })
        .unwrap();
    store
        .insert_events(vec![UsageEvent {
            id: "agy/native/local-rc-1/1".into(),
            session_id: "local-rc-1".into(),
            harness: Harness::Antigravity,
            model: "gemini-2.5-pro".into(),
            ts_ms: ts,
            tokens: TokenCounts {
                input: 10,
                output: 7,
                cache_read: 5,
                reasoning: 3,
                ..Default::default()
            },
            cwd: Some("/workspace/demo".into()),
            project_id: None,
            git_branch: Some("main".into()),
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: vec![],
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        }])
        .unwrap();

    let agy_payload = r#"{"conversation_id":"local-rc-1","status":"SUCCESS","usage":{"input_tokens":15,"output_tokens":7,"thinking_tokens":3,"cache_read_tokens":5,"total_tokens":22}}"#;
    assert!(capture_opts(
        dir,
        "agy",
        agy_payload,
        "dup-rc",
        Opts {
            at_ms: &ts.to_string(),
            model: Some("gemini-2.5-pro"),
            session: None,
            caller: None
        }
    ));
    let remote_agy = RemoteSource::new(&db, Harness::Antigravity);
    let stats = sync_live_source(&mut store, &remote_agy).unwrap();
    assert_eq!(
        stats.events_inserted, 0,
        "native session must suppress remote duplicate"
    );
    assert!(store
        .get_session(Harness::Antigravity, "remote:local-rc-1")
        .unwrap()
        .is_none());
    assert_eq!(store.event_count(range).unwrap(), 1);

    // Case B: Remote receipt ingested FIRST (`remote:sync-later-2`), then native log arrives later
    // (e.g. synced via SSHFS / remote_fs) -> `remote:sync-later-2` shadow is retracted cleanly!
    let agy_remote_first = r#"{"conversation_id":"sync-later-2","status":"SUCCESS","usage":{"input_tokens":20,"output_tokens":10,"thinking_tokens":4,"cache_read_tokens":5,"total_tokens":30}}"#;
    assert!(capture_opts(
        dir,
        "agy",
        agy_remote_first,
        "first-remote",
        Opts {
            at_ms: &(ts + 1_000).to_string(),
            model: Some("gemini-2.5-pro"),
            session: None,
            caller: None
        }
    ));
    assert_eq!(
        sync_live_source(&mut store, &remote_agy)
            .unwrap()
            .events_inserted,
        1
    );
    assert!(store
        .get_session(Harness::Antigravity, "remote:sync-later-2")
        .unwrap()
        .is_some());
    assert_eq!(store.event_count(range).unwrap(), 2);

    // Now native collector ingests `sync-later-2`:
    store
        .upsert_session(SessionMeta {
            harness: Harness::Antigravity,
            session_id: "sync-later-2".into(),
            cwd: Some("/workspace/sshfs".into()),
            project_id: None,
            git_branch: None,
            title: Some("Synced Native Brain Log".into()),
            started_ms: ts + 1_000,
            last_active_ms: ts + 1_000,
            source_path: None,
        })
        .unwrap();
    assert_eq!(
        store.event_count(range).unwrap(),
        2,
        "R02 #1: native metadata-only upsert_session must NOT delete remote usage before events prove coverage"
    );
    store
        .insert_events(vec![UsageEvent {
            id: "agy/native/sync-later-2/1".into(),
            session_id: "sync-later-2".into(),
            harness: Harness::Antigravity,
            model: "gemini-2.5-pro".into(),
            ts_ms: ts + 1_000,
            tokens: TokenCounts {
                input: 15,
                output: 10,
                cache_read: 5,
                reasoning: 4,
                ..Default::default()
            },
            cwd: Some("/workspace/sshfs".into()),
            project_id: None,
            git_branch: None,
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: vec![],
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        }])
        .unwrap();

    assert!(
        store
            .get_session(Harness::Antigravity, "remote:sync-later-2")
            .unwrap()
            .is_none(),
        "remote shadow session must be retracted when native session arrives"
    );
    assert_eq!(
        store.event_count(range).unwrap(),
        2,
        "total events across both sessions must be single-counted (1 + 1 = 2)"
    );
    let (totals, _, reqs) = store
        .event_usage_totals(range, UsageFilter::default())
        .unwrap();
    assert_eq!(
        (reqs, totals.input, totals.cache_read, totals.output),
        (2, 25, 10, 17)
    );
}

#[test]
fn store_handles_unknown_model_unpriced_cross_day_hidden_batch_and_concurrency() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("tokencup.db");
    let mut store = Store::open(&db).unwrap();

    // 1. Unknown model (`--model` omitted and stream omits model) -> unpriced, zero mispricing!
    let unknown_model_agy = r#"{"conversation_id":"unk-1","status":"SUCCESS","response":"private-example","usage":{"input_tokens":12,"output_tokens":6,"thinking_tokens":2,"cache_read_tokens":4,"total_tokens":18}}"#;
    let day1_ms = 1_797_724_800_000_i64; // Day 1
    let day2_ms = day1_ms + 86_400_000; // Day 2 (+24h cross-day)
    assert!(capture_opts(
        dir,
        "agy",
        unknown_model_agy,
        "unk-run",
        Opts {
            at_ms: &day1_ms.to_string(),
            model: None,
            session: None,
            caller: Some("codex:parent-thread")
        }
    ));

    // 2. Hidden-window batching simulation: while desktop window is hidden (10s batching window),
    // 8 concurrent remote processes across Day 1 and Day 2 append simultaneously before 1 sync pass!
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let dir = dir.to_path_buf();
            let at = if i < 4 { day1_ms + i * 100 } else { day2_ms + i * 100 };
            thread::spawn(move || {
                let payload = format!(
                    r#"{{"schemaVersion":1,"type":"exec.result","sessionId":"conc-s{i}","turnId":"turn-{i}","status":"succeeded","model":{{"modelId":"MiniMax-M2.7"}},"output":"private-example","usageTotalIncludesCacheRead":true,"usage":{{"inputTokens":10,"outputTokens":5,"reasoningTokens":1,"cacheReadTokens":2,"cacheWriteTokens":0,"totalTokens":17}}}}"#
                );
                assert!(capture_opts(&dir, "mcode", &payload, &format!("conc-run-{i}"), Opts { at_ms: &at.to_string(), model: None, session: None, caller: Some("claude:delegator" ) }));
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }

    // Single coalesced sync pass after hidden window expires:
    let agy_stats =
        sync_live_source(&mut store, &RemoteSource::new(&db, Harness::Antigravity)).unwrap();
    let mc_stats = sync_live_source(&mut store, &RemoteSource::new(&db, Harness::Mcode)).unwrap();
    assert_eq!(agy_stats.events_inserted, 1);
    assert_eq!(mc_stats.events_inserted, 8);

    // Verify unknown model is marked unpriced (0.0 cost, unpriced_requests == 1):
    let rows = store
        .sessions_filtered(
            &SessionQuery {
                harness: Some(Harness::Antigravity),
                limit: 10,
                ..Default::default()
            },
            None,
            &[],
            i64::MIN,
            UsageFilter::default(),
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].models, vec!["unknown".to_owned()]);
    assert_eq!(rows[0].cost_usd, 0.0);
    assert_eq!(rows[0].unpriced_requests, 1);
    assert!(rows[0]
        .meta
        .title
        .as_deref()
        .unwrap()
        .contains("via codex:parent-thread"));

    // Verify cross-day events landed across 2 distinct local_dates in rollups:
    let full_range = TimeRange {
        from_ms: day1_ms - 86_400_000,
        to_ms: day2_ms + 86_400_000,
    };
    assert_eq!(store.event_count(full_range).unwrap(), 9);
    let rollups = store
        .rollup_groups(
            "2000-01-01",
            "2100-01-01",
            UsageFilter {
                harness: Some(Harness::Mcode),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        rollups.len(),
        2,
        "MCode events must span 2 daily rollup buckets"
    );
    assert_eq!(rollups[0].requests + rollups[1].requests, 8);

    assert_no_private_leak(dir);
}

#[test]
fn remote_replay_and_resume_are_distinct_in_sqlite() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("tokencup.db");
    let mut store = Store::open(&db).unwrap();
    let source = RemoteSource::new(&db, Harness::Antigravity);
    let input = DATA.lines().nth(1).unwrap();
    for (run, expected) in [("first", 1), ("first", 0), ("resumed", 1)] {
        assert!(capture(dir, "agy", input, run));
        let stats = sync_live_source(&mut store, &source).unwrap();
        assert!(stats.errors.is_empty(), "{stats:?}");
        assert_eq!(stats.events_inserted, expected);
    }
    assert_eq!(
        store
            .event_count(TimeRange {
                from_ms: 1797777777000,
                to_ms: 1797777777001
            })
            .unwrap(),
        2
    );
    assert!(store
        .get_session(Harness::Antigravity, "remote:test-remote")
        .unwrap()
        .is_some());
    let start = Instant::now();
    for _ in 0..100 {
        assert_eq!(
            sync_live_source(&mut store, &source).unwrap().files_changed,
            0
        );
    }
    eprintln!("100 unchanged remote syncs: {:?}", start.elapsed());
}

#[test]
fn remote_partial_tail_does_not_swallow_the_next_result() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let source = RemoteSource::new(&dir.join("tokencup.db"), Harness::Antigravity);
    let input = DATA.lines().nth(1).unwrap();
    assert!(capture(dir, "agy", input, "one"));
    let mut sink = MemorySink::default();
    assert_eq!(source.sync(&mut sink).events_inserted, 1);
    let path = &source.watch_roots()[0];
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(b"{")
        .unwrap();
    assert_eq!(source.sync(&mut sink).events_inserted, 0);
    assert!(capture(dir, "agy", input, "two"));
    let stats = source.sync(&mut sink);
    assert_eq!(stats.errors.len(), 1);
    assert_eq!(sink.events.len(), 2);
    assert!(source.sync(&mut sink).errors.is_empty());
}

#[test]
fn remote_non_usage_and_invalid_totals_are_not_saved() {
    let tmp = tempfile::tempdir().unwrap();
    for input in [
        DATA.lines().next().unwrap(),
        r#"{"conversation_id":"test","usage":{"input_tokens":1,"output_tokens":2,"total_tokens":5}}"#,
        "{",
    ] {
        assert!(!capture(tmp.path(), "agy", input, "test"));
    }
    assert!(!tmp.path().join("remote-usage").exists());
}

#[test]
fn r02_issue1_metadata_only_partial_overlap_models_cross_day_rating_and_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("tokencup.db");
    let mut store = Store::open(&db).unwrap();
    struct TestPricer;
    impl tokencup_model::Pricer for TestPricer {
        fn cost_usd(&self, _: Harness, m: &str, t: &TokenCounts) -> Option<f64> {
            (m != "unknown").then(|| {
                (t.input as f64 * 3.0 + t.output as f64 * 15.0 + t.cache_read as f64 * 0.3) / 1e6
            })
        }
        fn cache_savings_usd(&self, _: Harness, m: &str, t: &TokenCounts) -> Option<f64> {
            (m != "unknown").then(|| (t.cache_read as f64 * 2.7) / 1e6)
        }
    }
    store.set_pricer(std::sync::Arc::new(TestPricer));
    let base_ts = 1_797_724_800_000_i64;
    let wide_range = TimeRange {
        from_ms: base_ts - 86_400_000 * 3,
        to_ms: base_ts + 86_400_000 * 5,
    };
    let remote_agy = RemoteSource::new(&db, Harness::Antigravity);

    // 1. Title-only / empty native session exists FIRST: must NOT reject incoming remote events
    store
        .upsert_session(SessionMeta {
            harness: Harness::Antigravity,
            session_id: "empty-native".into(),
            cwd: Some("/workspace/proj".into()),
            project_id: None,
            git_branch: None,
            title: Some("Title Only Native".into()),
            started_ms: base_ts,
            last_active_ms: base_ts,
            source_path: None,
        })
        .unwrap();
    let p_empty = r#"{"conversation_id":"empty-native","status":"SUCCESS","model":"gemini-2.5-pro","usage":{"input_tokens":15,"output_tokens":7,"thinking_tokens":2,"cache_read_tokens":5,"total_tokens":22}}"#;
    assert!(capture_opts(
        dir,
        "agy",
        p_empty,
        "r-empty-1",
        Opts {
            at_ms: &base_ts.to_string(),
            ..Default::default()
        },
    ));
    assert_eq!(
        sync_live_source(&mut store, &remote_agy)
            .unwrap()
            .events_inserted,
        1
    );
    assert_eq!(store.event_count(wide_range).unwrap(), 1);

    // 2. Partial overlap + late arrival + user rating migration + priced cost consistency:
    // Remote has 2 turns on `partial-sess`, user rates `remote:partial-sess` = +1.
    let p_t1 = r#"{"conversation_id":"partial-sess","status":"SUCCESS","model":"gemini-2.5-pro","usage":{"input_tokens":25,"output_tokens":10,"thinking_tokens":3,"cache_read_tokens":5,"total_tokens":35}}"#;
    let p_t2 = r#"{"conversation_id":"partial-sess","status":"SUCCESS","model":"gemini-2.5-pro","usage":{"input_tokens":40,"output_tokens":15,"thinking_tokens":5,"cache_read_tokens":10,"total_tokens":55}}"#;
    assert!(capture_opts(
        dir,
        "agy",
        p_t1,
        "part-r1",
        Opts {
            at_ms: &(base_ts + 1_000).to_string(),
            ..Default::default()
        },
    ));
    assert!(capture_opts(
        dir,
        "agy",
        p_t2,
        "part-r2",
        Opts {
            at_ms: &(base_ts + 2_000).to_string(),
            ..Default::default()
        },
    ));
    assert_eq!(
        sync_live_source(&mut store, &remote_agy)
            .unwrap()
            .events_inserted,
        2
    );
    assert!(store
        .set_session_rating(Harness::Antigravity, "remote:partial-sess", Some(1))
        .unwrap());
    assert_eq!(store.event_count(wide_range).unwrap(), 3);

    // Native initially arrives with ONLY Turn 1: Turn 1 replaced, Turn 2 preserved!
    store
        .upsert_session(SessionMeta {
            harness: Harness::Antigravity,
            session_id: "partial-sess".into(),
            cwd: Some("/workspace/proj".into()),
            project_id: None,
            git_branch: Some("main".into()),
            title: Some("Partial Native".into()),
            started_ms: base_ts + 1_000,
            last_active_ms: base_ts + 1_000,
            source_path: None,
        })
        .unwrap();
    // Metadata-only upsert still touched 0 events:
    assert_eq!(store.event_count(wide_range).unwrap(), 3);

    store
        .insert_events(vec![UsageEvent {
            id: "agy/nat/partial-sess/1".into(),
            session_id: "partial-sess".into(),
            harness: Harness::Antigravity,
            model: "gemini-2.5-pro".into(),
            ts_ms: base_ts + 1_000,
            tokens: TokenCounts {
                input: 20,
                output: 10,
                cache_read: 5,
                reasoning: 3,
                ..Default::default()
            },
            cwd: Some("/workspace/proj".into()),
            project_id: None,
            git_branch: Some("main".into()),
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: vec![],
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        }])
        .unwrap();
    // Total count must still be 3 (empty-native:1 + native Turn1:1 + uncovered remote Turn2:1)!
    assert_eq!(store.event_count(wide_range).unwrap(), 3);
    assert!(store
        .get_session(Harness::Antigravity, "remote:partial-sess")
        .unwrap()
        .is_some());

    // Now late native Turn 2 arrives (even across midnight +15s skew!) AND a different-model
    // remote turn (`claude-sonnet-4-6`) + a +30h cross-day independent remote turn exist:
    // First test rating migration when Turn 2 completes full coverage of `remote:partial-sess`:
    store
        .insert_events(vec![UsageEvent {
            id: "agy/nat/partial-sess/2".into(),
            session_id: "partial-sess".into(),
            harness: Harness::Antigravity,
            model: "gemini-2.5-pro".into(),
            ts_ms: base_ts + 2_015,
            tokens: TokenCounts {
                input: 30,
                output: 15,
                cache_read: 10,
                reasoning: 5,
                ..Default::default()
            },
            cwd: Some("/workspace/proj".into()),
            project_id: None,
            git_branch: Some("main".into()),
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: vec![],
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        }])
        .unwrap();
    assert_eq!(store.event_count(wide_range).unwrap(), 3);
    assert!(store
        .get_session(Harness::Antigravity, "remote:partial-sess")
        .unwrap()
        .is_none());

    // Verify rating = Some(1) migrated to native `partial-sess`!
    let listed = store
        .sessions_filtered(
            &SessionQuery {
                harness: Some(Harness::Antigravity),
                session_id: Some("partial-sess".into()),
                limit: 10,
                ..Default::default()
            },
            None,
            &[],
            i64::MIN,
            UsageFilter::default(),
        )
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].rating,
        Some(1),
        "rating must survive shadow replacement"
    );
    assert_eq!(listed[0].requests, 2);
    assert!(
        listed[0].cost_usd > 0.0,
        "priced cost must remain consistent"
    );

    // 3. Subsequent independent remote turn on `partial-sess`, different-model remote turn,
    // and +30h cross-day independent remote turn with identical token counts must ALL be preserved!
    let p_indep_same_day = r#"{"conversation_id":"partial-sess","status":"SUCCESS","model":"gemini-2.5-pro","usage":{"input_tokens":25,"output_tokens":10,"thinking_tokens":3,"cache_read_tokens":5,"total_tokens":35}}"#;
    // Wait: `partial-sess` already has 1 native `(20,10,5,3)` at `base_ts + 1_000`.
    // If two remote turns have `(20,10,5,3)` (one duplicate at +1_000 and one independent follow-up at +5_000):
    assert!(capture_opts(
        dir,
        "agy",
        p_indep_same_day,
        "part-r1",
        Opts {
            at_ms: &(base_ts + 1_000).to_string(),
            ..Default::default()
        },
    ));
    assert!(capture_opts(
        dir,
        "agy",
        p_indep_same_day,
        "part-followup-indep",
        Opts {
            at_ms: &(base_ts + 5_000).to_string(),
            ..Default::default()
        },
    ));
    // Different model on same session & timestamp:
    let p_diff_model = r#"{"conversation_id":"partial-sess","status":"SUCCESS","model":"claude-sonnet-4-6","usage":{"input_tokens":20,"output_tokens":10,"thinking_tokens":3,"cache_read_tokens":5,"total_tokens":30}}"#;
    assert!(capture_opts(
        dir,
        "agy",
        p_diff_model,
        "part-diff-model",
        Opts {
            at_ms: &(base_ts + 1_000).to_string(),
            ..Default::default()
        },
    ));
    // Cross-day (+30h) independent turn with same counts as Turn 2:
    assert!(capture_opts(
        dir,
        "agy",
        p_t2,
        "part-next-day",
        Opts {
            at_ms: &(base_ts + 30 * 3_600_000).to_string(),
            ..Default::default()
        },
    ));
    let sync_st = sync_live_source(&mut store, &remote_agy).unwrap();
    // Out of 4 new remote receipts, ONLY `part-dup-again` is covered; the other 3 MUST be kept!
    assert_eq!(sync_st.events_inserted, 3);
    assert_eq!(store.event_count(wide_range).unwrap(), 6);

    // Check rollup totals match detail event totals 100%:
    let (ev_tot, ev_cost, ev_reqs) = store
        .event_usage_totals(wide_range, UsageFilter::default())
        .unwrap();
    let (ro_tot, ro_cost, ro_reqs) = store
        .rollup_usage_totals("2000-01-01", "2100-01-01", UsageFilter::default())
        .unwrap();
    assert_eq!((ev_reqs, ev_tot), (ro_reqs, ro_tot));
    assert!((ev_cost - ro_cost).abs() < 1e-9);
}

#[test]
fn r02_issue2_claude_historical_replay_out_of_order_and_multimodel() {
    // Exact R02 #2 reproduction: N = 1, 2, 3, 2 -> totals must be 20, 40, 60, 60 (3 requests)
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("tokencup.db");
    let mut store = Store::open(&db).unwrap();
    let source = RemoteSource::new(&db, Harness::Claude);
    let range = TimeRange {
        from_ms: 1_797_777_777_000,
        to_ms: 1_797_777_777_001,
    };

    for (step_idx, (n, expected_total, expected_reqs)) in
        [(1, 20u64, 1u64), (2, 40, 2), (3, 60, 3), (2, 60, 3)]
            .into_iter()
            .enumerate()
    {
        let k = 10 * n;
        let payload = format!(
            r#"{{"type":"result","session_id":"s","uuid":"turn{n}","usage":{{"input_tokens":10,"output_tokens":10}},"modelUsage":{{"demo":{{"inputTokens":{k},"outputTokens":{k}}}}}}}"#
        );
        let run_id = format!("job{n}_{step_idx}");
        assert!(capture_opts(
            dir,
            "claude",
            &payload,
            &run_id,
            Opts {
                at_ms: "1797777777000",
                ..Default::default()
            },
        ));
        let stats = sync_live_source(&mut store, &source).unwrap();
        assert!(stats.errors.is_empty(), "{stats:?}");
        let (totals, _, reqs) = store
            .event_usage_totals(range, UsageFilter::default())
            .unwrap();
        assert_eq!(
            (totals.total(), reqs),
            (expected_total, expected_reqs),
            "step {step_idx} (turn{n})"
        );
    }

    // Out-of-order arrival across processes: N = 3, 1, 2 -> converges to 60 (3 requests)
    // AND multi-model out-of-order retraction (`turn2` with opus+haiku before `turn1` with opus+haiku)!
    let tmp_ooo = tempfile::tempdir().unwrap();
    let dir_ooo = tmp_ooo.path();
    let db_ooo = dir_ooo.join("tokencup.db");
    let mut store_ooo = Store::open(&db_ooo).unwrap();
    let src_ooo = RemoteSource::new(&db_ooo, Harness::Claude);
    for n in [3, 1, 2] {
        let k = 10 * n;
        let payload = format!(
            r#"{{"type":"result","session_id":"ooo","uuid":"turn{n}","usage":{{"input_tokens":10,"output_tokens":10}},"modelUsage":{{"demo":{{"inputTokens":{k},"outputTokens":{k}}}}}}}"#
        );
        assert!(capture_opts(
            dir_ooo,
            "claude",
            &payload,
            &format!("ooo-{n}"),
            Opts {
                at_ms: "1797777777000",
                ..Default::default()
            },
        ));
        sync_live_source(&mut store_ooo, &src_ooo).unwrap();
    }
    let (ooo_tot, _, ooo_reqs) = store_ooo
        .event_usage_totals(range, UsageFilter::default())
        .unwrap();
    assert_eq!((ooo_tot.total(), ooo_reqs), (60, 3));

    // Multi-model out-of-order: turn2 (opus: 20/20, haiku: 5/5) arrives BEFORE turn1 (opus: 10/10, haiku: 5/5)
    let mm_t2 = r#"{"type":"result","session_id":"mm","uuid":"mm2","usage":{"input_tokens":10,"output_tokens":10},"modelUsage":{"claude-opus-4-6":{"inputTokens":20,"outputTokens":20},"claude-haiku-4-5":{"inputTokens":5,"outputTokens":5}}}"#;
    let mm_t1 = r#"{"type":"result","session_id":"mm","uuid":"mm1","usage":{"input_tokens":10,"output_tokens":10},"modelUsage":{"claude-opus-4-6":{"inputTokens":10,"outputTokens":10},"claude-haiku-4-5":{"inputTokens":5,"outputTokens":5}}}"#;
    assert!(capture_opts(
        dir_ooo,
        "claude",
        mm_t2,
        "mm-r2",
        Opts::default()
    ));
    sync_live_source(&mut store_ooo, &src_ooo).unwrap();
    assert!(capture_opts(
        dir_ooo,
        "claude",
        mm_t1,
        "mm-r1",
        Opts::default()
    ));
    sync_live_source(&mut store_ooo, &src_ooo).unwrap();
    let (mm_tot, _, mm_reqs) = store_ooo
        .event_usage_totals(range, UsageFilter::default())
        .unwrap();
    // ooo (60, 3 reqs) + mm (opus 20+20=40 across 2 turns + haiku 5+5=10 on turn 1 only = 50, 3 reqs) = (110, 6 reqs)
    assert_eq!((mm_tot.total(), mm_reqs), (110, 6));
}

#[test]
fn r02_issue3_agy_cache_and_model_state_isolated_across_interleaved_conversations() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("tokencup.db");

    // Exact R02 #3 4-line stream + interleaved late result for A (without explicit model on A's result!)
    let stream = [
        r#"{"event":"init","conversation_id":"A","init":{"model":"claude-3"}}"#,
        r#"{"event":"step_update","step_update":{"usage":{"cache_read_tokens":20,"input_tokens":4}}}"#,
        r#"{"event":"init","conversation_id":"B","init":{"model":"gemini-2.5-pro"}}"#,
        r#"{"event":"result","result":{"conversation_id":"B","model":"gemini-2.5-pro","usage":{"input_tokens":13,"output_tokens":7,"cache_read_tokens":5,"total_tokens":20}}}"#,
        r#"{"event":"result","result":{"conversation_id":"A","usage":{"input_tokens":4,"output_tokens":5,"cache_read_tokens":20,"total_tokens":9}}}"#,
    ]
    .join("
");

    assert!(capture_opts(
        dir,
        "agy",
        &stream,
        "agy-iso",
        Opts::default()
    ));
    let mut sink = MemorySink::default();
    let stats = RemoteSource::new(&db, Harness::Antigravity).sync(&mut sink);
    assert_eq!(stats.events_inserted, 2);

    let b = &sink.events["remote/antigravity/B/agy-iso:1"];
    assert_eq!(b.model, "gemini-2.5-pro");
    assert_eq!(
        (
            b.tokens.input,
            b.tokens.cache_read,
            b.tokens.output,
            b.tokens.total()
        ),
        (8, 5, 7, 20),
        "R02 #3: B must subtract inclusive cache_read without pollution from A"
    );

    let a = &sink.events["remote/antigravity/A/agy-iso:2"];
    assert_eq!(a.model, "claude-3");
    assert_eq!(
        (
            a.tokens.input,
            a.tokens.cache_read,
            a.tokens.output,
            a.tokens.total()
        ),
        (4, 20, 5, 29),
        "interleaved A must retain its own init.model and disjoint cache flag"
    );
}

#[test]
fn r02_issue4_claude_index_bounded_reads_rebuild_corruption_and_partial_tail() {
    use tokencup_collector::remote::{IndexMetrics, Receipt};

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("tokencup.db");
    let source = RemoteSource::new(&db, Harness::Claude);

    // Seed 5,000 unrelated history lines directly into claude.jsonl (index not yet built)
    std::fs::create_dir_all(dir.join("remote-usage")).unwrap();
    {
        let mut f = std::io::BufWriter::new(
            std::fs::File::create(dir.join("remote-usage/claude.jsonl")).unwrap(),
        );
        for i in 0..5_000 {
            let r = Receipt {
                session: format!("hist-sess-{i}"),
                request: format!("req-{i}"),
                model: "claude-sonnet-4-6".into(),
                at_ms: 1_797_700_000_000 + i,
                tokens: TokenCounts {
                    input: 10,
                    output: 5,
                    ..Default::default()
                },
                caller: None,
                failed: false,
            };
            serde_json::to_writer(&mut f, &r).unwrap();
            f.write_all(
                b"
",
            )
            .unwrap();
        }
        f.flush().unwrap();
    }

    let run_claude_with_metrics = |turn: u64, run: &str| -> IndexMetrics {
        let k = 10 * turn;
        let payload = format!(
            r#"{{"type":"result","session_id":"live-target","uuid":"lt-{turn}","usage":{{"input_tokens":10,"output_tokens":10}},"modelUsage":{{"demo":{{"inputTokens":{k},"outputTokens":{k}}}}}}}"#
        );
        let mut child = Command::new(env!("CARGO_BIN_EXE_tokencup"))
            .env("TOKENCUP_DATA_DIR", dir)
            .env("TOKENCUP_DEBUG_INDEX_METRICS", "1")
            .args([
                "remote",
                "claude",
                "--at-ms",
                "1797777777000",
                "--run-id",
                run,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let stderr = String::from_utf8(out.stderr).unwrap();
        let line = stderr
            .lines()
            .filter_map(|l| l.strip_prefix("tokencup-index-metrics:"))
            .next_back()
            .expect("missing tokencup-index-metrics on stderr");
        serde_json::from_str(line).unwrap()
    };

    // First call after unindexed seed builds claude.idx once:
    let m1 = run_claude_with_metrics(1, "idx-1");
    assert!(m1.rebuilt);
    assert_eq!(m1.jsonl_lines_parsed, 5_000);

    // Steady-state calls read O(1) bytes (< 1.5 KB) and parse ZERO JSONL lines!
    let m2 = run_claude_with_metrics(2, "idx-2");
    assert!(!m2.rebuilt);
    assert_eq!(
        m2.jsonl_lines_parsed, 0,
        "steady state must parse 0 JSONL lines"
    );
    assert!(
        m2.bytes_read < 1_500,
        "expected O(1) read bytes, got {}",
        m2.bytes_read
    );

    // Corrupt claude.idx header + append partial broken tail line to claude.jsonl ->
    // next run must rebuild cleanly, isolate broken tail, and compute Turn 3 delta = (10, 10)!
    std::fs::write(source.index_path(), b"CORRUPTED_HEADER").unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(dir.join("remote-usage/claude.jsonl"))
        .unwrap()
        .write_all(br#"{"broken_partial":"#)
        .unwrap();

    let m3 = run_claude_with_metrics(3, "idx-3");
    assert!(m3.rebuilt);

    // Subsequent Turn 2 replay after rebuild is back to O(1) (`jsonl_lines_parsed == 0`)
    // and preserves exact total = 60 for `live-target`!
    let m4 = run_claude_with_metrics(2, "idx-2-replay");
    assert!(!m4.rebuilt);
    assert_eq!(m4.jsonl_lines_parsed, 0);

    let mut store = Store::open(&db).unwrap();
    sync_live_source(&mut store, &source).unwrap();
    let rows = store
        .sessions_filtered(
            &SessionQuery {
                harness: Some(Harness::Claude),
                session_id: Some("remote:live-target".into()),
                limit: 5,
                ..Default::default()
            },
            None,
            &[],
            i64::MIN,
            UsageFilter::default(),
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].requests, rows[0].tokens.total()), (3, 60));
}

#[test]
fn r02_issue5_collision_free_ids_for_delimiters_unicode_long_and_multimodel() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("tokencup.db");
    let mut store = Store::open(&db).unwrap();

    // Exact R02 #5 reproduction: `a/b` vs `a_b` both with `--run-id b`
    for cid in ["a/b", "a_b"] {
        let payload = format!(
            r#"{{"conversation_id":"{cid}","status":"SUCCESS","usage":{{"input_tokens":12,"output_tokens":8,"cache_read_tokens":2,"total_tokens":20}}}}"#
        );
        assert!(capture_opts(
            dir,
            "agy",
            &payload,
            "b",
            Opts {
                model: Some("gemini-2.5-pro"),
                ..Default::default()
            },
        ));
    }

    // Extended confusable session IDs: delimiters, reserved prefixes, Unicode, >200-byte strings
    let long_a = format!("{}1", "x".repeat(200));
    let long_b = format!("{}2", "x".repeat(200));
    let tricky_sessions = [
        "a:b",
        "a.b",
        "a._b",
        "_e_a_2fb",
        "_h_s_fake",
        "a+b",
        "a-b",
        "a b",
        "会话-甲",
        "会话-乙",
        long_a.as_str(),
        long_b.as_str(),
    ];
    for cid in tricky_sessions {
        let payload = serde_json::json!({
            "conversation_id": cid,
            "status": "SUCCESS",
            "usage": {
                "input_tokens": 10,
                "output_tokens": 5,
                "cache_read_tokens": 0,
                "total_tokens": 15
            }
        })
        .to_string();
        assert!(capture_opts(
            dir,
            "agy",
            &payload,
            "b",
            Opts {
                model: Some("gemini-2.5-pro"),
                ..Default::default()
            },
        ));
    }

    let agy_stats =
        sync_live_source(&mut store, &RemoteSource::new(&db, Harness::Antigravity)).unwrap();
    assert_eq!(
        agy_stats.events_inserted,
        2 + tricky_sessions.len(),
        "every distinct conversation_id must map to a distinct session without collision"
    );

    // Multi-model ID collision check (`vendor/foo_bar` vs `vendor_foo/bar` vs `vendor_foo_bar` vs `vendor/foo+bar`)
    let multi_claude = serde_json::json!({
        "type": "result",
        "session_id": "mm-collide",
        "uuid": "u1:sub",
        "usage": { "input_tokens": 40, "output_tokens": 20 },
        "modelUsage": {
            "vendor/foo_bar": { "inputTokens": 10, "outputTokens": 5 },
            "vendor_foo/bar": { "inputTokens": 10, "outputTokens": 5 },
            "vendor_foo_bar": { "inputTokens": 10, "outputTokens": 5 },
            "vendor/foo+bar": { "inputTokens": 10, "outputTokens": 5 }
        }
    })
    .to_string();
    assert!(capture_opts(
        dir,
        "claude",
        &multi_claude,
        "mm-c",
        Opts::default()
    ));
    let cl_stats = sync_live_source(&mut store, &RemoteSource::new(&db, Harness::Claude)).unwrap();
    assert_eq!(
        cl_stats.events_inserted, 4,
        "all 4 confusable model keys must remain distinct"
    );

    // Explicit CLI flag rejection for invalid `--run-id`, `--caller`, `--session`, `--model`
    assert!(!capture_opts(
        dir,
        "agy",
        r#"{"conversation_id":"ok","status":"SUCCESS","usage":{"input_tokens":5,"output_tokens":5,"total_tokens":10}}"#,
        "bad/run",
        Opts::default(),
    ));
    assert!(!capture_opts(
        dir,
        "agy",
        r#"{"conversation_id":"ok","status":"SUCCESS","usage":{"input_tokens":5,"output_tokens":5,"total_tokens":10}}"#,
        "ok-run",
        Opts {
            caller: Some("bad/caller"),
            ..Default::default()
        },
    ));
    assert!(!capture_opts(
        dir,
        "agy",
        r#"{"conversation_id":"ok","status":"SUCCESS","usage":{"input_tokens":5,"output_tokens":5,"total_tokens":10}}"#,
        "ok-run",
        Opts {
            session: Some("   "),
            ..Default::default()
        },
    ));
    assert!(!capture_opts(
        dir,
        "agy",
        r#"{"conversation_id":"ok","status":"SUCCESS","usage":{"input_tokens":5,"output_tokens":5,"total_tokens":10}}"#,
        "ok-run",
        Opts {
            model: Some("unknown"),
            ..Default::default()
        },
    ));
}

#[test]
fn r03_issue1_codex_same_counts_different_requests_cross_batch_bidirectional_and_long_session() {
    use tokencup_collector::remote::Receipt;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("tokencup.db");
    let mut store = Store::open(&db).unwrap();
    struct Gpt5Pricer;
    impl tokencup_model::Pricer for Gpt5Pricer {
        fn cost_usd(&self, _: Harness, m: &str, t: &TokenCounts) -> Option<f64> {
            (m != "unknown").then(|| {
                (t.input as f64 * 2.0 + t.cache_read as f64 * 0.2 + t.output as f64 * 8.0) / 1e6
            })
        }
        fn cache_savings_usd(&self, _: Harness, m: &str, t: &TokenCounts) -> Option<f64> {
            (m != "unknown").then(|| (t.cache_read as f64 * 1.8) / 1e6)
        }
    }
    store.set_pricer(std::sync::Arc::new(Gpt5Pricer));

    let ts = 1_797_777_777_000_i64;
    let two_hours_ms = 2 * 3_600_000_i64;
    let counts = TokenCounts {
        input: 10,
        cache_read: 5,
        output: 7,
        reasoning: 3,
        ..Default::default()
    };
    let single_turn_cost = (10.0 * 2.0 + 5.0 * 0.2 + 7.0 * 8.0) / 1e6;

    // 1. Exact R03 Section 1 reproduction:
    // Codex `local-rc-1`, native `codex:local-rc-1:turn-A` at `ts`, +2h remote `request = "turn-B"`,
    // both `gpt-5` with (input=10, cache_read=5, output=7, reasoning=3) -> MUST be 2 requests, 44 tokens!
    store
        .upsert_session(SessionMeta {
            harness: Harness::Codex,
            session_id: "local-rc-1".into(),
            cwd: Some("/workspace/codex-proj".into()),
            project_id: None,
            git_branch: Some("main".into()),
            title: Some("Codex Local RC".into()),
            started_ms: ts,
            last_active_ms: ts,
            source_path: None,
        })
        .unwrap();
    store
        .insert_events(vec![UsageEvent {
            id: "codex:local-rc-1:turn-A".into(),
            session_id: "local-rc-1".into(),
            harness: Harness::Codex,
            model: "gpt-5".into(),
            ts_ms: ts,
            tokens: counts,
            cwd: Some("/workspace/codex-proj".into()),
            project_id: None,
            git_branch: Some("main".into()),
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: vec![],
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        }])
        .unwrap();

    let remote_codex = RemoteSource::new(&db, Harness::Codex);
    remote_codex
        .append(&Receipt {
            session: "local-rc-1".into(),
            request: "turn-B".into(),
            model: "gpt-5".into(),
            at_ms: ts + two_hours_ms,
            tokens: counts,
            caller: None,
            failed: false,
        })
        .unwrap();

    let st1 = sync_live_source(&mut store, &remote_codex).unwrap();
    assert_eq!(st1.events_inserted, 1);
    let range_1 = TimeRange {
        from_ms: ts - 1_000,
        to_ms: ts + two_hours_ms + 1_000,
    };
    let (tot_1, cost_1, reqs_1) = store
        .event_usage_totals(
            range_1,
            UsageFilter {
                harness: Some(Harness::Codex),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        (reqs_1, tot_1.total(), tot_1.input, tot_1.cache_read, tot_1.output, tot_1.reasoning),
        (2, 44, 20, 10, 14, 6),
        "R03 #1: distinct turn-A and +2h turn-B with identical counts must yield 2 requests, 44 tokens"
    );
    assert!((cost_1 - 2.0 * single_turn_cost).abs() < 1e-12);

    // 2. Same counts, different explicit IDs at IDENTICAL millisecond (`0 ms` diff), BOTH directions:
    let ts2 = ts + 10_000_000;
    // 2a: Native first (`turn-X`), Remote second (`turn-Y`) at exact `ts2`:
    store
        .insert_events(vec![UsageEvent {
            id: "codex:same-ms-1:turn-X".into(),
            session_id: "same-ms-1".into(),
            harness: Harness::Codex,
            model: "gpt-5".into(),
            ts_ms: ts2,
            tokens: counts,
            cwd: None,
            project_id: None,
            git_branch: None,
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: vec![],
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        }])
        .unwrap();
    remote_codex
        .append(&Receipt {
            session: "same-ms-1".into(),
            request: "turn-Y".into(),
            model: "gpt-5".into(),
            at_ms: ts2,
            tokens: counts,
            caller: None,
            failed: false,
        })
        .unwrap();
    // 2b: Remote first (`turn-Q`), Native second (`turn-P`) at exact `ts2 + 1000`:
    remote_codex
        .append(&Receipt {
            session: "same-ms-2".into(),
            request: "turn-Q".into(),
            model: "gpt-5".into(),
            at_ms: ts2 + 1_000,
            tokens: counts,
            caller: None,
            failed: false,
        })
        .unwrap();
    sync_live_source(&mut store, &remote_codex).unwrap();
    store
        .insert_events(vec![UsageEvent {
            id: "codex:same-ms-2:turn-P".into(),
            session_id: "same-ms-2".into(),
            harness: Harness::Codex,
            model: "gpt-5".into(),
            ts_ms: ts2 + 1_000,
            tokens: counts,
            cwd: None,
            project_id: None,
            git_branch: None,
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: vec![],
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        }])
        .unwrap();
    let range_2 = TimeRange {
        from_ms: ts2 - 100,
        to_ms: ts2 + 5_000,
    };
    let (tot_2, _, reqs_2) = store
        .event_usage_totals(range_2, UsageFilter::default())
        .unwrap();
    assert_eq!(
        (reqs_2, tot_2.total()),
        (4, 88),
        "unequal explicit request IDs must never swallow each other even at 0ms timestamp delta"
    );

    // 3. Cross-batch zero native-row reuse (1 native positional row MUST NOT cover 2 distinct remote runs):
    let ts3 = ts + 20_000_000;
    let remote_agy = RemoteSource::new(&db, Harness::Antigravity);
    store
        .insert_events(vec![UsageEvent {
            id: "antigravity:no-reuse:1".into(),
            session_id: "no-reuse".into(),
            harness: Harness::Antigravity,
            model: "gemini-2.5-pro".into(),
            ts_ms: ts3,
            tokens: counts,
            cwd: None,
            project_id: None,
            git_branch: None,
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: vec![],
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        }])
        .unwrap();
    // Batch 1: `run-a:1` at `ts3 + 100` matches `antigravity:no-reuse:1`
    remote_agy
        .append(&Receipt {
            session: "no-reuse".into(),
            request: "run-a:1".into(),
            model: "gemini-2.5-pro".into(),
            at_ms: ts3 + 100,
            tokens: counts,
            caller: None,
            failed: false,
        })
        .unwrap();
    assert_eq!(
        sync_live_source(&mut store, &remote_agy)
            .unwrap()
            .events_inserted,
        0
    );
    // Batch 2: exact replay of `run-a:1` stays idempotently suppressed
    remote_agy
        .append(&Receipt {
            session: "no-reuse".into(),
            request: "run-a:1".into(),
            model: "gemini-2.5-pro".into(),
            at_ms: ts3 + 100,
            tokens: counts,
            caller: None,
            failed: false,
        })
        .unwrap();
    assert_eq!(
        sync_live_source(&mut store, &remote_agy)
            .unwrap()
            .events_inserted,
        0
    );
    // Batch 3: DIFFERENT remote run `run-b:1` at `ts3 + 200` (within 2.5s AND same tokens!) MUST BE KEPT!
    remote_agy
        .append(&Receipt {
            session: "no-reuse".into(),
            request: "run-b:1".into(),
            model: "gemini-2.5-pro".into(),
            at_ms: ts3 + 200,
            tokens: counts,
            caller: None,
            failed: false,
        })
        .unwrap();
    assert_eq!(
        sync_live_source(&mut store, &remote_agy).unwrap().events_inserted,
        1,
        "already-claimed native row must NEVER be reused across sync batches to suppress a second request"
    );
    let range_3 = TimeRange {
        from_ms: ts3 - 100,
        to_ms: ts3 + 5_000,
    };
    let (tot_3, _, reqs_3) = store
        .event_usage_totals(
            range_3,
            UsageFilter {
                harness: Some(Harness::Antigravity),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!((reqs_3, tot_3.total()), (2, 44));

    // 4. Out-of-order multi-turn + unknown remote model + rating migration + priced cost & daily rollup check:
    let ts4 = ts + 30_000_000;
    for (req_id, model_name, delta_ms) in [
        ("turn-3", "gpt-5", 20_000_i64),
        ("turn-1", "unknown", 0_i64),
        ("turn-2", "unknown", 10_000_i64),
    ] {
        remote_codex
            .append(&Receipt {
                session: "ooo-rated".into(),
                request: req_id.into(),
                model: model_name.into(),
                at_ms: ts4 + delta_ms,
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
    }
    assert_eq!(
        sync_live_source(&mut store, &remote_codex)
            .unwrap()
            .events_inserted,
        3
    );
    assert!(store
        .set_session_rating(Harness::Codex, "remote:ooo-rated", Some(-1))
        .unwrap());

    // Native arrives in chronological order with known priced `gpt-5` and matching explicit turn IDs:
    store
        .upsert_session(SessionMeta {
            harness: Harness::Codex,
            session_id: "ooo-rated".into(),
            cwd: Some("/workspace/codex-proj".into()),
            project_id: None,
            git_branch: Some("main".into()),
            title: Some("OOO Rated Session".into()),
            started_ms: ts4,
            last_active_ms: ts4 + 20_000,
            source_path: None,
        })
        .unwrap();
    store
        .insert_events(
            [("turn-1", 0_i64), ("turn-2", 10_000), ("turn-3", 20_000)]
                .into_iter()
                .map(|(tid, d)| UsageEvent {
                    id: format!("codex:ooo-rated:{tid}"),
                    session_id: "ooo-rated".into(),
                    harness: Harness::Codex,
                    model: "gpt-5".into(),
                    ts_ms: ts4 + d,
                    tokens: counts,
                    cwd: Some("/workspace/codex-proj".into()),
                    project_id: None,
                    git_branch: Some("main".into()),
                    cost_usd: None,
                    latency_ms: None,
                    ttft_ms: None,
                    timing_estimated: false,
                    tool_calls: 0,
                    tool_names: vec![],
                    is_error: false,
                    capture: Default::default(),
                    is_subagent: false,
                })
                .collect(),
        )
        .unwrap();
    assert!(store
        .get_session(Harness::Codex, "remote:ooo-rated")
        .unwrap()
        .is_none());
    let ooo_rows = store
        .sessions_filtered(
            &SessionQuery {
                harness: Some(Harness::Codex),
                session_id: Some("ooo-rated".into()),
                limit: 5,
                ..Default::default()
            },
            None,
            &[],
            i64::MIN,
            UsageFilter::default(),
        )
        .unwrap();
    assert_eq!(ooo_rows.len(), 1);
    assert_eq!(ooo_rows[0].rating, Some(-1));
    assert_eq!(
        (ooo_rows[0].requests, ooo_rows[0].unpriced_requests),
        (3, 0)
    );
    assert!((ooo_rows[0].cost_usd - 3.0 * single_turn_cost).abs() < 1e-12);

    // 5. Long-session identical-value high-hit test (O((N + M) log N), zero O(N*M) enumeration):
    // 600 native positional turns + 700 remote turns (600 overlapping + 100 distinct), ALL 1,300 rows
    // sharing the EXACT same model `gpt-5` and EXACT same `TokenCounts`!
    let ts5 = ts + 50_000_000;
    for i in 0..700_i64 {
        remote_codex
            .append(&Receipt {
                session: "long-identical".into(),
                request: format!("long-run:{}", i + 1),
                model: "gpt-5".into(),
                at_ms: ts5 + i * 10_000,
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
    }
    assert_eq!(
        sync_live_source(&mut store, &remote_codex)
            .unwrap()
            .events_inserted,
        700
    );

    let t_reconcile = Instant::now();
    let nat_600: Vec<UsageEvent> = (0..600_i64)
        .map(|i| UsageEvent {
            id: format!("codex:long-identical:2026-12-20T12:00:00Z:{i}"),
            session_id: "long-identical".into(),
            harness: Harness::Codex,
            model: "gpt-5".into(),
            ts_ms: ts5 + i * 10_000 + 250,
            tokens: counts,
            cwd: Some("/workspace/codex-proj".into()),
            project_id: None,
            git_branch: Some("main".into()),
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: vec![],
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        })
        .collect();
    store.insert_events(nat_600).unwrap();
    let elapsed_long = t_reconcile.elapsed();
    assert!(
        elapsed_long.as_millis() < 1_000,
        "600x700 identical-value session reconciliation took too long: {elapsed_long:?}"
    );

    let range_5 = TimeRange {
        from_ms: ts5 - 1_000,
        to_ms: ts5 + 705 * 10_000,
    };
    let (tot_5, cost_5, reqs_5) = store
        .event_usage_totals(range_5, UsageFilter::default())
        .unwrap();
    assert_eq!((reqs_5, tot_5.total()), (700, 700 * 22));
    assert!((cost_5 - 700.0 * single_turn_cost).abs() < 1e-9);

    // Global invariant: retained event detail totals == daily_rollups totals across entire DB
    let full_range = TimeRange {
        from_ms: 0,
        to_ms: i64::MAX / 2,
    };
    let (all_ev_tot, all_ev_cost, all_ev_reqs) = store
        .event_usage_totals(full_range, UsageFilter::default())
        .unwrap();
    let (all_ro_tot, all_ro_cost, all_ro_reqs) = store
        .rollup_usage_totals("2000-01-01", "2100-01-01", UsageFilter::default())
        .unwrap();
    assert_eq!((all_ev_reqs, all_ev_tot), (all_ro_reqs, all_ro_tot));
    assert!((all_ev_cost - all_ro_cost).abs() < 1e-9);
}

#[test]
fn r03_issue2_receipt_seven_field_public_contract_and_no_env_file_append() {
    use tokencup_collector::remote::Receipt;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("fixture.db");
    let remote = RemoteSource::new(&db, Harness::Antigravity);

    // Exact 7-field struct literal matching `apps/desktop/src-tauri/src/sync/worker.rs:1371`
    let r = Receipt {
        session: "synthetic".into(),
        request: "1".into(),
        model: "test".into(),
        at_ms: 1_797_777_777_000,
        tokens: TokenCounts {
            input: 4,
            ..Default::default()
        },
        caller: None,
        failed: false,
    };
    assert!(r.valid());
    remote.append(&r).unwrap();

    let mut store = Store::open(&db).unwrap();
    assert_eq!(
        sync_live_source(&mut store, &remote)
            .unwrap()
            .events_inserted,
        1
    );

    // Security regression: `TOKENCUP_REMOTE_METRICS_OUT` must NEVER write or create arbitrary files
    let forbidden_target = dir.join("must_never_be_created.jsonl");
    let payload = r#"{"type":"result","session_id":"sec","uuid":"u1","usage":{"input_tokens":10,"output_tokens":10},"modelUsage":{"demo":{"inputTokens":10,"outputTokens":10}}}"#;
    let mut child = Command::new(env!("CARGO_BIN_EXE_tokencup"))
        .env("TOKENCUP_DATA_DIR", dir)
        .env("TOKENCUP_REMOTE_METRICS_OUT", &forbidden_target)
        .args([
            "remote",
            "claude",
            "--run-id",
            "sec-1",
            "--at-ms",
            "1797777777000",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    assert!(
        !forbidden_target.exists(),
        "TOKENCUP_REMOTE_METRICS_OUT must be ignored and never create or append to arbitrary paths"
    );
}

#[test]
fn r03_issue3_claude_long_single_session_1000_turns_linear_index_and_legacy_tcri0002_upgrade() {
    use tokencup_collector::remote::IndexMetrics;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("tokencup.db");
    let source = RemoteSource::new(&db, Harness::Claude);

    // 1. Feed 1,000 turns of `session_id = "s"` in 10 batches of 100 `result` lines per independent CLI run
    let mut idx_sizes = std::collections::BTreeMap::<usize, u64>::new();
    let mut jsonl_sizes = std::collections::BTreeMap::<usize, u64>::new();
    let mut last_turn_metrics = std::collections::BTreeMap::<usize, IndexMetrics>::new();

    for batch_idx in 0..10_usize {
        let start_n = batch_idx * 100 + 1;
        let end_n = (batch_idx + 1) * 100;
        let mut batch_jsonl = String::with_capacity(100 * 140);
        for n in start_n..=end_n {
            let k = 10 * n;
            batch_jsonl.push_str(&format!(
                r#"{{"type":"result","session_id":"s","uuid":"u{n}","usage":{{"input_tokens":10,"output_tokens":10}},"modelUsage":{{"demo":{{"inputTokens":{k},"outputTokens":{k}}}}}}}"#
            ));
            batch_jsonl.push('\n');
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_tokencup"))
            .env("TOKENCUP_DATA_DIR", dir)
            .env("TOKENCUP_DEBUG_INDEX_METRICS", "1")
            .args([
                "remote",
                "claude",
                "--at-ms",
                "1797777777000",
                "--run-id",
                &format!("batch-{}", batch_idx + 1),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(batch_jsonl.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let stderr = String::from_utf8(out.stderr).unwrap();
        let m_last: IndexMetrics = serde_json::from_str(
            stderr
                .lines()
                .filter_map(|l| l.strip_prefix("tokencup-index-metrics:"))
                .next_back()
                .unwrap(),
        )
        .unwrap();
        let idx_len = std::fs::metadata(source.index_path()).unwrap().len();
        let jsonl_len = std::fs::metadata(dir.join("remote-usage/claude.jsonl"))
            .unwrap()
            .len();
        idx_sizes.insert(end_n, idx_len);
        jsonl_sizes.insert(end_n, jsonl_len);
        last_turn_metrics.insert(end_n, m_last);
    }

    // Verify linear O(T) space growth (R02 had 29,693,293 B at 400 turns; R03 is < 100 KB at 400, < 200 KB at 1000!)
    assert!(
        idx_sizes[&400] < 100_000,
        "400-turn claude.idx must be < 100 KB (was 29.69 MB in R02), got {} B",
        idx_sizes[&400]
    );
    assert!(
        idx_sizes[&1000] < 200_000,
        "1000-turn claude.idx must be < 200 KB, got {} B",
        idx_sizes[&1000]
    );
    let growth_100_to_200 = idx_sizes[&200] - idx_sizes[&100];
    let growth_900_to_1000 = idx_sizes[&1000] - idx_sizes[&900];
    // Per-100-turn delta at turns 901..1000 must match turns 101..200 within a few hundred bytes (zero quadratic growth!)
    assert!(
        growth_900_to_1000 <= growth_100_to_200 + 512,
        "index growth per 100 turns must remain O(1) constant: 101..200={} B vs 901..1000={} B",
        growth_100_to_200,
        growth_900_to_1000
    );
    for &checkpoint in &[100_usize, 200, 400, 1000] {
        let m = last_turn_metrics[&checkpoint];
        assert!(!m.rebuilt, "unexpected rebuild at turn {checkpoint}");
        assert_eq!(m.jsonl_lines_parsed, 0);
        assert!(
            m.bytes_read < 1_024,
            "turn {checkpoint} bytes_read must remain O(1) < 1 KiB, got {} B",
            m.bytes_read
        );
        assert!(
            m.bytes_written < 1_024,
            "turn {checkpoint} bytes_written must remain O(1) < 1 KiB, got {} B",
            m.bytes_written
        );
    }

    // Cold-start Store sync & replay verification at 1,000 turns:
    let mut store = Store::open(&db).unwrap();
    let st_1000 = sync_live_source(&mut store, &source).unwrap();
    assert_eq!(st_1000.events_inserted, 1_000);
    let range = TimeRange {
        from_ms: 1_797_777_777_000,
        to_ms: 1_797_777_777_001,
    };
    let (tot_1000, _, reqs_1000) = store
        .event_usage_totals(range, UsageFilter::default())
        .unwrap();
    assert_eq!((reqs_1000, tot_1000.total()), (1_000, 20_000));

    // Historical replay of turn 500 (`u500`, K=5000) must add 0 bytes to `claude.idx` and 0 tokens to Store!
    let idx_before_replay = std::fs::metadata(source.index_path()).unwrap().len();
    assert!(capture_opts(
        dir,
        "claude",
        r#"{"type":"result","session_id":"s","uuid":"u500","usage":{"input_tokens":10,"output_tokens":10},"modelUsage":{"demo":{"inputTokens":5000,"outputTokens":5000}}}"#,
        "replay-u500",
        Opts {
            at_ms: "1797777777000",
            ..Default::default()
        },
    ));
    let idx_after_replay = std::fs::metadata(source.index_path()).unwrap().len();
    assert_eq!(
        idx_after_replay, idx_before_replay,
        "historical replay must add 0 bytes to claude.idx"
    );
    sync_live_source(&mut store, &source).unwrap();
    let (tot_rep, _, reqs_rep) = store
        .event_usage_totals(range, UsageFilter::default())
        .unwrap();
    assert_eq!((reqs_rep, tot_rep.total()), (1_000, 20_000));

    // Crash recovery at 1,000 turns (corrupted idx + partial half-JSON tail -> turn 1001 rebuilds compactly, turn 1002 is O(1)):
    std::fs::write(source.index_path(), b"BROKEN_IDX").unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(dir.join("remote-usage/claude.jsonl"))
        .unwrap()
        .write_all(br#"{"crashed_half_line":"#)
        .unwrap();
    assert!(capture_opts(
        dir,
        "claude",
        r#"{"type":"result","session_id":"s","uuid":"u1001","usage":{"input_tokens":10,"output_tokens":10},"modelUsage":{"demo":{"inputTokens":10010,"outputTokens":10010}}}"#,
        "recover-1001",
        Opts {
            at_ms: "1797777777000",
            ..Default::default()
        },
    ));
    let idx_rebuilt_len = std::fs::metadata(source.index_path()).unwrap().len();
    assert!(idx_rebuilt_len < 200_000);
    assert_eq!(
        &std::fs::read(source.index_path()).unwrap()[0..8],
        b"TCRI0003"
    );
    assert!(capture_opts(
        dir,
        "claude",
        r#"{"type":"result","session_id":"s","uuid":"u1002","usage":{"input_tokens":10,"output_tokens":10},"modelUsage":{"demo":{"inputTokens":10020,"outputTokens":10020}}}"#,
        "steady-1002",
        Opts {
            at_ms: "1797777777000",
            ..Default::default()
        },
    ));
    sync_live_source(&mut store, &source).unwrap();
    let (tot_1002, _, reqs_1002) = store
        .event_usage_totals(range, UsageFilter::default())
        .unwrap();
    assert_eq!((reqs_1002, tot_1002.total()), (1_002, 20_040));

    // 2. Legacy `TCRI0002` index automatic upgrade verification:
    let upg_tmp = tempfile::tempdir().unwrap();
    let upg_dir = upg_tmp.path();
    let upg_db = upg_dir.join("tokencup.db");
    let upg_src = RemoteSource::new(&upg_db, Harness::Claude);
    for n in 1..=3_u64 {
        let k = 10 * n;
        assert!(capture_opts(
            upg_dir,
            "claude",
            &format!(
                r#"{{"type":"result","session_id":"leg","uuid":"lu{n}","usage":{{"input_tokens":10,"output_tokens":10}},"modelUsage":{{"demo":{{"inputTokens":{k},"outputTokens":{k}}}}}}}"#
            ),
            &format!("leg-{n}"),
            Opts {
                at_ms: "1797777777000",
                ..Default::default()
            },
        ));
    }
    // Overwrite `claude.idx` with a synthetic legacy `TCRI0002` binary file (64B header + 4096*8B bucket table)
    let mut legacy_idx = vec![0u8; 64 + 4096 * 8];
    legacy_idx[0..8].copy_from_slice(b"TCRI0002");
    let jlen = std::fs::metadata(upg_dir.join("remote-usage/claude.jsonl"))
        .unwrap()
        .len();
    legacy_idx[8..16].copy_from_slice(&jlen.to_le_bytes());
    legacy_idx[24..28].copy_from_slice(&4096u32.to_le_bytes());
    std::fs::write(upg_src.index_path(), &legacy_idx).unwrap();

    // Run Turn 4 (`K = 40`): must auto-upgrade `TCRI0002` -> `TCRI0003` and emit delta (10, 10), NOT (40, 40)!
    assert!(capture_opts(
        upg_dir,
        "claude",
        r#"{"type":"result","session_id":"leg","uuid":"lu4","usage":{"input_tokens":10,"output_tokens":10},"modelUsage":{"demo":{"inputTokens":40,"outputTokens":40}}}"#,
        "leg-4",
        Opts {
            at_ms: "1797777777000",
            ..Default::default()
        },
    ));
    assert_eq!(
        &std::fs::read(upg_src.index_path()).unwrap()[0..8],
        b"TCRI0003",
        "legacy TCRI0002 index must automatically upgrade to TCRI0003"
    );
    let mut upg_store = Store::open(&upg_db).unwrap();
    sync_live_source(&mut upg_store, &upg_src).unwrap();
    let (upg_tot, _, upg_reqs) = upg_store
        .event_usage_totals(range, UsageFilter::default())
        .unwrap();
    assert_eq!((upg_reqs, upg_tot.total()), (4, 80));
}

#[test]
fn r04_issue1_sync_live_source_small_and_large_batch_boundaries_task_groups_retract_restart_and_rollback(
) {
    use std::path::PathBuf;
    use std::sync::Arc;
    use tokencup_collector::remote::{ClaudeTurnInput, Receipt};
    use tokencup_model::{
        EventAgentAttribution, FileCursor, ModelResult, Pricer, RequestCapture, SessionKind,
        SessionLineage, SpawnClaim, SyncStats,
    };
    use tokencup_store::{sync_usage_source, StoreError, SyncStorage};

    struct R04Pricer;
    impl Pricer for R04Pricer {
        fn cost_usd(&self, _: Harness, m: &str, t: &TokenCounts) -> Option<f64> {
            (m != "unknown").then(|| {
                (t.input as f64 * 2.0
                    + t.cache_read as f64 * 0.2
                    + t.cache_write as f64 * 2.5
                    + t.output as f64 * 8.0)
                    / 1e6
            })
        }
        fn cache_savings_usd(&self, _: Harness, m: &str, t: &TokenCounts) -> Option<f64> {
            (m != "unknown").then(|| (t.cache_read as f64 * 1.8) / 1e6)
        }
    }

    enum Op {
        Session(SessionMeta),
        Lineage(String, SessionLineage),
        SpawnClaims(String, Vec<SpawnClaim>),
        EventAgents(String, Vec<EventAgentAttribution>),
        Turns(String, Option<(u64, u64)>),
        Events(Vec<UsageEvent>),
        Cursor(FileCursor),
    }

    struct ScriptedSource {
        harness: Harness,
        cursor_key: String,
        target_offset: u64,
        ops: Vec<Op>,
    }

    impl UsageSource for ScriptedSource {
        fn harness(&self) -> Harness {
            self.harness
        }
        fn watch_roots(&self) -> Vec<PathBuf> {
            vec![]
        }
        fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
            let mut stats = SyncStats {
                files_scanned: 1,
                ..Default::default()
            };
            if let Ok(Some(cur)) = sink.get_cursor(&self.cursor_key) {
                if cur.byte_offset >= self.target_offset {
                    return stats;
                }
            }
            stats.files_changed = 1;
            for op in &self.ops {
                let res: ModelResult<()> = match op {
                    Op::Session(meta) => {
                        stats.sessions_upserted += 1;
                        sink.upsert_session(meta.clone())
                    }
                    Op::Lineage(sid, lin) => {
                        sink.record_session_lineage(self.harness, sid, lin.clone())
                    }
                    Op::SpawnClaims(parent, claims) => {
                        sink.record_spawn_claims(self.harness, parent, claims.clone())
                    }
                    Op::EventAgents(sid, attrs) => {
                        sink.record_event_agents(self.harness, sid, attrs.clone())
                    }
                    Op::Turns(sid, totals) => sink.record_turns(self.harness, sid, *totals),
                    Op::Events(evs) => sink.insert_events(evs.clone()).map(|n| {
                        stats.events_inserted += n;
                    }),
                    Op::Cursor(c) => sink.set_cursor(c.clone()),
                };
                if let Err(e) = res {
                    stats.errors.push(e.to_string());
                    return stats;
                }
            }
            stats
        }
    }

    let counts = TokenCounts {
        input: 10,
        cache_read: 5,
        output: 7,
        reasoning: 3,
        ..Default::default()
    };
    let single_cost = (10.0 * 2.0 + 5.0 * 0.2 + 7.0 * 8.0) / 1e6;
    let base_ts = 1_797_800_000_000_i64;

    let make_native_event = |harness: Harness,
                             sid: &str,
                             id: String,
                             model: &str,
                             ts_ms: i64,
                             effort: Option<&str>,
                             latency_ms: Option<i64>| UsageEvent {
        id,
        session_id: sid.to_owned(),
        harness,
        model: model.to_owned(),
        ts_ms,
        tokens: counts,
        cwd: Some("/workspace/r04-proj".into()),
        project_id: None,
        git_branch: Some("main".into()),
        cost_usd: None,
        latency_ms,
        ttft_ms: latency_ms.map(|l| l / 3),
        timing_estimated: false,
        tool_calls: 1,
        tool_names: vec!["bash".into()],
        is_error: false,
        capture: RequestCapture {
            observed: true,
            error_kind: None,
            effort: effort.map(str::to_owned),
        },
        is_subagent: false,
    };

    // 1. Exact boundary matrix across 1, 255 (< 256 -> apply_sync_batch), 256, 257 (>= 256 -> write_event_chunk)
    //    in BOTH orders (Native -> Remote and Remote -> Native), verifying full + partial coverage, rating migration,
    //    session cleanup, events, costs, and daily_rollups == event_usage_totals!
    for &n_rows in &[1_usize, 255, 256, 257] {
        for &native_first in &[true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let db = dir.join("boundary.db");
            let mut store = Store::open(&db).unwrap();
            store.set_pricer(Arc::new(R04Pricer));

            let sid_full = format!("b-{n_rows}-full-{}", if native_first { "nr" } else { "rn" });
            let sid_part = format!("b-{n_rows}-part-{}", if native_first { "nr" } else { "rn" });
            let extra_remote = 3_usize;

            let mut nat_events_full = Vec::with_capacity(n_rows);
            let mut nat_events_part = Vec::with_capacity(n_rows);
            for i in 0..n_rows {
                let t_i = base_ts + (i as i64) * 5_000;
                nat_events_full.push(make_native_event(
                    Harness::Codex,
                    &sid_full,
                    format!("codex:{sid_full}:req-{i}"),
                    "gpt-5",
                    t_i,
                    Some("high"),
                    Some(450),
                ));
                nat_events_part.push(make_native_event(
                    Harness::Codex,
                    &sid_part,
                    format!("codex:{sid_part}:req-{i}"),
                    "gpt-5",
                    t_i + 1_000,
                    Some("medium"),
                    Some(300),
                ));
            }

            let nat_src_full = ScriptedSource {
                harness: Harness::Codex,
                cursor_key: format!("codex:/virtual/{sid_full}.jsonl"),
                target_offset: n_rows as u64,
                ops: vec![
                    Op::Session(SessionMeta {
                        harness: Harness::Codex,
                        session_id: sid_full.clone(),
                        cwd: Some("/workspace/r04-proj".into()),
                        project_id: None,
                        git_branch: Some("main".into()),
                        title: Some(format!("Native Full {n_rows}")),
                        started_ms: base_ts,
                        last_active_ms: base_ts + (n_rows as i64) * 5_000,
                        source_path: None,
                    }),
                    Op::Events(nat_events_full),
                    Op::Cursor(FileCursor {
                        key: format!("codex:/virtual/{sid_full}.jsonl"),
                        byte_offset: n_rows as u64,
                        mtime_ms: base_ts,
                        tail_fingerprint: 11,
                        parser_state: None,
                    }),
                ],
            };
            let nat_src_part = ScriptedSource {
                harness: Harness::Codex,
                cursor_key: format!("codex:/virtual/{sid_part}.jsonl"),
                target_offset: n_rows as u64,
                ops: vec![
                    Op::Session(SessionMeta {
                        harness: Harness::Codex,
                        session_id: sid_part.clone(),
                        cwd: Some("/workspace/r04-proj".into()),
                        project_id: None,
                        git_branch: Some("main".into()),
                        title: Some(format!("Native Part {n_rows}")),
                        started_ms: base_ts,
                        last_active_ms: base_ts + (n_rows as i64) * 5_000,
                        source_path: None,
                    }),
                    Op::Events(nat_events_part),
                    Op::Cursor(FileCursor {
                        key: format!("codex:/virtual/{sid_part}.jsonl"),
                        byte_offset: n_rows as u64,
                        mtime_ms: base_ts,
                        tail_fingerprint: 22,
                        parser_state: None,
                    }),
                ],
            };

            let remote_src = RemoteSource::new(&db, Harness::Codex);
            let append_remote_all = || {
                for i in 0..n_rows {
                    let t_i = base_ts + (i as i64) * 5_000 + 200;
                    remote_src
                        .append(&Receipt {
                            session: sid_full.clone(),
                            request: format!("req-{i}"),
                            model: "gpt-5".into(),
                            at_ms: t_i,
                            tokens: counts,
                            caller: None,
                            failed: false,
                        })
                        .unwrap();
                }
                for i in 0..(n_rows + extra_remote) {
                    let t_i = base_ts + (i as i64) * 5_000 + 1_200;
                    remote_src
                        .append(&Receipt {
                            session: sid_part.clone(),
                            request: format!("req-{i}"),
                            model: "gpt-5".into(),
                            at_ms: t_i,
                            tokens: counts,
                            caller: None,
                            failed: false,
                        })
                        .unwrap();
                }
            };

            if native_first {
                assert_eq!(
                    sync_live_source(&mut store, &nat_src_full)
                        .unwrap()
                        .events_inserted,
                    n_rows
                );
                assert_eq!(
                    sync_live_source(&mut store, &nat_src_part)
                        .unwrap()
                        .events_inserted,
                    n_rows
                );
                // Sync sid_full remote in its own exact n_rows pass so n_rows=1/255 hits apply_sync_batch!
                for i in 0..n_rows {
                    let t_i = base_ts + (i as i64) * 5_000 + 200;
                    remote_src
                        .append(&Receipt {
                            session: sid_full.clone(),
                            request: format!("req-{i}"),
                            model: "gpt-5".into(),
                            at_ms: t_i,
                            tokens: counts,
                            caller: None,
                            failed: false,
                        })
                        .unwrap();
                }
                let rem_full_st = sync_live_source(&mut store, &remote_src).unwrap();
                assert_eq!(
                    rem_full_st.events_inserted, 0,
                    "boundary n_rows={n_rows} native_first: all {n_rows} remote events must be suppressed via live sync"
                );
                for i in 0..(n_rows + extra_remote) {
                    let t_i = base_ts + (i as i64) * 5_000 + 1_200;
                    remote_src
                        .append(&Receipt {
                            session: sid_part.clone(),
                            request: format!("req-{i}"),
                            model: "gpt-5".into(),
                            at_ms: t_i,
                            tokens: counts,
                            caller: None,
                            failed: false,
                        })
                        .unwrap();
                }
                let rem_part_st = sync_live_source(&mut store, &remote_src).unwrap();
                assert_eq!(
                    rem_part_st.events_inserted, extra_remote,
                    "boundary n_rows={n_rows} native_first: only {extra_remote} uncovered remote events must insert"
                );
            } else {
                append_remote_all();
                // Actually test exact n_rows in remote-first too by syncing remote first, rating remote:sid_full, then syncing native!
                let rem_st = sync_live_source(&mut store, &remote_src).unwrap();
                assert_eq!(rem_st.events_inserted, 2 * n_rows + extra_remote);
                store
                    .set_session_rating(Harness::Codex, &format!("remote:{sid_full}"), Some(1))
                    .unwrap();
                assert_eq!(
                    sync_live_source(&mut store, &nat_src_full)
                        .unwrap()
                        .events_inserted,
                    n_rows
                );
                assert_eq!(
                    sync_live_source(&mut store, &nat_src_part)
                        .unwrap()
                        .events_inserted,
                    n_rows
                );
            }

            // Verify fully covered remote session is completely removed (and rating migrated when remote-first)
            assert!(
                store
                    .get_session(Harness::Codex, &format!("remote:{sid_full}"))
                    .unwrap()
                    .is_none(),
                "n_rows={n_rows} native_first={native_first}: fully covered remote session must be cleaned up"
            );
            // Verify partially covered remote session still exists with exact `extra_remote` uncovered rows
            assert!(
                store
                    .get_session(Harness::Codex, &format!("remote:{sid_part}"))
                    .unwrap()
                    .is_some(),
                "n_rows={n_rows} native_first={native_first}: partially covered remote session must remain"
            );

            let full_rows = store
                .sessions_filtered(
                    &SessionQuery {
                        harness: Some(Harness::Codex),
                        session_id: Some(sid_full.clone()),
                        limit: 5,
                        ..Default::default()
                    },
                    None,
                    &[],
                    i64::MIN,
                    UsageFilter::default(),
                )
                .unwrap();
            assert_eq!(full_rows.len(), 1);
            assert_eq!(full_rows[0].requests, n_rows as u64);
            assert_eq!(full_rows[0].efforts, vec!["high".to_string()]);
            if !native_first {
                assert_eq!(full_rows[0].rating, Some(1));
            }

            let expected_total_reqs = (2 * n_rows + extra_remote) as u64;
            let range_all = TimeRange {
                from_ms: base_ts - 10_000,
                to_ms: base_ts + ((n_rows + extra_remote + 5) as i64) * 5_000,
            };
            let (ev_tok, ev_cost, ev_reqs) = store
                .event_usage_totals(range_all, UsageFilter::default())
                .unwrap();
            let (ro_tok, ro_cost, ro_reqs) = store
                .rollup_usage_totals("2000-01-01", "2100-01-01", UsageFilter::default())
                .unwrap();
            assert_eq!(ev_reqs, expected_total_reqs);
            assert_eq!(ev_tok.total(), expected_total_reqs * 22);
            assert_eq!((ev_reqs, ev_tok), (ro_reqs, ro_tok));
            assert!((ev_cost - (expected_total_reqs as f64) * single_cost).abs() < 1e-9);
            assert!((ev_cost - ro_cost).abs() < 1e-9);

            // Idempotent re-sync must insert 0
            assert_eq!(
                sync_live_source(&mut store, &nat_src_full)
                    .unwrap()
                    .events_inserted,
                0
            );
            assert_eq!(
                sync_live_source(&mut store, &remote_src)
                    .unwrap()
                    .events_inserted,
                0
            );
        }
    }

    // 2. Intra-flush (single `apply_sync_batch` containing BOTH native and remote events in both orders)
    //    AND cross-batch within a single `sync_live_source` pass (flush 1 at >= 256 pending events, flush 2 < 256 tail)
    {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("intra_and_cross.db");
        let mut store = Store::open(&db).unwrap();
        store.set_pricer(Arc::new(R04Pricer));

        let nat_a = make_native_event(
            Harness::Codex,
            "intra-nr",
            "codex:intra-nr:r1".into(),
            "gpt-5",
            base_ts,
            Some("high"),
            None,
        );
        let mut rem_a = nat_a.clone();
        rem_a.id = "remote/codex/intra-nr/r1".into();
        rem_a.session_id = "remote:intra-nr".into();
        rem_a.cwd = None;
        rem_a.capture = Default::default();

        let nat_b = make_native_event(
            Harness::Codex,
            "intra-rn",
            "codex:intra-rn:r1".into(),
            "gpt-5",
            base_ts + 1_000,
            Some("low"),
            None,
        );
        let mut rem_b = nat_b.clone();
        rem_b.id = "remote/codex/intra-rn/r1".into();
        rem_b.session_id = "remote:intra-rn".into();
        rem_b.cwd = None;
        rem_b.capture = Default::default();

        // Single flush (< 256 total events) containing Native->Remote AND Remote->Native in one apply_sync_batch!
        let intra_src = ScriptedSource {
            harness: Harness::Codex,
            cursor_key: "codex:/virtual/intra.jsonl".into(),
            target_offset: 100,
            ops: vec![
                Op::Session(SessionMeta {
                    harness: Harness::Codex,
                    session_id: "intra-nr".into(),
                    cwd: Some("/workspace/r04-proj".into()),
                    project_id: None,
                    git_branch: Some("main".into()),
                    title: Some("Intra NR".into()),
                    started_ms: base_ts,
                    last_active_ms: base_ts,
                    source_path: None,
                }),
                Op::Session(SessionMeta {
                    harness: Harness::Codex,
                    session_id: "remote:intra-nr".into(),
                    cwd: None,
                    project_id: None,
                    git_branch: None,
                    title: Some("Remote Intra NR".into()),
                    started_ms: base_ts,
                    last_active_ms: base_ts,
                    source_path: None,
                }),
                Op::Events(vec![nat_a]),
                Op::Events(vec![rem_a]),
                Op::Session(SessionMeta {
                    harness: Harness::Codex,
                    session_id: "remote:intra-rn".into(),
                    cwd: None,
                    project_id: None,
                    git_branch: None,
                    title: Some("Remote Intra RN".into()),
                    started_ms: base_ts + 1_000,
                    last_active_ms: base_ts + 1_000,
                    source_path: None,
                }),
                Op::Events(vec![rem_b]),
                Op::Session(SessionMeta {
                    harness: Harness::Codex,
                    session_id: "intra-rn".into(),
                    cwd: Some("/workspace/r04-proj".into()),
                    project_id: None,
                    git_branch: Some("main".into()),
                    title: Some("Intra RN".into()),
                    started_ms: base_ts + 1_000,
                    last_active_ms: base_ts + 1_000,
                    source_path: None,
                }),
                Op::Events(vec![nat_b]),
                Op::Cursor(FileCursor {
                    key: "codex:/virtual/intra.jsonl".into(),
                    byte_offset: 100,
                    mtime_ms: base_ts,
                    tail_fingerprint: 33,
                    parser_state: None,
                }),
            ],
        };
        let st_intra = sync_live_source(&mut store, &intra_src).unwrap();
        assert_eq!(
            st_intra.events_inserted, 2,
            "intra-flush NR and RN must each insert net 1 event (total 2)"
        );
        assert!(store
            .get_session(Harness::Codex, "remote:intra-nr")
            .unwrap()
            .is_none());
        assert!(store
            .get_session(Harness::Codex, "remote:intra-rn")
            .unwrap()
            .is_none());

        // Cross-batch inside ONE sync_live_source call: 200 remote events + 100 remote events triggers
        // SourceSink flush #1 at 300 pending events (< 256 per insert_events call -> apply_sync_batch!),
        // followed by 300 native events in flush #2 (< 256 per insert_events call -> apply_sync_batch!).
        let rem_200: Vec<UsageEvent> = (0..200)
            .map(|i| {
                let mut e = make_native_event(
                    Harness::Codex,
                    "remote:cross-2batch",
                    format!("remote/codex/cross-2batch/t-{i}"),
                    "gpt-5",
                    base_ts + 10_000 + (i as i64) * 100,
                    None,
                    None,
                );
                e.cwd = None;
                e.capture = Default::default();
                e
            })
            .collect();
        let rem_100: Vec<UsageEvent> = (200..300)
            .map(|i| {
                let mut e = make_native_event(
                    Harness::Codex,
                    "remote:cross-2batch",
                    format!("remote/codex/cross-2batch/t-{i}"),
                    "gpt-5",
                    base_ts + 10_000 + (i as i64) * 100,
                    None,
                    None,
                );
                e.cwd = None;
                e.capture = Default::default();
                e
            })
            .collect();
        let nat_150_a: Vec<UsageEvent> = (0..150)
            .map(|i| {
                make_native_event(
                    Harness::Codex,
                    "cross-2batch",
                    format!("codex:cross-2batch:t-{i}"),
                    "gpt-5",
                    base_ts + 10_000 + (i as i64) * 100,
                    Some("high"),
                    None,
                )
            })
            .collect();
        let nat_150_b: Vec<UsageEvent> = (150..300)
            .map(|i| {
                make_native_event(
                    Harness::Codex,
                    "cross-2batch",
                    format!("codex:cross-2batch:t-{i}"),
                    "gpt-5",
                    base_ts + 10_000 + (i as i64) * 100,
                    Some("high"),
                    None,
                )
            })
            .collect();
        let cross_src = ScriptedSource {
            harness: Harness::Codex,
            cursor_key: "codex:/virtual/cross.jsonl".into(),
            target_offset: 300,
            ops: vec![
                Op::Session(SessionMeta {
                    harness: Harness::Codex,
                    session_id: "remote:cross-2batch".into(),
                    cwd: None,
                    project_id: None,
                    git_branch: None,
                    title: Some("Remote Cross".into()),
                    started_ms: base_ts + 10_000,
                    last_active_ms: base_ts + 50_000,
                    source_path: None,
                }),
                Op::Events(rem_200),
                Op::Events(rem_100), // pending_events reaches 300 >= 256 -> flushes apply_sync_batch #1!
                Op::Session(SessionMeta {
                    harness: Harness::Codex,
                    session_id: "cross-2batch".into(),
                    cwd: Some("/workspace/r04-proj".into()),
                    project_id: None,
                    git_branch: Some("main".into()),
                    title: Some("Native Cross".into()),
                    started_ms: base_ts + 10_000,
                    last_active_ms: base_ts + 50_000,
                    source_path: None,
                }),
                Op::Events(nat_150_a),
                Op::Events(nat_150_b), // flushes apply_sync_batch #2!
                Op::Cursor(FileCursor {
                    key: "codex:/virtual/cross.jsonl".into(),
                    byte_offset: 300,
                    mtime_ms: base_ts,
                    tail_fingerprint: 44,
                    parser_state: None,
                }),
            ],
        };
        sync_live_source(&mut store, &cross_src).unwrap();
        assert!(store
            .get_session(Harness::Codex, "remote:cross-2batch")
            .unwrap()
            .is_none());
        let (ev_tok, ev_cost, ev_reqs) = store
            .event_usage_totals(
                TimeRange {
                    from_ms: 0,
                    to_ms: i64::MAX / 2,
                },
                UsageFilter::default(),
            )
            .unwrap();
        let (ro_tok, ro_cost, ro_reqs) = store
            .rollup_usage_totals("2000-01-01", "2100-01-01", UsageFilter::default())
            .unwrap();
        assert_eq!((ev_reqs, ev_tok.total()), (302, 302 * 22));
        assert_eq!((ev_reqs, ev_tok), (ro_reqs, ro_tok));
        assert!((ev_cost - ro_cost).abs() < 1e-9);
    }

    // 3. Claude out-of-order model recomputation & zero-token retraction via `< 256` `apply_sync_batch`
    {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("retract_small_batch.db");
        let mut store = Store::open(&db).unwrap();
        store.set_pricer(Arc::new(R04Pricer));
        let claude_rem = RemoteSource::new(&db, Harness::Claude);

        // Turn 2 arrives FIRST with cumulative opus=30 in / 15 out (2 models: opus + haiku=10 in / 5 out)
        let mut m_t2 = std::collections::BTreeMap::new();
        m_t2.insert(
            "claude-opus-4-6".to_string(),
            TokenCounts {
                input: 30,
                output: 15,
                ..Default::default()
            },
        );
        m_t2.insert(
            "claude-haiku-4-5".to_string(),
            TokenCounts {
                input: 10,
                output: 5,
                ..Default::default()
            },
        );
        claude_rem
            .record_claude_turn(&ClaudeTurnInput {
                session: "ooo-retract",
                turn_id: "u2",
                has_explicit_id: true,
                at_ms: base_ts + 2_000,
                caller: None,
                failed: false,
                reset_epoch: false,
                fallback_model: None,
                main_tokens: TokenCounts {
                    input: 20,
                    output: 10,
                    ..Default::default()
                },
                cum_models: m_t2,
            })
            .unwrap();
        // Sync `< 256` events (2 rows -> `apply_sync_batch`!)
        assert_eq!(
            sync_live_source(&mut store, &claude_rem)
                .unwrap()
                .events_inserted,
            2
        );

        // Now Turn 1 arrives LATE with cumulative opus=10 in / 5 out AND haiku=10 in / 5 out!
        // Recomputing the session ledger means Turn 2's haiku delta becomes ZERO (10 - 10 = 0),
        // emitting a zero-token retraction for `u2._claude-haiku-4-5` AND updating `u2._claude-opus-4-6` to (20, 10)!
        let mut m_t1 = std::collections::BTreeMap::new();
        m_t1.insert(
            "claude-opus-4-6".to_string(),
            TokenCounts {
                input: 10,
                output: 5,
                ..Default::default()
            },
        );
        m_t1.insert(
            "claude-haiku-4-5".to_string(),
            TokenCounts {
                input: 10,
                output: 5,
                ..Default::default()
            },
        );
        claude_rem
            .record_claude_turn(&ClaudeTurnInput {
                session: "ooo-retract",
                turn_id: "u1",
                has_explicit_id: true,
                at_ms: base_ts + 1_000,
                caller: None,
                failed: false,
                reset_epoch: false,
                fallback_model: None,
                main_tokens: TokenCounts {
                    input: 20,
                    output: 10,
                    ..Default::default()
                },
                cum_models: m_t1,
            })
            .unwrap();
        // Sync `< 256` events through `apply_sync_batch`!
        sync_live_source(&mut store, &claude_rem).unwrap();

        let (ev_tok, ev_cost, ev_reqs) = store
            .event_usage_totals(
                TimeRange {
                    from_ms: 0,
                    to_ms: i64::MAX / 2,
                },
                UsageFilter::default(),
            )
            .unwrap();
        let (ro_tok, ro_cost, ro_reqs) = store
            .rollup_usage_totals("2000-01-01", "2100-01-01", UsageFilter::default())
            .unwrap();
        // Surviving events: u1.opus(10,5), u1.haiku(10,5), u2.opus(20,10); u2.haiku was retracted! Total = 3 requests, 40 in + 20 out = 60 tokens!
        assert_eq!(
            (ev_reqs, ev_tok.input, ev_tok.output),
            (3, 40, 20),
            "apply_sync_batch must retract zero-token u2.haiku and update u2.opus without double counting"
        );
        assert_eq!((ev_reqs, ev_tok), (ro_reqs, ro_tok));
        assert!((ev_cost - ro_cost).abs() < 1e-9);
    }

    // 4. Task groups (parent/child SessionLineage, SpawnClaim, EventAgentAttribution, effort),
    //    `sync_usage_source` parser-version timing replay, DB close/reopen restart, and failure rollback!
    {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let db = dir.join("task_groups_restart_rollback.db");
        let mut store = Store::open(&db).unwrap();
        store.set_pricer(Arc::new(R04Pricer));

        // 4a. Sync remote receipts FIRST (< 256 -> apply_sync_batch), including one `auto_seq = true`
        //     and one explicit ID, then CLOSE Store and REOPEN from disk to verify restart persistence!
        let rem_codex = RemoteSource::new(&db, Harness::Codex);
        rem_codex
            .append(&Receipt {
                session: "parent-task".into(),
                request: "p-req-1".into(),
                model: "gpt-5".into(),
                at_ms: base_ts + 100,
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
        rem_codex
            .append_with_auto(
                &Receipt {
                    session: "child-task".into(),
                    request: "auto-run:1".into(),
                    model: "gpt-5".into(),
                    at_ms: base_ts + 600,
                    tokens: counts,
                    caller: Some("codex".into()),
                    failed: false,
                },
                true,
            )
            .unwrap();
        assert_eq!(
            sync_live_source(&mut store, &rem_codex)
                .unwrap()
                .events_inserted,
            2
        );
        drop(store);

        // Reopen Store from disk (simulating full process restart!)
        let mut store = Store::open(&db).unwrap();
        store.set_pricer(Arc::new(R04Pricer));

        // 4b. Test atomic transaction & cursor rollback when a write fails mid-batch!
        struct FailOnSecondWrite<'a> {
            inner: &'a mut Store,
            writes: usize,
        }
        impl SyncStorage for FailOnSecondWrite<'_> {
            fn reader(&self) -> &Store {
                self.inner
            }
            fn write<T, E: From<StoreError>>(
                &mut self,
                operation: impl FnOnce(&mut Store) -> Result<T, E>,
            ) -> Result<T, E> {
                self.writes += 1;
                if self.writes == 2 {
                    return Err(E::from(StoreError::WriterUnavailable));
                }
                operation(self.inner)
            }
        }

        // Also test SQLite transaction rollback inside `apply_sync_batch` itself using an out-of-range timestamp
        // (`i64::MAX`) paired with a valid session + valid event + cursor: the entire `Immediate` tx must roll back!
        let bad_tx_src = ScriptedSource {
            harness: Harness::Codex,
            cursor_key: "codex:/virtual/bad_tx.jsonl".into(),
            target_offset: 50,
            ops: vec![
                Op::Session(SessionMeta {
                    harness: Harness::Codex,
                    session_id: "must-rollback-session".into(),
                    cwd: Some("/workspace/r04-proj".into()),
                    project_id: None,
                    git_branch: Some("main".into()),
                    title: Some("Should Rollback".into()),
                    started_ms: base_ts,
                    last_active_ms: base_ts,
                    source_path: None,
                }),
                Op::Events(vec![
                    make_native_event(
                        Harness::Codex,
                        "must-rollback-session",
                        "codex:must-rollback-session:ok-1".into(),
                        "gpt-5",
                        base_ts,
                        Some("high"),
                        None,
                    ),
                    make_native_event(
                        Harness::Codex,
                        "must-rollback-session",
                        "codex:must-rollback-session:bad-ts".into(),
                        "gpt-5",
                        i64::MAX, // triggers StoreError::Timestamp mid-transaction!
                        Some("high"),
                        None,
                    ),
                ]),
                Op::Cursor(FileCursor {
                    key: "codex:/virtual/bad_tx.jsonl".into(),
                    byte_offset: 50,
                    mtime_ms: base_ts,
                    tail_fingerprint: 99,
                    parser_state: None,
                }),
            ],
        };
        let bad_st = sync_live_source(&mut store, &bad_tx_src).unwrap();
        assert!(
            !bad_st.errors.is_empty(),
            "invalid timestamp must surface error in SyncStats"
        );
        assert!(
            store
                .get_session(Harness::Codex, "must-rollback-session")
                .unwrap()
                .is_none(),
            "failed apply_sync_batch must atomically roll back session upsert"
        );
        assert!(
            store
                .get_cursor("codex:/virtual/bad_tx.jsonl")
                .unwrap()
                .is_none(),
            "failed apply_sync_batch must atomically roll back cursor advance"
        );

        let build_task_group_source = |latency: Option<i64>| ScriptedSource {
            harness: Harness::Codex,
            cursor_key: "codex:/virtual/task_group.jsonl".into(),
            target_offset: 120,
            ops: vec![
                Op::Session(SessionMeta {
                    harness: Harness::Codex,
                    session_id: "parent-task".into(),
                    cwd: Some("/workspace/r04-proj".into()),
                    project_id: None,
                    git_branch: Some("main".into()),
                    title: Some("Parent Task Group".into()),
                    started_ms: base_ts,
                    last_active_ms: base_ts + 2_000,
                    source_path: None,
                }),
                Op::Lineage(
                    "parent-task".into(),
                    SessionLineage {
                        parent_session_id: None,
                        parent_call_id: None,
                        agent_role: Some("orchestrator".into()),
                        agent_path: Some("root".into()),
                        session_kind: Some(SessionKind::Main),
                        effort: Some("high".into()),
                    },
                ),
                Op::SpawnClaims(
                    "parent-task".into(),
                    vec![SpawnClaim {
                        call_id: "call_sub_1".into(),
                        child_session_id: "child-task".into(),
                    }],
                ),
                Op::Turns("parent-task".into(), Some((1_200, 300))),
                Op::Events(vec![
                    make_native_event(
                        Harness::Codex,
                        "parent-task",
                        "codex:parent-task:p-req-1".into(),
                        "gpt-5",
                        base_ts,
                        Some("high"),
                        latency,
                    ),
                    make_native_event(
                        Harness::Codex,
                        "parent-task",
                        "codex:parent-task:p-req-sub".into(),
                        "gpt-5",
                        base_ts + 300,
                        Some("high"),
                        latency,
                    ),
                ]),
                Op::EventAgents(
                    "parent-task".into(),
                    vec![EventAgentAttribution {
                        event_id: "codex:parent-task:p-req-sub".into(),
                        agent_id: "inline-worker-1".into(),
                        parent_agent_id: None,
                        agent_role: Some("reviewer".into()),
                        agent_path: Some("root/reviewer".into()),
                    }],
                ),
                Op::Session(SessionMeta {
                    harness: Harness::Codex,
                    session_id: "child-task".into(),
                    cwd: Some("/workspace/r04-proj".into()),
                    project_id: None,
                    git_branch: Some("main".into()),
                    title: Some("Child Subagent Task".into()),
                    started_ms: base_ts + 500,
                    last_active_ms: base_ts + 1_500,
                    source_path: None,
                }),
                Op::Lineage(
                    "child-task".into(),
                    SessionLineage {
                        parent_session_id: Some("parent-task".into()),
                        parent_call_id: Some("call_sub_1".into()),
                        agent_role: Some("researcher".into()),
                        agent_path: Some("root/researcher".into()),
                        session_kind: Some(SessionKind::Subagent),
                        effort: Some("medium".into()),
                    },
                ),
                Op::Events(vec![make_native_event(
                    Harness::Codex,
                    "child-task",
                    "codex:child-task:c-explicit-uuid-1".into(),
                    "gpt-5",
                    base_ts + 500,
                    Some("medium"),
                    latency,
                )]),
                Op::Cursor(FileCursor {
                    key: "codex:/virtual/task_group.jsonl".into(),
                    byte_offset: 120,
                    mtime_ms: base_ts,
                    tail_fingerprint: 77,
                    parser_state: None,
                }),
            ],
        };

        let tg_src_v1 = build_task_group_source(None);
        {
            let mut failing = FailOnSecondWrite {
                inner: &mut store,
                writes: 0,
            };
            let err_st = sync_live_source(&mut failing, &tg_src_v1).unwrap();
            assert!(!err_st.errors.is_empty());
        }
        assert!(store
            .get_cursor("codex:/virtual/task_group.jsonl")
            .unwrap()
            .is_none());

        // Now run `sync_usage_source` v1 normally:
        // - `parent-task` native `p-req-1` deduplicates `remote:parent-task` (`p-req-1`)
        // - `child-task` native `c-explicit-uuid-1` deduplicates `remote:child-task` (`auto-run:1`, persisted `auto_seq = true` across restart!)
        let ok_st = sync_usage_source(&mut store, &tg_src_v1, 1).unwrap();
        assert_eq!(ok_st.events_inserted, 3);
        assert!(store
            .get_session(Harness::Codex, "remote:parent-task")
            .unwrap()
            .is_none());
        assert!(
            store
                .get_session(Harness::Codex, "remote:child-task")
                .unwrap()
                .is_none(),
            "persisted auto_seq across Store close/reopen must reconcile remote:child-task"
        );

        // Verify Task Group aggregation (`group_by_task: Some(true)`):
        // 1 grouped row (`parent-task`) aggregating parent (2 reqs) + verified child (`child-task`, 1 req) = 3 requests, 66 tokens!
        let grouped = store
            .sessions_filtered(
                &SessionQuery {
                    harness: Some(Harness::Codex),
                    group_by_task: Some(true),
                    limit: 10,
                    ..Default::default()
                },
                None,
                &[],
                i64::MIN,
                UsageFilter::default(),
            )
            .unwrap();
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].meta.session_id, "parent-task");
        assert_eq!(grouped[0].requests, 3);
        assert_eq!(grouped[0].tokens.total(), 3 * 22);
        assert_eq!(grouped[0].child_count, Some(1));
        assert!(grouped[0].efforts.contains(&"high".to_string()));
        assert!(grouped[0].efforts.contains(&"medium".to_string()));
        assert_eq!(
            grouped[0]
                .children
                .as_ref()
                .map(|c| c[0].meta.session_id.as_str()),
            Some("child-task"),
            "SpawnClaim + SessionLineage child must attach under parent task group"
        );
        assert!(
            grouped[0]
                .own
                .as_ref()
                .and_then(|o| o.agent_breakdown.as_ref())
                .is_some_and(|b| !b.is_empty()),
            "EventAgentAttribution on parent's own row must be preserved through apply_sync_batch"
        );
        assert!((grouped[0].cost_usd - 3.0 * single_cost).abs() < 1e-12);

        // Upgrade parser version 1 -> 2 (`sync_usage_source` timing replay) and verify zero duplicates & updated timings!
        let tg_src_v2 = build_task_group_source(Some(900));
        let rep_st = sync_usage_source(&mut store, &tg_src_v2, 2).unwrap();
        assert_eq!(rep_st.events_inserted, 0);
        let mut timing_count = 0usize;
        store
            .for_each_event_timing(
                TimeRange {
                    from_ms: 0,
                    to_ms: i64::MAX / 2,
                },
                UsageFilter::default(),
                |t| {
                    if t.latency_ms == Some(900) {
                        timing_count += 1;
                    }
                },
            )
            .unwrap();
        assert_eq!(
            timing_count, 3,
            "parser-version timing replay must update all 3 retained native events"
        );

        let (ev_tok, ev_cost, ev_reqs) = store
            .event_usage_totals(
                TimeRange {
                    from_ms: 0,
                    to_ms: i64::MAX / 2,
                },
                UsageFilter::default(),
            )
            .unwrap();
        let (ro_tok, ro_cost, ro_reqs) = store
            .rollup_usage_totals("2000-01-01", "2100-01-01", UsageFilter::default())
            .unwrap();
        assert_eq!((ev_reqs, ev_tok.total()), (3, 66));
        assert_eq!((ev_reqs, ev_tok), (ro_reqs, ro_tok));
        assert!((ev_cost - ro_cost).abs() < 1e-12);
    }
}

#[test]
fn r04_issue2_explicit_colon_digits_pure_digits_timestamps_composite_historical_and_cli() {
    use std::path::PathBuf;
    use std::sync::Arc;
    use tokencup_collector::remote::Receipt;
    use tokencup_model::{FileCursor, Pricer, SyncStats};

    struct R04Pricer;
    impl Pricer for R04Pricer {
        fn cost_usd(&self, _: Harness, m: &str, t: &TokenCounts) -> Option<f64> {
            (m != "unknown").then(|| {
                (t.input as f64 * 2.0 + t.cache_read as f64 * 0.2 + t.output as f64 * 8.0) / 1e6
            })
        }
        fn cache_savings_usd(&self, _: Harness, m: &str, t: &TokenCounts) -> Option<f64> {
            (m != "unknown").then(|| (t.cache_read as f64 * 1.8) / 1e6)
        }
    }

    struct VecNativeSource {
        harness: Harness,
        key: String,
        session: SessionMeta,
        events: Vec<UsageEvent>,
    }

    impl UsageSource for VecNativeSource {
        fn harness(&self) -> Harness {
            self.harness
        }
        fn watch_roots(&self) -> Vec<PathBuf> {
            vec![]
        }
        fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
            let mut stats = SyncStats {
                files_scanned: 1,
                ..Default::default()
            };
            if sink.get_cursor(&self.key).unwrap().is_some() {
                return stats;
            }
            stats.files_changed = 1;
            sink.upsert_session(self.session.clone()).unwrap();
            stats.sessions_upserted = 1;
            stats.events_inserted = sink.insert_events(self.events.clone()).unwrap();
            sink.set_cursor(FileCursor {
                key: self.key.clone(),
                byte_offset: self.events.len() as u64,
                mtime_ms: self.session.last_active_ms,
                tail_fingerprint: 1,
                parser_state: None,
            })
            .unwrap();
            stats
        }
    }

    let counts = TokenCounts {
        input: 10,
        cache_read: 5,
        output: 7,
        reasoning: 3,
        ..Default::default()
    };
    let single_cost = (10.0 * 2.0 + 5.0 * 0.2 + 7.0 * 8.0) / 1e6;
    let ts = 1_797_850_000_000_i64;

    let mk_nat = |harness: Harness, sid: &str, id: &str, model: &str, ts_ms: i64| UsageEvent {
        id: id.to_owned(),
        session_id: sid.to_owned(),
        harness,
        model: model.to_owned(),
        ts_ms,
        tokens: counts,
        cwd: Some("/workspace/r04-id".into()),
        project_id: None,
        git_branch: Some("main".into()),
        cost_usd: None,
        latency_ms: None,
        ttft_ms: None,
        timing_estimated: false,
        tool_calls: 0,
        tool_names: vec![],
        is_error: false,
        capture: Default::default(),
        is_subagent: false,
    };

    // 1. Exact R04 Section 1 & Section 3 Issue #2 reproducer:
    //    `codex:local-rc-1:room:123` + `Receipt.request = "room:456"`, 500ms apart, `gpt-5`,
    //    `(input=10, cache_read=5, output=7, reasoning=3)` -> MUST be 2 requests, 44 tokens!
    //    Tested in BOTH directions (Native -> Remote and Remote -> Native) and BOTH paths
    //    (`< 256` `sync_live_source` `apply_sync_batch` AND `store.insert_events` `write_event_chunk`)!
    for &native_first in &[true, false] {
        for &use_live_batch in &[true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let db = tmp.path().join("room_repro.db");
            let mut store = Store::open(&db).unwrap();
            store.set_pricer(Arc::new(R04Pricer));

            let nat_ev = mk_nat(
                Harness::Codex,
                "local-rc-1",
                "codex:local-rc-1:room:123",
                "gpt-5",
                ts,
            );
            let nat_src = VecNativeSource {
                harness: Harness::Codex,
                key: "codex:/virtual/local-rc-1.jsonl".into(),
                session: SessionMeta {
                    harness: Harness::Codex,
                    session_id: "local-rc-1".into(),
                    cwd: Some("/workspace/r04-id".into()),
                    project_id: None,
                    git_branch: Some("main".into()),
                    title: Some("Local RC 1".into()),
                    started_ms: ts,
                    last_active_ms: ts,
                    source_path: None,
                },
                events: vec![nat_ev.clone()],
            };
            let rem_src = RemoteSource::new(&db, Harness::Codex);
            rem_src
                .append(&Receipt {
                    session: "local-rc-1".into(),
                    request: "room:456".into(),
                    model: "gpt-5".into(),
                    at_ms: ts + 500,
                    tokens: counts,
                    caller: None,
                    failed: false,
                })
                .unwrap();

            if native_first {
                if use_live_batch {
                    assert_eq!(
                        sync_live_source(&mut store, &nat_src)
                            .unwrap()
                            .events_inserted,
                        1
                    );
                } else {
                    assert_eq!(store.insert_events(vec![nat_ev]).unwrap(), 1);
                }
                assert_eq!(
                    sync_live_source(&mut store, &rem_src)
                        .unwrap()
                        .events_inserted,
                    1,
                    "room:123 vs room:456 (500ms) must NOT be suppressed (native_first={native_first}, live={use_live_batch})"
                );
            } else {
                assert_eq!(
                    sync_live_source(&mut store, &rem_src)
                        .unwrap()
                        .events_inserted,
                    1
                );
                if use_live_batch {
                    assert_eq!(
                        sync_live_source(&mut store, &nat_src)
                            .unwrap()
                            .events_inserted,
                        1
                    );
                } else {
                    assert_eq!(store.insert_events(vec![nat_ev]).unwrap(), 1);
                }
            }

            let (tot, cost, reqs) = store
                .event_usage_totals(
                    TimeRange {
                        from_ms: ts - 1_000,
                        to_ms: ts + 5_000,
                    },
                    UsageFilter::default(),
                )
                .unwrap();
            let (ro_tot, ro_cost, ro_reqs) = store
                .rollup_usage_totals("2000-01-01", "2100-01-01", UsageFilter::default())
                .unwrap();
            assert_eq!(
                (
                    reqs,
                    tot.total(),
                    tot.input,
                    tot.cache_read,
                    tot.output,
                    tot.reasoning
                ),
                (2, 44, 20, 10, 14, 6),
                "codex:local-rc-1:room:123 + room:456 (500ms) MUST preserve 2 requests and 44 tokens!"
            );
            assert_eq!((reqs, tot), (ro_reqs, ro_tot));
            assert!((cost - 2.0 * single_cost).abs() < 1e-12);
            assert!((cost - ro_cost).abs() < 1e-12);
        }
    }

    // Also verify equal `:digits` explicit IDs (`room:123` == `room:123`) STILL deduplicate to 1 request, 22 tokens!
    {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("room_equal.db");
        let mut store = Store::open(&db).unwrap();
        store.set_pricer(Arc::new(R04Pricer));
        store
            .insert_events(vec![mk_nat(
                Harness::Codex,
                "local-rc-eq",
                "codex:local-rc-eq:room:123",
                "gpt-5",
                ts,
            )])
            .unwrap();
        let rem_src = RemoteSource::new(&db, Harness::Codex);
        rem_src
            .append(&Receipt {
                session: "local-rc-eq".into(),
                request: "room:123".into(),
                model: "gpt-5".into(),
                at_ms: ts + 3_600_000, // even +1h apart, matching explicit IDs deduplicate!
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
        assert_eq!(
            sync_live_source(&mut store, &rem_src)
                .unwrap()
                .events_inserted,
            0
        );
        let (tot, _, reqs) = store
            .event_usage_totals(
                TimeRange {
                    from_ms: 0,
                    to_ms: i64::MAX / 2,
                },
                UsageFilter::default(),
            )
            .unwrap();
        assert_eq!((reqs, tot.total()), (1, 22));
    }

    // 2. Pure digits (`123` vs `456` preserved across Codex, Claude, AND Antigravity; `123` vs `123` deduplicated),
    //    Native RFC3339 timestamps vs non-timestamp `'T'` IDs (`turnT:123` vs `turnT:456`),
    //    Model composite keys (`room:123._claude-opus-4-6` vs `room:456._claude-opus-4-6`, Grokbuild `:model`),
    //    and Historical 7-field JSONL receipts without `auto_seq`!
    {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let db = dir.join("matrix_cases.db");
        let mut store = Store::open(&db).unwrap();
        store.set_pricer(Arc::new(R04Pricer));

        // 2a. Pure digits unequal -> MUST preserve 2 requests each (Codex AND Antigravity!)
        store
            .insert_events(vec![
                mk_nat(
                    Harness::Codex,
                    "pure-cdx",
                    "codex:pure-cdx:123",
                    "gpt-5",
                    ts,
                ),
                mk_nat(
                    Harness::Antigravity,
                    "pure-agy",
                    "agy:pure-agy:123",
                    "gemini-2.5-pro",
                    ts,
                ),
                mk_nat(Harness::Codex, "pure-eq", "codex:pure-eq:789", "gpt-5", ts),
                mk_nat(
                    Harness::Antigravity,
                    "pure-agy-eq",
                    "agy:pure-agy-eq:7",
                    "gemini-2.5-pro",
                    ts,
                ),
            ])
            .unwrap();

        let rem_cdx = RemoteSource::new(&db, Harness::Codex);
        rem_cdx
            .append(&Receipt {
                session: "pure-cdx".into(),
                request: "456".into(),
                model: "gpt-5".into(),
                at_ms: ts + 200,
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
        rem_cdx
            .append(&Receipt {
                session: "pure-eq".into(),
                request: "789".into(),
                model: "gpt-5".into(),
                at_ms: ts + 200,
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
        assert_eq!(
            sync_live_source(&mut store, &rem_cdx)
                .unwrap()
                .events_inserted,
            1,
            "pure-cdx 123 vs 456 must keep 2, while pure-eq 789 vs 789 deduplicates"
        );

        let rem_agy = RemoteSource::new(&db, Harness::Antigravity);
        rem_agy
            .append(&Receipt {
                session: "pure-agy".into(),
                request: "456".into(),
                model: "gemini-2.5-pro".into(),
                at_ms: ts + 200,
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
        rem_agy
            .append(&Receipt {
                session: "pure-agy-eq".into(),
                request: "7".into(),
                model: "gemini-2.5-pro".into(),
                at_ms: ts + 200,
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
        assert_eq!(
            sync_live_source(&mut store, &rem_agy)
                .unwrap()
                .events_inserted,
            1,
            "Antigravity pure-digit step 123 vs explicit/step 456 must veto, while 7 vs 7 deduplicates"
        );

        // 2b. Native RFC3339 timestamps vs explicit IDs containing 'T' and ':digits' (`turnT:123` vs `turnT:456`)
        store
            .insert_events(vec![
                mk_nat(
                    Harness::Codex,
                    "rfc-pos",
                    "codex:rfc-pos:2026-12-20T12:00:00.250Z:0",
                    "gpt-5",
                    ts + 10_000,
                ),
                mk_nat(
                    Harness::Codex,
                    "fake-t",
                    "codex:fake-t:turnT:123",
                    "gpt-5",
                    ts + 20_000,
                ),
            ])
            .unwrap();
        rem_cdx
            .append(&Receipt {
                session: "rfc-pos".into(),
                request: "job:1".into(),
                model: "gpt-5".into(),
                at_ms: ts + 10_300,
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
        rem_cdx
            .append(&Receipt {
                session: "fake-t".into(),
                request: "turnT:456".into(),
                model: "gpt-5".into(),
                at_ms: ts + 20_300,
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
        assert_eq!(
            sync_live_source(&mut store, &rem_cdx)
                .unwrap()
                .events_inserted,
            1,
            "real RFC3339 positional rollout deduplicates within 300ms, whereas turnT:123 vs turnT:456 is preserved"
        );

        // 2c. Model composite keys (`<base>._<model>` in Claude & Grokbuild with `:digits` base IDs!)
        store
            .insert_events(vec![
                mk_nat(
                    Harness::Claude,
                    "cmp-claude",
                    "claude:room:123",
                    "claude-opus-4-6",
                    ts + 30_000,
                ),
                mk_nat(
                    Harness::Grokbuild,
                    "cmp-grok",
                    "grokbuild:cmp-grok:room:123:grok-4",
                    "grok-4",
                    ts + 40_000,
                ),
            ])
            .unwrap();
        let rem_claude = RemoteSource::new(&db, Harness::Claude);
        rem_claude
            .append(&Receipt {
                session: "cmp-claude".into(),
                request: "room:123._claude-opus-4-6".into(), // equal base `room:123` -> deduplicate!
                model: "claude-opus-4-6".into(),
                at_ms: ts + 30_400,
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
        rem_claude
            .append(&Receipt {
                session: "cmp-claude".into(),
                request: "room:456._claude-opus-4-6".into(), // unequal base `room:456` -> MUST keep!
                model: "claude-opus-4-6".into(),
                at_ms: ts + 30_500,
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
        assert_eq!(
            sync_live_source(&mut store, &rem_claude)
                .unwrap()
                .events_inserted,
            1,
            "Claude composite room:123._model deduplicates while room:456._model is preserved"
        );

        let rem_grok = RemoteSource::new(&db, Harness::Grokbuild);
        rem_grok
            .append(&Receipt {
                session: "cmp-grok".into(),
                request: "room:123._grok-4".into(),
                model: "grok-4".into(),
                at_ms: ts + 40_300,
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
        rem_grok
            .append(&Receipt {
                session: "cmp-grok".into(),
                request: "room:456._grok-4".into(),
                model: "grok-4".into(),
                at_ms: ts + 40_400,
                tokens: counts,
                caller: None,
                failed: false,
            })
            .unwrap();
        assert_eq!(
            sync_live_source(&mut store, &rem_grok)
                .unwrap()
                .events_inserted,
            1,
            "Grokbuild composite room:123._grok-4 deduplicates while room:456._grok-4 is preserved"
        );

        // 2d. Historical 7-field JSONL receipts (written raw without `auto_seq`):
        //     - matches native Positional (`codex:hist-pos:2026-12-20T12:00:00Z:0`)
        //     - matches native Explicit with equal ID (`codex:hist-eq:legacy:1`)
        //     - conservatively PRESERVES against native Explicit with unequal ID (`codex:hist-uneq:room:999`)!
        let hist_jsonl = dir.join("remote-usage/kimi.jsonl");
        std::fs::write(
            &hist_jsonl,
            format!(
                concat!(
                    r#"{{"session":"hist-pos","request":"legacy:1","model":"kimi-k2","at_ms":{},"tokens":{{"input":10,"output":7,"cacheRead":5,"cacheWrite":0,"cacheWrite1h":0,"reasoning":3}},"caller":null,"failed":false}}"#,
                    "\n",
                    r#"{{"session":"hist-eq","request":"legacy:1","model":"kimi-k2","at_ms":{},"tokens":{{"input":10,"output":7,"cacheRead":5,"cacheWrite":0,"cacheWrite1h":0,"reasoning":3}},"caller":null,"failed":false}}"#,
                    "\n",
                    r#"{{"session":"hist-uneq","request":"legacy:1","model":"kimi-k2","at_ms":{},"tokens":{{"input":10,"output":7,"cacheRead":5,"cacheWrite":0,"cacheWrite1h":0,"reasoning":3}},"caller":null,"failed":false}}"#,
                    "\n"
                ),
                ts + 50_200,
                ts + 60_200,
                ts + 70_200
            ),
        )
        .unwrap();
        store
            .insert_events(vec![
                mk_nat(
                    Harness::Kimi,
                    "hist-pos",
                    "kimi:hist-pos:step:0",
                    "kimi-k2",
                    ts + 50_000,
                ),
                mk_nat(
                    Harness::Kimi,
                    "hist-eq",
                    "kimi:hist-eq:message:legacy:1",
                    "kimi-k2",
                    ts + 60_000,
                ),
                mk_nat(
                    Harness::Kimi,
                    "hist-uneq",
                    "kimi:hist-uneq:message:room:999",
                    "kimi-k2",
                    ts + 70_000,
                ),
            ])
            .unwrap();
        let rem_kimi = RemoteSource::new(&db, Harness::Kimi);
        assert_eq!(
            sync_live_source(&mut store, &rem_kimi)
                .unwrap()
                .events_inserted,
            1,
            "historical 7-field receipt must match positional & equal explicit, and conservatively preserve unequal explicit"
        );
    }

    // 3. Real `tokencup remote` CLI end-to-end provenance verification (`--tee`, JSONL wire format,
    //    explicit `turn_id = "room:1"` vs omitted `turn_id` with `--run-id room` -> `request = "room:1"` + `auto_seq: true`)!
    {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let db = dir.join("tokencup.db");

        // 3a. Upstream Codex stream WITH explicit `"turn_id":"room:1"` -> `auto_seq` is FALSE -> MUST NOT match `room:2`!
        let explicit_stream = concat!(
            r#"{"type":"thread.started","thread_id":"cli-exp"}"#,
            "\n",
            r#"{"type":"turn.completed","turn_id":"room:1","model":"gpt-5","usage":{"input_tokens":15,"cached_input_tokens":5,"output_tokens":7,"reasoning_output_tokens":3}}"#,
            "\n"
        );
        assert!(capture_opts(
            dir,
            "codex",
            explicit_stream,
            "room",
            Opts {
                at_ms: &ts.to_string(),
                ..Default::default()
            },
        ));

        // 3b. Upstream Codex stream WITHOUT `turn_id` (`--run-id room`) -> parser generates `"room:1"` WITH `auto_seq: true`!
        let auto_stream = concat!(
            r#"{"type":"thread.started","thread_id":"cli-auto"}"#,
            "\n",
            r#"{"type":"turn.completed","model":"gpt-5","usage":{"input_tokens":15,"cached_input_tokens":5,"output_tokens":7,"reasoning_output_tokens":3}}"#,
            "\n"
        );
        assert!(capture_opts(
            dir,
            "codex",
            auto_stream,
            "room",
            Opts {
                at_ms: &(ts + 10_000).to_string(),
                ..Default::default()
            },
        ));

        // Inspect written JSONL lines: line 1 (`cli-exp`) has NO `auto_seq`, line 2 (`cli-auto`) has `"auto_seq":true`!
        let raw_jsonl = std::fs::read_to_string(dir.join("remote-usage/codex.jsonl")).unwrap();
        let jsonl_lines: Vec<&str> = raw_jsonl.lines().collect();
        assert_eq!(jsonl_lines.len(), 2);
        assert!(
            !jsonl_lines[0].contains("auto_seq"),
            "explicit turn_id=room:1 must keep clean 7-field Receipt JSON without auto_seq: {}",
            jsonl_lines[0]
        );
        assert!(
            jsonl_lines[1].contains(r#""auto_seq":true"#),
            "omitted turn_id fallback room:1 must carry parser-proven auto_seq:true: {}",
            jsonl_lines[1]
        );

        // Sync remote first, close & reopen Store, then sync native events for BOTH `cli-exp` and `cli-auto`!
        let rem_codex = RemoteSource::new(&db, Harness::Codex);
        {
            let mut store = Store::open(&db).unwrap();
            store.set_pricer(Arc::new(R04Pricer));
            assert_eq!(
                sync_live_source(&mut store, &rem_codex)
                    .unwrap()
                    .events_inserted,
                2
            );
        }
        let mut store = Store::open(&db).unwrap();
        store.set_pricer(Arc::new(R04Pricer));
        let nat_cli_src = VecNativeSource {
            harness: Harness::Codex,
            key: "codex:/virtual/cli-both.jsonl".into(),
            session: SessionMeta {
                harness: Harness::Codex,
                session_id: "cli-exp".into(),
                cwd: Some("/workspace/r04-id".into()),
                project_id: None,
                git_branch: Some("main".into()),
                title: Some("CLI Exp".into()),
                started_ms: ts,
                last_active_ms: ts + 10_500,
                source_path: None,
            },
            events: vec![
                // Explicit `room:2` vs CLI explicit `room:1` (500ms apart) -> MUST keep BOTH (2 requests, 44 tokens)!
                mk_nat(
                    Harness::Codex,
                    "cli-exp",
                    "codex:cli-exp:room:2",
                    "gpt-5",
                    ts + 500,
                ),
                // Explicit `turn-uuid-99` vs CLI auto-generated `room:1` (`auto_seq: true`, 500ms apart) -> MUST deduplicate (1 request, 22 tokens)!
                mk_nat(
                    Harness::Codex,
                    "cli-auto",
                    "codex:cli-auto:turn-uuid-99",
                    "gpt-5",
                    ts + 10_500,
                ),
            ],
        };
        sync_live_source(&mut store, &nat_cli_src).unwrap();

        let (exp_tot, _, exp_reqs) = store
            .event_usage_totals(
                TimeRange {
                    from_ms: ts - 100,
                    to_ms: ts + 2_000,
                },
                UsageFilter::default(),
            )
            .unwrap();
        assert_eq!(
            (exp_reqs, exp_tot.total()),
            (2, 44),
            "CLI explicit turn_id='room:1' vs native 'room:2' must preserve 2 requests (44 tokens)"
        );

        let (auto_tot, _, auto_reqs) = store
            .event_usage_totals(
                TimeRange {
                    from_ms: ts + 9_900,
                    to_ms: ts + 12_000,
                },
                UsageFilter::default(),
            )
            .unwrap();
        assert_eq!(
            (auto_reqs, auto_tot.total()),
            (1, 22),
            "CLI auto-generated request='room:1' (omitted turn_id) vs native explicit turn within 500ms must deduplicate to 1 request (22 tokens)"
        );
    }
}

#[test]
fn r04_issue3_auto_key_vs_explicit_id_collision_replay_legacy_and_costs() {
    use std::fs;
    use std::sync::Arc;
    use tempfile::tempdir;
    use tokencup_model::PriceSource;
    use tokencup_model::Pricer;

    struct TestPricer;
    impl Pricer for TestPricer {
        fn cost_usd(&self, _: Harness, m: &str, t: &TokenCounts) -> Option<f64> {
            let (in_rate, out_rate) = match m {
                "gpt-5" => (2.0, 10.0),
                "claude-sonnet-4-5" => (3.0, 15.0),
                _ => (1.0, 4.0),
            };
            Some((t.input as f64 * in_rate + t.output as f64 * out_rate) / 1_000_000.0)
        }
        fn cache_savings_usd(&self, _: Harness, _: &str, _: &TokenCounts) -> Option<f64> {
            Some(0.0)
        }
        fn price_source(&self, _: Harness, _: &str) -> Option<(PriceSource, Option<String>)> {
            Some((PriceSource::Listed, None))
        }
    }

    let run_cli = |dir: &std::path::Path, args: &[&str], stdin_body: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_tokencup"))
            .args(args)
            .env("TOKENCUP_DATA_DIR", dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn tokencup");
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(stdin_body.as_bytes()).unwrap();
        }
        let out = child.wait_with_output().expect("wait tokencup");
        assert!(
            out.status.success(),
            "tokencup {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };

    let open_priced = |db: &std::path::Path| {
        let mut s = Store::open(db).unwrap();
        s.set_pricer(Arc::new(TestPricer));
        s
    };

    let assert_totals_and_rollups = |store: &Store,
                                     from_ms: i64,
                                     to_ms: i64,
                                     exp_reqs: u64,
                                     exp_in: u64,
                                     exp_out: u64,
                                     exp_cost: f64,
                                     label: &str| {
        let range = TimeRange { from_ms, to_ms };
        let (tot, cost, reqs) = store
            .event_usage_totals(range, UsageFilter::default())
            .unwrap();
        assert_eq!(
            (reqs, tot.input, tot.output, tot.total()),
            (exp_reqs, exp_in, exp_out, exp_in + exp_out),
            "{label}: event_usage_totals mismatch"
        );
        assert!(
            (cost - exp_cost).abs() < 1e-12,
            "{label}: event cost mismatch got={cost} exp={exp_cost}"
        );
        let (r_tot, r_cost, r_reqs) = store
            .rollup_usage_totals("2000-01-01", "2099-12-31", UsageFilter::default())
            .unwrap();
        assert_eq!(
            (r_reqs, r_tot.input, r_tot.output),
            (exp_reqs, exp_in, exp_out),
            "{label}: daily_rollups mismatch"
        );
        assert!(
            (r_cost - exp_cost).abs() < 1e-12,
            "{label}: daily_rollups cost mismatch got={r_cost} exp={exp_cost}"
        );
    };

    let ts = 1_797_777_777_000i64;
    let range_from = ts - 1_000;
    let range_to = ts + 10_000;

    // 1. Exact Windows blocking repro (split-batch: auto room:1 first -> explicit turn_id="room:1" second)
    let dir1 = tempdir().unwrap();
    let db1 = dir1.path().join("tokencup.db");
    let mut store1 = open_priced(&db1);
    let src1 = RemoteSource::new(&db1, Harness::Codex);
    run_cli(
        dir1.path(),
        &["remote", "codex", "--at-ms", &ts.to_string(), "--run-id", "room"],
        "{\"type\":\"turn.completed\",\"thread_id\":\"s\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}\n",
    );
    let st1 = sync_live_source(&mut store1, &src1).unwrap();
    assert_eq!(st1.events_inserted, 1);
    assert_totals_and_rollups(
        &store1,
        range_from,
        range_to,
        1,
        10,
        2,
        0.00004,
        "split-auto-first step 1",
    );

    run_cli(
        dir1.path(),
        &["remote", "codex", "--at-ms", &ts.to_string(), "--run-id", "newjob"],
        "{\"type\":\"turn.completed\",\"thread_id\":\"s\",\"turn_id\":\"room:1\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":100,\"output_tokens\":12}}\n",
    );
    let st2 = sync_live_source(&mut store1, &src1).unwrap();
    assert_eq!(st2.events_inserted, 1);
    assert_totals_and_rollups(
        &store1,
        range_from,
        range_to,
        2,
        110,
        14,
        (110.0 * 2.0 + 14.0 * 10.0) / 1_000_000.0,
        "split-auto-first step 2",
    );

    // 2. Reverse order (split-batch: explicit turn_id="room:1" first -> auto room:1 second)
    let dir2 = tempdir().unwrap();
    let db2 = dir2.path().join("tokencup.db");
    let mut store2 = open_priced(&db2);
    let src2 = RemoteSource::new(&db2, Harness::Codex);
    run_cli(
        dir2.path(),
        &["remote", "codex", "--at-ms", &ts.to_string(), "--run-id", "newjob"],
        "{\"type\":\"turn.completed\",\"thread_id\":\"s\",\"turn_id\":\"room:1\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":100,\"output_tokens\":12}}\n",
    );
    assert_eq!(
        sync_live_source(&mut store2, &src2)
            .unwrap()
            .events_inserted,
        1
    );
    assert_totals_and_rollups(
        &store2,
        range_from,
        range_to,
        1,
        100,
        12,
        (100.0 * 2.0 + 12.0 * 10.0) / 1_000_000.0,
        "split-explicit-first step 1",
    );
    run_cli(
        dir2.path(),
        &["remote", "codex", "--at-ms", &ts.to_string(), "--run-id", "room"],
        "{\"type\":\"turn.completed\",\"thread_id\":\"s\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}\n",
    );
    assert_eq!(
        sync_live_source(&mut store2, &src2)
            .unwrap()
            .events_inserted,
        1
    );
    assert_totals_and_rollups(
        &store2,
        range_from,
        range_to,
        2,
        110,
        14,
        (110.0 * 2.0 + 14.0 * 10.0) / 1_000_000.0,
        "split-explicit-first step 2",
    );

    // 3. Same-batch sync (< 256 apply_sync_batch AND >= 256 write_event_chunk) + identical (10, 2) tokens
    for use_large_batch in [false, true] {
        let dir = tempdir().unwrap();
        let db = dir.path().join("tokencup.db");
        let mut store = open_priced(&db);
        let src = RemoteSource::new(&db, Harness::Codex);
        run_cli(
            dir.path(),
            &["remote", "codex", "--at-ms", &ts.to_string(), "--run-id", "room"],
            "{\"type\":\"turn.completed\",\"thread_id\":\"s\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}\n",
        );
        run_cli(
            dir.path(),
            &["remote", "codex", "--at-ms", &ts.to_string(), "--run-id", "newjob"],
            "{\"type\":\"turn.completed\",\"thread_id\":\"s\",\"turn_id\":\"room:1\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}\n",
        );
        if use_large_batch {
            let mut fillers = String::new();
            for i in 0..260 {
                fillers.push_str(&format!(
                    "{{\"type\":\"turn.completed\",\"thread_id\":\"filler\",\"turn_id\":\"f-{i}\",\"model\":\"gpt-5\",\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n"
                ));
            }
            run_cli(
                dir.path(),
                &[
                    "remote",
                    "codex",
                    "--at-ms",
                    &(ts + 500).to_string(),
                    "--run-id",
                    "fill",
                ],
                &fillers,
            );
        }
        let st = sync_live_source(&mut store, &src).unwrap();
        let expected_count = if use_large_batch { 262 } else { 2 };
        let expected_in = 20 + if use_large_batch { 260 } else { 0 };
        let expected_out = 4 + if use_large_batch { 260 } else { 0 };
        assert_eq!(st.events_inserted, expected_count as usize);
        assert_totals_and_rollups(
            &store,
            range_from,
            range_to,
            expected_count,
            expected_in,
            expected_out,
            (expected_in as f64 * 2.0 + expected_out as f64 * 10.0) / 1_000_000.0,
            if use_large_batch {
                "same-batch-large-identical"
            } else {
                "same-batch-small-identical"
            },
        );
    }

    // 4. Restart + idempotent replay of both streams (dir1)
    drop(store1);
    let mut store1_re = open_priced(&db1);
    run_cli(
        dir1.path(),
        &["remote", "codex", "--at-ms", &ts.to_string(), "--run-id", "room"],
        "{\"type\":\"turn.completed\",\"thread_id\":\"s\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}\n",
    );
    run_cli(
        dir1.path(),
        &["remote", "codex", "--at-ms", &ts.to_string(), "--run-id", "newjob"],
        "{\"type\":\"turn.completed\",\"thread_id\":\"s\",\"turn_id\":\"room:1\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":100,\"output_tokens\":12}}\n",
    );
    assert_eq!(
        sync_live_source(&mut store1_re, &src1)
            .unwrap()
            .events_inserted,
        0,
        "replaying both auto and explicit streams after restart must be idempotent"
    );
    assert_totals_and_rollups(
        &store1_re,
        range_from,
        range_to,
        2,
        110,
        14,
        (110.0 * 2.0 + 14.0 * 10.0) / 1_000_000.0,
        "restart-replay",
    );

    // 5. Legacy 7-field receipt compatibility (all 3 directions)
    {
        // (5a) pre-existing 7-field explicit room:1 -> replay explicit turn_id="room:1" -> idempotent (1 row, 112 tok)
        let dir = tempdir().unwrap();
        let db = dir.path().join("tokencup.db");
        let mut store = open_priced(&db);
        let src = RemoteSource::new(&db, Harness::Codex);
        let ru = dir.path().join("remote-usage");
        fs::create_dir_all(&ru).unwrap();
        fs::write(
            ru.join("codex.jsonl"),
            format!(
                "{{\"session\":\"leg-exp\",\"request\":\"room:1\",\"model\":\"gpt-5\",\"at_ms\":{ts},\"tokens\":{{\"input\":100,\"output\":12,\"cacheRead\":0,\"cacheWrite\":0,\"cacheWrite1h\":0,\"reasoning\":0}},\"caller\":null,\"failed\":false}}\n"
            ),
        )
        .unwrap();
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            1
        );
        run_cli(
            dir.path(),
            &["remote", "codex", "--at-ms", &ts.to_string(), "--run-id", "newjob"],
            "{\"type\":\"turn.completed\",\"thread_id\":\"leg-exp\",\"turn_id\":\"room:1\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":100,\"output_tokens\":12}}\n",
        );
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            0,
            "5a: replaying explicit turn_id='room:1' over legacy 7-field explicit row must rename in place with 0 new inserts"
        );
        assert_totals_and_rollups(
            &store,
            range_from,
            range_to,
            1,
            100,
            12,
            (100.0 * 2.0 + 12.0 * 10.0) / 1_000_000.0,
            "legacy-5a",
        );
    }
    {
        // (5b) pre-existing 7-field explicit room:1 (112 tok) -> new auto room:1 (12 tok) -> 2 rows, 124 tok
        let dir = tempdir().unwrap();
        let db = dir.path().join("tokencup.db");
        let mut store = open_priced(&db);
        let src = RemoteSource::new(&db, Harness::Codex);
        let ru = dir.path().join("remote-usage");
        fs::create_dir_all(&ru).unwrap();
        fs::write(
            ru.join("codex.jsonl"),
            format!(
                "{{\"session\":\"leg-mix\",\"request\":\"room:1\",\"model\":\"gpt-5\",\"at_ms\":{ts},\"tokens\":{{\"input\":100,\"output\":12,\"cacheRead\":0,\"cacheWrite\":0,\"cacheWrite1h\":0,\"reasoning\":0}},\"caller\":null,\"failed\":false}}\n"
            ),
        )
        .unwrap();
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            1
        );
        run_cli(
            dir.path(),
            &["remote", "codex", "--at-ms", &ts.to_string(), "--run-id", "room"],
            "{\"type\":\"turn.completed\",\"thread_id\":\"leg-mix\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}\n",
        );
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            1
        );
        assert_totals_and_rollups(
            &store,
            range_from,
            range_to,
            2,
            110,
            14,
            (110.0 * 2.0 + 14.0 * 10.0) / 1_000_000.0,
            "legacy-5b",
        );
    }
    {
        // (5c) pre-existing 7-field auto room:1 (12 tok) -> new explicit turn_id="room:1" (112 tok) -> 2 rows, 124 tok
        let dir = tempdir().unwrap();
        let db = dir.path().join("tokencup.db");
        let mut store = open_priced(&db);
        let src = RemoteSource::new(&db, Harness::Codex);
        let ru = dir.path().join("remote-usage");
        fs::create_dir_all(&ru).unwrap();
        fs::write(
            ru.join("codex.jsonl"),
            format!(
                "{{\"session\":\"leg-auto\",\"request\":\"room:1\",\"model\":\"gpt-5\",\"at_ms\":{ts},\"tokens\":{{\"input\":10,\"output\":2,\"cacheRead\":0,\"cacheWrite\":0,\"cacheWrite1h\":0,\"reasoning\":0}},\"caller\":null,\"failed\":false,\"auto_seq\":true}}\n"
            ),
        )
        .unwrap();
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            1
        );
        run_cli(
            dir.path(),
            &["remote", "codex", "--at-ms", &ts.to_string(), "--run-id", "newjob"],
            "{\"type\":\"turn.completed\",\"thread_id\":\"leg-auto\",\"turn_id\":\"room:1\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":100,\"output_tokens\":12}}\n",
        );
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            1
        );
        assert_totals_and_rollups(
            &store,
            range_from,
            range_to,
            2,
            110,
            14,
            (110.0 * 2.0 + 14.0 * 10.0) / 1_000_000.0,
            "legacy-5c",
        );
    }

    // 6. Multi-harness auto-vs-explicit disjointness (Claude claude.idx, Gemini, CodeBuddy, Grokbuild, Kimi)
    //    + Dual-Source native dedup check
    {
        // Claude (claude.idx TCRI0003)
        let dir = tempdir().unwrap();
        let db = dir.path().join("tokencup.db");
        let mut store = open_priced(&db);
        let src = RemoteSource::new(&db, Harness::Claude);
        let auto_cl = "{\"type\":\"result\",\"session_id\":\"cl-s\",\"modelUsage\":{\"claude-sonnet-4-5\":{\"inputTokens\":10,\"outputTokens\":2}}}\n";
        let exp_cl = "{\"type\":\"result\",\"session_id\":\"cl-s\",\"uuid\":\"room:1\",\"modelUsage\":{\"claude-sonnet-4-5\":{\"inputTokens\":110,\"outputTokens\":14}}}\n";
        run_cli(
            dir.path(),
            &[
                "remote",
                "claude",
                "--at-ms",
                &ts.to_string(),
                "--run-id",
                "room",
            ],
            auto_cl,
        );
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            1
        );
        run_cli(
            dir.path(),
            &[
                "remote",
                "claude",
                "--at-ms",
                &ts.to_string(),
                "--run-id",
                "newjob",
            ],
            exp_cl,
        );
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            1
        );
        assert_totals_and_rollups(
            &store,
            range_from,
            range_to,
            2,
            110,
            14,
            (110.0 * 3.0 + 14.0 * 15.0) / 1_000_000.0,
            "claude-idx-collision",
        );
        // Replay both
        run_cli(
            dir.path(),
            &[
                "remote",
                "claude",
                "--at-ms",
                &ts.to_string(),
                "--run-id",
                "room",
            ],
            auto_cl,
        );
        run_cli(
            dir.path(),
            &[
                "remote",
                "claude",
                "--at-ms",
                &ts.to_string(),
                "--run-id",
                "newjob",
            ],
            exp_cl,
        );
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            0,
            "Claude replay must be idempotent"
        );
        assert_totals_and_rollups(
            &store,
            range_from,
            range_to,
            2,
            110,
            14,
            (110.0 * 3.0 + 14.0 * 15.0) / 1_000_000.0,
            "claude-idx-replay",
        );
    }
    {
        // Gemini multi-model auto vs explicit with ':'
        let dir = tempdir().unwrap();
        let db = dir.path().join("tokencup.db");
        let mut store = open_priced(&db);
        let src = RemoteSource::new(&db, Harness::Gemini);
        run_cli(
            dir.path(),
            &["remote", "gemini", "--at-ms", &ts.to_string(), "--run-id", "room"],
            "{\"type\":\"result\",\"session_id\":\"gem-s\",\"stats\":{\"models\":{\"gemini-2.5-pro\":{\"input_tokens\":10,\"output_tokens\":2},\"gemini-2.5-flash\":{\"input_tokens\":5,\"output_tokens\":1}}}}\n",
        );
        run_cli(
            dir.path(),
            &["remote", "gemini", "--at-ms", &ts.to_string(), "--run-id", "newjob"],
            "{\"type\":\"result\",\"session_id\":\"gem-s\",\"response_id\":\"room:1\",\"stats\":{\"models\":{\"gemini-2.5-pro\":{\"input_tokens\":100,\"output_tokens\":12},\"gemini-2.5-flash\":{\"input_tokens\":50,\"output_tokens\":6}}}}\n",
        );
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            4
        );
    }
    {
        // CodeBuddy auto vs explicit stage IDs with ':'
        let dir = tempdir().unwrap();
        let db = dir.path().join("tokencup.db");
        let mut store = open_priced(&db);
        let src = RemoteSource::new(&db, Harness::Codebuddy);
        run_cli(
            dir.path(),
            &["remote", "codebuddy", "--at-ms", &ts.to_string(), "--run-id", "room"],
            "{\"type\":\"result\",\"session_id\":\"cb-s\",\"subtype\":\"success\",\"_meta\":{\"codebuddy.ai/turnUsage\":{\"stages\":[{\"source\":\"model\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}]}}}\n",
        );
        run_cli(
            dir.path(),
            &["remote", "codebuddy", "--at-ms", &ts.to_string(), "--run-id", "newjob"],
            "{\"type\":\"result\",\"session_id\":\"cb-s\",\"subtype\":\"success\",\"_meta\":{\"codebuddy.ai/turnUsage\":{\"requestId\":\"room:cb\",\"stages\":[{\"id\":\"auto:s1\",\"source\":\"model\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":100,\"output_tokens\":12}}]}}}\n",
        );
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            2
        );
    }
    {
        // Grokbuild auto vs explicit messageId with ':'
        let dir = tempdir().unwrap();
        let db = dir.path().join("tokencup.db");
        let mut store = open_priced(&db);
        let src = RemoteSource::new(&db, Harness::Grokbuild);
        run_cli(
            dir.path(),
            &["remote", "grokbuild", "--at-ms", &ts.to_string(), "--run-id", "room"],
            "{\"type\":\"usage\",\"sessionId\":\"gb-s\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}\n",
        );
        run_cli(
            dir.path(),
            &["remote", "grokbuild", "--at-ms", &ts.to_string(), "--run-id", "newjob"],
            "{\"type\":\"usage\",\"sessionId\":\"gb-s\",\"messageId\":\"room:u1\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":100,\"output_tokens\":12}}\n",
        );
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            2
        );
    }
    {
        // Kimi auto vs explicit message_id
        let dir = tempdir().unwrap();
        let db = dir.path().join("tokencup.db");
        let mut store = open_priced(&db);
        let src = RemoteSource::new(&db, Harness::Kimi);
        run_cli(
            dir.path(),
            &["remote", "kimi", "--at-ms", &ts.to_string(), "--session", "km-s", "--run-id", "room"],
            "{\"type\":\"StatusUpdate\",\"payload\":{\"model\":\"gpt-5\",\"token_usage\":{\"input_other\":10,\"output\":2}}}\n",
        );
        run_cli(
            dir.path(),
            &["remote", "kimi", "--at-ms", &ts.to_string(), "--session", "km-s", "--run-id", "newjob"],
            "{\"type\":\"StatusUpdate\",\"payload\":{\"message_id\":\"._anon:1\",\"model\":\"gpt-5\",\"token_usage\":{\"input_other\":100,\"output\":12}}}\n",
        );
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            2
        );
    }
    {
        // Dual-source native + remote dedup check:
        // native codex:s:room:1 (100, 12 = 112 tok) dedups ONLY remote explicit turn_id="room:1" (112 tok)
        // and preserves distinct remote auto room:1 (10, 2 = 12 tok) -> 2 rows, 124 tok!
        let dir = tempdir().unwrap();
        let db = dir.path().join("tokencup.db");
        let mut store = open_priced(&db);
        let src = RemoteSource::new(&db, Harness::Codex);
        run_cli(
            dir.path(),
            &["remote", "codex", "--at-ms", &ts.to_string(), "--run-id", "room"],
            "{\"type\":\"turn.completed\",\"thread_id\":\"s\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}\n",
        );
        run_cli(
            dir.path(),
            &["remote", "codex", "--at-ms", &ts.to_string(), "--run-id", "newjob"],
            "{\"type\":\"turn.completed\",\"thread_id\":\"s\",\"turn_id\":\"room:1\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":100,\"output_tokens\":12}}\n",
        );
        assert_eq!(
            sync_live_source(&mut store, &src).unwrap().events_inserted,
            2
        );
        let nat_ev = UsageEvent {
            id: "codex:s:room:1".into(),
            session_id: "s".into(),
            harness: Harness::Codex,
            model: "gpt-5".into(),
            ts_ms: ts,
            tokens: TokenCounts {
                input: 100,
                output: 12,
                ..Default::default()
            },
            cwd: None,
            project_id: None,
            git_branch: None,
            cost_usd: None,
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: vec![],
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        };
        assert_eq!(store.insert_events(vec![nat_ev]).unwrap(), 1);
        assert_totals_and_rollups(
            &store,
            range_from,
            range_to,
            2,
            110,
            14,
            (110.0 * 2.0 + 14.0 * 10.0) / 1_000_000.0,
            "dual-source-native-dedup",
        );
    }
}
