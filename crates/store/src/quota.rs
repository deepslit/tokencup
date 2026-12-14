use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use tokencup_model::{Harness, ModelResult, QuotaSink, QuotaSnapshot, QuotaSource};

use crate::plans::{rekey_antigravity_plans, write_observations, PlanObservation};
use crate::{decode_json, finite, Store, StoreError, StoreResult};

pub(crate) fn rekey_codex_rollout_quotas(
    conn: &Connection,
    accounts: &crate::CodexRolloutAccounts,
) -> StoreResult<()> {
    let mut rows = conn.prepare_cached(
        "SELECT id, fetched_ms FROM quota_snapshots WHERE harness = 'codex'
         AND account_key = 'default' AND source = 'session_log'",
    )?;
    let rows = rows
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut update = conn.prepare_cached(
        "UPDATE quota_snapshots SET account_key = ?2, payload = json_set(payload, '$.accountKey', ?2) WHERE id = ?1",
    )?;
    for (id, time) in rows {
        if let Some(key) = accounts.key_at(time) {
            update.execute(params![id, key])?;
        }
    }
    Ok(())
}

const LATEST_PER_ACCOUNT: &str = "FROM (SELECT DISTINCT harness, account_key FROM quota_snapshots
       WHERE harness <> 'codex' OR account_key <> 'default'
          OR NOT EXISTS(SELECT 1 FROM kv WHERE key = 'subscription:codex-rollout-account-repair')) a
     JOIN quota_snapshots q ON q.id = (
         SELECT id FROM quota_snapshots
         WHERE harness = a.harness AND account_key = a.account_key
         ORDER BY fetched_ms DESC, id DESC LIMIT 1
     )";

impl Store {
    /// Latest dated quota plan evidence in a bounded interval.
    pub fn last_claude_quota_plan(
        &self,
        key: &str,
        from_ms: i64,
        before_ms: i64,
    ) -> StoreResult<Option<(i64, String)>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT fetched_ms, payload ->> '$.plan' FROM quota_snapshots
                 WHERE harness = 'claude' AND account_key = ? AND fetched_ms >= ? AND fetched_ms < ?
                   AND CASE WHEN json_valid(payload) THEN
                       COALESCE(payload ->> '$.vendor', 'anthropic') = 'anthropic'
                       AND payload ->> '$.providerId' IS NULL AND payload ->> '$.error' IS NULL
                       AND json_type(payload, '$.plan') = 'text' END
                 ORDER BY fetched_ms DESC, id DESC LIMIT 1",
            )?
            .query_row(params![key, from_ms, before_ms], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?)
    }

    /// Move legacy Antigravity quota rows to the first recognised account.
    /// The marker commits with the rows, even when there is no history to migrate.
    pub fn rekey_legacy_antigravity_quota(&mut self, account_key: &str) -> StoreResult<usize> {
        if account_key.len() != 16 || !account_key.bytes().all(|digit| digit.is_ascii_hexdigit()) {
            return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput).into());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let first = tx.execute(
            "INSERT INTO kv (key, value) VALUES ('antigravity_quota_rekeyed', 'true')
             ON CONFLICT (key) DO NOTHING",
            [],
        )?;
        let moved = if first == 0 {
            0
        } else {
            rekey_antigravity_plans(&tx, account_key)?;
            tx.execute(
                "UPDATE quota_snapshots
                 SET account_key = ?1,
                     payload = CASE WHEN json_type(payload) = 'object'
                                    THEN json_set(payload, '$.accountKey', ?1) END
                 WHERE harness = ?2 AND account_key = 'default'",
                params![account_key, Harness::Antigravity.as_str()],
            )?
        };
        tx.commit()?;
        Ok(moved)
    }

    pub fn quota_first_seen(&self) -> StoreResult<Vec<(Harness, String, i64)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT harness, account_key, MIN(fetched_ms) FROM quota_snapshots
             GROUP BY harness, account_key",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((crate::read_harness(row, 0)?, row.get(1)?, row.get(2)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn latest_quota_per_account(&self) -> StoreResult<Vec<QuotaSnapshot>> {
        let sql =
            format!("SELECT q.payload {LATEST_PER_ACCOUNT} ORDER BY a.harness, a.account_key");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map([], |row| decode_json(row, 0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The latest snapshot of the account with the highest observed usage percentage.
    pub fn tightest_quota_snapshot(&self) -> StoreResult<Option<QuotaSnapshot>> {
        let sql = format!(
            "SELECT q.payload {LATEST_PER_ACCOUNT} WHERE q.max_used_percent IS NOT NULL
             ORDER BY q.max_used_percent DESC, q.fetched_ms DESC, q.id DESC LIMIT 1"
        );
        let snapshot = self
            .conn
            .prepare_cached(&sql)?
            .query_row([], |row| decode_json(row, 0))
            .optional()?;
        Ok(snapshot)
    }

    /// Return snapshots in chronological order starting at the inclusive lower bound.
    pub fn quota_history(
        &self,
        harness: Harness,
        account_key: &str,
        since_ms: i64,
    ) -> StoreResult<Vec<QuotaSnapshot>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT payload FROM quota_snapshots
             WHERE harness = ? AND account_key = ? AND fetched_ms >= ?
             ORDER BY fetched_ms, id",
        )?;
        let rows = stmt.query_map(params![harness.as_str(), account_key, since_ms], |row| {
            decode_json(row, 0)
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn last_successful_quota(
        &self,
        head: &QuotaSnapshot,
    ) -> StoreResult<Option<QuotaSnapshot>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT payload FROM quota_snapshots WHERE harness = ? AND account_key = ?
             AND (payload ->> '$.providerId' IS NOT NULL) = ? AND fetched_ms <= ?
             AND json_valid(payload) AND payload ->> '$.error' IS NULL
             ORDER BY fetched_ms DESC, id DESC LIMIT 1",
            )?
            .query_row(
                params![
                    head.harness.as_str(),
                    head.account_key,
                    head.provider_id.is_some(),
                    head.fetched_ms
                ],
                |row| decode_json(row, 0),
            )
            .optional()?)
    }
}

pub(crate) fn claude_quota_plans(
    conn: &Connection,
    key: &str,
    since_ms: i64,
) -> StoreResult<Vec<(i64, i64, String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, fetched_ms, payload ->> '$.plan' FROM quota_snapshots
         WHERE harness = 'claude' AND account_key = ? AND fetched_ms >= ?
           AND CASE WHEN json_valid(payload) THEN
               COALESCE(payload ->> '$.vendor', 'anthropic') = 'anthropic'
               AND payload ->> '$.providerId' IS NULL AND json_type(payload, '$.plan') = 'text' END",
    )?;
    let rows = stmt.query_map(params![key, since_ms], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn rekey_claude_quota(
    conn: &Connection,
    old: &str,
    new: &str,
    id: Option<i64>,
) -> StoreResult<usize> {
    const UNVERIFIED: &str = " (未确认账号)";
    Ok(conn
        .prepare_cached(
            "UPDATE quota_snapshots
             SET account_key = ?2,
                 payload = json_set(payload, '$.accountKey', ?2, '$.accountLabel',
                   CASE WHEN ?3 IS NULL THEN
                       CASE WHEN substr(payload ->> '$.accountLabel', -length(?4)) = ?4
                            THEN substr(payload ->> '$.accountLabel', 1, -length(?4) + length(payload ->> '$.accountLabel'))
                            ELSE payload ->> '$.accountLabel' END
                   ELSE COALESCE(payload ->> '$.accountLabel', payload ->> '$.plan') || ?4 END)
             WHERE harness = 'claude' AND account_key = ?1 AND (?3 IS NULL OR id = ?3)
               AND CASE WHEN json_valid(payload) THEN
                 COALESCE(payload ->> '$.vendor', 'anthropic') = 'anthropic'
                 AND payload ->> '$.providerId' IS NULL END",
        )?
        .execute(params![old, new, id, UNVERIFIED])?)
}

impl Store {
    pub fn record_quota_with_merge(&mut self, snapshot: QuotaSnapshot) -> StoreResult<bool> {
        let mut maximum: Option<f64> = None;
        for window in &snapshot.windows {
            let percent = finite(window.used_percent, "quota used_percent")?;
            maximum = Some(maximum.map_or(percent, |old| old.max(percent)));
        }
        if let Some(credits) = snapshot.credits_usd {
            finite(credits, "quota credits_usd")?;
        }
        let source = match snapshot.source {
            QuotaSource::Api => "api",
            QuotaSource::SessionLog => "session_log",
            QuotaSource::Cli => "cli",
        };
        let payload = serde_json::to_string(&snapshot).map_err(StoreError::from)?;
        let plan = PlanObservation::from_snapshot(&snapshot);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(StoreError::from)?;
        tx.execute(
            "INSERT INTO quota_snapshots (harness, account_key, fetched_ms, source, payload, max_used_percent)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![snapshot.harness.as_str(), snapshot.account_key, snapshot.fetched_ms,
                    source, payload, maximum],
        ).map_err(StoreError::from)?;
        if let Some(plan) = plan {
            write_observations(&tx, &[plan])?;
        }
        let changed = crate::quota_merges::observe(&tx, &snapshot)?;
        tx.commit().map_err(StoreError::from)?;
        Ok(changed)
    }
}

impl QuotaSink for Store {
    fn record_quota(&mut self, snapshot: QuotaSnapshot) -> ModelResult<()> {
        Ok(self.record_quota_with_merge(snapshot).map(|_| ())?)
    }
}
