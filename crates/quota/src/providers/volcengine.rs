// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use reqwest::{Method, Url};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokencup_model::QuotaSnapshot;

use crate::net::{fail, set_plan, text};
use crate::{number, reset_ms, QuotaAttempt};

use super::plans::{add, Period, QuotaHttp};

const HOST: &str = "open.volcengineapi.com";
const CONTENT_TYPE: &str = "application/json; charset=utf-8";
const SIGNED_HEADERS: &str = "host;x-date;x-content-sha256;content-type";

pub(super) fn fetch(
    http: &dyn QuotaHttp,
    url: &Url,
    key: &str,
    mut quota: QuotaSnapshot,
) -> QuotaAttempt {
    let Some((access, secret)) = key
        .split_once(':')
        .filter(|(access, secret)| !access.trim().is_empty() && !secret.trim().is_empty())
    else {
        return fail(
            quota,
            "Volcengine usage needs an account AccessKey ID and Secret",
        )
        .into();
    };
    let region = url
        .host_str()
        .unwrap_or("")
        .split('.')
        .find(|part| part.starts_with("cn-") || part.starts_with("ap-"))
        .unwrap_or("cn-beijing");
    let mut last_error = None;
    for action in ["GetAFPUsage", "GetCodingPlanUsage"] {
        let query = format!("Action={action}&Region={region}&Version=2024-01-01");
        let now = DateTime::<Utc>::from(std::time::SystemTime::now());
        let Some(headers) = sign(access.trim(), secret.trim(), region, &query, now) else {
            return fail(quota, "Invalid Volcengine credentials").into();
        };
        let result =
            http.request_with_retry(Method::POST, &format!("https://{HOST}/?{query}"), headers);
        let body = match result {
            Ok(body) => body,
            Err(error) => {
                if error.retry_after.is_some() || !error.message.starts_with("HTTP ") {
                    return QuotaAttempt::failed(quota, error);
                }
                last_error = Some(error.message);
                continue;
            }
        };
        let error = body["ResponseMetadata"]
            .get("Error")
            .or_else(|| body.get("Error"))
            .filter(|error| !error.is_null());
        if let Some(error) = error {
            let code = text(&error["Code"])
                .unwrap_or_default()
                .to_ascii_lowercase();
            if [
                "auth",
                "signature",
                "denied",
                "forbidden",
                "credential",
                "token",
            ]
            .iter()
            .any(|part| code.contains(part))
            {
                return fail(quota, "Volcengine rejected the account credentials").into();
            }
            last_error = Some("Volcengine returned a quota error".into());
            continue;
        }
        let result = body.get("Result").unwrap_or(&body);
        parse(result, action == "GetAFPUsage", &mut quota);
        if !quota.windows.is_empty() {
            return quota.into();
        }
    }
    fail(
        quota,
        last_error.unwrap_or_else(|| "Volcengine returned no plan usage".into()),
    )
    .into()
}

fn mac(key: &[u8], data: &[u8]) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
    mac.update(data);
    Some(zeroize::Zeroizing::new(
        mac.finalize().into_bytes().to_vec(),
    ))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn sign(
    access: &str,
    secret: &str,
    region: &str,
    query: &str,
    now: DateTime<Utc>,
) -> Option<HeaderMap> {
    let date = now.format("%Y%m%dT%H%M%SZ");
    let day = now.format("%Y%m%d").to_string();
    let digest = hex(&Sha256::digest([]));
    let canonical = format!("POST\n/\n{query}\nhost:{HOST}\nx-date:{date}\nx-content-sha256:{digest}\ncontent-type:{CONTENT_TYPE}\n\n{SIGNED_HEADERS}\n{digest}");
    let scope = format!("{day}/{region}/ark/request");
    let canonical_hash = hex(&Sha256::digest(canonical.as_bytes()));
    let to_sign = format!("HMAC-SHA256\n{date}\n{scope}\n{canonical_hash}");
    let dated = mac(secret.as_bytes(), day.as_bytes())?;
    let regional = mac(&dated, region.as_bytes())?;
    let service = mac(&regional, b"ark")?;
    let signing = mac(&service, b"request")?;
    let signature = mac(&signing, to_sign.as_bytes())?;
    let signature = hex(&signature);
    let authorization = format!("HMAC-SHA256 Credential={access}/{scope}, SignedHeaders={SIGNED_HEADERS}, Signature={signature}");
    let mut auth = HeaderValue::from_str(&authorization).ok()?;
    auth.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, auth);
    headers.insert("host", HeaderValue::from_static(HOST));
    headers.insert("content-type", HeaderValue::from_static(CONTENT_TYPE));
    headers.insert("x-date", HeaderValue::from_str(&date.to_string()).ok()?);
    headers.insert("x-content-sha256", HeaderValue::from_str(&digest).ok()?);
    Some(headers)
}

fn parse(result: &Value, agent: bool, quota: &mut QuotaSnapshot) {
    if agent {
        for (field, period) in [
            ("AFPFiveHour", Period::Short),
            ("AFPWeekly", Period::Week),
            ("AFPMonthly", Period::Month),
        ] {
            let entry = &result[field];
            let total = number(&entry["Quota"]).filter(|n| *n > 0.0);
            add(
                quota,
                period,
                total.map(|total| number(&entry["Used"]).unwrap_or(0.0) / total * 100.0),
                reset_ms(&entry["ResetTime"]),
            );
        }
        set_plan(quota, &result["PlanType"]);
    } else {
        let entries = ["QuotaUsage", "Usages", "Details"]
            .into_iter()
            .find_map(|key| result[key].as_array());
        for entry in entries.into_iter().flatten() {
            let label = ["Level", "Type", "Period", "Label", "Window"]
                .into_iter()
                .find_map(|key| text(&entry[key]));
            let period = match label.unwrap_or_default().to_ascii_lowercase().as_str() {
                "session" | "5h" | "fivehour" | "five_hour" | "rolling_5h" => Period::Short,
                "weekly" | "week" | "7d" => Period::Week,
                "monthly" | "month" => Period::Month,
                _ => continue,
            };
            let used = ["Percent", "UsedPercent", "UsagePercent"]
                .into_iter()
                .find_map(|key| number(&entry[key]));
            let reset =
                reset_ms(&entry["ResetTime"]).or_else(|| reset_ms(&entry["ResetTimestamp"]));
            add(quota, period, used, reset);
        }
        if !quota.windows.is_empty() {
            set_plan(quota, &Value::String("Coding Plan".into()));
        }
    }
}
