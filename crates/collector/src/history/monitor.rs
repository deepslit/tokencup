use super::*;

pub(super) fn pages(path: &Path) -> Result<Pages, Error> {
    let value = json(path)?;
    check_version(&value)?;
    let entries = value
        .as_array()
        .or_else(|| value.get("entries").and_then(Value::as_array))
        .ok_or(Error::Unsupported)?;
    let mut rows = Vec::new();
    for entry in entries {
        let ts = time(entry, &["timestamp"]).ok_or(Error::Unsupported)?;
        let model = string(entry, &["model"]).ok_or(Error::Unsupported)?;
        let usage_value = entry.get("usage").unwrap_or(entry);
        check_usage(usage_value)?;
        // Claude separates cached input and exposes output inclusive of thinking.
        let tokens = usage(usage_value);
        let source = SOURCES[3];
        let mut row = if let Some(message) = string(entry, &["message_id"]) {
            message_row(source, model, ts, message, tokens)
        } else {
            let start = bucket_start(ts, HOUR);
            let request = string(entry, &["request_id"])
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{ts}:{}", rows.len()));
            bucket(
                source,
                Harness::Claude,
                Some(model),
                (start, start + HOUR),
                &request,
                tokens,
                false,
            )
        };
        row.event.cwd = string(entry, &["project"])
            .filter(|cwd| Path::new(cwd).is_absolute())
            .map(str::to_owned);
        rows.push(row);
    }
    Ok(snapshot(Part::Monitor, rows, 0))
}
