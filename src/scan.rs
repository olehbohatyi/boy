//! Whether a program of `lock.toml` is really there. Files may be deleted by hand at any
//! time, and on a new Mac with a copied `lock.toml` there are none yet.

use std::path::Path;

use crate::home::Home;
use crate::lock::Entry;

/// Whether all of the program `name` is where boy put it: its folder in `pkgs/`, or its
/// app, and in `bins/` a link to a file in it for each command. Only looks for the files,
/// not into them.
pub fn scan(home: &Home, name: &str, entry: &Entry) -> bool {
    let (folder, target) = match entry.app() {
        Some(app) => (app.to_path_buf(), app.to_path_buf()),
        None => {
            let version = Path::new(name).join(&entry.version);
            let target = Path::new("..").join("pkgs").join(&version);
            (home.pkgs().join(&version), target)
        }
    };
    folder.is_dir()
        && entry.bins.iter().all(|command| {
            let at = home.bins().join(command);
            // `is_file` follows the link.
            std::fs::read_link(&at).is_ok_and(|to| to.starts_with(&target)) && at.is_file()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::{Keep, Place};
    use std::os::unix::fs::symlink;

    fn entry(place: Place) -> Entry {
        Entry {
            version: "1.0".into(),
            keep: Keep::No,
            file: "x".into(),
            bins: vec!["x".into()],
            place,
        }
    }

    #[test]
    fn a_program_or_an_app_without_its_folder_a_file_or_a_link_is_not_whole() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path().join("home"));
        home.ensure().unwrap();
        let app = dir.path().join("X.app");
        let pkg = home.pkgs().join("x/1.0");
        let link = home.bins().join("x");
        for (entry, folder, target) in [
            (entry(Place::Pkgs), &pkg, Path::new("../pkgs/x/1.0/x")),
            (entry(Place::App(app.clone())), &app, &app.join("x")),
        ] {
            let whole = || scan(&home, "x", &entry);
            assert!(!whole(), "nothing is there");
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("x"), "x").unwrap();
            assert!(!whole(), "no link");
            symlink(target, &link).unwrap();
            assert!(whole());

            std::fs::remove_file(folder.join("x")).unwrap();
            assert!(!whole(), "the link leads nowhere");
            std::fs::write(folder.join("x"), "x").unwrap();
            std::fs::remove_file(&link).unwrap();
            symlink("/bin/ls", &link).unwrap();
            assert!(!whole(), "the link is to something else");
            std::fs::remove_file(&link).unwrap();
        }
    }
}
