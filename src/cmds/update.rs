//! `boy u [name]`: refresh the registry, upgrade packages, clear old versions.

use std::collections::BTreeSet;
use std::io::BufRead;
use std::path::Path;

use anyhow::{Result, bail};

use crate::apps;
use crate::cmds::{for_each, insert};
use crate::defs::Def;
use crate::from::Source;
use crate::home::Home;
use crate::http;
use crate::init;
use crate::lock::{Entry, Lock};
use crate::rels::Release;
use crate::stop;
use crate::sync;
use crate::talk::{self, show, told};
use crate::text;

/// Update each of `names`, or every program that is not kept when there are none.
pub fn update(home: &Home, names: &[&str]) -> Result<()> {
    update_with(home, names, &mut std::io::stdin().lock())
}

/// `update` with the answer to the cleanup question read from `input`.
fn update_with(home: &Home, names: &[&str], input: &mut impl BufRead) -> Result<()> {
    home.ensure()?;
    let lock = Lock::load(&home.lock())?;
    let mut missing: Vec<String> = Vec::new();
    // Without a program to update there is nothing to ask the network about.
    let none_there = !names.is_empty() && names.iter().all(|n| !lock.pkgs.contains_key(*n));
    let looked = for_each(names, text::SOME_FAILED, |name| {
        if !lock.pkgs.contains_key(name) {
            missing.push(name.to_string());
            bail!("{name} is not inserted\n{}", text::SEE_LISTED);
        }
        Ok(())
    });
    if none_there {
        return looked;
    }

    // 1. Refresh the registry. Offline, the local copy still lets boy check versions.
    eprintln!("{}", text::LOOKING);
    if let Err(e) = sync::refresh(home) {
        stop::check()?;
        match http::unreachable_host(&e) {
            // What to check comes at the end, with what could not be updated.
            Some(host) => warn!("cannot reach {host}\n{}", text::LAST_COPY),
            None => warn!("{}\n{}", told(&e), text::LAST_COPY),
        }
    }

    // 2. Upgrade.
    let mut done = upgrade_all(home, &lock, names, Path::new(apps::FOLDER));
    done.failed.extend(missing);
    if done.is_fresh() {
        println!("{}", text::FRESH);
    }
    stop::check()?;

    // Whatever was updated, `init.sh` must match what is installed. This also makes
    // it after an update by a boy that did not write it yet.
    if let Err(e) = refresh_init(home) {
        warn!("cannot write {}: {}", show(&home.init()), told(&e));
    }

    // 3. Clear old versions, including ones kept by an earlier `n`.
    let stale = stale_versions(home, &Lock::load(&home.lock())?)?;
    if !stale.is_empty() {
        let list: Vec<String> = stale.iter().map(|(n, v)| format!("{n} {v}")).collect();
        eprintln!("\n{}", list.join(", "));
        if talk::ask(&format!("{} [Y/n] ", text::CLEAR_OLD), true, input) {
            for (name, version) in &stale {
                if home.drop_version(name, version) {
                    println!("remove {name} {version}");
                }
            }
        }
    }

    if let Some(problem) = done.problem() {
        bail!("{problem}");
    }
    Ok(())
}

/// Write `init.sh` from what is installed, after giving a program that got `[init]`
/// since it was inserted the `home` link its variables need.
fn refresh_init(home: &Home) -> Result<()> {
    let lock = Lock::load(&home.lock())?;
    for (name, entry) in &lock.pkgs {
        if entry.app().is_some() {
            continue;
        }
        // One program that cannot get its link must not keep `init.sh` from the others.
        if let Ok(Some(def)) = Def::find(&home.defs(), name)
            && let Err(e) = insert::ensure_home(home, &def, &entry.version)
        {
            warn!("cannot make the home link of {name}: {}", told(&e));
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
    /// The hosts that did not answer.
    down: BTreeSet<String>,
}

impl Upgrades {
    /// Nothing was newer. When some programs could not be checked, boy cannot tell.
    fn is_fresh(&self) -> bool {
        self.updated.is_empty() && self.failed.is_empty() && self.unchecked.is_empty()
    }

    /// The error that ends `boy u` when something could not be done.
    fn problem(&self) -> Option<String> {
        let mut lines = Vec::new();
        if !self.failed.is_empty() {
            lines.push(text::SOME_FAILED.to_string());
        }
        if !self.down.is_empty() {
            let down: Vec<&str> = self.down.iter().map(String::as_str).collect();
            lines.push(format!("cannot reach {}", down.join(", ")));
            lines.push(text::CHECK_NET.to_string());
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

/// `boy u` leaves kept packages (`keep = true`) alone; `boy u <name>` updates and
/// clears `keep`, so without `names` this is all but the kept ones. An app that updates itself is handled by `upgrade_app`. Each program is
/// said as soon as it is done.
fn upgrade_all(home: &Home, lock: &Lock, names: &[&str], folder: &Path) -> Upgrades {
    let mut done = Upgrades::default();
    for (name, entry) in &lock.pkgs {
        let wanted = if names.is_empty() {
            !entry.keep
        } else {
            names.contains(&name.as_str())
        };
        if !wanted {
            continue;
        }
        match upgrade(home, name, entry, folder) {
            // Not a failure of this program; what was updated before it stays.
            Err(_) if stop::asked() => {
                done.unchecked.push(name.clone());
                break;
            }
            Ok(changes) => {
                for change in changes {
                    println!("update {change}");
                    done.updated.push(change);
                }
            }
            // Which host is down is said once, at the end.
            Err(e) => match http::unreachable_host(&e) {
                Some(host) => {
                    note!("missed {name} {}", entry.version);
                    done.down.insert(host.to_string());
                    done.unchecked.push(name.clone());
                }
                None => {
                    note!("failed {name} {}\n{}", entry.version, told(&e));
                    done.failed.push(name.clone());
                }
            },
        }
    }
    done
}

/// Install the latest release next to the current one and switch to it.
/// Returns what changed, such as `jq 1.7.1 -> 1.8.2`; nothing when nothing did.
fn upgrade(home: &Home, name: &str, entry: &Entry, folder: &Path) -> Result<Vec<String>> {
    let def = Def::load(&home.defs(), name)?;
    insert::check_same_kind(name, entry, &def)?;
    // The same kind as the definition, checked above.
    if let Some(path) = entry.app() {
        return upgrade_app(home, &def, entry, path, folder);
    }
    let version = Source::of(&def).latest(&def)?;
    if version == entry.version {
        unpin(home, name, entry)?;
        return Ok(Vec::new());
    }
    insert::put(
        home,
        &Release::of(&def, &version)?,
        false,
        Some(entry),
        folder,
    )?;
    Ok(vec![format!("{name} {} -> {version}", entry.version)])
}

/// `boy u <name>` on a pinned package that is already the latest: just unpin.
fn unpin(home: &Home, name: &str, entry: &Entry) -> Result<()> {
    if entry.keep {
        let mut lock = Lock::load(&home.lock())?;
        if let Some(entry) = lock.pkgs.get_mut(name) {
            entry.keep = false;
            lock.save(&home.lock())?;
        }
    }
    Ok(())
}

/// An app may update itself, so boy goes by the version installed at `path`: it
/// corrects the record when the app updated itself, and replaces the app only when
/// the latest release is newer than what is installed (PRD section 6.5).
fn upgrade_app(
    home: &Home,
    def: &Def,
    entry: &Entry,
    path: &Path,
    folder: &Path,
) -> Result<Vec<String>> {
    let name = def.main.name.as_str();
    if std::fs::symlink_metadata(path).is_err() {
        bail!("{} is gone\n{}", show(path), text::INSERT_AGAIN);
    }
    let installed = apps::version_of(path, def.plst())?;
    let latest = Source::of(def).latest(def)?;
    let plan = plan_app(&entry.version, &installed, &latest)?;

    let mut entry = entry.clone();
    let mut said = Vec::new();
    if plan.correct {
        entry.version = installed.clone();
        entry.file = Release::of(def, &installed)?.file;
        let mut lock = Lock::load(&home.lock())?;
        lock.pkgs.insert(name.to_string(), entry.clone());
        lock.save(&home.lock())?;
        said.push(format!(
            "{name} {} -> {installed} (by itself)",
            plan.recorded
        ));
    }
    if plan.replace {
        insert::put(
            home,
            &Release::of(def, &latest)?,
            false,
            Some(&entry),
            folder,
        )?;
        said.push(format!("{name} {} -> {latest}", entry.version));
    } else {
        unpin(home, name, &entry)?;
    }
    Ok(said)
}

/// What `boy u` does with an app.
#[derive(Debug, PartialEq)]
struct AppPlan {
    /// The version in the lock, before any correction.
    recorded: String,
    /// The installed version is not the recorded one: record it.
    correct: bool,
    /// The latest release is newer than the installed version: replace the app.
    replace: bool,
}

/// Decide from the recorded, installed and latest versions. Versions that cannot be
/// compared change nothing: boy does not guess which is newer.
fn plan_app(recorded: &str, installed: &str, latest: &str) -> Result<AppPlan> {
    let Some(order) = crate::defs::compare_versions(latest, installed) else {
        bail!(
            "cannot compare the installed version {installed} with the release {latest} \
             (check `tags`)"
        );
    };
    Ok(AppPlan {
        recorded: recorded.to_string(),
        correct: installed != recorded,
        replace: order == std::cmp::Ordering::Greater,
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::fake::{self, Reply, Web};
    use crate::lock::{Entry, Place};

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn an_app_goes_by_the_installed_version() {
        let plan = |r, i, l| plan_app(r, i, l).unwrap();
        // Up to date.
        assert!(!plan("1.0", "1.0", "1.0").correct && !plan("1.0", "1.0", "1.0").replace);
        // Not opened for a while: boy updates it.
        let p = plan("1.0", "1.0", "1.2");
        assert!(!p.correct && p.replace);
        // It updated itself to the latest: only the record changes.
        let p = plan("1.0", "1.2", "1.2");
        assert!(p.correct && !p.replace);
        // It updated itself, but a newer release is out already.
        let p = plan("1.0", "1.1", "1.2");
        assert!(p.correct && p.replace);
        // Ahead of the release (a beta, or a release not on GitHub yet): left alone.
        let p = plan("1.0", "1.3", "1.2");
        assert!(p.correct && !p.replace);
        let err = plan_app("1.0", "1.1-beta", "1.2").unwrap_err().to_string();
        assert!(err.contains("cannot compare"), "{err}");
    }

    #[test]
    fn fresh_is_said_only_when_everything_was_checked() {
        assert!(Upgrades::default().is_fresh());
        for done in [
            Upgrades {
                updated: names(&["jq 1 -> 2"]),
                ..Default::default()
            },
            Upgrades {
                failed: names(&["jq"]),
                ..Default::default()
            },
            // Offline: nothing was checked, so nothing is claimed.
            Upgrades {
                unchecked: names(&["jq"]),
                ..Default::default()
            },
        ] {
            assert!(!done.is_fresh(), "{done:?}");
        }
    }

    #[test]
    fn the_final_error_says_what_to_check() {
        let mut done = Upgrades::default();
        assert_eq!(done.problem(), None);
        done.failed = names(&["a"]);
        assert_eq!(done.problem().as_deref(), Some("some updates failed"));
        done.down.insert("x.org".into());
        assert_eq!(
            done.problem().as_deref(),
            Some("some updates failed\ncannot reach x.org\ncheck your internet")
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
            keep: false,
            file: String::new(),
            bins: vec![],
            place: Place::Pkgs,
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
            "[main]\nname = \"jdk\"\ninfo = \"x\"\nrepo = \"a/b\"\nbins = [\"jdk\"]\n\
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
            "[main]\nname = \"abc\"\ninfo = \"x\"\nrepo = \"a/b\"\nbins = [\"abc\"]\n\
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
    fn a_gone_app_is_said_before_any_network() {
        let (dir, home) = home();
        // The repository does not exist, so asking the network would fail with
        // another error.
        std::fs::write(
            home.defs().join("zed.toml"),
            "[main]\nname = \"zed\"\nkind = \"app\"\ninfo = \"x\"\n\
             repo = \"nobody/zed\"\n[plat]\n",
        )
        .unwrap();
        let folder = dir.path().join("Applications");
        let mut lock = Lock::default();
        let mut zed = entry("1.0");
        zed.place = Place::App(folder.join("Zed.app"));
        lock.pkgs.insert("zed".into(), zed.clone());
        lock.save(&home.lock()).unwrap();

        let err = upgrade(&home, "zed", &zed, &folder)
            .unwrap_err()
            .to_string();
        assert!(err.ends_with("is gone\ninsert it once more"), "{err}");
        let done = upgrade_all(&home, &lock, &["zed"], &folder);
        assert_eq!(done.failed, ["zed"]);
        assert_eq!(Lock::load(&home.lock()).unwrap().pkgs["zed"], zed);
    }

    /// A home with version 1.0 of each program, inserted from `web`.
    fn home_with(web: &Web, names: &[&str]) -> (tempfile::TempDir, Home) {
        let (dir, home) = home();
        web.registry(names);
        for name in names {
            web.release(name, "1.0");
            insert::insert(&home, name, None).unwrap();
        }
        (dir, home)
    }

    fn version(home: &Home, name: &str) -> String {
        Lock::load(&home.lock()).unwrap().pkgs[name].version.clone()
    }

    /// What the command `name` holds: `<name> <version>`.
    fn command(home: &Home, name: &str) -> String {
        std::fs::read_to_string(home.bins().join(name)).unwrap()
    }

    #[test]
    fn one_program_that_fails_does_not_stop_the_others() {
        let web = Web::new();
        let (_d, home) = home_with(&web, &["one", "two", "three"]);
        for name in ["one", "two", "three"] {
            web.release(name, "2.0");
        }
        web.on(
            &fake::file_url("two", "2.0"),
            Reply::Data(b"other".to_vec()),
        );

        let err = update_with(&home, &[], &mut "n\n".as_bytes()).unwrap_err();

        assert_eq!(err.to_string(), "some updates failed");
        for (name, at) in [("one", "2.0"), ("two", "1.0"), ("three", "2.0")] {
            assert_eq!(version(&home, name), at);
            assert_eq!(command(&home, name), format!("{name} {at}"));
        }
        assert!(!home.pkgs().join("two").join("2.0").exists());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    #[test]
    fn only_the_named_programs_are_updated() {
        let web = Web::new();
        let (_d, home) = home_with(&web, &["one", "two", "three"]);
        for name in ["one", "two", "three"] {
            web.release(name, "2.0");
        }

        update_with(&home, &["one", "three"], &mut "n\n".as_bytes()).unwrap();
        let at = |name| version(&home, name);
        assert_eq!([at("one"), at("two"), at("three")], ["2.0", "1.0", "2.0"]);

        // One that is not there does not stop the other.
        let err = update_with(&home, &["nope", "two"], &mut "n\n".as_bytes()).unwrap_err();
        assert_eq!(err.to_string(), "some updates failed");
        assert_eq!(at("two"), "2.0");

        // With nothing to update the network is not asked.
        let asked = web.asked(sync::ARCHIVE);
        update_with(&home, &["nope", "none"], &mut "".as_bytes()).unwrap_err();
        let err = update_with(&home, &["nope"], &mut "".as_bytes()).unwrap_err();
        assert!(err.to_string().starts_with("nope is not inserted"), "{err}");
        assert_eq!(web.asked(sync::ARCHIVE), asked);
    }

    #[test]
    fn a_host_that_is_gone_leaves_its_program_and_is_said() {
        let web = Web::new();
        let (dir, home) = home_with(&web, &["away"]);
        web.release("away", "2.0");
        web.on(&fake::file_url("away", "2.0"), Reply::Gone);
        let before = fake::contents(dir.path());

        let err = update_with(&home, &[], &mut "".as_bytes()).unwrap_err();

        assert_eq!(
            err.to_string(),
            "cannot reach away.invalid\ncheck your internet"
        );
        assert_eq!(fake::contents(dir.path()), before);
    }

    #[test]
    fn without_the_registry_the_local_copy_is_used() {
        let web = Web::new();
        let (_d, home) = home_with(&web, &["tool"]);
        web.release("tool", "2.0");
        web.on(sync::ARCHIVE, Reply::Status(404));

        update_with(&home, &[], &mut "n\n".as_bytes()).unwrap();

        assert_eq!(command(&home, "tool"), "tool 2.0");
        assert!(home.defs().join("tool.toml").exists());
    }

    #[test]
    fn a_kept_version_stays_until_it_is_named_and_the_old_one_until_yes() {
        let web = Web::new();
        let (_d, home) = home_with(&web, &["tool"]);
        insert::insert(&home, "tool", Some("1.0")).unwrap();
        web.release("tool", "2.0");
        let old = home.pkgs().join("tool").join("1.0");

        update_with(&home, &[], &mut "".as_bytes()).unwrap();
        assert_eq!(version(&home, "tool"), "1.0");

        update_with(&home, &["tool"], &mut "n\n".as_bytes()).unwrap();
        let entry = Lock::load(&home.lock()).unwrap().pkgs["tool"].clone();
        assert_eq!((entry.version.as_str(), entry.keep), ("2.0", false));
        assert!(old.exists());

        update_with(&home, &[], &mut "y\n".as_bytes()).unwrap();
        assert!(!old.exists());
        assert_eq!(command(&home, "tool"), "tool 2.0");
    }

    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn pinned_stays_and_named_update_moves_and_unpins() {
        let (_d, home) = home();
        insert::insert(&home, "jq", Some("1.7.1")).unwrap();

        // No answer to the cleanup question: old versions are kept.
        update_with(&home, &[], &mut "".as_bytes()).unwrap();
        let lock = Lock::load(&home.lock()).unwrap();
        assert_eq!(
            lock.pkgs["jq"].version, "1.7.1",
            "a kept version is left alone"
        );

        update_with(&home, &["jq"], &mut "n\n".as_bytes()).unwrap();
        let lock = Lock::load(&home.lock()).unwrap();
        assert_ne!(lock.pkgs["jq"].version, "1.7.1");
        assert!(!lock.pkgs["jq"].keep);
        assert!(
            home.pkgs().join("jq").join("1.7.1").exists(),
            "kept until answered yes"
        );
        assert_eq!(stale_versions(&home, &lock).unwrap().len(), 1);

        // The next run asks again; `y` clears the old version.
        update_with(&home, &[], &mut "y\n".as_bytes()).unwrap();
        assert!(!home.pkgs().join("jq").join("1.7.1").exists());
    }
}
