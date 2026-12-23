//! Printing. Names, notes and file contents come from other people; without cleaning, they
//! could contain codes that move the cursor or hide text in the terminal.

use mixerlink_proto::text::is_forbidden_char;
use std::io::Write;

/// Replaces everything that is not plain visible text. Line breaks and tabs stay.
pub fn clean(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            c if is_forbidden_char(c) => '\u{FFFD}',
            c => c,
        })
        .collect()
}

/// Prints one line. A closed output (such as `| head`) is not an error.
pub fn say(text: &str) {
    let _ = writeln!(std::io::stdout(), "{}", clean(text));
}

/// Prints a question without a line break after it.
pub fn ask(text: &str) {
    let mut out = std::io::stdout();
    let _ = write!(out, "{}", clean(text));
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_codes_are_defused() {
        let evil = "a\u{1b}[2Jb\u{202e}c\r\nd\te";
        assert_eq!(clean(evil), "a\u{FFFD}[2Jb\u{FFFD}c\u{FFFD}\nd\te");
    }
}
