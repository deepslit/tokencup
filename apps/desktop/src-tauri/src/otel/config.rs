use super::{Result, Source};
mod codex;
use serde::{
    de::{Error, MapAccess, Visitor},
    Deserialize, Serialize,
};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const ENDPOINT: &str = "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT";
const OPTIONS: &[(&str, &str)] = &[
    ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
    ("OTEL_LOGS_EXPORTER", "otlp"),
    ("OTEL_EXPORTER_OTLP_LOGS_PROTOCOL", "http/json"),
    ("OTEL_METRICS_EXPORTER", "none"),
    ("OTEL_TRACES_EXPORTER", "none"),
    ("OTEL_LOG_USER_PROMPTS", "0"),
    ("OTEL_LOG_ASSISTANT_RESPONSES", "0"),
    ("OTEL_LOG_TOOL_DETAILS", "0"),
    ("OTEL_LOG_TOOL_CONTENT", "0"),
    ("OTEL_LOG_RAW_API_BODIES", "0"),
    ("OTEL_METRICS_INCLUDE_ACCOUNT_UUID", "false"),
    ("OTEL_METRICS_INCLUDE_REPOSITORY", "false"),
    ("OTEL_RESOURCE_INCLUDE_HOST", "0"),
];

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Registration {
    pub port: u16,
    #[serde(default)]
    pub cleanup_pending: bool,
    fingerprint: [u8; 32],
    had_env: bool,
    profile: [u8; 32],
}

impl Registration {
    fn new(profile: &ProfilePath, port: u16, endpoint: &str, had_env: bool) -> Self {
        Self {
            port,
            cleanup_pending: false,
            fingerprint: Sha256::digest(endpoint.as_bytes()).into(),
            had_env,
            profile: Self::profile_id(profile),
        }
    }
    fn profile_id(profile: &ProfilePath) -> [u8; 32] {
        Sha256::digest(profile.target.as_os_str().as_encoded_bytes()).into()
    }
    fn owned_path(&self, url: &str) -> Option<String> {
        let hash: [u8; 32] = Sha256::digest(url.as_bytes()).into();
        let path = url.strip_prefix(&format!("http://127.0.0.1:{}", self.port))?;
        (hash == self.fingerprint && path.starts_with("/tokencup/")).then(|| path.to_owned())
    }
}

pub(super) enum Settings {
    Claude(Profile),
    Codex(codex::Profile),
}

impl Settings {
    pub fn load(source: Source, path: PathBuf) -> Result<Self> {
        match source {
            Source::Claude => Profile::load(path).map(Self::Claude),
            Source::Codex => codex::Profile::load(path).map(Self::Codex),
        }
    }
    pub fn active_path(&self, r: &Registration) -> Result<String> {
        match self {
            Self::Claude(p) => p.active_path(r),
            Self::Codex(p) => p.active_path(r),
        }
    }
    pub fn install(&mut self, port: u16, path: &str) -> Result<Registration> {
        match self {
            Self::Claude(p) => p.install(port, path),
            Self::Codex(p) => p.install(port, path),
        }
    }
    pub fn save(self, r: &Registration) -> Result<()> {
        match self {
            Self::Claude(p) => p.save(r),
            Self::Codex(p) => p.save(),
        }
    }
    pub fn uninstall(self, r: &Registration) -> Result<()> {
        match self {
            Self::Claude(p) => p.uninstall(r),
            Self::Codex(p) => p.uninstall(r),
        }
    }
}

// Preserve unrelated values verbatim (including large numbers). Reject
// duplicate keys instead of silently choosing a setting to overwrite.
#[derive(Default, Serialize)]
#[serde(transparent)]
struct Object(BTreeMap<String, Box<RawValue>>);
impl<'de> Deserialize<'de> for Object {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Object;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("object")
            }
            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> std::result::Result<Object, M::Error> {
                let mut obj = Object::default();
                while let Some((k, v)) = map.next_entry()? {
                    if obj.0.insert(k, v).is_some() {
                        return Err(M::Error::custom("duplicate field"));
                    }
                }
                Ok(obj)
            }
        }
        d.deserialize_map(Fields)
    }
}
pub(super) struct Profile {
    path: ProfilePath,
    before: Option<Vec<u8>>,
    root: Object,
    env: Object,
    insertion: Option<(usize, String)>,
}

// Keep the destination fixed throughout a toggle, even if a profile link
// is redirected. Ordinary paths keep their original registration fingerprints.
struct ProfilePath {
    requested: PathBuf,
    target: PathBuf,
}

impl ProfilePath {
    fn new(requested: PathBuf) -> Result<Self> {
        let target = destination(&requested)?;
        Ok(Self { requested, target })
    }
}

fn destination(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().ok_or("profile")?;
    let meta = fs::symlink_metadata(parent).map_err(|_| "profile")?;
    if meta.is_dir() && !reparse_point(&meta) {
        return Ok(path.to_owned());
    }
    #[cfg(windows)]
    if meta.is_symlink() {
        return Ok(junction_target(parent)?.join(path.file_name().ok_or("profile")?));
    }
    #[cfg(unix)]
    if meta.is_symlink() {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid reads the process identity and takes no arguments.
        let user = unsafe { libc::geteuid() };
        if meta.uid() != user {
            return Err("profile");
        }
        // Resolve only the directory. The file still goes through the normal
        // no-link checks, including when the CLI hasn't created it yet.
        let resolved = fs::canonicalize(parent).map_err(|_| "profile")?;
        let dir = fs::symlink_metadata(&resolved).map_err(|_| "profile")?;
        if !dir.is_dir() || dir.uid() != user || dir.mode() & 0o022 != 0 {
            return Err("profile");
        }
        return Ok(resolved.join(path.file_name().ok_or("profile")?));
    }
    Err("profile")
}

fn reparse_point(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

#[cfg(windows)]
fn junction_target(parent: &Path) -> Result<PathBuf> {
    use std::path::{Component, Prefix};
    use windows::{
        core::HSTRING,
        Win32::Storage::FileSystem::{FindClose, FindFirstFileW, GetDriveTypeW, WIN32_FIND_DATAW},
    };
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xa0000003;
    const DRIVE_FIXED: u32 = 3;
    let mut data = WIN32_FIND_DATAW::default();
    let name = HSTRING::from(parent.as_os_str());
    // SAFETY: the search string and output buffer live through the call.
    // Close the returned search handle exactly once, before any further I/O.
    unsafe {
        let h = FindFirstFileW(&name, &mut data).map_err(|_| "profile")?;
        FindClose(h).map_err(|_| "profile")?;
    }
    if data.dwReserved0 != IO_REPARSE_TAG_MOUNT_POINT {
        return Err("profile");
    }
    let target = fs::read_link(parent).map_err(|_| "profile")?;
    let local_drive = |dir: &Path| {
        let Some(Component::Prefix(prefix)) = dir.components().next() else {
            return false;
        };
        let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
            return false;
        };
        let root = HSTRING::from(format!("{}:\\", char::from(drive)));
        // SAFETY: root is a live, null-terminated drive root.
        dir.is_absolute() && unsafe { GetDriveTypeW(&root) == DRIVE_FIXED }
    };
    if !local_drive(&target) {
        return Err("profile");
    }
    let resolved = fs::canonicalize(&target).map_err(|_| "profile")?;
    if !local_drive(&resolved)
        || !fs::symlink_metadata(&resolved).is_ok_and(|m| m.is_dir() && !reparse_point(&m))
    {
        return Err("profile");
    }
    Ok(resolved)
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(m)
            if m.is_file()
                && !reparse_point(&m)
                && m.len() <= 1_048_576
                && !m.permissions().readonly() =>
        {
            fs::read(path).map(Some).map_err(|_| "profile")
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        _ => Err("profile"),
    }
}
fn reserved(k: &str) -> bool {
    let key = k.to_ascii_uppercase();
    key.starts_with("OTEL_")
        || key.starts_with("CLAUDE_CODE_OTEL_")
        || key == "CLAUDE_CODE_ENABLE_TELEMETRY"
        || key == "CLAUDE_CODE_ENHANCED_TELEMETRY_BETA"
}
pub(super) fn inherited_conflict() -> bool {
    std::env::vars_os().any(|(name, _)| reserved(&name.to_string_lossy()))
}
impl Profile {
    pub fn load(path: PathBuf) -> Result<Self> {
        let path = ProfilePath::new(path)?;
        let before = read(&path.target)?;
        let root: Object =
            serde_json::from_slice(before.as_deref().unwrap_or(b"{}")).map_err(|_| "profile")?;
        let env = match root.0.get("env") {
            Some(raw) => serde_json::from_str(raw.get()).map_err(|_| "profile")?,
            None => Object::default(),
        };
        Ok(Self {
            path,
            before,
            root,
            env,
            insertion: None,
        })
    }

    // Insert a contiguous block inside the existing object. This also lets
    // disable restore the original bytes without saving a backup of secrets.
    fn block(&self, endpoint: &str, had_env: bool, empty: bool) -> Result<(usize, String)> {
        let original = self.before.as_deref().unwrap_or(b"{}");
        let target = if had_env {
            let top: BTreeMap<String, &RawValue> =
                serde_json::from_slice(original).map_err(|_| "profile")?;
            top.get("env").ok_or("conflict")?.get().as_bytes()
        } else {
            original
        };
        let offset = target.as_ptr() as usize - original.as_ptr() as usize
            + target.iter().rposition(|b| *b == b'}').ok_or("profile")?;
        let fields = OPTIONS
            .iter()
            .copied()
            .chain([(ENDPOINT, endpoint)])
            .collect::<BTreeMap<_, _>>();
        let json = serde_json::to_string(&fields).map_err(|_| "profile")?;
        let entries = if had_env {
            json[1..json.len() - 1].to_owned()
        } else {
            format!("\"env\":{json}")
        };
        let comma = if empty { "" } else { "," };
        Ok((offset, format!("{comma}{entries}")))
    }

    pub fn install(&mut self, port: u16, path: &str) -> Result<Registration> {
        if self.env.0.keys().any(|k| reserved(k)) || self.root.0.contains_key("otelHeadersHelper") {
            return Err("conflict");
        }
        let endpoint = format!("http://127.0.0.1:{port}{path}");
        let had_env = self.root.0.contains_key("env");
        let empty = if had_env {
            self.env.0.is_empty()
        } else {
            self.root.0.is_empty()
        };
        self.insertion = Some(self.block(&endpoint, had_env, empty)?);
        Ok(Registration::new(&self.path, port, &endpoint, had_env))
    }

    fn value(&self, key: &str) -> Option<String> {
        serde_json::from_str(self.env.0.get(key)?.get()).ok()
    }
    fn owned_path(&self, r: &Registration) -> Option<String> {
        r.owned_path(&self.value(ENDPOINT)?)
    }
    pub fn active_path(&self, r: &Registration) -> Result<String> {
        if Registration::profile_id(&self.path) != r.profile
            || self.root.0.contains_key("otelHeadersHelper")
            || self.env.0.keys().filter(|k| reserved(k)).count() != OPTIONS.len() + 1
            || OPTIONS
                .iter()
                .any(|(k, v)| self.value(k).as_deref() != Some(*v))
        {
            return Err("conflict");
        }
        self.owned_path(r).ok_or("conflict")
    }
    pub fn uninstall(mut self, r: &Registration) -> Result<()> {
        if Registration::profile_id(&self.path) != r.profile {
            return Err("conflict");
        }
        if self.owned_path(r).is_none() {
            // The user removed or replaced the destination. Leave their
            // current exporter untouched and just unregister our listener.
            return Ok(());
        }
        let endpoint = self.value(ENDPOINT).ok_or("conflict")?;
        self.env.0.remove(ENDPOINT);
        for &(k, v) in OPTIONS {
            if self.value(k).as_deref() == Some(v) {
                self.env.0.remove(k);
            }
        }
        let empty = if r.had_env {
            self.env.0.is_empty()
        } else {
            self.root.0.len() == 1
        };
        let (end, block) = self.block(&endpoint, r.had_env, empty)?;
        if let Some(bytes) = self.before.as_ref() {
            if bytes[..end].ends_with(block.as_bytes()) {
                let mut next = bytes.clone();
                next.drain(end - block.len()..end);
                return self.replace(&next);
            }
        }
        // Another program may have reformatted JSON or added unrelated keys.
        self.save(r)
    }
    pub fn save(mut self, r: &Registration) -> Result<()> {
        if let Some((at, block)) = self.insertion.take() {
            let mut next = self.before.as_deref().unwrap_or(b"{}").to_vec();
            next.splice(at..at, block.bytes());
            return self.replace(&next);
        }
        if self.env.0.is_empty() && !r.had_env {
            self.root.0.remove("env");
        } else {
            let env = serde_json::to_string_pretty(&self.env)
                .map_err(|_| "profile")?
                .replace('\n', "\n  ");
            self.root.0.insert(
                "env".into(),
                RawValue::from_string(env).map_err(|_| "profile")?,
            );
        }
        let mut next = serde_json::to_vec_pretty(&self.root).map_err(|_| "profile")?;
        next.push(b'\n');
        self.replace(&next)
    }
    fn replace(&self, next: &[u8]) -> Result<()> {
        if serde_json::from_slice::<Object>(next).is_err() {
            return Err("profile");
        }
        replace(&self.path, &self.before, next)
    }
}

fn replace(profile: &ProfilePath, before: &Option<Vec<u8>>, next: &[u8]) -> Result<()> {
    if next.len() > 1_048_576 {
        return Err("profile");
    }
    let path = &profile.target;
    if destination(&profile.requested)? != *path {
        return Err("conflict");
    }
    let mut tmp = NamedTempFile::new_in(path.parent().ok_or("profile")?).map_err(|_| "profile")?;
    tmp.write_all(next)
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| "profile")?;
    if destination(&profile.requested)? != *path || read(path)?.as_deref() != before.as_deref() {
        return Err("conflict");
    }
    if before.is_none() {
        tmp.persist_noclobber(path)
    } else {
        tmp.persist(path)
    }
    .map_err(|_| "profile")?;
    Ok(())
}
