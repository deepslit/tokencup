// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use reqwest::{Method, Url};
use serde_json::Value;
use tokencup_model::{Harness, QuotaSnapshot, QuotaWindowKind};

use crate::coding_plan::{parse_kimi, parse_zhipu};
use crate::net::proxy::QuotaProxy;
use crate::net::{fail, json_response, proxy::ProxySettings, require_quota, set_plan, text};
use crate::{number, reset_ms, window, HttpError, QuotaAttempt};

use super::{balance, volcengine};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Kimi,
    ZhipuCn,
    ZhipuEn,
    MinimaxCn,
    MinimaxEn,
    MimoTokenPlan,
    Volcengine,
    OpencodeGo,
    OllamaCloud,
    Zenmux,
    Commandcode,
    Deepseek,
    StepFun,
    SiliconFlow,
    OpenRouter,
    Novita,
    Mimo,
}

impl Kind {
    pub(super) fn detect(url: &Url) -> Option<Self> {
        if url.scheme() != "https" {
            return None;
        }
        let host = url.host_str()?.trim_end_matches('.');
        let path = url.path().to_ascii_lowercase();
        let under = |prefix: &str| {
            path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        };
        let domain = |suffix: &str| {
            host == suffix
                || host
                    .strip_suffix(suffix)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        };
        Some(match host {
            "api.kimi.com" | "api.kimi.ai" if under("/coding") => Self::Kimi,
            _ if domain("bigmodel.cn") => Self::ZhipuCn,
            "api.z.ai" => Self::ZhipuEn,
            "api.minimaxi.com" | "api.minimax.cn" => Self::MinimaxCn,
            "api.minimax.io" => Self::MinimaxEn,
            "token-plan-cn.xiaomimimo.com" => Self::MimoTokenPlan,
            _ if domain("volces.com") && (under("/api/plan") || under("/api/coding")) => {
                Self::Volcengine
            }
            "opencode.ai" if under("/zen/go") || under("/inference/go") => Self::OpencodeGo,
            "ollama.com" => Self::OllamaCloud,
            _ if domain("zenmux.ai") => Self::Zenmux,
            "api.commandcode.ai" if under("/provider") => Self::Commandcode,
            _ => balance::detect(host)?,
        })
    }

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Kimi => "kimi",
            Self::ZhipuCn => "zhipu_cn",
            Self::ZhipuEn => "zhipu_en",
            Self::MinimaxCn => "minimax_cn",
            Self::MinimaxEn => "minimax_en",
            Self::MimoTokenPlan => "mimo_token_plan",
            Self::Volcengine => "volcengine",
            Self::OpencodeGo => "opencode_go",
            Self::OllamaCloud => "ollama_cloud",
            Self::Zenmux => "zenmux",
            Self::Commandcode => "commandcode",
            Self::Deepseek => "deepseek",
            Self::StepFun => "stepfun",
            Self::SiliconFlow => "siliconflow",
            Self::OpenRouter => "openrouter",
            Self::Novita => "novita",
            Self::Mimo => "mimo",
        }
    }

    pub(super) fn vendor(self) -> &'static str {
        match self {
            Self::ZhipuCn | Self::ZhipuEn => "zhipu",
            Self::MinimaxCn | Self::MinimaxEn => "minimax",
            Self::MimoTokenPlan | Self::Mimo => "mimo",
            Self::OpencodeGo => "opencode",
            Self::OllamaCloud => "ollama",
            _ => self.id(),
        }
    }

    /// Reachable from mainland China without extra network setup: polled automatically by default
    /// (docs/design/PROVIDERS.md, "Network rule"). Others wait for the user's Sync.
    pub(super) fn domestic(self) -> bool {
        matches!(
            self,
            Self::Kimi
                | Self::ZhipuCn
                | Self::MinimaxCn
                | Self::MimoTokenPlan
                | Self::Mimo
                | Self::Volcengine
                | Self::Deepseek
                | Self::StepFun
                | Self::SiliconFlow
        )
    }

    pub(super) fn manual_harness(self) -> Harness {
        match self {
            Self::Kimi => Harness::Kimi,
            Self::OpencodeGo => Harness::Opencode,
            Self::MinimaxCn | Self::MinimaxEn => Harness::Mcode,
            Self::Deepseek => Harness::Dsh,
            _ => Harness::Unknown,
        }
    }

    pub(super) fn fetch(
        self,
        http: &dyn QuotaHttp,
        url: &Url,
        key: &str,
        quota: QuotaSnapshot,
    ) -> QuotaAttempt {
        if self == Self::Volcengine {
            return volcengine::fetch(http, url, key, quota);
        }
        if self == Self::Commandcode {
            return commandcode(http, key, quota);
        }
        if let Some(request) = balance::request(self, url) {
            return match get(http, request, key, true) {
                Ok(body) => balance::parse(self, url, &body, quota).into(),
                Err(error) => QuotaAttempt::failed(quota, error),
            };
        }
        let endpoint = match self {
            Self::Kimi
                if url
                    .host_str()
                    .is_some_and(|host| host.trim_end_matches('.') == "api.kimi.ai") =>
            {
                "https://api.kimi.ai/coding/v1/usages"
            }
            Self::Kimi => "https://api.kimi.com/coding/v1/usages",
            Self::ZhipuCn => "https://open.bigmodel.cn/api/monitor/usage/quota/limit",
            Self::ZhipuEn => "https://api.z.ai/api/monitor/usage/quota/limit",
            Self::MinimaxCn => "https://api.minimaxi.com/v1/api/openplatform/coding_plan/remains",
            Self::MinimaxEn => "https://api.minimax.io/v1/api/openplatform/coding_plan/remains",
            Self::MimoTokenPlan => "https://token-plan-cn.xiaomimimo.com/v1/platform/token_plan",
            Self::OpencodeGo => "https://opencode.ai/zen/go/v1/usage",
            Self::OllamaCloud => "https://ollama.com/api/balance",
            Self::Zenmux => url.as_str(),
            _ => return fail(quota, "Quota endpoint unavailable").into(),
        };
        match get(
            http,
            endpoint,
            key,
            !matches!(self, Self::ZhipuCn | Self::ZhipuEn),
        ) {
            Ok(body) => self.parse(&body, quota).into(),
            Err(error) => QuotaAttempt::failed(quota, error),
        }
    }

    fn parse(self, body: &Value, mut quota: QuotaSnapshot) -> QuotaSnapshot {
        match self {
            Self::Kimi => return parse_kimi(body, quota),
            Self::ZhipuCn | Self::ZhipuEn => return parse_zhipu(body, quota),
            _ => {}
        }
        if body["success"].as_bool() == Some(false) || !body["error"].is_null() {
            return fail(quota, "Provider returned a quota error");
        }
        set_plan(&mut quota, &body["plan_name"]);
        match self {
            Self::MinimaxCn | Self::MinimaxEn => minimax(body, &mut quota),
            Self::MimoTokenPlan => mimo(body, &mut quota),
            Self::OpencodeGo => {
                for (field, period) in [
                    ("rolling", Period::Short),
                    ("weekly", Period::Week),
                    ("monthly", Period::Month),
                ] {
                    let entry = &body["usage"][field];
                    let used = number(&entry["percent"]);
                    let reset = used
                        .filter(|n| *n > 0.0)
                        .and_then(|_| reset_ms(&entry["resetsAt"]));
                    add(
                        &mut quota,
                        if matches!(period, Period::Short) {
                            Period::ThreeHours
                        } else {
                            period
                        },
                        used,
                        reset,
                    );
                }
            }
            Self::OllamaCloud => ollama(body, &mut quota),
            Self::Zenmux => {
                set_plan(&mut quota, &body["data"]["plan"]["tier"]);
                for (field, period) in [
                    ("quota_5_hour", Period::Short),
                    ("quota_7_day", Period::Week),
                ] {
                    let entry = &body["data"][field];
                    add(
                        &mut quota,
                        period,
                        number(&entry["usage_percentage"]),
                        reset_ms(&entry["resets_at"]),
                    );
                }
            }
            _ => {}
        }
        require_quota(quota)
    }
}

/// The caller supplies a validated quota endpoint and sensitive authorization headers.
pub trait QuotaHttp: Send + Sync {
    fn request(&self, method: Method, endpoint: &str, headers: HeaderMap) -> Result<Value, String>;

    fn request_with_retry(
        &self,
        method: Method,
        endpoint: &str,
        headers: HeaderMap,
    ) -> Result<Value, HttpError> {
        self.request(method, endpoint, headers)
            .map_err(HttpError::from)
    }
}

pub struct QuotaClient(Option<Client>);

impl QuotaClient {
    pub(super) fn new(settings: ProxySettings) -> Self {
        Self(settings.client())
    }
}

impl Default for QuotaClient {
    fn default() -> Self {
        Self::new(ProxySettings::default())
    }
}

impl QuotaHttp for QuotaClient {
    fn request(&self, method: Method, endpoint: &str, headers: HeaderMap) -> Result<Value, String> {
        self.request_with_retry(method, endpoint, headers)
            .map_err(|error| error.message)
    }

    fn request_with_retry(
        &self,
        method: Method,
        endpoint: &str,
        headers: HeaderMap,
    ) -> Result<Value, HttpError> {
        let client = self.0.as_ref().ok_or("Could not initialize quota client")?;
        json_response(
            Some(client.request(method, endpoint).headers(headers)),
            "the provider",
        )
    }
}

fn get(http: &dyn QuotaHttp, endpoint: &str, key: &str, bearer: bool) -> Result<Value, HttpError> {
    let mut headers = HeaderMap::new();
    crate::net::authorization(key, bearer)
        .map(|header| headers.insert(AUTHORIZATION, header))
        .ok_or("Invalid quota credentials")?;
    headers.insert("accept", HeaderValue::from_static("application/json"));
    if !bearer {
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        headers.insert("accept-language", HeaderValue::from_static("en-US,en"));
    }
    http.request_with_retry(Method::GET, endpoint, headers)
}

#[derive(Clone, Copy)]
pub(super) enum Period {
    Short,
    Week,
    Month,
    Credits,
    ThreeHours,
}

pub(super) fn add(
    quota: &mut QuotaSnapshot,
    period: Period,
    used: Option<f64>,
    reset: Option<i64>,
) {
    let (kind, label, minutes) = match period {
        Period::Short => (QuotaWindowKind::FiveHour, "5h", Some(300)),
        Period::Week => (QuotaWindowKind::Weekly, "Weekly", Some(10080)),
        Period::Month => (QuotaWindowKind::Monthly, "Monthly", None),
        Period::Credits => (QuotaWindowKind::Other, "Credits", None),
        Period::ThreeHours => (QuotaWindowKind::Other, "3h", Some(180)),
    };
    quota
        .windows
        .extend(used.and_then(|used| window(kind, label, used, reset, minutes)));
}

fn minimax(body: &Value, quota: &mut QuotaSnapshot) {
    if !body["base_resp"].is_null() && body["base_resp"]["status_code"].as_i64() != Some(0) {
        quota.error = Some("MiniMax returned a quota error".into());
        return;
    }
    let Some(entry) = body["model_remains"].as_array().and_then(|entries| {
        entries
            .iter()
            .find(|entry| entry["model_name"] == "general")
    }) else {
        return;
    };
    add(
        quota,
        Period::Short,
        number(&entry["current_interval_remaining_percent"]).map(|n| 100.0 - n),
        reset_ms(&entry["end_time"]),
    );
    if matches!(entry["current_weekly_status"].as_i64(), Some(1 | 2)) {
        add(
            quota,
            Period::Week,
            number(&entry["current_weekly_remaining_percent"]).map(|n| 100.0 - n),
            reset_ms(&entry["weekly_end_time"]),
        );
    }
}

fn mimo(body: &Value, quota: &mut QuotaSnapshot) {
    let entry = &body["quota"];
    let Some(total) = number(&entry["total_credits"]).filter(|total| *total > 0.0) else {
        return;
    };
    let used = number(&entry["used_credits"])
        .or_else(|| number(&entry["remaining_credits"]).map(|remaining| total - remaining));
    let end = &body["period"]["end_at"];
    let reset = reset_ms(end).or_else(|| {
        chrono::NaiveDateTime::parse_from_str(end.as_str()?.trim(), "%Y-%m-%d %H:%M:%S")
            .ok()
            .map(|time| time.and_utc().timestamp_millis())
    });
    add(
        quota,
        Period::Credits,
        used.map(|used| used / total * 100.0),
        reset,
    );
}

fn ollama(body: &Value, quota: &mut QuotaSnapshot) {
    let included = &body["included"];
    if let Some((balance, allowance)) = number(&included["balance_usd"])
        .zip(number(&included["allowance_usd"]).filter(|n| *n > 0.0))
    {
        add(
            quota,
            Period::Month,
            Some((1.0 - balance / allowance) * 100.0),
            reset_ms(&included["period"]["until"]),
        );
        quota.credits_usd = Some(balance);
        return;
    }
    for (field, period) in [("session", Period::Short), ("weekly", Period::Week)] {
        let entry = &included[field];
        add(
            quota,
            period,
            number(&entry["remaining_percent"]).map(|n| 100.0 - n),
            reset_ms(&entry["resets_at"]),
        );
    }
}

fn commandcode(http: &dyn QuotaHttp, key: &str, quota: QuotaSnapshot) -> QuotaAttempt {
    let request = |path: &str, query: &[(&str, &str)]| {
        let url =
            Url::parse_with_params(&format!("https://api.commandcode.ai/alpha/{path}"), query)
                .map_err(|_| "Invalid quota endpoint")?;
        get(http, url.as_str(), key, true)
    };
    let result = (|| {
        let account = request("whoami", &[("limits", "1")])?;
        let mut query = Vec::new();
        if let Some(org) = text(&account["org"]["id"]) {
            query.push(("orgId", org));
        }
        let credits = request("billing/credits", &query)?;
        let subscription = request("billing/subscriptions", &query)?;
        if let Some(since) = text(&subscription["data"]["currentPeriodStart"]) {
            query.push(("since", since));
        }
        let summary = request("usage/summary", &query)?;
        Ok::<_, HttpError>(parse_commandcode(
            &credits,
            &subscription,
            &summary,
            quota.clone(),
        ))
    })();
    match result {
        Ok(snapshot) => snapshot.into(),
        Err(error) => QuotaAttempt::failed(quota, error),
    }
}

fn parse_commandcode(
    credits: &Value,
    subscription: &Value,
    summary: &Value,
    mut quota: QuotaSnapshot,
) -> QuotaSnapshot {
    let root = &credits["credits"];
    let sub = &subscription["data"];
    let plan = sub
        .get("planId")
        .or_else(|| root.get("planId"))
        .unwrap_or(&Value::Null);
    set_plan(&mut quota, plan);
    let remaining = ["monthlyCredits", "purchasedCredits", "freeCredits"]
        .into_iter()
        .filter_map(|field| number(&root[field]).map(|n| n.max(0.0)))
        .reduce(|a, b| a + b);
    if let Some((remaining, spent)) = remaining.zip(number(&summary["totalCost"])) {
        let spent = spent.max(0.0);
        let pool = spent + remaining;
        quota.credits_usd = Some(remaining).filter(|n| n.is_finite());
        add(
            &mut quota,
            Period::Month,
            Some(if pool > 0.0 {
                spent / pool * 100.0
            } else {
                0.0
            }),
            reset_ms(&sub["currentPeriodEnd"]),
        );
    }
    let limits = credits
        .get("windowLimits")
        .or_else(|| root.get("windowLimits"))
        .unwrap_or(&Value::Null);
    if limits["limited"].as_bool() == Some(true) {
        for (field, period) in [("fiveHour", Period::Short), ("weekly", Period::Week)] {
            let entry = &limits[field];
            let used = number(&entry["used"])
                .zip(number(&entry["cap"]).filter(|n| *n > 0.0))
                .map(|(used, cap)| used / cap * 100.0);
            add(&mut quota, period, used, reset_ms(&entry["resetAt"]));
        }
    }
    require_quota(quota)
}
