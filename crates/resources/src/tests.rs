use std::ffi::{OsStr, OsString};

use tokencup_model::Harness;

use super::*;

#[test]
fn identifies_native_harnesses_and_desktop_variants() {
    let cases = [
        ("claude.exe", None, Harness::Claude, None),
        ("claude", Some("/opt/bin/claude"), Harness::Claude, None),
        (
            "Claude.exe",
            Some(r"C:\Apps\Claude\app-1.2\Claude.exe"),
            Harness::Claude,
            Some("Claude 桌面版"),
        ),
        (
            "Claude.exe",
            Some(r"C:\Apps\AnthropicPBC.Claude_1.2_x64\app\Claude.exe"),
            Harness::Claude,
            Some("Claude 桌面版"),
        ),
        (
            "Claude",
            Some("/Applications/Claude.app/Contents/MacOS/Claude"),
            Harness::Claude,
            Some("Claude 桌面版"),
        ),
        ("Claude", None, Harness::Claude, Some("Claude 桌面版")),
        (
            "Claude.exe",
            Some(r"C:\Tools\Claude.exe"),
            Harness::Claude,
            None,
        ),
        ("codex.exe", None, Harness::Codex, None),
        ("codex-aarch64-apple-darwin", None, Harness::Codex, None),
        ("agy.exe", None, Harness::Antigravity, None),
        ("Antigravity", None, Harness::Antigravity, None),
        ("kimi.exe", None, Harness::Kimi, None),
        ("kimi", None, Harness::Kimi, None),
        ("gemini.exe", None, Harness::Gemini, None),
        ("gemini", None, Harness::Gemini, None),
        ("OpenCode.exe", None, Harness::Opencode, None),
        ("OpenCode", None, Harness::Opencode, None),
        ("copilot.exe", None, Harness::Copilot, None),
        ("copilot", None, Harness::Copilot, None),
        ("Qoder.exe", None, Harness::Qoder, None),
        ("Qoder", None, Harness::Qoder, None),
        ("codebuddy.exe", None, Harness::Codebuddy, None),
        ("codebuddy", None, Harness::Codebuddy, None),
        ("CodeBuddy.exe", None, Harness::CodebuddyIde, None),
        ("CodeBuddy", None, Harness::CodebuddyIde, None),
        ("WorkBuddy.exe", None, Harness::Workbuddy, None),
        ("ZCode", None, Harness::Zcode, None),
        ("grok-build.exe", None, Harness::Grokbuild, None),
        ("mcode", None, Harness::Mcode, None),
        ("dsh.exe", None, Harness::Dsh, None),
    ];
    for (name, exe, harness, variant) in cases {
        assert_eq!(
            identify(name, exe, &[]),
            Some(HarnessKey(harness, variant)),
            "{name}"
        );
    }
    for name in [
        "Codex Helper (Renderer)",
        "msedgewebview2.exe",
        "WebKit.GPU",
        "pi",
        "not-claude.exe",
    ] {
        assert_eq!(identify(name, None, &[]), None, "{name}");
    }
}

#[test]
fn identifies_only_an_interpreters_entry_point() {
    let cases: &[(&str, &[&str], Option<Harness>)] = &[
        (
            "node.exe",
            &[
                r"C:\tools\node.exe",
                r"C:\packages\@anthropic-ai\claude-code\cli.js",
            ],
            Some(Harness::Claude),
        ),
        (
            "node",
            &["node", "--no-warnings", "/opt/bin/claude"],
            Some(Harness::Claude),
        ),
        (
            "node",
            &[
                "node",
                "--require",
                "hook.js",
                "/opt/@google/gemini-cli/dist/index.js",
            ],
            Some(Harness::Gemini),
        ),
        (
            "node.exe",
            &["node", r"C:\packages\@google\gemini-cli\dist\index.js"],
            Some(Harness::Gemini),
        ),
        (
            "node.exe",
            &["node", r"C:\packages\@github\copilot\index.js"],
            Some(Harness::Copilot),
        ),
        (
            "bun.exe",
            &["bun", "run", r"C:\bin\opencode.js"],
            Some(Harness::Opencode),
        ),
        (
            "deno",
            &["deno", "run", "--allow-all", "/bin/codebuddy.ts"],
            Some(Harness::Codebuddy),
        ),
        (
            "python.exe",
            &["python", "-m", "kimi_cli"],
            Some(Harness::Kimi),
        ),
        (
            "python3.12",
            &["python3.12", "/bin/kimi"],
            Some(Harness::Kimi),
        ),
        (
            "node",
            &["node", "/opt/pi-coding-agent/pi.js"],
            Some(Harness::Pi),
        ),
        ("bun", &["bun", "/opt/oh-my-pi/omp.js"], Some(Harness::Omp)),
        (
            "node",
            &["node", "server.js", "/fake/@google/gemini-cli/index.js"],
            None,
        ),
        (
            "node",
            &["node", "-e", "/fake/@google/gemini-cli/index.js"],
            None,
        ),
        (
            "node",
            &["node", "--require", "claude.js", "server.js"],
            None,
        ),
        (
            "node",
            &["node", "/opt/@anthropic-ai/claude-code-extra/cli.js"],
            None,
        ),
        ("pwsh.exe", &["pwsh", "claude"], None),
    ];
    for &(name, cmd, expected) in cases {
        let cmd = cmd.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            identify(name, None, &cmd),
            expected.map(|h| HarnessKey(h, None)),
            "{name} {cmd:?}"
        );
    }
}

#[derive(Default)]
struct FakeSource {
    processes: Vec<(Process, &'static str)>,
    counters: HashMap<Pid, Counters>,
    discoveries: usize,
    command_reads: Vec<Pid>,
    refreshes: Vec<Vec<Pid>>,
}

impl FakeSource {
    fn add(&mut self, pid: u32, parent: Option<u32>, started: u64, name: &'static str) {
        let pid = Pid::from_u32(pid);
        let process = Process {
            pid,
            parent: parent.map(Pid::from_u32),
            started,
        };
        self.processes.push((process, name));
        self.counters.insert(
            pid,
            Counters {
                started,
                instance: started,
                cpu_time: Duration::from_secs(300),
                memory_bytes: u64::from(pid.as_u32()),
            },
        );
    }
}

impl Source for FakeSource {
    fn cpu_count(&mut self) -> u32 {
        4
    }

    fn discover(&mut self, mut visit: impl FnMut(Process, &OsStr)) {
        self.discoveries += 1;
        for (process, name) in &self.processes {
            visit(*process, OsStr::new(name));
        }
    }

    fn executable(&mut self, _: Process) -> Option<OsString> {
        None
    }

    fn interpreter_args(&mut self, process: Process, _: u64) -> Vec<OsString> {
        self.command_reads.push(process.pid);
        let entry = if process.pid.as_u32() == 3 {
            "claude"
        } else {
            "server.js"
        };
        vec!["node".into(), entry.into()]
    }

    fn measure(&mut self, pids: impl Iterator<Item = Pid>) -> Vec<Option<Counters>> {
        let pids: Vec<_> = pids.collect();
        let samples = pids
            .iter()
            .map(|pid| self.counters.get(pid).copied())
            .collect();
        self.refreshes.push(pids);
        samples
    }
}

#[test]
fn attributes_descendants_by_nearest_harness_and_keeps_tokencup_separate() {
    let mut fake = FakeSource::default();
    fake.add(1, None, 0, "sample");
    fake.add(2, Some(1), 1, "msedgewebview2.exe");
    fake.add(3, Some(1), 1, "node.exe");
    fake.add(4, Some(3), 1, "codex.exe");
    fake.add(5, Some(3), 2, "build");
    fake.add(6, Some(4), 2, "shell");
    fake.add(7, Some(6), 3, "compiler");
    fake.add(8, None, 3, "claude");
    fake.add(9, None, 0, "Claude");
    fake.add(10, Some(99), 3, "orphaned-shell");
    fake.add(11, Some(8), 2, "child-of-reused-parent-pid");
    fake.add(12, Some(13), 3, "cycle");
    fake.add(13, Some(12), 3, "cycle");
    fake.add(14, Some(2), 3, "WebKit.GPU");

    let mut state = SamplerState::new(Pid::from_u32(1));
    let now = Instant::now();
    let (first, _) = state.sample(&mut fake, now, 10);
    assert!(!first.cpu_ready);
    assert_eq!(first.app_memory_bytes, 17);
    assert_eq!(first.total_memory_bytes, 42);
    assert_eq!(first.harnesses.len(), 3);
    let cli = &first.harnesses[0];
    assert_eq!(
        (
            cli.harness,
            cli.variant.as_deref(),
            cli.processes,
            cli.child_processes
        ),
        (Harness::Claude, None, 2, 1)
    );
    let desktop = &first.harnesses[1];
    assert_eq!(
        (
            desktop.harness,
            desktop.variant.as_deref(),
            desktop.processes
        ),
        (Harness::Claude, Some("Claude 桌面版"), 1)
    );
    let codex = &first.harnesses[2];
    assert_eq!(
        (
            codex.harness,
            codex.processes,
            codex.child_processes,
            codex.child_memory_bytes
        ),
        (Harness::Codex, 1, 2, 13)
    );

    fake.counters.get_mut(&Pid::from_u32(4)).unwrap().cpu_time += Duration::from_secs(5);
    fake.counters.get_mut(&Pid::from_u32(7)).unwrap().cpu_time += Duration::from_secs(1);
    fake.counters.get_mut(&Pid::from_u32(2)).unwrap().cpu_time += Duration::from_secs(1);
    let (second, kind) = state.sample(&mut fake, now + CACHE_AGE, 5010);
    assert_eq!(kind, SampleKind::PidRefresh);
    assert!(second.cpu_ready);
    assert_eq!(second.harnesses[0].harness, Harness::Codex);
    assert_eq!(second.harnesses[0].cpu_percent, 25.0);
    assert_eq!(second.harnesses[0].child_cpu_percent, 5.0);
    assert_eq!(second.total_cpu_percent, 30.0);
    assert_eq!(second.app_cpu_percent, 5.0);

    fake.counters.remove(&Pid::from_u32(6));
    let (third, _) = state.sample(&mut fake, now + CACHE_AGE * 2, 10010);
    assert_eq!(
        third
            .harnesses
            .iter()
            .find(|row| row.harness == Harness::Codex)
            .unwrap()
            .child_processes,
        0
    );
    assert_eq!(state.active.unwrap().tracked.len(), 8);
}

#[test]
fn splits_webview2_descendants_without_changing_tokencup_totals() {
    let mut fake = FakeSource::default();
    fake.add(1, None, 0, "tokencup-desktop.exe");
    fake.add(2, Some(1), 1, "msedgewebview2.exe");
    fake.add(3, Some(2), 2, "MSEDGEWEBVIEW2.EXE");
    fake.add(4, Some(2), 2, "worker.exe");
    fake.add(5, None, 1, "msedgewebview2.exe");
    fake.add(6, Some(1), 2, "codex.exe");
    fake.add(7, Some(6), 3, "msedgewebview2.exe");

    let mut state = SamplerState::new(Pid::from_u32(1));
    let now = Instant::now();
    let (first, _) = state.sample(&mut fake, now, 0);
    assert_eq!(first.app_memory_bytes, 10);
    assert_eq!(first.app_ui_memory_bytes, 5);
    assert_eq!(first.app_ui_cpu_percent, 0.0);
    assert_eq!(first.harnesses[0].child_memory_bytes, 7);
    for pid in [1, 2, 3, 4, 5, 7] {
        fake.counters.get_mut(&Pid::from_u32(pid)).unwrap().cpu_time += Duration::from_secs(1);
    }
    let (next, _) = state.sample(&mut fake, now + CACHE_AGE, 5000);
    assert_eq!(next.app_cpu_percent, 20.0);
    assert_eq!(next.app_ui_cpu_percent, 10.0);
    assert_eq!(next.total_cpu_percent, 5.0);

    fake.counters.remove(&Pid::from_u32(2));
    let (closed, _) = state.sample(&mut fake, now + CACHE_AGE * 2, 10000);
    assert_eq!(closed.app_ui_cpu_percent, 0.0);
    assert_eq!(closed.app_ui_memory_bytes, 0);
    assert_eq!(closed.app_memory_bytes, 1);
}

#[test]
fn caches_by_monotonic_time_and_calls_only_the_expected_source_operations() {
    let mut fake = FakeSource::default();
    fake.add(1, None, 0, "sample");
    fake.add(3, None, 1, "node.exe");
    fake.add(8, None, 1, "python3");
    let mut state = SamplerState::new(Pid::from_u32(1));
    let start = Instant::now();
    let mut pull =
        |fake: &mut FakeSource, elapsed: Duration, ts: i64| state.sample(fake, start + elapsed, ts);

    let (first, kind) = pull(&mut fake, Duration::ZERO, 1000);
    assert_eq!(kind, SampleKind::FullScan);
    assert!(!first.cpu_ready);
    assert_eq!(fake.discoveries, 1);
    assert_eq!(fake.command_reads, [Pid::from_u32(3), Pid::from_u32(8)]);
    assert!(!fake.refreshes[0].contains(&Pid::from_u32(8)));

    let (cached, kind) = pull(&mut fake, CACHE_AGE - Duration::from_millis(1), -5);
    assert_eq!((cached, kind), (first, SampleKind::Cached));
    assert_eq!(fake.refreshes.len(), 1);

    let (second, kind) = pull(&mut fake, CACHE_AGE, -10);
    assert_eq!(kind, SampleKind::PidRefresh);
    assert_eq!(second.ts_ms, -10);
    assert!(second.cpu_ready);
    for secs in [10, 15, 20, 25] {
        assert_eq!(
            pull(&mut fake, Duration::from_secs(secs), 20).1,
            SampleKind::PidRefresh
        );
    }
    assert_eq!(fake.discoveries, 1);

    fake.add(9, Some(3), 2, "node");
    assert_eq!(pull(&mut fake, SCAN_INTERVAL, 30).1, SampleKind::FullScan);
    assert_eq!(fake.discoveries, 2);
    assert_eq!(
        fake.command_reads,
        [Pid::from_u32(3), Pid::from_u32(8), Pid::from_u32(9)]
    );
    assert!(fake.refreshes.last().unwrap().contains(&Pid::from_u32(9)));

    // A read just below idle expiry keeps the baseline; exactly 60 seconds expires it.
    let recent = SCAN_INTERVAL + IDLE_EXPIRY - Duration::from_millis(1);
    assert!(pull(&mut fake, recent, 40).0.cpu_ready);
    assert_eq!(fake.command_reads.len(), 3);
    let (resumed, kind) = pull(&mut fake, recent + IDLE_EXPIRY, 50);
    assert_eq!(kind, SampleKind::FullScan);
    assert!(!resumed.cpu_ready);
    assert_eq!(resumed.total_cpu_percent, 0.0);
    assert_eq!(fake.command_reads.len(), 6);
}

#[test]
fn rejects_reused_pids_during_targeted_refresh_and_reclassifies_them_at_discovery() {
    let mut fake = FakeSource::default();
    fake.add(1, None, 0, "sample");
    fake.add(3, None, 1, "node");
    let mut state = SamplerState::new(Pid::from_u32(1));
    let start = Instant::now();
    state.sample(&mut fake, start, 0);

    let pid = Pid::from_u32(3);
    // A different OS instance can share the discovery timestamp on Windows.
    fake.counters.get_mut(&pid).unwrap().instance = 2;
    let (stale, _) = state.sample(&mut fake, start + CACHE_AGE, 5000);
    assert!(stale.harnesses.is_empty());

    fake.processes.pop();
    fake.add(3, None, 2, "node");
    let (after, _) = state.sample(&mut fake, start + SCAN_INTERVAL, 30000);
    assert_eq!(fake.command_reads, [pid, pid]);
    assert_eq!(after.harnesses[0].processes, 1);
    assert_eq!(after.total_cpu_percent, 0.0);
}
