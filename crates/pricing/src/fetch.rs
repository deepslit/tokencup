use serde::{Deserialize, Serialize};
use tokencup_model::{PriceError, PriceTableSource};

use crate::PriceTable;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PriceSnapshot {
    pub rows: PriceTable,
    pub fetched_ms: i64,
    pub source: PriceTableSource,
}

impl PriceSnapshot {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.fetched_ms > 0 && !self.rows.0.is_empty(),
            "invalid snapshot"
        );
        anyhow::ensure!(
            matches!(
                self.source,
                PriceTableSource::ModelsDev | PriceTableSource::Litellm
            ),
            "invalid snapshot origin"
        );
        self.rows.validate()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogSource {
    ModelsDev,
    LiteLlmCdn,
    LiteLlmRaw,
}

pub trait CatalogFetcher {
    fn get(&mut self, source: CatalogSource) -> Result<Vec<u8>, PriceError>;
}

fn read(
    fetcher: &mut impl CatalogFetcher,
    source: CatalogSource,
) -> Result<PriceTable, PriceError> {
    let bytes = fetcher.get(source)?;
    let table = match source {
        CatalogSource::ModelsDev => PriceTable::from_models_dev(bytes.as_slice()),
        _ => PriceTable::from_litellm(bytes.as_slice()),
    };
    table.map_err(|_| PriceError::BadResponse)
}

pub fn fetch_snapshot(
    online: bool,
    fetched_ms: i64,
    fetcher: &mut impl CatalogFetcher,
) -> Result<PriceSnapshot, PriceError> {
    fetch_snapshot_for(online, fetched_ms, fetcher, std::iter::empty())
}

pub fn fetch_snapshot_for<'a>(
    online: bool,
    fetched_ms: i64,
    fetcher: &mut impl CatalogFetcher,
    mut pending: impl Iterator<Item = (tokencup_model::Harness, &'a str)>,
) -> Result<PriceSnapshot, PriceError> {
    if !online {
        return Err(PriceError::Disabled);
    }
    let primary = read(fetcher, CatalogSource::ModelsDev);
    let cdn = read(fetcher, CatalogSource::LiteLlmCdn);
    let check_missing = cdn.is_ok();
    let fallback = cdn.or_else(|cdn_error| {
        read(fetcher, CatalogSource::LiteLlmRaw)
            .map_err(|raw_error| combine_error(cdn_error, raw_error))
    });
    let (mut rows, source) = match (primary, fallback) {
        (Ok(mut rows), backup) => {
            if let Ok(backup) = backup {
                rows.fill_missing(backup);
            }
            (rows, PriceTableSource::ModelsDev)
        }
        (Err(_), Ok(rows)) => (rows, PriceTableSource::Litellm),
        (Err(primary), Err(backup)) => return Err(combine_error(primary, backup)),
    };
    // A successful CDN response can lag main on launch day. At most one
    // raw request per refresh, even when the CDN itself failed.
    if check_missing && pending.any(|(harness, id)| rows.lookup(harness, id).is_none()) {
        if let Ok(raw) = read(fetcher, CatalogSource::LiteLlmRaw) {
            rows.fill_missing(raw);
        }
    }
    rows.validate().map_err(|_| PriceError::BadResponse)?;
    Ok(PriceSnapshot {
        rows,
        fetched_ms,
        source,
    })
}

fn combine_error(a: PriceError, b: PriceError) -> PriceError {
    use PriceError::*;
    match (a, b) {
        (Disabled, _) | (_, Disabled) => Disabled,
        (BadResponse, _) | (_, BadResponse) => BadResponse,
        (Blocked, _) | (_, Blocked) => Blocked,
        _ => Offline,
    }
}

#[cfg(feature = "net")]
pub struct PublicFetcher(Option<reqwest::blocking::Client>);

#[cfg(feature = "net")]
impl PublicFetcher {
    pub fn new() -> Self {
        use std::time::Duration;

        let builder = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none());
        Self(
            tokencup_net::proxy::ProxySettings::default()
                .resolved()
                .build_client(builder),
        )
    }
}

#[cfg(feature = "net")]
impl Default for PublicFetcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "net")]
impl CatalogFetcher for PublicFetcher {
    fn get(&mut self, source: CatalogSource) -> Result<Vec<u8>, PriceError> {
        use std::io::Read;

        let url = match source {
            CatalogSource::ModelsDev => "https://models.dev/api.json",
            CatalogSource::LiteLlmCdn => "https://cdn.jsdelivr.net/gh/BerriAI/litellm@main/model_prices_and_context_window.json",
            CatalogSource::LiteLlmRaw => "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json",
        };
        let response = self
            .0
            .as_ref()
            .ok_or(PriceError::Blocked)?
            .get(url)
            .send()
            .map_err(|err| {
                use std::error::Error;
                let mut cause = err.source();
                while let Some(error) = cause {
                    if error.downcast_ref::<std::io::Error>().is_some_and(|io| {
                        matches!(
                            io.kind(),
                            std::io::ErrorKind::NetworkUnreachable
                                | std::io::ErrorKind::HostUnreachable
                                | std::io::ErrorKind::NotConnected
                        )
                    }) {
                        return PriceError::Offline;
                    }
                    cause = error.source();
                }
                PriceError::Blocked
            })?;
        if !response.status().is_success() {
            return Err(PriceError::Blocked);
        }
        let limit = crate::models_dev::MAX_CATALOG_BYTES;
        let mut bytes = Vec::new();
        response
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| PriceError::Blocked)?;
        if bytes.len() as u64 > limit {
            return Err(PriceError::BadResponse);
        }
        Ok(bytes)
    }
}

#[cfg(feature = "net")]
pub fn fetch_models_dev() -> anyhow::Result<PriceTable> {
    read(&mut PublicFetcher::new(), CatalogSource::ModelsDev)
        .map_err(|error| anyhow::anyhow!("models.dev refresh failed ({error:?})"))
}
