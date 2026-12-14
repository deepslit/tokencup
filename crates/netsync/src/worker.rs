use std::collections::VecDeque;
use std::future::pending;
use std::io;
use std::net::{Ipv6Addr, SocketAddr};
use std::sync::mpsc::{Sender, SyncSender};
use std::sync::Arc;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{sleep_until, Instant};
use zeroize::Zeroizing;

use crate::discovery::{self, Beacon, Discovery, Event, IPV4_UNSPECIFIED};
use crate::pairing::{self, Expected};
use crate::protocol::{self, Raw, NOISE, PAIR, PROBE};
use crate::state::{Pin, Shared};
use crate::{DeviceInfo, NetConfig, NetError, PairTarget, PairingCode, Result};

const CONNECTIONS: usize = 8;

pub(crate) enum Command {
    Stop,
    StartPairing(Sender<Result<PairingCode>>),
    CancelPairing(Sender<Result<()>>),
    Pair(PairTarget, Zeroizing<String>, Sender<Result<DeviceInfo>>),
    Unpair(String, Sender<Result<()>>),
    Address(String, Sender<Result<DeviceInfo>>),
    #[cfg(test)]
    Advance(std::time::Duration, Sender<Result<()>>),
}

enum Deferred {
    Probe(String),
    Revoke(Pin, Vec<SocketAddr>, Sender<Result<()>>, Result<()>),
}

pub(crate) fn bind(config: &NetConfig) -> Result<std::net::TcpListener> {
    let dual_stack = config.bind_ip == Ipv6Addr::UNSPECIFIED;
    let addr = SocketAddr::new(config.bind_ip, config.port);
    match bind_port(addr, dual_stack) {
        Ok(listener) => Ok(listener),
        Err(error)
            if dual_stack
                && matches!(
                    error.kind(),
                    io::ErrorKind::Unsupported | io::ErrorKind::AddrNotAvailable
                ) =>
        {
            bind_port(SocketAddr::new(IPV4_UNSPECIFIED, config.port), false)
                .map_err(|_| NetError::Listen)
        }
        Err(_) => Err(NetError::Listen),
    }
}

fn bind_port(mut addr: SocketAddr, dual_stack: bool) -> io::Result<std::net::TcpListener> {
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))
        .map_err(|error| {
            if dual_stack {
                io::Error::from(io::ErrorKind::Unsupported)
            } else {
                error
            }
        })?;
    if dual_stack {
        socket
            .set_only_v6(false)
            .map_err(|_| io::Error::from(io::ErrorKind::Unsupported))?;
    }
    if let Err(error) = socket.bind(&addr.into()) {
        if addr.port() == 0 || error.kind() != io::ErrorKind::AddrInUse {
            return Err(error);
        }
        addr.set_port(0);
        socket.bind(&addr.into())?;
    }
    socket.listen(CONNECTIONS as i32)?;
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

pub(crate) async fn run(
    shared: Arc<Shared>,
    listener: std::net::TcpListener,
    mut commands: mpsc::UnboundedReceiver<Command>,
    mut changes: watch::Receiver<()>,
    ready: SyncSender<Result<()>>,
) {
    let Ok(listener) = TcpListener::from_std(listener) else {
        let _ = ready.send(Err(NetError::Listen));
        return;
    };
    let (discovery_tx, mut discovery_rx) = mpsc::channel(64);
    let discovery = if shared.config.mdns && !shared.config.bind_ip.is_loopback() {
        match Discovery::start(&shared.local, Arc::clone(&shared), discovery_tx) {
            Ok(discovery) => Some(discovery),
            Err(error) => {
                let _ = ready.send(Err(error));
                return;
            }
        }
    } else {
        None
    };
    if ready.send(Ok(())).is_err() {
        return;
    }

    let mut jobs = JoinSet::new();
    let mut deferred: VecDeque<_> = shared
        .config
        .manual_addresses
        .iter()
        .cloned()
        .map(Deferred::Probe)
        .collect();
    loop {
        while jobs.len() < CONNECTIONS {
            if let Some(item) = deferred.pop_front() {
                launch_deferred(Arc::clone(&shared), &mut jobs, item);
            } else if !launch_sync(Arc::clone(&shared), &mut jobs) {
                break;
            }
        }
        let spare = jobs.len() < CONNECTIONS;
        let deadline = spare.then(|| next_deadline(&shared)).flatten();
        let pairing_expiry = shared.state().pairing.expires();
        let deadline = deadline.into_iter().chain(pairing_expiry).min();
        tokio::select! {
            command = commands.recv() => match command {
                Some(Command::Stop) | None => break,
                #[cfg(test)]
                Some(Command::Advance(duration, reply)) => {
                    tokio::time::pause();
                    tokio::time::advance(duration).await;
                    tokio::time::resume();
                    let _ = reply.send(Ok(()));
                }
                Some(command) => handle_command(&shared, &mut jobs, &mut deferred, command),
            },
            change = changes.changed() => {
                if change.is_err() { break; }
                for row in shared.state().rows.values_mut() {
                    row.schedule_change();
                }
            },
            incoming = listener.accept(), if spare => match incoming {
                Ok((stream, addr)) => {
                    if discovery::allowed_for(&shared.config, addr.ip()) {
                        let shared = Arc::clone(&shared);
                        jobs.spawn(async move {
                            let addr = discovery::normalize_socket(addr);
                            let _ = dispatch(&mut Raw::new(stream), addr, &shared).await;
                        });
                    }
                }
                Err(_) => break,
            },
            Some(event) = discovery_rx.recv(), if discovery.is_some() => match event {
                Event::Announced(source, announcement) => { let _ = shared.announce(source, *announcement, None); }
                Event::Lost(source) => shared.lost(&source),
            },
            _ = jobs.join_next(), if !jobs.is_empty() => {},
            _ = wait_for(deadline) => shared.state().pairing.expire(),
        }
        #[cfg(any(test, feature = "test-support"))]
        shared
            .wakeups
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    drop(listener);
    jobs.shutdown().await;
    drop(discovery);
    let mut state = shared.state();
    state.pairing.cancel();
    for row in state.rows.values_mut() {
        row.view.online = false;
    }
}

async fn wait_for(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => pending().await,
    }
}

fn next_deadline(shared: &Shared) -> Option<Instant> {
    shared
        .state()
        .rows
        .values()
        .filter(|row| row.pin.is_some() && !row.outgoing)
        .filter_map(|row| row.due)
        .min()
}

fn launch_sync(shared: Arc<Shared>, jobs: &mut JoinSet<()>) -> bool {
    let pending = {
        let mut state = shared.state();
        let now = Instant::now();
        state
            .rows
            .values_mut()
            .filter(|row| !row.outgoing && row.pin.is_some())
            .filter_map(|row| row.due.filter(|due| *due <= now).map(|due| (due, row)))
            .min_by_key(|(due, _)| *due)
            .and_then(|(_, row)| {
                let pin = row.pin.clone()?;
                row.due = None;
                row.outgoing = true;
                Some((pin, row.addresses(), row.manual.clone()))
            })
    };
    let Some((pin, mut addresses, manual)) = pending else {
        return false;
    };
    jobs.spawn(async move {
        for target in manual.iter().take(CONNECTIONS) {
            if let Ok(resolved) = discovery::resolve(target, &shared.config).await {
                for address in resolved {
                    if !addresses.contains(&address) {
                        addresses.push(address);
                    }
                }
            }
        }
        let mut totals = (0, 0);
        let mut outcome = Err(NetError::Unreachable);
        for addr in addresses.into_iter().take(CONNECTIONS) {
            if let Err(error) = shared.check_pin(&pin) {
                outcome = Err(error);
                break;
            }
            match discovery::connect(&[addr], &shared.config).await {
                Ok((mut raw, addr)) => {
                    outcome = protocol::outgoing(&mut raw, addr, &shared, &pin).await;
                    let bytes = raw.counts();
                    totals.0 += bytes.0;
                    totals.1 += bytes.1;
                    if !matches!(
                        outcome,
                        Err(NetError::UnexpectedDevice
                            | NetError::UnknownPeer
                            | NetError::Unreachable
                            | NetError::Timeout)
                    ) {
                        break;
                    }
                }
                Err(error) if outcome == Err(NetError::Unreachable) => outcome = Err(error),
                Err(_) => (),
            }
        }
        shared.finish_session(&pin, outcome, totals, true);
    });
    true
}

async fn dispatch(raw: &mut Raw, addr: SocketAddr, shared: &Shared) -> Result<()> {
    match raw.receive(1).await?.as_slice() {
        [PROBE] => raw.send_json(&Beacon::new(&shared.local)).await,
        [PAIR] => pairing::incoming(raw, addr, shared).await,
        [NOISE] => protocol::incoming(raw, addr, shared).await,
        _ => Err(NetError::InvalidFrame),
    }
}

fn handle_command(
    shared: &Arc<Shared>,
    jobs: &mut JoinSet<()>,
    deferred: &mut VecDeque<Deferred>,
    command: Command,
) {
    match command {
        Command::Stop => (),
        #[cfg(test)]
        Command::Advance(..) => unreachable!("handled by the timer-owning loop"),
        Command::StartPairing(reply) => {
            let _ = reply.send(shared.state().pairing.start());
        }
        Command::CancelPairing(reply) => {
            shared.state().pairing.cancel();
            let _ = reply.send(Ok(()));
        }
        Command::Pair(target, code, reply) => {
            if jobs.len() >= CONNECTIONS {
                let _ = reply.send(Err(NetError::Busy));
            } else {
                let shared = Arc::clone(shared);
                jobs.spawn(async move {
                    let _ = reply.send(pair(&shared, target, &code).await);
                });
            }
        }
        Command::Unpair(id, reply) => {
            let addresses = shared
                .state()
                .rows
                .get(&id)
                .map_or_else(Vec::new, |row| row.addresses());
            match shared.unpin(&id, false) {
                Ok(Some(pin)) => {
                    let result = shared.finish_forget(&id);
                    deferred.push_front(Deferred::Revoke(pin, addresses, reply, result));
                }
                Ok(None) => {
                    let _ = reply.send(shared.finish_forget(&id));
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            }
        }
        Command::Address(address, reply) => {
            if jobs.len() >= CONNECTIONS {
                let _ = reply.send(Err(NetError::Busy));
            } else {
                let shared = Arc::clone(shared);
                jobs.spawn(async move {
                    let _ = reply.send(add_address(&shared, address).await);
                });
            }
        }
    }
}

fn launch_deferred(shared: Arc<Shared>, jobs: &mut JoinSet<()>, deferred: Deferred) {
    jobs.spawn(async move {
        match deferred {
            Deferred::Probe(address) => {
                let _ = add_address(&shared, address).await;
            }
            Deferred::Revoke(pin, addresses, reply, result) => {
                for addr in addresses.into_iter().take(CONNECTIONS) {
                    if let Ok((mut raw, _)) = discovery::connect(&[addr], &shared.config).await {
                        if protocol::revoke(&mut raw, &shared, &pin).await.is_ok() {
                            break;
                        }
                    }
                }
                let _ = reply.send(result);
            }
        }
    });
}

async fn add_address(shared: &Shared, address: String) -> Result<DeviceInfo> {
    let announcement = discovery::probe(&address, &shared.config).await?;
    shared.announce(format!("manual:{address}"), announcement, Some(address))
}

async fn pair(shared: &Shared, target: PairTarget, code: &str) -> Result<DeviceInfo> {
    let (addresses, expected, manual) = match target {
        PairTarget::Address(address) => {
            let addresses = discovery::resolve(&address, &shared.config).await?;
            (addresses, None, Some(address))
        }
        PairTarget::Device(id) => {
            let state = shared.state();
            let row = state.rows.get(&id).ok_or(NetError::UnknownPeer)?;
            let expected = Expected {
                id,
                fingerprint: row.view.fingerprint.clone(),
            };
            (row.addresses(), Some(expected), None)
        }
    };
    let (mut raw, addr) = discovery::connect(&addresses, &shared.config).await?;
    let pin = pairing::outgoing(
        &mut raw,
        addr,
        shared,
        code,
        expected.as_ref(),
        manual.as_deref(),
    )
    .await?;
    let mut state = shared.state();
    let row = state.rows.get_mut(pin.id()).ok_or(NetError::UnknownPeer)?;
    row.schedule(Instant::now());
    Ok(row.view.clone())
}
