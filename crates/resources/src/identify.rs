use std::ffi::OsString;

use tokencup_model::Harness;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct HarnessKey(pub Harness, pub Option<&'static str>);

const CLAUDE_DESKTOP: HarnessKey = HarnessKey(Harness::Claude, Some("Claude 桌面版"));

fn basename(value: &str) -> &str {
    value.rsplit(['/', '\\']).next().unwrap_or(value)
}

fn without_exe(value: &str) -> &str {
    value.strip_suffix(".exe").unwrap_or(value)
}

pub(crate) fn is_interpreter(name: &str) -> bool {
    let lower = basename(name).to_ascii_lowercase();
    let stem = without_exe(&lower);
    if matches!(stem, "node" | "nodejs" | "bun" | "deno" | "pythonw") {
        return true;
    }
    stem.strip_prefix("python")
        .is_some_and(|version| version.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

pub(crate) fn needs_executable(name: &str) -> bool {
    matches!(
        without_exe(&basename(name).to_ascii_lowercase()),
        "claude" | "codebuddy"
    )
}

/// Inputs are borrowed only for identification. The result contains fixed labels.
pub(crate) fn identify(name: &str, exe: Option<&str>, cmd: &[OsString]) -> Option<HarnessKey> {
    let name = if name.is_empty() {
        basename(exe?)
    } else {
        basename(name)
    };
    let lower = name.to_ascii_lowercase();
    let stem = without_exe(&lower);
    if is_interpreter(stem) {
        return interpreter_entry(stem, cmd).and_then(identify_entry);
    }

    match stem {
        "claude desktop" | "claude-desktop" => return Some(CLAUDE_DESKTOP),
        "claude" if claude_desktop(name, exe) => return Some(CLAUDE_DESKTOP),
        "codebuddy" if name.starts_with("CodeBuddy") || in_app(exe, "codebuddy") => {
            return Some(HarnessKey(Harness::CodebuddyIde, None));
        }
        _ => {}
    }
    native_harness(stem).map(|harness| HarnessKey(harness, None))
}

fn native_harness(name: &str) -> Option<Harness> {
    Some(match name {
        "claude" => Harness::Claude,
        "codex"
        | "codex-x86_64-pc-windows-msvc"
        | "codex-aarch64-pc-windows-msvc"
        | "codex-x86_64-apple-darwin"
        | "codex-aarch64-apple-darwin"
        | "codex-x86_64-unknown-linux-musl"
        | "codex-aarch64-unknown-linux-musl" => Harness::Codex,
        "agy" | "antigravity" => Harness::Antigravity,
        "kimi" | "kimi-code" | "kimi_cli" => Harness::Kimi,
        "gemini" | "gemini-cli" => Harness::Gemini,
        "opencode" | "opencode-cli" | "opencode-desktop" | "opencode desktop" => Harness::Opencode,
        "copilot" | "copilot-cli" => Harness::Copilot,
        "qoder" | "qodercli" | "qoder-cli" => Harness::Qoder,
        "codebuddy" | "codebuddy-code" => Harness::Codebuddy,
        "codebuddy ide" | "codebuddy-ide" => Harness::CodebuddyIde,
        "workbuddy" => Harness::Workbuddy,
        "zcode" => Harness::Zcode,
        "grok-build" => Harness::Grokbuild,
        "mcode" => Harness::Mcode,
        "dsh" => Harness::Dsh,
        _ => return None,
    })
}

fn in_app(exe: Option<&str>, app: &str) -> bool {
    exe.is_some_and(|path| {
        path.split(['/', '\\'])
            .any(|part| part.to_ascii_lowercase().strip_suffix(".app") == Some(app))
    })
}

fn claude_desktop(name: &str, exe: Option<&str>) -> bool {
    if in_app(exe, "claude") {
        return true;
    }
    let Some(exe) = exe else {
        return matches!(name, "Claude" | "Claude.exe");
    };
    let lower = exe.to_ascii_lowercase();
    let parts = lower.split(['/', '\\']);
    parts.clone().any(|part| {
        part == "claude desktop"
            || part == "anthropicclaude"
            || part.starts_with("anthropicpbc.claude_")
            || part.starts_with("anthropicclaude_")
    }) || parts
        .clone()
        .zip(parts.skip(1))
        .any(|(app, version)| app == "claude" && version.starts_with("app-"))
}

fn interpreter_entry<'a>(interpreter: &str, cmd: &'a [OsString]) -> Option<&'a str> {
    let mut args = cmd.iter().skip(1).map(|arg| arg.to_str());
    while let Some(arg) = args.next() {
        let arg = arg?;
        // `run` is a subcommand for these runtimes. For Node/Python it is a script.
        if arg == "run" && matches!(interpreter, "deno" | "bun") {
            continue;
        }
        if !arg.starts_with('-') {
            return Some(arg);
        }
        if arg == "--" || arg == "-m" && interpreter.starts_with("python") {
            return args.next()?;
        }
        // Only look at an actual entry point, never inline code, preloads, or later arguments.
        if inline_code(arg) {
            return None;
        }
        if option_with_operand(arg) {
            args.next()?;
        }
    }
    None
}

fn option_with_operand(arg: &str) -> bool {
    matches!(
        arg,
        "-r" | "--require"
            | "--import"
            | "--loader"
            | "--experimental-loader"
            | "--conditions"
            | "--env-file"
            | "--env-file-if-exists"
            | "--config"
            | "-C"
            | "-W"
            | "-X"
    )
}

fn inline_code(arg: &str) -> bool {
    arg == "-"
        || ["--eval", "--print", "-e", "-p", "-c"]
            .iter()
            .any(|flag| arg.starts_with(flag))
}

fn identify_entry(entry: &str) -> Option<HarnessKey> {
    let entry = entry.to_ascii_lowercase();
    let parts = entry.split(['/', '\\']);
    for (scope, package) in parts.clone().zip(parts.skip(1)) {
        let matched = match (scope, package) {
            ("@anthropic-ai", "claude-code") => Harness::Claude,
            ("@google", "gemini-cli") => Harness::Gemini,
            ("@openai", "codex") => Harness::Codex,
            ("@github", "copilot") => Harness::Copilot,
            _ => continue,
        };
        return Some(HarnessKey(matched, None));
    }
    let file = basename(&entry);
    let stem = file
        .rsplit_once('.')
        .filter(|(_, ext)| matches!(*ext, "js" | "cjs" | "mjs" | "ts" | "py" | "exe"))
        .map_or(file, |(stem, _)| stem);
    let harness = match stem {
        "pi" if entry.contains("/pi-coding-agent/") => Harness::Pi,
        "omp" if entry.contains("/oh-my-pi/") => Harness::Omp,
        _ => native_harness(stem)?,
    };
    Some(HarnessKey(harness, None))
}
