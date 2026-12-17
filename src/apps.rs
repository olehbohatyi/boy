//! Desktop apps: the one thing boy puts outside its home, in `/Applications`.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::pack;

/// Where apps go. Passed around, so that tests use a folder of their own.
pub const FOLDER: &str = "/Applications";

/// boy never replaces an app it did not put there.
pub fn check_free(folder: &Path, app: &str) -> Result<()> {
    let path = folder.join(app);
    if std::fs::symlink_metadata(&path).is_ok() {
        bail!(
            "{} already exists and boy did not put it there; remove or move it, then run this again",
            path.display()
        );
    }
    Ok(())
}

/// boy deletes only an app directly inside `folder`, whatever the lock says: the path
/// must be `<folder>/<Name>.app`, and a real folder if it is there at all.
/// Returns whether it is there.
pub fn check_removable(folder: &Path, path: &Path) -> Result<bool> {
    let named = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".app") && !n.starts_with('.'));
    if !named || path.parent() != Some(folder) {
        bail!(
            "`{}` is not an app in {} (check `path` in lock.toml); nothing was removed",
            path.display(),
            folder.display()
        );
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => bail!(
            "{} is not the app boy put there; remove or move it, then run this again",
            path.display()
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// Rename the app at `path` to a hidden name next to it, in one step, so that it can
/// be put back until it is deleted. Returns the new path.
pub fn set_aside(path: &Path) -> Result<PathBuf> {
    let name = path.file_name().context("no app name")?.to_string_lossy();
    let aside = path.with_file_name(format!(".{name}.boy-old"));
    // Only boy uses this name: it is left over from a run that was killed.
    if aside.exists() {
        std::fs::remove_dir_all(&aside)
            .with_context(|| format!("cannot delete {}", aside.display()))?;
    }
    std::fs::rename(path, &aside).with_context(|| format!("cannot remove {}", path.display()))?;
    Ok(aside)
}

/// Fail when a program from inside the app at `path` is running.
pub fn check_not_running(path: &Path) -> Result<()> {
    // The full path of every process' executable, one per line.
    let out = Command::new("/bin/ps")
        .args(["-axww", "-o", "comm="])
        .output()
        .context("cannot run /bin/ps")?;
    if !out.status.success() {
        bail!("cannot tell which programs are running (/bin/ps failed)");
    }
    let inside = format!("{}/", path.display());
    let running = String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|line| line.starts_with(&inside));
    if running {
        bail!("{} is running; quit it and run this again", path.display());
    }
    Ok(())
}

/// Copy `app` out of the `.dmg` into `folder`, then call `record` with its full path.
/// The copy gets a hidden name first and is renamed in one step, so `folder` never
/// holds a half app. `old` is the app boy put there before, which this one replaces.
/// `needs` are files that must be in the new app. On any error, `record` failing too,
/// `folder` is left as it was.
pub fn place(
    dmg: &Path,
    app: &str,
    mount: &Path,
    folder: &Path,
    old: Option<&Path>,
    needs: &[&str],
    record: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let path = folder.join(app);
    // The place for the new app must be free, unless what is there is the old one.
    let free = || match old {
        Some(old) if old == path => Ok(()),
        _ => check_free(folder, app),
    };
    free()?;
    let staged: PathBuf = folder.join(format!(".{app}.boy-part"));
    // Only boy uses this name: it is left over from a run that was killed.
    if staged.exists() {
        std::fs::remove_dir_all(&staged)
            .with_context(|| format!("cannot delete {}", staged.display()))?;
    }
    pack::copy_app(dmg, app, mount, &staged)?;
    if let Some(missing) = needs.iter().find(|file| !staged.join(file).is_file()) {
        let _ = std::fs::remove_dir_all(&staged);
        bail!("`{missing}` is not in `{app}` (check `link`)");
    }

    // Move the old app out of the way only now, when the new one is ready.
    let set_old_aside = || -> Result<Option<(&Path, PathBuf)>> {
        match old {
            Some(old) if check_removable(folder, old)? => {
                check_not_running(old)?;
                Ok(Some((old, set_aside(old)?)))
            }
            _ => Ok(None),
        }
    };
    let aside = match set_old_aside() {
        Ok(aside) => aside,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staged);
            return Err(e);
        }
    };
    let put_back = || {
        if let Some((old, aside)) = &aside
            && let Err(e) = std::fs::rename(aside, old)
        {
            eprintln!(
                "warning: cannot put {} back ({e}); it is in {}",
                old.display(),
                aside.display()
            );
        }
    };

    let moved = check_free(folder, app).and_then(|()| {
        std::fs::rename(&staged, &path).with_context(|| format!("cannot create {}", path.display()))
    });
    if let Err(e) = moved {
        let _ = std::fs::remove_dir_all(&staged);
        put_back();
        return Err(e);
    }
    if let Err(e) = record(&path) {
        if let Err(left) = std::fs::remove_dir_all(&path) {
            eprintln!("warning: cannot delete {}: {left}", path.display());
        }
        put_back();
        return Err(e);
    }
    if let Some((_, aside)) = &aside
        && let Err(e) = std::fs::remove_dir_all(aside)
    {
        eprintln!("warning: cannot delete {}: {e}", aside.display());
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::pack::tests::{app, image};

    /// A `.dmg` holding `Test.app`, and an empty stand-in for `/Applications`.
    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let dmg = image(dir.path(), app);
        let folder = dir.path().join("Applications");
        std::fs::create_dir(&folder).unwrap();
        (dir, dmg, folder)
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn only_an_app_directly_inside_the_folder_may_be_removed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Applications");
        std::fs::create_dir_all(folder.join("Real.app")).unwrap();
        std::fs::create_dir_all(folder.join("Sub/Deep.app")).unwrap();
        std::fs::create_dir_all(dir.path().join("Other.app")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("Other.app"), folder.join("Link.app")).unwrap();

        assert!(check_removable(&folder, &folder.join("Real.app")).unwrap());
        assert!(!check_removable(&folder, &folder.join("Gone.app")).unwrap());
        for bad in [
            folder.clone(),
            dir.path().join("Other.app"),
            folder.join("Sub/Deep.app"),
            folder.join("../Other.app"),
            folder.join("Sub"),
            folder.join(".app"),
            folder.join("Link.app"),
            PathBuf::from("Real.app"),
            PathBuf::new(),
        ] {
            assert!(check_removable(&folder, &bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn places_the_app_and_records_its_path() {
        let (dir, dmg, folder) = setup();
        // Left over from a run that was killed.
        std::fs::create_dir(folder.join(".Test.app.boy-part")).unwrap();
        let mut recorded = None;
        // The download in temp/ is not named `.dmg`.
        let part = dir.path().join("test-1.0.part");
        std::fs::rename(&dmg, &part).unwrap();

        place(
            &part,
            "Test.app",
            &dir.path().join("mount"),
            &folder,
            None,
            &[],
            |p| {
                recorded = Some(p.to_path_buf());
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(recorded, Some(folder.join("Test.app")));
        assert!(folder.join("Test.app/Contents/MacOS/test").is_file());
        assert_eq!(names(&folder), ["Test.app"]);
    }

    #[test]
    fn an_app_boy_did_not_put_there_is_not_touched() {
        let (dir, dmg, folder) = setup();
        std::fs::create_dir(folder.join("Test.app")).unwrap();
        std::fs::write(folder.join("Test.app/mine"), "x").unwrap();

        let err = place(
            &dmg,
            "Test.app",
            &dir.path().join("mount"),
            &folder,
            None,
            &[],
            |_| panic!("must not be recorded"),
        )
        .unwrap_err()
        .to_string();

        assert!(err.contains("remove or move it"), "{err}");
        assert_eq!(names(&folder), ["Test.app"]);
        assert_eq!(names(&folder.join("Test.app")), ["mine"]);
    }

    #[test]
    fn nothing_is_left_when_the_app_cannot_be_recorded() {
        let (dir, dmg, folder) = setup();

        let err = place(
            &dmg,
            "Test.app",
            &dir.path().join("mount"),
            &folder,
            None,
            &[],
            |_| bail!("disk full"),
        )
        .unwrap_err();

        assert_eq!(err.to_string(), "disk full");
        assert!(names(&folder).is_empty());
    }

    #[test]
    fn nothing_is_left_when_the_app_is_not_in_the_dmg() {
        let (dir, dmg, folder) = setup();
        let mount = dir.path().join("mount");

        assert!(place(&dmg, "Other.app", &mount, &folder, None, &[], |_| Ok(())).is_err());

        assert!(names(&folder).is_empty());
        assert!(!mount.exists());
    }

    /// An app boy put there earlier, told apart from the new one by a file in it.
    fn old_app(folder: &Path, name: &str) -> PathBuf {
        let old = folder.join(name);
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("old"), "x").unwrap();
        old
    }

    #[test]
    fn replaces_the_old_app_also_when_its_name_changed() {
        for name in ["Test.app", "Before.app"] {
            let (dir, dmg, folder) = setup();
            let old = old_app(&folder, name);
            let mount = dir.path().join("mount");

            place(&dmg, "Test.app", &mount, &folder, Some(&old), &[], |_| {
                Ok(())
            })
            .unwrap();

            assert_eq!(names(&folder), ["Test.app"], "{name}");
            assert_eq!(names(&folder.join("Test.app")), ["Contents"], "{name}");
        }
    }

    #[test]
    fn the_old_app_is_put_back_when_the_new_one_cannot_be_recorded() {
        let (dir, dmg, folder) = setup();
        let old = old_app(&folder, "Test.app");
        let mount = dir.path().join("mount");

        let err = place(&dmg, "Test.app", &mount, &folder, Some(&old), &[], |_| {
            bail!("disk full")
        })
        .unwrap_err();

        assert_eq!(err.to_string(), "disk full");
        assert_eq!(names(&folder), ["Test.app"]);
        assert_eq!(names(&old), ["old"]);
    }

    #[test]
    fn another_app_in_the_new_place_is_not_replaced() {
        let (dir, dmg, folder) = setup();
        let old = old_app(&folder, "Before.app");
        std::fs::create_dir(folder.join("Test.app")).unwrap();
        let mount = dir.path().join("mount");

        assert!(
            place(&dmg, "Test.app", &mount, &folder, Some(&old), &[], |_| Ok(
                ()
            ))
            .is_err()
        );

        assert_eq!(names(&folder), ["Before.app", "Test.app"]);
    }

    #[test]
    fn a_missing_file_for_a_link_leaves_the_folder_as_it_was() {
        let (dir, dmg, folder) = setup();
        let old = old_app(&folder, "Test.app");
        let mount = dir.path().join("mount");
        let needs = ["Contents/MacOS/test", "Contents/MacOS/nope"];

        let err = place(
            &dmg,
            "Test.app",
            &mount,
            &folder,
            Some(&old),
            &needs,
            |_| panic!("must not be recorded"),
        )
        .unwrap_err()
        .to_string();

        assert!(err.contains("`Contents/MacOS/nope` is not in"), "{err}");
        assert_eq!(names(&folder), ["Test.app"]);
        assert_eq!(names(&old), ["old"]);
    }

    /// A program started from inside `app`; it is stopped when dropped.
    pub struct Running(std::process::Child);

    impl Running {
        pub fn in_app(app: &Path) -> Self {
            let exe = app.join("Contents/MacOS/waits");
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::copy("/bin/sleep", &exe).unwrap();
            // macOS kills a copy of a system program until it is signed again.
            let signed = Command::new("/usr/bin/codesign")
                .args(["--force", "--sign", "-"])
                .arg(&exe)
                .output()
                .unwrap();
            assert!(signed.status.success(), "{signed:?}");
            let mut child = Command::new(&exe).arg("60").spawn().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert!(
                child.try_wait().unwrap().is_none(),
                "it did not stay running"
            );
            Self(child)
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn a_running_app_is_noticed_and_not_replaced() {
        let (dir, dmg, folder) = setup();
        let old = old_app(&folder, "Test.app");
        check_not_running(&old).unwrap();
        let _running = Running::in_app(&old);
        let mount = dir.path().join("mount");

        let err = place(&dmg, "Test.app", &mount, &folder, Some(&old), &[], |_| {
            panic!("must not be recorded")
        })
        .unwrap_err()
        .to_string();

        assert!(err.contains("quit it"), "{err}");
        assert_eq!(names(&folder), ["Test.app"]);
        assert_eq!(names(&old), ["Contents", "old"]);
    }
}
