//! Desktop apps: the one thing boy puts outside its home, in `/Applications`.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::home;
use crate::pack;
use crate::talk::show;
use crate::text;
use crate::undo::Undo;

/// Where apps go. Passed around, so that tests use a folder of their own.
pub const FOLDER: &str = "/Applications";

/// boy never replaces an app it did not put there.
pub fn check_free(folder: &Path, app: &str) -> Result<()> {
    let path = folder.join(app);
    if std::fs::symlink_metadata(&path).is_ok() {
        bail!("{}\n{}\n{}", show(&path), text::NOT_BY_BOY, text::MOVE_IT);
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
            "`{}` is not an app in {} (check `path` in lock.toml)\nnothing was removed",
            show(path),
            show(folder)
        );
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => bail!(
            "{} is not the app boy put there\n{}",
            show(path),
            text::MOVE_IT
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", show(path))),
    }
}

/// Rename the app at `path` to a hidden name next to it, in one step, so that it can
/// be put back until it is deleted; `undo` does that. Returns the new path.
pub fn set_aside(path: &Path, undo: &mut Undo) -> Result<PathBuf> {
    let name = path.file_name().context("no app name")?.to_string_lossy();
    let aside = path.with_file_name(format!(".{name}.boy-old"));
    // Only boy uses this name: it is left over from a run that was killed.
    if aside.exists() {
        std::fs::remove_dir_all(&aside)
            .with_context(|| format!("cannot delete {}", show(&aside)))?;
    }
    undo.rename(path, &aside)
        .with_context(|| format!("cannot remove {}", show(path)))?;
    Ok(aside)
}

/// The app at this path is running, so it cannot be replaced or removed now. An error of
/// its own kind: for `boy u` it is not a failure.
#[derive(Debug)]
pub struct Running(PathBuf);

impl std::fmt::Display for Running {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} is running\n{}", show(&self.0), text::QUIT_IT)
    }
}

impl std::error::Error for Running {}

/// Fail with `Running` when a program from inside the app at `path` is running.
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
        return Err(Running(path.to_path_buf()).into());
    }
    Ok(())
}

/// Where Homebrew keeps its casks, on Intel and on Apple Silicon.
pub const CASKROOMS: [&str; 2] = ["/usr/local/Caskroom", "/opt/homebrew/Caskroom"];

/// Another package manager that owns an app.
#[derive(Debug, PartialEq)]
pub enum Owner {
    AppStore,
    /// Homebrew, with the name of its cask.
    Homebrew(String),
}

/// The package manager that owns the app at `path`, if one does: the App Store, or
/// Homebrew, whose cask keeps a link `<caskroom>/<cask>/<version>/<App>.app` to it.
pub fn owner(path: &Path, caskrooms: &[&Path]) -> Option<Owner> {
    if path.join("Contents/_MASReceipt").exists() {
        return Some(Owner::AppStore);
    }
    let name = path.file_name()?;
    for room in caskrooms {
        let Ok(casks) = std::fs::read_dir(room) else {
            continue;
        };
        for cask in casks.flatten() {
            let Ok(versions) = std::fs::read_dir(cask.path()) else {
                continue;
            };
            for version in versions.flatten() {
                if std::fs::read_link(version.path().join(name)).is_ok_and(|to| to == path) {
                    let cask = cask.file_name().to_string_lossy().into_owned();
                    return Some(Owner::Homebrew(cask));
                }
            }
        }
    }
    None
}

/// What boy compares between an installed app and the app in a release.
#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    /// `CFBundleIdentifier`, such as `dev.zed.Zed`.
    pub id: String,
    /// The version, such as `1.33.0`, from the field `plst` names
    /// (`CFBundleShortVersionString` unless the definition says otherwise).
    pub version: String,
    /// The Team ID of a valid signature.
    pub team: String,
}

impl Bundle {
    /// Read an app from a release: nothing may be added to what its developer signed.
    /// `plst` is the `Info.plist` field with the version.
    pub fn released(app: &Path, plst: &str) -> Result<Self> {
        Self::read(app, plst, &["--verify", "--strict"])
    }

    /// Read an app that is installed. What the developer signed must be intact, but the
    /// user may have given the app an icon of their own, which `--strict` refuses.
    pub fn installed(app: &Path, plst: &str) -> Result<Self> {
        Self::read(app, plst, &["--verify"])
    }

    fn read(app: &Path, plst: &str, verify: &[&str]) -> Result<Self> {
        Ok(Self {
            id: info(app, "CFBundleIdentifier")?,
            version: version_of(app, plst)?,
            team: team_of(app, verify)?,
        })
    }

    /// Fail unless this app, from a release, is the same program from the same developer
    /// as the installed one, with the bundle identifier `id` and the Team ID `team`.
    pub fn check_same(&self, id: &str, team: &str) -> Result<()> {
        if self.id != id {
            bail!(
                "the installed app is {id}, the release has {}\n{}",
                self.id,
                text::OLD_APP
            );
        }
        if self.team != team {
            bail!(
                "\n{}\n{}\n{}",
                text::SIGNATURES,
                text::OLD_APP,
                text::CHECK_SIGNER
            );
        }
        Ok(())
    }

    /// `check_same` against the app at `old`, which boy put there and is to replace. Its
    /// signature is only read, not verified: replacing a damaged app is how to repair it.
    pub fn check_replaces(&self, old: &Path) -> Result<()> {
        let team = shown_team(old)?;
        self.check_same(&info(old, "CFBundleIdentifier")?, &team)
    }
}

/// The `Info.plist` field with an app's version, unless its definition names another.
pub const SHORT: &str = "CFBundleShortVersionString";

/// The version of the app at `app`, from its `Info.plist`. An app may update itself, so
/// this, not the lock, is the version that is installed. `plst` is the field that holds
/// it in boy's form, `CFBundleShortVersionString` unless the definition names another.
pub fn version_of(app: &Path, plst: &str) -> Result<String> {
    info(app, plst)
}

/// One string from the app's `Contents/Info.plist`, XML or binary.
fn info(app: &Path, key: &str) -> Result<String> {
    let plist = app.join("Contents/Info.plist");
    let out = Command::new("/usr/libexec/PlistBuddy")
        .arg("-c")
        .arg(format!("Print :{key}"))
        .arg(&plist)
        .stdin(std::process::Stdio::null())
        .output()
        .context("cannot run /usr/libexec/PlistBuddy")?;
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || value.is_empty() {
        bail!(
            "cannot read `{key}` of {} (check that it is an app)",
            show(app)
        );
    }
    Ok(value)
}

/// The Team ID of the app's signature, after checking with `codesign <verify>` that the
/// signature is valid, and that Apple gave that team its certificate.
fn team_of(app: &Path, verify: &[&str]) -> Result<String> {
    check_signature(app, verify)?;
    let team = shown_team(app)?;
    // A certificate anyone can make for themselves may name any team. The files were
    // checked above, so they are not read again.
    let by_apple = format!("-R=anchor apple generic and certificate leaf[subject.OU] = \"{team}\"");
    check_signature(app, &["--verify", "--ignore-resources", &by_apple])?;
    Ok(team)
}

/// Check that nothing in the app at `app` differs from what its developer signed.
pub fn check_intact(app: &Path) -> Result<()> {
    check_signature(app, &["--verify", "--strict"])
}

fn check_signature(app: &Path, args: &[&str]) -> Result<()> {
    let out = codesign(args, app)?;
    if !out.status.success() {
        bail!(
            "the signature of {} is not valid: {}",
            show(app),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// The Team ID the app's signature names, not verified.
fn shown_team(app: &Path) -> Result<String> {
    // `codesign -dv` writes what it found to stderr.
    let shown = codesign(&["-dv"], app)?;
    team_in(&String::from_utf8_lossy(&shown.stderr))
        .with_context(|| format!("{} is signed without a Team ID", show(app)))
}

fn codesign(args: &[&str], app: &Path) -> Result<std::process::Output> {
    Command::new("/usr/bin/codesign")
        .args(args)
        .arg(app)
        .stdin(std::process::Stdio::null())
        .output()
        .context("cannot run /usr/bin/codesign")
}

/// The `TeamIdentifier=` line of `codesign -dv`, unless it is `not set`: a Team ID is
/// letters and digits only.
fn team_in(shown: &str) -> Option<String> {
    shown
        .lines()
        .find_map(|line| line.strip_prefix("TeamIdentifier="))
        .map(str::trim)
        .filter(|team| !team.is_empty() && team.bytes().all(|b| b.is_ascii_alphanumeric()))
        .map(String::from)
}

/// Copy the app `opened` holds into `folder`, then call `record` with its full path.
/// The copy gets a hidden name first and is renamed in one step, so `folder` never
/// holds a half app. `old` is the app boy put there before, which this one replaces.
/// `check` looks at the copy before anything is replaced. On any error, `check` and
/// `record` failing too, `folder` is left as it was.
pub fn place(
    opened: &pack::Opened,
    folder: &Path,
    old: Option<&Path>,
    check: impl FnOnce(&Path) -> Result<()>,
    record: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let app = opened.name();
    let path = folder.join(app);
    // The place for the new app must be free, unless what is there is the old one.
    match old {
        Some(old) if old == path => {}
        _ => check_free(folder, app)?,
    }
    let staged: PathBuf = folder.join(format!(".{app}.boy-part"));
    // Only boy uses this name: it is left over from a run that was killed.
    if staged.exists() {
        std::fs::remove_dir_all(&staged)
            .with_context(|| format!("cannot delete {}", show(&staged)))?;
    }
    opened.copy(&staged)?;
    let mut undo = Undo::default();
    undo.add({
        let staged = staged.clone();
        move || {
            home::discard(&staged);
        }
    });
    check(&staged)?;

    // Move the old app out of the way only now, when the new one is ready.
    let aside = match old {
        Some(old) if check_removable(folder, old)? => {
            check_not_running(old)?;
            Some(set_aside(old, &mut undo)?)
        }
        _ => None,
    };
    check_free(folder, app)?;
    undo.rename(&staged, &path)
        .with_context(|| format!("cannot create {}", show(&path)))?;
    record(&path)?;
    undo.keep();
    if let Some(aside) = &aside {
        home::discard(aside);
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

    /// Open the release `file`, place its app and close it again.
    #[allow(clippy::too_many_arguments)]
    fn place_from(
        file: &Path,
        form: pack::Form,
        app: &str,
        mount: &Path,
        folder: &Path,
        old: Option<&Path>,
        check: impl FnOnce(&Path) -> Result<()>,
        record: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        let opened = pack::Opened::new(file, form, app, mount)?;
        place(&opened, folder, old, check, record)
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
    fn an_app_of_the_app_store_or_homebrew_has_an_owner() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Applications");
        let room = dir.path().join("Caskroom");
        let (mine, brewed, store) = (
            folder.join("Mine.app"),
            folder.join("Brewed.app"),
            folder.join("Store.app"),
        );
        for app in [&mine, &brewed, &store] {
            std::fs::create_dir_all(app.join("Contents")).unwrap();
        }
        std::fs::write(store.join("Contents/_MASReceipt"), "").unwrap();
        std::fs::create_dir_all(room.join("brewed/2.0")).unwrap();
        std::os::unix::fs::symlink(&brewed, room.join("brewed/2.0/Brewed.app")).unwrap();
        // A cask of another app with the same name somewhere else is not this one.
        std::fs::create_dir_all(room.join("other/1.0")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("Mine.app"), room.join("other/1.0/Mine.app"))
            .unwrap();
        let rooms = [room.as_path(), Path::new("/nowhere/Caskroom")];

        assert_eq!(owner(&mine, &rooms), None);
        assert_eq!(
            owner(&brewed, &rooms),
            Some(Owner::Homebrew("brewed".into()))
        );
        assert_eq!(owner(&store, &rooms), Some(Owner::AppStore));
    }

    #[test]
    fn reads_the_version_from_info_plist() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Test.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        assert!(
            version_of(&app, SHORT)
                .unwrap_err()
                .to_string()
                .contains("cannot read")
        );
        std::fs::write(
            app.join("Contents/Info.plist"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\n\
             <key>CFBundleShortVersionString</key><string>1.33.0</string>\n</dict></plist>\n",
        )
        .unwrap();
        assert_eq!(version_of(&app, SHORT).unwrap(), "1.33.0");
        assert!(info(&app, "CFBundleIdentifier").is_err());
    }

    #[test]
    fn the_team_id_is_read_only_when_set() {
        let shown = "Executable=/A.app/Contents/MacOS/a\nIdentifier=dev.zed.Zed\nTeamIdentifier=MQ55VZLNZQ\n";
        assert_eq!(team_in(shown).as_deref(), Some("MQ55VZLNZQ"));
        assert_eq!(team_in("TeamIdentifier=not set\n"), None);
        assert_eq!(team_in("Identifier=x\n"), None);
        assert_eq!(team_in("TeamIdentifier=A\" or true\n"), None);
    }

    #[test]
    fn an_app_signed_without_a_team_id_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Test.app");
        app_with_version(&app, "1.0");
        let signed = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&app)
            .output()
            .unwrap();
        assert!(signed.status.success(), "{signed:?}");
        let err = Bundle::released(&app, SHORT).unwrap_err().to_string();
        assert!(err.contains("without a Team ID"), "{err}");
        // An icon of the user's own is fine on an installed app, not in a release.
        let icon = Command::new("/usr/bin/xattr")
            .args(["-wx", "com.apple.FinderInfo"])
            .arg(format!("{}0400{}", "00".repeat(8), "00".repeat(22)))
            .arg(&app)
            .output()
            .unwrap();
        assert!(icon.status.success(), "{icon:?}");
        let err = Bundle::released(&app, SHORT).unwrap_err().to_string();
        assert!(err.contains("is not valid"), "{err}");
        let err = Bundle::installed(&app, SHORT).unwrap_err().to_string();
        assert!(err.contains("without a Team ID"), "{err}");
        // Changed after it was signed.
        std::fs::write(app.join("Contents/MacOS/test"), "#!/bin/sh\necho\n").unwrap();
        let err = Bundle::installed(&app, SHORT).unwrap_err().to_string();
        assert!(err.contains("is not valid"), "{err}");
    }

    /// An app at `app` with an executable and the given version.
    pub fn app_with_version(app: &Path, version: &str) {
        use std::os::unix::fs::PermissionsExt;
        let macos = app.join("Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::write(macos.join("test"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(macos.join("test"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\n\
                 <key>CFBundleExecutable</key><string>test</string>\n\
                 <key>CFBundleIdentifier</key><string>org.example.test</string>\n\
                 <key>CFBundleShortVersionString</key><string>{version}</string>\n\
                 </dict></plist>\n"
            ),
        )
        .unwrap();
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

        place_from(
            &part,
            pack::Form::Dmg,
            "Test.app",
            &dir.path().join("mount"),
            &folder,
            None,
            |_| Ok(()),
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

        let err = place_from(
            &dmg,
            pack::Form::Dmg,
            "Test.app",
            &dir.path().join("mount"),
            &folder,
            None,
            |_| Ok(()),
            |_| panic!("must not be recorded"),
        )
        .unwrap_err()
        .to_string();

        assert!(err.contains("move it, then retry"), "{err}");
        assert_eq!(names(&folder), ["Test.app"]);
        assert_eq!(names(&folder.join("Test.app")), ["mine"]);
    }

    #[test]
    fn nothing_is_left_when_the_app_cannot_be_recorded() {
        let (dir, dmg, folder) = setup();

        let err = place_from(
            &dmg,
            pack::Form::Dmg,
            "Test.app",
            &dir.path().join("mount"),
            &folder,
            None,
            |_| Ok(()),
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

        assert!(
            place_from(
                &dmg,
                pack::Form::Dmg,
                "Other.app",
                &mount,
                &folder,
                None,
                |_| Ok(()),
                |_| Ok(())
            )
            .is_err()
        );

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

            place_from(
                &dmg,
                pack::Form::Dmg,
                "Test.app",
                &mount,
                &folder,
                Some(&old),
                |_| Ok(()),
                |_| Ok(()),
            )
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

        let err = place_from(
            &dmg,
            pack::Form::Dmg,
            "Test.app",
            &mount,
            &folder,
            Some(&old),
            |_| Ok(()),
            |_| bail!("disk full"),
        )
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
            place_from(
                &dmg,
                pack::Form::Dmg,
                "Test.app",
                &mount,
                &folder,
                Some(&old),
                |_| Ok(()),
                |_| Ok(())
            )
            .is_err()
        );

        assert_eq!(names(&folder), ["Before.app", "Test.app"]);
    }

    #[test]
    fn a_refused_copy_leaves_the_folder_as_it_was() {
        let (dir, dmg, folder) = setup();
        let old = old_app(&folder, "Test.app");
        let mount = dir.path().join("mount");

        let err = place_from(
            &dmg,
            pack::Form::Dmg,
            "Test.app",
            &mount,
            &folder,
            Some(&old),
            |copy| {
                assert!(copy.join("Contents").is_dir());
                bail!("not this one")
            },
            |_| panic!("must not be recorded"),
        )
        .unwrap_err()
        .to_string();

        assert_eq!(err, "not this one");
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
            // Longer than any wait for a stuck disk image tool.
            let mut child = Command::new(&exe).arg("600").spawn().unwrap();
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

        let err = place_from(
            &dmg,
            pack::Form::Dmg,
            "Test.app",
            &mount,
            &folder,
            Some(&old),
            |_| Ok(()),
            |_| panic!("must not be recorded"),
        )
        .unwrap_err()
        .to_string();

        assert!(err.contains("quit it"), "{err}");
        assert_eq!(names(&folder), ["Test.app"]);
        assert_eq!(names(&old), ["Contents", "old"]);
    }

    /// The real Sublime Text `.zip` and Warp `.dmg`: the app comes out with its
    /// signature intact, and the field `plst` names gives the version that the site's
    /// query gives (PRD section 6.2).
    #[test]
    #[ignore = "network"]
    fn real_apps_from_a_zip_and_a_dmg_give_the_version_of_their_site() {
        let cases = [
            (
                "https://www.sublimetext.com/updates/4/stable_update_check",
                ".latest_version",
                "https://download.sublimetext.com/sublime_text_build_{version}_mac.zip",
                pack::Form::Zip,
                "Sublime Text.app",
                "CFBundleVersion",
            ),
            (
                "https://releases.warp.dev/channel_versions.json",
                r#".stable.version | capture("^v(?<a>.*)\\.stable_(?<b>.*)$") | "\(.a).\(.b)""#,
                "",
                pack::Form::Dmg,
                "Warp.app",
                SHORT,
            ),
        ];
        for (page, pick, link, form, app, plst) in cases {
            let dir = tempfile::tempdir().unwrap();
            let version = crate::page::Page::new(Some(page.into()), None, Some(pick.into()))
                .unwrap()
                .read(page, &[])
                .unwrap();
            let url = if link.is_empty() {
                // Warp's link holds the site's own spelling of the version.
                let (base, n) = version.rsplit_once('.').unwrap();
                format!("https://releases.warp.dev/stable/v{base}.stable_{n}/Warp.dmg")
            } else {
                link.replace("{version}", &version)
            };
            let part = dir.path().join("app.part");
            crate::http::download(&url, &part, None).unwrap();
            let folder = dir.path().join("Applications");
            std::fs::create_dir(&folder).unwrap();
            let mut seen = None;
            place_from(
                &part,
                form,
                app,
                &dir.path().join("mount"),
                &folder,
                None,
                |at| {
                    seen = Some(Bundle::released(at, plst)?);
                    Ok(())
                },
                |_| Ok(()),
            )
            .unwrap();
            let bundle = seen.unwrap();
            assert_eq!(bundle.version, version, "{app}");
            assert!(folder.join(app).is_dir(), "{app}");
            assert!(!dir.path().join("mount").exists(), "{app}");
        }
    }
}
