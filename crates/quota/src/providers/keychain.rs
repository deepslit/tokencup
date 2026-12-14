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

#[cfg(any(windows, target_os = "macos"))]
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

    fn delete_both(mut delete: impl FnMut(&str) -> keyring::Result<()>) -> SecretResult<()> {
        let mut remove = |service| match delete(service) {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(error) => Err(error),
        };
        remove(CURRENT)
            .and(remove(LEGACY))
            .map_err(|_| "Could not delete from the OS credential store")
    }

    impl SecretStore for OsKeychain {
        fn get(&self, id: &str) -> SecretResult<Option<Secret>> {
            Entry::new(CURRENT, id)
                .and_then(|entry| read(&entry, || Entry::new(LEGACY, id)))
                .map_err(|_| "Could not read from the OS credential store")
        }
        fn set(&self, id: &str, key: &str) -> SecretResult<()> {
            Entry::new(CURRENT, id)
                .and_then(|entry| entry.set_password(key))
                .map_err(|_| "Could not write to the OS credential store")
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
}

#[cfg(not(any(windows, target_os = "macos")))]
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
