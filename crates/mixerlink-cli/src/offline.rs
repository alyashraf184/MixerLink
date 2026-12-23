//! Commands that need neither a room nor a running FL Studio.

use crate::Outcome;
use crate::screen::say;
use anyhow::{Context, Result, bail};
use mixerlink_app::api::HealthState;
use mixerlink_app::env::EnvSettings;
use mixerlink_app::{EngineOptions, diagnose};
use mixerlink_fl_bridge::installer;
use mixerlink_fl_bridge::{MidiPorts, MidirPorts};
use mixerlink_proto::PeerId;
use mixerlink_proto::codec::Validate;
use mixerlink_proto::control::DisplayName;
use mixerlink_proto::manifest::SetupManifest;
use mixerlink_scanner::{ScanOptions, compare, fl_user_data_dir, flp, to_json, to_markdown};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

const MIB: u64 = 1024 * 1024;
const MAX_SETUP_FILE: u64 = 16 * MIB;
const MAX_ALIAS_FILE: u64 = MIB;

/// Reads a text file that may come from anybody, up to a limit.
fn read_limited(path: &Path, limit: u64) -> Result<String> {
    let name = path.display();
    let file = File::open(path).with_context(|| format!("cannot open {name}"))?;
    let mut text = String::new();
    file.take(limit + 1)
        .read_to_string(&mut text)
        .with_context(|| format!("cannot read {name}"))?;
    if text.len() as u64 > limit {
        bail!("{name} is larger than {} MB", limit / MIB);
    }
    Ok(text)
}

pub fn scan(json: bool, dirs: Vec<PathBuf>) -> Result<Outcome> {
    let options = ScanOptions {
        extra_dirs: dirs,
        ..ScanOptions::default()
    };
    let mut result = mixerlink_scanner::scan(&options, &AtomicBool::new(false));
    // Only looks at the list of ports and opens none.
    result.manifest.midi_ports_ready = MidirPorts.list().is_ok_and(|p| p.has_mixerlink());
    if json {
        say(&serde_json::to_string_pretty(&result.manifest)?);
        return Ok(Outcome::Fine);
    }
    let setup = &result.manifest;
    say(&format!("System: {} ({})", setup.os, setup.arch));
    if setup.fl_installs.is_empty() {
        say("FL Studio: not found");
    }
    for fl in setup.fl_installs.iter() {
        say(&format!("FL Studio: {} ({})", fl.product, fl.version));
    }
    let ready = if setup.midi_ports_ready { "yes" } else { "no" };
    say(&format!("MixerLink MIDI ports: {ready}"));
    say(&format!("Plugins: {}", setup.plugins.len()));
    for plugin in setup.plugins.iter() {
        let version = plugin
            .version
            .as_ref()
            .map_or("version unknown", |v| v.as_str());
        say(&format!(
            "  {} [{:?}] {version}",
            plugin.name, plugin.format
        ));
    }
    for warning in &result.warnings {
        say(&format!("Note: {warning}"));
    }
    Ok(Outcome::Fine)
}

fn read_setup(path: &Path) -> Result<SetupManifest> {
    let text = read_limited(path, MAX_SETUP_FILE)?;
    let name = path.display();
    let setup: SetupManifest = serde_json::from_str(&text)
        .with_context(|| format!("{name} is not a setup from `scan --json`"))?;
    setup
        .validate()
        .with_context(|| format!("{name} contains impossible values"))?;
    Ok(setup)
}

pub fn diff(files: &[PathBuf], json: bool) -> Result<Outcome> {
    let mut setups = Vec::new();
    for (number, path) in (0u8..).zip(files) {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let name = DisplayName::clean(&name).to_string();
        setups.push((PeerId([number; 16]), name, read_setup(path)?));
    }
    let setups: Vec<(PeerId, String, &SetupManifest)> = setups
        .iter()
        .map(|(id, name, setup)| (*id, name.clone(), setup))
        .collect();
    let report = compare(&setups, &[]);
    if json {
        say(&to_json(&report)?);
    } else {
        say(&to_markdown(&report));
        let first = report.peers.first().map_or("", |(_, name)| name);
        say(&format!("\"Your PC\" means the first file, {first}."));
    }
    Ok(Outcome::Fine)
}

pub fn flp_info(file: &Path, json: bool) -> Result<Outcome> {
    let info = flp::read_info(file).context("the project could not be read")?;
    let version = info.fl_version.as_ref().map(|v| v.as_str());
    if json {
        let value = serde_json::json!({
            "fl_version": version,
            "tempo_bpm": info.tempo_bpm(),
            "channels": info.channels,
            "ppq": info.ppq,
        });
        say(&serde_json::to_string_pretty(&value)?);
        return Ok(Outcome::Fine);
    }
    let tempo = info
        .tempo_bpm()
        .map_or("unknown".to_owned(), |t| format!("{t} BPM"));
    say(&format!(
        "Saved with FL Studio: {}",
        version.unwrap_or("unknown")
    ));
    say(&format!("Tempo: {tempo}"));
    say(&format!("Channels: {}", info.channels));
    say(&format!("Ticks per quarter note: {}", info.ppq));
    Ok(Outcome::Fine)
}

pub fn diag(json: bool) -> Result<Outcome> {
    let checks = diagnose(&EngineOptions::from_env()?, None);
    if json {
        let list: Vec<_> = checks
            .iter()
            .map(|c| {
                serde_json::json!({
                    "check": format!("{:?}", c.id),
                    "state": format!("{:?}", c.state),
                    "title": c.title,
                    "detail": c.detail,
                    "fix": c.fix,
                })
            })
            .collect();
        say(&serde_json::to_string_pretty(&list)?);
    } else {
        for check in &checks {
            let mark = match check.state {
                HealthState::Ok => "[ok]     ",
                HealthState::Warning => "[warning]",
                HealthState::Failed => "[problem]",
                HealthState::Unknown => "[unknown]",
            };
            say(&format!("{mark} {}: {}", check.title, check.detail));
            if let Some(fix) = &check.fix {
                say(&format!("          {fix}"));
            }
        }
    }
    let failed = checks.iter().any(|c| c.state == HealthState::Failed);
    Ok(if failed {
        Outcome::ProblemFound
    } else {
        Outcome::Fine
    })
}

fn user_data(chosen: Option<PathBuf>) -> Result<PathBuf> {
    let options = ScanOptions::default();
    chosen
        .or_else(|| fl_user_data_dir(&options))
        .context("FL Studio's user data folder was not found; give it with --user-data-dir")
}

pub fn install_script(folder: Option<PathBuf>) -> Result<Outcome> {
    let folder = user_data(folder)?;
    let report = installer::install(&folder).context("the script was not installed")?;
    if report.written.is_empty() {
        say("The script is already up to date.");
        return Ok(Outcome::Fine);
    }
    say(&format!(
        "Installed in {}",
        installer::script_folder(&folder).display()
    ));
    if let Some(backup) = report.backup {
        say(&format!("The old files are in {}", backup.display()));
    }
    say("Restart FL Studio.");
    Ok(Outcome::Fine)
}

pub fn uninstall_script(folder: Option<PathBuf>) -> Result<Outcome> {
    let folder = user_data(folder)?;
    let report = installer::uninstall(&folder).context("the script was not removed")?;
    say(&format!("Removed {} files.", report.removed.len()));
    if !report.kept.is_empty() {
        say(&format!(
            "Left alone because they were changed: {}",
            report.kept.join(", ")
        ));
    }
    Ok(Outcome::Fine)
}

pub fn export_aliases(file: Option<PathBuf>) -> Result<Outcome> {
    let env = EnvSettings::read()?;
    let text = mixerlink_app::export_aliases(env.data_dir.as_deref())?;
    match file {
        None => say(&text),
        Some(path) => {
            let mut out = File::create_new(&path)
                .with_context(|| format!("cannot create {}", path.display()))?;
            out.write_all(text.as_bytes())?;
            say("Saved.");
        }
    }
    Ok(Outcome::Fine)
}

pub fn import_aliases(file: &Path) -> Result<Outcome> {
    let env = EnvSettings::read()?;
    let text = read_limited(file, MAX_ALIAS_FILE)?;
    let count = mixerlink_app::import_aliases(env.data_dir.as_deref(), &text)?;
    say(&format!("Added {count} aliases."));
    Ok(Outcome::Fine)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_files_from_strangers_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.json");
        let write = |text: &str| std::fs::write(&path, text).unwrap();
        write("not json");
        assert!(read_setup(&path).is_err());

        let good = SetupManifest::default();
        write(&serde_json::to_string(&good).unwrap());
        assert_eq!(read_setup(&path).unwrap(), good);
        assert!(diff(&[path.clone(), path.clone()], true).is_ok());

        let bad = SetupManifest {
            sample_rate: Some(1),
            ..good
        };
        write(&serde_json::to_string(&bad).unwrap());
        assert!(read_setup(&path).is_err());

        write(&" ".repeat(usize::try_from(MAX_SETUP_FILE).unwrap() + 1));
        let error = read_setup(&path).unwrap_err().to_string();
        assert!(error.contains("larger than 16 MB"), "{error}");
    }

    #[test]
    fn the_script_goes_into_a_chosen_folder() {
        let dir = tempfile::tempdir().unwrap();
        assert!(install_script(Some(dir.path().into())).is_err());
        std::fs::create_dir_all(dir.path().join(r"Settings\Hardware")).unwrap();
        install_script(Some(dir.path().into())).unwrap();
        let folder = installer::script_folder(dir.path());
        assert!(folder.is_dir());
        uninstall_script(Some(dir.path().into())).unwrap();
        assert!(!folder.join("device_MixerLink.py").exists());
    }
}
