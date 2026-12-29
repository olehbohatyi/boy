//! The boy home folder and its layout.

use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::pack;
use crate::talk::show;
use crate::text;

#[derive(Clone)]
pub struct Home {
    root: PathBuf,
}

impl Home {
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// `BOY_HOME`, else the folder boy itself is installed in, else `~/.boy`.
    pub fn discover() -> Result<Self> {
        if let Some(dir) = std::env::var_os("BOY_HOME").filter(|v| !v.is_empty()) {
            return Ok(Self::at(dir));
        }
        if let Some(root) = std::env::current_exe()
            .ok()
            .and_then(|exe| root_from_exe(&exe))
        {
            return Ok(Self::at(root));
        }
        let user = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(Self::at(Path::new(&user).join(".boy")))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn bins(&self) -> PathBuf {
        self.root.join("bins")
    }
    pub fn pkgs(&self) -> PathBuf {
        self.root.join("pkgs")
    }
    pub fn defs(&self) -> PathBuf {
        self.root.join("defs")
    }
    pub fn temp(&self) -> PathBuf {
        self.root.join("temp")
    }
    pub fn lock(&self) -> PathBuf {
        self.root.join("lock.toml")
    }
    /// The shell setup of the installed programs, written by boy.
    pub fn init(&self) -> PathBuf {
        self.root.join("init.sh")
    }

    /// Create the folders if they don't exist yet.
    pub fn ensure(&self) -> Result<()> {
        for dir in [self.bins(), self.pkgs(), self.defs(), self.temp()] {
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("cannot create {}", show(&dir)))?;
        }
        Ok(())
    }

    /// Hold the home for a command that changes it, until the result is dropped: another
    /// boy waits. Then nobody else uses `temp/`, so what a killed boy left there goes.
    /// `None` when there is no home yet, or its disk knows no locks.
    pub fn hold(&self) -> Result<Option<File>> {
        // The folder itself is locked, so there is no extra file, and the system lets go
        // of the lock when boy ends in any way.
        let root = match File::open(&self.root) {
            Ok(root) => root,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("cannot open {}", show(&self.root))),
        };
        let locked = match root.try_lock() {
            Err(TryLockError::WouldBlock) => {
                note!("{}", text::ANOTHER_BOY);
                root.lock()
            }
            Err(TryLockError::Error(e)) => Err(e),
            Ok(()) => Ok(()),
        };
        match locked {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::Unsupported => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("cannot lock {}", show(&self.root))),
        }
        self.sweep();
        Ok(Some(root))
    }

    /// Delete downloads, unpacked files and mounts from `temp/`. A program that was set
    /// aside (`.old`, `.removing`) stays: it may be the only copy.
    pub fn sweep(&self) {
        let Ok(left) = std::fs::read_dir(self.temp()) else {
            return;
        };
        for entry in left.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".old") && name != "defs.old" || name.ends_with(".removing") {
                continue;
            }
            if name.ends_with(".mount") {
                pack::close_left(&path);
            }
            let _ = match entry.file_type() {
                Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(&path),
                _ => std::fs::remove_file(&path),
            };
        }
    }

    /// Remove the links in `bins/` that point into `dir` (as they were made: relative
    /// to `bins/`, or absolute for an app), except the commands in `keep`.
    pub fn unlink_into(&self, dir: &Path, keep: &[String]) {
        let Ok(links) = std::fs::read_dir(self.bins()) else {
            return;
        };
        for link in links.flatten() {
            let kept = keep.iter().any(|k| link.file_name() == k.as_str());
            if !kept && std::fs::read_link(link.path()).is_ok_and(|t| t.starts_with(dir)) {
                let _ = std::fs::remove_file(link.path());
            }
        }
    }

    /// Delete one version of a program and any links still pointing into it.
    /// It is no longer in use, so failures only warn. Returns whether it is gone.
    pub fn drop_version(&self, name: &str, version: &str) -> bool {
        self.unlink_into(&Path::new("..").join("pkgs").join(name).join(version), &[]);
        discard(&self.pkgs().join(name).join(version))
    }
}

/// A file in `temp/` that is deleted when dropped, on whatever way out.
pub struct Part(pub PathBuf);

impl std::ops::Deref for Part {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A release file that came down.
pub struct Load {
    pub part: Part,
    /// It fits its checksum. `false` when there is none anywhere.
    pub checked: bool,
}

/// Delete a folder nothing needs any more; a failure only leaves clutter, so it warns.
/// Returns whether the folder is gone.
pub fn discard(dir: &Path) -> bool {
    let gone = match std::fs::remove_dir_all(dir) {
        // Deleted by hand before.
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        done => done,
    };
    if let Err(e) = &gone {
        warn!("cannot delete {}: {e}", show(dir));
    }
    gone.is_ok()
}

/// Find the home from where the boy binary lives:
/// `<home>/bins/boy` (the symlink) or `<home>/pkgs/boy/<version>/boy` (its target).
fn root_from_exe(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    if dir.file_name()? == "bins" {
        return dir.parent().map(Path::to_path_buf);
    }
    let pkg = dir.parent()?;
    let pkgs = pkg.parent()?;
    if pkg.file_name()? == "boy" && pkgs.file_name()? == "pkgs" {
        return pkgs.parent().map(Path::to_path_buf);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_root_from_the_symlink_in_bins() {
        assert_eq!(
            root_from_exe(Path::new("/x/.boy/bins/boy")),
            Some(PathBuf::from("/x/.boy"))
        );
    }

    #[test]
    fn finds_root_from_the_installed_binary() {
        assert_eq!(
            root_from_exe(Path::new("/x/.boy/pkgs/boy/0.1.0/boy")),
            Some(PathBuf::from("/x/.boy"))
        );
    }

    #[test]
    fn a_dev_build_is_not_a_home() {
        assert_eq!(root_from_exe(Path::new("/src/boy/target/debug/boy")), None);
    }

    #[test]
    fn dropping_a_version_removes_only_its_links() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        std::fs::create_dir_all(home.pkgs().join("rga").join("1.0")).unwrap();
        let link =
            |to: &str, name: &str| std::os::unix::fs::symlink(to, home.bins().join(name)).unwrap();
        link("../pkgs/rga/1.0/rga-old", "rga-old");
        link("../pkgs/rga/2.0/rga", "rga");
        link("../pkgs/rga/1.0.1/x", "x"); // a version whose name starts like 1.0

        home.drop_version("rga", "1.0");

        assert!(!home.pkgs().join("rga").join("1.0").exists());
        assert!(std::fs::symlink_metadata(home.bins().join("rga-old")).is_err());
        assert!(std::fs::symlink_metadata(home.bins().join("rga")).is_ok());
        assert!(std::fs::symlink_metadata(home.bins().join("x")).is_ok());
    }

    #[test]
    fn unlinking_an_app_keeps_the_commands_its_new_version_still_has() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let link =
            |to: &str, name: &str| std::os::unix::fs::symlink(to, home.bins().join(name)).unwrap();
        // The new version of the app is in the same place as the old one.
        link("/Applications/Zed.app/Contents/MacOS/cli", "zed");
        link("/Applications/Zed.app/Contents/MacOS/old", "zed-old");
        link("/Applications/Zeditor.app/Contents/MacOS/cli", "other");
        link("../pkgs/jq/1.8.2/jq", "jq");

        home.unlink_into(Path::new("/Applications/Zed.app"), &["zed".to_string()]);

        let there = |name: &str| std::fs::symlink_metadata(home.bins().join(name)).is_ok();
        assert!(there("zed"), "the new version still has it");
        assert!(!there("zed-old"), "the new version dropped it");
        assert!(
            there("other"),
            "another app whose name only starts the same"
        );
        assert!(there("jq"), "not inside the app");
    }
}
