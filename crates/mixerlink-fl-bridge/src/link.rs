//! The link to the FL Studio script: one tokio task that owns all state.
//!
//! See "Link states" in `docs/PROTOCOL.md`. In short: open the ports, say `Hello` every
//! second until the script answers, then keep the link alive with `Ping`. Whatever goes
//! wrong, the task drops back to an earlier step and tries again by itself.

use crate::coalesce::{ChangeQueue, Pushed};
use crate::ports::{BridgeError, MidiPorts};
use crate::wire::{self, SendResult, Wire};
use mixerlink_proto::ProtoError;
use mixerlink_proto::bridge::{BridgeMsg, BridgeText, Capabilities, Change, RejectReason};
use mixerlink_proto::daw::{JamEvent, ParamGroup, ParamKey};
use mixerlink_proto::sysex::{Reassembler, decode_frame, encode_message};
use std::collections::{BTreeSet, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout};

const COMMAND_QUEUE: usize = 256;
const EVENT_QUEUE: usize = 256;
/// Events that wait for a slow app. Waiting changes are merged, so this is rarely reached.
const MAX_WAITING_EVENTS: usize = 1024;
const MAX_MERGED_CHANGES: usize = 4096;
/// Control changes that wait for MIDI, at most one per control.
const MAX_WAITING_SETS: usize = 8192;
const MAX_WAITING_MESSAGES: usize = 512;
const MAX_BASELINE: usize = 100_000;
const MAX_PINGS: usize = 16;
/// Small messages, so an urgent one (a live note) never waits long.
const SETS_PER_MESSAGE: usize = 32;
/// 4 frames every 5 ms is about 200 kB/s, far more than edits need and still gentle.
const FRAMES_PER_PUMP: usize = 4;
const PUMP_INTERVAL: Duration = Duration::from_millis(5);
/// Message numbers have 14 bits.
const MSG_ID_MASK: u16 = 0x3FFF;
const STATE_ATTEMPTS: u8 = 3;
const STOP_LIMIT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    /// loopMIDI is not running or the two ports are not set up.
    PortsMissing,
    /// Another program holds the ports.
    PortsBusy,
    /// The ports are open but the FL Studio script does not answer.
    WaitingForScript,
    Connected,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BridgeEvent {
    Link(LinkState),
    Capabilities(Capabilities),
    /// Everything the script reported about the open project.
    Baseline(Vec<Change>),
    /// Values that came into view after the baseline: the steps of a pattern that was just
    /// opened, a new channel, the knobs of a plugin that was selected. They are state, not
    /// edits: add them to the baseline and do not send them to others as changes.
    Learned(Vec<Change>),
    /// Edits made by the user (or echoes of our own).
    Changed(Vec<Change>),
    /// An edit was not made in FL Studio.
    Rejected {
        key: ParamKey,
        reason: RejectReason,
    },
    /// Another project was opened. A fresh `Baseline` follows by itself.
    ProjectLoaded,
    Log(String),
}

/// How often things happen. Tests use shorter times.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub hello_every: Duration,
    pub ping_every: Duration,
    /// Without a `Pong` for this long the script counts as gone.
    pub pong_limit: Duration,
    pub retry_min: Duration,
    pub retry_max: Duration,
    /// How often to check that the ports still exist while the script is silent.
    pub port_check_every: Duration,
    /// Silent for this long: close and open the ports again.
    pub reopen_after: Duration,
    /// Ask for the state again when a report stalls this long.
    pub state_limit: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            hello_every: Duration::from_secs(1),
            ping_every: Duration::from_secs(1),
            pong_limit: Duration::from_secs(5),
            retry_min: Duration::from_millis(500),
            retry_max: Duration::from_secs(5),
            port_check_every: Duration::from_secs(5),
            reopen_after: Duration::from_secs(30),
            state_limit: Duration::from_secs(5),
        }
    }
}

/// What has happened on the link since it was started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counters {
    pub frames_sent: u64,
    pub frames_received: u64,
    /// Damaged frames and messages that made no sense.
    pub bad_frames: u64,
    /// Messages lost because one of their frames was.
    pub lost_messages: u64,
    /// Incoming frames thrown away because we were too slow.
    pub dropped_frames: u64,
    pub dropped_events: u64,
    /// Edits and notes that could not be sent: no script, or too many at once.
    pub dropped_commands: u64,
    /// Edits that were replaced by a newer value before they were sent.
    pub replaced_sets: u64,
    /// How many times the script connected.
    pub connects: u64,
    pub last_rtt: Option<Duration>,
}

#[derive(Debug, Default)]
struct Cells {
    frames_sent: AtomicU64,
    frames_received: AtomicU64,
    bad_frames: AtomicU64,
    lost_messages: AtomicU64,
    dropped_frames: Arc<AtomicU64>,
    dropped_events: AtomicU64,
    dropped_commands: AtomicU64,
    replaced_sets: AtomicU64,
    connects: AtomicU64,
    /// 0 = not measured yet.
    last_rtt_us: AtomicU64,
}

fn count(cell: &AtomicU64) {
    cell.fetch_add(1, Ordering::Relaxed);
}

enum Command {
    Set(Vec<Change>),
    RequestState,
    Jam(JamEvent),
    Configure(u8),
    Hint(BridgeText),
    Ping(oneshot::Sender<Duration>),
    Stop(oneshot::Sender<()>),
}

/// Handle to the link task. Dropping it also ends the task.
#[derive(Debug)]
pub struct Bridge {
    commands: mpsc::Sender<Command>,
    wake: Arc<Notify>,
    cells: Arc<Cells>,
}

/// The form of [`ParamGroup`]s that the script understands.
#[must_use]
pub fn groups_to_bits(groups: &BTreeSet<ParamGroup>) -> u8 {
    ParamGroup::ALL
        .iter()
        .enumerate()
        .filter(|(_, g)| groups.contains(g))
        .fold(0, |bits, (n, _)| bits | (1 << n))
}

impl Bridge {
    /// Starts the link. Must be called inside a tokio runtime.
    pub fn start(
        ports: Arc<dyn MidiPorts>,
        app_version: &str,
    ) -> (Self, mpsc::Receiver<BridgeEvent>) {
        Self::start_with(ports, app_version, Timing::default())
    }

    pub fn start_with(
        ports: Arc<dyn MidiPorts>,
        app_version: &str,
        timing: Timing,
    ) -> (Self, mpsc::Receiver<BridgeEvent>) {
        let (commands, command_rx) = mpsc::channel(COMMAND_QUEUE);
        let (events, event_rx) = mpsc::channel(EVENT_QUEUE);
        let wake = Arc::new(Notify::new());
        let cells = Arc::new(Cells::default());
        let task = LinkTask {
            ports,
            timing,
            app_version: BridgeText::clean(app_version),
            cells: cells.clone(),
            commands: command_rx,
            events,
            wake: wake.clone(),
            waiting_events: VecDeque::new(),
            state: None,
            groups: ParamGroup::ALL
                .iter()
                .enumerate()
                .filter(|(_, g)| **g != ParamGroup::Selection)
                .fold(0, |bits, (n, _)| bits | (1 << n)),
        };
        tokio::spawn(task.run());
        (
            Self {
                commands,
                wake,
                cells,
            },
            event_rx,
        )
    }

    async fn command(&self, command: Command) {
        // Fails only when the task has ended, and then there is nothing left to do.
        let _ = self.commands.send(command).await;
    }

    /// Changes controls in FL Studio. Without a connection the changes are dropped, because
    /// a fresh `Baseline` follows once the script is back.
    pub async fn set(&self, changes: Vec<Change>) {
        self.command(Command::Set(changes)).await;
    }

    /// Asks for a new `Baseline`. Happens by itself after connecting and loading a project.
    pub async fn request_state(&self) {
        self.command(Command::RequestState).await;
    }

    pub async fn jam(&self, event: JamEvent) {
        self.command(Command::Jam(event)).await;
    }

    /// Which groups the script watches. Remembered across reconnects.
    pub async fn configure(&self, groups: &BTreeSet<ParamGroup>) {
        self.command(Command::Configure(groups_to_bits(groups)))
            .await;
    }

    /// Shows a short text in FL Studio's hint bar.
    pub async fn hint(&self, text: &str) {
        self.command(Command::Hint(BridgeText::clean(text))).await;
    }

    /// Time to the script and back, or `None` if it does not answer.
    pub async fn ping(&self) -> Option<Duration> {
        let (answer, result) = oneshot::channel();
        self.command(Command::Ping(answer)).await;
        result.await.ok()
    }

    /// Closes the ports and opens them again right away.
    pub fn reconnect(&self) {
        self.wake.notify_one();
    }

    #[must_use]
    pub fn counters(&self) -> Counters {
        let get = |cell: &AtomicU64| cell.load(Ordering::Relaxed);
        let c = &self.cells;
        let rtt = get(&c.last_rtt_us);
        Counters {
            frames_sent: get(&c.frames_sent),
            frames_received: get(&c.frames_received),
            bad_frames: get(&c.bad_frames),
            lost_messages: get(&c.lost_messages),
            dropped_frames: get(&c.dropped_frames),
            dropped_events: get(&c.dropped_events),
            dropped_commands: get(&c.dropped_commands),
            replaced_sets: get(&c.replaced_sets),
            connects: get(&c.connects),
            last_rtt: (rtt > 0).then(|| Duration::from_micros(rtt)),
        }
    }

    /// Releases live notes in FL Studio, then closes the ports.
    pub async fn stop(self) {
        let (answer, done) = oneshot::channel();
        self.command(Command::Stop(answer)).await;
        let _ = timeout(STOP_LIMIT * 2, done).await;
    }
}

/// Why the current step ended.
enum End {
    /// Open the ports again.
    Reopen,
    Stop(Option<oneshot::Sender<()>>),
}

enum Input {
    Command(Command),
    Frame(Vec<u8>),
    /// The incoming side of the wire was closed.
    WireClosed,
    Reconnect,
    Deadline,
    AppGone,
}

struct LinkTask {
    ports: Arc<dyn MidiPorts>,
    timing: Timing,
    app_version: BridgeText,
    cells: Arc<Cells>,
    commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<BridgeEvent>,
    wake: Arc<Notify>,
    waiting_events: VecDeque<BridgeEvent>,
    state: Option<LinkState>,
    groups: u8,
}

/// We asked for the whole state and wait for it.
struct StateRequest {
    last_activity: Instant,
    attempts: u8,
}

/// An unfinished `StateBegin` ... `StateEnd` section.
struct Section {
    last_activity: Instant,
    /// The damage counter at `StateBegin`. If it grows, something may be missing.
    damage: u64,
    /// The section adds to the baseline instead of replacing it. The script marks these
    /// with an empty `Changed` right after `StateBegin`.
    is_addition: bool,
    changes: Vec<Change>,
}

/// Everything that belongs to one time the ports were open.
struct Talk {
    wire: Wire,
    reassembler: Reassembler,
    started: Instant,
    connected: bool,
    session: u32,
    waiting_since: Instant,
    /// Next `Hello` or `Ping`.
    next_greeting: Instant,
    last_pong: Instant,
    next_port_check: Instant,
    port_check: Option<oneshot::Receiver<bool>>,
    next_pump: Instant,
    /// Frames of the message that is being sent. Messages must not be mixed.
    frames: VecDeque<Vec<u8>>,
    messages: VecDeque<BridgeMsg>,
    sets: ChangeQueue,
    next_msg_id: u16,
    /// Number of the newest message from the script; they count up by one.
    last_seen_id: Option<u16>,
    request: Option<StateRequest>,
    section: Option<Section>,
    next_nonce: u32,
    pings: VecDeque<(u32, Instant, Option<oneshot::Sender<Duration>>)>,
}

/// A number that differs from run to run. Not a secret: it only tells old answers apart.
fn new_session() -> u32 {
    (RandomState::new().hash_one(0u8) >> 32) as u32
}

impl LinkTask {
    async fn run(mut self) {
        let mut pause = self.timing.retry_min;
        let end = loop {
            let end = match self.open_ports().await {
                Ok(Ok(wire)) => {
                    pause = self.timing.retry_min;
                    self.talk(wire).await
                }
                Ok(Err(error)) => {
                    let state = match error {
                        BridgeError::PortBusy(_) => LinkState::PortsBusy,
                        BridgeError::PortMissing(_) | BridgeError::Midi(_) => {
                            LinkState::PortsMissing
                        }
                    };
                    if self.state != Some(state) {
                        tracing::info!("FL Studio link: {error}");
                    }
                    self.set_state(state);
                    pause = pause.mul_f32(1.5).min(self.timing.retry_max);
                    End::Reopen
                }
                Err(end) => end,
            };
            if let End::Stop(done) = end {
                break done;
            }
            if let End::Stop(done) = self.wait_offline(pause).await {
                break done;
            }
        };
        if let Some(done) = end {
            let _ = done.send(());
        }
    }

    /// Waits for the next thing to happen, and hands events to the app meanwhile.
    async fn next_input(&mut self, wire: Option<&mut Wire>, until: Instant) -> Input {
        let incoming = async {
            match wire {
                Some(wire) => wire.from_fl.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(incoming);
        loop {
            tokio::select! {
                permit = self.events.reserve(), if !self.waiting_events.is_empty() => {
                    let Ok(permit) = permit else { return Input::AppGone };
                    if let Some(event) = self.waiting_events.pop_front() {
                        permit.send(event);
                    }
                }
                () = self.events.closed() => return Input::AppGone,
                command = self.commands.recv() => {
                    return command.map_or(Input::AppGone, Input::Command);
                }
                () = self.wake.notified() => return Input::Reconnect,
                frame = &mut incoming => return frame.map_or(Input::WireClosed, Input::Frame),
                () = sleep_until(until) => return Input::Deadline,
            }
        }
    }

    async fn open_ports(&mut self) -> Result<Result<Wire, BridgeError>, End> {
        let mut opening = wire::open(self.ports.clone(), self.cells.dropped_frames.clone());
        loop {
            // Opening takes milliseconds, so looking 50 times a second is fast enough.
            match opening.try_recv() {
                Ok(result) => return Ok(result),
                Err(oneshot::error::TryRecvError::Closed) => {
                    return Ok(Err(BridgeError::Midi("the MIDI system failed".into())));
                }
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
            if let End::Stop(done) = self.wait_offline(Duration::from_millis(20)).await {
                return Err(End::Stop(done));
            }
        }
    }

    /// Waits without open ports. Ends early when the user asks to reconnect.
    async fn wait_offline(&mut self, time: Duration) -> End {
        let until = Instant::now() + time;
        loop {
            match self.next_input(None, until).await {
                Input::Deadline | Input::Reconnect => return End::Reopen,
                Input::AppGone => return End::Stop(None),
                Input::Command(Command::Stop(done)) => return End::Stop(Some(done)),
                Input::Command(Command::Configure(groups)) => self.groups = groups,
                Input::Command(Command::Set(_) | Command::Jam(_)) => {
                    count(&self.cells.dropped_commands);
                }
                // Dropping a Ping answers it with "no".
                Input::Command(Command::Ping(_) | Command::RequestState | Command::Hint(_))
                | Input::Frame(_)
                | Input::WireClosed => {}
            }
        }
    }

    // ------------------------------------------------------------ events

    fn set_state(&mut self, state: LinkState) {
        if self.state != Some(state) {
            self.state = Some(state);
            self.emit(BridgeEvent::Link(state));
        }
    }

    fn emit(&mut self, event: BridgeEvent) {
        if let (BridgeEvent::Changed(new), Some(BridgeEvent::Changed(waiting)))
        | (BridgeEvent::Learned(new), Some(BridgeEvent::Learned(waiting))) =
            (&event, self.waiting_events.back_mut())
            && waiting.len() < MAX_MERGED_CHANGES
        {
            for change in new {
                match waiting.iter_mut().find(|c| c.key == change.key) {
                    Some(old) => *old = change.clone(),
                    None => waiting.push(change.clone()),
                }
            }
            return;
        }
        if self.waiting_events.len() >= MAX_WAITING_EVENTS {
            count(&self.cells.dropped_events);
            return;
        }
        self.waiting_events.push_back(event);
    }

    // ------------------------------------------------------------ ports are open

    async fn talk(&mut self, wire: Wire) -> End {
        let now = Instant::now();
        let mut talk = Talk {
            wire,
            reassembler: Reassembler::default(),
            started: now,
            connected: false,
            session: new_session(),
            waiting_since: now,
            next_greeting: now,
            last_pong: now,
            next_port_check: now + self.timing.port_check_every,
            port_check: None,
            next_pump: now,
            frames: VecDeque::new(),
            messages: VecDeque::new(),
            sets: ChangeQueue::new(MAX_WAITING_SETS),
            next_msg_id: 0,
            last_seen_id: None,
            request: None,
            section: None,
            next_nonce: new_session(),
            pings: VecDeque::new(),
        };
        self.set_state(LinkState::WaitingForScript);
        loop {
            let now = Instant::now();
            if let Some(end) = self.do_due_work(&mut talk, now) {
                return end;
            }
            let until = talk.next_deadline();
            match self.next_input(Some(&mut talk.wire), until).await {
                Input::Deadline => {}
                Input::Frame(frame) => self.on_frame(&mut talk, &frame),
                Input::WireClosed | Input::Reconnect => return End::Reopen,
                Input::AppGone => {
                    self.say_goodbye(&mut talk).await;
                    return End::Stop(None);
                }
                Input::Command(Command::Stop(done)) => {
                    self.say_goodbye(&mut talk).await;
                    return End::Stop(Some(done));
                }
                Input::Command(command) => self.on_command(&mut talk, command),
            }
        }
    }

    /// Everything that depends on the clock. `Some` ends this use of the ports.
    fn do_due_work(&mut self, talk: &mut Talk, now: Instant) -> Option<End> {
        if talk.connected && now.duration_since(talk.last_pong) >= self.timing.pong_limit {
            tracing::info!("the FL Studio script stopped answering");
            talk.restart(now);
            self.set_state(LinkState::WaitingForScript);
        }
        if talk.connected {
            self.check_state(talk, now);
        } else if self.ports_are_gone(talk, now)
            || now.duration_since(talk.waiting_since) >= self.timing.reopen_after
        {
            return Some(End::Reopen);
        }
        if now >= talk.next_greeting {
            if talk.connected {
                talk.ping(now, None);
                talk.next_greeting = now + self.timing.ping_every;
            } else {
                // Only the newest greeting matters if the driver is slow.
                talk.messages.clear();
                talk.messages.push_back(BridgeMsg::Hello {
                    session: talk.session,
                    app_version: self.app_version.clone(),
                });
                talk.next_greeting = now + self.timing.hello_every;
            }
        }
        if now >= talk.next_pump && talk.has_output() {
            talk.next_pump = now + PUMP_INTERVAL;
            if !talk.pump(&self.cells) {
                return Some(End::Reopen);
            }
        }
        None
    }

    fn ports_are_gone(&self, talk: &mut Talk, now: Instant) -> bool {
        if let Some(check) = &mut talk.port_check {
            match check.try_recv() {
                Ok(exist) => {
                    talk.port_check = None;
                    return !exist;
                }
                Err(oneshot::error::TryRecvError::Closed) => talk.port_check = None,
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
        } else if now >= talk.next_port_check {
            talk.next_port_check = now + self.timing.port_check_every;
            talk.port_check = Some(wire::ports_exist(self.ports.clone()));
        }
        false
    }

    /// Asks again when a report of the state got stuck.
    fn check_state(&mut self, talk: &mut Talk, now: Instant) {
        let limit = self.timing.state_limit;
        let is_old = |last: Instant| now.duration_since(last) >= limit;
        if talk
            .request
            .as_ref()
            .is_some_and(|r| is_old(r.last_activity))
            || talk
                .section
                .as_ref()
                .is_some_and(|s| is_old(s.last_activity))
        {
            self.retry_state(talk, now);
        }
    }

    fn retry_state(&mut self, talk: &mut Talk, now: Instant) {
        let attempts = talk.request.as_ref().map_or(0, |r| r.attempts);
        if attempts >= STATE_ATTEMPTS {
            talk.request = None;
            talk.section = None;
            self.emit(BridgeEvent::Log(
                "FL Studio did not report its state completely".into(),
            ));
        } else {
            talk.request_state(now, attempts + 1);
        }
    }

    fn on_command(&mut self, talk: &mut Talk, command: Command) {
        match command {
            Command::Configure(groups) => {
                self.groups = groups;
                if talk.connected {
                    talk.queue(BridgeMsg::Configure { groups });
                }
            }
            Command::Set(_) | Command::Jam(_) if !talk.connected => {
                count(&self.cells.dropped_commands);
            }
            Command::Set(changes) => {
                for change in changes {
                    self.queue_set(talk, change);
                }
            }
            Command::Jam(event) => {
                if event.check().is_err() || !talk.queue_jam(event) {
                    count(&self.cells.dropped_commands);
                }
            }
            Command::RequestState if talk.connected => talk.request_state(Instant::now(), 1),
            Command::Hint(text) if talk.connected => {
                talk.queue(BridgeMsg::Hint(text));
            }
            Command::Ping(answer) if talk.connected => talk.ping(Instant::now(), Some(answer)),
            // `Stop` is handled by the caller; the rest needs a connection.
            Command::RequestState | Command::Hint(_) | Command::Ping(_) | Command::Stop(_) => {}
        }
    }

    fn queue_set(&mut self, talk: &mut Talk, change: Change) {
        let Change { key, guard, value } = change;
        let reason = match key.sanitize(value) {
            Ok(value) => match talk.sets.push(Change { key, guard, value }) {
                Pushed::Queued => return,
                Pushed::Replaced => {
                    count(&self.cells.replaced_sets);
                    return;
                }
                Pushed::Full(_) => RejectReason::Failed,
            },
            Err(ProtoError::BadIndex) => RejectReason::OutOfRange,
            Err(_) => RejectReason::Failed,
        };
        count(&self.cells.dropped_commands);
        self.emit(BridgeEvent::Rejected { key, reason });
    }

    fn on_frame(&mut self, talk: &mut Talk, bytes: &[u8]) {
        count(&self.cells.frames_received);
        let frame = match decode_frame(bytes) {
            Ok(frame) => frame,
            // Another device's message; none of our business.
            Err(ProtoError::NotOurs) => return,
            Err(_) => return count(&self.cells.bad_frames),
        };
        if frame.index == 0 {
            let expected = talk.last_seen_id.map(|id| (id + 1) & MSG_ID_MASK);
            if expected.is_some_and(|id| id != frame.msg_id) {
                count(&self.cells.lost_messages);
            }
            talk.last_seen_id = Some(frame.msg_id);
        }
        let now = Instant::now();
        let now_ms = u64::try_from(now.duration_since(talk.started).as_millis()).unwrap_or(0);
        let message = talk.reassembler.push(frame, now_ms);
        let lost = std::mem::take(&mut talk.reassembler.dropped);
        self.cells.lost_messages.fetch_add(lost, Ordering::Relaxed);
        let Some((msg_type, body)) = message else {
            return;
        };
        match BridgeMsg::decode(msg_type, &body) {
            Ok(message) => self.on_message(talk, message, now),
            Err(_) => count(&self.cells.bad_frames),
        }
    }

    fn on_message(&mut self, talk: &mut Talk, message: BridgeMsg, now: Instant) {
        if let BridgeMsg::Capabilities(caps) = message {
            if caps.session == talk.session && !talk.connected {
                talk.connected = true;
                talk.last_pong = now;
                talk.next_greeting = now;
                talk.messages.clear();
                count(&self.cells.connects);
                self.set_state(LinkState::Connected);
                self.emit(BridgeEvent::Capabilities(caps));
                talk.queue(BridgeMsg::Configure {
                    groups: self.groups,
                });
                talk.request_state(now, 1);
            }
            return;
        }
        if !talk.connected {
            return;
        }
        match message {
            BridgeMsg::Pong { nonce } => {
                talk.last_pong = now;
                if let Some(at) = talk.pings.iter().position(|p| p.0 == nonce)
                    && let Some((_, sent, answer)) = talk.pings.remove(at)
                {
                    let rtt = now.duration_since(sent);
                    let us = u64::try_from(rtt.as_micros()).unwrap_or(u64::MAX).max(1);
                    self.cells.last_rtt_us.store(us, Ordering::Relaxed);
                    if let Some(answer) = answer {
                        let _ = answer.send(rtt);
                    }
                }
            }
            BridgeMsg::StateBegin => {
                talk.touch_request(now);
                talk.section = Some(Section {
                    last_activity: now,
                    damage: self.damage(),
                    is_addition: false,
                    changes: Vec::new(),
                });
            }
            BridgeMsg::Changed(changes) => {
                let damage = self.damage();
                let Some(section) = &mut talk.section else {
                    self.emit(BridgeEvent::Changed(changes));
                    return;
                };
                if section.damage != damage {
                    // Perhaps the lost message was the end of the section.
                    self.retry_state(talk, now);
                    return;
                }
                section.last_activity = now;
                section.is_addition |= changes.is_empty();
                let room = MAX_BASELINE.saturating_sub(section.changes.len());
                section.changes.extend(changes.into_iter().take(room));
                talk.touch_request(now);
            }
            BridgeMsg::StateEnd => {
                let damage = self.damage();
                match talk.section.take() {
                    Some(s) if s.damage != damage => self.retry_state(talk, now),
                    Some(s) if s.is_addition => self.emit(BridgeEvent::Learned(s.changes)),
                    Some(s) => {
                        talk.request = None;
                        self.emit(BridgeEvent::Baseline(s.changes));
                    }
                    None => {}
                }
            }
            BridgeMsg::Rejected { key, reason } => {
                self.emit(BridgeEvent::Rejected { key, reason });
            }
            BridgeMsg::ProjectLoaded => {
                // Edits that still wait were meant for the other project.
                talk.sets.clear();
                self.emit(BridgeEvent::ProjectLoaded);
                talk.request_state(now, 1);
            }
            BridgeMsg::Log(text) => self.emit(BridgeEvent::Log(text.to_string())),
            // Messages only we may send, coming back at us.
            BridgeMsg::Hello { .. }
            | BridgeMsg::Ping { .. }
            | BridgeMsg::Set(_)
            | BridgeMsg::RequestState
            | BridgeMsg::Jam(_)
            | BridgeMsg::Configure { .. }
            | BridgeMsg::Hint(_)
            | BridgeMsg::Capabilities(_) => count(&self.cells.bad_frames),
        }
    }

    /// Grows whenever something from the script was lost or damaged.
    fn damage(&self) -> u64 {
        [
            &self.cells.bad_frames,
            &self.cells.lost_messages,
            &*self.cells.dropped_frames,
        ]
        .iter()
        .map(|c| c.load(Ordering::Relaxed))
        .fold(0, u64::wrapping_add)
    }

    /// Releases live notes before the ports close.
    async fn say_goodbye(&mut self, talk: &mut Talk) {
        if !talk.connected {
            return;
        }
        talk.sets.clear();
        talk.messages.clear();
        talk.messages
            .push_back(BridgeMsg::Jam(JamEvent::AllNotesOff));
        let give_up = Instant::now() + STOP_LIMIT;
        while talk.has_output() && Instant::now() < give_up && talk.pump(&self.cells) {
            tokio::time::sleep(PUMP_INTERVAL).await;
        }
    }
}

impl Talk {
    fn next_deadline(&self) -> Instant {
        let mut until = self.next_greeting;
        if self.has_output() {
            until = until.min(self.next_pump);
        }
        if self.port_check.is_some() {
            until = until.min(Instant::now() + Duration::from_millis(100));
        }
        until
    }

    fn has_output(&self) -> bool {
        !self.frames.is_empty() || !self.messages.is_empty() || !self.sets.is_empty()
    }

    /// Back to saying `Hello`. The new number makes late answers to old greetings harmless.
    fn restart(&mut self, now: Instant) {
        self.connected = false;
        self.session = new_session();
        self.waiting_since = now;
        self.next_greeting = now;
        self.messages.clear();
        self.sets.clear();
        self.request = None;
        self.section = None;
        self.pings.clear();
        self.last_seen_id = None;
    }

    fn queue(&mut self, message: BridgeMsg) -> bool {
        let room = self.messages.len() < MAX_WAITING_MESSAGES;
        if room {
            self.messages.push_back(message);
        }
        room
    }

    /// Losing a "note off" would leave a note hanging, so on overload every note is released.
    fn queue_jam(&mut self, event: JamEvent) -> bool {
        if self.queue(BridgeMsg::Jam(event)) {
            return true;
        }
        self.messages.retain(|m| !matches!(m, BridgeMsg::Jam(_)));
        self.queue(BridgeMsg::Jam(JamEvent::AllNotesOff));
        false
    }

    fn touch_request(&mut self, now: Instant) {
        if let Some(request) = &mut self.request {
            request.last_activity = now;
        }
    }

    fn request_state(&mut self, now: Instant, attempts: u8) {
        self.section = None;
        self.request = Some(StateRequest {
            last_activity: now,
            attempts,
        });
        if !self.messages.contains(&BridgeMsg::RequestState) {
            self.queue(BridgeMsg::RequestState);
        }
    }

    fn ping(&mut self, now: Instant, answer: Option<oneshot::Sender<Duration>>) {
        while self.pings.len() >= MAX_PINGS {
            // Forgetting an old ping answers it with "no".
            self.pings.pop_front();
        }
        self.next_nonce = self.next_nonce.wrapping_add(1);
        let nonce = self.next_nonce;
        if self.queue(BridgeMsg::Ping { nonce }) {
            self.pings.push_back((nonce, now, answer));
        }
    }

    /// Sends a few frames. Returns false when the port failed.
    fn pump(&mut self, cells: &Cells) -> bool {
        for _ in 0..FRAMES_PER_PUMP {
            if self.frames.is_empty() {
                self.encode_next(cells);
            }
            let Some(frame) = self.frames.pop_front() else {
                return true;
            };
            match self.wire.send(frame) {
                SendResult::Sent => count(&cells.frames_sent),
                SendResult::Busy(frame) => {
                    self.frames.push_front(frame);
                    return true;
                }
                SendResult::Lost => return false,
            }
        }
        true
    }

    fn encode_next(&mut self, cells: &Cells) {
        let message = match self.messages.pop_front() {
            Some(message) => message,
            None if self.sets.is_empty() => return,
            None => BridgeMsg::Set(self.sets.pop_batch(SETS_PER_MESSAGE)),
        };
        self.next_msg_id = (self.next_msg_id + 1) & MSG_ID_MASK;
        let frames = message
            .encode()
            .and_then(|(msg_type, body)| encode_message(msg_type, self.next_msg_id, &body));
        match frames {
            Ok(frames) => self.frames.extend(frames),
            Err(e) => {
                tracing::error!("a message for FL Studio could not be encoded: {e}");
                count(&cells.dropped_commands);
            }
        }
    }
}
