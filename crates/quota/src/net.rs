use std::io::Read;
use std::path::Path;
use std::time::{Duration, SystemTime};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use reqwest::blocking::{Client, ClientBuilder, RequestBuilder};
use reqwest::header::{HeaderValue, AUTHORIZATION, RETRY_AFTER};
use reqwest::{redirect, StatusCode};
use serde_json::Value;
use tokencup_model::QuotaSnapshot;

pub(crate) mod dotenv;
pub(crate) mod process;
pub(crate) mod proxy;

const RESPONSE_BYTES: u64 = 1024 * 1024;
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);

#[derive(Debug)]
pub struct HttpError {
    pub message: String,
    pub retry_after: Option<Duration>,
}

impl From<String> for HttpError {
    fn from(message: String) -> Self {
        Self {
            message,
            retry_after: None,
        }
    }
}

impl From<&str> for HttpError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

fn retry_after(value: &HeaderValue, now: SystemTime) -> Option<Duration> {
    use chrono::{DateTime, NaiveDateTime, Utc};

    let value = value.to_str().ok()?.trim();
    let delay = if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        Duration::from_secs(value.parse().unwrap_or(u64::MAX))
    } else {
        let now = DateTime::<Utc>::from(now);
        let date = [
            "%a, %d %b %Y %T GMT",
            "%A, %d-%b-%y %T GMT",
            "%a %b %e %T %Y",
        ]
        .into_iter()
        .find_map(|format| NaiveDateTime::parse_from_str(value, format).ok())?;
        (date.and_utc() - now).to_std().unwrap_or_default()
    };
    Some(delay.min(MAX_RETRY_AFTER))
}

pub(crate) use tokencup_net::run_command;

pub(crate) fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub(crate) fn read_jsonc(path: &Path) -> Option<Value> {
    let raw = zeroize::Zeroizing::new(std::fs::read_to_string(path).ok()?);
    let clean = zeroize::Zeroizing::new(mask_json_comments(raw.trim_start_matches('\u{feff}'))?);
    serde_json::from_str(&clean).ok()
}

/// Mask comments at their original byte offsets so settings edits can splice the source text.
pub(crate) fn mask_json_comments(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut clean = bytes.to_vec();
    let mut quoted = false;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index..] {
            [b'\\', _, ..] if quoted => index += 2,
            [b'"', ..] => {
                quoted = !quoted;
                index += 1;
            }
            [b'/', second @ (b'/' | b'*'), ..] if !quoted => {
                let tail = &input[index + 2..];
                let end = if second == b'/' {
                    tail.find(['\r', '\n']).unwrap_or(tail.len())
                } else {
                    tail.find("*/")? + 2
                } + index
                    + 2;
                for byte in &mut clean[index..end] {
                    if !matches!(*byte, b'\r' | b'\n') {
                        *byte = b' ';
                    }
                }
                index = end;
            }
            _ => index += 1,
        }
    }
    String::from_utf8(clean).ok()
}

pub(crate) fn client_builder() -> ClientBuilder {
    Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(redirect::Policy::none())
}

pub(crate) fn authorize(
    request: RequestBuilder,
    token: &str,
    bearer: bool,
) -> Option<RequestBuilder> {
    Some(request.header(AUTHORIZATION, authorization(token, bearer)?))
}

pub(crate) fn authorization(token: &str, bearer: bool) -> Option<HeaderValue> {
    let mut header = if bearer {
        HeaderValue::from_str(&format!("Bearer {token}")).ok()?
    } else {
        HeaderValue::from_str(token).ok()?
    };
    header.set_sensitive(true);
    Some(header)
}

pub(crate) fn jwt_claims(token: &str) -> Option<Value> {
    let (_, rest) = token.split_once('.')?;
    let (payload, _) = rest.split_once('.')?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

pub(crate) fn account_identity(value: &Value) -> Option<&str> {
    [
        "account_id",
        "accountId",
        "accountUuid",
        "user_id",
        "email",
        "emailAddress",
    ]
    .into_iter()
    .find_map(|key| text(&value[key]))
}

pub(crate) fn metadata(value: &Value) -> Option<&str> {
    let value = text(value)?;
    let lower = value.to_ascii_lowercase();
    (value.len() <= 48
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-'))
        && !["sk-", "eyj", "bearer ", "token "]
            .iter()
            .any(|prefix| lower.starts_with(prefix)))
    .then_some(value)
}

pub(crate) fn set_plan(quota: &mut QuotaSnapshot, value: &Value) {
    if let Some(plan) = metadata(value) {
        quota.plan = Some(plan.to_owned());
        quota.account_label = Some(plan.to_owned());
    }
}

pub(crate) fn expired(harness_name: &str) -> String {
    format!("login expired — open {harness_name} to refresh")
}

pub(crate) fn fail(mut quota: QuotaSnapshot, message: impl Into<String>) -> QuotaSnapshot {
    quota.error = Some(message.into());
    quota
}

pub(crate) fn require_quota(quota: QuotaSnapshot) -> QuotaSnapshot {
    if quota.windows.is_empty() && quota.credits_usd.is_none() && quota.error.is_none() {
        return fail(quota, "Quota response returned no windows");
    }
    quota
}

pub(crate) fn auth_error(body: &Value) -> bool {
    if [body["code"].as_i64(), body["error"]["code"].as_i64()]
        .into_iter()
        .flatten()
        .any(|code| code == 401)
    {
        return true;
    }
    [
        &body["status"],
        &body["type"],
        &body["code"],
        &body["error"],
        &body["error"]["type"],
        &body["error"]["code"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .any(|code| {
        matches!(
            code.to_ascii_lowercase().as_str(),
            "401"
                | "unauthorized"
                | "unauthenticated"
                | "invalid_api_key"
                | "invalid_token"
                | "token_expired"
                | "expired_token"
                | "login_required"
                | "not_logged_in"
                | "authentication_error"
        )
    })
}

pub(crate) fn json_response(
    request: Option<RequestBuilder>,
    harness_name: &str,
) -> Result<Value, HttpError> {
    let (client, request) = request.ok_or("Invalid quota credentials")?.build_split();
    let request = request.map_err(|_| "Invalid quota request")?;
    let unreachable = format!(
        "could not reach {}",
        request.url().host_str().unwrap_or("quota endpoint")
    );
    let response = client.execute(request).map_err(|error| {
        if error.is_timeout() || error.is_connect() {
            HttpError::from(unreachable.clone())
        } else {
            "Quota request failed".into()
        }
    })?;
    let status = response.status();
    if !status.is_success() {
        let message = match status {
            StatusCode::UNAUTHORIZED => expired(harness_name),
            StatusCode::FORBIDDEN => {
                "request refused (HTTP 403): usually region or network setup".into()
            }
            StatusCode::TOO_MANY_REQUESTS => "rate limited, try later".into(),
            _ => format!("HTTP {}", status.as_u16()),
        };
        return Err(HttpError {
            message,
            retry_after: response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|value| retry_after(value, SystemTime::now())),
        });
    }
    let mut bytes = Vec::new();
    response
        .take(RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::TimedOut
                || error
                    .get_ref()
                    .and_then(|source| source.downcast_ref::<reqwest::Error>())
                    .is_some_and(reqwest::Error::is_timeout)
            {
                unreachable
            } else {
                "Could not read quota response".into()
            }
        })?;
    if bytes.len() as u64 > RESPONSE_BYTES {
        return Err("Quota response is too large".into());
    }
    let body = serde_json::from_slice(&bytes).map_err(|_| "Invalid quota response")?;
    if auth_error(&body) {
        return Err(expired(harness_name).into());
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    fn response_for(status: &str, body: &str, timeout: bool) -> Result<Value, String> {
        response_with_headers(status, "", body, timeout).map_err(|error| error.message)
    }

    fn response_with_headers(
        status: &str,
        headers: &str,
        body: &str,
        timeout: bool,
    ) -> Result<Value, HttpError> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/usage", listener.local_addr().unwrap());
        let response = format!(
            "HTTP/1.1 {status}\r\nLocation: {url}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
            body.len()
        );
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            let mut authenticated = false;
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                authenticated |= line.trim_end() == "authorization: Bearer synthetic";
            }
            assert!(authenticated);
            if timeout {
                // Send the headers and hold the body open past the request deadline.
                let (headers, _) = response.split_once("\r\n\r\n").unwrap();
                write!(stream, "{headers}\r\n\r\n").unwrap();
                std::thread::sleep(Duration::from_millis(300));
            } else {
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        let request = client_builder()
            .timeout(Duration::from_millis(if timeout { 100 } else { 5_000 }))
            .no_proxy()
            .build()
            .unwrap()
            .get(url);
        let result = json_response(authorize(request, "synthetic", true), "fixture");
        server.join().unwrap();
        result
    }

    #[test]
    fn http_and_json_auth_errors_produce_the_same_safe_message() {
        let body = include_str!("../../../fixtures/quota/http-expired.json");
        for status in ["401 Unauthorized", "200 OK"] {
            assert_eq!(
                response_for(status, body, false).unwrap_err(),
                expired("fixture")
            );
        }
    }

    #[test]
    fn forbidden_and_rate_limit_responses_keep_their_status() {
        let body = include_str!("../../../fixtures/quota/http-expired.json");
        assert_eq!(
            response_for("403 Forbidden", body, false).unwrap_err(),
            "request refused (HTTP 403): usually region or network setup"
        );
        assert_eq!(
            response_for("429 Too Many Requests", body, false).unwrap_err(),
            "rate limited, try later"
        );
    }

    #[test]
    fn http_rate_limit_and_unavailable_responses_preserve_retry_after() {
        for status in ["429 Too Many Requests", "503 Service Unavailable"] {
            let error =
                response_with_headers(status, "Retry-After: 120\r\n", "{}", false).unwrap_err();
            assert_eq!(error.retry_after, Some(Duration::from_secs(120)));
        }
    }

    #[test]
    fn retry_after_accepts_dates_and_delta_seconds_and_caps_the_delay() {
        let now = SystemTime::UNIX_EPOCH;
        for (value, seconds) in [
            ("120", 120),
            ("Thu, 01 Jan 1970 00:02:00 GMT", 120),
            ("Thursday, 01-Jan-70 00:02:00 GMT", 120),
            ("Thu Jan  1 00:02:00 1970", 120),
            ("Wed, 31 Dec 1969 23:59:59 GMT", 0),
            ("7200", 3600),
            ("99999999999999999999999", 3600),
        ] {
            let header = HeaderValue::from_str(value).unwrap();
            assert_eq!(
                retry_after(&header, now),
                Some(Duration::from_secs(seconds))
            );
        }
        for invalid in ["", "-1", "1.5", "garbage"] {
            assert_eq!(
                retry_after(&HeaderValue::from_str(invalid).unwrap(), now),
                None
            );
        }
    }

    #[test]
    fn unreachable_errors_contain_only_the_destination_host() {
        assert_eq!(
            response_for("200 OK", "{}", true).unwrap_err(),
            "could not reach 127.0.0.1"
        );
        let request = client_builder()
            .no_proxy()
            .build()
            .unwrap()
            .get("http://127.0.0.1:0/usage?private=fixture");
        assert_eq!(
            json_response(Some(request), "fixture").unwrap_err().message,
            "could not reach 127.0.0.1"
        );
    }

    #[test]
    fn ignores_raw_http_error_bodies_and_never_follows_redirects() {
        let body = include_str!("../../../fixtures/quota/http-error.json");
        assert_eq!(
            response_for("500 Server Error", body, false).unwrap_err(),
            "HTTP 500"
        );
        assert_eq!(
            response_for("302 Found", body, false).unwrap_err(),
            "HTTP 302"
        );
        assert_eq!(
            response_for("200 OK", "bad fixture JSON", false).unwrap_err(),
            "Invalid quota response"
        );
    }
}
