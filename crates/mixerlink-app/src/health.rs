//! "Is everything set up?" Each answer comes with what to do about it.

use crate::api::{HealthCheck, HealthId, HealthState};
use crate::{EngineOptions, network_profile};
use mixerlink_fl_bridge::installer::{self, InstallError, ScriptStatus};
use mixerlink_fl_bridge::{FROM_FL, LinkState, TO_FL};
use mixerlink_proto::manifest::SetupManifest;
use mixerlink_scanner::{ScanOptions, ScanRoots, fl_user_data_dir, scan};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

fn check(
    id: HealthId,
    state: HealthState,
    title: &str,
    detail: impl Into<String>,
    fix: Option<&str>,
) -> HealthCheck {
    HealthCheck {
        id,
        state,
        title: title.to_owned(),
        detail: detail.into(),
        fix: fix.map(str::to_owned),
    }
}

/// The checks that need the disk or the registry.
#[derive(Debug, Clone)]
pub(crate) struct Probed {
    pub script: HealthCheck,
    pub network: HealthCheck,
}

impl Default for Probed {
    fn default() -> Self {
        let wait = |id, title| check(id, HealthState::Unknown, title, "Still checking.", None);
        Self {
            script: wait(HealthId::FlScript, "MixerLink script"),
            network: wait(HealthId::NetworkProfile, "Network type"),
        }
    }
}

/// Options for finding FL Studio's folders: the user's own choice first.
pub(crate) fn scan_options(
    roots: Option<ScanRoots>,
    extra_dirs: Vec<PathBuf>,
    fl_user_data: Option<PathBuf>,
) -> ScanOptions {
    ScanOptions {
        extra_dirs,
        fl_user_data,
        roots: roots.unwrap_or_else(ScanRoots::system),
    }
}

/// Blocks.
pub(crate) fn probe(options: &ScanOptions) -> Probed {
    Probed {
        script: script(fl_user_data_dir(options)),
        network: network_profile::check(),
    }
}

fn script(user_data: Option<PathBuf>) -> HealthCheck {
    use HealthState::{Failed, Ok as Good, Unknown, Warning};
    let result = |state, detail: String, fix| {
        check(HealthId::FlScript, state, "MixerLink script", detail, fix)
    };
    let Some(user_data) = user_data else {
        return result(
            Failed,
            "FL Studio's user data folder was not found.".into(),
            Some(
                "Start FL Studio once. If it keeps its data somewhere else, enter that folder in the settings.",
            ),
        );
    };
    match installer::status(&user_data) {
        Ok(ScriptStatus::UpToDate) => {
            result(Good, "The current version is installed.".into(), None)
        }
        Ok(ScriptStatus::NotInstalled) => result(
            Failed,
            "The MixerLink script is not installed.".into(),
            Some("Click Install script, then restart FL Studio."),
        ),
        Ok(ScriptStatus::Outdated { installed }) => result(
            Warning,
            format!(
                "Version {installed} is installed. Version {} is available.",
                env!("CARGO_PKG_VERSION")
            ),
            Some("Click Install script, then restart FL Studio."),
        ),
        Ok(ScriptStatus::Modified) => result(
            Warning,
            "A file of the script is missing or was changed.".into(),
            Some("Click Install script to repair it. Changed files are backed up first."),
        ),
        Ok(ScriptStatus::LegacyScript) => result(
            Warning,
            "A script with the same name from an old version is installed.".into(),
            Some("Click Install script. The old files are backed up first."),
        ),
        Err(InstallError::NotUserData) => result(
            Failed,
            "The chosen folder is not FL Studio's user data folder.".into(),
            Some(
                "FL Studio shows the right folder in Options > File settings. Enter it in the settings.",
            ),
        ),
        Err(error) => result(Unknown, format!("Could not check: {error}."), None),
    }
}

pub(crate) fn fl_studio(manifest: Option<&SetupManifest>) -> HealthCheck {
    let result = |state, detail, fix| check(HealthId::FlStudio, state, "FL Studio", detail, fix);
    let Some(manifest) = manifest else {
        return result(HealthState::Unknown, "Still looking.".to_owned(), None);
    };
    match manifest.fl_installs.first() {
        Some(fl) => result(
            HealthState::Ok,
            format!("Found {} ({}).", fl.product, fl.version),
            None,
        ),
        None => result(
            HealthState::Failed,
            "FL Studio was not found on this PC.".to_owned(),
            Some("Install FL Studio, or start it once if it is already installed."),
        ),
    }
}

pub(crate) fn midi_ports(link: Option<LinkState>) -> HealthCheck {
    let result = |state, detail, fix| {
        check(
            HealthId::MidiPorts,
            state,
            "Virtual MIDI ports",
            detail,
            fix,
        )
    };
    match link {
        None => result(HealthState::Unknown, "Still checking.".to_owned(), None),
        Some(LinkState::PortsMissing) => result(
            HealthState::Failed,
            format!("The ports {TO_FL} and {FROM_FL} do not both exist."),
            Some("Start loopMIDI and create both ports with exactly these names."),
        ),
        Some(LinkState::PortsBusy) => result(
            HealthState::Failed,
            "Another program is using the ports.".to_owned(),
            Some(
                "Close other MIDI programs and a second MixerLink. In FL Studio, enable MixerLink-FromFL only as an output.",
            ),
        ),
        Some(LinkState::WaitingForScript | LinkState::Connected) => {
            result(HealthState::Ok, "Both ports exist.".to_owned(), None)
        }
    }
}

pub(crate) fn script_link(link: Option<LinkState>) -> HealthCheck {
    let result = |state, detail: &str, fix| {
        check(
            HealthId::ScriptLink,
            state,
            "Link to FL Studio",
            detail,
            fix,
        )
    };
    match link {
        Some(LinkState::Connected) => result(HealthState::Ok, "FL Studio is answering.", None),
        Some(LinkState::WaitingForScript) => result(
            HealthState::Warning,
            "Waiting for FL Studio to answer.",
            Some(
                "In FL Studio open Options > MIDI settings. Enable the input MixerLink-ToFL, set its controller type to MixerLink, and give it the same port number as the output MixerLink-FromFL. FL Studio sometimes gives that number to the output MixerLink-ToFL by itself, which is wrong.",
            ),
        ),
        Some(LinkState::PortsMissing | LinkState::PortsBusy) => result(
            HealthState::Failed,
            "No link, because the MIDI ports are not available.",
            Some("Fix the virtual MIDI ports first."),
        ),
        None => result(HealthState::Unknown, "Still checking.", None),
    }
}

/// All checks without starting the engine or opening a MIDI port. Whether the script
/// answers stays unknown. Blocks for a moment.
#[must_use]
pub fn diagnose(options: &EngineOptions, fl_user_data: Option<PathBuf>) -> Vec<HealthCheck> {
    let mut scan_options = scan_options(options.scan_roots.clone(), Vec::new(), fl_user_data);
    let probed = probe(&scan_options);
    // Only FL Studio itself is of interest here, not every plugin.
    scan_options.roots.plugin_dirs.clear();
    let found = scan(&scan_options, &AtomicBool::new(false));
    let link = match options.ports.list() {
        Ok(ports) if ports.has_mixerlink() => Some(LinkState::WaitingForScript),
        Ok(_) => Some(LinkState::PortsMissing),
        Err(_) => None,
    };
    let script_link = match link {
        Some(LinkState::WaitingForScript) => check(
            HealthId::ScriptLink,
            HealthState::Unknown,
            "Link to FL Studio",
            "Not tested here.",
            Some("Run the bridge test, or start MixerLink, while FL Studio is open."),
        ),
        other => script_link(other),
    };
    vec![
        fl_studio(Some(&found.manifest)),
        probed.script,
        midi_ports(link),
        script_link,
        probed.network,
    ]
}
