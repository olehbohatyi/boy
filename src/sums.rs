//! Checks against a release's checksum file. SHA-256: `hash  filename` lines, BSD
//! `SHA256 (filename) = hash` lines, or a bare hash in a file made for one download.
//! SHA-1 only from a `.sha1` file made for one download, as Maven publishes. Or a
//! SHA-256 that a jq query reads out of a JSON file (`sums = { site, pick }`).

use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::{defs, pick};

/// The variables of a checksum query.
pub const VARS: [&str; 3] = ["$version", "$part", "$file"];

/// The checksum file of a release (`sums` in a definition), one of four kinds. The
/// kind is read from the template once, when the definition is read.
#[derive(Debug, Clone, PartialEq)]
pub enum Sums {
    /// One list for the whole release, such as `SHA256SUMS`: SHA-256 hashes, each on
    /// a line with the file name.
    List(String),
    /// A SHA-256 file made for one download, such as `{file}.sha256`: a line with the
    /// file name, or only the hash.
    Sha256(String),
    /// A SHA-1 file made for one download, as Maven publishes: `{file}.sha1`, only
    /// the hash.
    Sha1(String),
    /// A JSON file at the whole link `site` (with the placeholders of a link), and a
    /// jq query that reads the SHA-256 of the current platform's file out of it.
    Json(Json),
}

/// `sums = { site, pick }`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Json {
    pub site: String,
    pub pick: String,
}

impl<'de> Deserialize<'de> for Sums {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Either;
        impl<'de> Visitor<'de> for Either {
            type Value = Sums;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a checksum file name or a table `{ site, pick }`")
            }
            fn visit_str<E: de::Error>(self, name: &str) -> Result<Sums, E> {
                Ok(Sums::from(name.to_string()))
            }
            // Read through the same map, so that an unknown key in the table is noted
            // like any other.
            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Sums, M::Error> {
                Json::deserialize(de::value::MapAccessDeserializer::new(map)).map(Sums::Json)
            }
        }
        deserializer.deserialize_any(Either)
    }
}

impl From<String> for Sums {
    fn from(template: String) -> Self {
        if !template.contains("{file}") {
            Self::List(template)
        } else if template.ends_with(".sha1") {
            Self::Sha1(template)
        } else {
            Self::Sha256(template)
        }
    }
}

impl Sums {
    /// The template as written in the definition; for a JSON file its link.
    pub fn template(&self) -> &str {
        match self {
            Self::List(t) | Self::Sha256(t) | Self::Sha1(t) => t,
            Self::Json(json) => &json.site,
        }
    }

    /// The checksum file's name for the release file `file` of `version`.
    pub fn name(&self, version: &str, file: &str) -> String {
        defs::expand(self.template(), version).replace("{file}", file)
    }

    /// Check that `path` (downloaded as `file`) matches its hash in `text`, the
    /// content of the checksum file.
    pub fn verify(&self, path: &Path, text: &str, file: &str) -> Result<()> {
        let expected = match self {
            Self::List(_) => find(text, file),
            Self::Sha256(_) => find(text, file).or_else(|| lone_hash(text, 64)),
            Self::Sha1(_) => lone_hash(text, 40),
            Self::Json(_) => bail!("`sums` is a table: its query gives the hash"),
        };
        let expected = match (self, expected) {
            (_, Some(hash)) => hash,
            (Self::Sha1(_), None) => {
                bail!("the checksum file of `{file}` is not a bare SHA-1 hash (check `sums`)")
            }
            (_, None) => bail!("`{file}` is not in the checksum file"),
        };
        let actual = match self {
            Self::Sha1(_) => hash_file::<Sha1>(path)?,
            _ => hash_file::<Sha256>(path)?,
        };
        if !actual.eq_ignore_ascii_case(expected) {
            bail!("checksum mismatch for `{file}`: expected {expected}, got {actual}");
        }
        Ok(())
    }
}

impl Json {
    /// Check that `path` (downloaded as `file`) matches the hash the query finds in
    /// `page`, the JSON file. `vars` are the values of `VARS`.
    pub fn verify(&self, path: &Path, page: &str, file: &str, vars: [&str; 3]) -> Result<()> {
        let vars: Vec<(&str, &str)> = VARS.into_iter().zip(vars).collect();
        let expected = pick::run(&self.pick, page, &vars)
            .with_context(|| format!("reading the checksum of `{file}` (check `sums`)"))?;
        if !is_sha256(&expected) {
            bail!(
                "the checksum of `{file}` is `{expected}`, not a SHA-256 of 64 hex digits (check `sums`)"
            );
        }
        let actual = hash_file::<Sha256>(path)?;
        if !actual.eq_ignore_ascii_case(&expected) {
            bail!("checksum mismatch for `{file}`: expected {expected}, got {actual}");
        }
        Ok(())
    }
}

/// The text of a checksum file. A byte order mark at the start says how it is written:
/// UTF-16, as PowerShell on Windows writes it, or UTF-8. Without one it is UTF-8.
pub fn decode(bytes: &[u8]) -> Result<String> {
    let units = |from: fn([u8; 2]) -> u16| -> Result<String> {
        let (pairs, rest) = bytes[2..].as_chunks::<2>();
        if !rest.is_empty() {
            bail!("the UTF-16 text is cut off");
        }
        let units: Vec<u16> = pairs.iter().map(|pair| from(*pair)).collect();
        String::from_utf16(&units).context("not valid UTF-16")
    };
    match bytes {
        [0xff, 0xfe, ..] => units(u16::from_le_bytes),
        [0xfe, 0xff, ..] => units(u16::from_be_bytes),
        _ => {
            let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
            String::from_utf8(text.to_vec()).context("not valid UTF-8")
        }
    }
}

/// The hash on the line naming `file`. Accepts `hash  name`, `hash *name`, `./name`
/// and BSD `SHA256 (name) = hash`.
fn find<'a>(sums: &'a str, file: &str) -> Option<&'a str> {
    sums.lines().find_map(|line| {
        let (hash, name) = bsd_line(line).or_else(|| plain_line(line))?;
        (name.trim_start_matches("./") == file && is_sha256(hash)).then_some(hash)
    })
}

/// `hash  name` as `(hash, name)`.
fn plain_line(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.split_whitespace();
    let hash = parts.next()?;
    let name = parts.next()?;
    Some((hash, name.trim_start_matches('*')))
}

/// `SHA256 (name) = hash` as `(hash, name)`. Lines for other algorithms are skipped.
fn bsd_line(line: &str) -> Option<(&str, &str)> {
    let (name, hash) = line.strip_prefix("SHA256 (")?.rsplit_once(") = ")?;
    Some((hash.trim(), name))
}

/// The hash of `len` hex digits when it is the only thing in the file.
fn lone_hash(sums: &str, len: usize) -> Option<&str> {
    let hash = sums.trim();
    is_hex(hash, len).then_some(hash)
}

fn is_sha256(s: &str) -> bool {
    is_hex(s, 64)
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn hash_file<D: Digest>(path: &Path) -> Result<String> {
    let mut file =
        std::fs::File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut hasher = D::new();
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    // sha256("hello\n")
    const HELLO: &str = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03";

    fn list() -> Sums {
        Sums::from("SHA256SUMS".to_string())
    }

    fn sha256() -> Sums {
        Sums::from("{file}.sha256".to_string())
    }

    fn sha1() -> Sums {
        Sums::from("{file}.sha1".to_string())
    }

    fn file_with(content: &str) -> tempfile::NamedTempFile {
        let f = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(f.path(), content).unwrap();
        f
    }

    #[test]
    fn names_the_checksum_file_of_a_release_file() {
        let file = "rg-1.0.0.tar.gz";
        let list = Sums::from("tool_{version}_checksums.txt".to_string());
        assert_eq!(list.name("1.0.0", file), "tool_1.0.0_checksums.txt");
        assert_eq!(sha256().name("1.0.0", file), "rg-1.0.0.tar.gz.sha256");
        assert_eq!(sha1().name("1.0.0", file), "rg-1.0.0.tar.gz.sha1");
    }

    #[test]
    fn reads_a_checksum_file_by_its_byte_order_mark() {
        let text = format!("{HELLO} *é.tar.gz\r\n");
        let utf16 = |mark: [u8; 2], bytes: fn(u16) -> [u8; 2]| {
            let mut out = mark.to_vec();
            out.extend(text.encode_utf16().flat_map(bytes));
            out
        };
        let little = utf16([0xff, 0xfe], u16::to_le_bytes);
        let big = utf16([0xfe, 0xff], u16::to_be_bytes);
        let marked = [&b"\xef\xbb\xbf"[..], text.as_bytes()].concat();
        for bytes in [&little, &big, &marked, &text.as_bytes().to_vec()] {
            assert_eq!(decode(bytes).unwrap(), text);
        }
        list()
            .verify(
                file_with("hello\n").path(),
                &decode(&little).unwrap(),
                "é.tar.gz",
            )
            .unwrap();

        assert_eq!(decode(b"").unwrap(), "");
        assert!(decode(&little[..little.len() - 1]).is_err());
        assert!(decode(&[0xff, 0xfe, 0x00, 0xd8]).is_err());
        assert!(decode(b"\xff").is_err());
    }

    #[test]
    fn accepts_a_matching_file() {
        let f = file_with("hello\n");
        let sums = format!("{}  other\n{HELLO}  jq-macos-amd64\n", "0".repeat(64));
        list().verify(f.path(), &sums, "jq-macos-amd64").unwrap();
    }

    #[test]
    fn refuses_a_corrupted_file() {
        let f = file_with("hello, tampered\n");
        let sums = format!("{HELLO}  jq-macos-amd64\n");
        let err = list()
            .verify(f.path(), &sums, "jq-macos-amd64")
            .unwrap_err();
        assert!(err.to_string().contains("mismatch"));
    }

    #[test]
    fn refuses_a_file_missing_from_the_list() {
        let f = file_with("hello\n");
        let sums = format!("{HELLO}  jq-macos-arm64\n");
        assert!(list().verify(f.path(), &sums, "jq-macos-amd64").is_err());
    }

    #[test]
    fn understands_common_line_styles() {
        assert_eq!(find(&format!("{HELLO} *a.tar.gz"), "a.tar.gz"), Some(HELLO));
        assert_eq!(
            find(&format!("{HELLO}  ./a.tar.gz"), "a.tar.gz"),
            Some(HELLO)
        );
        assert!(find(&format!("{}  a.tar.gz", HELLO.to_uppercase()), "a.tar.gz").is_some());
        assert_eq!(find("not-a-hash  a.tar.gz", "a.tar.gz"), None);
    }

    #[test]
    fn understands_bsd_lines() {
        let other = "0".repeat(64);
        let sums = format!(
            "SHA1 (yq) = {}\nSHA256 (yq.tar.gz) = {other}\nSHA256 (yq) = {HELLO}\n\
             SHA3-256 (yq) = {other}\n",
            "0".repeat(40)
        );
        assert_eq!(find(&sums, "yq"), Some(HELLO));
        assert_eq!(find(&format!("SHA256 (./yq) = {HELLO}"), "yq"), Some(HELLO));
        assert_eq!(find(&format!("SHA3-256 (yq) = {HELLO}"), "yq"), None);
        assert_eq!(find("SHA256 (yq) = not-a-hash", "yq"), None);
    }

    #[test]
    fn accepts_a_bare_hash_only_from_a_per_file_checksum() {
        let f = file_with("hello\n");
        for sums in [HELLO.to_string(), format!("{HELLO}\r\n")] {
            sha256().verify(f.path(), &sums, "starship.tar.gz").unwrap();
            assert!(list().verify(f.path(), &sums, "starship.tar.gz").is_err());
        }
        let two = format!("{HELLO}\n{HELLO}\n");
        assert!(sha256().verify(f.path(), &two, "starship.tar.gz").is_err());
    }

    #[test]
    fn refuses_a_corrupted_file_against_a_bare_hash() {
        let f = file_with("hello, tampered\n");
        let err = sha256()
            .verify(f.path(), HELLO, "starship.tar.gz")
            .unwrap_err();
        assert!(err.to_string().contains("mismatch"));
    }

    #[test]
    fn a_per_file_checksum_naming_another_file_is_refused() {
        let f = file_with("hello\n");
        let sums = format!("{HELLO}  other.tar.gz\n");
        assert!(sha256().verify(f.path(), &sums, "rg.tar.gz").is_err());
    }

    fn json() -> Json {
        Json {
            site: "https://x/{version}/manifest.json".into(),
            pick: ".platforms[$part].checksum".into(),
        }
    }

    #[test]
    fn checks_a_hash_read_out_of_json() {
        let f = file_with("hello\n");
        let page = format!(r#"{{"platforms": {{"darwin-x64": {{"checksum": "{HELLO}"}}}}}}"#);
        let vars = ["2.1.352", "darwin-x64", "claude"];
        json().verify(f.path(), &page, "claude", vars).unwrap();
        let bad = file_with("tampered\n");
        let err = json()
            .verify(bad.path(), &page, "claude", vars)
            .unwrap_err();
        assert!(err.to_string().contains("mismatch"), "{err}");
    }

    #[test]
    fn a_json_query_must_give_a_sha256() {
        let f = file_with("hello\n");
        for (page, says) in [
            (r#"{"platforms": {}}"#, "check `sums`"),
            (
                r#"{"platforms": {"darwin-x64": {"checksum": "abc"}}}"#,
                "not a SHA-256",
            ),
        ] {
            let err = json()
                .verify(f.path(), page, "claude", ["1", "darwin-x64", "claude"])
                .unwrap_err();
            assert!(format!("{err:#}").contains(says), "{page}: {err:#}");
        }
    }

    #[test]
    #[ignore = "network"]
    fn reads_the_claude_code_checksum_out_of_its_manifest() {
        let base = "https://downloads.claude.ai/claude-code-releases";
        let version = crate::http::text(&format!("{base}/stable")).unwrap();
        let version = version.trim();
        let page = crate::http::text(&format!("{base}/{version}/manifest.json")).unwrap();
        let vars = [
            ("$version", version),
            ("$part", "darwin-x64"),
            ("$file", "claude"),
        ];
        let hash = pick::run(&json().pick, &page, &vars).unwrap();
        assert!(is_sha256(&hash), "{hash}");
    }

    #[test]
    fn reads_a_name_or_a_table() {
        #[derive(Deserialize)]
        struct Main {
            sums: Sums,
        }
        let read = |text: &str| toml::from_str::<Main>(text).map(|m| m.sums);
        assert_eq!(read("sums = \"SHA256SUMS\"").unwrap(), list());
        assert_eq!(
            read("sums = { site = \"https://x/{version}/manifest.json\", pick = '.platforms[$part].checksum' }")
                .unwrap(),
            Sums::Json(json())
        );
        assert!(read("sums = { site = \"https://x\" }").is_err());
        assert!(read("sums = 1").is_err());
    }

    // sha1("hello\n")
    const HELLO_SHA1: &str = "f572d396fae9206628714fb2ce00f72e94f2258f";

    #[test]
    fn checks_a_per_file_sha1() {
        let f = file_with("hello\n");
        sha1().verify(f.path(), HELLO_SHA1, "mill.sh").unwrap();
        let bad = file_with("tampered\n");
        let err = sha1()
            .verify(bad.path(), HELLO_SHA1, "mill.sh")
            .unwrap_err();
        assert!(err.to_string().contains("mismatch"), "{err}");
        assert!(sha1().verify(f.path(), HELLO, "mill.sh").is_err());
    }

    #[test]
    fn a_sha1_file_with_a_name_in_it_says_what_is_wrong() {
        let f = file_with("hello\n");
        let sums = format!("{HELLO_SHA1}  mill.sh\n");
        let err = sha1().verify(f.path(), &sums, "mill.sh").unwrap_err();
        assert!(err.to_string().contains("not a bare SHA-1 hash"), "{err}");
    }

    #[test]
    fn sha1_comes_only_from_a_per_file_sha1_name() {
        assert!(matches!(sha1(), Sums::Sha1(_)));
        assert!(matches!(
            Sums::from("checksums.sha1".to_string()),
            Sums::List(_)
        ));
        assert!(matches!(
            Sums::from("{file}.sha256sum".to_string()),
            Sums::Sha256(_)
        ));
        let f = file_with("hello\n");
        let sums = format!("{HELLO_SHA1}  mill.sh\n");
        assert!(list().verify(f.path(), &sums, "mill.sh").is_err());
    }
}
