//! Read models returned to the frontend by Tauri commands (see
//! `docs/API-CONTRACT.md`). Produced by `tokencup-insights`.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{Harness, QuotaSnapshot, QuotaWindowKind, SeriesBucket, TimeRange, TokenCounts};

/// One slice of a breakdown (by harness, project, model…).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Breakdown {
    /// Stable key: harness id / project id / model id.
    pub key: String,
    /// Display label: harness name / project folder name / model id.
    pub label: String,
    pub harness: Option<Harness>,
    pub cost_usd: f64,
    pub tokens: TokenCounts,
    #[ts(type = "number")]
    pub requests: u64,
    pub sessions: u32,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub unpriced_requests: Option<u64>,
}

/// A bucket of a time series. Bucket size is implied by the query
/// (hourly for a single day, daily otherwise).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SeriesPoint {
    /// Bucket start, epoch ms.
    #[ts(type = "number")]
    pub ts_ms: i64,
    pub cost_usd: f64,
    #[ts(type = "number")]
    pub tokens: u64,
    #[ts(type = "number")]
    pub requests: u64,
}

/// Change vs. the previous equal-length period, in percent (None when the
/// previous period was empty).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Delta {
    pub cost_pct: Option<f64>,
    pub tokens_pct: Option<f64>,
    pub requests_pct: Option<f64>,
}

/// `get_overview(range)` — the home screen and the floating widget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Overview {
    pub range: TimeRange,
    pub cost_usd: f64,
    pub tokens: TokenCounts,
    #[ts(type = "number")]
    pub requests: u64,
    pub sessions: u32,
    pub active_projects: u32,
    /// 0..1
    pub cache_hit_rate: f64,
    /// What cache reads saved vs. paying full input price, USD.
    pub cache_savings_usd: f64,
    /// 0..1
    pub error_rate: f64,
    pub by_harness: Vec<Breakdown>,
    /// Top 10 by cost; the rest folded into key `"__other__"`.
    pub by_project: Vec<Breakdown>,
    /// Top 10 by cost; the rest folded into key `"__other__"`.
    pub by_model: Vec<Breakdown>,
    pub series: Vec<SeriesPoint>,
    pub vs_previous: Option<Delta>,
    /// `series` split by harness (same buckets), for stacked bars. Filled for day buckets.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub series_by_harness: Option<Vec<HarnessSeries>>,
    /// Split by device (`key` = device id, `label` = device name). Present when more than one device has data.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub by_device: Option<Vec<Breakdown>>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub unpriced_requests: Option<u64>,
}

/// One harness's share of `Overview.series`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HarnessSeries {
    pub harness: Harness,
    pub points: Vec<SeriesPoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub root_path: String,
    pub remote: Option<String>,
    /// Normalized working directories associated with this project.
    pub paths: Vec<String>,
    pub hidden: bool,
    pub by_harness: Vec<Breakdown>,
    /// Top five models by cost.
    pub by_model: Vec<Breakdown>,
    pub cost_usd: f64,
    pub tokens: TokenCounts,
    #[ts(type = "number")]
    pub requests: u64,
    pub sessions: u32,
    #[ts(type = "number")]
    pub last_active_ms: i64,
    pub harnesses: Vec<Harness>,
    pub top_model: Option<String>,
    /// Series over the queried range. Since 0.25.1 its buckets follow `get_series` `auto`: hour when the range is
    /// ≤ 2 days, day ≤ 90 days, else week; local time, every bucket present (zeros included). Before 0.25.1: daily.
    pub series: Vec<SeriesPoint>,
    /// 0.25.1: the bucket `series` uses (never `auto`). Null from older backends, which means `day`.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub series_bucket: Option<SeriesBucket>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub unpriced_requests: Option<u64>,
    /// Full-range grouped-task and raw-session statistics for `/projects/:id/sessions` (`get_project` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub task_stats: Option<ProjectTaskStats>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProjectLongestItem {
    pub harness: Harness,
    pub session_id: String,
    pub title: Option<String>,
    #[ts(type = "number")]
    pub duration_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProjectActivityBucket {
    #[ts(type = "number")]
    pub ts_ms: i64,
    pub tasks: u32,
    pub sessions: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProjectHarnessCount {
    pub harness: Harness,
    pub tasks: u32,
    pub sessions: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProjectTaskStats {
    pub root_tasks: u32,
    pub raw_sessions: u32,
    pub avg_task_duration_ms: f64,
    pub avg_session_duration_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub longest_task: Option<ProjectLongestItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub longest_session: Option<ProjectLongestItem>,
    #[ts(type = "number | null")]
    pub busy_ms: Option<u64>,
    #[ts(type = "number | null")]
    pub awaiting_user_ms: Option<u64>,
    #[ts(type = "number")]
    pub bucket_ms: i64,
    pub buckets: Vec<ProjectActivityBucket>,
    pub by_harness_counts: Vec<ProjectHarnessCount>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SessionSummary {
    pub harness: Harness,
    pub session_id: String,
    pub cwd: Option<String>,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub title: Option<String>,
    pub git_branch: Option<String>,
    #[ts(type = "number")]
    pub started_ms: i64,
    #[ts(type = "number")]
    pub last_active_ms: i64,
    pub cost_usd: f64,
    pub tokens: TokenCounts,
    #[ts(type = "number")]
    pub requests: u64,
    pub models: Vec<String>,
    pub tool_calls: u32,
    /// User's 👍(1) / 👎(-1) rating, None when unrated.
    pub rating: Option<i8>,
    /// Time the agent was working in this session (null without turn markers).
    #[ts(type = "number | null")]
    pub busy_ms: Option<u64>,
    /// Time the agent waited for the user (gaps > 2 h count as idle).
    #[ts(type = "number | null")]
    pub awaiting_user_ms: Option<u64>,
    /// Device the session ran on; null = this device.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub device_id: Option<String>,
    /// History source id when this session's rows were imported from another tracker
    /// (`HistorySource.id`, e.g. "cc-switch"); null = read from the harness's own logs.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub imported_from: Option<String>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub unpriced_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session_kind: Option<crate::SessionKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub efforts: Option<Vec<String>>,
    /// Total merged descendant sub-session count when `group_by_task` is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub child_count: Option<u32>,
    /// Root session's own unmerged usage when descendants are merged into this task row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "SessionSummary")]
    pub own: Option<Box<SessionSummary>>,
    /// Direct child sessions in grouped task mode (recursive; each child carries its own usage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "Array<SessionSummary>")]
    pub children: Option<Vec<SessionSummary>>,
    /// Descendant session IDs that matched `query.search` under this root task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub matched_child_ids: Option<Vec<String>>,
    /// Same-session agent breakdown (main vs sub-agents sharing this `session_id`,
    /// e.g. Claude `subagents/`, Kimi `agents/<id>/wire.jsonl`, ZCode rolled-in subagents).
    /// Distinct from `children` (which represents independent subagent sessions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_breakdown: Option<Vec<SessionAgentBreakdown>>,
    /// Same-session sub-agent IDs that matched `query.search`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub matched_agent_ids: Option<Vec<String>>,
}

/// Per-agent usage slice within a single session whose main and sub-agent events
/// share one `session_id`. Sums over the session's filtered unique events without
/// duplicating charges.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SessionAgentBreakdown {
    pub agent_id: String,
    pub is_main: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub parent_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_path: Option<String>,
    #[ts(type = "number")]
    pub started_ms: i64,
    #[ts(type = "number")]
    pub last_active_ms: i64,
    pub cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub unpriced_requests: Option<u64>,
    pub tokens: TokenCounts,
    #[ts(type = "number")]
    pub requests: u64,
    pub tool_calls: u32,
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub efforts: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SessionQuery {
    pub range: Option<TimeRange>,
    pub harness: Option<Harness>,
    pub project_id: Option<String>,
    /// Case-insensitive match on title / project / model / role / id.
    pub search: Option<String>,
    // Exact identity for a linked session, intersected with the other filters before pagination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session_id: Option<String>,
    /// Group spawned subagent sessions under their verified same-project root task before search and pagination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub group_by_task: Option<bool>,
    /// Sort order applied after grouping and search matching, before pagination (`time` default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sort: Option<SessionSort>,
    pub limit: u32,
    pub offset: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SessionSort {
    #[default]
    Time,
    Cost,
    Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ProjectSuggestionKind {
    SameName,
    Nested,
    RelatedRemote,
    /// 0.14.0: smaller projects that look like parts of `target_id` (worktrees, scratch copies, sub-agent dirs).
    LikelyPart,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProjectSuggestion {
    pub project_ids: Vec<String>,
    pub reason: String,
    pub kind: ProjectSuggestionKind,
    /// 0.14.0: the main project the others would merge into (one of `project_ids`). Null = no direction.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub target_id: Option<String>,
    /// 0.14.0: confidence 0..1; suggestions are sorted by it, best first.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub score: Option<f64>,
    /// 0.14.0: why, for the UI to explain in its own words.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub signals: Option<Vec<MergeSignal>>,
}

/// Evidence that two projects are one (docs/design/PROJECT-MERGE.md). Strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum MergeSignal {
    /// Same git remote, read from the folder or recorded in the session log (e.g. Codex `session_meta.git`).
    SameRemote,
    /// A git worktree of the other project's repository (also when the folder is gone but was seen as one).
    LinkedWorktree,
    /// Lives in a folder named after the other project, e.g. `render-worktrees/issue-101` → `render-cli`.
    WorktreeFolder,
    /// One root is inside the other.
    Nested,
    SameName,
    /// Names share a distinctive stem (`render`), not a generic one (`app`, `test`).
    SimilarName,
    /// Its sessions ran while the other project had an active session (an agent there likely started them).
    ConcurrentSessions,
    /// Its git branch name also appears in the other project's sessions.
    SharedBranch,
    /// The folder no longer exists (a finished worktree or scratch copy).
    FolderGone,
}

/// One entry of the "合并到…" picker for a project. Sorted best first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MergeCandidate {
    /// The project to merge into (usually the bigger, main one).
    pub project_id: String,
    /// 0..1. Below ~0.2 the UI lists it only under "其他项目".
    pub score: f64,
    pub signals: Vec<MergeSignal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProjectRule {
    pub id: String,
    #[serde(flatten)]
    pub action: ProjectRuleAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(export)]
pub enum ProjectRuleAction {
    Merge {
        project_ids: Vec<String>,
        name: Option<String>,
    },
    Split {
        path: String,
    },
    Rename {
        project_id: String,
        name: String,
    },
    Hide {
        project_id: String,
        hidden: bool,
    },
}

/// Exact billing evidence within a single analytical model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ModelBilling {
    pub model: String,
    #[ts(type = "number")]
    pub requests: u64,
    pub cost_usd: f64,
    pub estimated_cost_usd: f64,
    #[ts(type = "number")]
    pub unpriced_requests: u64,
    pub price_source: crate::PriceSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub price_from: Option<String>,
}

/// `get_model_stats(range)` — speed / cost / value leaderboard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ModelStats {
    /// Exact parts when the analytical key hides tier evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub billing: Option<Vec<ModelBilling>>,
    pub model: String,
    pub harness: Harness,
    #[ts(type = "number")]
    pub requests: u64,
    pub tokens: TokenCounts,
    pub cost_usd: f64,
    pub avg_ttft_ms: Option<f64>,
    pub p50_ttft_ms: Option<f64>,
    /// Median output tokens / second over the generation phase.
    pub output_tokens_per_sec: Option<f64>,
    /// USD per 1M output tokens, all-in (input + cache cost attributed).
    pub cost_per_m_output: Option<f64>,
    pub cache_hit_rate: f64,
    pub error_rate: f64,
    /// Share of 👍 among rated sessions that used this model.
    pub thumbs_up_rate: Option<f64>,
    /// True when timings are estimated from log timestamps (not measured).
    pub timing_estimated: bool,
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
pub struct BurnForecast {
    pub kind: QuotaWindowKind,
    /// Recent burn rate, percentage points per hour.
    pub rate_pct_per_hour: f64,
    /// When 100% is reached at the current rate; None if it resets first or rate≈0.
    #[ts(type = "number | null")]
    pub hits_limit_at_ms: Option<i64>,
    /// True when the window resets before it would be exhausted.
    pub resets_first: bool,
}

/// `get_quotas()` — latest snapshot per account plus forecasts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct QuotaView {
    pub snapshot: QuotaSnapshot,
    pub forecasts: Vec<BurnForecast>,
    /// Small history of used_percent for the tightest window, for a sparkline.
    pub history: Vec<QuotaPoint>,
    /// Platform that sells the plan (`snapshot.vendor`, or derived from the harness for official logins).
    /// Group and label by this, never by `snapshot.harness`. Spec: docs/design/SUBSCRIPTIONS.md.
    #[serde(default)]
    pub vendor: String,
    /// Usage this subscription served in the last 7 days (attributed by harness + model).
    #[serde(default)]
    pub usage: SubscriptionUsage,
    /// Used recently enough to be shown first and considered for the widget.
    #[serde(default)]
    pub frequent: bool,
    /// Pinned by the user (`AppSettings.pinnedAccounts`).
    #[serde(default)]
    pub pinned: bool,
    /// Error of the newest fetch when it failed. `snapshot` then stays the last successful snapshot
    /// (failures never blank a card); None when the newest fetch succeeded.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub last_error: Option<String>,
    /// When the newest fetch was attempted, successful or not (epoch ms). Equals `snapshot.fetchedMs`
    /// unless the newest attempt failed.
    #[serde(default)]
    #[ts(optional = nullable, as = "Option<f64>")]
    pub last_attempt_ms: Option<i64>,
    /// This account is its harness's current login (or active key). `false`: another login replaced it; the
    /// card shows the last known quota with "未登录 · 上次 X" (docs/design/ACCOUNTS.md). `None`: unknown.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub logged_in: Option<bool>,
    /// Last time this account was seen as the active login (epoch ms).
    #[serde(default)]
    #[ts(optional = nullable, as = "Option<f64>")]
    pub last_login_ms: Option<i64>,
    /// Part of `usage` predates Tokencup's login timeline and was attributed by the fallback rule ("推测").
    #[serde(default)]
    #[ts(optional = nullable)]
    pub usage_estimated: Option<bool>,
    /// 0.25.0. "已失效": no successful fetch for ≥ 24 h, no usage in 14 days and not pinned (docs/design/ACCOUNTS.md
    /// §6). The UI folds it into an "已失效" group and leaves it out of account counts and the subscription selector.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub stale: Option<bool>,
    /// 0.25.0. Other `"<harness>:<accountKey>"` keys found to be the same account and merged into this view
    /// (ACCOUNTS.md §6). Their snapshots are not returned separately; `usage` already includes them. Labels,
    /// pins and hides apply when set on any key of the view (hidden only when every key is hidden).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub aliases: Option<Vec<String>>,
}

/// What one subscription account served recently.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SubscriptionUsage {
    #[ts(type = "number")]
    pub requests_7d: u64,
    #[ts(type = "number")]
    pub tokens_7d: u64,
    pub cost_usd_7d: f64,
    #[ts(type = "number | null")]
    pub last_used_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct QuotaPoint {
    #[ts(type = "number")]
    pub ts_ms: i64,
    /// 0..=100
    pub used_percent: f64,
}

/// `get_resources()` — CPU / memory used by each harness on this machine. Spec: docs/design/RESOURCES.md.
/// Pull-based: sampled only while someone calls it (cached ≤ 5 s); nothing runs in the background otherwise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ResourceSnapshot {
    #[ts(type = "number")]
    pub ts_ms: i64,
    /// False on the first sample after a pause: CPU needs two samples, so CPU fields are 0 until the next one.
    pub cpu_ready: bool,
    /// One row per harness with at least one running process, sorted by total CPU.
    pub harnesses: Vec<HarnessResources>,
    /// Sum over all harnesses (own processes + their child commands).
    pub total_cpu_percent: f64,
    #[ts(type = "number")]
    pub total_memory_bytes: u64,
    /// Tokencup's own usage (all its processes, incl. WebViews), shown for transparency.
    pub app_cpu_percent: f64,
    #[ts(type = "number")]
    pub app_memory_bytes: u64,
    /// The UI's share of the two figures above (0.24.0): its WebView2 processes. Task Manager on Windows 10 lists
    /// these separately as "Microsoft Edge WebView2", so the UI shows backend (total − UI) and UI apart.
    pub app_ui_cpu_percent: f64,
    #[ts(type = "number")]
    pub app_ui_memory_bytes: u64,
    /// Logical CPUs; percentages are of the whole machine (0..=100).
    pub cpu_count: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HarnessResources {
    pub harness: Harness,
    /// Distinguishes apps of one harness, e.g. "Claude 桌面版" next to Claude Code. Null: the CLI.
    pub variant: Option<String>,
    /// Harness processes (instances / windows count as one row).
    pub processes: u32,
    pub cpu_percent: f64,
    #[ts(type = "number")]
    pub memory_bytes: u64,
    /// Commands the agent started (descendant processes: builds, shells, MCP servers, language servers).
    pub child_processes: u32,
    pub child_cpu_percent: f64,
    #[ts(type = "number")]
    pub child_memory_bytes: u64,
}

/// Output attributed to one harness on this device in the trailing 60 s.
/// Completed requests can straddle the window, so token shares can be fractional.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LiveOutput {
    pub harness: Harness,
    /// Distinct sessions contributing positive output in this window.
    pub sessions: u32,
    pub output_tokens: f64,
    #[ts(type = "number")]
    pub last_output_ms: i64,
}

/// `get_live()` — event-driven reads and visible decay ticks. Must be cheap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LiveStats {
    #[ts(type = "number")]
    pub ts_ms: i64,
    /// The live hero ("油门表", docs/design/SPEED.md "Live", 0.26.3): output tokens/sec over the last 60 s,
    /// summed over every session on this device. Each request's tokens are spread over its own generation
    /// window once usage is recorded. 0 means no recorded output in 60 s.
    pub output_tokens_per_sec: f64,
    /// Local contributions to outputTokensPerSec, excluding imports and hidden projects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub output_by_harness: Option<Vec<LiveOutput>>,
    /// A visible read raced a scheduled metrics refresh. Retry after the worker's throttle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub refresh_pending: Option<bool>,
    /// Output tokens/sec for the last 10 minutes in 30 s buckets, oldest first (20 values), for the widget
    /// sparkline. Spread over generation windows like `outputTokensPerSec`.
    #[serde(default)]
    pub tokens_per_sec_series: Vec<f64>,
    /// Output tokens/sec over the last 5 minutes, summed over sessions; null when nothing was generated in that
    /// window. Not shown as the hero since 0.26.3.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub recent_output_tokens_per_sec: Option<f64>,
    /// Median of qualifying per-request generation speeds over the last 5 minutes.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub session_output_tokens_per_sec: Option<f64>,
    /// Local sessions with a collected event in 5 min. Includes finished calls and zero output.
    pub active_sessions: u32,
    pub today_cost_usd: f64,
    #[ts(type = "number")]
    pub today_tokens: u64,
    #[ts(type = "number | null")]
    pub last_event_ms: Option<i64>,
    /// The quota window closest to its limit, for the widget ring.
    pub tightest_quota: Option<TightestQuota>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub unpriced_requests: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TightestQuota {
    pub harness: Harness,
    pub label: String,
    pub used_percent: f64,
    #[ts(type = "number | null")]
    pub resets_at_ms: Option<i64>,
    /// Subscription the window belongs to (see `QuotaView.vendor`).
    #[serde(default)]
    #[ts(optional)]
    pub vendor: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub account_label: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HeatmapCell {
    /// Local date `YYYY-MM-DD`.
    pub date: String,
    pub cost_usd: f64,
    #[ts(type = "number")]
    pub tokens: u64,
    #[ts(type = "number")]
    pub requests: u64,
}

/// 7 x 24 activity rhythm (local time).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RhythmCell {
    /// 0 = Monday … 6 = Sunday.
    pub weekday: u8,
    pub hour: u8,
    #[ts(type = "number")]
    pub requests: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Subscription {
    /// Stable id chosen by the UI (e.g. a UUID), used as the key in history.
    pub id: String,
    /// Harness(es) whose usage this plan pays for (e.g. a ChatGPT plan covers
    /// Codex; a Claude plan covers Claude Code and Claude Desktop).
    pub harnesses: Vec<Harness>,
    /// Only usage whose model id starts with one of these (case-insensitive)
    /// counts, e.g. `["claude-"]` so Kimi/GLM models run through Claude Code are
    /// not credited to a Claude plan. Empty = every model of those harnesses.
    pub model_prefixes: Vec<String>,
    pub label: String,
    pub monthly_usd: f64,
    /// Day of month the plan renews (1..=28); billing cycles run from this day.
    pub billing_day: u8,
    /// Epoch ms the subscription started (cycles before it are not reported).
    #[ts(type = "number | null")]
    pub since_ms: Option<i64>,
    /// Where `billingDay` / `sinceMs` come from. `detected`: read from the harness's local login record and kept
    /// up to date by the backend. `manual` or null: the user's values, never overwritten. The UI sets `manual`
    /// when the user edits either field. See docs/design/SUBSCRIPTIONS.md "Plan dates".
    #[serde(default)]
    #[ts(optional = nullable)]
    pub billing_source: Option<BillingSource>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum BillingSource {
    Detected,
    Manual,
}

/// "Your $200 plan produced $3,400 of API-equivalent usage this cycle."
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SubscriptionRoi {
    pub subscription: Subscription,
    /// The billing cycle (or the queried range for `get_subscription_roi`).
    pub range: TimeRange,
    /// True while the cycle is still running.
    pub in_progress: bool,
    /// What the covered usage would have cost at API list prices.
    pub api_equivalent_usd: f64,
    /// Subscription price for this range (prorated when it is not a full cycle).
    pub price_usd: f64,
    /// api_equivalent / price (0 when price is 0).
    pub multiple: f64,
    /// For an in-progress cycle: api_equivalent extrapolated to the full cycle
    /// at the pace so far.
    pub projected_api_equivalent_usd: Option<f64>,
    /// Covered usage split by model, for "what did I use it on".
    pub by_model: Vec<Breakdown>,
    pub tokens: TokenCounts,
    #[ts(type = "number")]
    pub requests: u64,
    /// Plan in effect for this cycle (the later one when it changed inside the cycle), e.g. "max_5x".
    /// Null when unknown. `priceUsd` already follows it.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub plan: Option<String>,
    /// When the plan changed inside this cycle (epoch ms); null when it did not or is unknown.
    #[serde(default)]
    #[ts(optional = nullable, as = "Option<f64>")]
    pub plan_changed_ms: Option<i64>,
}

/// A plan seen in quota data, offered to the user as a subscription to add.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DetectedPlan {
    pub harness: Harness,
    /// Plan as reported (e.g. `max_20x`, `prolite`).
    pub plan: String,
    pub account_label: Option<String>,
    /// Pre-filled subscription; `monthly_usd` is a best guess from a built-in
    /// list of public prices (0 when unknown) and must be confirmed by the user.
    pub suggestion: Subscription,
    /// True when a configured subscription already covers this harness.
    pub already_configured: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum WidgetSize {
    Compact,
    Regular,
    Expanded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ThemePref {
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WidgetSettings {
    pub enabled: bool,
    pub size: WidgetSize,
    pub always_on_top: bool,
    pub click_through: bool,
    pub hide_on_fullscreen: bool,
    /// 0.3..=1.0
    pub opacity: f64,
    /// Deprecated since 0.15.0 (it only ever applied to the expanded size); read as the expanded size's hidden
    /// modules while `hiddenModulesBySize` is null. Ids: `quota`, `cost`, `speed`, `sessions`, `chart`.
    #[serde(default)]
    pub hidden_modules: Vec<String>,
    /// Modules switched off, per widget size (docs/design/WIDGET-TIERS.md "Modules per size"). Null = every
    /// size shows its default modules.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub hidden_modules_by_size: Option<WidgetModules>,
    /// Widget layout: `standard` or `beta` (0.22.0), chosen apart from the dashboard's. Null = standard.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub variant: Option<DashboardVariant>,
}

/// Hidden widget module ids for each size. A size never hides all of its modules (the UI keeps one on).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WidgetModules {
    #[serde(default)]
    pub compact: Vec<String>,
    #[serde(default)]
    pub regular: Vec<String>,
    #[serde(default)]
    pub expanded: Vec<String>,
}

/// Last observed OS state. The requested preferences stay in AppSettings.
/// No OS error messages, paths or credentials cross this boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DesktopStatus {
    pub hotkey_failed: bool,
    /// The failure is the session, not the shortcut: global shortcuts don't work for apps
    /// like Tokencup in a Wayland session. Implies `hotkey_failed`.
    #[serde(default)]
    pub hotkey_unsupported: bool,
    pub active_hotkey: Option<String>,
    pub startup_failed: bool,
    // Null when the OS did not confirm the actual state.
    pub active_startup: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AppSettings {
    /// IANA time zone for reporting. Absent or null follows the system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub statistics_time_zone: Option<String>,
    /// "en" | "zh-CN"
    pub language: String,
    pub theme: ThemePref,
    /// Display currency code; costs are stored in USD.
    pub currency: String,
    pub budget_daily_usd: Option<f64>,
    pub budget_monthly_usd: Option<f64>,
    pub subscriptions: Vec<Subscription>,
    /// Harnesses whose quota network calls run automatically (user opted in). Claude needs this to be queried
    /// at all; overseas platforms need it to be polled instead of fetched on refresh only.
    pub quota_network_enabled: Vec<Harness>,
    /// Default network mode by platform (docs/design/PROVIDERS.md "Network rule"): offline sources and
    /// domestic platforms automatic, overseas platforms on refresh, Claude off until enabled. Default true;
    /// false makes every network provider on-refresh.
    #[serde(default = "default_true")]
    pub quota_network_auto: bool,
    /// Harnesses switched off completely (not even on refresh).
    #[serde(default)]
    pub quota_network_disabled: Vec<Harness>,
    pub quota_poll_minutes: u32,
    /// Alert when any quota window crosses this percent.
    pub quota_alert_percent: u8,
    pub widget: WidgetSettings,
    /// Global shortcut to toggle the widget, e.g. "CmdOrCtrl+Shift+U".
    pub widget_hotkey: String,
    pub launch_on_startup: bool,
    /// Hide project names on shareable cards (recaps).
    pub redact_projects_in_share: bool,
    /// Containers excluded from non-Git project root discovery.
    #[serde(default)]
    pub workspace_roots: Vec<String>,
    /// User nicknames for subscription accounts, keyed `"<harness>:<accountKey>"`, e.g. "Kimi 工作号".
    #[serde(default)]
    pub account_labels: std::collections::BTreeMap<String, String>,
    /// Accounts hidden from the Quotas page and the widget (same keys). Data is kept.
    #[serde(default)]
    pub hidden_accounts: Vec<String>,
    /// Accounts pinned to the top and always considered for the widget (same keys).
    #[serde(default)]
    pub pinned_accounts: Vec<String>,
    /// Read cc-switch's provider list (read-only) to find API-key plans. Default true.
    #[serde(default = "default_true")]
    pub read_cc_switch: bool,
    /// Per history source switches, keyed by `HistorySource.id` (docs/design/HISTORY-SOURCES.md). Missing = on.
    /// `"cc-switch"` is kept in step with `readCcSwitch` by the backend. (0.16.0)
    #[serde(default)]
    #[ts(optional = nullable)]
    pub history_sources: Option<std::collections::BTreeMap<String, HistorySourcePref>>,
    /// The first-run discovery summary was shown (docs/design/ACCOUNTS.md §5). Default false.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub discovery_seen: Option<bool>,
    /// Ids of auto-added subscriptions the user removed; the backend never re-adds them.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub dismissed_plans: Option<Vec<String>>,
    /// Animation preference. Null = `system` (follow the OS "reduce motion" setting).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub motion: Option<MotionPref>,
    /// Multi-device sync (docs/design/MULTI-DEVICE.md). Null = off with defaults.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub sync: Option<crate::SyncSettings>,
    /// Git analytics, opt-in per project (docs/design/GIT.md, 0.21.0). Null = off.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub git: Option<crate::GitSettings>,
    /// Dashboard layout: `standard` or `beta` (0.21.1). Null = standard. Only the Overview page has two versions.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub dashboard_variant: Option<DashboardVariant>,
    /// Colour palette id, owned by the frontend; the backend stores it as is (0.21.1). Null = the default
    /// palette. Applies to every window.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub palette: Option<String>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub prices_online: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub update_check: Option<bool>,
}

/// Layout version of the Overview (`AppSettings.dashboardVariant`, 0.21.1) and of the widget
/// (`WidgetSettings.variant`, 0.22.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum DashboardVariant {
    Standard,
    Beta,
}

/// `system`: follow `prefers-reduced-motion`; `always`: full motion even when the OS asks to reduce it; `off`: no
/// decorative motion (state changes still update instantly).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum MotionPref {
    System,
    Always,
    Off,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SourceStatus {
    pub harness: Harness,
    /// Logs / credentials found on this machine.
    pub detected: bool,
    #[ts(type = "number | null")]
    pub last_sync_ms: Option<i64>,
    #[ts(type = "number")]
    pub events_total: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncStatus {
    pub syncing: bool,
    pub sources: Vec<SourceStatus>,
}

// ---------------------------------------------------------------- History sources

/// User preference for one history source (`AppSettings.historySources[id]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HistorySourcePref {
    pub enabled: bool,
}

/// State of another tracker's usage store (docs/design/HISTORY-SOURCES.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum HistorySourceStatus {
    /// Found and imported; nothing pending.
    Imported,
    /// Found; the first import or an incremental read is running.
    Importing,
    /// Found, but it keeps no history of its own (e.g. ccusage) or holds nothing Tokencup lacks.
    NothingToImport,
    /// Found, but its schema / file version is not one the adapter knows. Skipped.
    Unsupported,
    /// Turned off by the user.
    Off,
    /// Reading failed; see `note`.
    Error,
}

/// One other tracker Tokencup looked for on this device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HistorySource {
    /// Stable id: "cc-switch", "magpie", "token-monitor", "tokentracker", "codeburn", "claude-monitor", "ccusage", …
    pub id: String,
    /// Display name, e.g. "cc-switch".
    pub name: String,
    /// Whether its data was found on this device. Undetected sources are listed only if known.
    pub detected: bool,
    pub status: HistorySourceStatus,
    /// Priority rank, 2 (per-request with session ids) … 5 (time-bucket aggregates); the collector is 1.
    pub rank: u8,
    pub enabled: bool,
    pub harnesses: Vec<Harness>,
    /// Span of the records it holds (null when none).
    #[ts(type = "number | null")]
    pub from_ms: Option<i64>,
    #[ts(type = "number | null")]
    pub to_ms: Option<i64>,
    /// Units (sessions, or time buckets for aggregate sources) found in the source.
    #[ts(type = "number")]
    pub units: u64,
    /// Units this source supplies, because no higher-ranked source has them.
    #[ts(type = "number")]
    pub imported_units: u64,
    /// Units skipped because a higher-ranked source (usually Tokencup's own logs) already has them.
    #[ts(type = "number")]
    pub duplicate_units: u64,
    /// "session" or "bucket": what `units` counts.
    pub unit: String,
    /// Requests / messages and cost (Tokencup prices) this source adds.
    #[ts(type = "number")]
    pub imported_events: u64,
    pub imported_cost_usd: f64,
    #[ts(type = "number | null")]
    pub last_read_ms: Option<i64>,
    /// Short reason for `unsupported` / `error`, or a hint (e.g. "warehouse not enabled").
    pub note: Option<String>,
}

/// Payload of the `usage://updated` event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UsageUpdated {
    #[ts(type = "number")]
    pub ts_ms: i64,
    pub new_events: u32,
    pub harnesses: Vec<Harness>,
}

// ---------------------------------------------------------------- Recap

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct NamedCount {
    pub name: String,
    #[ts(type = "number")]
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DayHighlight {
    /// Local date `YYYY-MM-DD`.
    pub date: String,
    pub cost_usd: f64,
    #[ts(type = "number")]
    pub tokens: u64,
    #[ts(type = "number")]
    pub requests: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Persona {
    /// Stable id for i18n / artwork, e.g. `night_owl_architect`.
    pub id: String,
    pub title: String,
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum RecapPeriod {
    Day,
    Week,
    Month,
    Quarter,
    Year,
    /// Any user-picked range.
    Custom,
}

/// `get_recap(range, period)` — a shareable summary of any time window
/// (weekly / monthly recaps day to day; the year-end "Wrapped" is just
/// `period = year` with a festive skin in the UI).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RecapReport {
    pub period: RecapPeriod,
    pub range: TimeRange,
    /// Same metrics for the previous period of equal length.
    pub vs_previous: Option<Delta>,
    pub tokens: TokenCounts,
    pub cost_usd: f64,
    /// Configured subscriptions prorated over the range.
    pub subscription_usd: f64,
    #[ts(type = "number")]
    pub requests: u64,
    pub sessions: u32,
    pub projects: u32,
    pub active_days: u32,
    /// Longest run of consecutive active days inside the range.
    pub longest_streak_days: u32,
    #[ts(type = "number | null")]
    pub first_event_ms: Option<i64>,
    pub busiest_day: Option<DayHighlight>,
    /// The event with the latest local time-of-day (counting 00:00–05:59 as
    /// "late night", i.e. after 23:59), with its project.
    #[ts(type = "number | null")]
    pub latest_night_ms: Option<i64>,
    pub latest_night_project: Option<String>,
    pub favorite_model: Option<String>,
    pub fastest_model: Option<String>,
    pub top_project: Option<ProjectSummary>,
    pub longest_session: Option<SessionSummary>,
    pub top_tools: Vec<NamedCount>,
    pub by_harness: Vec<Breakdown>,
    pub by_model: Vec<Breakdown>,
    /// Daily buckets for ranges up to ~92 days, monthly beyond.
    pub series: Vec<SeriesPoint>,
    pub rhythm: Vec<RhythmCell>,
    pub persona: Persona,
    /// Fun equivalence, e.g. "≈ 37 copies of The Three-Body Problem".
    pub token_equivalence: Option<String>,
}

// ---------------------------------------------------------------- Year Wrapped
// Year-end easter egg, separate from Recap. Spec: docs/design/YEAR-WRAPPED.md.

/// A memorable session ("the shit mountain").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedSession {
    pub harness: Harness,
    pub session_id: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub title: Option<String>,
    #[ts(type = "number")]
    pub started_ms: i64,
    #[ts(type = "number")]
    pub ended_ms: i64,
    /// Active time: sum of gaps ≤ 30 min between log records (resumed sessions span days of wall clock).
    #[ts(type = "number")]
    pub duration_ms: i64,
    pub user_turns: u32,
    #[ts(type = "number")]
    pub requests: u64,
    #[ts(type = "number")]
    pub tokens: u64,
    pub cost_usd: f64,
    /// Context compactions recorded in the log (Claude `compact_boundary`, Codex compaction, …).
    pub compactions: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedSwearing {
    #[ts(type = "number")]
    pub total: u64,
    /// Words with counts; `name` is masked (e.g. `f**k`, `傻*`), the UI may reveal on tap.
    pub top: Vec<NamedCount>,
    /// Local date `YYYY-MM-DD` with the most swearing.
    pub angriest_day: Option<String>,
    #[ts(type = "number")]
    pub angriest_day_count: u64,
    /// Session with the most swearing.
    pub angriest_session: Option<WrappedSession>,
}

/// `get_year_wrapped(year)` — local-scan aggregates + optional imported agent insights.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct YearWrapped {
    pub year: i32,
    #[ts(type = "number")]
    pub generated_ms: i64,
    /// Same numbers as `get_recap(year range, "year")`.
    pub recap: RecapReport,
    /// Top 3 by wall-clock duration.
    pub longest_sessions: Vec<WrappedSession>,
    /// Top 3 by compactions (only sessions with ≥ 1).
    pub most_compacted_sessions: Vec<WrappedSession>,
    #[ts(type = "number")]
    pub total_compactions: u64,
    /// User prompts only (never assistant / tool output).
    #[ts(type = "number")]
    pub prompts: u64,
    #[ts(type = "number")]
    pub prompt_chars: u64,
    #[ts(type = "number")]
    pub longest_prompt_chars: u64,
    /// Most repeated short prompts (≤ 20 chars), e.g. "继续".
    pub top_phrases: Vec<NamedCount>,
    /// Habit counters, e.g. `continue`, `thanks`, `please`, `why`, `question`.
    pub habits: Vec<NamedCount>,
    pub swearing: WrappedSwearing,
    #[ts(type = "number | null")]
    pub latest_night_prompt_ms: Option<i64>,
    /// 0–23, local hour with the most prompts.
    pub peak_hour: Option<u8>,
    /// Harnesses whose logs were scanned for prompts/compactions.
    pub scanned_harnesses: Vec<Harness>,
    pub agent: Option<WrappedAgentInsights>,
    // ---- v2 (0.26.0, docs/design/YEAR-WRAPPED.md "v2"). All optional: null from older backends / caches.
    /// Earliest captured turn in the year (capture data: turns, tools, edits, session facts).
    #[serde(default)]
    #[ts(optional = nullable, as = "Option<f64>")]
    pub capture_since_ms: Option<i64>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub persona_v2: Option<WrappedPersona>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub money: Option<WrappedMoney>,
    /// Top 8 by cost.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub models: Option<Vec<WrappedModel>>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub concurrency: Option<WrappedConcurrency>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub autonomy: Option<WrappedAutonomy>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub tools: Option<WrappedTools>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub code: Option<WrappedCode>,
    /// Session facts: `subagent_spawn`, `fork`, `compaction` … with counts.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub session_facts: Option<Vec<NamedCount>>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub waiting: Option<WrappedWaiting>,
    /// Week starting Monday with the most cost; `date` = that Monday.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub busiest_week: Option<DayHighlight>,
    /// Share of requests on Saturday and Sunday, 0–1.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub weekend_share: Option<f64>,
    /// 12 entries, January first, zeros included.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub months: Option<Vec<WrappedMonth>>,
    /// 0.26.1: devices counted in the all-device numbers (`recap`, `money`, `models`, `busiestWeek`,
    /// `weekendShare`, `months`): this device + paired devices with synced rows. Capture details are this device
    /// only. Null from older backends = 1.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub devices: Option<u32>,
    /// 0.26.2: true while the background transcript scan (prompts, phrases, habits, swearing, prompt-time facts,
    /// log-based sessions and compactions) has not finished; those fields are empty until then and
    /// `wrapped://updated` delivers the full report. Null / false = complete.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub transcripts_pending: Option<bool>,
}

/// One persona axis. Order in `WrappedPersona.axes`: autonomy, hours, parallel, verbosity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedAxis {
    /// `autonomy` | `hours` | `parallel` | `verbosity`.
    pub id: String,
    /// Measured value (tool calls per prompt, night share, multi-session share, prompt chars); null without data.
    pub value: Option<f64>,
    /// value / (value + threshold): 0–1, 0.5 at the threshold; 0.5 without data.
    pub score: f64,
    /// Chosen pole: autonomy A/H, hours N/D, parallel M/S, verbosity V/T.
    pub letter: String,
}

/// 16-type persona; names, roasts and art are UI copy keyed by `code`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedPersona {
    /// 4 letters in axis order, e.g. `ANMV`.
    pub code: String,
    pub axes: Vec<WrappedAxis>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedMoney {
    pub api_equivalent_usd: f64,
    /// Configured subscriptions' prices over the cycles overlapping the year; null when none configured.
    pub paid_usd: Option<f64>,
    pub cache_savings_usd: f64,
    pub priciest_day: Option<DayHighlight>,
    pub priciest_day_project: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedModel {
    pub model: String,
    pub harnesses: Vec<Harness>,
    #[ts(type = "number")]
    pub requests: u64,
    pub cost_usd: f64,
    #[ts(type = "number")]
    pub output_tokens: u64,
    /// Median output tokens/s, when timing exists.
    pub speed: Option<f64>,
    #[ts(type = "number")]
    pub first_used_ms: i64,
    #[ts(type = "number")]
    pub last_used_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedConcurrency {
    /// Most distinct sessions with a request in one local minute.
    pub peak_sessions: u32,
    #[ts(type = "number | null")]
    pub peak_ms: Option<i64>,
    /// Share of active minutes with ≥ 2 sessions, 0–1.
    pub multi_share: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedRun {
    pub harness: Harness,
    pub session_id: String,
    pub project_name: Option<String>,
    #[ts(type = "number")]
    pub started_ms: i64,
    /// Active time: gaps ≤ 5 min between the turn's records.
    #[ts(type = "number")]
    pub active_ms: i64,
    pub tool_calls: u32,
    pub model_calls: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedAutonomy {
    #[ts(type = "number")]
    pub prompts: u64,
    #[ts(type = "number")]
    pub tool_calls: u64,
    #[ts(type = "number")]
    pub model_calls: u64,
    pub longest_run: Option<WrappedRun>,
    pub interrupted_turns: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedToolCount {
    /// Normalized: `shell`, `read`, `edit`, `search`, `web`, `agent`, `plan`, `mcp:<server>`, else the raw name.
    pub name: String,
    #[ts(type = "number")]
    pub calls: u64,
    #[ts(type = "number")]
    pub failures: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedTools {
    #[ts(type = "number")]
    pub total_calls: u64,
    /// Top 10 by calls.
    pub top: Vec<WrappedToolCount>,
    /// Top 10 shell commands by first real word (`cd`, `export`, `VAR=` … skipped).
    pub top_commands: Vec<NamedCount>,
    /// Most failures (≥ 3), null when none.
    pub most_failing: Option<WrappedToolCount>,
    /// Same tool failing ≥ 3 times in a row in a session, counted once per streak.
    pub failure_loops: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedCode {
    #[ts(type = "number")]
    pub lines_added: u64,
    #[ts(type = "number")]
    pub lines_removed: u64,
    pub files: u32,
    /// Language name by lines added, top 8.
    pub languages: Vec<NamedCount>,
    /// File name only (never a directory), top 5 by lines added + removed.
    pub hottest_files: Vec<NamedCount>,
    /// Project name by lines added, top 5.
    pub top_projects: Vec<NamedCount>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedWaiting {
    /// Sum of turn active time (you waiting for the agent).
    #[ts(type = "number")]
    pub you_waited_ms: i64,
    /// Gaps between a turn's end and the next prompt in the same session, each ≤ 2 h.
    #[ts(type = "number")]
    pub agent_waited_ms: i64,
    #[ts(type = "number")]
    pub longest_agent_wait_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedMonth {
    /// 1–12.
    pub month: u8,
    #[ts(type = "number")]
    pub requests: u64,
    pub cost_usd: f64,
    #[ts(type = "number")]
    pub tokens: u64,
    #[ts(type = "number")]
    pub lines_added: u64,
}

/// `get_wrapped_agent_prompt(year, language)` — text the user copies into their own agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedAgentPrompt {
    pub prompt: String,
    /// Absolute path of the digest the agent may read.
    pub digest_path: String,
    /// Absolute path the agent must write its JSON result to (watched by Tokencup).
    pub result_path: String,
    #[ts(type = "number")]
    pub digest_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedCard {
    /// Known ids: shit_mountain, catchphrase, swearing, night_owl, roast, growth, favorite_project.
    pub id: String,
    pub title: String,
    pub body: String,
    pub stat: Option<String>,
}

/// Validated agent result (payload of `wrapped://agent-imported`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WrappedAgentInsights {
    /// e.g. `claude-code`, `codex`, `kimi`, `other`.
    pub agent: String,
    pub language: String,
    #[ts(type = "number")]
    pub imported_ms: i64,
    pub headline: String,
    pub cards: Vec<WrappedCard>,
    pub advice: Vec<String>,
}

fn default_true() -> bool {
    true
}

// ---------------------------------------------------------------- Live sessions
// Spec: docs/design/LIVE-SESSIONS.md.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SessionActivity {
    Running,
    WaitingInput,
    /// Best guess: a tool call has no result and the log is quiet (usually a permission prompt).
    WaitingApproval,
    Idle,
    Ended,
}

/// `get_live_sessions` / `sessions://live`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LiveSession {
    pub harness: Harness,
    pub session_id: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub activity: SessionActivity,
    #[ts(type = "number")]
    pub activity_since_ms: i64,
    #[ts(type = "number")]
    pub started_ms: i64,
    #[ts(type = "number")]
    pub last_event_ms: i64,
    #[ts(type = "number | null")]
    pub turn_started_ms: Option<i64>,
    #[ts(type = "number")]
    pub turn_output_tokens: u64,
    #[ts(type = "number | null")]
    pub ended_ms: Option<i64>,
    /// True when `activity` comes from the harness's own live state (Claude Code `~/.claude/sessions/<pid>.json`),
    /// false / None when inferred from log timing.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub activity_exact: Option<bool>,
    /// Tokens in the model's context at the latest request (input + cache read + cache write).
    #[serde(default)]
    #[ts(optional = nullable, as = "Option<f64>")]
    pub context_tokens: Option<u64>,
    /// Context window of the session's model (e.g. 200000, 1000000), when known.
    #[serde(default)]
    #[ts(optional = nullable, as = "Option<f64>")]
    pub context_window: Option<u64>,
    /// When the prompt cache written by the latest request expires (latest request + 5 min, or + 1 h when the
    /// 1-hour cache tier was written). None when the harness has no prompt cache info.
    #[serde(default)]
    #[ts(optional = nullable, as = "Option<f64>")]
    pub cache_expires_ms: Option<i64>,
    /// Reasoning effort of the current turn as the harness logs it (`low` / `medium` / `high` / `xhigh` …).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub reasoning_effort: Option<String>,
}

// ---------------------------------------------------------------- Providers
// Spec: docs/design/PROVIDERS.md.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ProviderOrigin {
    CcSwitch,
    Manual,
    /// Found in a harness's own config (Claude `settings.json` env, Codex `config.toml`, …), read-only
    /// (docs/design/ACCOUNTS.md §1).
    HarnessConfig,
}

/// An API-key provider (cc-switch or manual). Keys are never part of this type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    pub origin: ProviderOrigin,
    /// Harness the provider is configured for (claude / codex / …), if known.
    pub app: Option<Harness>,
    pub base_url: Option<String>,
    /// Plan kind detected from the base URL, e.g. `mimo_token_plan`, `kimi`, `zhipu_en`.
    pub kind: Option<String>,
    pub quota_supported: bool,
    pub has_key: bool,
    /// `QuotaSnapshot.accountKey` of the subscription behind this provider (hash of the key, never the key).
    /// Several providers with the same key share one account and one quota card.
    pub account_key: Option<String>,
    /// Quota is fetched on the regular poll (set by the first Sync).
    pub quota_enabled: bool,
    /// Currently selected in its harness (cc-switch `is_current`, or matches the harness's live config).
    pub active_in_harness: bool,
    #[ts(type = "number | null")]
    pub last_sync_ms: Option<i64>,
    pub last_error: Option<String>,
    /// Models written on switch (manual providers; from the config for cc-switch entries).
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub fast_model: Option<String>,
    /// `switch_provider` is allowed for this entry.
    #[serde(default)]
    pub switchable: bool,
    #[serde(default)]
    pub switch_blocked: Option<SwitchBlocked>,
}

/// `save_provider` input for manual providers. `api_key` goes to the OS keychain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProviderInput {
    pub id: Option<String>,
    pub name: String,
    pub base_url: String,
    pub api_key: Option<String>,
    /// Harness this provider is switched into (Claude Code, Codex, Gemini CLI). None: quota only.
    #[serde(default)]
    pub app: Option<Harness>,
    /// Main model written on switch (Claude `ANTHROPIC_MODEL`, Codex `model`, Gemini `GEMINI_MODEL`).
    #[serde(default)]
    pub model: Option<String>,
    /// Small/fast model (Claude `ANTHROPIC_DEFAULT_HAIKU_MODEL`). Ignored by harnesses without one.
    #[serde(default)]
    pub fast_model: Option<String>,
}

/// Why `switch_provider` is not offered for a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SwitchBlocked {
    /// cc-switch manages this harness: switch there (Tokencup would corrupt its saved providers).
    CcSwitchManages,
    /// The harness is not supported for switching yet.
    UnsupportedApp,
    /// No harness set (quota-only provider).
    NoApp,
    /// No API key stored.
    NoKey,
}
