use super::{read, replace, ProfilePath, Registration, Result};
use std::path::PathBuf;
use toml_edit::{DocumentMut, Item, TableLike};

const PRIVATE: &[&str] = &[
    "log_user_prompt",
    "log_agent_responses",
    "log_guardian_assessments",
    "log_sse_deltas",
];

fn block(url: &str) -> String {
    let mut text = format!(
        "\n[otel]\nexporter = {{ otlp-http = {{ endpoint = \"{url}\", protocol = \"json\" }} }}\n"
    );
    for key in PRIVATE {
        text.push_str(&format!("{key} = false\n"));
    }
    text
}

fn parse(input: &[u8]) -> Result<DocumentMut> {
    std::str::from_utf8(input)
        .map_err(|_| "profile")?
        .parse()
        .map_err(|_| "profile")
}

fn profile_override(doc: &DocumentMut) -> bool {
    doc.get("profiles")
        .and_then(Item::as_table_like)
        .is_some_and(|profiles| profiles.iter().any(|(_, p)| p.get("otel").is_some()))
}

pub(in crate::otel) struct Profile {
    path: ProfilePath,
    before: Option<Vec<u8>>,
    doc: DocumentMut,
    addition: Option<String>,
}

impl Profile {
    pub(super) fn load(path: PathBuf) -> Result<Self> {
        let path = ProfilePath::new(path)?;
        let before = read(&path.target)?;
        let doc = parse(before.as_deref().unwrap_or_default())?;
        Ok(Self {
            path,
            before,
            doc,
            addition: None,
        })
    }
    pub(super) fn install(&mut self, port: u16, path: &str) -> Result<Registration> {
        if self.doc.contains_key("otel") || profile_override(&self.doc) {
            return Err("conflict");
        }
        let url = format!("http://127.0.0.1:{port}{path}");
        self.addition = Some(block(&url));
        Ok(Registration::new(&self.path, port, &url, false))
    }
    pub(super) fn save(self) -> Result<()> {
        let mut next = self.before.clone().unwrap_or_default();
        next.extend_from_slice(self.addition.ok_or("profile")?.as_bytes());
        parse(&next)?;
        replace(&self.path, &self.before, &next)
    }

    fn exporter(&self) -> Option<&dyn TableLike> {
        self.doc
            .get("otel")?
            .get("exporter")?
            .get("otlp-http")?
            .as_table_like()
    }

    pub(super) fn active_path(&self, r: &Registration) -> Result<String> {
        let otel = self
            .doc
            .get("otel")
            .and_then(Item::as_table_like)
            .ok_or("conflict")?;
        let http = self.exporter().ok_or("conflict")?;
        if Registration::profile_id(&self.path) != r.profile
            || profile_override(&self.doc)
            || otel.len() != PRIVATE.len() + 1
            || PRIVATE
                .iter()
                .any(|k| otel.get(k).and_then(Item::as_bool) != Some(false))
            || otel
                .get("exporter")
                .and_then(Item::as_table_like)
                .is_none_or(|e| e.len() != 1)
            || http.len() != 2
            || http.get("protocol").and_then(Item::as_str) != Some("json")
        {
            return Err("conflict");
        }
        http.get("endpoint")
            .and_then(Item::as_str)
            .and_then(|url| r.owned_path(url))
            .ok_or("conflict")
    }

    pub(super) fn uninstall(mut self, r: &Registration) -> Result<()> {
        if Registration::profile_id(&self.path) != r.profile {
            return Err("conflict");
        }
        let Some(http) = self.exporter() else {
            return Ok(());
        };
        let Some(url) = http
            .get("endpoint")
            .and_then(Item::as_str)
            .filter(|url| r.owned_path(url).is_some())
        else {
            return Ok(());
        };
        // Never discard user-supplied headers or a replacement exporter.
        if http.len() != 2
            || http.get("protocol").and_then(Item::as_str) != Some("json")
            || self
                .doc
                .get("otel")
                .and_then(|o| o.get("exporter"))
                .and_then(Item::as_table_like)
                .is_none_or(|e| e.len() != 1)
        {
            return Err("conflict");
        }
        // Common case: restore exact bytes, including comments and CRLFs.
        if let Some(next) = self
            .before
            .as_deref()
            .and_then(|bytes| bytes.strip_suffix(block(url).as_bytes()))
        {
            if !parse(next)?.contains_key("otel") {
                return replace(&self.path, &self.before, next);
            }
        }
        // Codex may have appended settings or reformatted the managed block.
        let otel = self
            .doc
            .get_mut("otel")
            .and_then(Item::as_table_like_mut)
            .ok_or("conflict")?;
        otel.remove("exporter");
        for key in PRIVATE {
            if otel.get(key).and_then(Item::as_bool) == Some(false) {
                otel.remove(key);
            }
        }
        if otel.is_empty() {
            self.doc.remove("otel");
        }
        let next = self.doc.to_string();
        parse(next.as_bytes())?;
        replace(&self.path, &self.before, next.as_bytes())
    }
}
