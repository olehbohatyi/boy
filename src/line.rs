//! The lines at the bottom of the terminal that say what boy is doing now: a bar for each
//! file that comes down, a word for the other slow steps. They are drawn over themselves,
//! and each goes when its step ends, so only results stay on the screen. Without a terminal
//! nothing is drawn. Files come down in several threads, so whatever is printed meanwhile
//! goes through `say`, and a question through `quiet`.

use std::borrow::Cow;
use std::io::{IsTerminal, Write};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::talk::Color;

/// How often a bar is drawn. A file that is here sooner gets no bar at all.
const PAUSE: Duration = Duration::from_millis(100);

/// The characters of the bar.
const WIDTH: usize = 20;

/// Whether there is a terminal that can draw a line over itself. Tests draw nothing.
static WANTED: LazyLock<bool> = LazyLock::new(|| {
    !cfg!(test)
        && std::io::stderr().is_terminal()
        && std::env::var_os("TERM").is_some_and(|t| t != "dumb")
});

static BOARD: Mutex<Board> = Mutex::new(Board {
    lines: Vec::new(),
    last: 0,
    rows: 0,
    quiet: 0,
    unsaid: Vec::new(),
});

/// What is on the screen below the results.
struct Board {
    /// The steps that run now, the oldest first.
    lines: Vec<Line>,
    /// The number of the newest line.
    last: usize,
    /// How many rows are drawn now.
    rows: usize,
    /// While this is not 0, a question is open: nothing is drawn or said.
    quiet: usize,
    /// What was to be said meanwhile.
    unsaid: Vec<(Out, String)>,
}

struct Line {
    id: usize,
    /// The program and its version, such as `zed 1.33.0`.
    title: String,
    state: State,
}

enum State {
    Word(Cow<'static, str>),
    Load {
        done: u64,
        /// The size of the file, if the server said it.
        total: Option<u64>,
        time: Duration,
    },
}

/// Where a message goes.
#[derive(Clone, Copy)]
pub enum Out {
    Stdout,
    Stderr,
}

impl Out {
    fn print(self, text: &str) {
        match self {
            Self::Stdout => println!("{text}"),
            Self::Stderr => eprintln!("{text}"),
        }
    }
}

fn board() -> MutexGuard<'static, Board> {
    BOARD.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Board {
    fn add(&mut self, title: &str, state: State) -> usize {
        self.last += 1;
        self.lines.push(Line {
            id: self.last,
            title: title.to_string(),
            state,
        });
        self.draw();
        self.last
    }

    fn remove(&mut self, id: usize) {
        self.lines.retain(|line| line.id != id);
        self.draw();
    }

    /// Draw all lines over the ones that are on the screen.
    fn draw(&mut self) {
        if !*WANTED || self.quiet > 0 {
            return;
        }
        let rows = render(&self.lines, crate::talk::color_stderr());
        if rows.is_empty() {
            self.erase();
            return;
        }
        // No wrapping while the text is written: a window that is too narrow cuts a line
        // and does not break it into two. What is left below is cleared.
        eprint!(
            "{}\x1b[?7l{}\x1b[J\x1b[?7h",
            self.top(),
            rows.join("\x1b[K\n")
        );
        let _ = std::io::stderr().flush();
        self.rows = rows.len();
    }

    /// Take the lines off the screen, so that something can be printed in their place.
    fn erase(&mut self) {
        if self.rows > 0 {
            eprint!("{}\x1b[J", self.top());
            let _ = std::io::stderr().flush();
            self.rows = 0;
        }
    }

    /// Back to the start of the first row.
    fn top(&self) -> String {
        match self.rows {
            0 | 1 => "\r".to_string(),
            rows => format!("\r\x1b[{}A", rows - 1),
        }
    }
}

/// Print a message above the lines, or after the question that is open.
pub fn say(out: Out, text: String) {
    let mut board = board();
    if board.quiet > 0 {
        board.unsaid.push((out, text));
        return;
    }
    board.erase();
    out.print(&text);
    board.draw();
}

/// Take the lines off the screen until the result is dropped: the terminal belongs to a
/// question. What other threads say meanwhile comes after it.
pub fn quiet() -> Quiet {
    let mut board = board();
    board.erase();
    board.quiet += 1;
    Quiet(())
}

/// Take the lines off the screen for good: boy ends, but a thread may not know it yet.
pub fn close() {
    std::mem::forget(quiet());
}

#[must_use]
pub struct Quiet(());

impl Drop for Quiet {
    fn drop(&mut self) {
        let mut board = board();
        board.quiet -= 1;
        if board.quiet == 0 {
            for (out, text) in std::mem::take(&mut board.unsaid) {
                out.print(&text);
            }
            board.draw();
        }
    }
}

/// A step with a word for it, such as `zed 1.33.0  copying`, until it is dropped.
#[must_use]
pub struct Step(usize);

impl Step {
    pub fn new(title: &str, word: impl Into<Cow<'static, str>>) -> Self {
        Self(board().add(title, State::Word(word.into())))
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        board().remove(self.0);
    }
}

/// The bar of one download, until it is dropped.
pub struct Bar<'a> {
    title: &'a str,
    total: Option<u64>,
    done: u64,
    start: Instant,
    drawn: Instant,
    /// Its line, once there is one.
    line: Option<usize>,
}

impl<'a> Bar<'a> {
    pub fn new(title: &'a str, total: Option<u64>) -> Self {
        let now = Instant::now();
        Self {
            title,
            total,
            done: 0,
            start: now,
            drawn: now,
            line: None,
        }
    }

    /// `bytes` more have come.
    pub fn add(&mut self, bytes: usize) {
        self.done += bytes as u64;
        if self.drawn.elapsed() < PAUSE {
            return;
        }
        self.drawn = Instant::now();
        let state = State::Load {
            done: self.done,
            total: self.total,
            time: self.start.elapsed(),
        };
        let mut board = board();
        match self.line {
            None => self.line = Some(board.add(self.title, state)),
            Some(id) => {
                if let Some(line) = board.lines.iter_mut().find(|line| line.id == id) {
                    line.state = state;
                }
                board.draw();
            }
        }
    }
}

impl Drop for Bar<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.line {
            board().remove(id);
        }
    }
}

/// The lines as text, names and sizes in columns. Of two steps of one program, such as the
/// check inside a copy, only the newer is shown. Without the size of a file there is no
/// bar, only what has come so far:
///
/// ```text
/// zed 1.33.0  ━━━━━━━━━━━━────────   62%   74 / 119 MB  8.2 MB/s
/// jq 1.8.2    0.3 MB  2.1 MB/s
/// uv 0.14.0   unpacking
/// ```
fn render(lines: &[Line], color: bool) -> Vec<String> {
    let shown: Vec<&Line> = lines
        .iter()
        .enumerate()
        .filter(|(at, line)| !lines[at + 1..].iter().any(|l| l.title == line.title))
        .map(|(_, line)| line)
        .collect();
    let widest = |width: fn(&Line) -> usize| shown.iter().map(|l| width(l)).max().unwrap_or(0);
    let name = widest(|line| line.title.chars().count());
    let size = widest(|line| match line.state {
        State::Load { total: Some(t), .. } => megabytes(t as f64).len(),
        _ => 0,
    });
    shown
        .iter()
        .map(|line| {
            let what = match &line.state {
                State::Word(word) => word.to_string(),
                State::Load { done, total, time } => bar(*done, *total, *time, size, color),
            };
            format!("{:<name$}  {what}", line.title)
        })
        .collect()
}

/// One bar; `size` is the length of the longest size.
fn bar(done: u64, total: Option<u64>, time: Duration, size: usize, color: bool) -> String {
    let speed = megabytes(done as f64 / time.as_secs_f64().max(0.001));
    let done_mb = megabytes(done as f64);
    let Some(total) = total.filter(|total| *total > 0) else {
        return format!("{done_mb} MB  {speed} MB/s");
    };
    // More than was said, such as of a file the server packed: the bar stays full.
    let part = (done as f64 / total as f64).min(1.0);
    let full = (part * WIDTH as f64) as usize;
    let percent = (part * 100.0) as u32;
    // As wide as `9.9` at least, so that the line does not jump.
    let first = size.max(3);
    let sizes = format!("{done_mb:>first$} / {} MB", megabytes(total as f64));
    format!(
        "{}{}  {percent:>3}%  {sizes:<width$}  {speed} MB/s",
        Color::Green.paint(&"━".repeat(full), color),
        "─".repeat(WIDTH - full),
        width = first + size + " /  MB".len(),
    )
}

/// `0.4`, `8.2`, `119`: one digit after the point only for small numbers.
fn megabytes(bytes: f64) -> String {
    let mb = bytes / (1024.0 * 1024.0);
    if mb < 9.95 {
        format!("{mb:.1}")
    } else {
        format!("{mb:.0}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1024 * 1024;

    fn line(title: &str, state: State) -> Line {
        Line {
            id: 0,
            title: title.into(),
            state,
        }
    }

    fn load(title: &str, done: u64, total: Option<u64>) -> Line {
        let time = Duration::from_secs(10);
        line(title, State::Load { done, total, time })
    }

    fn plain(done: u64, total: Option<u64>) -> String {
        render(&[load("zed 1.33.0", done, total)], false).remove(0)
    }

    #[test]
    fn several_lines_stand_in_columns() {
        let lines = [
            load("bun 1.5.0", 15 * MB, Some(25 * MB)),
            load("uv 0.14.0", 6 * MB, Some(20 * MB)),
            load("gh 2.108.0", 60 * MB, Some(119 * MB)),
            load("x 1", 3 * MB, None),
            line("jq 1.8.2", State::Word("unpacking".into())),
        ];
        assert_eq!(
            render(&lines, false),
            [
                "bun 1.5.0   ━━━━━━━━━━━━────────   60%   15 / 25 MB   1.5 MB/s",
                "uv 0.14.0   ━━━━━━──────────────   30%  6.0 / 20 MB   0.6 MB/s",
                "gh 2.108.0  ━━━━━━━━━━──────────   50%   60 / 119 MB  6.0 MB/s",
                "x 1         3.0 MB  0.3 MB/s",
                "jq 1.8.2    unpacking",
            ]
        );
    }

    #[test]
    fn of_two_steps_of_one_program_the_newer_is_shown() {
        let steps = ["copying", "checking"].map(|word| line("zed 1.0", State::Word(word.into())));
        assert_eq!(render(&steps, false), ["zed 1.0  checking"]);
        assert_eq!(render(&steps[..1], false), ["zed 1.0  copying"]);
    }

    /// Of the whole board, because the tests share one: a question holds what is said.
    #[test]
    fn what_is_said_during_a_question_waits_for_its_end() {
        let open = quiet();
        say(Out::Stderr, "later".into());
        let waits = || board().unsaid.iter().any(|(_, text)| text == "later");
        assert!(waits());
        drop(open);
        // Another test may have a question open now.
        while board().quiet > 0 {
            std::thread::yield_now();
        }
        assert!(!waits());
    }

    #[test]
    fn a_bar_with_percent_size_and_speed() {
        assert_eq!(
            plain(74 * MB, Some(119 * MB)),
            "zed 1.33.0  ━━━━━━━━━━━━────────   62%   74 / 119 MB  7.4 MB/s"
        );
        assert_eq!(
            plain(0, Some(MB / 2)),
            "zed 1.33.0  ────────────────────    0%  0.0 / 0.5 MB  0.0 MB/s"
        );
    }

    #[test]
    fn a_bar_never_gets_longer_than_full() {
        assert_eq!(
            plain(30 * MB, Some(20 * MB)),
            "zed 1.33.0  ━━━━━━━━━━━━━━━━━━━━  100%   30 / 20 MB  3.0 MB/s"
        );
    }

    #[test]
    fn without_a_size_there_is_no_bar() {
        assert_eq!(plain(74 * MB, None), "zed 1.33.0  74 MB  7.4 MB/s");
        assert_eq!(plain(74 * MB, Some(0)), "zed 1.33.0  74 MB  7.4 MB/s");
    }
}
