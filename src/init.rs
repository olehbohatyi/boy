//! `<home>/init.sh`: the shell setup of the installed programs (PRD §6.4).
//!
//! boy writes it and the user's shell reads it with one `source` line. It is built
//! from `lock.toml` and the `[init]` tables of the local definitions, so removing a
//! program removes its setup.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::defs::{self, Def};
use crate::home::Home;
use crate::lock::Lock;
use crate::talk::show;
use crate::text;
use crate::undo::Undo;

/// Finds the boy folder from the file's own location, in zsh and in bash.
const HEAD: &str = r#"# written by boy: changes here are lost
if [ -n "${ZSH_VERSION-}" ]; then
  boy_shell=zsh
  eval 'boy_home=${${(%):-%x}:A:h}'
else
  boy_shell=bash
  boy_home=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
fi

case ":$PATH:" in
  *":$boy_home/bins:"*) ;;
  *) export PATH="$boy_home/bins:$PATH" ;;
esac
"#;

const TAIL: &str = "\nunset boy_shell boy_home\n";

/// The text of `init.sh` for the programs in `lock`.
pub fn render(home: &Home, lock: &Lock) -> Result<String> {
    let mut dirs: Vec<String> = Vec::new();
    let mut envs = String::new();
    let mut evals = String::new();
    for (name, entry) in &lock.pkgs {
        if entry.app().is_some() {
            continue;
        }
        // Gone from the registry or unreadable: nothing to say about it.
        let Some(def) = Def::find_or_warn(&home.defs(), name, "its shell setup is left out") else {
            continue;
        };
        let Some(init) = &def.init else {
            continue;
        };
        for path in &init.path {
            // Two programs may share a folder, such as `~/.local/bin`.
            if !dirs.contains(path) {
                dirs.push(path.clone());
            }
        }
        if !init.envs.is_empty() {
            let at = home.pkgs().join(name).join(defs::HOME);
            if std::fs::symlink_metadata(at).is_err() {
                // The definition got `[init]` after this version was inserted.
                warn!("{name} has no home link: no variables\nboy r {name}\nboy i {name}");
            } else {
                let link = format!("$boy_home/pkgs/{name}/{}", defs::HOME);
                for (var, value) in &init.envs {
                    envs.push_str(&format!(
                        "export {var}=\"{}\"\n",
                        value.replace("{home}", &link)
                    ));
                }
            }
        }
        if let Some(eval) = &init.eval {
            evals.push_str(&eval_line(eval));
        }
    }
    let mut text = String::from(HEAD);
    for dir in &dirs {
        text.push_str(&path_lines(dir));
    }
    if !envs.is_empty() || !evals.is_empty() {
        text.push('\n');
    }
    text.push_str(&envs);
    text.push_str(&evals);
    text.push_str(TAIL);
    Ok(text)
}

/// One `path` of a definition, for the end of `PATH`: a command there never hides one of
/// boy or of the system. `parse` has checked that it is `~/` and plain names.
fn path_lines(path: &str) -> String {
    let dir = path.replacen('~', "$HOME", 1);
    format!("case \":$PATH:\" in\n  *\":{dir}:\"*) ;;\n  *) export PATH=\"$PATH:{dir}\" ;;\nesac\n")
}

/// One `eval` of a definition. `parse` has checked that the command is the program's own
/// and that the words are plain, so nothing here needs more than the `{shell}` swap.
fn eval_line(eval: &str) -> String {
    let mut words = eval.split(' ').filter(|w| !w.is_empty());
    let command = words.next().unwrap_or_default();
    let mut line = format!("eval \"$(\"$boy_home/bins/{command}\"");
    for word in words {
        line.push(' ');
        line.push_str(&word.replace("{shell}", "\"$boy_shell\""));
    }
    line.push_str(")\"\n");
    line
}

/// A new `init.sh`, written next to the other work in `temp/` but not in place yet.
/// Dropped without `commit`, it leaves nothing behind.
pub struct Pending {
    staged: PathBuf,
    file: PathBuf,
    text: String,
    /// What `init.sh` held before, `None` when it did not exist.
    old: Option<Vec<u8>>,
}

/// Build `init.sh` for `lock` and write it to `temp/init.sh.new`.
pub fn prepare(home: &Home, lock: &Lock) -> Result<Pending> {
    let text = render(home, lock)?;
    let file = home.init();
    let old = match std::fs::read(&file) {
        Ok(old) => Some(old),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", show(&file))),
    };
    let staged = home.temp().join("init.sh.new");
    std::fs::write(&staged, &text).with_context(|| format!("cannot write {}", show(&staged)))?;
    Ok(Pending {
        staged,
        file,
        text,
        old,
    })
}

impl Pending {
    /// Move it onto `init.sh` in one rename.
    pub fn commit(&self) -> Result<()> {
        let mut undo = Undo::default();
        self.commit_with(&mut undo)?;
        undo.keep();
        Ok(())
    }

    /// `commit` as one of several steps: `undo` puts back what `init.sh` held before.
    pub fn commit_with(&self, undo: &mut Undo) -> Result<()> {
        if self.old.as_deref() == Some(self.text.as_bytes()) {
            return Ok(());
        }
        std::fs::rename(&self.staged, &self.file)
            .with_context(|| format!("cannot write {}", show(&self.file)))?;
        let (file, old) = (self.file.clone(), self.old.clone());
        undo.add(move || match old {
            Some(old) => {
                let tmp = file.with_extension("sh.boy-tmp");
                if std::fs::write(&tmp, old).is_ok() {
                    let _ = std::fs::rename(&tmp, &file);
                }
            }
            None => {
                let _ = std::fs::remove_file(&file);
            }
        });
        Ok(())
    }

    /// Said once `init.sh` exists for the first time: boy never edits the shell's own files.
    pub fn announce(&self, home: &Home) {
        if self.old.is_none() {
            done!(
                "create {}\n{}\nsource \"{}\"",
                show(&self.file),
                text::SHELL_NEEDS,
                shown(&home.init())
            );
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.staged);
    }
}

/// The path as the user would type it in a startup file: `$HOME/...` inside the home folder.
fn shown(path: &Path) -> String {
    std::env::var_os("HOME")
        .and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf))
        .map_or_else(
            || path.display().to_string(),
            |rest| format!("$HOME/{}", rest.display()),
        )
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;
    use crate::lock::{Entry, Place};

    fn entry(version: &str) -> Entry {
        Entry {
            version: version.into(),
            keep: crate::lock::Keep::No,
            file: String::new(),
            bins: Vec::new(),
            place: Place::Pkgs,
        }
    }

    /// A home with these definitions installed.
    fn home_with(defs: &[(&str, &str)]) -> (tempfile::TempDir, Home, Lock) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path().join("boy home"));
        home.ensure().unwrap();
        let mut lock = Lock::default();
        for (name, init) in defs {
            std::fs::write(
                home.defs().join(format!("{name}.toml")),
                format!(
                    "[main]\nname = \"{name}\"\ninfo = \"x\"\nrepo = \"a/b\"\nbins = [\"{name}\"]\n\
                     {init}\n[plat]\n"
                ),
            )
            .unwrap();
            let version = home.pkgs().join(name).join("1.0");
            std::fs::create_dir_all(version.join("Home")).unwrap();
            std::os::unix::fs::symlink("1.0/Home", home.pkgs().join(name).join("home")).unwrap();
            lock.pkgs.insert((*name).into(), entry("1.0"));
        }
        (dir, home, lock)
    }

    /// Run `init.sh` in `shell` and print what it sets.
    fn run(shell: &str, file: &Path) -> String {
        let script = format!(
            "source '{}'; echo \"JAVA_HOME=$JAVA_HOME\"; echo \"SHELL_ARG=$FAKE\"; \
             echo \"LEFT=${{boy_shell-unset}}${{boy_home-unset}}\"; echo \"PATH=$PATH\"",
            file.display()
        );
        let out = Command::new(shell)
            .args(if shell.ends_with("zsh") {
                vec!["-f", "-c", &script]
            } else {
                vec!["--norc", "--noprofile", "-c", &script]
            })
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(out.status.success(), "{shell}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    const SETUP: &str = "[init]\nenvs = { JAVA_HOME = \"{home}\" }\neval = \"jdk init {shell}\"";

    #[test]
    fn a_home_without_setup_only_gets_the_path() {
        let (_dir, home, lock) = home_with(&[("jq", "")]);
        let text = render(&home, &lock).unwrap();
        assert!(text.contains("export PATH="), "{text}");
        assert!(!text.contains("export JAVA"), "{text}");
        assert!(!text.contains("eval \"$("), "{text}");
        assert!(text.ends_with("unset boy_shell boy_home\n"), "{text}");
    }

    #[test]
    fn variables_come_before_eval_lines_each_in_name_order() {
        let (_dir, home, lock) = home_with(&[
            ("zoxide", "[init]\neval = \"zoxide init {shell}\""),
            ("jdk", SETUP),
            (
                "starship",
                "[init]\neval = \"starship init {shell} --print-full-init\"",
            ),
        ]);
        let text = render(&home, &lock).unwrap();
        let at = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("{needle}\n{text}"))
        };
        assert!(at("export PATH") < at("export JAVA_HOME"));
        assert!(at("export JAVA_HOME=\"$boy_home/pkgs/jdk/home\"") < at("bins/jdk\""));
        assert!(at("bins/jdk\"") < at("bins/starship\""));
        assert!(at("bins/starship\"") < at("bins/zoxide\""));
        assert!(text.contains(
            "eval \"$(\"$boy_home/bins/starship\" init \"$boy_shell\" --print-full-init)\"\n"
        ));
    }

    #[test]
    fn an_app_a_program_gone_from_the_registry_and_a_missing_link_add_nothing() {
        let (_dir, home, mut lock) = home_with(&[("jdk", SETUP)]);
        let mut zed = entry("1.0");
        zed.place = Place::App("/Applications/Zed.app".into());
        lock.pkgs.insert("zed".into(), zed);
        lock.pkgs.insert("old".into(), entry("1.0"));
        let with = render(&home, &lock).unwrap();
        assert_eq!(with.matches("export JAVA_HOME").count(), 1);

        std::fs::remove_file(home.pkgs().join("jdk").join("home")).unwrap();
        let without = render(&home, &lock).unwrap();
        assert!(!without.contains("JAVA_HOME"), "{without}");
        // The command still runs from `bins/`, so its line stays.
        assert!(without.contains("bins/jdk\""), "{without}");
    }

    #[test]
    fn the_file_works_in_zsh_and_bash_and_after_the_home_moved() {
        let (dir, home, lock) = home_with(&[("jdk", SETUP)]);
        // `jdk init <shell>` prints what the shell then runs.
        let bin = home.pkgs().join("jdk").join("1.0").join("jdk");
        std::fs::write(&bin, "#!/bin/sh\necho \"FAKE=$2\"\n").unwrap();
        std::os::unix::fs::symlink("../pkgs/jdk/1.0/jdk", home.bins().join("jdk")).unwrap();
        std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let pending = prepare(&home, &lock).unwrap();
        pending.commit().unwrap();

        let moved = dir.path().canonicalize().unwrap().join("moved");
        for (shell, expect) in [("/bin/zsh", "zsh"), ("/bin/bash", "bash")] {
            let out = run(shell, &home.init());
            let root = home.init().parent().unwrap().to_path_buf();
            let root = root.canonicalize().unwrap();
            assert!(
                out.contains(&format!("JAVA_HOME={}/pkgs/jdk/home", root.display())),
                "{shell}: {out}"
            );
            assert!(
                out.contains(&format!("SHELL_ARG={expect}")),
                "{shell}: {out}"
            );
            assert!(
                out.contains(&format!("PATH={}/bins:", root.display())),
                "{shell}: {out}"
            );
            // The file leaves nothing of its own in the shell.
            assert!(out.contains("LEFT=unsetunset"), "{shell}: {out}");

            std::fs::rename(&root, &moved).unwrap();
            let out = run(shell, &moved.join("init.sh"));
            assert!(
                out.contains(&format!("JAVA_HOME={}/pkgs/jdk/home", moved.display())),
                "{shell} moved: {out}"
            );
            std::fs::rename(&moved, &root).unwrap();
        }
    }

    #[test]
    fn sourcing_twice_adds_the_path_once() {
        let (_dir, home, lock) = home_with(&[("jq", "")]);
        prepare(&home, &lock).unwrap().commit().unwrap();
        let script = format!(
            "source '{0}'; source '{0}'; echo \"$PATH\"",
            home.init().display()
        );
        let out = Command::new("/bin/bash")
            .args(["--norc", "--noprofile", "-c", &script])
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        let path = String::from_utf8(out.stdout).unwrap();
        assert_eq!(path.matches("/bins").count(), 1, "{path}");
    }

    #[test]
    fn folders_of_a_program_go_to_the_end_of_path_once_and_leave_with_it() {
        let shared = "[init]\npath = [\"~/.local/bin\"]";
        let (dir, home, mut lock) = home_with(&[
            (
                "cs",
                "[init]\npath = [\"~/Library/Application Support/Coursier/bin\"]",
            ),
            ("uv", shared),
            ("uw", shared),
        ]);
        // A folder needs no home link, unlike a variable.
        std::fs::remove_file(home.pkgs().join("cs").join("home")).unwrap();
        prepare(&home, &lock).unwrap().commit().unwrap();
        let user = dir.path().join("my user");
        for shell in ["/bin/zsh", "/bin/bash"] {
            let out = Command::new(shell)
                .args(if shell.ends_with("zsh") {
                    vec!["-f", "-c"]
                } else {
                    vec!["--norc", "--noprofile", "-c"]
                })
                .arg(format!(
                    "source '{0}'; source '{0}'; echo \"$PATH\"",
                    home.init().display()
                ))
                .env("HOME", &user)
                .env("PATH", "/usr/bin:/bin")
                .output()
                .unwrap();
            let path = String::from_utf8(out.stdout).unwrap();
            let user = user.display();
            assert!(
                path.trim_end().ends_with(&format!(
                    "/bins:/usr/bin:/bin:{user}/Library/Application Support/Coursier/bin:{user}/.local/bin"
                )),
                "{shell}: {path}"
            );
        }

        lock.pkgs.remove("cs");
        let text = render(&home, &lock).unwrap();
        assert!(!text.contains("Coursier"), "{text}");
        assert!(text.contains("$HOME/.local/bin"), "{text}");
    }

    #[test]
    fn commit_replaces_the_file_in_one_step_and_undo_puts_it_back() {
        let (_dir, home, lock) = home_with(&[("jdk", SETUP)]);
        std::fs::write(home.init(), "old").unwrap();

        let pending = prepare(&home, &lock).unwrap();
        assert!(home.temp().join("init.sh.new").exists());
        assert_eq!(std::fs::read_to_string(home.init()).unwrap(), "old");
        let mut undo = Undo::default();
        pending.commit_with(&mut undo).unwrap();
        assert!(
            std::fs::read_to_string(home.init())
                .unwrap()
                .contains("JAVA_HOME")
        );
        assert!(!home.temp().join("init.sh.new").exists());

        drop(undo);
        assert_eq!(std::fs::read_to_string(home.init()).unwrap(), "old");
        drop(pending);
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    #[test]
    fn a_pending_file_that_is_not_committed_leaves_nothing() {
        let (_dir, home, lock) = home_with(&[("jq", "")]);
        drop(prepare(&home, &lock).unwrap());
        assert!(!home.init().exists());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    #[test]
    fn the_first_file_is_announced_with_the_source_line() {
        let (_dir, home, lock) = home_with(&[("jq", "")]);
        let first = prepare(&home, &lock).unwrap();
        assert!(first.old.is_none());
        first.commit().unwrap();
        // The second time there is nothing to say, and nothing to write.
        let second = prepare(&home, &lock).unwrap();
        assert!(second.old.is_some());
        second.commit().unwrap();
        assert_eq!(shown(Path::new("/x/y/init.sh")), "/x/y/init.sh");
    }
}
