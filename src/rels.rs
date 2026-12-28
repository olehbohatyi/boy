//! A release: a definition with its version filled in (PRD section 6.2). This is the only
//! place where the placeholders of a definition get their values; whatever downloads,
//! checks, unpacks and places a program works with a `Release` and sees no templates.

use std::path::PathBuf;

use anyhow::{Result, bail};

use crate::defs::{self, Bin, Def, Kind, Plat};
use crate::from;
use crate::page::Page;
use crate::sums::Sums;

/// One version of a program for one platform.
#[derive(Debug, Clone)]
pub struct Release {
    pub name: String,
    pub kind: Kind,
    pub version: String,
    /// The whole download link.
    pub link: String,
    /// The name of the release file.
    pub file: String,
    /// The executable inside the package, or the name of the `.app`.
    pub path: String,
    /// Each command with its file inside the package; for an app, inside the `.app`.
    pub bins: Vec<(String, PathBuf)>,
    /// The folder `pkgs/<name>/home` points to inside the version folder, empty for the
    /// folder itself; `None` for a program without `[init]`.
    pub home: Option<PathBuf>,
    /// `None` when there is nowhere to look for one: no `sums`, and not on GitHub.
    pub sums: Option<Check>,
    /// For an app: the `Info.plist` field with its version.
    pub plst: String,
}

/// Where the checksum of the release file is.
#[derive(Debug, Clone)]
pub enum Check {
    /// In the checksum file `name` at `link`; `sums` knows how to read it.
    File {
        sums: Sums,
        name: String,
        link: String,
    },
    /// On a page at `link`; `vars` are the values of `sums::VARS`.
    Page {
        page: Page,
        link: String,
        vars: [String; 3],
    },
    /// Shown by the host of the file on its release page, at `link`: the default for a
    /// GitHub release, when the definition has no `sums`.
    Host { link: String },
}

impl Release {
    /// The name and the version, for a line about it.
    pub fn title(&self) -> String {
        format!("{} {}", self.name, self.version)
    }

    /// `version` of the program for the platform boy is running on. Nothing is asked of
    /// the network, so the release may not exist.
    pub fn of(def: &Def, version: &str) -> Result<Self> {
        Self::on(def, def.current_plat()?, version)
    }

    fn on(def: &Def, plat: &Plat, version: &str) -> Result<Self> {
        let main = &def.main;
        let part = plat.part.as_deref().unwrap_or_default();
        let fill = |template: &str| def.expand(template, version);
        // A whole link that leads to `file`.
        let whole = |template: &str, file: &str| {
            fill(template)
                .replace("{part}", part)
                .replace("{file}", file)
        };
        let link = |file: &str| match &main.site {
            Some(site) => whole(site, file),
            None => from::download_url(&main.repo, &def.tag_pattern().tag(version), file),
        };

        let file = fill(&plat.file);
        let path = inside(fill(&plat.path))?;
        let sums = match (&main.sums, &main.site) {
            (Some(Sums::Page(page)), _) => Some(Check::Page {
                page: page.clone(),
                link: whole(page.link(), &file),
                vars: [version, part, &file].map(String::from),
            }),
            (Some(sums @ (Sums::List(name) | Sums::Sha256(name) | Sums::Sha1(name))), _) => {
                let name = fill(name).replace("{file}", &file);
                Some(Check::File {
                    sums: sums.clone(),
                    link: link(&name),
                    name,
                })
            }
            // The default for a GitHub release.
            (None, None) => Some(Check::Host {
                link: from::files_url(&main.repo, &def.tag_pattern().tag(version)),
            }),
            // A site of its own, and no checksum named.
            (None, Some(_)) => None,
        };
        Ok(Self {
            name: main.name.clone(),
            kind: main.kind,
            version: version.to_string(),
            link: link(&file),
            bins: bins(&main.bins, &path, fill),
            file,
            path,
            home: home(def, version)?,
            sums,
            plst: def.plst().to_string(),
        })
    }
}

/// `Release::home` alone: it is the same on every platform, so an installed program gets
/// its link also when its definition has no file for this platform any more.
pub fn home(def: &Def, version: &str) -> Result<Option<PathBuf>> {
    let Some(init) = &def.init else {
        return Ok(None);
    };
    match &init.home {
        Some(home) => Ok(Some(inside(def.expand(home, version))?.into())),
        None => Ok(Some(PathBuf::new())),
    }
}

/// Each command with its file inside the package. A pair says where the file is. A name
/// lies next to `path`, and is `path` itself when it is the only name, so a single command
/// may have another file name.
fn bins(bins: &[Bin], path: &str, fill: impl Fn(&str) -> String) -> Vec<(String, PathBuf)> {
    let path = PathBuf::from(path);
    let names = bins.iter().filter(|b| matches!(b, Bin::Name(_))).count();
    bins.iter()
        .flat_map(|bin| match bin {
            Bin::Name(name) if names == 1 => vec![(name.clone(), path.clone())],
            Bin::Name(name) => vec![(name.clone(), path.with_file_name(name))],
            Bin::Pair(pair) => pair
                .iter()
                .map(|(name, file)| (name.clone(), PathBuf::from(fill(file))))
                .collect(),
        })
        .collect()
}

/// `path` from a definition must stay inside the package folder.
fn inside(path: String) -> Result<String> {
    if !defs::is_inside(&path) {
        bail!("`path = \"{path}\"` must be a plain relative path");
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{http, sums};
    use anyhow::Context;

    fn program(main: &str, rest: &str, path: &str) -> Def {
        Def::parse(&format!(
            "[main]\nname = \"x\"\ninfo = \"x\"\n{main}\n{rest}\n[plat]\n\
             macos-amd64 = {{ file = \"x-{{version}}.zip\", path = \"{path}\", part = \"mac\" }}\n\
             macos-arm64 = {{ file = \"x-{{version}}.zip\", path = \"{path}\", part = \"mac\" }}\n"
        ))
        .unwrap()
    }

    const SITE: &str = "site = \"https://e.org/{part}/{version}/{file}\"";

    fn main_with(keys: &str) -> String {
        format!("repo = \"a/b\"\n{SITE}\n{keys}")
    }

    /// Every program of the registry, on each of its platforms: nothing is left to fill in.
    #[test]
    fn every_release_of_the_registry_is_filled_in() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let mut seen = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            let def = Def::parse(&text).unwrap();
            // A version that fits `form`, such as `1.2+1.2`.
            let version = match def.vers.as_ref().and_then(|v| v.form.as_ref()) {
                Some(form) => form.names().fold(form.text().to_string(), |text, name| {
                    text.replace(&format!("{{{name}}}"), "1.2")
                }),
                None => "1.2".to_string(),
            };
            for plat in def.plat.values() {
                let release = Release::on(&def, plat, &version).unwrap();
                let name = &release.name;
                let mut texts = vec![
                    release.link.clone(),
                    release.file.clone(),
                    release.path.clone(),
                ];
                texts.extend(release.bins.iter().map(|(_, f)| f.display().to_string()));
                texts.extend(release.home.iter().map(|h| h.display().to_string()));
                match &release.sums {
                    Some(Check::File { name, link, .. }) => {
                        texts.extend([name.clone(), link.clone()]);
                    }
                    Some(Check::Page { link, .. } | Check::Host { link }) => {
                        texts.push(link.clone());
                    }
                    None => {}
                }
                for text in texts {
                    assert!(!text.contains(['{', '}']), "{name}: {text}");
                }
                assert!(release.link.starts_with("https://"), "{name}");
                assert_eq!(release.bins.len(), def.commands().count(), "{name}");
            }
            seen += 1;
        }
        assert!(seen >= 52, "{seen}");
    }

    /// The latest release of `def` for `plat`, with its file and its checksum on the web.
    /// Nothing but the checksum is downloaded.
    fn alive(def: &Def, plat: &Plat) -> Result<String> {
        let version = match &def.vers {
            Some(vers) => {
                let part = plat.part.as_deref().unwrap_or_default();
                vers.latest(&def.main.name, part, &plat.file)?
            }
            None => from::Source::of(def).latest(def)?,
        };
        let release = Release::on(def, plat, &version)?;
        let Release { link, file, .. } = &release;
        if !http::exists(link)? {
            bail!("{version} has no file {link}");
        }
        let hash = match &release.sums {
            Some(Check::File { sums, link, .. }) => {
                let dir = tempfile::tempdir()?;
                let path = dir.path().join("sums");
                http::download(link, &path, None)?;
                let text = sums::decode(&std::fs::read(&path)?)?;
                sums.expected(&text, file)?.to_string()
            }
            Some(Check::Page { page, link, vars }) => {
                let vars: Vec<_> = sums::VARS
                    .into_iter()
                    .zip(vars.iter().map(String::as_str))
                    .collect();
                page.read(link, &vars)?
            }
            Some(Check::Host { link }) => from::shown_sum(link, file)?
                .with_context(|| format!("{version} has no checksum of {file} on {link}"))?,
            None => return Ok(version),
        };
        // SHA-1 or SHA-256.
        if ![40, 64].contains(&hash.len()) || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("{version} has a bad checksum of {file}: {hash}");
        }
        Ok(version)
    }

    /// Every program of the registry, on each of its platforms: the latest release has the
    /// file and the checksum its definition names. Runs every day in CI (`links.yml`).
    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore = "network"]
    fn every_link_of_the_registry_is_alive() {
        const AT_ONCE: usize = 8;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let mut defs: Vec<Def> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| Def::parse(&std::fs::read_to_string(e.unwrap().path()).unwrap()).unwrap())
            .collect();
        defs.sort_by(|a, b| a.main.name.cmp(&b.main.name));
        let all: Vec<_> = defs
            .iter()
            .flat_map(|def| def.plat.iter().map(move |(key, plat)| (def, key, plat)))
            .collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let dead = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..AT_ONCE {
                scope.spawn(|| {
                    while let Some((def, key, plat)) =
                        all.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                    {
                        let name = &def.main.name;
                        match alive(def, plat) {
                            Ok(version) => println!("{name} {version} {key}"),
                            Err(e) => dead.lock().unwrap().push(format!("{name} {key}: {e:#}")),
                        }
                    }
                });
            }
        });
        let mut dead = dead.into_inner().unwrap();
        dead.sort();
        assert!(all.len() >= 100, "{}", all.len());
        assert!(
            dead.is_empty(),
            "check these in defs/:\n{}",
            dead.join("\n")
        );
    }

    /// `docs/example.toml` shows every key, so it must stay a definition boy accepts.
    #[test]
    fn the_example_is_a_definition() {
        let def = Def::parse(include_str!("../docs/example.toml")).unwrap();
        let release = Release::on(&def, &def.plat["macos-amd64"], "4.2+1207").unwrap();
        assert_eq!(release.file, "example-4.2+1207.tar.gz");
        assert_eq!(
            release.link,
            "https://download.example.com/4.2/mac-intel/example-4.2+1207.tar.gz"
        );
        assert_eq!(
            release.bins,
            [
                (
                    "example".to_string(),
                    PathBuf::from("example-4.2+1207/bin/example")
                ),
                (
                    "exhelper".to_string(),
                    PathBuf::from("example-4.2+1207/libexec/helper")
                ),
            ]
        );
        assert_eq!(release.home, Some(PathBuf::from("example-4.2+1207")));
        let Some(Check::Page { link, vars, .. }) = &release.sums else {
            panic!("not a page: {:?}", release.sums);
        };
        assert_eq!(link, "https://download.example.com/4.2+1207/manifest.json");
        assert_eq!(vars, &["4.2+1207", "mac-intel", "example-4.2+1207.tar.gz"]);
        assert!(def.vers.is_some() && def.data.is_some());
    }

    #[test]
    fn without_a_site_the_files_are_in_the_github_release() {
        let def = Def::parse(
            "[main]\nname = \"x\"\ninfo = \"x\"\nrepo = \"a/b\"\ntags = \"x-{version}\"\n\
             bins = [\"x\"]\nsums = \"{file}.sha256\"\n[plat]\n\
             macos-amd64 = { file = \"x.zip\", path = \"x\" }\n",
        )
        .unwrap();
        let release = Release::on(&def, &def.plat["macos-amd64"], "1.0").unwrap();
        let base = "https://github.com/a/b/releases/download/x-1.0";
        assert_eq!(release.link, format!("{base}/x.zip"));
        let Some(Check::File { name, link, .. }) = &release.sums else {
            panic!("not a file: {:?}", release.sums);
        };
        assert_eq!(name, "x.zip.sha256");
        assert_eq!(link, &format!("{base}/x.zip.sha256"));
    }

    #[test]
    fn a_site_is_the_whole_link_also_of_the_checksum_file() {
        let def = program(
            &main_with("bins = [\"x\"]\nsums = \"x_{version}.txt\""),
            "",
            "x",
        );
        let release = Release::of(&def, "1.2.3").unwrap();
        assert_eq!(release.link, "https://e.org/mac/1.2.3/x-1.2.3.zip");
        let Some(Check::File { name, link, .. }) = &release.sums else {
            panic!("not a file: {:?}", release.sums);
        };
        assert_eq!(name, "x_1.2.3.txt");
        assert_eq!(link, "https://e.org/mac/1.2.3/x_1.2.3.txt");
    }

    #[test]
    fn names_lie_next_to_path_and_a_pair_is_where_it_says() {
        let of = |bins: &str| {
            let def = program(&main_with(bins), "", "x-{version}/x-macos");
            Release::of(&def, "1.8").unwrap().bins
        };
        let bin = |name: &str, file: &str| (name.to_string(), PathBuf::from(file));
        assert_eq!(
            of("bins = [\"x\", { y = \"x-{version}/lib/y\" }, \"z\"]"),
            [
                bin("x", "x-1.8/x"),
                bin("y", "x-1.8/lib/y"),
                bin("z", "x-1.8/z")
            ]
        );
        // The only name is `path` itself, whatever the file is called.
        assert_eq!(
            of("bins = [\"x\", { y = \"lib/y\" }]"),
            [bin("x", "x-1.8/x-macos"), bin("y", "lib/y")]
        );
    }

    #[test]
    fn home_is_the_version_folder_unless_init_names_one() {
        let of = |init: &str| {
            let def = program(&main_with("bins = [\"x\"]"), init, "x");
            Release::of(&def, "25.0.1").unwrap().home
        };
        assert_eq!(of(""), None);
        assert_eq!(of("[init]"), Some(PathBuf::new()));
        assert_eq!(
            of("[init]\nhome = \"jdk-{version}.jdk/Contents/Home\""),
            Some(PathBuf::from("jdk-25.0.1.jdk/Contents/Home"))
        );
    }

    #[test]
    fn path_stays_inside_the_package() {
        for bad in ["../x", "/usr/bin/x", ""] {
            let def = program(&main_with("bins = [\"x\"]"), "", bad);
            assert!(Release::of(&def, "1.0").is_err(), "{bad}");
        }
    }
}
