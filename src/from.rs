//! Where a program's version comes from: a GitHub tag or a page read with `[vers]`. Each
//! source finds the latest release and checks that a pinned one exists.

use anyhow::{Context, Result, bail};

use crate::defs::{self, Def};
use crate::http;
use crate::rels::Release;
use crate::vers::Vers;

mod github;
pub use github::download_url;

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
        let (found, place) = match self {
            Self::Github => {
                let tag = def.tag_pattern().tag(version);
                (
                    github::tag_exists(&def.main.repo, &tag)?,
                    format!("no tag `{tag}` in {}", def.main.repo),
                )
            }
            Self::Site(vers) => {
                if let Some(form) = &vers.form
                    && form.split(version).is_none()
                {
                    bail!(
                        "`{name}` has no release {version}: its versions look like `{}`",
                        form.text()
                    );
                }
                let link = &release.link;
                (http::exists(link)?, format!("not found: {link}"))
            }
        };
        if !found {
            bail!("`{name}` has no release {version} ({place})");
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
    fn a_program_without_vers_is_from_github() {
        let def = read("a/b").unwrap();
        assert!(matches!(Source::of(&def), Source::Github));
    }
}
