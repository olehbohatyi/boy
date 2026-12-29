//! HTTP shared by the sources: a blocking client, downloads, and what to do when a
//! request fails. A failure that may pass (no connection, a timeout, a busy server) is
//! tried again after 1, 2, 4 and 8 seconds. A host that stays unreachable is not asked
//! again in the same run, so one dead connection costs one wait, not one per program.
//! Several threads ask at once: they wait side by side, and what they wait for is said
//! once. All requests share one client, which keeps connections open for the next ones.

#[cfg(test)]
pub mod fake;

use std::io::Write;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use ureq::typestate::WithoutBody;
use ureq::{Agent, RequestBuilder};

use crate::line::Bar;
use crate::stop;
use crate::talk::show;
use crate::text;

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

/// The hosts that make boy wait now, each with the number of the try that was said.
static SAID: Mutex<Vec<(String, usize)>> = Mutex::new(Vec::new());

/// How long a server may be silent in the middle of an answer. A slow download that still
/// moves has no limit.
const SILENCE: Duration = Duration::from_secs(30);

/// How many redirects a request follows, unless it wants to see the redirect itself.
const REDIRECTS: u32 = 10;

/// The one client of a run.
static AGENT: LazyLock<Agent> = LazyLock::new(|| client(SILENCE, true));

/// Every request, redirects included, must be `https`; only a test with a server of its
/// own goes without.
fn client(silence: Duration, https_only: bool) -> Agent {
    let config = Agent::config_builder()
        .user_agent(USER_AGENT)
        .https_only(https_only)
        .max_redirects(REDIRECTS)
        .max_idle_connections_per_host(crate::crew::FINDS)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(silence));
    #[cfg(test)]
    let config = config.middleware(fake::answer);
    config.build().into()
}

/// A request that gives a redirect to the caller and does not follow it.
pub fn stay(request: RequestBuilder<WithoutBody>) -> RequestBuilder<WithoutBody> {
    request.config().max_redirects(0).build()
}

pub fn get(url: &str) -> RequestBuilder<WithoutBody> {
    AGENT.get(url)
}

pub fn head(url: &str) -> RequestBuilder<WithoutBody> {
    AGENT.head(url)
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
            write!(f, "{} did not answer in time", self.host)?;
        } else {
            write!(f, "cannot reach {}", self.host)?;
        }
        write!(f, "\n{}", text::CHECK_NET)
    }
}

impl std::error::Error for Unreachable {}

/// The error for a link that leads to nothing (404).
#[derive(Debug)]
pub struct Missing(String);

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "not found: {}", self.0)
    }
}

impl std::error::Error for Missing {}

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

/// Whether nobody has said yet that `host` makes boy wait for the try `tried`.
fn is_news(host: &str, tried: usize) -> bool {
    SAID.lock().is_ok_and(|mut said| {
        let news = !said.iter().any(|(h, t)| h == host && *t == tried);
        if news {
            said.push((host.to_string(), tried));
        }
        news
    })
}

/// `host` answers: when it fails later, that is news again.
fn is_up(host: &str) {
    if let Ok(mut said) = SAID.lock() {
        said.retain(|(h, _)| h != host);
    }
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
    // In small pieces, so that Ctrl+C is seen.
    let until = Instant::now() + wait;
    while !stop::asked() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn attempt<T>(
    url: &str,
    waits: &[Duration],
    sleep: impl Fn(Duration),
    mut call: impl FnMut() -> Result<T, Failure>,
) -> Result<T> {
    let host = host_of(url);
    let mut tried = 0;
    loop {
        stop::check()?;
        // Before each try: another thread may have given up meanwhile.
        if is_down(host) {
            return Err(Unreachable {
                host: host.to_string(),
                timed_out: false,
            }
            .into());
        }
        let error = match call() {
            Ok(value) => {
                is_up(host);
                return Ok(value);
            }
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
        if is_news(host, tried) {
            note!(
                "{problem}, again in {} s ({tried} of {})",
                wait.as_secs(),
                waits.len()
            );
        }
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
        Kind::Busy(code) => anyhow!("{host} answered {code}\n{}", text::TRY_LATER),
        Kind::Final => unreachable!("final errors are not retried"),
    }
}

fn final_error(url: &str, error: &ureq::Error) -> anyhow::Error {
    match error {
        ureq::Error::StatusCode(404) => Missing(url.to_string()).into(),
        other => anyhow!("request to {url} failed: {other}"),
    }
}

/// The body of `url` as text.
pub fn text(url: &str) -> Result<String> {
    send(url, || Ok(get(url).call()?.body_mut().read_to_string()?))
}

/// Whether `url` answers with success; a 404 means no.
pub fn exists(url: &str) -> Result<bool> {
    send(url, || match head(url).call() {
        Ok(resp) => Ok(resp.status().is_success()),
        Err(ureq::Error::StatusCode(404)) => Ok(false),
        Err(e) => Err(e.into()),
    })
}

/// Download `url` into `dest`, streaming to disk. An interrupted download starts again.
/// With a `title`, such as `zed 1.33.0`, a bar shows how far it is.
pub fn download(url: &str, dest: &Path, title: Option<&str>) -> Result<()> {
    send(url, || save(get(url), dest, title))
}

/// Send `request` and write the body of the answer into `dest`.
fn save(
    request: RequestBuilder<WithoutBody>,
    dest: &Path,
    title: Option<&str>,
) -> Result<(), Failure> {
    let mut resp = request.call()?;
    let mut file = std::fs::File::create(dest)
        .map_err(|e| Failure::local(e, format!("cannot create {}", show(dest))))?;
    let mut sink = Sink {
        file: &mut file,
        failed: false,
        bar: title.map(|title| Bar::new(title, resp.body().content_length())),
    };
    match std::io::copy(&mut resp.body_mut().as_reader(), &mut sink) {
        Ok(_) => {}
        Err(e) if sink.failed => {
            return Err(Failure::local(e, format!("cannot write {}", show(dest))));
        }
        // `from` finds a timeout inside the error; `Io` alone would hide it.
        Err(e) => return Err(ureq::Error::from(e).into()),
    }
    sink.flush()
        .map_err(|e| Failure::local(e, format!("cannot write {}", show(dest))))
}

/// A writer that notes when the failure is on this computer, not on the network, and
/// moves the bar.
struct Sink<'a> {
    file: &'a mut std::fs::File,
    failed: bool,
    bar: Option<Bar<'a>>,
}

impl Write for Sink<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if stop::asked() {
            self.failed = true;
            return Err(std::io::Error::other("stopped"));
        }
        let written = self.file.write(buf);
        match (&written, &mut self.bar) {
            (Ok(n), Some(bar)) => bar.add(*n),
            (Ok(_), None) => {}
            (Err(_), _) => self.failed = true,
        }
        written
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush().inspect_err(|_| self.failed = true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server on this computer that gives `answer` to every request, then stays silent.
    /// Returns its link and how many connections it got.
    fn server(answer: &'static str) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::Read;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let count = std::sync::Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                seen.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || {
                    // Each request here is small and comes in one piece.
                    while stream.read(&mut [0; 4096]).is_ok_and(|n| n > 0) {
                        stream.write_all(answer.as_bytes()).unwrap();
                    }
                });
            }
        });
        (url, count)
    }

    #[test]
    fn a_server_that_goes_silent_is_not_waited_for_without_end() {
        let (url, _) = server("HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhalf");
        let dir = tempfile::tempdir().unwrap();
        let agent = client(Duration::from_millis(200), false);
        match save(agent.get(&url), &dir.path().join("f"), None) {
            Err(Failure::Request(e)) => {
                assert_eq!(classify(&e), Kind::Offline { timed_out: true }, "{e}");
            }
            Err(Failure::Local(e)) => panic!("not a local problem: {e:#}"),
            Ok(()) => panic!("half a file is not a download"),
        }
    }

    #[test]
    fn requests_share_one_connection() {
        let (url, count) =
            server("HTTP/1.1 302 Found\r\nLocation: /x\r\nContent-Length: 0\r\n\r\n");
        let agent = client(SILENCE, false);
        for _ in 0..3 {
            let answer = stay(agent.get(&url)).call().unwrap();
            assert_eq!(answer.status(), 302);
        }
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
    use std::cell::{Cell, RefCell};

    #[test]
    fn what_a_host_makes_wait_for_is_said_once_until_it_answers() {
        assert!(is_news("news.invalid", 1));
        assert!(!is_news("news.invalid", 1));
        assert!(is_news("news.invalid", 2) && is_news("other.invalid", 1));
        is_up("news.invalid");
        assert!(is_news("news.invalid", 1) && !is_news("other.invalid", 1));
    }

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
        let err = download("http://127.0.0.1:1/file", &dir.path().join("f"), None).unwrap_err();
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
            "cannot reach down-one.invalid\ncheck your internet"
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
            "busy.invalid answered 503\nplease try it later"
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
