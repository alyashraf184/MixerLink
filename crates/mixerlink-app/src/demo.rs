//! A make-believe engine for trying out the window without FL Studio or a network.
//!
//! Everything here is invented and lives in memory: no file, network or MIDI access.
//! Time is passed in as a number, so tests can fast-forward without sleeping.

use crate::api::*;
use mixerlink_proto::bridge::{Capabilities, feature};
use mixerlink_proto::compat::{
    AliasRule, CompatAlert, CompatReport, CompatRow, MatchStatus, PeerCell, Severity,
};
use mixerlink_proto::control::{
    DisplayName, FileOffer, Note, OfferKind, PeerStatus, Role, RoomName,
};
use mixerlink_proto::daw::{ChannelParam, MixerParam, ParamKey, PlaylistParam, TransportParam};
use mixerlink_proto::invite::{Invite, RoomCode};
use mixerlink_proto::manifest::{FlInstall, PluginEntry, PluginFormat, PluginKind, SetupManifest};
use mixerlink_proto::path_rules::SafeRelPath;
use mixerlink_proto::{ContentHash, DeviceId, List, OfferId, PeerId, RoomId, Text};
use mixerlink_store::Config;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const EDIT_EVERY_MS: u64 = 1_400;
const TRANSFER_TICK_MS: u64 = 120;
const TRANSFER_STEPS: u64 = 40;
const MAX_NOTICES: usize = 20;
const MAX_UNDO: usize = 50;
const MAX_PEERS: usize = mixerlink_proto::limits::MAX_PEERS;
const MAX_LISTENERS: usize = 8;
const MAX_OFFERS: usize = 64;

type Wake = Arc<dyn Fn() + Send + Sync>;

/// Implements [`Backend`] with invented data. Its timer thread stops on drop.
pub struct DemoBackend {
    shared: Arc<Shared>,
    timer: Option<JoinHandle<()>>,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    published: RwLock<Arc<AppSnapshot>>,
    listeners: Mutex<Vec<Wake>>,
    started: Instant,
}

impl std::fmt::Debug for DemoBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DemoBackend").finish_non_exhaustive()
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn publish(&self, state: &State) {
        let fresh = Arc::new(state.view.clone());
        *self
            .published
            .write()
            .unwrap_or_else(PoisonError::into_inner) = fresh;
    }

    /// Call without holding the state lock: a listener may read the snapshot.
    fn wake_listeners(&self) {
        let listeners = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        for wake in listeners {
            wake();
        }
    }
}

impl DemoBackend {
    /// Starts in the middle of a session: you host a room with three other people.
    pub fn start() -> std::io::Result<Self> {
        let unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
        let state = State::new(unix);
        let shared = Arc::new(Shared {
            published: RwLock::new(Arc::new(state.view.clone())),
            state: Mutex::new(state),
            changed: Condvar::new(),
            listeners: Mutex::new(Vec::new()),
            started: Instant::now(),
        });
        let for_thread = Arc::clone(&shared);
        let timer = std::thread::Builder::new()
            .name("mixerlink-demo".into())
            .spawn(move || run_timer(&for_thread))?;
        Ok(Self {
            shared,
            timer: Some(timer),
        })
    }
}

impl Backend for DemoBackend {
    fn snapshot(&self) -> Arc<AppSnapshot> {
        Arc::clone(
            &self
                .shared
                .published
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    fn send(&self, command: AppCommand) {
        {
            let mut state = self.shared.lock();
            state.now_ms = self.shared.now_ms();
            state.command(command);
            self.shared.publish(&state);
        }
        self.shared.changed.notify_all();
        self.shared.wake_listeners();
    }

    fn on_change(&self, wake: Box<dyn Fn() + Send + Sync>) {
        let mut listeners = self
            .shared
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if listeners.len() < MAX_LISTENERS {
            listeners.push(Arc::from(wake));
        }
    }
}

impl Drop for DemoBackend {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.changed.notify_all();
        if let Some(timer) = self.timer.take() {
            // An error only means the timer thread panicked; there is nothing to save.
            let _ = timer.join();
        }
    }
}

/// Sleeps until the next planned event. With nothing planned it uses no CPU at all.
fn run_timer(shared: &Shared) {
    let mut state = shared.lock();
    while !state.stop {
        let now = shared.now_ms();
        if state.advance(now) {
            shared.publish(&state);
            drop(state);
            shared.wake_listeners();
            state = shared.lock();
            continue;
        }
        state = match state.next_due() {
            None => shared
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner),
            Some(due) => {
                let wait = Duration::from_millis(due.saturating_sub(now).max(1));
                shared
                    .changed
                    .wait_timeout(state, wait)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
        };
    }
}

/// Something the demo will do by itself later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    RemoteEdit,
    TransferStep(OfferId),
    RoomOpened,
    HostFound,
    HostApproved,
    SomebodyKnocks,
    ScanDone,
    BridgeUp,
    Pong,
}

struct UndoStep {
    key: ParamKey,
    before: String,
    after: String,
}

struct State {
    view: AppSnapshot,
    queue: Vec<(u64, Event)>,
    now_ms: u64,
    started_unix_ms: u64,
    random: u64,
    next_notice: u64,
    values: HashMap<ParamKey, String>,
    undo: Vec<UndoStep>,
    /// Which invented setup each participant has.
    setups: HashMap<PeerId, usize>,
    /// Where each running download will be saved.
    folders: HashMap<OfferId, PathBuf>,
    /// What the user typed while creating a room, used when it opens.
    opening_name: RoomName,
    stop: bool,
}

const ME: PeerId = PeerId([1; 16]);
const MY_DEVICE: DeviceId = DeviceId([0xA1; 32]);

impl State {
    fn new(started_unix_ms: u64) -> Self {
        let config = Config {
            jam_enabled: true,
            keyboard: Some("Digital Piano".into()),
            display_name: DisplayName::clean("Mika Sol"),
            sample_rate: Some(48_000),
            buffer_size: Some(512),
            ..Config::default()
        };
        let view = AppSnapshot {
            demo: true,
            my_device: Some(MY_DEVICE),
            bridge: BridgeView {
                state: BridgeState::Connected,
                capabilities: Some(demo_capabilities()),
                last_ping_ms: Some(2.8),
                frames_in: 18_204,
                frames_out: 9_377,
                frames_bad: 3,
            },
            keyboard: KeyboardView {
                found: vec!["Launchkey Mini MK3 MIDI".into(), "Digital Piano".into()],
                state: KeyboardState::Ready,
            },
            sync: SyncView {
                locks: vec![LockTarget::MixerTrack(1)],
                ops_in: 1_286,
                ops_out: 842,
                ..SyncView::default()
            },
            aliases: vec![AliasRule {
                from: Text::clean("Tidal Verb x64"),
                to: Text::clean("Tidal Verb"),
            }],
            discovered: discovered_rooms(),
            health: health_checks(),
            config,
            ..AppSnapshot::default()
        };
        let mut state = Self {
            view,
            queue: Vec::new(),
            now_ms: 0,
            started_unix_ms,
            random: 0x9E37_79B9_7F4A_7C15,
            next_notice: 1,
            values: HashMap::new(),
            undo: Vec::new(),
            setups: HashMap::new(),
            folders: HashMap::new(),
            opening_name: RoomName::default(),
            stop: false,
        };
        state.view.backups = state.example_backups();
        state.view.trusted = state.example_trusted();
        state.open_room("Late night session");
        state.add_peer("Nova Reyes", 2, Role::CoOp, true);
        state.add_peer("Kit Okafor", 3, Role::Follow, true);
        state.add_peer("Jules Lind", 4, Role::Inspector, false);
        state.view.pending.push(pending("Sana Brandt", 5, false));
        state.view.offers = state.example_offers();
        state.refresh_setup();
        state.example_activity();
        state.notice(
            Severity::Info,
            "This is a demo. The people, plugins and files are made up, and nothing leaves this PC.",
        );
        state.plan_edits();
        state
    }

    // ---- time -------------------------------------------------------------

    fn unix(&self) -> u64 {
        self.started_unix_ms.saturating_add(self.now_ms)
    }

    fn plan(&mut self, delay_ms: u64, event: Event) {
        self.queue
            .push((self.now_ms.saturating_add(delay_ms), event));
    }

    fn cancel(&mut self, event: Event) {
        self.queue.retain(|(_, e)| *e != event);
    }

    fn next_due(&self) -> Option<u64> {
        self.queue.iter().map(|(at, _)| *at).min()
    }

    /// Runs everything that is due. Returns whether anything happened.
    fn advance(&mut self, now_ms: u64) -> bool {
        self.now_ms = self.now_ms.max(now_ms);
        let mut due: Vec<(u64, Event)> = Vec::new();
        self.queue.retain(|item| {
            let ready = item.0 <= now_ms;
            if ready {
                due.push(*item);
            }
            !ready
        });
        due.sort_by_key(|(at, _)| *at);
        for (_, event) in &due {
            self.happen(*event);
        }
        !due.is_empty()
    }

    fn happen(&mut self, event: Event) {
        match event {
            Event::RemoteEdit => {
                self.remote_edit();
                self.plan_edits();
            }
            Event::TransferStep(id) => self.transfer_step(id),
            Event::RoomOpened => {
                let name = self.opening_name.to_string();
                self.open_room(&name);
                self.info("Room opened. Share the code to let people in.");
                self.plan(3_000, Event::SomebodyKnocks);
            }
            Event::HostFound => {
                self.view.phase = Phase::WaitingForApproval;
                self.plan(1_800, Event::HostApproved);
            }
            Event::HostApproved => self.joined(),
            Event::SomebodyKnocks => {
                if self.view.phase == Phase::Hosting && self.view.pending.is_empty() {
                    self.view.pending.push(pending("Nova Reyes", 2, true));
                }
            }
            Event::ScanDone => {
                self.view.scan.running = false;
                self.refresh_setup();
                self.notice(Severity::Info, "Plugin scan finished.");
            }
            Event::BridgeUp => {
                self.view.bridge.state = BridgeState::Connected;
                self.view.bridge.capabilities = Some(demo_capabilities());
                self.set_health(
                    HealthId::ScriptLink,
                    HealthState::Ok,
                    "FL Studio is answering.",
                );
                self.info("Connected to FL Studio.");
            }
            Event::Pong => {
                let tenths = u16::try_from(self.roll(30)).unwrap_or(0);
                self.view.bridge.last_ping_ms = Some(2.0 + f32::from(tenths) / 10.0);
            }
        }
    }

    /// Small repeatable random number generator (xorshift); not for secrets.
    fn roll(&mut self, below: u64) -> u64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        self.random.checked_rem(below).unwrap_or(0)
    }

    fn random_bytes<const N: usize>(&mut self) -> [u8; N] {
        std::array::from_fn(|_| u8::try_from(self.roll(256)).unwrap_or(0))
    }

    // ---- messages ---------------------------------------------------------

    fn notice(&mut self, severity: Severity, text: &str) {
        self.view.notices.push(Notice {
            id: self.next_notice,
            severity,
            text: text.to_owned(),
        });
        self.next_notice = self.next_notice.saturating_add(1);
        let extra = self.view.notices.len().saturating_sub(MAX_NOTICES);
        self.view.notices.drain(..extra);
    }

    fn log_at(&mut self, at_unix_ms: u64, peer: Option<PeerId>, kind: ActivityKind) {
        let activity = Arc::make_mut(&mut self.view.activity);
        activity.push(ActivityItem {
            at_unix_ms,
            peer,
            kind,
        });
        let extra = activity.len().saturating_sub(MAX_ACTIVITY);
        activity.drain(..extra);
    }

    fn log(&mut self, peer: Option<PeerId>, kind: ActivityKind) {
        self.log_at(self.unix(), peer, kind);
    }

    fn info(&mut self, text: impl Into<String>) {
        self.log(None, ActivityKind::Info(text.into()));
    }

    // ---- room -------------------------------------------------------------

    fn open_room(&mut self, name: &str) {
        let code = RoomCode::from_random(self.random_bytes());
        let port = self.view.config.port;
        // 192.0.2.x is reserved for examples, so the demo never shows a real address.
        let addrs = vec![example_addr(20, port)];
        let invite = Invite {
            code: code.clone(),
            addrs: List::truncated(addrs.clone()),
        };
        self.view.room = Some(RoomView {
            id: RoomId(self.random_bytes()),
            name: RoomName::clean(name),
            invite: invite.encode().ok(),
            code: Some(code),
            addrs,
        });
        self.enter(Phase::Hosting, Role::Host);
    }

    fn enter(&mut self, phase: Phase, role: Role) {
        self.view.phase = phase;
        self.view.me = Some(ME);
        self.view.my_role = Some(role);
        self.setups = HashMap::from([(ME, 0)]);
        self.view.peers = vec![PeerView {
            id: ME,
            device: MY_DEVICE,
            name: self.view.config.display_name.clone(),
            role,
            is_me: true,
            color: 0,
            status: PeerStatus {
                bridge_connected: true,
                paused: self.view.sync.paused,
                dry_run: self.view.sync.dry_run,
            },
            rtt_ms: None,
            loss_permille: None,
            trusted: true,
        }];
    }

    fn add_peer(&mut self, name: &str, seed: u8, role: Role, trusted: bool) {
        if self.view.peers.len() >= MAX_PEERS {
            self.notice(Severity::Warning, "The room is full.");
            return;
        }
        let used: Vec<u8> = self.view.peers.iter().map(|p| p.color).collect();
        let color = (0u8..8).find(|c| !used.contains(c)).unwrap_or(0);
        let id = PeerId([seed; 16]);
        let rtt = 2 + u32::try_from(self.roll(24)).unwrap_or(0);
        self.setups
            .insert(id, usize::from(seed.saturating_sub(1)) % 4);
        self.view.peers.push(PeerView {
            id,
            device: example_device(seed),
            name: DisplayName::clean(name),
            role,
            is_me: false,
            color,
            status: PeerStatus {
                paused: false,
                dry_run: false,
                bridge_connected: role != Role::Inspector,
            },
            rtt_ms: Some(rtt),
            loss_permille: Some(if role == Role::Follow { 12 } else { 0 }),
            trusted,
        });
    }

    fn joined(&mut self) {
        let name = self.opening_name.clone();
        self.view.room = Some(RoomView {
            id: RoomId(self.random_bytes()),
            name,
            code: None,
            invite: None,
            addrs: vec![example_addr(31, self.view.config.port)],
        });
        self.enter(Phase::Joined, Role::CoOp);
        self.add_peer("Nova Reyes", 2, Role::Host, true);
        self.add_peer("Kit Okafor", 3, Role::CoOp, true);
        self.view.sync.pending_snapshot = Some(14);
        self.refresh_setup();
        self.info("You joined the room.");
        self.plan_edits();
    }

    fn leave(&mut self, message: &str) {
        self.queue
            .retain(|(_, e)| matches!(e, Event::ScanDone | Event::BridgeUp | Event::Pong));
        self.view.phase = Phase::Idle;
        self.view.room = None;
        self.view.me = None;
        self.view.my_role = None;
        self.view.peers.clear();
        self.view.pending.clear();
        self.view.offers.clear();
        self.view.activity = Arc::default();
        self.view.sync.pending_snapshot = None;
        self.undo.clear();
        self.view.sync.undo_depth = 0;
        self.refresh_setup();
        if !message.is_empty() {
            self.notice(Severity::Info, message);
        }
    }

    fn begin_join(&mut self, room_name: &str) {
        self.leave("");
        self.opening_name = RoomName::clean(room_name);
        self.view.phase = Phase::Connecting;
        self.plan(900, Event::HostFound);
    }

    fn remove_peer(&mut self, peer: PeerId, banned: bool) {
        let Some(index) = self
            .view
            .peers
            .iter()
            .position(|p| p.id == peer && !p.is_me)
        else {
            return;
        };
        let gone = self.view.peers.remove(index);
        self.setups.remove(&peer);
        for offer in &mut self.view.offers {
            if offer.offer.owner == peer && offer.state == TransferState::Offered {
                offer.state = TransferState::Withdrawn;
            }
        }
        if banned {
            self.view.trusted.retain(|t| t.device != gone.device);
            self.view.banned.push(BannedView {
                device: gone.device,
                name: gone.name.to_string(),
                banned_unix_ms: self.unix(),
            });
        }
        let what = if banned { "banned" } else { "removed" };
        self.info(format!("{} was {what} by the host.", gone.name));
        self.refresh_setup();
        self.plan_edits();
    }

    fn remember(&mut self, device: DeviceId, name: &str) {
        let now = self.unix();
        self.view.trusted.retain(|t| t.device != device);
        self.view.trusted.push(TrustedView {
            device,
            name: name.to_owned(),
            last_seen_unix_ms: now,
        });
    }

    // ---- live edits -------------------------------------------------------

    /// Plans the next pretend edit, or cancels it when nobody could make one.
    fn plan_edits(&mut self) {
        self.cancel(Event::RemoteEdit);
        let someone_edits = self
            .view
            .peers
            .iter()
            .any(|p| !p.is_me && p.role.may_send_edits());
        if self.view.phase.in_room() && !self.view.sync.paused && someone_edits {
            let jitter = self.roll(900);
            self.plan(EDIT_EVERY_MS.saturating_add(jitter), Event::RemoteEdit);
        }
    }

    fn remote_edit(&mut self) {
        let editors: Vec<PeerId> = self
            .view
            .peers
            .iter()
            .filter(|p| !p.is_me && p.role.may_send_edits())
            .map(|p| p.id)
            .collect();
        let pick = usize::try_from(self.roll(editors.len() as u64)).unwrap_or(0);
        let Some(peer) = editors.get(pick).copied() else {
            return;
        };
        let (key, new) = self.invent_edit();
        self.apply_edit(self.unix(), peer, key, new);
        let wobble = u32::try_from(self.roll(5)).unwrap_or(0);
        if let Some(p) = self.view.peers.iter_mut().find(|p| p.id == peer) {
            p.rtt_ms = Some(3 + u32::from(p.color) * 4 + wobble);
        }
    }

    fn apply_edit(&mut self, at: u64, peer: PeerId, key: ParamKey, new: String) {
        let group = key.group();
        let locks = &self.view.sync.locks;
        let locked = locks.contains(&LockTarget::Group(group))
            || match key {
                ParamKey::Mixer { track, .. } => locks.contains(&LockTarget::MixerTrack(track)),
                ParamKey::Channel { channel, .. } | ParamKey::Step { channel, .. } => {
                    locks.contains(&LockTarget::Channel(channel))
                }
                _ => false,
            };
        let outcome = if locked {
            EditOutcome::Locked
        } else if self.view.sync.dry_run {
            EditOutcome::DryRun
        } else if matches!(key, ParamKey::Plugin { param: 7, .. }) {
            EditOutcome::Refused
        } else {
            EditOutcome::Applied
        };
        let old = self.values.get(&key).cloned();
        if outcome == EditOutcome::Applied {
            self.values.insert(key, new.clone());
            self.undo.push(UndoStep {
                key,
                before: old.clone().unwrap_or_else(|| "the earlier value".into()),
                after: new.clone(),
            });
            let extra = self.undo.len().saturating_sub(MAX_UNDO);
            self.undo.drain(..extra);
            self.view.sync.undo_depth = self.undo.len();
        }
        self.view.sync.ops_in = self.view.sync.ops_in.saturating_add(1);
        self.view.sync.last_activity_ms = Some(at);
        self.view.bridge.frames_out = self.view.bridge.frames_out.saturating_add(1);
        self.view.bridge.frames_in = self.view.bridge.frames_in.saturating_add(1);
        self.log_at(
            at,
            Some(peer),
            ActivityKind::Edit {
                key,
                old,
                new,
                outcome,
            },
        );
    }

    fn invent_edit(&mut self) -> (ParamKey, String) {
        let track = 1 + u16::try_from(self.roll(8)).unwrap_or(0);
        let channel = u16::try_from(self.roll(12)).unwrap_or(0);
        let percent = 30 + self.roll(66);
        let mixer = |param| ParamKey::Mixer { track, param };
        match self.roll(10) {
            0..=2 => (mixer(MixerParam::Volume), format!("{percent} %")),
            3 => {
                let side = if percent > 62 { "right" } else { "left" };
                (mixer(MixerParam::Pan), format!("{} % {side}", percent / 3))
            }
            4 => {
                let on = percent > 60;
                (mixer(MixerParam::Mute), on_off(on))
            }
            5 => (mixer(MixerParam::EqGain(1)), format!("{percent} %")),
            6 => (
                ParamKey::Channel {
                    channel,
                    param: ChannelParam::Volume,
                },
                format!("{percent} %"),
            ),
            7 => {
                let step = u16::try_from(self.roll(16)).unwrap_or(0);
                let on = self.roll(2) == 0;
                (
                    ParamKey::Step {
                        pattern: 3,
                        channel,
                        step,
                    },
                    on_off(on),
                )
            }
            8 => (
                ParamKey::Transport(TransportParam::Tempo),
                format!("{}.0 BPM", 120 + self.roll(12)),
            ),
            _ => (
                ParamKey::Plugin {
                    host: mixerlink_proto::daw::PluginHost::MixerSlot { track, slot: 1 },
                    param: 4 + u16::try_from(self.roll(6)).unwrap_or(0),
                },
                format!("{percent} %"),
            ),
        }
    }

    // ---- files ------------------------------------------------------------

    fn add_my_offer(&mut self, path: &Path, note: &str, kind: OfferKind) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let offer = SafeRelPath::parse(&name).ok().map(|path| FileOffer {
            id: OfferId(self.random_bytes()),
            owner: ME,
            kind,
            path,
            size: 4_000_000 + self.roll(40_000_000),
            hash: ContentHash(self.random_bytes()),
            note: Note::clean(note),
            fl_version: (kind == OfferKind::Checkpoint).then(|| Text::clean(FL_NEW)),
            created_unix_ms: self.unix(),
        });
        match offer {
            Some(offer) if offer.check().is_ok() && self.view.offers.len() < MAX_OFFERS => {
                self.info(format!("You offered {}.", offer.path.file_name()));
                self.view.offers.push(OfferView {
                    offer,
                    mine: true,
                    state: TransferState::Offered,
                    requested_by_host: false,
                });
            }
            _ => self.notice(
                Severity::Problem,
                "That file cannot be offered. Use an FL Studio project (.flp) or an audio sample.",
            ),
        }
    }

    fn offer_mut(&mut self, id: OfferId) -> Option<&mut OfferView> {
        self.view.offers.iter_mut().find(|o| o.offer.id == id)
    }

    fn accept(&mut self, id: OfferId, folder: Option<PathBuf>) {
        let folder = folder.unwrap_or_else(|| PathBuf::from(DEMO_FOLDER));
        let Some(o) = self.offer_mut(id).filter(|o| !o.mine) else {
            return;
        };
        let may_start = matches!(
            o.state,
            TransferState::Offered | TransferState::Declined | TransferState::Failed(_)
        );
        if may_start {
            o.state = TransferState::Active {
                done: 0,
                total: o.offer.size,
            };
            self.folders.insert(id, folder);
            self.cancel(Event::TransferStep(id));
            self.plan(TRANSFER_TICK_MS, Event::TransferStep(id));
        }
    }

    fn transfer_step(&mut self, id: OfferId) {
        let folder = self.folders.get(&id).cloned();
        let Some(o) = self.offer_mut(id) else {
            return;
        };
        let TransferState::Active { done, total } = o.state else {
            return;
        };
        let step = (total / TRANSFER_STEPS).max(1);
        let done = done.saturating_add(step).min(total);
        if done < total {
            o.state = TransferState::Active { done, total };
            self.plan(TRANSFER_TICK_MS, Event::TransferStep(id));
            return;
        }
        let name = o.offer.path.file_name().to_owned();
        let path = folder
            .unwrap_or_else(|| PathBuf::from(DEMO_FOLDER))
            .join(&name);
        o.state = TransferState::Finished { path };
        self.folders.remove(&id);
        self.info(format!("{name} arrived and passed its integrity check."));
        self.notice(
            Severity::Info,
            &format!("{name} is ready. Demo mode: no real file was written."),
        );
    }

    fn set_offer_state(&mut self, id: OfferId, mine: bool, state: TransferState) {
        self.cancel(Event::TransferStep(id));
        if let Some(o) = self.offer_mut(id).filter(|o| o.mine == mine) {
            let finished = matches!(o.state, TransferState::Finished { .. });
            if !finished || state == TransferState::Withdrawn {
                o.state = state;
            }
        }
    }

    // ---- setup comparison -------------------------------------------------

    /// Rebuilds the manifest and the comparison from the people in the room.
    fn refresh_setup(&mut self) {
        let config = &self.view.config;
        self.view.scan.manifest = Some(Arc::new(manifest(config)));
        self.view.scan.finished_unix_ms = Some(self.unix());
        let mut people: Vec<(PeerId, String, usize)> = self
            .view
            .peers
            .iter()
            .map(|p| {
                let setup = self.setups.get(&p.id).copied().unwrap_or(0);
                (p.id, p.name.to_string(), setup)
            })
            .collect();
        if people.is_empty() {
            people.push((ME, self.view.config.display_name.to_string(), 0));
        }
        self.view.compat = Some(Arc::new(compare(&people, &self.view.aliases)));
    }

    fn set_health(&mut self, id: HealthId, state: HealthState, detail: &str) {
        if let Some(check) = self.view.health.iter_mut().find(|h| h.id == id) {
            check.state = state;
            check.detail = detail.to_owned();
            check.fix = None;
        }
    }

    // ---- commands ---------------------------------------------------------

    fn command(&mut self, command: AppCommand) {
        match command {
            AppCommand::CreateRoom {
                name, default_role, ..
            } => {
                if self.view.phase != Phase::Idle {
                    return;
                }
                self.view.config.default_role = default_role;
                self.opening_name = RoomName::clean(&name);
                if self.opening_name.is_empty() {
                    self.opening_name = RoomName::clean("Untitled room");
                }
                self.view.phase = Phase::Opening;
                self.plan(500, Event::RoomOpened);
            }
            AppCommand::JoinInvite(text) => match Invite::decode(text.trim()) {
                Ok(_) => self.begin_join("Nova's room"),
                Err(_) => self.notice(
                    Severity::Problem,
                    "That is not a complete invite. It starts with MXLK1- and has no spaces.",
                ),
            },
            AppCommand::JoinAddress { code, .. } => self.join_with_code(&code, "Nova's room"),
            AppCommand::JoinDiscovered { room, code } => {
                let name = self
                    .view
                    .discovered
                    .iter()
                    .find(|r| r.id == room)
                    .map(|r| r.name.to_string());
                match name {
                    Some(name) => self.join_with_code(&code, &name),
                    None => self.notice(Severity::Warning, "That room is no longer available."),
                }
            }
            AppCommand::LeaveRoom => {
                let hosting = self.view.phase == Phase::Hosting;
                self.leave(if hosting {
                    "Room closed."
                } else {
                    "You left the room."
                });
            }
            AppCommand::Approve {
                device,
                role,
                remember,
            } => self.approve(device, role, remember),
            AppCommand::Deny { device } => {
                self.view.pending.retain(|p| p.device != device);
                self.info("You turned down a join request.");
            }
            AppCommand::SetRole { peer, role } => {
                let hosting = self.view.phase == Phase::Hosting;
                if let Some(p) = self
                    .view
                    .peers
                    .iter_mut()
                    .find(|p| hosting && role != Role::Host && p.id == peer && !p.is_me)
                {
                    p.role = role;
                    let text = format!("{} is now {}.", p.name, role.label());
                    self.info(text);
                    self.plan_edits();
                }
            }
            AppCommand::Kick(peer) => self.remove_peer(peer, false),
            AppCommand::Ban(peer) => self.remove_peer(peer, true),
            AppCommand::AskEveryoneToPull(id) => {
                if let Some(o) = self.offer_mut(id) {
                    o.requested_by_host = true;
                    let text = format!("You asked everyone to get {}.", o.offer.path.file_name());
                    self.info(text);
                }
            }
            AppCommand::SetPaused(paused) => {
                self.view.sync.paused = paused;
                self.update_my_status();
                self.info(if paused {
                    "Sync paused. Nothing is sent or applied."
                } else {
                    "Sync resumed."
                });
                self.plan_edits();
            }
            AppCommand::SetDryRun(on) => {
                self.view.sync.dry_run = on;
                self.update_my_status();
                self.info(if on {
                    "Preview only is on. Incoming edits are listed, not applied."
                } else {
                    "Preview only is off. Incoming edits are applied again."
                });
            }
            AppCommand::SetLock { target, locked } => {
                self.view.sync.locks.retain(|l| *l != target);
                if locked {
                    self.view.sync.locks.push(target);
                    self.view.sync.locks.sort();
                }
            }
            AppCommand::ResolveSnapshot { apply } => {
                if let Some(count) = self.view.sync.pending_snapshot.take() {
                    self.info(if apply {
                        format!("Took over the room's values for {count} controls.")
                    } else {
                        "Kept your own values. New edits will still arrive.".to_owned()
                    });
                }
            }
            AppCommand::UndoLastRemoteBatch => self.undo_last(),
            AppCommand::SendNote(note) => {
                if !note.is_empty() {
                    self.log(self.view.me, ActivityKind::Note(note.to_string()));
                }
            }
            AppCommand::Rescan => {
                if !self.view.scan.running {
                    self.view.scan.running = true;
                    self.plan(1_500, Event::ScanDone);
                }
            }
            AppCommand::SetAliases(aliases) => {
                self.view.aliases = aliases;
                self.refresh_setup();
            }
            AppCommand::ExportCompat { .. } => self.nothing_written("report"),
            AppCommand::ExportSupportLog { .. } => self.nothing_written("support log"),
            AppCommand::RestoreBackup { .. } => self.nothing_written("backup copy"),
            AppCommand::OfferCheckpoint { path, note } => {
                self.add_my_offer(&path, &note, OfferKind::Checkpoint);
            }
            AppCommand::OfferSamples(paths) => {
                for path in paths.iter().take(MAX_OFFERS) {
                    self.add_my_offer(path, "", OfferKind::Sample);
                }
            }
            AppCommand::WithdrawOffer(id) => {
                self.set_offer_state(id, true, TransferState::Withdrawn);
            }
            AppCommand::AcceptOffer { offer, folder } => self.accept(offer, folder),
            AppCommand::DeclineOffer(id) => {
                self.set_offer_state(id, false, TransferState::Declined);
            }
            AppCommand::CancelTransfer(id) => {
                self.set_offer_state(id, false, TransferState::Offered);
            }
            AppCommand::DeleteBackup { id } => self.view.backups.retain(|b| b.id != id),
            AppCommand::InstallScript => {
                self.set_health(
                    HealthId::FlScript,
                    HealthState::Ok,
                    "The current version is installed.",
                );
                self.notice(
                    Severity::Info,
                    "Script updated. Demo mode: your FL Studio folder was not touched.",
                );
            }
            AppCommand::UninstallScript => {
                self.set_health(
                    HealthId::FlScript,
                    HealthState::Failed,
                    "The MixerLink script is not installed.",
                );
                if let Some(c) = self
                    .view
                    .health
                    .iter_mut()
                    .find(|h| h.id == HealthId::FlScript)
                {
                    c.fix = Some("Click Install script, then restart FL Studio.".into());
                }
            }
            AppCommand::ReconnectBridge => {
                self.view.bridge.state = BridgeState::WaitingForScript;
                self.view.bridge.last_ping_ms = None;
                self.set_health(
                    HealthId::ScriptLink,
                    HealthState::Unknown,
                    "Waiting for FL Studio to answer.",
                );
                self.cancel(Event::BridgeUp);
                self.plan(1_200, Event::BridgeUp);
            }
            AppCommand::PingBridge => {
                if self.view.bridge.state == BridgeState::Connected {
                    self.view.bridge.last_ping_ms = None;
                    self.plan(150, Event::Pong);
                } else {
                    self.notice(Severity::Warning, "FL Studio is not connected.");
                }
            }
            AppCommand::RefreshHealth => {
                self.notice(Severity::Info, "Checks refreshed.");
            }
            AppCommand::SaveConfig(config) => {
                self.view.config = *config;
                let name = self.view.config.display_name.clone();
                if let Some(me) = self.view.peers.iter_mut().find(|p| p.is_me) {
                    me.name = name;
                }
                self.refresh_setup();
                self.notice(Severity::Info, "Settings saved.");
            }
            AppCommand::ForgetDevice(device) => {
                self.view.trusted.retain(|t| t.device != device);
                for p in &mut self.view.peers {
                    p.trusted &= p.device != device;
                }
            }
            AppCommand::Unban(device) => self.view.banned.retain(|b| b.device != device),
            AppCommand::DismissNotice(id) => self.view.notices.retain(|n| n.id != id),
            AppCommand::Shutdown => {
                self.queue.clear();
                self.stop = true;
            }
        }
    }

    fn nothing_written(&mut self, what: &str) {
        self.notice(
            Severity::Info,
            &format!("Demo mode: the {what} was not written to disk."),
        );
    }

    fn update_my_status(&mut self) {
        let (paused, dry_run) = (self.view.sync.paused, self.view.sync.dry_run);
        if let Some(me) = self.view.peers.iter_mut().find(|p| p.is_me) {
            me.status.paused = paused;
            me.status.dry_run = dry_run;
        }
    }

    fn join_with_code(&mut self, code: &str, room_name: &str) {
        if RoomCode::parse(code).is_ok() {
            self.begin_join(room_name);
        } else {
            self.notice(
                Severity::Problem,
                "A room code has 12 letters and digits, like K7QF-9M2X-TR4B.",
            );
        }
    }

    fn approve(&mut self, device: DeviceId, role: Role, remember: bool) {
        let Some(index) = self.view.pending.iter().position(|p| p.device == device) else {
            return;
        };
        let person = self.view.pending.remove(index);
        let seed = person.device.0.first().copied().unwrap_or(9);
        let role = if role == Role::Host { Role::CoOp } else { role };
        self.add_peer(&person.name, seed, role, remember || person.trusted);
        if remember {
            self.remember(device, &person.name);
        }
        self.info(format!("{} joined as {}.", person.name, role.label()));
        self.refresh_setup();
        self.plan_edits();
    }

    fn undo_last(&mut self) {
        let Some(step) = self.undo.pop() else {
            return;
        };
        self.view.sync.undo_depth = self.undo.len();
        self.values.insert(step.key, step.before.clone());
        self.info(format!(
            "Undone: {} went from {} back to {}.",
            step.key.label(),
            step.after,
            step.before
        ));
    }

    // ---- example content --------------------------------------------------

    fn example_activity(&mut self) {
        let nova = PeerId([2; 16]);
        let now = self.unix();
        let ago = |seconds: u64| now.saturating_sub(seconds * 1_000);
        self.log_at(ago(340), None, ActivityKind::Info("Room opened.".into()));
        self.log_at(
            ago(301),
            None,
            ActivityKind::Info("Nova Reyes joined as Co-op.".into()),
        );
        for seconds in [262, 247, 231, 214, 190, 171, 166, 150, 133] {
            let (key, new) = self.invent_edit();
            self.apply_edit(ago(seconds), nova, key, new);
        }
        self.log_at(
            ago(121),
            Some(nova),
            ActivityKind::Note("Vocal bus feels loud, pulling it down a bit".into()),
        );
        let vocal = ParamKey::Mixer {
            track: 1,
            param: MixerParam::Volume,
        };
        self.apply_edit(ago(112), nova, vocal, "64 %".into());
        self.log_at(
            ago(96),
            None,
            ActivityKind::Warning(
                "Kit Okafor uses an older FL Studio version. Playlist track edits may not arrive there."
                    .into(),
            ),
        );
        for seconds in [84, 77, 60, 51, 38, 22, 9] {
            let (key, new) = self.invent_edit();
            self.apply_edit(ago(seconds), nova, key, new);
        }
        let name = ParamKey::Playlist {
            track: 6,
            param: PlaylistParam::Name,
        };
        self.apply_edit(ago(4), nova, name, "Lead vocal".into());
    }

    fn example_offers(&mut self) -> Vec<OfferView> {
        let (nova, kit) = (PeerId([2; 16]), PeerId([3; 16]));
        use OfferKind::{Checkpoint, Sample};
        let failed = "The file was damaged on the way, so it was deleted. Try again.";
        let rows: [(PeerId, OfferKind, &str, u64, &str, TransferState, bool); 8] = [
            (
                nova,
                Checkpoint,
                "Night Drive v14.flp",
                18_612_224,
                "New bridge, vocals comped",
                TransferState::Offered,
                true,
            ),
            (
                nova,
                Sample,
                "Drums/Snare Wool 03.wav",
                1_204_224,
                "",
                TransferState::Offered,
                false,
            ),
            (
                nova,
                Checkpoint,
                "Night Drive v13.flp",
                412_090_368,
                "Longer intro",
                TransferState::Active {
                    done: 170_000_000,
                    total: 412_090_368,
                },
                false,
            ),
            (
                kit,
                Sample,
                "Drums/Kick Velvet.wav",
                884_736,
                "",
                TransferState::Finished {
                    path: PathBuf::from(DEMO_FOLDER).join("Kick Velvet.wav"),
                },
                false,
            ),
            (
                kit,
                Sample,
                "Textures/Rain Tram.flac",
                24_117_248,
                "",
                TransferState::Failed(failed.into()),
                false,
            ),
            (
                kit,
                Sample,
                "Vox Chop Ab.wav",
                2_411_724,
                "",
                TransferState::Declined,
                false,
            ),
            (
                ME,
                Checkpoint,
                "Night Drive v12.flp",
                18_022_400,
                "Before the mix changes",
                TransferState::Offered,
                false,
            ),
            (
                ME,
                Sample,
                "Bass Resample 2.wav",
                6_291_456,
                "",
                TransferState::Withdrawn,
                false,
            ),
        ];
        let now = self.unix();
        let mut offers = Vec::new();
        for (index, (owner, kind, path, size, note, state, asked)) in rows.into_iter().enumerate() {
            let Ok(path) = SafeRelPath::parse(path) else {
                continue;
            };
            let age = 60_000 + 95_000 * index as u64;
            let id = OfferId(self.random_bytes());
            if matches!(state, TransferState::Active { .. }) {
                self.plan(TRANSFER_TICK_MS, Event::TransferStep(id));
            }
            offers.push(OfferView {
                offer: FileOffer {
                    id,
                    owner,
                    kind,
                    path,
                    size,
                    hash: ContentHash(self.random_bytes()),
                    note: Note::clean(note),
                    fl_version: (kind == Checkpoint).then(|| Text::clean(FL_NEW)),
                    created_unix_ms: now.saturating_sub(age),
                },
                mine: owner == ME,
                state,
                requested_by_host: asked,
            });
        }
        offers
    }

    fn example_backups(&self) -> Vec<BackupView> {
        let backup = |id: &str, name: &str, hours: u64, size| BackupView {
            id: id.into(),
            original_name: name.into(),
            created_unix_ms: self.unix().saturating_sub(hours * 3_600_000),
            size,
        };
        vec![
            backup("b-003", "Night Drive v12.flp", 1, 18_022_400),
            backup("b-002", "Night Drive v11.flp", 26, 17_301_504),
            backup("b-001", "device_MixerLink.py", 170, 48_128),
        ]
    }

    fn example_trusted(&self) -> Vec<TrustedView> {
        let trusted = |seed: u8, name: &str, hours: u64| TrustedView {
            device: example_device(seed),
            name: name.into(),
            last_seen_unix_ms: self.unix().saturating_sub(hours * 3_600_000),
        };
        vec![
            trusted(2, "Nova Reyes", 0),
            trusted(3, "Kit Okafor", 0),
            trusted(9, "Studio laptop", 412),
        ]
    }
}

const DEMO_FOLDER: &str = r"C:\Users\demo\Documents\MixerLink";
const FL_NEW: &str = "24.1.2.4394";
const FL_OLD: &str = "21.2.3.4004";

fn on_off(on: bool) -> String {
    if on { "on" } else { "off" }.to_owned()
}

fn example_addr(last: u8, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, last)), port)
}

/// The first byte is the seed, so an approved person keeps their identity.
fn example_device(seed: u8) -> DeviceId {
    DeviceId(std::array::from_fn(|i| {
        let i = u8::try_from(i).unwrap_or(0);
        seed.wrapping_add(i.wrapping_mul(67))
    }))
}

fn pending(name: &str, seed: u8, trusted: bool) -> PendingView {
    PendingView {
        device: example_device(seed),
        name: DisplayName::clean(name),
        addr: example_addr(40 + seed, 51_200),
        trusted,
        name_in_use: false,
    }
}

fn discovered_rooms() -> Vec<DiscoveredRoom> {
    let room = |seed, name: &str, compatible| DiscoveredRoom {
        id: RoomId([seed; 16]),
        name: RoomName::clean(name),
        addrs: vec![example_addr(seed, mixerlink_store::config::DEFAULT_PORT)],
        compatible,
    };
    vec![
        room(31, "Basement sessions", true),
        room(32, "Kit's beat lab", true),
        room(33, "Old laptop room", false),
    ]
}

fn demo_capabilities() -> Capabilities {
    let all = feature::LABELS.iter().fold(0, |bits, (bit, _)| bits | bit);
    Capabilities {
        session: 1,
        api_version: 38,
        features: all & !feature::MIXER_ARM,
        script_version: Text::clean("0.1.0"),
        fl_version: Text::clean(FL_NEW),
    }
}

fn health_checks() -> Vec<HealthCheck> {
    let check = |id, state, title: &str, detail: &str, fix: Option<&str>| HealthCheck {
        id,
        state,
        title: title.into(),
        detail: detail.into(),
        fix: fix.map(Into::into),
    };
    vec![
        check(
            HealthId::FlStudio,
            HealthState::Ok,
            "FL Studio is installed",
            "Found FL Studio 2024 (24.1.2.4394).",
            None,
        ),
        check(
            HealthId::FlScript,
            HealthState::Warning,
            "MixerLink script",
            "Version 0.0.9 is installed. Version 0.1.0 is available.",
            Some("Click Update script, then restart FL Studio."),
        ),
        check(
            HealthId::MidiPorts,
            HealthState::Ok,
            "Virtual MIDI ports",
            "Both ports exist: MixerLink-ToFL and MixerLink-FromFL.",
            None,
        ),
        check(
            HealthId::ScriptLink,
            HealthState::Ok,
            "Link to FL Studio",
            "FL Studio is answering.",
            None,
        ),
        check(
            HealthId::NetworkProfile,
            HealthState::Warning,
            "Network type",
            "Windows treats this network as public, so other PCs may not find your room.",
            Some("If this is your home network, open Windows network settings and choose Private."),
        ),
    ]
}

// ---- invented plugins -----------------------------------------------------

/// Name, maker, kind, then one entry per setup: `-` = missing, otherwise
/// formats and versions such as `3:1.4.2` or `2:1.4+3:1.4` (`?` = unknown version).
type PluginRow = (&'static str, &'static str, PluginKind, [&'static str; 4]);

const GEN: PluginKind = PluginKind::Generator;
const FX: PluginKind = PluginKind::Effect;

#[rustfmt::skip]
const PLUGINS: &[PluginRow] = &[
    ("3x Osc", "", GEN, ["n:1.0", "n:1.0", "n:1.0", "n:1.0"]),
    ("BassDrum", "", GEN, ["n:1.2", "n:1.2", "n:1.2", "n:1.2"]),
    ("BooBass", "", GEN, ["n:1.0", "n:1.0", "n:1.0", "n:1.0"]),
    ("Edison", "", FX, ["n:2.1", "n:2.1", "n:2.0", "n:2.1"]),
    ("FL Keys", "", GEN, ["n:1.5", "n:1.5", "n:1.5", "n:1.5"]),
    ("FLEX", "", GEN, ["n:1.9", "n:1.9", "n:1.7", "n:1.9"]),
    ("FPC", "", GEN, ["n:3.0", "n:3.0", "n:3.0", "n:3.0"]),
    ("Fruity Balance", "", FX, ["n:1.0", "n:1.0", "n:1.0", "n:1.0"]),
    ("Fruity Chorus", "", FX, ["n:1.0", "n:1.0", "n:1.0", "n:1.0"]),
    ("Fruity Compressor", "", FX, ["n:1.1", "n:1.1", "n:1.1", "n:1.1"]),
    ("Fruity Convolver", "", FX, ["n:1.3", "n:1.3", "n:1.3", "n:1.3"]),
    ("Fruity Delay 3", "", FX, ["n:1.2", "n:1.2", "n:1.2", "n:1.2"]),
    ("Fruity Granulizer", "", GEN, ["n:1.0", "n:1.0", "n:1.0", "n:1.0"]),
    ("Fruity Limiter", "", FX, ["n:1.4", "n:1.4", "n:1.4", "n:1.4"]),
    ("Fruity Love Philter", "", FX, ["n:1.1", "n:1.1", "n:1.1", "n:1.1"]),
    ("Fruity Parametric EQ 2", "", FX, ["n:2.3", "n:2.3", "n:2.2", "n:2.3"]),
    ("Fruity Peak Controller", "", FX, ["n:1.0", "n:1.0", "n:1.0", "n:1.0"]),
    ("Fruity Reeverb 2", "", FX, ["n:2.0", "n:2.0", "n:2.0", "n:2.0"]),
    ("Fruity Soft Clipper", "", FX, ["n:1.0", "n:1.0", "n:1.0", "n:1.0"]),
    ("Fruity Stereo Shaper", "", FX, ["n:1.0", "n:1.0", "n:1.0", "n:1.0"]),
    ("Gross Beat", "", FX, ["n:1.7", "n:1.7", "n:1.7", "n:1.7"]),
    ("Harmor", "", GEN, ["n:1.6", "n:1.6", "n:1.6", "n:1.6"]),
    ("Kepler", "", GEN, ["n:1.1", "n:1.1", "-", "n:1.1"]),
    ("LuxeVerb", "", FX, ["n:1.1", "n:1.1", "-", "n:1.1"]),
    ("Maximus", "", FX, ["n:1.5", "n:1.5", "n:1.5", "n:1.5"]),
    ("Patcher", "", FX, ["n:2.4", "n:2.4", "n:2.3", "n:2.4"]),
    ("Slicex", "", GEN, ["n:1.4", "n:1.4", "n:1.4", "n:1.4"]),
    ("Sytrus", "", GEN, ["n:2.8", "n:2.8", "n:2.8", "n:2.8"]),
    ("Vocodex", "", FX, ["n:1.2", "n:1.2", "n:1.2", "n:1.2"]),
    ("Amber Tape", "Oakline Audio", FX, ["3:2.1.0", "3:2.1.0", "3:2.1.0", "3:2.1.0"]),
    ("Arc Lantern", "Oakline Audio", GEN, ["3:1.3.2", "3:1.3.2", "-", "3:1.3.2"]),
    ("Basalt Bass", "Greywater", GEN, ["3:4.0.1", "3:3.9.8", "3:4.0.1", "3:4.0.1"]),
    ("Blue Hour Pads", "Greywater", GEN, ["3:1.0.4", "3:1.0.4", "3:1.0.4", "3:1.0.4"]),
    ("Brickyard Limiter", "Tin Roof", FX, ["3:1.36.8", "3:1.36.1", "3:1.36.8", "3:1.36.8"]),
    ("Candle EQ", "Tin Roof", FX, ["3:3.2.0", "3:3.2.0", "2:3.2.0", "3:3.2.0"]),
    ("Chalk Line", "Tin Roof", FX, ["3:1.1.0", "3:1.1.0", "3:1.1.0", "3:1.1.0"]),
    ("Copper Coil", "Oakline Audio", FX, ["2:1.8.0", "3:1.8.0", "3:1.8.0", "3:1.8.0"]),
    ("Driftwood Delay", "Halfmoon Tools", FX, ["3:2.0.3", "3:2.0.3", "3:2.0.1", "3:2.0.3"]),
    ("Ember Drive", "Halfmoon Tools", FX, ["3:1.5.0", "3:1.5.0", "3:1.5.0", "3:1.5.0"]),
    ("Fernweh Strings", "Paper Orchard", GEN, ["-", "3:1.2.0", "-", "3:1.2.0"]),
    ("Foglamp", "Paper Orchard", FX, ["c:0.9.2", "c:0.9.2", "3:0.9.2", "c:0.9.2"]),
    ("Glass Harbour", "Paper Orchard", GEN, ["3:2.2.1", "3:2.2.1", "3:2.2.1", "3:2.2.1"]),
    ("Granary", "Paper Orchard", GEN, ["3:1.0.0", "-", "-", "3:1.0.0"]),
    ("Hollow Kick", "Greywater", GEN, ["3:2.6.0", "3:2.6.0", "3:2.6.0", "3:2.6.0"]),
    ("Ironwood Comp", "Tin Roof", FX, ["3:5.1.0", "3:4.8.2", "3:5.1.0", "3:5.1.0"]),
    ("Juniper Keys", "Greywater", GEN, ["3:1.7.3", "3:1.7.3", "3:1.7.3", "3:1.7.3"]),
    ("Kiln Saturator", "Oakline Audio", FX, ["2:1.2.0+3:1.2.0", "3:1.2.0", "3:1.2.0", "3:1.2.0"]),
    ("Lanternfish", "Halfmoon Tools", GEN, ["3:3.0.0", "3:3.0.0", "3:2.9.4", "3:3.0.0"]),
    ("Marble Room", "Halfmoon Tools", FX, ["3:1.4.4", "3:1.4.4", "3:1.4.4", "3:1.4.4"]),
    ("Midnight Choir", "Paper Orchard", GEN, ["-", "3:1.1.1", "3:1.1.1", "3:1.1.1"]),
    ("Needle Drop", "Tin Roof", FX, ["3:?", "3:1.0.2", "3:1.0.2", "3:1.0.2"]),
    ("Opaline", "Oakline Audio", GEN, ["3:6.0.2", "3:6.0.2", "3:6.0.2", "3:6.0.2"]),
    ("Paper Crane", "Paper Orchard", FX, ["3:1.0.9", "3:1.0.9", "3:1.0.9", "3:1.0.9"]),
    ("Quartz Gate", "Tin Roof", FX, ["3:2.0.0", "3:2.0.0", "2:1.9.0", "3:2.0.0"]),
    ("Rust Belt", "Oakline Audio", FX, ["3:1.3.0", "3:?", "3:1.3.0", "3:1.3.0"]),
    ("Saltbox Drums", "Greywater", GEN, ["3:3.4.1", "3:3.4.1", "3:3.4.1", "3:3.4.1"]),
    ("Slowdown", "Halfmoon Tools", FX, ["3:1.1.2", "3:1.1.2", "3:1.1.2", "3:1.1.2"]),
    ("Snowblind", "Halfmoon Tools", FX, ["3:1.9.0", "-", "3:1.9.0", "3:1.9.0"]),
    ("Tidal Verb", "Halfmoon Tools", FX, ["3:2.5.0", "3:2.5.0", "3:2.5.0", "3:2.5.0"]),
    ("Tremor Sub", "Greywater", GEN, ["3:1.2.6", "3:1.2.5", "3:1.2.6", "3:1.2.6"]),
    ("Undertow", "Greywater", FX, ["c:1.0.0+3:1.0.0", "3:1.0.0", "3:1.0.0", "3:1.0.0"]),
    ("Velvet Rope", "Tin Roof", FX, ["3:2.3.0", "3:2.3.0", "3:2.3.0", "3:2.3.0"]),
    ("Wax Museum", "Oakline Audio", FX, ["3:1.6.0", "3:1.6.0", "-", "3:1.6.0"]),
    ("Yonder", "Paper Orchard", GEN, ["3:1.0.1", "3:1.0.1", "3:1.0.1", "3:1.0.1"]),
    ("Zinc Phaser", "Oakline Audio", FX, ["3:1.0.3", "3:1.0.3", "3:1.0.3", "3:1.0.3"]),
];

type Installed = Vec<(PluginFormat, Option<String>)>;

fn installed(text: &str) -> Installed {
    text.split('+')
        .filter_map(|part| {
            let (format, version) = part.split_once(':')?;
            let format = match format {
                "n" => PluginFormat::Native,
                "2" => PluginFormat::Vst2,
                "3" => PluginFormat::Vst3,
                _ => PluginFormat::Clap,
            };
            Some((format, (version != "?").then(|| version.to_owned())))
        })
        .collect()
}

/// A simplified version of the real comparison in `mixerlink-scanner`.
fn status_of(cells: &[PeerCell]) -> MatchStatus {
    let Some(mine) = cells.first().map(|c| &c.installed) else {
        return MatchStatus::UnknownMetadata;
    };
    if mine.is_empty() {
        return MatchStatus::MissingLocally;
    }
    if cells.iter().any(|c| c.installed.is_empty()) {
        return MatchStatus::MissingOnPeers;
    }
    let everyone_has = |format: &PluginFormat| {
        cells
            .iter()
            .all(|c| c.installed.iter().any(|(f, _)| f == format))
    };
    let Some((shared, _)) = mine.iter().find(|(f, _)| everyone_has(f)) else {
        return MatchStatus::FormatMismatch;
    };
    let versions: Vec<Option<&str>> = cells
        .iter()
        .filter_map(|c| c.installed.iter().find(|(f, _)| f == shared))
        .map(|(_, v)| v.as_deref())
        .collect();
    if versions.iter().any(Option::is_none) {
        return MatchStatus::UnknownMetadata;
    }
    let first = versions.first().copied().flatten();
    if versions.iter().all(|v| *v == first) {
        return MatchStatus::ExactMatch;
    }
    if *shared == PluginFormat::Native {
        return MatchStatus::NativeVersionSkew;
    }
    let major = |v: &Option<&str>| v.and_then(|v| v.split('.').next().map(str::to_owned));
    let first_major = versions.first().and_then(major);
    if versions.iter().all(|v| major(v) == first_major) {
        MatchStatus::MinorVersionMismatch
    } else {
        MatchStatus::MajorVersionMismatch
    }
}

fn compare(people: &[(PeerId, String, usize)], aliases: &[AliasRule]) -> CompatReport {
    let mut report = CompatReport {
        peers: people
            .iter()
            .map(|(id, name, _)| (*id, name.clone()))
            .collect(),
        ..CompatReport::default()
    };
    let (mut native, mut native_ok, mut other, mut other_ok) = (0usize, 0usize, 0usize, 0usize);
    for (name, vendor, kind, setups) in PLUGINS {
        let cells: Vec<PeerCell> = people
            .iter()
            .map(|(peer, _, setup)| PeerCell {
                peer: *peer,
                installed: setups.get(*setup).map(|s| installed(s)).unwrap_or_default(),
            })
            .collect();
        if cells.iter().all(|c| c.installed.is_empty()) {
            continue;
        }
        let everyone = usize::from(cells.iter().all(|c| !c.installed.is_empty()));
        if vendor.is_empty() {
            native += 1;
            native_ok += everyone;
        } else {
            other += 1;
            other_ok += everyone;
        }
        report.rows.push(CompatRow {
            name: (*name).to_owned(),
            vendor: Some(
                if vendor.is_empty() {
                    "Image-Line"
                } else {
                    vendor
                }
                .to_owned(),
            ),
            kind: *kind,
            status: status_of(&cells),
            cells,
        });
    }
    let percent = |ok: usize, all: usize| {
        (ok * 100)
            .checked_div(all)
            .and_then(|p| u8::try_from(p).ok())
            .unwrap_or(100)
    };
    report.native_ready_percent = percent(native_ok, native);
    report.third_party_ready_percent = percent(other_ok, other);
    if people.len() < 2 {
        return report;
    }
    let older: Vec<&str> = people
        .iter()
        .filter(|(_, _, setup)| *setup == 2)
        .map(|(_, name, _)| name.as_str())
        .collect();
    report.fl_versions_match = Some(older.is_empty());
    report.sample_rates_match = Some(!people.iter().any(|(_, _, setup)| *setup == 1));
    for name in &older {
        report.alerts.push(CompatAlert {
            severity: Severity::Problem,
            message: format!(
                "{name} uses FL Studio {FL_OLD}, which cannot open projects saved in {FL_NEW}."
            ),
        });
    }
    for (_, name, _) in people.iter().filter(|(_, _, setup)| *setup == 1) {
        report.alerts.push(CompatAlert {
            severity: Severity::Warning,
            message: format!("{name} works at 44,100 Hz and you work at 48,000 Hz."),
        });
    }
    if !aliases.is_empty() {
        report.alerts.push(CompatAlert {
            severity: Severity::Info,
            message: match aliases.len() {
                1 => "One of your name rules was used.".to_owned(),
                n => format!("{n} of your name rules were used."),
            },
        });
    }
    report
}

fn manifest(config: &Config) -> SetupManifest {
    let plugins = PLUGINS
        .iter()
        .flat_map(|(name, vendor, kind, setups)| {
            let mine = setups.first().map(|s| installed(s)).unwrap_or_default();
            mine.into_iter().map(move |(format, version)| PluginEntry {
                name: Text::clean(name),
                vendor: Some(Text::clean(if vendor.is_empty() {
                    "Image-Line"
                } else {
                    vendor
                })),
                version: version.map(|v| Text::clean(&v)),
                format,
                kind: *kind,
                class_id: None,
                is_64_bit: Some(true),
                location: match format {
                    PluginFormat::Vst3 => Some(Text::clean(&format!(
                        r"%PROGRAMFILES%\Common Files\VST3\{name}.vst3"
                    ))),
                    _ => None,
                },
            })
        })
        .collect();
    SetupManifest {
        fl_installs: List::truncated(vec![FlInstall {
            product: Text::clean("FL Studio 2024"),
            version: Text::clean(FL_NEW),
        }]),
        os: Text::clean("Windows 11 (26100)"),
        arch: Text::clean("x86_64"),
        sample_rate: config.sample_rate,
        buffer_size: config.buffer_size,
        midi_ports_ready: true,
        plugins: List::truncated(plugins),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mixerlink_proto::daw::ParamGroup;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn state() -> State {
        State::new(1_700_000_000_000)
    }

    fn run(state: &mut State, ms: u64) {
        let end = state.now_ms + ms;
        while state.now_ms < end {
            state.advance((state.now_ms + 50).min(end));
        }
    }

    #[test]
    fn starts_with_rich_example_data() {
        let s = state().view;
        assert!(s.demo);
        assert_eq!(s.peers.len(), 4);
        assert_eq!(s.pending.len(), 1);
        let report = s.compat.unwrap();
        assert!(report.rows.len() >= 60);
        for status in [
            MatchStatus::ExactMatch,
            MatchStatus::MinorVersionMismatch,
            MatchStatus::MajorVersionMismatch,
            MatchStatus::FormatMismatch,
            MatchStatus::MissingOnPeers,
            MatchStatus::MissingLocally,
            MatchStatus::UnknownMetadata,
            MatchStatus::NativeVersionSkew,
        ] {
            assert!(report.rows.iter().any(|r| r.status == status), "{status:?}");
        }
        assert_eq!(s.offers.len(), 8);
        for kind in 0..6 {
            assert!(
                s.offers.iter().any(|o| kind
                    == match o.state {
                        TransferState::Offered => 0,
                        TransferState::Declined => 1,
                        TransferState::Active { .. } => 2,
                        TransferState::Finished { .. } => 3,
                        TransferState::Failed(_) => 4,
                        TransferState::Withdrawn => 5,
                    }),
                "no offer in state {kind}"
            );
        }
        let invite = s.room.unwrap().invite.unwrap();
        assert!(Invite::decode(&invite).is_ok());
    }

    #[test]
    fn edits_arrive_until_paused() {
        let mut s = state();
        run(&mut s, 5_000);
        let before = s.view.activity.len();
        assert!(s.view.sync.ops_in > 1_286 + 15);
        s.command(AppCommand::SetPaused(true));
        for o in &mut s.view.offers {
            o.state = TransferState::Withdrawn;
        }
        run(&mut s, 20_000);
        assert_eq!(s.view.activity.len(), before + 1);
        assert_eq!(s.next_due(), None, "an idle demo must not wake the CPU");
        s.command(AppCommand::SetPaused(false));
        run(&mut s, 5_000);
        assert!(s.view.activity.len() > before + 2);
    }

    #[test]
    fn activity_stays_bounded() {
        let mut s = state();
        run(&mut s, 2_000_000);
        assert_eq!(s.view.activity.len(), MAX_ACTIVITY);
        assert!(s.undo.len() <= MAX_UNDO);
    }

    #[test]
    fn approving_adds_the_person_and_remembers_them() {
        let mut s = state();
        let device = s.view.pending[0].device;
        s.command(AppCommand::Approve {
            device,
            role: Role::Follow,
            remember: true,
        });
        assert!(s.view.pending.is_empty());
        let added = s.view.peers.iter().find(|p| p.device == device).unwrap();
        assert_eq!(added.role, Role::Follow);
        assert!(s.view.trusted.iter().any(|t| t.device == device));
        assert_eq!(s.view.compat.unwrap().peers.len(), 5);
    }

    #[test]
    fn denying_kicking_and_roles_work() {
        let mut s = state();
        let device = s.view.pending[0].device;
        s.command(AppCommand::Deny { device });
        assert!(s.view.pending.is_empty());
        let kit = PeerId([3; 16]);
        s.command(AppCommand::SetRole {
            peer: kit,
            role: Role::CoOp,
        });
        assert_eq!(s.view.peers[2].role, Role::CoOp);
        s.command(AppCommand::SetRole {
            peer: kit,
            role: Role::Host,
        });
        assert_eq!(s.view.peers[2].role, Role::CoOp, "nobody can become host");
        s.command(AppCommand::Kick(kit));
        s.command(AppCommand::Ban(PeerId([4; 16])));
        s.command(AppCommand::Kick(ME));
        assert_eq!(s.view.peers.len(), 2);
        let banned = s.view.banned[0].device;
        s.command(AppCommand::Unban(banned));
        assert!(s.view.banned.is_empty());
    }

    #[test]
    fn a_transfer_runs_to_the_end_and_can_be_cancelled() {
        let mut s = state();
        let id = s.view.offers[0].offer.id;
        let folder = PathBuf::from("X:/chosen");
        s.command(AppCommand::AcceptOffer {
            offer: id,
            folder: Some(folder.clone()),
        });
        run(&mut s, 1_000);
        assert!(matches!(
            s.view.offers[0].state,
            TransferState::Active { done, .. } if done > 0
        ));
        s.command(AppCommand::CancelTransfer(id));
        run(&mut s, 1_000);
        assert_eq!(s.view.offers[0].state, TransferState::Offered);
        s.command(AppCommand::AcceptOffer {
            offer: id,
            folder: Some(folder.clone()),
        });
        run(&mut s, 10_000);
        assert_eq!(
            s.view.offers[0].state,
            TransferState::Finished {
                path: folder.join("Night Drive v14.flp")
            }
        );
        assert!(!folder.exists());
    }

    #[test]
    fn locks_and_preview_stop_edits_from_being_applied() {
        let mut s = state();
        let key = ParamKey::Mixer {
            track: 5,
            param: MixerParam::Volume,
        };
        let last = |s: &State| match &s.view.activity.last().unwrap().kind {
            ActivityKind::Edit { outcome, .. } => *outcome,
            other => panic!("{other:?}"),
        };
        let nova = PeerId([2; 16]);
        s.apply_edit(0, nova, key, "50 %".into());
        assert_eq!(last(&s), EditOutcome::Applied);
        s.command(AppCommand::SetLock {
            target: LockTarget::Group(ParamGroup::Mixer),
            locked: true,
        });
        s.apply_edit(0, nova, key, "60 %".into());
        assert_eq!(last(&s), EditOutcome::Locked);
        s.command(AppCommand::SetLock {
            target: LockTarget::Group(ParamGroup::Mixer),
            locked: false,
        });
        s.command(AppCommand::SetDryRun(true));
        s.apply_edit(0, nova, key, "70 %".into());
        assert_eq!(last(&s), EditOutcome::DryRun);
        assert_eq!(s.values[&key], "50 %");
    }

    #[test]
    fn undo_goes_back_one_step() {
        let mut s = state();
        let depth = s.view.sync.undo_depth;
        assert!(depth > 0);
        s.command(AppCommand::UndoLastRemoteBatch);
        assert_eq!(s.view.sync.undo_depth, depth - 1);
        for _ in 0..200 {
            s.command(AppCommand::UndoLastRemoteBatch);
        }
        assert_eq!(s.view.sync.undo_depth, 0);
    }

    #[test]
    fn leaving_joining_and_resolving_the_snapshot() {
        let mut s = state();
        s.command(AppCommand::LeaveRoom);
        assert_eq!(s.view.phase, Phase::Idle);
        assert!(s.view.room.is_none() && s.view.peers.is_empty());
        let room = s.view.discovered[0].id;
        s.command(AppCommand::JoinDiscovered {
            room,
            code: "nope".into(),
        });
        assert_eq!(s.view.phase, Phase::Idle);
        s.command(AppCommand::JoinDiscovered {
            room,
            code: "K7QF-9M2X-TR4B".into(),
        });
        assert_eq!(s.view.phase, Phase::Connecting);
        run(&mut s, 1_000);
        assert_eq!(s.view.phase, Phase::WaitingForApproval);
        run(&mut s, 3_000);
        assert_eq!(s.view.phase, Phase::Joined);
        assert!(s.view.room.as_ref().unwrap().code.is_none());
        assert_eq!(s.view.sync.pending_snapshot, Some(14));
        s.command(AppCommand::ResolveSnapshot { apply: true });
        assert_eq!(s.view.sync.pending_snapshot, None);
    }

    #[test]
    fn creating_a_room_brings_a_visitor() {
        let mut s = state();
        s.command(AppCommand::LeaveRoom);
        s.command(AppCommand::CreateRoom {
            name: "Test".into(),
            port: None,
            default_role: Role::Follow,
        });
        assert_eq!(s.view.phase, Phase::Opening);
        run(&mut s, 5_000);
        assert_eq!(s.view.phase, Phase::Hosting);
        assert_eq!(s.view.pending.len(), 1);
    }

    #[test]
    fn offering_checks_the_file_type() {
        let mut s = state();
        s.command(AppCommand::OfferCheckpoint {
            path: "D:/x/Song.flp".into(),
            note: "hi".into(),
        });
        assert_eq!(s.view.offers.len(), 9);
        s.command(AppCommand::OfferCheckpoint {
            path: "D:/x/virus.exe".into(),
            note: String::new(),
        });
        assert_eq!(s.view.offers.len(), 9);
        assert_eq!(s.view.notices.last().unwrap().severity, Severity::Problem);
    }

    #[test]
    fn settings_and_link_commands_change_the_view() {
        let mut s = state();
        let mut config = s.view.config.clone();
        config.display_name = DisplayName::clean("New name");
        config.sample_rate = Some(96_000);
        s.command(AppCommand::SaveConfig(Box::new(config)));
        assert_eq!(s.view.peers[0].name.as_str(), "New name");
        assert_eq!(
            s.view.scan.manifest.as_ref().unwrap().sample_rate,
            Some(96_000)
        );
        s.command(AppCommand::ReconnectBridge);
        assert_eq!(s.view.bridge.state, BridgeState::WaitingForScript);
        run(&mut s, 2_000);
        assert_eq!(s.view.bridge.state, BridgeState::Connected);
        s.command(AppCommand::PingBridge);
        assert_eq!(s.view.bridge.last_ping_ms, None);
        run(&mut s, 500);
        assert!(s.view.bridge.last_ping_ms.is_some());
        s.command(AppCommand::Rescan);
        assert!(s.view.scan.running);
        run(&mut s, 2_000);
        assert!(!s.view.scan.running);
    }

    #[test]
    fn the_thread_wakes_listeners_and_stops_on_drop() {
        let demo = DemoBackend::start().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&count);
        demo.on_change(Box::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        demo.send(AppCommand::SetPaused(true));
        assert!(demo.snapshot().sync.paused);
        assert!(count.load(Ordering::SeqCst) >= 1);
        let weak = Arc::downgrade(&demo.shared);
        drop(demo);
        assert!(weak.upgrade().is_none(), "the timer thread must be gone");
    }
}
