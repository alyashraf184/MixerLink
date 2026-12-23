//! Result of comparing several setups. Local only; never sent over the network.

use crate::PeerId;
use crate::manifest::{PluginFormat, PluginKind};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum MatchStatus {
    /// Everybody has the same version and format.
    ExactMatch,
    /// Same plugin, small version difference (e.g. 1.36.1 and 1.36.8).
    MinorVersionMismatch,
    /// Same plugin, different major version.
    MajorVersionMismatch,
    /// e.g. VST2 on one side and VST3 on the other.
    FormatMismatch,
    /// You have it, at least one other person does not.
    MissingOnPeers,
    /// Somebody else has it, you do not.
    MissingLocally,
    /// Present everywhere, but at least one version is unknown.
    UnknownMetadata,
    /// An FL Studio native plugin whose version differs because FL Studio itself differs.
    NativeVersionSkew,
}

impl MatchStatus {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ExactMatch => "Match",
            Self::MinorVersionMismatch => "Minor version difference",
            Self::MajorVersionMismatch => "Major version difference",
            Self::FormatMismatch => "Different format",
            Self::MissingOnPeers => "Missing for others",
            Self::MissingLocally => "Missing for you",
            Self::UnknownMetadata => "Version unknown",
            Self::NativeVersionSkew => "FL Studio version difference",
        }
    }
    #[must_use]
    pub const fn is_missing(self) -> bool {
        matches!(self, Self::MissingOnPeers | Self::MissingLocally)
    }
    #[must_use]
    pub const fn is_version_mismatch(self) -> bool {
        matches!(
            self,
            Self::MinorVersionMismatch | Self::MajorVersionMismatch | Self::NativeVersionSkew
        )
    }
}

/// What one peer has for one plugin. A peer may own several formats.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerCell {
    pub peer: PeerId,
    /// Empty = not installed.
    pub installed: Vec<(PluginFormat, Option<String>)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatRow {
    pub name: String,
    pub vendor: Option<String>,
    pub kind: PluginKind,
    pub status: MatchStatus,
    /// Same order as `CompatReport::peers`.
    pub cells: Vec<PeerCell>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Severity {
    Info,
    Warning,
    Problem,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatAlert {
    pub severity: Severity,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CompatReport {
    /// Local user first, with display names.
    pub peers: Vec<(PeerId, String)>,
    pub rows: Vec<CompatRow>,
    pub alerts: Vec<CompatAlert>,
    /// `None` when there is nobody to compare with.
    pub fl_versions_match: Option<bool>,
    pub sample_rates_match: Option<bool>,
    /// Whole percent of native / third-party plugins that everybody has.
    pub native_ready_percent: u8,
    pub third_party_ready_percent: u8,
}

/// User-defined "these two names are the same plugin" rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AliasRule {
    pub from: crate::Text<96>,
    pub to: crate::Text<96>,
}
