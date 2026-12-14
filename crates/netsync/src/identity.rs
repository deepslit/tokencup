use blake2::{Blake2s256, Digest};
use serde::{Deserialize, Serialize};
use snow::params::{DHChoice, NoiseParams};
use snow::resolvers::{CryptoResolver, DefaultResolver};
use zeroize::Zeroizing;

use crate::{DeviceKind, KeyStorage, NetConfig, NetError, Result};

pub(crate) const NOISE_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
const KEY_TARGET: &str = "tokencup:device-key";

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Meta {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub app_version: Option<String>,
    pub time_zone: Option<String>,
    pub proto: u16,
    pub port: u16,
}

impl Meta {
    pub fn validate(&self) -> Result<()> {
        if self.port == 0
            || self.proto == 0
            || self.id.is_empty()
            || self.id.len() > 55
            || !self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || !valid_label(&self.name, 120)
            || self
                .app_version
                .as_ref()
                .is_some_and(|text| !valid_label(text, 80))
            || self
                .time_zone
                .as_ref()
                .is_some_and(|text| !valid_label(text, 80))
        {
            return Err(NetError::Identity);
        }
        Ok(())
    }
}

fn valid_label(text: &str, max_bytes: usize) -> bool {
    !text.is_empty() && text.len() <= max_bytes && !text.chars().any(char::is_control)
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct PublicIdentity {
    pub meta: Meta,
    pub key: [u8; 32],
}

impl PublicIdentity {
    pub fn validate(&self) -> Result<()> {
        self.meta.validate()?;
        // Reject low-order X25519 points before allowing a key to be pinned.
        let mut dh = DefaultResolver
            .resolve_dh(&DHChoice::Curve25519)
            .ok_or(NetError::Identity)?;
        dh.set(&[0x59; 32]);
        let mut shared = [0; 32];
        if dh.dh(&self.key, &mut shared).is_err() || shared == [0; 32] {
            return Err(NetError::Identity);
        }
        Ok(())
    }
}

pub(crate) struct Identity {
    pub secret: Zeroizing<[u8; 32]>,
    pub public: [u8; 32],
}

impl Identity {
    pub fn load(config: &NetConfig) -> Result<(Self, KeyStorage)> {
        let (secret, storage) = load_secret(config)?;
        Ok((Self::from_secret(secret)?, storage))
    }

    pub fn from_secret(secret: Zeroizing<[u8; 32]>) -> Result<Self> {
        let mut dh = DefaultResolver
            .resolve_dh(&DHChoice::Curve25519)
            .ok_or(NetError::Identity)?;
        dh.set(secret.as_ref());
        let public = dh.pubkey().try_into().map_err(|_| NetError::Identity)?;
        Ok(Self { secret, public })
    }
}

pub(crate) fn fingerprint(key: &[u8; 32]) -> String {
    let hash = Blake2s256::digest(key);
    let high = u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]]);
    let low = u32::from_be_bytes([hash[4], hash[5], hash[6], hash[7]]);
    format!("{high:08X}-{low:08X}")
}

pub(crate) fn noise_params() -> Result<NoiseParams> {
    NOISE_PATTERN.parse().map_err(|_| NetError::Identity)
}

fn generate_secret() -> Result<Zeroizing<[u8; 32]>> {
    let mut secret = Zeroizing::new([0; 32]);
    getrandom::fill(secret.as_mut()).map_err(|_| NetError::Randomness)?;
    Ok(secret)
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn read_keyring(
    entry: &keyring::Entry,
) -> std::result::Result<Option<Zeroizing<[u8; 32]>>, keyring::Error> {
    match entry.get_secret() {
        Ok(bytes) => {
            let bytes = Zeroizing::new(bytes);
            let mut secret = Zeroizing::new([0; 32]);
            if bytes.len() != secret.len() {
                return Err(keyring::Error::BadEncoding(Vec::new()));
            }
            secret.copy_from_slice(&bytes);
            Ok(Some(secret))
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn device_entry(service: &str, target: &str) -> keyring::Result<keyring::Entry> {
    #[cfg(windows)]
    return keyring::Entry::new_with_target(target, service, "device-key");
    #[cfg(not(windows))]
    keyring::Entry::new(service, target)
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn select_secret(
    current: &keyring::Entry,
    legacy: impl FnOnce() -> keyring::Result<keyring::Entry>,
    file: Option<&Zeroizing<[u8; 32]>>,
    marked: bool,
) -> keyring::Result<Result<Zeroizing<[u8; 32]>>> {
    let stored = match read_keyring(current)? {
        Some(secret) => Some(secret),
        None => read_keyring(&legacy()?)?,
    };
    if let Some(secret) = stored {
        if file.is_some_and(|stored| *stored != secret) {
            return Ok(Err(NetError::Identity));
        }
        return Ok(Ok(secret));
    }
    // A Linux marker means a native entry must already exist.
    if marked {
        return Ok(Err(NetError::Credentials));
    }
    let secret = match file.cloned().map_or_else(generate_secret, Ok) {
        Ok(secret) => secret,
        Err(error) => return Ok(Err(error)),
    };
    current.set_secret(secret.as_ref())?;
    Ok(Ok(secret))
}

#[test]
fn device_key_survives_rename_and_missing_native_storage() {
    use keyring::{mock::MockCredential, Entry};
    let fake = || Entry::new_with_credential(Box::<MockCredential>::default());
    let current = fake();
    let old = || {
        let entry = fake();
        entry.set_secret(&[7; 32]).unwrap();
        Ok(entry)
    };
    let key = select_secret(&current, old, None, true).unwrap().unwrap();
    assert!(*key == [7; 32]);
    assert!(read_keyring(&current).unwrap().is_none());
    assert!(select_secret(&current, || Ok(fake()), None, true)
        .unwrap()
        .is_err());
    current
        .get_credential()
        .downcast_ref::<MockCredential>()
        .unwrap()
        .set_error(keyring::Error::BadEncoding(Vec::new()));
    assert!(select_secret(&current, old, None, false).is_err());
    let file = Zeroizing::new([9; 32]);
    assert!(
        select_secret(&current, || Ok(fake()), Some(&file), false)
            .unwrap()
            .unwrap()
            == file
    );
    assert!(select_secret(&current, old, None, false).unwrap().unwrap() == file);
    let fresh = fake();
    let key = select_secret(&fresh, || Ok(fake()), None, false)
        .unwrap()
        .unwrap();
    assert!(read_keyring(&fresh).unwrap() == Some(key));
}

#[cfg(any(target_os = "linux", test))]
fn finish_native_storage(
    marker: &std::path::Path,
    fallback: Option<&std::path::Path>,
) -> Result<()> {
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(marker)
        .and_then(|file| file.sync_all())
        .map_err(|_| NetError::Persistence)?;
    if let Some(path) = fallback {
        std::fs::remove_file(path).map_err(|_| NetError::Persistence)?;
    }
    Ok(())
}

#[test]
fn native_storage_removes_only_a_known_fallback_after_marking() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("netsync-keyring");
    let fallback = dir.path().join("netsync-device-key");
    std::fs::write(&fallback, [1; 32]).unwrap();

    // A directory at the marker path forces the marker write to fail.
    std::fs::create_dir(&marker).unwrap();
    assert!(matches!(
        finish_native_storage(&marker, Some(&fallback)),
        Err(NetError::Persistence)
    ));
    assert!(fallback.is_file());
    std::fs::remove_dir(&marker).unwrap();

    finish_native_storage(&marker, None).unwrap();
    assert!(marker.is_file());
    assert!(fallback.is_file());
    finish_native_storage(&marker, Some(&fallback)).unwrap();
    assert!(marker.is_file());
    assert!(!fallback.try_exists().unwrap());
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn load_secret(config: &NetConfig) -> Result<(Zeroizing<[u8; 32]>, KeyStorage)> {
    #[cfg(target_os = "linux")]
    let fallback = config.data_dir.join("netsync-device-key");
    #[cfg(target_os = "linux")]
    let native_marker = config.data_dir.join("netsync-keyring");
    #[cfg(target_os = "linux")]
    let existing_file = linux_file::read(&fallback)?;
    #[cfg(not(target_os = "linux"))]
    let existing_file: Option<Zeroizing<[u8; 32]>> = None;
    #[cfg(not(target_os = "linux"))]
    let _ = config;

    #[cfg(target_os = "linux")]
    let marked = native_marker
        .try_exists()
        .map_err(|_| NetError::Persistence)?;
    #[cfg(not(target_os = "linux"))]
    let marked = false;

    let access = device_entry("dev.tokencup.app", KEY_TARGET).and_then(|entry| {
        select_secret(
            &entry,
            || device_entry("dev.ccpulse.app", "ccpulse:device-key"),
            existing_file.as_ref(),
            marked,
        )
    });
    match access {
        Ok(result) => {
            let secret = result?;
            #[cfg(target_os = "linux")]
            finish_native_storage(
                &native_marker,
                existing_file.as_ref().map(|_| fallback.as_path()),
            )?;
            Ok((secret, KeyStorage::OsCredentialStore))
        }
        Err(keyring::Error::BadEncoding(_)) => Err(NetError::Identity),
        #[cfg(target_os = "linux")]
        Err(keyring::Error::NoStorageAccess(_) | keyring::Error::PlatformFailure(_)) => {
            if marked {
                return Err(NetError::Credentials);
            }
            let secret = match existing_file {
                Some(secret) => secret,
                None => linux_file::create(&fallback)?,
            };
            Ok((secret, KeyStorage::LinuxFileFallback))
        }
        Err(_) => Err(NetError::Credentials),
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn load_secret(_: &NetConfig) -> Result<(Zeroizing<[u8; 32]>, KeyStorage)> {
    Err(NetError::Credentials)
}

#[cfg(target_os = "linux")]
mod linux_file {
    use std::fs::{self, File};
    use std::io::{self, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::*;

    pub(super) fn read(path: &Path) -> Result<Option<Zeroizing<[u8; 32]>>> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(NetError::Persistence),
        };
        if !metadata.is_file()
            || metadata.permissions().mode() & 0o777 != 0o600
            || metadata.len() != 32
        {
            return Err(NetError::Identity);
        }
        let mut secret = Zeroizing::new([0; 32]);
        File::open(path)
            .and_then(|mut file| file.read_exact(secret.as_mut()))
            .map_err(|_| NetError::Persistence)?;
        Ok(Some(secret))
    }

    pub(super) fn create(path: &Path) -> Result<Zeroizing<[u8; 32]>> {
        let dir = path.parent().ok_or(NetError::Persistence)?;
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|_| NetError::Persistence)?;
        let secret = generate_secret()?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .and_then(|()| file.write_all(secret.as_ref()))
            .and_then(|()| file.as_file().sync_all())
            .map_err(|_| NetError::Persistence)?;
        file.persist_noclobber(path)
            .map_err(|_| NetError::Persistence)?;
        File::open(dir)
            .and_then(|dir| dir.sync_all())
            .map_err(|_| NetError::Persistence)?;
        Ok(secret)
    }
}
