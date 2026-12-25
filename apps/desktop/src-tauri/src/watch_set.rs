use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use notify::{EventHandler, RecommendedWatcher, RecursiveMode, Watcher};
use notify_debouncer_full::file_id::{get_file_id, FileId};

/// One native registration per path for the lifetime of a dynamic watcher.
/// Call only on discovery or a directory change, never on a timer of its own.
pub(crate) struct WatchSet {
    watcher: RecommendedWatcher,
    mode: RecursiveMode,
    active: BTreeMap<PathBuf, Option<FileId>>,
}

impl WatchSet {
    pub(crate) fn new(mode: RecursiveMode, handler: impl EventHandler) -> notify::Result<Self> {
        Ok(Self {
            watcher: notify::recommended_watcher(handler)?,
            mode,
            active: BTreeMap::new(),
        })
    }

    /// Returns newly armed paths so callers can catch up after registration.
    pub(crate) fn reconcile(&mut self, wanted: BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
        let mut wanted: BTreeMap<_, _> = wanted
            .into_iter()
            .map(|path| {
                let id = get_file_id(&path).ok();
                (path, id)
            })
            .collect();

        // notify 8 on Windows replaces its bookkeeping on a second watch()
        // while the old read and its handles remain live. If identity changed
        // or is unavailable, explicitly retire the old registration first.
        self.active.retain(|path, id| {
            if id.is_some() && wanted.get(path) == Some(id) {
                wanted.remove(path);
                return true;
            }
            let _ = self.watcher.unwatch(path);
            false
        });
        let mut added = BTreeSet::new();
        for (path, id) in wanted {
            if self.watcher.watch(&path, self.mode).is_ok() {
                added.insert(path.clone());
                self.active.insert(path, id);
            } else {
                // Leave failed registrations out of active so discovery retries them.
                log::warn!("Could not watch a filesystem root");
            }
        }
        added
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[cfg(windows)]
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn refresh_reuses_roots_and_retries_only_missing_or_replaced_paths() {
        for mode in [RecursiveMode::Recursive, RecursiveMode::NonRecursive] {
            let dir = tempfile::tempdir().unwrap();
            let first = dir.path().join("first");
            let second = dir.path().join("second");
            fs::create_dir(&first).unwrap();
            let roots = BTreeSet::from([first.clone(), second.clone()]);
            let mut watches = WatchSet::new(mode, |_| {}).unwrap();
            assert_eq!(
                watches.reconcile(roots.clone()),
                BTreeSet::from([first.clone()])
            );
            fs::create_dir(&second).unwrap();
            assert_eq!(
                watches.reconcile(roots.clone()),
                BTreeSet::from([second.clone()])
            );
            for _ in 0..256 {
                assert!(watches.reconcile(roots.clone()).is_empty());
            }
            fs::rename(&first, dir.path().join("old")).unwrap();
            fs::create_dir(&first).unwrap();
            assert_eq!(
                watches.reconcile(roots.clone()),
                BTreeSet::from([first.clone()])
            );
            assert!(watches.reconcile(BTreeSet::from([second])).is_empty());
            assert_eq!(watches.active.len(), 1);
            assert_eq!(watches.reconcile(roots), BTreeSet::from([first]));
            watches.reconcile(BTreeSet::new());
            assert!(watches.active.is_empty());
        }
    }

    #[cfg(windows)]
    #[test]
    fn repeated_registration_keeps_native_notifications_bounded() {
        for mode in [RecursiveMode::Recursive, RecursiveMode::NonRecursive] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().to_owned();
            let (tx, rx) = mpsc::channel();
            let mut watches = WatchSet::new(mode, tx).unwrap();
            for _ in 0..257 {
                watches.reconcile(BTreeSet::from([root.clone()]));
            }
            fs::write(root.join("event.json"), "{}").unwrap();
            rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
            // Creation and last-write may arrive separately for a single write.
            let mut count = 1;
            while let Ok(event) = rx.recv_timeout(Duration::from_millis(100)) {
                event.unwrap();
                count += 1;
                assert!(count <= 8, "one write caused {count} updates");
            }
        }
    }
}
