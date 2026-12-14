use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    CaptureBatch, CapturedEdit, CapturedSessionFact, CapturedTool, CapturedTurn, ErrorKind,
    SessionFactKind, TurnOutcome,
};

/// Classify only fields identified as errors by the surrounding log schema.
pub(crate) fn classify(status: Option<u64>, detail: &str) -> ErrorKind {
    use ErrorKind::*;
    match status {
        Some(429) => return RateLimit,
        Some(529 | 503) => return Overloaded,
        Some(401 | 403) => return Auth,
        Some(408 | 504) => return Timeout,
        _ => {}
    }
    let detail = detail.to_ascii_lowercase();
    let any = |patterns: &[&str]| patterns.iter().any(|pattern| detail.contains(pattern));
    if any(&[
        "context_length_exceeded",
        "context_window_exceeded",
        "contextwindowexceeded",
        "context overflow",
        "context_overflow",
        "context window",
        "prompt is too long",
        "prompt too long",
        "maximum context length",
        "input is too long",
        "too many input tokens",
    ]) {
        ContextOverflow
    } else if any(&[
        "rate limit",
        "rate_limit",
        "ratelimit",
        "usage limit",
        "usagelimit",
        "quota exceeded",
        "resource_exhausted",
        "resource exhausted",
        "too many requests",
        "status 429",
        "api error: 429",
        "http 429",
        "429 too",
    ]) {
        RateLimit
    } else if any(&[
        "overload",
        "capacity",
        "service unavailable",
        "status 529",
        "529 ",
    ]) {
        Overloaded
    } else if any(&[
        "authenticat",
        "unauthorized",
        "unauthenticated",
        "forbidden",
        "invalid api key",
        "invalid_api_key",
        "permission_denied",
        "permission_error",
        "token expired",
        "expired token",
        "status 401",
        "status 403",
        "401 ",
        "403 ",
    ]) {
        Auth
    } else if any(&[
        "timed out",
        "timeout",
        "deadline_exceeded",
        "deadline exceeded",
        "etimedout",
        "status 408",
        "status 504",
    ]) {
        Timeout
    } else if any(&[
        "econn",
        "enotfound",
        "network",
        "connection",
        "socket",
        "dns",
        "tls",
        "proxy",
        "fetch failed",
        "stream disconnected",
        "stream closed",
        "streamdisconnected",
        "broken pipe",
    ]) {
        Network
    } else {
        Other
    }
}

pub(crate) fn error_value(error: &Value) -> ErrorKind {
    if let Some(detail) = error.as_str() {
        return classify(detail.parse().ok(), detail);
    }
    if let Some(blocks) = error.as_array() {
        return blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .map(|text| classify(None, text))
            .find(|kind| *kind != ErrorKind::Other)
            .unwrap_or(ErrorKind::Other);
    }
    let status = [
        "status",
        "statusCode",
        "status_code",
        "http_status_code",
        "code",
    ]
    .iter()
    .find_map(|key| {
        error[key]
            .as_u64()
            .or_else(|| error[key].as_str()?.parse().ok())
    });
    let direct = classify(status, "");
    if direct != ErrorKind::Other {
        return direct;
    }
    // Some providers wrap their API message or expose the kind as a tagged object.
    [
        "type",
        "status",
        "code",
        "name",
        "message",
        "error",
        "errorType",
        "data",
        "cause",
        "codex_error_info",
        "formatted",
    ]
    .iter()
    .map(|key| &error[key])
    .filter(|value| !value.is_null())
    .map(error_value)
    .chain(
        error
            .as_object()
            .filter(|object| object.len() == 1)
            .into_iter()
            .flatten()
            .map(|(key, _)| classify(None, key)),
    )
    .find(|kind| *kind != ErrorKind::Other)
    .unwrap_or(ErrorKind::Other)
}

pub(crate) fn effort(value: &Value) -> Option<String> {
    if let Some(budget) = value.as_u64().filter(|n| (1..=2_000_000).contains(n)) {
        return Some(if budget % 1024 == 0 {
            format!("{}k", budget / 1024)
        } else {
            budget.to_string()
        });
    }
    let value = value.as_str()?;
    let normalized = value.to_ascii_lowercase();
    let valid = matches!(
        normalized.as_str(),
        "none"
            | "off"
            | "minimal"
            | "low"
            | "medium"
            | "high"
            | "xhigh"
            | "extra_high"
            | "max"
            | "maximum"
            | "auto"
            | "adaptive"
            | "enabled"
            | "disabled"
            | "thinking"
    ) || normalized
        .trim_end_matches('k')
        .parse::<u32>()
        .is_ok_and(|n| n > 0 && n <= 2_000_000);
    valid.then(|| value.to_owned())
}

pub(crate) fn text_chars(content: &Value, kind: &str) -> Option<u64> {
    if let Some(text) = content.as_str() {
        return Some(text.chars().count() as u64);
    }
    let mut lengths = content
        .as_array()?
        .iter()
        .filter(|block| block["type"] == kind)
        .filter_map(|block| block["text"].as_str())
        .map(|text| text.chars().count() as u64);
    Some(lengths.next()? + lengths.sum::<u64>())
}

fn metadata_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
}

pub(crate) fn tool_name(name: &str, namespace: Option<&str>) -> String {
    let mcp = name
        .strip_prefix("mcp__")
        .and_then(|name| name.split_once("__"))
        .or_else(|| {
            namespace
                .and_then(|ns| ns.strip_prefix("mcp__"))
                .map(|ns| (ns.trim_end_matches("__"), name))
        });
    if let Some((server, tool)) = mcp.filter(|(s, t)| metadata_name(s) && metadata_name(t)) {
        return format!("mcp:{server}/{tool}");
    }
    match name {
        "bash" | "shell" | "terminal" | "Bash" | "exec_command" | "shell_command"
        | "local_shell_call" | "run_command" | "run_shell_command" => "Bash",
        "edit" | "Edit" | "MultiEdit" | "replace" | "str_replace" | "edit_file" => "Edit",
        "write" | "Write" | "write_file" => "Write",
        "read" | "Read" | "read_file" => "Read",
        "grep" | "Grep" | "search_file_content" => "Grep",
        "glob" | "Glob" => "Glob",
        "apply_patch" | "ApplyPatch" => "apply_patch",
        "web" | "web_search" | "web_search_call" | "WebSearch" | "WebFetch" | "webfetch"
        | "google_web_search" => "web",
        "Agent" | "Task" | "spawn_agent" | "subagent" => "spawn_agent",
        name if metadata_name(name) => name,
        _ => "unknown",
    }
    .to_owned()
}

pub(crate) fn command_head(command: &Value) -> Option<String> {
    if let Some(mut script) = command.as_str() {
        first_command(&mut std::iter::from_fn(|| shell_word(&mut script)), 0).flatten()
    } else {
        first_command(&mut command.as_array()?.iter().map_while(Value::as_str), 0).flatten()
    }
}

/// Keep only normalized metadata from a tool invocation. Some logs encode
/// the arguments as JSON inside a string.
pub(crate) fn tool_from_arguments(id: &str, name: &str, ts: i64, args: &Value) -> CapturedTool {
    let name = tool_name(name, None);
    let decoded = args
        .as_str()
        .and_then(|json| serde_json::from_str::<Value>(json).ok());
    let args = decoded.as_ref().unwrap_or(args);
    let command = if name == "Bash" {
        command_head(args.get("CommandLine").unwrap_or(&args["command"]))
    } else {
        None
    };
    let edits = match name.as_str() {
        "Edit" | "Write" | "replace_file_content" | "multi_replace_file_content" => {
            claude_edits(args)
        }
        "apply_patch" => args["patch"]
            .as_str()
            .or_else(|| args.as_str())
            .map(patch_edits)
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    CapturedTool {
        id: id.into(),
        turn_id: None,
        name,
        started_ms: ts,
        ended_ms: None,
        success: None,
        command,
        edits,
    }
}

fn shell_word<'a>(script: &mut &'a str) -> Option<&'a str> {
    *script = script.trim_start_matches(|c: char| c.is_whitespace() && c != '\n');
    let mut chars = script.char_indices();
    let (_, first) = chars.next()?;
    let mut end = script.len();
    if matches!(first, '&' | '|' | ';' | '\n') {
        end = if matches!(first, '&' | '|') && script.as_bytes().get(1) == Some(&(first as u8)) {
            2
        } else {
            1
        };
    } else {
        let mut quote = None;
        let mut chars = script.char_indices().peekable();
        while let Some((index, ch)) = chars.next() {
            match quote {
                Some(delimiter) if ch == delimiter => quote = None,
                Some('"') if ch == '\\' && chars.peek().is_some_and(|&(_, ch)| ch == '"') => {
                    chars.next();
                }
                Some(_) => {}
                None if matches!(ch, '\\' | '`')
                    && chars.peek().is_some_and(|&(_, next)| {
                        next.is_whitespace() || matches!(next, '&' | '|' | ';' | '\'' | '"')
                    }) =>
                {
                    chars.next();
                }
                None if matches!(ch, '\'' | '"') => quote = Some(ch),
                None if ch.is_whitespace() || matches!(ch, '&' | '|' | ';') => {
                    end = index;
                    break;
                }
                _ => {}
            }
        }
    }
    let (word, rest) = script.split_at(end);
    *script = rest;
    Some(word)
}

// A rejected executable is terminal, while an empty or setup-only script can
// be followed by a separate command in the outer shell.
fn first_command(mut words: &mut dyn Iterator<Item = &str>, depth: u8) -> Option<Option<String>> {
    if depth == 8 {
        return Some(None);
    }
    'segments: while let Some(word) = words.next() {
        if shell_separator(word) {
            continue;
        }
        let executable = word.trim_matches(['\'', '"']).rsplit(['/', '\\']).next()?;
        let lower = executable.to_ascii_lowercase();
        let command = lower.strip_suffix(".exe").unwrap_or(&lower);
        match command {
            "cd" | "pushd" | "export" | "set" => {
                (&mut words).find(|word| shell_separator(word));
            }
            "env" | "sudo" | "time" | "nohup" => {
                let mut options = (&mut words).peekable();
                while let Some(option) = options.next_if(|word| word.starts_with('-')) {
                    if option == "--" {
                        break;
                    }
                    if matches!(
                        (command, option),
                        ("env", "-u" | "--unset" | "-C" | "--chdir")
                            | (
                                "sudo",
                                "-u" | "--user"
                                    | "-g"
                                    | "--group"
                                    | "-h"
                                    | "--host"
                                    | "-C"
                                    | "--close-from"
                                    | "-D"
                                    | "--chdir"
                                    | "-R"
                                    | "--chroot"
                            )
                            | ("time", "-f" | "--format" | "-o" | "--output")
                    ) {
                        options.next();
                    }
                }
                // Keep the peeked command in the iterator as we skip prefixes.
                return first_command(&mut options, depth + 1);
            }
            _ if assignment(word) => {}
            _ => {
                if matches!(command, "bash" | "sh" | "pwsh" | "powershell" | "cmd") {
                    while let Some(option) = words.next() {
                        if shell_separator(option) {
                            break;
                        }
                        let runs_script = match command {
                            "bash" | "sh" => option.strip_prefix('-').is_some_and(|flags| {
                                !flags.starts_with('-') && flags.contains('c')
                            }),
                            "cmd" => option.eq_ignore_ascii_case("/c"),
                            _ => {
                                option.eq_ignore_ascii_case("-Command")
                                    || option.eq_ignore_ascii_case("-c")
                            }
                        };
                        if runs_script {
                            let mut script = words.next()?;
                            if let Some(quoted) = script
                                .strip_prefix('"')
                                .and_then(|word| word.strip_suffix('"'))
                                .or_else(|| {
                                    script
                                        .strip_prefix('\'')
                                        .and_then(|word| word.strip_suffix('\''))
                                })
                            {
                                script = quoted;
                            } else if matches!(command, "pwsh" | "powershell" | "cmd")
                                && !script.contains(char::is_whitespace)
                            {
                                return first_command(
                                    &mut std::iter::once(script).chain(words),
                                    depth + 1,
                                );
                            }
                            let mut inner = std::iter::from_fn(|| shell_word(&mut script));
                            if let Some(name) = first_command(&mut inner, depth + 1) {
                                return Some(name);
                            }
                            (&mut words).find(|word| shell_separator(word));
                            continue 'segments;
                        }
                        if !option.starts_with(['-', '/']) {
                            break;
                        }
                    }
                }
                return Some(private_command_name(word));
            }
        }
    }
    None
}

fn shell_separator(word: &str) -> bool {
    matches!(word, "&&" | "||" | ";" | "|" | "&" | "\n")
}

fn assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        let mut name = name.bytes();
        name.next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
            && name.all(|c| c.is_ascii_alphanumeric() || c == b'_')
    })
}

fn private_command_name(first: &str) -> Option<String> {
    let first = first.trim_matches(['\'', '"']);
    if first.starts_with('-')
        || first.contains(['=', '@', '?'])
        || (first.contains(':') && first.as_bytes().get(1) != Some(&b':'))
    {
        return None;
    }
    let name = first.rsplit(['/', '\\']).next()?;
    (metadata_name(name)
        && !name.starts_with(['.', '-'])
        && ![
            "sk-",
            "ghp_",
            "gho_",
            "ghs_",
            "github_pat_",
            "xoxb-",
            "xoxp-",
            "eyJ",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix)))
    .then(|| name.to_owned())
}

#[cfg(test)]
mod command_tests {
    use serde_json::json;

    use super::command_head;

    #[test]
    fn captures_only_the_first_real_command() {
        for (command, expected) in [
            (json!("cd a && cargo test"), "cargo"),
            (json!("export X=1; pnpm i"), "pnpm"),
            (json!(["bash", "-lc", "cd x && git status"]), "git"),
            (json!("FOO=1 python x.py"), "python"),
            (
                json!("pushd 'a; b'||set FOO=x|env -u FOO sudo -u someone time nohup git status"),
                "git",
            ),
            (json!(r#"sh -c "cd x && cargo test""#), "cargo"),
            (
                json!(["pwsh", "-NoProfile", "-Command", "cd x; dotnet build"]),
                "dotnet",
            ),
            (json!(r#"powershell -Command "cd x; git status""#), "git"),
            (json!("cmd /c cd x && git status"), "git"),
            (
                json!(r#""C:\Program Files\Git\bin\bash.exe" -lc "cd x && git status""#),
                "git",
            ),
            (json!("bash -c 'cd x' unused-arg && git status"), "git"),
            (
                json!(r#"bash --norc -c "cd <fixture> && cargo test""#),
                "cargo",
            ),
            (json!(r"cd synthetic\;extra && git status"), "git"),
        ] {
            assert_eq!(command_head(&command).as_deref(), Some(expected));
        }
        for command in [
            json!("sk-syntheticSecret"),
            json!("github_pat_syntheticSecret"),
            json!("cd x && sk-syntheticSecret || git status"),
            json!(["bash", "-lc", "cd x && eyJSynthetic"]),
            json!("bash -c 'cd x' unused-arg"),
            json!("env FOO=placeholder"),
        ] {
            assert_eq!(command_head(&command), None);
        }
    }
}

pub(crate) fn exit_success(output: &Value) -> Option<bool> {
    for key in ["exit_code", "exitCode", "returncode", "returnCode"] {
        if let Some(code) = output[key].as_i64() {
            return Some(code == 0);
        }
    }
    if output["interrupted"].as_bool() == Some(true) || output["status"] == "failed" {
        return Some(false);
    }
    if let Some(success) = output["success"]
        .as_bool()
        .or_else(|| output["is_error"].as_bool().map(|v| !v))
    {
        return Some(success);
    }
    // Codex's output envelope adds this field before user-controlled stdout.
    output.as_str()?.lines().take(5).find_map(|line| {
        let code = line
            .strip_prefix("Process exited with code ")?
            .trim()
            .parse::<i64>()
            .ok()?;
        Some(code == 0)
    })
}

fn edit(path: &str, added: u64, removed: u64) -> Option<CapturedEdit> {
    if path.is_empty() || path.len() > 4096 || path.chars().any(char::is_control) {
        return None;
    }
    let extension = path
        .rsplit(['/', '\\'])
        .next()?
        .rsplit_once('.')
        .filter(|(stem, ext)| !stem.is_empty() && metadata_name(ext))
        .map(|(_, ext)| ext.to_ascii_lowercase());
    Some(CapturedEdit {
        path: path.to_owned(),
        extension,
        added,
        removed,
    })
}

fn diff_counts<'a>(lines: impl Iterator<Item = &'a str>) -> (u64, u64) {
    lines.fold((0, 0), |(added, removed), line| {
        match line.as_bytes().first() {
            Some(b'+') => (added + 1, removed),
            Some(b'-') => (added, removed + 1),
            _ => (added, removed),
        }
    })
}

pub(crate) fn structured_edits(path: &str, patch: &Value) -> Option<Vec<CapturedEdit>> {
    let hunks = patch.as_array()?;
    let (added, removed) = diff_counts(
        hunks
            .iter()
            .filter_map(|hunk| hunk["lines"].as_array())
            .flatten()
            .filter_map(Value::as_str),
    );
    Some(edit(path, added, removed).into_iter().collect())
}

pub(crate) fn claude_edits(input: &Value) -> Vec<CapturedEdit> {
    let Some(path) = input["file_path"]
        .as_str()
        .or_else(|| input["filePath"].as_str())
        .or_else(|| input["path"].as_str())
    else {
        return Vec::new();
    };
    if let Some(edits) = structured_edits(path, &input["structuredPatch"]) {
        return edits;
    }
    let fields = input["edits"]
        .as_array()
        .map_or(std::slice::from_ref(input), Vec::as_slice);
    let (mut added, mut removed) = (0, 0);
    for field in fields {
        let old = field["old_string"]
            .as_str()
            .or_else(|| field["oldString"].as_str())
            .or_else(|| field["oldText"].as_str())
            .or_else(|| field["old_str"].as_str())
            .unwrap_or("");
        let new = field["new_string"]
            .as_str()
            .or_else(|| field["newString"].as_str())
            .or_else(|| field["newText"].as_str())
            .or_else(|| field["new_str"].as_str())
            .or_else(|| field["content"].as_str())
            .unwrap_or("");
        let leading = old
            .lines()
            .zip(new.lines())
            .take_while(|(a, b)| a == b)
            .count();
        let old = old.lines().skip(leading).collect::<Vec<_>>();
        let new = new.lines().skip(leading).collect::<Vec<_>>();
        let trailing = old
            .iter()
            .rev()
            .zip(new.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        added += (new.len() - trailing) as u64;
        removed += (old.len() - trailing) as u64;
    }
    edit(path, added, removed).into_iter().collect()
}

pub(crate) fn patch_edits(patch: &str) -> Vec<CapturedEdit> {
    let mut files = Vec::new();
    let mut current = None;
    let mut lines = patch
        .lines()
        .skip_while(|line| *line != "*** Begin Patch")
        .skip(1);
    for line in lines.by_ref().take_while(|line| *line != "*** End Patch") {
        if let Some(path) = ["*** Update File: ", "*** Add File: ", "*** Delete File: "]
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix))
        {
            files.extend(current.take());
            current = edit(path, 0, 0);
        } else if let Some(file) = current.as_mut() {
            match line.as_bytes().first() {
                Some(b'+') => file.added += 1,
                Some(b'-') => file.removed += 1,
                _ => {
                    if let Some(path) = line.strip_prefix("*** Move to: ") {
                        current = edit(path, file.added, file.removed);
                    }
                }
            }
        }
    }
    files.extend(current);
    files
}

pub(crate) fn applied_edits(changes: &Value) -> Option<Vec<CapturedEdit>> {
    let changes = changes.as_object()?;
    Some(
        changes
            .iter()
            .filter_map(|(path, change)| {
                let (added, removed) = match change["type"].as_str()? {
                    "add" => (change["content"].as_str()?.lines().count() as u64, 0),
                    "delete" => (0, change["content"].as_str()?.lines().count() as u64),
                    "update" => diff_counts(
                        change["unified_diff"]
                            .as_str()?
                            .lines()
                            .skip_while(|line| !line.starts_with("@@")),
                    ),
                    _ => return None,
                };
                edit(change["move_path"].as_str().unwrap_or(path), added, removed)
            })
            .collect(),
    )
}

pub(crate) fn fact(
    batch: &mut CaptureBatch,
    id: impl Into<String>,
    ts_ms: i64,
    kind: SessionFactKind,
    trigger: Option<&str>,
    duration_ms: Option<u64>,
) {
    let trigger = trigger
        .filter(|value| {
            matches!(
                *value,
                "auto"
                    | "automatic"
                    | "manual"
                    | "user"
                    | "context_limit"
                    | "context_window"
                    | "threshold"
                    | "resume"
                    | "fork"
                    | "idle"
                    | "startup"
            )
        })
        .map(str::to_owned);
    batch.facts.push(CapturedSessionFact {
        id: id.into(),
        ts_ms,
        kind,
        duration_ms,
        trigger,
    });
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Timeline {
    turn: Option<Turn>,
    pending: BTreeMap<String, CapturedTool>,
    recent: VecDeque<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Turn {
    id: String,
    started_ms: i64,
    prompts: u32,
    prompt_chars: u64,
    calls: u32,
    tools: u32,
    model_ms: u64,
    tool_ms: u64,
    tool_start: Option<i64>,
    tool_pending: u32,
    input: Option<i64>,
    output: Option<i64>,
    failed: bool,
    #[serde(default)]
    last_activity_ms: Option<i64>,
}

fn elapsed(start: i64, end: i64) -> u64 {
    end.saturating_sub(start).max(0) as u64
}

impl Timeline {
    pub(crate) fn start(&mut self, id: &str, ts: i64, batch: &mut CaptureBatch) {
        if self.turn.as_ref().is_some_and(|turn| turn.id == id) {
            return;
        }
        let previous_end = self.turn.as_ref().and_then(|turn| turn.last_activity_ms);
        self.finish(previous_end.unwrap_or(ts), None, batch);
        self.turn = Some(Turn {
            id: id.to_owned(),
            started_ms: ts,
            prompts: 0,
            prompt_chars: 0,
            calls: 0,
            tools: 0,
            model_ms: 0,
            tool_ms: 0,
            tool_start: None,
            tool_pending: 0,
            input: Some(ts),
            output: None,
            failed: false,
            last_activity_ms: Some(ts),
        });
    }

    pub(crate) fn has_prompt(&self) -> bool {
        self.turn.as_ref().is_some_and(|turn| turn.prompts != 0)
    }

    pub(crate) fn has_turn(&self) -> bool {
        self.turn.is_some()
    }

    pub(crate) fn prompt(&mut self, chars: u64, ts: i64) {
        self.input(ts);
        if let Some(turn) = self.turn.as_mut() {
            turn.prompts = turn.prompts.saturating_add(1);
            turn.prompt_chars = turn.prompt_chars.saturating_add(chars);
        }
    }

    pub(crate) fn record_model(&mut self, ts: i64, duration_ms: Option<i64>) {
        if let Some(turn) = self.turn.as_mut() {
            turn.calls = turn.calls.saturating_add(1);
            turn.last_activity_ms = turn.last_activity_ms.max(Some(ts));
            turn.model_ms = turn
                .model_ms
                .saturating_add(duration_ms.unwrap_or_default().max(0) as u64);
        }
    }

    pub(crate) fn extra_prompt_chars(&mut self, chars: u64) {
        if let Some(turn) = self.turn.as_mut() {
            turn.prompt_chars = turn.prompt_chars.saturating_add(chars);
        }
    }

    pub(crate) fn recover(&mut self) {
        if let Some(turn) = self.turn.as_mut() {
            turn.failed = false;
        }
    }

    pub(crate) fn input(&mut self, ts: i64) {
        if let Some(turn) = self.turn.as_mut() {
            turn.close_model();
            turn.input = Some(ts);
            turn.last_activity_ms = turn.last_activity_ms.max(Some(ts));
        }
    }

    pub(crate) fn output(&mut self, ts: i64) {
        if let Some(turn) = self
            .turn
            .as_mut()
            .filter(|turn| ts >= turn.input.unwrap_or(turn.started_ms))
        {
            turn.output = turn.output.max(Some(ts));
            turn.last_activity_ms = turn.last_activity_ms.max(Some(ts));
        }
    }

    pub(crate) fn error(&mut self, ts: i64) {
        self.output(ts);
        self.input(ts);
        if let Some(turn) = self.turn.as_mut() {
            turn.failed = true;
        }
    }

    pub(crate) fn preview(&mut self, ts: i64, outcome: TurnOutcome, batch: &mut CaptureBatch) {
        let turn = self.turn.clone();
        self.finish(ts, Some(outcome), batch);
        self.turn = turn;
    }

    pub(crate) fn finish(
        &mut self,
        ts: i64,
        outcome: Option<TurnOutcome>,
        batch: &mut CaptureBatch,
    ) {
        if let Some(mut turn) = self.turn.take() {
            turn.close_model();
            let duration = elapsed(turn.started_ms, ts);
            let tool_ms = turn
                .tool_ms
                .saturating_add(
                    turn.tool_start
                        .filter(|_| outcome == Some(TurnOutcome::Interrupted))
                        .map_or(0, |start| elapsed(start, ts)),
                )
                .min(duration);
            let generation_ms = turn.model_ms.min(duration - tool_ms);
            if turn.prompts > 0 || turn.calls > 0 || turn.tools > 0 {
                batch.turns.push(CapturedTurn {
                    id: turn.id,
                    started_ms: turn.started_ms,
                    ended_ms: ts.max(turn.started_ms),
                    prompts: turn.prompts,
                    prompt_chars: turn.prompt_chars,
                    generation_ms,
                    tool_ms,
                    other_ms: duration - generation_ms - tool_ms,
                    model_calls: turn.calls,
                    tool_calls: turn.tools,
                    outcome: outcome.unwrap_or(if turn.failed {
                        TurnOutcome::Error
                    } else {
                        TurnOutcome::Completed
                    }),
                });
            }
        }
    }

    pub(crate) fn snapshot_tool(&mut self, mut tool: CapturedTool, batch: &mut CaptureBatch) {
        if let Some(end) = tool.ended_ms.take() {
            let success = tool.success.take();
            let id = tool.id.clone();
            self.begin_tool(tool, batch);
            self.end_tool(&id, end, success, None, batch);
        } else if !self.recent.contains(&tool.id) {
            if let Some(turn) = self.turn.as_mut() {
                tool.turn_id = Some(turn.id.clone());
                turn.tools = turn.tools.saturating_add(1);
            }
            self.recent.push_back(tool.id.clone());
            if self.recent.len() > 128 {
                self.recent.pop_front();
            }
            batch.tools.push(tool);
        }
    }

    pub(crate) fn begin_tool(&mut self, mut tool: CapturedTool, batch: &mut CaptureBatch) {
        if self.pending.contains_key(&tool.id) || self.recent.contains(&tool.id) {
            return;
        }
        if let Some(turn) = self.turn.as_mut() {
            tool.turn_id = Some(turn.id.clone());
            turn.tools = turn.tools.saturating_add(1);
            turn.tool_pending = turn.tool_pending.saturating_add(1);
            turn.tool_start = turn.tool_start.or(Some(tool.started_ms));
            turn.last_activity_ms = turn.last_activity_ms.max(Some(tool.started_ms));
        }
        // Bound cursor state even when results are missing from a truncated transcript.
        if self.pending.len() >= 256 {
            if let Some(oldest) = self.pending.values().min_by_key(|old| old.started_ms) {
                let key = oldest.id.clone();
                self.pending.remove(&key);
            }
        }
        self.pending.insert(tool.id.clone(), tool.clone());
        batch.tools.push(tool);
    }

    pub(crate) fn end_tool(
        &mut self,
        id: &str,
        ts: i64,
        success: Option<bool>,
        edits: Option<Vec<CapturedEdit>>,
        batch: &mut CaptureBatch,
    ) -> Option<String> {
        let mut tool = self.pending.remove(id)?;
        tool.ended_ms = Some(ts.max(tool.started_ms));
        tool.success = success;
        if let Some(edits) = edits {
            tool.edits = edits;
        }
        if success == Some(false) {
            tool.edits.clear();
        }
        let name = tool.name.clone();
        if let Some(turn) = self
            .turn
            .as_mut()
            .filter(|turn| tool.turn_id.as_deref() == Some(&turn.id))
        {
            turn.tool_pending = turn.tool_pending.saturating_sub(1);
            if let Some(start) = turn.tool_start {
                turn.tool_ms = turn.tool_ms.saturating_add(elapsed(start, ts));
                turn.tool_start = (turn.tool_pending > 0).then_some(ts.max(start));
            }
            turn.last_activity_ms = turn.last_activity_ms.max(Some(ts));
        }
        self.recent.push_back(id.to_owned());
        if self.recent.len() > 128 {
            self.recent.pop_front();
        }
        batch.tools.push(tool);
        Some(name)
    }
}

impl Turn {
    fn close_model(&mut self) {
        if let Some(end) = self.output.take() {
            self.calls = self.calls.saturating_add(1);
            if let Some(start) = self.input {
                self.model_ms = self.model_ms.saturating_add(elapsed(start, end));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_fixture_errors() {
        let cases: Vec<(String, Value, ErrorKind)> =
            serde_json::from_str(include_str!("../../../fixtures/claude/error-kinds.json"))
                .unwrap();
        for (harness, input, expected) in cases {
            assert_eq!(error_value(&input), expected, "{harness}");
        }
    }
}
