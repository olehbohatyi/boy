//! Unpacking release files.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Component, Path};

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// The release file is the executable itself.
    Bare,
    TarGz,
    TarXz,
    Zip,
}

impl Kind {
    pub fn of(file: &str) -> Self {
        if file.ends_with(".tar.gz") || file.ends_with(".tgz") {
            Kind::TarGz
        } else if file.ends_with(".tar.xz") || file.ends_with(".txz") {
            Kind::TarXz
        } else if file.ends_with(".zip") {
            Kind::Zip
        } else {
            Kind::Bare
        }
    }
}

/// Unpack `archive` into the existing folder `dest`. Entries that would land
/// outside `dest` (`..`, absolute paths) are refused by both readers.
pub fn extract(archive: &Path, kind: Kind, dest: &Path) -> Result<()> {
    let file = File::open(archive).with_context(|| format!("cannot read {}", archive.display()))?;
    let reader = BufReader::new(file);
    match kind {
        Kind::TarGz => {
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(reader));
            tar.set_preserve_permissions(true);
            tar.unpack(dest).context("cannot unpack .tar.gz")
        }
        Kind::Zip => {
            let mut zip = zip::ZipArchive::new(reader).context("cannot open .zip")?;
            let root = dest.canonicalize()?;
            for i in 0..zip.len() {
                let mut entry = zip.by_index(i)?;
                let Some(rel) = entry.enclosed_name() else {
                    bail!("unsafe path in .zip entry {i}");
                };
                let out = dest.join(&rel);
                if entry.is_dir() {
                    std::fs::create_dir_all(&out)?;
                    continue;
                }
                let parent = out.parent().expect("inside dest");
                std::fs::create_dir_all(parent)?;
                if entry.is_symlink() {
                    // The entry's data is the link's target.
                    let mut target = String::new();
                    entry.read_to_string(&mut target)?;
                    // The real folder the link goes in: its own path may hold links.
                    check_link(&root, &parent.canonicalize()?, &rel, &target)?;
                    std::os::unix::fs::symlink(&target, &out)
                        .with_context(|| format!("cannot create {}", out.display()))?;
                    continue;
                }
                let mut f = File::create(&out)?;
                std::io::copy(&mut entry, &mut f)?;
                if let Some(mode) = entry.unix_mode() {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode & 0o777))?;
                }
            }
            Ok(())
        }
        Kind::TarXz => {
            // lzma-rs has no streaming xz reader, so unpack the .tar next to the archive
            // (inside temp/) and remove it whatever happens.
            let mut tar_path = archive.as_os_str().to_owned();
            tar_path.push(".tar");
            let tar_path = std::path::PathBuf::from(tar_path);
            let result = unxz(reader, &tar_path).and_then(|()| {
                let file = File::open(&tar_path)
                    .with_context(|| format!("cannot read {}", tar_path.display()))?;
                let mut tar = tar::Archive::new(BufReader::new(file));
                tar.set_preserve_permissions(true);
                tar.unpack(dest).context("cannot unpack .tar.xz")
            });
            let _ = std::fs::remove_file(&tar_path);
            result
        }
        Kind::Bare => bail!("not an archive"),
    }
}

/// A link made from a `.zip` entry must stay inside the package, whatever else the
/// archive holds. So the target is relative and has `..` only at its start, and those
/// do not climb above `root`, counted from `parent`, the real folder the link is in
/// (no links left in it). Every link then ends inside `root`; a later one that goes
/// through it does too. Checking the text alone would not be enough: `a/b -> ..`
/// followed by `c -> a/b/..` leaves `root`.
fn check_link(root: &Path, parent: &Path, link: &Path, target: &str) -> Result<()> {
    let outside = || {
        anyhow::anyhow!(
            "`{}` in the .zip points outside the package",
            link.display()
        )
    };
    let mut depth = parent
        .strip_prefix(root)
        .map_err(|_| outside())?
        .components()
        .count();
    let mut climbing = true;
    for part in Path::new(target).components() {
        match part {
            Component::ParentDir if climbing => {
                depth = depth.checked_sub(1).ok_or_else(outside)?;
            }
            Component::Normal(_) => climbing = false,
            Component::CurDir => {}
            _ => return Err(outside()),
        }
    }
    Ok(())
}

/// Decompress an xz stream into the file `out`.
fn unxz(mut reader: impl std::io::BufRead, out: &Path) -> Result<()> {
    let file = File::create(out).with_context(|| format!("cannot write {}", out.display()))?;
    let mut writer = std::io::BufWriter::new(file);
    lzma_rs::xz_decompress(&mut reader, &mut writer)
        .map_err(|e| anyhow::anyhow!("{e:?}"))
        .context("cannot unpack .tar.xz; the download may be damaged")?;
    std::io::Write::flush(&mut writer)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn detects_kinds() {
        assert_eq!(Kind::of("jq-macos-amd64"), Kind::Bare);
        assert_eq!(
            Kind::of("just-1.59.0-x86_64-apple-darwin.tar.gz"),
            Kind::TarGz
        );
        assert_eq!(Kind::of("x.tgz"), Kind::TarGz);
        assert_eq!(Kind::of("helix-25.07.1-x86_64-macos.tar.xz"), Kind::TarXz);
        assert_eq!(Kind::of("x.zip"), Kind::Zip);
    }

    fn tar_gz(path: &Path, entries: &[(&str, &[u8], u32)]) {
        let enc = flate2::write::GzEncoder::new(File::create(path).unwrap(), Default::default());
        let mut tar = tar::Builder::new(enc);
        for (name, data, mode) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(*mode);
            h.set_cksum();
            tar.append_data(&mut h, name, *data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn unpacks_tar_gz_with_subfolders_and_modes() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.tar.gz");
        tar_gz(
            &archive,
            &[
                ("pkg/tool", b"#!/bin/sh\n", 0o755),
                ("pkg/README", b"hi", 0o644),
            ],
        );
        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        extract(&archive, Kind::TarGz, &dest).unwrap();

        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dest.join("pkg/tool"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(std::fs::read(dest.join("pkg/README")).unwrap(), b"hi");
    }

    fn tar_xz(path: &Path, entries: &[(&str, &[u8], u32)]) {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, data, mode) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(*mode);
            h.set_cksum();
            tar.append_data(&mut h, name, *data).unwrap();
        }
        let raw = tar.into_inner().unwrap();
        let mut xz = Vec::new();
        lzma_rs::xz_compress(&mut raw.as_slice(), &mut xz).unwrap();
        std::fs::write(path, xz).unwrap();
    }

    #[test]
    fn unpacks_tar_xz_and_leaves_no_temporary_tar() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("helix.tar.xz.part");
        tar_xz(
            &archive,
            &[
                ("helix/hx", b"#!/bin/sh\n", 0o755),
                ("helix/runtime/themes/x.toml", b"x", 0o644),
            ],
        );
        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        extract(&archive, Kind::TarXz, &dest).unwrap();

        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dest.join("helix/hx"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(
            std::fs::read(dest.join("helix/runtime/themes/x.toml")).unwrap(),
            b"x"
        );
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 2, "only the archive and out/: {left:?}");
    }

    #[test]
    fn damaged_tar_xz_is_an_error_and_leaves_no_temporary_tar() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("bad.tar.xz");
        std::fs::write(&archive, b"not xz at all").unwrap();
        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let err = extract(&archive, Kind::TarXz, &dest).unwrap_err();
        assert!(
            format!("{err:#}").contains("cannot unpack .tar.xz"),
            "{err:#}"
        );
        assert!(!dir.path().join("bad.tar.xz.tar").exists());
    }

    #[test]
    fn unpacks_zip() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.zip");
        {
            let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
            let opts = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
            zip.start_file("pkg/tool", opts).unwrap();
            zip.write_all(b"#!/bin/sh\n").unwrap();
            zip.finish().unwrap();
        }
        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        extract(&archive, Kind::Zip, &dest).unwrap();

        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dest.join("pkg/tool"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    /// A `.zip` with the files `files` and the links `links` (name, target).
    fn zip_with_links(path: &Path, files: &[&str], links: &[(&str, &str)]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
        for name in files {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(b"x").unwrap();
        }
        for (name, target) in links {
            zip.add_symlink(*name, *target, opts).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn unpacks_zip_symlinks_as_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.zip");
        zip_with_links(
            &archive,
            &["App/lib/real.txt"],
            &[
                ("App/lib/short", "real.txt"),
                ("App/bin/up", "../lib/real.txt"),
                ("App/Versions/Current", "A"),
            ],
        );
        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        extract(&archive, Kind::Zip, &dest).unwrap();

        let target = |name: &str| std::fs::read_link(dest.join(name)).unwrap();
        assert_eq!(
            target("App/lib/short"),
            std::path::PathBuf::from("real.txt")
        );
        assert_eq!(
            target("App/bin/up"),
            std::path::PathBuf::from("../lib/real.txt")
        );
        // The link works, and a link to something not there yet is still a link.
        assert_eq!(std::fs::read(dest.join("App/bin/up")).unwrap(), b"x");
        assert_eq!(
            target("App/Versions/Current"),
            std::path::PathBuf::from("A")
        );
    }

    #[test]
    fn refuses_zip_symlinks_that_leave_the_package() {
        for target in [
            "/etc/passwd",
            "../../outside",
            "../../../x",
            "a/../../..",
            "a/../../x",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let archive = dir.path().join("a.zip");
            zip_with_links(&archive, &[], &[("App/link", target)]);
            let dest = dir.path().join("out");
            std::fs::create_dir(&dest).unwrap();
            let err = extract(&archive, Kind::Zip, &dest).unwrap_err().to_string();
            assert!(
                err.contains("points outside the package"),
                "{target}: {err}"
            );
            assert!(std::fs::symlink_metadata(dest.join("App/link")).is_err());
        }
    }

    /// Links in a chain, each fine on its own text, must not lead out either.
    #[test]
    fn refuses_a_chain_of_zip_symlinks_that_leaves_the_package() {
        let chains: [&[(&str, &str)]; 2] = [
            // `c` would be the folder above the package; `c/evil` would be written there.
            &[("a/b", ".."), ("c", "a/b/..")],
            // `a/b` is the package root, so `../x` from there is outside it.
            &[("a/b", ".."), ("a/b/link", "../x")],
        ];
        for chain in chains {
            let dir = tempfile::tempdir().unwrap();
            // The links come first, then a file that would go through them.
            let archive = dir.path().join("a.zip");
            {
                let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
                let opts = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
                for (name, target) in chain {
                    zip.add_symlink(*name, *target, opts).unwrap();
                }
                zip.start_file("c/evil", opts).unwrap();
                zip.write_all(b"x").unwrap();
                zip.finish().unwrap();
            }
            let dest = dir.path().join("out");
            std::fs::create_dir(&dest).unwrap();
            let err = extract(&archive, Kind::Zip, &dest).unwrap_err().to_string();
            assert!(
                err.contains("points outside the package"),
                "{chain:?}: {err}"
            );
            // Nothing was written next to the package folder.
            assert!(!dir.path().join("evil").exists(), "{chain:?}");
        }
    }

    #[test]
    fn allows_zip_symlinks_that_stay_inside() {
        let root = Path::new("/r");
        let check = |parent: &str, target: &str| {
            check_link(root, &root.join(parent), Path::new("link"), target)
        };
        for (parent, target) in [
            ("a/b", "../x"),
            ("a/b", "../../x"),
            ("", "a/b"),
            ("a", "./b"),
            ("a/b", "../../lib/x/y"),
        ] {
            assert!(check(parent, target).is_ok(), "{parent}: {target}");
        }
        // One step too many from the top, or `..` after a name.
        assert!(check("a", "../../x").is_err());
        assert!(check("", "..").is_err());
        assert!(check("a", "b/../c").is_err());
        assert!(check_link(root, Path::new("/elsewhere"), Path::new("l"), "x").is_err());
    }
}
