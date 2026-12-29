//! `boy l`.

use std::collections::BTreeSet;

use anyhow::Result;

use crate::home::Home;
use crate::lock::{Keep, Lock};
use crate::scan::scan;
use crate::talk::{self, Color};
use crate::text;

pub fn listed(home: &Home) -> Result<()> {
    let lock = Lock::load(&home.lock())?;
    let miss: BTreeSet<&str> = lock
        .pkgs
        .iter()
        .filter(|(name, entry)| !scan(home, name, entry))
        .map(|(name, _)| name.as_str())
        .collect();
    talk::print(&render(&lock, &miss, talk::color()));
    if !miss.is_empty() {
        eprintln!("\n{}", text::REPAIR_ALL);
    }
    Ok(())
}

/// One line per package, names and versions in aligned columns; those in `miss` are not
/// whole any more:
///
/// ```text
/// bat        0.25.0  keep
/// hyperfine  2.0.0
/// jq         1.7.1   keep, tell
/// just       1.59.0  miss
/// ```
fn render(lock: &Lock, miss: &BTreeSet<&str>, color: bool) -> String {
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
        let mut marks = match entry.keep {
            Keep::No => vec![],
            Keep::Quiet => vec![Color::Yellow.paint("keep", color)],
            Keep::Tell(_) => vec![Color::Yellow.paint("keep, tell", color)],
        };
        if miss.contains(name.as_str()) {
            marks.push(Color::Red.paint("miss", color));
        }
        let mark = marks.join(", ");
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
        assert_eq!(
            render(&Lock::default(), &BTreeSet::new(), false),
            "nothing is inserted\n"
        );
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
            render(&lock, &BTreeSet::from(["bat", "just"]), false),
            "bat        0.25.0  keep, miss\n\
             hyperfine  2.0.0\n\
             jq         1.7.1   keep, tell\n\
             just       1.59.0  miss\n"
        );
    }
}
