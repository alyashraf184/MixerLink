//! Live notes, in both directions.
//!
//! ```text
//! room -----------> FL Studio      notes of others, when the user wants to hear them
//! my keyboard ----> room           my notes, when I chose a keyboard and may send edits
//!            \----> FL Studio      so that I hear myself
//! ```
//!
//! A note that never ends is the worst that can happen. So whoever starts a note is
//! remembered, on both sides, until it has ended.

use super::{Coordinator, Limiter};
use mixerlink_fl_bridge::{Keyboard, KeyboardEvent, KeyboardState};
use mixerlink_net::Target;
use mixerlink_proto::PeerId;
use mixerlink_proto::compat::Severity;
use mixerlink_proto::daw::JamEvent;
use mixerlink_proto::sync_msg::SyncMsg;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use tokio::time::Instant;

/// The room allows 500 messages per second. These limits stay below 450: at most this many
/// notes start (and end) per second, ...
const MAX_STARTS: usize = 100;
/// ... and this many knobs are sent each time.
const KNOBS_AT_ONCE: usize = 5;
const KNOBS_EVERY: Duration = Duration::from_millis(20);

/// `None` is the user of this PC.
type Player = Option<PeerId>;

/// Which notes sound in the local FL Studio because of whom.
#[derive(Debug, Default)]
struct Held(BTreeMap<Player, BTreeSet<u8>>);

impl Held {
    fn start(&mut self, player: Player, note: u8) {
        self.0.entry(player).or_default().insert(note);
    }

    fn sounds(&self, note: u8) -> bool {
        self.0.values().any(|notes| notes.contains(&note))
    }

    /// Whether the note must stop now: this player held it, and nobody else does.
    fn end(&mut self, player: Player, note: u8) -> bool {
        let held = self.0.get_mut(&player).is_some_and(|n| n.remove(&note));
        held && !self.sounds(note)
    }

    /// Notes that must stop now.
    fn end_all(&mut self, player: Player) -> Vec<u8> {
        let notes = self.0.remove(&player).unwrap_or_default();
        notes.into_iter().filter(|n| !self.sounds(*n)).collect()
    }
}

pub(super) struct LiveNotes {
    keyboard: Keyboard,
    /// Keyboards that can be chosen.
    pub found: Vec<String>,
    pub state: KeyboardState,
    held: Held,
    /// My notes that sound at the others.
    sent: BTreeSet<u8>,
    starts: Limiter,
    /// Newest value of every knob that still has to be sent.
    knobs: BTreeMap<u8, u8>,
    next_knobs: Instant,
}

impl LiveNotes {
    pub fn new(keyboard: Keyboard) -> Self {
        Self {
            keyboard,
            found: Vec::new(),
            state: KeyboardState::Off,
            held: Held::default(),
            sent: BTreeSet::new(),
            starts: Limiter::new(MAX_STARTS, Duration::from_secs(1)),
            knobs: BTreeMap::new(),
            next_knobs: Instant::now(),
        }
    }

    pub fn listen_to(&self, keyboard: Option<String>) {
        self.keyboard.listen_to(keyboard);
    }

    /// FL Studio is gone, and all notes with it.
    pub fn fl_studio_lost(&mut self) {
        self.held.0.clear();
    }

    /// The room is out of reach, or I may no longer play. The others end my notes themselves.
    pub fn room_lost(&mut self) {
        self.sent.clear();
        self.knobs.clear();
    }

    pub fn wake_at(&self) -> Option<Instant> {
        (!self.knobs.is_empty()).then_some(self.next_knobs)
    }
}

impl Coordinator {
    // ----- from the room -----

    pub(super) async fn play(&mut self, from: PeerId, origin: PeerId, event: JamEvent) {
        let may_play = self.config.jam_enabled && !self.paused && !self.dry_run;
        let Some(live) = self.live() else { return };
        let origin = if live.is_host() { from } else { origin };
        // A note can still be on its way when its player loses the right to play. Nobody
        // would ever end it. Ending notes is always fine.
        let may_start = live.peer(origin).is_some_and(|p| p.role.may_send_edits());
        let event = match event {
            JamEvent::NoteOn { note, velocity: 0 } => JamEvent::NoteOff { note },
            other => other,
        };
        if !may_start && !matches!(event, JamEvent::NoteOff { .. } | JamEvent::AllNotesOff) {
            return;
        }
        if live.is_host()
            && let Some(net) = &live.net
        {
            let msg = SyncMsg::Jam { origin, event };
            let _ = net.send_sync(Target::AllExcept(from), msg).await;
        }
        if may_play && live.my_role().receives_edits() {
            self.sound(Some(origin), event).await;
        }
    }

    /// Plays or ends something in the local FL Studio.
    async fn sound(&mut self, player: Player, event: JamEvent) {
        match event {
            JamEvent::NoteOn { note, .. } => self.notes.held.start(player, note),
            JamEvent::NoteOff { note } => {
                if !self.notes.held.end(player, note) {
                    return;
                }
            }
            JamEvent::AllNotesOff => {
                for note in self.notes.held.end_all(player) {
                    self.bridge.jam(JamEvent::NoteOff { note }).await;
                }
                return;
            }
            JamEvent::ControlChange { .. } | JamEvent::PitchBend(_) => {}
        }
        self.bridge.jam(event).await;
    }

    /// Ends the live notes of others in the local FL Studio.
    pub(super) async fn silence(&mut self) {
        self.end_notes_of(|_| true).await;
    }

    /// Whoever left or may no longer play cannot end their notes themselves.
    pub(super) async fn end_stuck_notes(&mut self) {
        let playing: Vec<PeerId> = match self.live() {
            Some(live) => {
                let may_play = live.roster.iter().filter(|p| p.role.may_send_edits());
                may_play.map(|p| p.id).collect()
            }
            None => Vec::new(),
        };
        self.end_notes_of(|peer| !playing.contains(&peer)).await;
    }

    async fn end_notes_of(&mut self, whom: impl Fn(PeerId) -> bool) {
        let players: Vec<PeerId> = self.notes.held.0.keys().copied().flatten().collect();
        for player in players.into_iter().filter(|p| whom(*p)) {
            self.sound(Some(player), JamEvent::AllNotesOff).await;
        }
    }

    // ----- from my keyboard -----

    pub(super) async fn keyboard_event(&mut self, event: KeyboardEvent) {
        match event {
            KeyboardEvent::Played(event) => return self.played_here(event).await,
            KeyboardEvent::Found(names) => self.notes.found = names,
            KeyboardEvent::State(state) => {
                self.notes.state = state;
                if state == KeyboardState::Busy {
                    self.notice(
                        Severity::Warning,
                        "Another program, probably FL Studio, uses your MIDI keyboard. Switch it off in FL Studio under Options > MIDI settings. MixerLink then plays it there for you.",
                    );
                }
            }
        }
        self.changed();
    }

    async fn played_here(&mut self, event: JamEvent) {
        let ends = matches!(event, JamEvent::NoteOff { .. } | JamEvent::AllNotesOff);
        if ends || self.config.keyboard_plays_here {
            self.sound(None, event).await;
        }
        let may_send = !self.paused
            && self
                .live()
                .is_some_and(|live| live.net.is_some() && live.my_role().may_send_edits());
        match event {
            JamEvent::NoteOn { note, .. } => {
                if may_send && self.notes.starts.allow() {
                    self.notes.sent.insert(note);
                    self.send_live(event).await;
                }
            }
            JamEvent::NoteOff { note } => {
                if self.notes.sent.remove(&note) {
                    self.send_live(event).await;
                }
            }
            JamEvent::AllNotesOff => self.stop_sending_notes().await,
            JamEvent::ControlChange { controller, value } => {
                if may_send {
                    self.notes.knobs.insert(controller, value);
                }
            }
            JamEvent::PitchBend(_) => {}
        }
    }

    /// Ends my notes at the others.
    pub(super) async fn stop_sending_notes(&mut self) {
        let playing = !self.notes.sent.is_empty();
        self.notes.room_lost();
        if playing {
            self.send_live(JamEvent::AllNotesOff).await;
        }
    }

    /// A turning knob sends far more values than anybody needs. Only the newest one goes out.
    pub(super) async fn send_knobs(&mut self, now: Instant) {
        if self.notes.wake_at().is_none_or(|at| at > now) {
            return;
        }
        self.notes.next_knobs = now + KNOBS_EVERY;
        for _ in 0..KNOBS_AT_ONCE {
            let Some((controller, value)) = self.notes.knobs.pop_first() else {
                break;
            };
            let event = JamEvent::ControlChange { controller, value };
            self.send_live(event).await;
        }
    }

    async fn send_live(&self, event: JamEvent) {
        let Some(live) = self.live() else { return };
        let Some(net) = &live.net else { return };
        let target = if live.is_host() {
            Target::All
        } else {
            Target::Host
        };
        let origin = live.me;
        let _ = net.send_sync(target, SyncMsg::Jam { origin, event }).await;
    }

    /// The settings changed.
    pub(super) async fn keyboard_settings(&mut self, old_keyboard: Option<&str>) {
        if old_keyboard != self.config.keyboard.as_deref() {
            self.notes.listen_to(self.config.keyboard.clone());
        }
        if !self.config.keyboard_plays_here {
            self.sound(None, JamEvent::AllNotesOff).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_ends_when_its_last_player_lets_go() {
        let (me, ari) = (None, Some(PeerId([2; 16])));
        let mut held = Held::default();
        held.start(me, 60);
        held.start(ari, 60);
        held.start(ari, 64);
        assert!(!held.end(me, 60));
        assert!(!held.end(me, 60) && !held.end(me, 64), "not held by me");
        assert!(held.end(ari, 60));
        held.start(me, 64);
        held.start(ari, 67);
        assert_eq!(held.end_all(ari), [67]);
        assert_eq!(held.end_all(me), [64]);
        assert!(held.end_all(me).is_empty());
    }
}
