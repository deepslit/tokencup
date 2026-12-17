//! Subscription / rate-limit quota snapshots (Claude 5h + weekly, Codex
//! 5h + weekly, coding plans…).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::Harness;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum QuotaWindowKind {
    /// Rolling 5-hour session window.
    FiveHour,
    /// 7-day window across all models.
    Weekly,
    /// 7-day window for Opus-class models (Claude).
    WeeklyOpus,
    /// 7-day window for Sonnet-class models (Claude).
    WeeklySonnet,
    Daily,
    Monthly,
    /// Provider-specific window; label explains it.
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct QuotaWindow {
    pub kind: QuotaWindowKind,
    /// Display label, e.g. "5h", "Weekly", "Opus weekly".
    pub label: String,
    /// 0..=100.
    pub used_percent: f64,
    #[ts(type = "number | null")]
    pub resets_at_ms: Option<i64>,
    pub window_minutes: Option<u32>,
    /// Model pool the window belongs to when one account has several, e.g. Antigravity "Gemini" and
    /// "Claude and GPT". The UI groups windows by it. Null: the account's only pool.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub scope: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum QuotaSource {
    /// Official/usage HTTP endpoint using the harness's own stored credentials.
    Api,
    /// Read offline from session logs (e.g. Codex rollout `rate_limits`).
    SessionLog,
    /// Spawned the harness CLI (e.g. `agy usage --json`).
    Cli,
}

/// Quota state of one account at one moment. Stored as a time series so the
/// insights layer can compute burn rate and forecasts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct QuotaSnapshot {
    pub harness: Harness,
    /// Stable account key (e.g. email hash / account id / "default"). Never a secret.
    pub account_key: String,
    /// Display label for the account, e.g. "Claude Max", "ChatGPT Pro".
    pub account_label: Option<String>,
    /// Platform that sells the plan: `anthropic`, `openai`, `google`, `kimi`, `zhipu`, `minimax`, `mimo`,
    /// `volcengine`, … The Quotas page groups by this (a MiMo plan used through Claude Code is `mimo`, not
    /// Claude). Null on old snapshots: fall back to `harness`.
    #[serde(default)]
    pub vendor: Option<String>,
    /// `ProviderConfig.id` when the snapshot came from an API-key provider (cc-switch or manual).
    #[serde(default)]
    pub provider_id: Option<String>,
    /// Plan as reported (e.g. "max_20x", "prolite").
    pub plan: Option<String>,
    pub source: QuotaSource,
    #[ts(type = "number")]
    pub fetched_ms: i64,
    pub windows: Vec<QuotaWindow>,
    /// Remaining prepaid credits / balance in USD, when the provider reports it.
    pub credits_usd: Option<f64>,
    /// Set when the fetch failed; `windows` may then be empty or stale.
    pub error: Option<String>,
}

// ---- Quota share (0.27.0, docs/design/QUOTA-SHARE.md) ----

/// How `get_quota_shares` groups its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum QuotaShareGroup {
    /// Whole range: one row, key "".
    Total,
    Harness,
    Model,
    /// Project id (merged ids resolve to the surviving project).
    Project,
    /// "<harness>:<sessionId>".
    Session,
    /// Local date "YYYY-MM-DD".
    Day,
    /// Local hour start, epoch ms as a decimal string.
    Hour,
}

/// One quota pool a share is measured against: one subscription's window, and for vendors with several pools
/// (Antigravity "Gemini" vs "Claude and GPT") one pool of it. Contract 0.28.0, docs/design/QUOTA-SHARE.md.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct QuotaSharePool {
    /// Stable id: "<subscriptionId>|<windowKind>|<scope or empty>".
    pub id: String,
    /// `AppSettings.subscriptions[].id`.
    pub subscription_id: String,
    /// Display label, e.g. "Claude Max 5x" or "Antigravity · Gemini".
    pub label: String,
    pub harness: Harness,
    pub window_kind: QuotaWindowKind,
    /// Vendor scope label for multi-pool vendors; null for single-pool.
    pub scope: Option<String>,
    /// Latest vendor-reported used percent of the current window (0..=100); null when unknown.
    pub used_percent_now: Option<f64>,
    /// The learned formula applied to the current window's usage (window start to now, local and peers). Shown next
    /// to `used_percent_now` and never forced equal to it. Null while learning or with no open window.
    pub estimate_percent_now: Option<f64>,
    pub rate: QuotaRate,
}

/// Whether a pool's learned rate is good enough to show percents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum QuotaRateStatus {
    /// Not enough evidence yet: no shares for this pool; the UI says how far learning got.
    Learning,
    Ready,
}

/// The learned conversion of one pool: estimated percent = cost_usd × weight(model) × rate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct QuotaRate {
    pub status: QuotaRateStatus,
    /// Percent of one window per API-equivalent USD for the pool's reference model (weight 1). Null while learning.
    pub percent_per_usd: Option<f64>,
    /// Relative error of the estimate from a rolling backtest (0.12 = ±12 %). Null while learning.
    pub uncertainty: Option<f64>,
    /// Distinct days with observed quota rises in the fit.
    pub evidence_days: u32,
    /// Sum of observed rises in the fit, percent points.
    pub evidence_percent: f64,
    /// While learning: rough days of usage still needed at the current pace. Null when ready or unknown.
    pub need_days: Option<u32>,
    /// First quota reading of this pool. Shares of usage before it are extrapolated.
    #[ts(type = "number | null")]
    pub tracked_from_ms: Option<i64>,
}

/// Estimated percent of one pool's window used by one slice. Never summed across pools.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct QuotaShare {
    pub pool_id: String,
    /// Percent of one window (100 = one full window). Can exceed 100 over ranges spanning several windows.
    pub percent: f64,
    /// True when part of the slice lies before the pool's `rate.trackedFromMs` (推算).
    pub extrapolated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct QuotaShareRow {
    pub key: String,
    /// Sorted by percent, highest first. Only ready pools.
    pub shares: Vec<QuotaShare>,
}

/// `get_quota_shares({ range, group, window, scope })`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct QuotaShares {
    /// The previous rates remain visible while replacement rates are computed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub recalculating: Option<bool>,
    /// Every pool in scope, learning ones included (so the UI can say "还在学习").
    pub pools: Vec<QuotaSharePool>,
    /// Only keys with at least one share; keys without (API-key usage, learning pools) are absent.
    pub rows: Vec<QuotaShareRow>,
}

/// Learned quota multiplier of one model inside one pool, relative to the pool's reference model (= 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct QuotaModelWeight {
    pub pool_id: String,
    pub model: String,
    /// Quota used per API-equivalent dollar, relative to the reference model.
    pub weight: f64,
    pub reference: bool,
    /// "default" (no evidence yet, weight 1 or a published prior), "low", "medium", "high".
    pub confidence: String,
    /// Window percent observed while this model dominated; how much evidence the weight rests on.
    pub evidence_percent: f64,
    /// For an accelerated key: the vendor's published multiple of the Standard rate. The weight
    /// follows it while `confidence` is "default".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub official_multiple: Option<f64>,
}
