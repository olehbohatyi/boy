//! Unpacking release files: archives, and `.dmg` images holding a macOS app.

mod image;

use std::fs::File;
use std::io::{BufReader, ErrorKind, Read};
use std::path::{Component, Path};
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, bail};

use image::{Image, Tool};

use crate::stop;
use crate::talk::show;
use crate::text;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Form {
    /// The release file is the executable itself.
    Bare,
    TarGz,
    TarXz,
    Zip,
    /// A disk image with a macOS app; see `Opened`. An app may also come in a `.zip`.
    Dmg,
}

impl Form {
    pub fn of(file: &str) -> Self {
        if file.ends_with(".tar.gz") || file.ends_with(".tgz") {
            Form::TarGz
        } else if file.ends_with(".tar.xz") || file.ends_with(".txz") {
            Form::TarXz
        } else if file.ends_with(".zip") {
            Form::Zip
        } else if file.ends_with(".dmg") {
            Form::Dmg
        } else {
            Form::Bare
        }
    }
}

/// An error of reading an archive, with a word on the file when that is what is wrong, and
/// not, say, a full disk.
fn unreadable(error: std::io::Error) -> anyhow::Error {
    let damaged = matches!(
        error.kind(),
        ErrorKind::InvalidData | ErrorKind::InvalidInput | ErrorKind::UnexpectedEof
    );
    let error = anyhow::Error::new(error);
    if damaged {
        error.context(format!("\n{}", text::DAMAGED))
    } else {
        error
    }
}

/// Unpack `archive` into the existing folder `dest`. Entries that would land
/// outside `dest` (`..`, absolute paths) are refused by both readers.
pub fn extract(archive: &Path, form: Form, dest: &Path) -> Result<()> {
    let file = File::open(archive).with_context(|| format!("cannot read {}", show(archive)))?;
    let reader = BufReader::new(stop::Reader(file));
    match form {
        Form::TarGz => {
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(reader));
            tar.set_preserve_permissions(true);
            tar.unpack(dest).map_err(unreadable)
        }
        Form::Zip => {
            let mut zip = zip::ZipArchive::new(reader)
                .with_context(|| format!("cannot open .zip\n{}", text::DAMAGED))?;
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
                    check_link(&root, &parent.canonicalize()?, &rel, &target, ".zip")?;
                    std::os::unix::fs::symlink(&target, &out)
                        .with_context(|| format!("cannot create {}", show(&out)))?;
                    continue;
                }
                let mut f = File::create(&out)?;
                std::io::copy(&mut entry, &mut f).map_err(unreadable)?;
                if let Some(mode) = entry.unix_mode() {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode & 0o777))?;
                }
            }
            Ok(())
        }
        Form::TarXz => {
            // lzma-rs has no streaming xz reader, so unpack the .tar next to the archive
            // (inside temp/) and remove it whatever happens.
            let mut tar_path = archive.as_os_str().to_owned();
            tar_path.push(".tar");
            let tar_path = std::path::PathBuf::from(tar_path);
            let result = unxz(reader, &tar_path).and_then(|()| {
                let file = File::open(&tar_path)
                    .with_context(|| format!("cannot read {}", show(&tar_path)))?;
                let mut tar = tar::Archive::new(BufReader::new(stop::Reader(file)));
                tar.set_preserve_permissions(true);
                tar.unpack(dest).map_err(unreadable)
            });
            let _ = std::fs::remove_file(&tar_path);
            result
        }
        Form::Bare | Form::Dmg => bail!("not an archive"),
    }
}

/// A link from a `.zip` or a `.dmg` (`what`) must stay inside the package, whatever
/// else the file holds. So the target is relative and has `..` only at its start, and those
/// do not climb above `root`, counted from `parent`, the real folder the link is in
/// (no links left in it). Every link then ends inside `root`; a later one that goes
/// through it does too. Checking the text alone would not be enough: `a/b -> ..`
/// followed by `c -> a/b/..` leaves `root`.
fn check_link(root: &Path, parent: &Path, link: &Path, target: &str, what: &str) -> Result<()> {
    let outside = || anyhow::anyhow!("`{}` in the {what} points outside the package", show(link));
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

/// How boy gets at the app in a release file.
#[derive(Debug, Clone, Copy, PartialEq)]
enum How {
    /// Mount the `.dmg` with this tool.
    Image(Tool),
    /// Unpack the `.zip` with `ditto`.
    Zip,
}

impl How {
    fn of(file: &Path, form: Form, mount: &Path) -> Result<Self> {
        match form {
            Form::Dmg => Ok(How::Image(Tool::pick(file, mount))),
            Form::Zip => Ok(How::Zip),
            _ => bail!("the file of an app must be a .dmg or a .zip"),
        }
    }

    fn what(self) -> &'static str {
        match self {
            How::Image(_) => ".dmg",
            How::Zip => ".zip",
        }
    }
}

/// An app in its release file, open for everything boy does with it: a mounted image,
/// unmounted when dropped, or an unpacked `.zip`, deleted when dropped.
pub struct Opened {
    /// The name of the app, such as `Zed.app`, and its path, with no links left in it.
    name: String,
    app: std::path::PathBuf,
    what: &'static str,
    _held: Held,
}

/// What must be cleaned up after an opened release file.
enum Held {
    Image(#[allow(dead_code)] Image),
    Unpacked(std::path::PathBuf),
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Held::Unpacked(dir) = self {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl Opened {
    /// Open the release `file` (a `.dmg` or a `.zip`, as `form` says) on the folder
    /// `mount` in `temp/` and find `app` in it, a name such as `Zed.app`: a real folder
    /// whose links all stay inside it.
    pub fn new(file: &Path, form: Form, app: &str, mount: &Path) -> Result<Self> {
        Self::with(How::of(file, form, mount)?, file, app, mount)
    }

    fn with(how: How, file: &Path, app: &str, mount: &Path) -> Result<Self> {
        if app.contains('/') || app.starts_with('.') || !app.ends_with(".app") {
            bail!("`{app}` is not an app name such as `Zed.app` (check `path`)");
        }
        let held = match how {
            How::Image(tool) => Held::Image(Image::attach(file, mount, tool)?),
            How::Zip => unzip_app(file, mount)?,
        };
        let what = how.what();
        let source = mount.join(app);
        // A real folder: an image may hold a link of that name to anywhere.
        if !std::fs::symlink_metadata(&source).is_ok_and(|m| m.is_dir()) {
            bail!("there is no `{app}` in the {what} (check `path`)");
        }
        let name = app.to_string();
        let app = source.canonicalize()?;
        check_links(&app, &app, what)?;
        Ok(Self {
            name,
            app,
            what,
            _held: held,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Where the app is while the file is open.
    pub fn app(&self) -> &Path {
        &self.app
    }

    /// Copy the app to `dest`, which must not exist yet. On an error nothing is left there.
    pub fn copy(&self, dest: &Path) -> Result<()> {
        if std::fs::symlink_metadata(dest).is_ok() {
            bail!("{} already exists", show(dest));
        }
        // `ditto` keeps the signature, links, permissions and attributes of an app.
        let copied = run(Command::new("/usr/bin/ditto").arg(&self.app).arg(dest)).map(drop);
        if copied.is_err() {
            let _ = std::fs::remove_dir_all(dest);
        }
        copied.with_context(|| format!("cannot copy `{}` out of the {}", self.name, self.what))
    }
}

/// Unpack the `.zip` into `dest` with `ditto -x -k`, which keeps the signature, links
/// and attributes of an app: unpacked any other way, an app such as Sublime Text's
/// fails its signature check. `ditto` is not trusted with paths: the entries are read
/// first, and an archive with an entry outside `dest` or one inside a link is refused.
fn unzip_app(zip: &Path, dest: &Path) -> Result<Held> {
    check_zip_names(zip)?;
    // Only boy uses this name: it is left over from a run that was killed.
    if std::fs::symlink_metadata(dest).is_ok() {
        std::fs::remove_dir_all(dest).with_context(|| format!("cannot delete {}", show(dest)))?;
    }
    let held = Held::Unpacked(dest.to_path_buf());
    run(Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(zip)
        .arg(dest))
    .with_context(|| format!("cannot unpack the .zip\n{}", text::DAMAGED))?;
    Ok(held)
}

/// Every entry of the `.zip` stays inside the folder it is unpacked into: no absolute
/// path, no `..`, and none below an entry that is a link, through which `ditto` would
/// write anywhere.
fn check_zip_names(zip: &Path) -> Result<()> {
    let file = File::open(zip).with_context(|| format!("cannot read {}", show(zip)))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file))
        .with_context(|| format!("cannot open .zip\n{}", text::DAMAGED))?;
    let mut names = Vec::new();
    let mut links = std::collections::BTreeSet::new();
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        let Some(rel) = entry.enclosed_name() else {
            bail!("unsafe path in .zip entry {i}");
        };
        if entry.is_symlink() {
            links.insert(folded(&rel));
        }
        names.push(rel);
    }
    for name in &names {
        if let Some(link) = name
            .ancestors()
            .skip(1)
            .find(|a| links.contains(&folded(a)))
        {
            bail!(
                "`{}` in the .zip is inside the link `{}`",
                show(name),
                show(link)
            );
        }
    }
    Ok(())
}

/// A path as a case-insensitive file system such as APFS sees it: `X` and `x` are one
/// name, so a link `X` holds an entry `x/evil` too.
fn folded(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// Unmount what a killed boy left mounted on `mount`, if anything is.
pub fn close_left(mount: &Path) {
    image::close_left(mount);
}

/// Check every link below `dir`, a folder of the app at `root`, which came out of a
/// `what` (`.dmg` or `.zip`).
fn check_links(root: &Path, dir: &Path, what: &str) -> Result<()> {
    let entries = std::fs::read_dir(dir).with_context(|| format!("cannot read {}", show(dir)))?;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            check_links(root, &path, what)?;
        } else if kind.is_symlink() {
            let target = std::fs::read_link(&path)?;
            let rel = path.strip_prefix(root).unwrap_or(&path);
            check_link(root, dir, rel, &target.to_string_lossy(), what)?;
        }
    }
    Ok(())
}

/// Run a system tool quietly and return what it printed; on failure report its stderr.
fn run(command: &mut Command) -> Result<String> {
    let tool = command.get_program().to_string_lossy().into_owned();
    let out = command
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("cannot run {tool}"))?;
    printed(&tool, &out)
}

/// What `tool` printed, or an error with its stderr when it failed.
fn printed(tool: &str, out: &Output) -> Result<String> {
    if !out.status.success() {
        bail!(
            "{tool} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Decompress an xz stream into the file `out`.
fn unxz(mut reader: impl std::io::BufRead, out: &Path) -> Result<()> {
    let file = File::create(out).with_context(|| format!("cannot write {}", show(out)))?;
    let mut writer = std::io::BufWriter::new(file);
    lzma_rs::xz_decompress(&mut reader, &mut writer)
        .map_err(|e| anyhow::anyhow!("{e:?}"))
        .with_context(|| format!("\n{}", text::DAMAGED))?;
    std::io::Write::flush(&mut writer)?;
    Ok(())
}

#[cfg(test)]
pub mod tests {
    pub use super::image::tests::image;
    use super::*;
    use std::io::Write;

    /// Open `file`, copy the app to `dest` and close it again.
    pub fn copy_app(file: &Path, form: Form, app: &str, mount: &Path, dest: &Path) -> Result<()> {
        Opened::new(file, form, app, mount)?.copy(dest)
    }

    #[test]
    fn detects_kinds() {
        assert_eq!(Form::of("jq-macos-amd64"), Form::Bare);
        assert_eq!(
            Form::of("just-1.59.0-x86_64-apple-darwin.tar.gz"),
            Form::TarGz
        );
        assert_eq!(Form::of("x.tgz"), Form::TarGz);
        assert_eq!(Form::of("helix-25.07.1-x86_64-macos.tar.xz"), Form::TarXz);
        assert_eq!(Form::of("x.zip"), Form::Zip);
        assert_eq!(Form::of("Zed-x86_64.dmg"), Form::Dmg);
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
        extract(&archive, Form::TarGz, &dest).unwrap();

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
        extract(&archive, Form::TarXz, &dest).unwrap();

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
        let err = extract(&archive, Form::TarXz, &dest).unwrap_err();
        assert!(
            format!("{err:#}").contains("the file is damaged"),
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
        extract(&archive, Form::Zip, &dest).unwrap();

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
        extract(&archive, Form::Zip, &dest).unwrap();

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
            let err = extract(&archive, Form::Zip, &dest).unwrap_err().to_string();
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
            let err = extract(&archive, Form::Zip, &dest).unwrap_err().to_string();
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
            check_link(root, &root.join(parent), Path::new("link"), target, ".zip")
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
        assert!(check_link(root, Path::new("/elsewhere"), Path::new("l"), "x", ".zip").is_err());
    }

    /// `Test.app` with an executable and a link to it, as frameworks in real apps have.
    pub fn app(root: &Path) {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let macos = root.join("Test.app/Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::write(macos.join("test"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(macos.join("test"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        symlink("test", macos.join("also")).unwrap();
    }

    /// A `.zip` of `Test.app` as `ditto -c -k --keepParent` makes it, as releases are.
    pub fn app_zip(dir: &Path, fill: impl FnOnce(&Path)) -> std::path::PathBuf {
        let source = dir.join("zipsource");
        std::fs::create_dir_all(&source).unwrap();
        fill(&source);
        let zip = dir.join("x.zip");
        run(Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(source.join("Test.app"))
            .arg(&zip))
        .unwrap();
        zip
    }

    #[test]
    fn copies_an_app_out_of_a_zip_and_leaves_nothing_unpacked() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let zip = app_zip(dir, app);
        // The download in temp/ is not named `.zip`: `form` says what it is.
        let part = dir.join("x.part");
        std::fs::rename(&zip, &part).unwrap();
        let (mount, dest) = (dir.join("mount"), dir.join("Out.app"));
        copy_app(&part, Form::Zip, "Test.app", &mount, &dest).unwrap();
        assert!(dest.join("Contents/MacOS/test").is_file());
        let link = std::fs::read_link(dest.join("Contents/MacOS/also")).unwrap();
        assert_eq!(link, Path::new("test"), "a link stays a link");
        assert!(!mount.exists());

        // Open for more than one thing, gone when dropped.
        let opened = Opened::new(&part, Form::Zip, "Test.app", &mount).unwrap();
        assert!(opened.app().join("Contents/MacOS/test").is_file());
        assert!(opened.copy(&dest).is_err(), "never over something");
        opened.copy(&dir.join("Second.app")).unwrap();
        drop(opened);
        assert!(!mount.exists());
        // Left over from a run that was killed.
        std::fs::create_dir_all(mount.join("old")).unwrap();
        assert!(Opened::new(&part, Form::Zip, "Other.app", &mount).is_err());
        assert!(!mount.exists());
    }

    #[test]
    fn refuses_a_zip_whose_app_leaves_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let zip = app_zip(dir, |root| {
            app(root);
            std::os::unix::fs::symlink("/usr", root.join("Test.app/Contents/out")).unwrap();
        });
        let (mount, dest) = (dir.join("mount"), dir.join("Out.app"));
        let err = copy_app(&zip, Form::Zip, "Test.app", &mount, &dest).unwrap_err();
        assert!(err.to_string().contains("points outside"), "{err}");
        assert!(!dest.exists() && !mount.exists());

        // An entry below a link would be written wherever the link points.
        let bad = dir.join("bad.zip");
        zip_with_links(
            &bad,
            &["Test.app/Contents/x/evil"],
            &[("Test.app/Contents/x", "/tmp")],
        );
        let err = copy_app(&bad, Form::Zip, "Test.app", &mount, &dest).unwrap_err();
        assert!(err.to_string().contains("inside the link"), "{err}");
        assert!(!dest.exists() && !mount.exists());
        // The file system may not tell `X` from `x`: neither does the check.
        zip_with_links(
            &bad,
            &["Test.app/Contents/x/evil"],
            &[("Test.app/Contents/X", "/tmp")],
        );
        let err = copy_app(&bad, Form::Zip, "Test.app", &mount, &dest).unwrap_err();
        assert!(err.to_string().contains("inside the link"), "{err}");
        assert!(!dest.exists() && !mount.exists());

        let err = copy_app(&zip, Form::TarGz, "Test.app", &mount, &dest).unwrap_err();
        assert!(err.to_string().contains(".dmg or a .zip"), "{err}");
    }
}
