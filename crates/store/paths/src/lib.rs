//! App storage selection shared with clients that do not depend on SQLite.
use std::path::{Path, PathBuf};

pub const DATA_DIR_ENV: &str = "TOKENCUP_DATA_DIR";
const LEGACY_DB: &str = "ccpulse.db";
const DB: &str = "tokencup.db";

pub struct DataPaths {
    pub dir: PathBuf,
    pub db: PathBuf,
}

pub fn override_dir() -> Option<PathBuf> {
    override_from(|key| std::env::var_os(key).map(PathBuf::from))
}

fn override_from(mut get: impl FnMut(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    [DATA_DIR_ENV, "CCPULSE_DATA_DIR"]
        .into_iter()
        .filter_map(&mut get)
        .find(|path| !path.as_os_str().is_empty())
}

pub fn data_paths() -> Option<DataPaths> {
    resolve(override_dir(), dirs::data_dir)
}

pub fn default_data_dir() -> Option<PathBuf> {
    Some(data_paths()?.dir)
}

pub fn default_db_path() -> Option<PathBuf> {
    Some(data_paths()?.db)
}

impl DataPaths {
    pub fn in_dir(dir: PathBuf) -> Self {
        let db = existing(&dir).unwrap_or_else(|| dir.join(DB));
        Self { dir, db }
    }

    pub fn is_legacy_db(&self) -> bool {
        self.db.ends_with(LEGACY_DB)
    }
}

fn existing(dir: &Path) -> Option<PathBuf> {
    [DB, LEGACY_DB]
        .into_iter()
        .map(|name| dir.join(name))
        .find(|p| p.is_file())
}

// Leave both names in place. A log folder or webview profile alone is not a database.
fn resolve(custom: Option<PathBuf>, base: impl FnOnce() -> Option<PathBuf>) -> Option<DataPaths> {
    if let Some(dir) = custom {
        return Some(DataPaths::in_dir(dir));
    }
    let root = base()?;
    let dir = root.join("dev.tokencup.app");
    if let Some(db) = existing(&dir) {
        return Some(DataPaths { dir, db });
    }
    let old = root.join("dev.ccpulse.app");
    if let Some(db) = existing(&old) {
        return Some(DataPaths { dir: old, db });
    }
    Some(DataPaths {
        db: dir.join(DB),
        dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn directories_and_files_prefer_current_names() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let new = root.join("dev.tokencup.app");
        let old = root.join("dev.ccpulse.app");
        let pick = || resolve(None, || Some(root.to_owned())).unwrap().db;
        assert_eq!(pick(), new.join(DB));
        fs::create_dir(&old).unwrap();
        fs::write(old.join(LEGACY_DB), []).unwrap();
        assert_eq!(pick(), old.join(LEGACY_DB));
        fs::create_dir_all(new.join("logs")).unwrap();
        assert_eq!(pick(), old.join(LEGACY_DB));
        let start = std::time::Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(pick());
        }
        eprintln!("legacy selection mean {:?}", start.elapsed() / 1000);
        fs::write(old.join(DB), []).unwrap();
        assert_eq!(pick(), old.join(DB));
        fs::write(new.join(LEGACY_DB), []).unwrap();
        assert_eq!(pick(), new.join(LEGACY_DB));
        fs::write(new.join(DB), []).unwrap();
        assert_eq!(pick(), new.join(DB));
        fs::remove_dir_all(old).unwrap();
        assert_eq!(pick(), new.join(DB));
    }

    #[test]
    fn overrides_skip_empty_values_and_pin_the_directory() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::write(dir.join(LEGACY_DB), []).unwrap();
        for (new, old, expected) in [
            (None, None, None),
            (Some(""), Some(""), None),
            (Some("a"), None, Some("a")),
            (None, Some("b"), Some("b")),
            (Some(""), Some("b"), Some("b")),
            (Some("a"), Some("b"), Some("a")),
        ] {
            let actual = override_from(|key| {
                match key {
                    "TOKENCUP_DATA_DIR" => new,
                    "CCPULSE_DATA_DIR" => old,
                    _ => unreachable!(),
                }
                .map(PathBuf::from)
            });
            assert_eq!(actual, expected.map(PathBuf::from));
        }
        let choice = resolve(Some(dir.to_owned()), || None).unwrap();
        assert_eq!(choice.db, dir.join(LEGACY_DB));
        assert!(choice.is_legacy_db());
    }
}
