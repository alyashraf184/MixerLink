//! One simulated person: a pretend FL Studio, the real bridge, the real sync engine and the
//! real network, tied together by one task. It does what the app's coordinator does, with a
//! user who always agrees to take over the room's values.

use crate::lock;
use crate::probe::ProbedPorts;
use crate::rng::Rng;
use crate::transfer;
use crate::world::{Stamped, Values, World};
use anyhow::{Context, Result, bail};
use mixerlink_assets::Offered;
use mixerlink_crypto::{DeviceIdentity, random};
use mixerlink_fl_bridge::fake::FakeFl;
use mixerlink_fl_bridge::{Bridge, BridgeEvent};
use mixerlink_net::{
    BulkStream, HostConfig, JoinConfig, NetError, NetEvent, NetLimits, Room, Target,
};
use mixerlink_proto::bridge::Change;
use mixerlink_proto::bulk::{BulkMsg, BulkRefusal};
use mixerlink_proto::control::{ControlMsg, DisplayName, FileOffer, RefuseReason, Role, RoomName};
use mixerlink_proto::daw::{ParamKey, ParamValue};
use mixerlink_proto::invite::RoomCode;
use mixerlink_proto::sync_msg::{SyncMsg, SyncOp};
use mixerlink_proto::{DeviceId, List, OfferId, PeerId};
use mixerlink_sync::{SyncAction, SyncConfig, SyncEngine, split_ops};
use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until, timeout};

/// The app's standard settings.
const RATE_HZ: u8 = 30;
const ECHO_WINDOW_MS: u64 = 400;
const START_LIMIT: Duration = Duration::from_secs(20);
const JOIN_PAUSE_MS: (u64, u64) = (200, 500);
/// Most transfers served or passed on at once.
const MAX_TRANSFERS: usize = 16;

/// Live numbers about one person, readable while the task runs.
#[derive(Debug)]
pub(crate) struct Meters {
    /// Edits made by the simulated user.
    pub user_edits: AtomicU64,
    /// Control changes that FL Studio reported, echoes included.
    pub fl_reports: AtomicU64,
    /// Own edits sent to the room.
    pub ops_sent: AtomicU64,
    /// Own edits sent again because a dying connection may have swallowed them.
    pub ops_resent: AtomicU64,
    pub ops_forwarded: AtomicU64,
    pub ops_received: AtomicU64,
    pub fl_writes: AtomicU64,
    /// The most edits that all uses of undo may have caused.
    pub undone: AtomicU64,
    pub joins: AtomicU64,
    pub failed_joins: AtomicU64,
    /// Goes up whenever this person stops taking part for a moment (pause, role, undo, line cut).
    pub interruptions: AtomicU64,
    pub online: AtomicBool,
    pub paused: AtomicBool,
    role: Mutex<Role>,
}

impl Meters {
    fn new(role: Role) -> Self {
        let zero = || AtomicU64::new(0);
        Self {
            user_edits: zero(),
            fl_reports: zero(),
            ops_sent: zero(),
            ops_resent: zero(),
            ops_forwarded: zero(),
            ops_received: zero(),
            fl_writes: zero(),
            undone: zero(),
            joins: zero(),
            failed_joins: zero(),
            interruptions: zero(),
            online: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            role: Mutex::new(role),
        }
    }

    pub fn role(&self) -> Role {
        *lock(&self.role)
    }

    /// Takes part fully: edits go out and come in.
    pub fn is_active(&self) -> bool {
        self.online.load(Ordering::Relaxed)
            && !self.paused.load(Ordering::Relaxed)
            && self.role().may_send_edits()
    }

    /// Changes as long as anything at all is going on.
    pub fn activity(&self) -> u64 {
        [
            &self.user_edits,
            &self.fl_reports,
            &self.ops_sent,
            &self.ops_resent,
            &self.ops_forwarded,
            &self.ops_received,
            &self.fl_writes,
            &self.joins,
            &self.interruptions,
        ]
        .iter()
        .map(|n| n.load(Ordering::Relaxed))
        .fold(0, u64::wrapping_add)
    }
}

pub(crate) fn add(cell: &AtomicU64, n: usize) {
    cell.fetch_add(n as u64, Ordering::Relaxed);
}

pub(crate) fn get(cell: &AtomicU64) -> u64 {
    cell.load(Ordering::Relaxed)
}

/// What the engine believes at one moment.
#[derive(Debug)]
pub(crate) struct Snapshot {
    /// Real edits only, without the values the projects started with.
    pub values: Values,
    /// The engine still wants to do something by itself.
    pub busy: bool,
    /// Frames from FL Studio that were lost or damaged.
    pub damage: u64,
}

enum Cmd {
    Join,
    /// Forgets the connection without a goodbye and connects again.
    Rejoin,
    Pause(bool),
    Undo(oneshot::Sender<bool>),
    /// Asks FL Studio for all values and treats differences as edits of the user.
    Repair(oneshot::Sender<()>),
    Share(FileOffer, Arc<Offered>),
    Look(oneshot::Sender<Snapshot>),
}

/// Who may enter, and as what. Everybody else is turned away.
pub(crate) type Door = Arc<Mutex<HashMap<DeviceId, Role>>>;

/// Handle to one simulated person. Dropping it ends the person.
pub(crate) struct Node {
    pub index: usize,
    pub name: String,
    pub fl: FakeFl,
    pub meters: Arc<Meters>,
    pub device: DeviceId,
    offers: Arc<Mutex<HashMap<OfferId, FileOffer>>>,
    room: Arc<Mutex<Option<Room>>>,
    commands: mpsc::Sender<Cmd>,
    task: JoinHandle<()>,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) struct HostSetup {
    pub code: RoomCode,
    pub door: Door,
    pub limits: NetLimits,
}

pub(crate) struct JoinerSetup {
    pub target: SocketAddr,
    pub code: RoomCode,
}

fn base_name(index: usize) -> String {
    if index == 0 {
        "host".to_owned()
    } else {
        format!("guest {index}")
    }
}

impl Node {
    pub async fn host(world: &Arc<World>, setup: HostSetup, skew_ms: i64) -> Result<Self> {
        let identity = Arc::new(DeviceIdentity::generate()?.0);
        let config = HostConfig {
            bind: (Ipv4Addr::LOCALHOST, 0).into(),
            room_name: RoomName::clean("Simulation"),
            room_id: random::room_id()?,
            code: setup.code,
            identity: Arc::clone(&identity),
            display_name: DisplayName::clean("host"),
            trusted: HashMap::new(),
            banned: HashSet::new(),
            advertise: false,
            limits: setup.limits,
        };
        let (room, events) = mixerlink_net::host(config).await?;
        let mut actor = Actor::start(world, 0, skew_ms, Role::Host).await?;
        actor.door = setup.door;
        let me = room.me().context("the host has no id")?;
        actor.enter(me, me);
        *lock(&actor.room) = Some(room);
        actor.events = Some(events);
        actor.meters.online.store(true, Ordering::Relaxed);
        Ok(actor.spawn(identity.device_id()))
    }

    pub async fn joiner(
        world: &Arc<World>,
        index: usize,
        setup: JoinerSetup,
        skew_ms: i64,
    ) -> Result<Self> {
        let identity = Arc::new(DeviceIdentity::generate()?.0);
        let device = identity.device_id();
        let mut actor = Actor::start(world, index, skew_ms, Role::CoOp).await?;
        actor.plan = Some(JoinConfig {
            addrs: vec![setup.target],
            code: setup.code,
            identity,
            display_name: DisplayName::clean(&base_name(index)),
            expect: None,
            limits: NetLimits::default(),
        });
        Ok(actor.spawn(device))
    }

    /// The network handle; `None` while not connected.
    pub fn room(&self) -> Option<Room> {
        lock(&self.room).clone()
    }

    pub fn offer(&self, id: OfferId) -> Option<FileOffer> {
        lock(&self.offers).get(&id).cloned()
    }

    async fn command(&self, command: Cmd) -> Result<()> {
        let sent = self.commands.send(command).await;
        sent.map_err(|_| anyhow::anyhow!("{} has stopped", self.name))
    }

    pub async fn join(&self) -> Result<()> {
        self.command(Cmd::Join).await
    }

    pub async fn rejoin(&self) -> Result<()> {
        self.command(Cmd::Rejoin).await
    }

    pub async fn pause(&self, paused: bool) -> Result<()> {
        self.command(Cmd::Pause(paused)).await
    }

    pub async fn undo(&self) -> Result<bool> {
        let (answer, result) = oneshot::channel();
        self.command(Cmd::Undo(answer)).await?;
        Ok(result.await?)
    }

    pub async fn repair(&self) -> Result<()> {
        let (answer, result) = oneshot::channel();
        self.command(Cmd::Repair(answer)).await?;
        timeout(START_LIMIT, result)
            .await
            .context("FL Studio did not report its state")??;
        Ok(())
    }

    pub async fn share(&self, offer: FileOffer, file: Arc<Offered>) -> Result<()> {
        self.command(Cmd::Share(offer, file)).await
    }

    pub async fn look(&self) -> Result<Snapshot> {
        let (answer, result) = oneshot::channel();
        self.command(Cmd::Look(answer)).await?;
        Ok(result.await?)
    }

    /// The simulated user moves a control.
    pub fn edit(&self, key: ParamKey, value: ParamValue) {
        add(&self.meters.user_edits, 1);
        self.fl.user_edit(key, value);
    }
}

type Connected = Result<(Room, mpsc::Receiver<NetEvent>), NetError>;

/// The task behind a [`Node`].
struct Actor {
    world: Arc<World>,
    index: usize,
    skew_ms: i64,
    fl: FakeFl,
    bridge: Bridge,
    from_fl: mpsc::Receiver<BridgeEvent>,
    /// What FL Studio showed before there was a room.
    project: HashMap<ParamKey, Change>,
    /// Exists from the first moment in the room on.
    engine: Option<SyncEngine>,
    meters: Arc<Meters>,
    /// Controls that were ever written into this FL Studio.
    written: HashSet<ParamKey>,
    user_paused: bool,
    repairing: Option<oneshot::Sender<()>>,

    room: Arc<Mutex<Option<Room>>>,
    events: Option<mpsc::Receiver<NetEvent>>,
    ids: Option<(PeerId, PeerId)>,
    door: Door,
    plan: Option<JoinConfig>,
    joining: Option<JoinHandle<()>>,
    arrivals: (mpsc::Sender<Connected>, mpsc::Receiver<Connected>),
    /// Collects the host's stamps while a snapshot arrives.
    host_state: Option<Values>,

    offers: Arc<Mutex<HashMap<OfferId, FileOffer>>>,
    files: HashMap<OfferId, Arc<Offered>>,
    transfers: tokio::task::JoinSet<()>,
}

async fn next_event(events: &mut Option<mpsc::Receiver<NetEvent>>) -> Option<NetEvent> {
    match events {
        Some(events) => events.recv().await,
        None => std::future::pending().await,
    }
}

impl Actor {
    /// Starts FL Studio and waits until its project is known.
    async fn start(world: &Arc<World>, index: usize, skew_ms: i64, role: Role) -> Result<Self> {
        let fl = FakeFl::default();
        let ports = ProbedPorts {
            inner: fl.ports(),
            fl: fl.clone(),
            probes: Arc::clone(&world.probes),
            index,
        };
        let (bridge, mut from_fl) = Bridge::start(Arc::new(ports), env!("CARGO_PKG_VERSION"));
        let baseline = timeout(START_LIMIT, async {
            loop {
                match from_fl.recv().await {
                    Some(BridgeEvent::Baseline(state)) => return Some(state),
                    Some(_) => {}
                    None => return None,
                }
            }
        });
        let baseline = baseline.await.ok().flatten();
        let baseline = baseline.context("the pretend FL Studio did not report its project")?;
        Ok(Self {
            world: Arc::clone(world),
            index,
            skew_ms,
            fl,
            bridge,
            from_fl,
            project: baseline.into_iter().map(|c| (c.key, c)).collect(),
            engine: None,
            meters: Arc::new(Meters::new(role)),
            written: HashSet::new(),
            user_paused: false,
            repairing: None,
            room: Arc::default(),
            events: None,
            ids: None,
            door: Door::default(),
            plan: None,
            joining: None,
            arrivals: mpsc::channel(1),
            host_state: None,
            offers: Arc::default(),
            files: HashMap::new(),
            transfers: tokio::task::JoinSet::new(),
        })
    }

    fn spawn(self, device: DeviceId) -> Node {
        let (commands, inbox) = mpsc::channel(64);
        Node {
            index: self.index,
            name: base_name(self.index),
            fl: self.fl.clone(),
            meters: Arc::clone(&self.meters),
            device,
            offers: Arc::clone(&self.offers),
            room: Arc::clone(&self.room),
            commands,
            task: tokio::spawn(self.run(inbox)),
        }
    }

    fn now(&self) -> u64 {
        self.world.now_ms(self.skew_ms)
    }

    fn is_host(&self) -> bool {
        self.plan.is_none()
    }

    fn room(&self) -> Option<Room> {
        lock(&self.room).clone()
    }

    async fn run(mut self, mut inbox: mpsc::Receiver<Cmd>) {
        loop {
            let wake = self.engine.as_ref().and_then(SyncEngine::next_wakeup);
            let wait = wake.map(|at| Duration::from_millis(at.saturating_sub(self.now())));
            tokio::select! {
                command = inbox.recv() => match command {
                    Some(command) => self.on_command(command).await,
                    None => return,
                },
                event = self.from_fl.recv() => match event {
                    Some(event) => self.on_fl(event),
                    None => return,
                },
                event = next_event(&mut self.events) => self.on_net(event).await,
                Some(result) = self.arrivals.1.recv() => self.arrived(result),
                () = sleep_until(Instant::now() + wait.unwrap_or_default()), if wait.is_some() => {}
            }
            while self.transfers.try_join_next().is_some() {}
            self.pump().await;
        }
    }

    /// Carries out what the engine wants.
    async fn pump(&mut self) {
        let now = self.now();
        let Some(engine) = &mut self.engine else {
            return;
        };
        for action in engine.poll(now) {
            match action {
                SyncAction::WriteDaw(changes) => {
                    add(&self.meters.fl_writes, changes.len());
                    self.written.extend(changes.iter().map(|c| c.key));
                    self.bridge.set(changes).await;
                }
                SyncAction::Broadcast(ops) => {
                    self.world.sent(&ops);
                    add(&self.meters.ops_sent, ops.len());
                    let to = if self.is_host() {
                        Target::All
                    } else {
                        Target::Host
                    };
                    self.send_ops(to, ops).await;
                }
                SyncAction::Edited(_) => {}
            }
        }
    }

    async fn send_ops(&self, to: Target, ops: Vec<SyncOp>) {
        let Some(room) = self.room() else { return };
        for batch in split_ops(ops) {
            // Fails only when the connection is ending. `send_lost_edits` repeats them later.
            let _ = room
                .send_sync(to, SyncMsg::Ops(List::truncated(batch)))
                .await;
        }
    }

    // ----- commands -----

    async fn on_command(&mut self, command: Cmd) {
        match command {
            Cmd::Join => self.connect(),
            Cmd::Rejoin => {
                self.offline();
                self.connect();
            }
            Cmd::Pause(paused) => {
                self.user_paused = paused;
                add(&self.meters.interruptions, 1);
                self.apply_pause();
            }
            Cmd::Undo(answer) => {
                let now = self.now();
                let before = self.engine.as_ref().map_or(0, SyncEngine::diverged);
                let engine = self.engine.as_mut();
                let done = engine.is_some_and(|e| e.undo_last_remote_batch(now));
                if done {
                    // Undo restores only what was written here before, each control once.
                    add(&self.meters.undone, self.written.len());
                }
                add(&self.meters.interruptions, 1);
                self.pump().await;
                // Undoing a takeover of the room's values stays local, and the app asks
                // again. This user always says yes. While a snapshot is on its way, its end
                // does the same.
                if let Some(engine) = self.engine.as_mut().filter(|_| self.host_state.is_none())
                    && done
                    && engine.diverged() > before
                {
                    engine.resolve_snapshot(true, now);
                    self.pump().await;
                }
                let _ = answer.send(done);
            }
            Cmd::Repair(answer) => {
                self.repairing = Some(answer);
                self.bridge.request_state().await;
            }
            Cmd::Share(offer, file) => {
                self.files.insert(offer.id, file);
                lock(&self.offers).insert(offer.id, offer);
                self.announce_files(None).await;
            }
            Cmd::Look(answer) => {
                self.pump().await;
                let _ = answer.send(self.look());
            }
        }
    }

    fn look(&self) -> Snapshot {
        let counters = self.bridge.counters();
        let ops = self.engine.as_ref().map(SyncEngine::snapshot);
        Snapshot {
            values: real_edits(ops.unwrap_or_default()),
            busy: self
                .engine
                .as_ref()
                .is_some_and(|e| e.next_wakeup().is_some()),
            damage: counters.bad_frames + counters.lost_messages + counters.dropped_frames,
        }
    }

    // ----- FL Studio -----

    fn on_fl(&mut self, event: BridgeEvent) {
        let now = self.now();
        match event {
            BridgeEvent::Baseline(state) => match (&mut self.engine, self.repairing.take()) {
                (Some(engine), Some(done)) => {
                    // Not a new project: what differs is an edit whose report got lost.
                    engine.local_changes(state, now);
                    let _ = done.send(());
                }
                (Some(engine), None) => {
                    if engine.load_baseline(state) > 0 {
                        engine.resolve_snapshot(true, now);
                    }
                }
                (None, _) => self.project = state.into_iter().map(|c| (c.key, c)).collect(),
            },
            BridgeEvent::Learned(state) => match &mut self.engine {
                Some(engine) => engine.learned(state, now),
                None => self.project.extend(state.into_iter().map(|c| (c.key, c))),
            },
            BridgeEvent::Changed(changes) => {
                add(&self.meters.fl_reports, changes.len());
                match &mut self.engine {
                    Some(engine) => engine.local_changes(changes, now),
                    None => self.project.extend(changes.into_iter().map(|c| (c.key, c))),
                }
            }
            BridgeEvent::Rejected { key, reason } => {
                if let Some(engine) = &mut self.engine {
                    engine.rejected(key, reason, now);
                }
            }
            BridgeEvent::Link(_)
            | BridgeEvent::Capabilities(_)
            | BridgeEvent::ProjectLoaded
            | BridgeEvent::Log(_) => {}
        }
    }

    // ----- getting in and out -----

    /// Our id in this room is known: the engine can start.
    fn enter(&mut self, me: PeerId, host: PeerId) {
        if self.ids.map(|(me, _)| me) != Some(me) {
            let mut engine = SyncEngine::new(SyncConfig {
                me,
                is_host: self.is_host(),
                max_rate_hz: RATE_HZ,
                echo_window_ms: ECHO_WINDOW_MS,
            });
            engine.load_baseline(self.project.values().cloned().collect());
            self.engine = Some(engine);
        }
        self.ids = Some((me, host));
    }

    fn connect(&mut self) {
        let Some(plan) = self.plan.clone() else {
            return;
        };
        if let Some(old) = self.joining.take() {
            old.abort();
        }
        let (arrivals, meters) = (self.arrivals.0.clone(), Arc::clone(&self.meters));
        let mut rng = Rng::fork(self.index as u64, get(&self.meters.joins));
        self.joining = Some(tokio::spawn(async move {
            loop {
                let result = mixerlink_net::join(plan.clone()).await;
                let give_up = matches!(
                    result,
                    Ok(_)
                        | Err(NetError::Refused(
                            RefuseReason::Banned | RefuseReason::DeniedByHost
                        ))
                );
                if give_up {
                    let _ = arrivals.send(result).await;
                    return;
                }
                add(&meters.failed_joins, 1);
                let pause = rng.between(JOIN_PAUSE_MS.0, JOIN_PAUSE_MS.1);
                sleep(Duration::from_millis(pause)).await;
            }
        }));
    }

    fn arrived(&mut self, result: Connected) {
        if let Ok((room, events)) = result {
            // From now on nobody else may answer in the host's place.
            if let Some(plan) = &mut self.plan {
                plan.expect = plan.expect.or(room.known_host());
            }
            *lock(&self.room) = Some(room);
            self.events = Some(events);
        }
    }

    /// The connection is gone. Edits from now on wait in the engine.
    fn offline(&mut self) {
        *lock(&self.room) = None;
        self.events = None;
        self.host_state = None;
        self.meters.online.store(false, Ordering::Relaxed);
        add(&self.meters.interruptions, 1);
        self.apply_pause();
        let now = self.now();
        if let Some(engine) = &mut self.engine {
            // Ends a snapshot that will never be completed.
            engine.resolve_snapshot(false, now);
        }
    }

    fn apply_pause(&mut self) {
        let online = self.meters.online.load(Ordering::Relaxed);
        let paused = self.user_paused || !online;
        let now = self.now();
        if let Some(engine) = &mut self.engine {
            engine.set_paused(paused, now);
        }
        self.meters
            .paused
            .store(self.user_paused, Ordering::Relaxed);
    }

    /// Until the answer is complete the engine rests: a new edit must not overtake the older
    /// ones that `send_lost_edits` may have to repeat.
    async fn request_snapshot(&mut self) {
        self.host_state = Some(Values::new());
        self.meters.online.store(false, Ordering::Relaxed);
        self.apply_pause();
        if let Some(room) = self.room() {
            let _ = room.send_sync(Target::Host, SyncMsg::SnapshotRequest).await;
        }
    }

    // ----- network -----

    async fn on_net(&mut self, event: Option<NetEvent>) {
        match event {
            None | Some(NetEvent::Disconnected { .. } | NetEvent::Refused(_)) => {
                if self.is_host() {
                    self.events = None;
                } else {
                    self.offline();
                    self.connect();
                }
            }
            Some(NetEvent::JoinRequest { device, .. }) => {
                let role = lock(&self.door).get(&device).copied();
                if let Some(room) = self.room() {
                    let _ = match role {
                        Some(role) => room.approve(device, role).await.map(|_| ()),
                        None => room.deny(device).await,
                    };
                }
            }
            Some(NetEvent::PeerJoined { info }) => self.announce_files(Some(info.id)).await,
            Some(NetEvent::Joined { me, role, host, .. }) => {
                self.enter(me, host);
                add(&self.meters.joins, 1);
                self.apply_pause();
                self.my_role(role).await;
                self.request_snapshot().await;
                self.announce_files(None).await;
            }
            Some(NetEvent::Control { from, msg }) => self.on_control(from, msg).await,
            Some(NetEvent::Sync { from, msg }) => self.on_sync(from, msg).await,
            Some(NetEvent::BulkRequest {
                from,
                offer,
                stream,
            }) => self.on_bulk(from, offer, stream),
            Some(
                NetEvent::JoinRequestGone { .. }
                | NetEvent::PeerLeft { .. }
                | NetEvent::AuthFailed { .. }
                | NetEvent::DoorCrowded { .. }
                | NetEvent::Manifest { .. },
            ) => {}
        }
    }

    async fn my_role(&mut self, role: Role) {
        let before = std::mem::replace(&mut *lock(&self.meters.role), role);
        let Some(engine) = &mut self.engine else {
            return;
        };
        engine.set_permissions(role.may_send_edits(), role.receives_edits());
        if before == role {
            return;
        }
        add(&self.meters.interruptions, 1);
        if role.may_send_edits() && !before.may_send_edits() {
            // Take over the room's values, and repeat edits that the host refused because
            // the smaller role arrived while they were on their way.
            self.request_snapshot().await;
            // The host also ignores files offered in a smaller role.
            self.announce_files(None).await;
        }
    }

    async fn on_control(&mut self, from: PeerId, msg: ControlMsg) {
        match &msg {
            ControlMsg::Roster(people) => {
                let me = self.ids.map(|(me, _)| me);
                let role = people.iter().find(|p| Some(p.id) == me).map(|p| p.role);
                if let Some(role) = role.filter(|_| !self.is_host()) {
                    self.my_role(role).await;
                }
            }
            ControlMsg::Offer(offer) => {
                lock(&self.offers).insert(offer.id, offer.clone());
                if let Some(room) = self.room().filter(|_| self.is_host()) {
                    let _ = room.send_control(Target::AllExcept(from), msg).await;
                }
            }
            _ => {}
        }
    }

    /// Tells `only`, or everybody, about files: a guest its own, the host all it knows.
    async fn announce_files(&self, only: Option<PeerId>) {
        let Some(room) = self.room() else { return };
        let me = self.ids.map(|(me, _)| me);
        let known: Vec<FileOffer> = lock(&self.offers).values().cloned().collect();
        for offer in known {
            let mine = Some(offer.owner) == me;
            let to = match only {
                Some(peer) if self.is_host() && peer != offer.owner => Target::Peer(peer),
                None if self.is_host() && mine => Target::All,
                None if mine => Target::Host,
                _ => continue,
            };
            let _ = room.send_control(to, ControlMsg::Offer(offer)).await;
        }
    }

    async fn on_sync(&mut self, from: PeerId, msg: SyncMsg) {
        let now = self.now();
        let Some(engine) = &mut self.engine else {
            return;
        };
        match msg {
            SyncMsg::Ops(ops) => {
                let accepted = engine.remote_ops(ops.into_vec(), now);
                add(&self.meters.ops_received, accepted.len());
                if self.is_host() && !accepted.is_empty() {
                    add(&self.meters.ops_forwarded, accepted.len());
                    self.send_ops(Target::AllExcept(from), accepted).await;
                }
            }
            SyncMsg::SnapshotRequest => {
                if self.is_host() {
                    self.send_snapshot(from).await;
                }
            }
            SyncMsg::SnapshotBegin { .. } => engine.snapshot_begin(),
            SyncMsg::SnapshotChunk(ops) => {
                if let Some(state) = &mut self.host_state {
                    state.extend(ops.iter().map(|op| (op.key, Stamped::of(op))));
                }
                engine.snapshot_chunk(ops.into_vec(), now);
            }
            SyncMsg::SnapshotEnd => {
                engine.snapshot_end(now);
                self.send_lost_edits().await;
                if let Some(engine) = &mut self.engine {
                    engine.resolve_snapshot(true, now);
                }
                self.meters.online.store(true, Ordering::Relaxed);
                self.apply_pause();
            }
            SyncMsg::Jam { .. } => {}
        }
    }

    async fn send_snapshot(&mut self, to: PeerId) {
        self.pump().await;
        let (Some(room), Some(engine)) = (self.room(), &self.engine) else {
            return;
        };
        let ops = engine.snapshot();
        let total = u32::try_from(ops.len()).unwrap_or(u32::MAX);
        let chunks = split_ops(ops)
            .into_iter()
            .map(|ops| SyncMsg::SnapshotChunk(List::truncated(ops)));
        let messages = std::iter::once(SyncMsg::SnapshotBegin { total })
            .chain(chunks)
            .chain(std::iter::once(SyncMsg::SnapshotEnd));
        for msg in messages {
            if room.send_sync(Target::Peer(to), msg).await.is_err() {
                return;
            }
        }
    }

    /// Edits of ours that the host does not have: they went into a dying connection, or were
    /// refused during a change of role. They keep their stamps, so newer edits still win.
    async fn send_lost_edits(&mut self) {
        let (Some(state), Some(engine)) = (self.host_state.take(), &self.engine) else {
            return;
        };
        let (Some((me, _)), true) = (self.ids, self.meters.role().may_send_edits()) else {
            return;
        };
        let mut lost: Vec<SyncOp> = engine
            .snapshot()
            .into_iter()
            .filter(|op| op.id.origin == me && op.hlc.wall_ms > 1)
            .filter(|op| {
                state
                    .get(&op.key)
                    .is_none_or(|known| Stamped::of(op).beats(known))
            })
            .collect();
        lost.sort_by_key(|op| op.id.seq);
        add(&self.meters.ops_resent, lost.len());
        self.send_ops(Target::Host, lost).await;
    }

    // ----- files -----

    fn on_bulk(&mut self, from: PeerId, id: OfferId, mut stream: BulkStream) {
        if self.transfers.len() >= MAX_TRANSFERS {
            return;
        }
        let offer = lock(&self.offers).get(&id).cloned();
        let owner = offer.as_ref().map(|o| o.owner).filter(|o| *o != from);
        // How a transfer ended is judged at the receiver.
        match (self.files.get(&id).cloned(), offer, owner, self.room()) {
            (Some(file), ..) => {
                self.transfers.spawn(async move {
                    let _ = transfer::serve(stream, file).await;
                });
            }
            (None, Some(offer), Some(owner), Some(room)) if self.is_host() => {
                self.transfers.spawn(async move {
                    let _ = transfer::relay(stream, room, owner, offer).await;
                });
            }
            _ => {
                self.transfers.spawn(async move {
                    let _ = stream
                        .send(BulkMsg::Refused(BulkRefusal::UnknownOffer))
                        .await;
                    let _ = stream.finish().await;
                });
            }
        }
    }
}

fn real_edits(ops: Vec<SyncOp>) -> Values {
    ops.iter()
        .filter(|op| op.hlc.wall_ms > 1)
        .map(|op| (op.key, Stamped::of(op)))
        .collect()
}

/// Downloads an offered file at `node` into `folder`, trying again after broken connections.
/// Returns the path and how many attempts it took.
pub(crate) async fn download(
    node: &Node,
    id: OfferId,
    folder: PathBuf,
    limit: Duration,
) -> Result<(PathBuf, u32)> {
    let give_up = Instant::now() + limit;
    let mut attempts = 0u32;
    let mut last = anyhow::anyhow!("the offer never arrived");
    while Instant::now() < give_up {
        if let (Some(room), Some(offer)) = (node.room(), node.offer(id)) {
            let ask = if node.index == 0 {
                Some(offer.owner)
            } else {
                room.roster()
                    .iter()
                    .find(|p| p.role == Role::Host)
                    .map(|p| p.id)
            };
            if let Some(ask) = ask {
                attempts += 1;
                let left = give_up.saturating_duration_since(Instant::now());
                match timeout(left, transfer::fetch(room, ask, offer, folder.clone())).await {
                    Ok(Ok(path)) => return Ok((path, attempts)),
                    Ok(Err(e)) => last = e,
                    Err(_) => bail!("still not finished after {} s", limit.as_secs()),
                }
            }
        }
        sleep(Duration::from_millis(50)).await;
    }
    Err(last.context(format!("no success in {attempts} attempts")))
}
