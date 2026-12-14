// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

pub(crate) struct Line<'a> {
    pub(crate) raw: &'a str,
    pub(crate) assignment: Option<(&'a str, &'a str)>,
}

pub(crate) fn lines(mut input: &str) -> Vec<Line<'_>> {
    let mut lines = Vec::new();
    while !input.is_empty() {
        let first_end = input.find('\n').map_or(input.len(), |pos| pos + 1);
        let first = input[..first_end].trim();
        let assignment = first
            .strip_prefix("export")
            .filter(|rest| rest.starts_with(char::is_whitespace))
            .unwrap_or(first)
            .split_once('=')
            .filter(|(key, _)| {
                let key = key.trim();
                !key.is_empty()
                    && key
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
            });
        let mut end = first_end;
        let assignment = assignment.map(|(key, value)| {
            let start = input[..first_end]
                .find('=')
                .map_or(first_end, |pos| pos + 1);
            let tail = input[start..].trim_start_matches([' ', '\t']);
            let value = if let Some(quote) = tail
                .chars()
                .next()
                .filter(|c| matches!(c, '\'' | '"' | '`'))
            {
                if let Some(close) = tail[1..]
                    .match_indices(quote)
                    .map(|(pos, _)| pos + 1)
                    .find(|pos| !tail[..*pos].ends_with('\\'))
                {
                    end = input.len() - tail.len() + close + 1;
                    end = input[end..]
                        .find('\n')
                        .map_or(input.len(), |pos| end + pos + 1);
                    &tail[1..close]
                } else {
                    value.trim()
                }
            } else {
                value.split('#').next().unwrap_or_default().trim()
            };
            (key.trim(), value)
        });
        lines.push(Line {
            raw: &input[..end],
            assignment,
        });
        input = &input[end..];
    }
    lines
}
