use super::{parse, Source};
use std::{
    collections::HashMap,
    sync::{Mutex, RwLock, Weak},
};
use std::{
    net::{Ipv4Addr, TcpListener},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokencup_model::UsageEvent;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::{timeout, Instant},
};

const MAX_HEADER: usize = 8192;
const MAX_BODY: usize = 256 * 1024;
const MAX_CODEX_BODY: usize = 1024 * 1024;
pub(super) type Batch = Vec<UsageEvent>;

// A single IPv4 loopback listener serves both tools. The last subscription
// dropping releases the socket. No tasks or ports exist before the first opt-in.
#[derive(Default)]
pub(crate) struct Hub(Mutex<Weak<Server>>);
type Routes = Arc<RwLock<HashMap<String, Arc<Route>>>>;
struct Route {
    source: Source,
    tx: mpsc::Sender<Batch>,
    failed: Arc<AtomicBool>,
}
pub(super) struct Server {
    pub port: u16,
    routes: Routes,
    stop: oneshot::Sender<()>,
}
pub(super) struct Subscription {
    server: Arc<Server>,
    path: String,
}
impl Subscription {
    pub fn is_closed(&self) -> bool {
        self.server.stop.is_closed()
    }
}
impl Drop for Subscription {
    fn drop(&mut self) {
        if let Ok(mut routes) = self.server.routes.write() {
            routes.remove(&self.path);
        }
    }
}
impl Hub {
    pub(super) fn reserve(&self, port: u16) -> super::Result<Arc<Server>> {
        let mut weak = self.0.lock().map_err(|_| "port")?;
        if let Some(server) = weak.upgrade().filter(|s| !s.stop.is_closed()) {
            if port != 0 && server.port != port {
                return Err("port");
            }
            return Ok(server);
        }
        let socket = bind(port).map_err(|_| "port")?;
        let port = socket.local_addr().map_err(|_| "port")?.port();
        let (stop, shutdown) = oneshot::channel();
        let server = Arc::new(Server {
            port,
            routes: Routes::default(),
            stop,
        });
        tauri::async_runtime::spawn(listen(socket, server.routes.clone(), shutdown));
        *weak = Arc::downgrade(&server);
        Ok(server)
    }
}
impl Server {
    pub fn subscribe(
        self: Arc<Self>,
        path: String,
        source: Source,
        tx: mpsc::Sender<Batch>,
        failed: Arc<AtomicBool>,
    ) -> super::Result<Subscription> {
        {
            let mut routes = self.routes.write().map_err(|_| "port")?;
            if routes.contains_key(&path) || self.stop.is_closed() {
                return Err("port");
            }
            routes.insert(path.clone(), Arc::new(Route { source, tx, failed }));
        }
        Ok(Subscription { server: self, path })
    }
}

fn bind(port: u16) -> std::io::Result<TcpListener> {
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

// A single request per connection. No proxies, CORS, chunked bodies, redirects
// or forwarding. Both HTTP/JSON exporters send Content-Length.
fn headers(
    buf: &[u8],
    routes: &Routes,
    host: &str,
) -> Result<Option<(usize, usize, Weak<Route>)>, ()> {
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut req = httparse::Request::new(&mut headers);
    let httparse::Status::Complete(n) = req.parse(buf).map_err(|_| ())? else {
        return Ok(None);
    };
    if req.method != Some("POST") {
        return Err(());
    }
    let route = routes
        .read()
        .map_err(|_| ())?
        .get(req.path.ok_or(())?)
        .cloned()
        .ok_or(())?;
    let mut length = None;
    let mut local = false;
    let mut json = false;
    for h in req.headers {
        match h.name.to_ascii_lowercase().as_str() {
            "transfer-encoding" | "content-encoding" | "origin" | "authorization" | "expect" => {
                return Err(())
            }
            "host" if !local && h.value == host.as_bytes() => local = true,
            "content-type" if !json && h.value.eq_ignore_ascii_case(b"application/json") => {
                json = true
            }
            "content-length" if length.is_none() => {
                length = std::str::from_utf8(h.value)
                    .ok()
                    .and_then(|s| s.parse::<usize>().ok());
                let max = match route.source {
                    Source::Claude => MAX_BODY,
                    Source::Codex => MAX_CODEX_BODY,
                };
                if length.is_none_or(|n| n == 0 || n > max) {
                    return Err(());
                }
            }
            "content-length" | "host" | "content-type" => return Err(()),
            _ => {}
        }
    }
    if !local || !json {
        return Err(());
    }
    // An incomplete upload must not keep a disabled route or its queue alive.
    Ok(Some((n, length.ok_or(())?, Arc::downgrade(&route))))
}

async fn receive(
    stream: &mut TcpStream,
    routes: &Routes,
    host: &str,
) -> Option<(Arc<Route>, Batch)> {
    let mut bytes = vec![0; MAX_HEADER];
    let mut used = 0;
    let (start, len, route) = loop {
        let got = stream.read(&mut bytes[used..]).await.ok()?;
        if got == 0 {
            return None;
        }
        used += got;
        if let Some(info) = headers(&bytes[..used], routes, host).ok()? {
            break info;
        }
    };
    if used > start + len {
        return None;
    }
    bytes.resize(start + len, 0);
    stream.read_exact(&mut bytes[used..]).await.ok()?;
    let route = route.upgrade()?;
    let batch = parse::decode(route.source, &bytes[start..], crate::state::now_ms())?;
    Some((route, batch))
}

async fn listen(socket: TcpListener, routes: Routes, mut stop: oneshot::Receiver<()>) {
    let Ok(host) = socket.local_addr().map(|a| a.to_string()) else {
        return;
    };
    let Ok(listener) = tokio::net::TcpListener::from_std(socket) else {
        return;
    };
    let mut tasks = JoinSet::new();
    let mut start = Instant::now();
    let mut accepted = 0;
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => break,
            _ = tasks.join_next(), if !tasks.is_empty() => {},
            incoming = listener.accept(), if tasks.len() < 16 => {
                let Ok((stream, _)) = incoming else { break };
                if start.elapsed() >= Duration::from_secs(1) {
                    start = Instant::now();
                    accepted = 0;
                }
                if accepted >= 128 { continue; }
                accepted += 1;
                let (routes, host) = (routes.clone(), host.clone());
                tasks.spawn(async move {
                    let _ = timeout(Duration::from_secs(1), reply(stream, &routes, &host)).await;
                });
            }
        }
    }
}

async fn reply(mut stream: TcpStream, routes: &Routes, host: &str) {
    let response = match receive(&mut stream, routes, host).await {
        None => "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        Some((route, batch)) => {
            if batch.is_empty() || route.tx.try_send(batch).is_ok() {
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
            } else {
                route.failed.store(true, Ordering::Relaxed);
                "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            }
        }
    };
    let _ = stream.write_all(response.as_bytes()).await;
}
