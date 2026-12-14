use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::discovery::Announcement;
use crate::identity::{fingerprint, Identity, Meta, PublicIdentity};
use crate::pairing::Pairing;
use crate::{
    DeviceInfo, DeviceKind, DeviceLink, NetConfig, NetError, NetEvent, Result, SummaryStore,
};

pub(crate) const FIRST_RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(300);
pub(crate) const PUSH_INTERVAL: Duration = Duration::from_secs(60);
pub(crate) const REMOTE_UNPAIRED: &str = "已在对方取消配对";
const FORGET_FAILED: &str = "已解除配对，但未能清理同步数据";
const MAX_PEER_FILE: u64 = 1024 * 1024;
const MAX_DEVICES: usize = 256;
const MAX_SOURCES: usize = 8;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Peer {
    pub identity: PublicIdentity,
    pub address: SocketAddr,
    #[serde(default)]
    pub received_revision: u64,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    manual: BTreeSet<String>,
}

#[derive(Clone)]
pub(crate) struct Pin {
    pub peer: Arc<Peer>,
    generation: Arc<()>,
}

impl Pin {
    pub fn id(&self) -> &str {
        &self.peer.identity.meta.id
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    peers: BTreeMap<String, Peer>,
    #[serde(default)]
    pending_forget: BTreeSet<String>,
}

pub(crate) struct Shared {
    pub config: NetConfig,
    pub local: PublicIdentity,
    pub secret: Identity,
    pub store: Arc<dyn SummaryStore>,
    events: Box<dyn Fn(NetEvent) + Send + Sync>,
    path: PathBuf,
    inner: Mutex<State>,
    #[cfg(any(test, feature = "test-support"))]
    pub wakeups: std::sync::atomic::AtomicU64,
}

pub(crate) struct State {
    pub rows: BTreeMap<String, Row>,
    saved: Saved,
    pub pairing: Pairing,
}

pub(crate) struct Row {
    pub view: DeviceInfo,
    pub pin: Option<Pin>,
    pub sources: BTreeMap<String, Announcement>,
    pub manual: BTreeSet<String>,
    pub due: Option<Instant>,
    pub outgoing: bool,
    pub last_push: Option<Instant>,
    retry: Duration,
}

impl Row {
    fn new(view: DeviceInfo) -> Self {
        Self {
            view,
            pin: None,
            sources: BTreeMap::new(),
            manual: BTreeSet::new(),
            due: None,
            outgoing: false,
            last_push: None,
            retry: FIRST_RETRY,
        }
    }

    pub fn addresses(&self) -> Vec<SocketAddr> {
        let mut addresses = Vec::new();
        for address in self
            .sources
            .values()
            .rev()
            .flat_map(|source| &source.addresses)
        {
            if !addresses.contains(address) {
                addresses.push(*address);
            }
        }
        if let Some(pin) = &self.pin {
            if !addresses.contains(&pin.peer.address) {
                addresses.push(pin.peer.address);
            }
        }
        addresses
    }

    pub fn schedule(&mut self, due: Instant) {
        self.due = Some(self.due.map_or(due, |old| old.min(due)));
    }

    pub fn schedule_change(&mut self) {
        if self.pin.is_some()
            && (self.view.online || !self.manual.is_empty())
            && (self.retry == FIRST_RETRY || self.due.is_none())
        {
            self.schedule(self.push_due());
        }
    }

    pub fn push_due(&self) -> Instant {
        self.last_push
            .map_or_else(Instant::now, |last| last + PUSH_INTERVAL)
    }
}

impl Shared {
    pub fn new(
        config: NetConfig,
        secret: Identity,
        store: Arc<dyn SummaryStore>,
        events: Box<dyn Fn(NetEvent) + Send + Sync>,
        addr: SocketAddr,
    ) -> Result<Self> {
        let local = PublicIdentity {
            meta: Meta {
                id: config.device_id.clone(),
                name: config.device_name.clone(),
                kind: config.device_kind,
                app_version: config.app_version.clone(),
                time_zone: config.time_zone.clone(),
                proto: crate::PROTOCOL_MAJOR,
                port: addr.port(),
            },
            key: secret.public,
        };
        local.validate()?;
        let path = config.data_dir.join("netsync-peers.json");
        let mut saved = load(&path)?;
        let mut keys = BTreeSet::new();
        for (id, peer) in &saved.peers {
            peer.identity.validate()?;
            if id != &peer.identity.meta.id
                || *id == local.meta.id
                || peer.identity.key == local.key
                || !keys.insert(peer.identity.key)
                || saved.pending_forget.contains(id)
            {
                return Err(NetError::Identity);
            }
        }
        for id in &saved.pending_forget {
            store.forget(id)?;
        }
        if !saved.pending_forget.is_empty() {
            saved.pending_forget.clear();
            save(&path, &saved)?;
        }

        let mut rows = BTreeMap::new();
        for (id, peer) in &saved.peers {
            let mut row = Row::new(peer_view(peer));
            row.manual.clone_from(&peer.manual);
            row.pin = Some(Pin {
                peer: Arc::new(peer.clone()),
                generation: Arc::new(()),
            });
            row.schedule(Instant::now());
            rows.insert(id.clone(), row);
        }
        Ok(Self {
            config,
            local,
            secret,
            store,
            events,
            path,
            inner: Mutex::new(State {
                rows,
                saved,
                pairing: Pairing::default(),
            }),
            #[cfg(any(test, feature = "test-support"))]
            wakeups: std::sync::atomic::AtomicU64::new(0),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn devices(&self) -> Vec<DeviceInfo> {
        let mut local = view(&self.local.meta, DeviceLink::Local);
        local.fingerprint = Some(fingerprint(&self.local.key));
        local.online = true;
        std::iter::once(local)
            .chain(self.state().rows.values().map(|row| row.view.clone()))
            .collect()
    }

    pub fn event(&self, event: NetEvent) {
        (self.events)(event);
    }

    pub fn announce(
        &self,
        source: String,
        announcement: Announcement,
        manual: Option<String>,
    ) -> Result<DeviceInfo> {
        if announcement.id == self.local.meta.id || announcement.addresses.is_empty() {
            return Err(NetError::UnexpectedDevice);
        }
        let id = announcement.id.clone();
        let mut state = self.state();
        let new = !state.rows.contains_key(&id);
        if new && state.rows.len() >= MAX_DEVICES {
            return Err(NetError::Busy);
        }
        if let Some(pin) = state.rows.get(&id).and_then(|row| row.pin.clone()) {
            if announcement.fingerprint != fingerprint(&pin.peer.identity.key) {
                return Err(NetError::UnexpectedDevice);
            }
            if let Some(address) = &manual {
                self.remember_address(&mut state, &pin, address)?;
            }
        }
        let row = state
            .rows
            .entry(id.clone())
            .or_insert_with(|| Row::new(announcement.view()));
        if row.sources.len() >= MAX_SOURCES && !row.sources.contains_key(&source) {
            return Ok(row.view.clone());
        }
        let changed = row.sources.get(&source) != Some(&announcement);
        if let Some(address) = manual {
            row.manual.insert(address);
        }
        if changed || !row.view.online {
            let address = announcement.addresses.first().map(ToString::to_string);
            if row.pin.is_some() {
                if announcement.proto == self.local.meta.proto {
                    row.schedule(Instant::now());
                } else {
                    row.view.last_error = Some(NetError::ProtocolMismatch.to_string());
                }
            } else {
                row.view.name.clone_from(&announcement.name);
                row.view.fingerprint = Some(announcement.fingerprint.clone());
            }
            row.view.online = true;
            row.view.address = address;
            row.view.last_seen_ms = Some(epoch_ms());
            self.event(if new {
                NetEvent::Discovered(id)
            } else {
                NetEvent::Updated(id)
            });
        }
        row.sources.insert(source, announcement);
        Ok(row.view.clone())
    }

    pub fn lost(&self, source: &str) {
        self.state().rows.retain(|id, row| {
            if row.sources.remove(source).is_none() {
                return true;
            }
            if let Some(address) = row
                .sources
                .values()
                .find_map(|source| source.addresses.first())
            {
                row.view.address = Some(address.to_string());
                self.event(NetEvent::Updated(id.clone()));
                return true;
            }
            row.view.online = false;
            if row.manual.is_empty() {
                row.due = None;
            }
            self.event(NetEvent::Lost(id.clone()));
            row.pin.is_some() || row.view.last_error.as_deref() == Some(REMOTE_UNPAIRED)
        });
    }

    pub fn get_pin(&self, key: &[u8]) -> Result<Pin> {
        self.state()
            .rows
            .values()
            .filter_map(|row| row.pin.as_ref())
            .find(|pin| pin.peer.identity.key == key)
            .cloned()
            .ok_or(NetError::UnknownPeer)
    }

    pub fn check_pin(&self, pin: &Pin) -> Result<()> {
        pinned_row(&mut self.state(), pin).map(|_| ())
    }

    pub fn pair(
        &self,
        identity: PublicIdentity,
        address: SocketAddr,
        manual: Option<&str>,
    ) -> Result<Pin> {
        identity.validate()?;
        let id = identity.meta.id.clone();
        if id == self.local.meta.id || identity.key == self.local.key {
            return Err(NetError::UnexpectedDevice);
        }
        let mut state = self.state();
        if state
            .saved
            .peers
            .iter()
            .any(|(other_id, peer)| *other_id != id && peer.identity.key == identity.key)
        {
            return Err(NetError::UnexpectedDevice);
        }
        if let Some(pin) = state.rows.get(&id).and_then(|row| row.pin.clone()) {
            if pin.peer.identity.key != identity.key {
                return Err(NetError::UnexpectedDevice);
            }
            drop(state);
            self.update_peer(&pin, identity.meta, address)?;
            if let Some(manual) = manual {
                self.add_manual_address(&pin, manual)?;
            }
            return Ok(pin);
        }
        if state.saved.pending_forget.contains(&id) {
            drop(state);
            self.finish_forget(&id)?;
            state = self.state();
        }
        if state.saved.peers.len() >= MAX_DEVICES {
            return Err(NetError::Busy);
        }
        let mut peer = Peer {
            identity,
            address,
            received_revision: 0,
            manual: state
                .rows
                .get(&id)
                .map(|row| row.manual.clone())
                .unwrap_or_default(),
        };
        if let Some(manual) = manual.filter(|_| peer.manual.len() < MAX_SOURCES) {
            peer.manual.insert(manual.to_owned());
        }
        state.saved.peers.insert(id.clone(), peer.clone());
        if let Err(error) = save(&self.path, &state.saved) {
            state.saved.peers.remove(&id);
            return Err(error);
        }
        let pin = Pin {
            peer: Arc::new(peer.clone()),
            generation: Arc::new(()),
        };
        let row = state
            .rows
            .entry(id.clone())
            .or_insert_with(|| Row::new(peer_view(&peer)));
        row.sources
            .retain(|_, source| source.fingerprint == fingerprint(&peer.identity.key));
        row.view = peer_view(&peer);
        row.view.online = true;
        row.view.last_seen_ms = Some(epoch_ms());
        row.manual.clone_from(&peer.manual);
        row.pin = Some(pin.clone());
        self.event(NetEvent::Updated(id));
        Ok(pin)
    }

    pub fn unpin(&self, id: &str, remote: bool) -> Result<Option<Pin>> {
        let mut state = self.state();
        let Some(peer) = state.saved.peers.remove(id) else {
            return if state.saved.pending_forget.contains(id) {
                Ok(None)
            } else {
                Err(NetError::UnknownPeer)
            };
        };
        state.saved.pending_forget.insert(id.to_owned());
        if let Err(error) = save(&self.path, &state.saved) {
            state.saved.peers.insert(id.to_owned(), peer);
            state.saved.pending_forget.remove(id);
            return Err(error);
        }
        let row = state.rows.get_mut(id).ok_or(NetError::UnknownPeer)?;
        let pin = row.pin.take();
        row.due = None;
        row.outgoing = false;
        row.last_push = None;
        row.view.link = DeviceLink::Discovered;
        row.view.last_sync_ms = None;
        row.view.bytes_sent = None;
        row.view.bytes_received = None;
        row.view.last_error = remote.then(|| REMOTE_UNPAIRED.to_owned());
        self.event(NetEvent::Updated(id.to_owned()));
        Ok(pin)
    }

    pub fn finish_forget(&self, id: &str) -> Result<()> {
        let forgotten = self.store.forget(id);
        let mut state = self.state();
        let result = forgotten.and_then(|()| {
            state.saved.pending_forget.remove(id);
            save(&self.path, &state.saved).inspect_err(|_| {
                state.saved.pending_forget.insert(id.to_owned());
            })
        });
        if let Some(row) = state.rows.get_mut(id) {
            if let Err(error) = result {
                row.view.last_error = Some(format!("{FORGET_FAILED}。{error}，然后重启同步"));
            } else if row
                .view
                .last_error
                .as_deref()
                .is_some_and(|text| text.starts_with(FORGET_FAILED))
            {
                row.view.last_error = None;
            }
            self.event(NetEvent::Updated(id.to_owned()));
        }
        result
    }

    pub fn update_peer(&self, pin: &Pin, meta: Meta, address: SocketAddr) -> Result<()> {
        let mut state = self.state();
        let current = pinned_row(&mut state, pin)?
            .pin
            .as_ref()
            .ok_or(NetError::UnknownPeer)?
            .peer
            .as_ref();
        if current.address != address || current.identity.meta != meta {
            let mut next = current.clone();
            next.address = address;
            next.identity.meta = meta;
            self.update_saved_peer(&mut state, pin, next)?;
        }
        Ok(())
    }

    fn add_manual_address(&self, pin: &Pin, address: &str) -> Result<()> {
        let mut state = self.state();
        self.remember_address(&mut state, pin, address)?;
        let row = pinned_row(&mut state, pin)?;
        if row.manual.len() < MAX_SOURCES {
            row.manual.insert(address.to_owned());
        }
        Ok(())
    }

    fn remember_address(&self, state: &mut State, pin: &Pin, address: &str) -> Result<()> {
        let current = pinned_row(state, pin)?
            .pin
            .as_ref()
            .ok_or(NetError::UnknownPeer)?;
        if !current.peer.manual.contains(address) && current.peer.manual.len() < MAX_SOURCES {
            let mut next = (*current.peer).clone();
            next.manual.insert(address.to_owned());
            self.update_saved_peer(state, pin, next)?;
        }
        Ok(())
    }

    pub fn received_revision(&self, pin: &Pin) -> Result<u64> {
        let mut state = self.state();
        let row = pinned_row(&mut state, pin)?;
        Ok(row
            .pin
            .as_ref()
            .ok_or(NetError::UnknownPeer)?
            .peer
            .received_revision)
    }

    pub fn record_applied(&self, pin: &Pin, revision: u64) -> Result<()> {
        let mut state = self.state();
        let current = pinned_row(&mut state, pin)?
            .pin
            .as_ref()
            .ok_or(NetError::UnknownPeer)?
            .peer
            .as_ref();
        if current.received_revision < revision {
            let mut next = current.clone();
            next.received_revision = revision;
            self.update_saved_peer(&mut state, pin, next)?;
        }
        Ok(())
    }

    fn update_saved_peer(&self, state: &mut State, pin: &Pin, next: Peer) -> Result<()> {
        let old = state.saved.peers.insert(pin.id().to_owned(), next.clone());
        if let Err(error) = save(&self.path, &state.saved) {
            if let Some(old) = old {
                state.saved.peers.insert(pin.id().to_owned(), old);
            }
            return Err(error);
        }
        let row = pinned_row(state, pin)?;
        let current = row.pin.as_mut().ok_or(NetError::UnknownPeer)?;
        row.view.name.clone_from(&next.identity.meta.name);
        row.view.kind = next.identity.meta.kind;
        row.view
            .app_version
            .clone_from(&next.identity.meta.app_version);
        row.view.time_zone.clone_from(&next.identity.meta.time_zone);
        row.view.address = Some(next.address.to_string());
        current.peer = Arc::new(next);
        Ok(())
    }

    pub fn build_push(&self, pin: &Pin, since: u64) -> Result<Option<Vec<u8>>> {
        {
            let mut state = self.state();
            let row = pinned_row(&mut state, pin)?;
            let due = row.push_due();
            if due > Instant::now() {
                row.schedule(due);
                return Ok(None);
            }
        }
        // Store calls are synchronous on the worker. No other session can run between
        // the eligibility check and the start of this send.
        let bytes = self.store.delta_since(pin.id(), since)?;
        if bytes.is_empty() {
            return Err(NetError::Summary);
        }
        pinned_row(&mut self.state(), pin)?.last_push = Some(Instant::now());
        Ok(Some(bytes))
    }

    pub fn finish_session(
        &self,
        pin: &Pin,
        outcome: Result<()>,
        bytes: (u64, u64),
        outgoing: bool,
    ) {
        let mut state = self.state();
        let Ok(row) = pinned_row(&mut state, pin) else {
            return;
        };
        if outgoing {
            row.outgoing = false;
        }
        row.view.bytes_sent = Some(row.view.bytes_sent.unwrap_or(0).saturating_add(bytes.0));
        row.view.bytes_received =
            Some(row.view.bytes_received.unwrap_or(0).saturating_add(bytes.1));
        match outcome {
            Ok(()) => {
                let now = epoch_ms();
                row.view.last_seen_ms = Some(now);
                row.view.last_sync_ms = Some(now);
                row.view.online = true;
                row.view.last_error = None;
                row.retry = FIRST_RETRY;
            }
            Err(error) => {
                row.view.last_error = Some(error.to_string());
                if outgoing
                    && matches!(
                        error,
                        NetError::Unreachable
                            | NetError::Timeout
                            | NetError::Busy
                            | NetError::Summary
                            | NetError::Persistence
                    )
                {
                    row.view.online = row.sources.keys().any(|source| source.starts_with("mdns:"));
                    if row.view.online || !row.manual.is_empty() {
                        let due = Instant::now() + row.retry;
                        row.due = Some(row.due.map_or(due, |pending| pending.max(due)));
                        row.retry = (row.retry * 2).min(MAX_RETRY);
                    }
                }
            }
        }
        self.event(NetEvent::Updated(pin.id().to_owned()));
    }
}

fn pinned_row<'a>(state: &'a mut State, pin: &Pin) -> Result<&'a mut Row> {
    state
        .rows
        .get_mut(pin.id())
        .filter(|row| {
            row.pin
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(&current.generation, &pin.generation))
        })
        .ok_or(NetError::UnknownPeer)
}

pub(crate) fn view(meta: &Meta, link: DeviceLink) -> DeviceInfo {
    DeviceInfo {
        id: meta.id.clone(),
        name: meta.name.clone(),
        kind: meta.kind,
        link,
        online: false,
        last_sync_ms: None,
        last_seen_ms: None,
        address: None,
        app_version: meta.app_version.clone(),
        time_zone: meta.time_zone.clone(),
        fingerprint: None,
        bytes_sent: None,
        bytes_received: None,
        overlapping_sessions: None,
        last_error: None,
    }
}

pub(crate) fn discovery_view(id: &str, name: &str, proto: u16, port: u16) -> Result<DeviceInfo> {
    let meta = Meta {
        id: id.to_owned(),
        name: name.to_owned(),
        kind: DeviceKind::Unknown,
        app_version: None,
        time_zone: None,
        proto,
        port,
    };
    meta.validate()?;
    Ok(view(&meta, DeviceLink::Discovered))
}

fn peer_view(peer: &Peer) -> DeviceInfo {
    let mut row = view(&peer.identity.meta, DeviceLink::Paired);
    row.address = Some(peer.address.to_string());
    row.fingerprint = Some(fingerprint(&peer.identity.key));
    row.bytes_sent = Some(0);
    row.bytes_received = Some(0);
    row
}

pub(crate) fn epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| elapsed.as_millis().try_into().ok())
        .unwrap_or(0)
}

pub(crate) fn allowed(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            ip.is_loopback() || ip.is_private() || matches!(ip.octets(), [100, 64..=127, _, _])
        }
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(ip) => allowed(ip.into()),
            None => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
        },
    }
}

fn load(path: &Path) -> Result<Saved> {
    match File::open(path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(MAX_PEER_FILE + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| NetError::Persistence)?;
            if bytes.len() as u64 > MAX_PEER_FILE {
                return Err(NetError::Persistence);
            }
            serde_json::from_slice(&bytes).map_err(|_| NetError::Persistence)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Saved::default()),
        Err(_) => Err(NetError::Persistence),
    }
}

fn save(path: &Path, saved: &Saved) -> Result<()> {
    let dir = path.parent().ok_or(NetError::Persistence)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|_| NetError::Persistence)?;
    serde_json::to_writer(temp.as_file_mut(), saved).map_err(|_| NetError::Persistence)?;
    temp.flush()
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|_| NetError::Persistence)?;
    temp.persist(path).map_err(|_| NetError::Persistence)?;
    #[cfg(unix)]
    let _ = File::open(dir).and_then(|file| file.sync_all());
    Ok(())
}
