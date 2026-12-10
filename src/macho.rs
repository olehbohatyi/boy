//! Rewriting library paths inside Mach-O files, in place: what `install_name_tool`
//! does, without needing the Command Line Tools. A new path must fit where the old one
//! was. The file's signature is no longer valid afterwards, so it has to be re-signed.

use std::ops::Range;

use anyhow::{Context, Result, bail};

/// A 64-bit little-endian Mach-O, the only kind current Macs run.
const THIN: [u8; 4] = [0xcf, 0xfa, 0xed, 0xfe];
/// A universal file: several Mach-O files behind a big-endian table.
const FAT: [u8; 4] = [0xca, 0xfe, 0xba, 0xbe];
const HEADER: usize = 32;

/// Load commands that hold a library path: load, own name, weak, re-export, rpath.
const WITH_PATH: [u32; 5] = [0xc, 0xd, 0x8000_0018, 0x8000_001f, 0x8000_001c];

/// Replace every library path for which `new` returns a replacement, in every
/// architecture of the file. Returns whether anything changed; other files are left alone.
pub fn rewrite(data: &mut [u8], new: impl Fn(&str) -> Option<String>) -> Result<bool> {
    let mut changed = false;
    for slice in slices(data) {
        changed |= rewrite_thin(&mut data[slice], &new)?;
    }
    Ok(changed)
}

/// Where the Mach-O files are: the whole file, or each part of a universal one.
fn slices(data: &[u8]) -> Vec<Range<usize>> {
    if data.starts_with(&THIN) {
        return std::iter::once(0..data.len()).collect();
    }
    if !data.starts_with(&FAT) {
        return Vec::new();
    }
    let be = |at: usize| -> Option<usize> {
        let bytes = data.get(at..at + 4)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?) as usize)
    };
    // Java class files start with the same bytes; their "count" is a version number
    // and the parts it points at are not Mach-O.
    let count = be(4).unwrap_or(0).min(16);
    (0..count)
        .filter_map(|i| {
            let entry = 8 + i * 20;
            let (start, size) = (be(entry + 8)?, be(entry + 12)?);
            let slice = start..start.checked_add(size)?;
            data.get(slice.clone())?.starts_with(&THIN).then_some(slice)
        })
        .collect()
}

fn rewrite_thin(data: &mut [u8], new: &impl Fn(&str) -> Option<String>) -> Result<bool> {
    let count = read(data, 16)?;
    let mut at = HEADER;
    let mut changed = false;
    for _ in 0..count {
        let cmd = read(data, at)?;
        let size = read(data, at + 4)? as usize;
        let command = data
            .get_mut(at..at + size)
            .filter(|c| c.len() >= 12)
            .context("damaged Mach-O file")?;
        if WITH_PATH.contains(&cmd) {
            // The third field says where in the command the zero-ended path starts.
            let start = read(command, 8)? as usize;
            let field = command.get_mut(start..).context("damaged Mach-O file")?;
            let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
            let replacement = std::str::from_utf8(&field[..end]).ok().and_then(new);
            if let Some(path) = replacement {
                if path.len() >= field.len() {
                    bail!("`{path}` does not fit in the Mach-O file");
                }
                field.fill(0);
                field[..path.len()].copy_from_slice(path.as_bytes());
                changed = true;
            }
        }
        at += size;
    }
    Ok(changed)
}

/// The little-endian number at `at`.
fn read(data: &[u8], at: usize) -> Result<u32> {
    let bytes = data.get(at..at + 4).context("damaged Mach-O file")?;
    Ok(u32::from_le_bytes(bytes.try_into().expect("four bytes")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Mach-O file with one load command per `(cmd, path)`, each with `room` bytes.
    fn thin(commands: &[(u32, &str)], room: usize) -> Vec<u8> {
        let mut data = THIN.to_vec();
        data.resize(HEADER, 0);
        data[16..20].copy_from_slice(&(commands.len() as u32).to_le_bytes());
        for (cmd, path) in commands {
            let mut command = Vec::new();
            command.extend(cmd.to_le_bytes());
            command.extend((24 + room as u32).to_le_bytes());
            command.extend(24u32.to_le_bytes());
            command.resize(24, 0);
            command.extend(path.as_bytes());
            command.resize(24 + room, 0);
            data.extend(command);
        }
        data
    }

    fn universal(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut data = FAT.to_vec();
        data.extend((parts.len() as u32).to_be_bytes());
        let mut offset = 8 + parts.len() * 20;
        for part in parts {
            for number in [0, 0, offset as u32, part.len() as u32, 0] {
                data.extend(number.to_be_bytes());
            }
            offset += part.len();
        }
        parts.iter().for_each(|p| data.extend(p));
        data
    }

    fn shorten(path: &str) -> Option<String> {
        path.strip_prefix("/Library/X/")
            .map(|rest| format!("@loader_path/{rest}"))
    }

    fn holds(data: &[u8], text: &str) -> usize {
        data.windows(text.len())
            .filter(|w| *w == text.as_bytes())
            .count()
    }

    #[test]
    fn rewrites_matching_paths_and_keeps_the_others() {
        let mut data = thin(
            &[
                (0xd, "/Library/X/lib/a.dylib"),
                (0xc, "/usr/lib/libSystem.B.dylib"),
                (0x8000_0018, "/Library/X/lib/b.dylib"),
            ],
            40,
        );
        let len = data.len();
        assert!(rewrite(&mut data, shorten).unwrap());
        assert_eq!(data.len(), len);
        assert_eq!(holds(&data, "/Library/X/"), 0);
        assert_eq!(holds(&data, "@loader_path/lib/a.dylib\0"), 1);
        assert_eq!(holds(&data, "@loader_path/lib/b.dylib\0"), 1);
        assert_eq!(holds(&data, "/usr/lib/libSystem.B.dylib"), 1);
    }

    #[test]
    fn rewrites_every_part_of_a_universal_file() {
        let part = thin(&[(0xc, "/Library/X/a")], 40);
        let mut data = universal(&[part.clone(), part]);
        assert!(rewrite(&mut data, shorten).unwrap());
        assert_eq!(holds(&data, "@loader_path/a\0"), 2);
    }

    #[test]
    fn leaves_other_files_alone() {
        // A script, a Java class file, and a command that holds no path.
        let class = [&FAT[..], &[0, 0, 0, 61, 1, 2, 3, 4]].concat();
        let no_path = thin(&[(0x19, "/Library/X/a")], 40);
        for original in [b"#!/bin/sh\n".to_vec(), class, no_path] {
            let mut data = original.clone();
            assert!(!rewrite(&mut data, shorten).unwrap());
            assert_eq!(data, original);
        }
    }

    #[test]
    fn refuses_a_path_that_does_not_fit_and_a_cut_off_file() {
        let mut data = thin(&[(0xc, "/Library/X/a")], 13);
        let err = rewrite(&mut data, shorten).unwrap_err().to_string();
        assert!(err.contains("does not fit"), "{err}");

        let mut cut = thin(&[(0xc, "/Library/X/a")], 40);
        cut.truncate(HEADER + 10);
        assert!(rewrite(&mut cut, shorten).is_err());
    }
}
