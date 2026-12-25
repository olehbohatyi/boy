//! The small words of a definition: names, versions, platforms and tags.

use std::path::{Component, Path};

use anyhow::{Result, bail};

/// Whether `path` is a plain relative path, which stays inside the folder it is
/// joined to: not empty, not absolute, no `.` or `..`.
pub fn is_inside(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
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
    use crate::defs::Def;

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

    #[test]
    fn expands_version() {
        assert_eq!(
            expand("hyperfine-v{version}-x86_64-apple-darwin.tar.gz", "2.0.0"),
            "hyperfine-v2.0.0-x86_64-apple-darwin.tar.gz"
        );
    }
}
