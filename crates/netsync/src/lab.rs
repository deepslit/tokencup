//! Opt-in bridge for the standalone synthetic lab. The desktop does not enable it.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::net::TcpStream;
use tokio::time::timeout;
use zeroize::Zeroizing;

use crate::discovery::Beacon;
use crate::protocol::{Raw, PROBE};
use crate::{Identity, KeyStorage, NetConfig, NetError, NetEvent, NetSync, Result, SummaryStore};

pub fn start(
    config: NetConfig,
    store: Arc<dyn SummaryStore>,
    events: impl Fn(NetEvent) + Send + Sync + 'static,
    secret: Zeroizing<[u8; 32]>,
) -> Result<NetSync> {
    NetSync::start_inner(config, store, events, |_| {
        Ok((
            Identity::from_secret(secret)?,
            KeyStorage::LinuxFileFallback,
        ))
    })
}

pub enum Check {
    Refused,
    TimedOut,
    WrongPeer,
    Unreachable,
    Ok {
        rtt: Duration,
        compatible: bool,
        fingerprint: String,
    },
}

pub async fn check(addr: SocketAddr) -> Check {
    let started = Instant::now();
    let result = timeout(Duration::from_secs(3), async {
        let mut raw = match TcpStream::connect(addr).await {
            Ok(stream) => Raw::new(stream),
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                return Check::Refused
            }
            Err(error) if error.kind() == io::ErrorKind::TimedOut => return Check::TimedOut,
            Err(_) => return Check::Unreachable,
        };
        let probe = async {
            raw.send(&[PROBE]).await?;
            let beacon = raw.receive_json::<Beacon>().await?;
            beacon.into_announcement(vec![addr])
        };
        match probe.await {
            Ok(beacon) => Check::Ok {
                rtt: started.elapsed(),
                compatible: beacon.proto == crate::PROTOCOL_MAJOR,
                fingerprint: beacon.fingerprint,
            },
            Err(NetError::Timeout) => Check::TimedOut,
            Err(_) => Check::WrongPeer,
        }
    })
    .await;
    result.unwrap_or(Check::TimedOut)
}
