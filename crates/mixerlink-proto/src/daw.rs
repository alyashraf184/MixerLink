//! The FL Studio controls MixerLink can synchronise live ("Tier 1").

use crate::limits::*;
use crate::{ProtoError, Text};
use serde::{Deserialize, Serialize};

/// Text values (track names and similar).
pub type Label = Text<MAX_LABEL>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TransportParam {
    Playing,
    Recording,
    /// `true` = song mode, `false` = pattern mode.
    SongMode,
    /// Beats per minute.
    Tempo,
    Metronome,
    /// Song position in absolute ticks. Only user jumps are sent, never playback drift.
    SongPosition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum MixerParam {
    Volume,
    Pan,
    Mute,
    Solo,
    Armed,
    StereoSeparation,
    Name,
    Color,
    EqGain(u8),
    EqFrequency(u8),
    EqBandwidth(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ChannelParam {
    Volume,
    Pan,
    /// Normalised to the channel's own pitch range, `-1.0..=1.0`.
    Pitch,
    Mute,
    Solo,
    Name,
    Color,
    MixerTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PatternParam {
    Name,
    Color,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PlaylistParam {
    Mute,
    Solo,
    Name,
    Color,
}

/// Where a plugin lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PluginHost {
    Channel(u16),
    MixerSlot { track: u16, slot: u16 },
}

/// The address of one control. This is the unit of conflict resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ParamKey {
    Transport(TransportParam),
    Mixer {
        track: u16,
        param: MixerParam,
    },
    Channel {
        channel: u16,
        param: ChannelParam,
    },
    /// One step-sequencer step. `pattern` is 1-based, the others 0-based.
    Step {
        pattern: u16,
        channel: u16,
        step: u16,
    },
    Pattern {
        pattern: u16,
        param: PatternParam,
    },
    Playlist {
        track: u16,
        param: PlaylistParam,
    },
    Plugin {
        host: PluginHost,
        param: u16,
    },
    SelectedPattern,
    SelectedChannel,
    SelectedMixerTrack,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ParamValue {
    Bool(bool),
    Float(f32),
    Int(i32),
    Text(Label),
    /// FL Studio's own colour layout, `0x00BBGGRR`.
    Color(u32),
}

/// What values a control accepts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Domain {
    Bool,
    Float { min: f32, max: f32 },
    Int { min: i32, max: i32 },
    Text,
    Color,
}

/// Broad groups, used for permissions, local locks and settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ParamGroup {
    Transport,
    Mixer,
    Channels,
    Steps,
    Patterns,
    Playlist,
    Plugins,
    /// Which pattern/channel/track is selected. Off by default: it moves the other person's view.
    Selection,
}

impl ParamGroup {
    pub const ALL: [Self; 8] = [
        Self::Transport,
        Self::Mixer,
        Self::Channels,
        Self::Steps,
        Self::Patterns,
        Self::Playlist,
        Self::Plugins,
        Self::Selection,
    ];
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Transport => "Transport",
            Self::Mixer => "Mixer",
            Self::Channels => "Channel Rack",
            Self::Steps => "Step sequencer",
            Self::Patterns => "Patterns",
            Self::Playlist => "Playlist tracks",
            Self::Plugins => "Plugin knobs",
            Self::Selection => "Selection",
        }
    }
}

/// Something the user has protected from remote edits. Local only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LockTarget {
    Group(ParamGroup),
    MixerTrack(u16),
    Channel(u16),
}

const UNIT: Domain = Domain::Float { min: 0.0, max: 1.0 };
const BIPOLAR: Domain = Domain::Float {
    min: -1.0,
    max: 1.0,
};

const fn index_domain(max: u16) -> Domain {
    Domain::Int {
        min: 0,
        max: max as i32,
    }
}

impl ParamKey {
    #[must_use]
    pub const fn domain(&self) -> Domain {
        match self {
            Self::Transport(p) => match p {
                TransportParam::Tempo => Domain::Float {
                    min: MIN_BPM,
                    max: MAX_BPM,
                },
                TransportParam::SongPosition => Domain::Int {
                    min: 0,
                    max: i32::MAX,
                },
                _ => Domain::Bool,
            },
            Self::Mixer { param, .. } => match param {
                MixerParam::Volume
                | MixerParam::EqGain(_)
                | MixerParam::EqFrequency(_)
                | MixerParam::EqBandwidth(_) => UNIT,
                MixerParam::Pan | MixerParam::StereoSeparation => BIPOLAR,
                MixerParam::Mute | MixerParam::Solo | MixerParam::Armed => Domain::Bool,
                MixerParam::Name => Domain::Text,
                MixerParam::Color => Domain::Color,
            },
            Self::Channel { param, .. } => match param {
                ChannelParam::Volume => UNIT,
                ChannelParam::Pan | ChannelParam::Pitch => BIPOLAR,
                ChannelParam::Mute | ChannelParam::Solo => Domain::Bool,
                ChannelParam::Name => Domain::Text,
                ChannelParam::Color => Domain::Color,
                ChannelParam::MixerTarget => index_domain(MAX_MIXER_TRACK),
            },
            Self::Step { .. } => Domain::Bool,
            Self::Pattern { param, .. } => match param {
                PatternParam::Name => Domain::Text,
                PatternParam::Color => Domain::Color,
            },
            Self::Playlist { param, .. } => match param {
                PlaylistParam::Mute | PlaylistParam::Solo => Domain::Bool,
                PlaylistParam::Name => Domain::Text,
                PlaylistParam::Color => Domain::Color,
            },
            Self::Plugin { .. } => UNIT,
            Self::SelectedPattern => Domain::Int {
                min: 1,
                max: MAX_PATTERN as i32,
            },
            Self::SelectedChannel => index_domain(MAX_CHANNEL),
            Self::SelectedMixerTrack => index_domain(MAX_MIXER_TRACK),
        }
    }

    #[must_use]
    pub const fn group(&self) -> ParamGroup {
        match self {
            Self::Transport(_) => ParamGroup::Transport,
            Self::Mixer { .. } => ParamGroup::Mixer,
            Self::Channel { .. } => ParamGroup::Channels,
            Self::Step { .. } => ParamGroup::Steps,
            Self::Pattern { .. } => ParamGroup::Patterns,
            Self::Playlist { .. } => ParamGroup::Playlist,
            Self::Plugin { .. } => ParamGroup::Plugins,
            Self::SelectedPattern | Self::SelectedChannel | Self::SelectedMixerTrack => {
                ParamGroup::Selection
            }
        }
    }

    /// Checks that every index is one FL Studio could have.
    pub fn check(&self) -> Result<(), ProtoError> {
        let ok = match *self {
            Self::Transport(_)
            | Self::SelectedPattern
            | Self::SelectedChannel
            | Self::SelectedMixerTrack => true,
            Self::Mixer { track, param } => {
                track <= MAX_MIXER_TRACK
                    && match param {
                        MixerParam::EqGain(b)
                        | MixerParam::EqFrequency(b)
                        | MixerParam::EqBandwidth(b) => b <= MAX_EQ_BAND,
                        _ => true,
                    }
            }
            Self::Channel { channel, .. } => channel <= MAX_CHANNEL,
            Self::Step {
                pattern,
                channel,
                step,
            } => (1..=MAX_PATTERN).contains(&pattern) && channel <= MAX_CHANNEL && step <= MAX_STEP,
            Self::Pattern { pattern, .. } => (1..=MAX_PATTERN).contains(&pattern),
            Self::Playlist { track, .. } => (1..=MAX_PLAYLIST_TRACK).contains(&track),
            Self::Plugin { host, param } => {
                param <= MAX_PLUGIN_PARAM
                    && match host {
                        PluginHost::Channel(c) => c <= MAX_CHANNEL,
                        PluginHost::MixerSlot { track, slot } => {
                            track <= MAX_MIXER_TRACK && slot <= MAX_MIXER_SLOT
                        }
                    }
            }
        };
        if ok {
            Ok(())
        } else {
            Err(ProtoError::BadIndex)
        }
    }

    /// Returns a value that is safe to hand to FL Studio.
    ///
    /// Wrong types and NaN/infinity are refused; numbers slightly out of range are clamped.
    pub fn sanitize(&self, value: ParamValue) -> Result<ParamValue, ProtoError> {
        self.check()?;
        match (self.domain(), value) {
            (Domain::Bool, v @ ParamValue::Bool(_)) | (Domain::Text, v @ ParamValue::Text(_)) => {
                Ok(v)
            }
            (Domain::Float { min, max }, ParamValue::Float(f)) if f.is_finite() => {
                // `+ 0.0` turns -0.0 into 0.0 so equal values compare equal bit for bit.
                Ok(ParamValue::Float(f.clamp(min, max) + 0.0))
            }
            (Domain::Int { min, max }, ParamValue::Int(i)) => {
                Ok(ParamValue::Int(i.clamp(min, max)))
            }
            (Domain::Color, ParamValue::Color(c)) => Ok(ParamValue::Color(c & 0x00FF_FFFF)),
            _ => Err(ProtoError::BadValue),
        }
    }

    /// Belongs to a channel or plugin, so its edits carry a `guard`: the fingerprint of
    /// what sits there. The FL script always fills it in; 0 would switch the check off.
    #[must_use]
    pub const fn has_guard(&self) -> bool {
        matches!(
            self,
            Self::Channel { .. } | Self::Step { .. } | Self::Plugin { .. }
        )
    }

    /// Whether this value could make FL Studio record sound: Record on, or a track armed.
    #[must_use]
    pub const fn enables_recording(&self, value: &ParamValue) -> bool {
        matches!(
            self,
            Self::Transport(TransportParam::Recording)
                | Self::Mixer {
                    param: MixerParam::Armed,
                    ..
                }
        ) && matches!(value, ParamValue::Bool(true))
    }

    /// Smallest change worth sending; hides rounding noise from FL Studio.
    #[must_use]
    pub const fn epsilon(&self) -> f32 {
        match self.domain() {
            Domain::Float { max, .. } if max > 1.0 => 0.005,
            _ => 0.0005,
        }
    }

    /// Whether two values are the same for this control, ignoring rounding noise.
    #[must_use]
    pub fn same_value(&self, a: &ParamValue, b: &ParamValue) -> bool {
        match (a, b) {
            (ParamValue::Float(x), ParamValue::Float(y)) => (x - y).abs() <= self.epsilon(),
            _ => a == b,
        }
    }

    /// A control that moves smoothly (fader, knob) and may be thinned out.
    #[must_use]
    pub const fn is_continuous(&self) -> bool {
        matches!(self.domain(), Domain::Float { .. })
    }

    /// Short human-readable name, e.g. `Mixer 7 volume`.
    #[must_use]
    pub fn label(&self) -> String {
        match *self {
            Self::Transport(p) => match p {
                TransportParam::Playing => "Play".into(),
                TransportParam::Recording => "Record".into(),
                TransportParam::SongMode => "Song mode".into(),
                TransportParam::Tempo => "Tempo".into(),
                TransportParam::Metronome => "Metronome".into(),
                TransportParam::SongPosition => "Song position".into(),
            },
            Self::Mixer { track, param } => {
                let what = match param {
                    MixerParam::Volume => "volume".into(),
                    MixerParam::Pan => "pan".into(),
                    MixerParam::Mute => "mute".into(),
                    MixerParam::Solo => "solo".into(),
                    MixerParam::Armed => "record arm".into(),
                    MixerParam::StereoSeparation => "stereo separation".into(),
                    MixerParam::Name => "name".into(),
                    MixerParam::Color => "colour".into(),
                    MixerParam::EqGain(b) => format!("EQ {} gain", u16::from(b) + 1),
                    MixerParam::EqFrequency(b) => format!("EQ {} frequency", u16::from(b) + 1),
                    MixerParam::EqBandwidth(b) => format!("EQ {} width", u16::from(b) + 1),
                };
                if track == 0 {
                    format!("Master {what}")
                } else {
                    format!("Mixer {track} {what}")
                }
            }
            Self::Channel { channel, param } => {
                let what = match param {
                    ChannelParam::Volume => "volume",
                    ChannelParam::Pan => "pan",
                    ChannelParam::Pitch => "pitch",
                    ChannelParam::Mute => "mute",
                    ChannelParam::Solo => "solo",
                    ChannelParam::Name => "name",
                    ChannelParam::Color => "colour",
                    ChannelParam::MixerTarget => "mixer routing",
                };
                format!("Channel {} {what}", u32::from(channel) + 1)
            }
            Self::Step {
                pattern,
                channel,
                step,
            } => format!(
                "Pattern {pattern}, channel {}, step {}",
                u32::from(channel) + 1,
                u32::from(step) + 1
            ),
            Self::Pattern { pattern, param } => match param {
                PatternParam::Name => format!("Pattern {pattern} name"),
                PatternParam::Color => format!("Pattern {pattern} colour"),
            },
            Self::Playlist { track, param } => {
                let what = match param {
                    PlaylistParam::Mute => "mute",
                    PlaylistParam::Solo => "solo",
                    PlaylistParam::Name => "name",
                    PlaylistParam::Color => "colour",
                };
                format!("Playlist track {track} {what}")
            }
            Self::Plugin { host, param } => match host {
                PluginHost::Channel(c) => {
                    format!(
                        "Channel {} plugin knob {}",
                        u32::from(c) + 1,
                        u32::from(param) + 1
                    )
                }
                PluginHost::MixerSlot { track, slot } => format!(
                    "Mixer {track} slot {} knob {}",
                    u32::from(slot) + 1,
                    u32::from(param) + 1
                ),
            },
            Self::SelectedPattern => "Selected pattern".into(),
            Self::SelectedChannel => "Selected channel".into(),
            Self::SelectedMixerTrack => "Selected mixer track".into(),
        }
    }
}

impl core::fmt::Display for ParamValue {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Bool(b) => f.write_str(if *b { "on" } else { "off" }),
            Self::Float(v) => write!(f, "{v:.3}"),
            Self::Int(v) => write!(f, "{v}"),
            Self::Text(t) => write!(f, "{t}"),
            Self::Color(c) => {
                write!(
                    f,
                    "#{:02X}{:02X}{:02X}",
                    c & 0xFF,
                    (c >> 8) & 0xFF,
                    (c >> 16) & 0xFF
                )
            }
        }
    }
}

/// Live notes and controllers played by a person ("jam" stream).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JamEvent {
    NoteOn {
        note: u8,
        velocity: u8,
    },
    NoteOff {
        note: u8,
    },
    ControlChange {
        controller: u8,
        value: u8,
    },
    /// 0..=16383, centre 8192.
    PitchBend(u16),
    /// Releases every note; sent when a stream stops so no note hangs.
    AllNotesOff,
}

impl JamEvent {
    pub fn check(&self) -> Result<(), ProtoError> {
        let ok = match *self {
            Self::NoteOn { note, velocity } => note < 128 && velocity < 128,
            Self::NoteOff { note } => note < 128,
            Self::ControlChange { controller, value } => controller < 120 && value < 128,
            Self::PitchBend(v) => v < 16_384,
            Self::AllNotesOff => true,
        };
        if ok {
            Ok(())
        } else {
            Err(ProtoError::BadValue)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nan_is_refused_and_range_is_clamped() {
        let key = ParamKey::Mixer {
            track: 1,
            param: MixerParam::Volume,
        };
        assert!(key.sanitize(ParamValue::Float(f32::NAN)).is_err());
        assert!(key.sanitize(ParamValue::Float(f32::INFINITY)).is_err());
        assert_eq!(
            key.sanitize(ParamValue::Float(7.0)),
            Ok(ParamValue::Float(1.0))
        );
        assert!(key.sanitize(ParamValue::Bool(true)).is_err());
    }

    #[test]
    fn bad_indices_are_refused() {
        assert!(
            ParamKey::Mixer {
                track: 127,
                param: MixerParam::Volume
            }
            .check()
            .is_err()
        );
        assert!(
            ParamKey::Mixer {
                track: 1,
                param: MixerParam::EqGain(3)
            }
            .check()
            .is_err()
        );
        assert!(
            ParamKey::Step {
                pattern: 0,
                channel: 0,
                step: 0
            }
            .check()
            .is_err()
        );
        assert!(
            ParamKey::Playlist {
                track: 0,
                param: PlaylistParam::Mute
            }
            .check()
            .is_err()
        );
    }
}
