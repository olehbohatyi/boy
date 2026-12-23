//! `boy i <name>`: insert a program.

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
use crate::sums::Sums;
use crate::sync;
use crate::talk;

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
                return take_over(home, &def, pin, &path, folder, answers);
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
        Kind::App => put_app(home, def, tag, version, pinned, old, folder),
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
    let staged = stage_release(&part, form, &stage, &exe, &def.files(&exe), &file)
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

    let mut links = Links::default();
    let mut init_was: Option<init::Pending> = None;
    let mut replaced = false;
    let mut moved = false;
    let run = || -> Result<()> {
        // Only boy uses this name: it is left over from a run that was killed.
        if aside.exists() {
            std::fs::remove_dir_all(&aside)
                .with_context(|| format!("cannot delete {}", aside.display()))?;
        }
        std::fs::create_dir_all(&pkg)
            .with_context(|| format!("cannot create {}", pkg.display()))?;
        if pkg_dir.exists() {
            std::fs::rename(&pkg_dir, &aside)
                .with_context(|| format!("cannot replace {}", pkg_dir.display()))?;
            replaced = true;
        }
        std::fs::rename(&stage, &pkg_dir)
            .with_context(|| format!("cannot move into {}", pkg_dir.display()))?;
        moved = true;

        let mut linked = Vec::new();
        for (bin, rel) in def.files(&exe) {
            if !is_ours_to_link(home, &bin, name, &[&ours]) {
                continue;
            }
            let target = ours.join(version).join(rel);
            links.set(&target, &home.bins().join(&bin))?;
            linked.push(bin);
        }
        match &link_to {
            Some(target) => links.set(target, &home_link)?,
            // A program that no longer has `[init]` loses the link.
            None => links.remove(&home_link)?,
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
        pending.commit()?;
        init_was = Some(pending);
        lock.save(&home.lock())
    };
    let result = run();
    match &result {
        Ok(()) => {
            if let Some(pending) = &init_was {
                pending.announce(home);
            }
            if replaced {
                home::discard(&aside);
            }
        }
        Err(_) => {
            if let Some(pending) = &init_was {
                pending.restore();
            }
            links.undo();
            let _ = std::fs::remove_dir_all(if moved { &pkg_dir } else { &stage });
            if replaced && let Err(e) = std::fs::rename(&aside, &pkg_dir) {
                eprintln!(
                    "warning: cannot put {} back ({e}); it is in {}",
                    pkg_dir.display(),
                    aside.display()
                );
            }
            // Goes only when it is empty, after a first insert.
            let _ = std::fs::remove_dir(&pkg);
        }
    }
    result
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

/// Take over the app at `path`, which boy did not put there: only one installed by
/// hand, with the bundle identifier and Team ID of the release's app, and only after
/// a yes. An older app is replaced by the release; one of the same or a newer version
/// is recorded as it is and not touched. On any error, or without a yes, `folder` and
/// the lock are left as they were.
fn take_over(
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
        .files(Path::new(""))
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
fn put_app(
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
        .files(Path::new(""))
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
    let mut links = Links::default();
    let run = || {
        for (command, file) in def.files(Path::new("")) {
            if !is_ours_to_link(home, &command, &def.main.name, &ours) {
                continue;
            }
            links.set(&path.join(file), &home.bins().join(&command))?;
            entry.bins.push(command);
        }
        let mut lock = Lock::load(&home.lock())?;
        lock.pkgs.insert(def.main.name.clone(), entry);
        lock.save(&home.lock())
    };
    let result = run();
    if result.is_err() {
        links.undo();
    }
    result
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

/// Remove the links into the old app that the new one no longer provides.
fn drop_old_links(home: &Home, old: &Entry, new: &[String]) {
    if let Some(app) = old.app() {
        home.unlink_into(app, new);
    }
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
    if let Sums::Json(json) = sums {
        let plat = def.current_plat()?;
        let part_name = plat.part.as_deref().unwrap_or_default();
        let url = def
            .expand(&json.site, version)
            .replace("{part}", part_name)
            .replace("{file}", file);
        let page = http::text(&url)?;
        return json.verify(part, &page, file, [version, part_name, file]);
    }
    let sums_file = def.expand(&sums.name(version, file), version);
    let sums_path = home
        .temp()
        .join(format!("{}-{version}.sums", def.main.name));
    http::download(&source.url(def, tag, &sums_file)?, &sums_path)?;
    let text = std::fs::read_to_string(&sums_path);
    let _ = std::fs::remove_file(&sums_path);
    let text = text.with_context(|| format!("cannot read `{sums_file}`"))?;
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

/// Point `link` at `target`, replacing an old symlink atomically.
fn link(target: &Path, link: &Path) -> Result<()> {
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

/// Links changed so far, each with where it pointed before, so that a failed step
/// can put them all back.
#[derive(Default)]
pub struct Links(Vec<(PathBuf, Option<PathBuf>)>);

impl Links {
    /// Point `at` to `target`.
    pub fn set(&mut self, target: &Path, at: &Path) -> Result<()> {
        let before = std::fs::read_link(at).ok();
        link(target, at)?;
        self.0.push((at.to_path_buf(), before));
        Ok(())
    }

    /// Remove the link `at`; nothing happens when there is none.
    pub fn remove(&mut self, at: &Path) -> Result<()> {
        let Ok(before) = std::fs::read_link(at) else {
            return Ok(());
        };
        std::fs::remove_file(at).with_context(|| format!("cannot remove {}", at.display()))?;
        self.0.push((at.to_path_buf(), Some(before)));
        Ok(())
    }

    /// Put every link back as it was, the last change first.
    pub fn undo(&self) {
        for (at, before) in self.0.iter().rev() {
            let _ = match before {
                Some(target) => link(target, at),
                None => std::fs::remove_file(at).map_err(Into::into),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn home_moves_with_the_version_and_goes_back_on_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("home");
        for v in ["1.0/in", "2.0/in"] {
            std::fs::create_dir_all(dir.path().join(v)).unwrap();
        }

        let mut links = Links::default();
        links.set(Path::new("1.0/in"), &at).unwrap();
        assert!(at.is_dir());
        links.set(Path::new("2.0/in"), &at).unwrap();
        assert_eq!(std::fs::read_link(&at).unwrap(), Path::new("2.0/in"));
        // A program that no longer has `[init]` loses it; without one nothing happens.
        links.remove(&at).unwrap();
        assert!(std::fs::symlink_metadata(&at).is_err());
        links.remove(&at).unwrap();

        // An error puts everything back, the last change first: there was nothing.
        links.undo();
        assert!(std::fs::symlink_metadata(&at).is_err());
        let mut links = Links::default();
        link(Path::new("1.0/in"), &at).unwrap();
        links.set(Path::new("2.0/in"), &at).unwrap();
        links.remove(&at).unwrap();
        links.undo();
        assert_eq!(std::fs::read_link(&at).unwrap(), Path::new("1.0/in"));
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
    fn own_links_and_free_names_may_be_linked() {
        let (_dir, home, _folder, _app) = app_setup();
        let ours = Path::new("../pkgs/jq");
        let linkable = || is_ours_to_link(&home, "jq", "jq", &[ours]);
        assert!(linkable());
        link(Path::new("../pkgs/jq/1.7/jq"), &home.bins().join("jq")).unwrap();
        assert!(linkable());
        // A package whose name only starts the same way is another one.
        link(Path::new("../pkgs/jqx/1.0/jq"), &home.bins().join("jq")).unwrap();
        assert!(!linkable());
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

    #[test]
    fn link_replaces_an_old_symlink_but_not_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let l = dir.path().join("jq");
        link(Path::new("a"), &l).unwrap();
        link(Path::new("b"), &l).unwrap();
        assert_eq!(std::fs::read_link(&l).unwrap(), PathBuf::from("b"));

        let f = dir.path().join("real");
        std::fs::write(&f, "x").unwrap();
        assert!(link(Path::new("b"), &f).is_err());
    }
}
