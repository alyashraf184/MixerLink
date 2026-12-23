//! Two real programs on this PC, controlled through their input and output.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;
use tempfile::TempDir;

const PATIENCE: Duration = Duration::from_secs(30);

struct Program {
    child: Child,
    input: Option<ChildStdin>,
    lines: Receiver<String>,
    seen: String,
    _data: TempDir,
}

impl Program {
    fn start(arguments: &[&str], code: Option<&str>) -> Self {
        let data = tempfile::tempdir().unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_mixerlink-cli"));
        command
            .args(arguments)
            .env("MIXERLINK_DATA_DIR", data.path())
            .env("MIXERLINK_DISABLE_MDNS", "1")
            .env_remove("MIXERLINK_CODE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if let Some(code) = code {
            command.env("MIXERLINK_CODE", code);
        }
        let mut child = command.spawn().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                let _ = sender.send(line);
            }
        });
        Self {
            input: child.stdin.take(),
            child,
            lines,
            seen: String::new(),
            _data: data,
        }
    }

    /// The first new line that contains `text`.
    #[track_caller]
    fn line(&mut self, text: &str) -> String {
        loop {
            let Ok(line) = self.lines.recv_timeout(PATIENCE) else {
                panic!("'{text}' did not appear in:\n{}", self.seen);
            };
            self.seen.push_str(&line);
            self.seen.push('\n');
            if line.contains(text) {
                return line;
            }
        }
    }

    fn type_line(&mut self, line: &str) {
        writeln!(self.input.as_mut().unwrap(), "{line}").unwrap();
    }

    fn exit_code(&mut self) -> Option<i32> {
        self.child.wait().unwrap().code()
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[test]
fn host_and_guest_meet() {
    let mut host = Program::start(
        &["host", "--name", "Beats", "--local-only", "--no-fl"],
        None,
    );
    let code = host.line("Code:");
    let code = code.split_whitespace().last().unwrap();
    let address = host.line("Address:");
    let address = address.split_whitespace().last().unwrap();

    let mut guest = Program::start(&["join", "--addr", address, "--no-fl"], Some(code));
    guest.line("Waiting for the host");
    // SA-12: both sides see the same number and can compare it.
    let number = guest.line("Your device number");
    let number = number.split_whitespace().last().unwrap();
    assert_eq!(number.len(), 24);
    let request = host.line("wants to join (from 127.0.0.1");
    assert!(request.contains(number), "{request}");
    host.type_line("approve 1 follow");
    guest.line("You are in \"Beats\" as Follow");
    host.line("joined as Follow");
    guest.type_line("note hello");
    host.line("says: hello");
    host.type_line("people");
    host.line("2. Producer, Follow");

    guest.type_line("quit");
    assert_eq!(guest.exit_code(), Some(0));
    host.line("Producer left.");
    // The end of the input is a polite goodbye too.
    host.input = None;
    assert_eq!(host.exit_code(), Some(0));
}

#[test]
fn a_wrong_code_ends_with_an_error() {
    let mut host = Program::start(
        &["host", "--name", "Beats", "--local-only", "--no-fl"],
        None,
    );
    let address = host.line("Address:");
    let address = address.split_whitespace().last().unwrap();
    let mut guest = Program::start(
        &["join", "--addr", address, "--no-fl"],
        Some("0000-0000-0000"),
    );
    guest.line("The room code is wrong");
    assert_eq!(guest.exit_code(), Some(1));
}
