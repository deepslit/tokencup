use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use tokencup_model::{Harness, Subscription, TimeRange};
use tokencup_store::devices::{account_key_for_sync, Peer};
use tokencup_store::plans::default_vendor;
use tokencup_store::{AccountLogin, SubscriptionRoute, UsageFilter, UsagePeriod};

use crate::settings::AccountAliases;
use crate::subscription::{default_prefixes, subscription_account};
use crate::subscriptions::RouteAccounts;
use tokencup_store::timeline_vendor;

#[derive(Default, PartialEq)]
pub(crate) struct Attribution {
    periods: Vec<UsagePeriod>,
    prefixes: Vec<String>,
    harnesses: BTreeSet<Harness>,
    account: Option<(Harness, String)>,
    members: BTreeSet<(Harness, String)>,
    since_ms: Option<i64>,
    pub(crate) monthly_usd: f64,
}

#[derive(Default)]
struct Cache {
    settings: Vec<Subscription>,
    aliases: AccountAliases,
    logins: Vec<AccountLogin>,
    routes: RouteAccounts,
    plans: BTreeMap<(String, bool), Arc<Attribution>>,
}

// Desktop read commands can use different SQLite connections. Key the small
// cache by the actual attribution inputs from the read snapshot, so a login
// repair invalidates it even when another connection committed the repair.
static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

impl Attribution {
    pub(crate) fn for_subscription(
        subscription: &Subscription,
        configured: bool,
        settings: &[Subscription],
        aliases: &AccountAliases,
        logins: &[AccountLogin],
        routes: &RouteAccounts,
    ) -> Arc<Self> {
        let mut slot = CACHE.lock().unwrap_or_else(|error| error.into_inner());
        let cache = slot.get_or_insert_with(Cache::default);
        if cache.settings != settings
            || &cache.aliases != aliases
            || cache.logins != logins
            || &cache.routes != routes
        {
            *cache = Cache {
                settings: settings.to_vec(),
                aliases: aliases.clone(),
                logins: logins.to_vec(),
                routes: routes.clone(),
                plans: BTreeMap::new(),
            };
        }
        let key = (subscription.id.clone(), configured);
        if let Some(plan) = cache.plans.get(&key) {
            return Arc::clone(plan);
        }
        let plan = Arc::new(Self::build(
            subscription,
            configured,
            settings,
            aliases,
            logins,
            routes,
        ));
        // Only settings entries have a bounded lifetime within this revision.
        // Discovered peer accounts can come and go without a settings write.
        if configured {
            cache.plans.insert(key, Arc::clone(&plan));
        }
        plan
    }

    pub(crate) fn build(
        sub: &Subscription,
        configured: bool,
        settings: &[Subscription],
        aliases: &AccountAliases,
        logins: &[AccountLogin],
        routes: &RouteAccounts,
    ) -> Self {
        let bound = sub.since_ms.unwrap_or(i64::MIN);
        let mut filter = Self {
            prefixes: sub
                .model_prefixes
                .iter()
                .map(|p| p.to_ascii_lowercase())
                .collect(),
            harnesses: sub.harnesses.iter().copied().collect(),
            account: subscription_account(sub)
                .and_then(|(harness, key)| aliases.identity(harness, key)),
            since_ms: sub.since_ms,
            monthly_usd: sub.monthly_usd,
            ..Self::default()
        };
        if subscription_account(sub).is_some() && filter.account.is_none() {
            return Self::default();
        }
        if let Some(account) = &filter.account {
            filter.members = aliases.members(account);
            filter
                .harnesses
                .extend(filter.members.iter().map(|(h, _)| *h));
            if let Some((harness, _)) = subscription_account(sub) {
                if filter.members.len() > 1 && filter.prefixes == default_prefixes(harness) {
                    let defaults: Vec<_> = filter
                        .harnesses
                        .iter()
                        .copied()
                        .map(default_prefixes)
                        .collect();
                    filter.prefixes = if defaults.iter().any(Vec::is_empty) {
                        Vec::new()
                    } else {
                        defaults
                            .into_iter()
                            .flatten()
                            .collect::<BTreeSet<_>>()
                            .into_iter()
                            .collect()
                    };
                }
            }
        }
        let mut provider = false;
        if let Some(account) = filter.account.as_ref().filter(|_| routes.enabled) {
            for id in routes.for_account(account, aliases) {
                filter.periods.push(UsagePeriod {
                    harness: None,
                    range: TimeRange {
                        from_ms: bound,
                        to_ms: i64::MAX,
                    },
                    route: Some(SubscriptionRoute::Provider(id.to_owned())),
                });
                provider = true;
            }
        }
        for &harness in &filter.harnesses {
            let login_route = filter
                .account
                .as_ref()
                .filter(|_| routes.enabled)
                .map(|account| {
                    if provider && !routes.has_official(harness, account, aliases) {
                        SubscriptionRoute::Legacy
                    } else {
                        SubscriptionRoute::Login
                    }
                });
            let mut add =
                |from_ms, to_ms| {
                    let from_ms = bound.max(from_ms);
                    if from_ms < to_ms {
                        if let Some(last) = filter.periods.last_mut().filter(|last| {
                            last.harness == Some(harness) && last.range.to_ms == from_ms
                        }) {
                            last.range.to_ms = to_ms;
                            return;
                        }
                        filter.periods.push(UsagePeriod {
                            harness: Some(harness),
                            route: login_route.clone(),
                            range: TimeRange { from_ms, to_ms },
                        });
                    }
                };
            let Some(account) = &filter.account else {
                add(i64::MIN, i64::MAX);
                continue;
            };
            if !filter.members.iter().any(|(member, _)| *member == harness) {
                continue;
            }
            let mut rows = logins.iter().filter(|row| row.harness == harness);
            let Some(first) = rows.next() else {
                // Legacy settings may predate login tracking.
                if configured
                    && settings
                        .iter()
                        .filter_map(subscription_account)
                        .filter_map(|(h, key)| aliases.identity(h, key))
                        .filter(|account| {
                            aliases.members(account).iter().any(|(h, _)| *h == harness)
                        })
                        .collect::<BTreeSet<_>>()
                        .len()
                        == 1
                {
                    add(i64::MIN, i64::MAX);
                } else if login_route == Some(SubscriptionRoute::Login)
                    && routes.is_sole_official(harness, account, aliases)
                {
                    filter.periods.push(UsagePeriod {
                        harness: Some(harness),
                        range: TimeRange {
                            from_ms: bound,
                            to_ms: i64::MAX,
                        },
                        route: Some(SubscriptionRoute::Official),
                    });
                }
                continue;
            };
            let known: BTreeSet<_> = logins
                .iter()
                .filter(|row| row.harness == harness)
                .filter_map(|row| aliases.identity(harness, &row.account_key))
                .collect();
            let identity = |raw: &str| {
                aliases.identity(harness, raw).or_else(|| {
                    (raw == "default" && known.len() == 1)
                        .then(|| known.first().cloned())
                        .flatten()
                })
            };
            for (login, from_ms) in
                std::iter::once((first, i64::MIN)).chain(rows.map(|row| (row, row.from_ms)))
            {
                if identity(&login.account_key).as_ref() == Some(account) {
                    add(from_ms, login.to_ms.unwrap_or(i64::MAX));
                }
            }
        }
        filter
    }

    pub(crate) fn periods(&self) -> &[UsagePeriod] {
        &self.periods
    }

    pub(crate) fn local_ranges<'a>(
        &'a self,
        range: TimeRange,
        filter: UsageFilter<'a>,
    ) -> impl Iterator<Item = (TimeRange, UsageFilter<'a>)> {
        self.periods.iter().filter_map(move |period| {
            let from_ms = range.from_ms.max(period.range.from_ms);
            let to_ms = range.to_ms.min(period.range.to_ms);
            (from_ms < to_ms).then_some((
                TimeRange { from_ms, to_ms },
                period.filter(&self.prefixes, filter),
            ))
        })
    }

    pub(crate) fn prefixes(&self) -> &[String] {
        &self.prefixes
    }

    pub(crate) fn since_ms(&self) -> Option<i64> {
        self.since_ms
    }

    pub(crate) fn matches_peer_account(
        &self,
        harness: Harness,
        model: &str,
        key: Option<&str>,
    ) -> bool {
        key.filter(|key| !key.trim().is_empty() && *key != "default")
            .is_some_and(|key| {
                let key = account_key_for_sync(key);
                self.members
                    .iter()
                    .any(|(h, member)| *h == harness && *member == key)
                    && matches_model(&self.prefixes, model)
            })
    }

    pub(crate) fn peer<'a>(&'a self, peer: &'a Peer) -> PeerAttribution<'a> {
        let mut accounts = BTreeMap::<_, PeerEvidence>::new();
        if self.account.is_some() {
            let plans = peer
                .plans
                .iter()
                .map(|(h, key, point)| (*h, point.vendor.as_str(), key.as_str(), point.at_ms));
            let quotas = peer.quotas.iter().map(|q| {
                (
                    q.harness,
                    q.vendor
                        .as_deref()
                        .unwrap_or_else(|| default_vendor(q.harness)),
                    q.account_key.as_str(),
                    q.fetched_ms,
                )
            });
            for (harness, vendor, key, at_ms) in plans.chain(quotas) {
                if self.harnesses.contains(&harness) && key != "default" && !key.is_empty() {
                    let candidate = (at_ms, key);
                    accounts
                        .entry((harness, vendor))
                        .and_modify(|old| {
                            old.first = candidate.min(old.first);
                            old.only = old.only.filter(|known| *known == key);
                        })
                        .or_insert(PeerEvidence {
                            first: candidate,
                            only: Some(key),
                        });
                }
            }
        }
        let mut first_keyed = BTreeMap::new();
        if self.account.is_some() {
            for row in &peer.days {
                if self.harnesses.contains(&row.harness)
                    && row
                        .account_key
                        .as_deref()
                        .is_some_and(|key| key != "default")
                {
                    first_keyed.entry(row.harness).or_insert(row);
                }
            }
        }
        PeerAttribution {
            filter: self,
            accounts,
            first_keyed,
        }
    }
}

pub(crate) struct PeerAttribution<'a> {
    filter: &'a Attribution,
    accounts: BTreeMap<(Harness, &'a str), PeerEvidence<'a>>,
    first_keyed: BTreeMap<Harness, &'a tokencup_store::devices::Daily>,
}

struct PeerEvidence<'a> {
    first: (i64, &'a str),
    only: Option<&'a str>,
}

impl PeerAttribution<'_> {
    pub(crate) fn matches(
        &self,
        harness: Harness,
        model: &str,
        key: Option<&str>,
        day: &str,
    ) -> bool {
        if !self.filter.harnesses.contains(&harness) || !matches_model(&self.filter.prefixes, model)
        {
            return false;
        }
        if self.filter.account.is_none() {
            return true;
        }
        let resolved = key.filter(|key| *key != "default").or_else(|| {
            let vendor = timeline_vendor(harness, model).unwrap_or_else(|| default_vendor(harness));
            let evidence = self.accounts.get(&(harness, vendor));
            if key == Some("default") {
                return evidence.and_then(|evidence| evidence.only);
            }
            // Legacy peers sent unkeyed usage before tracking the first login.
            // Later unkeyed rows may represent a logged-out interval.
            if self
                .first_keyed
                .get(&harness)
                .is_some_and(|first| day > first.date.as_str())
            {
                return None;
            }
            evidence.map(|evidence| evidence.first.1).or_else(|| {
                let first = self.first_keyed.get(&harness)?;
                (timeline_vendor(harness, &first.model).unwrap_or_else(|| default_vendor(harness))
                    == vendor)
                    .then_some(first.account_key.as_deref())
                    .flatten()
            })
        });
        resolved.is_some_and(|key| {
            let key = account_key_for_sync(key);
            self.filter
                .members
                .iter()
                .any(|(h, member)| *h == harness && *member == key)
        })
    }
}

fn matches_model(prefixes: &[String], model: &str) -> bool {
    prefixes.is_empty()
        || prefixes.iter().any(|prefix| {
            model
                .as_bytes()
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix.as_bytes()))
        })
}
