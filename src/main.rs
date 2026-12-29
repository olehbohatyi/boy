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
mod scan;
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

// Lines of the help that are also said when a command is not used like that.
const INSERT: &str = "boy i [name] insert";
const REMOVE: &str = "boy r [name] remove";
const SEARCH: &str = "boy s [name] search";

/// Every line has 19 characters, with a version such as `0.9.0`.
fn help() -> String {
    format!(
        "stable: boy @ {}\n\
         \n\
         {INSERT}\n\
         {REMOVE}\n\
         boy l        listed\n\
         {SEARCH}\n\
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
    eprintln!("{}", talk::Color::Red.on_stderr(text));
}

fn run(cmd: &str, args: &[&str]) -> Result<()> {
    // The same word given twice counts once; `jq jq@1.7.1` are two wishes, done in turn.
    let mut seen = BTreeSet::new();
    let args: Vec<String> = args
        .iter()
        .map(|arg| {
            if cmd == "s" {
                arg.to_string()
            } else {
                small(arg)
            }
        })
        .filter(|arg| seen.insert(arg.clone()))
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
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
        ("i", []) => bail!("{}\n{INSERT}", text::NO_NAME),
        ("r", []) => bail!("{}\n{REMOVE}", text::NO_NAME),
        ("i", names) => insert::insert_all(&home, names),
        ("s", [_, _, ..]) => bail!("{}\n{SEARCH}", text::TOO_MANY),
        ("l", []) => listed::listed(&home),
        ("l", _) => bail!("{}\n{}", text::TOO_MANY, text::LIST_ALL),
        ("r", names) => remove::remove(&home, names),
        ("s", []) => search::search(&home, None),
        ("s", [query]) => search::search(&home, Some(query)),
        ("u", names) => update::update(&home, names),
        _ => bail!("`{cmd}` is not implemented yet"),
    }
}

/// `arg` with its name in small letters, as every name in the registry is, so `JQ` is
/// `jq`. A version stays as it is.
fn small(arg: &str) -> String {
    match arg.split_once('@') {
        Some((name, version)) => format!("{}@{version}", name.to_lowercase()),
        None => arg.to_lowercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_in_small_letters_and_a_version_as_it_is() {
        assert_eq!(small("JQ"), "jq");
        assert_eq!(small("Copilot-CLI@1.0-RC1"), "copilot-cli@1.0-RC1");
    }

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
