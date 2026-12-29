//! The five commands, one module each.

pub mod insert;
pub mod listed;
pub mod remove;
pub mod search;
pub mod update;

use anyhow::{Result, bail};

use crate::from::NoRelease;
use crate::stop;
use crate::talk::told;

/// Say why `title`, one program of several, failed.
fn say_failed(title: &str, error: &anyhow::Error) {
    match error.is::<NoRelease>() {
        // It names the program itself.
        true => fail!("{}", told(error)),
        false => fail!("failed {title}\n{}", told(error)),
    }
}

/// The failures of a command that got several names. The error of a single name is the
/// error of the command. With several, one that fails is said and the others go on; the
/// command then ends with an error of its own.
struct Fails {
    alone: bool,
    any: bool,
}

impl Fails {
    fn of(names: &[&str]) -> Self {
        Self {
            alone: names.len() == 1,
            any: false,
        }
    }

    /// Say that `name` failed, or give its error back when it ends the command.
    fn add(&mut self, name: &str, error: anyhow::Error) -> Result<()> {
        if self.alone {
            return Err(error);
        }
        // Ctrl+C is for the whole command.
        stop::check()?;
        say_failed(name, &error);
        self.any = true;
        Ok(())
    }

    /// The end of the command: the error `said` when any name failed.
    fn end(self, said: &str) -> Result<()> {
        if self.any {
            bail!("{said}");
        }
        Ok(())
    }
}

/// Do `step` for each of the names a command got, one after the other.
fn for_each<'a>(
    names: &[&'a str],
    failed: &str,
    mut step: impl FnMut(&'a str) -> Result<()>,
) -> Result<()> {
    let mut fails = Fails::of(names);
    for name in names {
        if let Err(e) = step(name) {
            fails.add(name, e)?;
        }
    }
    fails.end(failed)
}
