//! `boy l`.

use anyhow::Result;

use crate::home::Home;
use crate::lock::Lock;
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
/// hyperfine  2.0.0
/// jq         1.7.1   keep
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
        let line = if entry.keep {
            format!(
                "{name:name_w$}  {:ver_w$}  {}",
                entry.version,
                Color::Yellow.paint("keep", color)
            )
        } else {
            format!("{name:name_w$}  {}", entry.version)
        };
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::{Entry, Place};

    fn entry(version: &str, keep: bool) -> Entry {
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
        lock.pkgs.insert("just".into(), entry("1.59.0", false));
        lock.pkgs.insert("jq".into(), entry("1.7.1", true));
        lock.pkgs.insert("hyperfine".into(), entry("2.0.0", false));
        assert_eq!(
            render(&lock, false),
            "hyperfine  2.0.0\n\
             jq         1.7.1   keep\n\
             just       1.59.0\n"
        );
    }
}
