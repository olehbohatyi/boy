//! One line on the terminal that says what boy is doing now: a bar while a file comes
//! down, a word for the other slow steps. It is drawn over itself and gone when the step
//! ends, so only results stay on the screen. Without a terminal nothing is drawn.

use std::io::{IsTerminal, Write};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::talk::Color;

/// How often the bar is drawn. A file that is here sooner gets no bar at all.
const PAUSE: Duration = Duration::from_millis(100);

/// The characters of the bar.
const WIDTH: usize = 20;

/// Whether there is a terminal that can draw a line over itself. Tests draw nothing.
static WANTED: LazyLock<bool> = LazyLock::new(|| {
    !cfg!(test)
        && std::io::stderr().is_terminal()
        && std::env::var_os("TERM").is_some_and(|t| t != "dumb")
});

/// Whether a line is on the screen now.
static SHOWN: AtomicBool = AtomicBool::new(false);

fn draw(text: &str) {
    if *WANTED {
        // Back to the start, clear, and no wrapping while the text is written: a window
        // that is too narrow cuts the line and does not break it into two.
        eprint!("\r\x1b[K\x1b[?7l{text}\x1b[?7h");
        let _ = std::io::stderr().flush();
        SHOWN.store(true, Ordering::Relaxed);
    }
}

/// Take the line off the screen, if there is one, so that a message can be printed.
pub fn clear() {
    if SHOWN.swap(false, Ordering::Relaxed) {
        eprint!("\r\x1b[K");
        let _ = std::io::stderr().flush();
    }
}

/// A step with a word for it, such as `zed 1.33.0  copying`, until it is dropped.
#[must_use]
pub struct Step(());

impl Step {
    pub fn new(title: &str, word: &str) -> Self {
        draw(&format!("{title}  {word}"));
        Self(())
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        clear();
    }
}

/// The bar of one download, until it is dropped.
pub struct Bar<'a> {
    title: &'a str,
    /// The size of the file, if the server said it.
    total: Option<u64>,
    done: u64,
    start: Instant,
    drawn: Instant,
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
        }
    }

    /// `bytes` more have come.
    pub fn add(&mut self, bytes: usize) {
        self.done += bytes as u64;
        if self.drawn.elapsed() >= PAUSE {
            self.drawn = Instant::now();
            let color = crate::talk::color_stderr();
            draw(&render(
                self.title,
                self.done,
                self.total,
                self.start.elapsed(),
                color,
            ));
        }
    }
}

impl Drop for Bar<'_> {
    fn drop(&mut self) {
        clear();
    }
}

/// The bar as text; without the size of the file only what has come so far:
///
/// ```text
/// zed 1.33.0  ━━━━━━━━━━━━────────   62%   74 / 119 MB  8.2 MB/s
/// zed 1.33.0  74 MB  8.2 MB/s
/// ```
fn render(title: &str, done: u64, total: Option<u64>, time: Duration, color: bool) -> String {
    let speed = megabytes(done as f64 / time.as_secs_f64().max(0.001));
    let done_mb = megabytes(done as f64);
    let Some(total) = total.filter(|total| *total > 0) else {
        return format!("{title}  {done_mb} MB  {speed} MB/s");
    };
    // More than was said, such as of a file the server packed: the bar stays full.
    let part = (done as f64 / total as f64).min(1.0);
    let full = (part * WIDTH as f64) as usize;
    let percent = (part * 100.0) as u32;
    let total = megabytes(total as f64);
    format!(
        "{title}  {}{}  {percent:>3}%  {done_mb:>width$} / {total} MB  {speed} MB/s",
        Color::Green.paint(&"━".repeat(full), color),
        "─".repeat(WIDTH - full),
        // As wide as `9.9` at least, so that the line does not jump.
        width = total.len().max(3),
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

    fn plain(done: u64, total: Option<u64>) -> String {
        render("zed 1.33.0", done, total, Duration::from_secs(10), false)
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
