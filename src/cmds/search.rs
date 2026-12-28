//! `boy s [query]`.

use std::path::Path;

use anyhow::{Context, Result};

use crate::defs::Def;
use crate::home::Home;
use crate::lock::Lock;
use crate::sync;
use crate::talk::{self, Color, show, told};
use crate::text;

pub fn search(home: &Home, query: Option<&str>) -> Result<()> {
    // Only the very first search fetches the registry; after that it works offline.
    if !has_definitions(&home.defs()) {
        home.ensure()?;
        let _held = home.hold()?;
        eprintln!("{}", text::LOOKING);
        sync::refresh(home)?;
    }
    let all = load_all(&home.defs())?;
    let lock = Lock::load(&home.lock())?;
    let found: Vec<&Def> = all.iter().filter(|d| matches(d, query)).collect();
    if found.is_empty() {
        match query {
            Some(_) => println!("{}", text::NONE_FOUND),
            None => println!("{}", text::NO_PROGRAM),
        }
        return Ok(());
    }
    talk::print(&render(&found, &lock, talk::color()));
    Ok(())
}

fn has_definitions(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut entries| {
        entries.any(|e| e.is_ok_and(|e| e.path().extension().is_some_and(|x| x == "toml")))
    })
}

/// Every definition in the folder, sorted by name. A broken file is skipped with a warning.
fn load_all(dir: &Path) -> Result<Vec<Def>> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("cannot read {}", show(dir)))? {
        let path = entry?.path();
        let Some(name) = path
            .file_name()
            .and_then(|f| f.to_str())
            .and_then(|f| f.strip_suffix(".toml"))
        else {
            continue;
        };
        match Def::load(dir, name) {
            Ok(def) => all.push(def),
            Err(e) => warn!("skipping {}: {}", show(&path), told(&e)),
        }
    }
    all.sort_by(|a, b| a.main.name.cmp(&b.main.name));
    Ok(all)
}

/// Case-insensitive match on the name, the description and the commands.
fn matches(def: &Def, query: Option<&str>) -> bool {
    let Some(q) = query.map(str::to_lowercase) else {
        return true;
    };
    def.main.name.to_lowercase().contains(&q)
        || def.main.info.to_lowercase().contains(&q)
        || def.commands().any(|b| b.to_lowercase().contains(&q))
}

/// The most characters of a version `boy s` shows; `boy l` shows all of it.
const VERSION: usize = 12;

/// One line per program, aligned, installed ones with their version. With names of up to
/// 12 characters and descriptions of up to 50, as the registry has, a line fits into 80:
///
/// ```text
/// hyperfine         Command-line benchmarking tool
/// jq         1.8.2  Command-line JSON processor
/// ```
fn render(found: &[&Def], lock: &Lock, color: bool) -> String {
    let rows: Vec<(&str, String, &str)> = found
        .iter()
        .map(|def| {
            let name = def.main.name.as_str();
            let version = lock.pkgs.get(name).map(|e| short(&e.version));
            (name, version.unwrap_or_default(), def.main.info.as_str())
        })
        .collect();
    let name_w = rows.iter().map(|(n, ..)| n.len()).max().unwrap_or(0);
    let ver_w = rows.iter().map(|(_, v, _)| v.chars().count()).max();
    let ver_w = ver_w.unwrap_or(0);
    let mut out = String::new();
    for (name, version, info) in rows {
        out.push_str(&format!("{name:name_w$}  "));
        // Nothing of these is installed: no empty column.
        if ver_w > 0 {
            // Padded first: the codes of a colour have no width on the screen.
            let version = format!("{version:ver_w$}");
            out.push_str(&Color::Green.paint(&version, color));
            out.push_str("  ");
        }
        out.push_str(info);
        out.push('\n');
    }
    out
}

/// A long version cut to `VERSION` characters, such as `0.2026.12.1…`.
fn short(version: &str) -> String {
    if version.chars().count() <= VERSION {
        return version.to_string();
    }
    let start: String = version.chars().take(VERSION - 1).collect();
    format!("{start}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::{Entry, Place};

    fn def(name: &str, info: &str, bins: &[&str]) -> Def {
        Def::parse(&format!(
            "[main]\nname = \"{name}\"\ninfo = \"{info}\"\nrepo = \"a/b\"\nbins = {bins:?}\n\n[plat]\nmacos-amd64 = {{ file = \"f\", path = \"p\" }}\n"
        ))
        .unwrap()
    }

    #[test]
    fn matches_name_info_and_commands_ignoring_case() {
        let rg = def("ripgrep", "Fast line search", &["rg"]);
        assert!(matches(&rg, Some("rip")));
        assert!(matches(&rg, Some("SEARCH")));
        assert!(matches(&rg, Some("rg")));
        assert!(!matches(&rg, Some("json")));
        assert!(matches(&rg, None));
    }

    #[test]
    fn renders_aligned_with_the_installed_version() {
        let jq = def("jq", "Command-line JSON processor", &["jq"]);
        let hf = def(
            "hyperfine",
            "Command-line benchmarking tool",
            &["hyperfine"],
        );
        let mut lock = Lock::default();
        lock.pkgs.insert(
            "jq".into(),
            Entry {
                version: "1.8.2".into(),
                keep: crate::lock::Keep::No,
                file: String::new(),
                bins: vec![],
                place: Place::Pkgs,
            },
        );
        assert_eq!(
            render(&[&hf, &jq], &lock, false),
            "hyperfine         Command-line benchmarking tool\n\
             jq         1.8.2  Command-line JSON processor\n"
        );
        // None of them installed: no column for the version.
        assert_eq!(
            render(&[&jq], &Lock::default(), false),
            "jq  Command-line JSON processor\n"
        );
    }

    #[test]
    fn a_long_version_is_cut() {
        assert_eq!(short("1.8.2"), "1.8.2");
        assert_eq!(short("123456789012"), "123456789012");
        assert_eq!(short("0.2026.12.16.08.18.00"), "0.2026.12.1…");
    }

    #[test]
    fn loads_every_definition_sorted_and_skips_broken_ones() {
        let dir = tempfile::tempdir().unwrap();
        for (name, info) in [("just", "Command runner"), ("jq", "JSON processor")] {
            let text = format!(
                "[main]\nname = \"{name}\"\ninfo = \"{info}\"\nrepo = \"a/b\"\nbins = [\"{name}\"]\n\n[plat]\nmacos-amd64 = {{ file = \"f\", path = \"p\" }}\n"
            );
            std::fs::write(dir.path().join(format!("{name}.toml")), text).unwrap();
        }
        std::fs::write(dir.path().join("broken.toml"), "nope").unwrap();
        std::fs::write(dir.path().join("README.md"), "x").unwrap();

        let names: Vec<_> = load_all(dir.path())
            .unwrap()
            .into_iter()
            .map(|d| d.main.name)
            .collect();
        assert_eq!(names, ["jq", "just"]);
    }

    /// Two programs with the same command would fight over one link in `bins/`.
    #[test]
    fn registry_commands_are_unique() {
        let defs = Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let mut seen = std::collections::BTreeMap::new();
        for def in load_all(&defs).unwrap() {
            for bin in def.commands() {
                if let Some(other) = seen.insert(bin.clone(), def.main.name.clone()) {
                    panic!("`{bin}` is provided by both {other} and {}", def.main.name);
                }
            }
        }
    }

    /// Two programs setting one variable would fight over it in `init.sh`.
    #[test]
    fn registry_variables_are_unique() {
        let defs = Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let mut seen = std::collections::BTreeMap::new();
        for def in load_all(&defs).unwrap() {
            for name in def.init.iter().flat_map(|init| init.envs.keys()) {
                if let Some(other) = seen.insert(name.clone(), def.main.name.clone()) {
                    panic!("`{name}` is set by both {other} and {}", def.main.name);
                }
            }
        }
    }

    /// `load_all` skips broken files with a warning, so check every file loads.
    #[test]
    fn every_registry_file_loads() {
        let defs = Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let files = std::fs::read_dir(&defs).unwrap().count();
        assert_eq!(load_all(&defs).unwrap().len(), files);
    }

    /// boy only warns about a key it does not know; the registry must have none.
    #[test]
    fn no_registry_file_has_an_unknown_key() {
        let defs = Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        for entry in std::fs::read_dir(&defs).unwrap() {
            let path = entry.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            if let Err(e) = Def::parse(&text) {
                panic!("{}: {e:#}", path.display());
            }
        }
    }

    #[test]
    fn the_registry_definitions_all_have_a_short_description() {
        let defs = Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        for def in load_all(&defs).unwrap() {
            assert!(!def.main.info.is_empty(), "{} has no `info`", def.main.name);
            // Longer ones do not fit into the 80 characters of a line of `boy s`.
            let long = def.main.name.len() > 12 || def.main.info.chars().count() > 50;
            assert!(!long, "{}: a name over 12 or `info` over 50", def.main.name);
        }
    }

    /// boy takes any name in `[plat]`, so a wrong one would only make the program
    /// "not available".
    #[test]
    fn the_registry_definitions_name_known_platforms() {
        let defs = Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        for def in load_all(&defs).unwrap() {
            let name = &def.main.name;
            assert!(!def.plat.is_empty(), "{name} has no platform");
            for key in def.plat.keys() {
                assert!(
                    ["macos-amd64", "macos-arm64"].contains(&key.as_str()),
                    "{name}: unknown platform `{key}`"
                );
            }
        }
    }
}
