use std::net::SocketAddr;
use std::time::Duration;

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use snow::TransportState;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::identity::{noise_params, Meta};
use crate::state::{Pin, Shared};
use crate::{NetError, Result};

pub(crate) const PROBE: u8 = 1;
pub(crate) const PAIR: u8 = 2;
pub(crate) const NOISE: u8 = 3;
pub(crate) const MAX_FRAME: usize = 16 * 1024 * 1024;
pub(crate) const MAX_CONTROL: usize = 2048;
pub(crate) const IO_TIMEOUT: Duration = Duration::from_secs(10);
// Bound each record's stall and the entire frame. A maximum-sized frame
// moving at 100 KB/s needs about 168 seconds before encryption overhead.
const FRAME_TIMEOUT: Duration = Duration::from_secs(180);
const LINK_BYTES_PER_SECOND: u64 = 100_000;
const NOISE_RECORD: usize = 65_535;
const TAG_LEN: usize = 16;
const NOISE_PLAINTEXT: usize = NOISE_RECORD - TAG_LEN;

pub(crate) struct Raw {
    stream: TcpStream,
    sent: u64,
    received: u64,
}

impl Raw {
    pub fn new(stream: TcpStream) -> Self {
        let _ = stream.set_nodelay(true);
        Self {
            stream,
            sent: 0,
            received: 0,
        }
    }

    pub fn counts(&self) -> (u64, u64) {
        (self.sent, self.received)
    }

    pub async fn send(&mut self, bytes: &[u8]) -> Result<()> {
        timeout(IO_TIMEOUT, self.write_packet(bytes))
            .await
            .map_err(|_| NetError::Timeout)?
    }

    pub async fn receive(&mut self, limit: usize) -> Result<Vec<u8>> {
        self.receive_with_timeout(limit, IO_TIMEOUT).await
    }

    async fn receive_with_timeout(&mut self, limit: usize, wait: Duration) -> Result<Vec<u8>> {
        timeout(wait, self.read_packet(limit))
            .await
            .map_err(|_| NetError::Timeout)?
    }

    async fn write_packet(&mut self, bytes: &[u8]) -> Result<()> {
        let size = u32::try_from(bytes.len()).map_err(|_| NetError::OversizeFrame)?;
        self.stream
            .write_all(&size.to_be_bytes())
            .await
            .map_err(|_| NetError::Unreachable)?;
        self.stream
            .write_all(bytes)
            .await
            .map_err(|_| NetError::Unreachable)?;
        self.sent += u64::from(size) + 4;
        Ok(())
    }

    async fn read_packet(&mut self, limit: usize) -> Result<Vec<u8>> {
        let size = self
            .stream
            .read_u32()
            .await
            .map_err(|_| NetError::Unreachable)? as usize;
        if size > limit {
            return Err(NetError::OversizeFrame);
        }
        if size == 0 {
            return Err(NetError::InvalidFrame);
        }
        let mut bytes = vec![0; size];
        self.stream
            .read_exact(&mut bytes)
            .await
            .map_err(|_| NetError::Unreachable)?;
        self.received += size as u64 + 4;
        Ok(bytes)
    }

    pub async fn send_json(&mut self, value: &impl Serialize) -> Result<()> {
        self.send(&json(value)?).await
    }

    pub async fn receive_json<T: DeserializeOwned>(&mut self) -> Result<T> {
        decode(&self.receive(MAX_CONTROL).await?)
    }
}

pub(crate) fn json(value: &impl Serialize) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value).map_err(|_| NetError::InvalidFrame)?;
    if bytes.len() > MAX_CONTROL {
        return Err(NetError::OversizeFrame);
    }
    Ok(bytes)
}

pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| NetError::InvalidFrame)
}

#[derive(Deserialize, Serialize)]
enum Control {
    Hello { meta: Meta, revision: u64 },
    Want { since_rev: u64 },
    Ack { rev: u64 },
    Bye { reason: Bye },
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
enum Bye {
    Incompatible,
    Unpaired,
}

enum Frame {
    Control(Control),
    Delta(Vec<u8>),
}

struct Wire<'a> {
    raw: &'a mut Raw,
    noise: TransportState,
}

impl Wire<'_> {
    async fn send_control(&mut self, message: Control) -> Result<()> {
        self.send(0, &json(&message)?).await
    }

    async fn send(&mut self, tag: u8, payload: &[u8]) -> Result<()> {
        if payload.len() >= MAX_FRAME {
            return Err(NetError::OversizeFrame);
        }
        timeout(FRAME_TIMEOUT, self.write_frame(tag, payload))
            .await
            .map_err(|_| NetError::Timeout)?
    }

    async fn write_frame(&mut self, tag: u8, payload: &[u8]) -> Result<()> {
        let mut first = Vec::with_capacity(NOISE_PLAINTEXT.min(payload.len() + 5));
        first.extend_from_slice(&((payload.len() + 1) as u32).to_be_bytes());
        first.push(tag);
        let first_len = payload.len().min(NOISE_PLAINTEXT - 5);
        first.extend_from_slice(&payload[..first_len]);
        let mut sealed = vec![0; NOISE_RECORD.min(payload.len() + 5 + TAG_LEN)];
        self.write_record(&first, &mut sealed).await?;
        for chunk in payload[first_len..].chunks(NOISE_PLAINTEXT) {
            self.write_record(chunk, &mut sealed).await?;
        }
        Ok(())
    }

    async fn write_record(&mut self, plaintext: &[u8], sealed: &mut [u8]) -> Result<()> {
        let size = self
            .noise
            .write_message(plaintext, sealed)
            .map_err(|_| NetError::InvalidFrame)?;
        self.raw.send(&sealed[..size]).await
    }

    async fn receive(&mut self) -> Result<Frame> {
        self.receive_with_timeout(IO_TIMEOUT).await
    }

    async fn receive_with_timeout(&mut self, first_record: Duration) -> Result<Frame> {
        timeout(FRAME_TIMEOUT, self.read_frame(first_record))
            .await
            .map_err(|_| NetError::Timeout)?
    }

    async fn read_frame(&mut self, first_record: Duration) -> Result<Frame> {
        let sealed = self
            .raw
            .receive_with_timeout(NOISE_RECORD, first_record)
            .await?;
        let mut buffer = vec![0; sealed.len()];
        let read = self
            .noise
            .read_message(&sealed, &mut buffer)
            .map_err(|_| NetError::InvalidFrame)?;
        let header: [u8; 4] = buffer
            .get(..4)
            .filter(|_| read >= 5)
            .and_then(|header| header.try_into().ok())
            .ok_or(NetError::InvalidFrame)?;
        let len = u32::from_be_bytes(header) as usize;
        let tag = buffer[4];
        let limit = match tag {
            0 => MAX_CONTROL + 1,
            1 => MAX_FRAME,
            _ => return Err(NetError::InvalidFrame),
        };
        if len > limit {
            return Err(NetError::OversizeFrame);
        }
        if len == 0 || read != (len + 4).min(NOISE_PLAINTEXT) {
            return Err(NetError::InvalidFrame);
        }
        let mut payload = Vec::with_capacity(len - 1);
        payload.extend_from_slice(&buffer[5..read]);
        while payload.len() < len - 1 {
            let expected = (len - 1 - payload.len()).min(NOISE_PLAINTEXT);
            let sealed = self.raw.receive(expected + TAG_LEN).await?;
            if sealed.len() != expected + TAG_LEN {
                return Err(NetError::InvalidFrame);
            }
            buffer.resize(expected, 0);
            let read = self
                .noise
                .read_message(&sealed, &mut buffer)
                .map_err(|_| NetError::InvalidFrame)?;
            if read != expected {
                return Err(NetError::InvalidFrame);
            }
            payload.extend_from_slice(&buffer[..read]);
        }
        match tag {
            0 => decode(&payload).map(Frame::Control),
            _ => Ok(Frame::Delta(payload)),
        }
    }

    async fn receive_control(&mut self) -> Result<Control> {
        self.receive_control_with_timeout(IO_TIMEOUT).await
    }

    async fn receive_control_with_timeout(&mut self, wait: Duration) -> Result<Control> {
        match self.receive_with_timeout(wait).await? {
            Frame::Control(control) => Ok(control),
            Frame::Delta(_) => Err(NetError::InvalidFrame),
        }
    }
}

async fn handshake_outgoing(
    raw: &mut Raw,
    shared: &Shared,
    pin: &Pin,
) -> Result<Option<TransportState>> {
    let mut handshake = snow::Builder::new(noise_params()?)
        .local_private_key(shared.secret.secret.as_ref())
        .map_err(|_| NetError::Identity)?
        .remote_public_key(&pin.peer.identity.key)
        .map_err(|_| NetError::Identity)?
        .build_initiator()
        .map_err(|_| NetError::Identity)?;
    raw.send(&[NOISE]).await?;
    let mut message = [0; 128];
    let len = handshake
        .write_message(&[], &mut message)
        .map_err(|_| NetError::InvalidFrame)?;
    raw.send(&message[..len]).await?;
    let reply = raw.receive(message.len()).await?;
    if reply == [0] {
        return Err(NetError::UnknownPeer);
    }
    let len = handshake
        .read_message(&reply, &mut message)
        .map_err(|_| NetError::UnexpectedDevice)?;
    // A legacy one-byte rejection above cannot authorize removal of local data.
    // This byte is inside the Noise response authenticated by the pinned key.
    if len == 1 && message[0] == 0 {
        return Ok(None);
    }
    if len != 0 {
        return Err(NetError::InvalidFrame);
    }
    handshake
        .into_transport_mode()
        .map(Some)
        .map_err(|_| NetError::InvalidFrame)
}

async fn handshake_incoming(raw: &mut Raw, shared: &Shared) -> Result<(TransportState, Pin)> {
    let mut handshake = snow::Builder::new(noise_params()?)
        .local_private_key(shared.secret.secret.as_ref())
        .map_err(|_| NetError::Identity)?
        .build_responder()
        .map_err(|_| NetError::Identity)?;
    let mut message = [0; 128];
    let hello = raw.receive(message.len()).await?;
    let len = handshake
        .read_message(&hello, &mut message)
        .map_err(|_| NetError::UnexpectedDevice)?;
    if len != 0 {
        return Err(NetError::InvalidFrame);
    }
    let key = handshake.get_remote_static().ok_or(NetError::UnknownPeer)?;
    let pin = shared.get_pin(key);
    let payload: &[u8] = if pin.is_ok() { &[] } else { &[0] };
    let len = handshake
        .write_message(payload, &mut message)
        .map_err(|_| NetError::InvalidFrame)?;
    raw.send(&message[..len]).await?;
    let pin = pin?;
    let transport = handshake
        .into_transport_mode()
        .map_err(|_| NetError::InvalidFrame)?;
    Ok((transport, pin))
}

pub(crate) async fn incoming(raw: &mut Raw, addr: SocketAddr, shared: &Shared) -> Result<()> {
    let (noise, pin) = handshake_incoming(raw, shared).await?;
    let outcome = sync_incoming(&mut Wire { raw, noise }, addr, shared, &pin).await;
    shared.finish_session(&pin, outcome, raw.counts(), false);
    outcome
}

async fn sync_incoming(
    wire: &mut Wire<'_>,
    addr: SocketAddr,
    shared: &Shared,
    pin: &Pin,
) -> Result<()> {
    let hello = wire.receive_control().await?;
    shared.check_pin(pin)?;
    if matches!(
        hello,
        Control::Bye {
            reason: Bye::Unpaired
        }
    ) {
        shared.unpin(pin.id(), true)?;
        shared.finish_forget(pin.id())?;
        return wire
            .send_control(Control::Bye {
                reason: Bye::Unpaired,
            })
            .await;
    }
    let remote_revision = check_hello(wire, addr, shared, pin, hello, true).await?;
    let local_revision = shared.store.local_revision()?;
    wire.send_control(Control::Hello {
        meta: shared.local.meta.clone(),
        revision: local_revision,
    })
    .await?;
    receive_delta(wire, shared, pin, remote_revision).await?;
    send_delta(wire, shared, pin, local_revision).await
}

pub(crate) async fn outgoing(
    raw: &mut Raw,
    addr: SocketAddr,
    shared: &Shared,
    pin: &Pin,
) -> Result<()> {
    let Some(noise) = handshake_outgoing(raw, shared, pin).await? else {
        shared.check_pin(pin)?;
        shared.unpin(pin.id(), true)?;
        return shared.finish_forget(pin.id());
    };
    let mut wire = Wire { raw, noise };
    shared.check_pin(pin)?;
    let local_revision = shared.store.local_revision()?;
    wire.send_control(Control::Hello {
        meta: shared.local.meta.clone(),
        revision: local_revision,
    })
    .await?;
    let hello = wire.receive_control().await?;
    let remote_revision = check_hello(&mut wire, addr, shared, pin, hello, false).await?;
    send_delta(&mut wire, shared, pin, local_revision).await?;
    receive_delta(&mut wire, shared, pin, remote_revision).await
}

pub(crate) async fn revoke(raw: &mut Raw, shared: &Shared, pin: &Pin) -> Result<()> {
    let Some(noise) = handshake_outgoing(raw, shared, pin).await? else {
        return Ok(());
    };
    let mut wire = Wire { raw, noise };
    wire.send_control(Control::Bye {
        reason: Bye::Unpaired,
    })
    .await?;
    match wire.receive_control().await? {
        Control::Bye {
            reason: Bye::Unpaired,
        } => Ok(()),
        _ => Err(NetError::InvalidFrame),
    }
}

async fn check_hello(
    wire: &mut Wire<'_>,
    mut addr: SocketAddr,
    shared: &Shared,
    pin: &Pin,
    hello: Control,
    incoming: bool,
) -> Result<u64> {
    let (meta, revision) = match hello {
        Control::Hello { meta, revision } => (meta, revision),
        Control::Bye {
            reason: Bye::Incompatible,
        } => return Err(NetError::ProtocolMismatch),
        _ => return Err(NetError::InvalidFrame),
    };
    if meta.id != pin.id() {
        return Err(NetError::UnexpectedDevice);
    }
    if meta.proto != shared.local.meta.proto {
        let _ = wire
            .send_control(Control::Bye {
                reason: Bye::Incompatible,
            })
            .await;
        return Err(NetError::ProtocolMismatch);
    }
    meta.validate()?;
    if incoming {
        addr.set_port(meta.port);
    }
    shared.update_peer(pin, meta, addr)?;
    Ok(revision)
}

async fn send_delta(wire: &mut Wire<'_>, shared: &Shared, pin: &Pin, revision: u64) -> Result<()> {
    let Control::Want { since_rev } = wire.receive_control().await? else {
        return Err(NetError::InvalidFrame);
    };
    shared.check_pin(pin)?;
    // The receiver only advertises a cursor after persisting its apply.
    // This also recovers an acknowledgement lost just before disconnect.
    if since_rev != 0 && since_rev <= revision && since_rev > shared.store.acked(pin.id())? {
        shared.store.set_acked(pin.id(), since_rev)?;
    }
    if since_rev >= revision {
        return wire.send_control(Control::Ack { rev: since_rev }).await;
    }
    let Some(bytes) = shared.build_push(pin, since_rev)? else {
        return wire.send_control(Control::Ack { rev: since_rev }).await;
    };
    wire.send(1, &bytes).await?;
    // A successful socket write can leave bytes queued in TCP buffers. Give
    // those bytes time to drain at the supported rate before requiring an ACK.
    let ack_wait =
        IO_TIMEOUT + Duration::from_millis(bytes.len() as u64 * 1000 / LINK_BYTES_PER_SECOND);
    let Control::Ack { rev } = wire.receive_control_with_timeout(ack_wait).await? else {
        return Err(NetError::InvalidFrame);
    };
    shared.check_pin(pin)?;
    // A commit may race the Hello and be included in the built delta.
    if rev < revision || rev > shared.store.local_revision()? {
        return Err(NetError::InvalidFrame);
    }
    if rev > shared.store.acked(pin.id())? {
        shared.store.set_acked(pin.id(), rev)?;
    }
    Ok(())
}

async fn receive_delta(
    wire: &mut Wire<'_>,
    shared: &Shared,
    pin: &Pin,
    revision: u64,
) -> Result<()> {
    let since_rev = shared.received_revision(pin)?;
    wire.send_control(Control::Want { since_rev }).await?;
    match wire.receive().await? {
        Frame::Delta(bytes) if since_rev < revision && !bytes.is_empty() => {
            shared.check_pin(pin)?;
            let rev = shared.store.apply(pin.id(), &bytes)?;
            if rev < revision {
                return Err(NetError::InvalidFrame);
            }
            shared.record_applied(pin, rev)?;
            wire.send_control(Control::Ack { rev }).await
        }
        Frame::Control(Control::Ack { rev }) if rev == since_rev => Ok(()),
        _ => Err(NetError::InvalidFrame),
    }
}

#[cfg(test)]
pub(crate) mod test_connection {
    use super::*;

    pub(crate) async fn unknown(raw: &mut Raw, shared: &Shared, pin: &Pin) -> Result<()> {
        handshake_outgoing(raw, shared, pin)
            .await?
            .map(|_| ())
            .ok_or(NetError::UnknownPeer)
    }

    pub(crate) async fn version(
        raw: &mut Raw,
        shared: &Shared,
        pin: &Pin,
        proto: u16,
    ) -> Result<()> {
        let noise = handshake_outgoing(raw, shared, pin)
            .await?
            .ok_or(NetError::UnknownPeer)?;
        let mut wire = Wire { raw, noise };
        let mut meta = shared.local.meta.clone();
        meta.proto = proto;
        wire.send_control(Control::Hello { meta, revision: 0 })
            .await?;
        match wire.receive_control().await? {
            Control::Bye {
                reason: Bye::Incompatible,
            } => Err(NetError::ProtocolMismatch),
            _ => Err(NetError::InvalidFrame),
        }
    }

    pub(crate) async fn oversize(raw: &mut Raw, shared: &Shared, pin: &Pin) -> Result<()> {
        let noise = handshake_outgoing(raw, shared, pin)
            .await?
            .ok_or(NetError::UnknownPeer)?;
        let mut wire = Wire { raw, noise };
        let mut invalid = ((MAX_FRAME + 1) as u32).to_be_bytes().to_vec();
        invalid.push(1);
        wire.write_record(&invalid, &mut [0; 64]).await
    }
}
