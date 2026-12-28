//! The same command in another folder of `PATH`: after an insert boy says so, as the
//! terminal may go on running that one.

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::home::Home;
use crate::talk::show;
use crate::text;

/// Say which commands of `name`, just inserted, are in another folder of `PATH` too.
pub fn say_others(home: &Home, name: &str, bins: &[(String, PathBuf)]) {
    let Some(path) = std::env::var_os("PATH") else {
        return;
    };
    let commands: Vec<&str> = bins.iter().map(|(command, _)| command.as_str()).collect();
    let found = others(&home.bins(), &commands, &path);
    if found.is_empty() {
        return;
    }
    if let Some(line) = runs_as(name, &commands, &found) {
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
}

/// How the commands in `found` belong to the program, when their names do not tell.
fn runs_as(name: &str, commands: &[&str], found: &[Other]) -> Option<String> {
    let strange: Vec<&str> = found
        .iter()
        .map(|other| other.command.as_str())
        .filter(|command| *command != name)
        .collect();
    let how = if commands.contains(&name) {
        "also has"
    } else {
        "runs as"
    };
    (!strange.is_empty()).then(|| format!("{name} {how} {}", strange.join(", ")))
}

/// A line for each command.
fn said(others: &[Other]) -> String {
    let lines: Vec<String> = others
        .iter()
        .map(|other| format!("another {} is in {}", other.command, show(&other.dir)))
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
    fn it_is_said_with_the_folder_and_whose_command_it_is() {
        let other = |command: &str| Other {
            command: command.into(),
            dir: "/usr/bin".into(),
            first: false,
        };
        assert_eq!(
            said(&[other("git"), other("scalar")]),
            "another git is in /usr/bin\nanother scalar is in /usr/bin"
        );
        let line = |name, commands: &[&str], found: &[&str]| {
            let found: Vec<Other> = found.iter().map(|command| other(command)).collect();
            runs_as(name, commands, &found)
        };
        assert_eq!(line("git", &["git", "scalar"], &["git"]), None);
        assert_eq!(
            line("git", &["git", "scalar"], &["git", "scalar"]).unwrap(),
            "git also has scalar"
        );
        assert_eq!(
            line("ripgrep", &["rg"], &["rg"]).unwrap(),
            "ripgrep runs as rg"
        );
    }
}
