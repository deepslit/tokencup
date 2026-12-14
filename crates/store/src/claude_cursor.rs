use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::value::RawValue;
use tokencup_collector::claude::IndexedCheckpoint;
use tokencup_model::{FileCursor, Harness};

use crate::{put_cursor, Store, StoreResult};

pub(super) fn clear(conn: &Connection, key: &str) -> StoreResult<()> {
    conn.prepare_cached(
        "DELETE FROM claude_cursor_responses
         WHERE cursor_set = (SELECT claude_response_set FROM cursors WHERE key = ?)",
    )?
    .execute([key])?;
    Ok(())
}

pub(super) fn expand(conn: &Connection, cursor: &mut FileCursor) -> StoreResult<()> {
    let Some(json) = cursor.parser_state.as_mut() else {
        return Ok(());
    };
    let mut response_query = conn.prepare_cached(
        "SELECT response_id, state FROM claude_cursor_responses
         WHERE cursor_set = (SELECT claude_response_set FROM cursors WHERE key = ?)",
    )?;
    let mut rows = response_query.query([&cursor.key])?;
    let mut prefix = String::new();
    while let Some(row) = rows.next()? {
        if prefix.is_empty() {
            prefix.push_str("{\"responses\":{");
        } else {
            prefix.push(',');
        }
        let id: String = row.get(0)?;
        let json: String = row.get(1)?;
        prefix.push_str(&serde_json::to_string(&id)?);
        prefix.push(':');
        prefix.push_str(&json);
    }
    if !prefix.is_empty() {
        // Preserve the line reader's trailing checkpoint metadata verbatim.
        if let Some(fields) = json.strip_prefix('{') {
            prefix.push('}');
            if fields != "}" {
                prefix.push(',');
            }
            prefix.push_str(fields);
            *json = prefix;
        }
    }
    Ok(())
}

impl Store {
    pub(super) fn claude_response(
        &self,
        key: &str,
        id: &str,
    ) -> StoreResult<Option<Box<RawValue>>> {
        let json: Option<String> = self
            .conn
            .prepare_cached(
                "SELECT state FROM claude_cursor_responses WHERE response_id = ?2
               AND cursor_set = (SELECT claude_response_set FROM cursors WHERE key = ?1)",
            )?
            .query_row(params![key, id], |row| row.get(0))
            .optional()?;
        Ok(json.map(RawValue::from_string).transpose()?)
    }

    pub(super) fn commit_claude_checkpoint(
        &mut self,
        update: IndexedCheckpoint,
    ) -> StoreResult<()> {
        let IndexedCheckpoint {
            cursor,
            responses,
            reset,
            capture,
        } = update;
        let finish = move |conn: &Connection| {
            let key = cursor.key.clone();
            if reset {
                clear(conn, &key)?;
            }
            put_cursor(conn, cursor)?;
            if !responses.is_empty() {
                conn.prepare_cached(
                    "UPDATE cursors SET claude_response_set = randomblob(16)
                     WHERE key = ? AND claude_response_set IS NULL",
                )?
                .execute([&key])?;
                let set: Vec<u8> = conn
                    .prepare_cached("SELECT claude_response_set FROM cursors WHERE key = ?")?
                    .query_row([&key], |row| row.get(0))?;
                let mut insert = conn.prepare_cached(
                    "INSERT INTO claude_cursor_responses VALUES (?1, ?2, ?3)
                     ON CONFLICT DO UPDATE SET state = excluded.state
                     WHERE state IS NOT excluded.state",
                )?;
                for (id, json) in responses {
                    insert.execute(params![&set, id, json.get()])?;
                }
            }
            Ok(())
        };
        if let Some(capture) = capture {
            return self.write_capture_checkpoint(
                Harness::Claude,
                &capture.session_id,
                &capture.source_id,
                capture.batch,
                false,
                finish,
            );
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        finish(&tx)?;
        Ok(tx.commit()?)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::io::Write;

    use tokencup_collector::claude::ClaudeSource;
    use tokencup_model::{TimeRange, UsageSink, UsageSource};

    use super::*;

    #[test]
    fn unlinked_responses_stay_in_the_index_across_restarts(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("db");
        let project = dir.path().join("projects").join("fixture");
        std::fs::create_dir_all(&project)?;
        let source = ClaudeSource::new(dir.path());
        let path = project.join("sample.jsonl");
        let mut log = std::fs::File::create(&path)?;
        let key = tokencup_collector::common::cursor_key(Harness::Claude, &path);
        for turn in 0..3 {
            for i in 0..200 {
                let id = if turn == 2 { i } else { turn * 200 + i };
                writeln!(
                    log,
                    "{}",
                    serde_json::json!({
                        "type": "assistant", "sessionId": "sample", "uuid": format!("node-{id}"),
                        "timestamp": "2026-01-01T00:00:00Z",
                        "message": { "id": format!("msg_{id}"), "model": "claude-demo",
                            "usage": {"input_tokens":1, "output_tokens":2} }
                    })
                )?;
            }
            let mut store = Store::open(&db)?;
            let stats = crate::sync_indexed_claude(&mut store, &source)?;
            assert!(stats.errors.is_empty());
            let state = store
                .compact_cursor(&key)?
                .and_then(|c| c.parser_state)
                .ok_or("missing cursor")?;
            assert!(state.len() < 4096, "unexpected cursor size {}", state.len());
            assert_eq!(
                store.event_count(TimeRange {
                    from_ms: 0,
                    to_ms: i64::MAX
                })?,
                if turn == 0 { 200 } else { 400 }
            );
        }
        Ok(())
    }

    #[test]
    fn watched_checkpoint_matches_full_pass_for_fragmented_requests() -> StoreResult<()> {
        let dir = tempfile::tempdir()?;
        let projects = dir.path().join("projects");
        let relative = std::path::PathBuf::from("fixture/session.jsonl");
        let path = projects.join(&relative);
        std::fs::create_dir_all(projects.join("fixture"))?;
        let mut log = std::fs::File::create(path)?;
        let full = ClaudeSource::new(dir.path());
        let watched = ClaudeSource::changed_transcripts(projects, BTreeSet::from([relative]));
        let mut standard = Store::open_in_memory()?;
        let mut indexed = Store::open_in_memory()?;
        for line in include_str!("../../../fixtures/claude/request-timing.jsonl").lines() {
            writeln!(log, "{line}")?;
            let full_stats = standard.sync_usage_source(&full, 0)?;
            let indexed_stats = crate::sync_indexed_claude(&mut indexed, &watched)?;
            assert!(full_stats.errors.is_empty() && indexed_stats.errors.is_empty());
        }
        let events = |store: &Store| {
            let mut events = Vec::new();
            store.for_each_event_in_range(
                TimeRange {
                    from_ms: 0,
                    to_ms: i64::MAX,
                },
                crate::UsageFilter::default(),
                |row| events.push(row),
            )?;
            Ok::<_, crate::StoreError>(events)
        };
        let expected = events(&standard)?;
        assert!(!expected.is_empty());
        assert!(expected == events(&indexed)?);
        Ok(())
    }

    #[test]
    fn compact_response_index_survives_restart_and_path_move(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("fixture.db");
        let old = "claude:fixture/old.jsonl";
        let new = "claude:fixture/new.jsonl";
        let cursor = |key: &str, byte_offset| FileCursor {
            key: key.into(),
            byte_offset,
            mtime_ms: 1,
            tail_fingerprint: 0,
            parser_state: Some(r#"{"turns":{},"_observed_len":"0000000000000010"}"#.into()),
        };
        let mut store = Store::open(&path)?;
        store.commit_claude_checkpoint(IndexedCheckpoint {
            cursor: cursor(old, 1),
            responses: [("first".to_owned(), RawValue::from_string("{}".into())?)].into(),
            reset: false,
            capture: None,
        })?;
        store.conn.execute(
            "UPDATE cursors SET key = ?2 WHERE key = ?1",
            params![old, new],
        )?;
        drop(store);
        let mut store = Store::open(&path)?;
        assert!(store.claude_response(new, "first")?.is_some());
        assert!(store
            .compact_cursor(new)?
            .and_then(|c| c.parser_state)
            .is_some_and(|s| !s.contains("responses")));
        let inflated = store.get_cursor(new)?.and_then(|c| c.parser_state).unwrap();
        assert!(inflated.starts_with(r#"{"responses":{"first":{}}"#));
        assert!(inflated.ends_with(r#""_observed_len":"0000000000000010"}"#));
        store.commit_claude_checkpoint(IndexedCheckpoint {
            cursor: cursor(new, 2),
            responses: Default::default(),
            reset: true,
            capture: None,
        })?;
        assert!(store.claude_response(new, "first")?.is_none());
        Ok(())
    }

    #[test]
    fn full_restart_skips_indexed_transcript_and_only_reads_the_append(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use tokencup_collector::common::ReadControl;

        let dir = tempfile::tempdir()?;
        let db = dir.path().join("fixture.db");
        let source = ClaudeSource::new(dir.path());
        let folder = source.watch_roots()[0].join("fixture");
        std::fs::create_dir_all(&folder)?;
        let path = folder.join("fixture.jsonl");
        let lines = include_str!("../../../fixtures/claude/request-timing.jsonl");
        std::fs::write(&path, lines)?;
        let subagents = folder.join("fixture/subagents");
        std::fs::create_dir_all(&subagents)?;
        let agent = subagents.join("agent-fixture.jsonl");
        let agent_lines = include_str!("../../../fixtures/claude/subagent.jsonl");
        std::fs::write(&agent, format!("{agent_lines}\n{{\"partial\":"))?;
        let agent_file = std::fs::File::options().write(true).open(&agent)?;
        let millis = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_780_000_000);
        agent_file.set_modified(millis + std::time::Duration::from_nanos(100))?;
        let mut store = Store::open(&db)?;
        let stats = crate::sync_indexed_claude(&mut store, &source)?;
        assert!(stats.errors.is_empty());
        let key = tokencup_collector::common::cursor_key(Harness::Claude, &path);
        assert!(store
            .get_cursor(&key)?
            .and_then(|c| c.parser_state)
            .is_some_and(|state| state.starts_with("{\"responses\":")));
        drop(store);
        // The persisted cursor uses milliseconds. A rounding change within
        // that millisecond must leave an incomplete record unopened.
        agent_file.set_modified(millis + std::time::Duration::from_nanos(900))?;
        drop(agent_file);

        let mut store = Store::open(&db)?;
        for indexed in [true, false] {
            let (stats, reads) = ReadControl::default().run(|| {
                if indexed {
                    crate::sync_indexed_claude(&mut store, &source)
                } else {
                    crate::sync_live_source(&mut store, &source)
                }
            });
            let stats = stats?;
            assert!(stats.errors.is_empty());
            assert_eq!(
                (
                    stats.files_scanned,
                    stats.files_changed,
                    stats.events_inserted
                ),
                (2, 0, 0)
            );
            assert_eq!(reads.transcript_opens, 0);
        }

        let previous = store.compact_cursor(&key)?.map_or(0, |c| c.byte_offset);
        let mut file = std::fs::OpenOptions::new().append(true).open(&path)?;
        writeln!(file, "\n{{}}")?;
        let (stats, reads) =
            ReadControl::default().run(|| crate::sync_indexed_claude(&mut store, &source));
        assert_eq!(stats?.files_changed, 1);
        assert_eq!(reads.transcript_opens, 1);
        assert!(store
            .compact_cursor(&key)?
            .is_some_and(|c| c.byte_offset > previous));
        drop(file);

        std::fs::write(&path, b"{}\n")?;
        let (stats, reads) =
            ReadControl::default().run(|| crate::sync_indexed_claude(&mut store, &source));
        assert_eq!(stats?.files_changed, 1);
        assert_eq!(reads.transcript_opens, 1);
        assert!(store
            .compact_cursor(&key)?
            .is_some_and(|c| c.byte_offset == 3));
        Ok(())
    }
}
