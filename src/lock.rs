//! `lock.toml`: what is installed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::defs::Kind;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Lock {
    #[serde(default)]
    pub pkgs: BTreeMap<String, Entry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Raw", into = "Raw")]
pub struct Entry {
    pub version: String,
    pub pinned: bool,
    /// The release file it was installed from.
    pub file: String,
    /// Symlinks created in `bins/`.
    pub bins: Vec<String>,
    /// Where it was put.
    pub place: Place,
}

/// Where an installed program is: a command-line program in `pkgs/`, or a desktop
/// app at the full path boy copied it to.
#[derive(Debug, Clone, PartialEq)]
pub enum Place {
    Pkgs,
    App(PathBuf),
}

impl Entry {
    /// The path of the app, or `None` for a command-line program.
    pub fn app(&self) -> Option<&Path> {
        match &self.place {
            Place::Pkgs => None,
            Place::App(path) => Some(path),
        }
    }
}

/// An entry as it is written in `lock.toml`: an app has `kind = "app"` and `path`.
#[derive(Serialize, Deserialize)]
struct Raw {
    version: String,
    #[serde(default)]
    pinned: bool,
    file: String,
    bins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<Kind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<PathBuf>,
}

impl TryFrom<Raw> for Entry {
    type Error = String;

    fn try_from(raw: Raw) -> Result<Self, String> {
        let place = match (raw.kind, raw.path) {
            (Some(Kind::App), Some(path)) => Place::App(path),
            (Some(Kind::App), None) => {
                return Err(
                    "an app without `path`; add the path of its `.app` (check lock.toml)".into(),
                );
            }
            _ => Place::Pkgs,
        };
        Ok(Self {
            version: raw.version,
            pinned: raw.pinned,
            file: raw.file,
            bins: raw.bins,
            place,
        })
    }
}

impl From<Entry> for Raw {
    fn from(entry: Entry) -> Self {
        let (kind, path) = match entry.place {
            Place::Pkgs => (None, None),
            Place::App(path) => (Some(Kind::App), Some(path)),
        };
        Self {
            version: entry.version,
            pinned: entry.pinned,
            file: entry.file,
            bins: entry.bins,
            kind,
            path,
        }
    }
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
        assert_eq!(lock.pkgs["jq"].place, Place::Pkgs);

        let mut app = lock.pkgs["jq"].clone();
        app.place = Place::App("/Applications/Zed.app".into());
        lock.pkgs.insert("zed".into(), app.clone());
        lock.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("kind = \"app\""), "{text}");
        assert_eq!(text.matches("kind").count(), 1, "{text}");
        assert_eq!(Lock::load(&path).unwrap().pkgs["zed"], app);

        // An app without its path is a broken lock, not a program.
        std::fs::write(
            &path,
            format!(
                "{text}\n[pkgs.bad]\nversion = \"1\"\nfile = \"x\"\nbins = []\nkind = \"app\"\n"
            ),
        )
        .unwrap();
        let err = format!("{:#}", Lock::load(&path).unwrap_err());
        assert!(err.contains("an app without `path`"), "{err}");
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
            place: Place::Pkgs,
        };
        let mut lock = Lock::default();
        lock.pkgs.insert("jq".into(), entry.clone());
        lock.save(&path).unwrap();
        assert_eq!(Lock::load(&path).unwrap().pkgs["jq"], entry);
    }
}
