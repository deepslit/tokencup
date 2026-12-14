// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::path::{Path, PathBuf};

use reqwest::header::{HeaderValue, ACCEPT, USER_AGENT};
use serde_json::Value;
use tokencup_model::{Harness, ModelResult, QuotaProvider, QuotaSnapshot, QuotaSource};

use crate::net::proxy::QuotaProxy;
use crate::net::{
    authorize, expired, fail, json_response, jwt_claims, proxy, read_json, require_quota, text,
};
use crate::{
    codex_account_id, codex_credits, codex_window, harness_home, now_ms, seconds_to_ms,
    set_codex_plan, snapshot, window, NetworkQuotaProvider, OfficialLogin, QuotaAttempt,
};

const ENDPOINT: &str = "https://chatgpt.com/backend-api/wham/usage";
const AUTH_CLAIMS: &str = "https://api.openai.com/auth";

/// Queries Codex subscription usage with the existing Codex CLI login.
pub struct CodexApi {
    auth: Option<PathBuf>,
}

impl CodexApi {
    /// Use the auth.json file beneath the given Codex home.
    pub fn new(codex_home: impl AsRef<Path>) -> Self {
        Self {
            auth: Some(codex_home.as_ref().join("auth.json")),
        }
    }

    /// Read the active local login without making a quota request.
    pub fn local_login(&self) -> Option<OfficialLogin> {
        let auth = read_json(self.auth.as_deref()?)?;
        let auth = LoginAuth::new(&auth, 0);
        (auth.quota.account_key != "default").then_some(OfficialLogin {
            account_key: auth.quota.account_key,
            plan: auth.quota.plan,
            billing_date: auth.billing_date,
        })
    }
}

impl Default for CodexApi {
    fn default() -> Self {
        Self {
            auth: harness_home("CODEX_HOME", ".codex").map(|home| home.join("auth.json")),
        }
    }
}

impl QuotaProvider for CodexApi {
    fn harness(&self) -> Harness {
        Harness::Codex
    }

    fn is_available(&self) -> bool {
        self.auth.as_deref().is_some_and(Path::is_file)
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

impl NetworkQuotaProvider for CodexApi {
    fn fetch_selected(&self, select: &mut dyn FnMut(&str) -> bool) -> Vec<QuotaAttempt> {
        self.auth
            .as_deref()
            .filter(|path| path.is_file())
            .and_then(|path| fetch_usage(read_json(path), path.parent(), now_ms(), select))
            .into_iter()
            .collect()
    }
}

struct LoginAuth<'a> {
    token: Option<&'a str>,
    account_id: Option<String>,
    quota: QuotaSnapshot,
    api_key: bool,
    expiry_ms: Option<i64>,
    billing_date: Option<chrono::DateTime<chrono::FixedOffset>>,
}

impl<'a> LoginAuth<'a> {
    fn new(auth: &'a Value, now: i64) -> Self {
        let tokens = &auth["tokens"];
        let token = text(&tokens["access_token"]);
        let claims = token.and_then(jwt_claims);
        let id_claims = text(&tokens["id_token"]).and_then(jwt_claims);
        let account_id = codex_account_id(tokens).or_else(|| {
            [&claims, &id_claims]
                .into_iter()
                .find_map(|claims| text(&claims.as_ref()?[AUTH_CLAIMS]["chatgpt_account_id"]))
        });
        let identity = account_id.or_else(|| text(&id_claims.as_ref()?["email"]));
        let mut quota = snapshot(Harness::Codex, QuotaSource::Api, identity, now);
        let api_key = matches!(text(&auth["auth_mode"]), Some("apikey" | "api_key"));
        if !api_key {
            for claims in [&claims, &id_claims].into_iter().flatten() {
                set_codex_plan(&mut quota, &claims[AUTH_CLAIMS]["chatgpt_plan_type"]);
            }
        }
        let billing_date = (!api_key)
            .then(|| text(&id_claims.as_ref()?[AUTH_CLAIMS]["chatgpt_subscription_active_until"]))
            .flatten()
            .and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok());
        Self {
            token,
            account_id: account_id.map(str::to_owned),
            quota,
            api_key,
            expiry_ms: claims
                .as_ref()
                .and_then(|c| c["exp"].as_i64())
                .and_then(seconds_to_ms),
            billing_date,
        }
    }
}

fn fetch_usage(
    auth: Option<Value>,
    config_dir: Option<&Path>,
    now: i64,
    select: &mut dyn FnMut(&str) -> bool,
) -> Option<QuotaAttempt> {
    let LoginAuth {
        token,
        account_id,
        quota,
        api_key,
        expiry_ms,
        ..
    } = LoginAuth::new(auth.as_ref().unwrap_or(&Value::Null), now);
    if !select(&quota.account_key) {
        return None;
    }
    if api_key {
        return Some(fail(quota, "Codex is using an API key login").into());
    }
    let Some(token) = token else {
        return Some(fail(quota, "Codex OAuth credentials are unavailable").into());
    };
    if expiry_ms.is_some_and(|expiry| expiry <= now) {
        return Some(fail(quota, expired("Codex")).into());
    }
    let Some(client) = proxy::settings(Some(Harness::Codex), config_dir, None).client() else {
        return Some(fail(quota, "Could not initialize quota client").into());
    };
    let mut request = client
        .get(ENDPOINT)
        .header(USER_AGENT, "codex-cli")
        .header(ACCEPT, "application/json");
    if let Some(account_id) = account_id {
        let Ok(mut header) = HeaderValue::from_str(&account_id) else {
            return Some(fail(quota, "Invalid Codex account id").into());
        };
        header.set_sensitive(true);
        request = request.header("ChatGPT-Account-Id", header);
    }
    Some(
        match json_response(authorize(request, token, true), "Codex") {
            Ok(body) => parse_usage(&body, quota).into(),
            Err(error) => QuotaAttempt::failed(quota, error),
        },
    )
}

fn parse_usage(body: &Value, mut quota: QuotaSnapshot) -> QuotaSnapshot {
    if let Some(account) = codex_account_id(body) {
        quota.account_key = crate::account_hash(&[account]);
    }
    let limits = &body["rate_limit"];
    for entry in [&limits["primary_window"], &limits["secondary_window"]] {
        let Some(used) = entry["used_percent"].as_f64() else {
            continue;
        };
        let seconds = entry["limit_window_seconds"]
            .as_u64()
            .filter(|&seconds| seconds > 0);
        let minutes = seconds.and_then(|s| u32::try_from(s.div_ceil(60)).ok());
        let (kind, label) = codex_window(minutes);
        let reset = (used > 0.0)
            .then(|| entry["reset_at"].as_i64().and_then(seconds_to_ms))
            .flatten();
        quota
            .windows
            .extend(window(kind, label, used, reset, minutes));
    }
    set_codex_plan(&mut quota, &body["plan_type"]);
    quota.credits_usd = codex_credits(&body["credits"]);
    require_quota(quota)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokencup_model::QuotaWindowKind;

    #[test]
    fn local_login_reads_the_id_claim_for_renewal_without_requesting() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let api = CodexApi::new(dir.path());
        for (until, mode, expected) in [
            (json!("2024-03-31T12:00:00Z"), "chatgpt", true),
            (json!("2024-03-31T12:00:00Z"), "apikey", false),
            (json!("invalid"), "chatgpt", false),
            (Value::Null, "chatgpt", false),
        ] {
            let mut claims = json!({
                AUTH_CLAIMS: {
                    "chatgpt_account_id": "fixture",
                    "chatgpt_plan_type": "prolite",
                    "chatgpt_subscription_active_start": "2024-02-29T12:00:00Z"
                }
            });
            if !until.is_null() {
                claims[AUTH_CLAIMS]["chatgpt_subscription_active_until"] = until;
            }
            let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
            std::fs::write(
                &path,
                json!({
                    "auth_mode": mode, "tokens": {"id_token": format!("fixture.{payload}.")}
                })
                .to_string(),
            )
            .unwrap();
            let login = api.local_login().unwrap();
            assert!(login.account_key == crate::account_hash(&["fixture"]));
            if mode == "chatgpt" {
                assert_eq!(login.plan.as_deref(), Some("prolite"));
            }
            assert_eq!(login.billing_date.is_some(), expected);
            if let Some(date) = login.billing_date {
                assert!(
                    date == chrono::DateTime::parse_from_rfc3339("2024-03-31T12:00:00Z").unwrap()
                );
            }
        }
    }

    fn parse_fixture(raw: &str) -> QuotaSnapshot {
        let body = serde_json::from_str(raw).unwrap();
        parse_usage(&body, snapshot(Harness::Codex, QuotaSource::Api, None, 0))
    }

    #[test]
    fn parses_paired_windows_and_credits() {
        let quota = parse_fixture(include_str!(
            "../../../fixtures/quota/codex-api-paired.json"
        ));
        assert_eq!(quota.windows.len(), 2);
        assert_eq!(quota.windows[0].kind, QuotaWindowKind::FiveHour);
        assert_eq!(quota.windows[0].resets_at_ms, Some(1_893_456_900_000));
        assert_eq!(quota.windows[1].kind, QuotaWindowKind::Weekly);
        assert_eq!(quota.windows[1].used_percent, 67.0);
        assert_eq!(quota.credits_usd, Some(8.75));
        assert_eq!(quota.account_label.as_deref(), Some("Pro 200"));
    }

    #[test]
    fn parses_weekly_primary_and_skips_unused_reset_placeholder() {
        let quota = parse_fixture(include_str!(
            "../../../fixtures/quota/codex-api-weekly.json"
        ));
        assert_eq!(quota.windows.len(), 1);
        assert_eq!(quota.windows[0].kind, QuotaWindowKind::Weekly);
        assert_eq!(quota.windows[0].resets_at_ms, None);
    }

    #[test]
    fn response_account_id_uses_the_same_hash_as_rollout_metadata() {
        let mut body: Value = serde_json::from_str(include_str!(
            "../../../fixtures/quota/codex-api-weekly.json"
        ))
        .unwrap();
        body["chatgpt_account_id"] = Value::String("fixture-account".into());
        let quota = parse_usage(&body, snapshot(Harness::Codex, QuotaSource::Api, None, 0));
        assert_eq!(quota.account_key, crate::account_hash(&["fixture-account"]));
        assert_eq!(quota.vendor.as_deref(), Some("openai"));
    }

    #[test]
    fn expired_login_is_reported_without_requesting_or_writing() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("auth.json");
        let data = include_bytes!("../../../fixtures/quota/codex-api-expired-auth.json");
        std::fs::write(&path, data).unwrap();
        let snapshots = CodexApi::new(home.path()).fetch().unwrap();
        let quota = &snapshots[0];
        assert_eq!(quota.error, Some(expired("Codex")));
        assert_eq!(quota.account_key.len(), 16);
        assert!(quota.windows.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), data);
    }
}
