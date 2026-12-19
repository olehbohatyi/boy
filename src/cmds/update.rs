//! `boy u [name]`: refresh the registry, upgrade packages, clear old versions.

use std::io::BufRead;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::apps;
use crate::cmds::insert;
use crate::defs::{Def, Kind};
use crate::from::Source;
use crate::home::Home;
use crate::http;
use crate::init;
use crate::lock::{Entry, Lock};
use crate::sync;

pub fn update(home: &Home, only: Option<&str>) -> Result<()> {
    update_with(home, only, &mut std::io::stdin().lock())
}

/// `update` with the answer to the cleanup question read from `input`.
fn update_with(home: &Home, only: Option<&str>, input: &mut impl BufRead) -> Result<()> {
    home.ensure()?;
    let lock = Lock::load(&home.lock())?;
    if let Some(name) = only
        && !lock.pkgs.contains_key(name)
    {
        bail!("`{name}` is not inserted");
    }

    // 1. Refresh the registry. Offline, the local copy still lets boy check versions.
    eprintln!("updating the registry");
    if let Err(e) = sync::refresh(home) {
        eprintln!("warning: {e:#} (using the local copy)");
    }

    // 2. Upgrade.
    let Upgrades {
        updated,
        failed,
        unchecked,
        skipped,
    } = upgrade_all(home, &lock, only, Path::new(apps::FOLDER));
    // `boy u <name>` of a skipped program checked nothing, so it cannot say more.
    if (only.is_none() || skipped.is_empty())
        && let Some(line) = status(&updated, &failed, &unchecked)
    {
        println!("{line}");
    }

    // Whatever was updated, `init.sh` must match what is installed. This also makes
    // it after an update by a boy that did not write it yet.
    if let Err(e) = refresh_init(home) {
        eprintln!("warning: cannot write {}: {e:#}", home.init().display());
    }

    // 3. Clear old versions, including ones kept by an earlier `n`.
    let stale = stale_versions(home, &Lock::load(&home.lock())?)?;
    if !stale.is_empty() {
        let list: Vec<String> = stale.iter().map(|(n, v)| format!("{n} {v}")).collect();
        let question = format!("remove old versions ({})? [Y/n] ", list.join(", "));
        if ask(&question, input) {
            for (name, version) in &stale {
                drop_version(home, name, version);
            }
        }
    }

    if let Some(problem) = problem(&failed, &unchecked) {
        bail!("{problem}");
    }
    Ok(())
}

/// Write `init.sh` from what is installed, after giving a program that got `[init]`
/// since it was inserted the `home` link its variables need.
fn refresh_init(home: &Home) -> Result<()> {
    let lock = Lock::load(&home.lock())?;
    for (name, entry) in &lock.pkgs {
        if entry.kind == Some(Kind::App) {
            continue;
        }
        // One program that cannot get its link must not keep `init.sh` from the others.
        if let Ok(Some(def)) = Def::find(&home.defs(), name)
            && let Err(e) = insert::ensure_home(home, &def, &entry.version)
        {
            eprintln!("warning: cannot make the `home` link of {name}: {e:#}");
        }
    }
    let pending = init::prepare(home, &lock)?;
    pending.commit()?;
    pending.announce(home);
    Ok(())
}

/// The outcome of the upgrade step.
#[derive(Debug, Default)]
struct Upgrades {
    updated: Vec<String>,
    failed: Vec<String>,
    /// Not checked at all, because the network did not answer.
    unchecked: Vec<String>,
    /// Left alone because of `skip = true`.
    skipped: Vec<String>,
}

/// `boy u` skips pinned packages; `boy u <name>` updates and unpins. A program with
/// `skip = true` is left alone either way.
fn upgrade_all(home: &Home, lock: &Lock, only: Option<&str>, folder: &Path) -> Upgrades {
    let mut done = Upgrades::default();
    for (name, entry) in &lock.pkgs {
        let wanted = match only {
            Some(only) => only == name,
            None => !entry.pinned,
        };
        if !wanted {
            continue;
        }
        // A definition that cannot be read is reported by `upgrade`.
        if Def::load(&home.defs(), name).is_ok_and(|def| def.skip) {
            println!("skipping {name}: `skip = true`, it is not updated by boy");
            done.skipped.push(name.clone());
            continue;
        }
        match upgrade(home, name, entry, folder) {
            Ok(Some(new)) => done
                .updated
                .push(format!("{name} {} -> {new}", entry.version)),
            Ok(None) => {}
            // The retries already said which host is down; say it once, not per program.
            Err(e) if http::unreachable_host(&e).is_some() => done.unchecked.push(name.clone()),
            Err(e) => {
                eprintln!("warning: cannot update {name}: {e:#}");
                done.failed.push(name.clone());
            }
        }
    }
    done
}

/// What `boy u` says about the upgrade step: nothing when some programs could not be
/// checked, because then it cannot tell that everything is up to date.
fn status(updated: &[String], failed: &[String], unchecked: &[String]) -> Option<String> {
    if !updated.is_empty() {
        Some(format!("updated: {}", updated.join(", ")))
    } else if failed.is_empty() && unchecked.is_empty() {
        Some("everything is up to date".to_string())
    } else {
        None
    }
}

/// The error that ends `boy u` when something could not be done.
fn problem(failed: &[String], unchecked: &[String]) -> Option<String> {
    let mut parts = Vec::new();
    if !failed.is_empty() {
        parts.push(format!("could not update {}", failed.join(", ")));
    }
    if !unchecked.is_empty() {
        parts.push(format!(
            "could not check {}; check the internet connection and run `boy u` again",
            unchecked.join(", ")
        ));
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// Install the latest release next to the current one and switch to it.
/// Returns the new version, or `None` when there is nothing newer.
fn upgrade(home: &Home, name: &str, entry: &Entry, folder: &Path) -> Result<Option<String>> {
    let def = Def::load(&home.defs(), name)?;
    insert::check_same_kind(name, entry, &def)?;
    let (tag, version) = Source::of(&def)?.latest(&def)?;
    if version == entry.version {
        if entry.pinned {
            // `boy u <name>` on a pinned package that is already the latest: just unpin.
            let mut lock = Lock::load(&home.lock())?;
            if let Some(entry) = lock.pkgs.get_mut(name) {
                entry.pinned = false;
                lock.save(&home.lock())?;
            }
        }
        return Ok(None);
    }
    match def.kind {
        Kind::Cli => insert::put_version(home, &def, &tag, &version, false)?,
        Kind::App => insert::put_app(home, &def, &tag, &version, false, Some(entry), folder)?,
    }
    Ok(Some(version))
}

/// Version folders in `pkgs/` that are not the installed version of their package.
fn stale_versions(home: &Home, lock: &Lock) -> Result<Vec<(String, String)>> {
    let mut stale = Vec::new();
    for (name, entry) in &lock.pkgs {
        let Ok(dirs) = std::fs::read_dir(home.pkgs().join(name)) else {
            continue;
        };
        for dir in dirs {
            let dir = dir?;
            let version = dir.file_name().to_string_lossy().into_owned();
            if dir.file_type()?.is_dir() && version != entry.version {
                stale.push((name.clone(), version));
            }
        }
    }
    stale.sort();
    Ok(stale)
}

/// Delete one old version and any links still pointing into it.
fn drop_version(home: &Home, name: &str, version: &str) {
    let inside = Path::new("..").join("pkgs").join(name).join(version);
    if let Ok(links) = std::fs::read_dir(home.bins()) {
        for link in links.flatten() {
            let path: PathBuf = link.path();
            if std::fs::read_link(&path).is_ok_and(|t| t.starts_with(&inside)) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    let dir = home.pkgs().join(name).join(version);
    if let Err(e) = std::fs::remove_dir_all(&dir) {
        eprintln!("warning: cannot delete {}: {e}", dir.display());
    }
}

/// Ask a yes/no question; an empty answer means yes, no answer at all (closed input) means no.
fn ask(question: &str, input: &mut impl BufRead) -> bool {
    eprint!("{question}");
    let mut line = String::new();
    match input.read_line(&mut line) {
        Ok(0) | Err(_) => {
            eprintln!();
            false
        }
        Ok(_) => matches!(line.trim().to_lowercase().as_str(), "" | "y" | "yes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::Entry;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn up_to_date_is_said_only_when_everything_was_checked() {
        let none = names(&[]);
        let some = names(&["jq"]);
        assert_eq!(
            status(&none, &none, &none).as_deref(),
            Some("everything is up to date")
        );
        assert_eq!(
            status(&names(&["jq 1 -> 2"]), &none, &some).as_deref(),
            Some("updated: jq 1 -> 2")
        );
        // Offline: nothing was checked, so nothing is claimed.
        assert_eq!(status(&none, &none, &some), None);
        assert_eq!(status(&none, &some, &none), None);
    }

    #[test]
    fn the_final_error_names_what_failed_and_what_to_check() {
        let none = names(&[]);
        assert_eq!(problem(&none, &none), None);
        assert_eq!(
            problem(&names(&["a"]), &none).as_deref(),
            Some("could not update a")
        );
        let offline = problem(&none, &names(&["a", "b"])).unwrap();
        assert!(offline.starts_with("could not check a, b; check the internet connection"));
        assert!(
            problem(&names(&["x"]), &names(&["a"]))
                .unwrap()
                .contains("; could not check a")
        );
    }

    #[test]
    fn answers() {
        assert!(ask("? ", &mut "\n".as_bytes()));
        assert!(ask("? ", &mut "Y\n".as_bytes()));
        assert!(ask("? ", &mut "yes\n".as_bytes()));
        assert!(!ask("? ", &mut "n\n".as_bytes()));
        assert!(!ask("? ", &mut "no\n".as_bytes()));
        assert!(
            !ask("? ", &mut "".as_bytes()),
            "closed input keeps old versions"
        );
    }

    fn home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        (dir, home)
    }

    fn entry(version: &str) -> Entry {
        Entry {
            version: version.into(),
            pinned: false,
            file: String::new(),
            bins: vec![],
            kind: None,
            path: None,
        }
    }

    #[test]
    fn finds_versions_other_than_the_installed_one() {
        let (_d, home) = home();
        for v in ["1.7.1", "1.8.2"] {
            std::fs::create_dir_all(home.pkgs().join("jq").join(v)).unwrap();
        }
        std::fs::create_dir_all(home.pkgs().join("just").join("1.59.0")).unwrap();
        let mut lock = Lock::default();
        lock.pkgs.insert("jq".into(), entry("1.8.2"));
        lock.pkgs.insert("just".into(), entry("1.59.0"));

        assert_eq!(
            stale_versions(&home, &lock).unwrap(),
            [("jq".to_string(), "1.7.1".to_string())]
        );
    }

    /// `jdk` installed before its definition had `[init]`, with an old `init.sh` or none.
    fn jdk_without_live(home: &Home) -> Lock {
        std::fs::write(
            home.defs().join("jdk.toml"),
            "name = \"jdk\"\nfrom = \"github\"\nrepo = \"a/b\"\nbins = [\"jdk\"]\n\
             [init]\nhome = \"in/Home\"\nenvs = { JAVA_HOME = \"{home}\" }\n[plat]\n",
        )
        .unwrap();
        std::fs::create_dir_all(home.pkgs().join("jdk").join("25").join("in/Home")).unwrap();
        let mut lock = Lock::default();
        lock.pkgs.insert("jdk".into(), entry("25"));
        lock.save(&home.lock()).unwrap();
        lock
    }

    #[test]
    fn init_sh_is_written_and_a_missing_live_link_made() {
        let (_d, home) = home();
        jdk_without_live(&home);
        assert!(!home.init().exists());

        refresh_init(&home).unwrap();

        let text = std::fs::read_to_string(home.init()).unwrap();
        assert!(
            text.contains("export JAVA_HOME=\"$boy_home/pkgs/jdk/home\""),
            "{text}"
        );
        assert_eq!(
            std::fs::read_link(home.pkgs().join("jdk").join("home")).unwrap(),
            Path::new("25/in/Home")
        );
        assert!(home.pkgs().join("jdk").join("home").is_dir());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
        // A second run changes nothing.
        refresh_init(&home).unwrap();
        assert_eq!(std::fs::read_to_string(home.init()).unwrap(), text);
    }

    #[test]
    fn a_link_that_cannot_be_made_does_not_keep_init_sh_from_the_others() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, home) = home();
        let mut lock = jdk_without_live(&home);
        // `abc` has a definition and a version, but its folder cannot be written to.
        std::fs::write(
            home.defs().join("abc.toml"),
            "name = \"abc\"\nfrom = \"github\"\nrepo = \"a/b\"\nbins = [\"abc\"]\n\
             [init]\neval = \"abc init {shell}\"\n[plat]\n",
        )
        .unwrap();
        let abc = home.pkgs().join("abc");
        std::fs::create_dir_all(abc.join("1")).unwrap();
        lock.pkgs.insert("abc".into(), entry("1"));
        lock.save(&home.lock()).unwrap();
        std::fs::set_permissions(&abc, std::fs::Permissions::from_mode(0o555)).unwrap();

        let result = refresh_init(&home);
        std::fs::set_permissions(&abc, std::fs::Permissions::from_mode(0o755)).unwrap();

        result.unwrap();
        let text = std::fs::read_to_string(home.init()).unwrap();
        assert!(text.contains("JAVA_HOME"), "{text}");
        assert!(text.contains("bins/abc\""), "{text}");
        assert!(std::fs::symlink_metadata(abc.join("home")).is_err());
    }

    /// The `live` link of 0.8.2 and older becomes `home`, and `init.sh` follows it.
    #[test]
    fn an_old_live_link_is_replaced_by_home() {
        let (_d, home) = home();
        jdk_without_live(&home);
        let pkg = home.pkgs().join("jdk");
        std::os::unix::fs::symlink("25/in/Home", pkg.join("live")).unwrap();
        // A program without `[init]` loses it too.
        std::fs::create_dir_all(home.pkgs().join("jq").join("1")).unwrap();
        std::os::unix::fs::symlink("1", home.pkgs().join("jq").join("live")).unwrap();
        let mut lock = Lock::load(&home.lock()).unwrap();
        lock.pkgs.insert("jq".into(), entry("1"));
        lock.save(&home.lock()).unwrap();
        std::fs::write(
            home.defs().join("jq.toml"),
            "name = \"jq\"\nfrom = \"github\"\nrepo = \"a/b\"\nbins = [\"jq\"]\n[plat]\n",
        )
        .unwrap();

        refresh_init(&home).unwrap();

        assert_eq!(
            std::fs::read_link(pkg.join("home")).unwrap(),
            Path::new("25/in/Home")
        );
        assert!(std::fs::symlink_metadata(pkg.join("live")).is_err());
        assert!(std::fs::symlink_metadata(home.pkgs().join("jq").join("live")).is_err());
        let text = std::fs::read_to_string(home.init()).unwrap();
        assert!(text.contains("pkgs/jdk/home"), "{text}");
    }

    #[test]
    fn a_version_without_the_live_folder_gets_a_warning_and_no_variable() {
        let (_d, home) = home();
        jdk_without_live(&home);
        std::fs::remove_dir_all(home.pkgs().join("jdk").join("25").join("in")).unwrap();

        refresh_init(&home).unwrap();

        assert!(std::fs::symlink_metadata(home.pkgs().join("jdk").join("home")).is_err());
        let text = std::fs::read_to_string(home.init()).unwrap();
        assert!(!text.contains("JAVA_HOME"), "{text}");
    }

    #[test]
    fn the_live_link_is_not_a_stale_version() {
        let (_d, home) = home();
        std::fs::create_dir_all(home.pkgs().join("jdk").join("25.0.2")).unwrap();
        std::os::unix::fs::symlink("25.0.2", home.pkgs().join("jdk").join("home")).unwrap();
        let mut lock = Lock::default();
        lock.pkgs.insert("jdk".into(), entry("25.0.2"));

        assert!(stale_versions(&home, &lock).unwrap().is_empty());
    }

    #[test]
    fn dropping_a_version_removes_only_its_links() {
        let (_d, home) = home();
        std::fs::create_dir_all(home.pkgs().join("rga").join("1.0")).unwrap();
        let link =
            |to: &str, name: &str| std::os::unix::fs::symlink(to, home.bins().join(name)).unwrap();
        link("../pkgs/rga/1.0/rga-old", "rga-old");
        link("../pkgs/rga/2.0/rga", "rga");
        link("../pkgs/rga/1.0.1/x", "x"); // a version whose name starts like 1.0

        drop_version(&home, "rga", "1.0");

        assert!(!home.pkgs().join("rga").join("1.0").exists());
        assert!(std::fs::symlink_metadata(home.bins().join("rga-old")).is_err());
        assert!(std::fs::symlink_metadata(home.bins().join("rga")).is_ok());
        assert!(std::fs::symlink_metadata(home.bins().join("x")).is_ok());
    }

    #[test]
    fn a_skipped_program_is_left_alone_and_not_counted_as_failed() {
        let (_d, home) = home();
        // A repository that does not exist: asking the network would fail.
        std::fs::write(
            home.defs().join("zed.toml"),
            "name = \"zed\"\nkind = \"app\"\nskip = true\nfrom = \"github\"\n\
             repo = \"nobody/zed\"\n[plat]\n",
        )
        .unwrap();
        let mut lock = Lock::default();
        let mut zed = entry("1.0");
        zed.kind = Some(Kind::App);
        zed.pinned = true;
        lock.pkgs.insert("zed".into(), zed);
        lock.save(&home.lock()).unwrap();

        let done = upgrade_all(&home, &lock, Some("zed"), Path::new("/nowhere"));

        assert_eq!(done.skipped, ["zed"]);
        assert!(done.updated.is_empty() && done.failed.is_empty() && done.unchecked.is_empty());
        assert!(Lock::load(&home.lock()).unwrap().pkgs["zed"].pinned);
    }

    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn pinned_stays_and_named_update_moves_and_unpins() {
        let (_d, home) = home();
        insert::insert(&home, "jq", Some("1.7.1")).unwrap();

        // No answer to the cleanup question: old versions are kept.
        update_with(&home, None, &mut "".as_bytes()).unwrap();
        let lock = Lock::load(&home.lock()).unwrap();
        assert_eq!(lock.pkgs["jq"].version, "1.7.1", "pinned is left alone");

        update_with(&home, Some("jq"), &mut "n\n".as_bytes()).unwrap();
        let lock = Lock::load(&home.lock()).unwrap();
        assert_ne!(lock.pkgs["jq"].version, "1.7.1");
        assert!(!lock.pkgs["jq"].pinned);
        assert!(
            home.pkgs().join("jq").join("1.7.1").exists(),
            "kept until answered yes"
        );
        assert_eq!(stale_versions(&home, &lock).unwrap().len(), 1);

        // The next run asks again; `y` clears the old version.
        update_with(&home, None, &mut "y\n".as_bytes()).unwrap();
        assert!(!home.pkgs().join("jq").join("1.7.1").exists());
    }
}
