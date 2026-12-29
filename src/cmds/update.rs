//! `boy u [name]`: refresh the registry, upgrade packages, clear old versions.

use std::collections::BTreeSet;
use std::io::{BufRead, IsTerminal};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, bail};

use crate::apps;
use crate::cmds::{for_each, insert, say_failed};
use crate::crew::{Crew, News};
use crate::defs::{self, Def};
use crate::home::{Home, Load};
use crate::http;
use crate::init;
use crate::line;
use crate::lock::{Entry, Keep, Lock};
use crate::rels::Release;
use crate::scan::scan;
use crate::stop;
use crate::sync;
use crate::talk::{self, show, told};
use crate::text;

/// Update each of `names`, or every program that is not kept when there are none.
pub fn update(home: &Home, names: &[&str]) -> Result<()> {
    let tty = std::io::stdin().is_terminal();
    update_with(home, names, &mut std::io::stdin().lock(), tty)
}

/// `update` with the answers read from `input`. A kept program is asked about only on a
/// terminal, `tty`.
fn update_with(home: &Home, names: &[&str], input: &mut impl BufRead, tty: bool) -> Result<()> {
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
    let mut said = None;
    if let Err(e) = sync::refresh(home) {
        stop::check()?;
        match http::unreachable_host(&e) {
            // What to check comes at the end, with what could not be updated.
            Some(host) => {
                warn!("cannot reach {host}\n{}", text::LAST_COPY);
                said = Some(host.to_string());
            }
            None => warn!("{}\n{}", told(&e), text::LAST_COPY),
        }
    }

    // 2. Upgrade.
    let answers: Option<&mut dyn BufRead> = if tty { Some(input) } else { None };
    let mut done = upgrade_all(home, &lock, names, Path::new(apps::FOLDER), answers);
    stop::check()?;
    done.failed.extend(missing);
    if done.is_fresh() {
        println!("{}", text::FRESH);
    }

    // Whatever was updated, `init.sh` must match what is installed. This also makes
    // it after an update by a boy that did not write it yet.
    if let Err(e) = refresh_init(home) {
        warn!("cannot write {}: {}", show(&home.init()), told(&e));
    }

    // 3. Clear old versions, including ones kept by an earlier `n`.
    let lock = Lock::load(&home.lock())?;
    let stale = stale_versions(home, &lock)?;
    if !stale.is_empty() {
        eprintln!("\n{}\n{}", text::OLD_REMAIN, beside_new(&stale, &lock));
        if talk::ask(text::CLEAR_OLD, input) {
            for (name, version) in &stale {
                if home.drop_version(name, version) {
                    println!("remove {name} {version}");
                }
            }
        }
    }

    if let Some(problem) = done.problem(said.as_deref()) {
        bail!("{problem}");
    }
    Ok(())
}

/// Write `init.sh` from what is installed, after giving a program that got `[init]`
/// since it was inserted the `home` link its variables need.
fn refresh_init(home: &Home) -> Result<()> {
    let lock = Lock::load(&home.lock())?;
    for (name, entry) in &lock.pkgs {
        // One that could not be repaired has nothing to link to.
        if entry.app().is_some() || !home.pkgs().join(name).join(&entry.version).is_dir() {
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
    repaired: Vec<String>,
    /// Kept, and something was said about it.
    kept: Vec<String>,
    failed: Vec<String>,
    /// Not updated now, because the app is running.
    paused: Vec<String>,
    /// Not checked at all, because the network did not answer.
    unchecked: Vec<String>,
    /// The hosts that did not answer.
    down: BTreeSet<String>,
}

impl Upgrades {
    /// Say what changed, such as `jq 1.7.1 -> 1.8.2`, as soon as it did.
    fn update(&mut self, change: String) {
        done!("update {change}");
        self.updated.push(change);
    }

    /// Say that `name` is whole again, in the same `version`.
    fn repair(&mut self, name: &str, version: &str, keep: &Keep) {
        let change = format!("{name} {version}{}", keep.mark());
        done!("repair {change}");
        self.repaired.push(change);
    }

    /// `name`, an app that is running, stays at `version` until the user quits it. Nothing
    /// is wrong, so it does not count as failed.
    fn pause(&mut self, name: &str, version: &str, latest: &str) {
        let change = match version == latest {
            // A repair puts the same version back.
            true => format!("{name} {version}"),
            false => format!("{name} {version} -> {latest}"),
        };
        note!("paused {change}\n{}", text::QUIT_IT);
        self.paused.push(change);
    }

    /// `name`, of the recorded `version`, could not be updated. Which host is down is said
    /// once, at the end.
    fn fail(&mut self, name: &str, version: &str, error: &anyhow::Error) {
        match http::unreachable_host(error) {
            Some(host) => {
                note!("missed {name} {version}");
                self.down.insert(host.to_string());
                self.unchecked.push(name.to_string());
            }
            None => {
                say_failed(&format!("{name} {version}"), error);
                self.failed.push(name.to_string());
            }
        }
    }

    /// Nothing was newer or gone. When some programs could not be checked, boy cannot tell.
    fn is_fresh(&self) -> bool {
        [
            &self.updated,
            &self.repaired,
            &self.kept,
            &self.failed,
            &self.paused,
            &self.unchecked,
        ]
        .iter()
        .all(|names| names.is_empty())
    }

    /// The error that ends `boy u` when something could not be done. The host `said` was
    /// named above already.
    fn problem(&self, said: Option<&str>) -> Option<String> {
        let mut lines = Vec::new();
        if !self.failed.is_empty() {
            lines.push(text::SOME_FAILED.to_string());
        }
        if !self.down.is_empty() {
            let hosts = self.down.iter().map(String::as_str);
            let down: Vec<&str> = hosts.filter(|host| Some(*host) != said).collect();
            if !down.is_empty() {
                lines.push(format!("cannot reach {}", down.join(", ")));
            }
            lines.push(text::CHECK_NET.to_string());
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

/// `boy u` leaves kept programs alone: it only tells about a newer version of those that
/// have `tell`, and does not look at the others. `boy u <name>` asks before it updates a
/// kept one. A program that is not whole any more (`scan`) and does not get a newer version
/// is repaired in the version it has, a kept one too. Versions are looked for and files come down several at once (`Crew`); each
/// program is changed and said as soon as it is its turn. After Ctrl+C the rest is left.
fn upgrade_all(
    home: &Home,
    lock: &Lock,
    names: &[&str],
    folder: &Path,
    mut answers: Option<&mut dyn BufRead>,
) -> Upgrades {
    let mut done = Upgrades::default();
    let mut crew = Crew::new(home);
    let mut jobs = Vec::new();
    for (name, entry) in &lock.pkgs {
        let named = names.contains(&name.as_str());
        if !named && !names.is_empty() {
            continue;
        }
        let miss = !scan(home, name, entry);
        // Its newer versions are of no interest.
        let quiet = !named && entry.keep == Keep::Quiet;
        if quiet && !miss {
            continue;
        }
        let step = Job::new(home, name, entry, named, miss).and_then(|mut job| {
            let pin = match quiet {
                true if job.relink(home, &mut done)? => return Ok(()),
                true => Some(job.back()),
                false => None,
            };
            crew.find(jobs.len(), job.def.clone(), pin);
            jobs.push(job);
            Ok(())
        });
        if let Err(e) = step {
            done.fail(name, &entry.version, &e);
        }
    }
    while let Ok(Some((id, news))) = crew.next() {
        let job = &mut jobs[id];
        let step = match news {
            News::Found(found) => found.and_then(|release| {
                job.latest = Some(release.version.clone());
                if job.repair {
                    let keep = job.keep(home)?;
                    if insert::put_back(home, &release, keep.clone(), &job.entry, folder)? {
                        done.repair(&job.name, &release.version, &keep);
                        return Ok(());
                    }
                    insert::check(home, &release, Some(&job.entry), folder)?;
                    crew.load(id, release);
                    return Ok(());
                }
                let ask = match &mut answers {
                    _ if !job.named => Ask::No,
                    Some(input) => Ask::User(&mut **input),
                    None => Ask::Nobody,
                };
                if job.is_wanted(home, &release.version, ask, &mut done)? {
                    if insert::put_back(home, &release, Keep::No, &job.entry, folder)? {
                        job.say_update(&release, true, &mut done);
                        return Ok(());
                    }
                    insert::check(home, &release, Some(&job.entry), folder)?;
                    crew.load(id, release);
                } else if job.miss && !job.relink(home, &mut done)? {
                    let version = job.back();
                    crew.find(id, job.def.clone(), Some(version));
                }
                Ok(())
            }),
            News::Loaded(release, load) => {
                load.and_then(|load| job.put(home, &release, load, folder, &mut done))
            }
        };
        if let Err(e) = step {
            // Not a failure of this program; what was updated before it stays.
            if stop::asked() {
                break;
            }
            match &job.latest {
                Some(latest) if e.is::<apps::Running>() => {
                    done.pause(&job.name, job.version(), latest);
                }
                _ => done.fail(&job.name, &lock.pkgs[&job.name].version, &e),
            }
        }
    }
    done
}

/// What to do about a newer version of a kept program.
enum Ask<'a> {
    /// `boy u`: do not ask, only tell.
    No,
    /// `boy u <name>`: ask whether to update it.
    User(&'a mut dyn BufRead),
    /// `boy u <name>` without a terminal: it stays.
    Nobody,
}

/// An installed program on its way to the latest release.
struct Job {
    name: String,
    def: Arc<Def>,
    /// The record of the installed version, corrected for an app that updated itself.
    entry: Entry,
    /// For an app, the version that is really there.
    installed: Option<String>,
    /// The version to put in place, once it is found.
    latest: Option<String>,
    /// The user named it.
    named: bool,
    /// Something of it is gone.
    miss: bool,
    /// It gets the version it has once more, not a newer one.
    repair: bool,
}

impl Job {
    /// What can be checked without the latest release.
    fn new(home: &Home, name: &str, entry: &Entry, named: bool, miss: bool) -> Result<Self> {
        let def = Def::load(&home.defs(), name)?;
        insert::check_same_kind(name, entry, &def)?;
        let installed = match entry.app() {
            Some(_) => Some(insert::installed(&def, entry)?),
            None => None,
        };
        Ok(Self {
            name: name.to_string(),
            def: Arc::new(def),
            entry: entry.clone(),
            installed,
            latest: None,
            named,
            miss,
            repair: false,
        })
    }

    /// The version that is there, or was.
    fn version(&self) -> &str {
        self.installed.as_deref().unwrap_or(&self.entry.version)
    }

    /// From now on it is repaired; returns the version to look for.
    fn back(&mut self) -> String {
        self.repair = true;
        self.version().to_string()
    }

    /// Repair it without a download, if only links are gone.
    fn relink(&self, home: &Home, done: &mut Upgrades) -> Result<bool> {
        let keep = self.keep(home)?;
        let version = self.version();
        let whole = insert::relink(home, &self.def, &self.entry, version, keep.clone())?;
        if whole {
            done.repair(&self.name, version, &keep);
        }
        Ok(whole)
    }

    /// As it is in the lock now: `tell` may have changed it since.
    fn keep(&self, home: &Home) -> Result<Keep> {
        let lock = Lock::load(&home.lock())?;
        let entry = lock.pkgs.get(&self.name).unwrap_or(&self.entry);
        Ok(entry.keep.clone())
    }

    /// Whether to update to `latest`; about a kept program, say what there is. What
    /// changed goes to `done`.
    fn is_wanted(
        &mut self,
        home: &Home,
        latest: &str,
        ask: Ask,
        done: &mut Upgrades,
    ) -> Result<bool> {
        let newer = match self.installed.clone() {
            Some(installed) => self.is_newer_app(home, &installed, latest, done)?,
            None => is_newer(latest, &self.entry),
        };
        let (name, version) = (&self.name, &self.entry.version);
        if !self.entry.keep.is_on() {
            return Ok(newer);
        }
        let yes = match ask {
            Ask::No if newer => {
                tell(home, name, &self.entry, latest, done)?;
                return Ok(false);
            }
            Ask::No => return Ok(false),
            // It is repaired, and that is said.
            _ if !newer && self.miss => return Ok(false),
            _ if !newer => {
                done!("{name} {version}\n{}", text::KEPT);
                false
            }
            Ask::Nobody => {
                note!("{name} {version} -> {latest}\n{}", text::NOBODY);
                false
            }
            Ask::User(mut input) => {
                let yes = {
                    let _quiet = line::quiet();
                    eprintln!("{name} {version} -> {latest}");
                    talk::ask(text::UPDATE_KEPT, &mut input)
                };
                stop::check()?;
                if !yes {
                    done!("{}", text::KEPT);
                }
                yes
            }
        };
        if !yes {
            done.kept.push(name.clone());
        }
        Ok(yes)
    }

    /// Whether the app is older than `latest`. An app may update itself, so boy goes by
    /// the version `installed` and corrects the record when it is not the recorded one; a
    /// kept app stays kept (PRD section 6.5).
    fn is_newer_app(
        &mut self,
        home: &Home,
        installed: &str,
        latest: &str,
        done: &mut Upgrades,
    ) -> Result<bool> {
        let plan = plan_app(&self.entry.version, installed, latest)?;
        if plan.correct {
            self.entry.version = installed.to_string();
            self.entry.file = Release::of(&self.def, installed)?.file;
            record(home, &self.name, self.entry.clone())?;
            done.update(format!(
                "{} {} -> {installed} (by itself)",
                self.name, plan.recorded
            ));
        }
        Ok(plan.replace)
    }

    /// Install `release`, downloaded as `load`, next to the current version and switch to
    /// it, or in its place for a repair.
    fn put(
        &self,
        home: &Home,
        release: &Release,
        load: Load,
        folder: &Path,
        done: &mut Upgrades,
    ) -> Result<()> {
        let Load { part, checked } = load;
        if self.repair {
            let keep = self.keep(home)?;
            let old = Some(&self.entry);
            insert::put(home, release, keep.clone(), old, folder, part)?;
            done.repair(&self.name, &release.version, &keep);
            insert::say_check(release.kind, checked);
            return Ok(());
        }
        insert::put(home, release, Keep::No, Some(&self.entry), folder, part)?;
        self.say_update(release, checked, done);
        Ok(())
    }

    fn say_update(&self, release: &Release, checked: bool, done: &mut Upgrades) {
        done.update(format!(
            "{} {} -> {}",
            self.name, self.entry.version, release.version
        ));
        insert::say_check(release.kind, checked);
        if self.entry.keep.is_on() {
            done!("{}", text::AS_USUAL);
        }
    }
}

/// Tell once that `latest` is out, for a kept program with `tell`, and remember it.
fn tell(home: &Home, name: &str, entry: &Entry, latest: &str, done: &mut Upgrades) -> Result<()> {
    let told = Keep::Tell(Some(latest.to_string()));
    if entry.keep == told {
        return Ok(());
    }
    let mut entry = entry.clone();
    entry.keep = told;
    let news = format!("{name} {} ({latest} is out)", entry.version);
    record(home, name, entry)?;
    done!("retain {news}");
    done.kept.push(news);
    Ok(())
}

fn record(home: &Home, name: &str, entry: Entry) -> Result<()> {
    let mut lock = Lock::load(&home.lock())?;
    lock.pkgs.insert(name.to_string(), entry);
    lock.save(&home.lock())
}

/// Whether `latest` is another version than the installed one of a command-line program.
/// For a kept program, not one that is older: the user may have chosen a version ahead of
/// it. Versions that cannot be compared are only known to differ.
fn is_newer(latest: &str, entry: &Entry) -> bool {
    let ahead = || {
        defs::compare_versions(latest, &entry.version)
            .is_some_and(|order| order != std::cmp::Ordering::Greater)
    };
    latest != entry.version && !(entry.keep.is_on() && ahead())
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
    let Some(order) = defs::compare_versions(latest, installed) else {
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

/// A line for each old version, with the one that is installed beside it, in columns.
fn beside_new(stale: &[(String, String)], lock: &Lock) -> String {
    let names = stale.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    let versions = stale.iter().map(|(_, old)| old.len()).max().unwrap_or(0);
    let lines: Vec<String> = stale
        .iter()
        .map(|(name, old)| {
            let now = &lock.pkgs[name].version;
            format!("{name:names$} {old:versions$}  now {now}")
        })
        .collect();
    lines.join("\n")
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
                repaired: names(&["jq 1"]),
                ..Default::default()
            },
            Upgrades {
                failed: names(&["jq"]),
                ..Default::default()
            },
            Upgrades {
                paused: names(&["zed 1 -> 2"]),
                ..Default::default()
            },
            Upgrades {
                kept: names(&["jq"]),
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
        assert_eq!(done.problem(None), None);
        done.failed = names(&["a"]);
        let problem = |done: &Upgrades, said| done.problem(said).unwrap();
        assert_eq!(problem(&done, None), "some updates failed");
        done.down.insert("x.org".into());
        assert_eq!(
            problem(&done, None),
            "some updates failed\ncannot reach x.org\ncheck your internet"
        );
        // Said when the registry could not be fetched.
        done.failed.clear();
        assert_eq!(problem(&done, Some("x.org")), "check your internet");
        done.down.insert("y.org".into());
        assert_eq!(
            problem(&done, Some("x.org")),
            "cannot reach y.org\ncheck your internet"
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
            keep: Keep::No,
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
    fn an_old_version_is_named_beside_the_installed_one() {
        let (_d, home) = home();
        let mut lock = Lock::default();
        for (name, now, old) in [
            ("bat", "0.27.0", &["0.26.1"][..]),
            ("fd", "10.5.2", &["10.4.0", "9.0"]),
            ("jq", "1.8.2", &[]),
        ] {
            for version in old.iter().chain([&now]) {
                std::fs::create_dir_all(home.pkgs().join(name).join(version)).unwrap();
            }
            lock.pkgs.insert(name.into(), entry(now));
        }

        let stale = stale_versions(&home, &lock).unwrap();

        assert_eq!(
            beside_new(&stale, &lock),
            "bat 0.26.1  now 0.27.0\n\
             fd  10.4.0  now 10.5.2\n\
             fd  9.0     now 10.5.2"
        );
    }

    /// An app deleted by hand comes back too, in its version when nothing is newer.
    #[test]
    fn a_gone_app_is_looked_for_in_its_version() {
        let web = Web::new();
        let (dir, home) = home();
        let plat = defs::platform_key();
        let def = format!(
            "[main]\nname = \"zed\"\nkind = \"app\"\ninfo = \"x\"\nrepo = \"fake/zed\"\n\
             tags = \"{{version}}\"\nsite = \"https://zed.invalid/{{version}}/{{file}}\"\n\
             [plat]\n{plat} = {{ file = \"Zed.dmg\", path = \"Zed.app\" }}\n"
        );
        std::fs::write(home.defs().join("zed.toml"), def).unwrap();
        web.release("zed", "1.0");
        let file = "https://zed.invalid/1.0/Zed.dmg";
        web.on(file, Reply::Status(404));
        let folder = dir.path().join("Applications");
        let mut lock = Lock::default();
        let mut zed = entry("1.0");
        zed.place = Place::App(folder.join("Zed.app"));
        lock.pkgs.insert("zed".into(), zed.clone());
        lock.save(&home.lock()).unwrap();

        let done = upgrade_all(&home, &lock, &[], &folder, None);

        assert_eq!((done.failed, web.asked(file)), (names(&["zed"]), 1));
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

        let err = update_with(&home, &[], &mut "n\n".as_bytes(), true).unwrap_err();

        assert_eq!(err.to_string(), "some updates failed");
        for (name, at) in [("one", "2.0"), ("two", "1.0"), ("three", "2.0")] {
            assert_eq!(version(&home, name), at);
            assert_eq!(command(&home, name), format!("{name} {at}"));
        }
        assert!(!home.pkgs().join("two").join("2.0").exists());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    /// More programs than files at once, with a host that is gone among them.
    #[test]
    fn many_programs_are_updated_at_once() {
        let web = Web::new();
        let names = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "lost"];
        let (_d, home) = home_with(&web, &names);
        for name in names {
            web.release(name, "2.0");
        }
        web.on(&fake::file_url("lost", "2.0"), Reply::Gone);

        let done = run(&home, &[], None);

        assert_eq!((done.updated.len(), done.unchecked.len()), (9, 1));
        assert!(done.down.contains("lost.invalid"));
        for name in &names[..9] {
            assert_eq!(command(&home, name), format!("{name} 2.0"));
            assert_eq!(version(&home, name), "2.0");
        }
        assert_eq!(command(&home, "lost"), "lost 1.0");
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    #[test]
    fn only_the_named_programs_are_updated() {
        let web = Web::new();
        let (_d, home) = home_with(&web, &["one", "two", "three"]);
        for name in ["one", "two", "three"] {
            web.release(name, "2.0");
        }

        update_with(&home, &["one", "three"], &mut "n\n".as_bytes(), true).unwrap();
        let at = |name| version(&home, name);
        assert_eq!([at("one"), at("two"), at("three")], ["2.0", "1.0", "2.0"]);

        // One that is not there does not stop the other.
        let err = update_with(&home, &["nope", "two"], &mut "n\n".as_bytes(), true).unwrap_err();
        assert_eq!(err.to_string(), "some updates failed");
        assert_eq!(at("two"), "2.0");

        // With nothing to update the network is not asked.
        let asked = web.asked(sync::ARCHIVE);
        update_with(&home, &["nope", "none"], &mut "".as_bytes(), true).unwrap_err();
        let err = update_with(&home, &["nope"], &mut "".as_bytes(), true).unwrap_err();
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

        let err = update_with(&home, &[], &mut "".as_bytes(), true).unwrap_err();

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

        update_with(&home, &[], &mut "n\n".as_bytes(), true).unwrap();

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

        update_with(&home, &[], &mut "".as_bytes(), true).unwrap();
        assert_eq!(version(&home, "tool"), "1.0");

        update_with(&home, &["tool"], &mut "y\nn\n".as_bytes(), true).unwrap();
        let entry = Lock::load(&home.lock()).unwrap().pkgs["tool"].clone();
        assert_eq!((entry.version.as_str(), entry.keep), ("2.0", Keep::No));
        assert!(old.exists());

        // Enter changes nothing.
        update_with(&home, &[], &mut "\n".as_bytes(), true).unwrap();
        assert!(old.exists());

        update_with(&home, &[], &mut "y\n".as_bytes(), true).unwrap();
        assert!(!old.exists());
        assert_eq!(command(&home, "tool"), "tool 2.0");
    }

    #[test]
    fn an_old_version_comes_back_without_the_network_when_it_is_whole() {
        let web = Web::new();
        let (_d, home) = home_with(&web, &["tool"]);
        let asked = || {
            let urls = [fake::file_url("tool", "1.0"), fake::sums_url("tool", "1.0")];
            urls.map(|url| web.asked(&url))
        };
        let update_to = |version: &str, answers: &str| {
            web.release("tool", version);
            update_with(&home, &["tool"], &mut answers.as_bytes(), true).unwrap();
            assert_eq!(command(&home, "tool"), format!("tool {version}"));
        };
        let old = home.pkgs().join("tool").join("1.0");

        update_to("2.0", "n\n");
        insert::insert(&home, "tool", Some("1.0")).unwrap();

        assert_eq!(asked(), [1, 1], "only the first insert");
        assert_eq!(command(&home, "tool"), "tool 1.0");
        let entry = entry_of(&home, "tool");
        assert_eq!((entry.version.as_str(), entry.keep), ("1.0", Keep::Quiet));

        // And forward again: what a switch leaves behind stays too.
        std::os::unix::fs::symlink("../pkgs/tool/1.0/tool", home.bins().join("gone")).unwrap();
        insert::insert(&home, "tool", Some("2.0")).unwrap();
        assert_eq!(web.asked(&fake::file_url("tool", "2.0")), 1);
        assert_eq!(command(&home, "tool"), "tool 2.0");
        assert!(old.exists());
        // But no link to a command that only the old version has.
        assert!(std::fs::symlink_metadata(home.bins().join("gone")).is_err());

        // `boy u` takes the latest from the disk too.
        insert::insert(&home, "tool", Some("1.0")).unwrap();
        update_with(&home, &["tool"], &mut "y\nn\n".as_bytes(), true).unwrap();
        assert_eq!(web.asked(&fake::file_url("tool", "2.0")), 1);
        assert_eq!(command(&home, "tool"), "tool 2.0");
        assert_eq!(entry_of(&home, "tool").keep, Keep::No);

        // A folder without the command is not that version: it is downloaded.
        update_to("3.0", "n\n");
        std::fs::remove_dir_all(&old).unwrap();
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("note"), "").unwrap();
        insert::insert(&home, "tool", Some("1.0")).unwrap();

        assert_eq!(asked(), [2, 2]);
        assert_eq!(command(&home, "tool"), "tool 1.0");
        assert!(!old.join("note").exists());
    }

    const LATEST: &str = "https://github.com/fake/tool/releases/latest";

    fn keep(home: &Home, name: &str, keep: Keep) {
        let mut lock = Lock::load(&home.lock()).unwrap();
        lock.pkgs.get_mut(name).unwrap().keep = keep;
        lock.save(&home.lock()).unwrap();
    }

    fn entry_of(home: &Home, name: &str) -> Entry {
        Lock::load(&home.lock()).unwrap().pkgs[name].clone()
    }

    fn told_about(version: &str) -> Keep {
        Keep::Tell(Some(version.into()))
    }

    /// The upgrade step alone, with `answers` typed on a terminal or `None` without one.
    fn upgraded(home: &Home, names: &[&str], folder: &Path, answers: Option<&str>) -> Upgrades {
        let lock = Lock::load(&home.lock()).unwrap();
        let mut typed = answers.unwrap_or_default().as_bytes();
        let input: Option<&mut dyn BufRead> = answers.is_some().then_some(&mut typed as _);
        upgrade_all(home, &lock, names, folder, input)
    }

    /// `upgraded` for programs that are not apps.
    fn run(home: &Home, names: &[&str], answers: Option<&str>) -> Upgrades {
        upgraded(home, names, Path::new("/nowhere"), answers)
    }

    #[test]
    fn a_quiet_program_is_not_looked_up() {
        let web = Web::new();
        let (_d, home) = home_with(&web, &["tool"]);
        keep(&home, "tool", Keep::Quiet);
        web.release("tool", "2.0");
        let asked = web.asked(LATEST);

        let done = run(&home, &[], Some(""));

        assert!(done.is_fresh(), "{done:?}");
        assert_eq!(web.asked(LATEST), asked);
        assert_eq!(entry_of(&home, "tool").keep, Keep::Quiet);
    }

    /// Delete the files of `name`, as a user may do by hand.
    fn lose(home: &Home, name: &str) {
        std::fs::remove_dir_all(home.pkgs().join(name)).unwrap();
    }

    #[test]
    fn what_is_gone_is_repaired_and_a_newer_version_is_an_update() {
        let web = Web::new();
        let all = ["fresh", "gone", "link", "newer", "whole"];
        let (_d, home) = home_with(&web, &all);
        let files = |name| web.asked(&fake::file_url(name, "1.0"));
        web.release("newer", "2.0");
        lose(&home, "gone");
        lose(&home, "newer");
        std::fs::remove_file(home.bins().join("link")).unwrap();

        let done = run(&home, &[], None);

        assert_eq!(done.updated, ["newer 1.0 -> 2.0"]);
        let mut repaired = done.repaired;
        repaired.sort();
        assert_eq!(repaired, ["gone 1.0", "link 1.0"]);
        assert_eq!((files("gone"), files("link"), files("whole")), (2, 1, 1));
        for name in all {
            let at = if name == "newer" { "2.0" } else { "1.0" };
            assert_eq!(command(&home, name), format!("{name} {at}"));
            assert_eq!(version(&home, name), at);
        }
        assert!(run(&home, &[], None).is_fresh());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    /// Only the program that is named is looked at.
    #[test]
    fn another_program_that_is_gone_is_left_alone() {
        let web = Web::new();
        let (_d, home) = home_with(&web, &["one", "two"]);
        lose(&home, "one");
        lose(&home, "two");

        assert_eq!(run(&home, &["one"], None).repaired, ["one 1.0"]);
        assert!(!home.pkgs().join("two").exists());
    }

    #[test]
    fn a_kept_program_is_repaired_in_its_version_and_stays_kept() {
        let web = Web::new();
        let (_d, home) = home_with(&web, &["tool"]);
        web.release("tool", "2.0");
        for (before, names, answers, after) in [
            (Keep::Quiet, &[][..], None, Keep::Quiet),
            (Keep::Tell(None), &[], None, told_about("2.0")),
            // Not updated after a no.
            (Keep::Quiet, &["tool"], Some("n\n"), Keep::Quiet),
        ] {
            keep(&home, "tool", before.clone());
            lose(&home, "tool");
            let asked = web.asked(LATEST);

            let done = run(&home, names, answers);

            assert_eq!(done.repaired, ["tool 1.0 (keep)"]);
            assert_eq!(command(&home, "tool"), "tool 1.0");
            assert_eq!(entry_of(&home, "tool").keep, after);
            // Nobody wants to hear about a newer one.
            let quiet = before == Keep::Quiet && names.is_empty();
            assert_eq!(web.asked(LATEST) == asked, quiet);
        }
    }

    #[test]
    fn a_version_that_is_not_there_any_more_fails_and_stays_in_the_lock() {
        let web = Web::new();
        let (_d, home) = home_with(&web, &["other", "tool"]);
        keep(&home, "tool", Keep::Quiet);
        lose(&home, "tool");
        lose(&home, "other");
        web.on(
            "https://tool.invalid/1.0/tool-1.0.tar.gz",
            Reply::Status(404),
        );

        let done = run(&home, &[], None);

        assert_eq!(
            (done.failed, done.repaired),
            (names(&["tool"]), names(&["other 1.0"]))
        );
        assert_eq!(entry_of(&home, "tool").version, "1.0");
        assert!(!home.bins().join("tool").exists());
    }

    #[test]
    fn each_newer_version_is_told_once_and_nothing_is_updated() {
        let web = Web::new();
        let (_d, home) = home_with(&web, &["tool"]);
        keep(&home, "tool", Keep::Tell(None));
        // Nothing newer yet.
        assert!(run(&home, &[], None).is_fresh());
        assert_eq!(entry_of(&home, "tool").keep, Keep::Tell(None));

        for latest in ["2.0", "2.1"] {
            web.release("tool", latest);
            let done = run(&home, &[], None);
            assert_eq!(done.kept, [format!("tool 1.0 ({latest} is out)")]);
            assert!(!done.is_fresh());
            assert_eq!(entry_of(&home, "tool").keep, told_about(latest));

            assert!(run(&home, &[], None).is_fresh(), "told already");
        }
        assert_eq!(command(&home, "tool"), "tool 1.0");
        assert_eq!(web.asked(&fake::file_url("tool", "2.1")), 0);
    }

    #[test]
    fn a_named_kept_program_stays_without_a_yes() {
        let web = Web::new();
        let (dir, home) = home_with(&web, &["tool"]);
        web.release("tool", "2.0");
        for kept in [Keep::Quiet, Keep::Tell(None), told_about("2.0")] {
            keep(&home, "tool", kept);
            let before = fake::contents(dir.path());
            // No, Enter, closed input, and no terminal.
            for answers in [Some("n\n"), Some("\n"), Some(""), None] {
                let done = run(&home, &["tool"], answers);
                assert_eq!((done.kept.len(), done.updated.len()), (1, 0));
                assert!(done.problem(None).is_none());
                assert_eq!(fake::contents(dir.path()), before, "{answers:?}");
            }
        }

        // Input that is not a terminal is not an answer, whatever it says.
        update_with(&home, &["tool"], &mut "y\n".as_bytes(), false).unwrap();
        assert_eq!(entry_of(&home, "tool").keep, told_about("2.0"));
        assert_eq!(version(&home, "tool"), "1.0");
    }

    #[test]
    fn a_named_kept_program_with_a_yes_updates_and_is_no_longer_kept() {
        let web = Web::new();
        let (_d, home) = home_with(&web, &["one", "two"]);
        keep(&home, "one", Keep::Quiet);
        keep(&home, "two", told_about("2.0"));
        web.release("one", "2.0");
        web.release("two", "2.0");

        let mut done = run(&home, &["one", "two"], Some("y\nyes\n"));

        // The one whose file is here first comes first.
        done.updated.sort();
        assert_eq!(done.updated, ["one 1.0 -> 2.0", "two 1.0 -> 2.0"]);
        for name in ["one", "two"] {
            assert_eq!(entry_of(&home, name).keep, Keep::No);
            assert_eq!(command(&home, name), format!("{name} 2.0"));
        }
    }

    #[test]
    fn a_failed_update_of_a_kept_program_leaves_it_kept() {
        let web = Web::new();
        let (dir, home) = home_with(&web, &["tool"]);
        keep(&home, "tool", told_about("2.0"));
        web.release("tool", "2.0");
        web.on(
            &fake::file_url("tool", "2.0"),
            Reply::Data(b"other".to_vec()),
        );
        let before = fake::contents(dir.path());

        let done = run(&home, &["tool"], Some("y\n"));

        assert_eq!(done.failed, ["tool"]);
        assert_eq!(fake::contents(dir.path()), before);
    }

    /// The latest release is the kept version, or an older one: no question, still kept.
    #[test]
    fn a_kept_program_with_nothing_newer_stays_kept() {
        let web = Web::new();
        let (dir, home) = home_with(&web, &["tool"]);
        keep(&home, "tool", Keep::Tell(None));
        for latest in ["1.0", "1.0.0", "0.9"] {
            web.release("tool", latest);
            let before = fake::contents(dir.path());
            assert!(run(&home, &[], None).is_fresh(), "{latest}");
            let done = run(&home, &["tool"], Some("y\n"));
            assert_eq!((done.kept.len(), done.updated.len()), (1, 0), "{latest}");
            assert_eq!(fake::contents(dir.path()), before, "{latest}");
        }
    }

    /// Which one is newer is not known, only that the latest release is another one.
    #[test]
    fn a_version_that_cannot_be_compared_is_told_once_and_asked_about() {
        let web = Web::new();
        let (_d, home) = home_with(&web, &["tool"]);
        keep(&home, "tool", Keep::Tell(None));
        web.release("tool", "1.0-2");

        assert_eq!(run(&home, &[], None).kept, ["tool 1.0 (1.0-2 is out)"]);
        assert!(run(&home, &[], None).is_fresh());
        assert_eq!(run(&home, &["tool"], Some("n\n")).kept, ["tool"]);
        let done = run(&home, &["tool"], Some("y\n"));
        assert_eq!(done.updated, ["tool 1.0 -> 1.0-2"]);
    }

    #[test]
    fn without_the_network_a_kept_program_is_missed_and_nothing_counts_as_told() {
        let web = Web::new();
        let (dir, home) = home_with(&web, &["tool"]);
        let page = "https://keptaway.invalid/latest";
        let def = fake::definition("tool")
            .replace("repo = \"fake/tool\"\ntags = \"{version}\"\n", "")
            + &format!("[vers]\ntext = \"{page}\"\n");
        std::fs::write(home.defs().join("tool.toml"), def).unwrap();
        web.on(page, Reply::Gone);
        for (kept, names, missed) in [
            (Keep::Quiet, &[][..], 0),
            (Keep::Tell(None), &[], 1),
            (Keep::Quiet, &["tool"], 1),
        ] {
            keep(&home, "tool", kept);
            let before = fake::contents(dir.path());
            let done = run(&home, names, Some("y\n"));
            assert_eq!(done.unchecked.len(), missed);
            assert_eq!(done.is_fresh(), missed == 0);
            assert!(done.failed.is_empty() && done.kept.is_empty());
            assert_eq!(fake::contents(dir.path()), before);
        }
    }

    /// `Zed.app` of version `installed`, recorded as 1.0; the latest release is `latest`.
    fn kept_app(installed: &str, latest: &str, keep: Keep) -> (tempfile::TempDir, Home, Web) {
        let (dir, home) = home();
        let plat = defs::platform_key();
        std::fs::write(
            home.defs().join("zed.toml"),
            format!(
                "[main]\nname = \"zed\"\nkind = \"app\"\ninfo = \"x\"\nrepo = \"fake/zed\"\n\
                 tags = \"{{version}}\"\n\
                 [plat]\n{plat} = {{ file = \"Zed.dmg\", path = \"Zed.app\" }}\n"
            ),
        )
        .unwrap();
        let app = dir.path().join("Applications/Zed.app");
        apps::tests::app_with_version(&app, installed);
        let mut zed = entry("1.0");
        zed.keep = keep;
        zed.file = "Zed.dmg".into();
        zed.place = Place::App(app);
        let mut lock = Lock::default();
        lock.pkgs.insert("zed".into(), zed);
        lock.save(&home.lock()).unwrap();
        let web = Web::new();
        web.release("zed", latest);
        (dir, home, web)
    }

    /// A kept app that updated itself: what boy tells goes by the installed version.
    #[test]
    fn a_kept_app_that_updated_itself_is_recorded_and_stays_kept() {
        // Quiet: not looked at.
        let (dir, home, _web) = kept_app("1.1", "1.2", Keep::Quiet);
        let folder = dir.path().join("Applications");
        assert!(upgraded(&home, &[], &folder, None).is_fresh());
        assert_eq!(version(&home, "zed"), "1.0");

        // Named: the record is corrected, then the question.
        let done = upgraded(&home, &["zed"], &folder, Some("n\n"));
        assert_eq!(done.updated, ["zed 1.0 -> 1.1 (by itself)"]);
        assert_eq!(done.kept, ["zed"]);
        let zed = entry_of(&home, "zed");
        assert_eq!((zed.version.as_str(), zed.keep), ("1.1", Keep::Quiet));

        // Told: the record is corrected, and a release that is newer still is told once.
        let (dir, home, _web) = kept_app("1.1", "1.2", Keep::Tell(None));
        let folder = dir.path().join("Applications");
        let done = upgraded(&home, &[], &folder, None);
        assert_eq!(done.updated, ["zed 1.0 -> 1.1 (by itself)"]);
        assert_eq!(done.kept, ["zed 1.1 (1.2 is out)"]);
        let zed = entry_of(&home, "zed");
        assert_eq!((zed.version.as_str(), zed.keep), ("1.1", told_about("1.2")));
        assert!(upgraded(&home, &[], &folder, None).is_fresh());

        // It updated itself to the latest: nothing to tell.
        let (dir, home, _web) = kept_app("1.2", "1.2", Keep::Tell(None));
        let done = upgraded(&home, &[], &dir.path().join("Applications"), None);
        assert_eq!(done.updated, ["zed 1.0 -> 1.2 (by itself)"]);
        assert!(done.kept.is_empty());
        assert_eq!(entry_of(&home, "zed").keep, Keep::Tell(None));
    }

    #[test]
    fn a_kept_app_ahead_of_the_release_or_not_comparable_is_not_told_about() {
        let (dir, home, _web) = kept_app("1.0", "0.9", Keep::Tell(None));
        assert!(upgraded(&home, &[], &dir.path().join("Applications"), None).is_fresh());

        // As for any app: boy says so and changes nothing.
        let (dir, home, _web) = kept_app("1.0", "1.1-beta", Keep::Tell(None));
        let before = fake::contents(dir.path());
        let done = upgraded(&home, &[], &dir.path().join("Applications"), None);
        assert_eq!(done.failed, ["zed"]);
        assert_eq!(fake::contents(dir.path()), before);
    }

    /// The versions are compared first: a running app is of interest only when there is a
    /// newer release, and then it waits and is not a failure.
    #[test]
    fn a_running_app_is_paused_only_when_a_newer_release_is_out() {
        let (dir, home, _web) = kept_app("1.0", "1.2", Keep::No);
        let folder = dir.path().join("Applications");
        let _running = apps::tests::Running::in_app(&folder.join("Zed.app"));
        let before = fake::contents(dir.path());
        let done = upgraded(&home, &[], &folder, None);
        assert_eq!(done.paused, ["zed 1.0 -> 1.2"]);
        assert!(done.failed.is_empty() && !done.is_fresh());
        assert_eq!(done.problem(None), None);
        assert_eq!(fake::contents(dir.path()), before);

        // It updated itself: that is recorded, and the line goes by the installed version.
        let (dir, home, _web) = kept_app("1.1", "1.2", Keep::No);
        let folder = dir.path().join("Applications");
        let _running = apps::tests::Running::in_app(&folder.join("Zed.app"));
        let done = upgraded(&home, &[], &folder, None);
        assert_eq!(done.updated, ["zed 1.0 -> 1.1 (by itself)"]);
        assert_eq!(done.paused, ["zed 1.1 -> 1.2"]);

        // The latest already: nobody asks whether it is running.
        let (dir, home, _web) = kept_app("1.0", "1.0", Keep::No);
        let folder = dir.path().join("Applications");
        let _running = apps::tests::Running::in_app(&folder.join("Zed.app"));
        assert!(upgraded(&home, &[], &folder, None).is_fresh());
    }

    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn pinned_stays_and_named_update_moves_and_unpins() {
        let (_d, home) = home();
        insert::insert(&home, "jq", Some("1.7.1")).unwrap();

        // No answer to the cleanup question: old versions are kept.
        update_with(&home, &[], &mut "".as_bytes(), true).unwrap();
        let lock = Lock::load(&home.lock()).unwrap();
        assert_eq!(
            lock.pkgs["jq"].version, "1.7.1",
            "a kept version is left alone"
        );

        update_with(&home, &["jq"], &mut "y\nn\n".as_bytes(), true).unwrap();
        let lock = Lock::load(&home.lock()).unwrap();
        assert_ne!(lock.pkgs["jq"].version, "1.7.1");
        assert_eq!(lock.pkgs["jq"].keep, Keep::No);
        assert!(
            home.pkgs().join("jq").join("1.7.1").exists(),
            "kept until answered yes"
        );
        assert_eq!(stale_versions(&home, &lock).unwrap().len(), 1);

        // The next run asks again; `y` clears the old version.
        update_with(&home, &[], &mut "y\n".as_bytes(), true).unwrap();
        assert!(!home.pkgs().join("jq").join("1.7.1").exists());
    }
}
