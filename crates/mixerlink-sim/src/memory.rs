//! How much memory this program uses, asked from Windows' own `tasklist`.
//!
//! The direct Windows call would need `unsafe` code, which this project forbids.

use std::path::PathBuf;
use std::process::Command;

/// Memory in use in KiB, or `None` when Windows did not answer.
pub(crate) fn used_kib() -> Option<u64> {
    // The full path, so that no other `tasklist` in the search path can be started.
    let windows = std::env::var_os("SystemRoot")?;
    let tool = PathBuf::from(windows).join(r"System32\tasklist.exe");
    let filter = format!("PID eq {}", std::process::id());
    let output = Command::new(tool)
        .args(["/FI", &filter, "/FO", "CSV", "/NH"])
        .output()
        .ok()?;
    parse(&String::from_utf8_lossy(&output.stdout))
}

/// Same, without blocking the async tasks.
pub(crate) async fn used_kib_async() -> Option<u64> {
    tokio::task::spawn_blocking(used_kib).await.ok().flatten()
}

/// The last column looks like `"12,345 K"`; the separator depends on the language.
fn parse(line: &str) -> Option<u64> {
    let column = line.trim().trim_end_matches('"').rsplit("\",\"").next()?;
    let digits: String = column.chars().filter(char::is_ascii_digit).collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_last_column() {
        let line = "\"sim.exe\",\"4242\",\"Console\",\"1\",\"12,345 K\"\r\n";
        assert_eq!(parse(line), Some(12_345));
        assert_eq!(
            parse("\"sim.exe\",\"1\",\"Konsole\",\"1\",\"1.234 K\""),
            Some(1_234)
        );
        assert_eq!(parse("INFO: No tasks"), None);
    }

    #[test]
    fn this_program_uses_some_memory() {
        assert!(used_kib().is_some_and(|kib| kib > 100));
    }
}
