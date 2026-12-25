//! Git analytics built from local SQLite detail and opt-in repository history.

mod attribution;
#[cfg(test)]
mod tests;

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokencup_model::{
    CommitPage, CommitQuery, CommitRow, CommitSort, DeviceScope, GitSummary, LanguageLines,
    TimeRange, TokenCounts,
};
use tokencup_store::git::{enabled_projects, Commit, ProjectSource, RepoHistory, Usage};

use crate::{Ctx, Result};

const CACHE_ENTRIES: usize = 4;

#[derive(Default)]
pub struct GitCache(Mutex<CacheState>);

#[derive(Default)]
struct CacheState {
    revision: u64,
    views: VecDeque<CachedView>,
}

struct CachedView {
    range: TimeRange,
    scope: DeviceScope,
    view: Arc<GitView>,
}

impl GitCache {
    pub fn invalidate(&self) {
        if let Ok(mut cache) = self.0.lock() {
            cache.revision = cache.revision.wrapping_add(1);
            cache.views.clear();
        }
    }

    pub fn read(
        &self,
        ctx: &Ctx<'_>,
        range: TimeRange,
        scope: Option<&DeviceScope>,
    ) -> Result<Arc<GitView>> {
        let default_scope = DeviceScope::default();
        let scope = scope.unwrap_or(&default_scope);
        let enabled = enabled_projects(ctx.settings);
        if enabled.is_empty() {
            return Ok(Arc::new(GitView::default()));
        }
        let revision = if let Ok(mut cache) = self.0.lock() {
            if let Some(index) = cache
                .views
                .iter()
                .position(|entry| entry.range == range && &entry.scope == scope)
            {
                if let Some(entry) = cache.views.remove(index) {
                    let view = Arc::clone(&entry.view);
                    cache.views.push_front(entry);
                    return Ok(view);
                }
            }
            cache.revision
        } else {
            return build(ctx, range, scope).map(Arc::new);
        };
        let view = Arc::new(build(ctx, range, scope)?);
        if let Ok(mut cache) = self.0.lock() {
            if cache.revision == revision {
                cache
                    .views
                    .retain(|entry| entry.range != range || &entry.scope != scope);
                cache.views.push_front(CachedView {
                    range,
                    scope: scope.clone(),
                    view: Arc::clone(&view),
                });
                cache.views.truncate(CACHE_ENTRIES);
            }
        }
        Ok(view)
    }
}

#[derive(Default)]
pub struct GitView {
    entries: Vec<Entry>,
    summary: GitSummary,
}

struct Entry {
    hash: String,
    commit: CommitRow,
    pr: Option<CommitRow>,
}

impl GitView {
    pub fn summary(&self) -> &GitSummary {
        &self.summary
    }

    pub fn commits(&self, query: &CommitQuery) -> CommitPage {
        let sort = query.sort.unwrap_or_default();
        let mut rows: Vec<_> = self
            .entries
            .iter()
            .filter_map(|entry| {
                let row = if query.prs_only {
                    entry.pr.as_ref()?
                } else {
                    &entry.commit
                };
                (query.include_others || row.mine).then_some((row, entry.hash.as_str()))
            })
            .collect();
        rows.sort_unstable_by(|left, right| {
            PagingKey::from_row(left.0, left.1, sort)
                .compare(&PagingKey::from_row(right.0, right.1, sort))
        });
        let total = rows.len() as u64;
        let limit = query.limit as usize;
        let start = query
            .cursor
            .as_deref()
            .and_then(|cursor| serde_json::from_str::<PagingKey<'_>>(cursor).ok())
            .filter(|cursor| cursor.sort == sort)
            .map_or(0, |cursor| {
                rows.partition_point(|&(row, hash)| {
                    PagingKey::from_row(row, hash, sort).compare(&cursor) != Ordering::Greater
                })
            });
        let end = start.saturating_add(limit).min(rows.len());
        let next_cursor = (end > start && end < rows.len())
            .then(|| {
                serde_json::to_string(&PagingKey::from_row(rows[end - 1].0, rows[end - 1].1, sort))
                    .ok()
            })
            .flatten();
        CommitPage {
            rows: rows[start..end]
                .iter()
                .map(|(row, _)| (*row).clone())
                .collect(),
            total,
            next_cursor,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct PagingKey<'a> {
    #[serde(borrow)]
    project: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    hash: std::borrow::Cow<'a, str>,
    ts: i64,
    cost: f64,
    lines: u64,
    sort: CommitSort,
}

impl<'a> PagingKey<'a> {
    fn from_row(row: &'a CommitRow, hash: &'a str, sort: CommitSort) -> Self {
        Self {
            project: row.project_id.as_str().into(),
            hash: hash.into(),
            ts: row.ts_ms,
            cost: row.cost_usd,
            lines: row.lines_added.saturating_add(row.lines_removed),
            sort,
        }
    }

    fn compare(&self, other: &Self) -> Ordering {
        let primary = match self.sort {
            CommitSort::Newest => Ordering::Equal,
            CommitSort::CostDesc => other.cost.total_cmp(&self.cost),
            CommitSort::LinesDesc => other.lines.cmp(&self.lines),
        };
        primary
            .then_with(|| other.ts.cmp(&self.ts))
            .then_with(|| self.project.cmp(&other.project))
            .then_with(|| self.hash.cmp(&other.hash))
    }
}

fn build(ctx: &Ctx<'_>, range: TimeRange, scope: &DeviceScope) -> Result<GitView> {
    let mut view = GitView::default();
    ctx.store.read_snapshot(|| {
        if !scope.devices.is_empty() && !scope.devices.contains(&ctx.store.local_device_id()?) {
            return Ok(());
        }
        let enabled = enabled_projects(ctx.settings);
        let canonical = scope
            .project_id
            .as_deref()
            .map(|id| {
                ctx.store
                    .canonical_project_id(id)
                    .map(|value| value.unwrap_or_else(|| id.to_owned()))
            })
            .transpose()?;
        let mut selected = Vec::new();
        for id in enabled.iter().collect::<HashSet<_>>() {
            if canonical.as_ref().is_none_or(|project| project == id) {
                selected.extend(ctx.store.git_source(id)?);
            }
        }
        selected.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        view.summary.enabled = !selected.is_empty();
        if selected.is_empty() {
            return Ok(());
        }
        let subscription = scope
            .subscription
            .as_deref()
            .map(|id| {
                let local = DeviceScope {
                    devices: vec![ctx.store.local_device_id()?],
                    ..DeviceScope::default()
                };
                let peers = crate::peers::Peers::load_devices(ctx, Some(&local))?;
                crate::subscription::scope_filter(ctx, &peers, id)
            })
            .transpose()?;
        let filtered = subscription.is_some() || scope.model.is_some();
        let periods = subscription
            .as_ref()
            .map(|plan| (plan.periods(), plan.prefixes()));
        let mut languages = BTreeMap::new();
        for project in selected {
            let Some(repo_id) = &project.repo else {
                continue;
            };
            let repo = ctx.store.git_history(repo_id)?;
            let mut usage = Vec::new();
            ctx.store.for_each_git_usage(
                &project.id,
                scope.model.as_deref(),
                periods,
                |event| usage.push(event),
            )?;
            add_project(
                &mut view,
                &mut languages,
                &project,
                &repo,
                &usage,
                range,
                filtered,
            );
        }
        view.summary.languages = languages.into_values().collect();
        let summary = &mut view.summary;
        let lines = summary.lines_added.saturating_add(summary.lines_removed);
        summary.cost_per_commit = if summary.commits > 0 {
            Some(summary.committed_cost_usd / summary.commits as f64)
        } else {
            None
        };
        summary.cost_per_k_lines = if lines > 0 {
            Some(summary.committed_cost_usd * 1000.0 / lines as f64)
        } else {
            None
        };
        Ok(())
    })?;
    Ok(view)
}

fn contains(range: TimeRange, ts_ms: i64) -> bool {
    range.from_ms <= ts_ms && ts_ms < range.to_ms
}

fn add_project(
    view: &mut GitView,
    summary_languages: &mut BTreeMap<String, LanguageLines>,
    project: &ProjectSource,
    repo: &RepoHistory,
    usage: &[Usage],
    range: TimeRange,
    filtered: bool,
) {
    let attribution = attribution::attribute(repo, usage);
    let mut committed = vec![false; usage.len()];
    let mut pr_numbers = HashSet::new();
    for (index, commit) in repo.commits.iter().enumerate() {
        if !contains(range, commit.ts_ms) {
            continue;
        }
        let mut row = CommitRow {
            hash: commit.hash.chars().take(12).collect(),
            ts_ms: commit.ts_ms,
            project_id: project.id.clone(),
            project_name: project.name.clone(),
            branch: attribution.branches[index].map(str::to_owned),
            subject: commit.subject.clone(),
            is_merge: commit.second_parent.is_some(),
            pr_number: commit.pr_number,
            mine: commit.mine,
            files: commit.files,
            lines_added: commit.added,
            lines_removed: commit.removed,
            languages: commit.languages.values().cloned().collect(),
            cost_usd: 0.0,
            tokens: TokenCounts::default(),
            requests: 0,
            sessions: 0,
            window_start_ms: attribution.starts[index],
        };
        set_usage(&mut row, usage, &attribution.events[index]);
        let pr = attribution.prs.get(&index).map(|pr| {
            let mut row = row.clone();
            if row.is_merge {
                set_pr_lines(&mut row, pr.commits.iter().map(|&id| &repo.commits[id]));
                row.mine |= pr.commits.iter().any(|&id| repo.commits[id].mine);
                row.window_start_ms = pr
                    .commits
                    .iter()
                    .map(|&id| attribution.starts[id])
                    .min()
                    .unwrap_or(row.window_start_ms);
            }
            if row.mine {
                set_usage(&mut row, usage, &pr.events);
            }
            row
        });
        if filtered && row.requests == 0 && pr.as_ref().is_none_or(|row| row.requests == 0) {
            continue;
        }
        if let Some(pr) = pr.as_ref().filter(|row| row.mine) {
            pr_numbers.extend(pr.pr_number);
        }
        if row.mine {
            view.summary.commits += 1;
            view.summary.lines_added += row.lines_added;
            view.summary.lines_removed += row.lines_removed;
            add_languages(summary_languages, row.languages.iter());
            for &offset in &attribution.events[index] {
                committed[offset] = true;
            }
            // Squashes also claim usage from the feature branch's open window.
            if let Some(pr) = attribution.prs.get(&index).filter(|_| !row.is_merge) {
                for &offset in &pr.events {
                    committed[offset] = true;
                }
            }
        }
        view.entries.push(Entry {
            hash: commit.hash.clone(),
            commit: row,
            pr,
        });
    }
    view.summary.prs += pr_numbers.len() as u64;
    view.summary.committed_cost_usd += committed
        .into_iter()
        .zip(usage)
        .filter_map(|(committed, event)| committed.then_some(event.cost_usd))
        .sum::<f64>();
    view.summary.uncommitted_cost_usd += attribution
        .open
        .into_iter()
        .filter_map(|offset| {
            let event = &usage[offset];
            contains(range, event.ts_ms).then_some(event.cost_usd)
        })
        .sum::<f64>();
}

fn set_usage(row: &mut CommitRow, usage: &[Usage], indices: &[usize]) {
    row.cost_usd = 0.0;
    row.tokens = TokenCounts::default();
    row.requests = indices.len() as u64;
    let mut sessions = HashSet::new();
    for &index in indices {
        let event = &usage[index];
        row.cost_usd += event.cost_usd;
        row.tokens.add(&event.tokens);
        sessions.insert((event.harness, event.session.as_str()));
    }
    row.sessions = sessions.len().try_into().unwrap_or(u32::MAX);
}

fn set_pr_lines<'a>(row: &mut CommitRow, commits: impl Iterator<Item = &'a Commit>) {
    row.files = 0;
    row.lines_added = 0;
    row.lines_removed = 0;
    let mut languages = BTreeMap::new();
    for commit in commits {
        row.files = row.files.saturating_add(commit.files);
        row.lines_added += commit.added;
        row.lines_removed += commit.removed;
        add_languages(&mut languages, commit.languages.values());
    }
    row.languages = languages.into_values().collect();
}

fn add_languages<'a>(
    totals: &mut BTreeMap<String, LanguageLines>,
    lines: impl Iterator<Item = &'a LanguageLines>,
) {
    for lines in lines {
        let entry = totals
            .entry(lines.language.clone())
            .or_insert_with(|| LanguageLines {
                language: lines.language.clone(),
                added: 0,
                removed: 0,
            });
        entry.added += lines.added;
        entry.removed += lines.removed;
    }
}
