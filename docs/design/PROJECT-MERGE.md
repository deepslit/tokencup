# Project merge: automatic fixes and ranked suggestions (2026-12-06)

Merging was called "调整显示" (adjust display), which did not suggest merging, and its "和…一起显示" picker listed every
project, so the right one was hard to find. The picker should recommend: the most likely matches come first, and
usually a small project looks for the main project with more usage.

Example: `d:/work/render-worktrees/issue-101`, `issue-102`, `issue-103` … all belong to `d:/work/render-cli` (remote
`github.com/dev/render-cli`). They are git worktrees made for Codex runs that an Antigravity session in render-cli
started. Each was deleted after its run.

## Root cause
The resolver merges linked worktrees into their repository only while the folder exists (`.git` file → common dir).
These folders were gone by the time Tokencup resolved them (`ProjectMethod::Missing`, no remote), so each became its
own project. The repo-named container rule (`<repo>-wt`, `<repo>-worktrees`) needs a verified checkout and an exact
name (`render-worktrees` ≠ `render-cli-worktrees`).

## 1. Automatic (no user action)
- **Remember facts.** Once a cwd resolves to a git checkout, keep its facts (common dir, remote, root) in the cwd cache
  so a later deletion does not split it. A cwd seen as a linked worktree stays with its repository.
- **Use the session's own record.** When the folder is missing, use git facts the harness log recorded for that session:
  Codex `session_meta.payload.git.repository_url` / `branch`; Claude Code `gitBranch`; others if present (key names
  only). A recorded remote equal to an existing project's remote resolves the cwd into that project
  (`LinkedWorktree` / `SameRemote` evidence).
- Never guessed: name or time signals alone never merge automatically; they only rank suggestions.

## 2. Suggestions (user confirms)
Signals (`MergeSignal`), each with a weight; score = 1 − Π(1 − wᵢ), capped to 0..1:

| Signal | Weight | Note |
|---|---|---|
| `same_remote` | 0.9 | folder or session record |
| `linked_worktree` | 0.9 | |
| `worktree_folder` | 0.6 | container named `<stem>-wt` / `-worktrees` / `-worktree` / `.worktrees`, where `<stem>` is a distinctive prefix of the target's name or remote repo (`render` of `render-cli`) |
| `nested` | 0.6 | real parent only (§2b); was 0.5 before B44 |
| `concurrent_sessions` | 0.35 | ≥ 60 % of its sessions started while the target had an active session, and ≥ 2 sessions |
| `shared_branch` | 0.35 | its branch (e.g. `issue-101`) also appears in the target's sessions or remote branch names seen |
| `same_name` | 0.4 | |
| `similar_name` | 0.25 | shared stem ≥ 4 chars, not a stop word (`app`, `web`, `test`, `demo`, `src`, `project`, `new`, …) |
| `folder_gone` | 0.1 | only boosts other evidence; never alone |

- **Direction:** the target is the project with more cost in the last 90 days (ties: more sessions, then older). A
  candidate list for a project lists targets only (small → big), never itself, hidden projects or its own aliases.
- `get_merge_candidates(projectId)` → `MergeCandidate[]`, best first, score ≥ 0.15, at most 8; the UI lists every
  other project below under "其他项目" with search.
- `get_project_suggestions()` adds `likely_part` groups: one target plus all sources with score ≥ 0.5, sorted by
  score; existing kinds stay. Dismissed groups use the existing dismiss path.
- Performance: computed from the projects table and session start / end times already stored; cached until projects
  or sessions change. Both commands < 20 ms with 500 projects.

## 2b. Precision (B44, 2026-12-06)
A dump of real data showed the suggestions were mostly wrong. Every `likely_part`
group that was not a real sub-folder came from three weak signals, and the home folder made "nested" useless:

| Failure | Example pattern | Rule |
|---|---|---|
| `shared_branch` on default branches | many unrelated repos all "share" `main` | Ignore `main`, `master`, `develop`, `dev`, `trunk`, `HEAD`, `gh-pages`, `release`, empty and detached. A branch counts only if at most 2 projects have it (rare = informative). Weight stays 0.35. |
| `concurrent_sessions` for a heavy parallel user | with several agents always running, every project overlaps every other | Count it only when it is specific: ≥ 60 % of the source's sessions overlap the target **and** the target is the only project (or one of 2) the source overlaps that much. Never enough alone for a banner. |
| `nested` under containers | `c:/Users/<me>` is a "project" (sessions started in home); dozens of scratch dirs are "inside" it | A target whose root is a container never takes nested children: the user's home, a drive root, the OS temp dir, `AppData`, `Desktop`, `Documents`, `Downloads`. |
| Agent scratch folders | `…/Temp/claude/<id>/scratchpad/<x>`, `…/Claude/scratch-workspaces/<id>/scratch-…`, `…/side-session-notes/…` | **Ephemeral** projects: never a target, never in a `likely_part` group, and in candidate lists only with structural evidence. `similar_name` ignores date / hash-stamped names (`scratch-2026-01-31-ab12cd`). |
| Chained groups | one source in 3 groups, a target that is itself a source elsewhere | Each source joins exactly one group, its best target; a project that is a source does not lead a group. |
| Legacy `nested` / `same_name` kinds | many `nested` pairs under the home folder | Apply the same container / ephemeral rules; drop a legacy pair already covered by a `likely_part` group. |

Tiers:
- **Structural** signals: `same_remote`, `linked_worktree`, `worktree_folder`, `nested` (real parent), rare
  `shared_branch`. **Behavioural / naming**: `concurrent_sessions`, `same_name`, `similar_name`, `folder_gone`.
- `likely_part` banner: score ≥ 0.6 **and** at least one structural signal.
- `get_merge_candidates`: score ≥ 0.3, or ≥ 0.15 with a structural signal; at most 5. A behavioural-only candidate is
  allowed but ranks below every structural one.

- **Nested direction:** a sub-folder always merges into its parent, whatever the cost (a busy `repo/app` still
  belongs to `repo`). Cost decides direction only between non-nested projects.

Acceptance on the same data (counts only): banners only for real sub-folders of real projects;
none involving the home folder, a scratch folder, `main`, or concurrency alone. A synthetic fixture reproduces each failure pattern.

## 3. UI (frontend)
- The project menu says **合并到…** (not "调整显示"/"和…一起显示"); the overview action "调整显示…" becomes
  **合并项目…**.
- Picker: "可能属于" section first (candidates with their reasons as short chips: 同一仓库 / worktree / 同一目录组 /
  同时在跑 / 分支对应 / 名称相近), then a searchable "其他项目" list sorted by cost.
- A banner on the Projects page for `likely_part` groups: "6 个项目可能属于 render-cli · 查看", with checkboxes
  (all on) and 合并 / 忽略.
