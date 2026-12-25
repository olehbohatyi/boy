// First, for its macros `warn!` and `note!`.
#[macro_use]
mod talk;

mod apps;
mod cmds;
mod data;
mod defs;
mod from;
mod home;
mod http;
mod init;
mod line;
mod lock;
mod pack;
mod page;
mod pick;
mod rels;
mod stop;
mod sums;
mod sync;
mod undo;
mod vers;

use std::process::ExitCode;

use anyhow::{Result, bail};

use cmds::{insert, listed, remove, search, update};

/// Every line has 19 characters, with a version such as `0.9.0`; only the folder has its
/// own length.
fn help(folder: &str) -> String {
    format!(
        "stable: boy @ {}\n\
         folder: {folder}\n\
         \n\
         boy i [name] insert\n\
         boy r [name] remove\n\
         boy l        listed\n\
         boy s [name] search\n\
         boy u [name] update\n\
         \n\
         boy i [name]@[vers]\n",
        env!("CARGO_PKG_VERSION")
    )
}

fn main() -> ExitCode {
    stop::listen();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    let done = match args.as_slice() {
        [] => home::Home::discover().map(|home| talk::print(&help(&talk::show(home.root())))),
        [cmd @ ("i" | "r" | "l" | "s" | "u"), rest @ ..] => run(cmd, rest),
        [other, ..] => {
            say_error(&format!("unknown command `{other}`, run `boy` for help"));
            return ExitCode::from(2);
        }
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        // Whatever the step that was stopped says about it. 130 is what a shell gives.
        Err(_) if stop::asked() => {
            say_error("stopped");
            ExitCode::from(130)
        }
        Err(e) => {
            say_error(&format!("{e:#}"));
            ExitCode::FAILURE
        }
    }
}

fn say_error(text: &str) {
    eprintln!("{} {text}", talk::Color::Red.on_stderr("boy:"));
}

fn run(cmd: &str, args: &[&str]) -> Result<()> {
    let home = home::Home::discover()?;
    // Held until the command ends: one boy at a time changes the home.
    let _held = match (cmd, args) {
        ("i", [_]) => {
            home.ensure()?;
            home.hold()?
        }
        ("r", [_]) | ("u", [] | [_]) => home.hold()?,
        _ => None,
    };
    match (cmd, args) {
        ("i", [arg]) => match arg.split_once('@') {
            Some((name, version)) => insert::insert(&home, name, Some(version)),
            None => insert::insert(&home, arg, None),
        },
        ("i", _) => bail!("usage: boy i [name] or boy i [name]@[vers]"),
        ("l", []) => listed::listed(&home),
        ("l", _) => bail!("usage: boy l"),
        ("r", [name]) => remove::remove(&home, name),
        ("r", _) => bail!("usage: boy r [name]"),
        ("s", []) => search::search(&home, None),
        ("s", [query]) => search::search(&home, Some(query)),
        ("s", _) => bail!("usage: boy s [name]"),
        ("u", []) => update::update(&home, None),
        ("u", [name]) => update::update(&home, Some(name)),
        ("u", _) => bail!("usage: boy u [name]"),
        _ => bail!("`{cmd}` is not implemented yet"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_help_is_19_characters_wide() {
        let help = help("~/.boy");
        // The first line grows with the version, the second with the folder.
        for line in help.lines().skip(2).filter(|line| !line.is_empty()) {
            assert_eq!(line.len(), 19, "`{line}`");
        }
        assert!(help.starts_with("stable: boy @ "));
        assert!(help.contains("\nfolder: ~/.boy\n"));
    }
}
