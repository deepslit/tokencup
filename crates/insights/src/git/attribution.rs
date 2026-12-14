use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use tokencup_store::git::{Commit, RepoHistory, Usage};

pub(super) struct Attribution<'a> {
    pub branches: Vec<Option<&'a str>>,
    pub starts: Vec<Option<i64>>,
    pub events: Vec<Vec<usize>>,
    pub prs: HashMap<usize, Pr>,
    pub open: Vec<usize>,
}

#[derive(Default)]
pub(super) struct Pr {
    pub commits: Vec<usize>,
    pub events: Vec<usize>,
}

struct Tracks<'a> {
    named: BTreeMap<&'a str, Vec<usize>>,
    unknown: Vec<usize>,
    live: HashMap<&'a str, Vec<usize>>,
}

impl<'a> Tracks<'a> {
    fn new(repo: &'a RepoHistory, hashes: &HashMap<&str, usize>) -> Self {
        let mut named = BTreeMap::new();
        let mut live = HashMap::new();
        for (branch, tip) in &repo.tips {
            let chain = first_parents(tip, &repo.commits, hashes);
            named.insert(branch.as_str(), chain.clone());
            live.insert(branch.as_str(), chain);
        }
        // GitHub's merge subject is a local hint for a deleted branch.
        for merge in &repo.commits {
            let Some(tip) = merge.second_parent.as_deref() else {
                continue;
            };
            let Some((_, remote_branch)) = merge
                .subject
                .split_once(" from ")
                .filter(|_| merge.subject.starts_with("Merge pull request #"))
            else {
                continue;
            };
            let Some((_, branch)) = remote_branch.split_once('/') else {
                continue;
            };
            if !branch.is_empty() {
                named
                    .entry(branch)
                    .or_insert_with(Vec::new)
                    .extend(first_parents(tip, &repo.commits, hashes));
            }
        }
        let represented: HashSet<_> = named.values().flatten().copied().collect();
        let mut unknown: Vec<_> = (0..repo.commits.len())
            .filter(|index| !represented.contains(index))
            .collect();
        for chain in named.values_mut() {
            let mut seen = HashSet::new();
            chain.retain(|index| seen.insert(*index));
            chain.sort_by_key(|&index| repo.commits[index].ts_ms);
        }
        unknown.sort_by_key(|&index| repo.commits[index].ts_ms);
        Self {
            named,
            unknown,
            live,
        }
    }

    fn iter(&self) -> impl Iterator<Item = (Option<&'a str>, &[usize])> {
        self.named
            .iter()
            .map(|(&name, chain)| (Some(name), chain.as_slice()))
            .chain((!self.unknown.is_empty()).then_some((None, self.unknown.as_slice())))
    }
}

fn first_parents(tip: &str, commits: &[Commit], hashes: &HashMap<&str, usize>) -> Vec<usize> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut hash = Some(tip);
    while let Some(index) = hash.and_then(|hash| hashes.get(hash)).copied() {
        if !seen.insert(index) {
            break;
        }
        chain.push(index);
        hash = commits[index].first_parent.as_deref();
    }
    chain.reverse();
    chain
}

fn target(chain: &[usize], commits: &[Commit], ts_ms: i64) -> Option<usize> {
    let offset = chain.partition_point(|&index| commits[index].ts_ms < ts_ms);
    chain.get(offset).copied()
}

/// All input is for a single project. Branchless events can match every branch
/// but the same event is counted once per commit, PR, and summary.
pub(super) fn attribute<'a>(repo: &'a RepoHistory, usage: &[Usage]) -> Attribution<'a> {
    let commits = &repo.commits;
    let hashes: HashMap<_, _> = commits
        .iter()
        .enumerate()
        .map(|(index, commit)| (commit.hash.as_str(), index))
        .collect();
    let tracks = Tracks::new(repo, &hashes);
    let mut result = Attribution {
        branches: vec![None; commits.len()],
        starts: vec![None; commits.len()],
        events: vec![Vec::new(); commits.len()],
        prs: HashMap::new(),
        open: Vec::new(),
    };
    // Prefer the conventional base names for the display label when a commit
    // belongs to multiple branches. Attribution still uses all memberships.
    let mut ordered: Vec<_> = tracks.iter().collect();
    ordered.sort_by_key(|(branch, _)| match branch {
        Some("main" | "master" | "trunk") => 0,
        Some(_) => 1,
        None => 2,
    });
    for (branch, chain) in ordered {
        let mut previous = None;
        for &index in chain {
            if result.branches[index].is_none() {
                result.branches[index] = branch;
                result.starts[index] = previous;
            }
            previous = Some(commits[index].ts_ms);
        }
    }

    let mut open = vec![false; usage.len()];
    let mut reached = vec![false; usage.len()];
    for (offset, event) in usage.iter().enumerate() {
        let mut add = |chain: &[usize]| {
            if let Some(index) = target(chain, commits, event.ts_ms) {
                reached[offset] = true;
                if commits[index].mine && result.events[index].last() != Some(&offset) {
                    result.events[index].push(offset);
                }
            } else {
                open[offset] = true;
            }
        };
        if let Some(branch) = event.branch.as_deref() {
            add(tracks.named.get(branch).map_or(&[], Vec::as_slice));
        } else if tracks.named.is_empty() && tracks.unknown.is_empty() {
            open[offset] = true;
        } else {
            for (_, chain) in tracks.iter() {
                add(chain);
            }
        }
    }

    for (index, commit) in commits.iter().enumerate() {
        let Some(number) = commit.pr_number else {
            continue;
        };
        let mut pr = Pr::default();
        if commit.second_parent.is_some() {
            pr.commits.extend(
                repo.pr_members
                    .get(&commit.hash)
                    .into_iter()
                    .flatten()
                    .filter_map(|hash| hashes.get(hash.as_str()).copied()),
            );
            for &member in &pr.commits {
                pr.events.extend(&result.events[member]);
            }
        } else {
            pr.commits.push(index);
            pr.events.extend(&result.events[index]);
            if commit.mine {
                if let Some((branch, chain, start)) =
                    squash_branch(index, number, &tracks, commits, &hashes)
                {
                    let mut chain = chain.to_vec();
                    chain.sort_by_key(|&index| commits[index].ts_ms);
                    for (offset, event) in usage.iter().enumerate() {
                        if event.ts_ms <= commit.ts_ms && start.is_none_or(|ts| event.ts_ms > ts) {
                            let feature = target(&chain, commits, event.ts_ms);
                            let matches = match feature {
                                Some(member) => {
                                    commits[member].mine
                                        && (event.branch.is_none()
                                            || event.branch.as_deref() == Some(branch))
                                }
                                None => event.branch.as_deref() == Some(branch),
                            };
                            if matches {
                                pr.events.push(offset);
                                reached[offset] = true;
                            }
                        }
                    }
                }
            }
        }
        pr.events.sort_unstable();
        pr.events.dedup();
        result.prs.insert(index, pr);
    }
    result.open = open
        .into_iter()
        .zip(reached)
        .enumerate()
        .filter_map(|(index, (open, reached))| (open && !reached).then_some(index))
        .collect();
    result
}

type SquashBranch<'a> = (&'a str, &'a [usize], Option<i64>);

fn squash_branch<'a>(
    index: usize,
    number: u32,
    tracks: &'a Tracks<'_>,
    commits: &[Commit],
    hashes: &HashMap<&str, usize>,
) -> Option<SquashBranch<'a>> {
    let commit = &commits[index];
    let parent = commit.first_parent.as_deref()?;
    let base: BTreeSet<_> = first_parents(parent, commits, hashes).into_iter().collect();
    let (title, _) = commit.subject.rsplit_once("(#")?;
    let number = number.to_string();
    let mut candidates = tracks.live.iter().filter_map(|(&name, chain)| {
        if chain.contains(&index) {
            return None;
        }
        let split = chain.iter().rposition(|id| base.contains(id));
        let feature = chain.get(split.map_or(0, |offset| offset + 1)..)?;
        let matches_number = name
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .any(|part| part == number);
        let matches_title = feature.iter().any(|&id| {
            commits[id].ts_ms <= commit.ts_ms && commits[id].subject == title.trim_end()
        });
        if feature.is_empty() || !(matches_number || matches_title) {
            return None;
        }
        let start = split.map(|offset| commits[chain[offset]].ts_ms);
        Some((name, feature, start))
    });
    let candidate = candidates.next()?;
    candidates.next().is_none().then_some(candidate)
}
