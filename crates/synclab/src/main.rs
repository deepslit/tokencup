mod control;
#[path = "../../../fixtures/sync_lab/store.rs"]
mod synthetic;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Context, Result as AnyResult};
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use tokencup_netsync::{
    lab, DeviceInfo, DeviceKind, NetConfig, NetError, NetEvent, NetSync, Result, SummaryStore,
};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use control::{Action, Reply};
use synthetic::SyntheticStore;

const LAB_PORT: u16 = 47322;
const STATUS_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Parser)]
#[command(about)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Serve {
        #[arg(long)]
        data: PathBuf,
        #[arg(long)]
        name: String,
        #[arg(long, default_value_t = LAB_PORT)]
        port: u16,
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u16).range(0..=370))]
        days: u16,
        #[arg(long, default_value = "::")]
        bind: IpAddr,
        #[arg(long)]
        mdns: bool,
    },
    Pair {
        #[arg(long)]
        data: PathBuf,
        #[arg(long, value_parser = parse_address)]
        address: SocketAddr,
        #[arg(long)]
        code: String,
    },
    Code {
        #[arg(long)]
        data: PathBuf,
    },
    Check {
        #[arg(long, value_parser = parse_address)]
        address: SocketAddr,
        #[arg(long)]
        fingerprint: Option<String>,
    },
}

fn parse_address(input: &str) -> std::result::Result<SocketAddr, &'static str> {
    let addr = input
        .parse::<SocketAddr>()
        .or_else(|_| {
            input
                .parse::<IpAddr>()
                .map(|ip| SocketAddr::new(ip, LAB_PORT))
        })
        .map_err(|_| "provide an IP or an IP with a port")?;
    if addr.port() == 0 || addr.ip().is_unspecified() || addr.ip().is_multicast() {
        return Err("provide a unicast address and a nonzero port");
    }
    Ok(addr)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    match run(Args::parse().command).await {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::FAILURE,
        Err(error) => {
            eprintln!("{}", json!({"type": "error", "error": error.to_string()}));
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run(command: Command) -> AnyResult<bool> {
    match command {
        Command::Serve {
            data,
            name,
            port,
            days,
            bind,
            mdns,
        } => {
            serve(&data, name, port, days, bind, mdns).await?;
            Ok(true)
        }
        Command::Pair {
            data,
            address,
            code,
        } => {
            ensure!(
                code.len() == 6 && code.bytes().all(|byte| byte.is_ascii_digit()),
                "请输入六位配对码"
            );
            send_action(&data, Action::Pair { address, code }).await
        }
        Command::Code { data } => send_action(&data, Action::Code).await,
        Command::Check {
            address,
            fingerprint,
        } => {
            let check = lab::check(address).await;
            let (verdict, message, rtt, actual) = match check {
                lab::Check::Refused => (
                    "refused",
                    "连接被拒绝，请检查对方是否正在监听该端口",
                    None,
                    None,
                ),
                lab::Check::TimedOut => (
                    "timed_out",
                    "连接超时，请检查防火墙、网络隔离和对方是否在线",
                    None,
                    None,
                ),
                lab::Check::WrongPeer => (
                    "wrong_peer",
                    "此端口未返回有效的 Tokencup 设备信息",
                    None,
                    None,
                ),
                lab::Check::Unreachable => (
                    "unreachable",
                    "网络不可达，请检查路由和网络设置",
                    None,
                    None,
                ),
                lab::Check::Ok {
                    rtt,
                    compatible,
                    fingerprint: actual,
                } => {
                    let rtt = Some(rtt.as_secs_f64() * 1_000.0);
                    if fingerprint.is_some_and(|expected| !expected.eq_ignore_ascii_case(&actual)) {
                        (
                            "wrong_peer",
                            "设备指纹不符，请核对地址和端口",
                            rtt,
                            Some(actual),
                        )
                    } else if !compatible {
                        (
                            "wrong_peer",
                            "同步协议版本不兼容，请核对两台设备的版本",
                            rtt,
                            Some(actual),
                        )
                    } else {
                        ("ok", "同步监听端口可达", rtt, Some(actual))
                    }
                }
            };
            println!(
                "{}",
                json!({"type": "check", "verdict": verdict, "message": message, "rttMs": rtt, "fingerprint": actual})
            );
            Ok(verdict == "ok")
        }
    }
}

async fn send_action(data: &Path, action: Action) -> AnyResult<bool> {
    let reply = control::request(data, action).await?;
    let success = !matches!(reply, Reply::Error { .. });
    println!("{}", serde_json::to_string(&reply)?);
    Ok(success)
}

async fn serve(
    data: &Path,
    name: String,
    port: u16,
    days: u16,
    bind: IpAddr,
    mdns: bool,
) -> AnyResult<()> {
    let (dir, _lock) = control::open_dir(data)?;
    let key = control::load_key(&dir)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?;
    let store = Arc::new(
        SyntheticStore::open(&dir.join("synthetic.sqlite"), days, now)
            .context("could not initialize synthetic summaries with these settings")?,
    );
    let mut config = NetConfig::new(dir.clone(), store.id()?, name);
    config.port = port;
    config.bind_ip = bind;
    config.mdns = mdns;
    config.device_kind = DeviceKind::Server;
    config.app_version = Some(env!("CARGO_PKG_VERSION").into());
    let (events, mut incoming) = mpsc::unbounded_channel();
    let local = Arc::new(lab::start(
        config,
        store.clone(),
        move |event| {
            let _ = events.send(event);
        },
        key,
    )?);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    let (endpoint, _endpoint_file) = control::publish(&dir, port)?;
    println!(
        "{}",
        json!({"type": "ready", "port": local.local_addr().port(), "days": days})
    );
    let mut status = tokio::time::interval(STATUS_INTERVAL);
    status.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut requests = tokio::task::JoinSet::new();
    let signal = tokio::signal::ctrl_c();
    tokio::pin!(signal);
    loop {
        tokio::select! {
            signal = &mut signal => {
                signal?;
                break;
            }
            Some(event) = incoming.recv() => {
                let (kind, id) = match event {
                    NetEvent::Discovered(id) => ("discovered", id),
                    NetEvent::Updated(id) => ("updated", id),
                    NetEvent::Lost(id) => ("lost", id),
                };
                println!("{}", json!({"type": "event", "event": kind, "id": id}));
            }
            _ = status.tick() => print_status(&local, &store),
            accepted = listener.accept(), if requests.len() < 4 => {
                let (socket, _) = accepted?;
                requests.spawn(control::serve_request(socket, endpoint.clone(), Arc::clone(&local)));
            }
            _ = requests.join_next(), if !requests.is_empty() => {}
        }
    }
    local.stop();
    requests.shutdown().await;
    Ok(())
}

fn print_status(node: &NetSync, store: &SyntheticStore) {
    let devices = node.devices();
    let Some((local, peers)) = devices.split_first() else {
        return;
    };
    let peers: Vec<_> = peers.iter().map(|peer| peer_status(peer, store)).collect();
    println!(
        "{}",
        json!({"type": "status", "localId": local.id, "fingerprint": local.fingerprint, "peerCount": peers.len(), "peers": peers})
    );
}

fn peer_status(peer: &DeviceInfo, store: &SyntheticStore) -> Value {
    json!({
        "id": peer.id,
        "link": peer.link,
        "online": peer.online,
        "bytesSent": peer.bytes_sent,
        "bytesReceived": peer.bytes_received,
        "lastError": peer.last_error,
        "lastSyncMs": peer.last_sync_ms,
        "receivedRevision": store.received(&peer.id).ok(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_uses_lab_port_and_accepts_explicit_port() {
        assert_eq!(parse_address("127.0.0.1").unwrap().port(), LAB_PORT);
        assert_eq!(parse_address("127.0.0.1:1234").unwrap().port(), 1234);
        assert!(parse_address("127.0.0.1:0").is_err());
    }

    #[test]
    fn synthetic_store_retains_its_identity_and_revision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic.sqlite");
        let first = SyntheticStore::open(&path, 1, 1_800_000_000_000).unwrap();
        first.change_at(1_799_999_999_000).unwrap();
        let (id, revision) = (first.id().unwrap(), first.local_revision().unwrap());
        drop(first);
        let again = SyntheticStore::open(&path, 1, 1_800_000_000_001).unwrap();
        assert_eq!(again.id().unwrap(), id);
        assert_eq!(again.local_revision().unwrap(), revision);
    }
}
