use rusqlite::types::Value;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use tokencup_model::Harness;

use crate::{Store, StoreResult};

/// Internal predicates for the routed and historical portions of subscription usage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubscriptionRoute {
    Legacy,
    Login,
    Official,
    Provider(String),
}

impl SubscriptionRoute {
    pub(crate) fn append(&self, sql: &mut String, values: &mut Vec<Value>) {
        match self {
            Self::Legacy => sql.push_str(" AND route = 'unknown'"),
            Self::Login => sql.push_str(
                " AND (route = 'unknown' OR (route = 'official' AND tokencup_official_model(harness, model)))",
            ),
            Self::Official => {
                sql.push_str(" AND route = 'official' AND tokencup_official_model(harness, model)");
            }
            Self::Provider(id) => {
                sql.push_str(" AND route = ?");
                values.push(id.clone().into());
            }
        }
    }
}

pub fn model_vendor(model: &str) -> Option<&'static str> {
    // A digit after single-letter aliases distinguishes model IDs from words like "other".
    const PREFIXES: &[(&str, &str, bool)] = &[
        ("claude-", "anthropic", false),
        ("gpt-", "openai", false),
        ("o", "openai", true),
        ("codex-", "openai", false),
        ("gemini-", "google", false),
        ("k", "kimi", true),
        ("kimi", "kimi", false),
        ("glm", "zhipu", false),
        ("mimo", "mimo", false),
        ("minimax", "minimax", false),
        ("abab", "minimax", false),
        ("deepseek", "deepseek", false),
        ("doubao", "volcengine", false),
        ("ark", "volcengine", false),
        ("qwen", "alibaba", false),
        ("step-", "stepfun", false),
        ("grok-", "xai", false),
    ];
    let normalized = model.trim().to_ascii_lowercase();
    // Some harnesses record a provider namespace before the model ID.
    let name = normalized.rsplit('/').next().unwrap_or(&normalized);
    PREFIXES.iter().find_map(|&(prefix, vendor, needs_digit)| {
        let suffix = name.strip_prefix(prefix)?;
        (!needs_digit || suffix.as_bytes().first().is_some_and(u8::is_ascii_digit))
            .then_some(vendor)
    })
}

pub fn timeline_vendor(harness: Harness, model: &str) -> Option<&'static str> {
    match harness {
        Harness::Antigravity => Some("google"),
        Harness::Kimi => model_vendor(model).or(Some("kimi")),
        _ => model_vendor(model),
    }
}

/// The official rows of the subscription attribution table.
pub(crate) fn official_model(harness: Harness, model: &str) -> bool {
    match harness {
        Harness::Antigravity => true,
        Harness::Claude => model_vendor(model) == Some("anthropic"),
        Harness::Codex => model_vendor(model) == Some("openai"),
        Harness::Kimi => timeline_vendor(harness, model) == Some("kimi"),
        _ => false,
    }
}

impl Store {
    /// Imported routes enter the request index through write triggers, even
    /// before its historical backfill is complete.
    pub fn has_subscription_routes(&self) -> StoreResult<bool> {
        if self
            .conn
            .prepare_cached("SELECT 1 FROM route_logins WHERE route <> 'unknown' LIMIT 1")?
            .exists([])?
        {
            return Ok(true);
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT 1 FROM read_request_index WHERE harness = ?1 AND route < 'unknown'
             UNION ALL
             SELECT 1 FROM read_request_index WHERE harness = ?1 AND route > 'unknown'
             LIMIT 1",
        )?;
        for harness in Harness::ALL {
            if stmt.exists([harness.as_str()])? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Persist only the resolved identifier. Existing requests at or after the
    /// observation may already have landed, so repair their derived routes too.
    pub fn record_route(
        &mut self,
        harness: Harness,
        route: &str,
        observed_ms: i64,
    ) -> StoreResult<bool> {
        let harness = harness.as_str();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = tx
            .query_row(
                "SELECT route, from_ms FROM route_logins WHERE harness = ? AND to_ms IS NULL
             ORDER BY from_ms DESC LIMIT 1",
                [harness],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?;
        if current.as_ref().is_some_and(|(old, _)| old == route) {
            return Ok(false);
        }
        let boundary = current
            .as_ref()
            .map_or(observed_ms, |(_, start)| observed_ms.max(*start));
        tx.execute(
            "UPDATE route_logins SET to_ms = ?2 WHERE harness = ?1 AND to_ms IS NULL AND from_ms < ?2",
            params![harness, boundary],
        )?;
        tx.execute(
            "INSERT INTO route_logins VALUES (?1, ?3, ?2, NULL)
             ON CONFLICT(harness, from_ms) DO UPDATE SET route = excluded.route",
            params![harness, boundary, route],
        )?;
        tx.execute(
            "UPDATE read_request_index SET route = ?3 WHERE harness = ?1 AND ts_ms >= ?2
             AND event_id IN (SELECT id FROM events WHERE harness = ?1 AND ts_ms >= ?2 AND imported_route IS NULL)",
            params![harness, boundary, route],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO read_dirty_days
             SELECT DISTINCT local_date FROM events WHERE harness = ? AND ts_ms >= ? AND imported_route IS NULL",
            params![harness, boundary],
        )?;
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use tokencup_model::{TimeRange, TokenCounts, UsageEvent};

    use super::*;
    use crate::UsageFilter;

    #[test]
    fn timeline_repairs_already_stored_rows_and_partitions_one_hour() -> StoreResult<()> {
        let mut store = Store::open_in_memory()?;
        let start = 1_750_000_000_000i64.div_euclid(3_600_000) * 3_600_000;
        let event = |id: &str, ts_ms| UsageEvent {
            id: id.into(),
            harness: Harness::Claude,
            ts_ms,
            session_id: "one".into(),
            model: "claude-fixture".into(),
            tokens: TokenCounts {
                output: 50,
                ..Default::default()
            },
            latency_ms: Some(1_000),
            ttft_ms: Some(50),
            timing_estimated: false,
            cost_usd: Some(1.0),
            project_id: None,
            cwd: None,
            git_branch: None,
            tool_calls: 0,
            tool_names: Vec::new(),
            capture: Default::default(),
            is_subagent: false,
            is_error: false,
        };
        store.write_events(vec![
            event("before", start),
            event("during", start + 100),
            event("after", start + 200),
        ])?;
        assert!(store.record_route(Harness::Claude, "official", start + 100)?);
        assert!(!store.record_route(Harness::Claude, "official", start + 150)?);
        assert!(store.record_route(Harness::Claude, "relay", start + 200)?);
        let range = TimeRange {
            from_ms: start,
            to_ms: start + 3_600_000,
        };
        for (route, id) in [
            ("unknown", "before"),
            ("official", "during"),
            ("relay", "after"),
        ] {
            let route_filter = match route {
                "unknown" => SubscriptionRoute::Legacy,
                "official" => SubscriptionRoute::Official,
                route => SubscriptionRoute::Provider(route.into()),
            };
            let filter = UsageFilter {
                subscription_route: Some(&route_filter),
                ..Default::default()
            };
            let mut ids = Vec::new();
            store.for_each_event_in_range(range, filter, |event| ids.push(event.event.id))?;
            assert_eq!(ids, [id]);
            assert_eq!(
                store
                    .hour_usage(range, filter)?
                    .iter()
                    .map(|hour| hour.requests)
                    .sum::<u64>(),
                1
            );
            let mut timings = 0;
            store.timing_histograms(range, filter, |_, _, samples| {
                timings += samples.iter().map(|sample| sample.count).sum::<u64>();
            })?;
            assert_eq!(timings, 1);
        }
        Ok(())
    }
}
