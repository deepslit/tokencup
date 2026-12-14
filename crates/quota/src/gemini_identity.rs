use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::de::{value::MapAccessDeserializer, DeserializeOwned, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use zeroize::Zeroizing;

use crate::account_hash;

pub(crate) fn paths(home: &Path) -> [PathBuf; 2] {
    [
        home.join("google_accounts.json"),
        home.join("oauth_creds.json"),
    ]
}

/// Google CLI account caches. An explicit active-account record takes precedence
/// over credentials that may still belong to the preceding login.
pub(crate) fn account_key(home: &Path) -> io::Result<Option<String>> {
    let [accounts_path, credentials_path] = paths(home);
    let accounts: Accounts = read(&accounts_path)?.unwrap_or_default();
    let active_email = match &accounts.active {
        ActiveAccount::Missing => None,
        ActiveAccount::LoggedOut => return Ok(None),
        ActiveAccount::Email(email) => Some(nonempty(email).ok_or(ErrorKind::InvalidData)?),
        ActiveAccount::Record(record) => {
            if let Some(id) = record.id() {
                return Ok(Some(account_hash(&[id])));
            }
            Some(record.email().ok_or(ErrorKind::InvalidData)?)
        }
    };

    // Some credentials omit the ID token. The account cache can still identify
    // the login by email. Match the claim to the active record before using it.
    let credentials: Option<Identity> = read(&credentials_path)?;
    let claims = credentials
        .as_ref()
        .and_then(|record| {
            optional_text(&record.id_token).or_else(|| optional_text(&record.camel_case_id_token))
        })
        .and_then(identity_claims);
    let oauth = claims.as_ref().or(credentials.as_ref());
    let identity = oauth
        .filter(|oauth| {
            active_email.is_none_or(|active| {
                oauth
                    .email()
                    .is_some_and(|email| email.eq_ignore_ascii_case(active))
            })
        })
        .and_then(|oauth| oauth.id().or_else(|| oauth.email()))
        .or(active_email);
    Ok(identity.map(|id| account_hash(&[id])))
}

#[derive(Default, Deserialize)]
struct Accounts {
    #[serde(default)]
    active: ActiveAccount,
}

#[derive(Default)]
enum ActiveAccount {
    #[default]
    Missing,
    LoggedOut,
    Email(String),
    Record(Identity),
}

impl<'de> Deserialize<'de> for ActiveAccount {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ActiveVisitor;

        impl<'de> Visitor<'de> for ActiveVisitor {
            type Value = ActiveAccount;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an account identity, email, or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(ActiveAccount::LoggedOut)
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(ActiveAccount::Email(value.to_owned()))
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                Identity::deserialize(MapAccessDeserializer::new(map)).map(ActiveAccount::Record)
            }
        }

        deserializer.deserialize_any(ActiveVisitor)
    }
}

/// Serde skips every field outside this identity projection, including OAuth credentials.
#[derive(Deserialize)]
pub(super) struct Identity {
    sub: Option<String>,
    account_id: Option<String>,
    #[serde(rename = "accountId")]
    camel_case_account_id: Option<String>,
    user_id: Option<String>,
    email: Option<String>,
    id_token: Option<String>,
    #[serde(rename = "idToken")]
    camel_case_id_token: Option<String>,
}

impl Identity {
    pub(super) fn subject(&self) -> Option<&str> {
        optional_text(&self.sub)
    }

    fn id(&self) -> Option<&str> {
        self.subject().or_else(|| {
            [&self.account_id, &self.camel_case_account_id, &self.user_id]
                .into_iter()
                .find_map(optional_text)
        })
    }

    pub(super) fn email(&self) -> Option<&str> {
        optional_text(&self.email)
    }
}

pub(super) fn identity_claims(id_token: &str) -> Option<Identity> {
    let (_, rest) = id_token.split_once('.')?;
    let (payload, _) = rest.split_once('.')?;
    let decoded = Zeroizing::new(URL_SAFE_NO_PAD.decode(payload).ok()?);
    serde_json::from_slice(&decoded).ok()
}

fn nonempty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn optional_text(value: &Option<String>) -> Option<&str> {
    value.as_deref().and_then(nonempty)
}

fn read<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let raw = match std::fs::read(path) {
        Ok(raw) => Zeroizing::new(raw),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw))
        .map_err(|_| ErrorKind::InvalidData.into())
}

#[cfg(test)]
mod tests {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    use super::*;

    #[test]
    fn prefers_a_matching_google_subject_and_ignores_stale_credentials_at_logout() {
        let dir = tempfile::tempdir().unwrap();
        let [accounts, credentials] = paths(dir.path());
        let payload = URL_SAFE_NO_PAD
            .encode(br#"{"sub":"fixture-subject","email":"fixture-a@example.test"}"#);
        std::fs::write(
            credentials,
            format!(r#"{{"id_token":"fixture.{payload}.unused","access_token":"fixture-token"}}"#),
        )
        .unwrap();
        let key = || account_key(dir.path()).unwrap();
        let subject = account_hash(&["fixture-subject"]);
        assert!(key().as_deref() == Some(subject.as_str()));
        std::fs::write(&accounts, r#"{"active":"fixture-a@example.test"}"#).unwrap();
        assert!(key().as_deref() == Some(subject.as_str()));
        std::fs::write(&accounts, r#"{"active":"fixture-b@example.test"}"#).unwrap();
        assert!(key() == Some(account_hash(&["fixture-b@example.test"])));
        std::fs::write(&accounts, r#"{"active":null}"#).unwrap();
        assert!(key().is_none());
    }
}
