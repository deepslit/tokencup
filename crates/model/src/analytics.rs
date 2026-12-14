//! Range-driven analytics tables, request log and series (contract 0.19.0,
//! docs/design/ANALYTICS.md section A).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{Harness, TimeRange, TokenCounts};

/// Outcome of one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum RequestStatus {
    Ok,
    Error,
}

/// Why a request failed (0.23.0, docs/design/ANALYTICS.md §B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ErrorKind {
    /// 429 / rate or usage limit reached.
    RateLimit,
    /// 529 / overloaded / capacity.
    Overloaded,
    /// The prompt exceeded the model's context window.
    ContextOverflow,
    /// 401 / 403, expired or invalid login or key.
    Auth,
    /// Connection reset, DNS, TLS, proxy errors.
    Network,
    Timeout,
    Other,
}

/// Sort order of the request log. Default: newest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum RequestSort {
    #[default]
    Newest,
    Oldest,
    CostDesc,
    TokensDesc,
    LatencyDesc,
}

/// `get_requests` filter. Every filter is optional; `limit` ≤ 500.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RequestQuery {
    pub range: TimeRange,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub harness: Option<Harness>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub model: Option<String>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub project_id: Option<String>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub session_id: Option<String>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub status: Option<RequestStatus>,
    #[serde(default)]
    #[ts(optional)]
    pub sort: Option<RequestSort>,
    pub limit: u32,
    /// Offset paging (0.19.0). Ignored when `cursor` is set.
    #[serde(default)]
    pub offset: u32,
    /// Since 0.20.0: `RequestPage.nextCursor` of the previous page; opaque. Stable while new
    /// requests arrive (no duplicates, no gaps). Null = first page.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub cursor: Option<String>,
}

/// One request (one model call) in the request log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RequestRow {
    pub id: String,
    #[ts(type = "number")]
    pub ts_ms: i64,
    pub harness: Harness,
    pub model: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub session_id: String,
    pub tokens: TokenCounts,
    pub cost_usd: f64,
    #[ts(type = "number | null")]
    pub latency_ms: Option<i64>,
    #[ts(type = "number | null")]
    pub ttft_ms: Option<i64>,
    /// Output tokens / s of this request (docs/design/SPEED.md); null when not measurable.
    pub speed: Option<f64>,
    pub timing_estimated: bool,
    pub status: RequestStatus,
    /// Since 0.23.0: why the request failed. Null when it succeeded, or for rows captured before B60.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub error_kind: Option<ErrorKind>,
    /// Since 0.23.0: what the model saw = input + cache read + cache write tokens.
    #[serde(default)]
    #[ts(optional = nullable, type = "number | null")]
    pub context_tokens: Option<u64>,
    /// Since 0.23.0: reasoning effort / thinking level as the harness logged it ("low", "medium", "high",
    /// "xhigh", "max", or a thinking budget like "8k"); null when not logged.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub effort: Option<String>,
    pub tool_calls: u32,
    /// The device the request ran on; null = this device.
    pub device_id: Option<String>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub price_source: Option<crate::PriceSource>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub price_from: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RequestPage {
    pub rows: Vec<RequestRow>,
    /// Rows matching the query (for the tab badge and paging).
    #[ts(type = "number")]
    pub total: u64,
    /// Since 0.20.0: cursor of the next page; null when this is the last page.
    #[serde(default)]
    pub next_cursor: Option<String>,
}

/// What a breakdown table groups by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum BreakdownBy {
    Model,
    Harness,
    Project,
}

/// One row of a 模型 / 供应商 (= harness) / 项目 table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct BreakdownRow {
    pub key: String,
    pub label: String,
    /// Harnesses present in the row (one for harness rows).
    pub harnesses: Vec<Harness>,
    #[ts(type = "number")]
    pub requests: u64,
    #[ts(type = "number")]
    pub errors: u64,
    pub tokens: TokenCounts,
    pub cost_usd: f64,
    /// requests without error / requests; null when no requests.
    pub success_rate: Option<f64>,
    /// Median per-request output speed (SPEED.md).
    pub speed: Option<f64>,
    /// Since 0.20.0: p90 per-request output speed.
    #[serde(default)]
    pub speed_p90: Option<f64>,
    /// Median TTFT.
    pub ttft_ms: Option<f64>,
    /// Since 0.20.0: p90 TTFT.
    #[serde(default)]
    pub ttft_p90_ms: Option<f64>,
    pub timing_estimated: bool,
    pub cache_hit_rate: Option<f64>,
    pub cost_per_m_output: Option<f64>,
    /// Since 0.20.0: the row's total tokens per bucket over the range, buckets as `get_series`
    /// with `auto` (same count and order), for a sparkline.
    #[serde(default)]
    #[ts(type = "number[]")]
    pub trend_tokens: Vec<u64>,
    /// Since 0.20.0: the row's cost per bucket, same buckets.
    #[serde(default)]
    pub trend_cost: Vec<f64>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub unpriced_requests: Option<u64>,
}

/// Bucket size of a series. `auto`: hour up to 2 days, day up to 90 days, else week.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SeriesBucket {
    #[default]
    Auto,
    Hour,
    Day,
    Week,
}

/// Totals of a range (KPI strip).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PeriodTotals {
    #[serde(skip)]
    #[ts(skip)]
    pub estimated_cost_usd: f64,
    #[serde(skip)]
    #[ts(skip)]
    pub unpriced_requests: u64,
    pub tokens: TokenCounts,
    pub cost_usd: f64,
    #[ts(type = "number")]
    pub requests: u64,
    #[ts(type = "number")]
    pub errors: u64,
    #[ts(type = "number")]
    pub sessions: u64,
    pub cache_hit_rate: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UsagePoint {
    /// Bucket start, local time.
    #[ts(type = "number")]
    pub start_ms: i64,
    pub tokens: TokenCounts,
    pub cost_usd: f64,
    #[ts(type = "number")]
    pub requests: u64,
    #[ts(type = "number")]
    pub errors: u64,
    /// Since 0.23.0: `errors` split by kind; kinds with zero are omitted. Null for buckets before B60.
    #[serde(default)]
    #[ts(optional = nullable, as = "Option<std::collections::BTreeMap<ErrorKind, u32>>")]
    pub errors_by_kind: Option<std::collections::BTreeMap<ErrorKind, u64>>,
}

/// `get_series`: buckets over the range, plus this and the previous equal period's totals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UsageSeries {
    /// The bucket actually used (never `auto`).
    pub bucket: SeriesBucket,
    pub points: Vec<UsagePoint>,
    pub totals: PeriodTotals,
    /// The equal-length period right before `range`.
    pub previous: PeriodTotals,
    /// Since 0.20.0: the previous period's buckets, same bucket size and count, aligned by index
    /// (point i of `previousPoints` is point i of `points` shifted back one period), for the 上期虚影.
    #[serde(default)]
    pub previous_points: Vec<UsagePoint>,
    /// Since 0.20.0: present when `groupBy` was given. Top 8 groups by cost, then one `other`
    /// group with the rest; each with buckets aligned to `points`. Groups sum to `points`.
    #[serde(default)]
    pub groups: Option<Vec<SeriesGroup>>,
}

/// One stacked series of `UsageSeries.groups` (0.20.0).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SeriesGroup {
    /// Same key / label as the matching `BreakdownRow`; `other` for the rest.
    pub key: String,
    pub label: String,
    pub points: Vec<UsagePoint>,
}
