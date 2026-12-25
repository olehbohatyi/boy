mod apps;
mod cmds;
mod data;
mod defs;
mod from;
mod home;
mod http;
mod init;
mod lock;
mod pack;
mod page;
mod pick;
mod rels;
mod sums;
mod sync;
mod talk;
mod undo;
mod vers;

use std::process::ExitCode;

use anyhow::{Result, bail};

use cmds::{insert, listed, remove, search, update};

const HELP: &str = concat!(
    "boy ",
    env!("CARGO_PKG_VERSION"),
    "\n\n",
    "  i <name>[@version]  insert\n",
    "  r <name>            remove\n",
    "  l                   listed\n",
    "  s [query]           search\n",
    "  u [name]            update\n",
);

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    match args.as_slice() {
        [] => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        [cmd @ ("i" | "r" | "l" | "s" | "u"), rest @ ..] => match run(cmd, rest) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("boy: {e:#}");
                ExitCode::FAILURE
            }
        },
        [other, ..] => {
            eprintln!("boy: unknown command `{other}`\n");
            eprint!("{HELP}");
            ExitCode::from(2)
        }
    }
}

fn run(cmd: &str, args: &[&str]) -> Result<()> {
    let home = home::Home::discover()?;
    match (cmd, args) {
        ("i", [arg]) => match arg.split_once('@') {
            Some((name, version)) => insert::insert(&home, name, Some(version)),
            None => insert::insert(&home, arg, None),
        },
        ("i", _) => bail!("usage: boy i <name>[@version]"),
        ("l", []) => listed::listed(&home),
        ("l", _) => bail!("usage: boy l"),
        ("r", [name]) => remove::remove(&home, name),
        ("r", _) => bail!("usage: boy r <name>"),
        ("s", []) => search::search(&home, None),
        ("s", [query]) => search::search(&home, Some(query)),
        ("s", _) => bail!("usage: boy s [query]"),
        ("u", []) => update::update(&home, None),
        ("u", [name]) => update::update(&home, Some(name)),
        ("u", _) => bail!("usage: boy u [name]"),
        _ => bail!("`{cmd}` is not implemented yet"),
    }
}
