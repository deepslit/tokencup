use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use tokencup_model::Harness;

use crate::{read_harness, Store, StoreResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountLogin {
    pub harness: Harness,
    pub account_key: String,
    pub from_ms: i64,
    pub to_ms: Option<i64>,
}

pub struct CodexRolloutAccounts {
    keys: BTreeSet<String>,
    logins: Vec<AccountLogin>,
}

impl CodexRolloutAccounts {
    pub fn sole_key(&self) -> Option<&str> {
        if self.keys.len() == 1 {
            self.keys.first().map(String::as_str)
        } else {
            None
        }
    }

    pub fn key_at(&self, time_ms: i64) -> Option<&str> {
        if let Some(key) = self.sole_key() {
            return Some(key);
        }
        self.logins
            .iter()
            .rev()
            .find(|login| login.from_ms <= time_ms)
            .filter(|login| login.to_ms.is_none_or(|end| time_ms < end))
            .map(|login| login.account_key.as_str())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

impl Store {
    pub fn record_claude_credential_login(
        &mut self,
        profile: &str,
        active: &str,
        credential_ms: i64,
    ) -> StoreResult<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = repair_claude_login_boundary(&tx, profile, active, credential_ms, true)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Record the latest observation. Each supplied key is a quota account hash.
    /// A missing key closes the current interval on logout.
    pub fn record_account_login(
        &mut self,
        harness: Harness,
        account_key: Option<&str>,
        observed_ms: i64,
    ) -> StoreResult<bool> {
        let harness = harness.as_str();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let latest = tx
            .query_row(
                "SELECT id, account_key, from_ms, to_ms FROM account_logins
                 WHERE harness = ? ORDER BY from_ms DESC, id DESC LIMIT 1",
                [harness],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                    ))
                },
            )
            .optional()?;
        let open = latest.as_ref().filter(|(_, _, _, to_ms)| to_ms.is_none());
        if open.map(|(_, key, _, _)| key.as_str()) == account_key {
            return Ok(false);
        }
        // A wall-clock adjustment must not create an overlap or a negative interval.
        let boundary = latest.as_ref().map_or(observed_ms, |(_, _, from, to)| {
            observed_ms.max(to.unwrap_or(*from))
        });
        if let Some((id, _, _, _)) = open {
            tx.execute(
                "UPDATE account_logins SET to_ms = ? WHERE id = ?",
                params![boundary, id],
            )?;
        }
        if let Some(key) = account_key {
            tx.execute(
                "INSERT INTO account_logins (harness, account_key, from_ms) VALUES (?, ?, ?)",
                params![harness, key, boundary],
            )?;
        }
        // Events can already exist beyond the login boundary. Record the
        // earliest affected instant and leave the scan to the sync worker.
        mark_login_dirty(&tx, harness, boundary)?;
        tx.commit()?;
        Ok(true)
    }

    pub fn account_logins(&self) -> StoreResult<Vec<AccountLogin>> {
        read_logins(&self.conn)
    }

    /// Local subscription attribution also has dated Antigravity identity
    /// observations from successful CLI quota reads. Seek from switch to switch
    /// so repeated quota readings do not enlarge the attribution timeline.
    pub fn usage_account_logins(&self) -> StoreResult<Vec<AccountLogin>> {
        let mut logins = self.account_logins()?;
        let mut keys = self.conn.prepare_cached(
            "SELECT DISTINCT account_key FROM quota_snapshots
             WHERE harness='antigravity' AND account_key NOT IN ('', 'default')",
        )?;
        let keys = keys
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut next = self.conn.prepare_cached(
            "SELECT fetched_ms, id FROM quota_snapshots
             WHERE harness='antigravity' AND account_key=?1 AND (fetched_ms,id)>(?2,?3)
               AND source='cli' AND max_used_percent IS NOT NULL
               AND CASE WHEN json_valid(payload) THEN payload ->> '$.error' IS NULL
                 AND payload ->> '$.providerId' IS NULL
                 AND COALESCE(payload ->> '$.vendor', 'google')='google' END
             ORDER BY fetched_ms,id LIMIT 1",
        )?;
        let mut changes = BTreeMap::new();
        let mut position = (i64::MIN, 0);
        let mut previous = None;
        loop {
            let mut earliest = None;
            for key in keys.iter().filter(|key| Some(*key) != previous) {
                let found = next
                    .query_row(params![key, position.0, position.1], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                    })
                    .optional()?;
                if let Some(found) = found {
                    if earliest.is_none_or(|(at, _)| found < at) {
                        earliest = Some((found, key));
                    }
                }
            }
            let Some((at, key)) = earliest else { break };
            changes.insert(at.0, Some(key.clone()));
            position = at;
            previous = Some(key);
        }
        if changes.is_empty() {
            return Ok(logins);
        }

        // Local identity changes give a boundary even between quota polls.
        // At the same instant, the directly observed login takes precedence.
        let harness = Harness::Antigravity;
        logins.retain(|row| {
            if row.harness != harness {
                return true;
            }
            if !matches!(row.account_key.as_str(), "" | "default") {
                changes.insert(row.from_ms, Some(row.account_key.clone()));
                if let Some(end) = row.to_ms {
                    changes.insert(end, None);
                }
            }
            false
        });
        let mut active: Option<AccountLogin> = None;
        for (at, key) in changes {
            if active.as_ref().map(|row| &row.account_key) == key.as_ref() {
                continue;
            }
            if let Some(mut old) = active.take() {
                old.to_ms = Some(at);
                logins.push(old);
            }
            active = key.map(|account_key| AccountLogin {
                harness,
                account_key,
                from_ms: at,
                to_ms: None,
            });
        }
        logins.extend(active);
        Ok(logins)
    }

    pub fn codex_rollout_accounts(&self) -> StoreResult<CodexRolloutAccounts> {
        codex_rollout_accounts(&self.conn)
    }
}

/// Keep the credential sign-in as the switch boundary, including for intervals
/// a previous version opened when it first saw the provisional login.
pub(crate) fn repair_claude_login_boundary(
    conn: &Connection,
    profile: &str,
    active: &str,
    since: i64,
    allow_new: bool,
) -> StoreResult<bool> {
    if profile == active || since <= 0 {
        return Ok(false);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT id, account_key, from_ms, to_ms FROM account_logins
         WHERE harness = 'claude' ORDER BY from_ms, id",
    )?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<i64>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let at = rows.partition_point(|row| row.2 < since);
    let prior = at.checked_sub(1).and_then(|i| rows.get(i));
    let next = rows.get(at);
    if prior.is_some_and(|(_, key, _, end)| key != profile && end.is_none_or(|end| end > since)) {
        return Ok(false);
    }
    let mut changed = false;
    if let Some((id, _, start, _)) = next.filter(|(_, key, _, _)| key == active) {
        if *start > since {
            conn.execute(
                "UPDATE account_logins SET from_ms = ? WHERE id = ?",
                params![since, id],
            )?;
            changed = true;
        }
    } else if allow_new && next.is_none() {
        conn.execute(
            "INSERT INTO account_logins (harness, account_key, from_ms) VALUES ('claude', ?, ?)",
            params![active, since],
        )?;
        changed = true;
    } else if let Some((id, key, _, None)) = next.filter(|_| allow_new && at + 1 == rows.len()) {
        if key != profile {
            return Ok(false);
        }
        conn.execute(
            "UPDATE account_logins SET account_key = ?, from_ms = ? WHERE id = ?",
            params![active, since, id],
        )?;
        changed = true;
    } else {
        return Ok(false);
    }

    let boundary = if let Some((id, _, _, _)) =
        prior.filter(|(_, key, _, end)| key == profile && end.is_none_or(|end| end > since))
    {
        conn.execute(
            "UPDATE account_logins SET to_ms = ? WHERE id = ?",
            params![since, id],
        )?;
        changed = true;
        since
    } else if prior.is_none() {
        conn.execute(
            "INSERT INTO account_logins (harness, account_key, from_ms, to_ms)
             VALUES ('claude', ?, 0, ?)",
            params![profile, since],
        )?;
        changed = true;
        0
    } else {
        since
    };
    if changed {
        mark_login_dirty(conn, "claude", boundary)?;
    }
    Ok(changed)
}

pub(crate) fn codex_rollout_accounts(conn: &Connection) -> StoreResult<CodexRolloutAccounts> {
    // Explicit third-party quota keys are not Codex logins. Historical login
    // intervals and official plan/quota evidence can all establish an account.
    let mut known = conn.prepare_cached(
        "WITH official(key) AS (
             SELECT account_key FROM plan_history
               WHERE harness = 'codex' AND vendor = 'openai' AND source IN (1, 4)
             UNION SELECT account_key FROM quota_snapshots WHERE harness = 'codex'
               AND account_key NOT IN ('', 'default')
               AND CASE WHEN json_valid(payload) THEN payload ->> '$.providerId' IS NULL
                 AND COALESCE(payload ->> '$.vendor', 'openai') = 'openai' END
         ), providers(key) AS (
             SELECT account_key FROM quota_snapshots WHERE harness = 'codex'
               AND account_key NOT IN ('', 'default')
               AND CASE WHEN json_valid(payload) THEN payload ->> '$.providerId' IS NOT NULL
                 OR COALESCE(payload ->> '$.vendor', 'openai') <> 'openai' END
         )
         SELECT key FROM official WHERE key NOT IN ('', 'default')
         UNION SELECT account_key FROM account_logins WHERE harness = 'codex'
           AND account_key NOT IN ('', 'default') AND account_key NOT IN (SELECT key FROM providers)",
    )?;
    let keys = known
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<BTreeSet<String>>>()?;
    let logins = read_logins(conn)?
        .into_iter()
        .filter(|login| login.harness == Harness::Codex && keys.contains(&login.account_key))
        .collect();
    Ok(CodexRolloutAccounts { keys, logins })
}

fn read_logins(conn: &Connection) -> StoreResult<Vec<AccountLogin>> {
    let mut stmt = conn.prepare_cached(
        "SELECT harness, account_key, from_ms, to_ms FROM account_logins
             ORDER BY harness, from_ms, id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(AccountLogin {
            harness: read_harness(row, 0)?,
            account_key: row.get(1)?,
            from_ms: row.get(2)?,
            to_ms: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn mark_login_dirty(conn: &Connection, harness: &str, boundary: i64) -> StoreResult<()> {
    conn.prepare_cached(
        "INSERT INTO sync_login_dirty VALUES (?1, ?2)
         ON CONFLICT DO UPDATE SET since_ms = MIN(since_ms, excluded.since_ms)",
    )?
    .execute(params![harness, boundary])?;
    Ok(())
}

pub(crate) fn rekey_claude_logins(
    conn: &Connection,
    old: &str,
    new: &str,
    range: Option<(i64, Option<i64>)>,
) -> StoreResult<usize> {
    let (from, until) = range.unwrap_or((i64::MIN, None));
    let mut stmt = conn.prepare_cached(
        "SELECT id, from_ms, to_ms FROM account_logins
         WHERE harness = 'claude' AND account_key = ?1
           AND (to_ms IS NULL OR to_ms > ?2) AND (?3 IS NULL OR from_ms < ?3)
         ORDER BY from_ms",
    )?;
    let rows = stmt
        .query_map(params![old, from, until], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<i64>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if let Some((_, start, _)) = rows.first() {
        // The earliest known account also supplies the pre-tracking fallback.
        let earlier_login = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM account_logins WHERE harness = 'claude' AND from_ms < ?)",
            [start.max(&from)],
            |r| r.get::<_, bool>(0),
        )?;
        let boundary = if earlier_login {
            (*start).max(from)
        } else {
            i64::MIN
        };
        mark_login_dirty(conn, "claude", boundary)?;
    }
    for &(id, start, end) in &rows {
        let moved_start = start.max(from);
        let moved_end = match (end, until) {
            (Some(end), Some(until)) => Some(end.min(until)),
            (None, until) => until,
            (end, None) => end,
        };
        conn.execute(
            "UPDATE account_logins SET account_key = ?, from_ms = ?, to_ms = ? WHERE id = ?",
            params![new, moved_start, moved_end, id],
        )?;
        if start < moved_start {
            conn.execute(
                "INSERT INTO account_logins (harness, account_key, from_ms, to_ms)
                 VALUES ('claude', ?, ?, ?)",
                params![old, start, moved_start],
            )?;
        }
        if moved_end != end {
            conn.execute(
                "INSERT INTO account_logins (harness, account_key, from_ms, to_ms)
                 VALUES ('claude', ?, ?, ?)",
                params![old, moved_end, end],
            )?;
        }
    }
    Ok(rows.len())
}
