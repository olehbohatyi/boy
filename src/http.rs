//! HTTP shared by the sources: a blocking client, downloads, and what to do when a
//! request fails. A failure that may pass (no connection, a timeout, a busy server) is
//! tried again after 1, 2, 4 and 8 seconds. A host that stays unreachable is not asked
//! again in the same run, so one dead connection costs one wait, not one per program.

#[cfg(test)]
pub mod fake;

use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Result, anyhow};
use ureq::Agent;

const USER_AGENT: &str = concat!("boy/", env!("CARGO_PKG_VERSION"));

/// The waits before each new try: four tries after the first.
const WAITS: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// Hosts that did not answer after all the tries.
static DOWN: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Every request, redirects included, must be `https`.
pub fn agent(max_redirects: u32) -> Agent {
    let config = Agent::config_builder()
        .user_agent(USER_AGENT)
        .https_only(true)
        .max_redirects(max_redirects)
        .timeout_connect(Some(Duration::from_secs(15)));
    #[cfg(test)]
    let config = config.middleware(fake::answer);
    config.build().into()
}

/// The error for a host that cannot be reached; callers find it with `unreachable_host`.
#[derive(Debug)]
pub struct Unreachable {
    host: String,
    timed_out: bool,
}

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.timed_out {
            write!(
                f,
                "{} did not answer in time; check the internet connection",
                self.host
            )
        } else {
            write!(
                f,
                "cannot reach {}; check the internet connection",
                self.host
            )
        }
    }
}

impl std::error::Error for Unreachable {}

/// The host an error says cannot be reached, if that is what went wrong.
pub fn unreachable_host(error: &anyhow::Error) -> Option<&str> {
    error.downcast_ref::<Unreachable>().map(|e| e.host.as_str())
}

/// Why a request failed: from the network, or on this computer (no retry for those).
pub enum Failure {
    Request(ureq::Error),
    Local(anyhow::Error),
}

impl From<ureq::Error> for Failure {
    fn from(error: ureq::Error) -> Self {
        Failure::Request(error)
    }
}

impl Failure {
    fn local(error: std::io::Error, what: String) -> Self {
        Failure::Local(anyhow::Error::new(error).context(what))
    }
}

/// What a failed request means.
#[derive(Debug, PartialEq)]
enum Kind {
    /// No connection, no address for the name, or no answer in time.
    Offline { timed_out: bool },
    /// The server is busy or broken (5xx, 429).
    Busy(u16),
    /// Not found, refused, or anything else that trying again will not change.
    Final,
}

fn classify(error: &ureq::Error) -> Kind {
    match error {
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::Io(_) => {
            Kind::Offline { timed_out: false }
        }
        ureq::Error::Timeout(_) => Kind::Offline { timed_out: true },
        ureq::Error::StatusCode(code) if *code == 429 || *code >= 500 => Kind::Busy(*code),
        _ => Kind::Final,
    }
}

/// The host of an `https://host/path` link.
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', ':', '?']).next().unwrap_or(rest)
}

fn is_down(host: &str) -> bool {
    DOWN.lock().is_ok_and(|down| down.iter().any(|h| h == host))
}

/// Run one request, trying again when the failure may pass.
pub fn send<T>(url: &str, call: impl FnMut() -> Result<T, Failure>) -> Result<T> {
    attempt(url, &WAITS, pause, call)
}

fn pause(wait: Duration) {
    // Nothing gets better by waiting for a fake web.
    #[cfg(test)]
    if fake::is_on() {
        return;
    }
    std::thread::sleep(wait);
}

fn attempt<T>(
    url: &str,
    waits: &[Duration],
    sleep: impl Fn(Duration),
    mut call: impl FnMut() -> Result<T, Failure>,
) -> Result<T> {
    let host = host_of(url);
    if is_down(host) {
        return Err(Unreachable {
            host: host.to_string(),
            timed_out: false,
        }
        .into());
    }
    let mut tried = 0;
    loop {
        let error = match call() {
            Ok(value) => return Ok(value),
            Err(Failure::Local(error)) => return Err(error),
            Err(Failure::Request(error)) => error,
        };
        let kind = classify(&error);
        let problem = match &kind {
            Kind::Offline { timed_out: false } => format!("cannot reach {host}"),
            Kind::Offline { timed_out: true } => format!("{host} did not answer in time"),
            Kind::Busy(code) => format!("{host} answered {code}"),
            Kind::Final => return Err(final_error(url, &error)),
        };
        let Some(wait) = waits.get(tried) else {
            return Err(give_up(host, kind));
        };
        tried += 1;
        eprintln!(
            "{problem}; trying again in {} s ({tried} of {})",
            wait.as_secs(),
            waits.len()
        );
        sleep(*wait);
    }
}

/// The error after the last try. A host that could not be reached is remembered.
fn give_up(host: &str, kind: Kind) -> anyhow::Error {
    match kind {
        Kind::Offline { timed_out } => {
            if let Ok(mut down) = DOWN.lock() {
                down.push(host.to_string());
            }
            Unreachable {
                host: host.to_string(),
                timed_out,
            }
            .into()
        }
        Kind::Busy(code) => anyhow!("{host} answered {code}; try again later"),
        Kind::Final => unreachable!("final errors are not retried"),
    }
}

fn final_error(url: &str, error: &ureq::Error) -> anyhow::Error {
    match error {
        ureq::Error::StatusCode(404) => anyhow!("not found: {url}"),
        other => anyhow!("request to {url} failed: {other}"),
    }
}

/// The body of `url` as text.
pub fn text(url: &str) -> Result<String> {
    send(url, || {
        Ok(agent(10).get(url).call()?.body_mut().read_to_string()?)
    })
}

/// Whether `url` answers with success; a 404 means no.
pub fn exists(url: &str) -> Result<bool> {
    send(url, || match agent(10).head(url).call() {
        Ok(resp) => Ok(resp.status().is_success()),
        Err(ureq::Error::StatusCode(404)) => Ok(false),
        Err(e) => Err(e.into()),
    })
}

/// Download `url` into `dest`, streaming to disk. An interrupted download starts again.
pub fn download(url: &str, dest: &Path) -> Result<()> {
    send(url, || {
        let mut resp = agent(10).get(url).call()?;
        let mut file = std::fs::File::create(dest)
            .map_err(|e| Failure::local(e, format!("cannot create {}", dest.display())))?;
        let mut sink = Sink {
            file: &mut file,
            failed: false,
        };
        match std::io::copy(&mut resp.body_mut().as_reader(), &mut sink) {
            Ok(_) => {}
            Err(e) if sink.failed => {
                return Err(Failure::local(
                    e,
                    format!("cannot write {}", dest.display()),
                ));
            }
            Err(e) => return Err(ureq::Error::Io(e).into()),
        }
        file.flush()
            .map_err(|e| Failure::local(e, format!("cannot write {}", dest.display())))
    })
}

/// A writer that notes when the failure is on this computer, not on the network.
struct Sink<'a> {
    file: &'a mut std::fs::File,
    failed: bool,
}

impl Write for Sink<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.file.write(buf).inspect_err(|_| self.failed = true)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush().inspect_err(|_| self.failed = true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// ureq applies this to every hop, so a redirect cannot leave `https` either.
    /// The request is refused before any connection.
    #[test]
    fn refuses_plain_http() {
        let err = text("http://127.0.0.1:1/x").unwrap_err();
        assert!(format!("{err:#}").contains("https"), "{err:#}");
    }

    /// The error already names the link; a download must not wrap it in another line.
    #[test]
    fn a_failed_download_says_what_failed_without_a_wrapper() {
        let dir = tempfile::tempdir().unwrap();
        let err = download("http://127.0.0.1:1/file", &dir.path().join("f")).unwrap_err();
        assert!(err.chain().count() == 1, "{err:#}");
        assert_eq!(
            send_not_found("https://site.invalid/f").to_string(),
            "not found: https://site.invalid/f"
        );
    }

    /// The error of a request the server answers with 404.
    fn send_not_found(url: &str) -> anyhow::Error {
        attempt::<()>(url, &WAITS, |_| {}, || status(404).map_or(Ok(()), Err)).unwrap_err()
    }

    /// Run `attempt` with failures from `fail`, recording the calls and the waits.
    fn run(
        url: &str,
        mut fail: impl FnMut(usize) -> Option<Failure>,
    ) -> (Result<u32>, usize, Vec<u64>) {
        let calls = Cell::new(0);
        let slept = RefCell::new(Vec::new());
        let result = attempt(
            url,
            &WAITS,
            |wait| slept.borrow_mut().push(wait.as_secs()),
            || {
                calls.set(calls.get() + 1);
                match fail(calls.get()) {
                    Some(failure) => Err(failure),
                    None => Ok(7),
                }
            },
        );
        (result, calls.get(), slept.into_inner())
    }

    fn offline() -> Option<Failure> {
        Some(Failure::Request(ureq::Error::HostNotFound))
    }

    fn status(code: u16) -> Option<Failure> {
        Some(Failure::Request(ureq::Error::StatusCode(code)))
    }

    #[test]
    fn an_unreachable_host_is_tried_five_times_with_growing_waits() {
        let (result, calls, waits) = run("https://down-one.invalid/x", |_| offline());
        assert_eq!((calls, waits), (5, vec![1, 2, 4, 8]));
        let err = result.unwrap_err();
        assert_eq!(unreachable_host(&err), Some("down-one.invalid"));
        assert_eq!(
            err.to_string(),
            "cannot reach down-one.invalid; check the internet connection"
        );
    }

    #[test]
    fn a_host_that_stayed_unreachable_is_not_asked_again() {
        let _ = run("https://down-two.invalid/a", |_| offline());
        let (result, calls, waits) = run("https://down-two.invalid/b", |_| offline());
        assert_eq!((calls, waits.len()), (0, 0));
        assert_eq!(
            unreachable_host(&result.unwrap_err()),
            Some("down-two.invalid")
        );
        // Another host is still asked.
        let (result, calls, _) = run("https://up.invalid/a", |_| None);
        assert_eq!((result.unwrap(), calls), (7, 1));
    }

    #[test]
    fn a_failure_that_passes_is_forgotten() {
        let (result, calls, waits) = run("https://flaky.invalid/x", |n| {
            if n < 3 { offline() } else { None }
        });
        assert_eq!((result.unwrap(), calls, waits), (7, 3, vec![1, 2]));
        // It did not count as down.
        assert_eq!(run("https://flaky.invalid/y", |_| None).1, 1);
    }

    #[test]
    fn a_busy_server_is_tried_again_and_then_explained() {
        let (result, calls, _) = run("https://busy.invalid/x", |_| status(503));
        assert_eq!(calls, 5);
        let err = result.unwrap_err();
        assert_eq!(
            err.to_string(),
            "busy.invalid answered 503; try again later"
        );
        assert_eq!(unreachable_host(&err), None);
        assert_eq!(run("https://busy.invalid/y", |_| None).1, 1);
        assert_eq!(run("https://busy.invalid/z", |_| status(429)).1, 5);
    }

    #[test]
    fn a_missing_or_refused_file_is_not_tried_again() {
        let (result, calls, _) = run("https://site.invalid/f", |_| status(404));
        assert_eq!(calls, 1);
        assert_eq!(
            result.unwrap_err().to_string(),
            "not found: https://site.invalid/f"
        );
        let (result, calls, _) = run("https://site.invalid/g", |_| status(403));
        assert_eq!(calls, 1);
        let err = result.unwrap_err().to_string();
        assert!(err.contains("https://site.invalid/g failed"), "{err}");
    }

    #[test]
    fn a_failure_on_this_computer_is_not_tried_again() {
        let (result, calls, _) = run("https://disk.invalid/x", |_| {
            let full = std::io::Error::other("no space left");
            Some(Failure::local(full, "cannot write x".into()))
        });
        assert_eq!(calls, 1);
        let err = result.unwrap_err();
        assert_eq!(format!("{err:#}"), "cannot write x: no space left");
        assert_eq!(unreachable_host(&err), None);
    }

    #[test]
    fn sorts_failures_by_what_they_mean() {
        let io = || ureq::Error::Io(std::io::Error::other("reset"));
        assert_eq!(classify(&io()), Kind::Offline { timed_out: false });
        assert_eq!(
            classify(&ureq::Error::ConnectionFailed),
            Kind::Offline { timed_out: false }
        );
        assert_eq!(
            classify(&ureq::Error::Timeout(ureq::Timeout::Global)),
            Kind::Offline { timed_out: true }
        );
        assert_eq!(classify(&ureq::Error::StatusCode(502)), Kind::Busy(502));
        assert_eq!(classify(&ureq::Error::StatusCode(429)), Kind::Busy(429));
        assert_eq!(classify(&ureq::Error::StatusCode(404)), Kind::Final);
        assert_eq!(classify(&ureq::Error::StatusCode(401)), Kind::Final);
    }

    #[test]
    fn finds_the_host_in_a_link() {
        assert_eq!(host_of("https://github.com/a/b/releases"), "github.com");
        assert_eq!(host_of("https://example.org:8443/x?y=1"), "example.org");
        assert_eq!(host_of("https://example.org"), "example.org");
    }
}
