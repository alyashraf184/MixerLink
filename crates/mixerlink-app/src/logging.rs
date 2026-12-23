//! The log file: one per day with a maximum size, seven at most, without personal details.

use crate::LogLevel;
use mixerlink_scanner::redact::Redactor;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing_appender::non_blocking::{NonBlocking, NonBlockingBuilder, WorkerGuard};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

const PREFIX: &str = "mixerlink";
const MAX_FILES: usize = 7;
/// Others can cause log lines, so a full day must not fill the disk.
const MAX_BYTES_PER_DAY: u64 = 20 * 1024 * 1024;
const MAX_WAITING_LINES: usize = 10_000;
const MAX_TAIL_BYTES: u64 = 256 * 1024;

/// Stops writing when today's file is full and goes on the next day.
struct Limited<W> {
    to: W,
    max: u64,
    day: u64,
    written: u64,
    full: bool,
}

/// Days since 1970 in UTC, which is also when the log changes to a new file.
fn today() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_secs() / 86_400
}

impl<W: Write> Limited<W> {
    fn write_on(&mut self, day: u64, line: &[u8]) -> io::Result<()> {
        if day != self.day {
            self.day = day;
            self.written = 0;
            self.full = false;
        }
        if self.full {
            return Ok(());
        }
        let length = u64::try_from(line.len()).unwrap_or(u64::MAX);
        self.written = self.written.saturating_add(length);
        if self.written > self.max {
            self.full = true;
            return self
                .to
                .write_all(b"The log is full for today. It goes on tomorrow (UTC).\n");
        }
        self.to.write_all(line)
    }
}

impl<W: Write> Write for Limited<W> {
    /// The writer thread hands over one complete line per call.
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        self.write_on(today(), line)?;
        Ok(line.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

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
    // MixerLink may have written today's file before.
    let written = log_files(dir)
        .last()
        .and_then(|newest| std::fs::metadata(newest).ok())
        .map_or(0, |data| data.len());
    let file = Limited {
        to: file,
        max: MAX_BYTES_PER_DAY,
        day: today(),
        written,
        full: false,
    };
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

/// Oldest first.
fn log_files(dir: &Path) -> Vec<PathBuf> {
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
    files
}

/// The end of the newest log files, oldest line first. Blocks.
pub(crate) fn last_lines(dir: &Path, max_lines: usize) -> Vec<String> {
    let files = log_files(dir);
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

    /// SA-19: whatever others cause, one day never fills the disk.
    #[test]
    fn a_day_has_a_maximum_size() {
        let mut log = Limited {
            to: Vec::new(),
            max: 100,
            day: 1,
            written: 60,
            full: false,
        };
        for _ in 0..1_000 {
            log.write_on(1, b"ten bytes\n").unwrap();
        }
        let text = String::from_utf8(log.to.clone()).unwrap();
        assert_eq!(text.matches("ten bytes").count(), 4);
        assert_eq!(text.matches("The log is full").count(), 1);
        log.write_on(2, b"next day\n").unwrap();
        assert!(log.to.ends_with(b"next day\n"));
    }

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
