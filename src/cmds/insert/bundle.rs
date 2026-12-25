//! The app side of `boy i`: putting a desktop app into its folder with its commands and
//! its record, and taking over one installed by hand (PRD section 6.5).

use std::io::BufRead;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::{fetch, is_ours_to_link};
use crate::apps;
use crate::defs::{self, Def};
use crate::from::Source;
use crate::home::Home;
use crate::lock::{Entry, Lock, Place};
use crate::pack::{self, Form};
use crate::talk;
use crate::undo::Undo;

/// Take over the app at `path`, which boy did not put there: only one installed by
/// hand, with the bundle identifier and Team ID of the release's app, and only after
/// a yes. An older app is replaced by the release; one of the same or a newer version
/// is recorded as it is and not touched. On any error, or without a yes, `folder` and
/// the lock are left as they were.
pub(super) fn take_over(
    home: &Home,
    def: &Def,
    pin: Option<&str>,
    path: &Path,
    folder: &Path,
    answers: Option<&mut dyn BufRead>,
) -> Result<()> {
    let name = def.main.name.as_str();
    let not_mine = || {
        format!(
            "{} already exists and boy did not put it there; remove or move it, then run this again",
            path.display()
        )
    };
    // Only a real app folder: a link, such as one into a Homebrew Caskroom, is not
    // an app put there by hand, and `boy r` could not remove it later.
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        bail!("{}", not_mine());
    }
    let rooms: Vec<&Path> = apps::CASKROOMS.iter().map(Path::new).collect();
    match apps::owner(path, &rooms) {
        Some(apps::Owner::Homebrew(cask)) => bail!(
            "{} was installed by Homebrew, so boy leaves it alone; to have it from boy, run `brew uninstall --cask {cask}`, then `boy i {name}`",
            path.display()
        ),
        Some(apps::Owner::AppStore) => bail!(
            "{} is from the App Store, so boy leaves it alone; to have it from boy, move it to the Trash, then run `boy i {name}`",
            path.display()
        ),
        None => {}
    }
    // Without a terminal there is no one to say yes: stop before any network.
    let Some(answers) = answers else {
        bail!("{}", not_mine());
    };
    let mine = apps::Bundle::installed(path, def.plst())
        .with_context(|| format!("cannot take over; {}", not_mine()))?;
    let plat = def.current_plat()?;
    let files: Vec<PathBuf> = def
        .files(Path::new(""), &mine.version)
        .into_iter()
        .map(|(_, f)| f)
        .collect();
    if let Some(missing) = files.iter().find(|f| !path.join(f).is_file()) {
        bail!(
            "`{}` is not in {} (check `bins`); {}",
            missing.display(),
            path.display(),
            not_mine()
        );
    }

    let source = Source::of(def);
    let (tag, version) = match pin {
        Some(version) => source.pinned(def, version, &def.expand(&plat.file, version))?,
        None => source.latest(def)?,
    };
    let file = def.expand(&plat.file, &version);
    let part = fetch(home, def, source, &tag, &version, &file)?;
    let mount = home.temp().join(format!("{name}-{version}.mount"));
    let decided = pack::with_app(
        &part,
        pack::Form::of(&plat.file),
        &plat.path,
        &mount,
        |app| apps::Bundle::released(app, def.plst()),
    )
    .and_then(|theirs| plan_take_over(&mine, &theirs, &version, pin.is_some()));
    let replace = match decided {
        Ok(replace) => replace,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e.context(not_mine()));
        }
    };

    let question = if replace {
        format!(
            "take over {} {} and replace it with {version}? [y/N] ",
            path.display(),
            mine.version
        )
    } else {
        format!("take over {} {}? [y/N] ", path.display(), mine.version)
    };
    // A running app cannot be replaced: say so before asking.
    if replace && let Err(e) = apps::check_not_running(path) {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    let mut answers = answers;
    if !talk::ask(&question, false, &mut answers) {
        let _ = std::fs::remove_file(&part);
        bail!("{}", not_mine());
    }

    let pinned = pin.is_some();
    let done = if replace {
        place_app(
            home,
            def,
            &version,
            pinned,
            &part,
            &file,
            Some(path),
            folder,
        )
    } else {
        let entry = Entry {
            version: mine.version.clone(),
            keep: pinned,
            file: def.expand(&plat.file, &mine.version),
            bins: def.commands().cloned().collect(),
            place: Place::App(path.to_path_buf()),
        };
        record_app(home, def, path, None, entry)
    };
    let _ = std::fs::remove_file(&part);
    done?;
    let pinned = if pinned { " (keep)" } else { "" };
    if replace {
        println!("took over {name} {} -> {version}{pinned}", mine.version);
    } else {
        println!("took over {name} {}{pinned}", mine.version);
    }
    Ok(())
}

/// Whether taking over replaces the installed app (`mine`) with the release's
/// (`theirs`, of `version`): only for the same app from the same developer. Without a
/// pin, an older app is replaced, and the same or a newer one stays; with a pin, any
/// other version is.
fn plan_take_over(
    mine: &apps::Bundle,
    theirs: &apps::Bundle,
    version: &str,
    pinned: bool,
) -> Result<bool> {
    theirs.check_same(&mine.id, &mine.team)?;
    if pinned {
        return Ok(mine.version != version);
    }
    match defs::compare_versions(version, &mine.version) {
        Some(order) => Ok(order == std::cmp::Ordering::Greater),
        None => bail!(
            "cannot compare the installed version `{}` with the release `{version}`",
            mine.version
        ),
    }
}

/// Download and verify an app's `.dmg` or `.zip`, copy the app into `folder` and record it.
/// `old` is the record of the version it replaces.
pub(super) fn put_app(
    home: &Home,
    def: &Def,
    tag: &str,
    version: &str,
    pinned: bool,
    old: Option<&Entry>,
    folder: &Path,
) -> Result<()> {
    let source = Source::of(def);
    let plat = def.current_plat()?;
    let file = def.expand(&plat.file, version);
    let old_path = old.and_then(Entry::app);
    // Fail early, before the download.
    if let Some(path) = old_path
        && apps::check_removable(folder, path)?
    {
        apps::check_not_running(path)?;
    }

    let part = fetch(home, def, source, tag, version, &file)?;
    let placed = place_app(home, def, version, pinned, &part, &file, old_path, folder);
    let _ = std::fs::remove_file(&part);
    placed?;
    if let Some(old) = old {
        let commands: Vec<String> = def.commands().cloned().collect();
        drop_old_links(home, old, &commands);
    }
    Ok(())
}

/// Copy the app out of the downloaded `.dmg` or `.zip` at `part` into `folder`, replacing the
/// app at `old_path`, and record it. The copy must be validly signed, and by the same
/// developer as the app it replaces.
#[allow(clippy::too_many_arguments)]
fn place_app(
    home: &Home,
    def: &Def,
    version: &str,
    pinned: bool,
    part: &Path,
    file: &str,
    old_path: Option<&Path>,
    folder: &Path,
) -> Result<()> {
    let name = def.main.name.as_str();
    let plat = def.current_plat()?;
    let mount = home.temp().join(format!("{name}-{version}.mount"));
    // An app has pairs only, so the files do not depend on `path`.
    let files: Vec<String> = def
        .files(Path::new(""), version)
        .into_iter()
        .map(|(_, file)| file.to_string_lossy().into_owned())
        .collect();
    let check = |app: &Path| {
        if let Some(missing) = files.iter().find(|file| !app.join(file).is_file()) {
            bail!("`{missing}` is not in `{}` (check `bins`)", plat.path);
        }
        let new = apps::Bundle::released(app, def.plst())?;
        match old_path {
            Some(old) if old.exists() => new.check_replaces(old).with_context(|| {
                format!(
                    "{} stays as it is; if the change of developer is expected, run `boy r {name}`, then `boy i {name}`",
                    old.display()
                )
            }),
            _ => Ok(()),
        }
    };
    apps::place(
        part,
        Form::of(&plat.file),
        &plat.path,
        &mount,
        folder,
        old_path,
        check,
        |path| {
            let entry = Entry {
                version: version.to_string(),
                keep: pinned,
                file: file.to_string(),
                bins: def.commands().cloned().collect(),
                place: Place::App(path.to_path_buf()),
            };
            record_app(home, def, path, old_path, entry)
        },
    )
}

/// Point the app's commands at the files inside the app at `path`, and record it.
/// These are the only absolute links boy makes: the app is outside the boy folder.
/// On an error the links are left as they were.
fn record_app(
    home: &Home,
    def: &Def,
    path: &Path,
    old: Option<&Path>,
    mut entry: Entry,
) -> Result<()> {
    // Links into the app, the replaced one too, are this program's.
    let ours: Vec<&Path> = [Some(path), old].into_iter().flatten().collect();
    entry.bins.clear();
    let mut undo = Undo::default();
    for (command, file) in def.files(Path::new(""), &entry.version) {
        if !is_ours_to_link(home, &command, &def.main.name, &ours) {
            continue;
        }
        undo.link(&path.join(file), &home.bins().join(&command))?;
        entry.bins.push(command);
    }
    let mut lock = Lock::load(&home.lock())?;
    lock.pkgs.insert(def.main.name.clone(), entry);
    lock.save(&home.lock())?;
    undo.keep();
    Ok(())
}

/// Remove the links into the old app that the new one no longer provides.
fn drop_old_links(home: &Home, old: &Entry, new: &[String]) {
    if let Some(app) = old.app() {
        home.unlink_into(app, new);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmds::insert::insert_into;
    use crate::undo::link;

    /// An app already in the folder stops before any network or change.
    #[test]
    fn an_app_boy_did_not_put_there_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path().join("home"));
        home.ensure().unwrap();
        let folder = dir.path().join("Applications");
        std::fs::create_dir_all(folder.join("Zed.app")).unwrap();
        let plat = defs::platform_key();
        std::fs::write(
            home.defs().join("zed.toml"),
            format!(
                "[main]\nname = \"zed\"\nkind = \"app\"\ninfo = \"x\"\nrepo = \"nobody/zed\"\n\
                 [plat]\n{plat} = {{ file = \"Zed.dmg\", path = \"Zed.app\" }}\n"
            ),
        )
        .unwrap();

        let err = insert_into(&home, "zed", None, &folder, None)
            .unwrap_err()
            .to_string();

        assert!(err.contains("already exists"), "{err}");
        assert!(folder.join("Zed.app").is_dir());
        assert!(!home.lock().exists());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    /// Refusals that come before any network: the repository does not exist.
    #[test]
    fn a_link_an_app_store_app_and_no_terminal_are_refused_before_the_network() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path().join("home"));
        home.ensure().unwrap();
        let folder = dir.path().join("Applications");
        std::fs::create_dir_all(&folder).unwrap();
        let plat = defs::platform_key();
        std::fs::write(
            home.defs().join("zed.toml"),
            format!(
                "[main]\nname = \"zed\"\nkind = \"app\"\ninfo = \"x\"\nrepo = \"nobody/zed\"\n\
                 [plat]\n{plat} = {{ file = \"Zed.dmg\", path = \"Zed.app\" }}\n"
            ),
        )
        .unwrap();
        let app = folder.join("Zed.app");
        let refused = |answer: &[u8]| {
            let mut answer = answer;
            let err = insert_into(&home, "zed", None, &folder, Some(&mut answer))
                .unwrap_err()
                .to_string();
            assert!(!home.lock().exists());
            assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
            err
        };

        // A link to an app elsewhere, as a Homebrew cask may leave.
        let elsewhere = dir.path().join("Caskroom/zed/1.0/Zed.app");
        crate::apps::tests::app_with_version(&elsewhere, "1.0");
        std::os::unix::fs::symlink(&elsewhere, &app).unwrap();
        assert!(refused(b"y\n").contains("did not put it there"));
        std::fs::remove_file(&app).unwrap();

        crate::apps::tests::app_with_version(&app, "1.0");
        std::fs::write(app.join("Contents/_MASReceipt"), "").unwrap();
        assert!(refused(b"y\n").contains("is from the App Store"));
        std::fs::remove_file(app.join("Contents/_MASReceipt")).unwrap();

        // Unsigned: not an app boy can tell apart from another.
        assert!(refused(b"y\n").contains("cannot take over"));
        assert!(app.join("Contents/Info.plist").is_file());
    }

    /// The app in the `.dmg` is not signed at all.
    #[test]
    fn an_app_without_its_files_or_a_signature_is_not_put_there() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Applications");
        std::fs::create_dir(&folder).unwrap();
        let home = Home::at(dir.path().join("home"));
        home.ensure().unwrap();
        let dmg = crate::pack::tests::image(dir.path(), |root| {
            crate::apps::tests::app_with_version(&root.join("Test.app"), "2.0")
        });
        let put = |bin: &str| {
            let def = Def::parse(&format!(
                "[main]\nname = \"test\"\ninfo = \"x\"\nkind = \"app\"\nrepo = \"a/b\"\n\
                 bins = [{{ test = \"Contents/MacOS/{bin}\" }}]\n\
                 [plat]\n{} = {{ file = \"T.dmg\", path = \"Test.app\" }}\n",
                defs::platform_key()
            ))
            .unwrap();
            let err = place_app(&home, &def, "2.0", false, &dmg, "T.dmg", None, &folder);
            assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
            assert!(!home.lock().exists());
            err.unwrap_err().to_string()
        };
        let err = put("nope");
        assert!(err.contains("`Contents/MacOS/nope` is not in"), "{err}");
        let err = put("test");
        assert!(err.contains("the signature of"), "{err}");
    }

    #[test]
    fn takes_over_only_the_same_app_and_replaces_only_an_older_one() {
        let bundle = |id: &str, version: &str, team: &str| apps::Bundle {
            id: id.into(),
            version: version.into(),
            team: team.into(),
        };
        let theirs = bundle("org.m0k.transmission", "4.1.5", "TEAM");
        let plan = |mine: &apps::Bundle, version: &str, pinned| {
            plan_take_over(mine, &theirs, version, pinned)
        };
        let same = |v| bundle("org.m0k.transmission", v, "TEAM");

        assert!(
            plan(&same("4.1.4"), "4.1.5", false).unwrap(),
            "older: replaced"
        );
        assert!(!plan(&same("4.1.5"), "4.1.5", false).unwrap(), "same: kept");
        assert!(
            !plan(&same("4.2.0"), "4.1.5", false).unwrap(),
            "newer: kept"
        );
        assert!(
            plan(&same("4.2.0"), "4.1.5", true).unwrap(),
            "pinned: that version"
        );
        assert!(!plan(&same("4.1.5"), "4.1.5", true).unwrap());

        let err = plan(&bundle("org.other", "4.1.5", "TEAM"), "4.1.5", false).unwrap_err();
        assert!(err.to_string().contains("org.other"), "{err}");
        let err = plan(
            &bundle("org.m0k.transmission", "4.1.5", "ELSE"),
            "4.1.5",
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("team `ELSE`"), "{err}");
        let err = plan(&same("4.1.5-beta"), "4.1.5", false).unwrap_err();
        assert!(err.to_string().contains("cannot compare"), "{err}");
    }

    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn takes_over_a_transmission_installed_by_hand() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Applications");
        std::fs::create_dir(&folder).unwrap();
        let app = folder.join("Transmission.app");
        let lock_of = |home: &Home| {
            Lock::load(&home.lock())
                .unwrap()
                .pkgs
                .get("transmission")
                .cloned()
        };
        // Put there by another boy home: for these homes it is an app put there by hand.
        let other = Home::at(dir.path().join("other"));
        insert_into(&other, "transmission", Some("4.1.4"), &folder, None).unwrap();
        assert_eq!(apps::version_of(&app, apps::SHORT).unwrap(), "4.1.4");

        let home = Home::at(dir.path().join("home"));
        // Without a terminal, or without a yes, nothing changes.
        let err = insert_into(&home, "transmission", None, &folder, None).unwrap_err();
        assert!(err.to_string().contains("did not put it there"), "{err}");
        let mut no: &[u8] = b"n\n";
        assert!(insert_into(&home, "transmission", None, &folder, Some(&mut no)).is_err());
        assert_eq!(lock_of(&home), None);
        assert_eq!(apps::version_of(&app, apps::SHORT).unwrap(), "4.1.4");
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);

        // Older than the latest release: replaced.
        let mut yes: &[u8] = b"y\n";
        insert_into(&home, "transmission", None, &folder, Some(&mut yes)).unwrap();
        let entry = lock_of(&home).unwrap();
        assert_ne!(entry.version, "4.1.4");
        assert_eq!(apps::version_of(&app, apps::SHORT).unwrap(), entry.version);
        assert_eq!(entry.app(), Some(app.as_path()));
        assert!(!entry.keep);

        // The same version: recorded, the app is not touched.
        let third = Home::at(dir.path().join("third"));
        let before = std::fs::metadata(&app).unwrap().modified().unwrap();
        let mut yes: &[u8] = b"y\n";
        insert_into(&third, "transmission", None, &folder, Some(&mut yes)).unwrap();
        assert_eq!(lock_of(&third).unwrap().version, entry.version);
        assert_eq!(std::fs::metadata(&app).unwrap().modified().unwrap(), before);
        assert_eq!(
            std::fs::read_link(third.bins().join("transmission")).unwrap(),
            app.join("Contents/MacOS/Transmission")
        );
        assert_eq!(std::fs::read_dir(third.temp()).unwrap().count(), 0);
    }

    #[test]
    fn a_running_app_is_refused_before_the_download() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path().join("home"));
        home.ensure().unwrap();
        let folder = dir.path().join("Applications");
        let app = folder.join("Zed.app");
        let _running = crate::apps::tests::Running::in_app(&app);
        let plat = defs::platform_key();
        let def = Def::parse(&format!(
            "[main]\nname = \"zed\"\nkind = \"app\"\ninfo = \"x\"\nrepo = \"nobody/zed\"\n\
             [plat]\n{plat} = {{ file = \"Zed.dmg\", path = \"Zed.app\" }}\n"
        ))
        .unwrap();
        let old = Entry {
            version: "1.0".into(),
            keep: false,
            file: "Zed.dmg".into(),
            bins: Vec::new(),
            place: Place::App(app.to_path_buf()),
        };

        let err = put_app(&home, &def, "v2.0", "2.0", false, Some(&old), &folder)
            .unwrap_err()
            .to_string();

        assert!(err.contains("is running"), "{err}");
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    /// An app whose commands are `links`, written as `a = "file", b = "file"`.
    fn app_def(links: &str) -> Def {
        let pairs: Vec<String> = links
            .split(", ")
            .filter(|p| !p.is_empty())
            .map(|p| format!("{{ {p} }}"))
            .collect();
        Def::parse(&format!(
            "[main]\nname = \"zed\"\nkind = \"app\"\ninfo = \"x\"\nrepo = \"a/zed\"\n\
             bins = [{}]\n[plat]\n",
            pairs.join(", ")
        ))
        .unwrap()
    }

    fn app_entry(app: &Path, commands: &[&str]) -> Entry {
        Entry {
            version: "1.0".into(),
            keep: false,
            file: "Zed.dmg".into(),
            bins: commands.iter().map(|c| c.to_string()).collect(),
            place: Place::App(app.to_path_buf()),
        }
    }

    /// A home, a stand-in for `/Applications` and `Zed.app` with two files in it.
    fn app_setup() -> (tempfile::TempDir, Home, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path().join("home"));
        home.ensure().unwrap();
        let folder = dir.path().join("Applications");
        let app = folder.join("Zed.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        std::fs::write(app.join("Contents/cli"), "cli").unwrap();
        std::fs::write(app.join("Contents/other"), "other").unwrap();
        (dir, home, folder, app)
    }

    #[test]
    fn a_command_links_into_the_app_and_goes_with_it() {
        let (_dir, home, folder, app) = app_setup();
        let def = app_def("zed = \"Contents/cli\"");

        record_app(&home, &def, &app, None, app_entry(&app, &["zed"])).unwrap();

        let at = home.bins().join("zed");
        assert_eq!(std::fs::read_link(&at).unwrap(), app.join("Contents/cli"));
        assert_eq!(std::fs::read_to_string(&at).unwrap(), "cli");

        crate::cmds::remove::remove_from(&home, "zed", &folder).unwrap();
        assert!(std::fs::symlink_metadata(&at).is_err());
        assert!(!app.exists());
    }

    #[test]
    fn links_are_put_back_when_the_app_cannot_be_recorded() {
        let (_dir, home, _folder, app) = app_setup();
        let def = app_def("a = \"Contents/cli\", b = \"Contents/other\"");
        let before = app.join("Contents/other");
        link(&before, &home.bins().join("a")).unwrap();
        // `b` cannot be linked: a file is in the way.
        std::fs::write(home.bins().join("b"), "mine").unwrap();

        assert!(record_app(&home, &def, &app, None, app_entry(&app, &["a", "b"])).is_err());

        let a = std::fs::read_link(home.bins().join("a")).unwrap();
        assert_eq!(a, before);
        assert_eq!(
            std::fs::read_to_string(home.bins().join("b")).unwrap(),
            "mine"
        );
        assert!(!home.lock().exists());
    }

    #[test]
    fn a_command_of_another_program_is_not_taken_over() {
        let (_dir, home, _folder, app) = app_setup();
        let def = app_def("zed = \"Contents/cli\", other = \"Contents/other\"");
        let theirs = Path::new("../pkgs/foo/1.0/zed");
        link(theirs, &home.bins().join("zed")).unwrap();

        record_app(&home, &def, &app, None, app_entry(&app, &[])).unwrap();

        assert_eq!(std::fs::read_link(home.bins().join("zed")).unwrap(), theirs);
        // The rest is linked, and only that is recorded.
        assert!(home.bins().join("other").exists());
        assert_eq!(
            Lock::load(&home.lock()).unwrap().pkgs["zed"].bins,
            ["other"]
        );
    }

    #[test]
    fn a_command_the_new_version_dropped_loses_its_link() {
        let (_dir, home, _folder, app) = app_setup();
        let def = app_def("a = \"Contents/cli\", b = \"Contents/other\", c = \"Contents/cli\"");
        record_app(&home, &def, &app, None, app_entry(&app, &["a", "b", "c"])).unwrap();
        // `c` was taken over by something else since.
        link(Path::new("elsewhere"), &home.bins().join("c")).unwrap();

        let new = app_def("a = \"Contents/cli\"");
        let commands: Vec<String> = new.commands().cloned().collect();
        drop_old_links(&home, &app_entry(&app, &["a", "b", "c"]), &commands);

        let there = |name: &str| std::fs::symlink_metadata(home.bins().join(name)).is_ok();
        assert!(there("a") && !there("b") && there("c"));
    }
}
