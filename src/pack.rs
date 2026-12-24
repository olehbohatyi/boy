//! Unpacking release files: archives, and `.dmg` images holding a macOS app.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Component, Path};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Form {
    /// The release file is the executable itself.
    Bare,
    TarGz,
    TarXz,
    Zip,
    /// A disk image with a macOS app; see `copy_app`. An app may also come in a `.zip`.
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

/// Unpack `archive` into the existing folder `dest`. Entries that would land
/// outside `dest` (`..`, absolute paths) are refused by both readers.
pub fn extract(archive: &Path, form: Form, dest: &Path) -> Result<()> {
    let file = File::open(archive).with_context(|| format!("cannot read {}", archive.display()))?;
    let reader = BufReader::new(file);
    match form {
        Form::TarGz => {
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(reader));
            tar.set_preserve_permissions(true);
            tar.unpack(dest).context("cannot unpack .tar.gz")
        }
        Form::Zip => {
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
                    check_link(&root, &parent.canonicalize()?, &rel, &target, ".zip")?;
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
        Form::TarXz => {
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
    let outside = || {
        anyhow::anyhow!(
            "`{}` in the {what} points outside the package",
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

/// The folder that holds the app of a release file while boy looks at it: a mounted
/// image, unmounted when dropped, or an unpacked `.zip`, deleted when dropped.
struct Opened {
    root: std::path::PathBuf,
    _image: Option<Image>,
    unpacked: bool,
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.unpacked {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

impl Opened {
    /// Open `file` on the folder `mount` inside `temp/` and find `app` in it, a real
    /// folder whose links all stay inside it.
    fn new(how: How, file: &Path, app: &str, mount: &Path) -> Result<(Self, std::path::PathBuf)> {
        if app.contains('/') || app.starts_with('.') || !app.ends_with(".app") {
            bail!("`{app}` is not an app name such as `Zed.app` (check `path`)");
        }
        let opened = match how {
            How::Image(tool) => {
                let image = Image::attach(file, mount, tool)?;
                Opened {
                    root: image.mount.clone(),
                    _image: Some(image),
                    unpacked: false,
                }
            }
            How::Zip => unzip_app(file, mount)?,
        };
        let source = opened.root.join(app);
        // A real folder: an image may hold a link of that name to anywhere.
        if !std::fs::symlink_metadata(&source).is_ok_and(|m| m.is_dir()) {
            bail!("there is no `{app}` in the {} (check `path`)", how.what());
        }
        let root = source.canonicalize()?;
        check_links(&root, &root, how.what())?;
        Ok((opened, root))
    }
}

/// Unpack the `.zip` into `dest` with `ditto -x -k`, which keeps the signature, links
/// and attributes of an app: unpacked any other way, an app such as Sublime Text's
/// fails its signature check. `ditto` is not trusted with paths: the entries are read
/// first, and an archive with an entry outside `dest` or one inside a link is refused.
fn unzip_app(zip: &Path, dest: &Path) -> Result<Opened> {
    check_zip_names(zip)?;
    // Only boy uses this name: it is left over from a run that was killed.
    if std::fs::symlink_metadata(dest).is_ok() {
        std::fs::remove_dir_all(dest)
            .with_context(|| format!("cannot delete {}", dest.display()))?;
    }
    let opened = Opened {
        root: dest.to_path_buf(),
        _image: None,
        unpacked: true,
    };
    run(Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(zip)
        .arg(dest))
    .context("cannot unpack the .zip; the download may be damaged")?;
    Ok(opened)
}

/// Every entry of the `.zip` stays inside the folder it is unpacked into: no absolute
/// path, no `..`, and none below an entry that is a link, through which `ditto` would
/// write anywhere.
fn check_zip_names(zip: &Path) -> Result<()> {
    let file = File::open(zip).with_context(|| format!("cannot read {}", zip.display()))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).context("cannot open .zip")?;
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
                name.display(),
                link.display()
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

/// Copy `app` (a name such as `Zed.app`) out of the release `file` (a `.dmg` or a
/// `.zip`, as `form` says) to `dest`, which must not exist yet. The file is opened on
/// the folder `mount` in `temp/`, and closed again whatever happens. On an error
/// nothing is left at `dest`.
pub fn copy_app(file: &Path, form: Form, app: &str, mount: &Path, dest: &Path) -> Result<()> {
    copy_with(How::of(file, form, mount)?, file, app, mount, dest)
}

fn copy_with(how: How, file: &Path, app: &str, mount: &Path, dest: &Path) -> Result<()> {
    if app.contains('/') || app.starts_with('.') || !app.ends_with(".app") {
        bail!("`{app}` is not an app name such as `Zed.app` (check `path`)");
    }
    if std::fs::symlink_metadata(dest).is_ok() {
        bail!("{} already exists", dest.display());
    }
    let (_opened, root) = Opened::new(how, file, app, mount)?;
    // `ditto` keeps the signature, links, permissions and attributes of an app.
    let copied = run(Command::new("/usr/bin/ditto").arg(&root).arg(dest)).map(drop);
    if copied.is_err() {
        let _ = std::fs::remove_dir_all(dest);
    }
    copied.with_context(|| format!("cannot copy `{app}` out of the {}", how.what()))
}

/// Open the release `file` (a `.dmg` or a `.zip`) on `mount`, call `look` with the path
/// of `app` inside it, and close it again whatever happens.
pub fn with_app<T>(
    file: &Path,
    form: Form,
    app: &str,
    mount: &Path,
    look: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    let (_opened, root) = Opened::new(How::of(file, form, mount)?, file, app, mount)?;
    look(&root)
}

/// Check every link below `dir`, a folder of the app at `root`, which came out of a
/// `what` (`.dmg` or `.zip`).
fn check_links(root: &Path, dir: &Path, what: &str) -> Result<()> {
    let entries =
        std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))?;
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

/// The system tool that mounts disk images.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Tool {
    /// `diskutil image`, which takes over from `hdiutil` (deprecated in macOS 27).
    Diskutil,
    /// `hdiutil`, for a macOS that does not know `diskutil image`.
    Hdiutil,
}

const DISKUTIL: &str = "/usr/sbin/diskutil";
const HDIUTIL: &str = "/usr/bin/hdiutil";

/// How long `hdiutil` may take to open an image: it reads the whole file to check it, so
/// a big one on a slow disk needs its time.
const OPEN: Duration = Duration::from_secs(180);
/// How long anything else about an image may take. Also for `diskutil` to open one:
/// `hdiutil` is tried after it.
const REST: Duration = Duration::from_secs(60);

/// `diskutil` got stuck in this run: it is not asked to open another image.
static SKIP_DISKUTIL: AtomicBool = AtomicBool::new(false);

impl Tool {
    /// `diskutil image` where this macOS has it, else `hdiutil`; asked once.
    fn find() -> Self {
        static TOOL: std::sync::OnceLock<Tool> = std::sync::OnceLock::new();
        *TOOL.get_or_init(|| {
            let known = Command::new(DISKUTIL)
                .args(["image", "attach", "-help"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if known { Tool::Diskutil } else { Tool::Hdiutil }
        })
    }

    /// The tool for these paths. `diskutil image` reads them as URLs: on macOS 13 a
    /// space, `%`, `#`, `?`, `[` or a non-ASCII letter makes it fail or read another
    /// path, so for any path with more than letters, digits and `/._-+:` `hdiutil`
    /// mounts the image. So it does for an image with a license agreement, such as
    /// Zed's: `diskutil image` refuses it (macOS 13) or opens a window with the license
    /// and waits for a click, without end when there is no one to click (macOS 15).
    fn pick(dmg: &Path, mount: &Path) -> Self {
        let plain = |path: &Path| {
            path.as_os_str()
                .as_encoded_bytes()
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || b"/._-+:".contains(&b))
        };
        if plain(dmg) && plain(mount) && Tool::find() == Tool::Diskutil && !has_license(dmg) {
            Tool::Diskutil
        } else {
            Tool::Hdiutil
        }
    }
}

/// Whether the image carries a license agreement. A file `hdiutil` cannot read has
/// none; mounting it says what is wrong.
fn has_license(dmg: &Path) -> bool {
    run_within(REST, Command::new(HDIUTIL).arg("imageinfo").arg(dmg))
        .is_ok_and(|info| info.contains("Software License Agreement: true"))
}

/// A mounted disk image, unmounted when dropped.
struct Image {
    mount: std::path::PathBuf,
    /// The whole disk of the image, such as `/dev/disk3`, if the tool said it.
    disk: Option<String>,
    tool: Tool,
}

impl Image {
    /// Mount `dmg` on `mount` with `tool`, or with `hdiutil` when `diskutil` is stuck.
    fn attach(dmg: &Path, mount: &Path, tool: Tool) -> Result<Self> {
        if tool == Tool::Hdiutil || SKIP_DISKUTIL.load(Ordering::Relaxed) {
            return Self::attach_with(dmg, mount, Tool::Hdiutil, OPEN);
        }
        let image = Self::attach_either(dmg, mount, REST);
        let stuck = match &image {
            Ok(image) => image.tool == Tool::Hdiutil,
            Err(e) => e.is::<Stuck>(),
        };
        if stuck {
            SKIP_DISKUTIL.store(true, Ordering::Relaxed);
        }
        image
    }

    /// `diskutil` gets `limit`, then `hdiutil` is tried: it goes another way in macOS and
    /// opens images while `diskutil` hangs.
    fn attach_either(dmg: &Path, mount: &Path, limit: Duration) -> Result<Self> {
        match Self::attach_with(dmg, mount, Tool::Diskutil, limit) {
            Err(e) if e.is::<Stuck>() => {
                eprintln!("diskutil does not open the .dmg; trying hdiutil");
                Self::attach_with(dmg, mount, Tool::Hdiutil, OPEN)
            }
            other => other,
        }
    }

    fn attach_with(dmg: &Path, mount: &Path, tool: Tool, limit: Duration) -> Result<Self> {
        std::fs::create_dir_all(mount)
            .with_context(|| format!("cannot create {}", mount.display()))?;
        let mut command = match tool {
            Tool::Diskutil => {
                let mut c = Command::new(DISKUTIL);
                c.args(["image", "attach", "-readOnly", "-nobrowse", "-mountPoint"]);
                c
            }
            Tool::Hdiutil => {
                let mut c = Command::new(HDIUTIL);
                c.args([
                    "attach",
                    "-nobrowse",
                    "-readonly",
                    "-noautoopen",
                    "-mountpoint",
                ]);
                c
            }
        };
        match run_within(limit, command.arg(mount).arg(dmg)) {
            Ok(out) => Ok(Self {
                mount: mount.to_path_buf(),
                disk: whole_disk(&out),
                tool,
            }),
            Err(e) if e.is::<Stuck>() => {
                detach_stray(dmg);
                let _ = std::fs::remove_dir(mount);
                Err(e).context("macOS does not open the .dmg; restart the Mac and run this again")
            }
            Err(e) => {
                let _ = std::fs::remove_dir(mount);
                // `hdiutil` asks to accept a license agreement in plain text, gets no
                // answer and cancels.
                Err(e).context("cannot open the .dmg; the download may be damaged")
            }
        }
    }

    fn detach(&self) -> Result<()> {
        match self.tool {
            Tool::Diskutil => {
                // `eject`, not `unmount`: that would leave the image attached.
                let disk = match &self.disk {
                    Some(disk) => std::ffi::OsStr::new(disk),
                    None => self.mount.as_os_str(),
                };
                let eject = || run_within(REST, Command::new(DISKUTIL).arg("eject").arg(disk));
                eject().or_else(|_| {
                    run_within(
                        REST,
                        Command::new(DISKUTIL)
                            .args(["unmountDisk", "force"])
                            .arg(disk),
                    )?;
                    eject()
                })?;
            }
            Tool::Hdiutil => {
                let detach = |force: &[&str]| {
                    run_within(
                        REST,
                        Command::new(HDIUTIL)
                            .arg("detach")
                            .arg(&self.mount)
                            .args(force),
                    )
                };
                detach(&[]).or_else(|_| detach(&["-force"]))?;
            }
        }
        Ok(())
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        if let Err(e) = self.detach() {
            eprintln!("warning: cannot unmount {}: {e:#}", self.mount.display());
        }
        // Only when empty, so never anything that is still mounted.
        let _ = std::fs::remove_dir(&self.mount);
    }
}

/// The whole disk in what `attach` printed: the first entry, such as `/dev/disk3`.
fn whole_disk(out: &str) -> Option<String> {
    let first = out.split_whitespace().next()?;
    let name = first.strip_prefix("/dev/disk")?;
    let whole = !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit());
    whole.then(|| first.to_string())
}

/// After an `attach` that was stopped, the image may be attached all the same, only not
/// mounted: detach it.
fn detach_stray(dmg: &Path) {
    if let Some(disk) = attached(dmg) {
        let _ = run_within(
            REST,
            Command::new(HDIUTIL).args(["detach", &disk, "-force"]),
        );
    }
}

/// The whole disk on which macOS has the image `dmg` attached, if it has.
fn attached(dmg: &Path) -> Option<String> {
    let info = run_within(REST, Command::new(HDIUTIL).arg("info")).ok()?;
    disk_of(&info, dmg)
}

/// The whole disk of the image `dmg` in what `hdiutil info` printed: for each image a
/// line `image-path : <file>`, then its disks.
fn disk_of(info: &str, dmg: &Path) -> Option<String> {
    // The same file may be named through a link, such as `/var` for `/private/var`.
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let dmg = real(dmg);
    let mut ours = false;
    for line in info.lines() {
        if let Some(path) = line.strip_prefix("image-path") {
            let path = path.trim_start().trim_start_matches(':').trim();
            ours = real(Path::new(path)) == dmg;
        } else if ours && let Some(disk) = whole_disk(line) {
            return Some(disk);
        }
    }
    None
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

/// The error for a tool that was stopped because it did not end in time.
#[derive(Debug)]
struct Stuck {
    tool: String,
    limit: Duration,
}

impl std::fmt::Display for Stuck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} did not finish in {} s",
            self.tool,
            self.limit.as_secs()
        )
    }
}

impl std::error::Error for Stuck {}

/// `run` for the disk image tools, which wait without end when the macOS service behind
/// them is stuck: after `limit` the tool is stopped and the error is `Stuck`.
fn run_within(limit: Duration, command: &mut Command) -> Result<String> {
    let tool = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot run {tool}"))?;
    // Read while it runs: a tool that fills a pipe nobody reads would wait too.
    let stdout = read_aside(child.stdout.take());
    let stderr = read_aside(child.stderr.take());
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= limit {
            // Not waited for: a tool stuck inside the system may not end even now.
            let _ = child.kill();
            return Err(Stuck { tool, limit }.into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    };
    printed(&tool, &out)
}

/// Read all of `pipe` in a thread of its own.
fn read_aside(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut all = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut all);
        }
        all
    })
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
pub mod tests {
    use super::*;
    use std::io::Write;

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

    /// A `.dmg` with the content `fill` puts in its root.
    pub fn image(dir: &Path, fill: impl FnOnce(&Path)) -> std::path::PathBuf {
        let source = dir.join("source");
        std::fs::create_dir_all(&source).unwrap();
        fill(&source);
        let dmg = dir.join("x.dmg");
        run(Command::new(HDIUTIL)
            .args(["create", "-quiet", "-fs", "HFS+", "-srcfolder"])
            .arg(&source)
            .arg(&dmg))
        .unwrap();
        dmg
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

    /// The tools this macOS has: `hdiutil` always, `diskutil image` where known.
    fn tools() -> Vec<Tool> {
        match Tool::find() {
            Tool::Diskutil => vec![Tool::Diskutil, Tool::Hdiutil],
            Tool::Hdiutil => vec![Tool::Hdiutil],
        }
    }

    /// Nothing is mounted on `mount`, and the image `dmg` is not attached either.
    fn assert_unmounted(mount: &Path, dmg: &Path) {
        assert!(!mount.exists(), "{} is left", mount.display());
        let info = Command::new(HDIUTIL).arg("info").output().unwrap();
        let info = String::from_utf8_lossy(&info.stdout).into_owned();
        let dmg = dmg.canonicalize().unwrap();
        for path in [mount, &dmg] {
            assert!(!info.contains(path.to_str().unwrap()), "{info}");
        }
    }

    #[test]
    fn finds_the_whole_disk_in_what_attach_printed() {
        let diskutil = "/dev/disk3  \tGUID_partition_scheme\t\n/dev/disk3s1\tApple_HFS\t/m\n";
        let hdiutil = "/dev/disk4          \tGUID_partition_scheme          \t\n";
        assert_eq!(whole_disk(diskutil).as_deref(), Some("/dev/disk3"));
        assert_eq!(whole_disk(hdiutil).as_deref(), Some("/dev/disk4"));
        for out in [
            "",
            "/dev/disk3s1\tApple_HFS\t/m",
            "/dev/disk",
            "disk3",
            "/m",
        ] {
            assert_eq!(whole_disk(out), None, "{out:?}");
        }
    }

    #[test]
    fn a_tool_that_does_not_end_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let late = dir.path().join("late");
        let start = Instant::now();
        let err = run_within(
            Duration::from_millis(300),
            Command::new("/bin/sh")
                .args(["-c", "sleep 1; touch \"$0\""])
                .arg(&late),
        )
        .unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(err.is::<Stuck>(), "{err:#}");
        assert!(err.to_string().starts_with("/bin/sh did not finish in"));
        // It was stopped, not only left alone.
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!late.exists());
    }

    #[test]
    fn a_tool_that_ends_in_time_gives_its_output_or_its_error() {
        let sh = |script: &str| {
            run_within(
                Duration::from_secs(30),
                Command::new("/bin/sh").args(["-c", script]),
            )
        };
        // More than a pipe holds.
        let long = sh("i=0; while [ $i -lt 20000 ]; do echo 0123456789; i=$((i+1)); done");
        assert_eq!(long.unwrap().len(), 220_000);
        let err = sh("echo odd >&2; exit 3").unwrap_err();
        assert!(!err.is::<Stuck>());
        assert_eq!(err.to_string(), "/bin/sh failed: odd");
    }

    #[test]
    fn finds_the_disk_of_an_image_in_hdiutil_info() {
        let info = "framework       : 628\n\
            ================================================\n\
            image-path      : /t/other.dmg\nimage-type      : read-only\n\
            /dev/disk2\tGUID_partition_scheme\t\n/dev/disk2s1\tApple_HFS\t/m\n\
            ================================================\n\
            image-path      : /t/my app.part\n\
            /dev/disk5\tGUID_partition_scheme\t\n/dev/disk5s1\tApple_HFS\t\n";
        let disk = |dmg: &str| disk_of(info, Path::new(dmg));
        assert_eq!(disk("/t/my app.part").as_deref(), Some("/dev/disk5"));
        assert_eq!(disk("/t/other.dmg").as_deref(), Some("/dev/disk2"));
        assert_eq!(disk("/t/none.dmg"), None);
    }

    #[test]
    fn hdiutil_opens_the_image_when_diskutil_is_stuck() {
        let dir = tempfile::tempdir().unwrap();
        let dmg = image(dir.path(), app);
        let mount = dir.path().join("mount");
        // No time at all: `diskutil` is stopped at once.
        let image = Image::attach_either(&dmg, &mount, Duration::ZERO).unwrap();
        assert_eq!(image.tool, Tool::Hdiutil);
        assert!(mount.join("Test.app/Contents/MacOS/test").is_file());
        drop(image);
        assert_unmounted(&mount, &dmg);
    }

    #[test]
    fn an_image_left_attached_is_found_and_detached() {
        let dir = tempfile::tempdir().unwrap();
        let dmg = image(dir.path(), app);
        assert_eq!(attached(&dmg), None);
        // Left as after an `attach` that was stopped: nothing detaches it.
        let image = Image::attach(&dmg, &dir.path().join("mount"), Tool::Hdiutil).unwrap();
        std::mem::forget(image);
        assert!(attached(&dmg).is_some());

        detach_stray(&dmg);

        assert_eq!(attached(&dmg), None);
    }

    #[test]
    fn copies_an_app_out_of_a_dmg_and_unmounts_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let dmg = image(dir, app);
        for tool in tools() {
            let (mount, dest) = (dir.join("mount"), dir.join(format!("{tool:?}.app")));

            copy_with(How::Image(tool), &dmg, "Test.app", &mount, &dest).unwrap();

            let exe = dest.join("Contents/MacOS/test");
            assert_eq!(exe.metadata().unwrap().permissions().mode() & 0o111, 0o111);
            let link = std::fs::read_link(dest.join("Contents/MacOS/also")).unwrap();
            assert_eq!(link, Path::new("test"));
            assert_unmounted(&mount, &dmg);

            // What is there already is never merged into or replaced.
            let err = copy_with(How::Image(tool), &dmg, "Test.app", &mount, &dest).unwrap_err();
            assert!(err.to_string().contains("already exists"), "{err}");
        }
    }

    #[test]
    fn mounts_with_hdiutil_where_diskutil_misreads_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("a-b_c.d/m");
        assert_eq!(Tool::pick(&plain, &plain), Tool::find());
        for name in ["a b", "a%20b", "a#b", "a?b", "a[b", "café"] {
            let odd = dir.path().join(name);
            assert_eq!(Tool::pick(&plain, &odd), Tool::Hdiutil, "{name}");
            assert_eq!(Tool::pick(&odd, &plain), Tool::Hdiutil, "{name}");
        }

        // A boy home with a space in its path still takes apps out of a .dmg.
        let dir = dir.path().join("with space");
        let dmg = image(&dir, app);
        let (mount, dest) = (dir.join("mount"), dir.join("Out.app"));
        copy_app(&dmg, Form::Dmg, "Test.app", &mount, &dest).unwrap();
        assert!(dest.join("Contents/MacOS/test").is_file());
        assert_unmounted(&mount, &dmg);
    }

    #[test]
    fn refuses_a_missing_app_or_a_link_out_of_it_and_unmounts() {
        let dir = tempfile::tempdir().unwrap();
        let dmg = image(dir.path(), |root| {
            app(root);
            std::os::unix::fs::symlink("/usr", root.join("Test.app/Contents/out")).unwrap();
            std::os::unix::fs::symlink("Test.app", root.join("Alias.app")).unwrap();
        });
        let (mount, dest) = (dir.path().join("mount"), dir.path().join("Out.app"));

        for tool in tools() {
            for (name, says) in [
                ("Test.app", "points outside"),
                ("Alias.app", "no `Alias.app`"),
                ("Other.app", "no `Other.app`"),
                ("../Test.app", "not an app name"),
            ] {
                let err = copy_with(How::Image(tool), &dmg, name, &mount, &dest).unwrap_err();
                let err = err.to_string();
                assert!(err.contains(says), "{tool:?} {name}: {err}");
                assert!(!dest.exists(), "{tool:?} {name}");
                assert_unmounted(&mount, &dmg);
            }
        }
    }

    #[test]
    fn looks_into_an_app_in_a_dmg_and_unmounts_it() {
        let dir = tempfile::tempdir().unwrap();
        let dmg = image(dir.path(), app);
        let mount = dir.path().join("mount");
        let seen = with_app(&dmg, Form::Dmg, "Test.app", &mount, |at| {
            Ok(at.join("Contents/MacOS/test").is_file())
        })
        .unwrap();
        assert!(seen);
        assert_unmounted(&mount, &dmg);
        assert!(with_app(&dmg, Form::Dmg, "Other.app", &mount, |_| Ok(())).is_err());
        assert_unmounted(&mount, &dmg);
        let err = with_app(&dmg, Form::Dmg, "Test.app", &mount, |_| -> Result<()> {
            bail!("odd")
        });
        assert_eq!(err.unwrap_err().to_string(), "odd");
        assert_unmounted(&mount, &dmg);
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

        let seen = with_app(&part, Form::Zip, "Test.app", &mount, |at| {
            Ok(at.join("Contents/MacOS/test").is_file())
        })
        .unwrap();
        assert!(seen);
        assert!(!mount.exists());
        // Left over from a run that was killed.
        std::fs::create_dir_all(mount.join("old")).unwrap();
        assert!(with_app(&part, Form::Zip, "Other.app", &mount, |_| Ok(())).is_err());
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

    /// Add a license agreement to `dmg`, its text in a resource `kind`.
    fn add_license(dmg: &Path, kind: &str) {
        let item = |hex: &str| {
            let bytes: Vec<u8> = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect();
            // A plist takes a resource as base64 only.
            let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut data = String::new();
            for three in bytes.chunks(3) {
                let n = (0..3).fold(0, |n, i| {
                    n << 8 | u32::from(three.get(i).copied().unwrap_or(0))
                });
                for i in 0..4 {
                    data.push(if i <= three.len() {
                        table[(n >> (18 - 6 * i) & 63) as usize] as char
                    } else {
                        '='
                    });
                }
            }
            format!(
                "<array><dict><key>Attributes</key><string>0x0000</string>\
                 <key>Data</key><data>{data}</data><key>ID</key><string>5000</string>\
                 <key>Name</key><string></string></dict></array>"
            )
        };
        let hex = |text: &str| text.bytes().map(|b| format!("{b:02x}")).collect::<String>();
        let words: String = ["English", "Agree", "Disagree", "Print", "Save", "Agree?"]
            .iter()
            .map(|w| format!("{:02x}{}", w.len(), hex(w)))
            .collect();
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>LPic</key>{}<key>STR#</key>{}<key>{kind}</key>{}</dict></plist>\n",
            item("00000001000000000000"),
            item(&format!("0006{words}")),
            item(&hex("{\\rtf1 The terms.}")),
        );
        let file = dmg.with_extension("xml");
        std::fs::write(&file, plist).unwrap();
        // The empty argument is needed: `udifrez` takes the image after it.
        run(Command::new(HDIUTIL)
            .args(["udifrez", "-xml"])
            .arg(&file)
            .arg("")
            .arg(dmg))
        .unwrap();
        // `diskutil image` must not get such an image: on macOS 15 it would never return.
        assert!(has_license(dmg));
        assert_eq!(Tool::pick(dmg, dmg), Tool::Hdiutil);
    }

    /// Zed's image is like this one: a license in RTF only.
    #[test]
    fn copies_an_app_out_of_an_image_with_a_license() {
        let dir = tempfile::tempdir().unwrap();
        let dmg = image(dir.path(), app);
        assert!(!has_license(&dmg));
        add_license(&dmg, "RTF ");
        let mount = dir.path().join("mount");
        let out = dir.path().join("Out.app");

        copy_app(&dmg, Form::Dmg, "Test.app", &mount, &out).unwrap();

        assert!(out.join("Contents/MacOS/test").is_file());
        assert_unmounted(&mount, &dmg);
    }

    /// `hdiutil` asks to accept one in plain text: without an answer boy fails and
    /// does not wait.
    #[test]
    fn an_image_that_asks_to_accept_its_license_fails() {
        let dir = tempfile::tempdir().unwrap();
        let dmg = image(dir.path(), app);
        add_license(&dmg, "TEXT");
        let mount = dir.path().join("mount");
        let out = dir.path().join("Out.app");

        let err = copy_app(&dmg, Form::Dmg, "Test.app", &mount, &out).unwrap_err();

        let err = format!("{err:#}");
        assert!(err.contains("cannot open the .dmg"), "{err}");
        assert!(!out.exists());
        assert_unmounted(&mount, &dmg);
    }

    #[test]
    fn refuses_a_file_that_is_not_a_disk_image() {
        let dir = tempfile::tempdir().unwrap();
        let dmg = dir.path().join("x.dmg");
        std::fs::write(&dmg, "<html>").unwrap();
        let mount = dir.path().join("mount");

        for tool in tools() {
            let out = dir.path().join("Out.app");
            let err = copy_with(How::Image(tool), &dmg, "Test.app", &mount, &out).unwrap_err();

            assert!(
                format!("{err:#}").contains("cannot open the .dmg"),
                "{tool:?}: {err:#}"
            );
            assert_unmounted(&mount, &dmg);
        }
    }
}
