//! Taking changes back when a later step fails, so that boy never leaves half state.

use std::path::Path;

use anyhow::{Context, Result, bail};

/// The way back from the steps done so far. Dropped without `keep`, such as by a `?`,
/// it takes them back, the last one first.
#[derive(Default)]
pub struct Undo(Vec<Box<dyn FnOnce()>>);

impl Undo {
    /// Run `step` if the change is not kept.
    pub fn add(&mut self, step: impl FnOnce() + 'static) {
        self.0.push(Box::new(step));
    }

    /// All went well: nothing is taken back.
    pub fn keep(mut self) {
        self.0.clear();
    }

    /// Rename `from` to `to`.
    pub fn rename(&mut self, from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::rename(from, to)?;
        let (from, to) = (from.to_path_buf(), to.to_path_buf());
        self.add(move || {
            if let Err(e) = std::fs::rename(&to, &from) {
                eprintln!(
                    "warning: cannot put {} back ({e}); it is in {}",
                    from.display(),
                    to.display()
                );
            }
        });
        Ok(())
    }

    /// Point the link `at` to `target`.
    pub fn link(&mut self, target: &Path, at: &Path) -> Result<()> {
        let before = std::fs::read_link(at).ok();
        link(target, at)?;
        let at = at.to_path_buf();
        self.add(move || {
            let _ = match before {
                Some(target) => link(&target, &at),
                None => std::fs::remove_file(&at).map_err(Into::into),
            };
        });
        Ok(())
    }

    /// Remove the link `at`; nothing happens when there is none.
    pub fn unlink(&mut self, at: &Path) -> Result<()> {
        let Ok(before) = std::fs::read_link(at) else {
            return Ok(());
        };
        std::fs::remove_file(at).with_context(|| format!("cannot remove {}", at.display()))?;
        let at = at.to_path_buf();
        self.add(move || {
            let _ = link(&before, &at);
        });
        Ok(())
    }
}

impl Drop for Undo {
    fn drop(&mut self) {
        while let Some(step) = self.0.pop() {
            step();
        }
    }
}

/// Point `link` at `target`, replacing an old symlink atomically.
pub fn link(target: &Path, link: &Path) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(link)
        && !meta.file_type().is_symlink()
    {
        bail!("{} exists and is not a boy symlink", link.display());
    }
    let tmp = link.with_extension("boy-tmp");
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp)
        .with_context(|| format!("cannot create {}", tmp.display()))?;
    std::fs::rename(&tmp, link).with_context(|| format!("cannot create {}", link.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn takes_steps_back_last_first_unless_kept() {
        let said = Rc::new(RefCell::new(Vec::new()));
        let steps = || {
            let mut undo = Undo::default();
            for n in [1, 2, 3] {
                let said = said.clone();
                undo.add(move || said.borrow_mut().push(n));
            }
            undo
        };
        steps().keep();
        assert!(said.borrow().is_empty());
        drop(steps());
        assert_eq!(*said.borrow(), [3, 2, 1]);
    }

    #[test]
    fn an_early_return_puts_a_renamed_folder_back() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::create_dir(&a).unwrap();
        let fails = || -> Result<()> {
            let mut undo = Undo::default();
            undo.rename(&a, &b)?;
            assert!(b.exists() && !a.exists());
            bail!("a later step")
        };
        assert!(fails().is_err());
        assert!(a.exists() && !b.exists());

        // A rename that failed is not taken back.
        assert!(Undo::default().rename(&b, &a).is_err());
        assert!(a.exists() && !b.exists());
    }

    #[test]
    fn links_go_back_to_where_they_pointed() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("home");
        for v in ["1.0/in", "2.0/in"] {
            std::fs::create_dir_all(dir.path().join(v)).unwrap();
        }

        let mut undo = Undo::default();
        undo.link(Path::new("1.0/in"), &at).unwrap();
        assert!(at.is_dir());
        undo.link(Path::new("2.0/in"), &at).unwrap();
        assert_eq!(std::fs::read_link(&at).unwrap(), Path::new("2.0/in"));
        undo.unlink(&at).unwrap();
        assert!(std::fs::symlink_metadata(&at).is_err());
        // Without a link nothing happens.
        undo.unlink(&at).unwrap();

        // There was nothing at first.
        drop(undo);
        assert!(std::fs::symlink_metadata(&at).is_err());

        link(Path::new("1.0/in"), &at).unwrap();
        let mut undo = Undo::default();
        undo.link(Path::new("2.0/in"), &at).unwrap();
        undo.unlink(&at).unwrap();
        drop(undo);
        assert_eq!(std::fs::read_link(&at).unwrap(), Path::new("1.0/in"));
    }

    #[test]
    fn link_replaces_an_old_symlink_but_not_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let l = dir.path().join("jq");
        link(Path::new("a"), &l).unwrap();
        link(Path::new("b"), &l).unwrap();
        assert_eq!(std::fs::read_link(&l).unwrap(), Path::new("b"));

        let f = dir.path().join("real");
        std::fs::write(&f, "x").unwrap();
        assert!(link(Path::new("b"), &f).is_err());
    }
}
