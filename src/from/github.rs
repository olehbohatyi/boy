//! The `github` source: public release links only, no API, no tokens.

use anyhow::{Context, Result};

use crate::http;

/// The latest release tag, read from the `releases/latest` redirect.
pub fn latest_tag(repo: &str) -> Result<String> {
    let url = format!("https://github.com/{repo}/releases/latest");
    let resp = http::send(&url, || Ok(http::stay(http::get(&url)).call()?))?;
    let location = resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .with_context(|| format!("{url} did not redirect (status {})", resp.status()))?;
    tag_from_location(location)
        .with_context(|| format!("{repo} has no releases (redirected to {location})"))
}

/// Whether the repository has a release with this tag (its public release page exists).
pub fn tag_exists(repo: &str, tag: &str) -> Result<bool> {
    let url = format!("https://github.com/{repo}/releases/tag/{tag}");
    http::send(&url, || match http::stay(http::head(&url)).call() {
        Ok(resp) => Ok(resp.status().is_success()),
        Err(ureq::Error::StatusCode(404)) => Ok(false),
        Err(e) => Err(e.into()),
    })
}

fn tag_from_location(location: &str) -> Option<String> {
    let (_, tag) = location.split_once("/releases/tag/")?;
    let tag = tag.split(['?', '#']).next()?.trim_end_matches('/');
    (!tag.is_empty()).then(|| tag.to_string())
}

pub fn download_url(repo: &str, tag: &str, file: &str) -> String {
    format!("https://github.com/{repo}/releases/download/{tag}/{file}")
}

/// The part of the release page that lists the files, each with the SHA-256 GitHub
/// counted when the file was uploaded.
pub fn files_url(repo: &str, tag: &str) -> String {
    format!("https://github.com/{repo}/releases/expanded_assets/{tag}")
}

/// The SHA-256 of `file` from the page at `link`, made by `files_url`. `None` when it is
/// not shown: GitHub counts them only since 2025, and the page is made for people, so it
/// may change.
pub fn shown_sum(link: &str, file: &str) -> Result<Option<String>> {
    let page = http::send(link, || match http::get(link).call() {
        Ok(mut resp) => Ok(resp.body_mut().read_to_string()?),
        Err(ureq::Error::StatusCode(404)) => Ok(String::new()),
        Err(e) => Err(e.into()),
    })?;
    Ok(sum_in(&page, file).map(String::from))
}

/// Each file is an item of the list, with its download link and then its hash.
fn sum_in<'a>(page: &'a str, file: &str) -> Option<&'a str> {
    let end = format!("/{file}\"");
    let item = page.split("<li").find(|item| {
        item.split("href=\"")
            .skip(1)
            .any(|link| link.contains("/releases/download/") && link.contains(&end))
    })?;
    let (_, rest) = item.split_once("sha256:")?;
    let hash = rest.get(..64)?;
    let ends = !rest[64..].starts_with(|c: char| c.is_ascii_alphanumeric());
    (ends && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_hash_of_a_file_on_the_release_page() {
        let item = |file: &str, more: &str| {
            format!(
                "<li class=\"Box-row\"><a href=\"/a/b/releases/download/v1/{file}\" rel=\"x\">\
                 <span>{file}</span></a>{more}</li>\n"
            )
        };
        let (one, two) = ("1".repeat(64), "2".repeat(64));
        let page = [
            item("x.zip.sig", &format!("<span>sha256:{one}</span>")),
            item("old.zip", ""),
            item(
                "x.zip",
                &format!("<span>sha256:{two}</span><b value=\"sha256:{two}\">"),
            ),
            item("short.zip", "<span>sha256:22</span>"),
            item("long.zip", &format!("<span>sha256:{two}2</span>")),
        ]
        .concat();
        assert_eq!(sum_in(&page, "x.zip"), Some(two.as_str()));
        assert_eq!(sum_in(&page, "x.zip.sig"), Some(one.as_str()));
        // The hash of the next file is not taken for this one.
        for none in ["old.zip", "short.zip", "long.zip", "zip", "y.zip"] {
            assert_eq!(sum_in(&page, none), None, "{none}");
        }
    }

    /// Hits the network; run with `cargo test -- --ignored`. When it fails, GitHub has
    /// changed the page, and boy installs these programs unverified.
    #[test]
    #[ignore]
    fn github_shows_the_hash_of_a_file() {
        let sum = |tag: &str, file: &str| shown_sum(&files_url("sharkdp/fd", tag), file).unwrap();
        assert_eq!(
            sum("v10.5.2", "fd-v10.5.2-x86_64-apple-darwin.tar.gz").map(|s| s.len()),
            Some(64)
        );
        // From before GitHub counted them, and a release that is not there.
        assert_eq!(sum("v8.7.0", "fd-v8.7.0-x86_64-apple-darwin.tar.gz"), None);
        assert_eq!(sum("v0.0.0", "fd.tar.gz"), None);
    }

    #[test]
    fn reads_tag_from_redirect() {
        assert_eq!(
            tag_from_location("https://github.com/jqlang/jq/releases/tag/jq-1.8.2").as_deref(),
            Some("jq-1.8.2")
        );
    }

    #[test]
    fn no_tag_when_redirected_elsewhere() {
        assert_eq!(
            tag_from_location("https://github.com/jqlang/jq/releases"),
            None
        );
    }

    #[test]
    fn builds_download_url() {
        assert_eq!(
            download_url("jqlang/jq", "jq-1.8.2", "jq-macos-amd64"),
            "https://github.com/jqlang/jq/releases/download/jq-1.8.2/jq-macos-amd64"
        );
    }

    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn knows_which_tags_exist() {
        assert!(tag_exists("jqlang/jq", "jq-1.7.1").unwrap());
        assert!(!tag_exists("jqlang/jq", "jq-0.0.0").unwrap());
    }

    /// Hits the network; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn latest_jq_tag() {
        assert!(latest_tag("jqlang/jq").unwrap().starts_with("jq-"));
    }
}
