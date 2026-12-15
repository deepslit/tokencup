// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};
use tokencup_collector::history::{Page, Row, Unit};

use super::cursor_key;
use crate::{Store, StoreResult};

const ROUTE_CURSOR: &str = "history.cc_switch.provider_ids";

/// A narrow read-only projection of cc-switch request data. The history
/// adapter still decides which requests were retained and which source wins.
pub struct CcSwitchRoutes {
    conn: Connection,
    app: bool,
    message: bool,
}

impl CcSwitchRoutes {
    /// Opens cc-switch's database read-only. Requests cc-switch has not checkpointed yet are
    /// read from its WAL; none of its files is created, written or deleted.
    pub fn open(path: &Path) -> StoreResult<Option<Self>> {
        let conn = tokencup_sqlite_ro::open(path)?;
        let mut stmt = conn.prepare("SELECT name FROM pragma_table_info('proxy_request_logs')")?;
        let columns = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        let has = |name| columns.iter().any(|column| column == name);
        Ok(has("provider_id").then(|| Self {
            conn,
            app: has("app_type"),
            message: has("message_id"),
        }))
    }

    pub fn page(&self, page: &Page) -> StoreResult<HashMap<String, String>> {
        let app = if self.app { "app_type" } else { "NULL" };
        let request =
            format!("SELECT provider_id, {app} FROM proxy_request_logs WHERE request_id = ?");
        let message = format!(
            "SELECT provider_id, {app} FROM proxy_request_logs
             WHERE data_source = 'proxy' AND message_id = ? AND model = ? AND created_at = ?
             ORDER BY rowid DESC LIMIT 1"
        );
        let mut by_request = self.conn.prepare_cached(&request)?;
        let mut by_message = self
            .message
            .then(|| self.conn.prepare_cached(&message))
            .transpose()?;
        let row_values = |row: &rusqlite::Row<'_>| -> rusqlite::Result<_> {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        };
        let mut result = HashMap::new();
        for row in &page.rows {
            let event = &row.event;
            let route = match (&row.unit, &mut by_message, &row.message_id) {
                (Unit::Message, Some(stmt), Some(message)) => stmt
                    .query_row(
                        params![
                            message,
                            tokencup_model::ServiceTier::split(&event.model).0,
                            event.ts_ms.div_euclid(1_000)
                        ],
                        row_values,
                    )
                    .optional()?,
                _ => native_request_id(row)
                    .map(|request| by_request.query_row([request], row_values).optional())
                    .transpose()?
                    .flatten(),
            };
            if let Some((Some(id), app)) =
                route.filter(|(id, _)| id.as_ref().is_some_and(|id| !id.is_empty()))
            {
                let harness = app
                    .as_deref()
                    .filter(|app| !app.is_empty())
                    .unwrap_or(event.harness.as_str());
                result.insert(event.id.clone(), format!("ccs:{harness}:{id}"));
            }
        }
        Ok(result)
    }
}

fn native_request_id(row: &Row) -> Option<&str> {
    let event = &row.event;
    let (_, tail) = event.id.split_once(':')?;
    let (harness, tail) = tail.split_once(':')?;
    if harness != event.harness.as_str() {
        return None;
    }
    match row.unit {
        Unit::Session { .. } => Some(tail),
        Unit::Bucket { replace: false, .. } => {
            let mut fields = tail.splitn(5, ':');
            (fields.next()? == "bucket").then_some(())?;
            let len = fields.nth(2)?.parse().ok()?;
            fields.next()?.get(len..)?.strip_prefix(':')
        }
        _ => None,
    }
}

impl Store {
    /// Revisit legacy cc-switch pages once through the existing throttled
    /// importer. The committed history candidates remain visible meanwhile.
    pub fn cc_switch_routes_enabled(&self) -> StoreResult<bool> {
        Ok(self.kv_get(ROUTE_CURSOR)?.unwrap_or(false))
    }

    pub fn enable_cc_switch_routes(&mut self) -> StoreResult<()> {
        if self.cc_switch_routes_enabled()? {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM kv WHERE key IN (?1, ?2)",
            params![cursor_key("cc-switch"), super::LEGACY_KEY],
        )?;
        crate::write_kv(&tx, ROUTE_CURSOR, &true)?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::{SubscriptionRoute, UsageFilter};
    use tokencup_collector::history::{Cursor, SOURCES};
    use tokencup_model::{Harness, TimeRange};

    use super::*;

    #[test]
    fn provider_ids_from_cc_switch_override_the_timeline_on_import(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("cc-switch.db");
        let conn = Connection::open(&path)?;
        conn.execute_batch(include_str!("../../../../fixtures/cc-switch/history.sql"))?;
        conn.execute_batch(
            "ALTER TABLE proxy_request_logs ADD COLUMN provider_id TEXT;
             ALTER TABLE proxy_request_logs ADD COLUMN app_type TEXT;
             UPDATE proxy_request_logs SET provider_id = 'relay-record', app_type = 'codex'
             WHERE request_id = 'codex';",
        )?;
        let routes = CcSwitchRoutes {
            conn,
            app: true,
            message: false,
        };
        let adapter = SOURCES[0].adapter(None, Some(&path));
        let detection = adapter.detect()?;
        let mut store = Store::open_in_memory()?;
        store.record_route(Harness::Codex, "official", 1_795_699_999_000)?;
        let cursor = Cursor::default();
        for page in adapter.read_since(&detection, &cursor)? {
            let page = page?;
            let ids = routes.page(&page)?;
            store.apply_history_page_with_routes("cc-switch", page, &cursor, &ids)?;
        }
        let route = SubscriptionRoute::Provider("ccs:codex:relay-record".into());
        let filter = UsageFilter {
            subscription_route: Some(&route),
            ..UsageFilter::default()
        };
        let range = TimeRange {
            from_ms: 1_795_700_000_000,
            to_ms: 1_795_700_001_000,
        };
        let mut events = Vec::new();
        store.for_each_event_in_range(range, filter, |event| events.push(event))?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event.harness, Harness::Codex);
        Ok(())
    }

    #[test]
    fn provider_ids_still_in_the_cc_switch_wal_are_read() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("cc-switch.db");
        Connection::open(&path)?
            .execute_batch(include_str!("../../../../fixtures/cc-switch/history.sql"))?;
        // cc-switch adds the route columns and exits without a checkpoint.
        let writer = Connection::open(&path)?;
        writer.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")?;
        writer.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )?;
        writer.execute_batch(
            "ALTER TABLE proxy_request_logs ADD COLUMN provider_id TEXT;
             ALTER TABLE proxy_request_logs ADD COLUMN app_type TEXT;
             UPDATE proxy_request_logs SET provider_id = 'relay-record', app_type = 'codex'
             WHERE request_id = 'codex';",
        )?;
        drop(writer);
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        assert!(std::fs::metadata(&wal)?.len() > 0);

        let files = || -> std::io::Result<Vec<(std::path::PathBuf, Vec<u8>)>> {
            let mut files = std::fs::read_dir(dir.path())?
                .map(|entry| {
                    let path = entry?.path();
                    Ok((path.clone(), std::fs::read(path)?))
                })
                .collect::<std::io::Result<Vec<_>>>()?;
            files.sort();
            Ok(files)
        };
        let before = files()?;
        let routes = CcSwitchRoutes::open(&path)?.expect("route columns in the WAL");
        let adapter = SOURCES[0].adapter(None, Some(&path));
        let detection = adapter.detect()?;
        let mut ids = HashMap::new();
        for page in adapter.read_since(&detection, &Cursor::default())? {
            ids.extend(routes.page(&page?)?);
        }
        assert!(ids.values().any(|id| id == "ccs:codex:relay-record"));
        drop(routes);
        assert!(files()? == before);

        // After a clean exit: a checkpointed WAL-mode database without sidecars.
        Connection::open(&path)?.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        let before = files()?;
        assert_eq!(before.len(), 1);
        assert!(CcSwitchRoutes::open(&path)?.is_some());
        assert!(files()? == before);
        Ok(())
    }
}
