use super::*;

const DAY_MS: i64 = 24 * 60 * MINUTE_MS;
type Plans = BTreeMap<Account, crate::attribution::Attribution>;
type FirstQuota = HashMap<Harness, HashMap<String, i64>>;

#[derive(PartialEq, Eq)]
struct PlanInputs {
    quotas: (i64, i64),
    peer_revision: String,
    settings: Option<String>,
    provider_accounts: Option<String>,
    codex_repair: Option<String>,
    aliases: BTreeMap<String, String>,
    merges: tokencup_store::quota_merges::MergeGroups,
}

impl PlanInputs {
    fn load(store: &Store, quotas: (i64, i64)) -> Result<Self> {
        Ok(Self {
            quotas,
            peer_revision: store.peer_summary_version()?,
            settings: store.kv_json("settings")?,
            provider_accounts: store.kv_json(PROVIDER_ACCOUNTS_KEY)?,
            codex_repair: store.kv_json("subscription:codex-rollout-account-repair")?,
            aliases: store.claude_account_aliases()?,
            merges: store.quota_merge_groups()?,
        })
    }
}

#[derive(Default)]
pub(super) struct RollingUsage {
    cursor: i64,
    rowid_epoch: i64,
    schema_version: i64,
    route_revision: i64,
    logins: Vec<AccountLogin>,
    routes_enabled: bool,
    inputs: Option<PlanInputs>,
    plans: Arc<Plans>,
    first_quota: Arc<FirstQuota>,
    quota_revision: Option<(i64, i64)>,
    windows: [BTreeMap<i64, DayUsage>; 2],
}

#[derive(Clone)]
struct DayUsage {
    range: TimeRange,
    revision: Option<i64>,
    totals: UsageByRoute,
}

struct UsageRead<'a> {
    store: &'a Store,
    routes_enabled: bool,
    plans: &'a Plans,
    previous_plans: &'a Plans,
    cursor: i64,
    added: Option<TimeRange>,
}

impl RollingUsage {
    pub(super) fn refresh(&mut self, store: &Store, now_ms: i64) -> Result<UsageByRoute> {
        let (next, usage) = store.read_snapshot(|| self.read(store, now_ms))?;
        *self = next;
        Ok(usage)
    }

    fn read(&self, store: &Store, now_ms: i64) -> Result<(Self, UsageByRoute)> {
        let stamp = store.subscription_cursor()?;
        let logins = store.account_logins()?;
        let routes_enabled = store.has_subscription_routes()?;
        let inputs = routes_enabled
            .then(|| PlanInputs::load(store, stamp.quotas))
            .transpose()?;
        let reuse = self.rowid_epoch == stamp.rowid_epoch
            && self.schema_version == stamp.schema
            && self.route_revision == stamp.routes
            && self.logins == logins
            && self.routes_enabled == routes_enabled;
        let plans = if self.inputs == inputs
            && self.logins == logins
            && self.schema_version == stamp.schema
        {
            Arc::clone(&self.plans)
        } else if routes_enabled {
            Arc::new(routed_plans(
                store,
                now_ms,
                &logins,
                &RouteAccounts::load(store)?,
            )?)
        } else {
            Arc::default()
        };
        let added = if reuse && self.cursor != stamp.rowid {
            store.subscription_added_times(self.cursor)?
        } else {
            None
        };
        let read = UsageRead {
            store,
            routes_enabled,
            plans: &plans,
            previous_plans: &self.plans,
            cursor: self.cursor,
            added,
        };
        let start = now_ms.saturating_sub(2 * WEEK_MS);
        let middle = now_ms.saturating_sub(WEEK_MS);
        let end = now_ms.saturating_add(1);
        let repaired = store
            .subscription_repaired_days(start.div_euclid(DAY_MS), now_ms.div_euclid(DAY_MS))?;
        let [current, previous] = [
            TimeRange {
                from_ms: middle,
                to_ms: end,
            },
            TimeRange {
                from_ms: start,
                to_ms: middle,
            },
        ];
        let mut windows = [BTreeMap::new(), BTreeMap::new()];
        let mut totals = [UsageByRoute::default(), UsageByRoute::default()];
        for (index, window) in [current, previous].into_iter().enumerate() {
            if window.from_ms >= window.to_ms {
                continue;
            }
            let first = window.from_ms.div_euclid(DAY_MS);
            let last = (window.to_ms - 1).div_euclid(DAY_MS);
            for day in first..=last {
                let range = TimeRange {
                    from_ms: window.from_ms.max(day.saturating_mul(DAY_MS)),
                    to_ms: window.to_ms.min((day + 1).saturating_mul(DAY_MS)),
                };
                let revision = repaired.get(&day).copied();
                let cached = self.windows[index].get(&day).filter(|cached| {
                    reuse
                        && cached.revision == revision
                        && range.from_ms >= cached.range.from_ms
                        && range.to_ms >= cached.range.to_ms
                        && range.from_ms < cached.range.to_ms
                });
                let day_usage = match cached {
                    Some(cached) => read.advance(cached, range)?,
                    None => read.sum(range, None, None, false)?,
                };
                totals[index].merge(&day_usage);
                windows[index].insert(
                    day,
                    DayUsage {
                        range,
                        revision,
                        totals: day_usage,
                    },
                );
            }
        }
        let first_quota =
            if self.quota_revision == Some(stamp.quotas) && self.schema_version == stamp.schema {
                Arc::clone(&self.first_quota)
            } else {
                let mut first_quota = FirstQuota::new();
                for (harness, key, first_seen_ms) in store.quota_first_seen()? {
                    first_quota
                        .entry(harness)
                        .or_default()
                        .insert(key, first_seen_ms);
                }
                Arc::new(first_quota)
            };
        for total in totals
            .iter_mut()
            .filter(|usage| !usage.before_first.is_empty())
        {
            total.first_quota.clone_from(&first_quota);
        }
        let [mut current, mut previous] = totals;
        current.logins.clone_from(&logins);
        previous.logins.clone_from(&logins);
        current.previous_week = Some(Box::new(previous));
        Ok((
            Self {
                cursor: stamp.rowid,
                rowid_epoch: stamp.rowid_epoch,
                schema_version: stamp.schema,
                route_revision: stamp.routes,
                logins,
                routes_enabled,
                inputs,
                plans,
                first_quota,
                quota_revision: Some(stamp.quotas),
                windows,
            },
            current,
        ))
    }
}

impl UsageRead<'_> {
    fn advance(&self, cached: &DayUsage, range: TimeRange) -> Result<UsageByRoute> {
        let mut totals = cached.totals.clone();
        totals
            .routed
            .retain(|key, _| self.plans.get(key) == self.previous_plans.get(key));
        if range.from_ms > cached.range.from_ms {
            let leaving = self.sum(
                TimeRange {
                    from_ms: cached.range.from_ms,
                    to_ms: range.from_ms,
                },
                None,
                Some(self.cursor),
                true,
            )?;
            totals.remove_prefix(&leaving);
        }
        if let Some(added) = self.added {
            let from_ms = range.from_ms.max(added.from_ms);
            let to_ms = cached.range.to_ms.min(added.to_ms);
            if from_ms < to_ms {
                totals.merge(&self.sum(
                    TimeRange { from_ms, to_ms },
                    Some(self.cursor),
                    None,
                    true,
                )?);
            }
        }
        if range.to_ms > cached.range.to_ms {
            totals.merge(&self.sum(
                TimeRange {
                    from_ms: cached.range.to_ms,
                    to_ms: range.to_ms,
                },
                None,
                None,
                true,
            )?);
        }
        for (account, plan) in self
            .plans
            .iter()
            .filter(|(key, plan)| self.previous_plans.get(*key) != Some(*plan))
        {
            let total = self.routed_total(plan, range, None, None)?;
            if total.requests_7d != 0 {
                totals.routed.insert(account.clone(), total);
            }
        }
        Ok(totals)
    }

    fn sum(
        &self,
        range: TimeRange,
        after: Option<i64>,
        through: Option<i64>,
        incremental: bool,
    ) -> Result<UsageByRoute> {
        let mut totals = UsageByRoute::default();
        for row in self.store.subscription_usage_by_login_rows(
            range,
            self.routes_enabled,
            after,
            through,
        )? {
            let Some(vendor) = timeline_vendor(row.harness, &row.model) else {
                continue;
            };
            let target = match row.account_key {
                Some(key) => totals
                    .by_account
                    .entry((row.harness, key, vendor))
                    .or_default(),
                None => totals
                    .before_first
                    .entry((row.harness, vendor))
                    .or_default(),
            };
            add_usage(target, &row.totals);
        }
        for (account, plan) in self.plans {
            if incremental && self.previous_plans.get(account) != Some(plan) {
                continue;
            }
            let total = self.routed_total(plan, range, after, through)?;
            if total.requests_7d != 0 {
                totals.routed.insert(account.clone(), total);
            }
        }
        Ok(totals)
    }

    fn routed_total(
        &self,
        plan: &crate::attribution::Attribution,
        range: TimeRange,
        after: Option<i64>,
        through: Option<i64>,
    ) -> Result<SubscriptionUsage> {
        let mut total = SubscriptionUsage::default();
        for (range, filter) in routed_ranges(plan, range) {
            add_usage(
                &mut total,
                &self
                    .store
                    .subscription_routed_totals(range, filter, after, through)?,
            );
        }
        Ok(total)
    }
}

impl UsageByRoute {
    fn merge(&mut self, other: &Self) {
        fn merge<K: Clone + Eq + std::hash::Hash>(
            total: &mut HashMap<K, SubscriptionUsage>,
            incoming: &HashMap<K, SubscriptionUsage>,
        ) {
            for (key, usage) in incoming {
                add_usage(total.entry(key.clone()).or_default(), usage);
            }
        }
        merge(&mut self.by_account, &other.by_account);
        merge(&mut self.before_first, &other.before_first);
        merge(&mut self.routed, &other.routed);
    }

    fn remove_prefix(&mut self, prefix: &Self) {
        fn remove<K: Eq + std::hash::Hash>(
            total: &mut HashMap<K, SubscriptionUsage>,
            leaving: &HashMap<K, SubscriptionUsage>,
        ) {
            for (key, old) in leaving {
                if let Some(value) = total.get_mut(key) {
                    value.requests_7d -= old.requests_7d;
                    value.tokens_7d -= old.tokens_7d;
                    value.cost_usd_7d -= old.cost_usd_7d;
                    // A chronological prefix cannot contain the last use unless
                    // it also removes every request for the account.
                    if value.requests_7d == 0 {
                        total.remove(key);
                    }
                }
            }
        }
        remove(&mut self.by_account, &prefix.by_account);
        remove(&mut self.before_first, &prefix.before_first);
        remove(&mut self.routed, &prefix.routed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokencup_model::{Pricer, QuotaSink, QuotaSource, TokenCounts, UsageEvent, UsageSink};

    const START: i64 = 20_000 * DAY_MS + 4_000;
    const FIRST: &str = "1111111111111111";
    const SECOND: &str = "2222222222222222";

    fn event(id: u64, ts_ms: i64, sample: u64) -> UsageEvent {
        let (harness, model) = match sample % 4 {
            0 => (Harness::Claude, "claude-sonnet-4-6"),
            1 => (Harness::Codex, "gpt-5.4"),
            2 => (Harness::Claude, "deepseek-v4-pro"),
            _ => (Harness::Codex, "unknown"),
        };
        UsageEvent {
            id: id.to_string(),
            harness,
            session_id: "synthetic".into(),
            cwd: None,
            project_id: None,
            git_branch: None,
            model: model.into(),
            ts_ms,
            tokens: TokenCounts {
                input: sample % 517,
                output: 27,
                cache_read: 19,
                ..Default::default()
            },
            cost_usd: Some((sample % 117) as f64 / 1000.0),
            latency_ms: None,
            ttft_ms: None,
            timing_estimated: false,
            tool_calls: 0,
            tool_names: Vec::new(),
            is_error: false,
            capture: Default::default(),
            is_subagent: false,
        }
    }

    fn quota(store: &mut Store, harness: Harness, key: &str, provider_id: Option<&str>, at: i64) {
        store
            .record_quota(QuotaSnapshot {
                harness,
                account_key: key.into(),
                account_label: None,
                vendor: None,
                provider_id: provider_id.map(str::to_owned),
                plan: None,
                source: QuotaSource::Api,
                fetched_ms: at,
                windows: Vec::new(),
                credits_usd: None,
                error: None,
            })
            .unwrap();
    }

    struct Reprice;

    impl Pricer for Reprice {
        fn cost_usd(&self, _: Harness, _: &str, tokens: &TokenCounts) -> Option<f64> {
            Some(tokens.total() as f64 / 10_000.0)
        }

        fn cache_savings_usd(&self, _: Harness, _: &str, _: &TokenCounts) -> Option<f64> {
            None
        }
    }

    #[test]
    fn randomized_incremental_windows_match_full_recomputation() {
        for seed in [1u64, 79, 517, 991] {
            let mut random = seed;
            let mut store = Store::open_in_memory().unwrap();
            let mut now = START;
            let mut next_id = 100;
            let mut rolling = RollingUsage::default();
            store
                .record_account_login(Harness::Claude, Some(FIRST), now - 5 * DAY_MS)
                .unwrap();
            quota(&mut store, Harness::Claude, FIRST, None, now);
            quota(&mut store, Harness::Claude, SECOND, Some("fixture"), now);
            store
                .record_route(Harness::Claude, "official", now - 3 * DAY_MS)
                .unwrap();
            store
                .record_route(Harness::Claude, "fixture", now - DAY_MS)
                .unwrap();
            store
                .insert_events(
                    (0..100)
                        .map(|id| event(id, now - id as i64 * DAY_MS / 7, id))
                        .collect(),
                )
                .unwrap();

            for step in 0..96 {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let sample = random >> 24;
                let (current, previous) = (now - WEEK_MS, now - 2 * WEEK_MS);
                match sample % 12 {
                    0 => now += DAY_MS / 2,
                    1 => now -= 1_000,
                    2 => {
                        store
                            .record_account_login(Harness::Claude, Some(SECOND), now)
                            .unwrap();
                    }
                    3 => {
                        store
                            .record_route(Harness::Claude, "official", now)
                            .unwrap();
                    }
                    4 => {
                        store
                            .record_account_login(Harness::Claude, None, now)
                            .unwrap();
                    }
                    5 => {
                        store.reprice_all(&Reprice).unwrap();
                    }
                    6 => {
                        store
                            .prune_events_before(if step % 3 == 0 { now + 1 } else { previous })
                            .unwrap();
                    }
                    7 => {
                        let mut prefs = crate::settings::load(&store).unwrap();
                        let mut subscription = crate::subscription::auto_subscription(
                            Harness::Claude,
                            crate::subscription::plan_id(Harness::Claude, FIRST),
                            Some("pro"),
                            None,
                        );
                        if (sample / 12) % 2 == 0 {
                            subscription.model_prefixes = vec!["claude-opus".into()];
                        }
                        subscription.since_ms = Some(now - 4 * DAY_MS);
                        prefs.subscriptions = vec![subscription];
                        crate::settings::save(&mut store, &prefs).unwrap();
                    }
                    8 => quota(&mut store, Harness::Codex, SECOND, None, now - 12 * DAY_MS),
                    9 => {
                        store.vacuum().unwrap();
                    }
                    _ => {
                        let at = match (sample / 12) % 5 {
                            0 => current + (sample % 5) as i64 - 2,
                            1 => previous + (sample % 5) as i64 - 2,
                            2 => now + 1,
                            _ => now - (sample as i64 % (8 * DAY_MS)),
                        };
                        let id = if sample % 2 == 0 {
                            sample % next_id
                        } else {
                            next_id
                        };
                        next_id += u64::from(id == next_id);
                        store.insert_events(vec![event(id, at, sample)]).unwrap();
                        now += 1;
                    }
                }
                let incremental = rolling.refresh(&store, now).unwrap();
                let full = UsageByRoute::load(&store, now).unwrap();
                assert!(incremental.same_totals(&full), "seed {seed}, step {step}");
            }
        }
    }
}
