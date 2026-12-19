//! `boy r <name>`.

use std::io::{BufRead, IsTerminal};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::apps;
use crate::data;
use crate::defs::{Def, Kind};
use crate::home::Home;
use crate::init;
use crate::lock::{Entry, Lock};

pub fn remove(home: &Home, name: &str) -> Result<()> {
    remove_from(home, name, Path::new(apps::FOLDER))?;
    let user = || {
        let user = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(PathBuf::from(user))
    };
    let tty = std::io::stdin().is_terminal();
    traces(home, name, user, &mut std::io::stdin().lock(), tty)
}

/// The program is gone; if its definition lists traces under `user`, offer to move them to
/// the Trash. This can fail without the program coming back. `user` is the user's home,
/// asked for only when there is something to offer.
fn traces(
    home: &Home,
    name: &str,
    user: impl FnOnce() -> Result<PathBuf>,
    input: &mut impl BufRead,
    tty: bool,
) -> Result<()> {
    let def = match Def::find(&home.defs(), name) {
        Ok(Some(def)) => def,
        // Gone from the registry: nothing is known about its traces.
        Ok(None) => return Ok(()),
        Err(e) => {
            eprintln!("warning: {e:#}; its traces are left alone");
            return Ok(());
        }
    };
    match &def.data {
        Some(data) => data::offer(&user()?, home.root(), name, data, input, tty),
        None => Ok(()),
    }
}

/// `remove` with the folder apps are in.
pub fn remove_from(home: &Home, name: &str, folder: &Path) -> Result<()> {
    let mut lock = Lock::load(&home.lock())?;
    let Some(entry) = lock.pkgs.get(name).cloned() else {
        bail!("`{name}` is not inserted");
    };

    home.ensure()?;
    if entry.kind == Some(Kind::App) {
        return remove_app(home, &mut lock, name, &entry, folder);
    }

    // 0. Write the new `init.sh` aside, so a program that cannot be described fails first.
    let mut after = lock.clone();
    after.pkgs.remove(name);
    let pending = init::prepare(home, &after)?;

    // 1. Move the package out of pkgs/ in one rename. Until the lock is saved this is
    //    undone on any error, so a failed removal leaves the package as it was.
    let pkg_dir = home.pkgs().join(name);
    let trash = home.temp().join(format!("{name}.removing"));
    if trash.exists() {
        std::fs::remove_dir_all(&trash)?;
    }
    let moved = match std::fs::rename(&pkg_dir, &trash) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e).with_context(|| format!("cannot remove {}", pkg_dir.display())),
    };

    let mut removed: Vec<(PathBuf, PathBuf)> = Vec::new();
    let ours = Path::new("..").join("pkgs").join(name);
    let result = pending.commit().and_then(|()| {
        unlink_and_forget(home, &mut lock, name, &entry.bins, &ours, &mut removed)
            .inspect_err(|_| pending.restore())
    });
    if let Err(e) = result {
        relink(&removed);
        if moved {
            let _ = std::fs::rename(&trash, &pkg_dir);
        }
        return Err(e);
    }
    pending.announce(home);

    // 4. The package is gone for boy now; deleting the moved files can only leave clutter.
    if moved && let Err(e) = std::fs::remove_dir_all(&trash) {
        eprintln!("warning: cannot delete {}: {e}", trash.display());
    }
    println!("removed {name} {}", entry.version);
    Ok(())
}

/// Remove an app the same way: set it aside, drop its links and record, then delete.
fn remove_app(
    home: &Home,
    lock: &mut Lock,
    name: &str,
    entry: &Entry,
    folder: &Path,
) -> Result<()> {
    let path = entry
        .path
        .as_deref()
        .map(Path::new)
        .with_context(|| format!("lock.toml has no `path` for `{name}`"))?;
    let aside = if apps::check_removable(folder, path)? {
        Some(apps::set_aside(path)?)
    } else {
        None
    };

    let mut removed = Vec::new();
    // An app's commands are links into the app itself.
    let result = unlink_and_forget(home, lock, name, &entry.bins, path, &mut removed);
    if let Err(e) = result {
        relink(&removed);
        if let Some(aside) = &aside {
            let _ = std::fs::rename(aside, path);
        }
        return Err(e);
    }

    match aside {
        Some(aside) => {
            if let Err(e) = std::fs::remove_dir_all(&aside) {
                eprintln!("warning: cannot delete {}: {e}", aside.display());
            }
        }
        None => println!("{} was already deleted", path.display()),
    }
    println!("removed {name} {}", entry.version);
    Ok(())
}

fn relink(removed: &[(PathBuf, PathBuf)]) {
    for (link, target) in removed {
        let _ = std::os::unix::fs::symlink(target, link);
    }
}

/// 2. Remove the package's links (only those still pointing into it), then
/// 3. drop it from the lock. Links removed so far are recorded for a rollback.
fn unlink_and_forget(
    home: &Home,
    lock: &mut Lock,
    name: &str,
    bins: &[String],
    ours: &Path,
    removed: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<()> {
    for bin in bins {
        let link = home.bins().join(bin);
        match std::fs::read_link(&link) {
            Ok(target) if target.starts_with(ours) => {
                std::fs::remove_file(&link)
                    .with_context(|| format!("cannot remove {}", link.display()))?;
                removed.push((link, target));
            }
            Ok(_) => eprintln!(
                "warning: {} points elsewhere; left in place",
                link.display()
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => eprintln!(
                "warning: {} is not a symlink; left in place",
                link.display()
            ),
        }
    }
    lock.pkgs.remove(name);
    lock.save(&home.lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A home with `name` installed the way `boy i` leaves it.
    fn inserted(home: &Home, lock: &mut Lock, name: &str, version: &str) {
        let dir = home.pkgs().join(name).join(version);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), "bin").unwrap();
        std::os::unix::fs::symlink(
            Path::new("..")
                .join("pkgs")
                .join(name)
                .join(version)
                .join(name),
            home.bins().join(name),
        )
        .unwrap();
        lock.pkgs.insert(
            name.into(),
            Entry {
                version: version.into(),
                pinned: false,
                file: String::new(),
                bins: vec![name.into()],
                kind: None,
                path: None,
            },
        );
    }

    fn setup() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        (dir, home)
    }

    #[test]
    fn removes_package_links_and_lock_entry_only() {
        let (_dir, home) = setup();
        let mut lock = Lock::default();
        inserted(&home, &mut lock, "jq", "1.8.2");
        inserted(&home, &mut lock, "just", "1.59.0");
        lock.save(&home.lock()).unwrap();

        remove(&home, "jq").unwrap();

        assert!(!home.pkgs().join("jq").exists());
        assert!(std::fs::symlink_metadata(home.bins().join("jq")).is_err());
        let lock = Lock::load(&home.lock()).unwrap();
        assert!(!lock.pkgs.contains_key("jq"));
        // The other package is untouched.
        assert!(lock.pkgs.contains_key("just"));
        assert!(home.bins().join("just").exists());
    }

    #[test]
    fn removes_the_live_link_with_the_package() {
        let (_dir, home) = setup();
        let mut lock = Lock::default();
        inserted(&home, &mut lock, "jq", "1.8.2");
        std::os::unix::fs::symlink("1.8.2", home.pkgs().join("jq").join("home")).unwrap();
        lock.save(&home.lock()).unwrap();

        remove(&home, "jq").unwrap();

        assert!(std::fs::symlink_metadata(home.pkgs().join("jq")).is_err());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    /// `jdk` with setup, installed with its `home` link, and `jq` without.
    fn with_setup(home: &Home, lock: &mut Lock) {
        inserted(home, lock, "jq", "1.8.2");
        inserted(home, lock, "jdk", "25");
        std::os::unix::fs::symlink("25", home.pkgs().join("jdk").join("home")).unwrap();
        std::fs::write(
            home.defs().join("jdk.toml"),
            "name = \"jdk\"\nfrom = \"github\"\nrepo = \"a/b\"\nbins = [\"jdk\"]\n\
             [init]\nenvs = { JAVA_HOME = \"{home}\" }\n[plat]\n",
        )
        .unwrap();
    }

    #[test]
    fn removing_a_program_removes_its_setup_from_init_sh() {
        let (_dir, home) = setup();
        let mut lock = Lock::default();
        with_setup(&home, &mut lock);
        lock.save(&home.lock()).unwrap();
        init::prepare(&home, &lock).unwrap().commit().unwrap();
        assert!(
            std::fs::read_to_string(home.init())
                .unwrap()
                .contains("JAVA_HOME")
        );

        remove(&home, "jdk").unwrap();

        let text = std::fs::read_to_string(home.init()).unwrap();
        assert!(!text.contains("JAVA_HOME"), "{text}");
        assert!(text.contains("export PATH"), "{text}");
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    #[test]
    fn a_failed_lock_save_leaves_init_sh_as_it_was() {
        let (_dir, home) = setup();
        let mut lock = Lock::default();
        with_setup(&home, &mut lock);
        lock.save(&home.lock()).unwrap();
        init::prepare(&home, &lock).unwrap().commit().unwrap();
        let before = std::fs::read_to_string(home.init()).unwrap();
        std::fs::create_dir(home.lock().with_extension("toml.tmp")).unwrap();

        assert!(remove(&home, "jdk").is_err());

        assert_eq!(std::fs::read_to_string(home.init()).unwrap(), before);
        assert!(home.pkgs().join("jdk").join("home").exists());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    #[test]
    fn leaves_a_link_that_points_elsewhere() {
        let (_dir, home) = setup();
        let mut lock = Lock::default();
        inserted(&home, &mut lock, "jq", "1.8.2");
        lock.save(&home.lock()).unwrap();
        std::fs::remove_file(home.bins().join("jq")).unwrap();
        std::os::unix::fs::symlink("/usr/bin/true", home.bins().join("jq")).unwrap();

        remove(&home, "jq").unwrap();

        assert_eq!(
            std::fs::read_link(home.bins().join("jq")).unwrap(),
            PathBuf::from("/usr/bin/true")
        );
        assert!(!home.pkgs().join("jq").exists());
    }

    #[test]
    fn a_missing_link_does_not_touch_other_packages() {
        let (_dir, home) = setup();
        let mut lock = Lock::default();
        inserted(&home, &mut lock, "jq", "1.8.2");
        inserted(&home, &mut lock, "just", "1.59.0");
        lock.save(&home.lock()).unwrap();
        std::fs::remove_file(home.bins().join("jq")).unwrap();

        remove(&home, "jq").unwrap();

        assert!(!home.pkgs().join("jq").exists());
        assert!(
            home.pkgs()
                .join("just")
                .join("1.59.0")
                .join("just")
                .exists()
        );
        assert!(home.bins().join("just").exists());
        assert!(Lock::load(&home.lock()).unwrap().pkgs.contains_key("just"));
        assert!(!home.temp().join("jq.removing").exists());
    }

    #[test]
    fn a_failed_lock_save_puts_everything_back() {
        let (_dir, home) = setup();
        let mut lock = Lock::default();
        inserted(&home, &mut lock, "jq", "1.8.2");
        lock.save(&home.lock()).unwrap();
        // Make saving the lock fail: its temporary file's place is taken by a folder.
        std::fs::create_dir(home.lock().with_extension("toml.tmp")).unwrap();

        assert!(remove(&home, "jq").is_err());

        assert!(home.pkgs().join("jq").join("1.8.2").join("jq").exists());
        assert!(
            home.bins().join("jq").exists(),
            "link restored and resolves"
        );
        assert!(Lock::load(&home.lock()).unwrap().pkgs.contains_key("jq"));
    }

    /// A temporary `/Applications` with `zed` in it, as `boy i` leaves an app, with a
    /// command linked into it.
    fn app_inserted(dir: &Path, home: &Home) -> (PathBuf, PathBuf) {
        let folder = dir.join("Applications");
        let app = folder.join("Zed.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::write(app.join("Contents/MacOS/cli"), "x").unwrap();
        std::os::unix::fs::symlink(app.join("Contents/MacOS/cli"), home.bins().join("zed"))
            .unwrap();
        record(home, &app);
        (folder, app)
    }

    fn record(home: &Home, path: &Path) {
        let mut lock = Lock::default();
        lock.pkgs.insert(
            "zed".into(),
            Entry {
                version: "1.0".into(),
                pinned: false,
                file: "Zed.dmg".into(),
                bins: vec!["zed".into()],
                kind: Some(Kind::App),
                path: Some(path.to_string_lossy().into_owned()),
            },
        );
        lock.save(&home.lock()).unwrap();
    }

    fn recorded(home: &Home) -> bool {
        Lock::load(&home.lock()).unwrap().pkgs.contains_key("zed")
    }

    #[test]
    fn removes_an_app_its_links_and_record() {
        let (dir, home) = setup();
        let (folder, app) = app_inserted(dir.path(), &home);
        std::fs::create_dir(folder.join("Mine.app")).unwrap();

        remove_from(&home, "zed", &folder).unwrap();

        assert!(!app.exists());
        assert!(std::fs::symlink_metadata(home.bins().join("zed")).is_err());
        assert!(!recorded(&home));
        let left: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["Mine.app"]);
    }

    #[test]
    fn an_app_deleted_by_hand_only_loses_its_record() {
        let (dir, home) = setup();
        let (folder, app) = app_inserted(dir.path(), &home);
        std::fs::remove_dir_all(&app).unwrap();

        remove_from(&home, "zed", &folder).unwrap();

        assert!(std::fs::symlink_metadata(home.bins().join("zed")).is_err());
        assert!(!recorded(&home));
    }

    #[test]
    fn a_recorded_path_outside_the_folder_removes_nothing() {
        let (dir, home) = setup();
        let (folder, app) = app_inserted(dir.path(), &home);
        let outside = dir.path().join("Precious.app");
        std::fs::create_dir(&outside).unwrap();
        record(&home, &outside);

        let err = remove_from(&home, "zed", &folder).unwrap_err().to_string();

        assert!(err.contains("nothing was removed"), "{err}");
        assert!(outside.is_dir());
        assert!(app.is_dir());
        assert!(home.bins().join("zed").exists());
        assert!(recorded(&home));
    }

    #[test]
    fn a_failed_lock_save_puts_an_app_back() {
        let (dir, home) = setup();
        let (folder, app) = app_inserted(dir.path(), &home);
        std::fs::create_dir(home.lock().with_extension("toml.tmp")).unwrap();

        assert!(remove_from(&home, "zed", &folder).is_err());

        assert!(app.join("Contents/MacOS/cli").is_file());
        assert!(home.bins().join("zed").exists());
        assert!(recorded(&home));
    }

    #[test]
    fn unknown_package_is_an_error() {
        let (_dir, home) = setup();
        let err = remove(&home, "nope").unwrap_err();
        assert!(err.to_string().contains("not inserted"));
    }

    /// A registry copy with `zed` listing two traces, and a user home that has them.
    fn with_traces() -> (Vec<tempfile::TempDir>, Home, PathBuf) {
        let (boy, home) = setup();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            home.defs().join("zed.toml"),
            "name = \"zed\"\nfrom = \"github\"\nrepo = \"a/b\"\nbins = [\"zed\"]\n\
             [data]\ndirs = [\"~/.config/zed\", \"~/Library/Logs/Zed\"]\n[plat]\n",
        )
        .unwrap();
        let user = dir.path().join("user");
        std::fs::create_dir_all(user.join(".config/zed")).unwrap();
        std::fs::write(user.join(".config/zed/settings.json"), "{}").unwrap();
        (vec![boy, dir], home, user)
    }

    #[test]
    fn the_traces_of_a_removed_program_are_moved_to_the_trash_on_yes() {
        let (_dir, home, user) = with_traces();

        traces(
            &home,
            "zed",
            || Ok(user.clone()),
            &mut "y\n".as_bytes(),
            true,
        )
        .unwrap();

        assert!(!user.join(".config/zed").exists());
        assert!(user.join(".Trash/zed/settings.json").exists());
    }

    #[test]
    fn the_traces_stay_without_a_yes_and_a_program_without_data_asks_nothing() {
        let (_dir, home, user) = with_traces();

        traces(
            &home,
            "zed",
            || Ok(user.clone()),
            &mut "\n".as_bytes(),
            true,
        )
        .unwrap();
        traces(
            &home,
            "zed",
            || Ok(user.clone()),
            &mut "y\n".as_bytes(),
            false,
        )
        .unwrap();
        assert!(user.join(".config/zed/settings.json").exists());

        // No definition, or one without `[data]`: nothing to say.
        traces(
            &home,
            "nope",
            || Ok(user.clone()),
            &mut "y\n".as_bytes(),
            true,
        )
        .unwrap();
        std::fs::write(
            home.defs().join("jq.toml"),
            "name = \"jq\"\nfrom = \"github\"\nrepo = \"a/b\"\nbins = [\"jq\"]\n[plat]\n",
        )
        .unwrap();
        traces(
            &home,
            "jq",
            || Ok(user.clone()),
            &mut "y\n".as_bytes(),
            true,
        )
        .unwrap();
        assert!(user.join(".config/zed/settings.json").exists());
    }

    #[test]
    fn the_user_home_is_not_needed_when_there_is_nothing_to_offer() {
        let (_dir, home, _user) = with_traces();
        std::fs::write(
            home.defs().join("jq.toml"),
            "name = \"jq\"\nfrom = \"github\"\nrepo = \"a/b\"\nbins = [\"jq\"]\n[plat]\n",
        )
        .unwrap();
        let no_home = || -> Result<PathBuf> { bail!("HOME is not set") };

        traces(&home, "jq", no_home, &mut "y\n".as_bytes(), true).unwrap();
        traces(&home, "nope", no_home, &mut "y\n".as_bytes(), true).unwrap();
        assert!(traces(&home, "zed", no_home, &mut "y\n".as_bytes(), true).is_err());
    }
}
