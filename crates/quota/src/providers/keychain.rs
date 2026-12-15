use zeroize::Zeroizing;

pub type Secret = Zeroizing<String>;
pub type SecretResult<T> = Result<T, &'static str>;

/// Implementations keep credential material outside the provider metadata store.
pub trait SecretStore: Send + Sync {
    fn get(&self, id: &str) -> SecretResult<Option<Secret>>;
    fn set(&self, id: &str, key: &str) -> SecretResult<()>;
    fn delete(&self, id: &str) -> SecretResult<()>;
}

pub struct OsKeychain;

/// Linux keeps keys in the Secret Service (GNOME Keyring, KWallet). Without one running,
/// or while it stays locked, keys can't be saved: Tokencup never falls back to a file.
/// The UI recognizes this message by its "Secret Service" wording.
pub const NO_SECRET_SERVICE: &str =
    "No unlocked Secret Service credential store (such as GNOME Keyring or KWallet) is available";

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod native {
    use super::*;
    use keyring::{Entry, Error};

    const CURRENT: &str = "dev.tokencup.app";
    const LEGACY: &str = "dev.ccpulse.app";

    fn read(
        current: &Entry,
        legacy: impl FnOnce() -> keyring::Result<Entry>,
    ) -> keyring::Result<Option<Secret>> {
        let result = match current.get_password() {
            Err(Error::NoEntry) => legacy()?.get_password(),
            other => other,
        };
        match result {
            Ok(key) => Ok(Some(Zeroizing::new(key))),
            Err(Error::NoEntry) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The message for a failed operation. Only the error kind is used, never its details.
    fn message(error: &Error, operation: &'static str) -> &'static str {
        match error {
            Error::NoStorageAccess(_) | Error::PlatformFailure(_) if cfg!(target_os = "linux") => {
                NO_SECRET_SERVICE
            }
            _ => operation,
        }
    }

    fn delete_both(mut delete: impl FnMut(&str) -> keyring::Result<()>) -> SecretResult<()> {
        let mut remove = |service| match delete(service) {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(error) => Err(error),
        };
        remove(CURRENT)
            .and(remove(LEGACY))
            .map_err(|error| message(&error, "Could not delete from the OS credential store"))
    }

    impl SecretStore for OsKeychain {
        fn get(&self, id: &str) -> SecretResult<Option<Secret>> {
            Entry::new(CURRENT, id)
                .and_then(|entry| read(&entry, || Entry::new(LEGACY, id)))
                .map_err(|error| message(&error, "Could not read from the OS credential store"))
        }
        fn set(&self, id: &str, key: &str) -> SecretResult<()> {
            Entry::new(CURRENT, id)
                .and_then(|entry| entry.set_password(key))
                .map_err(|error| message(&error, "Could not write to the OS credential store"))
        }
        fn delete(&self, id: &str) -> SecretResult<()> {
            delete_both(|service| Entry::new(service, id)?.delete_credential())
        }
    }

    #[test]
    fn provider_entries_prefer_current_and_delete_both() {
        use keyring::mock::MockCredential;
        let fake = || Entry::new_with_credential(Box::<MockCredential>::default());
        let current = fake();
        let old = || {
            let entry = fake();
            entry.set_password("old").unwrap();
            Ok(entry)
        };
        assert!(read(&current, old).unwrap().is_some_and(|s| *s == "old"));
        current.set_password("new").unwrap();
        assert!(read(&current, || Ok(fake()))
            .unwrap()
            .is_some_and(|s| *s == "new"));
        assert!(read(&current, old).unwrap().is_some_and(|s| *s == "new"));
        current
            .get_credential()
            .downcast_ref::<MockCredential>()
            .unwrap()
            .set_error(Error::BadEncoding(Vec::new()));
        assert!(read(&current, old).is_err());
        let legacy = old().unwrap();
        let remove = |service: &str| match service {
            CURRENT => current.delete_credential(),
            LEGACY => legacy.delete_credential(),
            _ => unreachable!(),
        };
        delete_both(remove).unwrap();
        assert!(matches!(current.get_password(), Err(Error::NoEntry)));
        assert!(matches!(legacy.get_password(), Err(Error::NoEntry)));
        delete_both(remove).unwrap();
        legacy.set_password("old").unwrap();
        current
            .get_credential()
            .downcast_ref::<MockCredential>()
            .unwrap()
            .set_error(Error::BadEncoding(Vec::new()));
        assert!(delete_both(remove).is_err());
        assert!(matches!(legacy.get_password(), Err(Error::NoEntry)));
    }

    #[test]
    fn missing_secret_service_is_named_only_on_linux() {
        let locked = Error::NoStorageAccess("locked".into());
        let offline = Error::PlatformFailure("no D-Bus".into());
        let fallback = "Could not write to the OS credential store";
        for error in [&locked, &offline] {
            let expected = if cfg!(target_os = "linux") {
                NO_SECRET_SERVICE
            } else {
                fallback
            };
            assert_eq!(message(error, fallback), expected);
        }
        assert_eq!(message(&Error::BadEncoding(Vec::new()), fallback), fallback);
        assert!(NO_SECRET_SERVICE.contains("Secret Service"));
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
impl SecretStore for OsKeychain {
    fn get(&self, _: &str) -> SecretResult<Option<Secret>> {
        Err("OS credential storage is unavailable on this platform")
    }

    fn set(&self, _: &str, _: &str) -> SecretResult<()> {
        Err("OS credential storage is unavailable on this platform")
    }

    fn delete(&self, _: &str) -> SecretResult<()> {
        Err("OS credential storage is unavailable on this platform")
    }
}
