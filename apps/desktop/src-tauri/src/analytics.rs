use std::collections::VecDeque;
use std::sync::Mutex;

use tauri::ipc::{InvokeResponseBody, IpcResponse};
use tauri::{AppHandle, Manager, Runtime};
use tokencup_insights::{self as insights, Ctx};
use tokencup_model::{
    BreakdownBy, DeviceScope, Harness, RequestQuery, SeriesBucket, SessionQuery, TimeRange,
};

use crate::state::{self, CommandResult};

const CACHE_CAPACITY: usize = 48;
const CACHE_BYTES: usize = 4 * 1024 * 1024;

#[derive(PartialEq)]
pub(crate) enum AnalyticsQuery {
    Overview(
        TimeRange,
        (i64, i64),
        i32,
        Option<String>,
        Option<insights::OverviewPeerClock>,
    ),
    Sessions(SessionQuery),
    Projects(TimeRange),
    Project(String, TimeRange),
    Models(TimeRange),
    Requests(RequestQuery, Vec<Harness>),
    Breakdown(TimeRange, BreakdownBy, Vec<Harness>),
    Series(TimeRange, SeriesBucket, Option<BreakdownBy>),
}

#[derive(PartialEq)]
struct Key {
    query: AnalyticsQuery,
    scope: DeviceScope,
}

#[derive(Default)]
pub(crate) struct AnalyticsCache(Mutex<CachedResponses>);

#[derive(Default)]
struct CachedResponses {
    generation: u64,
    bytes: usize,
    entries: VecDeque<(Key, InvokeResponseBody)>,
}

impl AnalyticsCache {
    pub(crate) fn invalidate(&self) {
        if let Ok(mut cache) = self.0.lock() {
            cache.generation += 1;
            cache.bytes = 0;
            cache.entries.clear();
        }
    }

    fn lookup(&self, key: &Key) -> (u64, Option<InvokeResponseBody>) {
        let Ok(mut cache) = self.0.lock() else {
            return (0, None);
        };
        let response = cache
            .entries
            .iter()
            .position(|(existing, _)| existing == key)
            .and_then(|position| cache.entries.remove(position))
            .map(|entry| {
                let body = entry.1.clone();
                cache.entries.push_front(entry);
                body
            });
        (cache.generation, response)
    }

    fn insert(&self, generation: u64, key: Key, response: &InvokeResponseBody) {
        let bytes = body_len(response);
        if bytes > CACHE_BYTES {
            return;
        }
        if let Ok(mut cache) = self.0.lock() {
            if cache.generation == generation
                && !cache.entries.iter().any(|(existing, _)| *existing == key)
            {
                while cache.entries.len() >= CACHE_CAPACITY || cache.bytes + bytes > CACHE_BYTES {
                    let Some((_, old)) = cache.entries.pop_back() else {
                        break;
                    };
                    cache.bytes -= body_len(&old);
                }
                cache.entries.push_front((key, response.clone()));
                cache.bytes += bytes;
            }
        }
    }
}

fn body_len(response: &InvokeResponseBody) -> usize {
    match response {
        InvokeResponseBody::Json(body) => body.len(),
        InvokeResponseBody::Raw(body) => body.len(),
    }
}

fn encode(ctx: &Ctx<'_>, key: &Key) -> CommandResult<InvokeResponseBody> {
    let scope = Some(&key.scope);
    match &key.query {
        AnalyticsQuery::Overview(range, ..) => insights::overview_scoped(ctx, *range, scope)
            .map_err(state::store_error)?
            .body(),
        AnalyticsQuery::Sessions(query) => insights::sessions_scoped(ctx, query, scope)
            .map_err(state::store_error)?
            .body(),
        AnalyticsQuery::Projects(range) => insights::projects_scoped(ctx, *range, scope)
            .map_err(state::store_error)?
            .body(),
        AnalyticsQuery::Project(id, range) => insights::project_scoped(ctx, id, *range, scope)
            .map_err(state::store_error)?
            .body(),
        AnalyticsQuery::Models(range) => insights::model_stats_scoped(ctx, *range, scope)
            .map_err(state::store_error)?
            .body(),
        AnalyticsQuery::Requests(query, excluded) => {
            insights::requests_excluding(ctx, query, scope, excluded)
                .map_err(state::store_error)?
                .body()
        }
        AnalyticsQuery::Breakdown(range, by, excluded) => {
            insights::breakdown_excluding(ctx, *range, *by, scope, excluded)
                .map_err(state::store_error)?
                .body()
        }
        AnalyticsQuery::Series(range, bucket, group_by) => {
            insights::series_grouped(ctx, *range, *bucket, *group_by, scope)
                .map_err(state::store_error)?
                .body()
        }
    }
    .map_err(|error| error.to_string())
}

pub(crate) fn overview(
    cache: &AnalyticsCache,
    ctx: &Ctx<'_>,
    range: TimeRange,
    scope: Option<&DeviceScope>,
) -> CommandResult<InvokeResponseBody> {
    ctx.store
        .read_snapshot(|| {
            let peer_clock = insights::overview_peer_clock(ctx, range)?;
            // Hourly peer coverage and subscription attribution have additional
            // timestamp boundaries beyond the daily chart's calendar.
            if scope.is_some_and(|scope| scope.subscription.is_some())
                || (peer_clock.is_some() && insights::overview_uses_hourly_series(range))
            {
                return Ok(insights::overview_scoped(ctx, range, scope)?
                    .body()
                    .map_err(|_| "Could not encode Overview".into()));
            }
            let key = Key {
                query: AnalyticsQuery::Overview(
                    range,
                    ctx.store.overview_revision()?,
                    chrono::Local::now().offset().local_minus_utc(),
                    // The settings snapshot may predate the cache generation lookup.
                    ctx.settings.statistics_time_zone.clone(),
                    peer_clock,
                ),
                scope: scope.cloned().unwrap_or_default(),
            };
            let (generation, cached) = cache.lookup(&key);
            if let Some(body) = cached {
                return Ok(Ok(body));
            }
            let result = encode(ctx, &key);
            if let Ok(body) = &result {
                cache.insert(generation, key, body);
            }
            Ok(result)
        })
        .map_err(state::store_error)?
}

pub(crate) async fn read<R: Runtime>(
    app: AppHandle<R>,
    command: &'static str,
    query: AnalyticsQuery,
    scope: Option<DeviceScope>,
) -> CommandResult<InvokeResponseBody> {
    let mut scope = scope.unwrap_or_default();
    scope.devices.sort_unstable();
    scope.devices.dedup();
    let key = Key { query, scope };
    // Capture this before the read worker takes its settings snapshot. A
    // settings change during checkout must also prevent a stale cache insert.
    let (generation, cached) = app.state::<state::AppState>().analytics.lookup(&key);
    if let Some(body) = cached {
        let _cpu = crate::cpu::measure(command);
        return Ok(body);
    }
    state::read_with_state(app, command, move |state, ctx| {
        let (_, cached) = state.analytics.lookup(&key);
        if let Some(body) = cached {
            return Ok(body);
        }
        let body = encode(ctx, &key)?;
        // Peer coverage and subscription attribution can shift with the
        // clock even when the local usage generation has not changed.
        let clock_sensitive = matches!(
            key.query,
            AnalyticsQuery::Sessions(_)
                | AnalyticsQuery::Projects(_)
                | AnalyticsQuery::Project(_, _)
                | AnalyticsQuery::Models(_)
        ) && (key.scope.subscription.is_some()
            || !ctx
                .store
                .peer_summaries()
                .map_err(state::store_error)?
                .is_empty());
        if !clock_sensitive {
            state.analytics.insert(generation, key, &body);
        }
        Ok(body)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_overview_cannot_poison_a_different_calendar() {
        let dir = tempfile::tempdir().unwrap();
        let store = tokencup_store::Store::open(dir.path().join("overview.db")).unwrap();
        let cache = AnalyticsCache::default();
        let range = TimeRange {
            from_ms: 1_800_000_000_000,
            to_ms: 1_800_259_200_000,
        };
        let query = |zone: &str| {
            let mut settings = insights::settings::defaults();
            settings.statistics_time_zone = Some(zone.into());
            let ctx = Ctx {
                store: &store,
                now_ms: range.to_ms,
                settings: &settings,
            };
            let InvokeResponseBody::Json(data) = overview(&cache, &ctx, range, None).unwrap()
            else {
                panic!("expected JSON");
            };
            serde_json::from_str::<serde_json::Value>(&data).unwrap()["series"][0]["tsMs"]
                .as_i64()
                .unwrap()
        };
        let beijing = query("Asia/Shanghai");
        cache.invalidate();
        let pacific = query("America/Los_Angeles");
        assert_ne!(beijing, pacific);
        assert_eq!(query("Asia/Shanghai"), beijing);
    }
}
