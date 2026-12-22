//! Read-only subscription quota providers.
//!
//! Callers should try offline sources first and call network providers only
//! when the user has enabled quota polling for their harness.

#[cfg(feature = "net")]
mod antigravity;
#[cfg(feature = "net")]
mod claude;
#[cfg(feature = "net")]
mod claude_cli;
#[cfg(feature = "net")]
mod codex_api;
mod codex_rollout;
#[cfg(feature = "net")]
mod coding_plan;
#[cfg(feature = "net")]
mod net;
#[cfg(feature = "net")]
pub mod providers;

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
pub use tokencup_model::QuotaProvider;
use tokencup_model::{Harness, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind};

pub use codex_rollout::{CodexRollout, PlanScanStats};
pub const STALE_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);
#[cfg(feature = "net")]
pub use {
    antigravity::AntigravityCli,
    claude::ClaudeApi,
    claude_cli::INTERVAL as CLAUDE_CLI_INTERVAL,
    codex_api::CodexApi,
    coding_plan::CodingPlan,
    net::{HttpError, MAX_RETRY_AFTER},
};

/// Account metadata from a local login read, without credentials or raw identity.
#[cfg(feature = "net")]
#[derive(Clone)]
pub struct OfficialLogin {
    pub account_key: String,
    pub plan: Option<String>,
    pub billing_date: Option<chrono::DateTime<chrono::FixedOffset>>,
}

#[cfg(feature = "net")]
pub struct QuotaAttempt {
    pub snapshot: QuotaSnapshot,
    pub retry_after: Option<std::time::Duration>,
    pub completed_at: std::time::Instant,
}

#[cfg(feature = "net")]
impl From<QuotaSnapshot> for QuotaAttempt {
    fn from(snapshot: QuotaSnapshot) -> Self {
        Self {
            snapshot,
            retry_after: None,
            completed_at: std::time::Instant::now(),
        }
    }
}

#[cfg(feature = "net")]
impl QuotaAttempt {
    fn failed(snapshot: QuotaSnapshot, error: HttpError) -> Self {
        Self {
            snapshot: net::fail(snapshot, error.message),
            retry_after: error.retry_after,
            completed_at: std::time::Instant::now(),
        }
    }
}

/// Calls the selector with a stable account key before making a request and returns
/// one attempt for each accepted account, in selection order.
#[cfg(feature = "net")]
pub trait NetworkQuotaProvider: QuotaProvider {
    fn fetch_selected(&self, select: &mut dyn FnMut(&str) -> bool) -> Vec<QuotaAttempt>;

    fn fetch_manual(&self, select: &mut dyn FnMut(&str) -> bool) -> Vec<QuotaAttempt> {
        self.fetch_selected(select)
    }
}

/// Candidates in preference order. Consult `uses_network()` before fetching.
/// With the `net` feature disabled, only the offline rollout provider is returned.
pub fn default_providers() -> Vec<Box<dyn QuotaProvider>> {
    let providers: Vec<Box<dyn QuotaProvider>> = vec![Box::new(CodexRollout::default())];
    #[cfg(feature = "net")]
    let providers = {
        let mut providers = providers;
        providers.extend(
            network_providers()
                .into_iter()
                .map(|p| p as Box<dyn QuotaProvider>),
        );
        providers
    };
    providers
}

#[cfg(feature = "net")]
pub fn network_providers() -> Vec<Box<dyn NetworkQuotaProvider>> {
    let mut providers: Vec<Box<dyn NetworkQuotaProvider>> = vec![
        Box::new(CodexApi::default()),
        Box::new(ClaudeApi::default()),
        Box::new(CodingPlan::kimi_cli()),
        Box::new(AntigravityCli::default()),
    ];
    for home in harness_homes("CODEX_HOME", ".codex").into_iter().skip(1) {
        providers.push(Box::new(CodexApi::new(home)));
    }
    for home in harness_homes("CLAUDE_CONFIG_DIR", ".claude")
        .into_iter()
        .skip(1)
    {
        providers.push(Box::new(ClaudeApi::new(home)));
    }
    providers
}

fn harness_home(override_var: &str, default_dir: &str) -> Option<PathBuf> {
    std::env::var_os(override_var)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(default_dir)))
}

#[cfg(feature = "net")]
fn harness_homes(override_var: &str, default_dir: &str) -> Vec<PathBuf> {
    let mut homes: Vec<_> = harness_home(override_var, default_dir)
        .into_iter()
        .collect();
    if let Some(home) = dirs::home_dir().map(|home| home.join(default_dir)) {
        if !homes.contains(&home) {
            homes.push(home);
        }
    }
    homes
}

fn now_ms() -> i64 {
    DateTime::<Utc>::from(std::time::SystemTime::now()).timestamp_millis()
}

fn snapshot(
    harness: Harness,
    source: QuotaSource,
    identity: Option<&str>,
    now: i64,
) -> QuotaSnapshot {
    let account_key = identity
        .filter(|id| !id.trim().is_empty())
        .map(|id| account_hash(&[id.trim()]))
        .unwrap_or_else(|| "default".into());
    QuotaSnapshot {
        harness,
        source,
        account_key,
        account_label: None,
        vendor: Some(
            match harness {
                Harness::Claude => "anthropic",
                Harness::Codex => "openai",
                Harness::Antigravity | Harness::Gemini => "google",
                Harness::Mcode => "minimax",
                Harness::Dsh => "deepseek",
                Harness::Grokbuild => "xai",
                harness => harness.as_str(),
            }
            .into(),
        ),
        provider_id: None,
        plan: None,
        fetched_ms: now,
        windows: Vec::new(),
        credits_usd: None,
        error: None,
    }
}

fn account_hash(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part.as_bytes());
    }
    let mut prefix = [0; 8];
    prefix.copy_from_slice(&hash.finalize()[..8]);
    format!("{:016x}", u64::from_be_bytes(prefix))
}

fn codex_account_id(value: &Value) -> Option<&str> {
    [
        "account_id",
        "chatgpt_account_id",
        "accountId",
        "chatgptAccountId",
    ]
    .into_iter()
    .filter_map(|field| value[field].as_str())
    .map(str::trim)
    .find(|id| !id.is_empty())
}

fn window(
    kind: QuotaWindowKind,
    label: impl Into<String>,
    used_percent: f64,
    resets_at_ms: Option<i64>,
    window_minutes: Option<u32>,
) -> Option<QuotaWindow> {
    used_percent.is_finite().then(|| QuotaWindow {
        kind,
        label: label.into(),
        used_percent: used_percent.clamp(0.0, 100.0),
        resets_at_ms,
        window_minutes,
        scope: None,
    })
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|n: &f64| n.is_finite())
}

fn seconds_to_ms(seconds: i64) -> Option<i64> {
    seconds.checked_mul(1000)
}

#[cfg(feature = "net")]
fn reset_ms(value: &Value) -> Option<i64> {
    use chrono::DateTime;

    if let Some(timestamp) = value.as_i64().or_else(|| value.as_str()?.parse().ok()) {
        return match timestamp {
            ..=0 => None,
            1..1_000_000_000_000 => seconds_to_ms(timestamp),
            _ => Some(timestamp),
        };
    }
    DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|date| date.timestamp_millis())
        // Some CLIs report an unused window as the Unix epoch.
        .filter(|ms| *ms > 0)
}

fn codex_window(minutes: Option<u32>) -> (QuotaWindowKind, String) {
    match minutes {
        Some(300) => (QuotaWindowKind::FiveHour, "5h".into()),
        Some(10080) => (QuotaWindowKind::Weekly, "Weekly".into()),
        Some(1440) => (QuotaWindowKind::Daily, "Daily".into()),
        Some(43200) => (QuotaWindowKind::Monthly, "30 days".into()),
        Some(m) if m % 1440 == 0 => (QuotaWindowKind::Other, format!("{} days", m / 1440)),
        Some(m) if m % 60 == 0 => (QuotaWindowKind::Other, format!("{}h", m / 60)),
        Some(m) => (QuotaWindowKind::Other, format!("{m} min")),
        None => (QuotaWindowKind::Other, "Usage".into()),
    }
}

// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.
fn set_codex_plan(snapshot: &mut QuotaSnapshot, value: &Value) {
    let Some(raw) = value.as_str() else { return };
    let plan = raw.trim().to_ascii_lowercase();
    let label = match plan.as_str() {
        "free" => "Free",
        "go" => "Go",
        "plus" => "Plus",
        "prolite" | "pro_lite" | "pro-lite" | "pro lite" => "Pro 100",
        "pro" => "Pro 200",
        "promax" | "pro_max" | "pro-max" | "pro max" => "Pro 500",
        "team" | "self_serve_business_usage_based" => "Business",
        "self_serve_business_prolite" => "Business Premium",
        "business" | "enterprise" | "ent26" => "Enterprise",
        "edu" => "Edu",
        "edu_plus" => "Edu Plus",
        "edu_pro" => "Edu Pro",
        p if p.starts_with("enterprise_") => "Enterprise",
        _ if !plan.is_empty()
            && plan.len() <= 40
            && plan.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
            }) =>
        {
            snapshot.plan = Some(plan);
            return;
        }
        _ => return,
    };
    snapshot.plan = Some(plan);
    snapshot.account_label = Some(label.into());
}

fn codex_credits(value: &Value) -> Option<f64> {
    if value["has_credits"].as_bool() != Some(true) || value["unlimited"].as_bool() == Some(true) {
        return None;
    }
    number(&value["balance"]).filter(|balance| *balance >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_prioritize_offline_providers() {
        let providers = default_providers();
        assert_eq!(providers[0].harness(), Harness::Codex);
        assert!(!providers[0].uses_network());
        assert!(providers
            .iter()
            .skip(1)
            .all(|provider| provider.uses_network()));
        if cfg!(feature = "net") {
            assert!((5..=7).contains(&providers.len()));
        } else {
            assert_eq!(providers.len(), 1);
        }
    }

    #[test]
    fn identity_is_hashed_and_empty_identity_gets_a_stable_fallback() {
        let hash = |id| snapshot(Harness::Codex, QuotaSource::SessionLog, id, 0).account_key;
        assert_eq!(hash(Some("fixture@example.com")).len(), 16);
        assert_eq!(
            hash(Some(" fixture@example.com ")),
            hash(Some("fixture@example.com"))
        );
        assert_ne!(
            hash(Some("fixture@example.com")),
            hash(Some("other@example.com"))
        );
        assert_eq!(hash(Some(" ")), "default");
    }
}
