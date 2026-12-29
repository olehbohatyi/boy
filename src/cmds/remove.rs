//! `boy r <name>`.

use std::io::{BufRead, IsTerminal};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::apps;
use crate::cmds::for_each;
use crate::data;
use crate::defs::Def;
use crate::home::{self, Home};
use crate::init;
use crate::lock::{Entry, Lock};
use crate::stop;
use crate::talk::{self, show};
use crate::text;
use crate::undo::Undo;

/// The name of boy in its own registry.
const BOY: &str = "boy";

/// How boy is installed. It finds the home that `boy r boy` left and goes back into it.
const INSTALL: &str = "curl -fsSL https://github.com/olehbohatyi/boy/raw/main/install.sh | sh";

/// Remove each of `names`, then ask once about the traces of all that are gone. One that
/// fails does not stop the others.
pub fn remove(home: &Home, names: &[&str]) -> Result<()> {
    let tty = std::io::stdin().is_terminal();
    remove_with(home, names, &mut std::io::stdin().lock(), tty)
}

/// `remove` with the answers read from `input`; without a terminal, `tty`, there is nobody
/// to ask.
fn remove_with(home: &Home, names: &[&str], input: &mut impl BufRead, tty: bool) -> Result<()> {
    let mut gone = Vec::new();
    let done = for_each(names, text::SOME_REMOVES, |name| {
        if name == BOY && !is_sure(home, input, tty)? {
            return Ok(());
        }
        remove_from(home, name, Path::new(apps::FOLDER))?;
        if name == BOY {
            println!("{}\n{INSTALL}", text::GET_BACK);
        }
        gone.push(name);
        Ok(())
    });
    stop::check()?;
    let user = || {
        let user = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(PathBuf::from(user))
    };
    traces(home, &gone, user, input, tty)?;
    done
}

/// Whether to remove boy itself. The other programs stay and go on working, but nothing
/// updates them any more, so boy asks first.
fn is_sure(home: &Home, input: &mut impl BufRead, tty: bool) -> Result<bool> {
    if !Lock::load(&home.lock())?.pkgs.contains_key(BOY) {
        // There is nothing to ask about: `remove_from` says so.
        return Ok(true);
    }
    if !tty {
        eprintln!("{}", text::NOBODY);
        return Ok(false);
    }
    let yes = talk::ask(text::REMOVE_BOY, input);
    stop::check()?;
    if !yes {
        println!("{}", text::UNCHANGED);
    }
    Ok(yes)
}

/// The programs are gone; if their definitions list traces under `user`, offer to move them
/// to the Trash. This can fail without a program coming back. `user` is the user's home,
/// asked for only when there is something to offer.
fn traces(
    home: &Home,
    names: &[&str],
    user: impl FnOnce() -> Result<PathBuf>,
    input: &mut impl BufRead,
    tty: bool,
) -> Result<()> {
    let mut dirs = Vec::new();
    for name in names {
        // Gone from the registry or unreadable: nothing is known about its traces.
        let def = Def::find_or_warn(&home.defs(), name, "its traces are left alone");
        dirs.extend(
            def.and_then(|def| def.data)
                .into_iter()
                .flat_map(|d| d.dirs),
        );
    }
    if dirs.is_empty() {
        return Ok(());
    }
    data::offer(&user()?, home.root(), &dirs, input, tty)
}

/// `remove` with the folder apps are in.
pub fn remove_from(home: &Home, name: &str, folder: &Path) -> Result<()> {
    let mut lock = Lock::load(&home.lock())?;
    let Some(entry) = lock.pkgs.get(name).cloned() else {
        bail!("{name} is not inserted\n{}", text::SEE_LISTED);
    };

    home.ensure()?;
    if let Some(path) = entry.app() {
        return remove_app(home, &mut lock, name, &entry, path, folder);
    }

    // 0. Write the new `init.sh` aside, so a program that cannot be described fails first.
    let mut after = lock.clone();
    after.pkgs.remove(name);
    let pending = init::prepare(home, &after)?;

    // 1. Until the lock is saved this is undone on any error, so a failed removal leaves
    //    the package as it was.
    let mut undo = Undo::default();
    let trash = move_out(home, name, &mut undo)?;

    let ours = Path::new("..").join("pkgs").join(name);
    pending.commit_with(&mut undo)?;
    unlink_and_forget(home, &mut lock, name, &entry.bins, &ours, &mut undo)?;
    undo.keep();
    pending.announce(home);

    // 4. The package is gone for boy now; deleting the moved files can only leave clutter.
    if let Some(trash) = trash {
        home::discard(&trash);
    }
    println!("remove {name} {}", entry.version);
    Ok(())
}

/// Move all versions of a program, or the release files of an app, out of `pkgs/` in one
/// rename. Returns where they are now, if there were any.
fn move_out(home: &Home, name: &str, undo: &mut Undo) -> Result<Option<PathBuf>> {
    let pkg_dir = home.pkgs().join(name);
    let trash = home.temp().join(format!("{name}.removing"));
    if trash.exists() {
        std::fs::remove_dir_all(&trash)?;
    }
    match undo.rename(&pkg_dir, &trash) {
        Ok(()) => Ok(Some(trash)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot remove {}", show(&pkg_dir))),
    }
}

/// Remove an app the same way: set it aside, drop its links and record, then delete.
fn remove_app(
    home: &Home,
    lock: &mut Lock,
    name: &str,
    entry: &Entry,
    path: &Path,
    folder: &Path,
) -> Result<()> {
    let mut undo = Undo::default();
    let aside = if apps::check_removable(folder, path)? {
        apps::check_not_running(path)?;
        Some(apps::set_aside(path, &mut undo)?)
    } else {
        None
    };

    let images = move_out(home, name, &mut undo)?;

    // An app's commands are links into the app itself.
    unlink_and_forget(home, lock, name, &entry.bins, path, &mut undo)?;
    undo.keep();

    match aside {
        Some(aside) => {
            home::discard(&aside);
        }
        None => println!("{}\n{}", show(path), text::GONE),
    }
    if let Some(images) = images {
        home::discard(&images);
    }
    println!("remove {name} {}", entry.version);
    Ok(())
}

/// 2. Remove the package's links (only those still pointing into it), then
/// 3. drop it from the lock. `undo` can take both back.
fn unlink_and_forget(
    home: &Home,
    lock: &mut Lock,
    name: &str,
    bins: &[String],
    ours: &Path,
    undo: &mut Undo,
) -> Result<()> {
    for bin in bins {
        let link = home.bins().join(bin);
        match std::fs::read_link(&link) {
            Ok(target) if target.starts_with(ours) => undo.unlink(&link)?,
            Ok(_) => warn!("{} points elsewhere\n{}", show(&link), text::IN_PLACE),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => warn!("{} is not a symlink\n{}", show(&link), text::IN_PLACE),
        }
    }
    lock.pkgs.remove(name);
    lock.save(&home.lock())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::Place;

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
                keep: crate::lock::Keep::No,
                file: String::new(),
                bins: vec![name.into()],
                place: Place::Pkgs,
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

        remove(&home, &["jq"]).unwrap();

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

        remove(&home, &["jq"]).unwrap();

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
            "[main]\nname = \"jdk\"\ninfo = \"x\"\nrepo = \"a/b\"\nbins = [\"jdk\"]\n\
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

        remove(&home, &["jdk"]).unwrap();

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

        assert!(remove(&home, &["jdk"]).is_err());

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

        remove(&home, &["jq"]).unwrap();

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

        remove(&home, &["jq"]).unwrap();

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

        assert!(remove(&home, &["jq"]).is_err());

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
                keep: crate::lock::Keep::No,
                file: "Zed.dmg".into(),
                bins: vec!["zed".into()],
                place: Place::App(path.to_path_buf()),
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
        let images = home.pkgs().join("zed");
        std::fs::create_dir_all(images.join("1.0")).unwrap();

        remove_from(&home, "zed", &folder).unwrap();

        assert!(!app.exists() && !images.exists());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
        assert!(std::fs::symlink_metadata(home.bins().join("zed")).is_err());
        assert!(!recorded(&home));
        let left: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["Mine.app"]);
    }

    #[test]
    fn a_running_app_is_not_removed() {
        let (dir, home) = setup();
        let (folder, app) = app_inserted(dir.path(), &home);
        let _running = apps::tests::Running::in_app(&app);

        let err = remove_from(&home, "zed", &folder).unwrap_err().to_string();

        assert!(err.contains("quit it"), "{err}");
        assert!(app.is_dir());
        assert!(recorded(&home));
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
        let images = home.pkgs().join("zed/1.0");
        std::fs::create_dir_all(&images).unwrap();

        assert!(remove_from(&home, "zed", &folder).is_err());

        assert!(images.is_dir());
        assert!(app.join("Contents/MacOS/cli").is_file());
        assert!(home.bins().join("zed").exists());
        assert!(recorded(&home));
    }

    #[test]
    fn boy_goes_only_after_a_yes_and_the_others_stay() {
        let (_d, home) = setup();
        let mut lock = Lock::default();
        inserted(&home, &mut lock, "boy", "0.9.2");
        inserted(&home, &mut lock, "jq", "1.8.2");
        lock.save(&home.lock()).unwrap();
        let there = || {
            let lock = Lock::load(&home.lock()).unwrap();
            lock.pkgs.keys().cloned().collect::<Vec<_>>()
        };
        for (answer, tty) in [("\n", true), ("n\n", true), ("y\n", false)] {
            remove_with(&home, &["boy"], &mut answer.as_bytes(), tty).unwrap();
            assert_eq!(there(), ["boy", "jq"], "{answer:?} {tty}");
        }

        remove_with(&home, &["boy"], &mut "y\n".as_bytes(), true).unwrap();

        assert_eq!(there(), ["jq"]);
        assert!(home.bins().join("jq").exists());
        assert!(std::fs::symlink_metadata(home.bins().join("boy")).is_err());
        // Not there: an error and no question.
        let mut left = "y\n".as_bytes();
        let err = remove_with(&home, &["boy"], &mut left, true).unwrap_err();
        assert!(err.to_string().starts_with("boy is not inserted"), "{err}");
        assert_eq!(left.len(), 2);
    }

    #[test]
    fn the_way_back_is_the_one_of_the_readme() {
        assert!(include_str!("../../README.md").contains(INSTALL));
    }

    #[test]
    fn unknown_package_is_an_error() {
        let (_dir, home) = setup();
        let err = remove(&home, &["nope"]).unwrap_err();
        assert!(err.to_string().contains("not inserted"));
    }

    #[test]
    fn several_go_and_one_that_is_not_there_does_not_stop_them() {
        use crate::http::fake::Web;
        let web = Web::new();
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        web.registry(&["one", "two"]);
        for name in ["one", "two"] {
            web.release(name, "1.0");
        }
        crate::cmds::insert::insert_all(&home, &["one", "two"]).unwrap();

        let err = remove(&home, &["one", "nope", "two"]).unwrap_err();

        assert_eq!(err.to_string(), "some removes failed");
        assert!(Lock::load(&home.lock()).unwrap().pkgs.is_empty());
        assert_eq!(std::fs::read_dir(home.bins()).unwrap().count(), 0);
    }

    /// A registry copy with `zed` listing two traces, and a user home that has them.
    fn with_traces() -> (Vec<tempfile::TempDir>, Home, PathBuf) {
        let (boy, home) = setup();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            home.defs().join("zed.toml"),
            "[main]\nname = \"zed\"\ninfo = \"x\"\nrepo = \"a/b\"\nbins = [\"zed\"]\n\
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
            &["zed"],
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
            &["zed"],
            || Ok(user.clone()),
            &mut "\n".as_bytes(),
            true,
        )
        .unwrap();
        traces(
            &home,
            &["zed"],
            || Ok(user.clone()),
            &mut "y\n".as_bytes(),
            false,
        )
        .unwrap();
        assert!(user.join(".config/zed/settings.json").exists());

        // No definition, or one without `[data]`: nothing to say.
        traces(
            &home,
            &["nope"],
            || Ok(user.clone()),
            &mut "y\n".as_bytes(),
            true,
        )
        .unwrap();
        std::fs::write(
            home.defs().join("jq.toml"),
            "[main]\nname = \"jq\"\ninfo = \"x\"\nrepo = \"a/b\"\nbins = [\"jq\"]\n[plat]\n",
        )
        .unwrap();
        traces(
            &home,
            &["jq"],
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
            "[main]\nname = \"jq\"\ninfo = \"x\"\nrepo = \"a/b\"\nbins = [\"jq\"]\n[plat]\n",
        )
        .unwrap();
        let no_home = || -> Result<PathBuf> { bail!("HOME is not set") };

        traces(&home, &["jq"], no_home, &mut "y\n".as_bytes(), true).unwrap();
        traces(&home, &["nope"], no_home, &mut "y\n".as_bytes(), true).unwrap();
        assert!(traces(&home, &["zed"], no_home, &mut "y\n".as_bytes(), true).is_err());
    }
}
