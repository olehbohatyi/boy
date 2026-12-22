//! Where a program's version comes from: a GitHub tag, a page read with `[vers]`, or in
//! the old form a source named by `from`. Each source finds the latest release, checks
//! that a pinned one exists and builds download links.

use anyhow::{Context, Result, bail};

use crate::defs::{self, Def};
use crate::http;
mod github;
mod oracle;
mod python;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Source {
    Github,
    /// `[vers]`: the version from a page, the files from `site`.
    Site,
    Oracle,
    Python,
}

impl Source {
    /// The source a definition names, or an error when this boy does not know it.
    pub fn of(def: &Def) -> Result<Self> {
        if def.vers.is_some() {
            return Ok(Self::Site);
        }
        match def.main.from.as_deref().unwrap_or("github") {
            "github" => Ok(Self::Github),
            "oracle" => {
                oracle::check_major(&def.main.repo)?;
                Ok(Self::Oracle)
            }
            "python" => {
                python::check_series(&def.main.repo)?;
                Ok(Self::Python)
            }
            other => bail!(
                "`{}` uses source `{other}`, which this boy does not support",
                def.main.name
            ),
        }
    }

    /// The latest release as `(tag, version)`.
    pub fn latest(self, def: &Def) -> Result<(String, String)> {
        let tag = match self {
            Self::Github => github::latest_tag(&def.main.repo)?,
            Self::Oracle => {
                let version = oracle::latest_version(&def.main.repo)?;
                def.tag_pattern().tag(&version)
            }
            // The version is not in the tag: it comes from the release's file names.
            Self::Python => return python::latest(&def.main.repo, &def.current_plat()?.file),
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
            Self::Python => python::tag_of(version, &def.main.repo)?,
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
            _ => def.tag_pattern().tag(version),
        };
        let (found, place) = match self {
            Self::Github => (
                github::tag_exists(&def.main.repo, &tag)?,
                format!("no tag `{tag}` in {}", def.main.repo),
            ),
            Self::Oracle => {
                let url = self.url(def, &tag, file)?;
                (oracle::exists(&url)?, format!("not found: {url}"))
            }
            Self::Site => {
                let url = self.url(def, &tag, file)?;
                (http::exists(&url)?, format!("not found: {url}"))
            }
            Self::Python => {
                let url = self.url(def, &tag, file)?;
                (python::exists(&url)?, format!("not found: {url}"))
            }
        };
        if !found {
            bail!("`{}` has no release {version} ({place})", def.main.name);
        }
        Ok((tag, version.to_string()))
    }

    /// The download link for one file of a release.
    pub fn url(self, def: &Def, tag: &str, file: &str) -> Result<String> {
        Ok(match self {
            Self::Github | Self::Site => match &def.main.site {
                Some(site) => {
                    // `tag` came from this pattern, so the version is always found; a
                    // site source has no tag, and `tag` is the version.
                    let version = match self {
                        Self::Github => def.tag_pattern().version(tag).unwrap_or(tag),
                        _ => tag,
                    };
                    let part = def.current_plat()?.part.as_deref().unwrap_or_default();
                    def.expand(site, version)
                        .replace("{part}", part)
                        .replace("{file}", file)
                }
                None if self == Self::Site => bail!("`[vers]` needs `site` (check `site`)"),
                None => github::download_url(&def.main.repo, tag, file),
            },
            Self::Oracle => oracle::download_url(&def.main.repo, file),
            Self::Python => python::download_url(tag, file),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(from: &str, repo: &str) -> Def {
        Def::parse(&format!(
            "[main]\nname = \"x\"\ninfo = \"x\"\nfrom = \"{from}\"\nrepo = \"{repo}\"\n\
             tags = \"{{version}}\"\nbins = [\"x\"]\n[plat]\n\
             macos-amd64 = {{ file = \"x\", path = \"x\" }}\n\
             macos-arm64 = {{ file = \"x\", path = \"x\" }}\n"
        ))
        .unwrap()
    }

    #[test]
    fn knows_its_sources() {
        assert_eq!(Source::of(&def("github", "a/b")).unwrap(), Source::Github);
        assert_eq!(Source::of(&def("oracle", "27")).unwrap(), Source::Oracle);
        assert_eq!(Source::of(&def("python", "3.15")).unwrap(), Source::Python);
        let err = Source::of(&def("ftp", "a")).unwrap_err().to_string();
        assert!(err.contains("does not support"), "{err}");
    }

    #[test]
    fn an_oracle_repo_must_be_a_java_major_version() {
        for bad in ["oracle/jdk", "27.0.1", "../27"] {
            assert!(Source::of(&def("oracle", bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_python_repo_must_be_a_python_series() {
        for bad in ["3", "3.15.2", "astral-sh/python-build-standalone"] {
            assert!(Source::of(&def("python", bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_empty_repo_is_a_missing_one() {
        for from in ["github", "oracle", "python"] {
            let text = format!(
                "[main]\nname = \"x\"\ninfo = \"x\"\nfrom = \"{from}\"\nrepo = \"\"\nbins = [\"x\"]\n\
                 [plat]\nmacos-amd64 = {{ file = \"x\", path = \"x\" }}\n"
            );
            let err = Def::parse(&text).unwrap_err().to_string();
            assert!(err.contains("`repo` is missing"), "{from}: {err}");
        }
    }

    #[test]
    fn a_program_without_from_is_from_github() {
        let mut def = def("github", "a/b");
        def.main.from = None;
        assert_eq!(Source::of(&def).unwrap(), Source::Github);
    }

    #[test]
    fn a_site_is_the_whole_link() {
        let mut def = def("github", "a/b");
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

    #[test]
    fn builds_links_for_each_source() {
        assert_eq!(
            Source::Github
                .url(&def("github", "a/b"), "1.0", "x.zip")
                .unwrap(),
            "https://github.com/a/b/releases/download/1.0/x.zip"
        );
        assert_eq!(
            Source::Oracle
                .url(&def("oracle", "27"), "27.0.1", "x.tar.gz")
                .unwrap(),
            "https://download.oracle.com/java/27/archive/x.tar.gz"
        );
        assert_eq!(
            Source::Python
                .url(&def("python", "3.15"), "20261201", "x.tar.gz")
                .unwrap(),
            "https://github.com/astral-sh/python-build-standalone/releases/download/20261201/x.tar.gz"
        );
    }
}
