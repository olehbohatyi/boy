//! `lock.toml`: what is installed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::defs::Kind;
use crate::talk::show;

/// Each program in a table of its own name, `[jq]`.
#[derive(Debug, Clone, Default)]
pub struct Lock {
    pub pkgs: BTreeMap<String, Entry>,
}

/// The form boy 0.8.6 and older wrote: every program under `[pkgs.<name>]`.
#[derive(Deserialize)]
struct Old {
    #[serde(default)]
    pkgs: BTreeMap<String, Entry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Raw", into = "Raw")]
pub struct Entry {
    pub version: String,
    pub keep: Keep,
    /// The release file it was installed from.
    pub file: String,
    /// Symlinks created in `bins/`.
    pub bins: Vec<String>,
    /// Where it was put.
    pub place: Place,
}

/// Whether `boy u` leaves this version alone (`boy i <name>@<version>`).
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Keep {
    /// It updates as usual.
    #[default]
    No,
    /// Kept, and nothing is said about newer versions.
    Quiet,
    /// Kept, and `boy u` tells about each newer version once: the last one it told about.
    Tell(Option<String>),
}

impl Keep {
    pub fn is_on(&self) -> bool {
        *self != Self::No
    }

    /// What a result says after the version.
    pub fn mark(&self) -> &'static str {
        if self.is_on() { " (keep)" } else { "" }
    }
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
    /// `version` before boy 0.9.0.
    #[serde(alias = "version")]
    vers: String,
    /// Written only when it is true. `pinned` before boy 0.8.7.
    #[serde(default, alias = "pinned", skip_serializing_if = "std::ops::Not::not")]
    keep: bool,
    /// Written only when it is true, and only with `keep`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    tell: bool,
    /// The last version `boy u` told about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    said: Option<String>,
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
        let keep = match (raw.keep, raw.tell) {
            (false, _) => Keep::No,
            (true, false) => Keep::Quiet,
            (true, true) => Keep::Tell(raw.said),
        };
        Ok(Self {
            version: raw.vers,
            keep,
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
        let (keep, tell, said) = match entry.keep {
            Keep::No => (false, false, None),
            Keep::Quiet => (true, false, None),
            Keep::Tell(said) => (true, true, said),
        };
        Self {
            vers: entry.version,
            keep,
            tell,
            said,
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
            Ok(text) => Self::parse(&text).with_context(|| format!("bad {}", show(path))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", show(path))),
        }
    }

    /// Read the text of `lock.toml`, in the form of today or of boy 0.8.6 and older.
    fn parse(text: &str) -> Result<Self> {
        let table: toml::Table = toml::from_str(text)?;
        // The old form has one table `pkgs` holding the programs; a program named
        // `pkgs` in the new form has its own version.
        let is_program = |t: &toml::Table| {
            ["vers", "version"]
                .iter()
                .any(|key| t.get(*key).is_some_and(|v| v.is_str()))
        };
        let old = matches!(table.get("pkgs"), Some(toml::Value::Table(t)) if !is_program(t));
        let pkgs = if old {
            toml::from_str::<Old>(text)?.pkgs
        } else {
            toml::from_str(text)?
        };
        Ok(Self { pkgs })
    }

    /// Write through a temporary file so a crash never leaves a half-written lock.
    pub fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string_pretty(&self.pkgs)?)
            .with_context(|| format!("cannot write {}", show(&tmp)))?;
        std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", show(path)))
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
            "[jq]\nversion = \"1.8.2\"\nfile = \"jq\"\nbins = [\"jq\"]\n",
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
            format!("{text}\n[bad]\nversion = \"1\"\nfile = \"x\"\nbins = []\nkind = \"app\"\n"),
        )
        .unwrap();
        let err = format!("{:#}", Lock::load(&path).unwrap_err());
        assert!(err.contains("an app without `path`"), "{err}");
    }

    #[test]
    fn reads_the_old_form_and_writes_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock.toml");
        std::fs::write(
            &path,
            "[pkgs.jq]\nversion = \"1.7.1\"\npinned = true\nfile = \"jq\"\nbins = [\"jq\"]\n\n\
             [pkgs.zed]\nversion = \"1.33.0\"\npinned = false\nfile = \"Zed.dmg\"\n\
             bins = [\"zed\"]\nkind = \"app\"\npath = \"/Applications/Zed.app\"\n",
        )
        .unwrap();
        let lock = Lock::load(&path).unwrap();
        // Kept before boy could tell about newer versions: it stays quiet.
        assert_eq!(lock.pkgs["jq"].keep, Keep::Quiet);
        assert_eq!(lock.pkgs["zed"].keep, Keep::No);
        assert_eq!(
            lock.pkgs["zed"].app(),
            Some(Path::new("/Applications/Zed.app"))
        );

        lock.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("[jq]\n"), "{text}");
        assert!(
            text.contains("\n[zed]\n") && text.contains("keep = true"),
            "{text}"
        );
        assert!(!text.contains("pkgs") && !text.contains("pinned"), "{text}");
        assert!(
            text.contains("vers = \"1.7.1\"") && !text.contains("version"),
            "{text}"
        );
        // `keep` is there only for the program that is kept.
        assert_eq!(text.matches("keep").count(), 1, "{text}");
        assert_eq!(Lock::load(&path).unwrap().pkgs, lock.pkgs);
    }

    #[test]
    fn a_program_named_pkgs_is_not_the_old_form() {
        for key in ["vers", "version"] {
            let text = format!("[pkgs]\n{key} = \"1\"\nfile = \"x\"\nbins = []\n");
            assert_eq!(Lock::parse(&text).unwrap().pkgs["pkgs"].version, "1");
        }
        // The old form with a program named `vers`.
        let text = "[pkgs.vers]\nversion = \"1\"\nfile = \"x\"\nbins = []\n";
        assert_eq!(Lock::parse(text).unwrap().pkgs["vers"].version, "1");
    }

    #[test]
    fn tell_and_the_version_said_are_written_only_when_they_are_there() {
        let head = "[jq]\nvers = \"1.7.1\"\n";
        let tail = "file = \"jq\"\nbins = [\"jq\"]\n";
        let said = Keep::Tell(Some("1.8.2".into()));
        for (keys, keep) in [
            ("", Keep::No),
            ("keep = true\n", Keep::Quiet),
            ("keep = true\ntell = true\n", Keep::Tell(None)),
            ("keep = true\ntell = true\nsaid = \"1.8.2\"\n", said),
        ] {
            let text = format!("{head}{keys}{tail}");
            let lock = Lock::parse(&text).unwrap();
            assert_eq!(lock.pkgs["jq"].keep, keep);
            assert_eq!(toml::to_string_pretty(&lock.pkgs).unwrap(), text);
        }
        // Only a kept program has something to tell.
        let text = format!("{head}tell = true\n{tail}");
        assert_eq!(Lock::parse(&text).unwrap().pkgs["jq"].keep, Keep::No);
    }

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock.toml");
        let entry = Entry {
            version: "1.8.2".into(),
            keep: Keep::No,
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
