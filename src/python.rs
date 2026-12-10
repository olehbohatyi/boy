//! The `pythonorg` source: the macOS package from python.org. The package is made to be
//! installed into `/Library/Frameworks`; boy only unpacks it and makes the framework run
//! from the package folder.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::defs;
use crate::{macho, net};

/// A folder per released version.
const INDEX: &str = "https://www.python.org/ftp/python/";

/// The developer the package must be signed by: the Python Software Foundation.
const SIGNER: &str = "Developer ID Installer: Python Software Foundation (BMM5U3QVKW)";

/// Where the framework expects to be, without the series.
const INSTALLED: &str = "/Library/Frameworks/Python.framework/Versions/";

const SITECUSTOMIZE: &str = "\
# Added by boy. This Python looks for certificates where its installer would have put
# them, so point it at the ones macOS has, unless SSL_CERT_FILE is already set.
import os

os.environ.setdefault(\"SSL_CERT_FILE\", \"/etc/ssl/cert.pem\")
";

/// `pip` as a script that runs the `python3` beside it, wherever the package is.
const PIP: &str = r#"#!/bin/sh
# Added by boy: run pip with the python3 next to this script.
self=$0
while [ -L "$self" ]; do
    to=$(readlink "$self")
    case $to in
        /*) self=$to ;;
        *) self=$(dirname "$self")/$to ;;
    esac
done
exec "$(dirname "$self")/python3" -m pip "$@"
"#;

/// For this source `repo` is a Python series such as `3.15`.
pub fn check_series(repo: &str) -> Result<()> {
    let plain = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    match repo.split_once('.') {
        Some((major, minor)) if plain(major) && plain(minor) => Ok(()),
        _ => bail!("`repo` must be a Python series such as `3.15`, not `{repo}` (check `repo`)"),
    }
}

/// The latest version of `series` that has this platform's file. `file` is the
/// definition's file name, with `{version}`.
pub fn latest(series: &str, file: &str) -> Result<String> {
    let index = net::text(INDEX)?;
    // A security release can be source only, so go down until a folder has the file.
    for version in versions(&index, series) {
        if exists(&download_url(&version, &defs::expand(file, &version)))? {
            return Ok(version);
        }
    }
    bail!("python.org has no Python {series} file `{file}` (check `repo` and `file`)")
}

/// The versions of `series` that the index lists, newest first.
fn versions(index: &str, series: &str) -> Vec<String> {
    let mut patches: Vec<u32> = index
        .split("href=\"")
        .skip(1)
        .filter_map(|link| link.split_once('"'))
        .filter_map(|(target, _)| patch_of(target.strip_suffix('/')?, series))
        .collect();
    patches.sort_unstable_by(|a, b| b.cmp(a));
    patches.dedup();
    patches.iter().map(|p| format!("{series}.{p}")).collect()
}

/// The patch number when `version` is `<series>.<patch>`.
fn patch_of(version: &str, series: &str) -> Option<u32> {
    let patch = version.strip_prefix(series)?.strip_prefix('.')?;
    let digits = !patch.is_empty() && patch.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| patch.parse().ok()).flatten()
}

/// Refuse a version given by name that is not a version of `series`.
pub fn check_version(version: &str, series: &str) -> Result<()> {
    if patch_of(version, series).is_none() {
        bail!("`{version}` is not a Python {series} version; use `{series}.<patch>`");
    }
    Ok(())
}

pub fn download_url(version: &str, file: &str) -> String {
    format!("{INDEX}{version}/{file}")
}

/// Whether the file is there to download.
pub fn exists(url: &str) -> Result<bool> {
    net::exists(url)
}

/// Turn the downloaded package into a Python that runs from `dest`, which must not
/// exist yet.
pub fn unpack(package: &Path, version: &str, dest: &Path) -> Result<()> {
    let series = version
        .rsplit_once('.')
        .map(|(series, _)| series)
        .with_context(|| format!("`{version}` is not a Python version"))?;
    check_signature(package)?;

    let mut expanded = dest.as_os_str().to_owned();
    expanded.push(".pkg");
    let expanded = PathBuf::from(expanded);
    if expanded.exists() {
        std::fs::remove_dir_all(&expanded)?;
    }
    let result = take_framework(package, series, &expanded, dest);
    let _ = std::fs::remove_dir_all(&expanded);
    result?;

    relocate(dest, series)?;
    let stdlib = dest.join("lib").join(format!("python{series}"));
    write_new(&stdlib.join("sitecustomize.py"), SITECUSTOMIZE)?;
    add_commands(dest, series)
}

/// Refuse a package that the Python Software Foundation did not sign.
fn check_signature(package: &Path) -> Result<()> {
    let out = Command::new("/usr/sbin/pkgutil")
        .arg("--check-signature")
        .arg(package)
        .output()
        .context("cannot run pkgutil")?;
    if !out.status.success() || !signed_by_python(&String::from_utf8_lossy(&out.stdout)) {
        bail!("the package is not signed by the Python Software Foundation; not installing");
    }
    Ok(())
}

/// Whether the first certificate in `pkgutil`'s report, the signer's, is Python's.
fn signed_by_python(report: &str) -> bool {
    report
        .lines()
        .find_map(|line| line.trim().strip_prefix("1. "))
        .is_some_and(|signer| signer == SIGNER)
}

/// Unpack the package into `expanded` and move the framework's version folder to `dest`.
fn take_framework(package: &Path, series: &str, expanded: &Path, dest: &Path) -> Result<()> {
    run(Command::new("/usr/sbin/pkgutil")
        .arg("--expand-full")
        .arg(package)
        .arg(expanded))?;
    let framework = expanded
        .join("Python_Framework.pkg/Payload/Versions")
        .join(series);
    if !framework.is_dir() {
        bail!("the package has no Python {series} framework");
    }
    std::fs::rename(&framework, dest)
        .with_context(|| format!("cannot move into {}", dest.display()))
}

/// Make every library path in the framework relative, then re-sign the changed files.
fn relocate(root: &Path, series: &str) -> Result<()> {
    let prefix = format!("{INSTALLED}{series}/");
    let mut changed = Vec::new();
    for file in files(root)? {
        let mut data =
            std::fs::read(&file).with_context(|| format!("cannot read {}", file.display()))?;
        let inside = file
            .parent()
            .and_then(|p| p.strip_prefix(root).ok())
            .context("file outside the package")?;
        let relative = |path: &str| {
            path.strip_prefix(&prefix)
                .map(|target| loader_path(inside, target))
        };
        if macho::rewrite(&mut data, relative)
            .with_context(|| format!("cannot relocate {}", file.display()))?
        {
            make_writable(&file)?;
            std::fs::write(&file, data)
                .with_context(|| format!("cannot write {}", file.display()))?;
            changed.push(file);
        }
    }
    if changed.is_empty() {
        bail!("nothing to relocate; the package is not laid out as expected");
    }
    // Deepest first: signing a bundle's main file looks at what is nested in it.
    changed.sort_by_key(|f| std::cmp::Reverse(f.components().count()));
    for file in changed {
        run(Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&file))?;
    }
    Ok(())
}

/// The path to `target`, relative to the folder `from`; both relative to the package.
fn loader_path(from: &Path, target: &str) -> String {
    let from: Vec<_> = from.components().collect();
    let target: Vec<Component> = Path::new(target).components().collect();
    let shared = from.iter().zip(&target).take_while(|(a, b)| a == b).count();
    let mut path = String::from("@loader_path");
    for _ in shared..from.len() {
        path.push_str("/..");
    }
    for part in &target[shared..] {
        path.push('/');
        path.push_str(&part.as_os_str().to_string_lossy());
    }
    path
}

/// Every plain file under `dir`; symlinks are not followed.
fn files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder)
            .with_context(|| format!("cannot read {}", folder.display()))?
        {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() && entry.path().extension() != Some(OsStr::new("class")) {
                found.push(entry.path());
            }
        }
    }
    Ok(found)
}

/// Install the bundled pip and add the `python` and `pip` commands.
fn add_commands(root: &Path, series: &str) -> Result<()> {
    let bin = root.join("bin");
    run(Command::new(bin.join("python3")).args(["-I", "-m", "ensurepip"]))?;
    // pip's own scripts name the temporary folder the package is in right now.
    for name in ["pip", "pip3", &format!("pip{series}")] {
        let script = bin.join(name);
        let _ = std::fs::remove_file(&script);
        write_new(&script, PIP)?;
        make_executable(&script)?;
    }
    std::os::unix::fs::symlink("python3", bin.join("python"))
        .context("cannot create the `python` command")
}

fn write_new(path: &Path, text: &str) -> Result<()> {
    std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
}

fn make_writable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)?.permissions().mode();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | 0o200))
        .with_context(|| format!("cannot change {}", path.display()))
}

fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("cannot make {} executable", path.display()))
}

/// Run a system tool; on failure report what it said.
fn run(command: &mut Command) -> Result<()> {
    let name = Path::new(command.get_program())
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let out = command
        .output()
        .with_context(|| format!("cannot run {name}"))?;
    if !out.status.success() {
        bail!(
            "{name} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_series_is_major_dot_minor() {
        assert!(check_series("3.15").is_ok());
        for bad in ["", "3", "3.", ".15", "3.15.2", "3.x", "../3.15", "cpython"] {
            assert!(check_series(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn lists_the_versions_of_a_series_newest_first() {
        let index = r#"<a href="../">../</a>
            <a href="3.15.0/">3.15.0/</a>   <a href="3.15.10/">3.15.10/</a>
            <a href="3.15.2/">3.15.2/</a>   <a href="3.150.1/">3.150.1/</a>
            <a href="3.14.9/">3.14.9/</a>   <a href="3.16.0a2/">odd</a>
            <a href="3.15/">3.15/</a>"#;
        assert_eq!(versions(index, "3.15"), ["3.15.10", "3.15.2", "3.15.0"]);
        assert!(versions(index, "3.16").is_empty());
        assert!(versions("", "3.15").is_empty());
    }

    #[test]
    fn a_version_by_name_must_be_of_the_series() {
        assert!(check_version("3.15.3", "3.15").is_ok());
        for bad in [
            "3.15",
            "3.14.3",
            "3.150.3",
            "3.15.3a1",
            "3.15.3+20261210",
            "3.15.+3",
        ] {
            assert!(check_version(bad, "3.15").is_err(), "{bad}");
        }
    }

    #[test]
    fn builds_download_links() {
        assert_eq!(
            download_url("3.15.3", "python-3.15.3-macos11.pkg"),
            "https://www.python.org/ftp/python/3.15.3/python-3.15.3-macos11.pkg"
        );
    }

    #[test]
    fn accepts_only_pythons_signature() {
        let report = |signer: &str| {
            format!("Package \"x\":\n   Certificate Chain:\n    1. {signer}\n    2. Other\n")
        };
        assert!(signed_by_python(&report(SIGNER)));
        assert!(!signed_by_python(&report(
            "Developer ID Installer: Someone Else (AAAAAAAAAA)"
        )));
        // Python further down the chain is not the signer.
        assert!(!signed_by_python(&format!(
            "    1. Someone\n    2. {SIGNER}\n"
        )));
        assert!(!signed_by_python("Status: no signature"));
    }

    #[test]
    fn makes_paths_relative_to_the_file() {
        let to = |from: &str, target: &str| loader_path(Path::new(from), target);
        assert_eq!(to("", "Python"), "@loader_path/Python");
        assert_eq!(to("bin", "Python"), "@loader_path/../Python");
        assert_eq!(
            to("lib", "lib/libssl.3.dylib"),
            "@loader_path/libssl.3.dylib"
        );
        assert_eq!(
            to("lib/python3.15/lib-dynload", "lib/libssl.3.dylib"),
            "@loader_path/../../libssl.3.dylib"
        );
    }

    #[test]
    fn pip_runs_the_python_beside_it_through_links() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("pkgs/python/1/bin");
        let bins = dir.path().join("bins");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&bins).unwrap();
        std::fs::write(bin.join("pip"), PIP).unwrap();
        std::fs::write(bin.join("python3"), "#!/bin/sh\necho \"$@\"\n").unwrap();
        for name in ["pip", "python3"] {
            make_executable(&bin.join(name)).unwrap();
        }
        std::os::unix::fs::symlink("../pkgs/python/1/bin/pip", bins.join("pip")).unwrap();

        let out = Command::new(bins.join("pip")).arg("list").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "-m pip list\n");
    }

    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn finds_the_latest_version_on_python_org() {
        let file = "python-{version}-macos11.pkg";
        let version = latest("3.15", file).unwrap();
        assert!(version.starts_with("3.15."), "{version}");
        assert!(!exists(&download_url("3.15.999", "python-3.15.999-macos11.pkg")).unwrap());
    }
}
