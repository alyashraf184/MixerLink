//! Starts the MixerLink window.
//!
//! * no arguments: with the real engine
//! * `--demo`: with invented data
//! * `--screenshot-dir <folder>`: with `--demo`, saves a picture of every screen
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{Context, Result, bail};
use mixerlink_app::api::Backend;
use mixerlink_app::demo::DemoBackend;
use mixerlink_app::{Engine, EngineOptions};
use mixerlink_ui::Options;
use std::path::PathBuf;
use std::sync::Arc;

struct Arguments {
    demo: bool,
    options: Options,
}

fn parse(arguments: impl Iterator<Item = std::ffi::OsString>) -> Result<Arguments> {
    let mut demo = false;
    let mut options = Options::default();
    let mut arguments = arguments;
    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some("--demo") => demo = true,
            Some("--screenshot-dir") => {
                let folder = arguments
                    .next()
                    .context("--screenshot-dir needs a folder")?;
                options.screenshot_dir = Some(PathBuf::from(folder));
            }
            _ => bail!("unknown option: {}", argument.to_string_lossy()),
        }
    }
    if options.screenshot_dir.is_some() && !demo {
        bail!("--screenshot-dir only works together with --demo");
    }
    Ok(Arguments { demo, options })
}

/// The one place where the real engine is started.
fn real_backend() -> Result<Arc<dyn Backend>> {
    let engine = Engine::start(EngineOptions::from_env()?)?;
    Ok(Arc::new(engine))
}

fn main() -> Result<()> {
    let result = start();
    if let (Err(problem), false) = (&result, cfg!(debug_assertions)) {
        // The finished program has no console, so say it in a message box.
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("MixerLink")
            .set_description(problem.to_string())
            .show();
    }
    result
}

fn start() -> Result<()> {
    let Arguments { demo, options } = parse(std::env::args_os().skip(1))?;
    if demo {
        let backend = DemoBackend::start().context("the demo could not start")?;
        mixerlink_ui::run(Arc::new(backend), options)?;
        return Ok(());
    }
    match real_backend() {
        Ok(backend) => mixerlink_ui::run(backend, options)?,
        Err(problem) => mixerlink_ui::run_without_engine(problem.to_string(), options)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_text(text: &str) -> Result<Arguments> {
        parse(text.split_whitespace().map(Into::into))
    }

    #[test]
    fn arguments() {
        assert!(!parse_text("").unwrap().demo);
        assert!(parse_text("--demo").unwrap().demo);
        let shots = parse_text("--demo --screenshot-dir out").unwrap();
        assert_eq!(shots.options.screenshot_dir, Some(PathBuf::from("out")));
        assert!(parse_text("--screenshot-dir out").is_err());
        assert!(parse_text("--demo --screenshot-dir").is_err());
        assert!(parse_text("--what").is_err());
    }
}
