//! The five commands, one module each.

pub mod insert;
pub mod listed;
pub mod remove;
pub mod search;
pub mod update;

use anyhow::{Result, bail};

use crate::stop;
use crate::talk::told;

/// Do `step` for each of the names a command got. The error of a single name is the error
/// of the command. With several, one that fails is said and the others go on; the command
/// then ends with `failed`.
fn for_each<'a>(
    names: &[&'a str],
    failed: &str,
    mut step: impl FnMut(&'a str) -> Result<()>,
) -> Result<()> {
    if let [name] = names {
        return step(name);
    }
    let mut all = true;
    for name in names {
        if let Err(e) = step(name) {
            // Ctrl+C is for the whole command.
            stop::check()?;
            note!("failed {name}\n{}", told(&e));
            all = false;
        }
    }
    if !all {
        bail!("{failed}");
    }
    Ok(())
}
