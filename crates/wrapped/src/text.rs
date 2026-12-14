use std::sync::LazyLock;

use regex::{Captures, Regex};

const GENERATED_PREFIXES: &[&str] = &[
    "<command-name>",
    "<command-message>",
    "<command-args>",
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<local-command-caveat>",
    "Caveat:",
    "<hook_output>",
    "<hook-output>",
    "<system>",
    "<environment_context>",
    "<user_instructions>",
    "# AGENTS.md instructions",
    "<session_context>",
    "<hook_context>",
    "<permissions instructions>",
    "<collaboration_mode>",
    "<subagent_notification>",
    "<task-notification>",
    "<turn_aborted>",
    "<user_shell_command>",
    "This session is being continued from a previous conversation",
];

/// Habit terms. English uses word boundaries; Chinese uses these explicit terms.
const HABITS: &[(&str, &[&str], &[&str])] = &[
    (
        "continue",
        &["继续", "接着"],
        &["go on", "continue", "keep going"],
    ),
    ("thanks", &["谢谢", "感谢"], &["thanks", "thank you", "thx"]),
    ("please", &["请", "麻烦"], &["please", "pls"]),
    ("why", &["为什么", "为啥"], &["why"]),
    ("sorry", &["抱歉", "对不起"], &["sorry"]),
];

// Deliberately omit common ambiguous words like "hell", "ass", and single Han
// characters. Longer variants are matched first and counted once.
const SWEAR_EN_MILD: &[&str] = &[
    "damn",
    "dammit",
    "goddamn",
    "crap",
    "bullcrap",
    "piss",
    "pissed",
    "pissing",
    "dickhead",
    "dumbass",
    "jackass",
    "dipshit",
    "shitshow",
    "screw you",
];
const SWEAR_EN_STRONG: &[&str] = &[
    "fuck",
    "fucked",
    "fucking",
    "fucker",
    "fuckers",
    "fucks",
    "motherfucker",
    "motherfucking",
    "shit",
    "shits",
    "shitty",
    "bullshit",
    "bitch",
    "bitches",
    "bitching",
    "asshole",
    "assholes",
    "bastard",
    "bastards",
    "cunt",
    "cunts",
    "douchebag",
    "shithead",
    "horseshit",
];
const SWEAR_ZH_MILD: &[&str] = &[
    "该死",
    "见鬼",
    "混蛋",
    "蠢货",
    "有病吧",
    "智障",
    "滚蛋",
    "去死",
    "脑残",
    "王八蛋",
];
const SWEAR_ZH_STRONG: &[&str] = &[
    "卧槽",
    "我操",
    "我草",
    "我靠",
    "他妈",
    "踏马",
    "你妈的",
    "妈的",
    "操你妈",
    "草泥马",
    "操蛋",
    "狗屎",
    "傻逼",
    "傻叉",
    "傻屌",
    "屎山",
    "尼玛",
    "狗日的",
];

static GENERATED_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?s)<(?:system-reminder|environment_context|user_instructions|hook_output|hook-output|hook_context|session_context|file_content|file_contents|attached_file|code_selection|output|tool_result)\b[^>]*>.*?(?:</(?:system-reminder|environment_context|user_instructions|hook_output|hook-output|hook_context|session_context|file_content|file_contents|attached_file|code_selection|output|tool_result)\s*>|$)",
    )
});

static PORTABLE_PATHS: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r#"(?i)(?:https?://|file://|ftp://|www\.)[^\s<>"'，。！？、；]+|(?:[A-Z]:[\\/]|\\\\|~[\\/]|(?:\.\.?/)+|/)[^\s<>"'，。！？、；]+|(?:[\pL\pN_.-]+[\\/])+[\pL\pN_.-]+"#,
    )
});

static SECRETS: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r#"(?ix)
        \b(?:password|passwd|pwd|api[_-]?key|access[_-]?token|secret[_-]?key|token|authorization)["']?\s*[:=]\s*(?:bearer\s+)?(?:"[^"]*"|'[^']*'|[^\s,;，。]+)
        | \bbearer\s+[a-z0-9._~+/-]{8,}=*
        | [a-z0-9._%+\-]+@[a-z0-9.\-]+\.[a-z]{2,}
        | (?:sk-|gh[pousr]_|github_pat_|xox[baprs]-|AIza|AKIA|ASIA)[a-z0-9_-]{6,}
        | \b[a-f0-9]{24,}\b
        | [a-z0-9+/_-]{32,}={0,2}
    "#,
    )
});

static HABIT_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    HABITS
        .iter()
        .map(|(_, _, english)| pattern(&format!(r"\b(?:{})\b", english.join("|"))))
        .collect()
});

static SWEAR_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    let alternatives = |a: &[&str], b: &[&str]| {
        let mut words: Vec<_> = a.iter().chain(b).copied().collect();
        words.sort_by_key(|word| std::cmp::Reverse(word.len()));
        words.join("|")
    };
    pattern(&format!(
        r"(?i)(?:\b(?:{})\b|{})",
        alternatives(SWEAR_EN_MILD, SWEAR_EN_STRONG),
        alternatives(SWEAR_ZH_MILD, SWEAR_ZH_STRONG),
    ))
});

fn pattern(expression: &str) -> Regex {
    Regex::new(expression).expect("valid built-in Wrapped pattern")
}

pub(crate) fn human_text(text: &str) -> Option<&str> {
    let mut text = text.trim().trim_start_matches('\u{feff}').trim();
    while text.starts_with("<system-reminder>") {
        text = text.split_once("</system-reminder>")?.1.trim();
    }
    if text.is_empty()
        || GENERATED_PREFIXES
            .iter()
            .any(|prefix| text.starts_with(prefix))
    {
        return None;
    }
    Some(text)
}

pub(crate) fn user_query(text: &str) -> Option<&str> {
    let (_, inner) = text.split_once("<user_query>")?;
    Some(inner.split_once("</user_query>")?.0)
}

pub(crate) fn normalize(text: &str) -> String {
    let snippets = GENERATED_BLOCK.replace_all(text, " ");
    let mut clean = String::new();
    let mut fence = None;
    for line in snippets.lines() {
        // Fences can occur inline in pasted prompts as well as on their own line.
        let mut remainder = line;
        while !remainder.is_empty() {
            if let Some(marker) = fence {
                if let Some((_, following)) = remainder.split_once(marker) {
                    fence = None;
                    remainder = following;
                } else {
                    break;
                }
            } else if let Some((before, marker, after)) = next_fence(remainder) {
                clean.push_str(before);
                clean.push(' ');
                fence = Some(marker);
                remainder = after;
            } else {
                if !code_line(remainder) {
                    clean.push_str(remainder);
                }
                break;
            }
        }
        clean.push(' ');
    }
    // Redact assignments before dropping path-like text so the entire
    // credential is masked even if it contains path separators.
    let clean = mask_secrets(&clean);
    let clean = PORTABLE_PATHS.replace_all(&clean, " ");
    clean.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn next_fence(line: &str) -> Option<(&str, &'static str, &str)> {
    let (index, marker) = ["```", "~~~"]
        .into_iter()
        .filter_map(|marker| Some((line.find(marker)?, marker)))
        .min()?;
    Some((&line[..index], marker, &line[index + marker.len()..]))
}

fn code_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    line.starts_with('\t')
        || line.starts_with("    ")
        || [
            "diff --git ",
            "+++ ",
            "--- ",
            "@@ ",
            "#include ",
            "import ",
            "from ",
            "fn ",
            "def ",
            "const ",
            "let ",
        ]
        .iter()
        .any(|prefix| {
            trimmed.starts_with(prefix)
                && (trimmed.contains(['=', '{', '(', ';'])
                    || matches!(
                        *prefix,
                        "diff --git " | "+++ " | "--- " | "@@ " | "#include "
                    ))
        })
}

pub(crate) fn mask_secrets(text: &str) -> String {
    SECRETS.replace_all(text, "[redacted]").into_owned()
}

pub(crate) fn habit_names(text: &str) -> impl Iterator<Item = &'static str> + '_ {
    HABITS
        .iter()
        .zip(HABIT_PATTERNS.iter())
        .filter_map(move |((name, chinese, _), pattern)| {
            (chinese.iter().any(|term| text.contains(term)) || pattern.is_match(text))
                .then_some(*name)
        })
        .chain(text.ends_with(['?', '？']).then_some("question"))
}

pub(crate) fn swear_words(text: &str) -> impl Iterator<Item = String> + '_ {
    SWEAR_PATTERN
        .find_iter(text)
        .map(|term| masked_word(&term.as_str().to_lowercase()))
}

pub(crate) fn mask_swears(text: &str) -> String {
    SWEAR_PATTERN
        .replace_all(text, |captures: &Captures<'_>| masked_word(&captures[0]))
        .into_owned()
}

fn masked_word(word: &str) -> String {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    if word.is_ascii() {
        let last = chars.next_back();
        format!(
            "{first}{}{}",
            "*".repeat(chars.count()),
            last.unwrap_or('*')
        )
    } else {
        format!("{first}{}", "*".repeat(chars.count()))
    }
}

pub(crate) fn truncate(text: &str, max: usize) -> &str {
    let end = text
        .char_indices()
        .nth(max)
        .map_or(text.len(), |(index, _)| index);
    text[..end].trim()
}

pub(crate) fn fold(text: &str) -> String {
    text.to_lowercase().replace('ß', "ss").replace('ς', "σ")
}
