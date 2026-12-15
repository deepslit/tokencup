use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV6};
use std::sync::Arc;
use std::time::Duration;

use mdns_sd::{ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::{Deserialize, Serialize};
use tokio::net::{lookup_host, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::identity::{fingerprint, PublicIdentity};
use crate::protocol::{Raw, PROBE};
use crate::state::{allowed, discovery_view};
use crate::{DeviceInfo, NetConfig, NetError, Result, DEFAULT_PORT};

const SERVICE: &str = "_tokencup._tcp.local.";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const ADDRESS_LIMIT: usize = 8;

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Beacon {
    id: String,
    name: String,
    proto: u16,
    fingerprint: String,
    port: u16,
}

impl Beacon {
    pub fn new(identity: &PublicIdentity) -> Self {
        Self {
            id: identity.meta.id.clone(),
            name: identity.meta.name.clone(),
            proto: identity.meta.proto,
            fingerprint: fingerprint(&identity.key),
            port: identity.meta.port,
        }
    }

    pub(crate) fn into_announcement(self, mut addresses: Vec<SocketAddr>) -> Result<Announcement> {
        let mut view = discovery_view(&self.id, &self.name, self.proto, self.port)?;
        if !valid_fingerprint(&self.fingerprint) {
            return Err(NetError::Identity);
        }
        addresses.sort_unstable();
        addresses.dedup();
        addresses.truncate(ADDRESS_LIMIT);
        view.address = addresses.first().map(ToString::to_string);
        view.fingerprint = Some(self.fingerprint.clone());
        Ok(Announcement {
            id: self.id,
            name: self.name,
            proto: self.proto,
            fingerprint: self.fingerprint,
            addresses,
            view,
        })
    }
}

fn valid_fingerprint(text: &str) -> bool {
    text.len() == 17
        && text.bytes().enumerate().all(|(index, byte)| {
            if index == 8 {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit() && !byte.is_ascii_lowercase()
            }
        })
}

#[derive(Clone, PartialEq)]
pub(crate) struct Announcement {
    pub id: String,
    pub name: String,
    pub proto: u16,
    pub fingerprint: String,
    pub addresses: Vec<SocketAddr>,
    view: DeviceInfo,
}

impl Announcement {
    pub fn view(&self) -> DeviceInfo {
        self.view.clone()
    }
}

pub(crate) enum Event {
    Announced(String, Box<Announcement>),
    Lost(String),
}

pub(crate) struct Discovery {
    daemon: ServiceDaemon,
    fullname: String,
    forwarder: JoinHandle<()>,
}

impl Discovery {
    pub fn start(
        local: &PublicIdentity,
        config: Arc<crate::state::Shared>,
        events: tokio::sync::mpsc::Sender<Event>,
    ) -> Result<Self> {
        let properties = [
            ("id", local.meta.id.clone()),
            ("name", local.meta.name.clone()),
            ("v", local.meta.proto.to_string()),
            ("fp", fingerprint(&local.key)),
        ];
        // Keep the DNS label within 63 bytes even for a 55-byte legacy ID.
        let hostname = if local.meta.id.len() > 54 {
            format!("tokencup-{}.local.", fingerprint(&local.key))
        } else {
            format!("tokencup-{}.local.", local.meta.id)
        };
        let bound = config.config.bind_ip;
        let service = ServiceInfo::new(
            SERVICE,
            &local.meta.id,
            &hostname,
            "",
            local.meta.port,
            &properties[..],
        )
        .map_err(|_| NetError::Discovery)?;
        let service = if bound.is_unspecified() {
            service.enable_addr_auto()
        } else {
            ServiceInfo::new(
                SERVICE,
                &local.meta.id,
                &hostname,
                bound,
                local.meta.port,
                &properties[..],
            )
            .map_err(|_| NetError::Discovery)?
        };
        let fullname = service.get_fullname().to_owned();
        let daemon = ServiceDaemon::new().map_err(|_| NetError::Discovery)?;
        let setup = daemon
            .register(service)
            .and_then(|()| daemon.browse(SERVICE));
        let receiver = match setup {
            Ok(receiver) => receiver,
            Err(_) => {
                let _ = daemon.shutdown();
                return Err(NetError::Discovery);
            }
        };
        let forwarder = tokio::spawn(async move {
            while let Ok(event) = receiver.recv_async().await {
                let event = match event {
                    ServiceEvent::ServiceResolved(service) => resolved(&service, &config.config),
                    ServiceEvent::ServiceRemoved(_, name) => {
                        Some(Event::Lost(format!("mdns:{name}")))
                    }
                    _ => None,
                };
                if let Some(event) = event {
                    if events.send(event).await.is_err() {
                        break;
                    }
                }
            }
        });
        Ok(Self {
            daemon,
            fullname,
            forwarder,
        })
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.forwarder.abort();
        let _ = self.daemon.stop_browse(SERVICE);
        if let Ok(done) = self.daemon.unregister(&self.fullname) {
            let _ = done.recv_timeout(Duration::from_millis(300));
        }
        if let Ok(done) = self.daemon.shutdown() {
            let _ = done.recv_timeout(Duration::from_millis(300));
        }
    }
}

fn resolved(service: &mdns_sd::ResolvedService, config: &NetConfig) -> Option<Event> {
    let beacon = Beacon {
        id: service.get_property_val_str("id")?.to_owned(),
        name: service.get_property_val_str("name")?.to_owned(),
        proto: service.get_property_val_str("v")?.parse().ok()?,
        fingerprint: service.get_property_val_str("fp")?.to_owned(),
        port: service.get_port(),
    };
    let addresses = service
        .get_addresses()
        .iter()
        .map(|addr| match addr {
            ScopedIp::V6(ip) if ip.addr().is_unicast_link_local() => {
                SocketAddrV6::new(*ip.addr(), beacon.port, 0, ip.scope_id().index).into()
            }
            _ => SocketAddr::new(addr.to_ip_addr(), beacon.port),
        })
        .filter(|addr| allowed_for(config, addr.ip()))
        .collect();
    let announcement = beacon.into_announcement(addresses).ok()?;
    let name = format!("mdns:{}", service.get_fullname());
    if announcement.addresses.is_empty() {
        Some(Event::Lost(name))
    } else {
        Some(Event::Announced(name, Box::new(announcement)))
    }
}

pub(crate) fn allowed_for(config: &NetConfig, addr: IpAddr) -> bool {
    let addr = normalize(addr);
    if config.bind_ip.is_loopback() {
        // Loopback test instances may only connect to their configured IP.
        return addr == config.bind_ip;
    }
    !addr.is_unspecified() && !addr.is_multicast() && (config.allow_any_network || allowed(addr))
}

fn normalize(addr: IpAddr) -> IpAddr {
    match addr {
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or(addr, IpAddr::V4),
        IpAddr::V4(_) => addr,
    }
}

pub(crate) fn normalize_socket(addr: SocketAddr) -> SocketAddr {
    if addr.is_ipv6() && normalize(addr.ip()).is_ipv4() {
        SocketAddr::new(normalize(addr.ip()), addr.port())
    } else {
        addr
    }
}

pub(crate) async fn resolve(input: &str, config: &NetConfig) -> Result<Vec<SocketAddr>> {
    let input = input.trim();
    if input.is_empty() || input.len() > 320 || input.chars().any(char::is_whitespace) {
        return Err(NetError::InvalidAddress);
    }
    let addresses = if let Ok(addr) = input.parse::<SocketAddr>() {
        vec![addr]
    } else if let Ok(ip) = input
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
    {
        vec![SocketAddr::new(ip, DEFAULT_PORT)]
    } else {
        let (host, port) = match input.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().map_err(|_| NetError::InvalidAddress)?),
            None => (input, DEFAULT_PORT),
        };
        if host.is_empty()
            || port == 0
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err(NetError::InvalidAddress);
        }
        // Avoid even a resolver request outside loopback in a loopback-only instance.
        if config.bind_ip.is_loopback() {
            if !host.eq_ignore_ascii_case("localhost") {
                return Err(NetError::NetworkNotAllowed);
            }
            vec![SocketAddr::new(config.bind_ip, port)]
        } else {
            timeout(CONNECT_TIMEOUT, lookup_host((host, port)))
                .await
                .map_err(|_| NetError::Timeout)?
                .map_err(|_| NetError::InvalidAddress)?
                .collect()
        }
    };
    let addresses: BTreeSet<_> = addresses
        .into_iter()
        .map(normalize_socket)
        .filter(|addr| addr.port() != 0 && allowed_for(config, addr.ip()))
        .collect();
    if addresses.is_empty() {
        Err(NetError::NetworkNotAllowed)
    } else {
        Ok(addresses.into_iter().take(ADDRESS_LIMIT).collect())
    }
}

pub(crate) async fn connect(
    addresses: &[SocketAddr],
    config: &NetConfig,
) -> Result<(Raw, SocketAddr)> {
    let mut last = NetError::Unreachable;
    for &addr in addresses
        .iter()
        .filter(|addr| allowed_for(config, addr.ip()))
        .take(ADDRESS_LIMIT)
    {
        let result = timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await;
        match result {
            Ok(Ok(stream)) => return Ok((Raw::new(stream), addr)),
            Ok(Err(_)) => last = NetError::Unreachable,
            Err(_) => last = NetError::Timeout,
        }
    }
    Err(last)
}

pub(crate) async fn probe(address: &str, config: &NetConfig) -> Result<Announcement> {
    let addresses = resolve(address, config).await?;
    let (mut raw, contacted) = connect(&addresses, config).await?;
    raw.send(&[PROBE]).await?;
    let beacon = raw.receive_json::<Beacon>().await?;
    beacon.into_announcement(vec![contacted])
}

pub(crate) const IPV4_UNSPECIFIED: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);

#[cfg(test)]
mod tests {
    use super::*;

    // Intentionally opt-in. The two daemons join LAN multicast; there is no TCP listener or dial.
    #[test]
    #[ignore = "LAN multicast smoke test; never run for loopback-only or Windows Firewall validation"]
    fn mdns_browse_announce_and_remove() {
        let browser = ServiceDaemon::new().unwrap();
        let publisher = ServiceDaemon::new().unwrap();
        let events = browser.browse(SERVICE).unwrap();
        let properties = [
            ("id", "b38-smoke"),
            ("name", "Synthetic"),
            ("v", "1"),
            ("fp", "ABCDEF12-34567890"),
        ];
        let service = ServiceInfo::new(
            SERVICE,
            "b38-smoke",
            "tokencup-b38-smoke.local.",
            "",
            DEFAULT_PORT,
            &properties[..],
        )
        .unwrap()
        .enable_addr_auto();
        let fullname = service.get_fullname().to_owned();
        publisher.register(service).unwrap();
        let config = NetConfig::new(Default::default(), "mdns-test".into(), "Synthetic".into());
        let found = |deadline| {
            let mut result = None;
            while let Ok(event) = events.recv_deadline(deadline) {
                match event {
                    ServiceEvent::ServiceResolved(service)
                        if service.get_fullname() == fullname =>
                    {
                        result = resolved(&service, &config);
                        break;
                    }
                    _ => (),
                }
            }
            result
        };
        assert!(matches!(
            found(std::time::Instant::now() + Duration::from_secs(10)),
            Some(Event::Announced(..))
        ));
        let _ = publisher
            .unregister(&fullname)
            .unwrap()
            .recv_timeout(Duration::from_secs(2));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut lost = false;
        while let Ok(event) = events.recv_deadline(deadline) {
            if matches!(event, ServiceEvent::ServiceRemoved(_, name) if name == fullname) {
                lost = true;
                break;
            }
        }
        assert!(lost);
        let _ = publisher
            .shutdown()
            .unwrap()
            .recv_timeout(Duration::from_secs(2));
        let _ = browser
            .shutdown()
            .unwrap()
            .recv_timeout(Duration::from_secs(2));
    }

    /// macOS 15 silently denies local network access to apps without these keys.
    #[test]
    fn mac_app_declares_local_network_use_and_this_service() {
        let plist = include_str!("../../../apps/desktop/src-tauri/Info.plist");
        let service = SERVICE.trim_end_matches(".local.");
        assert!(plist.contains("<key>NSLocalNetworkUsageDescription</key>"));
        assert!(plist.contains("<key>NSBonjourServices</key>"));
        assert!(plist.contains(&format!("<string>{service}</string>")));
    }
}
