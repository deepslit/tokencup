# Project identity: what counts as "the same project"

Status: approved design, implemented by task B13. Owner: maintainer.

## Problem
Different harnesses work on the same project from different places. Usage must be
aggregated per project across harnesses, then split back by harness/model on the
project page. Path equality is not enough. On real Claude + Codex logs (2026-12-05):

| Observation | Share of distinct working directories |
|---|---|
| Inside a git **worktree** (Claude `.claude/worktrees/*`, Codex tasks, `<repo>-wt/*`, `app-v2` → `app`) | about a quarter |
| Not in any git repo | about half |
| No longer on disk | about one in seven |

Folding worktrees into their repo root cut the number of projects by about a fifth, and found more projects used by
both Claude and Codex.

Other real-world cases: case/separator differences on Windows, `\\?\` prefixes, WSL
(`/mnt/g/x` vs `g:/x`), symlinks/junctions, Antigravity `file:///` workspace URIs, the same
repo cloned twice or on another machine, sessions with no cwd, temp/scratch dirs, monorepos
where someone wants one package as its own project.

## Model
- Every event keeps its raw, normalized **`cwd`** (never rewritten) and gets a **`project_id`**.
- A project is a stable random id (`p_` + 12 base32 chars) with a display name, a root path,
  optional git remote, and a set of **identity keys**. Projects are the connected components of
  keys: **any shared key ⇒ same project** (union-find). Ids never change once assigned; when two
  projects merge, the older id survives and the other becomes an alias of it.
- Resolution is cached per cwd (`cwd_map`), so a directory deleted later keeps its project.

### Identity keys (strongest first)
| Key | Derived from | Merges |
|---|---|---|
| `git:<common dir>` | nearest `.git`; for a worktree (`.git` file → `gitdir: …/.git/worktrees/x`) use the main repo's common dir (`commondir` file) | all worktrees and subdirs of one repo |
| `remote:<host>/<owner>/<repo>` | `[remote "origin"] url` in the common dir's `config`; normalize ssh/https/`git@`, strip `.git`, lower-case host | two clones, WSL vs Windows clone, (later) another machine |
| `path:<root>` | canonical root path (below) | same folder seen with different spelling |

No `git` binary is needed: read `.git`, `commondir`, `config` as files. Unreadable ⇒ skip that key.

### Root selection for a cwd
1. **Normalize:** strip `\\?\`, `file://` URI → path (percent-decoded), WSL `/mnt/<d>/…` → `<d>:/…`,
   forward slashes, no trailing slash, case-folded key on Windows/macOS (display keeps original case),
   resolve symlinks/junctions when the path exists.
2. **Excluded:** inside the OS temp dir or a harness's own data dir (`~/.claude`, `~/.codex`, …)
   → no project (`project_id = null`, shown as "No project").
3. **Git:** nearest ancestor with `.git` (≤ 12 levels) ⇒ root = main worktree of that repo — unless
   that root is home or a filesystem root (dotfile repos), then ignore git.
4. **No git:** walk up to, but not including, a **container** (home, filesystem root, or a user-set
   *workspace root* such as `D:/` or `D:/worktrees`). Pick the **outermost** ancestor holding an
   agent marker (`CLAUDE.md`, `AGENTS.md`, `GEMINI.md`, `.claude/` (not `~/.claude`), `.codex/`,
   `.cursor/`); else the **nearest** ancestor with a build manifest (`package.json`, `Cargo.toml`,
   `pyproject.toml`, `go.mod`, `pom.xml`, `build.gradle*`, `*.sln`, `deno.json`); else the cwd itself.
5. **Missing on disk** (never seen alive): longest prefix match against known project roots; else the
   normalized cwd. Re-resolved automatically if the dir appears later.
6. **Manual rules override everything** (see below), evaluated before steps 2–5.

### Display name
User rename › remote repo name › root folder name. Duplicate names get a parent-folder suffix
(`app (sample-app)`).

## Product principles
- **Never touches the user's projects.** Grouping is a view over Tokencup's own database: no file in any
  project or harness folder is read for writing, moved or changed. The UI says so wherever grouping is shown.
- **Automatic first.** Strong signals (same repo / worktree, same remote, same path spelling) merge without
  asking; the default needs zero setup.
- **Simple, reversible edits.** Rename, "show together", hide, and one-click suggestions; every manual change
  is listed with an Undo. Split-by-path and workspace roots live under "Advanced".

## Manual control (Settings → Projects)
| Action | Effect |
|---|---|
| Merge A + B | adds a `manual` key linking them; A's id survives |
| Split path | the subtree at `path` becomes its own project (rule beats git/markers) |
| Rename | sets display name |
| Hide | excluded from totals and lists, data kept |
| Workspace roots | container dirs for step 4 (default: home + filesystem roots) |
| Undo | every rule is listed and removable |

**Suggestions** (never auto-applied): projects with the same name in different places; a project
nested inside another; projects whose roots share a remote host/owner and folder name; "No project"
sessions whose tool calls touched files under one project's root (later).

Applying/removing a rule re-resolves the affected `cwd_map` rows, rewrites `project_id` on their
events and sessions, and rebuilds the rollups of the touched projects in one transaction.

## Where it lives
- `collector::project` — pure resolver: `ProjectFacts { root, keys, remote, name_hint, method }`
  from a cwd + settings (filesystem reads only, cached). Replaces today's `ProjectRootSink` rewrite.
- `store` — migration 2: `projects`, `project_keys`, `cwd_map`, `project_rules`; `events`/`sessions`
  get `cwd` + `project_id`; rollups keyed by `project_id`. `ProjectIdentitySink` (store-backed
  `UsageSink` wrapper) resolves each new cwd once, assigns/merges ids, and fills `project_id`.
- `insights` — groups by `project_id`; `ProjectSummary` gains per-harness and per-model splits.

## Contract changes (shipped with B13)
- `UsageEvent.project_path`, `SessionMeta.project_path` → `cwd`; new `project_id: Option<String>`
  (filled by the sink; collectors leave `None`).
- `ProjectSummary`: `id`, `name`, `rootPath`, `remote`, `paths` (cwds seen), `hidden`,
  `byHarness: Breakdown[]`, `byModel: Breakdown[]` (top 5) + existing totals; `path` removed.
- `SessionSummary`: `cwd`, `projectId`, `projectName`. `SessionQuery.projectPath` → `projectId`.
- `Breakdown.key` for projects is the project id.
- `AppSettings.workspaceRoots: string[]`.
- New: `ProjectSuggestion { projectIds, reason, kind }`, `ProjectRule`.
- Commands: `get_project { id, range }`, `merge_projects { ids, name? }`, `split_project { path }`,
  `rename_project { id, name }`, `set_project_hidden { id, hidden }`, `get_project_rules`,
  `delete_project_rule { id }`, `get_project_suggestions`.

## Acceptance
- On real data: every `<repo>-wt/*` and `.claude/worktrees/*` cwd resolves to its repository's project;
  a worktree with another name (`d:/work/sample-app/app-v2/**`) resolves to its main checkout
  (`d:/work/sample-app/app`); temp scratchpads have no project.
- Same project across Claude, Codex, Antigravity, Kimi when cwds differ only by spelling/worktree/URI.
- Merge → split → undo round-trips leave totals identical to before.
- Resolution adds < 1 ms per new cwd after caching; re-sync with no new cwds does no filesystem work.
