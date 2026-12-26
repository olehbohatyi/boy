//! Mounting a disk image (`.dmg`) and closing it again, whatever happens (PRD section 6.5).

use std::io::Read;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::printed;

use crate::stop;
use crate::talk::{show, told};
use crate::text;

/// The system tool that mounts disk images.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Tool {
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
    pub(super) fn pick(dmg: &Path, mount: &Path) -> Self {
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
pub(super) struct Image {
    pub(super) mount: std::path::PathBuf,
    /// The whole disk of the image, such as `/dev/disk3`, if the tool said it.
    disk: Option<String>,
    tool: Tool,
}

impl Image {
    /// Mount `dmg` on `mount` with `tool`, or with `hdiutil` when `diskutil` is stuck.
    pub(super) fn attach(dmg: &Path, mount: &Path, tool: Tool) -> Result<Self> {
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
                note!("{}", text::OTHER_TOOL);
                Self::attach_with(dmg, mount, Tool::Hdiutil, OPEN)
            }
            other => other,
        }
    }

    fn attach_with(dmg: &Path, mount: &Path, tool: Tool, limit: Duration) -> Result<Self> {
        std::fs::create_dir_all(mount).with_context(|| format!("cannot create {}", show(mount)))?;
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
                Err(e).with_context(|| format!("macOS does not open the .dmg\n{}", text::RESTART))
            }
            Err(e) => {
                if stop::asked() {
                    detach_stray(dmg);
                }
                let _ = std::fs::remove_dir(mount);
                // `hdiutil` asks to accept a license agreement in plain text, gets no
                // answer and cancels.
                Err(e).with_context(|| format!("cannot open the .dmg\n{}", text::DAMAGED))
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
            warn!("cannot unmount {}: {}", show(&self.mount), told(&e));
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

/// Unmount the image on `mount`, if there is one: the folder is then on another disk than
/// the folder it is in.
pub(super) fn close_left(mount: &Path) {
    use std::os::unix::fs::MetadataExt;
    let disk = |path: &Path| std::fs::symlink_metadata(path).ok().map(|m| m.dev());
    if disk(mount).is_some() && disk(mount) != mount.parent().and_then(disk) {
        let _ = run_within(
            REST,
            Command::new(HDIUTIL).arg("detach").arg(mount).arg("-force"),
        );
    }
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

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::pack::tests::app;
    use crate::pack::tests::copy_app;
    use crate::pack::{Form, How, Opened, run};

    fn copy_with(how: How, file: &Path, app: &str, mount: &Path, dest: &Path) -> Result<()> {
        Opened::with(how, file, app, mount)?.copy(dest)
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

    /// The tools this macOS has: `hdiutil` always, `diskutil image` where known.
    fn tools() -> Vec<Tool> {
        match Tool::find() {
            Tool::Diskutil => vec![Tool::Diskutil, Tool::Hdiutil],
            Tool::Hdiutil => vec![Tool::Hdiutil],
        }
    }

    /// Nothing is mounted on `mount`, and the image `dmg` is not attached either.
    fn assert_unmounted(mount: &Path, dmg: &Path) {
        assert!(!mount.exists(), "{} is left", show(mount));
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
        let opened = Opened::new(&dmg, Form::Dmg, "Test.app", &mount).unwrap();
        assert!(opened.app().join("Contents/MacOS/test").is_file());
        // Looked at and copied while it is mounted once.
        opened.copy(&dir.path().join("Out.app")).unwrap();
        assert!(opened.app().is_dir());
        drop(opened);
        assert_unmounted(&mount, &dmg);
        assert!(Opened::new(&dmg, Form::Dmg, "Other.app", &mount).is_err());
        assert_unmounted(&mount, &dmg);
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
