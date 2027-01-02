//! What a definition must obey beyond the shape of its tables, so that a mistake in it is
//! seen when it is read, not in the middle of an install.

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};

use super::{Bin, Def, Init, Kind, Plat, TagPattern, check_name, is_inside};
use crate::data::check_path;
use crate::sums::Sums;

impl Def {
    /// Everything a definition must obey beyond the shape of its tables.
    pub(super) fn check(&self) -> Result<()> {
        self.check_bins()?;
        match self.main.kind {
            Kind::Cli => self.check_cli()?,
            Kind::App => self.check_app()?,
        }
        if let Some(data) = &self.data {
            data.check()?;
        }
        TagPattern::new(self.tags())?;
        self.check_vers()?;
        self.check_site()?;
        self.check_sums()?;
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

    /// `site` is the whole link: it must lead to the asked version, and every placeholder
    /// in it must have a value on every platform.
    fn check_site(&self) -> Result<()> {
        let site = self.main.site.as_deref().unwrap_or_default();
        let sums_part =
            matches!(&self.main.sums, Some(Sums::Page(p)) if p.link().contains("{part}"));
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
        self.check_link(site, "`site`", "site")?;
        let parts = self.parts();
        let versioned = |plat: &Plat| site.contains("{file}") && plat.file.contains("{version}");
        let all_parts = !parts.is_empty()
            && parts
                .iter()
                .all(|name| site.contains(&format!("{{{name}}}")));
        if !site.contains("{version}") && !all_parts && !self.plat.values().all(versioned) {
            bail!("the link has no version: `{site}` needs `{{version}}` (check `site`)");
        }
        let named = matches!(self.main.sums, Some(ref s) if !matches!(s, Sums::Page(_)));
        if named && !site.contains("{file}") {
            bail!("`sums` needs `{{file}}` in `site` to find the checksum file (check `sums`)");
        }
        Ok(())
    }

    /// `sums = { json, pick }`: a whole `https://` link with known placeholders, and a
    /// query that compiles, so a typo is seen when the definition is read.
    fn check_sums(&self) -> Result<()> {
        let Some(Sums::Page(page)) = &self.main.sums else {
            return Ok(());
        };
        let link = page.link();
        self.check_link(link, "the link of `sums`", "sums")?;
        if link.contains("{part}")
            && let Some((key, _)) = self.plat.iter().find(|(_, plat)| plat.part.is_none())
        {
            bail!("`sums` uses `{{part}}`, but `{key}` has no `part` (check `part`)");
        }
        page.check_pick(&crate::sums::VARS)
            .context("check `sums` pick")
    }

    /// `link`, which messages call `what`, is a whole `https://` link and uses only
    /// placeholders that have a value. `key` is where the user finds it.
    fn check_link(&self, link: &str, what: &str, key: &str) -> Result<()> {
        if !link.starts_with("https://") {
            bail!("{what} must start with `https://`, not `{link}` (check `{key}`)");
        }
        let known: Vec<String> = ["version", "part", "file"]
            .iter()
            .chain(&self.parts())
            .map(|name| format!("{{{name}}}"))
            .collect();
        let rest = known
            .iter()
            .fold(link.to_string(), |rest, name| rest.replace(name, ""));
        if rest.contains(['{', '}']) {
            bail!(
                "{what} may use only `{}`: `{link}` (check `{key}`)",
                known.join("`, `")
            );
        }
        Ok(())
    }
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
        for path in &self.path {
            check_path(path, "path")?;
            // It stands in double quotes, and `:` separates the folders of `PATH`.
            if path.contains(['"', ':']) {
                bail!("`{path}` cannot be a folder of `PATH` (check `path`)");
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::defs::tests::{CLAUDE_NEW, CODE, JDK_NEW, JQ, PYTHON_NEW, ZED, with_init};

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
                "json = \"https://downloads.claude.ai/claude-code-releases/{version}/manifest",
                "json = \"http://x/{version}/manifest",
                "must start with `https://`",
            ),
            ("{version}/manifest", "{major}/manifest", "may use only"),
            ("part = \"darwin-x64\", ", "", "has no `part`"),
            (
                ", pick = '.platforms[$part].checksum'",
                "",
                "`json` needs `pick`",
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
                "site = \"https://download",
                "#site = \"https://download",
                "needs `site` in `[main]`",
            ),
            ("pick = '", "pick = '[ ", "check `[vers] pick`"),
            (
                "json = \"https://java",
                "json = \"http://java",
                "check `[vers]`",
            ),
            ("[vers]", "[vers]\nform = \"{a}{b}\"", "check `[vers] form`"),
            ("[vers]", "[vers]\nfoo = 1", "unknown key `vers.foo`"),
            ("json = ", "site = ", "`json` or `text`"),
            ("[vers]", "[vers]\ntext = \"https://x\"", "both there"),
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
                "unknown key `main.link`",
            ),
        ] {
            let text = ZED.replacen(from, to, 1);
            assert_ne!(text, ZED, "{from} not found");
            let err = format!("{:#}", Def::parse(&text).unwrap_err());
            assert!(err.contains(says), "{to}: {err}");
        }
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
            ("path = [\"/usr/local/bin\"]", "check `path`"),
            ("path = [\"~/bin\"]", "check `path`"),
            ("path = [\"~/.x/../bin\"]", "check `path`"),
            ("path = [\"~/.x/$(id)\"]", "check `path`"),
            ("path = ['~/.x/`id`']", "check `path`"),
            ("path = ['~/.x/a\"b']", "check `path`"),
            ("path = [\"~/.x/a:b\"]", "check `path`"),
            ("path = [\"~/.x/a\\nb\"]", "check `path`"),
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
        assert!(err.contains("`main.link`"), "{err}");

        let dmg = JQ.replacen("jq-macos-amd64", "jq.dmg", 1);
        let err = Def::parse(&dmg).unwrap_err().to_string();
        assert!(err.contains("needs `kind"), "{err}");
    }
}
