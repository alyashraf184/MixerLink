//! The user's own MIDI keyboard, for sending live notes.
//!
//! FL Studio tells a script only what arrives on the script's own port, never what is played
//! on another keyboard. So MixerLink listens to the keyboard itself.
//!
//! One thread looks after the keyboard, because Windows MIDI calls may block. It opens the
//! wanted one, notices when it is unplugged, and tries again later.

use crate::ports::{KeyboardError, MidiPorts, OnFrame};
use mixerlink_proto::daw::JamEvent;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;
use tokio::sync::mpsc;

/// Our own cables all start like this. Listening to one would send notes in a circle.
const OWN_PORTS: &str = "MixerLink";
const QUEUE: usize = 1_024;
const MAX_LISTED: usize = 64;
pub const LOOK_EVERY: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyboardState {
    /// The user has not chosen a keyboard.
    #[default]
    Off,
    /// Not plugged in, or its name changed.
    Missing,
    /// Another program holds it, usually FL Studio.
    Busy,
    Ready,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyboardEvent {
    /// The keyboards that can be chosen.
    Found(Vec<String>),
    State(KeyboardState),
    /// Something was played. `AllNotesOff` also comes when the keyboard goes away.
    Played(JamEvent),
}

/// Dropping it closes the keyboard.
#[derive(Debug)]
pub struct Keyboard {
    wanted: std_mpsc::Sender<Option<String>>,
}

impl Keyboard {
    /// Starts looking for keyboards every `look_every`. Opens none before
    /// [`listen_to`](Self::listen_to).
    #[must_use]
    pub fn start(
        ports: Arc<dyn MidiPorts>,
        look_every: Duration,
    ) -> (Self, mpsc::Receiver<KeyboardEvent>) {
        let (events, receiver) = mpsc::channel(QUEUE);
        let (wanted, orders) = std_mpsc::channel();
        let watcher = Watcher {
            ports,
            events,
            wanted: None,
            open: None,
            state: KeyboardState::Off,
            found: Vec::new(),
        };
        let thread = std::thread::Builder::new().name("midi-keyboard".into());
        if let Err(error) = thread.spawn(move || watcher.run(&orders, look_every)) {
            tracing::warn!(%error, "no thread for the MIDI keyboard");
        }
        (Self { wanted }, receiver)
    }

    /// Listens to the keyboard with this name from now on, or to none.
    pub fn listen_to(&self, name: Option<String>) {
        // Fails only without the thread, and then there is nothing to listen with.
        let _ = self.wanted.send(name);
    }
}

struct Open {
    /// Never read, but dropping it closes the keyboard.
    _input: Box<dyn Send>,
    /// Something did not fit into the queue, perhaps the end of a note.
    lost: Arc<AtomicBool>,
}

struct Watcher {
    ports: Arc<dyn MidiPorts>,
    events: mpsc::Sender<KeyboardEvent>,
    wanted: Option<String>,
    open: Option<Open>,
    state: KeyboardState,
    found: Vec<String>,
}

impl Watcher {
    fn run(mut self, orders: &std_mpsc::Receiver<Option<String>>, look_every: Duration) {
        while self.look().is_some() {
            match orders.recv_timeout(look_every) {
                Ok(name) => {
                    if name != self.wanted {
                        self.wanted = name;
                        if self.close().is_none() {
                            return;
                        }
                    }
                }
                Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                Err(std_mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// `None` when nobody listens any more.
    fn tell(&self, event: KeyboardEvent) -> Option<()> {
        self.events.blocking_send(event).ok()
    }

    /// Closes the keyboard and ends what was played on it.
    fn close(&mut self) -> Option<()> {
        if self.open.take().is_some() {
            self.tell(KeyboardEvent::Played(JamEvent::AllNotesOff))?;
        }
        Some(())
    }

    fn look(&mut self) -> Option<()> {
        let mut found = self.ports.list().unwrap_or_default().inputs;
        found.retain(|name| !name.starts_with(OWN_PORTS));
        found.truncate(MAX_LISTED);
        if found != self.found {
            self.found.clone_from(&found);
            self.tell(KeyboardEvent::Found(found))?;
        }
        let state = match self.wanted.clone() {
            None => KeyboardState::Off,
            Some(name) if !self.found.contains(&name) => {
                self.close()?;
                KeyboardState::Missing
            }
            Some(name) => self.keep_open(&name)?,
        };
        if state != self.state {
            self.state = state;
            self.tell(KeyboardEvent::State(state))?;
        }
        Some(())
    }

    fn keep_open(&mut self, name: &str) -> Option<KeyboardState> {
        if let Some(open) = &self.open {
            if open.lost.swap(false, Ordering::Relaxed) {
                self.tell(KeyboardEvent::Played(JamEvent::AllNotesOff))?;
            }
            return Some(KeyboardState::Ready);
        }
        let lost = Arc::new(AtomicBool::new(false));
        let on_message = listener(self.events.clone(), Arc::clone(&lost));
        Some(match self.ports.open_keyboard(name, on_message) {
            Ok(input) => {
                self.open = Some(Open {
                    _input: input,
                    lost,
                });
                KeyboardState::Ready
            }
            Err(KeyboardError::Busy) => KeyboardState::Busy,
            Err(_) => KeyboardState::Missing,
        })
    }
}

/// Runs on a thread that belongs to Windows, so it must never wait.
fn listener(events: mpsc::Sender<KeyboardEvent>, lost: Arc<AtomicBool>) -> OnFrame {
    Box::new(move |bytes| {
        if let Some(event) = parse(bytes)
            && events.try_send(KeyboardEvent::Played(event)).is_err()
        {
            lost.store(true, Ordering::Relaxed);
        }
    })
}

/// Turns one MIDI message into something we can send. Channels are ignored. Pitch bend is
/// left out, because FL Studio offers no function to play it on the other side.
fn parse(bytes: &[u8]) -> Option<JamEvent> {
    let &[status, first, second] = bytes else {
        return None;
    };
    if first > 127 || second > 127 {
        return None;
    }
    match status & 0xF0 {
        0x90 if second > 0 => Some(JamEvent::NoteOn {
            note: first,
            velocity: second,
        }),
        // Many keyboards end a note by starting it with velocity 0.
        0x80 | 0x90 => Some(JamEvent::NoteOff { note: first }),
        // 120 is "all sound off", 123 is "all notes off".
        0xB0 if matches!(first, 120 | 123) => Some(JamEvent::AllNotesOff),
        0xB0 if first < 120 => Some(JamEvent::ControlChange {
            controller: first,
            value: second,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeFl;

    const LOOK: Duration = Duration::from_millis(10);
    const KEYS: &str = "Tiny Keys";

    fn next(events: &mut mpsc::Receiver<KeyboardEvent>) -> KeyboardEvent {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime
            .block_on(async { tokio::time::timeout(Duration::from_secs(20), events.recv()).await })
            .unwrap()
            .unwrap()
    }

    #[test]
    fn only_useful_messages_are_understood() {
        let on = |note, velocity| Some(JamEvent::NoteOn { note, velocity });
        assert_eq!(parse(&[0x90, 60, 100]), on(60, 100));
        assert_eq!(parse(&[0x9F, 127, 1]), on(127, 1));
        let off = Some(JamEvent::NoteOff { note: 60 });
        assert_eq!(parse(&[0x90, 60, 0]), off);
        assert_eq!(parse(&[0x83, 60, 64]), off);
        assert_eq!(parse(&[0xB0, 123, 0]), Some(JamEvent::AllNotesOff));
        assert_eq!(
            parse(&[0xB0, 1, 9]),
            Some(JamEvent::ControlChange {
                controller: 1,
                value: 9
            })
        );
        for bad in [
            &[][..],
            &[0x90],
            &[0x90, 60],
            &[0x90, 60, 100, 0],
            &[0x90, 128, 1],
            &[0x90, 1, 255],
            &[0xB0, 121, 0],
            &[0xE0, 0, 64],
            &[0xF0, 1, 0xF7],
            &[60, 60, 60],
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
        // Whatever is understood is valid for the network.
        for status in 0..=255 {
            for value in 0..=255 {
                assert!(parse(&[status, value, 127]).is_none_or(|e| e.check().is_ok()));
            }
        }
    }

    #[test]
    fn a_keyboard_comes_goes_and_comes_back() {
        use KeyboardEvent::{Found, Played, State};
        let fl = FakeFl::default();
        let (keyboard, mut events) = Keyboard::start(fl.ports(), LOOK);
        keyboard.listen_to(Some(KEYS.into()));
        // MixerLink's own cable exists all the time, but is never offered.
        assert_eq!(next(&mut events), State(KeyboardState::Missing));
        fl.set_keyboard_busy(true);
        fl.plug_keyboard(KEYS);
        assert_eq!(next(&mut events), Found(vec![KEYS.into()]));
        assert_eq!(next(&mut events), State(KeyboardState::Busy));
        fl.set_keyboard_busy(false);
        assert_eq!(next(&mut events), State(KeyboardState::Ready));

        assert!(fl.press_key(&[0x90, 60, 100]));
        let note = JamEvent::NoteOn {
            note: 60,
            velocity: 100,
        };
        assert_eq!(next(&mut events), Played(note));
        fl.unplug_keyboard();
        assert_eq!(next(&mut events), Found(vec![]));
        assert_eq!(next(&mut events), Played(JamEvent::AllNotesOff));
        assert_eq!(next(&mut events), State(KeyboardState::Missing));
        fl.plug_keyboard(KEYS);
        assert_eq!(next(&mut events), Found(vec![KEYS.into()]));
        assert_eq!(next(&mut events), State(KeyboardState::Ready));

        keyboard.listen_to(None);
        assert_eq!(next(&mut events), Played(JamEvent::AllNotesOff));
        assert_eq!(next(&mut events), State(KeyboardState::Off));
        assert!(!fl.press_key(&[0x90, 60, 100]), "it was not closed");
    }

    #[test]
    fn lost_messages_end_all_notes() {
        let fl = FakeFl::default();
        fl.plug_keyboard(KEYS);
        let (keyboard, mut events) = Keyboard::start(fl.ports(), LOOK);
        keyboard.listen_to(Some(KEYS.into()));
        while next(&mut events) != KeyboardEvent::State(KeyboardState::Ready) {}
        for _ in 0..=QUEUE {
            assert!(fl.press_key(&[0x90, 60, 100]));
        }
        while next(&mut events) != KeyboardEvent::Played(JamEvent::AllNotesOff) {}
    }

    #[test]
    fn dropping_it_closes_the_keyboard() {
        let fl = FakeFl::default();
        fl.plug_keyboard(KEYS);
        let (keyboard, mut events) = Keyboard::start(fl.ports(), LOOK);
        keyboard.listen_to(Some(KEYS.into()));
        while next(&mut events) != KeyboardEvent::State(KeyboardState::Ready) {}
        drop(keyboard);
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while fl.press_key(&[0x90, 60, 100]) {
            assert!(std::time::Instant::now() < end, "still open");
            std::thread::sleep(LOOK);
        }
    }
}
