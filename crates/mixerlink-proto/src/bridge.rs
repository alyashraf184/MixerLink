//! Messages between MixerLink and the FL Studio script, in a small hand-written
//! binary layout that Python's `struct` module can read. All numbers little-endian.
//!
//! ```text
//! key    = tag u8, a u16, b u16, c u16
//! value  = kind u8, then: 1 bool u8 | 2 f32 | 3 i32 | 4 len u16 + UTF-8 | 5 colour u32
//! change = key, guard u32, value
//! text   = len u16 + UTF-8
//! ```

use crate::ProtoError;
use crate::daw::*;
use crate::text::Text;

/// Most changes in one message.
pub const MAX_CHANGES: usize = 128;
pub type BridgeText = Text<200>;

/// What the running FL Studio version can do (bit set in [`Capabilities::features`]).
pub mod feature {
    pub const TRANSPORT: u32 = 1 << 0;
    pub const TEMPO_WRITE: u32 = 1 << 1;
    pub const METRONOME: u32 = 1 << 2;
    pub const SONG_POSITION: u32 = 1 << 3;
    pub const MIXER: u32 = 1 << 4;
    pub const MIXER_ARM: u32 = 1 << 5;
    pub const STEREO_SEPARATION: u32 = 1 << 6;
    pub const MIXER_EQ: u32 = 1 << 7;
    pub const CHANNELS: u32 = 1 << 8;
    pub const CHANNEL_ROUTING: u32 = 1 << 9;
    pub const STEPS: u32 = 1 << 10;
    pub const PATTERNS: u32 = 1 << 11;
    pub const PLAYLIST: u32 = 1 << 12;
    pub const PLUGIN_PARAMS: u32 = 1 << 13;
    pub const JAM: u32 = 1 << 14;
    pub const SAFE_TO_EDIT: u32 = 1 << 15;
    pub const SELECTION: u32 = 1 << 16;

    pub const LABELS: [(u32, &str); 17] = [
        (TRANSPORT, "Transport"),
        (TEMPO_WRITE, "Tempo"),
        (METRONOME, "Metronome"),
        (SONG_POSITION, "Song position"),
        (MIXER, "Mixer"),
        (MIXER_ARM, "Record arm"),
        (STEREO_SEPARATION, "Stereo separation"),
        (MIXER_EQ, "Mixer EQ"),
        (CHANNELS, "Channel Rack"),
        (CHANNEL_ROUTING, "Channel routing"),
        (STEPS, "Step sequencer"),
        (PATTERNS, "Patterns"),
        (PLAYLIST, "Playlist tracks"),
        (PLUGIN_PARAMS, "Plugin knobs"),
        (JAM, "Live notes"),
        (SAFE_TO_EDIT, "Edit safety check"),
        (SELECTION, "Selection"),
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Capabilities {
    /// Echo of the session number from `Hello`; stale answers are ignored.
    pub session: u32,
    /// `general.getVersion()`.
    pub api_version: u16,
    pub features: u32,
    pub script_version: BridgeText,
    pub fl_version: BridgeText,
}

/// One control change, in either direction.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub key: ParamKey,
    pub guard: u32,
    pub value: ParamValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    /// The channel or slot holds something else here.
    GuardMismatch,
    /// Index does not exist in this project.
    OutOfRange,
    Unsupported,
    /// FL Studio reported an error.
    Failed,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BridgeMsg {
    // MixerLink -> FL Studio
    Hello {
        session: u32,
        app_version: BridgeText,
    },
    Ping {
        nonce: u32,
    },
    Set(Vec<Change>),
    RequestState,
    Jam(JamEvent),
    /// Which [`ParamGroup`]s to watch; bit `n` is `ParamGroup::ALL[n]`.
    Configure {
        groups: u8,
    },
    Hint(BridgeText),
    // FL Studio -> MixerLink
    Capabilities(Capabilities),
    Pong {
        nonce: u32,
    },
    Changed(Vec<Change>),
    StateBegin,
    StateEnd,
    Rejected {
        key: ParamKey,
        reason: RejectReason,
    },
    ProjectLoaded,
    Log(BridgeText),
}

pub mod msg_type {
    pub const HELLO: u8 = 0x01;
    pub const PING: u8 = 0x02;
    pub const SET: u8 = 0x10;
    pub const REQUEST_STATE: u8 = 0x11;
    pub const JAM: u8 = 0x12;
    pub const CONFIGURE: u8 = 0x13;
    pub const HINT: u8 = 0x14;
    pub const CAPABILITIES: u8 = 0x41;
    pub const PONG: u8 = 0x42;
    pub const CHANGED: u8 = 0x50;
    pub const STATE_BEGIN: u8 = 0x51;
    pub const STATE_END: u8 = 0x52;
    pub const REJECTED: u8 = 0x53;
    pub const PROJECT_LOADED: u8 = 0x54;
    pub const LOG: u8 = 0x7E;
}

const TRANSPORT: [TransportParam; 6] = [
    TransportParam::Playing,
    TransportParam::Recording,
    TransportParam::SongMode,
    TransportParam::Tempo,
    TransportParam::Metronome,
    TransportParam::SongPosition,
];
const MIXER: [MixerParam; 8] = [
    MixerParam::Volume,
    MixerParam::Pan,
    MixerParam::Mute,
    MixerParam::Solo,
    MixerParam::Armed,
    MixerParam::StereoSeparation,
    MixerParam::Name,
    MixerParam::Color,
];
const CHANNEL: [ChannelParam; 8] = [
    ChannelParam::Volume,
    ChannelParam::Pan,
    ChannelParam::Pitch,
    ChannelParam::Mute,
    ChannelParam::Solo,
    ChannelParam::Name,
    ChannelParam::Color,
    ChannelParam::MixerTarget,
];
const PATTERN: [PatternParam; 2] = [PatternParam::Name, PatternParam::Color];
const PLAYLIST: [PlaylistParam; 4] = [
    PlaylistParam::Mute,
    PlaylistParam::Solo,
    PlaylistParam::Name,
    PlaylistParam::Color,
];
const REASONS: [RejectReason; 4] = [
    RejectReason::GuardMismatch,
    RejectReason::OutOfRange,
    RejectReason::Unsupported,
    RejectReason::Failed,
];

fn code<T: PartialEq>(table: &[T], item: &T) -> Result<u16, ProtoError> {
    let i = table
        .iter()
        .position(|x| x == item)
        .ok_or(ProtoError::Encode)?;
    u16::try_from(i).map_err(|_| ProtoError::Encode)
}
fn item<T: Copy>(table: &[T], code: u16) -> Result<T, ProtoError> {
    table
        .get(usize::from(code))
        .copied()
        .ok_or(ProtoError::BadIndex)
}

/// `(tag, a, b, c)` form of a key.
pub fn key_to_parts(key: &ParamKey) -> Result<(u8, u16, u16, u16), ProtoError> {
    Ok(match key {
        ParamKey::Transport(p) => (1, code(&TRANSPORT, p)?, 0, 0),
        ParamKey::Mixer { track, param } => match param {
            MixerParam::EqGain(b) => (2, *track, 8, u16::from(*b)),
            MixerParam::EqFrequency(b) => (2, *track, 9, u16::from(*b)),
            MixerParam::EqBandwidth(b) => (2, *track, 10, u16::from(*b)),
            other => (2, *track, code(&MIXER, other)?, 0),
        },
        ParamKey::Channel { channel, param } => (3, *channel, code(&CHANNEL, param)?, 0),
        ParamKey::Step {
            pattern,
            channel,
            step,
        } => (4, *pattern, *channel, *step),
        ParamKey::Pattern { pattern, param } => (5, *pattern, code(&PATTERN, param)?, 0),
        ParamKey::Playlist { track, param } => (6, *track, code(&PLAYLIST, param)?, 0),
        ParamKey::Plugin {
            host: PluginHost::Channel(ch),
            param,
        } => (7, *ch, *param, 0),
        ParamKey::Plugin {
            host: PluginHost::MixerSlot { track, slot },
            param,
        } => (8, *track, *param, *slot),
        ParamKey::SelectedPattern => (9, 0, 0, 0),
        ParamKey::SelectedChannel => (10, 0, 0, 0),
        ParamKey::SelectedMixerTrack => (11, 0, 0, 0),
    })
}

/// Reverses [`key_to_parts`] and checks every index.
pub fn key_from_parts(tag: u8, a: u16, b: u16, c: u16) -> Result<ParamKey, ProtoError> {
    let band = || u8::try_from(c).map_err(|_| ProtoError::BadIndex);
    let key = match tag {
        1 => ParamKey::Transport(item(&TRANSPORT, a)?),
        2 => {
            let param = match b {
                8 => MixerParam::EqGain(band()?),
                9 => MixerParam::EqFrequency(band()?),
                10 => MixerParam::EqBandwidth(band()?),
                _ => item(&MIXER, b)?,
            };
            ParamKey::Mixer { track: a, param }
        }
        3 => ParamKey::Channel {
            channel: a,
            param: item(&CHANNEL, b)?,
        },
        4 => ParamKey::Step {
            pattern: a,
            channel: b,
            step: c,
        },
        5 => ParamKey::Pattern {
            pattern: a,
            param: item(&PATTERN, b)?,
        },
        6 => ParamKey::Playlist {
            track: a,
            param: item(&PLAYLIST, b)?,
        },
        7 => ParamKey::Plugin {
            host: PluginHost::Channel(a),
            param: b,
        },
        8 => ParamKey::Plugin {
            host: PluginHost::MixerSlot { track: a, slot: c },
            param: b,
        },
        9 => ParamKey::SelectedPattern,
        10 => ParamKey::SelectedChannel,
        11 => ParamKey::SelectedMixerTrack,
        _ => return Err(ProtoError::Malformed),
    };
    key.check()?;
    Ok(key)
}

struct Writer(Vec<u8>);
impl Writer {
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn text(&mut self, s: &str) -> Result<(), ProtoError> {
        self.u16(u16::try_from(s.len()).map_err(|_| ProtoError::Encode)?);
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
    fn key(&mut self, key: &ParamKey) -> Result<(), ProtoError> {
        let (tag, a, b, c) = key_to_parts(key)?;
        self.0.push(tag);
        self.u16(a);
        self.u16(b);
        self.u16(c);
        Ok(())
    }
    fn changes(&mut self, changes: &[Change]) -> Result<(), ProtoError> {
        if changes.len() > MAX_CHANGES {
            return Err(ProtoError::TooLarge {
                actual: changes.len(),
                max: MAX_CHANGES,
            });
        }
        self.u16(changes.len() as u16);
        for ch in changes {
            self.key(&ch.key)?;
            self.u32(ch.guard);
            match &ch.value {
                ParamValue::Bool(v) => self.0.extend_from_slice(&[1, u8::from(*v)]),
                ParamValue::Float(v) => {
                    self.0.push(2);
                    self.0.extend_from_slice(&v.to_le_bytes());
                }
                ParamValue::Int(v) => {
                    self.0.push(3);
                    self.0.extend_from_slice(&v.to_le_bytes());
                }
                ParamValue::Text(v) => {
                    self.0.push(4);
                    self.text(v)?;
                }
                ParamValue::Color(v) => {
                    self.0.push(5);
                    self.u32(*v);
                }
            }
        }
        Ok(())
    }
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], ProtoError> {
        let (head, tail) = self.0.split_at_checked(n).ok_or(ProtoError::Truncated)?;
        self.0 = tail;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], ProtoError> {
        self.take(N)?.try_into().map_err(|_| ProtoError::Truncated)
    }
    fn u8(&mut self) -> Result<u8, ProtoError> {
        self.array::<1>().map(|[b]| b)
    }
    fn u16(&mut self) -> Result<u16, ProtoError> {
        self.array().map(u16::from_le_bytes)
    }
    fn u32(&mut self) -> Result<u32, ProtoError> {
        self.array().map(u32::from_le_bytes)
    }
    /// FL Studio names may hold anything, so text from the script is cleaned, not refused.
    fn text<const N: usize>(&mut self) -> Result<Text<N>, ProtoError> {
        let len = usize::from(self.u16()?);
        let s = core::str::from_utf8(self.take(len)?).map_err(|_| ProtoError::BadText)?;
        Ok(Text::clean(s))
    }
    fn key(&mut self) -> Result<ParamKey, ProtoError> {
        let (tag, a, b, c) = (self.u8()?, self.u16()?, self.u16()?, self.u16()?);
        key_from_parts(tag, a, b, c)
    }
    fn changes(&mut self) -> Result<Vec<Change>, ProtoError> {
        let n = usize::from(self.u16()?);
        if n > MAX_CHANGES {
            return Err(ProtoError::TooLarge {
                actual: n,
                max: MAX_CHANGES,
            });
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let key = self.key()?;
            let guard = self.u32()?;
            let value = match self.u8()? {
                1 => match self.u8()? {
                    0 => ParamValue::Bool(false),
                    1 => ParamValue::Bool(true),
                    _ => return Err(ProtoError::BadValue),
                },
                2 => ParamValue::Float(f32::from_le_bytes(self.array()?)),
                3 => ParamValue::Int(i32::from_le_bytes(self.array()?)),
                4 => ParamValue::Text(self.text()?),
                5 => ParamValue::Color(self.u32()?),
                _ => return Err(ProtoError::Malformed),
            };
            let value = key.sanitize(value)?;
            out.push(Change { key, guard, value });
        }
        Ok(out)
    }
}

impl BridgeMsg {
    /// `(SysEx message type, body)`.
    pub fn encode(&self) -> Result<(u8, Vec<u8>), ProtoError> {
        let mut w = Writer(Vec::new());
        let t = match self {
            Self::Hello {
                session,
                app_version,
            } => {
                w.u32(*session);
                w.text(app_version)?;
                msg_type::HELLO
            }
            Self::Ping { nonce } => {
                w.u32(*nonce);
                msg_type::PING
            }
            Self::Set(changes) => {
                w.changes(changes)?;
                msg_type::SET
            }
            Self::RequestState => msg_type::REQUEST_STATE,
            Self::Jam(event) => {
                event.check()?;
                let bytes = match *event {
                    JamEvent::NoteOn { note, velocity } => [0, note, velocity],
                    JamEvent::NoteOff { note } => [1, note, 0],
                    JamEvent::ControlChange { controller, value } => [2, controller, value],
                    JamEvent::PitchBend(v) => [3, (v & 0x7F) as u8, (v >> 7) as u8],
                    JamEvent::AllNotesOff => [4, 0, 0],
                };
                w.0.extend_from_slice(&bytes);
                msg_type::JAM
            }
            Self::Configure { groups } => {
                w.0.push(*groups);
                msg_type::CONFIGURE
            }
            Self::Hint(text) => {
                w.text(text)?;
                msg_type::HINT
            }
            Self::Capabilities(c) => {
                w.u32(c.session);
                w.u16(c.api_version);
                w.u32(c.features);
                w.text(&c.script_version)?;
                w.text(&c.fl_version)?;
                msg_type::CAPABILITIES
            }
            Self::Pong { nonce } => {
                w.u32(*nonce);
                msg_type::PONG
            }
            Self::Changed(changes) => {
                w.changes(changes)?;
                msg_type::CHANGED
            }
            Self::StateBegin => msg_type::STATE_BEGIN,
            Self::StateEnd => msg_type::STATE_END,
            Self::Rejected { key, reason } => {
                w.key(key)?;
                w.0.push(code(&REASONS, reason)? as u8);
                msg_type::REJECTED
            }
            Self::ProjectLoaded => msg_type::PROJECT_LOADED,
            Self::Log(text) => {
                w.text(text)?;
                msg_type::LOG
            }
        };
        Ok((t, w.0))
    }

    pub fn decode(t: u8, body: &[u8]) -> Result<Self, ProtoError> {
        let mut r = Reader(body);
        let msg = match t {
            msg_type::HELLO => Self::Hello {
                session: r.u32()?,
                app_version: r.text()?,
            },
            msg_type::PING => Self::Ping { nonce: r.u32()? },
            msg_type::SET => Self::Set(r.changes()?),
            msg_type::REQUEST_STATE => Self::RequestState,
            msg_type::JAM => {
                let [kind, x, y] = r.array()?;
                let event = match kind {
                    0 => JamEvent::NoteOn {
                        note: x,
                        velocity: y,
                    },
                    1 => JamEvent::NoteOff { note: x },
                    2 => JamEvent::ControlChange {
                        controller: x,
                        value: y,
                    },
                    3 if x < 128 => JamEvent::PitchBend(u16::from(x) | (u16::from(y) << 7)),
                    4 => JamEvent::AllNotesOff,
                    _ => return Err(ProtoError::Malformed),
                };
                event.check()?;
                Self::Jam(event)
            }
            msg_type::CONFIGURE => Self::Configure { groups: r.u8()? },
            msg_type::HINT => Self::Hint(r.text()?),
            msg_type::CAPABILITIES => Self::Capabilities(Capabilities {
                session: r.u32()?,
                api_version: r.u16()?,
                features: r.u32()?,
                script_version: r.text()?,
                fl_version: r.text()?,
            }),
            msg_type::PONG => Self::Pong { nonce: r.u32()? },
            msg_type::CHANGED => Self::Changed(r.changes()?),
            msg_type::STATE_BEGIN => Self::StateBegin,
            msg_type::STATE_END => Self::StateEnd,
            msg_type::REJECTED => Self::Rejected {
                key: r.key()?,
                reason: item(&REASONS, u16::from(r.u8()?))?,
            },
            msg_type::PROJECT_LOADED => Self::ProjectLoaded,
            msg_type::LOG => Self::Log(r.text()?),
            _ => return Err(ProtoError::Malformed),
        };
        if r.0.is_empty() {
            Ok(msg)
        } else {
            Err(ProtoError::TrailingBytes)
        }
    }
}

/// Splits a long list of changes into messages that fit the SysEx size limit.
#[must_use]
pub fn batch_changes(changes: Vec<Change>) -> Vec<Vec<Change>> {
    // Worst case per change: 7 key + 4 guard + 1 kind + 2 length + 256 text = 270 bytes.
    const BUDGET: usize = crate::limits::SYSEX_MAX_MESSAGE - 2;
    let mut out: Vec<Vec<Change>> = Vec::new();
    let mut used = usize::MAX;
    for ch in changes {
        let size = 14
            + if let ParamValue::Text(t) = &ch.value {
                t.len()
            } else {
                4
            };
        match out.last_mut() {
            Some(batch) if used + size <= BUDGET && batch.len() < MAX_CHANGES => {
                used += size;
                batch.push(ch);
            }
            _ => {
                used = size;
                out.push(vec![ch]);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn every_key_shape_round_trips() {
        let mut keys = vec![
            ParamKey::Step {
                pattern: 999,
                channel: 3,
                step: 511,
            },
            ParamKey::Plugin {
                host: PluginHost::Channel(4),
                param: 4239,
            },
            ParamKey::Plugin {
                host: PluginHost::MixerSlot {
                    track: 126,
                    slot: 9,
                },
                param: 1,
            },
            ParamKey::SelectedPattern,
            ParamKey::SelectedChannel,
            ParamKey::SelectedMixerTrack,
        ];
        keys.extend(TRANSPORT.map(ParamKey::Transport));
        keys.extend(MIXER.map(|param| ParamKey::Mixer { track: 2, param }));
        keys.extend((0..3).flat_map(|b| {
            [
                MixerParam::EqGain(b),
                MixerParam::EqFrequency(b),
                MixerParam::EqBandwidth(b),
            ]
            .map(|param| ParamKey::Mixer { track: 2, param })
        }));
        keys.extend(CHANNEL.map(|param| ParamKey::Channel { channel: 9, param }));
        keys.extend(PATTERN.map(|param| ParamKey::Pattern { pattern: 1, param }));
        keys.extend(PLAYLIST.map(|param| ParamKey::Playlist { track: 1, param }));
        for key in keys {
            let (t, a, b, c) = key_to_parts(&key).unwrap();
            assert_eq!(key_from_parts(t, a, b, c).unwrap(), key);
        }
    }

    #[test]
    fn batches_always_encode() {
        let key = ParamKey::Mixer {
            track: 1,
            param: MixerParam::Name,
        };
        let value = ParamValue::Text(Label::clean(&"\u{1F3B5}".repeat(64)));
        let many = vec![
            Change {
                key,
                guard: 0,
                value
            };
            500
        ];
        let batches = batch_changes(many);
        assert_eq!(batches.iter().map(Vec::len).sum::<usize>(), 500);
        for b in batches {
            let (t, body) = BridgeMsg::Set(b).encode().unwrap();
            crate::sysex::encode_message(t, 0, &body).unwrap();
        }
    }

    proptest! {
        #[test]
        fn garbage_never_panics(t in any::<u8>(), body in proptest::collection::vec(any::<u8>(), 0..400)) {
            if let Ok(msg) = BridgeMsg::decode(t, &body) {
                let (t2, b2) = msg.encode().unwrap();
                prop_assert_eq!(BridgeMsg::decode(t2, &b2).unwrap(), msg);
            }
        }
    }
}
