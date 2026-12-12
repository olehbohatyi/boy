//! The `rustup` source: `rustup-init` from static.rust-lang.org. The binary is
//! rustup itself when it is run under the name `rustup`, `cargo`, `rustc` and so on.

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::{defs, http};

const DIST: &str = "https://static.rust-lang.org/rustup";

#[derive(Deserialize)]
struct Release {
    version: String,
}

/// For this source `repo` is the release channel; rustup publishes only `stable`.
pub fn check_channel(repo: &str) -> Result<()> {
    if repo != "stable" {
        bail!("`repo` must be `stable`, not `{repo}` (check `repo`)");
    }
    Ok(())
}

pub fn latest_version() -> Result<String> {
    pick_version(&http::text(&format!("{DIST}/release-stable.toml"))?)
}

fn pick_version(text: &str) -> Result<String> {
    let release: Release = toml::from_str(text)
        .with_context(|| format!("unexpected answer from {DIST}/release-stable.toml"))?;
    // The version becomes part of a link and a folder name.
    defs::check_version(&release.version)?;
    Ok(release.version)
}

/// `file` is `<target triple>/<file name>`.
pub fn download_url(version: &str, file: &str) -> String {
    format!("{DIST}/archive/{version}/{file}")
}

/// Whether the file is there to download.
pub fn exists(url: &str) -> Result<bool> {
    http::exists(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_version_of_the_stable_release() {
        let text = "schema-version = '1'\nversion = '1.29.3'\n";
        assert_eq!(pick_version(text).unwrap(), "1.29.3");
        assert!(pick_version("version = '../x'\n").is_err());
        assert!(pick_version("<html>").is_err());
    }

    #[test]
    fn accepts_only_the_stable_channel() {
        assert!(check_channel("stable").is_ok());
        assert!(check_channel("beta").is_err());
    }
}
