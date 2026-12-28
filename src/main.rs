// First, for its macros `warn!` and `note!`.
#[macro_use]
mod talk;

mod apps;
mod cmds;
mod crew;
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
mod path;
mod pick;
mod rels;
mod stop;
mod sums;
mod sync;
mod text;
mod undo;
mod vers;

use std::collections::BTreeSet;
use std::process::ExitCode;

use anyhow::{Result, bail};

use cmds::{insert, listed, remove, search, update};

/// Every line has 19 characters, with a version such as `0.9.0`.
fn help() -> String {
    format!(
        "stable: boy @ {}\n\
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
        [] => {
            talk::print(&help());
            Ok(())
        }
        [cmd @ ("i" | "r" | "l" | "s" | "u"), rest @ ..] => run(cmd, rest),
        [other, ..] => {
            say_error(&format!("unknown command {other}\n{}", text::SEE_HELP));
            return ExitCode::from(2);
        }
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        // Whatever the step that was stopped says about it. 130 is what a shell gives.
        Err(_) if stop::asked() => {
            say_error(text::STOPPED);
            ExitCode::from(130)
        }
        Err(e) => {
            say_error(&talk::told(&e));
            ExitCode::FAILURE
        }
    }
}

fn say_error(text: &str) {
    eprintln!("{} {text}", talk::Color::Red.on_stderr("boy:"));
}

fn run(cmd: &str, args: &[&str]) -> Result<()> {
    // The same word given twice counts once; `jq jq@1.7.1` are two wishes, done in turn.
    let mut seen = BTreeSet::new();
    let args: Vec<&str> = args.iter().copied().filter(|a| seen.insert(*a)).collect();
    let args = args.as_slice();
    let home = home::Home::discover()?;
    // Held until the command ends: one boy at a time changes the home.
    let _held = match (cmd, args) {
        ("i", [_, ..]) => {
            home.ensure()?;
            home.hold()?
        }
        ("r", [_, ..]) | ("u", _) => home.hold()?,
        _ => None,
    };
    match (cmd, args) {
        ("i" | "r", []) => bail!("{}\nboy {cmd} [name]", text::NO_NAME),
        ("i", names) => insert::insert_all(&home, names),
        ("s", [_, _, ..]) => bail!("{}\nboy {cmd} [name]", text::TOO_MANY),
        ("l", []) => listed::listed(&home),
        ("l", _) => bail!("{}\nboy l", text::TOO_MANY),
        ("r", names) => remove::remove(&home, names),
        ("s", []) => search::search(&home, None),
        ("s", [query]) => search::search(&home, Some(query)),
        ("u", names) => update::update(&home, names),
        _ => bail!("`{cmd}` is not implemented yet"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_help_is_19_characters_wide() {
        let help = help();
        // The first line grows with the version.
        for line in help.lines().skip(1).filter(|line| !line.is_empty()) {
            assert_eq!(line.len(), 19, "`{line}`");
        }
        assert!(help.starts_with("stable: boy @ "));
    }
}
