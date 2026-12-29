//! The same command in another folder of `PATH`: after an insert boy says so, as the
//! terminal may go on running that one.

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::defs::Kind;
use crate::home::Home;
use crate::rels::Release;
use crate::talk::show;
use crate::text;

/// Say which commands of `release`, just put in place, are in another folder of `PATH`
/// too: a line for each folder.
pub fn say_others(home: &Home, release: &Release) {
    let Some(path) = std::env::var_os("PATH") else {
        return;
    };
    let commands: Vec<&str> = release.bins.iter().map(|(c, _)| c.as_str()).collect();
    let found = by_folder(others(&home.bins(), &commands, &path));
    if found.is_empty() {
        return;
    }
    if let Some(line) = runs_as(&release.name, release.kind, &commands, &found) {
        note!("{line}");
    }
    let (first, later): (Vec<Other>, Vec<Other>) = found.into_iter().partition(|o| o.first);
    if !later.is_empty() {
        note!("{}\n{}", said(&later), text::NEW_TERMINAL);
    }
    if !first.is_empty() {
        warn!(
            "{}\n{}\n{}",
            said(&first),
            text::PATH_FIRST,
            text::PATH_ORDER
        );
    }
}

/// A command that boy has in `bins/` and that is in another folder of `PATH` too.
#[derive(Debug, PartialEq)]
struct Other {
    command: String,
    dir: PathBuf,
    /// The folder comes before `bins/`, so its command is the one that runs.
    first: bool,
    /// How many more commands of the program are in the folder.
    more: usize,
}

/// One for each folder: its first command stands for the rest. A JDK has 12 commands, and
/// macOS has something in `/usr/bin` for each of them.
fn by_folder(found: Vec<Other>) -> Vec<Other> {
    let mut folders: Vec<Other> = Vec::new();
    for other in found {
        match folders.iter_mut().find(|folder| folder.dir == other.dir) {
            Some(folder) => folder.more += 1,
            None => folders.push(other),
        }
    }
    folders
}

/// How the commands in `found` belong to the program, when their names do not tell. An app
/// is opened by itself, so a command is something it has besides.
fn runs_as(name: &str, kind: Kind, commands: &[&str], found: &[Other]) -> Option<String> {
    let mut strange: Vec<&str> = Vec::new();
    for other in found {
        let command = other.command.as_str();
        if command != name && !strange.contains(&command) {
            strange.push(command);
        }
    }
    let how = if kind == Kind::App || commands.contains(&name) {
        "also has"
    } else {
        "runs as"
    };
    (!strange.is_empty()).then(|| format!("{name} {how} {}", strange.join(", ")))
}

/// A line for each folder.
fn said(others: &[Other]) -> String {
    let lines: Vec<String> = others
        .iter()
        .map(|other| {
            let more = match other.more {
                0 => String::new(),
                more => format!(" (+{more})"),
            };
            format!("another {} is in {}{more}", other.command, show(&other.dir))
        })
        .collect();
    lines.join("\n")
}

/// For each command the first other folder of `path` that has it. A link to the very file
/// boy runs is not another one. Nothing without `bins/` in `path`: then the shell has not
/// read `init.sh` yet, and which one runs is not known.
fn others(bins: &Path, commands: &[&str], path: &OsStr) -> Vec<Other> {
    let real = |path: &Path| path.canonicalize().ok();
    let dirs: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .collect();
    let ours = real(bins);
    let Some(at) = dirs
        .iter()
        .position(|dir| ours.is_some() && real(dir) == ours)
    else {
        return Vec::new();
    };
    let other = |command: &&str| {
        let own = real(&bins.join(command));
        let (i, dir) = dirs.iter().enumerate().find(|(_, dir)| {
            let file = dir.join(command);
            real(dir) != ours && runs(&file) && real(&file) != own
        })?;
        Some(Other {
            command: command.to_string(),
            dir: dir.clone(),
            first: i < at,
            more: 0,
        })
    };
    commands.iter().filter_map(other).collect()
}

/// Whether a shell would run `file`.
fn runs(file: &Path) -> bool {
    std::fs::metadata(file).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    /// Folders `bins`, `before` and `after`, with these files that can be run.
    fn folders(files: &[&str]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for dir in ["bins", "before", "after"] {
            std::fs::create_dir(root.path().join(dir)).unwrap();
        }
        for file in files {
            let file = root.path().join(file);
            std::fs::write(&file, "").unwrap();
            std::fs::set_permissions(&file, PermissionsExt::from_mode(0o755)).unwrap();
        }
        root
    }

    fn found(root: &Path, dirs: &[&str], commands: &[&str]) -> Vec<Other> {
        let path = std::env::join_paths(dirs.iter().map(|dir| root.join(dir))).unwrap();
        others(&root.join("bins"), commands, &path)
    }

    #[test]
    fn a_command_in_another_folder_is_found_with_who_comes_first() {
        let root = folders(&["bins/git", "bins/scalar", "after/git", "after/scalar"]);
        let root = root.path();
        let both = |first| {
            ["git", "scalar"].map(|command| Other {
                command: command.into(),
                dir: root.join("after"),
                first,
                more: 0,
            })
        };
        let commands = ["git", "scalar"];
        assert_eq!(
            found(root, &["before", "bins", "after"], &commands),
            both(false)
        );
        assert_eq!(found(root, &["after", "bins"], &commands), both(true));
        // The shell does not know `bins` yet.
        assert_eq!(found(root, &["after"], &commands), []);
    }

    #[test]
    fn what_a_shell_would_not_run_or_is_the_same_file_is_not_another_one() {
        let root = folders(&["bins/zed"]);
        let root = root.path();
        symlink(root.join("bins/zed"), root.join("before/zed")).unwrap();
        std::fs::write(root.join("after/zed"), "only text").unwrap();
        assert_eq!(found(root, &["before", "bins", "after"], &["zed"]), []);
        // The same folder twice, once through a link.
        symlink(root.join("bins"), root.join("again")).unwrap();
        assert_eq!(found(root, &["again", "bins"], &["zed"]), []);
    }

    #[test]
    fn a_folder_is_said_once_with_whose_command_it_is() {
        // Each command and the folder it is in too.
        let line = |name: &str, kind, commands: &[&str], found: &[(&str, &str)]| {
            let found = found.iter().map(|(command, dir)| Other {
                command: command.to_string(),
                dir: dir.into(),
                first: false,
                more: 0,
            });
            let found = by_folder(found.collect());
            let mut lines: Vec<String> = Vec::new();
            lines.extend(runs_as(name, kind, commands, &found));
            lines.push(said(&found));
            lines.join("\n")
        };
        let usr = "/usr/bin";
        let cli = Kind::Cli;
        assert_eq!(
            line("git", cli, &["git", "scalar"], &[("git", usr)]),
            "another git is in /usr/bin"
        );
        assert_eq!(
            line("ripgrep", cli, &["rg"], &[("rg", usr)]),
            "ripgrep runs as rg\nanother rg is in /usr/bin"
        );
        let jdk = ["java", "javac", "jar"];
        assert_eq!(
            line("jdk", cli, &jdk, &jdk.map(|command| (command, usr))),
            "jdk runs as java\nanother java is in /usr/bin (+2)"
        );
        let python = ["python3", "python", "pip3"];
        assert_eq!(
            line("python", cli, &python, &[("python3", usr), ("pip3", usr)]),
            "python also has python3\nanother python3 is in /usr/bin (+1)"
        );
        // Two folders, and an app.
        assert_eq!(
            line("jdk", cli, &jdk, &[("java", "/a"), ("javac", "/b")]),
            "jdk runs as java, javac\nanother java is in /a\nanother javac is in /b"
        );
        assert_eq!(
            line("vscode", Kind::App, &["code"], &[("code", usr)]),
            "vscode also has code\nanother code is in /usr/bin"
        );
    }
}
