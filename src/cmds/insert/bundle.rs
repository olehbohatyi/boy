//! The app side of `boy i`: putting a desktop app into its folder with its commands and
//! its record, and taking over one installed by hand (PRD section 6.5).

use std::io::BufRead;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::{ask_tell, check, check_commands, link_commands, say_check};
use crate::apps;
use crate::defs::{self, Def};
use crate::home::{Home, Load};
use crate::line::{self, Step};
use crate::lock::{Entry, Keep, Lock, Place};
use crate::pack::{Form, Opened};
use crate::path as paths;
use crate::rels::Release;
use crate::stop;
use crate::talk::{self, show};
use crate::text;
use crate::undo::Undo;

/// An app at `path` that boy did not put there, but may take over.
pub(super) struct Mine {
    path: PathBuf,
    bundle: apps::Bundle,
    /// The release it is a copy of, to be recorded when it stays.
    installed: Release,
}

fn not_mine(path: &Path) -> String {
    format!("{}\n{}\n{}", show(path), text::NOT_BY_BOY, text::MOVE_IT)
}

/// Look at the app at `path`, before any network: only one installed by hand can be taken
/// over, and only with somebody to `ask`.
pub(super) fn look(home: &Home, def: &Def, path: &Path, ask: bool) -> Result<Mine> {
    let name = def.main.name.as_str();
    // Only a real app folder: a link, such as one into a Homebrew Caskroom, is not
    // an app put there by hand, and `boy r` could not remove it later.
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        bail!("{}", not_mine(path));
    }
    let rooms: Vec<&Path> = apps::CASKROOMS.iter().map(Path::new).collect();
    match apps::owner(path, &rooms) {
        Some(apps::Owner::Homebrew(cask)) => bail!(
            "{} is from Homebrew\n{}\nbrew uninstall --cask {cask}\nboy i {name}",
            show(path),
            text::FROM_BOY
        ),
        Some(apps::Owner::AppStore) => bail!(
            "{} is from the App Store\n{}\n{}",
            show(path),
            text::FROM_BOY,
            text::MOVE_IT
        ),
        None => {}
    }
    // Without a terminal there is no one to say yes: stop before any network.
    if !ask {
        bail!("{}", not_mine(path));
    }
    let bundle = apps::Bundle::installed(path, def.plst())
        .with_context(|| format!("cannot accept {name}\n{}", text::MOVE_IT))?;
    let installed = Release::of(def, &bundle.version)?;
    if let Some((_, missing)) = installed.bins.iter().find(|(_, f)| !path.join(f).is_file()) {
        bail!(
            "`{}` is not in {} (check `bins`)\n{}",
            show(missing),
            show(path),
            text::MOVE_IT
        );
    }
    check_commands(home, &installed, &[path.to_path_buf()])?;
    Ok(Mine {
        path: path.to_path_buf(),
        bundle,
        installed,
    })
}

/// Take over the app `mine`, with `release` downloaded as `load`: only when it has the
/// bundle identifier and Team ID of the release's app, and only after a yes. An older app
/// is replaced by the release; one of the same or a newer version is recorded as it is and
/// not touched. With a no, or on any error, `folder` and the lock are left as they were.
pub(super) fn take_over(
    home: &Home,
    mine: &Mine,
    release: &Release,
    load: &Load,
    pinned: bool,
    folder: &Path,
    answers: Option<&mut dyn BufRead>,
) -> Result<()> {
    let Mine {
        path,
        bundle: mine,
        installed,
    } = mine;
    let Release { name, version, .. } = release;
    let refused = || format!("cannot accept {name}");
    let Some(mut answers) = answers else {
        bail!("{}", not_mine(path));
    };
    // Once more: other programs were put in place during the download.
    check_commands(home, installed, std::slice::from_ref(path))?;
    // Open until the end: what is looked at now is what is copied after the yes.
    let opened = open(home, release, &load.part).with_context(refused)?;
    let replace = check_app(release, opened.app(), None)
        .and_then(|theirs| plan_take_over(mine, &theirs, version, pinned))
        .with_context(refused)?;

    // A running app cannot be replaced: say so before asking.
    if replace {
        apps::check_not_running(path)?;
    }
    let yes = {
        let _quiet = line::quiet();
        let question = if replace {
            eprintln!("{} {} -> {version}", show(path), mine.version);
            text::REPLACE
        } else {
            eprintln!("{} {}", show(path), mine.version);
            text::TAKE_OVER
        };
        talk::ask(question, &mut answers)
    };
    stop::check()?;
    if !yes {
        // The user's choice, not a failure.
        done!("{}", text::IN_PLACE);
        return Ok(());
    }

    let keep = if pinned { Keep::Quiet } else { Keep::No };
    let mark = keep.mark();
    if replace {
        place_app(home, release, keep, &opened, Some(path), folder)?;
        done!("accept {name} {} -> {version}{mark}", mine.version);
        say_check(release.kind, load.checked);
    } else {
        record_app(home, installed, keep, path)?;
        done!("accept {name} {}{mark}", mine.version);
    }
    // Closed before its file moves.
    drop(opened);
    if replace || installed.version == *version {
        keep_image(home, release, &load.part);
    }
    paths::say_others(home, installed);
    if pinned {
        ask_tell(home, name, Some(answers))?;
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
            "cannot compare the installed version {} with the release {version}",
            mine.version
        ),
    }
}

/// Where the file of an app stays, as it came: so its version can come back without a
/// download, also when it is no longer on the site.
fn image_of(home: &Home, release: &Release) -> PathBuf {
    let Release {
        name,
        version,
        file,
        ..
    } = release;
    home.pkgs().join(name).join(version).join(file)
}

/// Move the file of an app that is in place now from `part` into `pkgs/`. The app does not
/// need it, so a failure only warns.
fn keep_image(home: &Home, release: &Release, part: &Path) {
    let image = image_of(home, release);
    let dir = image.parent().expect("inside pkgs/");
    if let Err(e) = std::fs::create_dir_all(dir).and_then(|()| std::fs::rename(part, &image)) {
        warn!("cannot keep {}: {e}", show(&image));
    }
}

/// Put an app in place from its file in `pkgs/`, without a download. `false`, and nothing
/// is changed, when the file is not there or is not good any more: it comes down again,
/// and what is wrong with it then is said.
pub(super) fn put_back(
    home: &Home,
    release: &Release,
    keep: Keep,
    old: &Entry,
    folder: &Path,
) -> Result<bool> {
    let image = image_of(home, release);
    if !image.is_file() {
        return Ok(false);
    }
    check(home, release, Some(old), folder)?;
    let opened = open(home, release, &image).and_then(|opened| {
        check_app(release, opened.app(), old.app())?;
        Ok(opened)
    });
    stop::check()?;
    let Ok(opened) = opened else {
        return Ok(false);
    };
    place_app(home, release, keep, &opened, old.app(), folder)?;
    drop_old_links(home, old, release);
    Ok(true)
}

/// Copy the app in the `.dmg` or `.zip` at `part` into `folder` and record it. `old` is
/// the record of the version it replaces.
pub(super) fn put_app(
    home: &Home,
    release: &Release,
    keep: Keep,
    old: Option<&Entry>,
    folder: &Path,
    part: &Path,
) -> Result<()> {
    install_app(home, release, keep, part, old.and_then(Entry::app), folder)?;
    if let Some(old) = old {
        drop_old_links(home, old, release);
    }
    keep_image(home, release, part);
    Ok(())
}

/// Open the downloaded `.dmg` or `.zip` at `part` once, check the app in it, and put it
/// into `folder` in place of the app at `old`.
fn install_app(
    home: &Home,
    release: &Release,
    keep: Keep,
    part: &Path,
    old: Option<&Path>,
    folder: &Path,
) -> Result<()> {
    let opened = open(home, release, part)?;
    check_app(release, opened.app(), old)?;
    place_app(home, release, keep, &opened, old, folder)
}

fn open(home: &Home, release: &Release, part: &Path) -> Result<Opened> {
    let _step = Step::new(&release.title(), "opening");
    let Release { name, version, .. } = release;
    let mount = home.temp().join(format!("{name}-{version}.mount"));
    Opened::new(part, Form::of(&release.file), &release.path, &mount)
}

/// Check the app of a release while it is still in its file, so that a refused one is
/// never copied: it has the files of its commands, a valid signature and, when it is to
/// replace the app at `old`, the same developer.
fn check_app(release: &Release, app: &Path, old: Option<&Path>) -> Result<apps::Bundle> {
    if let Some((_, missing)) = release.bins.iter().find(|(_, f)| !app.join(f).is_file()) {
        bail!(
            "`{}` is not in `{}` (check `bins`)",
            show(missing),
            release.path
        );
    }
    let _step = Step::new(&release.title(), "checking");
    let new = apps::Bundle::released(app, &release.plst)?;
    if let Some(old) = old.filter(|old| old.exists()) {
        new.check_replaces(old)
            .with_context(|| format!("\n{}", text::OLD_APP))?;
    }
    Ok(new)
}

/// Copy the checked app into `folder`, replacing the app at `old_path`, and record it. The
/// signature is checked again on the copy: a disk may be full or broken.
fn place_app(
    home: &Home,
    release: &Release,
    keep: Keep,
    opened: &Opened,
    old_path: Option<&Path>,
    folder: &Path,
) -> Result<()> {
    let title = release.title();
    let _step = Step::new(&title, "copying");
    apps::place(
        opened,
        folder,
        old_path,
        |copy| {
            let _step = Step::new(&title, "checking");
            apps::check_intact(copy)?;
            stop::check()
        },
        |path| record_app(home, release, keep, path),
    )
}

/// Point the app's commands at the files inside the app at `path`, and record it.
/// These are the only absolute links boy makes: the app is outside the boy folder.
/// On an error the links are left as they were.
fn record_app(home: &Home, release: &Release, keep: Keep, path: &Path) -> Result<()> {
    let mut undo = Undo::default();
    let linked = link_commands(home, release, path, &mut undo)?;
    let entry = Entry {
        version: release.version.clone(),
        keep,
        file: release.file.clone(),
        bins: linked,
        place: Place::App(path.to_path_buf()),
    };
    let mut lock = Lock::load(&home.lock())?;
    lock.pkgs.insert(release.name.clone(), entry);
    lock.save(&home.lock())?;
    undo.keep();
    Ok(())
}

/// Remove the links into the old app that the new one no longer provides.
fn drop_old_links(home: &Home, old: &Entry, new: &Release) {
    if let Some(app) = old.app() {
        let commands: Vec<String> = new.bins.iter().map(|(name, _)| name.clone()).collect();
        home.unlink_into(app, &commands);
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

        assert!(err.contains("not inserted by boy"), "{err}");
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
        assert!(refused(b"y\n").contains("not inserted by boy"));
        std::fs::remove_file(&app).unwrap();

        crate::apps::tests::app_with_version(&app, "1.0");
        std::fs::write(app.join("Contents/_MASReceipt"), "").unwrap();
        assert!(refused(b"y\n").contains("is from the App Store"));
        std::fs::remove_file(app.join("Contents/_MASReceipt")).unwrap();

        // Unsigned: not an app boy can tell apart from another.
        assert!(refused(b"y\n").contains("cannot accept zed"));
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
            let release = Release::of(&def, "2.0").unwrap();
            let err = install_app(&home, &release, Keep::No, &dmg, None, &folder);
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
        assert!(err.to_string().contains("signatures mismatch"), "{err}");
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
        assert!(err.to_string().contains("not inserted by boy"), "{err}");
        let mut no: &[u8] = b"n\n";
        insert_into(&home, "transmission", None, &folder, Some(&mut no)).unwrap();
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
        assert_eq!(entry.keep, Keep::No);

        // Deleted by hand: inserted once more.
        std::fs::remove_dir_all(&app).unwrap();
        insert_into(&home, "transmission", None, &folder, None).unwrap();
        assert_eq!(apps::version_of(&app, apps::SHORT).unwrap(), entry.version);
        assert_eq!(lock_of(&home).unwrap(), entry);

        // The same version: recorded, the app is not touched.
        let third = Home::at(dir.path().join("third"));
        let before = std::fs::metadata(&app).unwrap().modified().unwrap();
        // Asked for by name it is kept, and a second question comes.
        let mut yes: &[u8] = b"y\ny\n";
        insert_into(
            &third,
            "transmission",
            Some(&entry.version),
            &folder,
            Some(&mut yes),
        )
        .unwrap();
        let taken = lock_of(&third).unwrap();
        assert_eq!(taken.version, entry.version);
        assert_eq!(taken.keep, Keep::Tell(None));
        assert_eq!(std::fs::metadata(&app).unwrap().modified().unwrap(), before);
        assert_eq!(
            std::fs::read_link(third.bins().join("transmission")).unwrap(),
            app.join("Contents/MacOS/Transmission")
        );
        assert_eq!(std::fs::read_dir(third.temp()).unwrap().count(), 0);
    }

    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn a_version_of_an_app_comes_back_from_its_file_on_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Applications");
        std::fs::create_dir(&folder).unwrap();
        let app = folder.join("Transmission.app");
        let home = Home::at(dir.path().join("home"));
        let insert = |pin| insert_into(&home, "transmission", pin, &folder, None).unwrap();
        let is = |version: &str| {
            assert_eq!(apps::version_of(&app, apps::SHORT).unwrap(), version);
            let entry = Lock::load(&home.lock()).unwrap().pkgs["transmission"].clone();
            assert_eq!(entry.version, version);
            assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
        };
        insert(Some("4.1.4"));
        insert(Some("4.1.5"));
        is("4.1.5");

        // From here on any request panics.
        let _web = crate::http::fake::Web::new();
        insert(Some("4.1.4"));
        is("4.1.4");
        insert(Some("4.1.5"));
        is("4.1.5");
        // Deleted by hand: repaired from there too.
        std::fs::remove_dir_all(&app).unwrap();
        insert(None);
        is("4.1.5");

        crate::cmds::remove::remove_from(&home, "transmission", &folder).unwrap();
        assert!(!home.pkgs().join("transmission").exists());
    }

    #[test]
    fn a_file_on_the_disk_that_is_not_good_changes_nothing() {
        let (dir, home, folder, app) = app_setup();
        let release = app_release("");
        let old = app_entry(&app, &[]);
        let put = || put_back(&home, &release, Keep::No, &old, &folder).unwrap();
        assert!(!put(), "none is there");

        // Not signed, and then not an image at all.
        let dmg = crate::pack::tests::image(dir.path(), |root| {
            crate::apps::tests::app_with_version(&root.join("Zed.app"), "1.0")
        });
        keep_image(&home, &release, &dmg);
        assert!(!dmg.exists() && image_of(&home, &release).is_file());
        let before = crate::http::fake::contents(&folder);
        assert!(!put());
        std::fs::write(image_of(&home, &release), "half").unwrap();
        assert!(!put());

        assert_eq!(crate::http::fake::contents(&folder), before);
        assert!(!home.lock().exists());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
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
        let release = Release::of(&def, "2.0").unwrap();
        let old = Entry {
            version: "1.0".into(),
            keep: Keep::No,
            file: "Zed.dmg".into(),
            bins: Vec::new(),
            place: Place::App(app.to_path_buf()),
        };

        let err = check(&home, &release, Some(&old), &folder)
            .unwrap_err()
            .to_string();

        assert!(err.contains("is running"), "{err}");
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    /// An app the user deleted by hand: `boy i` does not say that it is there already.
    #[test]
    fn a_deleted_app_is_repaired() {
        use crate::http::fake::{Reply, Web};
        let (_dir, home, folder, app) = app_setup();
        let def = format!(
            "[main]\nname = \"zed\"\nkind = \"app\"\ninfo = \"x\"\nrepo = \"a/zed\"\n\
             site = \"https://gone.invalid/{{version}}/{{file}}\"\n\
             [plat]\n{} = {{ file = \"Zed.dmg\", path = \"Zed.app\" }}\n",
            defs::platform_key()
        );
        std::fs::write(home.defs().join("zed.toml"), def).unwrap();
        let mut lock = Lock::default();
        let mut entry = app_entry(&app, &[]);
        entry.keep = Keep::Tell(Some("1.1".into()));
        lock.pkgs.insert("zed".into(), entry.clone());
        lock.save(&home.lock()).unwrap();
        let web = Web::new();
        web.on(
            "https://github.com/a/zed/releases/tag/v1.0",
            Reply::Data(Vec::new()),
        );
        // It comes back in its version.
        let file = "https://gone.invalid/1.0/Zed.dmg";
        web.on(file, Reply::Status(404));
        let insert = || insert_into(&home, "zed", None, &folder, None);

        insert().unwrap();
        assert_eq!(web.asked(file), 0, "it is there");

        std::fs::remove_dir_all(&app).unwrap();
        insert().unwrap_err();
        assert_eq!(web.asked(file), 1);
        assert_eq!(Lock::load(&home.lock()).unwrap().pkgs["zed"], entry);
    }

    /// The app updated itself since, so the recorded version must not replace it.
    #[test]
    fn a_lost_link_to_an_app_is_made_again_for_the_version_that_is_there() {
        let (_dir, home, folder, app) = app_setup();
        let def = format!(
            "[main]\nname = \"zed\"\nkind = \"app\"\ninfo = \"x\"\nrepo = \"a/zed\"\n\
             bins = [{{ zed = \"cli\" }}]\n\
             [plat]\n{} = {{ file = \"Zed.dmg\", path = \"Zed.app\" }}\n",
            defs::platform_key()
        );
        std::fs::write(home.defs().join("zed.toml"), def).unwrap();
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        std::fs::write(app.join("cli"), "x").unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            "<plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key>\
             <string>1.5</string></dict></plist>",
        )
        .unwrap();
        let mut lock = Lock::default();
        lock.pkgs.insert("zed".into(), app_entry(&app, &["zed"]));
        lock.save(&home.lock()).unwrap();
        // Any request panics.
        let _web = crate::http::fake::Web::new();

        insert_into(&home, "zed", None, &folder, None).unwrap();

        let link = std::fs::read_link(home.bins().join("zed")).unwrap();
        assert_eq!(link, app.join("cli"));
        assert_eq!(Lock::load(&home.lock()).unwrap().pkgs["zed"].version, "1.5");
    }

    /// An app whose commands are `links`, written as `a = "file", b = "file"`.
    fn app_release(links: &str) -> Release {
        let pairs: Vec<String> = links
            .split(", ")
            .filter(|p| !p.is_empty())
            .map(|p| format!("{{ {p} }}"))
            .collect();
        let def = Def::parse(&format!(
            "[main]\nname = \"zed\"\nkind = \"app\"\ninfo = \"x\"\nrepo = \"a/zed\"\n\
             bins = [{}]\n[plat]\n{} = {{ file = \"Zed.dmg\", path = \"Zed.app\" }}\n",
            pairs.join(", "),
            defs::platform_key()
        ))
        .unwrap();
        Release::of(&def, "1.0").unwrap()
    }

    fn app_entry(app: &Path, commands: &[&str]) -> Entry {
        Entry {
            version: "1.0".into(),
            keep: Keep::No,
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
        let release = app_release("zed = \"Contents/cli\"");

        record_app(&home, &release, Keep::No, &app).unwrap();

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
        let release = app_release("a = \"Contents/cli\", b = \"Contents/other\"");
        let before = app.join("Contents/other");
        link(&before, &home.bins().join("a")).unwrap();
        // `b` cannot be linked: a file is in the way.
        std::fs::write(home.bins().join("b"), "mine").unwrap();

        assert!(record_app(&home, &release, Keep::No, &app).is_err());

        let a = std::fs::read_link(home.bins().join("a")).unwrap();
        assert_eq!(a, before);
        assert_eq!(
            std::fs::read_to_string(home.bins().join("b")).unwrap(),
            "mine"
        );
        assert!(!home.lock().exists());
    }

    /// Before the download: the fake web has no answers, so any request would panic.
    #[test]
    fn an_app_whose_command_is_taken_is_not_inserted() {
        let (dir, home, folder, app) = app_setup();
        std::fs::remove_dir_all(&app).unwrap();
        let _web = crate::http::fake::Web::new();
        let release = app_release("other = \"Contents/other\", zed = \"Contents/cli\"");
        link(Path::new("../pkgs/foo/1.0/zed"), &home.bins().join("zed")).unwrap();
        let before = crate::http::fake::contents(dir.path());

        let err = check(&home, &release, None, &folder).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!(
                "zed has a command zed\nit is taken by {}\n\
                 move it, then retry\nnothing has changed",
                show(&home.bins().join("zed"))
            )
        );
        assert_eq!(crate::http::fake::contents(dir.path()), before);
    }

    #[test]
    fn a_command_the_new_version_dropped_loses_its_link() {
        let (_dir, home, _folder, app) = app_setup();
        let release =
            app_release("a = \"Contents/cli\", b = \"Contents/other\", c = \"Contents/cli\"");
        record_app(&home, &release, Keep::No, &app).unwrap();
        // `c` was taken over by something else since.
        link(Path::new("elsewhere"), &home.bins().join("c")).unwrap();

        let new = app_release("a = \"Contents/cli\"");
        drop_old_links(&home, &app_entry(&app, &["a", "b", "c"]), &new);

        let there = |name: &str| std::fs::symlink_metadata(home.bins().join(name)).is_ok();
        assert!(there("a") && !there("b") && there("c"));
    }
}
