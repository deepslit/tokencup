use super::*;

pub(super) fn row(source: Source, value: &Value) -> Result<Option<Row>, Error> {
    let ts = time(value, &["t"]).ok_or(Error::Unsupported)?;
    let agent = string(value, &["agent"]).ok_or(Error::Unsupported)?;
    let model = string(value, &["model"]).ok_or(Error::Unsupported)?;
    let request = string(value, &["rid"]).ok_or(Error::Unsupported)?;
    require_tokens(value, &["in", "out"])?;
    if value.get("handed_on").and_then(Value::as_bool) == Some(true)
        || string(value, &["computer"]).is_some()
    {
        return Ok(None);
    }
    let Some(harness) = source.harness(agent) else {
        return Ok(None);
    };
    // Magpie's input excludes cache. Reasoning is a separate field for
    // Anthropic usage and a breakdown of completion for OpenAI usage.
    let reasoning = number(value, &["reasoning"]);
    let output = number(value, &["out"]);
    let tokens = TokenCounts {
        input: number(value, &["in"]),
        output: if harness == Harness::Claude {
            output.saturating_add(reasoning)
        } else {
            output
        },
        cache_read: number(value, &["cache_read"]),
        cache_write: number(value, &["cache_write"]),
        cache_write_1h: number(value, &["cache_write_1h"]),
        reasoning,
    };
    let message_id = (harness == Harness::Claude)
        .then(|| {
            string(value, &["message_id", "messageId"])
                .or_else(|| request.starts_with("msg_").then_some(request))
        })
        .flatten();
    Ok(Some(if let Some(session) = string(value, &["session"]) {
        Row {
            event: event(
                format!("magpie:{}:{request}", harness.as_str()),
                harness,
                session.into(),
                model,
                ts,
                tokens,
            ),
            unit: Unit::Session { rank: 2 },
            message_id: message_id.map(str::to_owned),
        }
    } else if let Some(message) = message_id {
        message_row(source, model, ts, message, tokens)
    } else {
        let start = bucket_start(ts, HOUR);
        bucket(
            source,
            harness,
            Some(model),
            (start, start + HOUR),
            request,
            tokens,
            false,
        )
    }))
}
