//! `boy l`.

use anyhow::Result;

use crate::home::Home;
use crate::lock::{Keep, Lock};
use crate::talk::{self, Color};
use crate::text;

pub fn listed(home: &Home) -> Result<()> {
    let lock = Lock::load(&home.lock())?;
    talk::print(&render(&lock, talk::color()));
    Ok(())
}

/// One line per package, names and versions in aligned columns:
///
/// ```text
/// bat        0.25.0  keep
/// hyperfine  2.0.0
/// jq         1.7.1   keep, tell
/// just       1.59.0
/// ```
fn render(lock: &Lock, color: bool) -> String {
    if lock.pkgs.is_empty() {
        return format!("{}\n", text::NONE_INSERTED);
    }
    let name_w = lock.pkgs.keys().map(String::len).max().unwrap_or(0);
    let ver_w = lock
        .pkgs
        .values()
        .map(|e| e.version.len())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for (name, entry) in &lock.pkgs {
        let mark = match entry.keep {
            Keep::No => String::new(),
            Keep::Quiet => Color::Yellow.paint("keep", color),
            Keep::Tell(_) => Color::Yellow.paint("keep, tell", color),
        };
        let line = format!("{name:name_w$}  {:ver_w$}  {mark}", entry.version);
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::{Entry, Place};

    fn entry(version: &str, keep: Keep) -> Entry {
        Entry {
            version: version.into(),
            keep,
            file: String::new(),
            bins: vec![],
            place: Place::Pkgs,
        }
    }

    #[test]
    fn empty() {
        assert_eq!(render(&Lock::default(), false), "nothing is inserted\n");
    }

    #[test]
    fn sorted_aligned_with_keep_marker() {
        let mut lock = Lock::default();
        lock.pkgs.insert("just".into(), entry("1.59.0", Keep::No));
        lock.pkgs
            .insert("jq".into(), entry("1.7.1", Keep::Tell(None)));
        lock.pkgs.insert("bat".into(), entry("0.25.0", Keep::Quiet));
        lock.pkgs
            .insert("hyperfine".into(), entry("2.0.0", Keep::No));
        assert_eq!(
            render(&lock, false),
            "bat        0.25.0  keep\n\
             hyperfine  2.0.0\n\
             jq         1.7.1   keep, tell\n\
             just       1.59.0\n"
        );
    }
}
