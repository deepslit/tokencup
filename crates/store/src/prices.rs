//! Durable catalog, price provenance migration and bounded repricing.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use tokencup_model::{Harness, ManualPrice, PriceSource, Pricer, TokenCounts, UnlistedModel};
use tokencup_pricing::{PriceBook, PriceSnapshot, PriceTable, ResolvedPrice};

use crate::events::price;
use crate::heavy_reads::hour_floor;
use crate::rollups::{read_tokens, Bucket};
use crate::{finite, read_harness, read_kv, write_kv, Store, StoreResult};

const CATALOG: &str = "prices:catalog";
const MANUAL: &str = "prices:manual";
const SNAPSHOT_REV: &str = "prices:snapshot-rev";
const PEER_INBOX: &str = "prices:peer";
const PAGE: i64 = 512;
const EVIDENCE_PENDING: &str = "prices:evidence-pending";

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Catalog {
    pub snapshot: Option<PriceSnapshot>,
    pub from_peer: bool,
}

impl Catalog {
    pub fn book(&self, manual: &[ManualPrice]) -> Arc<PriceBook> {
        let mut table = PriceTable::bundled();
        if let Some(snapshot) = &self.snapshot {
            table.merge_overrides(snapshot.rows.clone());
        }
        Arc::new(PriceBook::new(table, manual))
    }
}

pub(crate) fn source_code(source: PriceSource) -> u8 {
    match source {
        PriceSource::None => 0,
        PriceSource::Listed => 1,
        PriceSource::Estimated => 2,
        PriceSource::Manual => 3,
    }
}

pub(crate) fn decode_source(code: u8) -> PriceSource {
    match code {
        1 => PriceSource::Listed,
        2 => PriceSource::Estimated,
        3 => PriceSource::Manual,
        _ => PriceSource::None,
    }
}

pub(crate) fn receive_snapshot(conn: &Connection, snapshot: &PriceSnapshot) -> StoreResult<()> {
    if snapshot.validate().is_err() {
        return Ok(());
    }
    let current = read_kv::<Catalog>(conn, CATALOG)?.and_then(|c| c.snapshot);
    let inbox = read_kv::<PriceSnapshot>(conn, PEER_INBOX)?;
    if [current, inbox]
        .iter()
        .flatten()
        .all(|old| old.fetched_ms < snapshot.fetched_ms)
    {
        write_kv(conn, PEER_INBOX, snapshot)?;
    }
    Ok(())
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModelKey {
    pub harness: Harness,
    pub model: String,
}

pub struct RecentUnlisted {
    pub model: UnlistedModel,
    pub last_seen_ms: i64,
}

impl Store {
    pub fn price_evidence_pending(&self) -> StoreResult<bool> {
        Ok(self.kv_get(EVIDENCE_PENDING)?.unwrap_or(false))
    }

    pub fn clear_price_evidence_pending(&self) -> StoreResult<()> {
        self.conn
            .execute("DELETE FROM kv WHERE key = ?", [EVIDENCE_PENDING])?;
        Ok(())
    }

    pub fn price_catalog(&self) -> StoreResult<Catalog> {
        Ok(self.kv_get(CATALOG)?.unwrap_or_default())
    }

    pub fn price_manual(&self) -> StoreResult<Vec<ManualPrice>> {
        Ok(self.kv_get(MANUAL)?.unwrap_or_default())
    }

    pub fn price_snapshot_since(&self, since: u64) -> StoreResult<Option<PriceSnapshot>> {
        if since != 0
            && self
                .kv_get::<u64>(SNAPSHOT_REV)?
                .is_some_and(|rev| rev <= since)
        {
            return Ok(None);
        }
        Ok(self.price_catalog()?.snapshot)
    }

    pub fn price_peer_inbox(&self) -> StoreResult<Option<PriceSnapshot>> {
        self.kv_get(PEER_INBOX)
    }

    pub fn price_models(&self) -> StoreResult<Vec<ModelKey>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT harness, model FROM daily_rollups GROUP BY 1, 2")?;
        let rows = stmt.query_map([], read_key)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn price_arrivals(&self) -> StoreResult<Vec<ModelKey>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT harness, model FROM price_arrivals")?;
        let rows = stmt.query_map([], read_key)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn price_unlisted(&self, book: &PriceBook) -> StoreResult<Vec<RecentUnlisted>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT harness, model, requests, first_ms, last_ms FROM price_seen WHERE requests > 0 ORDER BY 1, 2",
        )?;
        let mut rows = stmt.query([])?;
        let mut list = Vec::new();
        while let Some(row) = rows.next()? {
            let ModelKey { harness, model } = read_key(row)?;
            let (price_source, price_from) = book.resolve(harness, &model).provenance();
            if matches!(price_source, PriceSource::Estimated | PriceSource::None) {
                list.push(RecentUnlisted {
                    model: UnlistedModel {
                        harness,
                        model,
                        requests: row.get(2)?,
                        first_seen_ms: row.get(3)?,
                        price_source,
                        price_from,
                    },
                    last_seen_ms: row.get(4)?,
                });
            }
        }
        Ok(list)
    }

    /// Legacy requests can resume early lookup immediately, ahead of the paced upgrade.
    pub fn legacy_unlisted_since(&self, since: i64) -> StoreResult<Vec<(ModelKey, i64)>> {
        if !self.price_upgrade_pending()? {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT harness, model, MIN(ts_ms) FROM events WHERE ts_ms >= ?
              AND price_source IS NULL AND priced = 0 GROUP BY 1, 2",
        )?;
        let rows = stmt.query_map([since], |r| Ok((read_key(r)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn current_price_source(
        &self,
        harness: Harness,
        model: &str,
    ) -> (PriceSource, Option<String>) {
        static BUNDLED: OnceLock<PriceBook> = OnceLock::new();
        self.pricer
            .as_ref()
            .and_then(|pricer| pricer.price_source(harness, model))
            .unwrap_or_else(|| {
                BUNDLED
                    .get_or_init(|| PriceBook::new(PriceTable::bundled(), &[]))
                    .resolve(harness, model)
                    .provenance()
            })
    }

    /// Price tokens with the rates this connection applies to new requests.
    pub fn price_tokens(
        &self,
        harness: Harness,
        model: &str,
        tokens: &tokencup_model::TokenCounts,
    ) -> Option<f64> {
        self.pricer.as_ref()?.cost_usd(harness, model, tokens)
    }

    /// Queue stale provenance without reading request detail or restarting an
    /// existing job. Catalog diffs still reset jobs when the rates change.
    pub fn reconcile_unlisted_prices(&mut self, book: &PriceBook) -> StoreResult<()> {
        let tx = self.conn.transaction()?;
        reconcile_unlisted(&tx, book)?;
        tx.commit()?;
        Ok(())
    }

    /// Publish rates and the durable queue atomically. Subsequent ingest uses the
    /// new book, including while older requests for the same model are in flight.
    pub fn install_prices(
        &mut self,
        catalog: Option<&Catalog>,
        manual: Option<&[ManualPrice]>,
        book: Arc<PriceBook>,
        changed: &[ModelKey],
    ) -> StoreResult<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(catalog) = catalog {
            write_kv(&tx, CATALOG, catalog)?;
            let inbox = read_kv::<PriceSnapshot>(&tx, PEER_INBOX)?;
            if inbox
                .zip(catalog.snapshot.as_ref())
                .is_some_and(|(peer, applied)| peer.fetched_ms <= applied.fetched_ms)
            {
                tx.execute("DELETE FROM kv WHERE key = ?", [PEER_INBOX])?;
            }
            let rev: u64 = tx.query_row(
                "UPDATE sync_clock SET rev = rev + 1 RETURNING rev",
                [],
                |r| r.get(0),
            )?;
            write_kv(&tx, SNAPSHOT_REV, &rev)?;
        }
        if let Some(manual) = manual {
            write_kv(&tx, MANUAL, manual)?;
        }
        {
            let mut queue = tx.prepare_cached(
                "INSERT INTO price_reprice_queue (harness, model) VALUES (?, ?)
                ON CONFLICT DO UPDATE SET after_ms = excluded.after_ms, after_row = excluded.after_row",
            )?;
            for key in changed {
                queue.execute(params![key.harness.as_str(), key.model])?;
            }
        }
        reconcile_unlisted(&tx, &book)?;
        tx.commit()?;
        self.set_pricer(book);
        Ok(())
    }

    pub fn price_upgrade_pending(&self) -> StoreResult<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM price_upgrade")?
            .exists([])?)
    }

    pub fn next_price_batch(&self, book: &PriceBook) -> StoreResult<Option<PriceBatch>> {
        self.read_snapshot(|| self.read_price_batch(book))
    }

    fn read_price_batch(&self, book: &PriceBook) -> StoreResult<Option<PriceBatch>> {
        let job = self.conn.prepare_cached(
            "SELECT harness, model, after_ms, after_row FROM price_reprice_queue ORDER BY 1, 2 LIMIT 1",
        )?.query_row([], |r| Ok((read_key(r)?, r.get(2)?, r.get(3)?))).optional()?;
        job.map(|(key, after_ms, after_row)| {
            let lookup = book.resolve(key.harness, &key.model);
            let page = Self::price_events(&self.conn, Some((&key, after_ms, after_row)), None)?;
            PriceBatch::reprice(key, page, placement_revision(&self.conn)?, |t| {
                resolved_values(&lookup, t)
            })
        })
        .transpose()
    }

    pub fn next_price_upgrade(&self, book: &PriceBook) -> StoreResult<Option<PriceBatch>> {
        self.read_snapshot(|| self.read_price_upgrade(book))
    }

    fn read_price_upgrade(&self, book: &PriceBook) -> StoreResult<Option<PriceBatch>> {
        let Some((after, through)) = self
            .conn
            .prepare_cached("SELECT after_row, through_row FROM price_upgrade")?
            .query_row([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            .optional()?
        else {
            return Ok(None);
        };
        let end = self.conn.prepare_cached(
            "SELECT MAX(rowid) FROM (SELECT rowid FROM events WHERE rowid > ? AND rowid <= ? ORDER BY rowid LIMIT ?)",
        )?.query_row(params![after, through, PAGE], |r| r.get::<_, Option<i64>>(0))?;
        let changes = if let Some(end) = end {
            Self::price_events(&self.conn, None, Some((after, end)))?
                .into_iter()
                .map(|event| {
                    let lookup = book.resolve(event.bucket.harness, &event.bucket.model);
                    let new = if lookup.source == PriceSource::None {
                        (event.cost, event.savings, 0, None)
                    } else {
                        resolved_values(&lookup, &event.tokens)?
                    };
                    Ok(Patch { event, new })
                })
                .collect::<StoreResult<Vec<_>>>()?
        } else {
            Vec::new()
        };
        Ok(Some(PriceBatch {
            cursor: Cursor::Upgrade(end),
            placement_revision: placement_revision(&self.conn)?,
            changes,
        }))
    }

    fn price_events(
        conn: &Connection,
        model: Option<(&ModelKey, i64, i64)>,
        upgrade: Option<(i64, i64)>,
    ) -> StoreResult<Vec<PriceEvent>> {
        const COLUMNS: &str = "rowid, id, ts_ms, local_date, harness, COALESCE(cwd, '__unknown__'),
            model, COALESCE(project_id, ''), session_id, local_hour, weekday, route,
            input, output, cache_read, cache_write, cache_write_1h, reasoning,
            cost_usd, cache_savings_usd, price_source, price_from, price_patch, imported_route, priced";
        let mut fields = conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM routed_events {}",
            if model.is_some() {
                "WHERE model = ? AND harness = ? AND ts_ms >= ? AND (ts_ms, rowid) > (?, ?)
                 ORDER BY ts_ms, rowid LIMIT ?"
            } else {
                "WHERE rowid > ? AND rowid <= ? AND priced = 0 AND price_source IS NULL ORDER BY rowid"
            }
        ))?;
        let rows = match (model, upgrade) {
            (Some((key, ts, id)), _) => fields.query_map(
                params![key.model, key.harness.as_str(), ts, ts, id, PAGE],
                read_event,
            )?,
            (_, Some((after, end))) => fields.query_map(params![after, end], read_event)?,
            _ => return Ok(Vec::new()),
        };
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn apply_price_batch(&mut self, batch: PriceBatch, book: &PriceBook) -> StoreResult<usize> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !batch.changes.is_empty() && placement_revision(&tx)? != batch.placement_revision {
            return Ok(0);
        }
        let total = batch.changes.len();
        let updated = apply_patches(&tx, batch.changes)?;
        if updated != total {
            // A concurrent ingest or deletion changed a candidate. Keep the cursor
            // so the next page is computed from the current data.
            tx.commit()?;
            return Ok(updated);
        }
        match batch.cursor {
            Cursor::Reprice(key, Some((ts, id))) => {
                tx.execute("UPDATE price_reprice_queue SET after_ms = ?, after_row = ? WHERE (harness, model) = (?, ?)",
                    params![ts, id, key.harness.as_str(), key.model])?;
            }
            Cursor::Reprice(key, None) => {
                if let Some(from) = &book.resolve(key.harness, &key.model).from {
                    // The completed job verified every retained row under this
                    // book. Fill any counts missing from before schema 25.
                    tx.execute(
                        "INSERT INTO price_seen_estimates
                         SELECT harness, model, ?3, requests FROM price_seen
                         WHERE (harness, model) = (?1, ?2) AND requests > 0
                         ON CONFLICT DO UPDATE SET requests = excluded.requests
                         WHERE requests != excluded.requests",
                        params![key.harness.as_str(), key.model, from],
                    )?;
                }
                tx.execute(
                    "DELETE FROM price_reprice_queue WHERE (harness, model) = (?, ?)",
                    params![key.harness.as_str(), key.model],
                )?;
            }
            Cursor::Upgrade(Some(row)) => {
                tx.execute("UPDATE price_upgrade SET after_row = ?", [row])?;
            }
            Cursor::Upgrade(None) => {
                tx.execute("DELETE FROM price_upgrade", [])?;
                reconcile_unlisted(&tx, book)?;
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    /// Explicit maintenance operation for callers that need to rebuild all retained costs.
    pub fn reprice_all(&mut self, pricer: &dyn Pricer) -> StoreResult<()> {
        let keys = self.price_models()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for key in keys {
            let (mut ts, mut row) = (i64::MIN, 0);
            loop {
                let page = Self::price_events(&tx, Some((&key, ts, row)), None)?;
                let Some(last) = page.last() else {
                    break;
                };
                (ts, row) = (last.ts, last.row);
                let batch = PriceBatch::reprice(key.clone(), page, (0, 0), |tokens| {
                    let (cost, savings, source, from) =
                        price(Some(pricer), key.harness, &key.model, tokens, None)?;
                    Ok((cost, savings, source_code(source), from))
                })?;
                apply_patches(&tx, batch.changes)?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

fn reconcile_unlisted(conn: &Connection, book: &PriceBook) -> StoreResult<()> {
    let mut seen =
        conn.prepare_cached("SELECT harness, model, requests FROM price_seen WHERE requests > 0")?;
    let mut matching = conn.prepare_cached(
        "SELECT requests FROM price_seen_estimates WHERE (harness, model, price_from) = (?, ?, ?)",
    )?;
    let mut queue = conn.prepare_cached(
        "INSERT OR IGNORE INTO price_reprice_queue (harness, model) VALUES (?, ?)",
    )?;
    let mut rows = seen.query([])?;
    while let Some(row) = rows.next()? {
        let key = read_key(row)?;
        let harness = key.harness.as_str();
        let resolved = book.resolve(key.harness, &key.model);
        let stale = match resolved.source {
            PriceSource::Listed | PriceSource::Manual => true,
            PriceSource::Estimated => {
                let requests: i64 = row.get(2)?;
                matching
                    .query_row(params![harness, key.model, resolved.from], |r| r.get(0))
                    .optional()?
                    != Some(requests)
            }
            PriceSource::None => false,
        };
        if stale {
            queue.execute(params![harness, key.model])?;
        }
    }
    Ok(())
}

fn resolved_values(lookup: &ResolvedPrice, tokens: &TokenCounts) -> StoreResult<PriceValues> {
    let cost = lookup
        .rates
        .as_ref()
        .map(|rates| finite(rates.cost(tokens), "cost_usd"))
        .transpose()?;
    let savings = lookup
        .rates
        .as_ref()
        .map_or(0.0, |rates| rates.savings(tokens));
    Ok((
        cost,
        finite(savings, "cache_savings_usd")?,
        source_code(lookup.source),
        lookup.from.clone(),
    ))
}

fn placement_revision(conn: &Connection) -> StoreResult<(i64, i64)> {
    Ok(conn
        .prepare_cached(
            "SELECT routes, revision FROM subscription_usage_revision, project_merge_revision",
        )?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?)
}

fn read_key(r: &Row<'_>) -> rusqlite::Result<ModelKey> {
    Ok(ModelKey {
        harness: read_harness(r, 0)?,
        model: r.get(1)?,
    })
}

struct PriceEvent {
    row: i64,
    id: String,
    ts: i64,
    bucket: Bucket,
    project: String,
    session: String,
    hour: u8,
    weekday: u8,
    route: String,
    tokens: tokencup_model::TokenCounts,
    cost: Option<f64>,
    savings: f64,
    source: Option<u8>,
    from: Option<String>,
    pass: bool,
    imported_route: Option<String>,
    priced: bool,
}

fn read_event(r: &Row<'_>) -> rusqlite::Result<PriceEvent> {
    Ok(PriceEvent {
        row: r.get(0)?,
        id: r.get(1)?,
        ts: r.get(2)?,
        bucket: Bucket {
            local_date: r.get(3)?,
            harness: read_harness(r, 4)?,
            cwd: r.get(5)?,
            model: r.get(6)?,
        },
        project: r.get(7)?,
        session: r.get(8)?,
        hour: r.get(9)?,
        weekday: r.get(10)?,
        route: r.get(11)?,
        tokens: read_tokens(r, 12)?,
        cost: r.get(18)?,
        savings: r.get(19)?,
        source: r.get(20)?,
        from: r.get(21)?,
        pass: r.get(22)?,
        imported_route: r.get(23)?,
        priced: r.get(24)?,
    })
}

type PriceValues = (Option<f64>, f64, u8, Option<String>);

struct Patch {
    event: PriceEvent,
    new: PriceValues,
}

enum Cursor {
    Reprice(ModelKey, Option<(i64, i64)>),
    Upgrade(Option<i64>),
}

pub struct PriceBatch {
    cursor: Cursor,
    placement_revision: (i64, i64),
    changes: Vec<Patch>,
}

impl PriceBatch {
    fn reprice(
        key: ModelKey,
        page: Vec<PriceEvent>,
        placement_revision: (i64, i64),
        mut rates: impl FnMut(&tokencup_model::TokenCounts) -> StoreResult<PriceValues>,
    ) -> StoreResult<Self> {
        let progress = page.last().map(|event| (event.ts, event.row));
        let mut changes = Vec::new();
        for event in page {
            let new = rates(&event.tokens)?;
            let observed = event.source.unwrap_or(u8::from(event.priced));
            if (event.cost, event.savings, observed, event.from.as_ref())
                != (new.0, new.1, new.2, new.3.as_ref())
            {
                changes.push(Patch { event, new });
            }
        }
        Ok(Self {
            cursor: Cursor::Reprice(key, progress),
            placement_revision,
            changes,
        })
    }
}

#[derive(Default)]
struct Diff {
    cost: f64,
    savings: f64,
    estimated: f64,
    estimated_requests: i64,
    unpriced: i64,
    cost_changed: bool,
}

impl Diff {
    fn provenance_changed(&self) -> bool {
        self.estimated != 0.0 || self.estimated_requests != 0 || self.unpriced != 0
    }

    fn add(&mut self, e: &PriceEvent, new: &PriceValues) {
        let old_cost = e.cost.unwrap_or_default();
        let new_cost = new.0.unwrap_or_default();
        self.cost += new_cost - old_cost;
        self.cost_changed |= new_cost != old_cost;
        self.savings += new.1 - e.savings;
        self.estimated +=
            new_cost * f64::from(new.2 == 2) - old_cost * f64::from(e.source == Some(2));
        self.estimated_requests += i64::from(new.2 == 2) - i64::from(e.source == Some(2));
        self.unpriced += i64::from(new.2 == 0) - i64::from(e.source == Some(0));
    }
}

fn apply_patches(conn: &Connection, changes: Vec<Patch>) -> StoreResult<usize> {
    let mut update = conn.prepare_cached(
        "UPDATE events SET cost_usd = ?1, cache_savings_usd = ?2, priced = ?1 IS NOT NULL,
            price_source = ?3, price_from = ?4, price_patch = NOT price_patch
         WHERE rowid = ?5 AND id = ?6 AND ts_ms = ?7 AND harness = ?8 AND model = ?9
            AND (input, output, cache_read, cache_write, cache_write_1h, cost_usd, cache_savings_usd,
                 price_source, price_from, price_patch, local_date, COALESCE(cwd, '__unknown__'),
                 COALESCE(project_id, ''), session_id, local_hour, weekday, imported_route)
             IS (?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
    )?;
    let mut days = HashMap::<&Bucket, Diff>::new();
    let mut hours = HashMap::<_, Diff>::new();
    let mut sessions = HashMap::<_, Diff>::new();
    let mut estimates = HashMap::<_, i64>::new();
    let mut request =
        conn.prepare_cached("UPDATE read_request_index SET cost_usd = ? WHERE event_id = ?")?;
    let mut affected_harnesses = HashSet::new();
    let mut changed = 0;
    for Patch { event: e, new } in &changes {
        let t = &e.tokens;
        if update.execute(params![
            new.0,
            new.1,
            new.2,
            new.3,
            e.row,
            e.id,
            e.ts,
            e.bucket.harness.as_str(),
            e.bucket.model,
            t.input,
            t.output,
            t.cache_read,
            t.cache_write,
            t.cache_write_1h,
            e.cost,
            e.savings,
            e.source,
            e.from,
            e.pass,
            e.bucket.local_date,
            e.bucket.cwd,
            e.project,
            e.session,
            e.hour,
            e.weekday,
            e.imported_route
        ])? == 0
        {
            continue;
        }
        changed += 1;
        let harness = e.bucket.harness.as_str();
        let model = e.bucket.model.as_str();
        affected_harnesses.insert(harness);
        let old_from = e.from.as_deref().filter(|_| e.source == Some(2));
        let new_from = new.3.as_deref().filter(|_| new.2 == 2);
        if old_from != new_from {
            if let Some(from) = old_from {
                *estimates.entry((harness, model, from)).or_default() -= 1;
            }
            if let Some(from) = new_from {
                *estimates.entry((harness, model, from)).or_default() += 1;
            }
        }
        if new.0.unwrap_or_default() != e.cost.unwrap_or_default() {
            request.execute(params![new.0.unwrap_or_default(), e.id])?;
        }
        days.entry(&e.bucket).or_default().add(e, new);
        let common = (
            hour_floor(e.ts),
            &e.bucket.local_date,
            e.bucket.harness.as_str(),
            &e.project,
            &e.bucket.model,
            &e.route,
        );
        hours
            .entry((common, e.weekday, e.hour))
            .or_default()
            .add(e, new);
        let session = sessions.entry((common, &e.session)).or_default();
        session.add(e, new);
        // Session reads already count legacy unpriced flags before backfill.
        session.unpriced -= i64::from(e.source.is_none() && !e.priced);
    }
    // Count provenance changes once per origin, like the other rollup deltas.
    // Old B96 rows can be missing from the summary until their first pass.
    for ((harness, model, from), delta) in estimates {
        conn.prepare_cached(
            "INSERT INTO price_seen_estimates VALUES (?1, ?2, ?3, max(0, ?4))
             ON CONFLICT DO UPDATE SET requests = max(0, requests + ?4)",
        )?
        .execute(params![harness, model, from, delta])?;
        conn.prepare_cached(
            "DELETE FROM price_seen_estimates
             WHERE (harness, model, price_from) = (?, ?, ?) AND requests = 0",
        )?
        .execute(params![harness, model, from])?;
    }
    let mut day = conn.prepare_cached(
        "UPDATE daily_rollups SET cost_usd = max(0.0, cost_usd + ?5),
              cache_savings_usd = cache_savings_usd + ?6,
              estimated_cost_usd = CASE WHEN estimated_requests + ?9 = 0 THEN 0.0 ELSE estimated_cost_usd + ?7 END,
              unpriced_requests = unpriced_requests + ?8, estimated_requests = estimated_requests + ?9
         WHERE (local_date, harness, cwd, model) = (?1, ?2, ?3, ?4)",
    )?;
    let mut sync = conn.prepare_cached("INSERT OR IGNORE INTO sync_dirty VALUES (?, ?, ?, ?)")?;
    let mut usage = HashSet::new();
    let mut repairs = HashSet::new();
    let mut sync_hours = HashSet::new();
    for (b, d) in days {
        day.execute(params![
            b.local_date,
            b.harness.as_str(),
            b.cwd,
            b.model,
            d.cost,
            d.savings,
            d.estimated,
            d.unpriced,
            d.estimated_requests
        ])?;
        if d.cost_changed || d.provenance_changed() {
            sync.execute(params!["day", b.local_date, b.harness.as_str(), b.model])?;
        }
    }
    for (((start, date, harness, project, model, route), weekday, hour), d) in hours {
        if d.cost_changed {
            usage.insert((start, harness, model, route));
            repairs.insert(start.div_euclid(86_400_000));
        }
        if d.cost_changed || d.provenance_changed() {
            sync_hours.insert((start, harness, model));
        }
        let args = params![
            start,
            date,
            harness,
            project,
            model,
            weekday,
            hour,
            route,
            d.cost,
            d.savings,
            d.estimated,
            d.unpriced,
            d.estimated_requests
        ];
        let updated = conn.prepare_cached(
            "UPDATE read_hour_usage_routes SET cost_usd = max(0.0, cost_usd + ?9), cache_savings_usd = cache_savings_usd + ?10,
              estimated_cost_usd = CASE WHEN estimated_requests + ?13 = 0 THEN 0.0 ELSE estimated_cost_usd + ?11 END,
              unpriced_requests = unpriced_requests + ?12, estimated_requests = estimated_requests + ?13
             WHERE (hour_ms, local_date, harness, project_key, model, weekday, local_hour, route) = (?1,?2,?3,?4,?5,?6,?7,?8)",
        )?.execute(args)?;
        if updated == 0 {
            conn.prepare_cached(
                "UPDATE read_hour_usage SET cost_usd = max(0.0, cost_usd + ?8), cache_savings_usd = cache_savings_usd + ?9,
                   estimated_cost_usd = CASE WHEN estimated_requests + ?12 = 0 THEN 0.0 ELSE estimated_cost_usd + ?10 END,
                   unpriced_requests = unpriced_requests + ?11, estimated_requests = estimated_requests + ?12
                 WHERE (hour_ms, local_date, harness, project_key, model, weekday, local_hour) = (?1,?2,?3,?4,?5,?6,?7)",
            )?.execute(params![start,date,harness,project,model,weekday,hour,d.cost,d.savings,d.estimated,d.unpriced,d.estimated_requests])?;
        }
    }
    let mut sync_sessions = HashSet::new();
    for (((start, date, harness, project, model, route), session), d) in sessions {
        if !d.cost_changed && !d.provenance_changed() {
            continue;
        }
        sync_sessions.insert((harness, session));
        let updated = conn.prepare_cached(
            "UPDATE read_session_hours_routes SET cost_usd = max(0.0, cost_usd + ?8),
                 estimated_cost_usd = CASE WHEN estimated_requests + ?11 = 0 THEN 0.0 ELSE estimated_cost_usd + ?9 END,
                 unpriced_requests = unpriced_requests + ?10, estimated_requests = estimated_requests + ?11
             WHERE (harness, session_id, hour_ms, local_date, project_key, model, route) = (?1,?2,?3,?4,?5,?6,?7)",
        )?.execute(params![harness,session,start,date,project,model,route,d.cost,d.estimated,d.unpriced,d.estimated_requests])?;
        if updated == 0 {
            conn.prepare_cached(
                "UPDATE read_session_hours SET cost_usd = max(0.0, cost_usd + ?7),
                     estimated_cost_usd = CASE WHEN estimated_requests + ?10 = 0 THEN 0.0 ELSE estimated_cost_usd + ?8 END,
                     unpriced_requests = unpriced_requests + ?9, estimated_requests = estimated_requests + ?10
                 WHERE (harness, session_id, hour_ms, local_date, project_key, model) = (?1,?2,?3,?4,?5,?6)",
            )?.execute(params![harness,session,start,date,project,model,d.cost,d.estimated,d.unpriced,d.estimated_requests])?;
        }
    }
    for (harness, session) in sync_sessions {
        sync.execute(params!["session", harness, session, ""])?;
    }
    for (start, harness, model) in sync_hours {
        sync.execute(params!["hour", format!("{start:018}"), harness, model])?;
    }
    for day in repairs {
        conn.prepare_cached(
            "INSERT INTO subscription_usage_repairs VALUES (?, 1)
             ON CONFLICT (day) DO UPDATE SET revision = revision + 1",
        )?
        .execute([day])?;
    }
    if !usage.is_empty() {
        let revision: i64 = conn
            .prepare_cached(
                "UPDATE quota_rate_revision SET usage = usage + 1 WHERE id = 1 RETURNING usage",
            )?
            .query_row([], |r| r.get(0))?;
        let mut mark = conn.prepare_cached(
            "INSERT INTO quota_rate_usage_changes VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (hour_ms, harness, model, route) DO UPDATE SET revision = excluded.revision",
        )?;
        write_kv(conn, EVIDENCE_PENDING, &true)?;
        for (start, harness, model, route) in usage {
            mark.execute(params![start, harness, model, route, revision])?;
        }
    }
    for harness in affected_harnesses {
        conn.prepare_cached(
            "UPDATE retained_event_counts SET revision = revision + 1 WHERE harness = ?",
        )?
        .execute([harness])?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests;
