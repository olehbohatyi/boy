//! `boy i <name>`: insert a program.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::apps;
use crate::defs::{self, Def, Kind};
use crate::from::Source;
use crate::home::Home;
use crate::http;
use crate::init;
use crate::lock::{Entry, Lock};
use crate::pack::{self, Form};
use crate::sums;
use crate::sync;

/// Install the latest release of `name`, or with `pin` that exact version, pinned.
pub fn insert(home: &Home, name: &str, pin: Option<&str>) -> Result<()> {
    insert_into(home, name, pin, Path::new(apps::FOLDER))
}

/// `insert` with the folder apps go to.
fn insert_into(home: &Home, name: &str, pin: Option<&str>, folder: &Path) -> Result<()> {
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
    let source = Source::of(&def)?;
    // Fail early, before any network, when this system has no release file.
    let plat = def.current_plat()?;

    let mut lock = Lock::load(&home.lock())?;
    // With another version installed, `name@version` switches to it (the rollback path).
    let mut previous: Option<Entry> = None;
    if let Some(entry) = lock.pkgs.get_mut(name) {
        match pin {
            Some(version) if version == entry.version => {
                if entry.pinned {
                    println!("{name} {version} is already inserted and pinned");
                } else {
                    entry.pinned = true;
                    lock.save(&home.lock())?;
                    println!("pinned {name} {version}");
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
        // Fail early, before the download.
        None if def.kind == Kind::App => apps::check_free(folder, &plat.path)?,
        None => {}
    }

    let (tag, version) = match pin {
        Some(version) => source.pinned(&def, version, &defs::expand(&plat.file, version))?,
        None => source.latest(&def)?,
    };

    match def.kind {
        Kind::Cli => put_version(home, &def, &tag, &version, pin.is_some())?,
        Kind::App => put_app(
            home,
            &def,
            &tag,
            &version,
            pin.is_some(),
            previous.as_ref(),
            folder,
        )?,
    }

    let pinned = if pin.is_some() { " (pinned)" } else { "" };
    let note = def.init.as_ref().and_then(|init| init.note.clone());
    match previous {
        Some(old) => {
            // An app was replaced in place; only a program leaves a folder behind.
            if def.kind == Kind::Cli {
                drop_old_version(home, name, &old, &def.bins);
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

/// Download, verify and unpack one version into `pkgs/<name>/<version>/`, point the
/// links at it and record it in the lock. Other versions in `pkgs/<name>/` stay.
pub fn put_version(home: &Home, def: &Def, tag: &str, version: &str, pinned: bool) -> Result<()> {
    let name = def.name.as_str();
    let source = Source::of(def)?;
    let plat = def.current_plat()?;
    let file = defs::expand(&plat.file, version);
    let exe = safe_relative(&defs::expand(&plat.path, version))?;
    let form = Form::of(&file);
    if version == defs::HOME || version == defs::OLD_LIVE {
        bail!("`{version}` is not a valid version");
    }
    let inside = home_inside(def, version)?;

    let part = fetch(home, def, source, tag, version, &file)?;

    // Unpack into a staging folder in temp/, then move it into pkgs/ in one step.
    let stage = home.temp().join(format!("{name}-{version}.d"));
    let staged = stage_release(&part, form, &stage, &exe, &def.bins, &file)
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
/// `home` go back to where they pointed, `init.sh` to what it held, and a version
/// folder this call made goes again.
fn place(home: &Home, def: &Def, version: &str, pinned: bool, staged: Staged) -> Result<()> {
    let name = def.name.as_str();
    let Staged {
        stage,
        file,
        exe,
        inside,
    } = staged;
    let pkg_dir = home.pkgs().join(name).join(version);
    // The folder of a failed insert goes again; one that was there before stays.
    let replaced = pkg_dir.exists();
    if replaced {
        std::fs::remove_dir_all(&pkg_dir)?;
    }
    std::fs::create_dir_all(home.pkgs().join(name))?;
    std::fs::rename(&stage, &pkg_dir)
        .with_context(|| format!("cannot move into {}", pkg_dir.display()))?;

    let ours = Path::new("..").join("pkgs").join(name);
    let link_to = inside.map(|inside| home_target(version, &inside));
    let home_link = home.pkgs().join(name).join(defs::HOME);

    let mut made: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let mut home_was: Option<Option<PathBuf>> = None;
    let mut init_was: Option<init::Pending> = None;
    let run = || -> Result<()> {
        let mut linked = Vec::new();
        for bin in &def.bins {
            if !is_ours_to_link(home, bin, name, &[&ours]) {
                continue;
            }
            let target = ours.join(version).join(bin_path(&exe, bin, def.bins.len()));
            let at = home.bins().join(bin);
            let before = std::fs::read_link(&at).ok();
            link(&target, &at)?;
            made.push((at, before));
            linked.push(bin.clone());
        }
        home_was = Some(set_home(&home_link, link_to.as_deref())?);

        let mut lock = Lock::load(&home.lock())?;
        lock.pkgs.insert(
            name.to_string(),
            Entry {
                version: version.to_string(),
                pinned,
                file,
                bins: linked,
                kind: None,
                path: None,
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
        }
        Err(_) => {
            if let Some(pending) = &init_was {
                pending.restore();
            }
            if let Some(before) = &home_was {
                let _ = set_home(&home_link, before.as_deref());
            }
            undo_links(&made);
            if !replaced {
                let _ = std::fs::remove_dir_all(&pkg_dir);
            }
        }
    }
    result
}

/// Put links back as they were: where they pointed before, or gone.
fn undo_links(made: &[(PathBuf, Option<PathBuf>)]) {
    for (at, before) in made {
        let _ = match before {
            Some(target) => link(target, at),
            None => std::fs::remove_file(at).map_err(Into::into),
        };
    }
}

/// Where `pkgs/<name>/home` points inside the version folder: the `home` of `[init]`
/// (empty for the folder itself). `None` for a program without `[init]`.
fn home_inside(def: &Def, version: &str) -> Result<Option<PathBuf>> {
    let Some(init) = &def.init else {
        return Ok(None);
    };
    match &init.home {
        Some(home) => safe_relative(&defs::expand(home, version)).map(Some),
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
/// The `live` link of boy 0.8.2 and older is replaced by it.
pub fn ensure_home(home: &Home, def: &Def, version: &str) -> Result<()> {
    let pkg = home.pkgs().join(&def.name);
    let Some(inside) = home_inside(def, version)? else {
        drop_old_live(&pkg);
        return Ok(());
    };
    let at = pkg.join(defs::HOME);
    if std::fs::symlink_metadata(&at).is_ok() {
        drop_old_live(&pkg);
        return Ok(());
    }
    if let Err(e) = check_home(
        &pkg.join(version),
        Some(&inside),
        &format!("{} {version}", def.name),
    ) {
        eprintln!("warning: {e:#}; insert `{}` again", def.name);
        return Ok(());
    }
    set_home(&at, Some(&home_target(version, &inside)))?;
    drop_old_live(&pkg);
    Ok(())
}

/// Remove the `live` link that boy 0.8.2 and older made in `pkgs/<name>/`.
fn drop_old_live(pkg: &Path) {
    let old = pkg.join(defs::OLD_LIVE);
    if std::fs::symlink_metadata(&old).is_ok_and(|m| m.file_type().is_symlink()) {
        let _ = std::fs::remove_file(old);
    }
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

/// Point the link `at` to `target` (relative to its folder), or remove it with `None`.
/// Returns where it pointed before, to put it back.
fn set_home(at: &Path, target: Option<&Path>) -> Result<Option<PathBuf>> {
    let before = std::fs::read_link(at).ok();
    match target {
        Some(target) => link(target, at)?,
        None if before.is_some() => {
            std::fs::remove_file(at).with_context(|| format!("cannot remove {}", at.display()))?
        }
        None => {}
    }
    Ok(before)
}

/// A definition that turned from a program into an app, or back, cannot be switched to.
pub fn check_same_kind(name: &str, old: &Entry, def: &Def) -> Result<()> {
    if (old.kind == Some(Kind::App)) != (def.kind == Kind::App) {
        bail!("`{name}` changed its `kind`; run `boy r {name}`, then `boy i {name}`");
    }
    Ok(())
}

/// Download and verify an app's `.dmg`, copy the app into `folder` and record it.
/// `old` is the record of the version it replaces.
pub fn put_app(
    home: &Home,
    def: &Def,
    tag: &str,
    version: &str,
    pinned: bool,
    old: Option<&Entry>,
    folder: &Path,
) -> Result<()> {
    let name = def.name.as_str();
    let source = Source::of(def)?;
    let plat = def.current_plat()?;
    let file = defs::expand(&plat.file, version);
    let old_path = old.and_then(|e| e.path.as_deref()).map(Path::new);
    // Fail early, before the download.
    if let Some(path) = old_path
        && apps::check_removable(folder, path)?
    {
        apps::check_not_running(path)?;
    }

    let part = fetch(home, def, source, tag, version, &file)?;
    let mount = home.temp().join(format!("{name}-{version}.mount"));
    let needs: Vec<&str> = def.link.values().map(String::as_str).collect();
    let placed = apps::place(
        &part,
        &plat.path,
        &mount,
        folder,
        old_path,
        &needs,
        |path| {
            let entry = Entry {
                version: version.to_string(),
                pinned,
                file: file.clone(),
                bins: def.link.keys().cloned().collect(),
                kind: Some(Kind::App),
                path: Some(path.to_string_lossy().into_owned()),
            };
            record_app(home, def, path, old_path, entry)
        },
    );
    let _ = std::fs::remove_file(&part);
    placed?;
    if let Some(old) = old {
        drop_old_links(home, old, &def.link);
    }
    Ok(())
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
    // Each link made, with what was there before.
    let mut made: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let run = || {
        for (command, file) in &def.link {
            if !is_ours_to_link(home, command, &def.name, &ours) {
                continue;
            }
            let at = home.bins().join(command);
            let before = std::fs::read_link(&at).ok();
            link(&path.join(file), &at)?;
            made.push((at, before));
            entry.bins.push(command.clone());
        }
        let mut lock = Lock::load(&home.lock())?;
        lock.pkgs.insert(def.name.clone(), entry);
        lock.save(&home.lock())
    };
    let result = run();
    if result.is_err() {
        undo_links(&made);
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
fn drop_old_links(home: &Home, old: &Entry, new: &BTreeMap<String, String>) {
    let Some(app) = old.path.as_deref() else {
        return;
    };
    for command in old.bins.iter().filter(|c| !new.contains_key(*c)) {
        let at = home.bins().join(command);
        if std::fs::read_link(&at).is_ok_and(|t| t.starts_with(app)) {
            let _ = std::fs::remove_file(&at);
        }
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
    let part = home.temp().join(format!("{}-{version}.part", def.name));
    let fetched = http::download(&source.url(def, tag, file), &part)
        .and_then(|()| check_sums(home, def, source, tag, version, file, &part));
    if let Err(e) = fetched {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    Ok(part)
}

/// After switching versions: remove the old version's folder and any of its links
/// the new version no longer provides. The switch is already done, so failures only warn.
fn drop_old_version(home: &Home, name: &str, old: &Entry, new_bins: &[String]) {
    let old_dir = Path::new("..").join("pkgs").join(name).join(&old.version);
    for bin in old.bins.iter().filter(|b| !new_bins.contains(b)) {
        let link = home.bins().join(bin);
        if std::fs::read_link(&link).is_ok_and(|t| t.starts_with(&old_dir)) {
            let _ = std::fs::remove_file(&link);
        }
    }
    let dir = home.pkgs().join(name).join(&old.version);
    if let Err(e) = std::fs::remove_dir_all(&dir) {
        eprintln!("warning: cannot delete {}: {e}", dir.display());
    }
}

/// Put the release into `stage` and check every command is where the definition says.
fn stage_release(
    part: &Path,
    form: Form,
    stage: &Path,
    exe: &Path,
    bins: &[String],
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
    for bin in bins {
        let rel = bin_path(exe, bin, bins.len());
        let path = stage.join(&rel);
        if !path.is_file() {
            bail!("`{}` is not in `{file}` (check `path`)", rel.display());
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
    let Some(sums) = &def.sums else {
        eprintln!(
            "warning: `{}` has no checksum file; inserting unverified",
            def.name
        );
        return Ok(());
    };
    let (sums_file, per_file) = sums_name(sums, version, file);
    let sums_path = home.temp().join(format!("{}-{version}.sums", def.name));
    http::download(&source.url(def, tag, &sums_file), &sums_path)?;
    let text = std::fs::read_to_string(&sums_path);
    let _ = std::fs::remove_file(&sums_path);
    let text = text.with_context(|| format!("cannot read `{sums_file}`"))?;
    let algo = sums::Algo::of(&sums_file, per_file);
    sums::verify(part, &text, file, per_file, algo)
}

/// The checksum file's name in the release, and whether it belongs to `file` alone.
fn sums_name(template: &str, version: &str, file: &str) -> (String, bool) {
    let name = defs::expand(template, version).replace("{file}", file);
    (name, template.contains("{file}"))
}

/// With one command, `path` is the executable. With several, they sit next to it.
fn bin_path(exe: &Path, bin: &str, bin_count: usize) -> PathBuf {
    if bin_count == 1 {
        exe.to_path_buf()
    } else {
        exe.with_file_name(bin)
    }
}

/// `path` from a definition must stay inside the package folder.
fn safe_relative(path: &str) -> Result<PathBuf> {
    let p = PathBuf::from(path);
    let ok = !path.is_empty() && p.components().all(|c| matches!(c, Component::Normal(_)));
    if !ok {
        bail!("`path = \"{path}\"` must be a plain relative path");
    }
    Ok(p)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A definition with the `[init]` table `init`, for `home_inside`.
    fn with_init(init: &str) -> Def {
        Def::parse(&format!(
            "name = \"x\"\nfrom = \"github\"\nrepo = \"a/b\"\nbins = [\"x\"]\n{init}\n[plat]\n"
        ))
        .unwrap()
    }

    #[test]
    fn live_is_set_only_for_a_program_with_init() {
        let none = with_init("");
        assert_eq!(home_inside(&none, "1.0").unwrap(), None);
        let whole = with_init("[init]");
        assert_eq!(home_inside(&whole, "1.0").unwrap(), Some(PathBuf::new()));
        let inner = with_init("[init]\nlive = \"jdk-{version}.jdk/Contents/Home\"");
        assert_eq!(
            home_inside(&inner, "25.0.1").unwrap(),
            Some(PathBuf::from("jdk-25.0.1.jdk/Contents/Home"))
        );
    }

    #[test]
    fn live_must_be_a_folder_inside_the_release() {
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

        assert_eq!(set_home(&at, Some(Path::new("1.0/in"))).unwrap(), None);
        assert!(at.is_dir());
        let before = set_home(&at, Some(Path::new("2.0/in"))).unwrap();
        assert_eq!(before.as_deref(), Some(Path::new("1.0/in")));
        assert_eq!(std::fs::read_link(&at).unwrap(), Path::new("2.0/in"));

        set_home(&at, before.as_deref()).unwrap();
        assert_eq!(std::fs::read_link(&at).unwrap(), Path::new("1.0/in"));
        // A program that no longer has `[init]` loses it; without one nothing happens.
        set_home(&at, None).unwrap();
        assert!(std::fs::symlink_metadata(&at).is_err());
        set_home(&at, None).unwrap();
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
                pinned: false,
                file: "x".into(),
                bins: vec!["x".into()],
                kind: None,
                path: None,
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

    #[test]
    fn home_is_not_a_version() {
        assert!(defs::check_version("home").is_err());
        assert!(defs::check_version("live").is_err());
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
                "name = \"zed\"\nkind = \"app\"\nfrom = \"github\"\nrepo = \"nobody/zed\"\n\
                 [plat]\n{plat} = {{ file = \"Zed.dmg\", path = \"Zed.app\" }}\n"
            ),
        )
        .unwrap();

        let err = insert_into(&home, "zed", None, &folder)
            .unwrap_err()
            .to_string();

        assert!(err.contains("already exists"), "{err}");
        assert!(folder.join("Zed.app").is_dir());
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
            "name = \"zed\"\nkind = \"app\"\nfrom = \"github\"\nrepo = \"nobody/zed\"\n\
             [plat]\n{plat} = {{ file = \"Zed.dmg\", path = \"Zed.app\" }}\n"
        ))
        .unwrap();
        let old = Entry {
            version: "1.0".into(),
            pinned: false,
            file: "Zed.dmg".into(),
            bins: Vec::new(),
            kind: Some(Kind::App),
            path: Some(app.to_string_lossy().into_owned()),
        };

        let err = put_app(&home, &def, "v2.0", "2.0", false, Some(&old), &folder)
            .unwrap_err()
            .to_string();

        assert!(err.contains("is running"), "{err}");
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    /// An app's definition with the commands `link`.
    fn app_def(link: &str) -> Def {
        Def::parse(&format!(
            "name = \"zed\"\nkind = \"app\"\nfrom = \"github\"\nrepo = \"a/zed\"\n\
             link = {{ {link} }}\n[plat]\n"
        ))
        .unwrap()
    }

    fn app_entry(app: &Path, commands: &[&str]) -> Entry {
        Entry {
            version: "1.0".into(),
            pinned: false,
            file: "Zed.dmg".into(),
            bins: commands.iter().map(|c| c.to_string()).collect(),
            kind: Some(Kind::App),
            path: Some(app.to_string_lossy().into_owned()),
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
        drop_old_links(&home, &app_entry(&app, &["a", "b", "c"]), &new.link);

        let there = |name: &str| std::fs::symlink_metadata(home.bins().join(name)).is_ok();
        assert!(there("a") && !there("b") && there("c"));
    }

    /// A definition without this system's platform stops before any network or change.
    #[test]
    fn a_program_without_this_platform_is_refused_and_nothing_changes() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let other = if defs::platform_key() == "macos-aarch64" {
            "macos-x86_64"
        } else {
            "macos-aarch64"
        };
        let def = format!(
            "name = \"only\"\nfrom = \"github\"\nrepo = \"nobody/only\"\nbins = [\"only\"]\n\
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

    #[test]
    fn sums_name_expands_version_and_file() {
        let file = "rg-1.0.0.tar.gz";
        assert_eq!(
            sums_name("tool_{version}_checksums.txt", "1.0.0", file),
            ("tool_1.0.0_checksums.txt".to_string(), false)
        );
        assert_eq!(
            sums_name("{file}.sha256", "1.0.0", file),
            ("rg-1.0.0.tar.gz.sha256".to_string(), true)
        );
    }

    #[test]
    fn a_per_file_sha1_template_checks_with_sha1() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "hello\n").unwrap();
        let (name, per_file) = sums_name("{file}.sha1", "1.0.0", "tool.sh");
        let algo = sums::Algo::of(&name, per_file);
        let hash = "f572d396fae9206628714fb2ce00f72e94f2258f";
        sums::verify(file.path(), hash, "tool.sh", per_file, algo).unwrap();

        // Without `{file}` the same hash is not accepted.
        let (name, per_file) = sums_name("all.sha1", "1.0.0", "tool.sh");
        let algo = sums::Algo::of(&name, per_file);
        assert!(sums::verify(file.path(), hash, "tool.sh", per_file, algo).is_err());
    }

    /// delta ships Apple Silicon only.
    #[test]
    fn delta_definition_is_apple_silicon_only() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let def = Def::load(&dir, "delta").unwrap();
        assert_eq!(def.plat.keys().collect::<Vec<_>>(), ["macos-aarch64"]);
        let arm = &def.plat["macos-aarch64"];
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
        assert_eq!((entry.version.as_str(), entry.pinned), ("1.7.1", true));
        assert!(home.pkgs().join("jq").join("1.7.1").join("jq").exists());

        // Another version switches to it and drops the old one.
        insert(&home, "jq", Some("1.8.2")).unwrap();
        let entry = Lock::load(&home.lock()).unwrap().pkgs["jq"].clone();
        assert_eq!((entry.version.as_str(), entry.pinned), ("1.8.2", true));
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
    fn dropping_the_old_version_keeps_shared_and_foreign_links() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let old_dir = home.pkgs().join("rga").join("1.0");
        std::fs::create_dir_all(&old_dir).unwrap();
        let old_link = |bin: &str| PathBuf::from(format!("../pkgs/rga/1.0/{bin}"));
        // `rga` moved on to the new version already; `rga-old` only the old one had;
        // `other` belongs to someone else.
        link(Path::new("../pkgs/rga/2.0/rga"), &home.bins().join("rga")).unwrap();
        link(&old_link("rga-old"), &home.bins().join("rga-old")).unwrap();
        link(Path::new("../pkgs/x/1/other"), &home.bins().join("other")).unwrap();
        let old = Entry {
            version: "1.0".into(),
            pinned: false,
            file: String::new(),
            bins: vec!["rga".into(), "rga-old".into(), "other".into()],
            kind: None,
            path: None,
        };

        drop_old_version(&home, "rga", &old, &["rga".into()]);

        assert!(!old_dir.exists());
        assert!(std::fs::symlink_metadata(home.bins().join("rga")).is_ok());
        assert!(std::fs::symlink_metadata(home.bins().join("rga-old")).is_err());
        assert!(std::fs::symlink_metadata(home.bins().join("other")).is_ok());
    }

    #[test]
    fn single_command_uses_path() {
        assert_eq!(
            bin_path(Path::new("dir/jq"), "jq", 1),
            PathBuf::from("dir/jq")
        );
    }

    #[test]
    fn several_commands_sit_next_to_path() {
        assert_eq!(
            bin_path(Path::new("dir/rga"), "rga-preproc", 2),
            PathBuf::from("dir/rga-preproc")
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
        let bins = vec!["jq".to_string()];
        let err =
            stage_release(&tarball, Form::TarGz, &stage, Path::new("jq"), &bins, "f").unwrap_err();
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
