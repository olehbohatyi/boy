//! Where a program's version comes from: a GitHub tag or a page read with `[vers]`. Each
//! source finds the latest release and checks that a pinned one exists.

use anyhow::{Context, Result};

use crate::defs::{self, Def};
use crate::http;
use crate::rels::Release;
use crate::text;
use crate::vers::{Form, Vers};

mod github;
pub use github::{download_url, files_url, shown_sum};

/// The error for a version that was not released. The phrases are the same for every
/// program, and what differs stands to the right of them, so it needs no line above that
/// says which program failed.
#[derive(Debug)]
pub struct NoRelease {
    /// What was asked for, such as `git@2.98.0`.
    asked: String,
    /// The version of the latest release, when it could be found.
    latest: Option<String>,
}

impl std::fmt::Display for NoRelease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "{}  {}", text::NOT_FOUND, self.asked)?;
        match &self.latest {
            Some(latest) => write!(f, "{}  {latest}", text::LAST_ONE),
            None => f.write_str(text::OTHER_VERSION),
        }
    }
}

impl std::error::Error for NoRelease {}

#[derive(Debug, Clone, Copy)]
pub enum Source<'a> {
    Github,
    /// `[vers]`: the version from a page, the files from `site`.
    Site(&'a Vers),
}

impl<'a> Source<'a> {
    pub fn of(def: &'a Def) -> Self {
        match &def.vers {
            Some(vers) => Self::Site(vers),
            None => Self::Github,
        }
    }

    /// The version of the latest release.
    pub fn latest(self, def: &Def) -> Result<String> {
        match self {
            Self::Github => {
                let tag = github::latest_tag(&def.main.repo)?;
                let version = def.tag_pattern().version(&tag).map(str::to_string);
                version.with_context(|| {
                    format!(
                        "latest tag `{tag}` does not match `tags = \"{}\"`",
                        def.tags()
                    )
                })
            }
            Self::Site(vers) => {
                let plat = def.current_plat()?;
                let part = plat.part.as_deref().unwrap_or_default();
                vers.latest(&def.main.name, part, &plat.file)
            }
        }
    }

    /// Check that `release`, a version asked for by name, was released.
    pub fn check(self, def: &Def, release: &Release) -> Result<()> {
        let Release { name, version, .. } = release;
        let found = match self {
            Self::Github => {
                let tag = def.tag_pattern().tag(version);
                github::tag_exists(&def.main.repo, &tag)?
            }
            // A version of another form has no link to look at.
            Self::Site(vers) => {
                let fits = |form: &Form| form.split(version).is_some();
                vers.form.as_ref().is_none_or(fits) && http::exists(&release.link)?
            }
        };
        if !found {
            return Err(NoRelease {
                asked: format!("{name}@{version}"),
                // Only a hint: without it the version is still not there.
                latest: self.latest(def).ok(),
            }
            .into());
        }
        Ok(())
    }
}

/// The release to install: the latest one, or the version `pin`, if it was released.
pub fn release(def: &Def, pin: Option<&str>) -> Result<Release> {
    let source = Source::of(def);
    match pin {
        Some(version) => {
            defs::check_version(version)?;
            let release = Release::of(def, version)?;
            source.check(def, &release)?;
            Ok(release)
        }
        None => Release::of(def, &source.latest(def)?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(repo: &str) -> Result<Def> {
        Def::parse(&format!(
            "[main]\nname = \"x\"\ninfo = \"x\"\nrepo = \"{repo}\"\n\
             tags = \"{{version}}\"\nbins = [\"x\"]\n[plat]\n\
             macos-amd64 = {{ file = \"x\", path = \"x\" }}\n\
             macos-arm64 = {{ file = \"x\", path = \"x\" }}\n"
        ))
    }

    #[test]
    fn an_empty_repo_is_a_missing_one() {
        let err = read("").unwrap_err().to_string();
        assert!(err.contains("`repo` is missing"), "{err}");
    }

    #[test]
    fn a_version_that_was_not_released_is_said_with_the_last_one() {
        let said = |latest: Option<&str>| {
            let asked = "git@2.98.0".to_string();
            let latest = latest.map(String::from);
            NoRelease { asked, latest }.to_string()
        };
        assert_eq!(
            said(Some("2.98.0-1")),
            "release isn't found  git@2.98.0\nthe last release is  2.98.0-1"
        );
        assert_eq!(
            said(None),
            "release isn't found  git@2.98.0\ntry another version"
        );
    }

    #[test]
    fn a_program_without_vers_is_from_github() {
        let def = read("a/b").unwrap();
        assert!(matches!(Source::of(&def), Source::Github));
    }
}
