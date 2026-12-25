//! A page a definition reads a value from: a link and a jq query (PRD section 6.2). The
//! key of the link says what the page is, `json` or `text`. `[vers]` reads the version
//! this way, and `sums` a checksum.

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::http;
use crate::pick::{self, Input};

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(try_from = "Keys")]
pub enum Page {
    /// The query gets the page as JSON.
    Json { link: String, pick: String },
    /// The query gets the page as one string; without a query the value is the whole page.
    Text { link: String, pick: Option<String> },
}

/// The keys as they are written in a definition.
#[derive(Deserialize)]
struct Keys {
    json: Option<String>,
    text: Option<String>,
    pick: Option<String>,
}

impl TryFrom<Keys> for Page {
    type Error = anyhow::Error;

    fn try_from(keys: Keys) -> Result<Self> {
        Self::new(keys.json, keys.text, keys.pick)
    }
}

impl Page {
    /// Exactly one of `json` and `text`; JSON is never a value as a whole, so it needs
    /// `pick`.
    pub fn new(json: Option<String>, text: Option<String>, pick: Option<String>) -> Result<Self> {
        match (json, text, pick) {
            (Some(link), None, Some(pick)) => Ok(Self::Json { link, pick }),
            (Some(_), None, None) => bail!("`json` needs `pick`, a jq query (check `pick`)"),
            (None, Some(link), pick) => Ok(Self::Text { link, pick }),
            (Some(_), Some(_), _) => {
                bail!("`json` and `text` are both there: a page is one of them (check `json`)")
            }
            (None, None, _) => {
                bail!("the page to read is missing: `json` or `text`, a link (check `json`)")
            }
        }
    }

    /// The link as written.
    pub fn link(&self) -> &str {
        match self {
            Self::Json { link, .. } | Self::Text { link, .. } => link,
        }
    }

    /// Check that the query can run with the variables `names`, without running it.
    pub fn check_pick(&self, names: &[&str]) -> Result<()> {
        match self {
            Self::Json { pick, .. }
            | Self::Text {
                pick: Some(pick), ..
            } => pick::check(pick, names),
            Self::Text { pick: None, .. } => Ok(()),
        }
    }

    /// Download the page from `link`, the link with its placeholders filled in, and find
    /// the value in it. `vars` are the variables of the query.
    pub fn read(&self, link: &str, vars: &[(&str, &str)]) -> Result<String> {
        let body = http::text(link)?;
        self.value(&body, vars)
            .with_context(|| format!("reading {link}"))
    }

    /// The value in `body`, the content of the page.
    pub fn value(&self, body: &str, vars: &[(&str, &str)]) -> Result<String> {
        match self {
            Self::Json { pick, .. } => pick::run(pick, Input::Json(body), vars),
            Self::Text {
                pick: Some(pick), ..
            } => pick::run(pick, Input::Text(body), vars),
            Self::Text { pick: None, .. } => Ok(body.trim().to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Page> {
        Ok(toml::from_str(text)?)
    }

    #[test]
    fn the_key_says_how_the_page_is_read() {
        let json = read("json = \"https://x/v\"\npick = \".v\"").unwrap();
        assert_eq!(json.link(), "https://x/v");
        assert_eq!(json.value(r#"{"v": "1.2"}"#, &[]).unwrap(), "1.2");
        let err = json.value("1.2.3 is out", &[]).unwrap_err().to_string();
        assert!(err.contains("not JSON"), "{err}");

        // A text page stays text, also when it could be read as JSON.
        let text = read("text = \"https://x/v\"\npick = 'ltrimstr(\"{\")'").unwrap();
        assert_eq!(text.value("{1.2", &[]).unwrap(), "1.2");
        let text = read("text = \"https://x/v\"\npick = 'type'").unwrap();
        assert_eq!(text.value("{}", &[]).unwrap(), "string");

        let whole = read("text = \"https://x/v\"").unwrap();
        assert_eq!(whole.value("2.1.352\n", &[]).unwrap(), "2.1.352");
    }

    #[test]
    fn refuses_keys_that_do_not_make_a_page() {
        for (text, says) in [
            ("pick = \".v\"", "is missing"),
            (
                "json = \"https://x\"\ntext = \"https://x\"\npick = \".v\"",
                "both there",
            ),
            ("json = \"https://x\"", "needs `pick`"),
        ] {
            let err = read(text).unwrap_err().to_string();
            assert!(err.contains(says), "{text}: {err}");
        }
    }
}
