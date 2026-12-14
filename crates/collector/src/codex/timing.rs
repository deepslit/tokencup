use serde::{Deserialize, Serialize};
use tokencup_model::UsageEvent;

use crate::common::estimated_latency;

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Window {
    start_ms: Option<i64>,
    end_ms: i64,
}

impl Window {
    fn apply(self, event: &mut UsageEvent) {
        event.ts_ms = self.end_ms;
        event.latency_ms = self
            .start_ms
            .and_then(|start| estimated_latency(start, self.end_ms));
        event.timing_estimated = event.latency_ms.is_some();
    }
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct RequestTiming {
    input_ms: Option<i64>,
    output: Option<Window>,
    completed: Option<Window>,
    #[serde(default)]
    attached: Option<UsageEvent>,
}

impl RequestTiming {
    pub(super) fn input(&mut self, ts_ms: Option<i64>) {
        self.boundary();
        self.input_ms = ts_ms;
    }

    pub(super) fn boundary(&mut self) {
        let output = self.output.take();
        if self.attached.take().is_none() && output.is_some() {
            self.completed = output;
        }
        self.input_ms = None;
    }

    pub(super) fn output(&mut self, ts_ms: i64) -> Option<UsageEvent> {
        let window = self.output.get_or_insert_with(|| Window {
            start_ms: self.input_ms.take(),
            end_ms: ts_ms,
        });
        if ts_ms <= window.end_ms {
            return None;
        }
        window.end_ms = ts_ms;
        // Some rollouts write the accounting snapshot before the last output
        // item. Supersede the same event until the next input closes the call.
        let event = self.attached.as_mut()?;
        window.apply(event);
        Some(event.clone())
    }

    pub(super) fn attach(&mut self, event: &mut UsageEvent) {
        // A result may already have supplied the next call's input. Keep it
        // while consuming the previous call, including across cursor writes.
        if let Some(window) = self.completed.take() {
            window.apply(event);
        } else if let Some(window) = self.output.filter(|_| self.attached.is_none()) {
            window.apply(event);
            self.attached = Some(event.clone());
        }
    }
}
