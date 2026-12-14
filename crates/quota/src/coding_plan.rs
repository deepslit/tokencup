// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::collections::HashSet;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use reqwest::Url;
use serde_json::Value;
use tokencup_model::{
    Harness, ModelResult, QuotaProvider, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind,
};

use crate::net::proxy::QuotaProxy;
use crate::net::{
    account_identity, authorize, expired, fail, json_response, jwt_claims, proxy, read_json,
    require_quota, set_plan, text,
};
use crate::{
    account_hash, harness_home, now_ms, number, reset_ms, snapshot, window, NetworkQuotaProvider,
    QuotaAttempt,
};

const NATIVE_KIMI_SLOT: &str = "kimi-code";

/// Queries coding-plan usage with an existing Kimi Code OAuth login.
pub struct CodingPlan {
    home: Option<PathBuf>,
}

impl CodingPlan {
    /// Use the existing Kimi Code CLI config and file credentials.
    pub fn kimi_cli() -> Self {
        Self {
            home: harness_home("KIMI_CODE_HOME", ".kimi-code"),
        }
    }

    /// Use the specified Kimi Code CLI home.
    pub fn from_kimi(kimi_home: impl Into<PathBuf>) -> Self {
        Self {
            home: Some(kimi_home.into()),
        }
    }

    /// Resolve the configured default model to its file-backed OAuth slot.
    pub fn active_kimi_account(home: &Path) -> io::Result<Option<String>> {
        let config = match std::fs::read_to_string(home.join("config.toml")) {
            Ok(raw) => {
                let raw = zeroize::Zeroizing::new(raw);
                toml::from_str::<Value>(raw.trim_start_matches('\u{feff}'))
                    .map_err(|_| ErrorKind::InvalidData)?
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Value::Null,
            Err(error) => return Err(error),
        };
        let slot = if let Some(model) = text(&config["default_model"]) {
            let name = text(&config["models"][model]["provider"]).ok_or(ErrorKind::InvalidData)?;
            let Some(slot) = kimi_slot(&config["providers"][name])? else {
                return Ok(None);
            };
            slot
        } else {
            let mut slots = HashSet::new();
            for (_, provider) in config["providers"].as_object().into_iter().flatten() {
                if let Some(slot) = kimi_slot(provider)? {
                    slots.insert(slot);
                }
            }
            match slots.len() {
                0 => NATIVE_KIMI_SLOT,
                1 => slots.into_iter().next().unwrap_or(NATIVE_KIMI_SLOT),
                _ => return Err(ErrorKind::InvalidData.into()),
            }
        };
        let raw = match std::fs::read(home.join("credentials").join(format!("{slot}.json"))) {
            Ok(raw) => zeroize::Zeroizing::new(raw),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let credentials =
            serde_json::from_slice::<Value>(&raw).map_err(|_| ErrorKind::InvalidData)?;
        let claims = text(&credentials["access_token"]).and_then(jwt_claims);
        kimi_identity(&credentials, claims.as_ref())
            .map(|id| Some(account_hash(&[id])))
            .ok_or_else(|| ErrorKind::InvalidData.into())
    }
}

impl Default for CodingPlan {
    fn default() -> Self {
        Self::kimi_cli()
    }
}

impl QuotaProvider for CodingPlan {
    fn harness(&self) -> Harness {
        Harness::Kimi
    }

    fn is_available(&self) -> bool {
        self.home.as_deref().is_some_and(|home| {
            home.join("config.toml").is_file() || home.join("credentials").is_dir()
        })
    }

    fn uses_network(&self) -> bool {
        true
    }

    fn fetch(&self) -> ModelResult<Vec<QuotaSnapshot>> {
        Ok(self
            .fetch_selected(&mut |_| true)
            .into_iter()
            .map(|attempt| attempt.snapshot)
            .collect())
    }
}

impl NetworkQuotaProvider for CodingPlan {
    fn fetch_selected(&self, select: &mut dyn FnMut(&str) -> bool) -> Vec<QuotaAttempt> {
        let Some(home) = &self.home else {
            return Vec::new();
        };
        kimi_cli_plans(home, now_ms(), select)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    KimiCn,
    KimiGlobal,
    ZhipuCn,
    ZhipuGlobal,
}

impl Provider {
    fn from_url(url: &str) -> Option<Self> {
        let url = Url::parse(url).ok()?;
        let kimi_path = url.path() == "/coding" || url.path().starts_with("/coding/");
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        match url.host_str()? {
            "api.kimi.com" if kimi_path => Some(Self::KimiCn),
            "api.kimi.ai" if kimi_path => Some(Self::KimiGlobal),
            "open.bigmodel.cn" | "bigmodel.cn" => Some(Self::ZhipuCn),
            "api.z.ai" => Some(Self::ZhipuGlobal),
            _ => None,
        }
    }

    fn endpoint(self) -> &'static str {
        match self {
            Self::KimiCn => "https://api.kimi.com/coding/v1/usages",
            Self::KimiGlobal => "https://api.kimi.ai/coding/v1/usages",
            Self::ZhipuCn => "https://open.bigmodel.cn/api/monitor/usage/quota/limit",
            Self::ZhipuGlobal => "https://api.z.ai/api/monitor/usage/quota/limit",
        }
    }

    fn is_kimi(self) -> bool {
        matches!(self, Self::KimiCn | Self::KimiGlobal)
    }

    fn label(self) -> &'static str {
        if self.is_kimi() {
            "Kimi Coding Plan"
        } else {
            "Zhipu Coding Plan"
        }
    }

    fn query(self, proxy: proxy::ProxySettings, token: &str, quota: QuotaSnapshot) -> QuotaAttempt {
        let Some(client) = proxy.client() else {
            return fail(quota, "Could not initialize quota client").into();
        };
        let mut request = client
            .get(self.endpoint())
            .header("Accept", "application/json");
        if !self.is_kimi() {
            request = request
                .header("Content-Type", "application/json")
                .header("Accept-Language", "en-US,en");
        }
        match json_response(authorize(request, token, self.is_kimi()), "Kimi Code") {
            Ok(body) if self.is_kimi() => parse_kimi(&body, quota).into(),
            Ok(body) => parse_zhipu(&body, quota).into(),
            Err(error) => QuotaAttempt::failed(quota, error),
        }
    }

    fn snapshot(self, harness: Harness, id: Option<&str>, now: i64) -> QuotaSnapshot {
        let mut quota = snapshot(harness, QuotaSource::Api, id, now);
        quota.account_label = Some(self.label().into());
        quota.vendor = Some(if self.is_kimi() { "kimi" } else { "zhipu" }.into());
        quota
    }
}

fn kimi_cli_plans(
    home: &Path,
    now: i64,
    select: &mut dyn FnMut(&str) -> bool,
) -> Vec<QuotaAttempt> {
    let config = proxy::read_toml(home).unwrap_or_default();
    let mut quotas = Vec::new();
    let mut seen_slots = HashSet::new();
    if let Some(providers) = config["providers"].as_object() {
        for (name, entry) in providers {
            let Some(provider) = text(&entry["base_url"]).and_then(Provider::from_url) else {
                continue;
            };
            if let Some(oauth) = entry["oauth"].as_object().filter(|_| provider.is_kimi()) {
                let Some(slot) = oauth_slot(&entry["oauth"]) else {
                    continue;
                };
                if !seen_slots.insert(slot) {
                    continue;
                }
                if oauth
                    .get("storage")
                    .and_then(text)
                    .is_some_and(|storage| storage != "file")
                {
                    let quota = provider.snapshot(Harness::Kimi, Some(slot), now);
                    if select(&quota.account_key) {
                        quotas.push(
                            fail(quota, "Kimi Code credentials use an unsupported keyring").into(),
                        );
                    }
                } else {
                    quotas.extend(kimi_oauth(
                        home,
                        slot,
                        provider,
                        now,
                        proxy::kimi_proxy(&config, Some(name)),
                        select,
                    ));
                }
            }
        }
    }
    if seen_slots.is_empty() && home.join("credentials").join("kimi-code.json").is_file() {
        quotas.extend(kimi_oauth(
            home,
            NATIVE_KIMI_SLOT,
            Provider::KimiCn,
            now,
            proxy::kimi_proxy(&config, None),
            select,
        ));
    }
    quotas
}

fn valid_slot(slot: &str) -> bool {
    !slot.is_empty()
        && slot
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn oauth_slot(oauth: &Value) -> Option<&str> {
    let slot = text(&oauth["key"]).unwrap_or(NATIVE_KIMI_SLOT);
    let slot = slot.strip_prefix("oauth/").unwrap_or(slot);
    valid_slot(slot).then_some(slot)
}

fn kimi_slot(entry: &Value) -> io::Result<Option<&str>> {
    let oauth = &entry["oauth"];
    if !oauth.is_object()
        || !text(&entry["base_url"])
            .and_then(Provider::from_url)
            .is_some_and(Provider::is_kimi)
    {
        return Ok(None);
    }
    if text(&oauth["storage"]).is_some_and(|storage| storage != "file") {
        return Err(ErrorKind::Unsupported.into());
    }
    oauth_slot(oauth)
        .map(Some)
        .ok_or_else(|| ErrorKind::InvalidData.into())
}

fn kimi_identity<'a>(credentials: &'a Value, claims: Option<&'a Value>) -> Option<&'a str> {
    let mut values = std::iter::once(credentials).chain(claims);
    values
        .clone()
        .find_map(|value| {
            ["account_id", "accountId", "accountUuid", "user_id", "sub"]
                .into_iter()
                .find_map(|field| text(&value[field]))
        })
        .or_else(|| values.find_map(account_identity))
}

fn kimi_oauth(
    home: &Path,
    slot: &str,
    provider: Provider,
    now: i64,
    proxy: proxy::ProxySettings,
    select: &mut dyn FnMut(&str) -> bool,
) -> Option<QuotaAttempt> {
    let credentials = read_json(&home.join("credentials").join(format!("{slot}.json")));
    let credentials = credentials.as_ref().unwrap_or(&Value::Null);
    let token = text(&credentials["access_token"]);
    let claims = token.and_then(jwt_claims);
    let identity = kimi_identity(credentials, claims.as_ref());
    let mut quota = provider.snapshot(Harness::Kimi, identity.or(Some(slot)), now);
    if !select(&quota.account_key) {
        return None;
    }
    set_plan(&mut quota, &credentials["plan"]);
    let expiry = reset_ms(&credentials["expires_at"])
        .or_else(|| claims.as_ref().and_then(|claims| reset_ms(&claims["exp"])));
    if expiry.is_some_and(|ms| ms <= now)
        || (token.is_none() && text(&credentials["refresh_token"]).is_some())
    {
        return Some(fail(quota, expired("Kimi Code")).into());
    }
    Some(match token {
        Some(token) => provider.query(proxy, token, quota),
        None => fail(quota, "Kimi Code OAuth credentials are unavailable").into(),
    })
}

pub(crate) fn parse_kimi(body: &Value, mut quota: QuotaSnapshot) -> QuotaSnapshot {
    if body["success"].as_bool() == Some(false) || !body["error"].is_null() {
        return fail(quota, "Kimi returned a quota error");
    }
    set_plan(&mut quota, &body["user_level_name"]);
    let legacy_5h = body["limits"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|entry| kimi_counter(&entry["detail"], QuotaWindowKind::FiveHour, "5h", 300));
    let legacy_week = kimi_counter(&body["usage"], QuotaWindowKind::Weekly, "Weekly", 10080);
    let usages = &body["usages"];
    for (field, kind, label, minutes, legacy) in [
        (
            "limit_5h",
            QuotaWindowKind::FiveHour,
            "5h",
            Some(300),
            legacy_5h,
        ),
        (
            "limit_7d",
            QuotaWindowKind::Weekly,
            "Weekly",
            Some(10080),
            legacy_week,
        ),
        (
            "limit_month_total",
            QuotaWindowKind::Monthly,
            "Monthly total",
            None,
            None,
        ),
        (
            "limit_month_code",
            QuotaWindowKind::Monthly,
            "Monthly coding",
            None,
            None,
        ),
    ] {
        quota.windows.extend(legacy.or_else(|| {
            let entry = &usages[field];
            let ratio = number(&entry["used_ratio"]).filter(|ratio| *ratio >= 0.0)?;
            window(
                kind,
                label,
                ratio.min(1.0) * 100.0,
                reset_ms(&entry["reset_time"]),
                minutes,
            )
        }));
    }
    require_quota(quota)
}

fn kimi_counter(
    entry: &Value,
    kind: QuotaWindowKind,
    label: &str,
    minutes: u32,
) -> Option<QuotaWindow> {
    let limit = number(&entry["limit"]).filter(|limit| *limit > 0.0)?;
    let remaining = number(&entry["remaining"])?;
    let used = (1.0 - (remaining / limit).clamp(0.0, 1.0)) * 100.0;
    window(
        kind,
        label,
        used,
        reset_ms(&entry["resetTime"]),
        Some(minutes),
    )
}

pub(crate) fn parse_zhipu(body: &Value, mut quota: QuotaSnapshot) -> QuotaSnapshot {
    if body["success"].as_bool() == Some(false) {
        return fail(quota, "Zhipu returned a coding plan quota error");
    }
    let data = &body["data"];
    for field in [
        "level",
        "product_name",
        "productName",
        "plan_name",
        "planName",
        "plan_type",
    ] {
        if text(&data[field]).is_some() {
            set_plan(&mut quota, &data[field]);
            break;
        }
    }
    let mut slots = [None, None];
    let mut unclassified = Vec::new();
    for entry in data["limits"].as_array().into_iter().flatten() {
        let kind = text(&entry["type"]).unwrap_or("");
        if !(kind.eq_ignore_ascii_case("TOKENS_LIMIT") || kind.eq_ignore_ascii_case("CREDIT_LIMIT"))
        {
            continue;
        }
        let Some(used) = number(&entry["percentage"]) else {
            continue;
        };
        let usage = (used, reset_ms(&entry["nextResetTime"]));
        match entry["unit"].as_i64() {
            Some(3) if slots[0].is_none() => slots[0] = Some(usage),
            Some(6) if slots[1].is_none() => slots[1] = Some(usage),
            _ => unclassified.push(usage),
        }
    }
    unclassified.sort_by_key(|(_, reset)| *reset);
    let mut fallback = unclassified.into_iter();
    for (slot, kind, label, minutes) in [
        (slots[0], QuotaWindowKind::FiveHour, "5h", 300),
        (slots[1], QuotaWindowKind::Weekly, "Weekly", 10080),
    ] {
        if let Some((used, reset)) = slot.or_else(|| fallback.next()) {
            quota
                .windows
                .extend(window(kind, label, used, reset, Some(minutes)));
        }
    }
    require_quota(quota)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(raw: &str) -> Value {
        serde_json::from_str(raw).unwrap()
    }

    #[test]
    fn kimi_counters_override_ratios_and_preserve_reset_units() {
        let body = fixture(include_str!("../../../fixtures/quota/kimi-legacy.json"));
        let quota = parse_kimi(&body, Provider::KimiCn.snapshot(Harness::Kimi, None, 0));
        assert_eq!(quota.windows.len(), 2);
        assert_eq!(quota.windows[0].used_percent, 25.0);
        assert_eq!(quota.windows[1].used_percent, 60.0);
        assert!(quota
            .windows
            .iter()
            .all(|w| w.resets_at_ms == Some(1_893_456_000_000)));
    }

    #[test]
    fn kimi_monthly_buckets_remain_separate_and_have_no_invented_weekly_limit() {
        let body = fixture(include_str!("../../../fixtures/quota/kimi-monthly.json"));
        let quota = parse_kimi(&body, Provider::KimiGlobal.snapshot(Harness::Kimi, None, 0));
        assert_eq!(quota.windows.len(), 3);
        assert_eq!(quota.windows[0].used_percent, 0.0);
        assert_eq!(quota.windows[0].resets_at_ms, Some(1_893_456_000_000));
        assert_eq!(quota.windows[1].kind, QuotaWindowKind::Monthly);
        assert_eq!(quota.windows[1].label, "Monthly total");
        assert_eq!(quota.windows[1].used_percent, 40.0);
        assert_eq!(quota.windows[2].label, "Monthly coding");
        assert_eq!(quota.windows[2].used_percent, 35.0);
    }

    #[test]
    fn zhipu_prefers_explicit_units_to_reset_order() {
        let body = fixture(include_str!("../../../fixtures/quota/zhipu-paired.json"));
        let quota = parse_zhipu(&body, Provider::ZhipuCn.snapshot(Harness::Claude, None, 0));
        assert_eq!(quota.account_label.as_deref(), Some("Pro"));
        assert_eq!(quota.windows.len(), 2);
        assert_eq!(quota.windows[0].kind, QuotaWindowKind::FiveHour);
        assert_eq!(quota.windows[0].used_percent, 57.0);
        assert_eq!(quota.windows[0].resets_at_ms, Some(1_893_456_990_000));
        assert_eq!(quota.windows[1].used_percent, 12.0);
        assert_eq!(quota.windows[1].resets_at_ms, Some(1_893_456_000_000));
    }

    #[test]
    fn zhipu_supports_legacy_single_window_and_redacts_business_errors() {
        let body = fixture(include_str!("../../../fixtures/quota/zhipu-legacy.json"));
        let quota = parse_zhipu(
            &body,
            Provider::ZhipuGlobal.snapshot(Harness::Claude, None, 0),
        );
        assert_eq!(quota.windows.len(), 1);
        assert_eq!(quota.windows[0].kind, QuotaWindowKind::FiveHour);
        assert_eq!(quota.windows[0].used_percent, 36.0);
        let body = fixture(include_str!("../../../fixtures/quota/zhipu-error.json"));
        let quota = parse_zhipu(
            &body,
            Provider::ZhipuGlobal.snapshot(Harness::Claude, None, 0),
        );
        assert_eq!(
            quota.error.as_deref(),
            Some("Zhipu returned a coding plan quota error")
        );
    }

    #[test]
    fn credentials_go_only_to_their_known_origin() {
        for (url, endpoint) in [
            (
                "https://api.kimi.ai/coding",
                "https://api.kimi.ai/coding/v1/usages",
            ),
            (
                "https://api.kimi.com/coding/v1",
                "https://api.kimi.com/coding/v1/usages",
            ),
            (
                "https://open.bigmodel.cn/api/anthropic",
                "https://open.bigmodel.cn/api/monitor/usage/quota/limit",
            ),
            (
                "https://api.z.ai/api/anthropic",
                "https://api.z.ai/api/monitor/usage/quota/limit",
            ),
        ] {
            assert_eq!(Provider::from_url(url).unwrap().endpoint(), endpoint);
        }
        for url in [
            "https://api.kimi.ai.example.com/coding",
            "https://api.kimi.ai@untrusted.com/coding",
            "https://untrusted.com/api.kimi.ai/coding",
            "https://api.kimi.com/v1?url=/coding",
            "http://api.z.ai/api/anthropic",
        ] {
            assert!(Provider::from_url(url).is_none());
        }
        assert!(!valid_slot("../kimi-code"));
    }

    #[test]
    fn finds_kimi_configured_oauth_slot_without_refreshing_expired_token() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("credentials/kimi-code-synthetic.json");
        let data = include_bytes!("../../../fixtures/quota/kimi-expired-credentials.json");
        std::fs::create_dir(home.path().join("credentials")).unwrap();
        std::fs::write(&path, data).unwrap();
        std::fs::write(
            home.path().join("config.toml"),
            include_bytes!("../../../fixtures/quota/kimi-config.toml"),
        )
        .unwrap();
        let provider = CodingPlan::from_kimi(home.path());
        assert!(provider.is_available());
        let quotas = provider.fetch().unwrap();
        assert_eq!(quotas.len(), 1);
        assert_eq!(quotas[0].error, Some(expired("Kimi Code")));
        assert_eq!(quotas[0].account_key.len(), 16);
        assert_eq!(std::fs::read(&path).unwrap(), data);
    }
}
