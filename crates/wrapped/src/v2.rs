//! Year Wrapped aggregates from captured metadata and local usage.

mod usage;

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{Datelike, Timelike};
#[cfg(test)]
use chrono::{Local, TimeZone};
use tokencup_insights::Ctx;
use tokencup_model::{
    Harness, TimeRange, WrappedAutonomy, WrappedAxis, WrappedCode, WrappedPersona, WrappedRun,
    WrappedToolCount, WrappedTools, WrappedWaiting, YearWrapped,
};
use tokencup_store::wrapped::{Edit, SessionKey, Tool, Turn};
use tokencup_store::StoreResult;

use crate::{text::mask_secrets, top_counts};

const MINUTE: i64 = 60_000;
const ACTIVE_GAP: i64 = 5 * MINUTE;
const WAITING_GAP: i64 = 120 * MINUTE;
const AUTONOMY_THRESHOLD: f64 = 10.0;
const NIGHT_THRESHOLD: f64 = 0.20;
const PARALLEL_THRESHOLD: f64 = 0.25;
const VERBOSITY_THRESHOLD: f64 = 120.0;

pub(super) fn populate(ctx: &Ctx<'_>, report: &mut YearWrapped) -> StoreResult<usage::LocalUsage> {
    let calendar = tokencup_insights::ReportCalendar::for_settings(ctx.settings);
    let range = report.recap.range;
    let turns = ctx
        .store
        .wrapped_turns(range, range.from_ms - WAITING_GAP)?;
    let mut records = HashMap::<_, Vec<_>>::new();
    let mut record_range = range;
    for turn in turns.iter().filter(|turn| turn.started_ms >= range.from_ms) {
        records.entry(turn.session.clone()).or_default();
        record_range.to_ms = record_range.to_ms.max(turn.ended_ms.saturating_add(1));
    }

    let mut requests = usage::Requests::default();
    ctx.store
        .wrapped_requests(record_range, |session, ts, model, imported| {
            if let Some(records) = records.get_mut(&session).filter(|_| !imported) {
                records.push(ts);
            }
            if ts < range.to_ms {
                requests.record(session, ts, model, imported, &calendar);
            }
        })?;
    let mut tools = ToolTotals::default();
    ctx.store.wrapped_tools(record_range, |tool| {
        if let Some(records) = records.get_mut(&tool.session) {
            records.push(tool.started_ms);
            records.extend(tool.ended_ms);
        }
        if (range.from_ms..range.to_ms).contains(&tool.started_ms) {
            tools.record(tool);
        }
    })?;
    for records in records.values_mut() {
        records.sort_unstable();
    }

    let captured = TurnTotals::new(turns, &records, range);
    report.capture_since_ms = captured.earliest;
    // Imported-only harnesses cannot contribute captured prompts. A native
    // harness without capture still makes the prompt axes incomplete.
    let prompt_coverage = captured.prompts > 0
        && requests
            .native_harnesses
            .is_subset(&captured.prompt_harnesses);
    if prompt_coverage {
        let longest_run = if let Some(run) = &captured.longest {
            Some(WrappedRun {
                harness: run.session.0,
                session_id: run.session.1.clone(),
                project_name: ctx
                    .store
                    .wrapped_session_project(&run.session)?
                    .map(|name| mask_secrets(&name)),
                started_ms: run.started_ms,
                active_ms: run.active_ms,
                tool_calls: run.tools,
                model_calls: run.models,
            })
        } else {
            None
        };
        report.autonomy = Some(captured.autonomy(longest_run));
    }
    if captured.waiting.you_waited_ms > 0 || captured.waiting.agent_waited_ms > 0 {
        report.waiting = Some(captured.waiting);
    }
    report.tools = tools.finish();
    let facts = ctx.store.wrapped_session_facts(range)?;
    report.session_facts = (!facts.is_empty()).then_some(facts);

    let mut code = CodeTotals::default();
    ctx.store
        .wrapped_edits(range, |edit| code.record(edit, &calendar))?;
    let lines = code.months;
    report.code = code.finish();
    // Imported and archived totals can lack reliable request timestamps.
    let complete_timestamps = requests.native_requests == report.recap.requests;
    // Both persona time axes use only native events. Even one imported
    // bucket used to suppress them for the whole year. The recap's latest
    // timestamp has no provenance, so keep its stricter completeness check.
    report.concurrency = requests.concurrency();
    if !complete_timestamps
        || report.recap.latest_night_ms.is_some_and(|ms| {
            calendar
                .wall_time(ms)
                .is_none_or(|time| (6..22).contains(&time.hour()))
        })
    {
        report.recap.latest_night_ms = None;
        report.recap.latest_night_project = None;
    }
    report.persona_v2 = persona([
        share(captured.tools, captured.prompts).filter(|_| prompt_coverage),
        requests.night_share(),
        report.concurrency.as_ref().map(|value| value.multi_share),
        share(captured.prompt_chars, captured.prompts).filter(|_| prompt_coverage),
    ]);
    Ok(usage::LocalUsage {
        lines,
        model_spans: requests.model_spans,
        edges: requests.edges,
    })
}

pub(super) use usage::{populate_scoped, LocalUsage};

fn share(numerator: u64, denominator: u64) -> Option<f64> {
    if denominator > 0 {
        Some(numerator as f64 / denominator as f64)
    } else {
        None
    }
}

fn persona(values: [Option<f64>; 4]) -> Option<WrappedPersona> {
    if values.iter().flatten().count() < 2 {
        return None;
    }
    let axes: Vec<_> = [
        ("autonomy", AUTONOMY_THRESHOLD, 'A', 'H'),
        ("hours", NIGHT_THRESHOLD, 'N', 'D'),
        ("parallel", PARALLEL_THRESHOLD, 'M', 'S'),
        ("verbosity", VERBOSITY_THRESHOLD, 'V', 'T'),
    ]
    .into_iter()
    .zip(values)
    .map(|((id, threshold, high, low), value)| {
        let score = value.map_or(0.5, |value| value / (value + threshold));
        let letter = if value.is_some() && score >= 0.5 {
            high
        } else {
            low
        };
        WrappedAxis {
            id: id.into(),
            value,
            score,
            letter: letter.into(),
        }
    })
    .collect();
    Some(WrappedPersona {
        code: axes.iter().map(|axis| axis.letter.as_str()).collect(),
        axes,
    })
}

struct Run {
    session: SessionKey,
    active_ms: i64,
    started_ms: i64,
    tools: u32,
    models: u32,
}

struct TurnTotals {
    earliest: Option<i64>,
    longest: Option<Run>,
    prompts: u64,
    prompt_harnesses: HashSet<Harness>,
    prompt_chars: u64,
    tools: u64,
    models: u64,
    interrupted: u32,
    waiting: WrappedWaiting,
}

impl TurnTotals {
    fn new(turns: Vec<Turn>, records: &HashMap<SessionKey, Vec<i64>>, range: TimeRange) -> Self {
        let mut result = Self {
            earliest: None,
            longest: None,
            prompts: 0,
            prompt_harnesses: HashSet::new(),
            prompt_chars: 0,
            tools: 0,
            models: 0,
            interrupted: 0,
            waiting: WrappedWaiting {
                you_waited_ms: 0,
                agent_waited_ms: 0,
                longest_agent_wait_ms: 0,
            },
        };
        let mut previous = None;
        for turn in turns {
            if turn.started_ms >= range.from_ms {
                let session_records = records.get(&turn.session).map_or(&[][..], Vec::as_slice);
                result.record(&turn, session_records, previous.as_ref());
            }
            previous = Some(turn);
        }
        result
    }

    fn record(&mut self, turn: &Turn, records: &[i64], previous: Option<&Turn>) {
        self.earliest = Some(
            self.earliest
                .map_or(turn.started_ms, |old| old.min(turn.started_ms)),
        );
        // A turn reconstructed from requests or tools alone does not give
        // us a prompt to include in per-prompt ratios or waiting totals.
        if turn.prompts == 0 {
            return;
        }
        self.prompts += u64::from(turn.prompts);
        self.prompt_harnesses.insert(turn.session.0);
        self.prompt_chars += turn.prompt_chars;
        self.tools += u64::from(turn.tool_calls);
        self.models += u64::from(turn.model_calls);
        self.interrupted += u32::from(turn.interrupted);
        if let Some(previous) = previous.filter(|p| {
            p.session == turn.session && p.prompts > 0 && (p.model_calls > 0 || p.tool_calls > 0)
        }) {
            let gap = turn.started_ms.saturating_sub(previous.ended_ms);
            if (0..=WAITING_GAP).contains(&gap) {
                self.waiting.agent_waited_ms += gap;
                self.waiting.longest_agent_wait_ms = self.waiting.longest_agent_wait_ms.max(gap);
            }
        }
        let active_ms = active_time(records, turn.started_ms, turn.ended_ms);
        self.waiting.you_waited_ms += active_ms;
        let rank = (active_ms, Reverse(turn.started_ms), Reverse(&turn.session));
        if active_ms > 0
            && self.longest.as_ref().is_none_or(|old| {
                rank > (
                    old.active_ms,
                    Reverse(old.started_ms),
                    Reverse(&old.session),
                )
            })
        {
            self.longest = Some(Run {
                session: turn.session.clone(),
                active_ms,
                started_ms: turn.started_ms,
                tools: turn.tool_calls,
                models: turn.model_calls,
            });
        }
    }

    fn autonomy(&self, longest_run: Option<WrappedRun>) -> WrappedAutonomy {
        WrappedAutonomy {
            prompts: self.prompts,
            tool_calls: self.tools,
            model_calls: self.models,
            longest_run,
            interrupted_turns: self.interrupted,
        }
    }
}

fn active_time(records: &[i64], started_ms: i64, ended_ms: i64) -> i64 {
    let records = &records[records.partition_point(|&ts| ts < started_ms)..];
    records
        .windows(2)
        .take_while(|pair| pair[1] <= ended_ms)
        .map(|pair| pair[1].saturating_sub(pair[0]))
        .filter(|&gap| gap <= ACTIVE_GAP)
        .sum()
}

#[derive(Default)]
struct ToolTotals {
    calls: u64,
    by_name: HashMap<String, WrappedToolCount>,
    commands: HashMap<String, u64>,
    last_failure: Option<(SessionKey, String, u32)>,
    loops: u32,
}

impl ToolTotals {
    fn record(&mut self, tool: Tool) {
        let normalized = normalize_tool(&tool.name);
        let name = normalized.as_ref();
        self.calls += 1;
        let row = self
            .by_name
            .entry(name.into())
            .or_insert_with(|| WrappedToolCount {
                name: name.into(),
                calls: 0,
                failures: 0,
            });
        row.calls += 1;
        if name == "shell" {
            if let Some(command) = tool.command {
                *self.commands.entry(command).or_default() += 1;
            }
        }
        if tool.success != Some(false) {
            self.last_failure = None;
            return;
        }
        row.failures += 1;
        match &mut self.last_failure {
            Some((session, last_name, streak)) if *session == tool.session && last_name == name => {
                *streak += 1;
                self.loops += u32::from(*streak == 3);
            }
            _ => self.last_failure = Some((tool.session, name.into(), 1)),
        }
    }

    fn finish(self) -> Option<WrappedTools> {
        if self.calls == 0 {
            return None;
        }
        let mut top: Vec<_> = self.by_name.into_values().collect();
        let most_failing = top
            .iter()
            .filter(|tool| tool.failures >= 3)
            .max_by_key(|tool| (tool.failures, Reverse(&tool.name)))
            .cloned();
        top.sort_unstable_by(|a, b| b.calls.cmp(&a.calls).then_with(|| a.name.cmp(&b.name)));
        top.truncate(10);
        Some(WrappedTools {
            total_calls: self.calls,
            top,
            top_commands: top_counts(self.commands, 1, 10),
            most_failing,
            failure_loops: self.loops,
        })
    }
}

fn normalize_tool(name: &str) -> Cow<'_, str> {
    if let Some((server, _)) = name
        .strip_prefix("mcp:")
        .and_then(|value| value.split_once('/'))
    {
        return Cow::Borrowed(&name[..4 + server.len()]);
    }
    if let Some((server, _)) = name
        .strip_prefix("mcp__")
        .and_then(|value| value.split_once("__"))
    {
        return Cow::Owned(format!("mcp:{server}"));
    }
    Cow::Borrowed(match name.to_ascii_lowercase().as_str() {
        "bash" | "shell" | "terminal" | "exec" | "exec_command" | "shell_command"
        | "local_shell_call" | "run_command" | "run_shell_command" | "powershell" => "shell",
        "read" | "read_file" | "readfile" | "read_files" | "read_multiple_files" | "view_file" => {
            "read"
        }
        "edit"
        | "write"
        | "multiedit"
        | "apply_patch"
        | "applypatch"
        | "edit_file"
        | "write_file"
        | "replace"
        | "str_replace"
        | "replace_file_content"
        | "multi_replace_file_content" => "edit",
        "search"
        | "grep"
        | "glob"
        | "search_file_content"
        | "find_files"
        | "file_search"
        | "list_directory"
        | "list_dir"
        | "ls"
        | "grep_search"
        | "find_by_name" => "search",
        "web" | "websearch" | "webfetch" | "web_search" | "web_search_call" | "web_fetch"
        | "google_web_search" | "browse_page" | "read_url_content" => "web",
        "agent" | "task" | "subagent" | "subagents" | "spawn_agent" | "send_input"
        | "wait_agent" | "resume_agent" | "close_agent" | "taskoutput" | "taskstop" => "agent",
        "plan" | "todo" | "todowrite" | "todoread" | "todo_write" | "todo_read" | "update_plan"
        | "write_todos" | "enterplanmode" | "exitplanmode" | "taskcreate" | "taskupdate"
        | "tasklist" | "taskget" => "plan",
        _ => name,
    })
}

#[derive(Default)]
struct CodeTotals {
    added: u64,
    removed: u64,
    files: HashMap<(Option<String>, String), u64>,
    languages: HashMap<String, u64>,
    projects: HashMap<String, u64>,
    months: [u64; 12],
}

impl CodeTotals {
    fn record(&mut self, edit: Edit, calendar: &tokencup_insights::ReportCalendar) {
        self.added += edit.added;
        self.removed += edit.removed;
        if let Some(date) = calendar.wall_time(edit.ts_ms) {
            self.months[date.month0() as usize] += edit.added;
        }
        if let Some(language) = edit.extension.as_deref().and_then(language) {
            *self.languages.entry(language.into()).or_default() += edit.added;
        }
        if let Some(project) = &edit.project {
            *self.projects.entry(project.clone()).or_default() += edit.added;
        }
        *self.files.entry((edit.project, edit.path)).or_default() += edit.added + edit.removed;
    }

    fn finish(self) -> Option<WrappedCode> {
        if self.added == 0 && self.removed == 0 {
            return None;
        }
        let files = self.files.len().try_into().unwrap_or(u32::MAX);
        let mut hottest: Vec<_> = self
            .files
            .into_iter()
            .filter_map(|((_, path), count)| {
                Some(tokencup_model::NamedCount {
                    name: file_name(&path)?.into(),
                    count,
                })
            })
            .collect();
        hottest.sort_unstable_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
        hottest.truncate(5);
        Some(WrappedCode {
            lines_added: self.added,
            lines_removed: self.removed,
            files,
            languages: top_counts(self.languages, 1, 8),
            hottest_files: hottest,
            top_projects: top_counts(self.projects, 1, 5)
                .into_iter()
                .map(|mut project| {
                    project.name = mask_secrets(&project.name);
                    project
                })
                .collect(),
        })
    }
}

fn file_name(path: &str) -> Option<&str> {
    // Captures can include either separator, regardless of the host OS.
    let name = Path::new(path.rsplit(['/', '\\']).next()?)
        .file_name()?
        .to_str()?;
    (!name.contains(['/', '\\', ':']) && !name.chars().any(char::is_control)).then_some(name)
}

fn language(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "rs" => "Rust",
        "ts" | "tsx" | "mts" | "cts" => "TypeScript",
        "js" | "jsx" | "mjs" | "cjs" => "JavaScript",
        "md" | "mdx" | "markdown" => "Markdown",
        "py" | "pyi" => "Python",
        "go" => "Go",
        "java" => "Java",
        "kt" | "kts" => "Kotlin",
        "cs" => "C#",
        "c" | "h" => "C",
        "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => "C++",
        "swift" => "Swift",
        "rb" => "Ruby",
        "php" => "PHP",
        "lua" => "Lua",
        "dart" => "Dart",
        "ex" | "exs" => "Elixir",
        "sh" | "bash" | "zsh" | "fish" => "Shell",
        "ps1" | "psd1" | "psm1" => "PowerShell",
        "sql" => "SQL",
        "html" | "htm" => "HTML",
        "css" | "scss" | "sass" | "less" => "CSS",
        "vue" => "Vue",
        "svelte" => "Svelte",
        "json" | "jsonc" => "JSON",
        "yaml" | "yml" => "YAML",
        "toml" => "TOML",
        "xml" | "svg" => "XML",
        _ => return None,
    })
}

#[cfg(test)]
mod profiles;
#[cfg(test)]
mod tests;
