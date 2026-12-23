//! User settings (`config.toml`).

use mixerlink_proto::control::{DisplayName, Role};
use mixerlink_proto::daw::ParamGroup;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;

pub const CONFIG_VERSION: u32 = 1;
pub const DEFAULT_PORT: u16 = 47_820;

/// Everything the user can change. Unknown fields are an error, so typos are noticed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub version: u32,
    pub display_name: DisplayName,
    /// UDP port used when hosting; 1024 or higher.
    pub port: u16,
    pub mdns_enabled: bool,
    /// Role given to people the host approves.
    pub default_role: Role,
    /// Extra folders to scan for plugins.
    pub scan_dirs: Vec<PathBuf>,
    /// Overrides the detected FL Studio user data folder.
    pub fl_user_data_dir: Option<PathBuf>,
    /// Most updates per second for one moving fader, 5..=60.
    pub sync_rate_hz: u8,
    /// Which groups of controls are synchronised.
    pub sync_groups: BTreeSet<ParamGroup>,
    pub start_in_dry_run: bool,
    pub jam_enabled: bool,
    /// Where accepted files go. `None` = `Documents\MixerLink`.
    pub asset_dir: Option<PathBuf>,
    /// Largest file accepted from others, in MiB, 1..=4096.
    pub max_file_mib: u32,
    /// Most disk space for received files, in MiB.
    pub asset_quota_mib: u32,
    /// Entered by the user because FL Studio does not reveal them.
    pub sample_rate: Option<u32>,
    pub buffer_size: Option<u32>,
    pub high_contrast: bool,
    pub ui_scale_percent: u16,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            display_name: DisplayName::clean("Producer"),
            port: DEFAULT_PORT,
            mdns_enabled: true,
            default_role: Role::CoOp,
            scan_dirs: Vec::new(),
            fl_user_data_dir: None,
            sync_rate_hz: 30,
            sync_groups: ParamGroup::ALL
                .into_iter()
                .filter(|g| *g != ParamGroup::Selection)
                .collect(),
            start_in_dry_run: false,
            jam_enabled: false,
            asset_dir: None,
            max_file_mib: 500,
            asset_quota_mib: 10_240,
            sample_rate: None,
            buffer_size: None,
            high_contrast: false,
            ui_scale_percent: 100,
        }
    }
}
