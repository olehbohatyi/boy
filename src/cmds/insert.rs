//! `boy i <name>`: insert a program.

mod bundle;

use std::io::{BufRead, IsTerminal};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::apps;
use crate::defs::{self, Def, Kind};
use crate::from::Source;
use crate::home::{self, Home};
use crate::http;
use crate::init;
use crate::lock::{Entry, Lock, Place};
use crate::pack::{self, Form};
use crate::sums::{self, Sums};
use crate::sync;
use crate::undo::{Undo, link};

/// Install the latest release of `name`, or with `pin` that exact version, pinned.
pub fn insert(home: &Home, name: &str, pin: Option<&str>) -> Result<()> {
    let mut stdin = std::io::stdin().lock();
    let tty = std::io::stdin().is_terminal();
    let answers: Option<&mut dyn BufRead> = if tty { Some(&mut stdin) } else { None };
    insert_into(home, name, pin, Path::new(apps::FOLDER), answers)
}

/// `insert` with the folder apps go to, and where answers come from: `None` when
/// there is no terminal to ask on.
fn insert_into(
    home: &Home,
    name: &str,
    pin: Option<&str>,
    folder: &Path,
    answers: Option<&mut dyn BufRead>,
) -> Result<()> {
    if let Some(version) = pin {
        defs::check_version(version)?;
    }
    home.ensure()?;
    // Not in the local copy: the registry may have it by now.
    let def = match Def::find(&home.defs(), name)? {
        Some(def) => def,
        None => {
            eprintln!("updating the registry");
            sync::refresh(home)?;
            Def::load(&home.defs(), name)?
        }
    };
    let source = Source::of(&def);
    // Fail early, before any network, when this system has no release file.
    let plat = def.current_plat()?;

    let mut lock = Lock::load(&home.lock())?;
    // With another version installed, `name@version` switches to it (the rollback path).
    let mut previous: Option<Entry> = None;
    if let Some(entry) = lock.pkgs.get_mut(name) {
        match pin {
            Some(version) if version == entry.version => {
                if entry.keep {
                    println!("{name} {version} is already inserted and kept");
                } else {
                    entry.keep = true;
                    lock.save(&home.lock())?;
                    println!("keeping {name} {version}");
                }
                return Ok(());
            }
            Some(_) => previous = Some(entry.clone()),
            None => {
                println!("{name} {} is already inserted", entry.version);
                return Ok(());
            }
        }
    }

    match &previous {
        Some(old) => check_same_kind(name, old, &def)?,
        // An app put there by hand may be taken over (PRD section 6.5).
        None if def.main.kind == Kind::App => {
            let path = folder.join(&plat.path);
            if std::fs::symlink_metadata(&path).is_ok() {
                return bundle::take_over(home, &def, pin, &path, folder, answers);
            }
        }
        None => {}
    }

    let (tag, version) = match pin {
        Some(version) => source.pinned(&def, version, &def.expand(&plat.file, version))?,
        None => source.latest(&def)?,
    };

    put(
        home,
        &def,
        &tag,
        &version,
        pin.is_some(),
        previous.as_ref(),
        folder,
    )?;

    let pinned = if pin.is_some() { " (keep)" } else { "" };
    let note = def.init.as_ref().and_then(|init| init.note.clone());
    match previous {
        Some(old) => {
            // An app was replaced in place; only a program leaves a folder behind.
            if def.main.kind == Kind::Cli {
                home.drop_version(name, &old.version);
            }
            println!("switched {name} {} -> {version}{pinned}", old.version);
        }
        None => println!("inserted {name} {version}{pinned}"),
    }
    if let Some(note) = note {
        println!("{note}");
    }
    Ok(())
}

/// Put one version in place, a program or an app. `old` is the record of the
/// installed version, which an app replaces in `folder`.
pub fn put(
    home: &Home,
    def: &Def,
    tag: &str,
    version: &str,
    pinned: bool,
    old: Option<&Entry>,
    folder: &Path,
) -> Result<()> {
    match def.main.kind {
        Kind::Cli => put_version(home, def, tag, version, pinned),
        Kind::App => bundle::put_app(home, def, tag, version, pinned, old, folder),
    }
}

/// Download, verify and unpack one version into `pkgs/<name>/<version>/`, point the
/// links at it and record it in the lock. Other versions in `pkgs/<name>/` stay.
fn put_version(home: &Home, def: &Def, tag: &str, version: &str, pinned: bool) -> Result<()> {
    let name = def.main.name.as_str();
    let source = Source::of(def);
    let plat = def.current_plat()?;
    let file = def.expand(&plat.file, version);
    let exe = safe_relative(&def.expand(&plat.path, version))?;
    let form = Form::of(&file);
    if version == defs::HOME {
        bail!("`{version}` is not a valid version");
    }
    let inside = home_inside(def, version)?;

    let part = fetch(home, def, source, tag, version, &file)?;

    // Unpack into a staging folder in temp/, then move it into pkgs/ in one step.
    let stage = home.temp().join(format!("{name}-{version}.d"));
    let staged = stage_release(&part, form, &stage, &exe, &def.files(&exe, version), &file)
        .and_then(|()| check_home(&stage, inside.as_deref(), &file));
    let _ = std::fs::remove_file(&part);
    if let Err(e) = staged {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(e);
    }

    let staged = Staged {
        stage,
        file,
        exe,
        inside,
    };
    place(home, def, version, pinned, staged)
}

/// A release unpacked in `temp/`, ready to go into `pkgs/`.
struct Staged {
    stage: PathBuf,
    /// The release file it came from.
    file: String,
    /// `path` of the definition, expanded.
    exe: PathBuf,
    /// The folder `home` points to inside the version folder; see `home_inside`.
    inside: Option<PathBuf>,
}

/// Move a staged release into `pkgs/<name>/<version>/` and make it the installed one:
/// links, `home`, `init.sh` and the lock change together. On an error the links and
/// `home` go back to where they pointed, `init.sh` to what it held, a version folder
/// that was there before comes back, and nothing of the release is left.
fn place(home: &Home, def: &Def, version: &str, pinned: bool, staged: Staged) -> Result<()> {
    let name = def.main.name.as_str();
    let Staged {
        stage,
        file,
        exe,
        inside,
    } = staged;
    let pkg = home.pkgs().join(name);
    let pkg_dir = pkg.join(version);
    // Where a folder of this version that is already there waits until all is done.
    let aside = home.temp().join(format!("{name}-{version}.old"));

    let ours = Path::new("..").join("pkgs").join(name);
    let link_to = inside.map(|inside| home_target(version, &inside));
    let home_link = pkg.join(defs::HOME);

    let mut undo = Undo::default();
    undo.add({
        let stage = stage.clone();
        move || {
            let _ = std::fs::remove_dir_all(stage);
        }
    });
    // Only boy uses this name: it is left over from a run that was killed.
    if aside.exists() {
        std::fs::remove_dir_all(&aside)
            .with_context(|| format!("cannot delete {}", aside.display()))?;
    }
    std::fs::create_dir_all(&pkg).with_context(|| format!("cannot create {}", pkg.display()))?;
    undo.add(move || {
        // Goes only when it is empty, after a first insert.
        let _ = std::fs::remove_dir(pkg);
    });
    let replaced = pkg_dir.exists();
    if replaced {
        undo.rename(&pkg_dir, &aside)
            .with_context(|| format!("cannot replace {}", pkg_dir.display()))?;
    }
    undo.rename(&stage, &pkg_dir)
        .with_context(|| format!("cannot move into {}", pkg_dir.display()))?;

    let mut linked = Vec::new();
    for (bin, rel) in def.files(&exe, version) {
        if !is_ours_to_link(home, &bin, name, &[&ours]) {
            continue;
        }
        let target = ours.join(version).join(rel);
        undo.link(&target, &home.bins().join(&bin))?;
        linked.push(bin);
    }
    match &link_to {
        Some(target) => undo.link(target, &home_link)?,
        // A program that no longer has `[init]` loses the link.
        None => undo.unlink(&home_link)?,
    }

    let mut lock = Lock::load(&home.lock())?;
    lock.pkgs.insert(
        name.to_string(),
        Entry {
            version: version.to_string(),
            keep: pinned,
            file,
            bins: linked,
            place: Place::Pkgs,
        },
    );
    let pending = init::prepare(home, &lock)?;
    pending.commit_with(&mut undo)?;
    lock.save(&home.lock())?;
    undo.keep();

    pending.announce(home);
    if replaced {
        home::discard(&aside);
    }
    Ok(())
}

/// Where `pkgs/<name>/home` points inside the version folder: the `home` of `[init]`
/// (empty for the folder itself). `None` for a program without `[init]`.
fn home_inside(def: &Def, version: &str) -> Result<Option<PathBuf>> {
    let Some(init) = &def.init else {
        return Ok(None);
    };
    match &init.home {
        Some(home) => safe_relative(&def.expand(home, version)).map(Some),
        None => Ok(Some(PathBuf::new())),
    }
}

/// What `pkgs/<name>/home` points to, relative to its folder.
fn home_target(version: &str, inside: &Path) -> PathBuf {
    if inside.as_os_str().is_empty() {
        PathBuf::from(version)
    } else {
        Path::new(version).join(inside)
    }
}

/// A program whose definition got `[init]` after it was inserted has no `home` link:
/// make it for the installed version. A folder the version does not have is only said.
pub fn ensure_home(home: &Home, def: &Def, version: &str) -> Result<()> {
    let pkg = home.pkgs().join(&def.main.name);
    let Some(inside) = home_inside(def, version)? else {
        return Ok(());
    };
    let at = pkg.join(defs::HOME);
    if std::fs::symlink_metadata(&at).is_ok() {
        return Ok(());
    }
    if let Err(e) = check_home(
        &pkg.join(version),
        Some(&inside),
        &format!("{} {version}", def.main.name),
    ) {
        eprintln!("warning: {e:#}; insert `{}` again", def.main.name);
        return Ok(());
    }
    link(&home_target(version, &inside), &at)
}

/// The folder `home` points to must be in the release, not just named in the definition.
fn check_home(stage: &Path, inside: Option<&Path>, file: &str) -> Result<()> {
    let Some(inside) = inside else {
        return Ok(());
    };
    let dir = stage.join(inside);
    if !dir.is_dir() {
        bail!(
            "`{}` is not a folder in `{file}` (check `home`)",
            inside.display()
        );
    }
    // It may be reached through a symlink inside the release, but must not leave it.
    if !dir.canonicalize()?.starts_with(stage.canonicalize()?) {
        bail!(
            "`{}` in `{file}` points outside the package",
            inside.display()
        );
    }
    Ok(())
}

/// A definition that turned from a program into an app, or back, cannot be switched to.
pub fn check_same_kind(name: &str, old: &Entry, def: &Def) -> Result<()> {
    if old.app().is_some() != (def.main.kind == Kind::App) {
        bail!("`{name}` changed its `kind`; run `boy r {name}`, then `boy i {name}`");
    }
    Ok(())
}

/// Whether `name` may make `bins/<command>`: nothing is there, or a link of its own,
/// which points into one of `ours`. Anything else is left as it is, with a warning.
fn is_ours_to_link(home: &Home, command: &str, name: &str, ours: &[&Path]) -> bool {
    let Ok(target) = std::fs::read_link(home.bins().join(command)) else {
        // Nothing there, or not a link: `link` refuses to replace a file.
        return true;
    };
    if ours.iter().any(|own| target.starts_with(own)) {
        return true;
    }
    let owner = Lock::load(&home.lock()).ok().and_then(|lock| {
        lock.pkgs
            .into_iter()
            .find(|(other, e)| other != name && e.bins.iter().any(|b| b == command))
    });
    let whose = match owner {
        Some((other, _)) => format!("belongs to `{other}`"),
        None => format!("points to {}", target.display()),
    };
    eprintln!("warning: `{command}` already {whose}; left as it is, `{name}` does not provide it");
    false
}

/// Download one release file into `temp/` and verify it, so that nothing else ever
/// holds a half or wrong file. Returns where it is.
fn fetch(
    home: &Home,
    def: &Def,
    source: Source,
    tag: &str,
    version: &str,
    file: &str,
) -> Result<PathBuf> {
    let part = home
        .temp()
        .join(format!("{}-{version}.part", def.main.name));
    let fetched = http::download(&source.url(def, tag, file)?, &part)
        .and_then(|()| check_sums(home, def, source, tag, version, file, &part));
    if let Err(e) = fetched {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    Ok(part)
}

/// Put the release into `stage` and check every command is where the definition says.
fn stage_release(
    part: &Path,
    form: Form,
    stage: &Path,
    exe: &Path,
    files: &[(String, PathBuf)],
    file: &str,
) -> Result<()> {
    if stage.exists() {
        std::fs::remove_dir_all(stage)?;
    }
    std::fs::create_dir_all(stage)?;
    if form == Form::Bare {
        let dest = stage.join(exe);
        std::fs::create_dir_all(dest.parent().expect("inside stage"))?;
        std::fs::copy(part, &dest)?;
    } else {
        pack::extract(part, form, stage)?;
    }
    let root = stage.canonicalize()?;
    for (_, rel) in files {
        let path = stage.join(rel);
        if !path.is_file() {
            bail!(
                "`{}` is not in `{file}` (check `path` and `bins`)",
                rel.display()
            );
        }
        // A command may be a symlink inside the release, but never to a file outside it.
        if !path.canonicalize()?.starts_with(&root) {
            bail!("`{}` in `{file}` points outside the package", rel.display());
        }
        make_executable(&path)?;
    }
    Ok(())
}

/// Verify the download against `sums`, or warn when the definition has none.
fn check_sums(
    home: &Home,
    def: &Def,
    source: Source,
    tag: &str,
    version: &str,
    file: &str,
    part: &Path,
) -> Result<()> {
    let Some(sums) = &def.main.sums else {
        let name = &def.main.name;
        match def.main.kind {
            Kind::Cli => {
                eprintln!("warning: `{name}` has no checksum file; inserting unverified")
            }
            // `place_app` checks it.
            Kind::App => eprintln!("`{name}` has no checksum file; checking its signature"),
        }
        return Ok(());
    };
    if let Sums::Page(page) = sums {
        let link = def.link(page.link(), version, file)?;
        let part_name = def.current_plat()?.part.as_deref().unwrap_or_default();
        let vars = [version, part_name, file];
        let vars: Vec<(&str, &str)> = sums::VARS.into_iter().zip(vars).collect();
        let hash = page
            .read(&link, &vars)
            .with_context(|| format!("no checksum of `{file}` (check `sums`)"))?;
        return sums::verify_hash(part, &hash, file);
    }
    let sums_file = def.expand(&sums.name(version, file), version);
    let sums_path = home
        .temp()
        .join(format!("{}-{version}.sums", def.main.name));
    let text = http::download(&source.url(def, tag, &sums_file)?, &sums_path).and_then(|()| {
        std::fs::read(&sums_path)
            .map_err(Into::into)
            .and_then(|bytes| sums::decode(&bytes))
            .with_context(|| format!("cannot read `{sums_file}` (check `sums`)"))
    });
    // Also after a download that broke halfway.
    let _ = std::fs::remove_file(&sums_path);
    let text = text?;
    sums.verify(part, &text, file)
}

/// `path` from a definition must stay inside the package folder.
fn safe_relative(path: &str) -> Result<PathBuf> {
    if !defs::is_inside(path) {
        bail!("`path = \"{path}\"` must be a plain relative path");
    }
    Ok(PathBuf::from(path))
}

fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("cannot make {} executable", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::fake::{self, Reply, Web};

    /// A definition with the `[init]` table `init`, for `home_inside`.
    fn with_init(init: &str) -> Def {
        Def::parse(&format!(
            "[main]\nname = \"x\"\ninfo = \"x\"\nrepo = \"a/b\"\nbins = [\"x\"]\n{init}\n[plat]\n"
        ))
        .unwrap()
    }

    #[test]
    fn home_is_set_only_for_a_program_with_init() {
        let none = with_init("");
        assert_eq!(home_inside(&none, "1.0").unwrap(), None);
        let whole = with_init("[init]");
        assert_eq!(home_inside(&whole, "1.0").unwrap(), Some(PathBuf::new()));
        let inner = with_init("[init]\nhome = \"jdk-{version}.jdk/Contents/Home\"");
        assert_eq!(
            home_inside(&inner, "25.0.1").unwrap(),
            Some(PathBuf::from("jdk-25.0.1.jdk/Contents/Home"))
        );
    }

    #[test]
    fn home_must_be_a_folder_inside_the_release() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        std::fs::create_dir_all(stage.join("jdk/Home")).unwrap();
        std::fs::write(stage.join("jdk/file"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path(), stage.join("out")).unwrap();

        check_home(&stage, None, "f.tgz").unwrap();
        check_home(&stage, Some(Path::new("")), "f.tgz").unwrap();
        check_home(&stage, Some(Path::new("jdk/Home")), "f.tgz").unwrap();
        for bad in ["jdk/none", "jdk/file", "out"] {
            let err = check_home(&stage, Some(Path::new(bad)), "f.tgz")
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("(check `home`)") || err.contains("outside"),
                "{bad}: {err}"
            );
        }
    }

    /// Seven things change when a version goes in: if the last one fails, all are as before.
    #[test]
    fn a_failed_lock_save_leaves_the_previous_version_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let def = with_init("[init]\nenvs = { X_HOME = \"{home}\" }");
        let pkg = home.pkgs().join("x");
        // Version 0.9 is installed, with its link, `home` and `init.sh`.
        std::fs::create_dir_all(pkg.join("0.9")).unwrap();
        std::fs::write(pkg.join("0.9").join("x"), "old").unwrap();
        std::os::unix::fs::symlink("../pkgs/x/0.9/x", home.bins().join("x")).unwrap();
        std::os::unix::fs::symlink("0.9", pkg.join("home")).unwrap();
        std::fs::write(home.init(), "old init").unwrap();
        let mut lock = Lock::default();
        lock.pkgs.insert(
            "x".into(),
            Entry {
                version: "0.9".into(),
                keep: false,
                file: "x".into(),
                bins: vec!["x".into()],
                place: Place::Pkgs,
            },
        );
        lock.save(&home.lock()).unwrap();
        // Version 1.0 is unpacked and ready, and saving the lock will fail.
        let stage = home.temp().join("x-1.0.d");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(stage.join("x"), "new").unwrap();
        std::fs::create_dir(home.lock().with_extension("toml.tmp")).unwrap();
        let staged = Staged {
            stage,
            file: "x".into(),
            exe: PathBuf::from("x"),
            inside: Some(PathBuf::new()),
        };

        assert!(place(&home, &def, "1.0", false, staged).is_err());

        assert_eq!(
            std::fs::read_link(home.bins().join("x")).unwrap(),
            Path::new("../pkgs/x/0.9/x")
        );
        assert_eq!(
            std::fs::read_link(pkg.join("home")).unwrap(),
            Path::new("0.9")
        );
        assert_eq!(std::fs::read_to_string(home.init()).unwrap(), "old init");
        assert!(!pkg.join("1.0").exists());
        assert!(pkg.join("0.9").join("x").exists());
        assert_eq!(Lock::load(&home.lock()).unwrap().pkgs["x"].version, "0.9");
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    /// A home where `place` can put version 1.0 of `x`, unpacked in `temp/`.
    fn ready_to_place() -> (tempfile::TempDir, Home, Staged) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let stage = home.temp().join("x-1.0.d");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(stage.join("x"), "new").unwrap();
        let staged = Staged {
            stage,
            file: "x".into(),
            exe: PathBuf::from("x"),
            inside: None,
        };
        (dir, home, staged)
    }

    fn count(dir: PathBuf) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    /// Version 1.0 was kept by an answer `n` in `boy u`, and is inserted again.
    #[test]
    fn a_version_folder_that_was_there_is_replaced_or_comes_back() {
        let old_folder = |home: &Home| {
            let old = home.pkgs().join("x").join("1.0");
            std::fs::create_dir_all(&old).unwrap();
            std::fs::write(old.join("x"), "old").unwrap();
            old.join("x")
        };
        let def = with_init("");

        // All goes well: the new files are there, and nothing else is left.
        let (_dir, home, staged) = ready_to_place();
        let file = old_folder(&home);
        place(&home, &def, "1.0", false, staged).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        assert_eq!(count(home.temp()), 0);

        // The last step fails: saving the lock.
        let (_dir, home, staged) = ready_to_place();
        let file = old_folder(&home);
        std::fs::create_dir(home.lock().with_extension("toml.tmp")).unwrap();
        assert!(place(&home, &def, "1.0", false, staged).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old");
        assert_eq!((count(home.temp()), count(home.bins())), (0, 0));

        // The move into `pkgs/` fails: there is nothing to move.
        let (_dir, home, staged) = ready_to_place();
        let file = old_folder(&home);
        std::fs::remove_dir_all(&staged.stage).unwrap();
        assert!(place(&home, &def, "1.0", false, staged).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old");
        assert_eq!((count(home.temp()), count(home.bins())), (0, 0));
    }

    #[test]
    fn a_failed_first_insert_leaves_nothing_in_pkgs_or_temp() {
        let def = with_init("");

        // `pkgs/x` cannot be made: a file has its name.
        let (_dir, home, staged) = ready_to_place();
        std::fs::write(home.pkgs().join("x"), "a file").unwrap();
        assert!(place(&home, &def, "1.0", false, staged).is_err());
        assert_eq!(count(home.temp()), 0);
        assert!(home.pkgs().join("x").is_file());

        // The lock cannot be saved: the folder of the program goes too.
        let (_dir, home, staged) = ready_to_place();
        std::fs::create_dir(home.lock().with_extension("toml.tmp")).unwrap();
        assert!(place(&home, &def, "1.0", false, staged).is_err());
        assert_eq!((count(home.temp()), count(home.pkgs())), (0, 0));
    }

    #[test]
    fn home_is_not_a_version() {
        assert!(defs::check_version("home").is_err());
        assert!(defs::check_version("1.0").is_ok());
    }

    #[test]
    fn own_links_and_free_names_may_be_linked() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let ours = Path::new("../pkgs/jq");
        let linkable = || is_ours_to_link(&home, "jq", "jq", &[ours]);
        assert!(linkable());
        link(Path::new("../pkgs/jq/1.7/jq"), &home.bins().join("jq")).unwrap();
        assert!(linkable());
        // A package whose name only starts the same way is another one.
        link(Path::new("../pkgs/jqx/1.0/jq"), &home.bins().join("jq")).unwrap();
        assert!(!linkable());
    }

    /// A definition without this system's platform stops before any network or change.
    #[test]
    fn a_program_without_this_platform_is_refused_and_nothing_changes() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let other = if defs::platform_key() == "macos-arm64" {
            "macos-amd64"
        } else {
            "macos-arm64"
        };
        let def = format!(
            "[main]\nname = \"only\"\ninfo = \"x\"\nrepo = \"nobody/only\"\nbins = [\"only\"]\n\
             [plat]\n{other} = {{ file = \"only\", path = \"only\" }}\n"
        );
        std::fs::write(home.defs().join("only.toml"), def).unwrap();

        let err = insert(&home, "only", None).unwrap_err().to_string();
        assert!(err.contains("not available for this system"), "{err}");
        assert!(
            err.ends_with(&format!("it has releases for {other}")),
            "{err}"
        );
        for dir in [home.bins(), home.pkgs(), home.temp()] {
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "{dir:?}");
        }
        assert!(!home.lock().exists());
    }

    /// delta ships Apple Silicon only.
    #[test]
    fn delta_definition_is_apple_silicon_only() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let def = Def::load(&dir, "delta").unwrap();
        assert_eq!(def.plat.keys().collect::<Vec<_>>(), ["macos-arm64"]);
        let arm = &def.plat["macos-arm64"];
        assert_eq!(
            defs::expand(&arm.file, "0.22.0"),
            "delta-0.22.0-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(
            defs::expand(&arm.path, "0.22.0"),
            "delta-0.22.0-aarch64-apple-darwin/delta"
        );
        assert_eq!(def.tag_pattern().tag("0.22.0"), "0.22.0");
    }

    /// A home with the definition of `name`.
    fn home_with(name: &str) -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let def = home.defs().join(format!("{name}.toml"));
        std::fs::write(def, fake::definition(name)).unwrap();
        (dir, home)
    }

    #[test]
    fn inserts_the_latest_release_and_switches_to_a_given_one() {
        let (_d, home) = home_with("tool");
        let web = Web::new();
        web.release("tool", "1.0");
        web.release("tool", "1.1");

        insert(&home, "tool", None).unwrap();

        let entry = Lock::load(&home.lock()).unwrap().pkgs["tool"].clone();
        assert_eq!((entry.version.as_str(), entry.keep), ("1.1", false));
        let command = home.bins().join("tool");
        assert_eq!(std::fs::read_to_string(&command).unwrap(), "tool 1.1");
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);

        insert(&home, "tool", Some("1.0")).unwrap();

        let entry = Lock::load(&home.lock()).unwrap().pkgs["tool"].clone();
        assert_eq!((entry.version.as_str(), entry.keep), ("1.0", true));
        assert_eq!(std::fs::read_to_string(&command).unwrap(), "tool 1.0");
        assert!(!home.pkgs().join("tool").join("1.1").exists());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    #[test]
    fn a_clean_home_gets_the_registry_first() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        let web = Web::new();
        web.registry(&["tool", "other"]);
        web.release("tool", "1.0");

        insert(&home, "tool", None).unwrap();

        assert!(home.defs().join("other.toml").exists());
        assert!(home.bins().join("tool").exists());
        // The definition is there now: the registry is not asked again.
        insert(&home, "tool", Some("1.0")).unwrap();
        assert_eq!(web.asked(sync::ARCHIVE), 1);
    }

    /// Each way a release can be bad: a first insert leaves nothing behind, and a switch
    /// leaves the installed version as it was.
    #[test]
    fn a_failed_insert_changes_nothing() {
        let hash = "0".repeat(64);
        // A program of its own for each, because a broken host counts as down later.
        let cases = [
            ("wrongsum", "checksum mismatch", 1),
            ("nosum", "is not in the checksum file", 1),
            ("nofile", "not found: https://nofile.invalid", 1),
            ("busy", "busy.invalid answered 503", 5),
            ("cut", "cannot reach cut.invalid", 5),
            ("cutsum", "cannot reach cutsum.invalid", 1),
            ("nocommand", "`nocommand` is not in", 1),
            ("notgzip", "", 1),
        ];
        for (name, says, tries) in cases {
            let (dir, home) = home_with(name);
            let web = Web::new();
            web.release(name, "1.0");
            web.release(name, "2.0");
            let file = fake::file_url(name, "2.0");
            let sums = fake::sums_url(name, "2.0");
            match name {
                "wrongsum" => {
                    let line = format!("{hash}  {name}-2.0.tar.gz\n");
                    web.on(&sums, Reply::Data(line.into_bytes()));
                }
                "nosum" => web.on(&sums, Reply::Data(format!("{hash}  x\n").into_bytes())),
                "nofile" => web.on(&file, Reply::Status(404)),
                "busy" => web.on(&file, Reply::Status(503)),
                "cut" => web.on(&file, Reply::Cut(b"half".to_vec())),
                "cutsum" => web.on(&sums, Reply::Cut(b"half".to_vec())),
                "nocommand" => web.file(name, "2.0", fake::tar_gz(&[("README", "x")])),
                _ => web.file(name, "2.0", b"<html>".to_vec()),
            }

            // `1.0` first, while the host still counts as up.
            insert(&home, name, Some("1.0")).unwrap();
            let before = fake::contents(dir.path());
            let err = insert(&home, name, Some("2.0")).unwrap_err();
            assert!(format!("{err:#}").contains(says), "{name}: {err:#}");
            assert_eq!(web.asked(&file), tries, "{name}");
            assert_eq!(fake::contents(dir.path()), before, "{name}, a switch");

            let (dir, home) = home_with(name);
            let before = fake::contents(dir.path());
            insert(&home, name, None).unwrap_err();
            assert_eq!(fake::contents(dir.path()), before, "{name}, a first insert");
        }
    }

    #[test]
    fn a_version_that_was_not_released_is_explained() {
        let (dir, home) = home_with("tool");
        let web = Web::new();
        let tag = "https://github.com/fake/tool/releases/tag/9.9";
        web.on(tag, Reply::Status(404));
        let before = fake::contents(dir.path());

        let err = insert(&home, "tool", Some("9.9")).unwrap_err().to_string();

        assert!(err.contains("no release 9.9"), "{err}");
        assert_eq!(fake::contents(dir.path()), before);
    }

    /// The fallback in `install`: a home without `defs/` fetches the registry first.
    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn inserts_on_a_clean_home_by_fetching_the_registry() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        insert(&home, "jq", None).unwrap();
        assert!(home.defs().join("jq.toml").exists());
        assert!(home.bins().join("jq").exists());
        assert!(Lock::load(&home.lock()).unwrap().pkgs.contains_key("jq"));
    }

    /// Hits the network (16 MB); run with `cargo test -- --ignored`.
    /// A real `.tar.xz` release, with `runtime/` kept next to the binary.
    #[test]
    #[ignore]
    fn inserts_helix_from_tar_xz_with_its_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let repo_defs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        std::fs::copy(repo_defs.join("helix.toml"), home.defs().join("helix.toml")).unwrap();

        insert(&home, "helix", Some("25.07.1")).unwrap();

        let link = home.bins().join("hx");
        let target = std::fs::read_link(&link).unwrap();
        assert!(target.starts_with("../pkgs/helix/25.07.1"), "{target:?}");
        let real = std::fs::canonicalize(&link).unwrap();
        assert!(real.parent().unwrap().join("runtime/themes").is_dir());
        assert!(real.parent().unwrap().join("runtime/queries").is_dir());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn inserts_and_pins_a_given_version() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        insert(&home, "jq", Some("1.7.1")).unwrap();
        let entry = Lock::load(&home.lock()).unwrap().pkgs["jq"].clone();
        assert_eq!((entry.version.as_str(), entry.keep), ("1.7.1", true));
        assert!(home.pkgs().join("jq").join("1.7.1").join("jq").exists());

        // Another version switches to it and drops the old one.
        insert(&home, "jq", Some("1.8.2")).unwrap();
        let entry = Lock::load(&home.lock()).unwrap().pkgs["jq"].clone();
        assert_eq!((entry.version.as_str(), entry.keep), ("1.8.2", true));
        assert!(!home.pkgs().join("jq").join("1.7.1").exists());
        assert_eq!(
            std::fs::read_link(home.bins().join("jq")).unwrap(),
            Path::new("../pkgs/jq/1.8.2/jq")
        );

        // A missing version is explained and changes nothing.
        let err = insert(&home, "jq", Some("0.0.0")).unwrap_err();
        assert!(err.to_string().contains("no release 0.0.0"), "{err}");
        assert_eq!(
            Lock::load(&home.lock()).unwrap().pkgs["jq"].version,
            "1.8.2"
        );
    }

    #[test]
    fn path_must_stay_inside_the_package() {
        assert!(safe_relative("jq").is_ok());
        assert!(safe_relative("a/b/jq").is_ok());
        assert!(safe_relative("../jq").is_err());
        assert!(safe_relative("/usr/bin/jq").is_err());
        assert!(safe_relative("").is_err());
    }

    #[test]
    fn staging_refuses_a_command_that_points_outside_the_package() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::write(&outside, "x").unwrap();
        // A release whose `jq` is a symlink to a file outside the package.
        let tarball = dir.path().join("a.tar.gz");
        let enc = flate2::write::GzEncoder::new(
            std::fs::File::create(&tarball).unwrap(),
            Default::default(),
        );
        let mut tar = tar::Builder::new(enc);
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        tar.append_link(&mut h, "jq", &outside).unwrap();
        tar.into_inner().unwrap().finish().unwrap();

        let stage = dir.path().join("stage");
        let files = vec![("jq".to_string(), PathBuf::from("jq"))];
        let err =
            stage_release(&tarball, Form::TarGz, &stage, Path::new("jq"), &files, "f").unwrap_err();
        assert!(err.to_string().contains("outside"), "{err}");
    }
}
