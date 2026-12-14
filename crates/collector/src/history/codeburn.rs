use super::*;

pub(super) fn pages(source: Source, path: &Path, version: u32) -> Result<Pages, Error> {
    if version != 1 {
        return Err(Error::Unsupported);
    }
    let value = json(path)?;
    check_version(&value)?;
    let mut rows = Vec::new();
    let mut skipped = 0;
    for day in list(&value, "days")? {
        let range = string(day, &["date"])
            .and_then(local_day)
            .ok_or(Error::Unsupported)?;
        let models = day
            .get("models")
            .and_then(Value::as_object)
            .ok_or(Error::Unsupported)?;
        for (model, entry) in models {
            let client = string(entry, &["source", "client", "harness"])
                .or_else(|| string(day, &["source", "client", "harness"]));
            let inferred = if model.starts_with("claude-") {
                "claude"
            } else if model.starts_with("gpt-") {
                "codex"
            } else if model.starts_with("gemini-") {
                "gemini"
            } else {
                ""
            };
            let Some(harness) = source.harness(client.unwrap_or(inferred)) else {
                skipped += 1;
                continue;
            };
            check_usage(entry)?;
            // Daily cache uses the disjoint token fields of its normalized totals.
            rows.push(bucket(
                source,
                harness,
                Some(model),
                range,
                "",
                usage(entry),
                true,
            ));
        }
    }
    Ok(snapshot(Part::Codeburn(version), rows, skipped))
}
