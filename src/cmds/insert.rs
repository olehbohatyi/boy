//! `boy i <name>`: insert a program.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::defs::{self, Def};
use crate::from::Source;
use crate::home::Home;
use crate::http;
use crate::lock::{Entry, Lock};
use crate::pack::{self, Kind};
use crate::sums;
use crate::sync;

/// Install the latest release of `name`, or with `pin` that exact version, pinned.
pub fn insert(home: &Home, name: &str, pin: Option<&str>) -> Result<()> {
    if let Some(version) = pin {
        defs::check_version(version)?;
    }
    home.ensure()?;
    // Not in the local copy: the registry may have it by now.
    let def = match Def::find(&home.defs(), name)? {
        Some(def) => def,
        None => {
            eprintln!("updating the registry");
            sync::refresh(home)?;
            Def::load(&home.defs(), name)?
        }
    };
    let source = Source::of(&def)?;
    // Fail early, before any network, when this system has no release file.
    let plat = def.current_plat()?;

    let mut lock = Lock::load(&home.lock())?;
    // With another version installed, `name@version` switches to it (the rollback path).
    let mut previous: Option<Entry> = None;
    if let Some(entry) = lock.pkgs.get_mut(name) {
        match pin {
            Some(version) if version == entry.version => {
                if entry.pinned {
                    println!("{name} {version} is already inserted and pinned");
                } else {
                    entry.pinned = true;
                    lock.save(&home.lock())?;
                    println!("pinned {name} {version}");
                }
                return Ok(());
            }
            Some(_) => previous = Some(entry.clone()),
            None => {
                println!("{name} {} is already inserted", entry.version);
                return Ok(());
            }
        }
    }

    let (tag, version) = match pin {
        Some(version) => source.pinned(&def, version, &defs::expand(&plat.file, version))?,
        None => source.latest(&def)?,
    };

    put_version(home, &def, &tag, &version, pin.is_some())?;

    let pinned = if pin.is_some() { " (pinned)" } else { "" };
    match previous {
        Some(old) => {
            drop_old_version(home, name, &old, &def.bins);
            println!("switched {name} {} -> {version}{pinned}", old.version);
        }
        None => println!("inserted {name} {version}{pinned}"),
    }
    Ok(())
}

/// Download, verify and unpack one version into `pkgs/<name>/<version>/`, point the
/// links at it and record it in the lock. Other versions in `pkgs/<name>/` stay.
pub fn put_version(home: &Home, def: &Def, tag: &str, version: &str, pinned: bool) -> Result<()> {
    let name = def.name.as_str();
    let source = Source::of(def)?;
    let plat = def.current_plat()?;
    let file = defs::expand(&plat.file, version);
    let exe = safe_relative(&defs::expand(&plat.path, version))?;
    let kind = Kind::of(&file);

    // Download into temp/, then move into place, so pkgs/ never holds a half file.
    let part = home.temp().join(format!("{name}-{version}.part"));
    let fetched = http::download(&source.url(def, tag, &file), &part)
        .and_then(|()| check_sums(home, def, source, tag, version, &file, &part));
    if let Err(e) = fetched {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }

    // Unpack into a staging folder in temp/, then move it into pkgs/ in one step.
    let stage = home.temp().join(format!("{name}-{version}.d"));
    let staged = stage_release(&part, kind, &stage, &exe, &def.bins, &file);
    let _ = std::fs::remove_file(&part);
    if let Err(e) = staged {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(e);
    }

    let pkg_dir = home.pkgs().join(name).join(version);
    if pkg_dir.exists() {
        std::fs::remove_dir_all(&pkg_dir)?;
    }
    std::fs::create_dir_all(home.pkgs().join(name))?;
    std::fs::rename(&stage, &pkg_dir)
        .with_context(|| format!("cannot move into {}", pkg_dir.display()))?;

    for bin in &def.bins {
        let target = Path::new("..")
            .join("pkgs")
            .join(name)
            .join(version)
            .join(bin_path(&exe, bin, def.bins.len()));
        link(&target, &home.bins().join(bin))?;
    }

    let mut lock = Lock::load(&home.lock())?;
    lock.pkgs.insert(
        name.to_string(),
        Entry {
            version: version.to_string(),
            pinned,
            file,
            bins: def.bins.clone(),
        },
    );
    lock.save(&home.lock())
}

/// After switching versions: remove the old version's folder and any of its links
/// the new version no longer provides. The switch is already done, so failures only warn.
fn drop_old_version(home: &Home, name: &str, old: &Entry, new_bins: &[String]) {
    let old_dir = Path::new("..").join("pkgs").join(name).join(&old.version);
    for bin in old.bins.iter().filter(|b| !new_bins.contains(b)) {
        let link = home.bins().join(bin);
        if std::fs::read_link(&link).is_ok_and(|t| t.starts_with(&old_dir)) {
            let _ = std::fs::remove_file(&link);
        }
    }
    let dir = home.pkgs().join(name).join(&old.version);
    if let Err(e) = std::fs::remove_dir_all(&dir) {
        eprintln!("warning: cannot delete {}: {e}", dir.display());
    }
}

/// Put the release into `stage` and check every command is where the definition says.
fn stage_release(
    part: &Path,
    kind: Kind,
    stage: &Path,
    exe: &Path,
    bins: &[String],
    file: &str,
) -> Result<()> {
    if stage.exists() {
        std::fs::remove_dir_all(stage)?;
    }
    std::fs::create_dir_all(stage)?;
    if kind == Kind::Bare {
        let dest = stage.join(exe);
        std::fs::create_dir_all(dest.parent().expect("inside stage"))?;
        std::fs::copy(part, &dest)?;
        // Run under another name the file would not know what it is.
        let own = |bin: &String| exe.file_name() == Some(bin.as_ref());
        if bins.len() > 1 && !bins.iter().any(own) {
            bail!("`{}` is none of the `bins` (check `path`)", exe.display());
        }
        // One file for several commands: it tells them apart by the name it is run as.
        for bin in bins {
            let other = stage.join(bin_path(exe, bin, bins.len()));
            if other != dest {
                let name = exe.file_name().expect("a plain relative path");
                std::os::unix::fs::symlink(name, &other)
                    .with_context(|| format!("cannot create {}", other.display()))?;
            }
        }
    } else {
        pack::extract(part, kind, stage)?;
    }
    let root = stage.canonicalize()?;
    for bin in bins {
        let rel = bin_path(exe, bin, bins.len());
        let path = stage.join(&rel);
        if !path.is_file() {
            bail!("`{}` is not in `{file}` (check `path`)", rel.display());
        }
        // A command may be a symlink inside the release, but never to a file outside it.
        if !path.canonicalize()?.starts_with(&root) {
            bail!("`{}` in `{file}` points outside the package", rel.display());
        }
        make_executable(&path)?;
    }
    Ok(())
}

/// Verify the download against `sums`, or warn when the definition has none.
fn check_sums(
    home: &Home,
    def: &Def,
    source: Source,
    tag: &str,
    version: &str,
    file: &str,
    part: &Path,
) -> Result<()> {
    let Some(sums) = &def.sums else {
        eprintln!(
            "warning: `{}` has no checksum file; inserting unverified",
            def.name
        );
        return Ok(());
    };
    let (sums_file, per_file) = sums_name(sums, version, file);
    let sums_path = home.temp().join(format!("{}-{version}.sums", def.name));
    http::download(&source.url(def, tag, &sums_file), &sums_path)?;
    let text = std::fs::read_to_string(&sums_path);
    let _ = std::fs::remove_file(&sums_path);
    let text = text.with_context(|| format!("cannot read `{sums_file}`"))?;
    let algo = sums::Algo::of(&sums_file, per_file);
    // A checksum file names files without the folder they are downloaded from.
    let listed = file.rsplit_once('/').map_or(file, |(_, name)| name);
    sums::verify(part, &text, listed, per_file, algo)
}

/// The checksum file's name in the release, and whether it belongs to `file` alone.
fn sums_name(template: &str, version: &str, file: &str) -> (String, bool) {
    let name = defs::expand(template, version).replace("{file}", file);
    (name, template.contains("{file}"))
}

/// With one command, `path` is the executable. With several, they sit next to it.
fn bin_path(exe: &Path, bin: &str, bin_count: usize) -> PathBuf {
    if bin_count == 1 {
        exe.to_path_buf()
    } else {
        exe.with_file_name(bin)
    }
}

/// `path` from a definition must stay inside the package folder.
fn safe_relative(path: &str) -> Result<PathBuf> {
    let p = PathBuf::from(path);
    let ok = !path.is_empty() && p.components().all(|c| matches!(c, Component::Normal(_)));
    if !ok {
        bail!("`path = \"{path}\"` must be a plain relative path");
    }
    Ok(p)
}

fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("cannot make {} executable", path.display()))
}

/// Point `link` at `target`, replacing an old symlink atomically.
fn link(target: &Path, link: &Path) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(link)
        && !meta.file_type().is_symlink()
    {
        bail!("{} exists and is not a boy symlink", link.display());
    }
    let tmp = link.with_extension("boy-tmp");
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp)
        .with_context(|| format!("cannot create {}", tmp.display()))?;
    std::fs::rename(&tmp, link).with_context(|| format!("cannot create {}", link.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_binary_saved_under_none_of_its_commands_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("part");
        std::fs::write(&part, "#!/bin/sh\n").unwrap();
        let stage = dir.path().join("stage");
        let bins = ["rustup", "cargo"].map(String::from);
        let err = stage_release(&part, Kind::Bare, &stage, Path::new("foo"), &bins, "f");
        let err = err.unwrap_err().to_string();
        assert!(err.contains("check `path`"), "{err}");
    }

    #[test]
    fn a_bare_binary_answers_to_every_command() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("part");
        std::fs::write(&part, "#!/bin/sh\n").unwrap();
        let stage = dir.path().join("stage");
        let bins = ["rustup", "cargo", "rustc"].map(String::from);
        stage_release(&part, Kind::Bare, &stage, Path::new("rustup"), &bins, "f").unwrap();

        for bin in ["cargo", "rustc"] {
            let target = std::fs::read_link(stage.join(bin)).unwrap();
            assert_eq!(target, Path::new("rustup"), "{bin}");
        }
    }

    /// A definition without this system's platform stops before any network or change.
    #[test]
    fn a_program_without_this_platform_is_refused_and_nothing_changes() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let other = if defs::platform_key() == "macos-aarch64" {
            "macos-x86_64"
        } else {
            "macos-aarch64"
        };
        let def = format!(
            "name = \"only\"\nfrom = \"github\"\nrepo = \"nobody/only\"\nbins = [\"only\"]\n\
             [plat]\n{other} = {{ file = \"only\", path = \"only\" }}\n"
        );
        std::fs::write(home.defs().join("only.toml"), def).unwrap();

        let err = insert(&home, "only", None).unwrap_err().to_string();
        assert!(err.contains("not available for this system"), "{err}");
        assert!(
            err.ends_with(&format!("it has releases for {other}")),
            "{err}"
        );
        for dir in [home.bins(), home.pkgs(), home.temp()] {
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "{dir:?}");
        }
        assert!(!home.lock().exists());
    }

    #[test]
    fn sums_name_expands_version_and_file() {
        let file = "rg-1.0.0.tar.gz";
        assert_eq!(
            sums_name("tool_{version}_checksums.txt", "1.0.0", file),
            ("tool_1.0.0_checksums.txt".to_string(), false)
        );
        assert_eq!(
            sums_name("{file}.sha256", "1.0.0", file),
            ("rg-1.0.0.tar.gz.sha256".to_string(), true)
        );
    }

    #[test]
    fn a_per_file_sha1_template_checks_with_sha1() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "hello\n").unwrap();
        let (name, per_file) = sums_name("{file}.sha1", "1.0.0", "tool.sh");
        let algo = sums::Algo::of(&name, per_file);
        let hash = "f572d396fae9206628714fb2ce00f72e94f2258f";
        sums::verify(file.path(), hash, "tool.sh", per_file, algo).unwrap();

        // Without `{file}` the same hash is not accepted.
        let (name, per_file) = sums_name("all.sha1", "1.0.0", "tool.sh");
        let algo = sums::Algo::of(&name, per_file);
        assert!(sums::verify(file.path(), hash, "tool.sh", per_file, algo).is_err());
    }

    /// delta ships Apple Silicon only.
    #[test]
    fn delta_definition_is_apple_silicon_only() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        let def = Def::load(&dir, "delta").unwrap();
        assert_eq!(def.plat.keys().collect::<Vec<_>>(), ["macos-aarch64"]);
        let arm = &def.plat["macos-aarch64"];
        assert_eq!(
            defs::expand(&arm.file, "0.22.0"),
            "delta-0.22.0-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(
            defs::expand(&arm.path, "0.22.0"),
            "delta-0.22.0-aarch64-apple-darwin/delta"
        );
        assert_eq!(def.tag_pattern().tag("0.22.0"), "0.22.0");
    }

    /// The fallback in `install`: a home without `defs/` fetches the registry first.
    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn inserts_on_a_clean_home_by_fetching_the_registry() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        insert(&home, "jq", None).unwrap();
        assert!(home.defs().join("jq.toml").exists());
        assert!(home.bins().join("jq").exists());
        assert!(Lock::load(&home.lock()).unwrap().pkgs.contains_key("jq"));
    }

    /// Hits the network (16 MB); run with `cargo test -- --ignored`.
    /// A real `.tar.xz` release, with `runtime/` kept next to the binary.
    #[test]
    #[ignore]
    fn inserts_helix_from_tar_xz_with_its_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let repo_defs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("defs");
        std::fs::copy(repo_defs.join("helix.toml"), home.defs().join("helix.toml")).unwrap();

        insert(&home, "helix", Some("25.07.1")).unwrap();

        let link = home.bins().join("hx");
        let target = std::fs::read_link(&link).unwrap();
        assert!(target.starts_with("../pkgs/helix/25.07.1"), "{target:?}");
        let real = std::fs::canonicalize(&link).unwrap();
        assert!(real.parent().unwrap().join("runtime/themes").is_dir());
        assert!(real.parent().unwrap().join("runtime/queries").is_dir());
        assert_eq!(std::fs::read_dir(home.temp()).unwrap().count(), 0);
    }

    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn inserts_and_pins_a_given_version() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        insert(&home, "jq", Some("1.7.1")).unwrap();
        let entry = Lock::load(&home.lock()).unwrap().pkgs["jq"].clone();
        assert_eq!((entry.version.as_str(), entry.pinned), ("1.7.1", true));
        assert!(home.pkgs().join("jq").join("1.7.1").join("jq").exists());

        // Another version switches to it and drops the old one.
        insert(&home, "jq", Some("1.8.2")).unwrap();
        let entry = Lock::load(&home.lock()).unwrap().pkgs["jq"].clone();
        assert_eq!((entry.version.as_str(), entry.pinned), ("1.8.2", true));
        assert!(!home.pkgs().join("jq").join("1.7.1").exists());
        assert_eq!(
            std::fs::read_link(home.bins().join("jq")).unwrap(),
            Path::new("../pkgs/jq/1.8.2/jq")
        );

        // A missing version is explained and changes nothing.
        let err = insert(&home, "jq", Some("0.0.0")).unwrap_err();
        assert!(err.to_string().contains("no release 0.0.0"), "{err}");
        assert_eq!(
            Lock::load(&home.lock()).unwrap().pkgs["jq"].version,
            "1.8.2"
        );
    }

    #[test]
    fn dropping_the_old_version_keeps_shared_and_foreign_links() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        let old_dir = home.pkgs().join("rga").join("1.0");
        std::fs::create_dir_all(&old_dir).unwrap();
        let old_link = |bin: &str| PathBuf::from(format!("../pkgs/rga/1.0/{bin}"));
        // `rga` moved on to the new version already; `rga-old` only the old one had;
        // `other` belongs to someone else.
        link(Path::new("../pkgs/rga/2.0/rga"), &home.bins().join("rga")).unwrap();
        link(&old_link("rga-old"), &home.bins().join("rga-old")).unwrap();
        link(Path::new("../pkgs/x/1/other"), &home.bins().join("other")).unwrap();
        let old = Entry {
            version: "1.0".into(),
            pinned: false,
            file: String::new(),
            bins: vec!["rga".into(), "rga-old".into(), "other".into()],
        };

        drop_old_version(&home, "rga", &old, &["rga".into()]);

        assert!(!old_dir.exists());
        assert!(std::fs::symlink_metadata(home.bins().join("rga")).is_ok());
        assert!(std::fs::symlink_metadata(home.bins().join("rga-old")).is_err());
        assert!(std::fs::symlink_metadata(home.bins().join("other")).is_ok());
    }

    #[test]
    fn single_command_uses_path() {
        assert_eq!(
            bin_path(Path::new("dir/jq"), "jq", 1),
            PathBuf::from("dir/jq")
        );
    }

    #[test]
    fn several_commands_sit_next_to_path() {
        assert_eq!(
            bin_path(Path::new("dir/rga"), "rga-preproc", 2),
            PathBuf::from("dir/rga-preproc")
        );
    }

    #[test]
    fn path_must_stay_inside_the_package() {
        assert!(safe_relative("jq").is_ok());
        assert!(safe_relative("a/b/jq").is_ok());
        assert!(safe_relative("../jq").is_err());
        assert!(safe_relative("/usr/bin/jq").is_err());
        assert!(safe_relative("").is_err());
    }

    #[test]
    fn staging_refuses_a_command_that_points_outside_the_package() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::write(&outside, "x").unwrap();
        // A release whose `jq` is a symlink to a file outside the package.
        let tarball = dir.path().join("a.tar.gz");
        let enc = flate2::write::GzEncoder::new(
            std::fs::File::create(&tarball).unwrap(),
            Default::default(),
        );
        let mut tar = tar::Builder::new(enc);
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        tar.append_link(&mut h, "jq", &outside).unwrap();
        tar.into_inner().unwrap().finish().unwrap();

        let stage = dir.path().join("stage");
        let bins = vec!["jq".to_string()];
        let err =
            stage_release(&tarball, Kind::TarGz, &stage, Path::new("jq"), &bins, "f").unwrap_err();
        assert!(err.to_string().contains("outside"), "{err}");
    }

    #[test]
    fn link_replaces_an_old_symlink_but_not_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let l = dir.path().join("jq");
        link(Path::new("a"), &l).unwrap();
        link(Path::new("b"), &l).unwrap();
        assert_eq!(std::fs::read_link(&l).unwrap(), PathBuf::from("b"));

        let f = dir.path().join("real");
        std::fs::write(&f, "x").unwrap();
        assert!(link(Path::new("b"), &f).is_err());
    }

    #[test]
    #[ignore = "downloads from static.rust-lang.org"]
    fn inserts_rustup_with_its_proxies() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        home.ensure().unwrap();
        std::fs::write(
            home.defs().join("rustup.toml"),
            r#"
            name = "rustup"
            from = "rustup"
            repo = "stable"
            bins = ["rustup", "cargo"]
            sums = "{file}.sha256"

            [plat]
            macos-x86_64  = { file = "x86_64-apple-darwin/rustup-init", path = "rustup" }
            macos-aarch64 = { file = "aarch64-apple-darwin/rustup-init", path = "rustup" }
            "#,
        )
        .unwrap();

        insert(&home, "rustup", Some("1.29.3")).unwrap();

        for (bin, says) in [("rustup", "rustup 1.29.3"), ("cargo", "no default")] {
            let out = std::process::Command::new(home.bins().join(bin))
                .arg("--version")
                // Not the project folder, whose `rust-toolchain.toml` rustup would follow.
                .current_dir(dir.path())
                .env("RUSTUP_HOME", dir.path().join("rustup-home"))
                .env("CARGO_HOME", dir.path().join("cargo-home"))
                .env_remove("RUSTUP_TOOLCHAIN")
                .output()
                .unwrap();
            let text = [out.stdout, out.stderr].concat();
            let text = String::from_utf8_lossy(&text);
            assert!(text.contains(says), "{bin}: {text}");
        }
    }
}
