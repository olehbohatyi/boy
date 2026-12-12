//! The `python` source: python-build-standalone. Its releases are tagged by date
//! (`20261201`) and hold every Python series; the Python version appears only in the
//! file names. So the version is `<python>+<tag>`, such as `3.15.2+20261201`, found
//! in the release's `SHA256SUMS`. Links are the public GitHub release links.

use anyhow::{Context, Result, bail};

use super::github;
use crate::defs::TagPattern;
use crate::http;

/// Where the releases live; the definition's `repo` is the Python series instead.
pub const REPO: &str = "astral-sh/python-build-standalone";

/// The checksum file of every release; it also lists every file.
const SUMS: &str = "SHA256SUMS";

/// For this source `repo` is a Python series such as `3.15`.
pub fn check_series(repo: &str) -> Result<()> {
    let plain = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    match repo.split_once('.') {
        Some((major, minor)) if plain(major) && plain(minor) => Ok(()),
        _ => bail!("`repo` must be a Python series such as `3.15`, not `{repo}` (check `repo`)"),
    }
}

/// The latest release as `(tag, version)`. `file` is the definition's release file name
/// for this platform, with `{version}` where the Python version and tag go.
pub fn latest(series: &str, file: &str) -> Result<(String, String)> {
    let tag = github::latest_tag(REPO)?;
    let url = github::download_url(REPO, &tag, SUMS);
    let sums = http::text(&url)?;
    let version = pick_version(&sums, series, file, &tag)?;
    Ok((tag, version))
}

/// The version of `series` that `sums` lists for this platform's file.
fn pick_version(sums: &str, series: &str, file: &str, tag: &str) -> Result<String> {
    let pattern = TagPattern::new(file).with_context(|| {
        format!("`file` must contain `{{version}}` exactly once: `{file}` (check `file`)")
    })?;
    let mut best: Option<(u32, &str)> = None;
    for line in sums.lines() {
        let Some(name) = line.split_whitespace().nth(1) else {
            continue;
        };
        let Some(version) = pattern.version(name.trim_start_matches('*')) else {
            continue;
        };
        if let Some(patch) = patch_of(version, series, tag)
            && best.is_none_or(|(highest, _)| patch > highest)
        {
            best = Some((patch, version));
        }
    }
    let (_, version) = best.with_context(|| {
        format!(
            "python-build-standalone {tag} has no Python {series} file `{file}` (check `repo` and `file`)"
        )
    })?;
    Ok(version.to_string())
}

/// The patch number when `version` is `<series>.<patch>+<tag>`. Pre-releases such as
/// `3.16.0a2` have no plain patch number and are skipped.
fn patch_of(version: &str, series: &str, tag: &str) -> Option<u32> {
    let (python, version_tag) = version.split_once('+')?;
    if version_tag != tag {
        return None;
    }
    python.strip_prefix(series)?.strip_prefix('.')?.parse().ok()
}

/// The release tag in a version given by name, when it is a version of `series`.
pub fn tag_of(version: &str, series: &str) -> Result<String> {
    let tag = version
        .split_once('+')
        .filter(|(_, tag)| !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_digit()))
        .map(|(_, tag)| tag)
        .filter(|tag| patch_of(version, series, tag).is_some());
    match tag {
        Some(tag) => Ok(tag.to_string()),
        None => bail!(
            "`{version}` is not a Python {series} version; use `{series}.<patch>+<date>`, \
             such as `{series}.0+20261201`"
        ),
    }
}

pub fn download_url(tag: &str, file: &str) -> String {
    github::download_url(REPO, tag, file)
}

/// Whether the file is there to download.
pub fn exists(url: &str) -> Result<bool> {
    http::exists(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "cpython-{version}-x86_64-apple-darwin-install_only.tar.gz";

    const SUMS_TEXT: &str = "\
aa  cpython-3.14.10+20261201-x86_64-apple-darwin-install_only.tar.gz
bb  cpython-3.15.2+20261201-aarch64-apple-darwin-install_only.tar.gz
cc  cpython-3.15.2+20261201-x86_64-apple-darwin-install_only_stripped.tar.gz
dd  cpython-3.15.2+20261201-x86_64-apple-darwin-install_only.tar.gz
ee  cpython-3.15.10+20261201-x86_64-apple-darwin-install_only.tar.gz
ff  cpython-3.150.1+20261201-x86_64-apple-darwin-install_only.tar.gz
gg  cpython-3.16.0a2+20261201-x86_64-apple-darwin-install_only.tar.gz
hh  cpython-3.15.1+20261101-x86_64-apple-darwin-install_only.tar.gz
";

    #[test]
    fn a_series_is_major_dot_minor() {
        assert!(check_series("3.15").is_ok());
        for bad in ["", "3", "3.", ".15", "3.15.2", "3.x", "../3.15", "cpython"] {
            assert!(check_series(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn picks_the_highest_patch_of_the_series_for_this_platform() {
        let version = pick_version(SUMS_TEXT, "3.15", FILE, "20261201").unwrap();
        assert_eq!(version, "3.15.10+20261201");
        let version = pick_version(SUMS_TEXT, "3.14", FILE, "20261201").unwrap();
        assert_eq!(version, "3.14.10+20261201");
    }

    #[test]
    fn skips_other_series_pre_releases_stripped_files_and_other_tags() {
        // 3.150 is not 3.15, 3.16.0a2 is a pre-release, 3.16 has no plain release.
        let err = pick_version(SUMS_TEXT, "3.16", FILE, "20261201")
            .unwrap_err()
            .to_string();
        assert!(err.contains("no Python 3.16 file"), "{err}");
        let err = pick_version(SUMS_TEXT, "3.15", FILE, "20260101")
            .unwrap_err()
            .to_string();
        assert!(err.contains("20260101"), "{err}");
        assert!(pick_version("", "3.15", FILE, "20261201").is_err());
        assert!(pick_version("<html>", "3.15", FILE, "20261201").is_err());
    }

    #[test]
    fn takes_the_tag_from_a_version_by_name() {
        assert_eq!(tag_of("3.15.2+20261201", "3.15").unwrap(), "20261201");
        for bad in [
            "3.15.2",
            "3.15.2+",
            "3.15.2+latest",
            "3.14.2+20261201",
            "3.150.2+20261201",
            "3.15.2a1+20261201",
            "+20261201",
        ] {
            let err = tag_of(bad, "3.15").unwrap_err().to_string();
            assert!(err.contains("not a Python 3.15 version"), "{bad}: {err}");
        }
    }

    #[test]
    fn builds_release_links() {
        assert_eq!(
            download_url("20261201", "cpython-3.15.2+20261201-x.tar.gz"),
            "https://github.com/astral-sh/python-build-standalone/releases/download/20261201/cpython-3.15.2+20261201-x.tar.gz"
        );
    }

    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn reads_the_latest_release_and_finds_its_files() {
        let (tag, version) = latest("3.15", FILE).unwrap();
        assert!(version.starts_with("3.15."), "{version}");
        assert!(version.ends_with(&format!("+{tag}")), "{version}");
        let file = FILE.replace("{version}", &version);
        assert!(exists(&download_url(&tag, &file)).unwrap());
        assert!(!exists(&download_url(&tag, "cpython-3.15.999+0-x.tar.gz")).unwrap());
    }
}
