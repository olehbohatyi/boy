//! Traces a program leaves under the user's home (`[data]`, PRD section 6.6).
//!
//! boy answers for the whole program, so `boy r` offers to take these away too. They
//! are the user's own settings, so nothing here is deleted for good or without a yes:
//! each trace is moved to the Trash.

use std::io::BufRead;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

/// The `[data]` table.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Data {
    /// Folders or single files, each starting with `~/`.
    pub dirs: Vec<String>,
}

impl Data {
    pub fn check(&self) -> Result<()> {
        if self.dirs.is_empty() {
            bail!("`dirs` is empty (check `dirs`)");
        }
        self.dirs.iter().try_for_each(|path| check_path(path))?;
        // Moving a folder takes what is inside it along, so a path that is listed twice or
        // lies inside another listed path says the same thing twice.
        for (i, a) in self.dirs.iter().enumerate() {
            for b in &self.dirs[i + 1..] {
                if a == b || b.starts_with(&format!("{a}/")) || a.starts_with(&format!("{b}/")) {
                    bail!("`{a}` and `{b}` overlap: list the outer one only (check `dirs`)");
                }
            }
        }
        Ok(())
    }
}

/// A path of a definition is text that ends up in a deletion, so it is very plain:
/// `~/` and then at least two names, none of them `.`, `..` or empty, and no pattern or
/// variable characters.
fn check_path(path: &str) -> Result<()> {
    let Some(rest) = path.strip_prefix("~/") else {
        bail!("`{path}` must start with `~/` (check `dirs`)");
    };
    let parts: Vec<&str> = rest.split('/').collect();
    let names = parts
        .iter()
        .all(|p| !p.is_empty() && *p != "." && *p != "..");
    let plain = !rest.contains(|c: char| c.is_control() || "*?[]{}$`\\".contains(c));
    if !names || !plain {
        bail!("`{path}` must be plain names with no `.`, `..`, pattern or variable (check `dirs`)");
    }
    if parts.len() < 2 {
        bail!("`{path}` is too shallow: it needs at least two names below `~/` (check `dirs`)");
    }
    Ok(())
}

/// A trace that exists and may be moved.
struct Trace {
    shown: String,
    path: PathBuf,
    size: u64,
}

/// The traces of `dirs` that exist under `user`. A trace that must not be touched is said
/// and left out: one that reaches outside `user` through a link in its parent folders, or
/// one that holds or is held by the boy home `root`.
fn found(user: &Path, root: &Path, dirs: &[String]) -> Vec<Trace> {
    let (Ok(user_real), root_real) = (user.canonicalize(), root.canonicalize().ok()) else {
        return Vec::new();
    };
    let mut traces = Vec::new();
    for shown in dirs {
        let Some(rest) = shown.strip_prefix("~/") else {
            continue;
        };
        let path = user.join(rest);
        // The trace itself may be a link and is then moved as a link, never followed.
        if std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let inside = path
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .is_some_and(|parent| parent.starts_with(&user_real));
        let real = path
            .file_name()
            .zip(path.parent().and_then(|p| p.canonicalize().ok()))
            .map(|(name, parent)| parent.join(name));
        let overlaps = root_real
            .as_ref()
            .zip(real.as_ref())
            .is_some_and(|(root, real)| root.starts_with(real) || real.starts_with(root));
        if !inside || overlaps {
            eprintln!("warning: `{shown}` is not touched: it is outside your home or holds boy");
            continue;
        }
        traces.push(Trace {
            shown: shown.clone(),
            size: size_of(&path),
            path,
        });
    }
    traces
}

/// Bytes in a file or folder, links counted as themselves and never followed.
fn size_of(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries.flatten().map(|e| size_of(&e.path())).sum()
}

fn show_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    match bytes {
        b if b < KB => format!("{b} B"),
        b if b < KB * KB => format!("{} KB", b / KB),
        b if b < KB * KB * KB => format!("{} MB", b / (KB * KB)),
        b => format!("{:.1} GB", b as f64 / (KB * KB * KB) as f64),
    }
}

/// Move `path` into `trash`; a name that is already there gets a number.
fn trash(trash: &Path, path: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(trash).with_context(|| format!("cannot create {}", trash.display()))?;
    let name = path
        .file_name()
        .context("a trace has no name")?
        .to_string_lossy()
        .into_owned();
    let mut target = trash.join(&name);
    let mut n = 2;
    while std::fs::symlink_metadata(&target).is_ok() {
        target = trash.join(format!("{name} {n}"));
        n += 1;
    }
    std::fs::rename(path, &target)
        .with_context(|| format!("cannot move {} to the Trash", path.display()))?;
    Ok(target)
}

/// After `boy r <name>`: say which traces of the program are still on the machine and,
/// when the user answers yes, move them to `<user>/.Trash`. Without a terminal to answer
/// on nothing is moved. `root` is the boy home.
pub fn offer(
    user: &Path,
    root: &Path,
    name: &str,
    data: &Data,
    input: &mut impl BufRead,
    tty: bool,
) -> Result<()> {
    let traces = found(user, root, &data.dirs);
    if traces.is_empty() {
        return Ok(());
    }
    eprintln!("{name} left these behind:");
    for t in &traces {
        eprintln!("  {} ({})", t.shown, show_size(t.size));
    }
    if !tty {
        eprintln!("left in place: there is no terminal to ask on");
        return Ok(());
    }
    if !ask("remove these too? they go to the Trash [y/N] ", input) {
        return Ok(());
    }
    let bin = user.join(".Trash");
    let mut failed = 0;
    for t in &traces {
        // Gone since the list was made: nothing left to move.
        if std::fs::symlink_metadata(&t.path).is_err() {
            continue;
        }
        match trash(&bin, &t.path) {
            Ok(_) => println!("moved {} to the Trash", t.shown),
            Err(e) => {
                failed += 1;
                eprintln!("warning: {e:#}");
            }
        }
    }
    if failed > 0 {
        bail!("{failed} of the traces of {name} could not be moved; the program itself is removed");
    }
    Ok(())
}

/// A yes/no question; only `y` or `yes` is yes, an empty answer or closed input is no.
fn ask(question: &str, input: &mut impl BufRead) -> bool {
    eprint!("{question}");
    let mut line = String::new();
    match input.read_line(&mut line) {
        Ok(0) | Err(_) => {
            eprintln!();
            false
        }
        Ok(_) => matches!(line.trim().to_lowercase().as_str(), "y" | "yes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs(list: &[&str]) -> Data {
        Data {
            dirs: list.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// A user home with the Zed-like traces `a/b` (a folder with a file) and `c/d.plist`.
    fn user() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("user");
        let root = user.join(".boy");
        std::fs::create_dir_all(user.join(".config/zed")).unwrap();
        std::fs::write(user.join(".config/zed/settings.json"), "{}").unwrap();
        std::fs::create_dir_all(user.join("Library/Preferences")).unwrap();
        std::fs::write(user.join("Library/Preferences/dev.zed.plist"), "x").unwrap();
        std::fs::create_dir_all(&root).unwrap();
        (dir, user, root)
    }

    #[test]
    fn only_plain_paths_below_the_home_are_accepted() {
        for ok in [
            "~/.config/zed",
            "~/Library/Application Support/Zed",
            "~/a/b.plist",
        ] {
            check_path(ok).unwrap();
        }
        for bad in [
            "",
            "~",
            "~/",
            "~/Library",
            "~/.config",
            "/etc/zed",
            "/Users/me/.config/zed",
            "$HOME/.config/zed",
            "~/../x/y",
            "~/a/../b",
            "~/a/./b",
            "~/a//b",
            "~/a/b/",
            "~/a/*",
            "~/a/b?",
            "~/{a,b}/c",
            "~/a/$B",
            "~/a/`b`",
            "~/a/b\n",
            "~/a/\\b",
            "~other/a/b",
        ] {
            assert!(check_path(bad).is_err(), "{bad:?} must be refused");
        }
        assert!(dirs(&[]).check().is_err());
    }

    #[test]
    fn a_path_listed_twice_or_inside_another_is_refused() {
        dirs(&["~/.config/zed", "~/.config/zed2", "~/.config/zed-x/a"])
            .check()
            .unwrap();
        for list in [
            ["~/.config/zed", "~/.config/zed"],
            ["~/.config/zed", "~/.config/zed/sub"],
            ["~/.config/zed/sub", "~/.config/zed"],
        ] {
            let err = dirs(&list).check().unwrap_err().to_string();
            assert!(err.contains("overlap"), "{list:?}: {err}");
        }
    }

    #[test]
    fn a_trace_that_is_gone_when_it_is_its_turn_is_not_an_error() {
        let (_d, user, root) = user();
        // Written by hand, as a definition that passed `check` cannot nest paths.
        let data = dirs(&["~/.config/zed", "~/.config/zed/settings.json"]);

        offer(&user, &root, "zed", &data, &mut "y\n".as_bytes(), true).unwrap();

        assert!(user.join(".Trash/zed/settings.json").exists());
    }

    #[test]
    fn the_answer_is_no_unless_it_is_yes() {
        for (text, yes) in [
            ("y\n", true),
            ("YES\n", true),
            ("\n", false),
            ("n\n", false),
            ("", false),
        ] {
            assert_eq!(ask("", &mut text.as_bytes()), yes, "{text:?}");
        }
    }

    #[test]
    fn a_yes_moves_the_traces_that_exist_to_the_trash() {
        let (_d, user, root) = user();
        let data = dirs(&[
            "~/.config/zed",
            "~/Library/Preferences/dev.zed.plist",
            "~/Library/Logs/Zed",
        ]);

        offer(&user, &root, "zed", &data, &mut "y\n".as_bytes(), true).unwrap();

        assert!(!user.join(".config/zed").exists());
        assert!(!user.join("Library/Preferences/dev.zed.plist").exists());
        assert!(user.join(".Trash/zed/settings.json").exists());
        assert!(user.join(".Trash/dev.zed.plist").exists());
        // What else the user has stays.
        assert!(user.join("Library/Preferences").is_dir());
        assert!(user.join(".config").is_dir());
    }

    #[test]
    fn no_answer_and_no_terminal_move_nothing() {
        let (_d, user, root) = user();
        let data = dirs(&["~/.config/zed"]);

        offer(&user, &root, "zed", &data, &mut "\n".as_bytes(), true).unwrap();
        offer(&user, &root, "zed", &data, &mut "".as_bytes(), true).unwrap();
        // Even a yes in the input does not count when stdin is not a terminal.
        offer(&user, &root, "zed", &data, &mut "y\n".as_bytes(), false).unwrap();

        assert!(user.join(".config/zed/settings.json").exists());
        assert!(!user.join(".Trash").exists());
    }

    #[test]
    fn a_name_already_in_the_trash_is_not_overwritten() {
        let (_d, user, root) = user();
        std::fs::create_dir_all(user.join(".Trash/zed")).unwrap();
        std::fs::write(user.join(".Trash/zed/old"), "old").unwrap();

        offer(
            &user,
            &root,
            "zed",
            &dirs(&["~/.config/zed"]),
            &mut "y\n".as_bytes(),
            true,
        )
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(user.join(".Trash/zed/old")).unwrap(),
            "old"
        );
        assert!(user.join(".Trash/zed 2/settings.json").exists());
    }

    #[test]
    fn a_link_is_moved_as_a_link_and_its_target_stays() {
        let (_d, user, root) = user();
        let elsewhere = user.join("keep/real");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("f"), "x").unwrap();
        std::os::unix::fs::symlink(&elsewhere, user.join(".config/link")).unwrap();

        offer(
            &user,
            &root,
            "x",
            &dirs(&["~/.config/link"]),
            &mut "y\n".as_bytes(),
            true,
        )
        .unwrap();

        assert!(std::fs::symlink_metadata(user.join(".config/link")).is_err());
        assert!(
            std::fs::symlink_metadata(user.join(".Trash/link"))
                .unwrap()
                .is_symlink()
        );
        assert!(elsewhere.join("f").exists());
    }

    #[test]
    fn a_path_through_a_link_that_leaves_the_home_is_not_touched() {
        let (dir, user, root) = user();
        let outside = dir.path().join("outside/deep");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("f"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path().join("outside"), user.join("Library/out")).unwrap();

        offer(
            &user,
            &root,
            "x",
            &dirs(&["~/Library/out/deep"]),
            &mut "y\n".as_bytes(),
            true,
        )
        .unwrap();

        assert!(outside.join("f").exists());
        assert!(!user.join(".Trash").exists());
    }

    #[test]
    fn the_boy_home_is_never_a_trace() {
        let (_d, user, root) = user();
        std::fs::create_dir_all(root.join("pkgs")).unwrap();
        let data = dirs(&["~/.boy/pkgs", "~/.boy/lock.toml"]);
        std::fs::write(root.join("lock.toml"), "").unwrap();

        offer(&user, &root, "x", &data, &mut "y\n".as_bytes(), true).unwrap();

        assert!(root.join("pkgs").is_dir());
        assert!(root.join("lock.toml").exists());
        // A folder that holds the boy home is refused too.
        offer(
            &user,
            &root,
            "x",
            &dirs(&["~/.boy"]),
            &mut "y\n".as_bytes(),
            true,
        )
        .unwrap();
        assert!(root.join("pkgs").is_dir());
    }

    #[test]
    fn sizes_are_shown_in_the_largest_unit() {
        assert_eq!(show_size(12), "12 B");
        assert_eq!(show_size(24 * 1024), "24 KB");
        assert_eq!(show_size(313 * 1024 * 1024), "313 MB");
        assert_eq!(show_size(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
    }
}
