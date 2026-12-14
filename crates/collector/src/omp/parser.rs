// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

/// The fixed-width title slot distinguishes OMP logs in a shared Pi directory.
pub(crate) fn title_slot(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut line = String::new();
    BufReader::new(file.take(4096)).read_line(&mut line).ok()?;
    let entry: serde_json::Value =
        serde_json::from_str(line.trim_start_matches('\u{feff}')).ok()?;
    (entry["type"] == "title").then_some(line)
}

pub(super) fn profile(raw: Option<&str>) -> Option<Option<&str>> {
    let name = raw.unwrap_or_default().trim();
    if name.is_empty() || name == "default" {
        return Some(None);
    }
    let base = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let reserved = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.as_bytes()[3].is_ascii_digit());
    let valid = name.len() <= 64
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
        && !name.ends_with('.')
        && !reserved;
    valid.then_some(Some(name))
}
