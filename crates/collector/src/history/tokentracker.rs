use super::*;

pub(super) fn row(source: Source, value: &Value) -> Result<Option<Row>, Error> {
    let ts = time(value, &["hour_start"]).ok_or(Error::Unsupported)?;
    let client = string(value, &["source"]).ok_or(Error::Unsupported)?;
    let model = string(value, &["model"]).ok_or(Error::Unsupported)?;
    require_tokens(value, &["input_tokens", "output_tokens"])?;
    let Some(harness) = source.harness(client) else {
        return Ok(None);
    };
    let start = bucket_start(ts, HOUR / 2);
    // Input is non-cached; Codex reasoning is already part of output.
    let mut tokens = usage(value);
    if harness != Harness::Codex {
        tokens.output = tokens.output.saturating_add(tokens.reasoning);
    }
    // The global queue already includes all projects. Project slices would duplicate it.
    Ok(Some(bucket(
        source,
        harness,
        Some(model),
        (start, start + HOUR / 2),
        client,
        tokens,
        true,
    )))
}
