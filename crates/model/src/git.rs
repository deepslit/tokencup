//! Git analytics, opt-in per project (contract 0.21.0, docs/design/GIT.md).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{TimeRange, TokenCounts};

/// `AppSettings.git`. Off by default: an empty list reads no repo.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct GitSettings {
    /// Project ids whose git repo may be read. Removing one deletes its stored commits.
    #[serde(default)]
    pub project_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum GitRepoStatus {
    /// Not turned on.
    Off,
    /// The project root is not a git work tree.
    NotARepo,
    /// The `git` program was not found.
    NoGit,
    Reading,
    Ok,
    /// Could not be read (permissions, timeout); `note` says why.
    Error,
}

/// One known project and its git state (Settings → 数据来源 → Git, project page switch).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct GitProject {
    pub project_id: String,
    pub project_name: String,
    pub enabled: bool,
    pub status: GitRepoStatus,
    #[ts(type = "number")]
    pub commits: u64,
    #[ts(type = "number | null")]
    pub last_read_ms: Option<i64>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum CommitSort {
    #[default]
    Newest,
    CostDesc,
    LinesDesc,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CommitQuery {
    pub range: TimeRange,
    /// Only commits with a PR number (merge or squash commits).
    #[serde(default)]
    pub prs_only: bool,
    /// Include commits by others (no usage attributed). Default false.
    #[serde(default)]
    pub include_others: bool,
    #[serde(default)]
    #[ts(optional)]
    pub sort: Option<CommitSort>,
    pub limit: u32,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LanguageLines {
    /// Language name from the file extension ("Rust", "TypeScript", "Markdown", "其他").
    pub language: String,
    #[ts(type = "number")]
    pub added: u64,
    #[ts(type = "number")]
    pub removed: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CommitRow {
    /// Short hash.
    pub hash: String,
    #[ts(type = "number")]
    pub ts_ms: i64,
    pub project_id: String,
    pub project_name: String,
    pub branch: Option<String>,
    /// First line of the subject, ≤ 200 chars.
    pub subject: String,
    pub is_merge: bool,
    pub pr_number: Option<u32>,
    pub mine: bool,
    pub files: u32,
    #[ts(type = "number")]
    pub lines_added: u64,
    #[ts(type = "number")]
    pub lines_removed: u64,
    pub languages: Vec<LanguageLines>,
    /// Usage attributed to the commit (GIT.md "Attribution"); zero for others' commits.
    pub cost_usd: f64,
    pub tokens: TokenCounts,
    #[ts(type = "number")]
    pub requests: u64,
    pub sessions: u32,
    /// Start of the attribution window (previous commit on the branch); null = first commit seen.
    #[ts(type = "number | null")]
    pub window_start_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CommitPage {
    pub rows: Vec<CommitRow>,
    #[ts(type = "number")]
    pub total: u64,
    pub next_cursor: Option<String>,
}

/// `get_git_summary`: range totals over enabled projects in scope.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct GitSummary {
    /// True when at least one project is turned on.
    pub enabled: bool,
    /// Own commits in the range.
    #[ts(type = "number")]
    pub commits: u64,
    #[ts(type = "number")]
    pub prs: u64,
    #[ts(type = "number")]
    pub lines_added: u64,
    #[ts(type = "number")]
    pub lines_removed: u64,
    /// Usage attributed to own commits in the range.
    pub committed_cost_usd: f64,
    /// Usage after the last commit on each branch ("未提交").
    pub uncommitted_cost_usd: f64,
    pub cost_per_commit: Option<f64>,
    /// Cost per 1,000 lines added + removed.
    pub cost_per_k_lines: Option<f64>,
    pub languages: Vec<LanguageLines>,
}
