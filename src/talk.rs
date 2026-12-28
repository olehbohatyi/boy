//! Talking to the user: questions, colour, and paths as the user writes them.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use crate::line;
use crate::stop;

/// Print a warning: something was left out or left alone, and boy goes on. It looks like
/// an error, only yellow.
macro_rules! warn {
    ($($arg:tt)*) => {
        note!("{}", $crate::talk::Color::Yellow.on_stderr(&format!($($arg)*)))
    };
}

/// Print why one program failed while the others go on: an error, in red.
macro_rules! fail {
    ($($arg:tt)*) => {
        note!("{}", $crate::talk::Color::Red.on_stderr(&format!($($arg)*)))
    };
}

/// Print a message on stderr, above the lines that say what boy is doing.
macro_rules! note {
    ($($arg:tt)*) => {
        $crate::line::say($crate::line::Out::Stderr, format!($($arg)*))
    };
}

/// Print a result on stdout, above the lines that say what boy is doing.
macro_rules! done {
    ($($arg:tt)*) => {
        $crate::line::say($crate::line::Out::Stdout, format!($($arg)*))
    };
}

/// A colour for a word on a terminal. In a file or a pipe, and with `NO_COLOR` set, the
/// word stays plain.
#[derive(Clone, Copy)]
pub enum Color {
    Red,
    Green,
    Yellow,
}

impl Color {
    /// A message for stderr with its first line in this colour: what went wrong. The
    /// lines below it, such as what to do, stay plain.
    pub fn on_stderr(self, text: &str) -> String {
        self.head(text, color_stderr())
    }

    fn head(self, text: &str, color: bool) -> String {
        match text.split_once('\n') {
            Some((head, rest)) => format!("{}\n{rest}", self.paint(head, color)),
            None => self.paint(text, color),
        }
    }

    /// `text` in this colour, or as it is without `color`.
    pub fn paint(self, text: &str, color: bool) -> String {
        let code = match self {
            Self::Red => 31,
            Self::Green => 32,
            Self::Yellow => 33,
        };
        if color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }
}

/// Whether what boy prints on stdout gets colours.
pub fn color() -> bool {
    wanted(std::io::stdout().is_terminal())
}

/// `color` for stderr.
pub fn color_stderr() -> bool {
    wanted(std::io::stderr().is_terminal())
}

fn wanted(terminal: bool) -> bool {
    terminal && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

/// An error as the user reads it: what went wrong with its causes on one line, then the
/// phrases of all of them, a line for each. A message has its phrases after the first line
/// break, and nothing before it when it adds only phrases. The cause speaks first, so what
/// to do comes last.
pub fn told(error: &anyhow::Error) -> String {
    let messages: Vec<String> = error.chain().map(|e| e.to_string()).collect();
    let parts = messages
        .iter()
        .map(|m| m.split_once('\n').unwrap_or((m, "")));
    let (heads, phrases): (Vec<&str>, Vec<&str>) = parts.unzip();
    let heads: Vec<&str> = heads.into_iter().filter(|head| !head.is_empty()).collect();
    let mut lines = vec![heads.join(": ")];
    for block in phrases.into_iter().rev() {
        // Said by the cause already.
        if !block.lines().all(|line| lines.iter().any(|l| l == line)) {
            lines.extend(block.lines().map(String::from));
        }
    }
    if lines[0].is_empty() {
        lines.remove(0);
    }
    lines.join("\n")
}

/// Print without panicking when the reader is gone (`boy s | head`).
pub fn print(text: &str) {
    let _ = std::io::stdout().write_all(text.as_bytes());
}

/// A path as the user writes it: `~/...` inside the user's home.
pub fn show(path: &Path) -> String {
    tilde(path, std::env::var_os("HOME").map(PathBuf::from).as_deref())
}

fn tilde(path: &Path, home: Option<&Path>) -> String {
    let inside = home
        .filter(|home| home.is_absolute())
        .and_then(|home| path.strip_prefix(home).ok());
    match inside {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// A line of input; `None` when there is none, or on Ctrl+C. `BufRead::read_line` would
/// go on waiting after Ctrl+C.
fn read_line(input: &mut impl BufRead) -> Option<String> {
    let mut line = Vec::new();
    loop {
        let part = match input.fill_buf() {
            Ok(part) => part,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted && !stop::asked() => continue,
            Err(_) => return None,
        };
        let end = part.iter().position(|b| *b == b'\n');
        let used = end.map_or(part.len(), |end| end + 1);
        line.extend_from_slice(&part[..used]);
        input.consume(used);
        if end.is_some() || used == 0 {
            break;
        }
    }
    (!line.is_empty()).then(|| String::from_utf8_lossy(&line).into_owned())
}

/// Ask a yes/no question. An empty answer means `default`; no answer at all (closed
/// input) always means no, so a script never says yes by accident.
pub fn ask(question: &str, default: bool, input: &mut impl BufRead) -> bool {
    let _quiet = line::quiet();
    eprint!("{question}");
    match read_line(input) {
        None => {
            eprintln!();
            false
        }
        Some(line) => match line.trim().to_lowercase().as_str() {
            "" => default,
            "y" | "yes" => true,
            _ => false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_in_the_home_folder_starts_with_a_tilde() {
        let home = Some(Path::new("/Users/me"));
        let shown = |path: &str| tilde(Path::new(path), home);
        assert_eq!(shown("/Users/me/.boy"), "~/.boy");
        assert_eq!(shown("/Users/me"), "~");
        assert_eq!(shown("/Users/me2/.boy"), "/Users/me2/.boy");
        assert_eq!(shown("bin/jq"), "bin/jq");
        assert_eq!(tilde(Path::new("/x"), None), "/x");
        assert_eq!(tilde(Path::new("/x"), Some(Path::new(""))), "/x");
    }

    #[test]
    fn an_error_is_one_line_with_its_phrases_below() {
        use anyhow::anyhow;
        assert_eq!(told(&anyhow!("disk full")), "disk full");
        // The cause speaks first, and nothing is said twice.
        let error = anyhow!("no answer\nthe file is damaged")
            .context("\nthe file is damaged")
            .context("cannot open\nmove it, then retry");
        assert_eq!(
            told(&error),
            "cannot open: no answer\nthe file is damaged\nmove it, then retry"
        );
        // Only phrases.
        let error = anyhow!("\nsignatures mismatch\nthe old app is kept");
        assert_eq!(told(&error), "signatures mismatch\nthe old app is kept");
        assert_eq!(
            told(&error.context("cannot accept zed")),
            "cannot accept zed\nsignatures mismatch\nthe old app is kept"
        );
    }

    #[test]
    fn colour_only_when_wanted() {
        assert_eq!(Color::Green.paint("1.8.2", false), "1.8.2");
        assert_eq!(Color::Green.paint("1.8.2", true), "\x1b[32m1.8.2\x1b[0m");
    }

    #[test]
    fn only_the_first_line_of_an_error_is_coloured() {
        let said = "jq is not inserted\nboy l to see others";
        assert_eq!(Color::Red.head(said, false), said);
        assert_eq!(
            Color::Red.head(said, true),
            "\x1b[31mjq is not inserted\x1b[0m\nboy l to see others"
        );
        assert_eq!(
            Color::Red.head("disk full", true),
            "\x1b[31mdisk full\x1b[0m"
        );
    }

    #[test]
    fn an_empty_answer_is_the_default_and_closed_input_is_no() {
        for default in [true, false] {
            assert_eq!(ask("? ", default, &mut "\n".as_bytes()), default);
            assert!(ask("? ", default, &mut "Y\n".as_bytes()));
            assert!(ask("? ", default, &mut "yes\n".as_bytes()));
            assert!(!ask("? ", default, &mut "n\n".as_bytes()));
            assert!(!ask("? ", default, &mut "no\n".as_bytes()));
            assert!(!ask("? ", default, &mut "".as_bytes()), "closed input");
        }
    }
}
