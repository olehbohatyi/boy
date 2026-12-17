//! Desktop apps: the one thing boy puts outside its home, in `/Applications`.

use std::path::{Path, PathBuf};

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

/// Copy `app` out of the `.dmg` into `folder`, then call `record` with its full path.
/// The copy gets a hidden name first and is renamed in one step, so `folder` never
/// holds a half app. On any error, `record` failing too, nothing is left there.
pub fn place(
    dmg: &Path,
    app: &str,
    mount: &Path,
    folder: &Path,
    record: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    check_free(folder, app)?;
    let staged: PathBuf = folder.join(format!(".{app}.boy-part"));
    // Only boy uses this name: it is left over from a run that was killed.
    if staged.exists() {
        std::fs::remove_dir_all(&staged)
            .with_context(|| format!("cannot delete {}", staged.display()))?;
    }
    pack::copy_app(dmg, app, mount, &staged)?;

    let path = folder.join(app);
    let moved = check_free(folder, app).and_then(|()| {
        std::fs::rename(&staged, &path).with_context(|| format!("cannot create {}", path.display()))
    });
    if let Err(e) = moved {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(e);
    }
    if let Err(e) = record(&path) {
        if let Err(left) = std::fs::remove_dir_all(&path) {
            eprintln!("warning: cannot delete {}: {left}", path.display());
        }
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
    fn places_the_app_and_records_its_path() {
        let (dir, dmg, folder) = setup();
        // Left over from a run that was killed.
        std::fs::create_dir(folder.join(".Test.app.boy-part")).unwrap();
        let mut recorded = None;
        // The download in temp/ is not named `.dmg`.
        let part = dir.path().join("test-1.0.part");
        std::fs::rename(&dmg, &part).unwrap();

        place(&part, "Test.app", &dir.path().join("mount"), &folder, |p| {
            recorded = Some(p.to_path_buf());
            Ok(())
        })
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

        let err = place(&dmg, "Test.app", &dir.path().join("mount"), &folder, |_| {
            panic!("must not be recorded")
        })
        .unwrap_err()
        .to_string();

        assert!(err.contains("remove or move it"), "{err}");
        assert_eq!(names(&folder), ["Test.app"]);
        assert_eq!(names(&folder.join("Test.app")), ["mine"]);
    }

    #[test]
    fn nothing_is_left_when_the_app_cannot_be_recorded() {
        let (dir, dmg, folder) = setup();

        let err = place(&dmg, "Test.app", &dir.path().join("mount"), &folder, |_| {
            bail!("disk full")
        })
        .unwrap_err();

        assert_eq!(err.to_string(), "disk full");
        assert!(names(&folder).is_empty());
    }

    #[test]
    fn nothing_is_left_when_the_app_is_not_in_the_dmg() {
        let (dir, dmg, folder) = setup();
        let mount = dir.path().join("mount");

        assert!(place(&dmg, "Other.app", &mount, &folder, |_| Ok(())).is_err());

        assert!(names(&folder).is_empty());
        assert!(!mount.exists());
    }
}
