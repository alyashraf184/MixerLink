//! What one producer's setup looks like. Built by the scanner after privacy
//! redaction: it never contains user names, host names or full user paths.

use crate::codec::Validate;
use crate::limits::{MAX_FL_INSTALLS, MAX_PLUGINS};
use crate::{List, ProtoError, Text};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PluginFormat {
    Native,
    Vst2,
    Vst3,
    Clap,
}

impl PluginFormat {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Native => "FL native",
            Self::Vst2 => "VST2",
            Self::Vst3 => "VST3",
            Self::Clap => "CLAP",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PluginKind {
    Generator,
    Effect,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginEntry {
    pub name: Text<96>,
    pub vendor: Option<Text<96>>,
    /// Dotted numbers such as `1.36.8`, exactly as found.
    pub version: Option<Text<32>>,
    pub format: PluginFormat,
    pub kind: PluginKind,
    /// VST3 class id (32 hex digits) or CLAP id, when known.
    pub class_id: Option<Text<128>>,
    pub is_64_bit: Option<bool>,
    /// Redacted location such as `%PROGRAMFILES%\Common Files\VST3\Serum.vst3`.
    pub location: Option<Text<260>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlInstall {
    /// e.g. `FL Studio 2024`.
    pub product: Text<64>,
    /// Exact file version, e.g. `24.1.2.4394`.
    pub version: Text<32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SetupManifest {
    /// Newest first.
    pub fl_installs: List<FlInstall, MAX_FL_INSTALLS>,
    /// e.g. `Windows 11 (26100)`.
    pub os: Text<64>,
    pub arch: Text<16>,
    /// Entered by the user, because FL Studio does not expose it.
    pub sample_rate: Option<u32>,
    pub buffer_size: Option<u32>,
    pub midi_ports_ready: bool,
    pub plugins: List<PluginEntry, MAX_PLUGINS>,
}

impl Validate for SetupManifest {
    fn validate(&self) -> Result<(), ProtoError> {
        let rate_ok = self
            .sample_rate
            .is_none_or(|r| (8_000..=384_000).contains(&r));
        let buffer_ok = self.buffer_size.is_none_or(|b| (1..=65_536).contains(&b));
        if rate_ok && buffer_ok {
            Ok(())
        } else {
            Err(ProtoError::BadValue)
        }
    }
}
