//! Quota evidence is consumed once per pair, in the same transaction as the fetch.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use tokencup_model::{Harness, QuotaSnapshot, QuotaSource, QuotaWindow};

use crate::{decode_json, read_harness, Store, StoreResult};

const PAIR_MS: i64 = 5 * 60_000;
pub type Account = (Harness, String);
pub type MergeGroups = BTreeMap<Account, BTreeSet<Account>>;

pub struct FetchTimes {
    pub attempt_ms: i64,
    pub success_ms: Option<i64>,
}

fn account(snapshot: &QuotaSnapshot) -> Account {
    (snapshot.harness, snapshot.account_key.clone())
}

pub fn snapshot_vendor(snapshot: &QuotaSnapshot) -> &str {
    snapshot
        .vendor
        .as_deref()
        .filter(|vendor| !vendor.is_empty())
        .unwrap_or_else(|| crate::plans::default_vendor(snapshot.harness))
}

#[derive(PartialEq)]
enum Evidence {
    Ignore,
    Match,
    Different,
    Uncertain,
}

fn evidence(a: &QuotaSnapshot, b: &QuotaSnapshot) -> Evidence {
    if a.error.is_some() || b.error.is_some() {
        return Evidence::Ignore;
    }
    let informative = |s: &QuotaSnapshot| {
        s.windows
            .iter()
            .any(|w| w.used_percent > 0.0 && w.resets_at_ms.is_some())
    };
    if !informative(a) && !informative(b) {
        return Evidence::Ignore;
    }

    let strict = |a: &QuotaWindow, b: &QuotaWindow| {
        (a.used_percent - b.used_percent).abs() <= 0.5
            && match (a.resets_at_ms, b.resets_at_ms) {
                (Some(a), Some(b)) => a.abs_diff(b) <= 60_000,
                (None, None) => true,
                _ => false,
            }
    };
    let plausible = |a: &QuotaWindow, b: &QuotaWindow| {
        (a.used_percent - b.used_percent).abs() <= 2.0
            && a.resets_at_ms
                .zip(b.resets_at_ms)
                .is_none_or(|(a, b)| a.abs_diff(b) <= PAIR_MS as u64)
    };
    if paired_windows(&a.windows, &b.windows, strict) {
        Evidence::Match
    } else if paired_windows(&a.windows, &b.windows, |_, _| true)
        && !paired_windows(&a.windows, &b.windows, plausible)
    {
        Evidence::Different
    } else {
        Evidence::Uncertain
    }
}

// Assign each window to a distinct window of the same kind and scope.
fn paired_windows(
    left: &[QuotaWindow],
    right: &[QuotaWindow],
    agrees: impl Fn(&QuotaWindow, &QuotaWindow) -> bool,
) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let candidates: Vec<Vec<_>> = left
        .iter()
        .map(|a| {
            right
                .iter()
                .enumerate()
                .filter_map(|(index, b)| {
                    (a.kind == b.kind && a.scope == b.scope && agrees(a, b)).then_some(index)
                })
                .collect()
        })
        .collect();
    fn assign(
        index: usize,
        candidates: &[Vec<usize>],
        matched: &mut [Option<usize>],
        seen: &mut [bool],
    ) -> bool {
        for &other in &candidates[index] {
            if !std::mem::replace(&mut seen[other], true)
                && matched[other].is_none_or(|old| assign(old, candidates, matched, seen))
            {
                matched[other] = Some(index);
                return true;
            }
        }
        false
    }
    let mut matched = vec![None; right.len()];
    let mut seen = vec![false; right.len()];
    (0..left.len()).all(|index| {
        seen.fill(false);
        assign(index, &candidates, &mut matched, &mut seen)
    })
}

fn eligible(snapshot: &QuotaSnapshot) -> bool {
    !snapshot.account_key.is_empty()
        && snapshot.account_key != "default"
        && (snapshot_vendor(snapshot) != "google" || snapshot.source != QuotaSource::Api)
}

pub(crate) fn observe(conn: &Connection, snapshot: &QuotaSnapshot) -> StoreResult<bool> {
    if !eligible(snapshot) {
        return Ok(false);
    }
    let vendor = snapshot_vendor(snapshot);
    let mut stmt = conn.prepare_cached(
        "SELECT payload FROM (
            SELECT fetched_ms, payload FROM quota_snapshots
            WHERE fetched_ms BETWEEN ?1 AND ?2 AND NOT (account_key = ?3 AND harness = ?5)
              AND account_key <> 'default'
            UNION ALL
            SELECT fetched_ms, payload FROM quota_repeat_heads
            WHERE fetched_ms BETWEEN ?1 AND ?2 AND NOT (account_key = ?3 AND harness = ?5)
         )
         ORDER BY abs(fetched_ms - ?4), fetched_ms DESC",
    )?;
    let mut rows = stmt.query(params![
        snapshot.fetched_ms.saturating_sub(PAIR_MS),
        snapshot.fetched_ms.saturating_add(PAIR_MS),
        snapshot.account_key,
        snapshot.fetched_ms,
        snapshot.harness.as_str(),
    ])?;
    let mut seen = BTreeSet::new();
    let mut changed = false;
    while let Some(row) = rows.next()? {
        let Ok(other): Result<QuotaSnapshot, _> = decode_json(row, 0) else {
            continue;
        };
        let shared_key = snapshot.provider_id.is_some()
            && other.provider_id.is_some()
            && snapshot.account_key == other.account_key;
        if !shared_key
            && eligible(&other)
            && snapshot_vendor(&other) == vendor
            && seen.insert(account(&other))
        {
            changed |= consume(conn, vendor, snapshot, &other)?;
        }
    }
    Ok(changed)
}

fn consume(
    conn: &Connection,
    vendor: &str,
    a: &QuotaSnapshot,
    b: &QuotaSnapshot,
) -> StoreResult<bool> {
    let (left, right) = if (a.harness, &a.account_key) < (b.harness, &b.account_key) {
        (a, b)
    } else {
        (b, a)
    };
    let keys = params![
        vendor,
        left.harness.as_str(),
        left.account_key,
        right.harness.as_str(),
        right.account_key
    ];
    let previous = conn
        .prepare_cached(
            "SELECT left_ms, right_ms, streak, state FROM quota_merge_pairs
         WHERE (vendor, left_harness, left_key, right_harness, right_key) = (?1, ?2, ?3, ?4, ?5)",
        )?
        .query_row(keys, |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get::<_, i32>(2)?,
                row.get::<_, i32>(3)?,
            ))
        })
        .optional()?;
    let (left_ms, right_ms, streak, state) = previous.unwrap_or((i64::MIN, i64::MIN, 0, 0));
    if left.fetched_ms <= left_ms || right.fetched_ms <= right_ms {
        return Ok(false);
    }
    let streak = match evidence(left, right) {
        Evidence::Ignore if previous.is_none() => return Ok(false),
        Evidence::Ignore => streak,
        Evidence::Match => (streak.max(0) + 1).min(3),
        Evidence::Different => (streak.min(0) - 1).max(-2),
        Evidence::Uncertain => 0,
    };
    let next = match streak {
        3 => 1,
        -2 => -1,
        _ => state,
    };
    conn.prepare_cached(
        "INSERT INTO quota_merge_pairs VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT DO UPDATE SET left_ms = ?6, right_ms = ?7, streak = ?8, state = ?9",
    )?
    .execute(params![
        vendor,
        left.harness.as_str(),
        left.account_key,
        right.harness.as_str(),
        right.account_key,
        left.fetched_ms,
        right.fetched_ms,
        streak,
        next,
    ])?;
    Ok(next != state)
}

/// Move evidence along with a verified Claude login's quota history.
pub(crate) fn resolve_claude(
    conn: &Connection,
    provisional: &str,
    resolved: &str,
) -> StoreResult<()> {
    let moved = conn.prepare_cached(
        "DELETE FROM quota_merge_pairs WHERE vendor = 'anthropic' AND
            ((left_harness = 'claude' AND left_key = ?1) OR (right_harness = 'claude' AND right_key = ?1))
         RETURNING left_harness, left_key, left_ms, right_harness, right_key, right_ms, streak, state",
    )?.query_map([provisional], |row| {
        let side = |col| -> rusqlite::Result<_> {
            let harness = read_harness(row, col)?;
            let key: String = row.get(col + 1)?;
            let key = if harness == Harness::Claude && key == provisional { resolved.into() } else { key };
            Ok(((harness, key), row.get::<_, i64>(col + 2)?))
        };
        Ok((side(0)?, side(3)?, row.get::<_, i32>(6)?, row.get::<_, i32>(7)?))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut stmt = conn.prepare_cached(
        "INSERT INTO quota_merge_pairs VALUES ('anthropic', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT DO UPDATE SET
            left_ms = max(left_ms, ?5), right_ms = max(right_ms, ?6),
            streak = CASE WHEN max(?5, ?6) >= max(left_ms, right_ms) THEN ?7 ELSE streak END,
            state = CASE WHEN state = 0 OR (?8 <> 0 AND max(?5, ?6) >= max(left_ms, right_ms))
                         THEN ?8 ELSE state END",
    )?;
    for (mut left, mut right, streak, state) in moved {
        if left.0 == right.0 {
            continue;
        }
        if left.0 > right.0 {
            std::mem::swap(&mut left, &mut right);
        }
        let (((lh, lk), lt), ((rh, rk), rt)) = (left, right);
        stmt.execute(params![
            lh.as_str(),
            lk,
            rh.as_str(),
            rk,
            lt,
            rt,
            streak,
            state
        ])?;
    }
    conn.prepare_cached(
        "INSERT INTO quota_repeat_heads
         SELECT harness, ?2, fetched_ms, success_ms, json_set(payload, '$.accountKey', ?2)
         FROM quota_repeat_heads WHERE harness = 'claude' AND account_key = ?1
            AND payload ->> '$.providerId' IS NULL
         ON CONFLICT DO UPDATE SET
            fetched_ms = max(fetched_ms, excluded.fetched_ms),
            success_ms = CASE WHEN success_ms IS NULL THEN excluded.success_ms
                              WHEN excluded.success_ms IS NULL THEN success_ms
                              ELSE max(success_ms, excluded.success_ms) END,
            payload = CASE WHEN excluded.fetched_ms >= fetched_ms THEN excluded.payload ELSE payload END",
    )?.execute(params![provisional, resolved])?;
    conn.prepare_cached(
        "DELETE FROM quota_repeat_heads WHERE harness = 'claude' AND account_key = ?1
           AND payload ->> '$.providerId' IS NULL",
    )?
    .execute([provisional])?;
    Ok(())
}

impl Store {
    /// A repeated fetch is still independent evidence, but adds no chart point.
    pub fn record_repeated_quota(&mut self, snapshot: &QuotaSnapshot) -> StoreResult<bool> {
        if !eligible(snapshot) {
            return Ok(false);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored = tx
            .prepare_cached(
                "INSERT INTO quota_repeat_heads VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT DO UPDATE SET fetched_ms = ?3,
                    success_ms = COALESCE(?4, success_ms), payload = ?5
                 WHERE fetched_ms < ?3",
            )?
            .execute(params![
                snapshot.harness.as_str(),
                snapshot.account_key,
                snapshot.fetched_ms,
                snapshot.error.is_none().then_some(snapshot.fetched_ms),
                serde_json::to_string(snapshot)?,
            ])?;
        let changed = stored != 0 && observe(&tx, snapshot)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Times of coalesced fetches, independent of the chart history timestamps.
    pub fn quota_repeat_times(&self) -> StoreResult<BTreeMap<Account, FetchTimes>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT harness, account_key, fetched_ms, success_ms FROM quota_repeat_heads",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                (read_harness(row, 0)?, row.get(1)?),
                FetchTimes {
                    attempt_ms: row.get(2)?,
                    success_ms: row.get(3)?,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Persisted positive edges form account groups. An explicit split also
    /// prevents a group from being joined indirectly through a third key.
    pub fn quota_merge_groups(&self) -> StoreResult<MergeGroups> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT left_harness, left_key, right_harness, right_key, state
             FROM quota_merge_pairs WHERE state <> 0
             ORDER BY vendor, left_harness, left_key, right_harness, right_key",
        )?;
        let edges = stmt
            .query_map([], |row| {
                Ok((
                    (read_harness(row, 0)?, row.get(1)?),
                    (read_harness(row, 2)?, row.get(3)?),
                    row.get::<_, i32>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<(Account, Account, i32)>>>()?;
        let mut groups = Vec::<BTreeSet<Account>>::new();
        for (left, right, _) in edges.iter().filter(|edge| edge.2 == 1) {
            let a = groups.iter().position(|group| group.contains(left));
            let b = groups.iter().position(|group| group.contains(right));
            if a.is_some() && a == b {
                continue;
            }
            let mut joined = BTreeSet::from([left.clone(), right.clone()]);
            for index in a.into_iter().chain(b) {
                joined.extend(groups[index].iter().cloned());
            }
            if edges.iter().any(|(left, right, state)| {
                *state == -1 && joined.contains(left) && joined.contains(right)
            }) {
                continue;
            }
            let mut index = 0;
            groups.retain(|_| {
                let keep = Some(index) != a && Some(index) != b;
                index += 1;
                keep
            });
            groups.push(joined);
        }
        Ok(groups
            .into_iter()
            .filter_map(|group| Some((group.first()?.clone(), group)))
            .collect())
    }

    pub fn quota_key_first_seen(&self, harness: Harness, key: &str) -> StoreResult<Option<i64>> {
        self.conn
            .prepare_cached(
                "SELECT min(fetched_ms) FROM quota_snapshots WHERE harness = ? AND account_key = ?",
            )?
            .query_row(params![harness.as_str(), key], |row| row.get(0))
            .map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokencup_model::QuotaWindowKind;

    fn snapshot(key: &str, time: i64, used: f64, reset: Option<i64>) -> QuotaSnapshot {
        QuotaSnapshot {
            harness: Harness::Kimi,
            account_key: key.into(),
            account_label: None,
            vendor: None,
            provider_id: None,
            plan: None,
            source: QuotaSource::Api,
            fetched_ms: time,
            windows: vec![QuotaWindow {
                kind: QuotaWindowKind::Weekly,
                label: "fixture".into(),
                used_percent: used,
                resets_at_ms: reset,
                window_minutes: Some(10_080),
                scope: None,
            }],
            credits_usd: None,
            error: None,
        }
    }

    #[test]
    fn three_distinct_pairs_merge_and_two_clear_disagreements_split_across_restart() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("pairs.db");
        let mut store = Store::open(&path).unwrap();
        let reset = Some(50 * PAIR_MS);
        for round in 0..3 {
            let time = round * (PAIR_MS + 1);
            let a = snapshot("a", time, 20.0, reset);
            let b = snapshot("b", time + 1, 20.5, reset.map(|ms| ms + 60_000));
            assert!(!store.record_quota_with_merge(a.clone()).unwrap());
            assert_eq!(
                store.record_quota_with_merge(b.clone()).unwrap(),
                round == 2
            );
            assert!(!store.record_quota_with_merge(a).unwrap());
            assert!(!store.record_quota_with_merge(b).unwrap());
            assert_eq!(!store.quota_merge_groups().unwrap().is_empty(), round == 2);
        }
        drop(store);
        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.quota_merge_groups().unwrap().len(), 1);
        for round in 3..5 {
            let time = round * (PAIR_MS + 1);
            store
                .record_quota_with_merge(snapshot("a", time, 20.0, reset))
                .unwrap();
            let b = if round == 3 {
                snapshot("b", time + 1, 24.0, reset)
            } else {
                snapshot("b", time + 1, 20.25, reset.map(|ms| ms + PAIR_MS + 1))
            };
            assert_eq!(store.record_quota_with_merge(b).unwrap(), round == 4);
            assert_eq!(store.quota_merge_groups().unwrap().is_empty(), round == 4);
        }
    }

    #[test]
    fn idle_resetless_or_mismatched_scopes_do_not_merge() {
        for (used, reset, different_scope) in [
            (0.0, Some(50 * PAIR_MS), false),
            (25.0, None, false),
            (25.0, Some(50 * PAIR_MS), true),
        ] {
            let mut store = Store::open_in_memory().unwrap();
            for round in 0..4 {
                let time = round * (PAIR_MS + 1);
                store
                    .record_quota_with_merge(snapshot("a", time, used, reset))
                    .unwrap();
                let mut b = snapshot("b", time + 1, used, reset);
                if different_scope {
                    b.windows[0].scope = Some("different fixture pool".into());
                }
                store.record_quota_with_merge(b).unwrap();
            }
            assert!(store.quota_merge_groups().unwrap().is_empty());
        }
    }

    #[test]
    fn resolved_login_keeps_the_pair_and_can_split_it() {
        let mut store = Store::open_in_memory().unwrap();
        let provisional = "1111111111111111";
        let resolved = "2222222222222222";
        let quota = |key, time, used| QuotaSnapshot {
            harness: Harness::Claude,
            ..snapshot(key, time, used, Some(50 * PAIR_MS))
        };
        for round in 0..3 {
            let time = round * (PAIR_MS + 1);
            store
                .record_quota_with_merge(quota(provisional, time, 25.0))
                .unwrap();
            store
                .record_quota_with_merge(quota("other", time + 1, 25.0))
                .unwrap();
        }
        store.rekey_claude_account(provisional, resolved).unwrap();
        assert!(store
            .quota_merge_groups()
            .unwrap()
            .into_values()
            .any(|members| members.contains(&(Harness::Claude, resolved.into()))));
        for round in 3..5 {
            let time = round * (PAIR_MS + 1);
            store
                .record_quota_with_merge(quota(resolved, time, 25.0))
                .unwrap();
            store
                .record_quota_with_merge(quota("other", time + 1, 30.0))
                .unwrap();
        }
        assert!(store.quota_merge_groups().unwrap().is_empty());
    }
}
