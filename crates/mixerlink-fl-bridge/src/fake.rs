//! A pretend FL Studio with a working script, all in memory.
//!
//! It holds a small project, applies edits like the real script, rounds values like FL
//! Studio, and can misbehave on request. Used by tests, the simulator and the demo.

use crate::collector::Collector;
use crate::ports::{
    BridgeError, FROM_FL, FrameSink, KeyboardError, MidiPorts, OnFrame, PortList, TO_FL,
};
use mixerlink_proto::bridge::{
    BridgeMsg, BridgeText, Capabilities, Change, RejectReason, batch_changes, feature,
};
use mixerlink_proto::daw::{
    ChannelParam, JamEvent, Label, MixerParam, ParamGroup, ParamKey, ParamValue, PatternParam,
    PluginHost, TransportParam,
};
use mixerlink_proto::sysex::{Reassembler, decode_frame, encode_message};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Bytes kept while the fake is stalled; more than that is lost, like in a real driver.
const MAX_STALLED: usize = 4096;
/// Like the real script: without a `Ping` for this long it stops talking.
const LINK_TIMEOUT: Duration = Duration::from_secs(5);
/// Like the real script: no live note lasts longer.
const LONGEST_NOTE: Duration = Duration::from_secs(30);
/// FL Studio stores faders as whole numbers up to 12800.
const FADER_STEPS: f32 = 12_800.0;

/// A channel of the pretend project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeChannel {
    /// FL Studio's channel type: 0 sampler, 2 plugin.
    pub kind: u8,
    /// Plugin name, empty for a sampler.
    pub plugin: String,
}

/// The contents of a pretend project.
#[derive(Debug, Clone, PartialEq)]
pub struct FakeProject {
    pub channels: Vec<FakeChannel>,
    /// Plugins in mixer slots, by (track, slot).
    pub slots: BTreeMap<(u16, u16), String>,
    /// How many mixer tracks exist, master included.
    pub mixer_tracks: u16,
    pub values: BTreeMap<ParamKey, ParamValue>,
}

impl Default for FakeProject {
    /// Four drum samplers and one synth, a simple beat, nine mixer tracks.
    fn default() -> Self {
        let mut values = BTreeMap::new();
        let text = |s: &str| ParamValue::Text(Label::clean(s));
        for (param, value) in [
            (TransportParam::Playing, ParamValue::Bool(false)),
            (TransportParam::Recording, ParamValue::Bool(false)),
            (TransportParam::SongMode, ParamValue::Bool(false)),
            (TransportParam::Tempo, ParamValue::Float(130.0)),
            (TransportParam::Metronome, ParamValue::Bool(false)),
        ] {
            values.insert(ParamKey::Transport(param), value);
        }
        let mixer_tracks = 9;
        for track in 0..mixer_tracks {
            let name = match track {
                0 => "Master".to_owned(),
                n => format!("Insert {n}"),
            };
            for (param, value) in [
                (MixerParam::Volume, ParamValue::Float(0.8)),
                (MixerParam::Pan, ParamValue::Float(0.0)),
                (MixerParam::StereoSeparation, ParamValue::Float(0.0)),
                (MixerParam::Mute, ParamValue::Bool(false)),
                (MixerParam::Solo, ParamValue::Bool(false)),
                (MixerParam::Name, text(&name)),
            ] {
                values.insert(ParamKey::Mixer { track, param }, value);
            }
        }
        let names = ["Kick", "Clap", "Hat", "Snare", "Lead"];
        for (channel, name) in (0u16..).zip(names) {
            for (param, value) in [
                (ChannelParam::Volume, ParamValue::Float(0.78125)),
                (ChannelParam::Pan, ParamValue::Float(0.0)),
                (ChannelParam::Mute, ParamValue::Bool(false)),
                (ChannelParam::Name, text(name)),
                (
                    ChannelParam::MixerTarget,
                    ParamValue::Int(i32::from(channel) + 1),
                ),
            ] {
                values.insert(ParamKey::Channel { channel, param }, value);
            }
        }
        for (channel, every) in [(0u16, 4u16), (1, 8), (2, 2)] {
            for step in 0..16 {
                let key = ParamKey::Step {
                    pattern: 1,
                    channel,
                    step,
                };
                values.insert(key, ParamValue::Bool(step % every == 0));
            }
        }
        let name = ParamKey::Pattern {
            pattern: 1,
            param: PatternParam::Name,
        };
        values.insert(name, text("Pattern 1"));
        for param in 0..8 {
            let key = ParamKey::Plugin {
                host: PluginHost::Channel(4),
                param,
            };
            values.insert(key, ParamValue::Float(0.5));
        }
        let mut channels = vec![
            FakeChannel {
                kind: 0,
                plugin: String::new(),
            };
            4
        ];
        channels.push(FakeChannel {
            kind: 2,
            plugin: "3x Osc".into(),
        });
        Self {
            channels,
            slots: BTreeMap::new(),
            mixer_tracks,
            values,
        }
    }
}

impl FakeProject {
    /// Same rule as `guard` in `ml_capabilities.py`: 0 only for controls that need none.
    fn guard(&self, key: &ParamKey) -> u32 {
        let id = match *key {
            ParamKey::Channel { channel, .. }
            | ParamKey::Step { channel, .. }
            | ParamKey::Plugin {
                host: PluginHost::Channel(channel),
                ..
            } => match self.channels.get(usize::from(channel)) {
                Some(c) => format!("{}|{}", c.kind, c.plugin.to_lowercase()),
                None => return 0,
            },
            ParamKey::Plugin {
                host: PluginHost::MixerSlot { track, slot },
                ..
            } => match self.slots.get(&(track, slot)) {
                Some(name) => format!("fx|{}", name.to_lowercase()),
                None => return 0,
            },
            _ => return 0,
        };
        crc32(id.as_bytes()).max(1)
    }

    fn exists(&self, key: &ParamKey) -> bool {
        match *key {
            ParamKey::Mixer { track, .. } => track < self.mixer_tracks,
            ParamKey::Channel { channel, .. } | ParamKey::Step { channel, .. } => {
                usize::from(channel) < self.channels.len()
            }
            ParamKey::Plugin { host, .. } => match host {
                PluginHost::Channel(c) => self
                    .channels
                    .get(usize::from(c))
                    .is_some_and(|c| !c.plugin.is_empty()),
                PluginHost::MixerSlot { track, slot } => self.slots.contains_key(&(track, slot)),
            },
            _ => true,
        }
    }
}

/// CRC-32 (IEEE), bit by bit; only used on short names.
fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

fn rounded(key: &ParamKey, value: ParamValue) -> ParamValue {
    match (key, value) {
        (ParamKey::Transport(TransportParam::Tempo), ParamValue::Float(v)) => {
            ParamValue::Float((v * 1000.0).round() / 1000.0)
        }
        (_, ParamValue::Float(v)) => ParamValue::Float((v * FADER_STEPS).round() / FADER_STEPS),
        (_, other) => other,
    }
}

struct State {
    project: FakeProject,
    ports_exist: bool,
    ports_busy: bool,
    script_runs: bool,
    /// Counts openings, so that a sink from an earlier one is dead.
    opening: u64,
    on_frame: Option<OnFrame>,
    session: Option<u32>,
    last_ping: Instant,
    groups: u8,
    /// The pattern on screen, 1-based.
    open_pattern: u16,
    /// Controls that were reported since the last baseline.
    seen: BTreeSet<ParamKey>,
    collector: Collector,
    reassembler: Reassembler,
    clock: Instant,
    next_id: u16,
    stalled: Option<VecDeque<Vec<u8>>>,
    skip_frames: u32,
    drop_next: u32,
    corrupt_next: u32,
    /// Note -> when it was first played.
    held_notes: BTreeMap<u8, Instant>,
    longest_note: Duration,
    hints: Vec<String>,
    applied: u64,
    /// Name of the MIDI keyboard that is plugged in.
    keyboard: Option<String>,
    keyboard_busy: bool,
    keyboard_opening: u64,
    on_key: Option<OnFrame>,
}

/// See the module documentation. Clones share the same pretend FL Studio.
#[derive(Clone)]
pub struct FakeFl(Arc<Mutex<State>>);

impl std::fmt::Debug for FakeFl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeFl").finish_non_exhaustive()
    }
}

impl Default for FakeFl {
    fn default() -> Self {
        Self::new(FakeProject::default())
    }
}

impl FakeFl {
    #[must_use]
    pub fn new(project: FakeProject) -> Self {
        let now = Instant::now();
        Self(Arc::new(Mutex::new(State {
            project,
            ports_exist: true,
            ports_busy: false,
            script_runs: true,
            opening: 0,
            on_frame: None,
            session: None,
            last_ping: now,
            groups: 0x7F,
            open_pattern: 1,
            seen: BTreeSet::new(),
            collector: Collector::default(),
            reassembler: Reassembler::default(),
            clock: now,
            next_id: 0,
            stalled: None,
            skip_frames: 0,
            drop_next: 0,
            corrupt_next: 0,
            held_notes: BTreeMap::new(),
            longest_note: LONGEST_NOTE,
            hints: Vec::new(),
            applied: 0,
            keyboard: None,
            keyboard_busy: false,
            keyboard_opening: 0,
            on_key: None,
        })))
    }

    /// The ports to hand to [`Bridge::start`](crate::Bridge::start).
    #[must_use]
    pub fn ports(&self) -> Arc<dyn MidiPorts> {
        Arc::new(self.clone())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // ------------------------------------------------------------ the user

    /// The user moves a control. Returns false if FL Studio has no such control.
    pub fn user_edit(&self, key: ParamKey, value: ParamValue) -> bool {
        let mut s = self.lock();
        let Ok(value) = key.sanitize(value) else {
            return false;
        };
        if !s.project.exists(&key) {
            return false;
        }
        let value = rounded(&key, value);
        let old = s.project.values.insert(key, value.clone());
        if old.as_ref() != Some(&value) {
            s.report(key);
        }
        true
    }

    /// The user opens another project.
    pub fn load_project(&self, project: FakeProject) {
        let mut s = self.lock();
        s.project = project;
        s.open_pattern = 1;
        s.seen.clear();
        s.held_notes.clear();
        if s.is_linked() {
            s.send(&BridgeMsg::ProjectLoaded);
        }
    }

    /// The user opens a pattern. Steps seen for the first time are reported as state.
    pub fn open_pattern(&self, pattern: u16) {
        let mut s = self.lock();
        s.open_pattern = pattern;
        let keys = s.project.values.keys();
        let new: Vec<ParamKey> = keys
            .filter(|k| matches!(k, ParamKey::Step { .. }) && s.in_view(k) && !s.seen.contains(k))
            .copied()
            .collect();
        if s.is_linked() && !s.seen.is_empty() && !new.is_empty() {
            s.send_state(new, true);
        }
    }

    // ------------------------------------------------------------ what a test can see

    #[must_use]
    pub fn value(&self, key: &ParamKey) -> Option<ParamValue> {
        self.lock().project.values.get(key).cloned()
    }

    #[must_use]
    pub fn project(&self) -> FakeProject {
        self.lock().project.clone()
    }

    #[must_use]
    pub fn guard(&self, key: &ParamKey) -> u32 {
        self.lock().project.guard(key)
    }

    #[must_use]
    pub fn held_notes(&self) -> Vec<u8> {
        let mut s = self.lock();
        s.end_old_notes();
        s.held_notes.keys().copied().collect()
    }

    // ------------------------------------------------------------ the MIDI keyboard

    pub fn plug_keyboard(&self, name: &str) {
        self.lock().keyboard = Some(name.to_owned());
    }

    pub fn unplug_keyboard(&self) {
        let mut s = self.lock();
        (s.keyboard, s.on_key) = (None, None);
    }

    /// Another program uses the keyboard.
    pub fn set_keyboard_busy(&self, busy: bool) {
        self.lock().keyboard_busy = busy;
    }

    /// The keyboard sends one MIDI message. Returns false if nobody listens.
    pub fn press_key(&self, message: &[u8]) -> bool {
        let mut s = self.lock();
        let Some(on_key) = &mut s.on_key else {
            return false;
        };
        on_key(message);
        true
    }

    #[must_use]
    pub fn hints(&self) -> Vec<String> {
        self.lock().hints.clone()
    }

    /// How many remote edits were made.
    #[must_use]
    pub fn applied(&self) -> u64 {
        self.lock().applied
    }

    // ------------------------------------------------------------ trouble

    /// Adds or removes the two ports, like starting or quitting loopMIDI.
    pub fn set_ports_exist(&self, exist: bool) {
        let mut s = self.lock();
        s.ports_exist = exist;
        if !exist {
            s.on_frame = None;
        }
    }

    pub fn set_ports_busy(&self, busy: bool) {
        self.lock().ports_busy = busy;
    }

    /// Starts or stops the script, like starting or quitting FL Studio.
    pub fn set_script_running(&self, runs: bool) {
        let mut s = self.lock();
        s.script_runs = runs;
        s.session = None;
        s.held_notes.clear();
    }

    /// While stalled nothing is answered, like FL Studio showing a dialog. Afterwards the
    /// waiting messages are handled all at once.
    pub fn set_stalled(&self, stalled: bool) {
        let mut s = self.lock();
        if stalled {
            s.stalled.get_or_insert_default();
        } else if let Some(waiting) = s.stalled.take() {
            for bytes in waiting {
                s.receive(&bytes);
            }
        }
    }

    /// Every note ends after this time. Tests use a short one instead of 30 seconds.
    pub fn set_longest_note(&self, limit: Duration) {
        self.lock().longest_note = limit;
    }

    /// Lets `skip` frames pass, then loses `n`. Counts both directions.
    pub fn drop_frames(&self, skip: u32, n: u32) {
        let mut s = self.lock();
        (s.skip_frames, s.drop_next) = (skip, n);
    }

    /// Lets `skip` frames pass, then damages `n`. Counts both directions.
    pub fn corrupt_frames(&self, skip: u32, n: u32) {
        let mut s = self.lock();
        (s.skip_frames, s.corrupt_next) = (skip, n);
    }
}

impl State {
    fn is_linked(&self) -> bool {
        self.script_runs && self.session.is_some() && self.last_ping.elapsed() < LINK_TIMEOUT
    }

    /// Applies the requested trouble. `None` = the frame is lost.
    fn disturb(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        if self.skip_frames > 0 {
            self.skip_frames -= 1;
            return Some(frame.to_vec());
        }
        if self.drop_next > 0 {
            self.drop_next -= 1;
            return None;
        }
        let mut frame = frame.to_vec();
        if self.corrupt_next > 0 {
            self.corrupt_next -= 1;
            if let Some(byte) = frame.get_mut(8) {
                *byte ^= 1;
            }
        }
        Some(frame)
    }

    fn send(&mut self, message: &BridgeMsg) {
        self.next_id = (self.next_id + 1) & 0x3FFF;
        let frames = message
            .encode()
            .and_then(|(t, body)| encode_message(t, self.next_id, &body));
        for frame in frames.unwrap_or_default() {
            if let (Some(frame), Some(on_frame)) = (self.disturb(&frame), &mut self.on_frame) {
                on_frame(&frame);
            }
        }
    }

    fn end_old_notes(&mut self) {
        let limit = self.longest_note;
        self.held_notes.retain(|_, start| start.elapsed() < limit);
    }

    fn watches(&self, key: &ParamKey) -> bool {
        ParamGroup::ALL
            .iter()
            .position(|g| *g == key.group())
            .is_some_and(|n| self.groups & (1 << n) != 0)
    }

    fn change(&self, key: ParamKey) -> Option<Change> {
        Some(Change {
            key,
            guard: self.project.guard(&key),
            value: self.project.values.get(&key)?.clone(),
        })
    }

    /// Sends the given controls as state. `addition` = not a new baseline.
    fn send_state(&mut self, keys: Vec<ParamKey>, addition: bool) {
        let changes = keys.iter().filter_map(|k| self.change(*k)).collect();
        self.seen.extend(keys);
        self.send(&BridgeMsg::StateBegin);
        if addition {
            self.send(&BridgeMsg::Changed(Vec::new()));
        }
        for batch in batch_changes(changes) {
            self.send(&BridgeMsg::Changed(batch));
        }
        self.send(&BridgeMsg::StateEnd);
    }

    /// The real script sees only the steps of the pattern that is open.
    fn in_view(&self, key: &ParamKey) -> bool {
        self.watches(key)
            && match key {
                ParamKey::Step { pattern, .. } => *pattern == self.open_pattern,
                ParamKey::Plugin { .. } => false,
                _ => true,
            }
    }

    fn report(&mut self, key: ParamKey) {
        if self.is_linked()
            && self.watches(&key)
            && let Some(change) = self.change(key)
        {
            self.send(&BridgeMsg::Changed(vec![change]));
        }
    }

    fn receive(&mut self, bytes: &[u8]) {
        if !self.script_runs {
            return;
        }
        let mut frames = Vec::new();
        self.collector.feed(bytes, |f| frames.push(f));
        for frame in frames {
            let Some(Ok(frame)) = self.disturb(&frame).map(|f| decode_frame(&f)) else {
                continue;
            };
            let now_ms = u64::try_from(self.clock.elapsed().as_millis()).unwrap_or(0);
            if let Some((t, body)) = self.reassembler.push(frame, now_ms)
                && let Ok(message) = BridgeMsg::decode(t, &body)
            {
                self.handle(message);
            }
        }
    }

    fn handle(&mut self, message: BridgeMsg) {
        if let BridgeMsg::Hello { session, .. } = message {
            self.session = Some(session);
            self.last_ping = Instant::now();
            self.send(&BridgeMsg::Capabilities(Capabilities {
                session,
                api_version: 38,
                features: feature::LABELS.iter().fold(0, |all, (bit, _)| all | bit),
                script_version: BridgeText::clean(env!("CARGO_PKG_VERSION")),
                fl_version: BridgeText::clean("pretend FL Studio"),
            }));
            return;
        }
        if !self.is_linked() {
            return;
        }
        self.end_old_notes();
        match message {
            BridgeMsg::Ping { nonce } => {
                self.last_ping = Instant::now();
                self.send(&BridgeMsg::Pong { nonce });
            }
            BridgeMsg::Configure { groups } => self.groups = groups,
            BridgeMsg::Hint(text) => {
                if self.hints.len() < 1000 {
                    self.hints.push(text.to_string());
                }
            }
            BridgeMsg::RequestState => {
                let keys = self.project.values.keys();
                let keys = keys.filter(|k| self.in_view(k)).copied().collect();
                self.seen.clear();
                self.send_state(keys, false);
            }
            BridgeMsg::Set(changes) => {
                for change in changes {
                    self.apply(change);
                }
            }
            BridgeMsg::Jam(event) => match event {
                JamEvent::NoteOn { note, velocity } if velocity > 0 => {
                    // A repeated note keeps its first start, so it cannot last for ever.
                    self.held_notes.entry(note).or_insert_with(Instant::now);
                }
                JamEvent::NoteOn { note, .. } | JamEvent::NoteOff { note } => {
                    self.held_notes.remove(&note);
                }
                JamEvent::AllNotesOff => self.held_notes.clear(),
                JamEvent::ControlChange { .. } | JamEvent::PitchBend(_) => {}
            },
            _ => {}
        }
    }

    fn apply(&mut self, change: Change) {
        let Change { key, guard, value } = change;
        let reason = if !self.project.exists(&key) {
            Some(RejectReason::OutOfRange)
        } else if key.has_guard() && (guard == 0 || guard != self.project.guard(&key)) {
            Some(RejectReason::GuardMismatch)
        } else {
            None
        };
        if let Some(reason) = reason {
            self.send(&BridgeMsg::Rejected { key, reason });
            return;
        }
        self.applied += 1;
        self.project.values.insert(key, rounded(&key, value));
        // The real script usually swallows this echo, but cannot always. Sending it every
        // time makes sure the rest of MixerLink copes with it.
        self.report(key);
    }
}

struct FakeKeyboard {
    fl: FakeFl,
    opening: u64,
}

impl Drop for FakeKeyboard {
    fn drop(&mut self) {
        let mut s = self.fl.lock();
        if s.keyboard_opening == self.opening {
            s.on_key = None;
        }
    }
}

struct FakeSink {
    fl: FakeFl,
    opening: u64,
}

impl FrameSink for FakeSink {
    fn send(&mut self, frame: &[u8]) -> Result<(), BridgeError> {
        let mut s = self.fl.lock();
        if s.opening != self.opening || !s.ports_exist {
            return Err(BridgeError::PortMissing(TO_FL));
        }
        if let Some(waiting) = &mut s.stalled {
            if waiting.len() < MAX_STALLED {
                waiting.push_back(frame.to_vec());
            }
            return Ok(());
        }
        s.receive(frame);
        Ok(())
    }
}

impl Drop for FakeSink {
    fn drop(&mut self) {
        let mut s = self.fl.lock();
        if s.opening == self.opening {
            s.on_frame = None;
        }
    }
}

impl MidiPorts for FakeFl {
    fn list(&self) -> Result<PortList, BridgeError> {
        let s = self.lock();
        let named = |name: &str| s.ports_exist.then(|| name.to_owned()).into_iter();
        Ok(PortList {
            inputs: named(FROM_FL).chain(s.keyboard.clone()).collect(),
            outputs: named(TO_FL).collect(),
        })
    }

    fn open_keyboard(
        &self,
        name: &str,
        on_message: OnFrame,
    ) -> Result<Box<dyn Send>, KeyboardError> {
        let mut s = self.lock();
        if s.keyboard.as_deref() != Some(name) {
            return Err(KeyboardError::Missing);
        }
        if s.keyboard_busy {
            return Err(KeyboardError::Busy);
        }
        s.keyboard_opening += 1;
        s.on_key = Some(on_message);
        Ok(Box::new(FakeKeyboard {
            fl: self.clone(),
            opening: s.keyboard_opening,
        }))
    }

    fn open(&self, on_frame: OnFrame) -> Result<Box<dyn FrameSink>, BridgeError> {
        let mut s = self.lock();
        if !s.ports_exist {
            return Err(BridgeError::PortMissing(TO_FL));
        }
        if s.ports_busy {
            return Err(BridgeError::PortBusy(TO_FL));
        }
        s.opening += 1;
        s.on_frame = Some(on_frame);
        Ok(Box::new(FakeSink {
            fl: self.clone(),
            opening: s.opening,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_is_the_common_one() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}
