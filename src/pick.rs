//! jq queries in definitions (`pick`, PRD section 6.2), run by jaq. The values boy knows
//! are jq variables such as `$part`.

use anyhow::{Result, anyhow, bail};
use jaq_core::load::{self, Arena, File, Loader};
use jaq_core::{Compiler, Ctx, Vars, data, unwrap_valr};
use jaq_json::{Val, read};

/// Check that `code` is a jq query that boy can run with the variables `names` (such
/// as `$part`), without running it.
pub fn check(code: &str, names: &[&str]) -> Result<()> {
    compile(code, names.iter().copied(), |_| Ok(()))
}

/// What a query runs on.
#[derive(Clone, Copy)]
pub enum Input<'a> {
    Json(&'a str),
    /// One string, as `jq -Rs` gives it.
    Text(&'a str),
}

impl Input<'_> {
    fn value(self) -> Result<Val> {
        match self {
            Self::Json(page) => read::parse_single(page.as_bytes())
                .map_err(|e| anyhow!("the page is not JSON: {e} (for plain text use `text`)")),
            Self::Text(page) => Ok(Val::from(page.to_string())),
        }
    }
}

/// Run `code` on `input` with `vars` (name and value, such as `("$part", "darwin-x64")`)
/// and return its one value: a string as it is, a number as written, without spaces or
/// line ends around it.
pub fn run(code: &str, input: Input, vars: &[(&str, &str)]) -> Result<String> {
    let input = input.value()?;
    let mut found = None;
    compile(code, vars.iter().map(|(name, _)| *name), |filter| {
        let vars = Vars::new(vars.iter().map(|(_, v)| Val::from(v.to_string())));
        let ctx = Ctx::<data::JustLut<Val>>::new(&filter.lut, vars);
        let mut values = Vec::new();
        for value in filter.id.run((ctx, input)).map(unwrap_valr) {
            match value {
                Ok(value) => values.push(value),
                Err(e) => bail!("`{code}` failed: {e}"),
            }
            if values.len() > 1 {
                bail!("`{code}` gave more than one value");
            }
        }
        found = Some(text_of(code, values.pop())?);
        Ok(())
    })?;
    Ok(found.unwrap_or_default())
}

type Filter = jaq_core::compile::Filter<jaq_core::Native<data::JustLut<Val>>>;

/// Parse and compile `code` with jq's standard library, then hand the filter to `then`.
fn compile<'a>(
    code: &'a str,
    names: impl IntoIterator<Item = &'a str>,
    then: impl FnOnce(&Filter) -> Result<()>,
) -> Result<()> {
    let defs = jaq_core::defs()
        .chain(jaq_std::defs())
        .chain(jaq_json::defs());
    let funs = jaq_core::funs()
        .chain(jaq_std::funs())
        .chain(jaq_json::funs());
    let arena = Arena::default();
    let modules = match Loader::new(defs).load(&arena, File { code, path: () }) {
        Ok(modules) => modules,
        Err(errors) => bail!("`{code}` is not a jq query: {}", load_error(&errors)),
    };
    let filter = match Compiler::default()
        .with_funs(funs)
        .with_global_vars(names)
        .compile(modules)
    {
        Ok(filter) => filter,
        Err(errors) => {
            let (name, what) = errors
                .iter()
                .flat_map(|(_, errs)| errs.iter())
                .map(|(name, what)| (*name, what.as_str()))
                .next()
                .unwrap_or(("?", "name"));
            bail!("`{code}` is not a jq query: unknown {what} `{name}`");
        }
    };
    then(&filter)
}

/// The first thing wrong in a query that does not parse, such as `expected term at ")"`.
fn load_error(errors: &load::Errors<&str, ()>) -> String {
    let near = |at: &str| at.chars().take(20).collect::<String>();
    match errors.first().map(|(_, e)| e) {
        Some(load::Error::Lex(errs)) => match errs.first() {
            Some((expect, at)) => format!("expected {} at `{}`", expect.as_str(), near(at)),
            None => "cannot read it".into(),
        },
        Some(load::Error::Parse(errs)) => match errs.first() {
            Some((expect, at)) => format!("expected {} at `{}`", expect.as_str(), near(at)),
            None => "cannot read it".into(),
        },
        // Modules: boy loads none.
        _ => "it may not use modules".into(),
    }
}

/// The error of a query that runs well and finds nothing: no value, or `null`.
#[derive(Debug)]
pub struct Nothing(String);

impl std::fmt::Display for Nothing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "`{}` gave no value", self.0)
    }
}

impl std::error::Error for Nothing {}

/// The text of the one value a query gave.
fn text_of(code: &str, value: Option<Val>) -> Result<String> {
    let text = match value {
        None | Some(Val::Null) => return Err(Nothing(code.to_string()).into()),
        Some(Val::TStr(s)) => String::from_utf8_lossy(&s).into_owned(),
        Some(num @ Val::Num(_)) => num.to_string(),
        Some(other) => bail!("`{code}` gave `{other}`, not a string or a number"),
    };
    let text = text.trim();
    if text.is_empty() {
        bail!("`{code}` gave an empty string");
    }
    Ok(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const JDK: &str = r#"{"items": [
        {"jdkVersion": "27", "latestReleaseVersion": "27.0.1.1"},
        {"jdkVersion": "26", "latestReleaseVersion": "26.0.2.1"}
    ]}"#;

    fn pick(code: &str, page: &str) -> Result<String> {
        on(code, Input::Json(page))
    }

    fn on(code: &str, input: Input) -> Result<String> {
        run(
            code,
            input,
            &[("$part", "darwin-x64"), ("$file", "x-{version}.zip")],
        )
    }

    #[test]
    fn picks_a_string_from_json() {
        let code = r#".items[] | select(.jdkVersion == "27") | .latestReleaseVersion"#;
        assert_eq!(pick(code, JDK).unwrap(), "27.0.1.1");
    }

    #[test]
    fn takes_a_number_as_written() {
        assert_eq!(
            pick(".latest_version", r#"{"latest_version": 4215}"#).unwrap(),
            "4215"
        );
    }

    #[test]
    fn reads_a_text_page_as_one_string() {
        assert_eq!(on(".", Input::Text("2.1.352\n")).unwrap(), "2.1.352");
        let sums = "aa  cpython-3.15.3+20261215-x.tar.gz\nbb  cpython-3.14.11+20261215-x.tar.gz\n";
        let code =
            r#"split("\n")[0] | split(" ") | last | ltrimstr("cpython-") | rtrimstr("-x.tar.gz")"#;
        assert_eq!(on(code, Input::Text(sums)).unwrap(), "3.15.3+20261215");
    }

    #[test]
    fn knows_regular_expressions() {
        let page = r#"{"stable": {"version": "v0.2026.12.16.08.18.stable_00"}}"#;
        let code = r#".stable.version | capture("^v(?<a>.*)\\.stable_(?<b>.*)$") | "\(.a).\(.b)""#;
        assert_eq!(pick(code, page).unwrap(), "0.2026.12.16.08.18.00");
    }

    #[test]
    fn gives_the_variables() {
        assert_eq!(pick("$part", "{}").unwrap(), "darwin-x64");
        assert_eq!(pick("$file", "{}").unwrap(), "x-{version}.zip");
        let page = r#"{"platforms": {"darwin-x64": {"checksum": "abc"}}}"#;
        assert_eq!(pick(".platforms[$part].checksum", page).unwrap(), "abc");
    }

    #[test]
    fn wants_exactly_one_string_or_number() {
        for (code, says) in [
            (".items[].jdkVersion", "more than one value"),
            (".items[] | select(.jdkVersion == \"99\")", "no value"),
            (".items", "not a string or a number"),
            (".nothing", "no value"),
            ("\" \"", "empty string"),
            ("error(\"boom\")", "failed"),
        ] {
            let err = pick(code, JDK).unwrap_err().to_string();
            assert!(err.contains(says), "{code}: {err}");
        }
    }

    #[test]
    fn refuses_what_is_not_a_query() {
        let check = |code| check(code, &["$part", "$file"]);
        assert!(check(".items[0].latestReleaseVersion").is_ok());
        assert!(check("$part, $file").is_ok());
        for (code, says) in [
            (".items[", "expected"),
            ("nosuchfilter", "unknown filter `nosuchfilter`"),
            ("$version", "unknown variable `$version`"),
            ("import \"x\" as x; .", "modules"),
        ] {
            let err = check(code).unwrap_err().to_string();
            assert!(err.contains("is not a jq query"), "{code}: {err}");
            assert!(err.contains(says), "{code}: {err}");
        }
    }

    #[test]
    fn knows_only_the_variables_it_is_given() {
        assert!(check("$version", &["$version", "$part", "$file"]).is_ok());
        assert_eq!(
            run(
                "$version + \"/\" + $part",
                Input::Json("{}"),
                &[("$version", "2.1"), ("$part", "x")]
            )
            .unwrap(),
            "2.1/x"
        );
    }
}
