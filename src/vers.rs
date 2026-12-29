//! The `[vers]` table: a version that is not a GitHub tag, read from a page with a jq
//! query, and the named parts of a version for the links (PRD section 6.2, Version from a
//! site). Nothing here knows any one program.

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::defs;
use crate::page::Page;

#[derive(Debug, Deserialize)]
#[serde(try_from = "Keys")]
pub struct Vers {
    /// The page to read; without `pick` the version is the whole page.
    pub page: Page,
    /// The parts of the version, with names, such as `{python}+{build}`.
    pub form: Option<Form>,
}

/// The keys as they are written in a definition.
#[derive(Deserialize)]
struct Keys {
    json: Option<String>,
    text: Option<String>,
    pick: Option<String>,
    form: Option<Form>,
}

impl TryFrom<Keys> for Vers {
    type Error = anyhow::Error;

    fn try_from(keys: Keys) -> Result<Self> {
        Ok(Self {
            page: Page::new(keys.json, keys.text, keys.pick)?,
            form: keys.form,
        })
    }
}

/// The variables of a `[vers]` query: the version is what it finds.
const VARS: [&str; 2] = ["$part", "$file"];

impl Vers {
    /// The table follows its rules; the query is compiled, so a typo is seen when the
    /// definition is read, not on the next install.
    pub fn check(&self) -> Result<()> {
        let link = self.page.link();
        if !link.starts_with("https://") || link.contains(['{', '}']) {
            bail!(
                "the page of `[vers]` must be a plain `https://` link, not `{link}` (check `[vers]`)"
            );
        }
        self.page.check_pick(&VARS).context("check `[vers] pick`")
    }

    /// The latest version: the query run on the page. `part` and `file` are those of the
    /// current platform, for the query's `$part` and `$file`.
    pub fn latest(&self, name: &str, part: &str, file: &str) -> Result<String> {
        let link = self.page.link();
        let version = self
            .page
            .read(link, &[(VARS[0], part), (VARS[1], file)])
            .with_context(|| format!("no version of `{name}` (check `[vers]`)"))?;
        self.check_version(&version)
            .with_context(|| format!("`{name}`: {link} gave the version `{version}`"))?;
        Ok(version)
    }

    /// A version, found or asked for by name, can go into a link and a folder name and
    /// has every part of `form`.
    pub fn check_version(&self, version: &str) -> Result<()> {
        defs::check_version(version)?;
        if let Some(form) = &self.form
            && form.split(version).is_none()
        {
            bail!(
                "`{version}` does not fit `form = \"{}\"` (check `[vers] form`)",
                form.text
            );
        }
        Ok(())
    }
}

/// `form`: literal text and named parts, such as `{python}+{build}`.
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "String")]
pub struct Form {
    text: String,
    pieces: Vec<Piece>,
}

#[derive(Debug, Clone, PartialEq)]
enum Piece {
    Text(String),
    Part(String),
}

/// Names that already have a meaning in a link.
const TAKEN: [&str; 3] = ["version", "part", "file"];

impl TryFrom<String> for Form {
    type Error = anyhow::Error;

    fn try_from(text: String) -> Result<Self> {
        let bad = |why: &str| anyhow::anyhow!("`form = \"{text}\"`: {why} (check `[vers] form`)");
        let mut pieces = Vec::new();
        let mut rest = text.as_str();
        while !rest.is_empty() {
            match rest.find('{') {
                Some(0) => {
                    let end = rest.find('}').ok_or_else(|| bad("a `{` without `}`"))?;
                    let name = &rest[1..end];
                    let plain = !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase());
                    if !plain {
                        return Err(bad("a part is named with small letters, such as `{build}`"));
                    }
                    if TAKEN.contains(&name) {
                        return Err(bad(&format!("`{{{name}}}` already means something else")));
                    }
                    if matches!(pieces.last(), Some(Piece::Part(_))) {
                        return Err(bad("two parts need text between them"));
                    }
                    if pieces.contains(&Piece::Part(name.to_string())) {
                        return Err(bad(&format!("`{{{name}}}` is there twice")));
                    }
                    pieces.push(Piece::Part(name.to_string()));
                    rest = &rest[end + 1..];
                }
                found => {
                    let end = found.unwrap_or(rest.len());
                    if rest[..end].contains('}') {
                        return Err(bad("a `}` without `{`"));
                    }
                    pieces.push(Piece::Text(rest[..end].to_string()));
                    rest = &rest[end..];
                }
            }
        }
        if !pieces.iter().any(|p| matches!(p, Piece::Part(_))) {
            return Err(bad("it names no part, such as `{build}`"));
        }
        Ok(Self { text, pieces })
    }
}

impl Form {
    /// The form as written, such as `{python}+{build}`.
    #[cfg(test)]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The names of the parts, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.pieces.iter().filter_map(|p| match p {
            Piece::Part(name) => Some(name.as_str()),
            Piece::Text(_) => None,
        })
    }

    /// Each part's name and value, when `version` fits. A part is never empty, and an
    /// earlier part takes as much as it can, as `.*` in a regular expression.
    pub fn split<'a>(&self, version: &'a str) -> Option<Vec<(&str, &'a str)>> {
        fn walk<'a, 'f>(
            pieces: &'f [Piece],
            rest: &'a str,
            found: &mut Vec<(&'f str, &'a str)>,
        ) -> bool {
            match pieces {
                [] => rest.is_empty(),
                [Piece::Text(text), more @ ..] => rest
                    .strip_prefix(text.as_str())
                    .is_some_and(|rest| walk(more, rest, found)),
                [Piece::Part(name), more @ ..] => {
                    // Longest first; each end is a char boundary.
                    let ends = rest
                        .char_indices()
                        .map(|(i, _)| i)
                        .skip(1)
                        .chain([rest.len()]);
                    let ends: Vec<usize> = ends.filter(|&end| end > 0).collect();
                    for &end in ends.iter().rev() {
                        found.push((name, &rest[..end]));
                        if walk(more, &rest[end..], found) {
                            return true;
                        }
                        found.pop();
                    }
                    false
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.pieces, version, &mut found).then_some(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(text: &str) -> Result<Form> {
        Form::try_from(text.to_string())
    }

    #[test]
    fn splits_a_version_into_its_parts() {
        let python = form("{python}+{build}").unwrap();
        assert_eq!(
            python.split("3.15.3+20261215").unwrap(),
            [("python", "3.15.3"), ("build", "20261215")]
        );
        assert_eq!(python.names().collect::<Vec<_>>(), ["python", "build"]);
        assert!(python.split("3.15.3").is_none());
        assert!(python.split("+20261215").is_none(), "a part is never empty");
        assert!(python.split("3.15.3+").is_none());
    }

    #[test]
    fn an_earlier_part_takes_as_much_as_it_can() {
        let warp = form("{base}.{n}").unwrap();
        assert_eq!(
            warp.split("0.2026.12.16.08.18.00").unwrap(),
            [("base", "0.2026.12.16.08.18"), ("n", "00")]
        );
        let framed = form("v{a}-{b}-x").unwrap();
        assert_eq!(
            framed.split("v1-2-3-x").unwrap(),
            [("a", "1-2"), ("b", "3")]
        );
        assert!(framed.split("1-2-3-x").is_none());
        assert!(framed.split("v1-2-3").is_none());
    }

    #[test]
    fn refuses_a_form_that_breaks_a_rule() {
        for (text, says) in [
            ("3.15", "names no part"),
            ("{python}{build}", "text between them"),
            ("{a}.{a}", "twice"),
            ("{version}+{b}", "means something else"),
            ("{Build}", "small letters"),
            ("{}", "small letters"),
            ("{a", "without `}`"),
            ("a}.{b}", "without `{`"),
        ] {
            let err = form(text).unwrap_err().to_string();
            assert!(err.contains(says), "{text}: {err}");
            assert!(err.contains("check `[vers] form`"), "{text}: {err}");
        }
    }

    #[test]
    fn checks_its_table() {
        let vers = |text: &str| toml::from_str::<Vers>(text).unwrap().check();
        assert!(vers("json = \"https://example.org/v.json\"\npick = \".v\"").is_ok());
        assert!(vers("text = \"https://example.org/stable\"").is_ok());
        for bad in [
            "http://example.org/v",
            "https://example.org/{version}",
            "example.org",
        ] {
            let err = vers(&format!("text = \"{bad}\"")).unwrap_err().to_string();
            assert!(err.contains("check `[vers]`"), "{bad}: {err}");
        }
        for key in ["json", "text"] {
            let bad = format!("{key} = \"https://e.org/v\"\npick = \".v[\"");
            let err = format!("{:#}", vers(&bad).unwrap_err());
            assert!(err.contains("check `[vers] pick`"), "{err}");
        }
    }

    #[test]
    fn a_version_must_fit_the_form() {
        let vers = Vers {
            page: Page::new(None, Some("https://example.org/v".into()), None).unwrap(),
            form: Some(form("{python}+{build}").unwrap()),
        };
        assert!(vers.check_version("3.15.2+20261201").is_ok());
        let err = vers.check_version("3.15.2").unwrap_err().to_string();
        assert!(err.contains("does not fit"), "{err}");
        assert!(vers.check_version("../3+1").is_err(), "not a valid version");
    }

    /// Every program of the registry that has `[vers]`, on each platform, with the query
    /// of its own definition. Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore = "network"]
    fn every_page_of_the_registry_gives_a_version() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let mut read = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let def = defs::Def::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let Some(vers) = &def.vers else { continue };
            for plat in def.plat.values() {
                let part = plat.part.as_deref().unwrap_or_default();
                let version = vers.latest(&def.main.name, part, &plat.file).unwrap();
                println!("{} {version}", def.main.name);
                assert!(version.contains(|c: char| c.is_ascii_digit()), "{version}");
            }
            read += 1;
        }
        assert!(read >= 6, "{read}");
    }
}
