use std::net::SocketAddr;
use std::time::Duration;

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use serde::{Deserialize, Serialize};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use tokio::time::{timeout, Instant};
use zeroize::Zeroizing;

use crate::identity::{fingerprint, PublicIdentity};
use crate::protocol::{decode, json, Raw, MAX_CONTROL, PAIR};
use crate::state::{epoch_ms, Pin, Shared};
use crate::{NetError, PairingCode, Result};

const VALIDITY: Duration = Duration::from_secs(120);
const LOCKOUT: Duration = Duration::from_secs(600);
const MAX_ATTEMPTS: u8 = 5;
const FAILURE_STATUS: u8 = 0x80;
const MAX_FAILURE_STATUS: u8 = FAILURE_STATUS + MAX_ATTEMPTS - 1;
const PAIR_TIMEOUT: Duration = Duration::from_secs(20);
const ROLE_JOINER: &[u8] = b"tokencup-pair-v1/joiner";
const ROLE_HOST: &[u8] = b"tokencup-pair-v1/host";

#[derive(Default)]
pub(crate) struct Pairing {
    active: Option<Offer>,
    locked: Option<Instant>,
    failed: u8,
    generation: u64,
    busy: bool,
}

struct Offer {
    code: Zeroizing<String>,
    expires: Instant,
}

struct Attempt {
    generation: u64,
    code: Zeroizing<String>,
}

impl Pairing {
    pub fn start(&mut self) -> Result<PairingCode> {
        self.start_at_wall_time(epoch_ms())
    }

    pub(crate) fn start_at_wall_time(&mut self, now_ms: i64) -> Result<PairingCode> {
        self.check_lock()?;
        let now = Instant::now();
        let code = generate_code()?;
        self.active = Some(Offer {
            code: code.clone(),
            expires: now + VALIDITY,
        });
        self.generation = self.generation.wrapping_add(1);
        Ok(PairingCode {
            code: code.to_string(),
            expires_ms: now_ms.saturating_add(120_000),
        })
    }

    pub fn cancel(&mut self) {
        self.active = None;
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn expires(&self) -> Option<Instant> {
        self.active.as_ref().map(|offer| offer.expires)
    }

    pub fn expire(&mut self) {
        if self.expires().is_some_and(|when| when <= Instant::now()) {
            self.cancel();
        }
    }

    fn check_lock(&mut self) -> Result<()> {
        if let Some(until) = self.locked {
            if until > Instant::now() {
                return Err(NetError::PairingLocked);
            }
            self.locked = None;
            self.failed = 0;
        }
        Ok(())
    }

    fn reserve(&mut self) -> Result<Attempt> {
        self.check_lock()?;
        self.expire();
        if self.busy {
            return Err(NetError::Busy);
        }
        let offer = self
            .active
            .as_ref()
            .filter(|offer| offer.expires > Instant::now())
            .ok_or(NetError::PairingClosed)?;
        self.busy = true;
        Ok(Attempt {
            generation: self.generation,
            code: offer.code.clone(),
        })
    }

    fn approve(&mut self, attempt: &Attempt) -> Result<()> {
        if attempt.generation != self.generation
            || self
                .active
                .as_ref()
                .is_none_or(|offer| offer.expires <= Instant::now())
        {
            return Err(NetError::PairingClosed);
        }
        self.failed = 0;
        self.cancel();
        Ok(())
    }

    fn finish(&mut self, result: Result<()>) {
        self.busy = false;
        if matches!(
            result,
            Err(NetError::PairingFailed
                | NetError::Timeout
                | NetError::Unreachable
                | NetError::OversizeFrame
                | NetError::InvalidFrame)
        ) {
            self.failed += 1;
            if self.failed >= MAX_ATTEMPTS {
                self.locked = Some(Instant::now() + LOCKOUT);
                self.cancel();
            }
        }
    }
}

fn generate_code() -> Result<Zeroizing<String>> {
    // Rejection sampling avoids modulo bias across the million possible codes.
    loop {
        let mut bytes = Zeroizing::new([0; 4]);
        getrandom::fill(bytes.as_mut()).map_err(|_| NetError::Randomness)?;
        let value = u32::from_le_bytes(*bytes);
        if value < 4_294_000_000 {
            return Ok(Zeroizing::new(format!("{:06}", value % 1_000_000)));
        }
    }
}

#[derive(Deserialize, Serialize)]
enum Status {
    Ready,
    Closed,
    Locked,
    Busy,
}

pub(crate) struct Expected {
    pub id: String,
    pub fingerprint: Option<String>,
}

pub(crate) async fn incoming(raw: &mut Raw, addr: SocketAddr, shared: &Shared) -> Result<()> {
    let attempt = shared.state().pairing.reserve();
    let attempt = match attempt {
        Ok(attempt) => attempt,
        Err(error) => {
            let status = match error {
                NetError::PairingLocked => Status::Locked,
                NetError::Busy => Status::Busy,
                _ => Status::Closed,
            };
            raw.send_json(&status).await?;
            return Err(error);
        }
    };
    let result = timeout(PAIR_TIMEOUT, accept(raw, addr, shared, &attempt))
        .await
        .unwrap_or(Err(NetError::Timeout));
    let remaining = {
        let mut state = shared.state();
        state.pairing.finish(result);
        MAX_ATTEMPTS.saturating_sub(state.pairing.failed)
    };
    if matches!(result, Err(NetError::PairingFailed)) {
        // The failed SPAKE exchange has no shared key. This status carries only
        // the retry count. Older joiners still reject it as a failed decrypt.
        let _ = raw.send(&[FAILURE_STATUS + remaining]).await;
    }
    result
}

async fn accept(
    raw: &mut Raw,
    mut addr: SocketAddr,
    shared: &Shared,
    attempt: &Attempt,
) -> Result<()> {
    raw.send_json(&Status::Ready).await?;
    let (spake, message) = start_spake(false, attempt.code.as_bytes());
    let peer = raw.receive(128).await?;
    raw.send(&message).await?;
    let cipher = finish_spake(spake, &peer)?;
    let identity: PublicIdentity = decode(&open(raw, &cipher, 0).await?)?;
    if identity.meta.proto != shared.local.meta.proto {
        seal(raw, &cipher, 1, &json(&shared.local)?).await?;
        return Err(NetError::ProtocolMismatch);
    }
    identity.validate()?;
    seal(raw, &cipher, 1, &json(&shared.local)?).await?;
    if open(raw, &cipher, 2).await? != [1] {
        return Err(NetError::PairingFailed);
    }
    addr.set_port(identity.meta.port);
    let approved = shared.state().pairing.approve(attempt);
    let result = approved.and_then(|()| shared.pair(identity, addr, None).map(|_| ()));
    // A correct code authenticates this final reply, including any rejection.
    let status = match result {
        Ok(()) => 1,
        Err(NetError::PairingClosed) => 2,
        Err(NetError::UnexpectedDevice) => 3,
        Err(NetError::Busy) => 4,
        Err(_) => 5,
    };
    seal(raw, &cipher, 3, &[status]).await?;
    result
}

pub(crate) async fn outgoing(
    raw: &mut Raw,
    addr: SocketAddr,
    shared: &Shared,
    code: &str,
    expected: Option<&Expected>,
    manual: Option<&str>,
) -> Result<Pin> {
    timeout(
        PAIR_TIMEOUT,
        join(raw, addr, shared, code, expected, manual),
    )
    .await
    .map_err(|_| NetError::Timeout)?
}

async fn join(
    raw: &mut Raw,
    addr: SocketAddr,
    shared: &Shared,
    code: &str,
    expected: Option<&Expected>,
    manual: Option<&str>,
) -> Result<Pin> {
    raw.send(&[PAIR]).await?;
    match raw.receive_json::<Status>().await? {
        Status::Ready => (),
        Status::Closed => return Err(NetError::PairingClosed),
        Status::Locked => return Err(NetError::PairingLocked),
        Status::Busy => return Err(NetError::Busy),
    }
    let (spake, message) = start_spake(true, code.as_bytes());
    raw.send(&message).await?;
    let cipher = finish_spake(spake, &raw.receive(128).await?)?;
    seal(raw, &cipher, 0, &json(&shared.local)?).await?;
    let identity: PublicIdentity = decode(&open(raw, &cipher, 1).await?)?;
    if identity.meta.proto != shared.local.meta.proto {
        return Err(NetError::ProtocolMismatch);
    }
    identity.validate()?;
    if identity.meta.id == shared.local.meta.id || identity.key == shared.local.key {
        return Err(NetError::UnexpectedDevice);
    }
    if expected.is_some_and(|expected| {
        expected.id != identity.meta.id
            || expected
                .fingerprint
                .as_ref()
                .is_some_and(|fp| *fp != fingerprint(&identity.key))
    }) {
        return Err(NetError::UnexpectedDevice);
    }
    seal(raw, &cipher, 2, &[1]).await?;
    match open(raw, &cipher, 3).await?.as_slice() {
        [1] => shared.pair(identity, addr, manual),
        [2] => Err(NetError::PairingClosed),
        [3] => Err(NetError::UnexpectedDevice),
        [4] => Err(NetError::Busy),
        [5] => Err(NetError::Persistence),
        _ => Err(NetError::PairingFailed),
    }
}

fn start_spake(joiner: bool, code: &[u8]) -> (Spake2<Ed25519Group>, Vec<u8>) {
    let password = Password::new(code);
    let a = Identity::new(ROLE_JOINER);
    let b = Identity::new(ROLE_HOST);
    if joiner {
        Spake2::start_a(&password, &a, &b)
    } else {
        Spake2::start_b(&password, &a, &b)
    }
}

fn finish_spake(spake: Spake2<Ed25519Group>, peer: &[u8]) -> Result<ChaCha20Poly1305> {
    let key = Zeroizing::new(spake.finish(peer).map_err(|_| NetError::PairingFailed)?);
    ChaCha20Poly1305::new_from_slice(&key).map_err(|_| NetError::PairingFailed)
}

async fn seal(raw: &mut Raw, cipher: &ChaCha20Poly1305, step: u8, bytes: &[u8]) -> Result<()> {
    let encrypted = cipher
        .encrypt(&nonce(step), bytes)
        .map_err(|_| NetError::PairingFailed)?;
    raw.send(&encrypted).await
}

async fn open(raw: &mut Raw, cipher: &ChaCha20Poly1305, step: u8) -> Result<Vec<u8>> {
    let encrypted = raw
        .receive(MAX_CONTROL + 16)
        .await
        .map_err(|error| match error {
            NetError::Unreachable => NetError::PairingFailed,
            other => other,
        })?;
    if matches!(step, 1 | 3) {
        if let [status @ FAILURE_STATUS..=MAX_FAILURE_STATUS] = encrypted.as_slice() {
            return Err(NetError::WrongCode(status - FAILURE_STATUS));
        }
    }
    cipher
        .decrypt(&nonce(step), encrypted.as_ref())
        .map_err(|_| NetError::PairingFailed)
}

fn nonce(step: u8) -> Nonce {
    // SPAKE2 produces a fresh key per exchange. Each directional step uses a distinct nonce.
    let mut bytes = [0; 12];
    bytes[11] = step;
    bytes.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn expires_at_two_minutes_and_unlocks_at_ten_minutes() {
        let mut pairing = Pairing::default();
        pairing.start().unwrap();
        tokio::time::advance(VALIDITY).await;
        pairing.expire();
        assert!(matches!(pairing.reserve(), Err(NetError::PairingClosed)));
        pairing.start().unwrap();
        for _ in 0..5 {
            assert!(pairing.reserve().is_ok());
            pairing.finish(Err(NetError::PairingFailed));
        }
        tokio::time::advance(LOCKOUT - Duration::from_millis(1)).await;
        assert!(matches!(pairing.start(), Err(NetError::PairingLocked)));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(pairing.start().is_ok());
    }
}
