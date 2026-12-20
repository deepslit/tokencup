//! Read the session-log projection of cc-switch's usage database.
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use super::*;
use rusqlite::{params, OptionalExtension, Row as SqlRow};

const TABLE: &str = "proxy_request_logs";
const DAILY: &str = "usage_daily_rollups";

pub(super) fn schema_ok(path: &Path) -> Result<bool, Error> {
    let conn = open_read_only(path)?;
    Ok(has_columns(
        &conn,
        TABLE,
        &[
            "request_id",
            "data_source",
            "session_id",
            "model",
            "created_at",
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_creation_tokens",
            "status_code",
        ],
    )? && (!has_archive(&conn)?
        || has_columns(
            &conn,
            DAILY,
            &[
                "date",
                "app_type",
                "model",
                "input_tokens",
                "output_tokens",
                "cache_read_tokens",
                "cache_creation_tokens",
            ],
        )?))
}

fn has_archive(conn: &rusqlite::Connection) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = ? AND type = 'table')",
        [DAILY],
        |row| row.get(0),
    )?)
}

#[derive(Serialize, Deserialize)]
struct Position {
    rowid: i64,
    request: String,
}

pub(super) fn pages(source: Source, path: &Path, position: Option<&Value>) -> Result<Pages, Error> {
    pages_with_zcode(source, path, position, crate::zcode::ZCodeSource::detect)
}

fn pages_with_zcode(
    source: Source,
    path: &Path,
    position: Option<&Value>,
    detect_zcode: impl Fn() -> Option<crate::zcode::ZCodeSource> + 'static,
) -> Result<Pages, Error> {
    let conn = open_read_only(path)?;
    let has_semantics = has_columns(&conn, TABLE, &["input_token_semantics"])?;
    let has_app = has_columns(&conn, TABLE, &["app_type"])?;
    let has_message = has_columns(&conn, TABLE, &["message_id"])?;
    let last: i64 = conn.query_row(
        "SELECT COALESCE(MAX(rowid), 0) FROM proxy_request_logs",
        [],
        |r| r.get(0),
    )?;
    let mut position: Option<Position> = position
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok());
    if let Some(saved) = &position {
        let request: Option<String> = conn
            .query_row(
                "SELECT request_id FROM proxy_request_logs WHERE rowid = ?",
                [saved.rowid],
                |row| row.get(0),
            )
            .optional()?;
        if !request.is_some_and(|request| !request.is_empty() && request == saved.request) {
            position = None;
        }
    }
    let sql = format!(
        "SELECT rowid, request_id, data_source, session_id, model, created_at,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                {}, status_code, {}, {}
         FROM proxy_request_logs WHERE rowid > ?1 AND rowid <= ?2 ORDER BY rowid LIMIT ?3",
        if has_semantics {
            "input_token_semantics"
        } else {
            "0"
        },
        if has_app { "app_type" } else { "NULL" },
        if has_message { "message_id" } else { "NULL" },
    );
    let has_archive = has_archive(&conn)?;
    // One snapshot per page: a connection kept for the whole import would hold cc-switch's
    // WAL open. Rows cc-switch adds meanwhile get higher rowids than `last` and wait for the
    // next pass, which resumes from the saved position.
    drop(conn);
    let path = path.to_owned();
    let mut detail_complete = false;
    let mut archive = None;
    let mut zcode_roots = None;
    let mut failed = false;
    Ok(Box::new(std::iter::from_fn(move || {
        if failed {
            return None;
        }
        if detail_complete {
            if !has_archive {
                return None;
            }
            let pages = match &mut archive {
                Some(pages) => pages,
                slot => match open_read_only(&path).and_then(|conn| archive_pages(source, &conn)) {
                    Ok(pages) => slot.insert(pages),
                    Err(err) => {
                        failed = true;
                        return Some(Err(err));
                    }
                },
            };
            return pages.next().map(|page| {
                page.map(|mut page| {
                    page.reset = false;
                    page.position = position.as_ref().and_then(|p| serde_json::to_value(p).ok());
                    page
                })
            });
        }
        let mut read = || -> Result<Page, Error> {
            let conn = open_read_only(&path)?;
            let mut statement = conn.prepare(&sql)?;
            let mut records = statement.query(params![
                position.as_ref().map_or(i64::MIN, |p| p.rowid),
                last,
                PAGE_SIZE as i64
            ])?;
            let mut rows = Vec::new();
            let mut scanned = 0;
            let mut skipped = 0;
            while let Some(record) = records.next()? {
                let request: String = record.get(1).unwrap_or_default();
                match decode(source, record, &request) {
                    Ok(Some(mut row)) => {
                        if row.event.harness == Harness::Zcode {
                            let roots = zcode_roots.get_or_insert_with(|| {
                                detect_zcode()
                                    .map(|zcode| zcode.subagent_roots())
                                    .unwrap_or_default()
                            });
                            zcode_parent(&mut row, roots);
                        }
                        rows.push(row);
                    }
                    _ => skipped += 1,
                }
                position = Some(Position {
                    rowid: record.get(0)?,
                    request,
                });
                scanned += 1;
            }
            Ok(Page {
                part: Part::CcSwitch.key(),
                rows,
                position: position
                    .as_ref()
                    .and_then(|pos| serde_json::to_value(pos).ok()),
                skipped,
                reset: false,
                complete: scanned < PAGE_SIZE || position.as_ref().is_some_and(|p| p.rowid >= last),
            })
        };
        let result = read().map(|mut page| {
            detail_complete = page.complete;
            page.complete &= !has_archive;
            page
        });
        failed = result.is_err();
        Some(result)
    })))
}

/// cc-switch keeps the child session of a ZCode subagent request, while the collector
/// counts it in the top-level session. The import does the same, so the collector's rows
/// for that session replace the imported ones instead of leaving a child session claim
/// that no collector row ever covers (counted twice).
fn zcode_parent(row: &mut Row, roots: &std::collections::HashMap<String, String>) {
    if !matches!(row.unit, Unit::Session { .. }) {
        return;
    }
    if let Some(root) = roots.get(&row.event.session_id) {
        row.event.session_id.clone_from(root);
        row.event.is_subagent = true;
    }
}

fn archive_pages(source: Source, conn: &rusqlite::Connection) -> Result<Pages, Error> {
    // cc-switch rolls old detail into local calendar days. Session ids are
    // gone, so the archive fills only the daily shortfall after retained detail.
    let semantics = if has_columns(conn, DAILY, &["input_token_semantics"])? {
        "input_token_semantics"
    } else {
        "0"
    };
    let mut query = conn.prepare(&format!(
        "SELECT date, app_type, model, input_tokens, output_tokens, cache_read_tokens,
                cache_creation_tokens, {semantics} FROM usage_daily_rollups"
    ))?;
    let mut records = query.query([])?;
    let mut totals = std::collections::BTreeMap::<_, TokenCounts>::new();
    let mut skipped = 0;
    while let Some(row) = records.next()? {
        let day: String = row.get(0)?;
        let app: String = row.get(1)?;
        let model: String = row.get(2)?;
        let (Some(span), Some(harness)) = (local_day(&day), source.harness(&app)) else {
            skipped += 1;
            continue;
        };
        let legacy_inclusive = matches!(
            harness,
            Harness::Codex | Harness::Antigravity | Harness::Gemini | Harness::Grokbuild
        );
        let Some(tokens) = read_tokens(row, 3, legacy_inclusive)? else {
            skipped += 1;
            continue;
        };
        if model.is_empty() {
            skipped += 1;
            continue;
        }
        totals
            .entry((harness, span, model))
            .or_default()
            .add(&tokens);
    }
    let rows = totals
        .into_iter()
        .map(|((harness, span, model), tokens)| {
            bucket(source, harness, Some(&model), span, "archive", tokens, true)
        })
        .collect();
    Ok(snapshot(Part::Daily, rows, skipped))
}

fn decode(source: Source, row: &SqlRow<'_>, request: &str) -> rusqlite::Result<Option<Row>> {
    let kind: String = row.get(2)?;
    let proxy = kind == "proxy";
    let harness = if proxy {
        let app: Option<String> = row.get(12)?;
        app.as_deref().and_then(|app| source.harness(app))
    } else {
        source
            .kinds
            .iter()
            .find(|(name, _)| *name == kind)
            .map(|(_, harness)| *harness)
    };
    let Some(harness) = harness else {
        return Ok(None);
    };
    let session: Option<String> = row.get(3)?;
    let model: String = row.get(4)?;
    let seconds: i64 = row.get(5)?;
    use chrono::Datelike;
    let Some(ts) = chrono::DateTime::from_timestamp(seconds, 0)
        .filter(|time| (1..9999).contains(&time.year()) && !model.is_empty() && !request.is_empty())
        .map(|time| time.timestamp_millis())
    else {
        return Ok(None);
    };
    let legacy_inclusive = matches!(harness, Harness::Codex | Harness::Antigravity);
    let Some(tokens) = read_tokens(row, 6, legacy_inclusive)? else {
        return Ok(None);
    };
    let message: Option<String> = row.get(13)?;
    let message_id = if harness == Harness::Claude {
        message.filter(|id| !id.is_empty()).or_else(|| {
            request
                .strip_prefix("session:")
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
        })
    } else {
        None
    };
    let mut result = if !proxy {
        let Some(session) = session.filter(|id| !id.is_empty()) else {
            return Ok(None);
        };
        Row {
            event: event(
                format!("cc-switch:{}:{request}", harness.as_str()),
                harness,
                session,
                &model,
                ts,
                tokens,
            ),
            unit: Unit::Session { rank: 2 },
            message_id,
        }
    } else if let Some(message) = message_id {
        message_row(source, &model, ts, &message, tokens)
    } else {
        let start = bucket_start(ts, HOUR);
        bucket(
            source,
            harness,
            Some(&model),
            (start, start + HOUR),
            request,
            tokens,
            false,
        )
    };
    result.event.is_error = row.get::<_, i64>(11)? >= 400;
    Ok(Some(result))
}

fn read_tokens(
    row: &SqlRow<'_>,
    first: usize,
    legacy_inclusive: bool,
) -> rusqlite::Result<Option<TokenCounts>> {
    let token = |column| {
        row.get::<_, i64>(first + column)
            .map(|value| value.max(0) as u64)
    };
    let input = token(0)?;
    let output = token(1)?;
    let cache_read = token(2)?;
    let cache_write = token(3)?;
    let input = match row.get::<_, i64>(first + 4)? {
        0 if legacy_inclusive => input.checked_sub(cache_read).unwrap_or(input),
        0 | 2 => input,
        1 => input
            .checked_sub(cache_read.saturating_add(cache_write))
            .unwrap_or(input),
        _ => return Ok(None),
    };
    Ok(Some(TokenCounts {
        input,
        output,
        cache_read,
        cache_write,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zcode_subagent_rows_join_the_top_session() {
        let home = tempfile::tempdir().unwrap();
        let database = home.path().join("cli/db/db.sqlite");
        std::fs::create_dir_all(database.parent().unwrap()).unwrap();
        let conn = rusqlite::Connection::open(&database).unwrap();
        conn.execute_batch(include_str!("../../../../fixtures/zcode/usage.sql"))
            .unwrap();
        conn.execute_batch("INSERT INTO session VALUES ('s4','Nested',NULL,1,1,'subagent','s2');")
            .unwrap();
        drop(conn);
        let roots = crate::zcode::ZCodeSource::new(home.path()).subagent_roots();
        assert_eq!(roots.len(), 2);
        let row = |session: &str| Row {
            event: event(
                format!("cc-switch:zcode:zcode_session:{session}"),
                Harness::Zcode,
                session.into(),
                "GLM-5.3",
                1_700_000_000_000,
                TokenCounts {
                    input: 1,
                    ..TokenCounts::default()
                },
            ),
            unit: Unit::Session { rank: 2 },
            message_id: None,
        };
        for (session, expected, subagent) in [
            ("s4", "s1", true),
            ("s2", "s1", true),
            ("s3", "s3", false),
            ("s1", "s1", false),
        ] {
            let mut imported = row(session);
            zcode_parent(&mut imported, &roots);
            assert_eq!(imported.event.session_id, expected, "{session}");
            assert_eq!(imported.event.is_subagent, subagent, "{session}");
        }
    }

    #[test]
    fn cc_switch_zcode_uses_guarded_mappings_and_non_default_zcode_home() {
        let home = tempfile::tempdir().unwrap();
        let zcode_db = home.path().join("cli").join("db").join("db.sqlite");
        std::fs::create_dir_all(zcode_db.parent().unwrap()).unwrap();
        let zconn = rusqlite::Connection::open(&zcode_db).unwrap();
        zconn
            .execute_batch(
                "CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, directory TEXT,
                   time_created INTEGER, time_updated INTEGER, task_type TEXT, parent_id TEXT);
                 INSERT INTO session VALUES
                   ('s1','Root','/work/demo',1,1,'interactive',NULL),
                   ('s2','Sub','/work/demo',1,1,'subagent','s1'),
                   ('s4','Nested',NULL,1,1,'subagent','s2'),
                   ('s3','Fork','/work/demo',1,1,'fork','s1'),
                   ('d1','MissingParent','/work/demo',1,1,'subagent','missing_root'),
                   ('x1','CrossProject','/work/other_repo',1,1,'subagent','s1'),
                   ('c1','CycleA','/work/demo',1,1,'subagent','c2'),
                   ('c2','CycleB','/work/demo',1,1,'subagent','c1'),
                   ('self1','Self','/work/demo',1,1,'subagent','self1');",
            )
            .unwrap();
        drop(zconn);
        let zcode_before = std::fs::read(&zcode_db).unwrap();

        let cc_dir = tempfile::tempdir().unwrap();
        let cc_db = cc_dir.path().join("cc-switch.db");
        let cconn = rusqlite::Connection::open(&cc_db).unwrap();
        cconn
            .execute_batch(
                "CREATE TABLE proxy_request_logs (
                   request_id TEXT, data_source TEXT, session_id TEXT, model TEXT,
                   created_at INTEGER, input_tokens INTEGER, output_tokens INTEGER,
                   cache_read_tokens INTEGER, cache_creation_tokens INTEGER, status_code INTEGER);
                 INSERT INTO proxy_request_logs VALUES
                   ('r_s1','zcode_session','s1','GLM-5.3',1700000001,10,5,0,0,200),
                   ('r_s2','zcode_session','s2','GLM-5.3',1700000002,10,5,0,0,200),
                   ('r_s4','zcode_session','s4','GLM-5.3',1700000003,10,5,0,0,200),
                   ('r_s3','zcode_session','s3','GLM-5.3',1700000004,10,5,0,0,200),
                   ('r_d1','zcode_session','d1','GLM-5.3',1700000005,10,5,0,0,200),
                   ('r_x1','zcode_session','x1','GLM-5.3',1700000006,10,5,0,0,200),
                   ('r_c1','zcode_session','c1','GLM-5.3',1700000007,10,5,0,0,200),
                   ('r_self1','zcode_session','self1','GLM-5.3',1700000008,10,5,0,0,200);",
            )
            .unwrap();
        drop(cconn);
        let cc_before = std::fs::read(&cc_db).unwrap();

        let zcode_home = home.path().as_os_str().to_os_string();
        let rows: Vec<Row> = pages_with_zcode(SOURCES[0], &cc_db, None, move || {
            crate::zcode::ZCodeSource::detect_with(|key| {
                (key == "ZCODE_HOME").then(|| zcode_home.clone())
            })
        })
        .unwrap()
        .flat_map(|page| page.unwrap().rows)
        .collect();

        let by_id: std::collections::HashMap<_, _> = rows
            .into_iter()
            .map(|row| {
                (
                    row.event.id.clone(),
                    (row.event.session_id, row.event.is_subagent),
                )
            })
            .collect();
        assert_eq!(by_id["cc-switch:zcode:r_s1"], ("s1".into(), false));
        assert_eq!(by_id["cc-switch:zcode:r_s2"], ("s1".into(), true));
        assert_eq!(by_id["cc-switch:zcode:r_s4"], ("s1".into(), true));
        assert_eq!(by_id["cc-switch:zcode:r_s3"], ("s3".into(), false));
        assert_eq!(by_id["cc-switch:zcode:r_d1"], ("d1".into(), false));
        assert_eq!(by_id["cc-switch:zcode:r_x1"], ("x1".into(), false));
        assert_eq!(by_id["cc-switch:zcode:r_c1"], ("c1".into(), false));
        assert_eq!(by_id["cc-switch:zcode:r_self1"], ("self1".into(), false));

        // External stores must remain byte-identical with no sidecars created.
        assert_eq!(std::fs::read(&zcode_db).unwrap(), zcode_before);
        assert_eq!(std::fs::read(&cc_db).unwrap(), cc_before);
    }
}
