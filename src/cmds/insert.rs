//! `boy i <name>`: insert a program.

mod bundle;

use std::io::{BufRead, IsTerminal};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use crate::apps;
use crate::cmds::Fails;
use crate::crew::{Crew, News};
use crate::defs::{self, Def, Kind};
use crate::from;
use crate::home::{self, Home, Load, Part};
use crate::http;
use crate::init;
use crate::line::Step;
use crate::lock::{Entry, Keep, Lock, Place};
use crate::pack::{self, Form};
use crate::path;
use crate::pick;
use crate::rels::{self, Check, Release};
use crate::scan::scan;
use crate::stop;
use crate::sums;
use crate::sync;
use crate::talk::{self, show, told};
use crate::text;
use crate::undo::{Undo, link};

/// Install each of `names`: the latest release, or with `name@version` that exact version,
/// kept. One that fails does not stop the others.
pub fn insert_all(home: &Home, names: &[&str]) -> Result<()> {
    let mut stdin = std::io::stdin().lock();
    let answers: Option<&mut dyn BufRead> = match std::io::stdin().is_terminal() {
        true => Some(&mut stdin),
        false => None,
    };
    insert_each(home, names, Path::new(apps::FOLDER), answers)
}

#[cfg(test)]
pub fn insert(home: &Home, name: &str, pin: Option<&str>) -> Result<()> {
    insert_into(home, name, pin, Path::new(apps::FOLDER), None)
}

#[cfg(test)]
fn insert_into(
    home: &Home,
    name: &str,
    pin: Option<&str>,
    folder: &Path,
    answers: Option<&mut dyn BufRead>,
) -> Result<()> {
    let arg = pin.map_or(name.to_string(), |version| format!("{name}@{version}"));
    insert_each(home, &[&arg], folder, answers)
}

/// `insert_all` with apps in `folder` and the answers read from `answers`: `None` when
/// there is no terminal. Releases are looked for and downloaded several at once (`Crew`);
/// each program is put in place, one at a time, as soon as its file is here.
fn insert_each(
    home: &Home,
    names: &[&str],
    folder: &Path,
    mut answers: Option<&mut dyn BufRead>,
) -> Result<()> {
    let mut fails = Fails::of(names);
    let mut fetched = None;
    let mut left = names;
    while !left.is_empty() {
        let (now, later) = left.split_at(different(left));
        left = later;

        let mut crew = Crew::new(home);
        let mut wishes = Vec::new();
        for arg in now {
            match plan(home, arg, folder, again(&mut answers), &mut fetched) {
                Ok(Some(wish)) => {
                    crew.find(wishes.len(), wish.def.clone(), wish.version.clone());
                    wishes.push(wish);
                }
                Ok(None) => {}
                Err(e) => fails.add(arg, e)?,
            }
        }
        while let Some((id, news)) = crew.next()? {
            let wish = &wishes[id];
            let step = match news {
                News::Found(found) => found.and_then(|release| {
                    wish.check(home, &release, folder)?;
                    crew.load(id, release);
                    Ok(())
                }),
                News::Loaded(release, load) => {
                    load.and_then(|load| wish.put(home, release, load, folder, again(&mut answers)))
                }
            };
            if let Err(e) = step {
                fails.add(&wish.arg, e)?;
            }
        }
    }
    fails.end(text::SOME_INSERTS)
}

/// The same answers, for one more step.
fn again<'a>(answers: &'a mut Option<&mut dyn BufRead>) -> Option<&'a mut dyn BufRead> {
    match answers {
        Some(input) => Some(&mut **input),
        None => None,
    }
}

/// How many of `args` from the start are different programs. `jq jq@1.7.1` are two wishes
/// for one program, so the second waits until the first is done.
fn different(args: &[&str]) -> usize {
    let name = |arg: &'_ str| arg.split('@').next().map(str::to_string);
    (1..args.len())
        .find(|at| args[..*at].iter().any(|arg| name(arg) == name(args[*at])))
        .unwrap_or(args.len())
}

/// A program to insert, once its release is here.
struct Wish {
    /// As the user wrote it.
    arg: String,
    def: Arc<Def>,
    /// This version and not the latest one.
    version: Option<String>,
    /// The user asked for the version now.
    pinned: bool,
    keep: Keep,
    /// Something of the installed version is gone: that version comes back.
    repair: bool,
    /// The record of the installed version.
    previous: Option<Entry>,
    /// An app put there by hand, to be taken over.
    mine: Option<bundle::Mine>,
}

/// What can be done and refused for `arg` without its release. `None` when that was all.
/// `fetched` is how fetching the registry ended, if this run did it already: it is not
/// tried again for the next name.
fn plan(
    home: &Home,
    arg: &str,
    folder: &Path,
    answers: Option<&mut dyn BufRead>,
    fetched: &mut Option<Result<(), String>>,
) -> Result<Option<Wish>> {
    let (name, pin) = match arg.split_once('@') {
        Some((name, version)) => (name, Some(version)),
        None => (arg, None),
    };
    if let Some(version) = pin {
        defs::check_version(version)?;
    }
    home.ensure()?;
    // Not in the local copy: the registry may have it by now.
    let def = match Def::find(&home.defs(), name)? {
        Some(def) => def,
        None => {
            match fetched {
                Some(Ok(())) => {}
                Some(Err(why)) => bail!("{why}"),
                None => {
                    note!("{}", text::LOOKING);
                    let done = sync::refresh(home);
                    *fetched = Some(done.as_ref().map(drop).map_err(told));
                    done?;
                }
            }
            Def::load(&home.defs(), name)?
        }
    };
    // Fail early, before any network, when this system has no release file.
    let plat = def.current_plat()?;

    let mut lock = Lock::load(&home.lock())?;
    // With another version installed, `name@version` switches to it (the rollback path).
    let mut previous: Option<Entry> = None;
    // Asked for by name, a version is kept, and quiet until the user says to tell. One
    // that was kept already stays kept as it was.
    let mut keep = match lock.pkgs.get(name) {
        Some(entry) if pin.is_some() && entry.keep.is_on() => entry.keep.clone(),
        _ if pin.is_some() => Keep::Quiet,
        _ => Keep::No,
    };
    let mut repair = None;
    if let Some(entry) = lock.pkgs.get_mut(name) {
        match pin {
            Some(version) if version != entry.version => previous = Some(entry.clone()),
            _ if !scan(home, name, entry) => {
                check_same_kind(name, entry, &def)?;
                if pin.is_none() {
                    keep = entry.keep.clone();
                }
                let version = installed(&def, entry)?;
                if relink(home, &def, entry, &version, keep.clone())? {
                    done!("repair {name} {version}{}", keep.mark());
                    if pin.is_some() {
                        ask_tell(home, name, answers)?;
                    }
                    return Ok(None);
                }
                previous = Some(entry.clone());
                repair = Some(version);
            }
            Some(version) => {
                if entry.keep.is_on() {
                    done!("{name} {version}\n{}", text::KEPT);
                } else {
                    entry.keep = keep;
                    lock.save(&home.lock())?;
                    done!("retain {name} {version}");
                }
                ask_tell(home, name, answers)?;
                return Ok(None);
            }
            None => {
                done!("{name} {}\n{}", entry.version, text::IN_ORDER);
                return Ok(None);
            }
        }
    }

    let mut mine = None;
    match &previous {
        Some(old) => check_same_kind(name, old, &def)?,
        // An app put there by hand may be taken over (PRD section 6.5).
        None if def.main.kind == Kind::App => {
            let path = folder.join(&plat.path);
            if std::fs::symlink_metadata(&path).is_ok() {
                mine = Some(bundle::look(home, &def, &path, answers.is_some())?);
            }
        }
        None => {}
    }
    let wish = Wish {
        arg: arg.to_string(),
        repair: repair.is_some(),
        version: repair.or(pin.map(str::to_string)),
        pinned: pin.is_some(),
        def: Arc::new(def),
        keep,
        previous,
        mine,
    };
    if wish.put_back(home, folder)? {
        wish.end(home, answers)?;
        return Ok(None);
    }
    Ok(Some(wish))
}

impl Wish {
    /// Refuse `release` before its download, when it could not be put in place.
    fn check(&self, home: &Home, release: &Release, folder: &Path) -> Result<()> {
        match &self.mine {
            // Checked by `look`.
            Some(_) => Ok(()),
            None => check(home, release, self.previous.as_ref(), folder),
        }
    }

    /// Switch to the version asked for, or repair an app, without the network, when it is
    /// on the disk.
    fn put_back(&self, home: &Home, folder: &Path) -> Result<bool> {
        let (Some(old), Some(version)) = (&self.previous, &self.version) else {
            return Ok(false);
        };
        let release = Release::of(&self.def, version)?;
        let back = put_back(home, &release, self.keep.clone(), old, folder)?;
        if back && self.repair {
            done!("repair {}{}", release.title(), self.keep.mark());
            path::say_others(home, &release);
        } else if back {
            self.say_switch(home, &release, old);
        }
        Ok(back)
    }

    fn say_switch(&self, home: &Home, release: &Release, old: &Entry) {
        let Release { name, version, .. } = release;
        // The old version stays, so that the way back needs no download, until the user
        // says to clear it (`boy u`). Only links to commands it alone has go. An app was
        // replaced in place.
        if release.kind == Kind::Cli {
            home.unlink_into(&links_of(name).join(&old.version), &[]);
        }
        let mark = self.keep.mark();
        done!("switch {name} {} -> {version}{mark}", old.version);
    }

    /// What comes below the result: the note of the program and the question about updates.
    fn end(&self, home: &Home, answers: Option<&mut dyn BufRead>) -> Result<()> {
        if let Some(note) = self.def.init.as_ref().and_then(|init| init.note.as_ref()) {
            done!("{note}");
        }
        // Only for a version asked for now: a kept program that is back is kept as it was.
        if self.pinned {
            ask_tell(home, &self.def.main.name, answers)?;
        }
        Ok(())
    }

    /// Put `release`, downloaded as `load`, in place and say so.
    fn put(
        &self,
        home: &Home,
        release: Release,
        load: Load,
        folder: &Path,
        answers: Option<&mut dyn BufRead>,
    ) -> Result<()> {
        if let Some(mine) = &self.mine {
            return bundle::take_over(home, mine, &release, &load, self.pinned, folder, answers);
        }
        let Load { part, checked } = load;
        let mark = self.keep.mark();
        let old = self.previous.as_ref();
        put(home, &release, self.keep.clone(), old, folder, part)?;
        let Release { name, version, .. } = &release;
        match old {
            Some(_) if self.repair => {
                done!("repair {name} {version}{mark}");
                say_check(release.kind, checked);
                path::say_others(home, &release);
            }
            Some(old) => {
                self.say_switch(home, &release, old);
                say_check(release.kind, checked);
            }
            None => {
                done!("insert {name} {version}{mark}");
                say_check(release.kind, checked);
                path::say_others(home, &release);
            }
        }
        self.end(home, answers)
    }
}

/// Ask whether to change what `boy u` does about newer versions of `name`, which is kept:
/// to tell about them, or to stop telling. Only a yes changes it, and without a terminal
/// there is no question.
fn ask_tell(home: &Home, name: &str, answers: Option<&mut dyn BufRead>) -> Result<()> {
    let Some(mut answers) = answers else {
        return Ok(());
    };
    let mut lock = Lock::load(&home.lock())?;
    let Some(entry) = lock.pkgs.get_mut(name) else {
        return Ok(());
    };
    let (question, then) = match entry.keep {
        Keep::Tell(_) => (text::MUTE, Keep::Quiet),
        _ => (text::TELL, Keep::Tell(None)),
    };
    let yes = talk::ask(question, &mut answers);
    stop::check()?;
    if yes {
        entry.keep = then;
        lock.save(&home.lock())?;
    }
    Ok(())
}

/// The version a repair brings back: the recorded one, or for an app that is there its
/// own, because it may have updated itself.
pub fn installed(def: &Def, entry: &Entry) -> Result<String> {
    match entry.app() {
        Some(path) if path.is_dir() => apps::version_of(path, def.plst()),
        _ => Ok(entry.version.clone()),
    }
}

/// Repair a program without a download, when only its links are gone: make them again for
/// `version`, which is there. `false`, and nothing is changed, when a file is gone too.
pub fn relink(home: &Home, def: &Def, entry: &Entry, version: &str, keep: Keep) -> Result<bool> {
    let release = Release::of(def, version)?;
    let name = &release.name;
    let (folder, target) = match entry.app() {
        Some(app) => (app.to_path_buf(), app.to_path_buf()),
        None => (
            home.pkgs().join(name).join(version),
            links_of(name).join(version),
        ),
    };
    let there = |(_, file): &(String, PathBuf)| folder.join(file).is_file();
    // An app may have no commands.
    if !folder.is_dir() || !release.bins.iter().all(there) {
        return Ok(false);
    }
    let ours = match entry.app() {
        Some(app) => app.to_path_buf(),
        None => links_of(name),
    };
    check_commands(home, &release, &[ours])?;
    let mut undo = Undo::default();
    let bins = link_commands(home, &release, &target, &mut undo)?;
    let mut lock = Lock::load(&home.lock())?;
    let entry = Entry {
        version: version.to_string(),
        keep,
        file: release.file.clone(),
        bins: bins.clone(),
        place: entry.place.clone(),
    };
    lock.pkgs.insert(name.clone(), entry);
    lock.save(&home.lock())?;
    undo.keep();
    // Commands the definition no longer has.
    home.unlink_into(&target, &bins);
    Ok(true)
}

/// Point a link in `bins/` at the file of each command of `release`, which is in
/// `folder`. Returns the commands.
fn link_commands(
    home: &Home,
    release: &Release,
    folder: &Path,
    undo: &mut Undo,
) -> Result<Vec<String>> {
    let mut linked = Vec::new();
    for (command, file) in &release.bins {
        undo.link(&folder.join(file), &home.bins().join(command))?;
        linked.push(command.clone());
    }
    Ok(linked)
}

/// Refuse a release that cannot be put in place: a command of it is taken, or the app it
/// replaces is running or not one to remove. Before the download, and once more before
/// the change, because other programs are put in place meanwhile.
pub fn check(home: &Home, release: &Release, old: Option<&Entry>, folder: &Path) -> Result<()> {
    let app = folder.join(&release.path);
    let mut ours = match release.kind {
        Kind::Cli => vec![links_of(&release.name)],
        Kind::App => vec![app],
    };
    let old = old.and_then(Entry::app);
    ours.extend(old.map(Path::to_path_buf));
    check_commands(home, release, &ours)?;
    if let Some(path) = old
        && apps::check_removable(folder, path)?
    {
        apps::check_not_running(path)?;
    }
    Ok(())
}

/// Put one version in place, a program or an app, from its file `part`. `old` is the
/// record of the installed version, which an app replaces in `folder`.
pub fn put(
    home: &Home,
    release: &Release,
    keep: Keep,
    old: Option<&Entry>,
    folder: &Path,
    part: Part,
) -> Result<()> {
    check(home, release, old, folder)?;
    match release.kind {
        Kind::Cli => put_version(home, release, keep, part),
        Kind::App => bundle::put_app(home, release, keep, old, folder, &part),
    }
}

/// Put `release` in place without a download, when it is still in `pkgs/` from before an
/// update or a switch. A folder there is whole, since it came in one rename after the
/// checks; `false`, and nothing is changed, when files of it are gone since. Of an app
/// the release file is there.
pub fn put_back(
    home: &Home,
    release: &Release,
    keep: Keep,
    old: &Entry,
    folder: &Path,
) -> Result<bool> {
    let Release { name, version, .. } = release;
    if version == defs::HOME {
        return Ok(false);
    }
    if release.kind == Kind::App {
        return bundle::put_back(home, release, keep, old, folder);
    }
    let dir = home.pkgs().join(name).join(version);
    let there = |(_, file): &(String, PathBuf)| dir.join(file).is_file();
    if !release.bins.iter().all(there)
        || check_home(&dir, release.home.as_deref(), &release.file).is_err()
    {
        return Ok(false);
    }
    check(home, release, Some(old), folder)?;
    switch_to(home, release, keep, Undo::default())?;
    Ok(true)
}

/// Unpack one version into `pkgs/<name>/<version>/`, point the links at it and record it
/// in the lock. Other versions in `pkgs/<name>/` stay.
fn put_version(home: &Home, release: &Release, keep: Keep, part: Part) -> Result<()> {
    let Release { name, version, .. } = release;
    if version == defs::HOME {
        bail!("`{version}` is not a valid version");
    }

    // Unpack into a staging folder in temp/, then move it into pkgs/ in one step.
    let stage = home.temp().join(format!("{name}-{version}.d"));
    let step = Step::new(&release.title(), "unpacking");
    let staged = stage_release(&part, &stage, release)
        .and_then(|()| check_home(&stage, release.home.as_deref(), &release.file))
        .and_then(|()| stop::check());
    drop(step);
    drop(part);
    if let Err(e) = staged {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(e);
    }
    place(home, release, keep, stage)
}

/// Move a release unpacked in `stage`, in `temp/`, into `pkgs/<name>/<version>/` and make
/// it the installed one: links, `home`, `init.sh` and the lock change together. On an
/// error the links and `home` go back to where they pointed, `init.sh` to what it held, a
/// version folder that was there before comes back, and nothing of the release is left.
fn place(home: &Home, release: &Release, keep: Keep, stage: PathBuf) -> Result<()> {
    let Release { name, version, .. } = release;
    let pkg = home.pkgs().join(name);
    let pkg_dir = pkg.join(version);
    // Where a folder of this version that is already there waits until all is done.
    let aside = home.temp().join(format!("{name}-{version}.old"));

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
            .with_context(|| format!("cannot delete {}", show(&aside)))?;
    }
    std::fs::create_dir_all(&pkg).with_context(|| format!("cannot create {}", show(&pkg)))?;
    undo.add(move || {
        // Goes only when it is empty, after a first insert.
        let _ = std::fs::remove_dir(pkg);
    });
    let replaced = pkg_dir.exists();
    if replaced {
        undo.rename(&pkg_dir, &aside)
            .with_context(|| format!("cannot replace {}", show(&pkg_dir)))?;
    }
    undo.rename(&stage, &pkg_dir)
        .with_context(|| format!("cannot move into {}", show(&pkg_dir)))?;

    switch_to(home, release, keep, undo)?;
    if replaced {
        home::discard(&aside);
    }
    Ok(())
}

/// Make a release that is in `pkgs/<name>/<version>/` the installed one: links, `home`,
/// `init.sh` and the lock change together, or on an error none of them, and what `undo`
/// has from before is taken back too.
fn switch_to(home: &Home, release: &Release, keep: Keep, mut undo: Undo) -> Result<()> {
    let Release { name, version, .. } = release;
    let home_link = home.pkgs().join(name).join(defs::HOME);
    let link_to = release
        .home
        .as_ref()
        .map(|inside| home_target(version, inside));

    let linked = link_commands(home, release, &links_of(name).join(version), &mut undo)?;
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
            keep,
            file: release.file.clone(),
            bins: linked,
            place: Place::Pkgs,
        },
    );
    let pending = init::prepare(home, &lock)?;
    pending.commit_with(&mut undo)?;
    lock.save(&home.lock())?;
    undo.keep();

    pending.announce(home);
    Ok(())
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
    let at = pkg.join(defs::HOME);
    let Some(inside) = rels::home(def, version)? else {
        return Ok(());
    };
    if std::fs::symlink_metadata(&at).is_ok() {
        return Ok(());
    }
    if let Err(e) = check_home(
        &pkg.join(version),
        Some(&inside),
        &format!("{} {version}", def.main.name),
    ) {
        let name = &def.main.name;
        warn!("{}\nboy r {name}\nboy i {name}", told(&e));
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
            show(inside)
        );
    }
    // It may be reached through a symlink inside the release, but must not leave it.
    if !dir.canonicalize()?.starts_with(stage.canonicalize()?) {
        bail!("`{}` in `{file}` points outside the package", show(inside));
    }
    Ok(())
}

/// A definition that turned from a program into an app, or back, cannot be switched to.
pub fn check_same_kind(name: &str, old: &Entry, def: &Def) -> Result<()> {
    if old.app().is_some() != (def.main.kind == Kind::App) {
        bail!("{name} changed its `kind`\nboy r {name}\nboy i {name}");
    }
    Ok(())
}

/// Where the links in `bins/` to a command-line program point.
fn links_of(name: &str) -> PathBuf {
    Path::new("..").join("pkgs").join(name)
}

/// Fail when a command of the release is taken, before anything is downloaded or changed:
/// a program without one of its commands would be there only by half. A command is free
/// when nothing is in `bins/` under its name, or a link of this program, which points into
/// one of `ours`. A test keeps the commands in the registry unique, so this is for a
/// definition written by hand and for a command that moved to another program.
fn check_commands(home: &Home, release: &Release, ours: &[PathBuf]) -> Result<()> {
    let name = &release.name;
    let lock = Lock::load(&home.lock())?;
    for (command, _) in &release.bins {
        let at = home.bins().join(command);
        if std::fs::symlink_metadata(&at).is_err() {
            continue;
        }
        let target = std::fs::read_link(&at).ok();
        if let Some(target) = &target
            && ours.iter().any(|own| target.starts_with(own))
        {
            continue;
        }
        let owner = lock
            .pkgs
            .iter()
            .find(|(other, e)| *other != name && e.bins.contains(command));
        let (owner, todo) = match owner {
            // Two programs of boy want it: one of the definitions is wrong.
            Some((other, _)) => (other.clone(), format!("check bins in {name}.toml")),
            // Not from boy: it is in the way.
            None => (show(&at), text::MOVE_IT.to_string()),
        };
        bail!(
            "{name} has a command {command}\nit is taken by {owner}\n{todo}\n{}",
            text::UNCHANGED
        );
    }
    Ok(())
}

/// Download one release file into `temp/` and verify it, so that nothing else ever
/// holds a half or wrong file. Runs in a thread of `Crew`, so what there is to say about
/// the checksum waits for the result line of the program (`say_check`).
pub fn fetch(home: &Home, release: &Release) -> Result<Load> {
    let part = home
        .temp()
        .join(format!("{}-{}.part", release.name, release.version));
    let part = Part(part);
    http::download(&release.link, &part, Some(&release.title()))?;
    let checked = check_sums(home, release, &part)?;
    Ok(Load { part, checked })
}

/// Below the line that says a program is in place: its file had no checksum to be
/// `checked` with.
pub fn say_check(kind: Kind, checked: bool) {
    match kind {
        _ if checked => {}
        Kind::Cli => warn!("{}\n{}", text::NO_SUM, text::UNVERIFIED),
        // `check_app` checks it.
        Kind::App => note!("{}\n{}", text::NO_SUM, text::BY_SIGNATURE),
    }
}

/// Put the release into `stage` and check every command is where the definition says.
fn stage_release(part: &Path, stage: &Path, release: &Release) -> Result<()> {
    let file = &release.file;
    let form = Form::of(file);
    if stage.exists() {
        std::fs::remove_dir_all(stage)?;
    }
    std::fs::create_dir_all(stage)?;
    if form == Form::Bare {
        let dest = stage.join(&release.path);
        std::fs::create_dir_all(dest.parent().expect("inside stage"))?;
        std::fs::copy(part, &dest)?;
    } else {
        pack::extract(part, form, stage)
            .with_context(|| format!("cannot unpack {}", release.title()))?;
    }
    let root = stage.canonicalize()?;
    for (_, rel) in &release.bins {
        let path = stage.join(rel);
        if !path.is_file() {
            bail!(
                "`{}` is not in `{file}` (check `path` and `bins`)",
                show(rel)
            );
        }
        // A command may be a symlink inside the release, but never to a file outside it.
        if !path.canonicalize()?.starts_with(&root) {
            bail!("`{}` in `{file}` points outside the package", show(rel));
        }
        make_executable(&path)?;
    }
    Ok(())
}

/// Verify the download against its checksum: the one the author publishes, else the one
/// GitHub shows. `false` when there is neither, whatever the version is.
fn check_sums(home: &Home, release: &Release, part: &Path) -> Result<bool> {
    let own = match &release.sums {
        Some(check) => check_own(home, release, check, part)?,
        None => false,
    };
    if own {
        return Ok(true);
    }
    let Some(link) = &release.shown else {
        return Ok(false);
    };
    let Some(hash) = from::shown_sum(link, &release.file)? else {
        return Ok(false);
    };
    let _step = Step::new(&release.title(), "checking");
    sums::verify_hash(part, &hash, &release.file)?;
    Ok(true)
}

/// Verify the download as `sums` of the definition says. `false` when there is no checksum
/// of the file there. One that does not fit, or a host that does not answer, is an error.
fn check_own(home: &Home, release: &Release, check: &Check, part: &Path) -> Result<bool> {
    let Release {
        name,
        version,
        file,
        ..
    } = release;
    match check {
        Check::Page { page, link, vars } => {
            let vars: Vec<(&str, &str)> = sums::VARS
                .into_iter()
                .zip(vars.iter().map(String::as_str))
                .collect();
            let hash = match page.read(link, &vars) {
                Err(e) if e.is::<http::Missing>() || e.is::<pick::Nothing>() => return Ok(false),
                hash => hash.with_context(|| format!("no checksum of `{file}` (check `sums`)"))?,
            };
            let _step = Step::new(&release.title(), "checking");
            sums::verify_hash(part, &hash, file)?;
            Ok(true)
        }
        Check::File {
            sums,
            name: sums_file,
            link,
        } => {
            let sums_path = home.temp().join(format!("{name}-{version}.sums"));
            let text = http::download(link, &sums_path, None).and_then(|()| {
                std::fs::read(&sums_path)
                    .map_err(Into::into)
                    .and_then(|bytes| sums::decode(&bytes))
                    .with_context(|| format!("cannot read `{sums_file}` (check `sums`)"))
            });
            // Also after a download that broke halfway.
            let _ = std::fs::remove_file(&sums_path);
            let text = match text {
                Err(e) if e.is::<http::Missing>() => return Ok(false),
                text => text?,
            };
            let _step = Step::new(&release.title(), "checking");
            sums.verify(part, &text, file)
        }
    }
}

fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("cannot make {} executable", show(path)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::fake::{self, Reply, Web};

    /// Version 1.0 of `x`, whose definition has the `[init]` table `init`.
    fn with_init(init: &str) -> Release {
        let plat = defs::platform_key();
        let def = Def::parse(&format!(
            "[main]\nname = \"x\"\ninfo = \"x\"\nrepo = \"a/b\"\nbins = [\"x\"]\n{init}\n\
             [plat]\n{plat} = {{ file = \"x\", path = \"x\" }}\n"
        ))
        .unwrap();
        Release::of(&def, "1.0").unwrap()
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
        let release = with_init("[init]\nenvs = { X_HOME = \"{home}\" }");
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
                keep: Keep::No,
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

        assert!(place(&home, &release, Keep::No, stage).is_err());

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
    fn ready_to_place() -> (tempfile::TempDir, Home, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let stage = home.temp().join("x-1.0.d");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(stage.join("x"), "new").unwrap();
        (dir, home, stage)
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
        let release = with_init("");

        // All goes well: the new files are there, and nothing else is left.
        let (_dir, home, stage) = ready_to_place();
        let file = old_folder(&home);
        place(&home, &release, Keep::No, stage).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        assert_eq!(count(home.temp()), 0);

        // The last step fails: saving the lock.
        let (_dir, home, stage) = ready_to_place();
        let file = old_folder(&home);
        std::fs::create_dir(home.lock().with_extension("toml.tmp")).unwrap();
        assert!(place(&home, &release, Keep::No, stage).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old");
        assert_eq!((count(home.temp()), count(home.bins())), (0, 0));

        // The move into `pkgs/` fails: there is nothing to move.
        let (_dir, home, stage) = ready_to_place();
        let file = old_folder(&home);
        std::fs::remove_dir_all(&stage).unwrap();
        assert!(place(&home, &release, Keep::No, stage).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old");
        assert_eq!((count(home.temp()), count(home.bins())), (0, 0));
    }

    #[test]
    fn a_failed_first_insert_leaves_nothing_in_pkgs_or_temp() {
        let release = with_init("");

        // `pkgs/x` cannot be made: a file has its name.
        let (_dir, home, stage) = ready_to_place();
        std::fs::write(home.pkgs().join("x"), "a file").unwrap();
        assert!(place(&home, &release, Keep::No, stage).is_err());
        assert_eq!(count(home.temp()), 0);
        assert!(home.pkgs().join("x").is_file());

        // The lock cannot be saved: the folder of the program goes too.
        let (_dir, home, stage) = ready_to_place();
        std::fs::create_dir(home.lock().with_extension("toml.tmp")).unwrap();
        assert!(place(&home, &release, Keep::No, stage).is_err());
        assert_eq!((count(home.temp()), count(home.pkgs())), (0, 0));
    }

    #[test]
    fn home_is_not_a_version() {
        assert!(defs::check_version("home").is_err());
        assert!(defs::check_version("1.0").is_ok());
    }

    /// `definition` with another program's command, before anything is downloaded.
    #[test]
    fn a_taken_command_stops_the_program_before_the_download() {
        let web = Web::new();
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        web.registry(&["one", "two"]);
        web.release("one", "1.0");
        web.release("two", "1.0");
        web.release("two", "2.0");
        insert(&home, "one", None).unwrap();
        insert(&home, "two", Some("1.0")).unwrap();

        // `two` gets the command `one`, as after a mistake in a definition.
        let mine = fake::definition("two").replace("bins = [\"two\"]", "bins = [\"two\", \"one\"]");
        std::fs::write(home.defs().join("two.toml"), mine).unwrap();
        let before = fake::contents(dir.path());
        let taken = "two has a command one\nit is taken by one\n\
                     check bins in two.toml\nnothing has changed";
        let err = insert(&home, "two", Some("2.0")).unwrap_err();
        assert_eq!(err.to_string(), taken);
        assert_eq!(fake::contents(dir.path()), before);

        // The same for a program that is not there yet.
        crate::cmds::remove::remove(&home, &["two"]).unwrap();
        let before = fake::contents(dir.path());
        let err = insert(&home, "two", None).unwrap_err();
        assert_eq!(err.to_string(), taken);
        assert_eq!(fake::contents(dir.path()), before);
        assert_eq!(web.asked(&fake::file_url("two", "2.0")), 0);
    }

    #[test]
    fn a_link_or_a_file_that_is_not_ours_takes_a_command() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let def = Def::parse(&fake::definition("jq")).unwrap();
        let release = Release::of(&def, "1.0").unwrap();
        let taken = format!(
            "jq has a command jq\nit is taken by {}\nmove it, then retry\nnothing has changed",
            show(&home.bins().join("jq"))
        );
        let free = || match check_commands(&home, &release, &[links_of("jq")]) {
            Ok(()) => true,
            Err(e) => {
                assert_eq!(e.to_string(), taken);
                false
            }
        };
        let at = home.bins().join("jq");
        assert!(free());
        link(Path::new("../pkgs/jq/1.7/jq"), &at).unwrap();
        assert!(free());
        // A package whose name only starts the same way is another one.
        link(Path::new("../pkgs/jqx/1.0/jq"), &at).unwrap();
        assert!(!free());
        std::fs::remove_file(&at).unwrap();
        std::fs::write(&at, "a file").unwrap();
        assert!(!free());
    }

    #[test]
    fn several_names_go_in_and_one_that_fails_does_not_stop_the_others() {
        let web = Web::new();
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        web.registry(&["one", "two"]);
        web.release("one", "1.0");
        web.release("two", "1.0");
        web.release("two", "2.0");

        let names = ["nope", "one", "none", "two@1.0"];
        let err = insert_each(&home, &names, Path::new("/nowhere"), None).unwrap_err();

        assert_eq!(err.to_string(), "some inserts failed");
        let lock = Lock::load(&home.lock()).unwrap();
        let there: Vec<_> = lock
            .pkgs
            .iter()
            .map(|(name, e)| (name.as_str(), e.version.as_str(), e.keep.is_on()))
            .collect();
        assert_eq!(there, [("one", "1.0", false), ("two", "1.0", true)]);
        // The registry is fetched once, not for each unknown name.
        assert_eq!(web.asked(sync::ARCHIVE), 1);

        // Also when it cannot be fetched.
        web.on(sync::ARCHIVE, Reply::Status(404));
        let err =
            insert_each(&home, &["nope", "none", "one"], Path::new("/nowhere"), None).unwrap_err();
        assert_eq!(err.to_string(), "some inserts failed");
        assert_eq!(web.asked(sync::ARCHIVE), 2);
    }

    /// Both are free before the downloads: the second must see what the first one took.
    #[test]
    fn two_programs_with_one_command_do_not_both_go_in() {
        let web = Web::new();
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        for name in ["one", "two"] {
            let bins = format!("bins = [\"{name}\"]");
            let same = format!("bins = [{{ same = \"{name}\" }}]");
            let def = fake::definition(name).replace(&bins, &same);
            std::fs::write(home.defs().join(format!("{name}.toml")), def).unwrap();
            web.release(name, "1.0");
        }

        insert_each(&home, &["one", "two"], Path::new("/nowhere"), None).unwrap_err();

        let lock = Lock::load(&home.lock()).unwrap();
        assert_eq!(lock.pkgs.len(), 1);
        let name = lock.pkgs.keys().next().unwrap();
        let held = std::fs::read_to_string(home.bins().join("same")).unwrap();
        assert_eq!(held, format!("{name} 1.0"));
        assert_eq!((count(home.temp()), count(home.pkgs())), (0, 1));
    }

    #[test]
    fn two_wishes_for_one_program_are_done_in_turn() {
        assert_eq!(different(&["jq"]), 1);
        assert_eq!(different(&["jq", "jqx", "fd@1.0"]), 3);
        assert_eq!(different(&["fd", "jq", "jq@1.0", "bat"]), 2);

        let (_d, home) = home_with("tool");
        let web = Web::new();
        web.release("tool", "1.0");
        web.release("tool", "1.1");
        insert_each(&home, &["tool", "tool@1.0"], Path::new("/nowhere"), None).unwrap();
        let entry = Lock::load(&home.lock()).unwrap().pkgs["tool"].clone();
        assert_eq!((entry.version.as_str(), entry.keep), ("1.0", Keep::Quiet));
        assert!(home.pkgs().join("tool/1.1").exists());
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
        assert_eq!(err, "only is not for this Mac\nthere is no release");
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
        assert_eq!((entry.version.as_str(), entry.keep.is_on()), ("1.1", false));
        let command = home.bins().join("tool");
        assert_eq!(std::fs::read_to_string(&command).unwrap(), "tool 1.1");
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);

        insert(&home, "tool", Some("1.0")).unwrap();

        let entry = Lock::load(&home.lock()).unwrap().pkgs["tool"].clone();
        assert_eq!((entry.version.as_str(), entry.keep.is_on()), ("1.0", true));
        assert_eq!(std::fs::read_to_string(&command).unwrap(), "tool 1.0");
        assert!(home.pkgs().join("tool").join("1.1").exists());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    #[test]
    fn a_program_that_lost_something_is_repaired_in_its_version() {
        let (_d, home) = home_with("tool");
        let web = Web::new();
        web.release("tool", "1.0");
        insert(&home, "tool", None).unwrap();
        // A newer one is for `boy u`.
        web.release("tool", "1.1");
        let command = home.bins().join("tool");
        let file = home.pkgs().join("tool/1.0/tool");
        let downloads = || web.asked(&fake::file_url("tool", "1.0"));
        let before = fake::contents(home.root());

        // All is there.
        insert(&home, "tool", None).unwrap();
        assert_eq!(downloads(), 1);

        // Only the link is gone: its file is still there.
        std::fs::remove_file(&command).unwrap();
        insert(&home, "tool", None).unwrap();
        assert_eq!(
            (downloads(), fake::contents(home.root())),
            (1, before.clone())
        );

        std::fs::remove_file(&file).unwrap();
        insert(&home, "tool", None).unwrap();
        assert_eq!(
            (downloads(), fake::contents(home.root())),
            (2, before.clone())
        );

        // Nothing but `lock.toml`, as on a new Mac.
        std::fs::remove_dir_all(home.pkgs()).unwrap();
        std::fs::remove_dir_all(home.bins()).unwrap();
        insert(&home, "tool", None).unwrap();
        assert_eq!((downloads(), fake::contents(home.root())), (3, before));

        // Asked for by name, it is kept from now on.
        std::fs::remove_file(&file).unwrap();
        insert(&home, "tool", Some("1.0")).unwrap();
        assert_eq!(std::fs::read_to_string(&command).unwrap(), "tool 1.0");
        let entry = Lock::load(&home.lock()).unwrap().pkgs["tool"].clone();
        assert_eq!(entry.keep, Keep::Quiet);
    }

    #[test]
    fn a_version_asked_for_by_name_asks_whether_to_tell() {
        let (_d, home) = home_with("tool");
        let web = Web::new();
        web.release("tool", "1.0");
        web.release("tool", "1.1");
        // The answers that were not read, and how the program is kept.
        let insert = |pin: Option<&str>, answers: Option<&str>| {
            let mut left = answers.unwrap_or_default().as_bytes();
            let input: Option<&mut dyn BufRead> = answers.is_some().then_some(&mut left as _);
            insert_into(&home, "tool", pin, Path::new("/nowhere"), input).unwrap();
            let keep = Lock::load(&home.lock()).unwrap().pkgs["tool"].keep.clone();
            (left.len(), keep)
        };
        let said = Keep::Tell(Some("1.1".into()));
        let tell_said = || {
            let mut lock = Lock::load(&home.lock()).unwrap();
            lock.pkgs.get_mut("tool").unwrap().keep = said.clone();
            lock.save(&home.lock()).unwrap();
        };

        // Without a version there is no question, on insert and when it is there already.
        assert_eq!(insert(None, Some("y\n")), (2, Keep::No));
        assert_eq!(insert(None, Some("y\n")), (2, Keep::No));
        // The version that is there is kept from now on.
        assert_eq!(insert(Some("1.1"), Some("y\n")), (0, Keep::Tell(None)));
        // Now the question is whether to stop, and Enter changes nothing, on a switch too.
        assert_eq!(insert(Some("1.1"), Some("\n")), (0, Keep::Tell(None)));
        assert_eq!(insert(Some("1.0"), Some("\n")), (0, Keep::Tell(None)));
        assert_eq!(insert(Some("1.0"), Some("y\n")), (0, Keep::Quiet));
        assert_eq!(insert(Some("1.0"), Some("\n")), (0, Keep::Quiet));
        assert_eq!(insert(Some("1.0"), None), (0, Keep::Quiet));
        // What was told is not told again.
        tell_said();
        assert_eq!(insert(Some("1.0"), Some("n\n")), (0, said.clone()));
        assert_eq!(insert(Some("1.0"), None), (0, said.clone()));
        assert_eq!(insert(Some("1.1"), None), (0, said.clone()));

        // A first insert.
        crate::cmds::remove::remove_from(&home, "tool", Path::new("/nowhere")).unwrap();
        assert_eq!(insert(Some("1.0"), Some("y\n")), (0, Keep::Tell(None)));
    }

    /// Without `sums` the hash comes from the release page on GitHub. One that does not
    /// fit stops the insert; none there, as for an old release, is only said.
    #[test]
    fn a_program_without_sums_is_checked_with_the_hash_github_shows() {
        let (dir, home) = home_with("tool");
        let own: String = fake::definition("tool")
            .lines()
            .filter(|line| !line.starts_with("sums") && !line.starts_with("site"))
            .map(|line| format!("{line}\n"))
            .collect();
        std::fs::write(home.defs().join("tool.toml"), own).unwrap();
        let web = Web::new();
        web.release("tool", "1.0");
        let data = fake::tar_gz(&[("tool", "tool 1.0")]);
        let part = home.temp().join("sum");
        std::fs::write(&part, &data).unwrap();
        let link = from::download_url("fake/tool", "1.0", "tool-1.0.tar.gz");
        web.on(&link, Reply::Data(data));
        let page = from::files_url("fake/tool", "1.0");
        let show = |hash: &str| {
            let path = link.trim_start_matches("https://github.com");
            let item = format!("<li><a href=\"{path}\">x</a><span>sha256:{hash}</span></li>");
            web.on(&page, Reply::Data(item.into_bytes()));
        };
        let hash = {
            use sha2::{Digest, Sha256};
            let bytes = Sha256::digest(std::fs::read(&part).unwrap());
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        std::fs::remove_file(&part).unwrap();

        show(&"0".repeat(64));
        let before = fake::contents(dir.path());
        let err = insert(&home, "tool", None).unwrap_err().to_string();
        assert_eq!(err, "tool-1.0.tar.gz\na checksum mismatch");
        assert_eq!(fake::contents(dir.path()), before);

        // GitHub is busy: whether there is a hash is not known, so it is not let through.
        web.on(&page, Reply::Status(503));
        assert!(insert(&home, "tool", None).is_err());
        assert_eq!(fake::contents(dir.path()), before);

        show(&hash);
        insert(&home, "tool", None).unwrap();
        crate::cmds::remove::remove(&home, &["tool"]).unwrap();

        for none in [Reply::Status(404), Reply::Data(b"<li>".to_vec())] {
            web.on(&page, none);
            insert(&home, "tool", None).unwrap();
            crate::cmds::remove::remove(&home, &["tool"]).unwrap();
        }
    }

    /// Whatever the version is: a checksum that is nowhere is said, and the program goes in.
    #[test]
    fn a_checksum_that_is_not_there_does_not_stop_the_program() {
        let (_d, home) = home_with("tool");
        let def = Def::load(&home.defs(), "tool").unwrap();
        let web = Web::new();
        web.release("tool", "1.0");
        let release = Release::of(&def, "1.0").unwrap();
        let checked = || fetch(&home, &release).map(|load| load.checked);
        assert!(checked().unwrap());

        let list = fake::sums_url("tool", "1.0");
        let other = format!("{}  other.tar.gz\n", "0".repeat(64));
        for none in [Reply::Status(404), Reply::Data(other.into_bytes())] {
            web.on(&list, none);
            assert!(!checked().unwrap());
        }
        insert(&home, "tool", None).unwrap();
        assert!(home.bins().join("tool").exists());

        // Whether there is one is not known.
        web.on(&list, Reply::Status(503));
        assert!(checked().is_err());

        // GitHub shows one of its own: that one counts, and must fit.
        let hash = "0".repeat(64);
        let page = "https://github.com/fake/tool/releases/expanded_assets/1.0";
        let item = format!(
            "<li><a href=\"/fake/tool/releases/download/1.0/tool-1.0.tar.gz\">x</a>\
             <span>sha256:{hash}</span></li>"
        );
        web.on(page, Reply::Data(item.into_bytes()));
        web.on(&list, Reply::Status(404));
        let release = Release {
            shown: Some(page.into()),
            ..release
        };
        let err = fetch(&home, &release).err().unwrap().to_string();
        assert!(err.contains("a checksum mismatch"), "{err}");
    }

    /// A page such as a manifest, which has old versions no more.
    #[test]
    fn a_page_without_the_checksum_is_one_that_is_not_there() {
        let (_d, home) = home_with("tool");
        let table = "sums = { json = \"https://tool.invalid/sums.json\", pick = \".[$version]\" }";
        let text = fake::definition("tool").replace("sums = \"SHA256SUMS\"", table);
        let release = Release::of(&Def::parse(&text).unwrap(), "1.0").unwrap();
        let web = Web::new();
        web.release("tool", "1.0");
        let page = "https://tool.invalid/sums.json";
        for none in [
            Reply::Status(404),
            Reply::Data(b"{\"2.0\": \"x\"}".to_vec()),
        ] {
            web.on(page, none);
            assert!(!fetch(&home, &release).unwrap().checked);
        }
        for bad in ["not json", "{\"1.0\": \"x\"}"] {
            web.on(page, Reply::Data(bad.into()));
            assert!(fetch(&home, &release).is_err(), "{bad}");
        }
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
            ("wrongsum", "a checksum mismatch", 1),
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
        web.release("tool", "1.1");
        web.on(tag, Reply::Status(404));
        let before = fake::contents(dir.path());

        let err = insert(&home, "tool", Some("9.9")).unwrap_err().to_string();

        assert_eq!(
            err,
            "release isn't found  tool@9.9\nthe last release is  1.1"
        );
        assert_eq!(fake::contents(dir.path()), before);

        // The last one is only a hint.
        web.on(
            "https://github.com/fake/tool/releases/latest",
            Reply::Status(404),
        );
        let err = insert(&home, "tool", Some("9.9")).unwrap_err().to_string();
        assert_eq!(err, "release isn't found  tool@9.9\ntry another version");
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
        assert_eq!(
            (entry.version.as_str(), entry.keep.is_on()),
            ("1.7.1", true)
        );
        assert!(home.pkgs().join("jq").join("1.7.1").join("jq").exists());

        // Another version switches to it, and the old one stays.
        insert(&home, "jq", Some("1.8.2")).unwrap();
        let entry = Lock::load(&home.lock()).unwrap().pkgs["jq"].clone();
        assert_eq!(
            (entry.version.as_str(), entry.keep.is_on()),
            ("1.8.2", true)
        );
        assert!(home.pkgs().join("jq").join("1.7.1").exists());
        assert_eq!(
            std::fs::read_link(home.bins().join("jq")).unwrap(),
            Path::new("../pkgs/jq/1.8.2/jq")
        );

        // A missing version is explained and changes nothing.
        let err = insert(&home, "jq", Some("0.0.0")).unwrap_err();
        let said = "release isn't found  jq@0.0.0\nthe last release is  ";
        assert!(err.to_string().starts_with(said), "{err}");
        assert_eq!(
            Lock::load(&home.lock()).unwrap().pkgs["jq"].version,
            "1.8.2"
        );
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
        let release = Release {
            file: "x.tar.gz".into(),
            bins: vec![("jq".into(), "jq".into())],
            ..with_init("")
        };
        let err = stage_release(&tarball, &stage, &release).unwrap_err();
        assert!(err.to_string().contains("outside"), "{err}");
    }
}
