use tokencup_model::SessionActivity;

pub const IDLE_AFTER_MS: i64 = 30 * 60 * 1000;
pub const END_AFTER_IDLE_MS: i64 = 6 * 60 * 60 * 1000;
pub const KEEP_ENDED_MS: i64 = 10 * 60 * 1000;
pub const SEED_AGE_MS: i64 = 30 * 60 * 1000;
const APPROVAL_QUIET_MS: i64 = 15 * 1000;
const ASSISTANT_QUIET_MS: i64 = 2 * 60 * 1000;

#[derive(Clone, Copy, Default)]
pub struct ActivityFacts {
    pub started_ms: i64,
    pub last_event_ms: i64,
    pub last_turn_end_ms: Option<i64>,
    pub pending_tool_since_ms: Option<i64>,
    pub approval_since_ms: Option<i64>,
    pub assistant_ms: Option<i64>,
    pub turn_started_ms: Option<i64>,
    pub running_since_ms: Option<i64>,
    pub ended_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DerivedActivity {
    pub activity: SessionActivity,
    pub since_ms: i64,
    /// Earliest timestamp at which this activity can change without a log write.
    pub next_ms: Option<i64>,
}

pub fn derive(probe: ActivityFacts, now: i64) -> DerivedActivity {
    use SessionActivity::*;

    let last = probe.last_event_ms.min(now);
    let idle = last.saturating_add(IDLE_AFTER_MS);
    let ended = idle.saturating_add(END_AFTER_IDLE_MS);
    if let Some(explicit_end) = probe.ended_ms {
        let end = explicit_end.min(now);
        return state(Ended, end, Some(end.saturating_add(KEEP_ENDED_MS)));
    }
    if now >= ended {
        return state(Ended, ended, Some(ended.saturating_add(KEEP_ENDED_MS)));
    }
    if now >= idle {
        return state(Idle, idle, Some(ended));
    }
    if let Some(approval) = probe.approval_since_ms {
        return state(WaitingApproval, approval.min(now), Some(idle));
    }
    let mut next = idle;
    if let Some(tool) = probe.pending_tool_since_ms {
        let quiet = tool.min(now).max(last).saturating_add(APPROVAL_QUIET_MS);
        if now >= quiet {
            return state(WaitingApproval, quiet, Some(idle));
        }
        next = next.min(quiet);
    } else {
        if probe.turn_started_ms.is_none() {
            if let Some(end) = probe.last_turn_end_ms {
                return state(WaitingInput, end.min(now), Some(idle));
            }
        }
        if let Some(assistant) = probe.assistant_ms {
            let quiet = assistant
                .min(now)
                .max(last)
                .saturating_add(ASSISTANT_QUIET_MS);
            if now >= quiet {
                return state(WaitingInput, quiet, Some(idle));
            }
            next = next.min(quiet);
        }
    }
    let start = probe
        .running_since_ms
        .or(probe.turn_started_ms)
        .unwrap_or(probe.started_ms)
        .min(now);
    state(Running, start, Some(next))
}

fn state(activity: SessionActivity, since_ms: i64, next_ms: Option<i64>) -> DerivedActivity {
    DerivedActivity {
        activity,
        since_ms,
        next_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionActivity::*;

    #[test]
    fn transitions_at_log_based_deadlines() {
        let base = ActivityFacts {
            started_ms: 10,
            last_event_ms: 100,
            turn_started_ms: Some(50),
            ..Default::default()
        };
        let pending = ActivityFacts {
            pending_tool_since_ms: Some(90),
            ..base
        };
        let assistant = ActivityFacts {
            assistant_ms: Some(100),
            ..base
        };
        let end = ActivityFacts {
            turn_started_ms: None,
            last_turn_end_ms: Some(100),
            ..base
        };
        let explicit = ActivityFacts {
            approval_since_ms: Some(95),
            ..base
        };
        let skew = ActivityFacts {
            ended_ms: Some(200),
            ..base
        };
        for (probe, now, activity, since) in [
            (base, 100, Running, 50),
            (pending, 15_099, Running, 50),
            (pending, 15_100, WaitingApproval, 15_100),
            (explicit, 100, WaitingApproval, 95),
            (end, 100, WaitingInput, 100),
            (assistant, 120_099, Running, 50),
            (assistant, 120_100, WaitingInput, 120_100),
            (base, 100 + IDLE_AFTER_MS, Idle, 100 + IDLE_AFTER_MS),
            (
                base,
                100 + IDLE_AFTER_MS + END_AFTER_IDLE_MS,
                Ended,
                100 + IDLE_AFTER_MS + END_AFTER_IDLE_MS,
            ),
            (skew, 90, Ended, 90),
            (base, 40, Running, 40),
        ] {
            let derived = derive(probe, now);
            assert_eq!((derived.activity, derived.since_ms), (activity, since));
            assert!(derived.next_ms.is_some_and(|next| next > now));
        }
    }
}
