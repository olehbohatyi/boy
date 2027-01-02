//! Program definitions from the registry (`defs/<name>.toml`).

mod name;
mod rule;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::talk::{show, told};
use crate::text;

pub use name::*;

/// A definition, table by table as in its file (PRD section 6.2).
#[derive(Debug, Deserialize)]
pub struct Def {
    pub main: Main,
    /// Shell setup of a `cli` program.
    pub init: Option<Init>,
    /// What the program leaves under the user's home.
    pub data: Option<crate::data::Data>,
    /// The files, by platform (see `platform_key`).
    pub plat: BTreeMap<String, Plat>,
    /// Where the version comes from when it is not a GitHub tag.
    pub vers: Option<crate::vers::Vers>,
}

/// The `[main]` table: what the program is and where it comes from.
#[derive(Debug, Deserialize)]
pub struct Main {
    pub name: String,
    /// One-line description, shown and searched by `boy s`.
    pub info: String,
    #[serde(default)]
    pub kind: Kind,
    /// The GitHub repository; none with `[vers]`.
    #[serde(default)]
    pub repo: String,
    /// The tag pattern, `v{version}` when not given; none with `[vers]`.
    pub tags: Option<String>,
    /// Commands to link in `bins/`: each entry is a name, found next to `path`, or a pair
    /// `{ name = "path inside the package" }` (PRD section 6.2).
    #[serde(default)]
    pub bins: Vec<Bin>,
    /// The checksum file of a release.
    pub sums: Option<crate::sums::Sums>,
    /// The whole download link, with `{version}`, `{part}` and `{file}`, when the files
    /// are not in the GitHub release.
    pub site: Option<String>,
    /// For an app: the `Info.plist` field with the version in boy's form.
    pub plst: Option<String>,
}

/// One entry of `bins`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum Bin {
    /// `"jq"`: the file has the command's name and lies next to `path` (`cli` only).
    Name(String),
    /// `{ zed = "Contents/MacOS/cli" }`: the command and its file inside the package; for
    /// an app, inside the `.app`.
    Pair(BTreeMap<String, String>),
}

/// The `[init]` table: what a program needs from the shell. It only describes, so
/// that nothing in a definition runs as a script.
#[derive(Debug, Deserialize)]
pub struct Init {
    /// The folder inside the package that variables point to, like `JAVA_HOME`; may use
    /// `{version}`.
    pub home: Option<String>,
    /// Environment variables to set; a value may use `{home}`.
    #[serde(default)]
    pub envs: BTreeMap<String, String>,
    /// Folders for the end of `PATH`, each starting with `~/`: where the program puts the
    /// commands it installs itself.
    #[serde(default)]
    pub path: Vec<String>,
    /// One command of the program whose output the shell runs; may use `{shell}`.
    pub eval: Option<String>,
    /// Printed after insert.
    pub note: Option<String>,
}

/// Say once per run which keys of `file` boy left out: one command may read a
/// definition several times.
fn warn_unknown(file: &Path, unknown: &[String]) {
    static WARNED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
    if unknown.is_empty()
        || !WARNED
            .lock()
            .is_ok_and(|mut w| w.insert(file.to_path_buf()))
    {
        return;
    }
    for key in unknown {
        warn!(
            "{}: unknown key `{key}`, ignored (check the spelling, or update boy with `boy u boy`)",
            show(file)
        );
    }
}

/// The `kind` key: what the program is.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A command-line program, linked in `bins/`.
    #[default]
    Cli,
    /// A macOS desktop app, copied to `/Applications`.
    App,
}

#[derive(Debug, Deserialize)]
pub struct Plat {
    /// The real name of the release file.
    pub file: String,
    pub path: String,
    /// The piece of the link that names the platform, for a `site` with `{part}`.
    pub part: Option<String>,
}

/// The tag pattern of a definition without `tags`.
const DEFAULT_TAGS: &str = "v{version}";

impl Def {
    /// Read a definition; a key boy does not know is an error. The registry's own
    /// files must pass this, so a typo such as `sum` for `sums` never gets in.
    #[cfg(test)]
    pub fn parse(text: &str) -> Result<Self> {
        let (def, unknown) = Self::read(text)?;
        if let Some(key) = unknown.first() {
            bail!("unknown key `{key}` (check the spelling)");
        }
        Ok(def)
    }

    /// Read a definition, and the keys boy does not know, such as `init.foo`. They are
    /// left out, so a boy older than the registry still installs the program.
    pub fn read(text: &str) -> Result<(Self, Vec<String>)> {
        let mut unknown = Vec::new();
        // `?` marks an optional table such as `[init]`; it is not part of the key.
        let mut note = |path: serde_ignored::Path| unknown.push(path.to_string().replace(".?", ""));
        // From the text, so that an error names the line.
        let def: Def = serde_ignored::deserialize(toml::Deserializer::parse(text)?, &mut note)?;
        def.check()?;
        Ok((def, unknown))
    }

    /// The names of the parts of `form`, which links may use as placeholders.
    fn parts(&self) -> Vec<&str> {
        match self.vers.as_ref().and_then(|v| v.form.as_ref()) {
            Some(form) => form.names().collect(),
            None => Vec::new(),
        }
    }

    /// Fill `{version}` and each part of `form` into a definition string.
    pub fn expand(&self, template: &str, version: &str) -> String {
        let mut text = expand(template, version);
        if let Some(form) = self.vers.as_ref().and_then(|v| v.form.as_ref())
            && let Some(parts) = form.split(version)
        {
            for (name, value) in parts {
                text = text.replace(&format!("{{{name}}}"), value);
            }
        }
        text
    }

    /// The `Info.plist` field with the version of an app.
    pub fn plst(&self) -> &str {
        self.main.plst.as_deref().unwrap_or(crate::apps::SHORT)
    }

    /// The command names the program puts in `bins/`.
    pub fn commands(&self) -> impl Iterator<Item = &String> {
        self.main.bins.iter().flat_map(|bin| match bin {
            Bin::Name(name) => vec![name],
            Bin::Pair(pair) => pair.keys().collect(),
        })
    }

    /// Load `<defs>/<name>.toml`.
    pub fn load(defs: &Path, name: &str) -> Result<Self> {
        Self::find(defs, name)?
            .with_context(|| format!("{name} is not in the registry\n{}", text::SEE_SEARCH))
    }

    /// Like `find`, for a step that can do without the definition: a bad one is a
    /// warning that ends with `skipped`, saying what is left out.
    pub fn find_or_warn(defs: &Path, name: &str, skipped: &str) -> Option<Self> {
        Self::find(defs, name).unwrap_or_else(|e| {
            warn!("{}\n{skipped}", told(&e));
            None
        })
    }

    /// Like `load`, but `None` when the registry has no such program.
    pub fn find(defs: &Path, name: &str) -> Result<Option<Self>> {
        check_name(name)?;
        let file = defs.join(format!("{name}.toml"));
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", show(&file))),
        };
        let (def, unknown) =
            Self::read(&text).with_context(|| format!("bad definition {}", show(&file)))?;
        warn_unknown(&file, &unknown);
        if def.main.name != name {
            bail!("{} says its name is `{}`", show(&file), def.main.name);
        }
        Ok(Some(def))
    }

    /// The entry for the platform boy is running on.
    pub fn current_plat(&self) -> Result<&Plat> {
        self.plat.get(platform_key()).with_context(|| {
            let name = &self.main.name;
            format!("{name} is not for this Mac\n{}", text::NO_RELEASE)
        })
    }

    /// `tags`, or `v{version}` when the definition does not say.
    pub fn tags(&self) -> &str {
        self.main.tags.as_deref().unwrap_or(DEFAULT_TAGS)
    }

    pub fn tag_pattern(&self) -> TagPattern {
        TagPattern::new(self.tags()).expect("validated in parse")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::from::Source;
    use crate::rels::Release;
    use crate::sums::Sums;

    pub(super) const JQ: &str = r#"
        [main]
        name = "jq"
        info = "JSON"
        repo = "jqlang/jq"
        tags = "jq-{version}"
        bins = ["jq"]

        [plat]
        macos-amd64 = { file = "jq-macos-amd64", path = "jq" }
        macos-arm64 = { file = "jq-macos-arm64", path = "jq" }
    "#;

    #[test]
    fn find_is_none_for_a_missing_definition_and_load_says_so() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Def::find(dir.path(), "jq").unwrap().is_none());
        let err = Def::load(dir.path(), "jq").unwrap_err();
        assert!(err.to_string().contains("not in the registry"));

        std::fs::write(dir.path().join("jq.toml"), JQ).unwrap();
        assert_eq!(
            Def::find(dir.path(), "jq").unwrap().unwrap().main.repo,
            "jqlang/jq"
        );
    }

    #[test]
    fn parses_a_definition() {
        let def = Def::parse(JQ).unwrap();
        assert_eq!(def.main.repo, "jqlang/jq");
        assert_eq!(def.plat["macos-amd64"].file, "jq-macos-amd64");
        assert!(def.main.sums.is_none());
    }

    #[test]
    fn tags_default_to_v_prefix() {
        let def = Def::parse(&JQ.replace("tags = \"jq-{version}\"", "")).unwrap();
        assert_eq!(def.tag_pattern().tag("1.2.3"), "v1.2.3");
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(Def::parse(&format!("{JQ}\nnope = 1")).is_err());
        // boy itself leaves unknown keys out and names them, nested ones too.
        let text = JQ.replace("tags =", "sum = \"SHA256SUMS\"\ntags =")
            + "\n[init]\nnote = \"hi\"\nnope = 1\n";
        let (def, unknown) = Def::read(&text).unwrap();
        assert_eq!(unknown, ["init.nope", "main.sum"]);
        assert!(def.main.sums.is_none());
        assert_eq!(def.init.unwrap().note.as_deref(), Some("hi"));
    }

    /// fzf: `v` only in the tag, its own platform names, `{version}` in the sums file name.
    #[test]
    fn fzf_definition_expands_tag_files_and_sums() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let def = Def::load(&dir, "fzf").unwrap();
        assert_eq!(def.tag_pattern().tag("0.75.0"), "v0.75.0");
        assert_eq!(def.tag_pattern().version("v0.75.0"), Some("0.75.0"));
        assert_eq!(
            expand(&def.plat["macos-amd64"].file, "0.75.0"),
            "fzf-0.75.0-darwin_amd64.tar.gz"
        );
        assert_eq!(
            expand(&def.plat["macos-arm64"].file, "0.75.0"),
            "fzf-0.75.0-darwin_arm64.tar.gz"
        );
        assert_eq!(
            expand(def.main.sums.as_ref().unwrap().template(), "0.75.0"),
            "fzf_0.75.0_checksums.txt"
        );
    }

    /// helix: no `v` in the tag, `.tar.xz`, the binary inside a versioned folder.
    #[test]
    fn helix_definition_expands_tag_and_paths() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let def = Def::load(&dir, "helix").unwrap();
        assert_eq!(def.tag_pattern().tag("25.07.1"), "25.07.1");
        let intel = &def.plat["macos-amd64"];
        assert_eq!(
            expand(&intel.file, "25.07.1"),
            "helix-25.07.1-x86_64-macos.tar.xz"
        );
        assert_eq!(
            expand(&intel.path, "25.07.1"),
            "helix-25.07.1-x86_64-macos/hx"
        );
        let arm = &def.plat["macos-arm64"];
        assert_eq!(
            expand(&arm.file, "25.07.1"),
            "helix-25.07.1-aarch64-macos.tar.xz"
        );
        assert_eq!(
            expand(&arm.path, "25.07.1"),
            "helix-25.07.1-aarch64-macos/hx"
        );
        assert!(def.main.sums.is_none(), "helix publishes no checksum file");
    }

    /// ripgrep-all: several commands from one release folder.
    #[test]
    fn ripgrep_all_definition_lists_every_command() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let def = Def::load(&dir, "ripgrep-all").unwrap();
        assert_eq!(
            def.commands().collect::<Vec<_>>(),
            ["rga", "rga-preproc", "rga-fzf", "rga-fzf-open"]
        );
        assert_eq!(def.tag_pattern().tag("0.10.10"), "v0.10.10");
        for (key, arch) in [("macos-amd64", "x86_64"), ("macos-arm64", "aarch64")] {
            let plat = &def.plat[key];
            assert_eq!(
                expand(&plat.file, "0.10.10"),
                format!("ripgrep_all-v0.10.10-{arch}-apple-darwin.tar.gz")
            );
            assert_eq!(
                expand(&plat.path, "0.10.10"),
                format!("ripgrep_all-v0.10.10-{arch}-apple-darwin/rga")
            );
        }
    }

    /// The tag and the Intel and arm64 `file` and `path` of definitions added together,
    /// checked against the names in their releases.
    #[test]
    fn registry_definitions_expand_to_the_release_names() {
        #[rustfmt::skip]
        let cases = [
            ("ripgrep", "16.0.0", "16.0.0",
             ("ripgrep-16.0.0-x86_64-apple-darwin.tar.gz", "ripgrep-16.0.0-x86_64-apple-darwin/rg"),
             ("ripgrep-16.0.0-aarch64-apple-darwin.tar.gz", "ripgrep-16.0.0-aarch64-apple-darwin/rg")),
            ("fd", "10.5.2", "v10.5.2",
             ("fd-v10.5.2-x86_64-apple-darwin.tar.gz", "fd-v10.5.2-x86_64-apple-darwin/fd"),
             ("fd-v10.5.2-aarch64-apple-darwin.tar.gz", "fd-v10.5.2-aarch64-apple-darwin/fd")),
            ("bat", "0.26.1", "v0.26.1",
             ("bat-v0.26.1-x86_64-apple-darwin.tar.gz", "bat-v0.26.1-x86_64-apple-darwin/bat"),
             ("bat-v0.26.1-aarch64-apple-darwin.tar.gz", "bat-v0.26.1-aarch64-apple-darwin/bat")),
            ("zoxide", "0.10.0", "v0.10.0",
             ("zoxide-0.10.0-x86_64-apple-darwin.tar.gz", "zoxide"),
             ("zoxide-0.10.0-aarch64-apple-darwin.tar.gz", "zoxide")),
            ("starship", "1.27.0", "v1.27.0",
             ("starship-x86_64-apple-darwin.tar.gz", "starship"),
             ("starship-aarch64-apple-darwin.tar.gz", "starship")),
            ("lazygit", "0.66.3", "v0.66.3",
             ("lazygit_0.66.3_darwin_x86_64.tar.gz", "lazygit"),
             ("lazygit_0.66.3_darwin_arm64.tar.gz", "lazygit")),
            ("yq", "4.54.3", "v4.54.3",
             ("yq_darwin_amd64", "yq"),
             ("yq_darwin_arm64", "yq")),
            ("gh", "2.106.0", "v2.106.0",
             ("gh_2.106.0_macOS_amd64.zip", "gh_2.106.0_macOS_amd64/bin/gh"),
             ("gh_2.106.0_macOS_arm64.zip", "gh_2.106.0_macOS_arm64/bin/gh")),
            ("neovim", "0.12.6", "v0.12.6",
             ("nvim-macos-x86_64.tar.gz", "nvim-macos-x86_64/bin/nvim"),
             ("nvim-macos-arm64.tar.gz", "nvim-macos-arm64/bin/nvim")),
            ("transmission", "4.1.5", "4.1.5",
             ("Transmission-4.1.5.dmg", "Transmission.app"),
             ("Transmission-4.1.5.dmg", "Transmission.app")),
            ("handy", "0.10.3", "v0.10.3",
             ("Handy_0.10.3_x64.dmg", "Handy.app"),
             ("Handy_0.10.3_aarch64.dmg", "Handy.app")),
            ("dbx", "0.6.83", "v0.6.83",
             ("DBX_0.6.83_x64.dmg", "DBX.app"),
             ("DBX_0.6.83_arm64.dmg", "DBX.app")),
            ("beekeeper", "6.3.5", "v6.3.5",
             ("Beekeeper-Studio-6.3.5.dmg", "Beekeeper Studio.app"),
             ("Beekeeper-Studio-6.3.5-arm64.dmg", "Beekeeper Studio.app")),
            ("telegram", "7.5.3", "v7.5.3",
             ("td-setup-mac-7.5.3.dmg", "Telegram.app"),
             ("td-setup-mac-7.5.3.dmg", "Telegram.app")),
        ];
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        for (name, version, tag, intel, arm) in cases {
            let def = Def::load(&dir, name).unwrap();
            assert_eq!(def.tag_pattern().tag(version), tag, "{name}");
            for (key, (file, path)) in [("macos-amd64", intel), ("macos-arm64", arm)] {
                let plat = &def.plat[key];
                assert_eq!(expand(&plat.file, version), file, "{name} {key}");
                assert_eq!(expand(&plat.path, version), path, "{name} {key}");
            }
        }
        for (name, sums) in [
            ("ripgrep", "{file}.sha256"),
            ("starship", "{file}.sha256"),
            ("yq", "checksums-bsd"),
            ("lazygit", "checksums.txt"),
            ("gh", "gh_2.106.0_checksums.txt"),
        ] {
            let def = Def::load(&dir, name).unwrap();
            assert_eq!(
                expand(def.main.sums.as_ref().unwrap().template(), "2.106.0"),
                sums
            );
        }
    }

    /// uv, bun and coursier: their tags, release names and checksum files.
    #[test]
    fn uv_bun_and_coursier_definitions_expand_to_the_release_names() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        for (name, version, tag, sums, intel, arm) in [
            (
                "uv",
                "0.13.10",
                "0.13.10",
                Some("{file}.sha256"),
                "uv-x86_64-apple-darwin.tar.gz",
                "uv-aarch64-apple-darwin.tar.gz",
            ),
            (
                "bun",
                "1.4.5",
                "bun-v1.4.5",
                Some("SHASUMS256.txt"),
                "bun-darwin-x64.zip",
                "bun-darwin-aarch64.zip",
            ),
            (
                "coursier",
                "2.1.27",
                "v2.1.27",
                None,
                "cs-x86_64-apple-darwin-sdk.zip",
                "cs-aarch64-apple-darwin-sdk.zip",
            ),
        ] {
            let def = Def::load(&dir, name).unwrap();
            assert_eq!(def.tag_pattern().tag(version), tag, "{name}");
            assert_eq!(def.main.sums.as_ref().map(|s| s.template()), sums, "{name}");
            assert_eq!(def.plat["macos-amd64"].file, intel);
            assert_eq!(def.plat["macos-arm64"].file, arm);
        }
    }

    /// sbt and the Scala tools: their tags, release names, paths and checksum files.
    #[test]
    fn scala_tool_definitions_expand_to_the_release_names() {
        #[rustfmt::skip]
        let cases = [
            ("sbt", "2.1.1", "v2.1.1", Some("{file}.sha256"),
             ("sbt-2.1.1.tgz", "sbt/bin/sbt"),
             ("sbt-2.1.1.tgz", "sbt/bin/sbt")),
            ("scala", "3.10.1", "3.10.1", Some("{file}.sha256"),
             ("scala3-3.10.1-x86_64-apple-darwin.tar.gz", "scala3-3.10.1-x86_64-apple-darwin/bin/scala"),
             ("scala3-3.10.1-aarch64-apple-darwin.tar.gz", "scala3-3.10.1-aarch64-apple-darwin/bin/scala")),
            ("scala-cli", "1.19.0", "v1.19.0", None,
             ("scala-cli-x86_64-apple-darwin-sdk.zip", "scala-cli-x86_64-apple-darwin-sdk/bin/scala-cli"),
             ("scala-cli-aarch64-apple-darwin-sdk.zip", "scala-cli-aarch64-apple-darwin-sdk/bin/scala-cli")),
            ("scalafmt", "3.11.5", "v3.11.5", None,
             ("scalafmt-x86_64-apple-darwin.zip", "scalafmt"),
             ("scalafmt-aarch64-apple-darwin.zip", "scalafmt")),
        ];
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        for (name, version, tag, sums, intel, arm) in cases {
            let def = Def::load(&dir, name).unwrap();
            assert_eq!(def.tag_pattern().tag(version), tag, "{name}");
            assert_eq!(def.main.sums.as_ref().map(|s| s.template()), sums, "{name}");
            for (key, (file, path)) in [("macos-amd64", intel), ("macos-arm64", arm)] {
                let plat = &def.plat[key];
                assert_eq!(expand(&plat.file, version), file, "{name} {key}");
                assert_eq!(expand(&plat.path, version), path, "{name} {key}");
            }
        }
    }

    /// Ammonite names its release files by Scala version, then its own version.
    #[test]
    fn amm_definition_picks_the_scala_3_8_build() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let def = Def::load(&dir, "amm").unwrap();
        assert_eq!(def.tag_pattern().tag("3.0.9"), "3.0.9");
        assert!(
            def.main.sums.is_none(),
            "Ammonite publishes no checksum file"
        );
        for key in ["macos-amd64", "macos-arm64"] {
            let plat = &def.plat[key];
            assert_eq!(expand(&plat.file, "3.0.9"), "3.8-3.0.9", "{key}");
            assert_eq!(plat.path, "amm", "{key}");
        }
    }

    /// sbtn ships one universal macOS archive.
    #[test]
    fn sbtn_definition_uses_the_universal_archive() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let def = Def::load(&dir, "sbtn").unwrap();
        assert_eq!(def.tag_pattern().tag("2.1.1"), "v2.1.1");
        assert!(def.main.sums.is_none(), "sbtn publishes no checksum file");
        for key in ["macos-amd64", "macos-arm64"] {
            let plat = &def.plat[key];
            assert_eq!(
                expand(&plat.file, "2.1.1"),
                "sbtn-universal-apple-darwin-2.1.1.tar.gz",
                "{key}"
            );
            assert_eq!(plat.path, "sbtn", "{key}");
        }
    }

    /// Oracle JDK: `[vers]` gives the version, which is in the file and folder names.
    #[test]
    fn jdk_definition_expands_to_the_oracle_names() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let def = Def::load(&dir, "jdk").unwrap();
        assert!(matches!(Source::of(&def), Source::Site(_)));
        assert_eq!(
            def.main.sums.as_ref().map(|s| s.template()),
            Some("{file}.sha256")
        );
        for (key, arch) in [("macos-amd64", "x64"), ("macos-arm64", "aarch64")] {
            let plat = &def.plat[key];
            assert_eq!(
                expand(&plat.file, "27.0.1.1"),
                format!("jdk-27.0.1.1_macos-{arch}_bin.tar.gz")
            );
            assert_eq!(
                expand(&plat.path, "27.0.1.1"),
                "jdk-27.0.1.1.jdk/Contents/Home/bin/java"
            );
        }
    }

    /// python-build-standalone: the query of the registry's own file finds the highest
    /// 3.15 of each platform, and skips pre-releases and other series and files.
    #[test]
    fn python_definition_finds_the_version_of_each_platform() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let def = Def::load(&dir, "python").unwrap();
        let page_of = &def.vers.as_ref().unwrap().page;
        let list = |names: &[&str]| {
            names
                .iter()
                .map(|name| format!("aa  cpython-{name}.tar.gz\n"))
                .collect::<String>()
        };
        let page = list(&[
            "3.14.11+20261215-x86_64-apple-darwin-install_only",
            "3.15.9+20261215-x86_64-apple-darwin-install_only",
            "3.15.10+20261215-x86_64-apple-darwin-install_only",
            "3.15.11+20261215-x86_64-apple-darwin-install_only_stripped",
            "3.15.12rc1+20261215-x86_64-apple-darwin-install_only",
            "3.15.8+20261215-aarch64-apple-darwin-install_only",
            "3.16.0a3+20261215-x86_64-apple-darwin-install_only",
        ]);
        for (key, version) in [
            ("macos-amd64", "3.15.10+20261215"),
            ("macos-arm64", "3.15.8+20261215"),
        ] {
            let file = &def.plat[key].file;
            let run = |page: &str| page_of.value(page, &[("$part", ""), ("$file", file)]);
            assert_eq!(run(&page).unwrap(), version, "{key}");
            assert!(run(&list(&["3.16.0+20261215-x"])).is_err(), "{key}");
        }
        let link = def.expand(def.main.site.as_ref().unwrap(), "3.15.10+20261215");
        assert!(link.ends_with("/download/20261215/{file}"), "{link}");
    }

    pub(super) const JDK_NEW: &str = r#"
        [main]
        name = "jdk"
        info = "Oracle Java Development Kit"
        bins = ["java"]
        site = "https://download.oracle.com/java/27/archive/{file}"
        sums = "{file}.sha256"

        [vers]
        json = "https://java.oraclecloud.com/javaVersions"
        pick = '.items[] | select(.jdkVersion == "27") | .latestReleaseVersion'

        [plat]
        macos-amd64 = { file = "jdk-{version}_macos-x64_bin.tar.gz", path = "jdk-{version}.jdk/Contents/Home/bin/java" }
    "#;

    pub(super) const PYTHON_NEW: &str = r#"
        [main]
        name = "python"
        info = "Python"
        bins = ["python3"]
        site = "https://github.com/astral-sh/python-build-standalone/releases/download/{build}/{file}"
        sums = "SHA256SUMS"

        [vers]
        text = "https://github.com/astral-sh/python-build-standalone/releases/latest/download/SHA256SUMS"
        pick = 'split("\n")[0]'
        form = "{python}+{build}"

        [plat]
        macos-amd64 = { file = "cpython-{version}-x86_64-apple-darwin-install_only.tar.gz", path = "python/bin/python3" }
    "#;

    #[test]
    fn reads_a_version_from_a_site() {
        let jdk = Def::parse(JDK_NEW).unwrap();
        assert!(matches!(Source::of(&jdk), Source::Site(_)));
        assert_eq!(jdk.main.repo, "");
        assert_eq!(
            Release::of(&jdk, "27.0.1.1").unwrap().link,
            "https://download.oracle.com/java/27/archive/jdk-27.0.1.1_macos-x64_bin.tar.gz"
        );

        let python = Def::parse(PYTHON_NEW).unwrap();
        let version = "3.15.3+20261215";
        let release = Release::of(&python, version).unwrap();
        let file = &release.file;
        assert_eq!(
            file,
            "cpython-3.15.3+20261215-x86_64-apple-darwin-install_only.tar.gz"
        );
        assert_eq!(
            release.link,
            format!(
                "https://github.com/astral-sh/python-build-standalone/releases/download/20261215/{file}"
            )
        );
        assert_eq!(
            python.expand("{python} {build} {other}", version),
            "3.15.3 20261215 {other}"
        );
        // A version that does not fit `form` is left alone; `from::release` refuses it.
        assert_eq!(python.expand("{build}", "3.15.3"), "{build}");
    }

    pub(super) const CLAUDE_NEW: &str = r#"
        [main]
        name = "claude"
        info = "Claude Code"
        bins = ["claude"]
        site = "https://downloads.claude.ai/claude-code-releases/{version}/{part}/claude"
        sums = { json = "https://downloads.claude.ai/claude-code-releases/{version}/manifest.json", pick = '.platforms[$part].checksum' }

        [vers]
        text = "https://downloads.claude.ai/claude-code-releases/stable"

        [plat]
        macos-amd64 = { part = "darwin-x64", file = "claude", path = "claude" }
    "#;

    #[test]
    fn reads_a_checksum_table() {
        let def = Def::parse(CLAUDE_NEW).unwrap();
        let Some(Sums::Page(page)) = &def.main.sums else {
            panic!("not a table: {:?}", def.main.sums);
        };
        let body = r#"{"platforms": {"darwin-x64": {"checksum": "ab"}}}"#;
        assert_eq!(page.value(body, &[("$part", "darwin-x64")]).unwrap(), "ab");
        // The link needs no `{file}`: the table names its own file.
        assert!(!def.main.site.as_deref().unwrap().contains("{file}"));
        // `{part}` only in the checksum link is still a use of `part`.
        let only_sums = CLAUDE_NEW
            .replace("{version}/{part}/claude\"", "{version}/claude\"")
            .replace("{version}/manifest", "{version}/{part}/manifest");
        Def::parse(&only_sums).unwrap();
    }

    pub(super) const CODE: &str = r#"
        [main]
        name = "code"
        info = "Editor"
        repo = "a/code"
        kind = "app"
        site = "https://example.org/{version}/{part}/stable"

        [plat]
        macos-amd64 = { part = "x64-dmg", file = "Code-x64.dmg", path = "Code.app" }
        macos-arm64 = { part = "arm64-dmg", file = "Code-arm64.dmg", path = "Code.app" }
    "#;

    #[test]
    fn reads_the_form_with_main() {
        let def = Def::parse(CODE).unwrap();
        assert_eq!(def.main.name, "code");
        assert!(matches!(Source::of(&def), Source::Github));
        assert_eq!(def.plat["macos-arm64"].part.as_deref(), Some("arm64-dmg"));

        let err = Def::parse(&CODE.replace("info = \"Editor\"", "")).unwrap_err();
        assert!(err.to_string().contains("missing field `info`"), "{err}");

        // Every key is in a table: one outside is left out and named.
        let (_, unknown) = Def::read(&("tags = \"x\"\n".to_string() + CODE)).unwrap();
        assert_eq!(unknown, ["tags"]);
        let (_, unknown) = Def::read(&CODE.replace("kind", "sum = \"x\"\nkind")).unwrap();
        assert_eq!(unknown, ["main.sum"]);

        // As boy 0.8.8 and older wrote it.
        let err = Def::parse(&CODE.replace("[main]", "")).unwrap_err();
        assert!(err.to_string().contains("missing field `main`"), "{err}");
    }

    pub(super) const ZED: &str = r#"
        [main]
        name = "zed"
        info = "Editor"
        repo = "zed-industries/zed"
        kind = "app"
        bins = [{ zed = "Contents/MacOS/cli" }]

        [plat]
        macos-amd64 = { file = "Zed-x86_64.dmg", path = "Zed.app" }
        macos-arm64 = { file = "Zed-aarch64.dmg", path = "Zed.app" }
    "#;

    #[test]
    fn parses_an_app() {
        let def = Def::parse(ZED).unwrap();
        assert_eq!(def.main.kind, Kind::App);
        assert_eq!(def.commands().collect::<Vec<_>>(), ["zed"]);
    }

    #[test]
    fn a_program_is_a_command_line_one_that_boy_updates_unless_it_says_otherwise() {
        let def = Def::parse(JQ).unwrap();
        assert_eq!(def.main.kind, Kind::Cli);
        assert_eq!(def.commands().collect::<Vec<_>>(), ["jq"]);
    }

    #[test]
    fn an_app_may_come_in_a_zip_and_name_its_version_field() {
        let def = Def::parse(&ZED.replace("Zed-x86_64.dmg", "Zed-x86_64.zip")).unwrap();
        assert_eq!(def.plst(), "CFBundleShortVersionString");
        let def = Def::parse(&ZED.replace(
            "kind = \"app\"",
            "kind = \"app\"\nplst = \"CFBundleVersion\"",
        ))
        .unwrap();
        assert_eq!(def.plst(), "CFBundleVersion");
        let err = Def::parse(&JQ.replace("bins =", "plst = \"CFBundleVersion\"\nbins ="))
            .unwrap_err()
            .to_string();
        assert!(err.contains("only for an app"), "{err}");
    }

    /// A definition with two commands and the `[init]` table `init`.
    pub(super) fn with_init(init: &str) -> Result<Def> {
        Def::parse(&format!(
            "[main]\nname = \"x\"\ninfo = \"x\"\nrepo = \"a/b\"\nbins = [\"x\", \"xx\"]\n\
             [init]\n{init}\n[plat]\n"
        ))
    }

    #[test]
    fn parses_the_traces_of_a_program() {
        let with = |data: &str| Def::parse(&format!("{JQ}\n[data]\n{data}"));
        let def = with("dirs = [\"~/.config/jq\", \"~/Library/Logs/jq\"]").unwrap();
        assert_eq!(def.data.unwrap().dirs.len(), 2);
        assert!(Def::parse(JQ).unwrap().data.is_none());
        for bad in [
            "dirs = []",
            "dirs = [\"/etc/jq\"]",
            "dirs = [\"~/Library\"]",
            "dirs = [\"~/a/../b\"]",
            "dirs = [\"~/a/*\"]",
            "dirs = [\"$HOME/a/b\"]",
            "dirz = [\"~/a/b\"]",
        ] {
            assert!(with(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn an_app_may_list_traces_too() {
        let text = format!("{ZED}\n[data]\ndirs = [\"~/.config/zed\"]\n");
        assert!(Def::parse(&text).unwrap().data.is_some());
    }

    #[test]
    fn parses_shell_setup() {
        let def = with_init(
            "home = \"jdk-{version}.jdk/Contents/Home\"\n\
             envs = { JAVA_HOME = \"{home}\", _X2 = \"{home}/lib\" }\n\
             path = [\"~/.x/bin\", \"~/Library/Application Support/X/bin\"]\n\
             eval = \"x init {shell} --cmd=cd\"\nnote = \"open a new terminal\"",
        )
        .unwrap();
        let init = def.init.unwrap();
        assert_eq!(init.envs["JAVA_HOME"], "{home}");
        assert_eq!(
            init.path,
            ["~/.x/bin", "~/Library/Application Support/X/bin"]
        );
        assert_eq!(init.eval.as_deref(), Some("x init {shell} --cmd=cd"));
        // The other command and `{shell}` inside a word, as fzf needs.
        with_init("eval = \"xx --{shell}\"").unwrap();
        assert!(Def::parse(JQ).unwrap().init.is_none());
    }
}
