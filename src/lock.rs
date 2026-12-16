//! `lock.toml`: what is installed.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::defs::Type;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Lock {
    #[serde(default)]
    pub pkgs: BTreeMap<String, Entry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub version: String,
    #[serde(default)]
    pub pinned: bool,
    /// The release file it was installed from.
    pub file: String,
    /// Symlinks created in `bins/`.
    pub bins: Vec<String>,
    /// `app` for a desktop app; absent for a command-line program.
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<Type>,
    /// The full path of the `.app` boy copied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl Lock {
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("bad {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    /// Write through a temporary file so a crash never leaves a half-written lock.
    pub fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string_pretty(self)?)
            .with_context(|| format!("cannot write {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_lock_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            Lock::load(&dir.path().join("lock.toml"))
                .unwrap()
                .pkgs
                .is_empty()
        );
    }

    #[test]
    fn reads_a_lock_without_app_fields_and_keeps_them_when_present() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock.toml");
        std::fs::write(
            &path,
            "[pkgs.jq]\nversion = \"1.8.2\"\nfile = \"jq\"\nbins = [\"jq\"]\n",
        )
        .unwrap();
        let mut lock = Lock::load(&path).unwrap();
        assert_eq!(lock.pkgs["jq"].kind, None);
        assert_eq!(lock.pkgs["jq"].path, None);

        let mut app = lock.pkgs["jq"].clone();
        app.kind = Some(Type::App);
        app.path = Some("/Applications/Zed.app".into());
        lock.pkgs.insert("zed".into(), app.clone());
        lock.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("type = \"app\""), "{text}");
        assert_eq!(text.matches("type").count(), 1, "{text}");
        assert_eq!(Lock::load(&path).unwrap().pkgs["zed"], app);
    }

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock.toml");
        let entry = Entry {
            version: "1.8.2".into(),
            pinned: false,
            file: "jq-macos-amd64".into(),
            bins: vec!["jq".into()],
            kind: None,
            path: None,
        };
        let mut lock = Lock::default();
        lock.pkgs.insert("jq".into(), entry.clone());
        lock.save(&path).unwrap();
        assert_eq!(Lock::load(&path).unwrap().pkgs["jq"], entry);
    }
}
