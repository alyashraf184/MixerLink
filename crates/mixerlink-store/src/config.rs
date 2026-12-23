//! User settings (`config.toml`).

use crate::{StoreError, fsutil};
use mixerlink_proto::control::{DisplayName, Role};
use mixerlink_proto::daw::ParamGroup;
use mixerlink_proto::text::is_forbidden_char;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub const CONFIG_VERSION: u32 = 1;
pub const DEFAULT_PORT: u16 = 47_820;
const MAX_CONFIG_BYTES: usize = 256 * 1024;
const MAX_SCAN_DIRS: usize = 32;
const MAX_PATH_CHARS: usize = 1024;
const MAX_KEYBOARD_CHARS: usize = 256;
/// 4 TiB.
const MAX_QUOTA_MIB: u32 = 4 * 1024 * 1024;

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
    /// Whether live notes from others are played in this FL Studio.
    pub jam_enabled: bool,
    /// Name of the MIDI keyboard whose notes are sent to the room. `None` = send no notes.
    pub keyboard: Option<String>,
    /// Also play it in this FL Studio, which usually cannot open the keyboard at the same time.
    pub keyboard_plays_here: bool,
    /// Whether others may switch on recording, or arm a track for it, in this FL Studio.
    pub allow_remote_record: bool,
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
            keyboard: None,
            keyboard_plays_here: true,
            allow_remote_record: false,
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

/// Why a settings value is refused. Never contains the value itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigProblem {
    /// Name of the field in `config.toml`.
    pub field: &'static str,
    pub problem: &'static str,
}

impl std::fmt::Display for ConfigProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.field, self.problem)
    }
}

/// What happened while loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadOutcome {
    Loaded,
    /// There was no file; one with the standard settings was written.
    CreatedDefault,
    /// The file was unusable. It was renamed to `backup` and the standard settings are used.
    Reset {
        backup: PathBuf,
        /// Plain-English explanation for the user.
        reason: String,
    },
}

impl Config {
    /// Loads the settings. A broken file is set aside, never deleted. Fails only when the
    /// disk cannot be read or written.
    pub fn load(path: &Path) -> Result<(Self, LoadOutcome), StoreError> {
        let read = match fsutil::read_limited(path, MAX_CONFIG_BYTES) {
            Ok(read) => read,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let config = Self::default();
                config.save(path)?;
                return Ok((config, LoadOutcome::CreatedDefault));
            }
            Err(e) => return Err(StoreError::io("read the settings")(e)),
        };
        let parsed = match read {
            None => Err("the file is too large".to_owned()),
            Some(bytes) => match std::str::from_utf8(&bytes) {
                Ok(text) => Self::parse(text),
                Err(_) => Err("the file is not plain text".to_owned()),
            },
        };
        match parsed {
            Ok(config) => Ok((config, LoadOutcome::Loaded)),
            Err(reason) => {
                let backup = fsutil::set_aside(path)?;
                let config = Self::default();
                config.save(path)?;
                Ok((config, LoadOutcome::Reset { backup, reason }))
            }
        }
    }

    fn parse(text: &str) -> Result<Self, String> {
        let explain = |e: &toml::de::Error| match e.span().and_then(|s| text.get(..s.start)) {
            Some(before) => format!(
                "there is a mistake in line {}",
                before.lines().count().max(1)
            ),
            None => "the file contains a mistake".to_owned(),
        };
        // The version comes first: a newer file may have fields we do not know.
        let table: toml::Table = toml::from_str(text).map_err(|e| explain(&e))?;
        let current = i64::from(CONFIG_VERSION);
        if table
            .get("version")
            .is_some_and(|v| v.as_integer() != Some(current))
        {
            return Err("the file belongs to another MixerLink version".to_owned());
        }
        let config: Self = toml::from_str(text).map_err(|e| explain(&e))?;
        config.check().map_err(|p| p.to_string())?;
        Ok(config)
    }

    /// Checks and saves the settings. The old file stays intact if anything fails.
    pub fn save(&self, path: &Path) -> Result<(), StoreError> {
        self.validate()?;
        let text = toml::to_string_pretty(self).map_err(|_| StoreError::Encode)?;
        fsutil::write_replacing(path, text.as_bytes()).map_err(StoreError::io("save the settings"))
    }

    pub fn validate(&self) -> Result<(), StoreError> {
        self.check().map_err(StoreError::InvalidConfig)
    }

    fn check(&self) -> Result<(), ConfigProblem> {
        let need = |ok: bool, field, problem| {
            if ok {
                Ok(())
            } else {
                Err(ConfigProblem { field, problem })
            }
        };
        let path_ok = |p: &Path| {
            fsutil::is_local_absolute(p)
                && p.to_str().is_some_and(|s| {
                    s.chars().count() <= MAX_PATH_CHARS && !s.chars().any(is_forbidden_char)
                })
        };
        const PATH: &str = "must be a full path on this computer, such as C:\\Music";

        need(
            self.version == CONFIG_VERSION,
            "version",
            "belongs to another MixerLink version",
        )?;
        need(
            !self.display_name.is_empty(),
            "display_name",
            "must not be empty",
        )?;
        need(self.port >= 1024, "port", "must be 1024 or higher")?;
        need(
            self.default_role != Role::Host,
            "default_role",
            "cannot be Host",
        )?;
        need(
            self.scan_dirs.len() <= MAX_SCAN_DIRS,
            "scan_dirs",
            "can list at most 32 folders",
        )?;
        need(self.scan_dirs.iter().all(|p| path_ok(p)), "scan_dirs", PATH)?;
        need(
            self.fl_user_data_dir.as_deref().is_none_or(path_ok),
            "fl_user_data_dir",
            PATH,
        )?;
        need(
            (5..=60).contains(&self.sync_rate_hz),
            "sync_rate_hz",
            "must be between 5 and 60",
        )?;
        need(
            self.keyboard.as_deref().is_none_or(|name| {
                (1..=MAX_KEYBOARD_CHARS).contains(&name.chars().count())
                    && !name.chars().any(is_forbidden_char)
            }),
            "keyboard",
            "must be the name of a MIDI keyboard",
        )?;
        need(
            self.asset_dir.as_deref().is_none_or(path_ok),
            "asset_dir",
            PATH,
        )?;
        need(
            (1..=4096).contains(&self.max_file_mib),
            "max_file_mib",
            "must be between 1 and 4096",
        )?;
        need(
            (1..=MAX_QUOTA_MIB).contains(&self.asset_quota_mib),
            "asset_quota_mib",
            "must be between 1 and 4194304",
        )?;
        need(
            self.sample_rate
                .is_none_or(|r| (8_000..=384_000).contains(&r)),
            "sample_rate",
            "must be between 8000 and 384000",
        )?;
        need(
            self.buffer_size.is_none_or(|b| (1..=65_536).contains(&b)),
            "buffer_size",
            "must be between 1 and 65536",
        )?;
        need(
            (75..=200).contains(&self.ui_scale_percent),
            "ui_scale_percent",
            "must be between 75 and 200",
        )
    }
}
