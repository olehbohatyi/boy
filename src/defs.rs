//! Program definitions from the registry (`defs/<name>.toml`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::sums::Sums;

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
    /// The source of a program in the old form that is not from GitHub.
    pub from: Option<String>,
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
        eprintln!(
            "warning: {}: unknown key `{key}`, ignored (check the spelling, or update boy with `boy u boy`)",
            file.display()
        );
    }
}

/// Whether `path` is a plain relative path, which stays inside the folder it is
/// joined to: not empty, not absolute, no `.` or `..`.
pub fn is_inside(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

impl Init {
    /// Everything here ends up in a shell file, so only plain text gets through.
    fn check(&self, bins: &[String]) -> Result<()> {
        if let Some(home) = &self.home {
            let rest = home.replace("{version}", "0");
            if !is_inside(&rest) || rest.contains(['{', '}']) {
                bail!("`home` must be a folder inside the package, not `{home}` (check `home`)");
            }
        }
        for (name, value) in &self.envs {
            let shell_name = !name.starts_with(|c: char| c.is_ascii_digit())
                && !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !shell_name || name == "PATH" {
                bail!("`{name}` cannot be set as a variable (check `envs`)");
            }
            let rest = value.replace("{home}", "");
            let shell_syntax =
                |c: char| c.is_control() || matches!(c, '"' | '$' | '`' | '\\' | '{' | '}');
            if rest.contains(shell_syntax) {
                bail!("`{name}` must be plain text, with `{{home}}` only (check `envs`)");
            }
        }
        if let Some(eval) = &self.eval {
            let mut words = eval.split(' ').filter(|w| !w.is_empty());
            let first = words.next().unwrap_or("");
            let plain_name = first
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
            if !plain_name || !bins.iter().any(|b| b == first) {
                bail!(
                    "`eval` must start with one of the program's `bins`: `{eval}` (check `eval`)"
                );
            }
            let plain = |w: &str| {
                w.replace("{shell}", "")
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_./=:,+@".contains(&b))
            };
            if !words.all(plain) {
                bail!("`eval` must be plain words, with `{{shell}}` only: `{eval}` (check `eval`)");
            }
        }
        Ok(())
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
        let table: toml::Table = toml::from_str(text)?;
        let def: Def = if table.contains_key("main") {
            // From the text, so that an error names the line.
            serde_ignored::deserialize(toml::Deserializer::parse(text)?, &mut note)?
        } else {
            let def = serde_ignored::deserialize(from_old_form(table)?, &mut note)?;
            // The old form has no `[main]`: name the key as it is in the file.
            for key in &mut unknown {
                *key = key.trim_start_matches("main.").to_string();
            }
            def
        };
        def.check_bins()?;
        match def.main.kind {
            Kind::Cli => def.check_cli()?,
            Kind::App => def.check_app()?,
        }
        if let Some(data) = &def.data {
            data.check()?;
        }
        TagPattern::new(def.tags())?;
        def.check_vers()?;
        def.check_site()?;
        def.check_sums()?;
        Ok((def, unknown))
    }

    /// The version comes from GitHub (`repo`) or from `[vers]`, not both.
    fn check_vers(&self) -> Result<()> {
        let Some(vers) = &self.vers else {
            if self.main.repo.is_empty() {
                bail!(
                    "`repo` is missing: the version comes from `repo`, or from `[vers]` (check `repo`)"
                );
            }
            return Ok(());
        };
        vers.check()?;
        if self.main.from.is_some() {
            bail!("`[vers]` is not used with `from` (check `from`)");
        }
        if !self.main.repo.is_empty() {
            bail!(
                "`repo` is not used with `[vers]`: the version comes from `[vers]` (check `repo`)"
            );
        }
        if self.main.tags.is_some() {
            bail!("`tags` is not used with `[vers]`: its query gives the version (check `tags`)");
        }
        if self.main.site.is_none() {
            bail!("`[vers]` needs `site` in `[main]`, the download link (check `site`)");
        }
        Ok(())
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

    /// `site` is the whole link: it must lead to the asked version, and every placeholder
    /// in it must have a value on every platform.
    fn check_site(&self) -> Result<()> {
        let site = self.main.site.as_deref().unwrap_or_default();
        let sums_part = matches!(&self.main.sums, Some(Sums::Json(j)) if j.site.contains("{part}"));
        for (key, plat) in &self.plat {
            match &plat.part {
                Some(_) if !site.contains("{part}") && !sums_part => {
                    bail!("`part` of `{key}` is not used: `site` has no `{{part}}` (check `site`)")
                }
                Some(part) if part.is_empty() || part.contains(['{', '}']) => {
                    bail!("`part` must be plain text, not `{part}` (check `part`)")
                }
                None if site.contains("{part}") => {
                    bail!("`site` uses `{{part}}`, but `{key}` has no `part` (check `part`)")
                }
                _ => {}
            }
        }
        if self.main.site.is_none() {
            return Ok(());
        }
        if !self.is_github() {
            bail!("`site` is only for programs from GitHub (check `from`)");
        }
        if !site.starts_with("https://") {
            bail!("`site` must start with `https://`, not `{site}` (check `site`)");
        }
        let parts = self.parts();
        let known = ["version", "part", "file"].iter().chain(&parts);
        let rest = known.clone().fold(site.to_string(), |rest, name| {
            rest.replace(&format!("{{{name}}}"), "")
        });
        if rest.contains(['{', '}']) {
            let known: Vec<String> = known.map(|name| format!("`{{{name}}}`")).collect();
            bail!(
                "`site` may use only {}: `{site}` (check `site`)",
                known.join(", ")
            );
        }
        let versioned = |plat: &Plat| site.contains("{file}") && plat.file.contains("{version}");
        let all_parts = !parts.is_empty()
            && parts
                .iter()
                .all(|name| site.contains(&format!("{{{name}}}")));
        if !site.contains("{version}") && !all_parts && !self.plat.values().all(versioned) {
            bail!("the link has no version: `{site}` needs `{{version}}` (check `site`)");
        }
        let named = matches!(self.main.sums, Some(ref s) if !matches!(s, Sums::Json(_)));
        if named && !site.contains("{file}") {
            bail!("`sums` needs `{{file}}` in `site` to find the checksum file (check `sums`)");
        }
        Ok(())
    }

    /// `sums = { site, pick }`: a whole `https://` link with known placeholders, and a
    /// query that compiles, so a typo is seen when the definition is read.
    fn check_sums(&self) -> Result<()> {
        let Some(Sums::Json(json)) = &self.main.sums else {
            return Ok(());
        };
        let site = &json.site;
        if !site.starts_with("https://") {
            bail!("`site` of `sums` must start with `https://`, not `{site}` (check `sums`)");
        }
        let parts = self.parts();
        let known = ["version", "part", "file"].iter().chain(&parts);
        let rest = known.clone().fold(site.to_string(), |rest, name| {
            rest.replace(&format!("{{{name}}}"), "")
        });
        if rest.contains(['{', '}']) {
            let known: Vec<String> = known.map(|name| format!("`{{{name}}}`")).collect();
            bail!(
                "`site` of `sums` may use only {}: `{site}` (check `sums`)",
                known.join(", ")
            );
        }
        if site.contains("{part}")
            && let Some((key, _)) = self.plat.iter().find(|(_, plat)| plat.part.is_none())
        {
            bail!("`sums` uses `{{part}}`, but `{key}` has no `part` (check `part`)");
        }
        crate::pick::check(&json.pick, &crate::sums::VARS).context("check `sums` pick")?;
        Ok(())
    }

    /// Whether the version comes from GitHub, which needs no `from`.
    pub fn is_github(&self) -> bool {
        matches!(self.main.from.as_deref(), None | Some("github"))
    }

    fn check_cli(&self) -> Result<()> {
        if self.main.bins.is_empty() {
            bail!("`bins` is empty");
        }
        if let Some(init) = &self.init {
            let commands: Vec<String> = self.commands().cloned().collect();
            init.check(&commands)?;
        }
        if let Some(plat) = self.plat.values().find(|p| p.file.ends_with(".dmg")) {
            bail!(
                "`{}` needs `kind = \"app\"`: boy opens a .dmg only for an app (check `file`)",
                plat.file
            );
        }
        if self.main.plst.is_some() {
            bail!("`plst` is only for an app (check `plst`)");
        }
        Ok(())
    }

    /// The `Info.plist` field with the version of an app.
    pub fn plst(&self) -> &str {
        self.main.plst.as_deref().unwrap_or(crate::apps::SHORT)
    }

    fn check_app(&self) -> Result<()> {
        if self.main.bins.iter().any(|b| matches!(b, Bin::Name(_))) {
            bail!(
                "an app names its commands as pairs, such as `{{ zed = \"Contents/MacOS/cli\" }}` (check `bins`)"
            );
        }
        if self.init.is_some() {
            bail!("an app has no `[init]` (check `init`)");
        }
        // A plain field name: PlistBuddy reads `:` as a step into a dictionary.
        if let Some(plst) = &self.main.plst
            && (plst.is_empty() || !plst.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            bail!(
                "`plst` must be the name of an Info.plist field, such as `CFBundleVersion`, not `{plst}` (check `plst`)"
            );
        }
        for plat in self.plat.values() {
            if !plat.file.ends_with(".dmg") && !plat.file.ends_with(".zip") {
                bail!(
                    "the `file` of an app must be a .dmg or a .zip, not `{}`",
                    plat.file
                );
            }
            let plain = !plat.path.contains('/') && !plat.path.starts_with('.');
            if !plain || !plat.path.ends_with(".app") {
                bail!(
                    "the `path` of an app must be a name such as `Zed.app`, not `{}`",
                    plat.path
                );
            }
        }
        Ok(())
    }

    /// Every command has a plain name and appears once; a pair names one command and a
    /// file inside the package.
    fn check_bins(&self) -> Result<()> {
        for bin in &self.main.bins {
            let Bin::Pair(pair) = bin else {
                continue;
            };
            if pair.len() != 1 {
                bail!(
                    "a pair in `bins` names one command, such as `{{ zed = \"Contents/MacOS/cli\" }}` (check `bins`)"
                );
            }
            for file in pair.values() {
                if !is_inside(file) {
                    bail!("`{file}` must be a path inside the package (check `bins`)");
                }
            }
        }
        let mut seen = BTreeSet::new();
        for name in self.commands() {
            if check_name(name).is_err() {
                bail!("`{name}` is not a valid command name (check `bins`)");
            }
            if !seen.insert(name) {
                bail!("`{name}` is in `bins` twice (check `bins`)");
            }
        }
        Ok(())
    }

    /// The command names the program puts in `bins/`.
    pub fn commands(&self) -> impl Iterator<Item = &String> {
        self.main.bins.iter().flat_map(|bin| match bin {
            Bin::Name(name) => vec![name],
            Bin::Pair(pair) => pair.keys().collect(),
        })
    }

    /// Each command with its file inside the package. A pair says where the file is. A
    /// name lies next to `exe`, the expanded `path`, and is `exe` itself when it is the only
    /// name, so a single command may have another file name.
    pub fn files(&self, exe: &Path) -> Vec<(String, PathBuf)> {
        let names = self
            .main
            .bins
            .iter()
            .filter(|b| matches!(b, Bin::Name(_)))
            .count();
        self.main
            .bins
            .iter()
            .flat_map(|bin| match bin {
                Bin::Name(name) if names == 1 => vec![(name.clone(), exe.to_path_buf())],
                Bin::Name(name) => vec![(name.clone(), exe.with_file_name(name))],
                Bin::Pair(pair) => pair
                    .iter()
                    .map(|(name, file)| (name.clone(), PathBuf::from(file)))
                    .collect(),
            })
            .collect()
    }

    /// Load `<defs>/<name>.toml`.
    pub fn load(defs: &Path, name: &str) -> Result<Self> {
        Self::find(defs, name)?.with_context(|| format!("`{name}` is not in the registry"))
    }

    /// Like `find`, for a step that can do without the definition: a bad one is a
    /// warning that ends with `skipped`, saying what is left out.
    pub fn find_or_warn(defs: &Path, name: &str, skipped: &str) -> Option<Self> {
        Self::find(defs, name).unwrap_or_else(|e| {
            eprintln!("warning: {e:#}; {skipped}");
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
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", file.display())),
        };
        let (def, unknown) =
            Self::read(&text).with_context(|| format!("bad definition {}", file.display()))?;
        warn_unknown(&file, &unknown);
        if def.main.name != name {
            bail!("{} says its name is `{}`", file.display(), def.main.name);
        }
        Ok(Some(def))
    }

    /// The entry for the platform boy is running on.
    pub fn current_plat(&self) -> Result<&Plat> {
        let key = platform_key();
        self.plat.get(key).with_context(|| {
            let have: Vec<&str> = self.plat.keys().map(String::as_str).collect();
            format!(
                "`{}` is not available for this system ({key}); it has releases for {}",
                self.main.name,
                have.join(", ")
            )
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

/// A definition as boy 0.8.8 and older wrote it, turned into today's form: its `[main]`
/// keys were outside a table, the platforms had other names, and `site` was a folder.
/// Goes away with the first boy after the registry has moved (PRD section 6.2).
fn from_old_form(old: toml::Table) -> Result<toml::Table> {
    let mut main = toml::Table::new();
    let mut new = toml::Table::new();
    for (key, value) in old {
        match (key.as_str(), value) {
            ("plat", toml::Value::Table(plats)) => {
                let plats: toml::Table = plats
                    .into_iter()
                    .map(|(key, plat)| (new_platform(&key), plat))
                    .collect();
                new.insert(key, plats.into());
            }
            ("site", toml::Value::String(site)) => {
                if site.replace("{version}", "").contains(['{', '}']) {
                    bail!(
                        "without `[main]`, `site` may use only `{{version}}`: `{site}` (check `site`)"
                    );
                }
                let site = format!("{}/{{file}}", site.trim_end_matches('/'));
                main.insert(key, site.into());
            }
            (_, value @ toml::Value::Table(_)) => {
                new.insert(key, value);
            }
            (_, value) => {
                main.insert(key, value);
            }
        }
    }
    main.entry("info").or_insert_with(|| "".into());
    new.insert("main".into(), main.into());
    Ok(new)
}

fn new_platform(old: &str) -> String {
    match old {
        "macos-x86_64" => "macos-amd64".into(),
        "macos-aarch64" => "macos-arm64".into(),
        other => other.into(),
    }
}

/// The link in `pkgs/<name>/` into the installed version; a version cannot have this name.
pub const HOME: &str = "home";

/// A version from the command line becomes part of a URL and a folder name.
pub fn check_version(version: &str) -> Result<()> {
    let plain = !version.is_empty()
        && !version.starts_with('.')
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b));
    if !plain || version == HOME {
        bail!("`{version}` is not a valid version");
    }
    Ok(())
}

/// A package name becomes a file and folder name, so it must not contain a path.
pub fn check_name(name: &str) -> Result<()> {
    let plain = !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    if !plain {
        bail!("`{name}` is not a valid package name");
    }
    Ok(())
}

/// `macos-amd64`, `macos-arm64`, ...
pub fn platform_key() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "x86_64") => "macos-amd64",
        ("macos", "aarch64") => "macos-arm64",
        ("linux", "x86_64") => "linux-amd64",
        ("linux", "aarch64") => "linux-arm64",
        _ => "unsupported",
    }
}

/// Replace `{version}` in a definition string.
pub fn expand(template: &str, version: &str) -> String {
    template.replace("{version}", version)
}

/// Compare two versions made of numbers and dots, such as `1.33.0` and `1.4`; a missing
/// part counts as 0. `None` when either has anything else in it, such as `1.0-pre`:
/// boy does not guess which of those is newer.
pub fn compare_versions(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let parts = |v: &str| -> Option<Vec<u64>> {
        v.split('.')
            .map(|p| {
                (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| p.parse().ok())
                    .flatten()
            })
            .collect()
    };
    let (mut a, mut b) = (parts(a)?, parts(b)?);
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    Some(a.cmp(&b))
}

/// A tag pattern such as `v{version}` or `jq-{version}`.
#[derive(Debug, Clone, PartialEq)]
pub struct TagPattern {
    prefix: String,
    suffix: String,
}

impl TagPattern {
    pub fn new(pattern: &str) -> Result<Self> {
        match pattern.split_once("{version}") {
            Some((prefix, suffix)) if !suffix.contains("{version}") => Ok(Self {
                prefix: prefix.into(),
                suffix: suffix.into(),
            }),
            _ => bail!("`tags` must contain `{{version}}` exactly once: `{pattern}`"),
        }
    }

    pub fn tag(&self, version: &str) -> String {
        format!("{}{version}{}", self.prefix, self.suffix)
    }

    pub fn version<'a>(&self, tag: &'a str) -> Option<&'a str> {
        tag.strip_prefix(self.prefix.as_str())?
            .strip_suffix(self.suffix.as_str())
            .filter(|v| !v.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JQ: &str = r#"
        name = "jq"
        from = "github"
        repo = "jqlang/jq"
        tags = "jq-{version}"
        bins = ["jq"]

        [plat]
        macos-x86_64  = { file = "jq-macos-amd64", path = "jq" }
        macos-aarch64 = { file = "jq-macos-arm64", path = "jq" }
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
    fn compares_versions_of_numbers_and_dots_only() {
        use std::cmp::Ordering::*;
        assert_eq!(compare_versions("1.33.0", "1.33.0"), Some(Equal));
        assert_eq!(compare_versions("1.4", "1.4.0"), Some(Equal));
        assert_eq!(compare_versions("1.10.0", "1.9.9"), Some(Greater));
        assert_eq!(compare_versions("4.1.5", "4.2"), Some(Less));
        for odd in ["1.0-pre", "", "1..2", "v1.0", "1.0 "] {
            assert_eq!(compare_versions(odd, "1.0"), None, "{odd:?}");
            assert_eq!(compare_versions("1.0", odd), None, "{odd:?}");
        }
    }

    #[test]
    fn checks_versions() {
        for ok in ["1.7.1", "2.0.0-rc.1", "1.0+build"] {
            assert!(check_version(ok).is_ok(), "{ok}");
        }
        for bad in ["", "../1", "1/2", ".1", "1 2"] {
            assert!(check_version(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rejects_names_with_paths() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["../x", "a/b", ".hidden", ""] {
            let err = Def::load(dir.path(), bad).unwrap_err();
            assert!(
                err.to_string().contains("not a valid package name"),
                "{bad}"
            );
        }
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
        assert_eq!(unknown, ["init.nope", "sum"]);
        assert!(def.main.sums.is_none());
        assert_eq!(def.init.unwrap().note.as_deref(), Some("hi"));
    }

    #[test]
    fn tag_pattern_round_trip() {
        let p = TagPattern::new("jq-{version}").unwrap();
        assert_eq!(p.tag("1.8.2"), "jq-1.8.2");
        assert_eq!(p.version("jq-1.8.2"), Some("1.8.2"));
        assert_eq!(p.version("v1.8.2"), None);
        assert_eq!(p.version("jq-"), None);
    }

    #[test]
    fn tag_pattern_without_prefix() {
        let p = TagPattern::new("{version}").unwrap();
        assert_eq!(p.version("1.59.0"), Some("1.59.0"));
    }

    #[test]
    fn tag_pattern_needs_exactly_one_placeholder() {
        assert!(TagPattern::new("v1").is_err());
        assert!(TagPattern::new("{version}-{version}").is_err());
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
        assert_eq!(
            crate::from::Source::of(&def).unwrap(),
            crate::from::Source::Site
        );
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
        let pick = def.vers.as_ref().unwrap().pick.as_deref().unwrap();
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
            let run = |page: &str| crate::pick::run(pick, page, &[("$part", ""), ("$file", file)]);
            assert_eq!(run(&page).unwrap(), version, "{key}");
            assert!(run(&list(&["3.16.0+20261215-x"])).is_err(), "{key}");
        }
        let link = def.expand(def.main.site.as_ref().unwrap(), "3.15.10+20261215");
        assert!(link.ends_with("/download/20261215/{file}"), "{link}");
    }

    const JDK_NEW: &str = r#"
        [main]
        name = "jdk"
        info = "Oracle Java Development Kit"
        bins = ["java"]
        site = "https://download.oracle.com/java/27/archive/{file}"
        sums = "{file}.sha256"

        [vers]
        site = "https://java.oraclecloud.com/javaVersions"
        pick = '.items[] | select(.jdkVersion == "27") | .latestReleaseVersion'

        [plat]
        macos-amd64 = { file = "jdk-{version}_macos-x64_bin.tar.gz", path = "jdk-{version}.jdk/Contents/Home/bin/java" }
    "#;

    const PYTHON_NEW: &str = r#"
        [main]
        name = "python"
        info = "Python"
        bins = ["python3"]
        site = "https://github.com/astral-sh/python-build-standalone/releases/download/{build}/{file}"
        sums = "SHA256SUMS"

        [vers]
        site = "https://github.com/astral-sh/python-build-standalone/releases/latest/download/SHA256SUMS"
        pick = 'split("\n")[0]'
        form = "{python}+{build}"

        [plat]
        macos-amd64 = { file = "cpython-{version}-x86_64-apple-darwin-install_only.tar.gz", path = "python/bin/python3" }
    "#;

    #[test]
    fn reads_a_version_from_a_site() {
        let jdk = Def::parse(JDK_NEW).unwrap();
        assert_eq!(
            crate::from::Source::of(&jdk).unwrap(),
            crate::from::Source::Site
        );
        assert_eq!(jdk.main.repo, "");
        let file = jdk.expand(&jdk.plat["macos-amd64"].file, "27.0.1.1");
        assert_eq!(
            crate::from::Source::Site
                .url(&jdk, "27.0.1.1", &file)
                .unwrap(),
            "https://download.oracle.com/java/27/archive/jdk-27.0.1.1_macos-x64_bin.tar.gz"
        );

        let python = Def::parse(PYTHON_NEW).unwrap();
        let version = "3.15.3+20261215";
        let file = python.expand(&python.plat["macos-amd64"].file, version);
        assert_eq!(
            file,
            "cpython-3.15.3+20261215-x86_64-apple-darwin-install_only.tar.gz"
        );
        assert_eq!(
            crate::from::Source::Site
                .url(&python, version, &file)
                .unwrap(),
            format!(
                "https://github.com/astral-sh/python-build-standalone/releases/download/20261215/{file}"
            )
        );
        assert_eq!(
            python.expand("{python} {build} {other}", version),
            "3.15.3 20261215 {other}"
        );
        // A version that does not fit `form` is left alone; `pinned` refuses it first.
        assert_eq!(python.expand("{build}", "3.15.3"), "{build}");
    }

    const CLAUDE_NEW: &str = r#"
        [main]
        name = "claude"
        info = "Claude Code"
        bins = ["claude"]
        site = "https://downloads.claude.ai/claude-code-releases/{version}/{part}/claude"
        sums = { site = "https://downloads.claude.ai/claude-code-releases/{version}/manifest.json", pick = '.platforms[$part].checksum' }

        [vers]
        site = "https://downloads.claude.ai/claude-code-releases/stable"

        [plat]
        macos-amd64 = { part = "darwin-x64", file = "claude", path = "claude" }
    "#;

    #[test]
    fn reads_a_checksum_table() {
        let def = Def::parse(CLAUDE_NEW).unwrap();
        let Some(Sums::Json(json)) = &def.main.sums else {
            panic!("not a table: {:?}", def.main.sums);
        };
        assert_eq!(json.pick, ".platforms[$part].checksum");
        // The link needs no `{file}`: the table names its own file.
        assert!(!def.main.site.as_deref().unwrap().contains("{file}"));
        // `{part}` only in the checksum link is still a use of `part`.
        let only_sums = CLAUDE_NEW
            .replace("{version}/{part}/claude\"", "{version}/claude\"")
            .replace("{version}/manifest", "{version}/{part}/manifest");
        Def::parse(&only_sums).unwrap();
    }

    #[test]
    fn refuses_a_checksum_table_that_breaks_a_rule() {
        for (from, to, says) in [
            (
                "pick = '.platforms",
                "pick = '[.platforms",
                "check `sums` pick",
            ),
            (
                "pick = '.platforms[$part]",
                "pick = '.platforms[$name]",
                "unknown variable `$name`",
            ),
            (
                "site = \"https://downloads.claude.ai/claude-code-releases/{version}/manifest",
                "site = \"http://x/{version}/manifest",
                "must start with `https://`",
            ),
            ("{version}/manifest", "{major}/manifest", "may use only"),
            ("part = \"darwin-x64\", ", "", "has no `part`"),
            (
                ", pick = '.platforms[$part].checksum'",
                "",
                "missing field `pick`",
            ),
            (
                " }\n\n        [vers]",
                ", nope = 1 }\n\n        [vers]",
                "unknown key `main.sums.nope`",
            ),
        ] {
            let text = CLAUDE_NEW.replacen(from, to, 1);
            assert_ne!(text, CLAUDE_NEW, "{from}");
            let err = format!("{:#}", Def::parse(&text).unwrap_err());
            assert!(err.contains(says), "{to}: {err}");
        }
    }

    #[test]
    fn refuses_a_vers_table_that_breaks_a_rule() {
        for (from, to, says) in [
            (
                "bins = [",
                "repo = \"a/b\"\nbins = [",
                "`repo` is not used with `[vers]`",
            ),
            (
                "bins = [",
                "tags = \"{version}\"\nbins = [",
                "`tags` is not used with `[vers]`",
            ),
            (
                "bins = [",
                "from = \"oracle\"\nbins = [",
                "not used with `from`",
            ),
            (
                "site = \"https://download",
                "#site = \"https://download",
                "needs `site` in `[main]`",
            ),
            ("pick = '", "pick = '[ ", "check `[vers] pick`"),
            (
                "site = \"https://java",
                "site = \"http://java",
                "check `[vers] site`",
            ),
            ("[vers]", "[vers]\nform = \"{a}{b}\"", "check `[vers] form`"),
            ("[vers]", "[vers]\nfoo = 1", "unknown key `vers.foo`"),
        ] {
            let text = JDK_NEW.replacen(from, to, 1);
            assert_ne!(text, JDK_NEW, "{from}");
            let err = format!("{:#}", Def::parse(&text).unwrap_err());
            assert!(err.contains(says), "{to}: {err}");
        }
        let err = Def::parse(&JDK_NEW.replace("[vers]", "[other]"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("`repo` is missing"), "{err}");
    }

    #[test]
    fn a_site_may_use_the_parts_of_form() {
        // Without `sums`, which needs `{file}` in the link.
        let with = |site: &str| {
            Def::parse(
                &PYTHON_NEW.replace("sums = \"SHA256SUMS\"", "").replace(
                    "https://github.com/astral-sh/python-build-standalone/releases/download/{build}/{file}",
                    site,
                ),
            )
        };
        // Every part of `form` is the version too.
        assert!(with("https://example.org/{python}/{build}.tar.gz").is_ok());
        // `{file}` holds the version, so one part may be left out.
        assert!(with("https://example.org/{build}/{file}").is_ok());
        let err = with("https://example.org/{build}/x.tar.gz")
            .unwrap_err()
            .to_string();
        assert!(err.contains("the link has no version"), "{err}");
        let err = with("https://example.org/{tag}/{file}")
            .unwrap_err()
            .to_string();
        assert!(err.contains("`{python}`, `{build}`"), "{err}");
    }

    /// An old `site` is a folder: the file name goes at its end.
    #[test]
    fn reads_the_old_form() {
        let old = |text: &str| Def::parse(text).unwrap();
        let def = old(&JQ.replace("tags", "site = \"https://example.org/{version}/\"\ntags"));
        assert_eq!(
            def.main.site.as_deref(),
            Some("https://example.org/{version}/{file}")
        );
        assert_eq!(def.main.info, "");
        assert_eq!(
            def.plat.keys().collect::<Vec<_>>(),
            ["macos-amd64", "macos-arm64"]
        );
        let err = Def::parse(&JQ.replace("tags", "site = \"https://example.org/{file}\"\ntags"));
        assert!(err.unwrap_err().to_string().contains("without `[main]`"));

        let def = old(&(JQ.to_string() + "\n[data]\ndirs = [\"~/.config/jq\"]"));
        assert!(def.data.is_some() && def.init.is_none());
    }

    const CODE: &str = r#"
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
        assert!(def.is_github());
        assert_eq!(def.plat["macos-arm64"].part.as_deref(), Some("arm64-dmg"));

        let err = Def::parse(&CODE.replace("info = \"Editor\"", "")).unwrap_err();
        assert!(err.to_string().contains("missing field `info`"), "{err}");

        // The two forms do not mix: a key outside a table is left out and named.
        let (_, unknown) = Def::read(&("tags = \"x\"\n".to_string() + CODE)).unwrap();
        assert_eq!(unknown, ["tags"]);
        let (_, unknown) = Def::read(&CODE.replace("kind", "sum = \"x\"\nkind")).unwrap();
        assert_eq!(unknown, ["main.sum"]);
    }

    #[test]
    fn a_site_is_checked_against_its_placeholders() {
        let bad = |from: &str, to: &str, says: &str| {
            assert!(CODE.contains(from), "{from}");
            let err = Def::parse(&CODE.replace(from, to)).unwrap_err().to_string();
            assert!(err.contains(says), "{to}: {err}");
        };
        bad("https://", "http://", "must start with `https://`");
        bad("{version}/", "{versoin}/{version}/", "may use only");
        bad("{version}/", "", "has no version");
        bad("part = \"arm64-dmg\", ", "", "`macos-arm64` has no `part`");
        bad("{part}/", "", "is not used");
        bad("\"x64-dmg\"", "\"{version}\"", "must be plain text");
        bad("kind", "sums = \"SUMS\"\nkind", "`sums` needs `{file}`");
        bad(
            "kind",
            "from = \"oracle\"\nkind",
            "only for programs from GitHub",
        );

        // The version may come with the file name, but then on every platform.
        let by_file = CODE
            .replace("{version}/{part}/stable", "{file}")
            .replace("part = \"x64-dmg\", ", "")
            .replace("part = \"arm64-dmg\", ", "")
            .replace("Code-x64", "Code-{version}-x64");
        assert!(Def::parse(&by_file).is_err());
        assert!(Def::parse(&by_file.replace("Code-arm64", "Code-{version}-arm64")).is_ok());
    }

    #[test]
    fn expands_version() {
        assert_eq!(
            expand("hyperfine-v{version}-x86_64-apple-darwin.tar.gz", "2.0.0"),
            "hyperfine-v2.0.0-x86_64-apple-darwin.tar.gz"
        );
    }

    const ZED: &str = r#"
        name = "zed"
        from = "github"
        repo = "zed-industries/zed"
        kind = "app"
        bins = [{ zed = "Contents/MacOS/cli" }]

        [plat]
        macos-x86_64  = { file = "Zed-x86_64.dmg", path = "Zed.app" }
        macos-aarch64 = { file = "Zed-aarch64.dmg", path = "Zed.app" }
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
    fn refuses_an_app_definition_that_breaks_a_rule() {
        for (from, to, says) in [
            ("kind = \"app\"", "kind = \"gui\"", "gui"),
            (
                "bins = [{ zed = \"Contents/MacOS/cli\" }]",
                "bins = [\"zed\"]",
                "as pairs",
            ),
            (
                "Zed-x86_64.dmg",
                "Zed-x86_64.tar.gz",
                "must be a .dmg or a .zip",
            ),
            (
                "kind = \"app\"",
                "kind = \"app\"\nplst = \"\"",
                "`plst` must be",
            ),
            (
                "kind = \"app\"",
                "kind = \"app\"\nplst = \"A:B\"",
                "`plst` must be",
            ),
            (
                "path = \"Zed.app\" }\n        macos-a",
                "path = \"a/Zed.app\" }\n        macos-a",
                "`path`",
            ),
            (
                "path = \"Zed.app\" }\n        macos-a",
                "path = \"Zed\" }\n        macos-a",
                "`path`",
            ),
            ("Contents/MacOS/cli", "../cli", "`bins`"),
            ("Contents/MacOS/cli", "/bin/sh", "`bins`"),
            ("{ zed =", "{ \"a/b\" =", "a/b"),
            ("\" }]", "\", x = \"y\" }]", "names one command"),
            ("\" }]", "\" }, { zed = \"b\" }]", "twice"),
            (
                "kind = \"app\"",
                "kind = \"app\"\nlink = { zed = \"Contents/MacOS/cli\" }",
                "unknown key `link`",
            ),
        ] {
            let text = ZED.replacen(from, to, 1);
            assert_ne!(text, ZED, "{from} not found");
            let err = format!("{:#}", Def::parse(&text).unwrap_err());
            assert!(err.contains(says), "{to}: {err}");
        }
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

    #[test]
    fn names_and_pairs_can_be_mixed_in_bins() {
        let def = Def::parse(&JQ.replace(
            "bins = [\"jq\"]",
            "bins = [\"jq\", { jq-x = \"libexec/x\" }, \"jqq\"]",
        ))
        .unwrap();
        assert_eq!(def.commands().collect::<Vec<_>>(), ["jq", "jq-x", "jqq"]);
        // Names lie next to `path`, a pair is where it says.
        assert_eq!(
            def.files(Path::new("dir/jq")),
            [
                ("jq".to_string(), PathBuf::from("dir/jq")),
                ("jq-x".to_string(), PathBuf::from("libexec/x")),
                ("jqq".to_string(), PathBuf::from("dir/jqq")),
            ]
        );
        // The only name is `path` itself, whatever the file is called.
        let one =
            Def::parse(&JQ.replace("bins = [\"jq\"]", "bins = [\"jq\", { x = \"y/x\" }]")).unwrap();
        assert_eq!(
            one.files(Path::new("dir/jq-macos")),
            [
                ("jq".to_string(), PathBuf::from("dir/jq-macos")),
                ("x".to_string(), PathBuf::from("y/x")),
            ]
        );
    }

    #[test]
    fn refuses_bins_that_break_a_rule() {
        for (bins, says) in [
            ("[]", "empty"),
            ("[\"jq\", \"jq\"]", "twice"),
            ("[\"jq\", { jq = \"x\" }]", "twice"),
            ("[\"a/b\"]", "not a valid command"),
            ("[\".jq\"]", "not a valid command"),
            ("[{ x = \"../x\" }]", "inside the package"),
            ("[{ x = \"\" }]", "inside the package"),
            ("[{ x = \"a\", y = \"b\" }]", "names one command"),
            ("[{}]", "names one command"),
        ] {
            let text = JQ.replace("bins = [\"jq\"]", &format!("bins = {bins}"));
            let err = format!("{:#}", Def::parse(&text).unwrap_err());
            assert!(err.contains(says), "{bins}: {err}");
        }
    }

    /// A definition with two commands and the `[init]` table `init`.
    fn with_init(init: &str) -> Result<Def> {
        Def::parse(&format!(
            "name = \"x\"\nfrom = \"github\"\nrepo = \"a/b\"\nbins = [\"x\", \"xx\"]\n\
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
             eval = \"x init {shell} --cmd=cd\"\nnote = \"open a new terminal\"",
        )
        .unwrap();
        let init = def.init.unwrap();
        assert_eq!(init.envs["JAVA_HOME"], "{home}");
        assert_eq!(init.eval.as_deref(), Some("x init {shell} --cmd=cd"));
        // The other command and `{shell}` inside a word, as fzf needs.
        with_init("eval = \"xx --{shell}\"").unwrap();
        assert!(Def::parse(JQ).unwrap().init.is_none());
    }

    #[test]
    fn refuses_shell_setup_that_is_more_than_a_description() {
        for (init, says) in [
            ("dirs = [\"a\"]", "dirs"),
            ("home = \"../x\"", "`home`"),
            ("home = \"/usr\"", "`home`"),
            ("home = \"\"", "`home`"),
            ("home = \"{home}\"", "`home`"),
            ("envs = { PATH = \"{home}\" }", "`PATH`"),
            ("envs = { \"A B\" = \"x\" }", "`A B`"),
            ("envs = { 1A = \"x\" }", "`1A`"),
            ("envs = { A = \"$HOME\" }", "plain text"),
            ("envs = { A = '`id`' }", "plain text"),
            ("envs = { A = 'a\"b' }", "plain text"),
            ("envs = { A = \"a\\nb\" }", "plain text"),
            ("envs = { A = \"{version}\" }", "plain text"),
            ("eval = \"\"", "`bins`"),
            ("eval = \"rm -rf x\"", "`bins`"),
            ("eval = \"./x\"", "`bins`"),
            ("eval = \"x; rm -rf y\"", "`bins`"),
            ("eval = \"x init; rm\"", "plain words"),
            ("eval = \"x $(id)\"", "plain words"),
            ("eval = \"x a | b\"", "plain words"),
            ("eval = \"x > f\"", "plain words"),
            ("eval = \"x a\\nrm\"", "plain words"),
            ("eval = \"x {home}\"", "plain words"),
        ] {
            let err = format!("{:#}", with_init(init).unwrap_err());
            assert!(err.contains(says), "{init}: {err}");
        }
        let app = ZED.replacen("[plat]", "[init]\n        [plat]", 1);
        let err = Def::parse(&app).unwrap_err().to_string();
        assert!(err.contains("no `[init]`"), "{err}");
    }

    #[test]
    fn refuses_app_keys_on_a_command_line_program() {
        let linked = JQ.replacen("bins", "link = { jq = \"x\" }\nbins", 1);
        let err = Def::parse(&linked).unwrap_err().to_string();
        assert!(err.contains("`link`"), "{err}");

        let dmg = JQ.replacen("jq-macos-amd64", "jq.dmg", 1);
        let err = Def::parse(&dmg).unwrap_err().to_string();
        assert!(err.contains("needs `kind"), "{err}");
    }
}
