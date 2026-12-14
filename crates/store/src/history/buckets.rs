use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, Connection, OptionalExtension};
use tokencup_collector::project::ProjectResolver;
use tokencup_model::{Harness, Pricer, TokenCounts, UsageEvent};

use super::{delete_active, insert, Active, Affected, Changes, DAY};
use crate::{rollups::read_tokens, StoreResult};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Bucket {
    start: i64,
    end: i64,
    model: String,
}

impl Bucket {
    fn width(&self) -> i64 {
        self.end - self.start
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.start < other.end
            && other.start < self.end
            && (self.model == other.model || self.model.is_empty() || other.model.is_empty())
    }

    fn id(&self, harness: &str) -> String {
        format!(
            "history:bucket:{harness}:{}:{}:{}",
            self.start, self.end, self.model
        )
    }

    fn local_date(&self) -> Option<chrono::NaiveDate> {
        if self.width() < 23 * 3_600_000 {
            return None;
        }
        let start = chrono::DateTime::from_timestamp_millis(self.start)?;
        Some(start.with_timezone(&chrono::Local).date_naive())
    }
}

#[derive(Default)]
struct Aggregate {
    priority: usize,
    providers: BTreeSet<Option<String>>,
    tokens: TokenCounts,
}

pub(super) fn reconcile(
    conn: &Connection,
    resolver: &mut Option<ProjectResolver>,
    pricer: Option<&dyn Pricer>,
    mut affected: Affected,
    changes: &mut Changes,
) -> StoreResult<()> {
    let has_buckets = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM history_candidates WHERE rank = 5)
          OR EXISTS(SELECT 1 FROM history_shortfalls)",
        )?
        .query_row([], |row| row.get::<_, bool>(0))?;
    if !has_buckets {
        return Ok(());
    }

    let mut days = BTreeMap::<String, BTreeSet<i64>>::new();
    for (harness, day) in std::mem::take(&mut affected.times) {
        days.entry(harness).or_default().insert(day);
    }
    for (harness, days) in days {
        let mut groups = BTreeMap::<Bucket, BTreeMap<String, Aggregate>>::new();
        let mut candidates = conn.prepare_cached(
            "SELECT from_ms, to_ms, model, source, priority, payload, imported_route FROM history_candidates
             WHERE harness = ?1 AND rank = 5 AND from_ms >= ?2 AND from_ms < ?3 AND to_ms > ?4",
        )?;
        let mut existing = BTreeSet::new();
        let mut previous = conn.prepare_cached(
            "SELECT from_ms, to_ms, model FROM history_shortfalls
             WHERE harness = ?1 AND from_ms >= ?2 AND from_ms < ?3 AND to_ms > ?4",
        )?;
        // Coalesce overlapping windows. A supported day bucket is at most
        // 25 hours. The margins include every narrower bucket that can cover it.
        for (from, to) in windows(days) {
            let args = params![harness, from - 2 * DAY, to, from];
            let mut rows = candidates.query(args)?;
            while let Some(row) = rows.next()? {
                let bucket = Bucket {
                    start: row.get(0)?,
                    end: row.get(1)?,
                    model: row.get(2)?,
                };
                let source: String = row.get(3)?;
                let aggregate = groups.entry(bucket).or_default().entry(source).or_default();
                aggregate.priority = row.get(4)?;
                aggregate.providers.insert(row.get(6)?);
                let event: UsageEvent = serde_json::from_str(&row.get::<_, String>(5)?)?;
                aggregate.tokens.add(&event.tokens);
            }
            existing.extend(
                previous
                    .query_map(args, |row| {
                        Ok(Bucket {
                            start: row.get(0)?,
                            end: row.get(1)?,
                            model: row.get(2)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            );
        }
        for bucket in existing {
            if !groups.contains_key(&bucket) {
                changes.removed += remove(conn, &bucket.id(&harness), &mut affected)?;
            }
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups.sort_unstable_by_key(|(bucket, _)| {
            (bucket.model.is_empty(), bucket.width(), bucket.start)
        });
        for (bucket, sources) in groups {
            let Some((source, winner)) = sources
                .into_iter()
                .max_by_key(|(_, value)| (value.tokens.total(), std::cmp::Reverse(value.priority)))
            else {
                continue;
            };
            let id = bucket.id(&harness);
            let primary = covered_events(conn, &harness, &bucket)?;
            let mut covered = primary;
            let mut query = conn.prepare_cached(
                "SELECT b.from_ms, b.to_ms, b.model, e.input, e.output, e.cache_read, e.cache_write, e.cache_write_1h, e.reasoning
                 FROM history_shortfalls b JOIN events e ON e.id = b.id
                 WHERE b.harness = ?1 AND b.from_ms >= ?2 AND b.from_ms < ?3 AND b.to_ms > ?4
                 AND ((b.model = ?6 AND b.to_ms - b.from_ms < ?5) OR (b.model <> '' AND ?6 = ''))"
            )?;
            let mut rows = query.query(params![
                harness,
                bucket.start - 2 * DAY,
                bucket.end,
                bucket.start,
                bucket.width(),
                bucket.model
            ])?;
            while let Some(row) = rows.next()? {
                let other = Bucket {
                    start: row.get(0)?,
                    end: row.get(1)?,
                    model: row.get(2)?,
                };
                // Model-specific buckets cannot infer the model of an
                // unmodelled residual. Process unmodelled totals after modeled.
                if bucket.overlaps(&other)
                    && (other.model == bucket.model || bucket.model.is_empty())
                {
                    let intersection = bucket.end.min(other.end) - bucket.start.max(other.start);
                    let tokens = read_tokens(row, 3)?;
                    covered.add(&scaled(tokens, intersection as u64, other.width() as u64));
                }
            }
            let tokens = shortfall(winner.tokens, covered);
            let provider_id = (winner.providers.len() == 1)
                .then(|| winner.providers.into_iter().next().flatten())
                .flatten();
            let previous = conn.prepare_cached(
                "SELECT history_source, input, output, cache_read, cache_write, cache_write_1h, reasoning, imported_route FROM events WHERE id = ?"
            )?.query_row([&id], |row| Ok((row.get::<_, String>(0)?, read_tokens(row, 1)?, row.get::<_, Option<String>>(7)?))).optional()?;
            if previous
                .as_ref()
                .is_some_and(|(old_source, old, old_provider)| {
                    *old_source == source && *old == tokens && *old_provider == provider_id
                })
            {
                continue;
            }
            if previous.is_some() {
                changes.removed += remove(conn, &id, &mut affected)?;
            }
            if tokens.total() == 0 {
                continue;
            }
            conn.prepare_cached("INSERT INTO history_shortfalls VALUES (?, ?, ?, ?, ?, ?)")?
                .execute(params![
                    id,
                    harness,
                    bucket.start,
                    bucket.end,
                    bucket.model,
                    source
                ])?;
            let device: Option<String> = crate::read_kv(conn, "device:id")?;
            let local_date = bucket.local_date();
            let event = UsageEvent {
                session_id: format!("{id}:{}", device.as_deref().unwrap_or_default()),
                id,
                harness: Harness::parse(&harness),
                cwd: None,
                project_id: None,
                git_branch: None,
                model: if bucket.model.is_empty() {
                    "unknown".into()
                } else {
                    bucket.model
                },
                ts_ms: bucket.start,
                tokens,
                cost_usd: None,
                latency_ms: None,
                ttft_ms: None,
                timing_estimated: true,
                tool_calls: 0,
                tool_names: Vec::new(),
                is_error: false,
                capture: Default::default(),
                is_subagent: false,
            };
            changes.inserted += insert::insert(
                conn,
                resolver,
                pricer,
                vec![Active {
                    source,
                    provider_id,
                    rank: 5,
                    message: None,
                    local_date,
                    event,
                }],
            )?;
        }
    }
    Ok(())
}

fn windows(days: BTreeSet<i64>) -> Vec<(i64, i64)> {
    let mut windows: Vec<(i64, i64)> = Vec::new();
    for day in days {
        let from = day - 2 * DAY;
        let to = day + 3 * DAY;
        if let Some(last) = windows.last_mut().filter(|last| from <= last.1 + 2 * DAY) {
            last.1 = to;
        } else {
            windows.push((from, to));
        }
    }
    windows
}

fn covered_events(conn: &Connection, harness: &str, bucket: &Bucket) -> StoreResult<TokenCounts> {
    let sums = "COALESCE(SUM(input),0), COALESCE(SUM(output),0), COALESCE(SUM(cache_read),0),
                COALESCE(SUM(cache_write),0), COALESCE(SUM(cache_write_1h),0), COALESCE(SUM(reasoning),0)";
    let mut statement = conn.prepare_cached(&format!(
        "SELECT {sums} FROM events WHERE harness = ?1 AND ts_ms >= ?2 AND ts_ms < ?3
         AND (tokencup_base_model(model) = ?4 OR ?4 = '') AND (history_rank IS NULL OR history_rank < 5)"
    ))?;
    let mut total = statement.query_row(
        params![harness, bucket.start, bucket.end, bucket.model],
        |row| read_tokens(row, 0),
    )?;
    if let Some(date) = bucket.local_date() {
        // Daily rollups outlive retained detail, including history pruned
        // before the more precise coverage ledger existed.
        let date = date.to_string();
        let aggregate = conn.prepare_cached(&format!(
                "SELECT {sums} FROM daily_rollups WHERE harness = ?1 AND local_date = ?2 AND (tokencup_base_model(model) = ?3 OR ?3 = '')"
            ))?.query_row(params![harness, date, bucket.model], |row| read_tokens(row, 0))?;
        let retained = conn.prepare_cached(&format!(
                "SELECT {sums} FROM events WHERE harness = ?1 AND local_date = ?2 AND (tokencup_base_model(model) = ?3 OR ?3 = '')"
            ))?.query_row(params![harness, date, bucket.model], |row| read_tokens(row, 0))?;
        total.add(&difference(aggregate, retained));
    } else {
        let archived = conn.prepare_cached(&format!(
            "SELECT {sums} FROM history_pruned_usage WHERE harness = ?1 AND from_ms >= ?2 AND from_ms < ?3
             AND (tokencup_base_model(model) = ?4 OR ?4 = '')"
        ))?.query_row(params![harness, bucket.start, bucket.end, bucket.model], |row| read_tokens(row, 0))?;
        total.add(&archived);
    }
    Ok(total)
}

fn difference(source: TokenCounts, covered: TokenCounts) -> TokenCounts {
    let from = components(source);
    let already = components(covered);
    counts(
        std::array::from_fn(|i| from[i].saturating_sub(already[i])),
        source.reasoning.saturating_sub(covered.reasoning),
    )
}

fn remove(conn: &Connection, id: &str, affected: &mut Affected) -> StoreResult<usize> {
    conn.prepare_cached("DELETE FROM history_shortfalls WHERE id = ?")?
        .execute([id])?;
    delete_active(conn, "id = ?", [id], affected)
}

fn components(t: TokenCounts) -> [u64; 5] {
    [
        t.input,
        t.output,
        t.cache_read,
        t.cache_write,
        t.cache_write_1h,
    ]
}

fn counts(
    [input, output, cache_read, cache_write, cache_write_1h]: [u64; 5],
    reasoning: u64,
) -> TokenCounts {
    TokenCounts {
        input,
        output,
        cache_read,
        cache_write,
        cache_write_1h,
        reasoning: reasoning.min(output),
    }
}

fn scaled(tokens: TokenCounts, amount: u64, total: u64) -> TokenCounts {
    let mut cumulative = 0;
    let mut allocated = 0;
    let scale = |tokens| ((u128::from(tokens) * u128::from(amount)) / u128::from(total)) as u64;
    let fields = components(tokens).map(|field| {
        cumulative += field;
        let next = scale(cumulative);
        let part = next - allocated;
        allocated = next;
        part
    });
    counts(fields, scale(tokens.reasoning))
}

fn shortfall(source: TokenCounts, covered: TokenCounts) -> TokenCounts {
    let amount = source.total().saturating_sub(covered.total());
    if amount == 0 {
        return TokenCounts::default();
    }
    let from = components(source);
    let already = components(covered);
    let remaining = counts(
        std::array::from_fn(|i| from[i].saturating_sub(already[i])),
        source.reasoning.saturating_sub(covered.reasoning),
    );
    scaled(remaining, amount, remaining.total())
}
