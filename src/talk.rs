//! Questions to the user.

use std::io::BufRead;

/// Ask a yes/no question. An empty answer means `default`; no answer at all (closed
/// input) always means no, so a script never says yes by accident.
pub fn ask(question: &str, default: bool, input: &mut impl BufRead) -> bool {
    eprint!("{question}");
    let mut line = String::new();
    match input.read_line(&mut line) {
        Ok(0) | Err(_) => {
            eprintln!();
            false
        }
        Ok(_) => match line.trim().to_lowercase().as_str() {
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
