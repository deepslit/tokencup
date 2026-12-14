//! I/O diagnostic on disposable, generated transcripts. Never opens a real profile.
//! cargo test -p tokencup-store --test claude_checkpoint -- --ignored --nocapture

use std::io::Write;
use std::time::Instant;

use rusqlite::Connection;
use serde_json::json;
use tokencup_collector::claude::ClaudeSource;
use tokencup_model::TimeRange;
use tokencup_store::{sync_indexed_claude, Store};

#[test]
#[ignore = "diagnostic with full WAL checkpoints on temporary, synthetic data"]
fn checkpoint_write_volume() -> Result<(), Box<dyn std::error::Error>> {
    for linked in [false, true] {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("synthetic.db");
        let mut store = Store::open(&db)?;
        let metrics = Connection::open(&db)?;
        let project = dir.path().join("projects/fixture");
        std::fs::create_dir_all(&project)?;
        let mut log = std::fs::File::create(project.join("sample.jsonl"))?;
        let source = ClaudeSource::new(dir.path());
        let page_size: u64 = metrics.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        let checkpoint =
            || metrics.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| r.get::<_, u64>(1));
        checkpoint()?;
        let start = Instant::now();
        let mut frames = 0;
        let mut first = 0;
        let mut last = 0;
        let mut events = 0;
        for pass in 0..120 {
            for n in pass * 12..(pass + 1) * 12 {
                let prompt = linked && n % 24 == 0;
                let parent = (linked && !prompt).then(|| format!("node-{}", n - 1));
                let line = json!({
                    "sessionId": "sample",
                    "timestamp": (chrono::DateTime::UNIX_EPOCH + chrono::Duration::seconds(1_770_000_000 + n)).to_rfc3339(),
                    "uuid": format!("node-{n}"), "parentUuid": parent,
                    "type": if prompt { "user" } else { "assistant" },
                    "message": if prompt { json!({"content":"fixture"}) } else {
                        json!({"id":format!("msg_{n}"),"model":"claude-opus-demo",
                            "content":[{"type":"text","text":"fixture"}],
                            "usage":{"input_tokens":10,"cache_read_input_tokens":35,"output_tokens":20}})
                    }
                });
                writeln!(log, "{line}")?;
                events += u64::from(!prompt);
            }
            let result = sync_indexed_claude(&mut store, &source)?;
            assert!(result.errors.is_empty());
            let written = checkpoint()?;
            frames += written;
            if pass < 10 {
                first += written;
            }
            if pass >= 110 {
                last += written;
            }
        }
        assert_eq!(
            store.event_count(TimeRange {
                from_ms: 0,
                to_ms: i64::MAX
            })?,
            events
        );
        let cursor: u64 = metrics.query_row(
            "SELECT length(parser_state) FROM cursors WHERE key LIKE 'claude:%'",
            [],
            |r| r.get(0),
        )?;
        println!("linked={linked}, requests={events}, input_bytes={}, cursor_bytes={cursor}, WAL_bytes={}, first_10_pages={first}, last_10_pages={last}, elapsed_ms={}", log.metadata()?.len(), frames * (page_size + 24), start.elapsed().as_millis());
    }
    Ok(())
}
