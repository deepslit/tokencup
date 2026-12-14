use super::*;

const SESSION_DB: &str = "sessions";

pub(super) fn schema_ok(path: &Path) -> Result<bool, Error> {
    has_columns(
        &open_read_only(path)?,
        SESSION_DB,
        &["session_key", "entry_json"],
    )
}

pub(super) fn sql_pages(source: Source, path: &Path) -> Result<Pages, Error> {
    let conn = open_read_only(path)?;
    // Validate the archive before replacing its previous snapshot.
    let mut query = conn.prepare("SELECT entry_json FROM sessions ORDER BY session_key")?;
    let mut entries = query.query([])?;
    let mut rows = Vec::new();
    let mut skipped = 0;
    while let Some(entry) = entries.next()? {
        let payload: String = entry.get(0)?;
        let payload = serde_json::from_str(&payload).map_err(|_| Error::Unsupported)?;
        if !session(source, &payload, &mut rows)? {
            skipped += 1;
        }
    }
    Ok(snapshot(Part::SessionsSql, rows, skipped))
}

pub(super) fn json_pages(source: Source, path: &Path) -> Result<Pages, Error> {
    let value = json(path)?;
    check_version(&value)?;
    let mut rows = Vec::new();
    let mut skipped = 0;
    for entry in list(&value, "sessions")? {
        if !session(source, entry, &mut rows)? {
            skipped += 1;
        }
    }
    Ok(snapshot(Part::SessionsJson, rows, skipped))
}

fn session(source: Source, value: &Value, rows: &mut Vec<Row>) -> Result<bool, Error> {
    let totals = value
        .pointer("/periods/allTime")
        .ok_or(Error::Unsupported)?;
    let client = string(value, &["client"])
        .or_else(|| string(totals, &["client"]))
        .ok_or(Error::Unsupported)?;
    let Some(harness) = source.harness(client) else {
        return Ok(false);
    };
    let session = if harness == Harness::Codex {
        string(value, &["nativeSessionId"]).or_else(|| string(totals, &["nativeSessionId"]))
    } else {
        None
    }
    .or_else(|| string(value, &["sessionId"]).or_else(|| string(totals, &["sessionId"])))
    .ok_or(Error::Unsupported)?;
    let ts = time(totals, &["lastUsedAt", "startedAt"])
        .or_else(|| time(value, &["lastUsedAt", "startedAt"]))
        .ok_or(Error::Unsupported)?;
    let models = field(totals, &["models"]).or_else(|| field(value, &["models"]));
    let mut push = |model: &str, tokens: TokenCounts| {
        let id = format!(
            "token-monitor:{}:{}:{session}:{model}",
            harness.as_str(),
            session.len()
        );
        rows.push(Row {
            event: event(id, harness, session.into(), model, ts, tokens),
            unit: Unit::Session { rank: 3 },
            message_id: None,
        });
    };
    let token_value = totals.get("tokens").unwrap_or(totals);
    // Token Monitor reports non-cached input and reasoning inside output.
    if let Some(models) = models
        .and_then(Value::as_object)
        .filter(|models| !models.is_empty())
    {
        for (model, value) in models {
            let value = value.get("tokens").unwrap_or(value);
            check_usage(value)?;
            push(model, usage(value));
        }
    } else {
        check_usage(token_value)?;
        let model = string(totals, &["model"])
            .or_else(|| models.and_then(Value::as_array)?.first()?.as_str())
            .unwrap_or("unknown");
        push(model, usage(token_value));
    }
    Ok(true)
}

pub(super) fn daily_pages(source: Source, path: &Path) -> Result<Pages, Error> {
    let value = json(path)?;
    check_version(&value)?;
    let mut rows = Vec::new();
    let mut skipped = 0;
    for day in list(&value, "days")? {
        let range = string(day, &["date"])
            .and_then(local_day)
            .ok_or(Error::Unsupported)?;
        if let Some(clients) = day.get("clients").and_then(Value::as_object) {
            for (client, totals) in clients {
                if !daily_client(source, client, totals, range, &mut rows)? {
                    skipped += 1;
                }
            }
        } else {
            let client = string(day, &["client"]).ok_or(Error::Unsupported)?;
            if !daily_client(source, client, day, range, &mut rows)? {
                skipped += 1;
            }
        }
    }
    Ok(snapshot(Part::Daily, rows, skipped))
}

fn daily_client(
    source: Source,
    client: &str,
    value: &Value,
    range: (i64, i64),
    rows: &mut Vec<Row>,
) -> Result<bool, Error> {
    let Some(harness) = source.harness(client) else {
        return Ok(false);
    };
    if let Some(models) = value.get("models").and_then(Value::as_object) {
        for (model, tokens) in models {
            let tokens = tokens.get("tokens").unwrap_or(tokens);
            check_usage(tokens)?;
            rows.push(bucket(
                source,
                harness,
                Some(model),
                range,
                "",
                usage(tokens),
                true,
            ));
        }
    } else {
        let tokens = value.get("tokens").unwrap_or(value);
        check_usage(tokens)?;
        rows.push(bucket(
            source,
            harness,
            string(value, &["model"]),
            range,
            "",
            usage(tokens),
            true,
        ));
    }
    Ok(true)
}
