use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use tokencup_model::Harness;

use super::{probe_file, FileProbe, Timeline};

const CLAUDE: &str = include_str!("../../../../fixtures/live/claude.jsonl");
const CODEX: &str = include_str!("../../../../fixtures/live/rollout-codex.jsonl");
const KIMI: &str = include_str!("../../../../fixtures/live/wire.jsonl");
const BASE: i64 = 1_778_407_200_000;

fn lines(fixture: &str) -> Vec<String> {
    fixture.lines().map(str::to_owned).collect()
}

fn write(root: &Path, path: &str, contents: &str) -> PathBuf {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, contents).unwrap();
    path
}

#[test]
fn claude_parallel_calls_injected_records_interruptions_and_long_gaps() {
    let parts = lines(CLAUDE);
    let time = |seconds: i64| BASE + seconds * 1_000;
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "fixture-claude.jsonl", &parts[..6].join("\n"));
    let mut reader = FileProbe::default();
    let pending = reader.read(Harness::Claude, &path).unwrap();
    assert_eq!(pending.turn_started_ms, Some(time(0)));
    assert_eq!(pending.pending_tool_since_ms, Some(time(2)));
    assert_eq!(pending.last_event_ms, time(2));
    assert_eq!(pending.turn_output_tokens, 5);

    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(file, "\n{}", parts[6]).unwrap();
    let partly_resolved = reader.read(Harness::Claude, &path).unwrap();
    assert_eq!(partly_resolved.pending_tool_since_ms, Some(time(2)));
    assert_eq!(partly_resolved.running_since_ms, Some(time(22)));
    writeln!(file, "{}", parts[7]).unwrap();
    let resolved = reader.read(Harness::Claude, &path).unwrap();
    assert_eq!(resolved.pending_tool_since_ms, None);
    assert_eq!(resolved.turn_started_ms, Some(time(0)));
    writeln!(file, "{}", parts[8]).unwrap();
    let waiting = reader.read(Harness::Claude, &path).unwrap();
    assert_eq!(waiting.turn_started_ms, None);
    assert_eq!(waiting.last_turn_end_ms, Some(time(30)));

    let child_path = write(
        dir.path(),
        "fixture-claude/subagents/worker.jsonl",
        include_str!("../../../../fixtures/live/claude-child.jsonl"),
    );
    let child = probe_file(Harness::Claude, &child_path).unwrap();
    assert!(child.child);
    assert_eq!(child.session_id, pending.session_id);
    assert_eq!(child.last_event_ms, time(13));
    assert_eq!(child.last_turn_end_ms, None);

    let mut history = Timeline::default();
    history.observe_lines(Harness::Claude, &parts);
    assert_eq!(history.totals(), Some((35_000, 10_000)));
}

#[test]
fn codex_preserves_explicit_start_approval_abort_and_output_deltas() {
    let parts = lines(CODEX);
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "rollout-codex.jsonl", &parts[..6].join("\n"));
    let approval = probe_file(Harness::Codex, &path).unwrap();
    assert_eq!(approval.turn_started_ms, Some(BASE + 1_000));
    assert_eq!(approval.approval_since_ms, Some(BASE + 5_000));
    assert_eq!(approval.turn_output_tokens, 4);
    fs::write(&path, parts[..7].join("\n")).unwrap();
    let resumed = probe_file(Harness::Codex, &path).unwrap();
    assert_eq!(resumed.approval_since_ms, None);
    assert_eq!(resumed.running_since_ms, Some(BASE + 10_000));
    fs::write(&path, CODEX).unwrap();
    let ended = probe_file(Harness::Codex, &path).unwrap();
    assert_eq!(ended.ended_ms, Some(BASE + 40_000));

    let mut history = Timeline::default();
    history.observe_lines(Harness::Codex, &parts);
    assert_eq!(history.totals(), Some((14_000, 11_000)));
}

#[test]
fn claude_latest_context_cache_tiers_and_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let parts = lines(include_str!(
        "../../../../fixtures/live/claude-detail.jsonl"
    ));
    let path = write(dir.path(), "fixture.jsonl", "");
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    let mut reader = FileProbe::default();
    let expected = [
        (Some(430), Some(1_000_000), Some(BASE + 1_000 + 3_600_000)),
        (None, None, None),
        (Some(25), Some(200_000), Some(BASE + 3_000 + 300_000)),
        (Some(12), Some(1_000_000), None),
    ];
    for (part, (tokens, window, expires)) in parts.iter().zip(expected) {
        writeln!(file, "{part}").unwrap();
        let probe = reader.read(Harness::Claude, &path).unwrap();
        assert_eq!(probe.context_tokens, tokens);
        assert_eq!(probe.context_window, window);
        assert_eq!(probe.cache_expires_ms, expires);
        assert_eq!(probe.reasoning_effort.as_deref(), Some("high"));
    }
}

#[test]
fn claude_context_uses_structured_beta_and_defaults_to_200k() {
    let dir = tempfile::tempdir().unwrap();
    for (fixture, expected) in [
        (
            include_str!("../../../../fixtures/live/claude-context-beta.jsonl"),
            1_000_000,
        ),
        (
            include_str!("../../../../fixtures/live/claude-context-standard.jsonl"),
            200_000,
        ),
    ] {
        let path = write(dir.path(), "fixture.jsonl", fixture);
        let probe = probe_file(Harness::Claude, &path).unwrap();
        assert_eq!(probe.context_window, Some(expected));
    }
}

#[test]
fn claude_observed_large_context_survives_compaction_and_same_session_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let parts = lines(include_str!(
        "../../../../fixtures/live/claude-context-sticky.jsonl"
    ));
    let path = write(dir.path(), "fixture.jsonl", "");
    let mut reader = FileProbe::default();
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    for (part, expected) in parts.iter().zip([Some(200_007), None, Some(20)]) {
        writeln!(file, "{part}").unwrap();
        let probe = reader.read(Harness::Claude, &path).unwrap();
        assert_eq!(probe.context_tokens, expected);
        assert_eq!(probe.context_window, expected.map(|_| 1_000_000));
    }
    drop(file);

    fs::write(&path, &parts[2]).unwrap();
    let compacted = reader.read(Harness::Claude, &path).unwrap();
    assert_eq!(compacted.context_tokens, Some(20));
    assert_eq!(compacted.context_window, Some(1_000_000));

    fs::write(
        &path,
        include_str!("../../../../fixtures/live/claude-context-standard.jsonl"),
    )
    .unwrap();
    assert_eq!(
        reader.read(Harness::Claude, &path).unwrap().context_window,
        Some(200_000)
    );
}

#[test]
fn codex_latest_context_excludes_double_counted_cache_and_resets() {
    let dir = tempfile::tempdir().unwrap();
    let parts = lines(include_str!(
        "../../../../fixtures/live/rollout-codex-detail.jsonl"
    ));
    let path = write(dir.path(), "rollout-context.jsonl", "");
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    let mut reader = FileProbe::default();
    for (part, expected) in parts.iter().zip([None, Some(600), None, None, Some(128)]) {
        writeln!(file, "{part}").unwrap();
        let probe = reader.read(Harness::Codex, &path).unwrap();
        assert_eq!(probe.context_tokens, expected);
        assert_eq!(probe.context_window, expected.map(|_| 8192));
        assert_eq!(probe.reasoning_effort.as_deref(), Some("xhigh"));
        assert_eq!(probe.cache_expires_ms, None);
    }
}

#[test]
fn append_crosses_tail_boundary_without_forgetting_the_turn() {
    let parts = lines(CLAUDE);
    let dir = tempfile::tempdir().unwrap();
    let note = format!(
        "{{\"type\":\"summary\",\"summary\":\"{}\"}}\n",
        "x".repeat(1024)
    );
    let initial = format!("{}\n{}{}\n", parts[0], note.repeat(14), parts[1]);
    let path = write(dir.path(), "fixture-claude.jsonl", &initial);
    let mut reader = FileProbe::default();
    assert_eq!(
        reader.read(Harness::Claude, &path).unwrap().turn_started_ms,
        Some(BASE)
    );
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    write!(file, "{}", note.repeat(51)).unwrap();
    writeln!(file, "{}", parts[6]).unwrap();
    let probe = reader.read(Harness::Claude, &path).unwrap();
    assert_eq!(probe.turn_started_ms, Some(BASE));
    assert_eq!(probe.pending_tool_since_ms, Some(BASE + 2_000));
    assert!(probe_file(Harness::Claude, &path)
        .unwrap()
        .last_user_ms
        .is_none());
    fs::write(&path, &parts[8]).unwrap();
    assert_eq!(
        reader
            .read(Harness::Claude, &path)
            .unwrap()
            .last_turn_end_ms,
        Some(BASE + 30_000)
    );
}

#[test]
fn probes_best_effort_native_and_revision_formats() {
    let dir = tempfile::tempdir().unwrap();
    let fixtures = [
        (
            Harness::Antigravity,
            "brain/agy/.system_generated/logs/transcript_full",
            include_str!("../../../../fixtures/live/transcript_full"),
            None,
            15_000,
            7,
        ),
        (
            Harness::Gemini,
            "tmp/chats/session-gemini.jsonl",
            include_str!("../../../../fixtures/live/session-gemini.jsonl"),
            None,
            6_000,
            25,
        ),
        (
            Harness::Kimi,
            "workspace/kimi/wire.jsonl",
            KIMI,
            Some(10_000),
            20_000,
            0,
        ),
        (
            Harness::Copilot,
            "copilot/events.jsonl",
            include_str!("../../../../fixtures/live/events.jsonl"),
            Some(9_000),
            50_000,
            0,
        ),
        (
            Harness::Pi,
            "pi.jsonl",
            include_str!("../../../../fixtures/live/pi.jsonl"),
            Some(10_000),
            10_000,
            0,
        ),
    ];
    for (harness, path, fixture, end, last, output) in fixtures {
        let path = write(dir.path(), path, fixture);
        let probe = probe_file(harness, &path).unwrap();
        assert_eq!(probe.last_event_ms, BASE + last, "{}", harness.as_str());
        assert_eq!(
            probe.last_turn_end_ms,
            end.map(|offset| BASE + offset),
            "{}",
            harness.as_str()
        );
        assert_eq!(probe.turn_output_tokens, output);
    }
}
