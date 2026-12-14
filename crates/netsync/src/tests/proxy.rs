use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use socket2::SockRef;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::sleep;

#[derive(Clone, Copy)]
pub(super) enum Cut {
    Drop,
    Reset,
    Silence,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Rule {
    pub cut: Option<(usize, Cut)>,
    pub delay: Duration,
    pub bytes_per_second: Option<u64>,
}

pub(super) struct Proxy {
    addr: SocketAddr,
    route: Arc<Mutex<(SocketAddr, Rule)>>,
    cut: mpsc::Receiver<usize>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Proxy {
    pub fn start(target: SocketAddr, rule: Rule) -> Self {
        assert_eq!(target.ip(), Ipv4Addr::LOCALHOST);
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel();
        let (cut_tx, cut) = mpsc::channel();
        let route = Arc::new(Mutex::new((target, rule)));
        let thread_route = Arc::clone(&route);
        let thread = thread::spawn(move || {
            super::runtime().block_on(serve(listener, thread_route, cut_tx, stopped));
        });
        Self {
            addr,
            route,
            cut,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn reroute(&self, target: SocketAddr, rule: Rule) {
        assert_eq!(target.ip(), Ipv4Addr::LOCALHOST);
        *self.route.lock().unwrap() = (target, rule);
    }

    pub fn cut_at(&self) -> usize {
        self.cut.recv_timeout(Duration::from_secs(5)).unwrap()
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        let _ = self.stop.take().unwrap().send(());
        self.thread.take().unwrap().join().unwrap();
    }
}

async fn serve(
    listener: std::net::TcpListener,
    route: Arc<Mutex<(SocketAddr, Rule)>>,
    cut: mpsc::Sender<usize>,
    mut stopped: oneshot::Receiver<()>,
) {
    let listener = TcpListener::from_std(listener).unwrap();
    let mut jobs = JoinSet::new();
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            incoming = listener.accept() => {
                let (client, _) = incoming.unwrap();
                let (target, rule) = *route.lock().unwrap();
                let cut = cut.clone();
                jobs.spawn(async move {
                    if let Ok(server) = TcpStream::connect(target).await {
                        let _ = relay(client, server, rule, cut).await;
                    }
                });
            }
            _ = jobs.join_next(), if !jobs.is_empty() => {}
        }
    }
    jobs.shutdown().await;
}

async fn relay(
    mut client: TcpStream,
    mut server: TcpStream,
    rule: Rule,
    cut: mpsc::Sender<usize>,
) -> io::Result<()> {
    client.set_nodelay(true)?;
    server.set_nodelay(true)?;
    let at = {
        let (up, down) = client.split();
        let (reply, request) = server.split();
        tokio::select! {
            at = forward(up, request, rule) => at?,
            back = forward(reply, down, Rule { cut: None, ..rule }) => back?,
        }
    };
    if let Some((bytes, action)) = at {
        if matches!(action, Cut::Reset) {
            SockRef::from(&client).set_linger(Some(Duration::ZERO))?;
            SockRef::from(&server).set_linger(Some(Duration::ZERO))?;
        }
        let _ = cut.send(bytes);
        if matches!(action, Cut::Silence) {
            // Keep both sockets alive with no forwarding, reads or FIN.
            std::future::pending::<()>().await;
            drop((client, server));
        }
    }
    Ok(())
}

async fn forward(
    mut input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    rule: Rule,
) -> io::Result<Option<(usize, Cut)>> {
    let mut bytes = 0;
    let mut buffer = [0; 8 * 1024];
    loop {
        let limit = rule
            .cut
            .map_or(buffer.len(), |(cut, _)| (cut - bytes).min(buffer.len()));
        let read = input.read(&mut buffer[..limit]).await?;
        if read == 0 {
            return Ok(None);
        }
        let transmit = rule.bytes_per_second.map_or(Duration::ZERO, |rate| {
            Duration::from_secs_f64(read as f64 / rate as f64)
        });
        let delay = rule.delay + transmit;
        if !delay.is_zero() {
            sleep(delay).await;
        }
        output.write_all(&buffer[..read]).await?;
        bytes += read;
        if let Some((_, action)) = rule.cut.filter(|(cut, _)| *cut == bytes) {
            return Ok(Some((bytes, action)));
        }
    }
}
