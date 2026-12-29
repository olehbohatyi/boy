//! A fake web for tests: prepared answers instead of the network, for the thread of one
//! test and the threads it starts (`share`, `join`). Compiled only into tests. Everything
//! in `http.rs` around a request (tries, what a failure means, writing the file) is the
//! real code.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};
use ureq::http::{Request, Response};
use ureq::middleware::MiddlewareNext;
use ureq::{Body, SendBody};

/// What the fake web answers for one link.
#[derive(Clone)]
pub enum Reply {
    Data(Vec<u8>),
    /// A redirect, given to the caller and not followed.
    Moved(String),
    Status(u16),
    /// The connection breaks after these bytes. After all the tries the host counts as
    /// down in the whole test run, so use a host no other test has.
    Cut(Vec<u8>),
    /// The host does not exist. It counts as down like after `Cut`.
    Gone,
}

#[derive(Default)]
pub struct State {
    replies: HashMap<String, Reply>,
    asked: Vec<String>,
}

thread_local! {
    static WEB: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

/// A fake web that several threads ask.
pub type Shared = Arc<Mutex<State>>;

/// The fake web of this thread, for a thread that it starts.
pub fn share() -> Option<Shared> {
    WEB.with_borrow(Clone::clone)
}

/// Use the fake web that another thread shared.
pub fn join(web: Option<Shared>) {
    WEB.set(web);
}

fn with<T>(step: impl FnOnce(&mut State) -> T) -> T {
    let web = share().expect("the fake web is on");
    let mut state = web.lock().unwrap();
    step(&mut state)
}

/// Whether this thread has a fake web.
pub fn is_on() -> bool {
    WEB.with_borrow(Option::is_some)
}

/// Answers a request from the fake web; without one it goes on to the network.
pub fn answer(
    request: Request<SendBody>,
    next: MiddlewareNext,
) -> Result<Response<Body>, ureq::Error> {
    if !is_on() {
        return next.handle(request);
    }
    let url = request.uri().to_string();
    let seen = request.headers().get("if-none-match").cloned();
    // The real check comes later, on the way to the network.
    assert!(url.starts_with("https://"), "not https: {url}");
    let reply = with(|web| {
        web.asked.push(url.clone());
        web.replies.get(&url).cloned()
    });
    let respond = |status: u16, body: Body| Ok(Response::builder().status(status).body(body)?);
    match reply.unwrap_or_else(|| panic!("the fake web has no answer for {url}")) {
        // Like GitHub, the mark of a file goes by what is in it.
        Reply::Data(data) => {
            let mark = format!("\"{}\"", hex(&data));
            if seen.is_some_and(|seen| seen == mark.as_str()) {
                return respond(304, Body::builder().data(""));
            }
            Ok(Response::builder()
                .header("etag", mark)
                .body(Body::builder().data(data))?)
        }
        Reply::Moved(to) => Ok(Response::builder()
            .status(302)
            .header("location", to)
            .body(Body::builder().data(""))?),
        Reply::Status(code) if code >= 400 => Err(ureq::Error::StatusCode(code)),
        Reply::Status(code) => respond(code, Body::builder().data("")),
        Reply::Cut(data) => respond(200, Body::builder().reader(Cursor::new(data).chain(Broken))),
        Reply::Gone => Err(ureq::Error::HostNotFound),
    }
}

/// The SHA-256 of `data`.
fn hex(data: &[u8]) -> String {
    let sum = Sha256::digest(data);
    sum.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The end of a connection that broke.
struct Broken;

impl Read for Broken {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::ConnectionReset.into())
    }
}

/// The fake web of this thread, until it is dropped. A link without an answer panics.
pub struct Web(());

impl Web {
    pub fn new() -> Self {
        WEB.set(Some(Shared::default()));
        Self(())
    }

    /// Answer `url` with `reply` from now on.
    pub fn on(&self, url: &str, reply: Reply) {
        with(|web| web.replies.insert(url.to_string(), reply));
    }

    /// How many times `url` was asked for.
    pub fn asked(&self, url: &str) -> usize {
        with(|web| web.asked.iter().filter(|asked| *asked == url).count())
    }

    /// Release `version` of the program that `definition(name)` describes and make it the
    /// latest: its command is a file that holds `<name> <version>`.
    pub fn release(&self, name: &str, version: &str) {
        let tag = format!("https://github.com/fake/{name}/releases/tag/{version}");
        self.on(&tag, Reply::Status(200));
        self.on(
            &format!("https://github.com/fake/{name}/releases/latest"),
            Reply::Moved(tag),
        );
        let archive = tar_gz(&[(name, &format!("{name} {version}"))]);
        self.file(name, version, archive);
    }

    /// The release file of `version` holds `data`, and its checksum fits.
    pub fn file(&self, name: &str, version: &str, data: Vec<u8>) {
        let sum = hex(&data);
        let sums = format!("{sum}  {name}-{version}.tar.gz\n");
        self.on(&file_url(name, version), Reply::Data(data));
        self.on(&sums_url(name, version), Reply::Data(sums.into_bytes()));
    }

    /// The registry holds the definitions of `names`.
    pub fn registry(&self, names: &[&str]) {
        let files: Vec<_> = names
            .iter()
            .map(|name| (format!("boy-main/defs/{name}.toml"), definition(name)))
            .collect();
        let files: Vec<_> = files.iter().map(|(p, t)| (&**p, &**t)).collect();
        self.on(crate::sync::ARCHIVE, Reply::Data(tar_gz(&files)));
    }
}

impl Drop for Web {
    fn drop(&mut self) {
        WEB.set(None);
    }
}

/// A program with a release file and checksums on a host of its own, `<name>.invalid`.
pub fn definition(name: &str) -> String {
    let file = format!("{{ file = \"{name}-{{version}}.tar.gz\", path = \"{name}\" }}");
    format!(
        "[main]\nname = \"{name}\"\ninfo = \"x\"\nrepo = \"fake/{name}\"\n\
         tags = \"{{version}}\"\nbins = [\"{name}\"]\nsums = \"SHA256SUMS\"\n\
         site = \"https://{name}.invalid/{{version}}/{{file}}\"\n\
         [plat]\nmacos-amd64 = {file}\nmacos-arm64 = {file}\n"
    )
}

/// The link of the release file of `version`.
pub fn file_url(name: &str, version: &str) -> String {
    format!("https://{name}.invalid/{version}/{name}-{version}.tar.gz")
}

/// The link of the checksum file of `version`.
pub fn sums_url(name: &str, version: &str) -> String {
    format!("https://{name}.invalid/{version}/SHA256SUMS")
}

/// A `.tar.gz` with these files: path and content.
pub fn tar_gz(files: &[(&str, &str)]) -> Vec<u8> {
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        Default::default(),
    ));
    for (path, text) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len() as u64);
        header.set_mode(0o644);
        tar.append_data(&mut header, path, text.as_bytes()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

/// Everything below `dir`: each path with the target of a link or the content of a file.
/// Equal before and after a command, nothing was changed or left behind.
pub fn contents(dir: &Path) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let kind = std::fs::symlink_metadata(&path).unwrap().file_type();
        let held = if kind.is_symlink() {
            format!("-> {}", std::fs::read_link(&path).unwrap().display())
        } else if kind.is_dir() {
            found.extend(contents(&path));
            "folder".to_string()
        } else {
            String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned()
        };
        found.insert(path.display().to_string(), held);
    }
    found
}
