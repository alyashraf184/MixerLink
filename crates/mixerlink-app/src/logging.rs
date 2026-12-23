//! The log file: one per day, seven at most, without personal details.

use crate::LogLevel;
use mixerlink_scanner::redact::Redactor;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use tracing_appender::non_blocking::{NonBlocking, NonBlockingBuilder, WorkerGuard};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

const PREFIX: &str = "mixerlink";
const MAX_FILES: usize = 7;
const MAX_WAITING_LINES: usize = 10_000;
const MAX_TAIL_BYTES: u64 = 256 * 1024;

/// Removes names, folders and room codes before a line reaches the disk.
#[derive(Clone)]
struct Redacting {
    to: NonBlocking,
    redactor: Redactor,
}

impl Write for Redacting {
    /// tracing hands over one complete line per call.
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        let clean = self.redactor.redact_text(&String::from_utf8_lossy(line));
        self.to.write_all(clean.as_bytes())?;
        Ok(line.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

impl<'a> MakeWriter<'a> for Redacting {
    type Writer = Self;
    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

/// Starts writing the log. Lines are written as long as the guard lives. `None` if there is
/// no log, e.g. because this program already has one; MixerLink works without.
pub(crate) fn start(dir: &Path, level: LogLevel) -> Option<WorkerGuard> {
    let file = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(PREFIX)
        .filename_suffix("log")
        .max_log_files(MAX_FILES)
        .build(dir)
        .ok()?;
    let (to, guard) = NonBlockingBuilder::default()
        .buffered_lines_limit(MAX_WAITING_LINES)
        .finish(file);
    let level = level.as_str();
    // Other people's crates only report trouble: their details could contain anything.
    let ours = [
        "app",
        "net",
        "sync",
        "fl_bridge",
        "store",
        "assets",
        "scanner",
        "crypto",
        "ui",
        "cli",
    ];
    let filter = ours.iter().fold(String::from("warn"), |all, name| {
        format!("{all},mixerlink_{name}={level}")
    });
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new(filter))
        .with_ansi(false)
        .with_writer(Redacting {
            to,
            redactor: Redactor::system(),
        })
        .try_init()
        .ok()?;
    Some(guard)
}

/// The end of the newest log files, oldest line first. Blocks.
pub(crate) fn last_lines(dir: &Path, max_lines: usize) -> Vec<String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            name.starts_with(PREFIX) && name.ends_with(".log")
        })
        .collect();
    // The date is part of the name, so this is also the order in time.
    files.sort();
    let mut lines: Vec<String> = Vec::new();
    for path in files.iter().rev() {
        let missing = max_lines.saturating_sub(lines.len());
        if missing == 0 {
            break;
        }
        let Ok(text) = read_end(path) else { continue };
        let all: Vec<String> = text.lines().map(str::to_owned).collect();
        let skip = all.len().saturating_sub(missing);
        lines.splice(0..0, all.into_iter().skip(skip));
    }
    lines
}

fn read_end(path: &Path) -> io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(MAX_TAIL_BYTES)))?;
    let mut bytes = Vec::new();
    file.take(MAX_TAIL_BYTES).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_lines_come_from_the_newest_files() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write("mixerlink.2026-01-01.log", "a\nb\n");
        write("mixerlink.2026-01-02.log", "c\nd\n");
        write("other.txt", "x\n");
        assert_eq!(last_lines(dir.path(), 3), ["b", "c", "d"]);
        assert_eq!(last_lines(dir.path(), 1), ["d"]);
        assert!(last_lines(&dir.path().join("missing"), 3).is_empty());
    }
}
