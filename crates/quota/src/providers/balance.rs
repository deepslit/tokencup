// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use reqwest::Url;
use serde_json::Value;
use tokencup_model::QuotaSnapshot;

use crate::net::{fail, require_quota};
use crate::number;

use super::plans::Kind;

pub(super) fn detect(host: &str) -> Option<Kind> {
    Some(match host {
        "api.deepseek.com" => Kind::Deepseek,
        "api.stepfun.ai" | "api.stepfun.com" => Kind::StepFun,
        "api.siliconflow.cn" | "api.siliconflow.com" => Kind::SiliconFlow,
        "openrouter.ai" => Kind::OpenRouter,
        "api.novita.ai" => Kind::Novita,
        "api.xiaomimimo.com" => Kind::Mimo,
        _ => return None,
    })
}

pub(super) fn request(kind: Kind, base_url: &Url) -> Option<&'static str> {
    Some(match kind {
        Kind::Deepseek => "https://api.deepseek.com/user/balance",
        Kind::StepFun => "https://api.stepfun.com/v1/accounts",
        Kind::SiliconFlow if international_siliconflow(base_url) => {
            "https://api.siliconflow.com/v1/user/info"
        }
        Kind::SiliconFlow => "https://api.siliconflow.cn/v1/user/info",
        Kind::OpenRouter => "https://openrouter.ai/api/v1/credits",
        Kind::Novita => "https://api.novita.ai/v3/user/balance",
        Kind::Mimo => "https://api.xiaomimimo.com/v1/platform/balance",
        _ => return None,
    })
}

fn international_siliconflow(url: &Url) -> bool {
    url.host_str()
        .is_some_and(|host| host.trim_end_matches('.') == "api.siliconflow.com")
}

pub(super) fn parse(
    kind: Kind,
    url: &Url,
    body: &Value,
    mut quota: QuotaSnapshot,
) -> QuotaSnapshot {
    if body["success"].as_bool() == Some(false) || !body["error"].is_null() {
        return fail(quota, "Provider returned a balance error");
    }
    let data = &body["data"];
    let (usd, other_currency) = match kind {
        Kind::Deepseek | Kind::Mimo => {
            let mut usd = None;
            let mut other = false;
            let mut other_nonzero = false;
            for entry in body["balance_infos"].as_array().into_iter().flatten() {
                let amount = if kind == Kind::Mimo {
                    number(&entry["total_available"])
                        .map(|total| total - number(&entry["frozen_balance"]).unwrap_or(0.0))
                } else {
                    number(&entry["total_balance"])
                };
                if let Some(amount) = amount {
                    if entry["currency"] == "USD" {
                        usd = Some(usd.unwrap_or(0.0) + amount);
                    } else {
                        other = true;
                        other_nonzero |= amount != 0.0;
                    }
                }
            }
            (usd, other && (usd.is_none() || other_nonzero))
        }
        Kind::StepFun => (None, number(&body["balance"]).is_some()),
        Kind::SiliconFlow if !international_siliconflow(url) => {
            (None, number(&data["totalBalance"]).is_some())
        }
        Kind::SiliconFlow => (number(&data["totalBalance"]), false),
        Kind::OpenRouter => (
            number(&data["total_credits"])
                .zip(number(&data["total_usage"]))
                .map(|(credits, used)| credits - used),
            false,
        ),
        Kind::Novita => (
            number(&body["availableBalance"]).map(|n| n / 10_000.0),
            false,
        ),
        _ => (None, false),
    };
    quota.credits_usd = usd.filter(|n| n.is_finite());
    if other_currency && quota.credits_usd.is_none_or(|amount| amount == 0.0) {
        quota.error = Some("Provider reports a balance in a currency other than USD".into());
    }
    require_quota(quota)
}
