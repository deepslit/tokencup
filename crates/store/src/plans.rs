//! Subscription plan observations and their compact, per-account timelines.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use tokencup_model::{FileCursor, Harness, QuotaSnapshot, QuotaSource};

use crate::{Store, StoreResult};

const BACKFILL_KEY: &str = "subscription:plan-backfill";
const BACKFILL_ATTEMPT_KEY: &str = "subscription:plan-backfill-attempt-ms";
const BACKFILL_INPUT_START: &str = "upgrade.plan-history-v1:";
const BACKFILL_INPUT_END: &str = "upgrade.plan-history-v1;";
const VERSION_KEY: &str = "subscription:plan-version";
const CLAUDE_ALIASES_KEY: &str = "subscription:claude-account-aliases";
pub(crate) const CODEX_ROLLOUT_REPAIR: &str = "subscription:codex-rollout-account-repair";

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[repr(u8)]
pub enum PlanSource {
    /// Used by the payback read model for a derived effective date.
    Inferred = 0,
    Rollout = 1,
    QuotaCli,
    QuotaApi,
    Login,
}

impl PlanSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inferred => "inferred",
            Self::Rollout => "rollout",
            Self::QuotaCli => "quota_cli",
            Self::QuotaApi => "quota_api",
            Self::Login => "login",
        }
    }

    fn from_snapshot(source: QuotaSource) -> Self {
        match source {
            QuotaSource::SessionLog => Self::Rollout,
            QuotaSource::Cli => Self::QuotaCli,
            QuotaSource::Api => Self::QuotaApi,
        }
    }

    pub(crate) fn read(value: u8) -> rusqlite::Result<Self> {
        match value {
            1 => Ok(Self::Rollout),
            2 => Ok(Self::QuotaCli),
            3 => Ok(Self::QuotaApi),
            4 => Ok(Self::Login),
            _ => Err(rusqlite::Error::IntegralValueOutOfRange(
                0,
                i64::from(value),
            )),
        }
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct PlanObservation {
    pub harness: Harness,
    pub account_key: String,
    pub vendor: String,
    pub plan: String,
    pub at_ms: i64,
    pub source: PlanSource,
}

impl PlanObservation {
    pub fn from_snapshot(snapshot: &QuotaSnapshot) -> Option<Self> {
        let plan = snapshot.plan.as_deref()?.trim();
        if plan.is_empty() {
            return None;
        }
        Some(Self {
            harness: snapshot.harness,
            account_key: snapshot.account_key.clone(),
            vendor: snapshot
                .vendor
                .clone()
                .unwrap_or_else(|| default_vendor(snapshot.harness).into()),
            plan: plan.into(),
            at_ms: snapshot.fetched_ms,
            source: PlanSource::from_snapshot(snapshot.source),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PlanPoint {
    pub vendor: String,
    pub from_plan: Option<String>,
    pub to_plan: String,
    pub at_ms: i64,
    pub source: PlanSource,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ClaudeRekeyCounts {
    pub plans: usize,
    pub quotas: usize,
    pub logins: usize,
}

impl PlanPoint {
    pub fn restarts_billing(&self) -> bool {
        self.vendor == "anthropic"
            && self
                .from_plan
                .as_deref()
                .and_then(|from| plan_direction(&self.vendor, from, &self.to_plan))
                == Some(Ordering::Greater)
    }
}

#[derive(Default)]
pub struct PlanHistory(BTreeMap<(Harness, String), Vec<PlanPoint>>);

impl PlanHistory {
    pub fn for_account(&self, harness: Harness, account_key: &str) -> &[PlanPoint] {
        self.0
            .get(&(harness, account_key.to_owned()))
            .map_or(&[], Vec::as_slice)
    }

    pub fn accounts(&self) -> impl Iterator<Item = (Harness, &[PlanPoint])> {
        self.0
            .iter()
            .map(|((harness, _), points)| (*harness, points.as_slice()))
    }

    pub fn keyed_accounts(&self) -> impl Iterator<Item = (Harness, &str, &[PlanPoint])> {
        self.0
            .iter()
            .map(|((h, key), points)| (*h, key.as_str(), points.as_slice()))
    }
}

type PlanCache = Option<(String, Arc<PlanHistory>)>;
static PLAN_CACHE: Mutex<PlanCache> = Mutex::new(None);

pub fn default_vendor(harness: Harness) -> &'static str {
    match harness {
        Harness::Claude => "anthropic",
        Harness::Codex => "openai",
        Harness::Antigravity | Harness::Gemini => "google",
        Harness::Mcode => "minimax",
        Harness::Dsh => "deepseek",
        Harness::Grokbuild => "xai",
        _ => harness.as_str(),
    }
}

struct Tier {
    name: &'static str,
    aliases: &'static [&'static str],
    usd: Option<f64>,
}

// Increasing order within each vendor. Claude and ChatGPT list prices are
// carried over from B35, with Pro 100 / Pro 500 from token-monitor's
// docs/providers/codex.md (Codex status labels give the monthly price).
// Other names come from Tokencup's provider
// fixtures and token-monitor's zaiLimits/minimaxLimits fixtures and MiMo
// membership tier mapping. Region-specific paid prices require a USD source.
const TIERS: &[(&str, &[Tier])] = &[
    (
        "anthropic",
        &[
            Tier {
                name: "free",
                aliases: &[],
                usd: Some(0.0),
            },
            Tier {
                name: "pro",
                aliases: &["claude_pro"],
                usd: Some(20.0),
            },
            Tier {
                name: "max_5x",
                aliases: &["max5x", "claude_max_5x"],
                usd: Some(100.0),
            },
            Tier {
                name: "max_20x",
                aliases: &["max20x", "claude_max_20x"],
                usd: Some(200.0),
            },
        ],
    ),
    (
        "openai",
        &[
            Tier {
                name: "free",
                aliases: &[],
                usd: Some(0.0),
            },
            Tier {
                name: "plus",
                aliases: &[],
                usd: Some(20.0),
            },
            Tier {
                name: "prolite",
                aliases: &["pro_lite", "pro-lite", "pro lite", "pro 100"],
                usd: Some(100.0),
            },
            Tier {
                name: "pro",
                aliases: &["pro 200"],
                usd: Some(200.0),
            },
            Tier {
                name: "promax",
                aliases: &["pro_max", "pro-max", "pro max", "pro 500"],
                usd: Some(500.0),
            },
        ],
    ),
    (
        "kimi",
        &[Tier {
            name: "standard",
            aliases: &[],
            usd: None,
        }],
    ),
    (
        "zhipu",
        &[
            Tier {
                name: "lite",
                aliases: &["glm coding lite", "coding_lite"],
                usd: None,
            },
            Tier {
                name: "pro",
                aliases: &["glm coding pro", "coding_pro"],
                usd: None,
            },
            Tier {
                name: "max",
                aliases: &["glm coding max", "coding_max", "z.ai max"],
                usd: None,
            },
        ],
    ),
    (
        "minimax",
        &[
            Tier {
                name: "free",
                aliases: &[],
                usd: Some(0.0),
            },
            Tier {
                name: "plus",
                aliases: &[],
                usd: None,
            },
        ],
    ),
    (
        "mimo",
        &[
            Tier {
                name: "starter",
                aliases: &[],
                usd: None,
            },
            Tier {
                name: "plus",
                aliases: &[],
                usd: None,
            },
            Tier {
                name: "pro",
                aliases: &[],
                usd: None,
            },
            Tier {
                name: "ultra",
                aliases: &[],
                usd: None,
            },
        ],
    ),
];

fn tier(vendor: &str, plan: &str) -> Option<(usize, &'static Tier)> {
    let (_, tiers) = TIERS.iter().find(|(name, _)| *name == vendor)?;
    tiers.iter().enumerate().find(|(_, entry)| {
        entry.name.eq_ignore_ascii_case(plan)
            || entry
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(plan))
    })
}

pub fn plan_price(vendor: &str, plan: &str) -> Option<f64> {
    tier(vendor, plan).and_then(|(_, entry)| entry.usd)
}

/// Greater means an upgrade. An unranked plan has no inferred direction.
pub fn plan_direction(vendor: &str, from: &str, to: &str) -> Option<Ordering> {
    Some(tier(vendor, to)?.0.cmp(&tier(vendor, from)?.0))
}

impl Store {
    /// Move stored anonymous Codex rollout evidence once it can be attributed.
    /// The standard sync triggers publish key moves and tombstones to peers.
    pub fn repair_codex_rollout_accounts(&mut self) -> StoreResult<bool> {
        if self.kv_get(CODEX_ROLLOUT_REPAIR)?.unwrap_or(false) {
            return Ok(false);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let accounts = crate::account_logins::codex_rollout_accounts(&tx)?;
        if accounts.is_empty() {
            return Ok(false);
        }
        let plans = {
            let mut stmt = tx.prepare_cached(
                "SELECT at_ms, to_plan FROM plan_history
                 WHERE harness = 'codex' AND account_key = 'default' AND source = 1 ORDER BY at_ms",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut found = false;
        for (at_ms, plan) in plans {
            let Some(key) = accounts.key_at(at_ms) else {
                continue;
            };
            tx.execute("DELETE FROM plan_history WHERE harness = 'codex' AND account_key = 'default' AND at_ms = ?", [at_ms])?;
            write_observation(
                &tx,
                &PlanObservation {
                    harness: Harness::Codex,
                    account_key: key.into(),
                    vendor: "openai".into(),
                    plan,
                    at_ms,
                    source: PlanSource::Rollout,
                },
            )?;
            found = true;
        }
        if found {
            tx.execute(
                "WITH ordered AS (
                    SELECT at_ms, LAG(to_plan) OVER (ORDER BY at_ms) AS previous
                    FROM plan_history WHERE harness = 'codex' AND account_key = 'default'
                 ) UPDATE plan_history SET from_plan = ordered.previous FROM ordered
                 WHERE harness = 'codex' AND account_key = 'default' AND plan_history.at_ms = ordered.at_ms
                   AND from_plan IS NOT ordered.previous", [],
            )?;
            bump_version(&tx)?;
        }
        crate::quota::rekey_codex_rollout_quotas(&tx, &accounts)?;
        crate::write_kv(&tx, CODEX_ROLLOUT_REPAIR, &true)?;
        // Unmatched observations stay available for local diagnostics. Peers
        // should discard the anonymous account when a login is known.
        tx.execute_batch(
            "INSERT OR IGNORE INTO sync_dirty VALUES ('quota', 'codex', 'default', '');
             INSERT OR IGNORE INTO sync_dirty
             SELECT 'plan', harness, account_key, CAST(at_ms AS TEXT) FROM plan_history
             WHERE harness = 'codex' AND account_key = 'default';",
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn claude_login_was_split(
        &self,
        key: &str,
        provisional: &str,
        stamp: i64,
    ) -> StoreResult<bool> {
        Ok(self
            .kv_get(&format!(
                "subscription:claude-identity-repair:{key}:{provisional}:{stamp}"
            ))?
            .unwrap_or(false))
    }

    /// Correct rows written when the credentials and the local profile belonged
    /// to different Claude accounts. Complete once per observed mismatch.
    pub fn repair_legacy_claude_plan_identity(
        &mut self,
        old_key: &str,
        profile_plan: &str,
        provisional: &str,
        credential_ms: i64,
    ) -> StoreResult<ClaudeRekeyCounts> {
        if !valid_claude_rekey(old_key, provisional) || profile_plan.is_empty() {
            return Ok(ClaudeRekeyCounts::default());
        }
        let marker =
            format!("subscription:claude-identity-repair:{old_key}:{provisional}:{credential_ms}");
        if self.kv_get(&marker)?.unwrap_or(false) {
            return Ok(ClaudeRekeyCounts::default());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if crate::read_kv(&tx, &marker)?.unwrap_or(false) {
            return Ok(ClaudeRekeyCounts::default());
        }
        let mut counts = move_claude_rows(
            &tx,
            old_key,
            provisional,
            Some((profile_plan, credential_ms)),
        )?;
        if crate::account_logins::repair_claude_login_boundary(
            &tx,
            old_key,
            provisional,
            credential_ms,
            false,
        )? && counts.logins == 0
        {
            counts.logins = 1;
        }
        crate::write_kv(&tx, &marker, &true)?;
        tx.commit()?;
        Ok(counts)
    }

    /// Move all official Claude rows from a provisional key to a verified key.
    pub fn rekey_claude_account(
        &mut self,
        provisional: &str,
        resolved: &str,
    ) -> StoreResult<ClaudeRekeyCounts> {
        if !valid_claude_rekey(provisional, resolved) {
            return Ok(ClaudeRekeyCounts::default());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let counts = move_claude_rows(&tx, provisional, resolved, None)?;
        crate::quota_merges::resolve_claude(&tx, provisional, resolved)?;
        let mut aliases: BTreeMap<String, String> =
            crate::read_kv(&tx, CLAUDE_ALIASES_KEY)?.unwrap_or_default();
        if aliases.get(provisional).is_none_or(|key| key != resolved) {
            aliases.insert(provisional.into(), resolved.into());
            crate::write_kv(&tx, CLAUDE_ALIASES_KEY, &aliases)?;
        }
        tx.commit()?;
        Ok(counts)
    }

    pub fn claude_account_aliases(&self) -> StoreResult<BTreeMap<String, String>> {
        Ok(self.kv_get(CLAUDE_ALIASES_KEY)?.unwrap_or_default())
    }

    pub fn plan_backfill_done(&self) -> StoreResult<bool> {
        Ok(self.kv_get(BACKFILL_KEY)?.unwrap_or(false))
    }

    pub fn record_plan_backfill_attempt(&mut self, started_ms: i64) -> StoreResult<()> {
        self.kv_set(BACKFILL_ATTEMPT_KEY, &started_ms)
    }

    pub fn plan_backfill_position(&self, epoch: i64) -> StoreResult<i64> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT COALESCE(MAX(byte_offset), 0) FROM cursors
             WHERE key >= ?1 || 'quota:' AND key < ?1 || 'quota;' AND mtime_ms = ?2",
            )?
            .query_row(params![BACKFILL_INPUT_START, epoch], |row| row.get(0))?)
    }

    pub fn plan_backfill_rollout_matches(
        &self,
        key: &str,
        len: u64,
        ms: i64,
        nanos: u64,
    ) -> StoreResult<bool> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT 1 FROM cursors WHERE key = ?1 || 'rollout:' || ?2
             AND byte_offset = ?3 AND mtime_ms = ?4 AND tail_fingerprint = ?5",
            )?
            .exists(params![
                BACKFILL_INPUT_START,
                key,
                len as i64,
                ms,
                nanos as i64
            ])?)
    }

    pub fn stage_plan_quota_page(
        &self,
        epoch: i64,
        last: i64,
        points: &[PlanObservation],
    ) -> StoreResult<()> {
        self.stage_plan_input(
            format!("quota:{epoch}:{last:020}"),
            last as u64,
            epoch,
            0,
            points,
        )
    }

    pub fn stage_plan_rollout(
        &self,
        key: &str,
        len: u64,
        ms: i64,
        nanos: u64,
        points: &[PlanObservation],
    ) -> StoreResult<()> {
        self.stage_plan_input(format!("rollout:{key}"), len, ms, nanos, points)
    }

    fn stage_plan_input(
        &self,
        key: String,
        byte_offset: u64,
        mtime_ms: i64,
        tail_fingerprint: u64,
        points: &[PlanObservation],
    ) -> StoreResult<()> {
        crate::put_cursor(
            &self.conn,
            FileCursor {
                key: format!("{BACKFILL_INPUT_START}{key}"),
                byte_offset,
                mtime_ms,
                tail_fingerprint,
                parser_state: Some(serde_json::to_string(points)?),
            },
        )
    }

    pub fn staged_plan_inputs(&self, epoch: i64) -> StoreResult<Vec<PlanObservation>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT parser_state FROM cursors WHERE
             (key >= ?1 || 'quota:' AND key < ?1 || 'quota;' AND mtime_ms = ?2)
             OR (key >= ?1 || 'rollout:' AND key < ?1 || 'rollout;') ORDER BY key",
        )?;
        let mut rows = stmt.query(params![BACKFILL_INPUT_START, epoch])?;
        let mut observations = Vec::new();
        while let Some(row) = rows.next()? {
            observations.extend(crate::decode_json::<Vec<PlanObservation>>(row, 0)?);
        }
        Ok(observations)
    }

    /// Read one bounded page of the old snapshot series without decoding quota windows.
    pub fn quota_plan_page(&self, after_id: i64) -> StoreResult<(i64, Vec<PlanObservation>)> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, harness, account_key, fetched_ms, source,
                    CASE WHEN json_valid(payload) THEN payload ->> '$.vendor' END,
                    CASE WHEN json_valid(payload) THEN payload ->> '$.plan' END
             FROM quota_snapshots WHERE id > ? ORDER BY id LIMIT 512",
        )?;
        let mut rows = stmt.query([after_id])?;
        let mut last = after_id;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            last = row.get(0)?;
            let Some(plan) = row.get::<_, Option<String>>(6).ok().flatten() else {
                continue;
            };
            let harness = crate::read_harness(row, 1)?;
            out.push(PlanObservation {
                harness,
                account_key: row.get(2)?,
                vendor: row
                    .get::<_, Option<String>>(5)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| default_vendor(harness).into()),
                plan,
                at_ms: row.get(3)?,
                source: match row.get::<_, String>(4)?.as_str() {
                    "session_log" => PlanSource::Rollout,
                    "cli" => PlanSource::QuotaCli,
                    _ => PlanSource::QuotaApi,
                },
            });
        }
        Ok((last, out))
    }

    /// Import historical observations in order and commit the completion marker
    /// with the timeline so a failed import cannot leave a partial backfill.
    pub fn backfill_plans(&mut self, observations: &[PlanObservation]) -> StoreResult<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if crate::read_kv(&tx, BACKFILL_KEY)?.unwrap_or(false) {
            return Ok(false);
        }
        write_observations(&tx, observations)?;
        crate::write_kv(&tx, BACKFILL_KEY, &true)?;
        tx.execute(
            "DELETE FROM cursors WHERE key >= ? AND key < ?",
            [BACKFILL_INPUT_START, BACKFILL_INPUT_END],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn record_plans(&mut self, observations: &[PlanObservation]) -> StoreResult<bool> {
        if observations.is_empty() {
            return Ok(false);
        }
        let tx = self.conn.transaction()?;
        let changed = write_observations(&tx, observations)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Returns the same immutable timeline across read connections until a plan changes.
    pub fn plan_history(&self) -> StoreResult<Arc<PlanHistory>> {
        self.read_snapshot(|| {
            let version: String = self
                .conn
                .prepare_cached("SELECT value FROM kv WHERE key = ?")?
                .query_row([VERSION_KEY], |row| row.get(0))?;
            if let Some(history) = PLAN_CACHE.lock().ok().and_then(|cache| {
                let (cached, history) = cache.as_ref()?;
                (cached == &version).then(|| Arc::clone(history))
            }) {
                return Ok(history);
            }
            let mut stmt = self.conn.prepare_cached(
                "SELECT harness, account_key, vendor, from_plan, to_plan, at_ms, source
                 FROM plan_history ORDER BY harness, account_key, at_ms",
            )?;
            let mut rows = stmt.query([])?;
            let mut history = PlanHistory::default();
            while let Some(row) = rows.next()? {
                history
                    .0
                    .entry((crate::read_harness(row, 0)?, row.get(1)?))
                    .or_default()
                    .push(PlanPoint {
                        vendor: row.get(2)?,
                        from_plan: row.get(3)?,
                        to_plan: row.get(4)?,
                        at_ms: row.get(5)?,
                        source: PlanSource::read(row.get(6)?)?,
                    });
            }
            let history = Arc::new(history);
            if let Ok(mut cache) = PLAN_CACHE.lock() {
                *cache = Some((version, Arc::clone(&history)));
            }
            Ok(history)
        })
    }
}

pub(crate) fn write_observations(
    conn: &Connection,
    observations: &[PlanObservation],
) -> StoreResult<bool> {
    let mut changed = false;
    for observation in observations {
        changed |= write_observation(conn, observation)?;
    }
    if changed {
        bump_version(conn)?;
    }
    Ok(changed)
}

pub(crate) fn rekey_antigravity_plans(conn: &Connection, account_key: &str) -> StoreResult<()> {
    let mut stmt = conn.prepare_cached(
        "SELECT vendor, to_plan, at_ms, source FROM plan_history
         WHERE harness = 'antigravity' AND account_key = 'default' ORDER BY at_ms",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(PlanObservation {
            harness: Harness::Antigravity,
            account_key: account_key.into(),
            vendor: row.get(0)?,
            plan: row.get(1)?,
            at_ms: row.get(2)?,
            source: PlanSource::read(row.get(3)?)?,
        })
    })?;
    let observations = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    if !observations.is_empty() {
        conn.execute(
            "DELETE FROM plan_history WHERE harness = 'antigravity' AND account_key = 'default'",
            [],
        )?;
        if !write_observations(conn, &observations)? {
            bump_version(conn)?;
        }
    }
    Ok(())
}

fn bump_version(conn: &Connection) -> StoreResult<()> {
    conn.execute(
        "UPDATE kv SET value = json_quote(lower(hex(randomblob(16)))) WHERE key = ?",
        [VERSION_KEY],
    )?;
    Ok(())
}

fn valid_claude_rekey(from: &str, to: &str) -> bool {
    from != to
        && [from, to]
            .into_iter()
            .all(|key| key.len() == 16 && key.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Canonical plan type used in the timeline and to match equivalent snapshot plans.
pub fn canonical_plan(vendor: &str, plan: &str) -> String {
    tier(vendor, plan).map_or_else(|| plan.to_ascii_lowercase(), |(_, tier)| tier.name.into())
}

pub(crate) fn claude_plans_disagree(left: &str, right: &str) -> bool {
    let left = canonical_plan("anthropic", left);
    let right = canonical_plan("anthropic", right);
    !(left == right
        || left == "max" && right.starts_with("max_")
        || right == "max" && left.starts_with("max_"))
}

fn move_claude_rows(
    conn: &Connection,
    from: &str,
    to: &str,
    mismatch: Option<(&str, i64)>,
) -> StoreResult<ClaudeRekeyCounts> {
    let mut stmt = conn.prepare_cached(
        "SELECT at_ms, to_plan, source FROM plan_history
         WHERE harness = 'claude' AND vendor = 'anthropic' AND account_key = ? ORDER BY at_ms",
    )?;
    let observations = stmt
        .query_map([from], |row| {
            Ok(PlanObservation {
                harness: Harness::Claude,
                account_key: to.into(),
                vendor: "anthropic".into(),
                at_ms: row.get(0)?,
                plan: row.get(1)?,
                source: PlanSource::read(row.get(2)?)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let quota_plans = if let Some((_, since)) = mismatch {
        crate::quota::claude_quota_plans(conn, from, since)?
    } else {
        Vec::new()
    };
    let mut quota_times = BTreeSet::new();
    let mut agreeing_ms = None;
    if let Some((profile_plan, since)) = mismatch {
        for (_, at_ms, plan) in &quota_plans {
            if claude_plans_disagree(profile_plan, plan) {
                quota_times.insert(*at_ms);
            } else {
                agreeing_ms = Some(agreeing_ms.map_or(*at_ms, |old: i64| old.min(*at_ms)));
            }
        }
        if let Some(point) = observations
            .iter()
            .find(|point| point.at_ms > since && !claude_plans_disagree(profile_plan, &point.plan))
        {
            agreeing_ms = Some(agreeing_ms.map_or(point.at_ms, |old| old.min(point.at_ms)));
        }
    }
    let mut plans = 0;
    let mut remove = conn.prepare_cached(
        "DELETE FROM plan_history WHERE harness = 'claude' AND account_key = ?1 AND at_ms = ?2",
    )?;
    for entry in observations.iter().filter(|entry| {
        mismatch.is_none_or(|(plan, since)| {
            claude_plans_disagree(plan, &entry.plan)
                && match entry.source {
                    PlanSource::Login => entry.at_ms == since,
                    PlanSource::QuotaApi | PlanSource::QuotaCli => {
                        quota_times.contains(&entry.at_ms)
                    }
                    _ => false,
                }
        })
    }) {
        plans += remove.execute(params![from, entry.at_ms])?;
        let existing: Option<u8> = conn
            .prepare_cached(
                "SELECT source FROM plan_history WHERE harness = 'claude'
                 AND account_key = ? AND at_ms = ?",
            )?
            .query_row(params![to, entry.at_ms], |row| row.get(0))
            .optional()?;
        if existing.is_none_or(|source| source < entry.source as u8) {
            write_observation(conn, entry)?;
        }
    }
    if plans != 0 {
        conn.execute(
            "WITH ordered AS (
                 SELECT at_ms, LAG(to_plan) OVER (ORDER BY at_ms) AS previous
                 FROM plan_history WHERE harness = 'claude' AND account_key = ?1
             ) UPDATE plan_history SET from_plan = ordered.previous FROM ordered
               WHERE harness = 'claude' AND account_key = ?1 AND plan_history.at_ms = ordered.at_ms
                 AND from_plan IS NOT ordered.previous",
            [from],
        )?;
    }
    let edit_start: i64 = conn.query_row(
        "SELECT snapshot_edits FROM quota_rate_revision WHERE id = 1",
        [],
        |row| row.get(0),
    )?;
    let (quotas, logins) = if let Some((profile_plan, since)) = mismatch {
        let mut quotas = 0;
        for (id, _, plan) in quota_plans {
            if claude_plans_disagree(profile_plan, &plan) {
                quotas += crate::quota::rekey_claude_quota(conn, from, to, Some(id))?;
            }
        }
        let mut logins = 0;
        if (quotas != 0 || plans != 0) && agreeing_ms.is_none_or(|until| since < until) {
            logins = crate::account_logins::rekey_claude_logins(
                conn,
                from,
                to,
                Some((since, agreeing_ms)),
            )?;
        }
        (quotas, logins)
    } else {
        (
            crate::quota::rekey_claude_quota(conn, from, to, None)?,
            crate::account_logins::rekey_claude_logins(conn, from, to, None)?,
        )
    };
    if quotas != 0 {
        // Only certify edits within this transaction. An intervening delete or
        // another provider's edit must still force the regular full replay.
        let end: i64 = conn.query_row(
            "SELECT snapshot_edits FROM quota_rate_revision WHERE id = 1",
            [],
            |row| row.get(0),
        )?;
        let key = crate::quota_share::CLAUDE_EDITS;
        let start = crate::read_kv::<(i64, i64)>(conn, key)?
            .filter(|(_, last)| *last == edit_start)
            .map_or(edit_start, |(first, _)| first);
        crate::write_kv(conn, key, &(start, end))?;
    }
    if plans != 0 || quotas != 0 || logins != 0 {
        bump_version(conn)?;
    }
    Ok(ClaudeRekeyCounts {
        plans,
        quotas,
        logins,
    })
}

fn write_observation(conn: &Connection, entry: &PlanObservation) -> StoreResult<bool> {
    let plan = entry.plan.trim();
    if plan.is_empty() || entry.source == PlanSource::Inferred {
        return Ok(false);
    }
    let plan = canonical_plan(&entry.vendor, plan);
    let key = (entry.harness.as_str(), &entry.account_key, entry.at_ms);
    let previous: Option<(i64, String, Option<String>, u8)> = conn
        .prepare_cached(
            "SELECT at_ms, to_plan, from_plan, source FROM plan_history
         WHERE harness = ?1 AND account_key = ?2 AND at_ms <= ?3 ORDER BY at_ms DESC LIMIT 1",
        )?
        .query_row(params![key.0, key.1, key.2], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let mut from = None;
    if let Some((at, last, before, source)) = previous {
        if last == plan || (at == key.2 && source > entry.source as u8) {
            return Ok(false);
        }
        // An unspecified Claude Max tier cannot undo a specific Max observation.
        if entry.vendor == "anthropic"
            && plan == "max"
            && matches!(last.as_str(), "max_5x" | "max_20x")
        {
            return Ok(false);
        }
        from = if at == key.2 { before } else { Some(last) };
    }
    let next: Option<(i64, String)> = conn
        .prepare_cached(
            "SELECT at_ms, to_plan FROM plan_history
         WHERE harness = ?1 AND account_key = ?2 AND at_ms > ?3 ORDER BY at_ms LIMIT 1",
        )?
        .query_row(params![key.0, key.1, key.2], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if from.as_deref() == Some(&plan) {
        conn.prepare_cached(
            "DELETE FROM plan_history WHERE harness = ? AND account_key = ? AND at_ms = ?",
        )?
        .execute(params![key.0, key.1, key.2])?;
    } else {
        conn.prepare_cached(
            "INSERT INTO plan_history VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (harness, account_key, at_ms) DO UPDATE SET
             vendor = excluded.vendor, from_plan = excluded.from_plan, to_plan = excluded.to_plan, source = excluded.source",
        )?.execute(params![key.0, key.1, key.2, entry.vendor, from, plan, entry.source as u8])?;
    }
    if let Some((at, later)) = next {
        if later == plan {
            conn.prepare_cached(
                "DELETE FROM plan_history WHERE harness = ? AND account_key = ? AND at_ms = ?",
            )?
            .execute(params![key.0, key.1, at])?;
        } else {
            conn.prepare_cached("UPDATE plan_history SET from_plan = ?4 WHERE harness = ?1 AND account_key = ?2 AND at_ms = ?3")?
                .execute(params![key.0, key.1, at, plan])?;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokencup_model::QuotaSink;

    fn observation(plan: &str, at_ms: i64) -> PlanObservation {
        PlanObservation {
            harness: Harness::Codex,
            account_key: "fixture".into(),
            vendor: "openai".into(),
            plan: plan.into(),
            at_ms,
            source: PlanSource::Rollout,
        }
    }

    #[test]
    fn plan_backfill_resumes_staged_inputs_then_removes_them_on_completion() -> StoreResult<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("fixture.db");
        let store = Store::open(&path)?;
        store.stage_plan_quota_page(1, 12, &[observation("pro", 10)])?;
        store.stage_plan_quota_page(2, 15, &[observation("plus", 20)])?;
        store.stage_plan_rollout("fixture", 100, 2, 3, &[observation("pro", 30)])?;
        assert!(!store.plan_backfill_done()?);
        drop(store);

        let mut store = Store::open(&path)?;
        assert_eq!(store.plan_backfill_position(2)?, 15);
        assert!(store.plan_backfill_rollout_matches("fixture", 100, 2, 3)?);
        assert!(!store.plan_backfill_rollout_matches("fixture", 100, 2, 4)?);
        let pending = store.staged_plan_inputs(2)?;
        assert_eq!(
            pending.iter().map(|row| row.at_ms).collect::<Vec<_>>(),
            [20, 30]
        );
        assert!(store.backfill_plans(&pending)?);
        drop(store);

        let mut store = Store::open(&path)?;
        assert!(store.plan_backfill_done()?);
        assert!(store.staged_plan_inputs(2)?.is_empty());
        assert!(!store.backfill_plans(&pending)?);
        Ok(())
    }

    #[test]
    fn codex_rollout_repair_uses_each_login_interval_and_bumps_sync_rows() -> StoreResult<()> {
        let mut store = Store::open_in_memory()?;
        let now = chrono::Utc::now().timestamp_millis();
        let quota = |store: &mut Store, at_ms, plan: &str| {
            let snapshot = QuotaSnapshot {
                harness: Harness::Codex,
                account_key: "default".into(),
                account_label: None,
                vendor: None,
                provider_id: None,
                plan: Some(plan.into()),
                source: QuotaSource::SessionLog,
                fetched_ms: at_ms,
                windows: Vec::new(),
                credits_usd: None,
                error: None,
            };
            store
                .record_quota(snapshot)
                .map_err(|_| std::io::Error::other("synthetic quota failed"))
        };
        quota(&mut store, now - 300, "prolite")?;
        quota(&mut store, now - 100, "pro")?;
        quota(&mut store, now - 500, "plus")?;
        let before = store.local_summary_revision()?;
        store.record_account_login(Harness::Codex, Some("first"), now - 400)?;
        store.record_account_login(Harness::Codex, Some("second"), now - 200)?;
        assert!(store.repair_codex_rollout_accounts()?);
        assert!(!store.repair_codex_rollout_accounts()?);
        assert!(store.local_summary_revision()? > before);
        assert_eq!(store.quota_history(Harness::Codex, "default", 0)?.len(), 1);
        assert!(store
            .latest_quota_per_account()?
            .iter()
            .all(|q| q.account_key != "default"));
        assert_eq!(
            store.quota_history(Harness::Codex, "first", 0)?[0].fetched_ms,
            now - 300
        );
        let history = store.plan_history()?;
        assert_eq!(
            history.for_account(Harness::Codex, "first")[0].to_plan,
            "prolite"
        );
        assert_eq!(
            history.for_account(Harness::Codex, "second")[0].to_plan,
            "pro"
        );
        assert_eq!(history.for_account(Harness::Codex, "default").len(), 1);
        Ok(())
    }

    #[test]
    fn claude_repair_moves_an_existing_provisional_interval_to_credential_mtime() -> StoreResult<()>
    {
        let mut store = Store::open_in_memory()?;
        let (profile, provisional) = ("1111111111111111", "2222222222222222");
        store.record_account_login(Harness::Claude, Some(provisional), 600)?;
        assert_eq!(
            store
                .repair_legacy_claude_plan_identity(profile, "max_5x", provisional, 300)?
                .logins,
            1
        );
        let logins = store.account_logins()?;
        assert_eq!(logins.len(), 2);
        assert_eq!(logins[0].account_key, profile);
        assert_eq!(logins[0].to_ms, Some(300));
        assert_eq!(logins[1].account_key, provisional);
        assert_eq!(logins[1].from_ms, 300);
        assert!(!store.record_claude_credential_login(profile, provisional, 300)?);
        Ok(())
    }

    #[test]
    fn backfill_merges_older_points_once_and_invalidates_the_plan_cache() -> StoreResult<()> {
        let mut store = Store::open_in_memory()?;
        let quota = QuotaSnapshot {
            harness: Harness::Codex,
            account_key: "fixture".into(),
            account_label: None,
            vendor: None,
            provider_id: None,
            plan: Some("pro".into()),
            fetched_ms: 300,
            source: QuotaSource::Api,
            windows: vec![],
            credits_usd: None,
            error: None,
        };
        // Simulate a quota snapshot written before migration 5.
        store.conn.execute(
            "INSERT INTO quota_snapshots (harness, account_key, fetched_ms, source, payload)
             VALUES ('codex', 'fixture', 300, 'api', ?)",
            [serde_json::to_string(&quota)?],
        )?;
        let (_, mut snapshots) = store.quota_plan_page(0)?;
        let mut plans = vec![observation("plus", 100), observation("pro", 200)];
        plans.append(&mut snapshots);

        let empty = store.plan_history()?;
        assert!(empty.for_account(Harness::Codex, "fixture").is_empty());
        assert!(store.backfill_plans(&plans)?);
        assert!(store.plan_backfill_done()?);
        let history = store.plan_history()?;
        let points = history.for_account(Harness::Codex, "fixture");
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].from_plan, None);
        assert_eq!(points[1].from_plan.as_deref(), Some("plus"));
        assert_eq!(points[1].to_plan, "pro");
        assert_eq!(points[1].source, PlanSource::Rollout);
        let version: Option<String> = store.kv_get(VERSION_KEY)?;
        assert!(!store.backfill_plans(&[observation("plus", 400)])?);
        assert!(!store.record_plans(&[observation("pro 200", 400)])?);
        assert_eq!(version, store.kv_get(VERSION_KEY)?);
        Ok(())
    }

    #[test]
    fn late_observation_can_split_an_existing_timeline() -> StoreResult<()> {
        let mut store = Store::open_in_memory()?;
        store.record_plans(&[observation("plus", 100), observation("pro", 300)])?;
        store.record_plans(&[observation("prolite", 200)])?;
        let history = store.plan_history()?;
        let points = history.for_account(Harness::Codex, "fixture");
        assert_eq!(points.len(), 3);
        assert_eq!(points[1].from_plan.as_deref(), Some("plus"));
        assert_eq!(points[2].from_plan.as_deref(), Some("prolite"));
        Ok(())
    }

    #[test]
    fn claude_repair_and_resolution_move_only_the_affected_account_rows(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut store = Store::open_in_memory()?;
        let (old, provisional, real) = ("1111111111111111", "2222222222222222", "3333333333333333");
        store.record_plans(&[PlanObservation {
            harness: Harness::Claude,
            account_key: old.into(),
            vendor: "anthropic".into(),
            plan: "pro".into(),
            at_ms: 200,
            source: PlanSource::Login,
        }])?;
        store.record_account_login(Harness::Claude, Some(old), 100)?;
        for (at_ms, plan, vendor) in [
            (220, "pro", None),
            (250, "some-plan", Some("mimo".to_owned())),
            (300, "max_5x", None),
        ] {
            store.record_quota(QuotaSnapshot {
                harness: Harness::Claude,
                account_key: old.into(),
                account_label: None,
                vendor,
                provider_id: None,
                plan: Some(plan.into()),
                source: QuotaSource::Api,
                fetched_ms: at_ms,
                windows: vec![],
                credits_usd: None,
                error: None,
            })?;
        }
        let result = store.repair_legacy_claude_plan_identity(old, "max_5x", provisional, 200)?;
        assert_eq!(
            result,
            ClaudeRekeyCounts {
                plans: 1,
                quotas: 1,
                logins: 1
            }
        );
        assert_eq!(
            store.repair_legacy_claude_plan_identity(old, "max_5x", provisional, 200)?,
            ClaudeRekeyCounts::default()
        );
        assert_eq!(store.quota_history(Harness::Claude, old, 0)?.len(), 2);
        let history = store.plan_history()?;
        assert_eq!(
            history.for_account(Harness::Claude, provisional)[0].to_plan,
            "pro"
        );
        assert_eq!(store.account_logins()?[0].to_ms, Some(200));

        let result = store.rekey_claude_account(provisional, real)?;
        assert_eq!(
            result,
            ClaudeRekeyCounts {
                plans: 1,
                quotas: 1,
                logins: 1
            }
        );
        assert_eq!(
            store.rekey_claude_account(provisional, real)?,
            ClaudeRekeyCounts::default()
        );
        let history = store.plan_history()?;
        assert!(history.for_account(Harness::Claude, provisional).is_empty());
        assert_eq!(history.for_account(Harness::Claude, real)[0].to_plan, "pro");
        assert!(store
            .quota_history(Harness::Claude, provisional, 0)?
            .is_empty());
        let quotas = store.quota_history(Harness::Claude, real, 0)?;
        assert_eq!(quotas.len(), 1);
        assert!(quotas[0].account_key == real);
        let logins = store.account_logins()?;
        assert_eq!(logins.len(), 3);
        assert!(logins[1].account_key == real);
        assert_eq!(logins[1].to_ms, Some(300));
        assert!(logins[2].account_key == old && logins[2].to_ms.is_none());
        Ok(())
    }
}
