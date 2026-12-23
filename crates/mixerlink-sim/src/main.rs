use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use mixerlink_sim::fuzz::{self, FuzzOptions};
use mixerlink_sim::hostile::{self, HostileOptions};
use mixerlink_sim::lan::{self, LanOptions};
use mixerlink_sim::report::Report;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

/// Tests MixerLink with pretend people, a pretend bad network, attackers and damaged data.
/// Everything stays on this computer (127.0.0.1).
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// A room of simulated FL Studios that edit at random, then a strict comparison.
    Lan(LanArgs),
    /// Attackers against a live room while honest people keep working in it.
    Hostile(HostileArgs),
    /// Damaged input for everything that reads data from outside.
    Fuzz(FuzzArgs),
}

#[derive(Args)]
struct LanArgs {
    /// People in the room, host included.
    #[arg(long, value_parser = clap::value_parser!(u8).range(2..=8))]
    peers: u8,
    /// Add a bad network, cut lines and broken MIDI messages.
    #[arg(long)]
    chaos: bool,
    /// Repeat the choices of an earlier run.
    #[arg(long)]
    seed: Option<u64>,
    /// How long everybody edits. Checking takes extra time.
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=86_400))]
    seconds: u64,
    /// Print the result as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct HostileArgs {
    /// Attack rounds start until this time is over; every attack runs at least once.
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u64).range(1..=86_400))]
    seconds: u64,
}

#[derive(Args)]
struct FuzzArgs {
    #[arg(long, required_unless_present = "replay", value_parser = clap::value_parser!(u64).range(1..=86_400))]
    seconds: Option<u64>,
    /// Repeat the inputs of an earlier run.
    #[arg(long)]
    seed: Option<u64>,
    /// Run one saved input instead.
    #[arg(long, requires = "target", conflicts_with_all = ["seconds", "seed"])]
    replay: Option<PathBuf>,
    /// Which decoder gets the saved input.
    #[arg(long, requires = "replay")]
    target: Option<String>,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            // Without a working error output there is nobody left to tell.
            let _ = writeln!(std::io::stderr(), "error: {error:#}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> Result<bool> {
    let (report, json) = match cli.command {
        Command::Lan(args) => {
            let options = LanOptions {
                peers: usize::from(args.peers),
                chaos: args.chaos,
                seed: args.seed,
                seconds: args.seconds,
            };
            (runtime()?.block_on(lan::run(options))?, args.json)
        }
        Command::Hostile(args) => {
            let options = HostileOptions {
                seconds: args.seconds,
            };
            (runtime()?.block_on(hostile::run(options))?, false)
        }
        Command::Fuzz(args) => {
            let report = match (args.replay, args.target) {
                (Some(file), Some(target)) => fuzz::replay(&file, &target)?,
                _ => fuzz::run(FuzzOptions {
                    seconds: args.seconds.context("--seconds is missing")?,
                    seed: args.seed,
                })?,
            };
            (report, false)
        }
    };
    print(&report, json)?;
    Ok(report.passed())
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    Ok(runtime)
}

fn print(report: &Report, json: bool) -> Result<()> {
    let text = if json {
        serde_json::to_string_pretty(&report.to_json())?
    } else {
        report.to_text()
    };
    writeln!(std::io::stdout(), "{text}")?;
    Ok(())
}
