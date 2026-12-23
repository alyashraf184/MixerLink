//! MixerLink on the command line.
//!
//! * `offline`: commands that only look at files or settings
//! * `room`: hosting and joining, typed commands instead of buttons
//! * `bridge_test`: checks the link to FL Studio
//! * `screen`: safe printing
//!
//! Exit codes: 0 = done, 1 = it did not work, 2 = wrong arguments, 3 = `diag` or
//! `bridge-test` found a problem.
#![allow(clippy::print_stdout, clippy::print_stderr)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod bridge_test;
mod offline;
mod room;
mod screen;

use clap::{Parser, Subcommand, ValueEnum};
use mixerlink_proto::control::Role;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

const EXIT_CODES: &str = "Exit codes: 0 done, 1 it did not work, 2 wrong arguments, 3 a check found a problem.\n\nEnvironment: MIXERLINK_DATA_DIR, MIXERLINK_LOG, MIXERLINK_PORT, MIXERLINK_DISABLE_MDNS, and MIXERLINK_CODE for `join`.";

#[derive(Debug, Parser)]
#[command(name = "mixerlink-cli", version, about = "MixerLink without a window", after_help = EXIT_CODES)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List FL Studio and the plugins of this PC
    Scan {
        /// Print the setup as JSON, the format that `diff` reads
        #[arg(long)]
        json: bool,
        /// Another folder with plugins; can be given several times
        #[arg(long = "dir", value_name = "FOLDER")]
        dirs: Vec<PathBuf>,
    },
    /// Compare setups that `scan --json` wrote
    Diff {
        #[arg(required = true, num_args = 2..=8, value_name = "FILE")]
        files: Vec<PathBuf>,
        /// Print a Markdown report (the default)
        #[arg(long, conflicts_with = "json")]
        markdown: bool,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Open a room and stay in it
    Host {
        /// Name of the room
        #[arg(long)]
        name: String,
        /// UDP port instead of the one in the settings
        #[arg(long, value_parser = clap::value_parser!(u16).range(1024..))]
        port: Option<u16>,
        /// Only reachable from this PC, for trying things out
        #[arg(long)]
        local_only: bool,
        /// Do not touch the MIDI ports; run without FL Studio
        #[arg(long)]
        no_fl: bool,
    },
    /// Join a room and stay in it
    ///
    /// The room code is read from MIXERLINK_CODE or asked for. It is never an argument.
    Join {
        /// Invite text. Careful: it contains the room code, and your shell keeps typed
        /// commands in its history. Leave it out to be asked for it instead
        invite: Option<String>,
        /// Address of the host, such as 192.168.1.20:47820
        #[arg(long, conflicts_with = "invite")]
        addr: Option<SocketAddr>,
        /// Do not touch the MIDI ports; run without FL Studio
        #[arg(long)]
        no_fl: bool,
    },
    /// Check the link to a running FL Studio; changes nothing
    BridgeTest {
        /// How long to wait for an answer
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=120))]
        seconds: u64,
    },
    /// Copy the MixerLink script into FL Studio's user data folder
    InstallScript {
        /// FL Studio's user data folder, if it is not found by itself
        #[arg(long, value_name = "FOLDER")]
        user_data_dir: Option<PathBuf>,
    },
    /// Remove the MixerLink script from FL Studio's user data folder
    UninstallScript {
        #[arg(long, value_name = "FOLDER")]
        user_data_dir: Option<PathBuf>,
    },
    /// Show version, tempo and channels of a project without opening it
    FlpInfo {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Check whether everything is set up
    Diag {
        #[arg(long)]
        json: bool,
    },
    /// Print the plugin aliases as JSON, or save them to a file
    ExportAliases {
        /// Must not exist yet
        file: Option<PathBuf>,
    },
    /// Add the plugin aliases of an exported file
    ImportAliases { file: PathBuf },
}

/// What a guest may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum GuestRole {
    CoOp,
    Follow,
    Inspector,
}

impl From<GuestRole> for Role {
    fn from(role: GuestRole) -> Self {
        match role {
            GuestRole::CoOp => Self::CoOp,
            GuestRole::Follow => Self::Follow,
            GuestRole::Inspector => Self::Inspector,
        }
    }
}

/// How a command ended when nothing went wrong technically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Fine,
    ProblemFound,
}

fn run(command: Command) -> anyhow::Result<Outcome> {
    match command {
        Command::Scan { json, dirs } => offline::scan(json, dirs),
        Command::Diff { files, json, .. } => offline::diff(&files, json),
        Command::Host {
            name,
            port,
            local_only,
            no_fl,
        } => room::host(name, port, local_only, no_fl),
        Command::Join {
            invite,
            addr,
            no_fl,
        } => room::join(invite, addr, no_fl),
        Command::BridgeTest { seconds } => bridge_test::run(seconds),
        Command::InstallScript { user_data_dir } => offline::install_script(user_data_dir),
        Command::UninstallScript { user_data_dir } => offline::uninstall_script(user_data_dir),
        Command::FlpInfo { file, json } => offline::flp_info(&file, json),
        Command::Diag { json } => offline::diag(json),
        Command::ExportAliases { file } => offline::export_aliases(file),
        Command::ImportAliases { file } => offline::import_aliases(&file),
    }
}

fn main() -> ExitCode {
    match run(Arguments::parse().command) {
        Ok(Outcome::Fine) => ExitCode::SUCCESS,
        Ok(Outcome::ProblemFound) => ExitCode::from(3),
        Err(error) => {
            eprintln!("{}", screen::clean(&format!("Error: {error:#}")));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn the_arguments_are_consistent() {
        Arguments::command().debug_assert();
        let parse = |line: &str| Arguments::try_parse_from(line.split(' '));
        assert!(parse("mixerlink host --name Beats --port 50000").is_ok());
        assert!(parse("mixerlink host --name Beats --port 80").is_err());
        assert!(parse("mixerlink host --name Beats --auto-approve").is_err());
        assert!(parse("mixerlink join --addr 127.0.0.1:5000 --code X").is_err());
        assert!(parse("mixerlink diff one.json").is_err());
        assert!(parse("mixerlink diff a.json b.json --json --markdown").is_err());
    }
}
