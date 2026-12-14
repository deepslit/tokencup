# Git analytics: what each commit and PR cost (opt-in)

Status: approved (2026-12-07), off by default. Backend B62; UI by the frontend. Contract 0.21.0.
This is ANALYTICS.md §D "Git (read-only)".

## What the user gets
- Per commit: time, project, branch, subject, lines added / removed, files, and the agent usage behind it (cost,
  tokens, requests, sessions).
- Per PR (detected locally): the same, summed over its commits.
- Per range: commits, lines committed, cost per commit, cost per 1,000 committed lines, and "未提交" (usage since the
  last commit on each branch).
- Later, with B60's edit capture: retention, the share of agent-edited lines that reached a commit.

## Opt-in
- **Off by default.** Nothing in any repo is read until the user turns a project on.
- Per project: `AppSettings.git.projectIds` lists the enabled projects. UI: a switch on the project page
  ("统计 git 提交") and a list in Settings → 数据来源 → Git. Turning one off stops reading it and deletes its stored
  commits.
- Only projects Tokencup already knows (from harness logs) whose root is a git work tree.

## What is read, and how
- The `git` program only, never the `.git` directory directly. Read-only commands: `rev-parse`, `log`, `rev-list`,
  `config --get user.email`, `for-each-ref`. Every call:
  - `git --no-optional-locks -c core.fsmonitor=false` with `GIT_OPTIONAL_LOCKS=0`, so git never writes to the
    repo: no index refresh, no locks, no hooks;
  - no console window, low priority, 10 s timeout, killed on timeout;
  - `--numstat` for counts; never `-p`, never file contents or diffs.
- Incremental: per repo, the newest commit seen for each local branch. Only new commits are read.
- When:
  - after a sync that saw usage in that project;
  - at most once per 10 min per repo;
  - never while all windows are hidden and nothing asked;
  - a first backfill limited to the detail-retention window (400 days), throttled.
- No git installed, or a repo that can't be read: the project shows a status ("未找到 git", "无法读取"), no retries
  until the next app start or settings change.

## What is stored (local only, never synced)
- Per commit: short hash, author time, branch(es), first line of the subject (≤ 200 chars), files changed, lines added
  and removed, lines per language (from file extension), whether it is a merge, a PR number if detected, and `mine`.
- `mine` = author email equals the repo's `user.email`, compared in memory. Emails and names are never stored.
- File paths stay on the device; only extension counts are kept per commit. Hottest files, if added, come from B60's
  edit capture, not git.
- Git data never goes into sync summaries.

## Attribution (usage → commit)
- A commit's usage = the project's usage events on the same branch (event `git_branch`; events without a branch match
  any branch) with timestamp after the previous commit on that branch and up to this commit's time.
- Only `mine` commits get usage; others (teammates, merges from upstream) are listed with no usage.
- Usage after the last commit on a branch is "未提交".
- Gaps longer than 7 days still attribute (a long task is a long task), but the UI shows the window.
- PRs, detected locally (no network):
  - merge commits "Merge pull request #N …": the PR = commits reachable from the second parent but not the first;
  - squash commits whose subject ends with "(#N)": the PR = that commit, and the usage of the feature branch it came
    from when that branch still exists locally.
- Rules stated in a UI tooltip (ANALYTICS.md "Honest").

## Budget
- Reading a repo with no new commits: one `for-each-ref`, < 50 ms, no `log` call.
- `get_commits` / `get_git_summary` < 20 ms from stored data. Zero idle cost.
