use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokencup_netsync::{NetSync, PairTarget};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use zeroize::Zeroizing;

const DIRECTORY: &str = "synclab-v1";
const ENDPOINT: &str = "control.json";
const KEY: &str = "synthetic-key";
const LIMIT: usize = 4096;
const IO_TIMEOUT: Duration = Duration::from_secs(3);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(40);

#[derive(Clone, Deserialize, Serialize)]
pub struct Endpoint {
    port: u16,
    token: [u8; 32],
}

pub struct Published(PathBuf);

impl Drop for Published {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(Deserialize, Serialize)]
struct Request {
    token: [u8; 32],
    action: Action,
}

#[derive(Deserialize, Serialize)]
pub enum Action {
    Code,
    Pair { address: SocketAddr, code: String },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Reply {
    Code {
        code: String,
        #[serde(rename = "expiresMs")]
        expires_ms: i64,
    },
    Paired {
        id: String,
    },
    Error {
        error: String,
    },
}

pub fn open_dir(data: &Path) -> Result<(PathBuf, File)> {
    fs::create_dir_all(data).context("could not create the requested lab data directory")?;
    let path = data.join(DIRECTORY);
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    match builder.create(&path) {
        Ok(()) => (),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error).context("could not create the private lab directory"),
    }
    let meta = fs::symlink_metadata(&path)?;
    ensure!(
        meta.is_dir() && !is_redirected(&meta),
        "the private lab directory must be an ordinary directory"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "the private lab directory must have mode 0700"
        );
    }
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path.join("serve.lock"))?;
    lock.try_lock()
        .context("a lab server is already running for this directory")?;
    Ok((path, lock))
}

fn is_redirected(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Include junctions and other reparse points as well as symlinks.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

pub fn load_key(dir: &Path) -> Result<Zeroizing<[u8; 32]>> {
    let path = dir.join(KEY);
    let mut key = Zeroizing::new([0; 32]);
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            ensure!(
                meta.is_file() && !is_redirected(&meta) && meta.len() == 32,
                "invalid synthetic identity file"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                ensure!(
                    meta.permissions().mode() & 0o777 == 0o600,
                    "the synthetic identity file must have mode 0600"
                );
            }
            File::open(path)?.read_exact(key.as_mut())?;
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            getrandom::fill(key.as_mut())?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            file.write_all(key.as_ref())?;
            file.as_file().sync_all()?;
            file.persist_noclobber(path)
                .context("could not save the synthetic identity")?;
        }
        Err(error) => return Err(error).context("could not read the synthetic identity"),
    }
    Ok(key)
}

pub fn publish(dir: &Path, port: u16) -> Result<(Endpoint, Published)> {
    let path = dir.join(ENDPOINT);
    let mut endpoint = Endpoint {
        port,
        token: [0; 32],
    };
    getrandom::fill(&mut endpoint.token)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(file.as_file_mut(), &endpoint)?;
    file.as_file().sync_all()?;
    file.persist(&path)
        .context("could not publish the local control endpoint")?;
    Ok((endpoint, Published(path)))
}

pub async fn request(data: &Path, action: Action) -> Result<Reply> {
    let endpoint = File::open(data.join(DIRECTORY).join(ENDPOINT))
        .context("start synclab serve with the same --data directory first")?;
    let endpoint: Endpoint = serde_json::from_reader(endpoint.take(LIMIT as u64))?;
    let mut stream = timeout(
        IO_TIMEOUT,
        TcpStream::connect((Ipv4Addr::LOCALHOST, endpoint.port)),
    )
    .await?
    .context("could not reach synclab serve for this directory")?;
    send(
        &mut stream,
        &Request {
            token: endpoint.token,
            action,
        },
    )
    .await?;
    timeout(REQUEST_TIMEOUT, receive(&mut stream))
        .await
        .context("local control request timed out")?
}

pub async fn serve_request(
    mut stream: TcpStream,
    endpoint: Endpoint,
    net: Arc<NetSync>,
) -> Result<()> {
    let request: Request = timeout(IO_TIMEOUT, receive(&mut stream)).await??;
    ensure!(
        bool::from(request.token.ct_eq(&endpoint.token)),
        "invalid control token"
    );
    let reply = tokio::task::spawn_blocking(move || {
        let result = match request.action {
            Action::Code => net.start_pairing().map(|offer| Reply::Code {
                code: offer.code,
                expires_ms: offer.expires_ms,
            }),
            Action::Pair { address, code } => {
                let code = Zeroizing::new(code);
                net.pair(PairTarget::Address(address.to_string()), &code)
                    .map(|peer| Reply::Paired { id: peer.id })
            }
        };
        result.unwrap_or_else(|error| Reply::Error {
            error: error.to_string(),
        })
    })
    .await?;
    send(&mut stream, &reply).await
}

async fn send(stream: &mut TcpStream, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(
        bytes.len() <= LIMIT,
        "control message exceeds its size limit"
    );
    timeout(IO_TIMEOUT, async {
        stream.write_u32(bytes.len() as u32).await?;
        stream.write_all(&bytes).await
    })
    .await??;
    Ok(())
}

async fn receive<T: DeserializeOwned>(stream: &mut TcpStream) -> Result<T> {
    let len = stream.read_u32().await? as usize;
    ensure!(len <= LIMIT, "control message exceeds its size limit");
    let mut bytes = Zeroizing::new(vec![0; len]);
    stream.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}
