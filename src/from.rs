//! Where a program's version comes from: a GitHub tag or a page read with `[vers]`. Each
//! source finds the latest release, checks that a pinned one exists and builds download
//! links.

use anyhow::{Context, Result, bail};

use crate::defs::{self, Def};
use crate::http;
mod github;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Source {
    Github,
    /// `[vers]`: the version from a page, the files from `site`.
    Site,
}

impl Source {
    pub fn of(def: &Def) -> Self {
        match def.vers {
            Some(_) => Self::Site,
            None => Self::Github,
        }
    }

    /// The latest release as `(tag, version)`.
    pub fn latest(self, def: &Def) -> Result<(String, String)> {
        let tag = match self {
            Self::Github => github::latest_tag(&def.main.repo)?,
            Self::Site => {
                let plat = def.current_plat()?;
                let vers = def.vers.as_ref().expect("a site source has `[vers]`");
                let part = plat.part.as_deref().unwrap_or_default();
                let version = vers.latest(&def.main.name, part, &plat.file)?;
                // No tag: links are built from the version.
                return Ok((version.clone(), version));
            }
        };
        let version = def
            .tag_pattern()
            .version(&tag)
            .with_context(|| {
                format!(
                    "latest tag `{tag}` does not match `tags = \"{}\"`",
                    def.tags()
                )
            })?
            .to_string();
        Ok((tag, version))
    }

    /// The `(tag, version)` for a version asked for by name, if it was released.
    /// `file` is the release file name for this platform.
    pub fn pinned(self, def: &Def, version: &str, file: &str) -> Result<(String, String)> {
        let tag = match self {
            Self::Site => {
                let vers = def.vers.as_ref().expect("a site source has `[vers]`");
                if let Some(form) = &vers.form
                    && form.split(version).is_none()
                {
                    bail!(
                        "`{}` has no release {version}: its versions look like `{}`",
                        def.main.name,
                        form.text()
                    );
                }
                defs::check_version(version)?;
                version.to_string()
            }
            Self::Github => def.tag_pattern().tag(version),
        };
        let (found, place) = match self {
            Self::Github => (
                github::tag_exists(&def.main.repo, &tag)?,
                format!("no tag `{tag}` in {}", def.main.repo),
            ),
            Self::Site => {
                let url = self.url(def, &tag, file)?;
                (http::exists(&url)?, format!("not found: {url}"))
            }
        };
        if !found {
            bail!("`{}` has no release {version} ({place})", def.main.name);
        }
        Ok((tag, version.to_string()))
    }

    /// The download link for one file of a release.
    pub fn url(self, def: &Def, tag: &str, file: &str) -> Result<String> {
        let Some(site) = &def.main.site else {
            if self == Self::Site {
                bail!("`[vers]` needs `site` (check `site`)");
            }
            return Ok(github::download_url(&def.main.repo, tag, file));
        };
        // `tag` came from this pattern, so the version is always found; a site source has
        // no tag, and `tag` is the version.
        let version = match self {
            Self::Github => def.tag_pattern().version(tag).unwrap_or(tag),
            Self::Site => tag,
        };
        let part = def.current_plat()?.part.as_deref().unwrap_or_default();
        Ok(def
            .expand(site, version)
            .replace("{part}", part)
            .replace("{file}", file))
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
        assert_eq!(Source::of(&def), Source::Github);
        assert_eq!(
            Source::Github.url(&def, "1.0", "x.zip").unwrap(),
            "https://github.com/a/b/releases/download/1.0/x.zip"
        );
    }

    #[test]
    fn a_site_is_the_whole_link() {
        let mut def = read("a/b").unwrap();
        def.main.tags = Some("v{version}".into());
        for plat in def.plat.values_mut() {
            plat.part = Some("mac-dmg".into());
        }
        for (site, link) in [
            (
                "https://example.org/{version}/{file}",
                "https://example.org/1.2.3/tool.sh",
            ),
            (
                "https://example.org/{version}/{part}/stable",
                "https://example.org/1.2.3/mac-dmg/stable",
            ),
        ] {
            def.main.site = Some(site.into());
            assert_eq!(Source::Github.url(&def, "v1.2.3", "tool.sh").unwrap(), link);
        }
    }
}
